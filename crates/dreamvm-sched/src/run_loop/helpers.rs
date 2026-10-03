//! Module-level helper functions for the scheduler run loop.
//!
//! These helpers support slot execution without owning scheduler state.

use dreamvm_atom_table::AtomTable;
use dreamvm_code_server::ActivatedExecutionModule;

use dreamvm_nif::{Encode, SelectedEncodeContext};

use dreamvm_term::Pid as DreamPid;
use dreamvm_term::{BuiltTerm, RegionSetTermBuildRejection};

// ---------------------------------------------------------------------------
// Chain B: emit exit trace event before resident retirement
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// Scheduler `running` / `exiting` trace hook (observability O2)
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// max_heap_size enforcement helpers
// ---------------------------------------------------------------------------

/// Kill a process for exceeding its `max_heap_size` limit.
///
/// Transitions the process to `ProcessStatus::Exiting(is_normal=false)` and
/// returns `true` to signal that the kill fired. The caller must follow up by
/// calling the common resident exit walk with `ExitReason::Abnormal(killed_atom)`
/// so that monitor DOWN messages and linked-process EXIT signals carry the
/// correct `killed` reason.
///
/// OTP: `erl_gc.c::reached_max_heap_size` line 3771 -- when `MAX_HEAP_SIZE_KILL`
/// is set, returns non-zero so the GC caller invokes
/// `erts_set_self_exiting(c_p, am_killed)` (erl_gc.c:1177). The reason term is
/// the atom `killed`, NOT `{max_heap_size, N}` and NOT the `kill` signal.
/// Unlike `exit(Pid, kill)`, a max_heap_size kill IS trappable by observers
/// (the reason atom `killed` is delivered, not the bypass-trap_exit sentinel).
/// OTP gc_SUITE.erl:230 asserts: `{'DOWN', Ref, process, Pid, killed}`.
pub(super) fn max_heap_size_do_kill(
    proc: &mut dreamvm_process::Process,
    _limit: usize,
    _atom_table: &AtomTable,
) -> bool {
    // Transition immediately to Exiting. The caller (run_one) is responsible
    // for driving the common exit cascade once the
    // `proc` borrow is released.
    proc.transition_to_exiting(dreamvm_process::ExitStatusReason { is_normal: false });
    // Cancel any blocking-I/O trap so the driver task is not left dangling.
    proc.pending_trap = None;

    true
}

// Distribution-event helpers.

// ---------------------------------------------------------------------------
// system_monitor message helpers (sm-1: large_heap, sm-2: long_gc,
//                                  sm-3: long_schedule)
// ---------------------------------------------------------------------------

/// Canonical function identity retained by one selected long-schedule event.
#[derive(Clone)]
pub(super) struct SelectedSystemMonitorMfa {
    module: erly_symbols::Atom,
    function: erly_symbols::Atom,
    arity: u32,
}

/// Rootless semantic source for one selected system-monitor notification.
///
/// The scheduler queues this value through the monitor process's exact
/// generation. It therefore crosses neither a resident word nor a lexical
/// build plan, and the ordinary selected host-send drain retains it across
/// destination capacity retries.
pub(super) enum SelectedSystemMonitorEvent {
    LargeHeap {
        process: DreamPid,
        young_words: usize,
        old_words: usize,
    },
    LongGc {
        process: DreamPid,
        young_words: usize,
        old_words: usize,
        elapsed_ms: u64,
    },
    LongSchedule {
        process: DreamPid,
        elapsed_ms: u64,
        in_mfa: Option<SelectedSystemMonitorMfa>,
    },
    LongMessageQueue {
        process: DreamPid,
        high: bool,
    },
}

