//! Scheduler-owned file-device service context, receive settlement and driver trait.

use crate::process_kernel::*;

/// Scheduler-owned operations for the nonresident file-device driver.
///
/// This context deliberately exposes no process-table handle and no resident
/// execution-owner operation. The file-device bridge may publish the mailbox
/// for an already reserved device PID, classify whether that mailbox remains
/// resident, and consume its messages with native receive semantics.
///
/// It names an owner rather than a table. The bridge needs both halves --
/// spawn defaults and VM identity are resident-independent state, while
/// seating a mailbox and consuming its messages is resident work -- and its
/// owner's [`ResidentOps`] binding is the one value that carries the pair. The
/// binding is made once by the driving kernel, because the service is
/// nonresident: it owns no process and drives no slice, so it never has a
/// current resident.
#[cfg(feature = "beam")]
#[doc(hidden)]
pub struct FileDeviceServiceContext<'a, 'scope> {
    pub(crate) state: &'a mut ProcessState,

    pub(crate) residents: &'a mut ResidentStore,

    pub(crate) work_performed: usize,

    pub(crate) _scope: std::marker::PhantomData<&'scope mut ()>,
}

/// Why a selected file-device mailbox source remains installed for retry.
#[cfg(feature = "beam")]
#[derive(Debug)]
#[doc(hidden)]
pub enum SelectedFileDeviceMailboxTakeFailure {
    /// The resident Store could not lend the exact device owner this pass.
    AuthorityUnavailable,
    /// The message and its optional live trace label could not detach together.
    Source(dreamvm_process::ResidentNativeMailboxTakeFailure),
}

/// One selected file-device receive event retained before host dispatch.
#[cfg(feature = "beam")]
#[doc(hidden)]
pub struct SelectedFileDeviceReceiveSettlement {
    pub(crate) receiver: DreamPid,
    pub(crate) state: SelectedFileDeviceReceiveSettlementState,
}

#[cfg(feature = "beam")]
pub(crate) enum SelectedFileDeviceReceiveSettlementState {
    Native {
        message: OwnedTerm,
        token: dreamvm_process::OwnedSeqTraceToken,
    },
    Recipe {
        tracer: DreamPid,
        recipe: dreamvm_process::ResidentSeqTraceReceiveRecipe,
    },
}

#[cfg(feature = "beam")]
impl SelectedFileDeviceReceiveSettlement {
    /// Retain the immutable receive roles without exposing a resident word.
    #[doc(hidden)]
    #[must_use]
    pub fn new(
        receiver: DreamPid,
        message: OwnedTerm,
        token: dreamvm_process::OwnedSeqTraceToken,
    ) -> Self {
        Self {
            receiver,
            state: SelectedFileDeviceReceiveSettlementState::Native { message, token },
        }
    }
}

#[cfg(feature = "beam")]
impl FileDeviceServiceContext<'_, '_> {
    /// Publish one reserved file-device mailbox before its host returns the PID.
    ///
    /// Returns `false` only when the supposedly fresh PID is already resident.
    /// The rejected reservation is consumed without changing the existing
    /// resident.
    ///
    /// The process record is built by the owner, not here: the spawn defaults
    /// and identity domain it needs live in the owner's resident-independent
    /// half, which this context deliberately cannot reach around.
    pub fn publish_reserved_mailbox(
        &mut self,
        pid: &DreamPid,
        reservation: dreamvm_process::FreshPidReservation,
    ) -> bool {
        {
            self.residents
                .publish_runtime_mailbox(self.state, pid, reservation)
        }
    }

    /// Classify one selected file-device mailbox without lending raw authority.
    ///
    /// # Errors
    /// Returns an authority refusal if the resident lookup cannot access the
    /// exact scheduler-owned mailbox.
    pub fn mailbox_is_resident(
        &self,
        pid: &DreamPid,
    ) -> Result<bool, SelectedFileDeviceMailboxTakeFailure> {
        self.residents
            .with_resident(pid, |_| ())
            .map(|resident| resident.is_some())
            .map_err(|_| SelectedFileDeviceMailboxTakeFailure::AuthorityUnavailable)
    }

