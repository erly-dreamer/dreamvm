//! Final Port trace publication retains the original arrival source and acknowledgement.

use dreamvm_process::{SelectedTraceChangeRequest, Signal};
use dreamvm_term::{Pid, VmIdentityDomain};

/// One original boxed trace request transferred before its serialized probe and enabled callback.
/// Its original acknowledgement returns only the actual Home publication outcome.
#[doc(hidden)]
pub struct SelectedPortTraceMutation {
    /// Original VM domain qualified before withdrawing the caller's arrival slot.
    pub domain: VmIdentityDomain,
    /// Original caller service actor, separate from the canonical Port subject.
    pub actor: Pid,
    source: Option<Box<Signal>>,
}

impl std::fmt::Debug for SelectedPortTraceMutation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SelectedPortTraceMutation")
            .field("actor", &self.actor)
            .field("retained", &self.source.is_some())
            .finish_non_exhaustive()
    }
}

impl SelectedPortTraceMutation {
    /// Retain the original box without allocating or copying the request.
    ///
    /// # Panics
    /// Panics if the original actor belongs to another VM or the source is not
    /// the admitted selected trace request.
    pub fn new(domain: VmIdentityDomain, actor: Pid, source: Box<Signal>) -> Self {
        assert!(
            actor.local_parts(&domain).is_some(),
            "original service actor requires its exact VM"
        );
        assert!(matches!(&*source, Signal::SelectedTraceChange { .. }));
        Self {
            domain,
            actor,
            source: Some(source),
        }
    }

    /// Advance only the same original request at its Home FIFO head.
    ///
    /// # Panics
    /// Panics if the original source has already been withdrawn.
    pub fn request_mut(&mut self) -> &mut SelectedTraceChangeRequest {
        let Signal::SelectedTraceChange { request } =
            &mut **self.source.as_mut().expect("one original arrival")
        else {
            unreachable!("constructor qualifies the original trace signal");
        };
        request
    }

    /// Recover the exact original box when ingress refuses before acceptance.
    ///
    /// # Panics
    /// Panics if the original source has already been withdrawn.
    pub fn into_source(mut self) -> Box<Signal> {
        self.source.take().expect("one original arrival source")
    }

    /// Withdraw the same completed request for independent offloan retirement.
    ///
    /// # Panics
    /// Panics if the original source has already been withdrawn.
    pub fn into_request(mut self) -> SelectedTraceChangeRequest {
        let Signal::SelectedTraceChange { request } =
            *self.source.take().expect("one original arrival source")
        else {
            unreachable!("constructor qualifies the original trace signal");
        };
        request
    }
}

impl Drop for SelectedPortTraceMutation {
    fn drop(&mut self) {
        let Some(source) = self.source.take() else {
            return;
        };
        let Signal::SelectedTraceChange { request } = *source else {
            unreachable!("constructor qualifies the original trace signal");
        };
        if let Err(incident) = request.retire() {
            if std::thread::panicking() {
                if let Err(secondary) =
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(incident)))
                {
                    std::mem::forget(secondary);
                }
            } else {
                std::panic::resume_unwind(incident);
            }
        }
    }
}
