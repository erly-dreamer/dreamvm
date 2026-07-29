//! `DnsStrategy`: resolves a hostname's A / AAAA records via the system
//! resolver and constructs node names from the returned IP addresses.

use std::collections::HashSet;
use std::fmt::Write as _;
use std::io;
use std::net::{SocketAddr, ToSocketAddrs};
use std::time::Duration;

use erly_symbols::NodeName;

use crate::{DiscoveryError, DiscoveryStrategy, DiscoveryUpdate, diff_sets};

/// Default poll interval for [`DnsStrategy`].
const DEFAULT_POLL_INTERVAL: Duration = Duration::from_secs(10);

/// Resolves a hostname's `A` / `AAAA` records and constructs node names
/// from the returned IP addresses plus a configured suffix.
///
/// Useful for Kubernetes headless-Service deployments where the cluster
/// membership is whatever pods currently resolve under a stable DNS name.
///
/// An empty system-resolver answer is treated as a resolution failure and
/// retains the last-known peer set. This prevents a transient empty DNS answer
/// from evicting every connected peer.
///
/// `steady` is always `false`: DNS responses are inherently dynamic.
#[derive(Debug)]
pub struct DnsStrategy {
    query: DnsQuery,
    node_name_prefix: String,
    suffix: String,
    poll_interval: Duration,
    known: HashSet<NodeName>,
}

/// What to ask the resolver for.
#[derive(Debug, Clone)]
pub enum DnsQuery {
    /// Resolve `A` / `AAAA` records for the hostname; the resolved IP
    /// addresses are stringified into the node name's host portion.
    AHost {
        /// Hostname to resolve.
        hostname: String,
    },
}

impl DnsStrategy {
    /// Construct a DNS strategy.
    ///
    /// For each resolved IP `ip`, the constructed node name is
    /// `NodeName::parse(format!("{prefix}@{ip}{suffix}"))`. Example: prefix
    /// `"my-app"`, suffix `""`, resolved IP `10.0.0.7` yields
    /// `my-app@10.0.0.7`.
    pub fn new(
        query: DnsQuery,
        node_name_prefix: impl Into<String>,
        suffix: impl Into<String>,
    ) -> Self {
        Self {
            query,
            node_name_prefix: node_name_prefix.into(),
            suffix: suffix.into(),
            poll_interval: DEFAULT_POLL_INTERVAL,
            known: HashSet::new(),
        }
    }

    /// Override the poll interval (default 10 seconds).
    pub fn with_poll_interval(mut self, interval: Duration) -> Self {
        self.poll_interval = interval;
        self
    }

    /// Apply a set of resolved addresses and diff against the strategy's
    /// last-known set.
    ///
    /// Public so callers driving resolution themselves (custom resolver,
    /// SRV polyfill, test harness) can reuse the diff logic without
    /// re-implementing it.
    ///
    /// Returns [`DiscoveryError::Configuration`] when the configured
    /// `node_name_prefix` or `suffix` would cause every produced node
    /// name to fail to parse (empty prefix, prefix or suffix containing
    /// `@`, whitespace, etc.); per-address parse failures from oddly-
    /// formed IPs combined with the suffix remain silent drops.
    pub fn apply_addresses<I>(&mut self, addresses: I) -> Result<DiscoveryUpdate, DiscoveryError>
    where
        I: IntoIterator<Item = SocketAddr>,
    {
        self.validate_config()?;
        let mut scratch =
            String::with_capacity(self.node_name_prefix.len() + 1 + 39 + self.suffix.len());
        let current: HashSet<NodeName> = addresses
            .into_iter()
            .filter_map(|addr| {
                scratch.clear();
                scratch.push_str(&self.node_name_prefix);
                scratch.push('@');
                write!(scratch, "{}", addr.ip()).expect("writing to a String cannot fail");
                scratch.push_str(&self.suffix);
                NodeName::parse(&scratch).ok()
            })
            .collect();
        let (added, removed) = diff_sets(&mut self.known, current);
        Ok(DiscoveryUpdate {
            added,
            removed,
            steady: false,
        })
    }

    fn apply_lookup_result<I>(
        &mut self,
        target: &str,
        addresses: I,
    ) -> Result<DiscoveryUpdate, DiscoveryError>
    where
        I: IntoIterator<Item = SocketAddr>,
    {
        let mut addresses = addresses.into_iter().peekable();
        if addresses.peek().is_none() {
            return Err(DiscoveryError::Resolution {
                target: target.to_owned(),
                source: Box::new(io::Error::new(
                    io::ErrorKind::NotFound,
                    "system resolver returned no A or AAAA addresses",
                )),
            });
        }
        self.apply_addresses(addresses)
    }