impl SelectedSystemMonitorEvent {
    fn encode_property<'build>(
        context: &mut SelectedEncodeContext<'build, '_>,
        key: &'static str,
        value: BuiltTerm<'build>,
        tail: BuiltTerm<'build>,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        let key = context.atom(erly_symbols::Atom::known(key))?;
        let pair = context.tuple(&[key, value])?;
        context.cons(pair, tail)
    }

    fn encode_heap_properties<'build>(
        context: &mut SelectedEncodeContext<'build, '_>,
        young_words: usize,
        old_words: usize,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        let props = context.nil()?;
        let value = context.unsigned(young_words as u64)?;
        let props = Self::encode_property(context, "heap_size", value, props)?;
        let value = context.unsigned(old_words as u64)?;
        let props = Self::encode_property(context, "old_heap_size", value, props)?;
        let value = context.signed(0)?;
        let props = Self::encode_property(context, "stack_size", value, props)?;
        let value = context.signed(0)?;
        let props = Self::encode_property(context, "mbuf_size", value, props)?;
        let value = context.unsigned(young_words as u64)?;
        let props = Self::encode_property(context, "heap_block_size", value, props)?;
        let value = context.unsigned(old_words as u64)?;
        Self::encode_property(context, "old_heap_block_size", value, props)
    }

    fn encode_mfa<'build>(
        context: &mut SelectedEncodeContext<'build, '_>,
        mfa: &Option<SelectedSystemMonitorMfa>,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        let Some(mfa) = mfa else {
            return context.atom(erly_symbols::Atom::known("undefined"));
        };
        let module = context.atom(mfa.module.clone())?;
        let function = context.atom(mfa.function.clone())?;
        let arity = context.unsigned(u64::from(mfa.arity))?;
        context.tuple(&[module, function, arity])
    }
}

impl Encode for SelectedSystemMonitorEvent {
    fn encode_selected<'build>(
        &self,
        context: &mut SelectedEncodeContext<'build, '_>,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        let monitor = context.atom(erly_symbols::Atom::known("monitor"))?;
        let (process, kind, properties) = match self {
            Self::LargeHeap {
                process,
                young_words,
                old_words,
            } => {
                let properties = Self::encode_heap_properties(context, *young_words, *old_words)?;
                (process, "large_heap", properties)
            }
            Self::LongGc {
                process,
                young_words,
                old_words,
                elapsed_ms,
            } => {
                let properties = Self::encode_heap_properties(context, *young_words, *old_words)?;
                let timeout = context.unsigned(*elapsed_ms)?;
                let properties = Self::encode_property(context, "timeout", timeout, properties)?;
                (process, "long_gc", properties)
            }
            Self::LongSchedule {
                process,
                elapsed_ms,
                in_mfa,
            } => {
                let properties = context.nil()?;
                let out = context.atom(erly_symbols::Atom::known("undefined"))?;
                let properties = Self::encode_property(context, "out", out, properties)?;
                let input = Self::encode_mfa(context, in_mfa)?;
                let properties = Self::encode_property(context, "in", input, properties)?;
                let timeout = context.unsigned(*elapsed_ms)?;
                let properties = Self::encode_property(context, "timeout", timeout, properties)?;
                (process, "long_schedule", properties)
            }
            Self::LongMessageQueue { process, high } => {
                let value = context.atom(erly_symbols::Atom::known(if *high {
                    "true"
                } else {
                    "false"
                }))?;
                (process, "long_message_queue", value)
            }
        };
        let process = context.pid(process.clone())?;
        let kind = context.atom(erly_symbols::Atom::known(kind))?;
        context.tuple(&[monitor, process, kind, properties])
    }
}

/// Snapshot the canonical function identity at one selected instruction.
pub(super) fn selected_system_monitor_mfa_at_ip(
    module: &ActivatedExecutionModule,
    ip: usize,
) -> Option<SelectedSystemMonitorMfa> {
    let ir = module.module();
    let function = ir.function_at_ip(ip)?;
    Some(SelectedSystemMonitorMfa {
        module: module.atom(ir.name)?.atom().clone(),
        function: module.atom(function.name)?.atom().clone(),
        arity: function.arity,
    })
}

