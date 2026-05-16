//! `EpmdLocalStrategy` -- queries the local EPMD daemon for registered
//! nodes via `NAMES_REQ`.

use std::collections::HashSet;
use std::time::Duration;

use rizer_epmd_blocking::{ConnectOptions, EpmdBlockingError, NamesResponse, names};
use rizer_symbols::NodeName;

use crate::{DiscoveryError, DiscoveryStrategy, DiscoveryUpdate, diff_sets};

/// Default poll interval for [`EpmdLocalStrategy`].
const DEFAULT_POLL_INTERVAL: Duration = Duration::from_secs(5);

/// Queries the local EPMD daemon for currently-registered nodes.
///
/// Useful for single-host development and small deployments where every node
/// runs on the same EPMD host. Each `poll` opens a fresh TCP connection
/// (matching OTP's own behaviour: EPMD closes after `NAMES_RESP`).
///
/// The host portion of every produced [`NodeName`] is the configured host,
/// not a per-entry value -- an EPMD daemon answers for exactly one host (its
/// own); `NAMES_RESP` carries name + port pairs, not name + host pairs.
/// Consumers surveying multiple EPMD daemons instantiate one strategy per
/// host and merge externally.
///
/// `steady` is always `false`: EPMD's registration set is inherently
/// dynamic.
#[derive(Debug)]
pub struct EpmdLocalStrategy {
    host: String,
    poll_interval: Duration,
    known: HashSet<NodeName>,
    epmd_options: ConnectOptions,
}

impl EpmdLocalStrategy {
    /// Construct an EPMD-local strategy targeting `host`.
    ///
    /// Uses [`ConnectOptions::default`] (port 4369, family `Auto`, all
    /// timeouts 10 s). Use [`Self::with_epmd_options`] to customise.
    pub fn new(host: impl Into<String>) -> Self {
        Self {
            host: host.into(),
            poll_interval: DEFAULT_POLL_INTERVAL,
            known: HashSet::new(),
            epmd_options: ConnectOptions::default(),
        }
    }

    /// Override the EPMD port (default 4369 per `erl_epmd.erl:47`).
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
    /// Public so consumers driving EPMD themselves (multi-host fan-out,
    /// custom timeouts) can reuse the diff logic without re-implementing it.
    pub fn apply_names(&mut self, response: &NamesResponse) -> DiscoveryUpdate {
        let current: HashSet<NodeName> = response
            .entries
            .iter()
            .filter_map(|entry| NodeName::parse(&format!("{}@{}", entry.name, self.host)).ok())
            .collect();
        let (added, removed) = diff_sets(&mut self.known, current);
        DiscoveryUpdate {
            added,
            removed,
            steady: false,
        }
    }
}

impl DiscoveryStrategy for EpmdLocalStrategy {
    fn poll(&mut self) -> Result<DiscoveryUpdate, DiscoveryError> {
        let response = names(&self.host, &self.epmd_options)
            .map_err(|source| map_epmd_error(&self.host, source))?;
        Ok(self.apply_names(&response))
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
/// [`DiscoveryError::Resolution`] -- the source responded but the response
/// did not yield usable hostnames. The typed `EpmdBlockingError` is
/// preserved as the boxed `source` so consumers can downcast for
/// fine-grained introspection.
fn map_epmd_error(host: &str, source: EpmdBlockingError) -> DiscoveryError {
    match source {
        EpmdBlockingError::Decode { .. } | EpmdBlockingError::RegistrationRejected { .. } => {
            DiscoveryError::Resolution {
                target: host.to_owned(),
                source: Box::new(source),
            }
        }
        other => DiscoveryError::Io {
            source: Box::new(other),
            context: format!("EPMD NAMES_REQ to {host}"),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rizer_epmd_blocking::NamesEntry;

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
        let mut s = EpmdLocalStrategy::new("box");
        let r = resp(vec![entry("alpha", 1), entry("beta", 2)]);
        let u = s.apply_names(&r);
        assert!(!u.steady);
        let mut added = u.added.clone();
        added.sort_by(|a, b| a.as_str().cmp(b.as_str()));
        assert_eq!(added, vec![nn("alpha@box"), nn("beta@box")]);
        assert!(u.removed.is_empty());
    }

    #[test]
    fn second_poll_diffs_against_known_set() {
        let mut s = EpmdLocalStrategy::new("box");
        let _ = s.apply_names(&resp(vec![entry("alpha", 1), entry("beta", 2)]));
        // beta drops, gamma joins.
        let u = s.apply_names(&resp(vec![entry("alpha", 1), entry("gamma", 3)]));
        assert_eq!(u.added, vec![nn("gamma@box")]);
        assert_eq!(u.removed, vec![nn("beta@box")]);
        assert!(!u.steady);
    }

    #[test]
    fn unchanged_set_yields_empty_diff() {
        let mut s = EpmdLocalStrategy::new("box");
        let r = resp(vec![entry("alpha", 1)]);
        let _ = s.apply_names(&r);
        let u = s.apply_names(&r);
        assert!(u.added.is_empty());
        assert!(u.removed.is_empty());
    }

    #[test]
    fn empty_response_after_populated_drops_all() {
        let mut s = EpmdLocalStrategy::new("box");
        let _ = s.apply_names(&resp(vec![entry("alpha", 1), entry("beta", 2)]));
        let u = s.apply_names(&resp(vec![]));
        assert!(u.added.is_empty());
        let mut removed = u.removed.clone();
        removed.sort_by(|a, b| a.as_str().cmp(b.as_str()));
        assert_eq!(removed, vec![nn("alpha@box"), nn("beta@box")]);
    }

    #[test]
    fn invalid_entry_name_is_skipped_not_fatal() {
        // A NamesEntry whose name contains '@' would make the combined
        // `name@host` ambiguous; NodeName::parse rejects it as BadAtCount.
        // The strategy drops such entries rather than failing the poll.
        let mut s = EpmdLocalStrategy::new("box");
        let u = s.apply_names(&resp(vec![entry("ok", 1), entry("bad@thing", 2)]));
        assert_eq!(u.added, vec![nn("ok@box")]);
    }

    #[test]
    fn decode_error_maps_to_resolution() {
        let source = EpmdBlockingError::Decode {
            source: rizer_epmd::EpmdError::Truncated { needed: 4, got: 1 },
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
        // EpmdBlockingError so consumers can read structured fields.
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
    fn default_poll_interval_is_five_seconds() {
        let s = EpmdLocalStrategy::new("box");
        assert_eq!(s.poll_interval(), DEFAULT_POLL_INTERVAL);
    }

    #[test]
    fn with_poll_interval_overrides() {
        let s = EpmdLocalStrategy::new("box").with_poll_interval(Duration::from_secs(30));
        assert_eq!(s.poll_interval(), Duration::from_secs(30));
    }
}
