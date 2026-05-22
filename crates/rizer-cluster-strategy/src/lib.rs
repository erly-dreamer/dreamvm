//! Swappable cluster-discovery strategies.
//!
//! A consumer driving cluster connectivity asks "what nodes should I be
//! talking to right now?" by polling a [`DiscoveryStrategy`]; the trait
//! yields a typed diff ([`DiscoveryUpdate`]) against the last poll. The
//! output is advisory: the consumer decides whether to act on it
//! (typically by feeding the diff to a connection-pool crate).
//!
//! Reference implementations:
//!
//! - [`StaticStrategy`]: fixed list from configuration.
//! - [`EpmdLocalStrategy`]: queries the local EPMD daemon's `NAMES_REQ`.
//! - [`DnsStrategy`]: resolves `A` / `AAAA` records via the system resolver.
//! - [`CombinedStrategy`]: additive union of several strategies (static
//!   bootstrap + dynamic discovery under one poll surface).
//!
//! Design philosophy is inspired by Elixir's `libcluster`
//! (<https://github.com/bitwalker/libcluster>); the surface is this crate's
//! own choice rather than a byte-for-byte port.
//!
//! See `docs/crates/rizer-cluster-strategy.md` for scope, trust model, and
//! open questions. Layer 6 per `crates/xtask/src/main.rs::layer_map`.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

use std::collections::HashSet;
use std::error::Error as StdError;
use std::fmt;
use std::time::Duration;

use rizer_symbols::NodeName;

pub use rizer_epmd_blocking::ConnectOptions as EpmdConnectOptions;

mod combined;
mod dns;
mod epmd_local;
mod static_strategy;

pub use combined::CombinedStrategy;
pub use dns::{DnsQuery, DnsStrategy};
pub use epmd_local::EpmdLocalStrategy;
pub use static_strategy::StaticStrategy;

// ---------------------------------------------------------------------------
// Trait
// ---------------------------------------------------------------------------

/// Pluggable cluster-discovery source.
///
/// A strategy is polled by a single driver at a time; it does not need to be
/// `Sync`. Consumers needing concurrent polling wrap in a `Mutex` themselves.
pub trait DiscoveryStrategy: Send + 'static {
    /// Poll the strategy for cluster membership updates.
    ///
    /// Should return quickly; long-running discovery (DNS lookups, EPMD round
    /// trips) is the strategy's responsibility to bound internally via its
    /// configured timeouts.
    fn poll(&mut self) -> Result<DiscoveryUpdate, DiscoveryError>;

    /// Recommended interval between polls.
    ///
    /// Strategies pick what makes sense for the underlying source:
    /// [`StaticStrategy`] returns [`Duration::MAX`] after the first poll;
    /// [`EpmdLocalStrategy`] defaults to a few seconds;
    /// [`DnsStrategy`] defaults to TTL-aligned tens of seconds.
    fn poll_interval(&self) -> Duration;
}

// ---------------------------------------------------------------------------
// DiscoveryUpdate
// ---------------------------------------------------------------------------

/// Typed diff against the previous poll.
///
/// A strategy that has nothing to report returns
/// `DiscoveryUpdate { added: vec![], removed: vec![], steady }` -- not an
/// error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscoveryUpdate {
    /// Nodes present in this poll that were absent in the previous poll.
    pub added: Vec<NodeName>,
    /// Nodes absent in this poll that were present in the previous poll.
    pub removed: Vec<NodeName>,
    /// Advisory: the strategy reports membership it does not expect to
    /// change without external configuration.
    ///
    /// [`StaticStrategy`] flips this on after its first poll;
    /// [`EpmdLocalStrategy`] and [`DnsStrategy`] always leave it `false`.
    /// Drivers honouring `steady` should reset their polling cadence on any
    /// external signal (SIGHUP, config reload, consumer command); a strategy
    /// that reports `steady = true` is *not* permanently quiescent.
    pub steady: bool,
}

impl DiscoveryUpdate {
    /// `true` when neither side of the diff carries entries.
    pub fn is_empty(&self) -> bool {
        self.added.is_empty() && self.removed.is_empty()
    }
}

// ---------------------------------------------------------------------------
// DiscoveryError
// ---------------------------------------------------------------------------

/// Type-erased source error preserved on `DiscoveryError` variants.
///
/// Boxed so the variant remains the same shape across backends with
/// different error types (`rizer_epmd_blocking::EpmdBlockingError`,
/// `std::io::Error`, custom-strategy errors). Consumers wanting to
/// introspect downcast via `Error::source()`; the typed value is
/// preserved end-to-end.
pub type DiscoverySource = Box<dyn StdError + Send + Sync + 'static>;

/// Errors a discovery strategy can return.
///
/// Variants are intentionally coarse: a discovery error is advisory in the
/// same sense the success path is, and consumers typically log and retry on
/// the next poll interval. Fine-grained error introspection lives in the
/// underlying crates and is preserved via `source` -- callers can
/// downcast `Error::source()` to the concrete backend type (e.g.
/// [`rizer_epmd_blocking::EpmdBlockingError`]).
#[derive(Debug)]
pub enum DiscoveryError {
    /// I/O failure reaching the underlying source.
    Io {
        /// Underlying typed error.
        source: DiscoverySource,
        /// What was being attempted when the error occurred.
        context: String,
    },
    /// The source responded but the response did not yield usable hostnames.
    Resolution {
        /// What was being resolved (hostname, EPMD target, ...).
        target: String,
        /// Underlying typed error.
        source: DiscoverySource,
    },
    /// The strategy is misconfigured.
    ///
    /// Programmer or configuration error rather than runtime failure (empty
    /// static list configured to require non-empty, suffix produces invalid
    /// node names, requested feature not built at v0.1).
    Configuration {
        /// Human-readable reason.
        reason: String,
    },
}

impl fmt::Display for DiscoveryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io { source, context } => {
                write!(f, "discovery I/O error ({context}): {source}")
            }
            Self::Resolution { target, source } => {
                write!(f, "discovery resolution failed for {target:?}: {source}")
            }
            Self::Configuration { reason } => {
                write!(f, "discovery strategy misconfigured: {reason}")
            }
        }
    }
}

impl StdError for DiscoveryError {
    fn source(&self) -> Option<&(dyn StdError + 'static)> {
        match self {
            Self::Io { source, .. } => Some(source.as_ref()),
            Self::Resolution { source, .. } => Some(source.as_ref()),
            Self::Configuration { .. } => None,
        }
    }
}

// ---------------------------------------------------------------------------
// Shared diff helper
// ---------------------------------------------------------------------------

/// Diff `current` against `known`, returning the typed `(added, removed)`
/// pair as `Vec`s in sorted order.
///
/// `known` is replaced with `current` so the next call sees the new
/// baseline.
pub(crate) fn diff_sets(
    known: &mut HashSet<NodeName>,
    current: HashSet<NodeName>,
) -> (Vec<NodeName>, Vec<NodeName>) {
    let mut added: Vec<NodeName> = current.difference(known).cloned().collect();
    let mut removed: Vec<NodeName> = known.difference(&current).cloned().collect();
    added.sort();
    removed.sort();
    *known = current;
    (added, removed)
}