    /// Probe whether `self.node_name_prefix` and `self.suffix` would
    /// compose into a parseable `NodeName` with a stub host part. Catches
    /// the "every entry fails silently" foot-gun (empty prefix, prefix
    /// or suffix with `@`, whitespace, etc.) up front rather than
    /// returning an empty diff.
    fn validate_config(&self) -> Result<(), DiscoveryError> {
        // 127.0.0.1 is a stand-in for the resolved IP; whatever the
        // resolver returns is a structurally valid IP literal that
        // cannot itself introduce `@` or whitespace.
        let probe = format!("{}@127.0.0.1{}", self.node_name_prefix, self.suffix);
        NodeName::parse(&probe)
            .map(|_| ())
            .map_err(|e| DiscoveryError::Configuration {
                reason: format!(
                    "node_name_prefix {:?} + suffix {:?} would produce invalid node names: {e}",
                    self.node_name_prefix, self.suffix
                ),
            })
    }
}

impl DiscoveryStrategy for DnsStrategy {
    fn poll(&mut self) -> Result<DiscoveryUpdate, DiscoveryError> {
        self.validate_config()?;
        let DnsQuery::AHost { hostname } = &self.query;
        let hostname = hostname.clone();
        // Port is irrelevant; the resolver requires `host:port` form. The
        // resolver returns SocketAddrs but we only care about the IPs.
        let lookup = (hostname.as_str(), 0u16).to_socket_addrs().map_err(|e| {
            DiscoveryError::Resolution {
                target: hostname.clone(),
                source: Box::new(e),
            }
        })?;
        self.apply_lookup_result(&hostname, lookup)
    }

