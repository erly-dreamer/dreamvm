//! Typed process effects shared by native process homes.

use dreamvm_term::Ref;

use crate::ReplyScopeError;

/// A monitor established by a native process.
///
/// The wrapper distinguishes lifecycle monitor handles from unrelated refs
/// while remaining directly comparable with the ref carried by
/// [`Delivery::Down`](crate::Delivery::Down). It retains the reference's VM
/// provenance; `demonitor` still decides ownership from the calling process's
/// monitor set, so a handle from another process remains an idempotent no-op.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ProcessMonitor(Ref);

impl ProcessMonitor {
    /// Wrap the monitor ref minted by the runtime.
    #[doc(hidden)]
    pub fn new(reference: Ref) -> Self {
        Self(reference)
    }

    /// The ref carried by the matching `Delivery::Down`.
    pub fn reference(&self) -> &Ref {
        &self.0
    }

    /// Consume the handle and return its ref.
    #[doc(hidden)]
    pub fn into_inner(self) -> Ref {
        self.0
    }
}

impl AsRef<Ref> for ProcessMonitor {
    fn as_ref(&self) -> &Ref {
        self.reference()
    }
}

/// Why a native process messaging or lifecycle effect could not be applied.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProcessEffectError {
    /// The calling process no longer exists in the runtime.
    ProcessGone,
    /// The target process did not exist when the effect was applied.
    NoProcess,
    /// This runtime cannot route the effect to a remote process.
    RemoteUnsupported,
    /// This runtime does not provide OS-signal delivery to native processes.
    SignalUnsupported,
    /// The destination needs a BEAM callback that process homes cannot run yet.
    UnroutableDestination,
    /// The VM stopped before applying the queued effect.
    VmStopped,
    /// Selected construction or publication failed after an acknowledged
    /// effect entered its scheduler-owned transaction.
    ///
    /// Enqueue-only native sends and replies do not report a later failure
    /// through this value. Once their source enters the scheduler FIFO, a
    /// construction or publication failure becomes the source process's
    /// terminal instead. Acknowledged effects, including direct exit, may
    /// still return this error before their effect becomes visible.
    #[cfg(feature = "term-heap-kernel-migration")]
    EncodingUnavailable,
    /// The reply capability did not originate in this VM.
    ReplyScope(ReplyScopeError),
}

impl std::fmt::Display for ProcessEffectError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ProcessGone => f.write_str("the calling process no longer exists"),
            Self::NoProcess => f.write_str("the target process does not exist"),
            Self::RemoteUnsupported => {
                f.write_str("this runtime cannot route remote process lifecycle effects")
            }
            Self::SignalUnsupported => {
                f.write_str("this runtime does not provide native OS-signal delivery")
            }
            Self::UnroutableDestination => {
                f.write_str("destination requires a BEAM resolver callback")
            }
            Self::VmStopped => f.write_str("the VM stopped before applying the effect"),
            #[cfg(feature = "term-heap-kernel-migration")]
            Self::EncodingUnavailable => {
                f.write_str("selected effect construction or publication failed")
            }
            Self::ReplyScope(error) => error.fmt(f),
        }
    }
}

impl std::error::Error for ProcessEffectError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::ReplyScope(error) => Some(error),
            _ => None,
        }
    }
}