/// Capture the same current instruction as an OTP profile where term.
pub(super) fn selected_profile_mfa_at_ip(
    module: &ActivatedExecutionModule,
    ip: usize,
) -> Option<dreamvm_bif_erlang::system_profile::SelectedProfileMfa> {
    let ir = module.module();
    let function = ir.function_at_ip(ip)?;
    Some(dreamvm_bif_erlang::system_profile::SelectedProfileMfa {
        module: module.atom(ir.name)?.atom().clone(),
        function: module.atom(function.name)?.atom().clone(),
        arity: function.arity,
    })
}

/// The captured profile edge travels through the existing owner-routed lane.
pub(super) struct SelectedProfileMessage(
    pub dreamvm_bif_erlang::system_profile::SelectedProfileEvent,
);

impl Encode for SelectedProfileMessage {
    fn encode_selected<'build>(
        &self,
        context: &mut SelectedEncodeContext<'build, '_>,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        use dreamvm_bif_erlang::system_profile::SelectedProfileKind;
        use dreamvm_trace::message::TraceTimestampSnapshot;
        let tag = context.atom(erly_symbols::Atom::known("profile"))?;
        let timestamp = match self.0.timestamp {
            TraceTimestampSnapshot::Now {
                mega_seconds,
                seconds,
                microseconds,
            } => {
                let mega = context.signed(mega_seconds)?;
                let seconds = context.signed(seconds)?;
                let micro = context.signed(microseconds)?;
                context.tuple(&[mega, seconds, micro])?
            }
            TraceTimestampSnapshot::Monotonic(time) => context.signed(time)?,
            TraceTimestampSnapshot::StrictMonotonic { time, unique } => {
                let time = context.signed(time)?;
                let unique = context.signed(unique)?;
                context.tuple(&[time, unique])?
            }
            TraceTimestampSnapshot::None => unreachable!("profile edges capture a timestamp"),
        };
        let activity = |context: &mut SelectedEncodeContext<'build, '_>, active| {
            context.atom(erly_symbols::Atom::known(if active {
                "active"
            } else {
                "inactive"
            }))
        };
        match &self.0.kind {
            SelectedProfileKind::RunnableProcess { pid, active, mfa } => {
                let pid = context.pid(pid.clone())?;
                let active = activity(context, *active)?;
                let location = if let Some(mfa) = mfa {
                    let module = context.atom(mfa.module.clone())?;
                    let function = context.atom(mfa.function.clone())?;
                    let arity = context.signed(i64::from(mfa.arity))?;
                    context.tuple(&[module, function, arity])?
                } else {
                    context.signed(0)?
                };
                context.tuple(&[tag, pid, active, location, timestamp])
            }
            SelectedProfileKind::RunnablePort { port, active } => {
                let port = context.port(port.clone())?;
                let active = activity(context, *active)?;
                let zero = context.signed(0)?;
                context.tuple(&[tag, port, active, zero, timestamp])
            }
            SelectedProfileKind::Scheduler {
                id,
                active,
                active_count,
            } => {
                let scheduler = context.atom(erly_symbols::Atom::known("scheduler"))?;
                let id = context.signed(i64::from(*id))?;
                let active = activity(context, *active)?;
                let count = context.signed(i64::from(*active_count))?;
                context.tuple(&[tag, scheduler, id, active, count, timestamp])
            }
        }
    }
}

/// Queue one selected monitor event against the monitor's exact generation.
///
/// Host ingress retains the semantic source through preparation and resident
/// capacity retries. A disappeared monitor or sealed ingress returns the
/// unchanged source here for one contained retirement.
pub(super) fn queue_selected_system_monitor_event(
    sender: &dreamvm_node_substrate::HostOpSender,
    monitor: &DreamPid,
    event: SelectedSystemMonitorEvent,
) -> bool {
    let source = dreamvm_node_substrate::SelectedHostSendSource::from_typed(event);
    match sender.send_selected_host_source(
        monitor.clone(),
        dreamvm_node_substrate::SendDest::LocalPid(monitor.clone()),
        source,
    ) {
        Ok(()) => true,
        Err(source) => {
            if source.retire_with_incident().is_some() {
                tracing::error!(
                    target: "dreamvm_sched::system_monitor",
                    "system-monitor source retirement contained a panic"
                );
            }
            false
        }
    }
}