    fn poll_interval(&self) -> Duration {
        self.poll_interval
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

    fn nn(s: &str) -> NodeName {
        NodeName::parse(s).expect("valid node name")
    }

    fn sa4(a: u8, b: u8, c: u8, d: u8) -> SocketAddr {
        SocketAddr::new(IpAddr::V4(Ipv4Addr::new(a, b, c, d)), 0)
    }

    fn fresh() -> DnsStrategy {
        DnsStrategy::new(
            DnsQuery::AHost {
                hostname: "test.invalid".into(),
            },
            "my-app",
            "",
        )
    }

    #[test]
    fn first_poll_reports_all_addresses_as_added() {
        let mut s = fresh();
        let u = s
            .apply_addresses([sa4(10, 0, 0, 1), sa4(10, 0, 0, 2)])
            .expect("config ok");
        assert!(!u.steady);
        let mut added = u.added.clone();
        added.sort();
        assert_eq!(added, vec![nn("my-app@10.0.0.1"), nn("my-app@10.0.0.2")]);
        assert!(u.removed.is_empty());
    }

    #[test]
    fn second_poll_diffs_against_known_set() {
        let mut s = fresh();
        let _ = s
            .apply_addresses([sa4(10, 0, 0, 1), sa4(10, 0, 0, 2)])
            .expect("config ok");
        let u = s
            .apply_addresses([sa4(10, 0, 0, 1), sa4(10, 0, 0, 3)])
            .expect("config ok");
        assert_eq!(u.added, vec![nn("my-app@10.0.0.3")]);
        assert_eq!(u.removed, vec![nn("my-app@10.0.0.2")]);
    }

    #[test]
    fn unchanged_set_yields_empty_diff() {
        let mut s = fresh();
        let addrs = [sa4(10, 0, 0, 1)];
        let _ = s.apply_addresses(addrs).expect("config ok");
        let u = s.apply_addresses(addrs).expect("config ok");
        assert!(u.is_empty());
    }

    #[test]
    fn empty_lookup_is_resolution_error_and_retains_known_peers() {
        let mut s = fresh();
        let known = sa4(10, 0, 0, 1);
        s.apply_addresses([known]).expect("initial resolution");

        match s.apply_lookup_result("service.internal", std::iter::empty()) {
            Err(DiscoveryError::Resolution { target, .. }) => {
                assert_eq!(target, "service.internal");
            }
            other => panic!("expected Resolution, got {other:?}"),
        }
        assert_eq!(s.known, HashSet::from([nn("my-app@10.0.0.1")]));
    }

    #[test]
    fn suffix_containing_at_surfaces_configuration_error() {
        // A suffix that injects '@' would make the combined `prefix@host`
        // ambiguous; without validation every entry would silently drop.
        // The strategy surfaces this as Configuration instead of returning
        // an empty diff.
        let mut s = DnsStrategy::new(
            DnsQuery::AHost {
                hostname: "x".into(),
            },
            "app",
            "@junk", // suffix carries a stray '@'
        );
        match s.apply_addresses([sa4(10, 0, 0, 1)]) {
            Err(DiscoveryError::Configuration { reason }) => {
                assert!(reason.contains("@junk"));
            }
            other => panic!("expected Configuration, got {other:?}"),
        }
    }

    #[test]
    fn empty_prefix_surfaces_configuration_error() {
        let mut s = DnsStrategy::new(
            DnsQuery::AHost {
                hostname: "x".into(),
            },
            "",
            "",
        );
        match s.apply_addresses([sa4(10, 0, 0, 1)]) {
            Err(DiscoveryError::Configuration { reason }) => {
                assert!(reason.contains("node_name_prefix"));
            }
            other => panic!("expected Configuration, got {other:?}"),
        }
    }

    #[test]
    fn prefix_containing_at_surfaces_configuration_error() {
        let mut s = DnsStrategy::new(
            DnsQuery::AHost {
                hostname: "x".into(),
            },
            "app@bad",
            "",
        );
        match s.apply_addresses([sa4(10, 0, 0, 1)]) {
            Err(DiscoveryError::Configuration { reason }) => {
                assert!(reason.contains("app@bad"));
            }
            other => panic!("expected Configuration, got {other:?}"),
        }
    }

    #[test]
    fn duplicate_addresses_are_deduplicated() {
        let mut s = fresh();
        let u = s
            .apply_addresses([sa4(10, 0, 0, 1), sa4(10, 0, 0, 1)])
            .expect("config ok");
        assert_eq!(u.added, vec![nn("my-app@10.0.0.1")]);
    }

    #[test]
    fn suffix_is_appended_to_ip() {
        let mut s = DnsStrategy::new(
            DnsQuery::AHost {
                hostname: "x".into(),
            },
            "app",
            ".cluster",
        );
        let u = s.apply_addresses([sa4(10, 0, 0, 7)]).expect("config ok");
        // NodeName accepts ".cluster" after the IP because it has no '@'.
        assert_eq!(u.added, vec![nn("app@10.0.0.7.cluster")]);
    }

    /// IPv6 node names like `my-app@::1` are structurally valid: OTP's
    /// `is_node_name` (erts/emulator/beam/dist.c:802-812) only checks
    /// for exactly one `@` and does not inspect the host part, and
    /// `NodeName::parse` matches that contract. Reaching such a peer
    /// requires a non-default dist transport (`inet6_tcp_dist` or
    /// `inet_epmd_dist`); the default `inet_tcp_dist` calls
    /// `ipv4strict_address` on the host and rejects IPv6 literals at
    /// TCP setup (lib/kernel/src/inet_tcp_dist.erl:506-522). Brackets
    /// around the literal are not added because `is_node_name` would
    /// reject them.
    #[test]
    fn ipv6_node_names_are_structurally_valid() {
        let mut s = fresh();
        let v6 = SocketAddr::new(IpAddr::V6(Ipv6Addr::LOCALHOST), 0);
        let u = s.apply_addresses([v6]).expect("config ok");
        // ::1 stringifies to "::1"; node name "my-app@::1" has exactly one
        // @-separator so NodeName::parse accepts it.
        assert_eq!(u.added, vec![nn("my-app@::1")]);
    }

    #[test]
    fn default_poll_interval_is_ten_seconds() {
        let s = fresh();
        assert_eq!(s.poll_interval(), DEFAULT_POLL_INTERVAL);
    }

    #[test]
    fn with_poll_interval_overrides() {
        let s = fresh().with_poll_interval(Duration::from_secs(60));
        assert_eq!(s.poll_interval(), Duration::from_secs(60));
    }

    #[test]
    fn poll_surfaces_configuration_error_before_resolver_call() {
        // `poll()` runs `validate_config()` before invoking the system
        // resolver; an invalid prefix short-circuits with `Configuration`
        // and never issues a DNS query.
        let mut s = DnsStrategy::new(
            DnsQuery::AHost {
                hostname: "test.invalid".into(),
            },
            "app@bad",
            "",
        );
        match s.poll() {
            Err(DiscoveryError::Configuration { reason }) => {
                assert!(reason.contains("app@bad"));
            }
            other => panic!("expected Configuration, got {other:?}"),
        }
    }
}
