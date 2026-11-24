//! `EpmdLocalStrategy`: queries the local EPMD daemon for registered
//! nodes via `NAMES_REQ`.

use std::collections::HashSet;
use std::time::Duration;

use erly_epmd::blocking::{ConnectOptions, EpmdBlockingError, NamesResponse, names};
use erly_symbols::NodeName;

use crate::{DiscoveryError, DiscoveryStrategy, DiscoveryUpdate, NameDomain, diff_sets};

/// Default poll interval for [`EpmdLocalStrategy`].
const DEFAULT_POLL_INTERVAL: Duration = Duration::from_secs(5);

/// Queries the local EPMD daemon for currently-registered nodes.
///
/// Useful for single-host development and small deployments where every node
/// runs on the same EPMD host. Each `poll` opens a fresh TCP connection
/// (matching OTP's own behaviour: EPMD closes after `NAMES_RESP`).
///
/// `NAMES_RESP` carries name + port pairs, not name + host pairs. The host
/// portion of every produced [`NodeName`] therefore comes from the configured
/// host: preserved for longnames, or truncated before the first dot for
/// shortnames as OTP's `net_adm:uptodot/1` does. Callers surveying multiple
/// EPMD daemons instantiate one strategy per host and merge externally.
///
/// `steady` is always `false`: EPMD's registration set is inherently
/// dynamic.
#[derive(Debug)]
pub struct EpmdLocalStrategy {
    host: String,
    name_domain: NameDomain,
    poll_interval: Duration,
    known: HashSet<NodeName>,
    epmd_options: ConnectOptions,
}

impl EpmdLocalStrategy {
    /// Construct an EPMD-local strategy targeting `host`.
    ///
    /// `name_domain` must match the distribution mode of the nodes being
    /// discovered. Shortnames use only the portion of `host` before its first
    /// dot; longnames preserve the full host.
    ///
    /// Uses [`ConnectOptions::default`] (port 4369, family `Auto`, all
    /// timeouts 10 s). Use [`Self::with_epmd_options`] to customise.
    pub fn new(host: impl Into<String>, name_domain: NameDomain) -> Self {
        Self {
            host: host.into(),
            name_domain,
            poll_interval: DEFAULT_POLL_INTERVAL,
            known: HashSet::new(),
            epmd_options: ConnectOptions::default(),
        }
    }

    /// Override the EPMD port (default 4369, the standard EPMD port).
    pub fn with_port(mut self, port: u16) -> Self {
        self.epmd_options.port = port;
        self
    }

    /// Override the poll interval (default 5 seconds).
    pub fn with_poll_interval(mut self, interval: Duration) -> Self {
        self.poll_interval = interval;
        self
    }

    /// Replace the underlying EPMD connection options outright.
    pub fn with_epmd_options(mut self, options: ConnectOptions) -> Self {
        self.epmd_options = options;
        self
    }