    /// Detach one selected file-device source under its exact resident scope.
    ///
    /// A rejected Store lease or cohort detach leaves the mailbox entry
    /// installed. A successful take returns the immutable message plus the
    /// optional receive-trace label that must settle before host dispatch.
    ///
    /// # Errors
    /// Returns an authority refusal for a foreign PID or rejected resident
    /// lease, or the selected mailbox source-detach failure. No entry is
    /// consumed on a rejected take.
    pub fn take_mailbox_message(
        &mut self,
        pid: &DreamPid,
    ) -> Result<
        Option<(OwnedTerm, Option<dreamvm_process::OwnedSeqTraceToken>)>,
        SelectedFileDeviceMailboxTakeFailure,
    > {
        self.take_mailbox_message_with_disposition(pid, false)
    }

    // Test observation borrows an existing BEAM mailbox without changing its
    // execution membership. File-device drivers retain their parked disposition.
    pub(crate) fn take_mailbox_message_with_disposition(
        &mut self,
        pid: &DreamPid,
        restore_origin: bool,
    ) -> Result<
        Option<(OwnedTerm, Option<dreamvm_process::OwnedSeqTraceToken>)>,
        SelectedFileDeviceMailboxTakeFailure,
    > {
        let current_key = LocalPidKey::validated(self.state.identity_domain(), pid)
            .ok_or(SelectedFileDeviceMailboxTakeFailure::AuthorityUnavailable)?;
        let Some(mut lease) = self
            .residents
            .lease_pid(pid)
            .map_err(|_| SelectedFileDeviceMailboxTakeFailure::AuthorityUnavailable)?
        else {
            return Ok(None);
        };
        let state = &mut *self.state;
        let mut detach_retirement = None;
        let result = lease.with_exact_resident(|resident, mut heap_scope| {
            let (process, metadata) = resident.split();
            let current = CurrentResident::new(pid, &current_key, state.identity_domain(), process);
            let term_context = dreamvm_process::ProcessTermContext::new(&mut heap_scope);
            let mut context = ResidentCallbackContext {
                state,
                residents: ResidentAccess::Split {
                    metadata,
                    current: &current,
                },
                current_disposition: &Cell::new(CurrentLeaseDisposition::Restore),
                pending_selected_timer_delivery: None,
            };
            ResidentOps::with_callbacks_with_current_heap_and_native_mailbox_detach_retirement(
                &mut context,
                &ResidentCallbackContext::CALLBACKS,
                &current,
                &term_context,
                &mut detach_retirement,
                |residents| {
                    dreamvm_rust_process::take_native_message_with_residents(residents, pid)
                },
            )
        });
        if restore_origin {
            lease
                .restore_origin()
                .expect("mailbox observation preserves its exact lease origin");
        } else {
            lease.finish_parked();
        }
        if let Some(retirement) = detach_retirement
            && let Err(payload) = retirement.retire()
        {
            crate::host_attachment::retire_panic_contained(payload);
        }
        self.work_performed = self.work_performed.saturating_add(result.work_performed);
        result
            .result
            .map_err(SelectedFileDeviceMailboxTakeFailure::Source)
    }
}

/// One scheduler-owned, nonresident driver for file-device mailboxes.
///
/// Unlike [`dreamvm_rust_process::DriveRustProcess`], this driver has no PID,
/// resident execution attachment, process-exit callback, or process-table
/// access. It owns only the bridge channels and tracked device identities. The
/// scheduler drops it after its lifecycle source closes.
#[cfg(feature = "beam")]
#[doc(hidden)]
pub trait FileDeviceServiceDriver: Send {
    /// Stable diagnostic key for drive-ledger attribution.
    fn type_name(&self) -> &'static str;

    /// Publish pending births and drain live device mailboxes once.
    fn drive(&mut self, context: &mut FileDeviceServiceContext<'_, '_>) -> u32;

    /// Whether an accepted mailbox operation needs another bounded pass.
    fn has_pending_mailbox_work(&self) -> bool {
        false
    }

    /// Move pending selected receive settlement to the scheduler owner.
    fn take_pending_receive_settlement(&mut self) -> Option<SelectedFileDeviceReceiveSettlement> {
        None
    }

    /// Restore exact selected receive work after an admission retry.
    fn restore_pending_receive_settlement(
        &mut self,
        _settlement: SelectedFileDeviceReceiveSettlement,
    ) {
        panic!("a file-device driver must restore the settlement it produced")
    }

    /// Release retained callback dispatch after receive settlement commits.
    fn commit_pending_receive_settlement(&mut self) {
        panic!("a file-device driver must commit the settlement it produced")
    }

    /// Whether the lifecycle source closed and the driver can be dropped.
    fn is_closed(&self) -> bool;
}
