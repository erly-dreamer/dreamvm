//! Exit reasons, monitors, and errors shared by every Rust process context's
//! links, monitors, exit signals, and timers.

use dreamvm_core_word::RawWord;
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
    /// The target handle belongs to a different VM instance.
    #[error("process {pid} belongs to a different VM")]
    ForeignProcessHandle {
        /// The foreign process's PID.
        pid: Pid,
    },
    /// The host could not start the timer worker thread.
    #[error("timer worker thread failed to start: {0}")]
    TimerWorkerSpawn(String),
    /// The timer message or exit reason could not be encoded.
    #[error("encode error: {0}")]
    Encode(#[source] CoreEncodeError),
}

/// A monitor from a process context's `monitor`.
///
/// Its [`reference`](Self::reference) is the `Ref` in the
/// `{'DOWN', Ref, process, Pid, Reason}` message the process receives.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ProcessMonitor {
    reference: Ref,
    target: Pid,
    id: u64,
    target_raw: RawWord,
}

impl ProcessMonitor {
    /// A monitor of `target` (`target_raw` on this VM) under kernel reference `id`.
    #[doc(hidden)]
    #[must_use]
    pub const fn new(reference: Ref, target: Pid, id: u64, target_raw: RawWord) -> Self {
        Self {
            reference,
            target,
            id,
            target_raw,
        }
    }

    /// The monitor reference.
    #[must_use]
    pub const fn reference(&self) -> &Ref {
        &self.reference
    }

    /// The monitored process.
    #[must_use]
    pub const fn target(&self) -> &Pid {
        &self.target
    }

    /// The kernel reference id behind [`Self::reference`].
    #[doc(hidden)]
    #[must_use]
    pub const fn id(&self) -> u64 {
        self.id
    }

    /// The monitored process's pid word on this VM.
    #[doc(hidden)]
    #[must_use]
    pub const fn target_raw(&self) -> RawWord {
        self.target_raw
    }
}
