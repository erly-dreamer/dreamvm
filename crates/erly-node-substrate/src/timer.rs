//! The substrate timer-op error.
//!
//! The two timer ops ([`NodeSubstrate::start_timer`] /
//! [`NodeSubstrate::cancel_timer`](crate::NodeSubstrate::cancel_timer)) are
//! **default-implemented** to report [`TimerError::Unsupported`], so a substrate
//! with no timer engine inherits them unchanged (errors-as-values at the
//! boundary -- a consumer that needs timers detects the unsupported case and
//! falls back rather than crashing). A substrate that *does* host a timer engine
//! (DREAM's per-scheduler wheel) overrides the two ops and surfaces its own
//! failures through [`TimerError::Substrate`].
//!
//! This two-arm shape is why the timer ops do not return the trait's
//! `Self::Error` directly, unlike the other fallible ops: a **default** method
//! cannot mint a `Self::Error` value generically (the associated type is opaque
//! to the trait), so the "unsupported" arm lives in this wrapper, which every
//! substrate's error type composes into for free. See
//! `docs/crates/erly-node-substrate.md` for the reasoning.

use std::error::Error;
use std::fmt;

/// The error type of the substrate timer ops, parameterised over the
/// substrate's own [`NodeSubstrate::Error`](crate::NodeSubstrate::Error).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TimerError<E> {
    /// The substrate has no timer engine: the two timer ops are unimplemented
    /// and inherit the trait's default. This is the value every existing
    /// (non-VM) substrate returns without any code change.
    Unsupported,
    /// The substrate hosts a timer engine, but the op failed -- e.g. the
    /// owner's home-scheduler queue is closed during node shutdown. Carries the
    /// substrate's own typed error.
    Substrate(E),
}

impl<E: fmt::Display> fmt::Display for TimerError<E> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            TimerError::Unsupported => {
                write!(f, "this substrate has no timer engine")
            }
            TimerError::Substrate(e) => write!(f, "substrate timer op failed: {e}"),
        }
    }
}

impl<E: Error + 'static> Error for TimerError<E> {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            TimerError::Unsupported => None,
            TimerError::Substrate(e) => Some(e),
        }
    }
}

impl<E> TimerError<E> {
    /// Whether this is the [`Unsupported`](TimerError::Unsupported) arm -- the
    /// signal a consumer probes for before falling back to a timer-free path.
    pub fn is_unsupported(&self) -> bool {
        matches!(self, TimerError::Unsupported)
    }
}
