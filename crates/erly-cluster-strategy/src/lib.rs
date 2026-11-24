//! Discover BEAM nodes to connect to by polling a pluggable strategy.
//!
//! A caller polls a [`DiscoveryStrategy`] and receives a typed diff
//! ([`DiscoveryUpdate`]) against the last poll: which nodes joined, which
//! left, and whether the membership is steady. The output is advisory; the
//! caller decides whether to act on it, typically by opening or closing
//! connections in a pool.
//!
//! ## Quick start
//!
//! ```
//! use erly_cluster_strategy::{DiscoveryStrategy, StaticStrategy};
//! use erly_symbols::NodeName;
//!
//! let nodes = vec![
//!     NodeName::parse("a@127.0.0.1").unwrap(),
//!     NodeName::parse("b@127.0.0.1").unwrap(),
//! ];
//! let mut strategy = StaticStrategy::new(nodes.clone());
//!
//! let first = strategy.poll().unwrap();
//! assert_eq!(first.added, nodes);
//! assert!(first.removed.is_empty());
//! assert!(first.steady);
//!
//! // After the first poll a static list reports steady with empty diffs.
//! let next = strategy.poll().unwrap();
//! assert!(next.is_empty());
//! ```
//!
//! ## Background
//!
//! A running BEAM node registers with EPMD (the Erlang Port Mapper Daemon),
//! which records the node names running on a host and the port each one
//! listens on. Two nodes find each other either by asking a shared EPMD
//! (same host) or through an external name service (a fixed list, DNS, a
//! service mesh). This crate abstracts that lookup behind one trait so a
//! driver can swap discovery sources without touching its connect logic.
//! The shape is inspired by Elixir's `libcluster`
//! (<https://github.com/bitwalker/libcluster>); the trait surface and the
//! typed diff are this crate's own, not a port.
//!
//! For a Rust reader: a strategy returns node names only. Opening an
//! actual distribution connection to a discovered node is the caller's
//! job (a connection-pool crate layered above this one).
//!
//! ## Main entry points
//!
//! - [`DiscoveryStrategy`] - the trait every source implements.
//! - [`DiscoveryUpdate`] - the added / removed / steady diff returned by
//!   each poll.
//! - [`StaticStrategy`] - a fixed node list from configuration. Deduplicates
//!   it in input order, emits the resulting list once, then reports steady.
//! - [`EpmdLocalStrategy`] - queries the local EPMD daemon's name list;
//!   [`NameDomain`] selects OTP shortname or longname host rendering.
//! - [`DnsStrategy`] - resolves `A` / `AAAA` records and builds node names
//!   from the returned IP addresses.
//! - [`CombinedStrategy`] - additive union of several strategies (static
//!   bootstrap plus dynamic discovery under one poll).
//!
//! ## Related crates
//!
//! - `erly-epmd-blocking` - the blocking EPMD client that
//!   [`EpmdLocalStrategy`] drives under the hood.
//! - `erly-net-kernel` - owns [`NameDomain`], the shortnames / longnames
//!   distinction shared with `net_kernel`.
//! - `erly-symbols` - the [`erly_symbols::NodeName`] type every strategy
//!   produces.
//!
//! ## Runtime stance and limitations
//!
//! Runtime-neutral at the trait level: a strategy owns its I/O model.
//! [`StaticStrategy`] and [`CombinedStrategy`] perform no I/O.
//! [`EpmdLocalStrategy`] and [`DnsStrategy`] use blocking `std::net` (one
//! fresh connection or system-resolver lookup per poll). There are no
//! feature flags and no async runtime dependency; run a strategy on a
//! dedicated thread or wrap it in `spawn_blocking` if you poll it from an
//! async runtime.
//!
//! This crate discovers node names. It does not open distribution
//! connections, verify a node is alive, or own a connection pool.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

use std::collections::HashSet;
use std::error::Error as StdError;
use std::fmt;
use std::time::Duration;

pub use erly_epmd::blocking::ConnectOptions as EpmdConnectOptions;
// `NamesResponse` is what `EpmdLocalStrategy::apply_names` takes, and
// `NodeName` is the unit every strategy discovers -- both are spelled by
// any caller of this crate.
pub use erly_epmd::blocking::NamesResponse;
pub use erly_net_kernel::NameDomain;
pub use erly_symbols::NodeName;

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
/// `Sync`. Callers needing concurrent polling wrap in a `Mutex` themselves.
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
/// `DiscoveryUpdate { added: vec![], removed: vec![], steady }`, not an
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
    /// external signal (SIGHUP, config reload, caller command); a strategy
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
/// different error types (`erly_epmd::blocking::EpmdBlockingError`,
/// `std::io::Error`, custom-strategy errors). Callers wanting to
/// introspect downcast via `Error::source()`; the typed value is
/// preserved end-to-end.
pub type DiscoverySource = Box<dyn StdError + Send + Sync + 'static>;

/// Errors a discovery strategy can return.
///
/// Variants are intentionally coarse: a discovery error is advisory in the
/// same sense the success path is, and callers typically log and retry on
/// the next poll interval. Fine-grained error introspection lives in the
/// underlying crates and is preserved via `source`; callers can
/// downcast `Error::source()` to the concrete backend type (e.g.
/// [`erly_epmd::blocking::EpmdBlockingError`]).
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