/// Semantic `{'ETS-TRANSFER', Table, From, Data}` publication for one selected
/// owner exit.
///
/// The table handle keeps its canonical atom or payload-bearing magic
/// reference identity. The transfer data is the exact immutable owner retained
/// by the ETS registry; it becomes the sole imported graph role and remains
/// recoverable through destination-capacity retries in the ordinary selected
/// host-send drain.
pub(super) struct SelectedEtsOwnerTransferEvent {
    handle: dreamvm_ets::ResidentEtsPublicHandle,
    previous_owner: DreamPid,
    data: dreamvm_term::OwnedTerm,
}

impl Encode for SelectedEtsOwnerTransferEvent {
    fn selected_owned_role_count(&self) -> usize {
        1
    }

    fn encode_selected<'build>(
        &self,
        context: &mut SelectedEncodeContext<'build, '_>,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        let tag = context.atom(erly_symbols::Atom::known("ETS-TRANSFER"))?;
        let handle = match &self.handle {
            dreamvm_ets::ResidentEtsPublicHandle::Named(name) => context.atom(name.clone())?,
            dreamvm_ets::ResidentEtsPublicHandle::Anonymous(tid) => {
                context.magic_reference(tid.identity().clone(), tid.payload())?
            }
        };
        let previous_owner = context.pid(self.previous_owner.clone())?;
        let data = context.owned_role(self.data.clone())?;
        context.tuple(&[tag, handle, previous_owner, data])
    }
}

/// Queue one already-committed selected ETS ownership transfer.
///
/// The recipient is both the exact resident-generation subject and mailbox
/// destination. A stale recipient or sealed ingress returns the unchanged
/// semantic source for one contained retirement; destination capacity refusal
/// instead retains it inside the ordinary host-send retry owner.
pub(crate) fn queue_selected_ets_owner_transfer(
    sender: &dreamvm_node_substrate::HostOpSender,
    transfer: dreamvm_ets::ResidentEtsOwnerTransfer,
) -> bool {
    let (recipient, handle, previous_owner, data) = transfer.into_parts();
    let source =
        dreamvm_node_substrate::SelectedHostSendSource::from_typed(SelectedEtsOwnerTransferEvent {
            handle,
            previous_owner,
            data,
        });
    match sender.send_selected_host_source(
        recipient.clone(),
        dreamvm_node_substrate::SendDest::LocalPid(recipient),
        source,
    ) {
        Ok(()) => true,
        Err(source) => {
            if source.retire_with_incident().is_some() {
                tracing::error!(
                    target: "dreamvm_sched::ets",
                    "ETS owner-transfer source retirement contained a panic"
                );
            }
            false
        }
    }
}