    /// Apply a [`NamesResponse`] (already obtained from EPMD) and diff
    /// against the strategy's last-known set.
    ///
    /// Public so callers driving EPMD themselves (multi-host fan-out,
    /// custom timeouts) can reuse the diff logic without re-implementing it.
    ///
    /// Returns [`DiscoveryError::Configuration`] when `self.host` would
    /// cause every produced node name to fail to parse (empty host, host
    /// containing `@`, whitespace, etc.); individual EPMD entry names that
    /// fail to combine into a valid node name are silently dropped
    /// (see [`Self::poll`]).
    pub fn apply_names(
        &mut self,
        response: &NamesResponse,
    ) -> Result<DiscoveryUpdate, DiscoveryError> {
        self.validate_config()?;
        let node_host = self.node_host();
        let scratch_capacity = response
            .entries
            .iter()
            .map(|entry| entry.name.len())
            .max()
            .map_or(0, |name_len| name_len + 1 + node_host.len());
        let mut scratch = String::with_capacity(scratch_capacity);
        let current: HashSet<NodeName> = response
            .entries
            .iter()
            .filter_map(|entry| {
                scratch.clear();
                scratch.push_str(&entry.name);
                scratch.push('@');
                scratch.push_str(node_host);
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

    /// Probe whether `self.host` would compose into a parseable
    /// `NodeName` with a stub name part. Catches the "every entry fails
    /// silently" foot-gun (empty host, host with `@`, whitespace, etc.)
    /// up front rather than returning an empty diff. Per-entry failures
    /// from oddly-named EPMD registrations remain silent drops.
    fn validate_config(&self) -> Result<(), DiscoveryError> {
        NodeName::parse(&format!("probe@{}", self.node_host()))
            .map(|_| ())
            .map_err(|e| DiscoveryError::Configuration {
                reason: format!(
                    "EPMD host {:?} would produce invalid node names: {e}",
                    self.host
                ),
            })
    }

    fn node_host(&self) -> &str {
        match self.name_domain {
            NameDomain::Shortnames => self
                .host
                .split_once('.')
                .map_or(&self.host, |(host, _)| host),
            NameDomain::Longnames => &self.host,
        }
    }
}

impl DiscoveryStrategy for EpmdLocalStrategy {
    fn poll(&mut self) -> Result<DiscoveryUpdate, DiscoveryError> {
        self.validate_config()?;
        let response = names(&self.host, &self.epmd_options)
            .map_err(|source| map_epmd_error(&self.host, source))?;
        self.apply_names(&response)
    }

    fn poll_interval(&self) -> Duration {
        self.poll_interval
    }
}

/// Classify an [`EpmdBlockingError`] into the right [`DiscoveryError`]
/// variant.
///
/// Network-reach failures (DNS, connect, socket I/O, timeouts, peer close)
/// surface as [`DiscoveryError::Io`]; daemon-side and decode failures
/// (malformed reply, daemon rejection) surface as
/// [`DiscoveryError::Resolution`]: the source responded but the response
/// did not yield usable hostnames. The typed `EpmdBlockingError` is
/// preserved as the boxed `source` so callers can downcast for
/// fine-grained introspection.
fn map_epmd_error(host: &str, source: EpmdBlockingError) -> DiscoveryError {
    match source {
        // Resolution: the daemon responded but the reply was unusable as a
        // name resolution -- malformed payload, rejected registration, or a
        // mid-reply close that signals a protocol-shape break rather than a
        // transport failure. (Header-first reads on a port mismatch close
        // mid-reply by design; see erly-epmd-blocking::names().)
        EpmdBlockingError::Decode { .. }
        | EpmdBlockingError::RegistrationRejected { .. }
        | EpmdBlockingError::Closed {
            stage: erly_epmd::blocking::CloseStage::MidReply,
        } => DiscoveryError::Resolution {
            target: host.to_owned(),
            source: Box::new(source),
        },
        other => DiscoveryError::Io {
            source: Box::new(other),
            context: format!("EPMD NAMES_REQ to {host}"),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use erly_epmd::blocking::NamesEntry;
    use erly_net_kernel::NameDomain;

    fn nn(s: &str) -> NodeName {
        NodeName::parse(s).expect("valid node name")
    }

    fn entry(name: &str, port: u16) -> NamesEntry {
        NamesEntry {
            name: name.into(),
            port,
        }
    }

    fn resp(entries: Vec<NamesEntry>) -> NamesResponse {
        NamesResponse {
            epmd_port: 4369,
            entries,
        }
    }

    #[test]
    fn first_poll_reports_all_entries_as_added() {
        let mut s = EpmdLocalStrategy::new("box", NameDomain::Shortnames);
        let r = resp(vec![entry("alpha", 1), entry("beta", 2)]);
        let u = s.apply_names(&r).expect("config ok");
        assert!(!u.steady);
        let mut added = u.added.clone();
        added.sort();
        assert_eq!(added, vec![nn("alpha@box"), nn("beta@box")]);
        assert!(u.removed.is_empty());
    }

    #[test]
    fn shortnames_truncate_the_host_at_the_first_dot() {
        let mut s = EpmdLocalStrategy::new("box.example.test", NameDomain::Shortnames);
        let update = s
            .apply_names(&resp(vec![entry("alpha", 1)]))
            .expect("shortname configuration is valid");
        assert_eq!(update.added, vec![nn("alpha@box")]);
    }

    #[test]
    fn longnames_preserve_the_full_host() {
        let mut s = EpmdLocalStrategy::new("box.example.test", NameDomain::Longnames);
        let update = s
            .apply_names(&resp(vec![entry("alpha", 1)]))
            .expect("longname configuration is valid");
        assert_eq!(update.added, vec![nn("alpha@box.example.test")]);
    }

    #[test]
    fn second_poll_diffs_against_known_set() {
        let mut s = EpmdLocalStrategy::new("box", NameDomain::Shortnames);
        let _ = s
            .apply_names(&resp(vec![entry("alpha", 1), entry("beta", 2)]))
            .expect("config ok");
        // beta drops, gamma joins.
        let u = s
            .apply_names(&resp(vec![entry("alpha", 1), entry("gamma", 3)]))
            .expect("config ok");
        assert_eq!(u.added, vec![nn("gamma@box")]);
        assert_eq!(u.removed, vec![nn("beta@box")]);
        assert!(!u.steady);
    }

    #[test]
    fn unchanged_set_yields_empty_diff() {
        let mut s = EpmdLocalStrategy::new("box", NameDomain::Shortnames);
        let r = resp(vec![entry("alpha", 1)]);
        let _ = s.apply_names(&r).expect("config ok");
        let u = s.apply_names(&r).expect("config ok");
        assert!(u.added.is_empty());
        assert!(u.removed.is_empty());
    }

    #[test]
    fn empty_response_after_populated_drops_all() {
        let mut s = EpmdLocalStrategy::new("box", NameDomain::Shortnames);
        let _ = s
            .apply_names(&resp(vec![entry("alpha", 1), entry("beta", 2)]))
            .expect("config ok");
        let u = s.apply_names(&resp(vec![])).expect("config ok");
        assert!(u.added.is_empty());
        let mut removed = u.removed.clone();
        removed.sort();
        assert_eq!(removed, vec![nn("alpha@box"), nn("beta@box")]);
    }

    #[test]
    fn invalid_entry_name_is_skipped_not_fatal() {
        // A NamesEntry whose name contains '@' would make the combined
        // `name@host` ambiguous; NodeName::parse rejects it as BadAtCount.
        // The strategy drops such entries rather than failing the poll.
        let mut s = EpmdLocalStrategy::new("box", NameDomain::Shortnames);
        let u = s
            .apply_names(&resp(vec![entry("ok", 1), entry("bad@thing", 2)]))
            .expect("config ok");
        assert_eq!(u.added, vec![nn("ok@box")]);
    }

    #[test]
    fn empty_host_surfaces_configuration_error() {
        let mut s = EpmdLocalStrategy::new("", NameDomain::Shortnames);
        match s.apply_names(&resp(vec![entry("alpha", 1)])) {
            Err(DiscoveryError::Configuration { reason }) => {
                assert!(reason.contains("EPMD host"));
            }
            other => panic!("expected Configuration, got {other:?}"),
        }
    }

    #[test]
    fn host_containing_at_surfaces_configuration_error() {
        // self.host with '@' would compose into a node name with two
        // '@'s; NodeName::parse rejects it. Without validation every
        // entry would silently drop.
        let mut s = EpmdLocalStrategy::new("box@extra", NameDomain::Shortnames);
        match s.apply_names(&resp(vec![entry("alpha", 1)])) {
            Err(DiscoveryError::Configuration { reason }) => {
                assert!(reason.contains("box@extra"));
            }
            other => panic!("expected Configuration, got {other:?}"),
        }
    }

    #[test]
    fn decode_error_maps_to_resolution() {
        let source = EpmdBlockingError::Decode {
            source: erly_epmd::EpmdError::Truncated { needed: 4, got: 1 },
        };
        match map_epmd_error("box", source) {
            DiscoveryError::Resolution { target, .. } => assert_eq!(target, "box"),
            other => panic!("expected Resolution, got {other:?}"),
        }
    }

    #[test]
    fn registration_rejected_maps_to_resolution() {
        let source = EpmdBlockingError::RegistrationRejected { raw_result: 1 };
        match map_epmd_error("box", source) {
            DiscoveryError::Resolution { .. } => {}
            other => panic!("expected Resolution, got {other:?}"),
        }
    }

    #[test]
    fn mapped_error_preserves_typed_source_for_downcast() {
        let source = EpmdBlockingError::RegistrationRejected { raw_result: 7 };
        let err = map_epmd_error("box", source);
        // The boxed source on the variant must be downcastable back to
        // EpmdBlockingError so callers can read structured fields.
        let DiscoveryError::Resolution { source: boxed, .. } = err else {
            panic!("expected Resolution");
        };
        let typed = boxed
            .downcast_ref::<EpmdBlockingError>()
            .expect("source preserves typed EpmdBlockingError");
        assert!(matches!(
            typed,
            EpmdBlockingError::RegistrationRejected { raw_result: 7 }
        ));
    }

    #[test]
    fn read_error_maps_to_io() {
        let source = EpmdBlockingError::Read {
            source: std::io::Error::new(std::io::ErrorKind::ConnectionReset, "boom"),
        };
        match map_epmd_error("box", source) {
            DiscoveryError::Io { context, .. } => {
                assert!(context.contains("EPMD NAMES_REQ"));
                assert!(context.contains("box"));
            }
            other => panic!("expected Io, got {other:?}"),
        }
    }

    #[test]
    fn epmd_port_mismatch_maps_to_io() {
        // EpmdPortMismatch is a daemon-side cross-check failure but lands
        // in `map_epmd_error`'s catch-all (it is neither `Decode` nor
        // `RegistrationRejected`), so it surfaces as `Io`. Locks the
        // classification in case a future refactor moves it.
        let source = EpmdBlockingError::EpmdPortMismatch {
            got: 9999,
            expected: 4369,
        };
        match map_epmd_error("box", source) {
            DiscoveryError::Io { context, source } => {
                assert!(context.contains("EPMD NAMES_REQ"));
                assert!(context.contains("box"));
                let typed = source
                    .downcast_ref::<EpmdBlockingError>()
                    .expect("source preserves typed EpmdBlockingError");
                assert!(matches!(
                    typed,
                    EpmdBlockingError::EpmdPortMismatch {
                        got: 9999,
                        expected: 4369,
                    }
                ));
            }
            other => panic!("expected Io, got {other:?}"),
        }
    }

    #[test]
    fn poll_surfaces_configuration_error_before_epmd_call() {
        // `poll()` runs `validate_config()` before opening any TCP
        // connection; an invalid host short-circuits with `Configuration`
        // and never touches EPMD (so no listener fixture is needed).
        let mut s = EpmdLocalStrategy::new("", NameDomain::Shortnames);
        match s.poll() {
            Err(DiscoveryError::Configuration { reason }) => {
                assert!(reason.contains("EPMD host"));
            }
            other => panic!("expected Configuration, got {other:?}"),
        }
    }

    #[test]
    fn default_poll_interval_is_five_seconds() {
        let s = EpmdLocalStrategy::new("box", NameDomain::Shortnames);
        assert_eq!(s.poll_interval(), DEFAULT_POLL_INTERVAL);
    }

    #[test]
    fn with_poll_interval_overrides() {
        let s = EpmdLocalStrategy::new("box", NameDomain::Shortnames)
            .with_poll_interval(Duration::from_secs(30));
        assert_eq!(s.poll_interval(), Duration::from_secs(30));
    }
}
