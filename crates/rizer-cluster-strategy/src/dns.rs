//! `DnsStrategy` -- resolves a hostname's A / AAAA records via the system
//! resolver and constructs node names from the returned IP addresses.

use std::collections::HashSet;
use std::net::{SocketAddr, ToSocketAddrs};
use std::time::Duration;

use rizer_symbols::NodeName;

use crate::{DiscoveryError, DiscoveryStrategy, DiscoveryUpdate, diff_sets};

/// Default poll interval for [`DnsStrategy`].
const DEFAULT_POLL_INTERVAL: Duration = Duration::from_secs(10);

/// Resolves a hostname's `A` / `AAAA` records and constructs node names
/// from the returned IP addresses plus a configured suffix.
///
/// Useful for Kubernetes headless-Service deployments where the cluster
/// membership is whatever pods currently resolve under a stable DNS name.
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
    /// Public so consumers driving resolution themselves (custom resolver,
    /// SRV polyfill, test harness) can reuse the diff logic without
    /// re-implementing it.
    pub fn apply_addresses<I>(&mut self, addresses: I) -> DiscoveryUpdate
    where
        I: IntoIterator<Item = SocketAddr>,
    {
        let current: HashSet<NodeName> = addresses
            .into_iter()
            .filter_map(|addr| {
                let host = format!("{}{}", addr.ip(), self.suffix);
                NodeName::parse(&format!("{}@{}", self.node_name_prefix, host)).ok()
            })
            .collect();
        let (added, removed) = diff_sets(&mut self.known, current);
        DiscoveryUpdate {
            added,
            removed,
            steady: false,
        }
    }
}

impl DiscoveryStrategy for DnsStrategy {
    fn poll(&mut self) -> Result<DiscoveryUpdate, DiscoveryError> {
        let DnsQuery::AHost { hostname } = &self.query;
        // Port is irrelevant; the resolver requires `host:port` form. The
        // resolver returns SocketAddrs but we only care about the IPs.
        let lookup = (hostname.as_str(), 0u16).to_socket_addrs().map_err(|e| {
            DiscoveryError::Resolution {
                target: hostname.clone(),
                source: Box::new(e),
            }
        })?;
        Ok(self.apply_addresses(lookup))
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
        let u = s.apply_addresses([sa4(10, 0, 0, 1), sa4(10, 0, 0, 2)]);
        assert!(!u.steady);
        let mut added = u.added.clone();
        added.sort();
        assert_eq!(added, vec![nn("my-app@10.0.0.1"), nn("my-app@10.0.0.2")]);
        assert!(u.removed.is_empty());
    }

    #[test]
    fn second_poll_diffs_against_known_set() {
        let mut s = fresh();
        let _ = s.apply_addresses([sa4(10, 0, 0, 1), sa4(10, 0, 0, 2)]);
        let u = s.apply_addresses([sa4(10, 0, 0, 1), sa4(10, 0, 0, 3)]);
        assert_eq!(u.added, vec![nn("my-app@10.0.0.3")]);
        assert_eq!(u.removed, vec![nn("my-app@10.0.0.2")]);
    }

    #[test]
    fn unchanged_set_yields_empty_diff() {
        let mut s = fresh();
        let addrs = [sa4(10, 0, 0, 1)];
        let _ = s.apply_addresses(addrs);
        let u = s.apply_addresses(addrs);
        assert!(u.is_empty());
    }

    #[test]
    fn invalid_combined_name_is_skipped_not_fatal() {
        // A suffix that injects '@' would make the combined `prefix@host`
        // ambiguous; NodeName::parse rejects it as BadAtCount. The strategy
        // drops such entries rather than failing the entire poll.
        let mut s = DnsStrategy::new(
            DnsQuery::AHost {
                hostname: "x".into(),
            },
            "app",
            "@junk", // suffix carries a stray '@'
        );
        let u = s.apply_addresses([sa4(10, 0, 0, 1)]);
        assert!(u.added.is_empty());
        assert!(u.removed.is_empty());
    }

    #[test]
    fn duplicate_addresses_are_deduplicated() {
        let mut s = fresh();
        let u = s.apply_addresses([sa4(10, 0, 0, 1), sa4(10, 0, 0, 1)]);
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
        let u = s.apply_addresses([sa4(10, 0, 0, 7)]);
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
        let u = s.apply_addresses([v6]);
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
}