/// Advance the rootless low-armed state for every active trace session.
///
/// A session's configuration version invalidates a prior low edge after the
/// watermark changes. This matches OTP's per-session low-edge list rather than
/// sharing one process-wide high/low toggle. Capacity is reserved before any
/// state change, and each event retains its exact receiver identity.
pub(super) fn check_long_msgq_edges(
    proc: &mut dreamvm_process::Process,
    sessions: &[(u64, dreamvm_trace::message::SystemMonitorSnapshot)],
    events: &mut Vec<(DreamPid, bool)>,
) -> Result<(), ()> {
    // Reserve every slot before changing edge state. A refused host allocation
    // leaves both the process and the caller's event batch unchanged.
    events.try_reserve(sessions.len()).map_err(|_| ())?;
    proc.flags
        .system_monitor_msgq_low
        .try_reserve(sessions.len())
        .map_err(|_| ())?;
    proc.flags.system_monitor_msgq_low.retain(|(id, epoch)| {
        sessions.iter().any(|(session_id, snap)| {
            session_id == id && snap.long_msgq_epoch == *epoch && snap.long_msgq_on > 0
        })
    });
    let mq_len = proc.inbox.message_len();
    for (id, snap) in sessions {
        if snap.long_msgq_on == 0 {
            continue;
        }
        let low_position = proc
            .flags
            .system_monitor_msgq_low
            .iter()
            .position(|entry| *entry == (*id, snap.long_msgq_epoch));
        if let Some(position) = low_position {
            if mq_len <= snap.long_msgq_off {
                proc.flags.system_monitor_msgq_low.remove(position);
                if let Some(monitor) = snap.pid.as_ref() {
                    events.push((monitor.clone(), false));
                }
            }
        } else if mq_len >= snap.long_msgq_on {
            proc.flags
                .system_monitor_msgq_low
                .push((*id, snap.long_msgq_epoch));
            if let Some(monitor) = snap.pid.as_ref() {
                events.push((monitor.clone(), true));
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod selected_ets_owner_transfer_tests {
    use super::*;

    fn transfer(
        registry: &dreamvm_ets::ResidentEtsRegistry,
        owner: &DreamPid,
        heir: &DreamPid,
        name: &'static str,
        data: &'static str,
    ) -> dreamvm_ets::ResidentEtsOwnerTransfer {
        let request = dreamvm_ets::ResidentEtsCreateRequest::new(
            erly_symbols::Atom::known(name),
            owner.clone(),
            dreamvm_ets::ResidentEtsCreateOptions {
                heir: Some((
                    heir.clone(),
                    Some(dreamvm_term::OwnedTerm::portable_atom(
                        erly_symbols::Atom::known(data),
                    )),
                )),
                ..dreamvm_ets::ResidentEtsCreateOptions::default()
            },
        );
        let prepared = registry
            .prepare_create(request)
            .unwrap_or_else(|_| panic!("the transfer fixture must prepare"));
        registry
            .commit_create(prepared)
            .unwrap_or_else(|_| panic!("the transfer fixture must publish"));
        let (mut transfers, retired) = registry
            .handle_owner_exit(owner, |candidate| candidate == heir)
            .into_parts();
        assert!(retired.is_empty());
        assert_eq!(transfers.len(), 1);
        transfers.remove(0)
    }

    #[test]
    fn anonymous_transfer_encodes_magic_identity_and_exact_data_role() {
        let vm = dreamvm_term::VmIdentityDomain::new();
        let owner = vm.mint_pid(1, 0).unwrap();
        let heir = vm.mint_pid(2, 0).unwrap();
        let registry = dreamvm_ets::ResidentEtsRegistry::new(vm);
        let transfer = transfer(&registry, &owner, &heir, "owned_table", "heir_data");
        let (_recipient, handle, previous_owner, data) = transfer.into_parts();
        assert!(matches!(
            handle,
            dreamvm_ets::ResidentEtsPublicHandle::Anonymous(_)
        ));
        let recipe =
            dreamvm_nif::SelectedEncodeRecipe::try_from_owned(SelectedEtsOwnerTransferEvent {
                handle,
                previous_owner,
                data,
            })
            .unwrap_or_else(|_| panic!("the exact transfer source must encode"));
        let (roles, _plan) = recipe.into_parts();
        assert_eq!(roles.len(), 1);
        assert_eq!(
            roles[0].as_portable_atom(),
            Some(&erly_symbols::Atom::known("heir_data"))
        );
    }

    #[test]
    fn disappeared_recipient_retires_the_exact_transfer_source() {
        let vm = dreamvm_term::VmIdentityDomain::new();
        let owner = vm.mint_pid(1, 0).unwrap();
        let heir = vm.mint_pid(2, 0).unwrap();
        let registry = dreamvm_ets::ResidentEtsRegistry::new(vm.clone());
        let transfer = transfer(&registry, &owner, &heir, "closed_lane", "retired_data");
        let (tx, _rx) = std::sync::mpsc::channel();
        let sender = dreamvm_node_substrate::HostOpSender::without_wake_in_domain(tx, vm);
        assert!(!queue_selected_ets_owner_transfer(&sender, transfer));
    }
}
