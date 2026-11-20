//! Exit reasons and errors shared by every Rust process context's links,
//! monitors, exit signals, and timers.

use dreamvm_nif::core_codec::{CoreEncodeError, OwnedTerm};
use erly_symbols::{Atom, Pid, Ref};

/// A process exit reason: an [`OwnedTerm`], or an atom given as [`Atom`] or text.
pub trait IntoStopReason {
    /// The reason as a term.
    fn into_stop_reason(self) -> OwnedTerm;
}

impl IntoStopReason for OwnedTerm {
    fn into_stop_reason(self) -> OwnedTerm {
        self
    }
}

impl IntoStopReason for Atom {
    fn into_stop_reason(self) -> OwnedTerm {
        OwnedTerm::from_atom(self)
    }
}

impl IntoStopReason for &Atom {
    fn into_stop_reason(self) -> OwnedTerm {
        OwnedTerm::from_atom(self.clone())
    }
}

/// The atom named `self`.
///
/// # Panics
///
/// Panics when `self` is longer than an atom allows, like [`Atom::known`].
impl IntoStopReason for &str {
    fn into_stop_reason(self) -> OwnedTerm {
        OwnedTerm::from_atom(Atom::known(self))
    }
}

impl IntoStopReason for String {
    fn into_stop_reason(self) -> OwnedTerm {
        self.as_str().into_stop_reason()
    }
}

/// Why a link, monitor, exit, or timer operation failed.
#[derive(Debug, thiserror::Error)]
pub enum ProcessEffectError {
    /// The VM has stopped.
    #[error("VM is stopped")]
    VmStopped,
    /// `link/1` to a process that does not exist, from a process that does
    /// not trap exits (OTP raises `noproc`).
    #[error("process {pid} does not exist")]
    NoProcess {
        /// The missing process.
        pid: Pid,
    },
    /// The process is on another node and this VM has no distribution.
    #[error("{pid} is on another node")]
    RemoteUnsupported {
        /// The remote process.
        pid: Pid,
    },
    /// The timer reference was not created by this VM.
    #[error("timer {0:?} does not belong to this VM")]
    ForeignTimer(Ref),
    /// The timer message or exit reason could not be encoded.
    #[error("encode error: {0}")]
    Encode(#[source] CoreEncodeError),
}
