//! Lease disposition: status and membership changes when a selected lease or staged action settles.

use crate::process_kernel::*;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum CurrentLeaseDisposition {
    Restore,

    Parked,
    Queued,
}

/// Whether one status transition made a resident newly runnable.
///
/// A resident that was already `Runnable` needs no schedule: it either holds
/// lane membership already or is the leased resident, whose disposition its
/// own slice owns.
pub(crate) fn became_runnable(before: &ProcessStatus, after: &ProcessStatus) -> bool {
    *after == ProcessStatus::Runnable && *before != ProcessStatus::Runnable
}

/// The run-lane membership one status transition implies.
///
/// Under the store the run lanes *are* the scheduling state, so a write that
/// changes a resident's status has to name where the resident belongs
/// afterwards. See [`ResidentCallbackContext::write_process_by_status`] for
/// why the transition is the only thing available to derive it from.
pub(crate) fn membership_for_status(
    before: &ProcessStatus,
    after: &ProcessStatus,
) -> PeerDisposition {
    if became_runnable(before, after) {
        return PeerDisposition::Queued { front: false };
    }
    if *before == ProcessStatus::Runnable && *after != ProcessStatus::Runnable {
        return PeerDisposition::Parked;
    }
    PeerDisposition::Restore
}

pub(crate) fn apply_status_disposed<R>(
    process: &mut dreamvm_process::Process,
    write: impl FnOnce(&mut dreamvm_process::Process) -> R,
) -> (R, PeerDisposition) {
    let before = process.status.clone();
    let value = write(process);
    let disposition = membership_for_status(&before, &process.status);
    (value, disposition)
}

/// Consume one selected resident lease into its already classified membership.
#[cfg(feature = "beam")]
pub(crate) fn finish_selected_lease_disposition(
    lease: RunLease<'_>,
    disposition: PeerDisposition,
) -> Result<(), ResidentSeatError> {
    match disposition {
        PeerDisposition::Restore => lease.restore_origin(),
        PeerDisposition::Parked => {
            lease.finish_parked();
            Ok(())
        }
        PeerDisposition::Queued { front } => {
            let _queued = lease.finish_queued(front);
            Ok(())
        }
        #[cfg(all(test, feature = "beam", feature = "test-observability"))]
        PeerDisposition::Close => {
            unreachable!("a selected publication cannot close its destination resident")
        }
    }
}

/// Consume the exact lease which folded one selected resident Action.
///
/// Selected arrival ownership either makes a BEAM resident runnable
/// immediately or moves the remaining native, parked, or semantic work to the
/// pre-sized Service authority. A retry keeps Action indexed and restores the
/// exact origin.
#[cfg(feature = "beam")]
pub(crate) fn finish_selected_staged_action_lease(
    mut lease: RunLease<'_>,
    kind: ResidentExecutionKind,
    transaction: &ResidentStagedDrainTransaction,
    action_owned: bool,
) -> Result<(), ResidentSeatError> {
    if !action_owned {
        return lease.restore_origin();
    }
    if lease.has_required_inbox_prefix() {
        lease.retain_immediate_general_service();
        return lease.restore_origin();
    }
    match transaction {
        ResidentStagedDrainTransaction::Parked
        | ResidentStagedDrainTransaction::Discarded { .. }
        | ResidentStagedDrainTransaction::OwnedSystemTaskAccepted { .. } => lease.restore_origin(),
        ResidentStagedDrainTransaction::Fatal(_)
        | ResidentStagedDrainTransaction::NativeSystemTaskRejected { .. }
        | ResidentStagedDrainTransaction::NativeIntrospectRejected { .. } => lease.restore_origin(),
        ResidentStagedDrainTransaction::SignalBoundary { .. } => {
            lease.retain_immediate_general_service();
            lease.restore_origin()
        }
        ResidentStagedDrainTransaction::MessageQueueDataConversionRequired => {
            lease.retain_immediate_general_service();
            lease.restore_origin()
        }
        ResidentStagedDrainTransaction::Drained { .. } => {
            if kind != ResidentExecutionKind::Beam || lease.process().flags.is_fiber {
                lease.retain_immediate_general_service();
                return lease.restore_origin();
            }
            if lease.process().selected_mailbox_await_status().is_some()
                && lease.process().trap_wants_mailbox
                && lease.process().pending_trap.is_none()
                && matches!(
                    lease.process().status,
                    ProcessStatus::TrapWaiting | ProcessStatus::Runnable
                )
            {
                // Owner-local arrival publication may pre-flip a
                // mailbox-aware trap to Runnable before this Action folds the
                // exact reply into the resident inbox. The mailbox-await
                // holder, not its parked CallExt continuation, still owns
                // execution. Restore that authoritative status and publish
                // the purpose-specific Service so bytecode cannot replay the
                // request while the same reply waits in the inbox.
                if lease.retain_immediate_receive_removal_service() {
                    lease.process_mut().status = ProcessStatus::TrapWaiting;
                    return lease.restore_origin();
                }
            }
            if lease.process().status == ProcessStatus::Waiting
                && !lease.process().synchronous_port_call
                && !lease.process().inbox.has_unscanned_message()
                && lease.process().receive_timed_out.is_none()
            {
                let semantic_resume = lease
                    .with_active_beam_state(|scope| {
                        let (task, _encode_fenced, _resident) = scope.into_parts();
                        task.has_active_lexical_semantic_workspace()
                            || task.pending_resident_materialization.is_some()
                    })
                    .unwrap_or(true);
                if !semantic_resume {
                    // Arrival cleanup can outlive the control it admitted.
                    // General Service owns remaining controls; an exhausted
                    // receive resumes only for input, timeout or semantic work.
                    lease.retain_immediate_general_service();
                    return lease.restore_origin();
                }
            }
            if lease.process().wake_eligible() {
                lease.process_mut().status = ProcessStatus::Runnable;
            }
            match lease.process().status {
                ProcessStatus::Runnable | ProcessStatus::Exiting(_) => {
                    if lease.origin_is_queued() {
                        lease.restore_origin()
                    } else {
                        let _ = lease.finish_queued(false);
                        Ok(())
                    }
                }
                ProcessStatus::Waiting
                | ProcessStatus::TrapWaiting
                | ProcessStatus::Hibernated
                | ProcessStatus::Suspended => {
                    lease.retain_immediate_general_service();
                    lease.restore_origin()
                }
                ProcessStatus::Created | ProcessStatus::Running | ProcessStatus::Exited => {
                    lease.restore_origin()
                }
            }
        }
    }
}

#[cfg(feature = "beam")]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ResidentDeliveryWake {
    None,
    #[cfg(feature = "beam")]
    BeamQueued(dreamvm_process::ProcessPriority),
    Owner,
}
