//! Process-aware Erlang BIFs.
//!
//! This module contains operations that need the calling pid, the VM's process
//! table, or both. That includes spawning and registration, messages and
//! timers, links and monitors, aliases, process flags and introspection, node
//! monitoring, and scheduler-owned system tasks.
//!
//! Most default entries use `#[bif(wants_process = true)]`. The macro registers the
//! typed body, its reduction-cost function, and the scheduler wrapper in the
//! process-BIF inventory. [`ProcessBifTable`] collects that inventory for one
//! VM; the interpreter resolves calls through it before an OTP module's stub
//! body can run.
//!
//! ## Runtime boundary
//!
//! [`dreamvm_process::ProcessTable`] owns process identity, mailboxes, signals, names, aliases,
//! timers, and cross-scheduler routing. BIF bodies change that state through
//! explicit arguments rather than a process-global runtime. Operations that
//! need the running interpreter's call stack or dictionary are completed by a
//! narrow interpreter intercept over the same underlying process data.
//!
//! A synchronous body borrows arguments through [`BifArgs`] and publishes its
//! return or exception through [`NativeCall`]. Work that waits parks under the
//! scheduler's trap owner, which installs completion against the same resident.
//! Successful sends and other proportional operations record any post-body
//! reduction charge through the shared accounting channel.
//!
//! Compatibility details and OTP source references live beside the operation
//! they describe. Cross-process and distributed behavior is covered with real
//! scheduler tests and pinned-OTP differentials; unresolved product gaps belong
//! in the crate scope document rather than a historical ledger here.

#![allow(clippy::too_many_arguments)]

use std::sync::LazyLock;

use dreamvm_bif_macro::bif;

use dreamvm_bif_traits::{
    BifArgAccessRejection, BifArgs, BifCostModel as SelectedBifCostModel, ExceptionSpec,
    NativeCall, RegionSetListVisit, TermRef, TermRefListItem,
};
use dreamvm_bif_traits::{
    BifCostMetadata, BifCostPole, BifVisibility, EmbeddedBifCostOverlay, ResolvedBifCostProvenance,
};

use dreamvm_error::{
    YieldingBifContinuation, YieldingBifSeed, YieldingBifStart, YieldingBifStep, YieldingListCell,
    YieldingResumeContext, YieldingResumeFailure, YieldingRootId, YieldingRootSeed,
};
// Cross-module `wants_process` shims (io / rand / trace / binary_to_term /
// system_flag) are no longer imported here: the `#[bif]` macro now emits their
// `ProcessBifRegistration` submission in each shim's owning module, so the
// process-BIF collection picks them up via `inventory` without this module
// naming them. Process-aware registrations remain owned by their producers.

use dreamvm_process::process_bif::SelectedMonitorTarget;

use dreamvm_process::{MonitorNodesOpts, NodeTypeOpt, ProcessPriority, RegName, SpawnOpts};

use dreamvm_process::{
    ProcessBifContext, ProcessBifIndex, ProcessBifLiveness, ProcessBifRegistration,
    SelectedDistSpawnTicketProducer, SelectedIntrospectRequest, SelectedProcessBifFn,
    SelectedProcessFlag,
};

use dreamvm_term::LexicalTermClass;

use dreamvm_term::{AtomIndex, LocalTextRefKind, Pid, Port, Ref};

use erly_symbols::Atom;
use erly_symbols::NodeName;
use rustc_hash::FxHashMap as HashMap;

// ---------------------------------------------------------------------------
// Ref generation
//
// BIFs that create monitors issue a fresh DREAM `Ref`. The shared VM-wide
// counter feeds OTP's three reference words, while the wrapper retains the
// source `VmIdentityDomain`.
//
// Identity projection contract
// ----------------------------
// Internal refs do not store a sentinel node that later needs rewriting. They
// retain their VM domain and project its atomically observed node/creation only
// at Erlang-facing and wire boundaries. While the VM is non-distributed that
// projection is `nonode@nohost`/creation 0, matching OTP's initial
// `erts_this_node`. Exact-current VM-bound decode restores Internal provenance;
// stale and foreign wire refs remain External.
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// Reduction costs
// ---------------------------------------------------------------------------

/// Reduction cost for `erlang:spawn/3`.
pub const SPAWN_COST: u32 = 5;
/// Reduction cost for `erlang:send/2`.
///
/// The external-call instruction pays the ordinary one-reduction call cost;
/// OTP then adds four virtual reductions only after `do_send` succeeds. DREAM
/// records this as a post-body charge so errors and no-connect returns do not
/// pay work that OTP skips.
pub const SEND_COST: u32 = 4;
/// Reduction cost for `erlang:send/3`.
pub const SEND3_COST: u32 = 4;
/// Reduction cost for `erlang:self/0`.
pub const SELF_COST: u32 = 1;
/// Reduction cost for `erlang:spawn_link/3`.
pub const SPAWN_LINK_COST: u32 = 5;
/// Reduction cost for `erlang:link/1`.
pub const LINK_COST: u32 = 2;
/// Reduction cost for `erlang:link/2` (OTP 28+ options form).
pub const LINK2_COST: u32 = 2;
/// Reduction cost for `erlang:unlink/1`.
pub const UNLINK_COST: u32 = 2;
/// Reduction cost for `erlang:monitor/2`.
pub const MONITOR2_COST: u32 = 3;
/// Reduction cost for `erlang:monitor/3`.
pub const MONITOR3_COST: u32 = 3;
/// Reduction cost for `erlang:demonitor/1`.
pub const DEMONITOR1_COST: u32 = 2;
/// Reduction cost for `erlang:demonitor/2`.
pub const DEMONITOR2_COST: u32 = 2;
/// Reduction cost for `erlang:process_flag/2`.
pub const PROCESS_FLAG_COST: u32 = 1;
/// Fixed reduction cost for `erlang:process_info/2`; item work is charged by
/// the selected body after validating its request.
pub const PROCESS_INFO_COST: u32 = 0;
/// Fixed descriptor cost for `erlang:process_info/1`.
///
/// OTP-29.0.5 erl_bif_info.c::process_info_bif applies BUMP_REDS after
/// erts_process_info has captured its values. The default keys below own the
/// eventual item receipt; no fixed debit precedes the reductions snapshot.
pub const PROCESS_INFO_1_COST: u32 = 0;

/// Default process-info keys selected by OTP's pi_1_keys array.
#[doc(hidden)]
pub const PROCESS_INFO_DEFAULT_KEYS: &[&str] = &[
    "registered_name",
    "current_function",
    "initial_call",
    "status",
    "message_queue_len",
    "links",
    "dictionary",
    "trap_exit",
    "error_handler",
    "priority",
    "group_leader",
    "total_heap_size",
    "heap_size",
    "stack_size",
    "reductions",
    "garbage_collection",
    "suspending",
];
/// Reduction cost for `erlang:function_exported/3`.
pub const FUNCTION_EXPORTED_COST: u32 = 1;
/// Reduction cost for `erlang:cancel_timer/2`.
pub const CANCEL_TIMER_COST: u32 = 1;
/// Reduction cost for `erlang:start_timer/3` and `/4`.
pub const START_TIMER_COST: u32 = 1;
/// Reduction cost for `erlang:send_after/3` and `/4`.
pub const SEND_AFTER_COST: u32 = 1;
/// Reduction cost for `erlang:read_timer/1,2`.
pub const READ_TIMER_COST: u32 = 1;

// ---------------------------------------------------------------------------
// List helpers
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// erlang:self/0
// ---------------------------------------------------------------------------

/// `erlang:self/0` returns the calling process's canonical PID.
///
/// OTP source: `erts/emulator/beam/bif.c` `self_0` returns
/// `BIF_P->common.id`.
#[bif(
    module = "erlang",
    name = "self",
    arity = 0,
    cost = 1,
    wants_process = true
)]
fn bif_self_selected<'call>(
    caller: &Pid,
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    process: &mut ProcessBifContext<'_>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let pid = match process.current_pid() {
        Some(pid) if pid == caller => pid.clone(),
        Some(_) | None => {
            return call
                .raise(ExceptionSpec::RustPanic)
                .expect("a missing current PID leaves the exception terminal available");
        }
    };
    match call.return_pid(args, pid) {
        Ok(outcome) => outcome,
        Err(_) => call
            .raise(ExceptionSpec::SystemLimit)
            .expect("a rejected PID build leaves the exception terminal available"),
    }
}

/// Read runtime capabilities, supported versions, host facts, and CPU topology.
///
/// For example, `erlang:system_info(debug_compiled)` reports whether runtime
/// invariant assertions are compiled into the interpreter, including custom
/// Cargo profiles that configure assertions independently of optimization.
/// `system_info({cpu_topology, defined})` reads the configured hierarchy;
/// `system_flag(cpu_topology, undefined)` resets it to host detection.
/// Host queries report OS identity, kernel version, byte order, logical CPU
/// availability, and the compiled runtime's heap, compiler, and trace backend.
/// Live count and limit queries read the calling VM's process, atom, ETS, and
/// port authorities. Port counts include committed ports on sibling schedulers;
/// unpublished open reservations do not contribute. `scheduler_id` identifies
/// the current normal scheduler, and `context_reductions` is its slot budget.
/// `system_logger` returns the configured report destination (`logger`,
/// `undefined`, or a local PID), and `outstanding_system_requests_limit` reads
/// the current limit configured by `system_flag/2`.
/// `scheduler_bind_type` reads the configured CPU binding policy, while
/// `scheduler_bindings` reports actual per-scheduler OS results. Policy changes
/// notify scheduler threads asynchronously, so those results may settle later.
#[bif(
    module = "erlang",
    name = "system_info",
    arity = 1,
    cost = 1,
    wants_process = true
)]
fn bif_system_info_selected<'call>(
    caller: &Pid,
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    process: &mut ProcessBifContext<'_>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    use dreamvm_process::process_bif::SelectedSystemInfoHostQuery as Host;
    use dreamvm_process::process_bif::SelectedSystemInfoIdentityQuery as Identity;
    use dreamvm_process::process_bif::SelectedSystemInfoVmQuery as Vm;
    use dreamvm_process::process_bif::{
        SelectedCpuTopologyQuery as Cpu, SelectedSystemInfoQuery as Query,
    };
    if process.current_pid() != Some(caller) {
        return selected_process_observation_raise(call, ExceptionSpec::RustPanic);
    }
    if let Some(outcome) = crate::allocator::selected(call, args, process) {
        return outcome;
    }
    let is_memory_checker = args.with_term_ref(0, |value| {
        let Some(arity) = value.tuple_arity()? else {
            return Ok::<_, dreamvm_term::RegionSetTermProjectionRejection>(None);
        };
        if arity == 0 {
            return Ok(None);
        }
        let head = value.with_tuple_element(0, |head| head.as_atom())?;
        match head {
            Some(Ok(Some(ref atom))) if atom.as_str() == "memory_checker" => {
                if arity != 2 {
                    return Ok(Some(Err(ExceptionSpec::Badarg)));
                }
                let selector = value.with_tuple_element(1, |s| s.as_atom())?;
                match selector {
                    Some(Ok(Some(ref atom))) if atom.as_str() == "test_leak" => Ok(Some(Ok(true))),
                    Some(Ok(Some(ref atom))) if atom.as_str() == "test_overflow" => {
                        Ok(Some(Ok(false)))
                    }
                    _ => Ok(Some(Err(ExceptionSpec::Badarg))),
                }
            }
            _ => Ok(None),
        }
    });
    if let Ok(Ok(Some(result))) = is_memory_checker {
        return match result {
            Ok(true) => call
                .return_atom(args, Atom::known("ok"))
                .unwrap_or_else(|_| {
                    selected_process_observation_raise(call, ExceptionSpec::SystemLimit)
                }),
            Ok(false) => match call.return_built(args, &[], |builder| {
                let zero = builder.small(0)?;
                builder.select(zero)
            }) {
                Ok(outcome) => outcome,
                Err(error) => selected_process_observation_install_failure(call, error),
            },
            Err(spec) => selected_process_observation_raise(call, spec),
        };
    }
    let query = match args.with_term_ref(0, |value| value.as_atom()) {
        Ok(Ok(Some(key))) => match key.as_str() {
            "start_time" | "end_time" => {
                // OTP erl_time_sup.c returns the admissible external interval,
                // not a clock sample or the VM's wall-clock startup timestamp.
                // Reuse the same bounds accepted by the selected timer parser.
                let nanoseconds = if key.as_str() == "start_time" {
                    TIMER_MONOTONIC_START_MS * 1_000_000
                } else {
                    (TIMER_MONOTONIC_END_MS as i64) * 1_000_000
                };
                return match call.return_built(args, &[], move |builder| {
                    let value = builder.signed_integer(nanoseconds)?;
                    builder.select(value)
                }) {
                    Ok(outcome) => outcome,
                    Err(error) => selected_process_observation_install_failure(call, error),
                };
            }
            "creation" => Query::Vm(Vm::Creation),
            "time_warp_mode" => Query::Vm(Vm::TimeWarpMode),
            "time_correction" => Query::Vm(Vm::TimeCorrection),
            "os_monotonic_time_source" => Query::Vm(Vm::OsMonotonicTimeSource),
            "os_system_time_source" => Query::Vm(Vm::OsSystemTimeSource),
            "time_offset" => Query::Vm(Vm::TimeOffsetState),
            "info" => Query::Vm(Vm::DiagnosticInfo),
            "otp_release" => Query::Identity(Identity::OtpRelease),
            "system_version" => Query::Identity(Identity::SystemVersion),
            "version" => Query::Identity(Identity::ErtsVersion),
            "driver_version" => Query::Identity(Identity::DriverVersion),
            "nif_version" => Query::Identity(Identity::NifVersion),
            "machine" => Query::Identity(Identity::Machine),
            "wordsize" => Query::Identity(Identity::InternalWordSize),
            "logical_processors" => Query::Host(Host::LogicalProcessors),
            "logical_processors_available" | "logical_processors_online" => {
                Query::Host(Host::AvailableProcessors)
            }
            "os_type" => Query::Host(Host::OsType),
            "os_version" => Query::Host(Host::OsVersion),
            "endian" => Query::Host(Host::Endian),
            "system_architecture" => Query::Host(Host::SystemArchitecture),
            "c_compiler_used" => Query::Host(Host::Compiler),
            "heap_type" => Query::Host(Host::HeapType),
            "dynamic_trace" => Query::Host(Host::DynamicTrace),
            "dynamic_trace_probes" => Query::Host(Host::DynamicTraceProbes),
            "outstanding_system_requests_limit" => Query::Vm(Vm::OutstandingSystemRequestsLimit),
            "system_logger" => Query::Vm(Vm::SystemLogger),
            "trace_control_word" => Query::Vm(Vm::TraceControlWord),
            "dist_buf_busy_limit" => Query::Vm(Vm::DistBufBusyLimit),
            "multi_scheduling" => Query::Vm(Vm::MultiScheduling),
            "port_parallelism" => Query::Vm(Vm::PortParallelism),
            "threads" => Query::Vm(Vm::Threads),
            "kernel_poll" => Query::Vm(Vm::KernelPoll),
            "scheduler_bind_type" => Query::Vm(Vm::SchedulerBindType),
            "scheduler_bindings" => Query::Vm(Vm::SchedulerBindings),
            "context_reductions" => Query::Vm(Vm::ContextReductions),
            "scheduler_id" => Query::Vm(Vm::SchedulerId),
            "ets_count" | "ets_limit" => {
                use dreamvm_process::process_bif::SelectedEtsSystemInfoQuery as Ets;
                let query = if key.as_str() == "ets_count" {
                    Ets::Count
                } else {
                    Ets::Limit
                };
                let value = match process.ets_system_info(query) {
                    Ok(value) => value,
                    Err(error) => return selected_process_observation_raise(call, error),
                };
                Query::Vm(if key.as_str() == "ets_count" {
                    Vm::EtsCount(value)
                } else {
                    Vm::EtsLimit(value)
                })
            }
            "ets_always_compress" => Query::Vm(Vm::EtsAlwaysCompress),
            "port_count" => Query::Vm(Vm::PortCount),
            "port_limit" => Query::Vm(Vm::PortLimit),
            "process_count" => Query::Vm(Vm::ProcessCount),
            "process_limit" => Query::Vm(Vm::ProcessLimit),
            "atom_count" => Query::Vm(Vm::AtomCount),
            "atom_limit" => Query::Vm(Vm::AtomLimit),
            "schedulers" | "schedulers_total" | "run_queues" => Query::Vm(Vm::Schedulers),
            "schedulers_online" | "schedulers_active" => Query::Vm(Vm::SchedulersOnline),
            "compat_rel" => Query::Identity(Identity::CompatRel),
            "constant_pool_support" => Query::ConstantPoolSupport,
            "beam_jump_table" => Query::BeamJumpTable,
            "literal_test" => Query::LiteralTest,
            "break_ignored" => Query::BreakIgnored,
            "eager_check_io" => Query::EagerCheckIo,
            "halt_flush_timeout" => Query::HaltFlushTimeout,
            "modified_timing_level" => Query::ModifiedTimingLevel,
            "hipe_architecture" => Query::HipeArchitecture,
            "ets_realloc_moves" => Query::EtsReallocMoves,
            "message_queue_data" => Query::MessageQueueData,
            "delayed_node_table_gc" => Query::Vm(Vm::DelayedNodeTableGc),
            "tolerant_timeofday" => Query::Vm(Vm::TolerantTimeofday),
            "multi_scheduling_blockers" => Query::Vm(Vm::MultiSchedulingBlockers),
            "normal_multi_scheduling_blockers" => Query::Vm(Vm::NormalMultiSchedulingBlockers),
            "taints" => Query::Vm(Vm::Taints),
            #[cfg(not(target_arch = "sparc64"))]
            "ultrasparc_read_pic1"
            | "ultrasparc_read_pic2"
            | "ultrasparc_read_tick1"
            | "ultrasparc_read_tick2" => {
                return selected_process_observation_raise(call, ExceptionSpec::Badarg);
            }
            "dirty_cpu_schedulers" => Query::Vm(Vm::DirtyCpuSchedulers),
            "dirty_cpu_schedulers_online" => Query::Vm(Vm::DirtyCpuSchedulersOnline),
            "dirty_io_schedulers" => Query::Vm(Vm::DirtyIoSchedulers),
            "thread_pool_size" => Query::Vm(Vm::ThreadPoolSize),
            "garbage_collection" => Query::Vm(Vm::GarbageCollection),
            "fullsweep_after" => Query::Vm(Vm::FullSweepAfter),
            "min_heap_size" => Query::Vm(Vm::MinHeapSize),
            "min_bin_vheap_size" => Query::Vm(Vm::MinBinVHeapSize),
            "max_heap_size" => Query::Vm(Vm::MaxHeapSize),
            "wordsize_internal" | "wordsize_external" => {
                return selected_process_observation_raise(call, ExceptionSpec::Badarg);
            }
            "build_type" => Query::BuildType,
            "emu_type" => Query::EmulatorType,
            "emu_flavor" => Query::EmulatorFlavor,
            "debug_compiled" => Query::DebugCompiled,
            "smp_support" => Query::SmpSupport,
            "lock_checking" => Query::LockChecking,
            "lock_counting" => Query::LockCounting,
            "allocated_areas" => Query::Vm(Vm::AllocatedAreas),
            "cpu_topology" => Query::CpuTopology(Cpu::Used),
            "defined_cpu_topology"
            | "cpu_topology_used"
            | "cpu_topology_detected"
            | "cpu_topology_defined" => {
                return selected_process_observation_raise(call, ExceptionSpec::Badarg);
            }
            "max_integer" => {
                return match call.return_built(args, &[], |builder| {
                    let value = builder
                        .integer_from_magnitude(false, &crate::numeric::MAX_INTEGER_LIMBS)?;
                    builder.select(value)
                }) {
                    Ok(outcome) => outcome,
                    Err(error) => selected_process_observation_install_failure(call, error),
                };
            }
            "snifs" => {
                return match call.return_built(args, &[], |builder| {
                    let mut list = builder.nil()?;
                    for &(module, function, arity) in crate::CANONICAL_BIFS.iter().rev() {
                        if module == "erlang"
                            && matches!(
                                (function, arity),
                                ("apply", 2) | ("apply", 3) | ("yield", 0)
                            )
                        {
                            continue;
                        }
                        if module.contains('.') {
                            continue;
                        }
                        let m = builder.atom(Atom::known(module))?;
                        let f = builder.atom(Atom::known(function))?;
                        let a = builder.unsigned_integer(arity as u64)?;
                        let tuple = builder.tuple(&[m, f, a])?;
                        list = builder.cons(tuple, list)?;
                    }
                    builder.select(list)
                }) {
                    Ok(outcome) => outcome,
                    Err(error) => selected_process_observation_install_failure(call, error),
                };
            }
            "port_tasks" | "thread_progress" => {
                return call
                    .return_atom(args, Atom::known("true"))
                    .unwrap_or_else(|_| {
                        selected_process_observation_raise(call, ExceptionSpec::SystemLimit)
                    });
            }
            "io_thread" => {
                return call
                    .return_atom(args, Atom::known("false"))
                    .unwrap_or_else(|_| {
                        selected_process_observation_raise(call, ExceptionSpec::SystemLimit)
                    });
            }
            "update_cpu_info" => {
                return call
                    .return_atom(args, Atom::known("unchanged"))
                    .unwrap_or_else(|_| {
                        selected_process_observation_raise(call, ExceptionSpec::SystemLimit)
                    });
            }
            "ethread_used_tse" => {
                return match call.return_built(args, &[], |builder| {
                    let zero = builder.small(0)?;
                    builder.select(zero)
                }) {
                    Ok(outcome) => outcome,
                    Err(error) => selected_process_observation_install_failure(call, error),
                };
            }
            "emu_args" | "dist_ctrl" => {
                return match call.return_built(args, &[], |builder| {
                    let nil = builder.nil()?;
                    builder.select(nil)
                }) {
                    Ok(outcome) => outcome,
                    Err(error) => selected_process_observation_install_failure(call, error),
                };
            }
            "compile_info" => {
                return match call.return_built(args, &[], |builder| {
                    let nil = builder.nil()?;
                    let mut list = builder.nil()?;
                    for name in ["config_h", "cflags", "ldflags"] {
                        let tag = builder.atom(Atom::known(name))?;
                        let item = builder.tuple(&[tag, nil])?;
                        list = builder.cons(item, list)?;
                    }
                    builder.select(list)
                }) {
                    Ok(outcome) => outcome,
                    Err(error) => selected_process_observation_install_failure(call, error),
                };
            }
            "ethread_info" => {
                return match call.return_built(args, &[], |builder| {
                    let nil = builder.nil()?;
                    let mut list = builder.nil()?;
                    for (desc, val) in [
                        ("Double word native atomics", "no"),
                        ("64-bit native atomics", "yes"),
                        ("32-bit native atomics", "yes"),
                    ] {
                        let mut d = builder.nil()?;
                        for ch in desc.chars().rev() {
                            let cp = builder.small(i64::from(u32::from(ch)))?;
                            d = builder.cons(cp, d)?;
                        }
                        let mut v = builder.nil()?;
                        for ch in val.chars().rev() {
                            let cp = builder.small(i64::from(u32::from(ch)))?;
                            v = builder.cons(cp, v)?;
                        }
                        let item = builder.tuple(&[d, v, nil])?;
                        list = builder.cons(item, list)?;
                    }
                    builder.select(list)
                }) {
                    Ok(outcome) => outcome,
                    Err(error) => selected_process_observation_install_failure(call, error),
                };
            }
            "embedded_3pps" => {
                return match call.return_built(args, &[], |builder| {
                    let mut excluded = builder.nil()?;
                    for name in ["zstd", "zlib", "STL", "ryu", "pcre2", "asmjit"] {
                        let a = builder.atom(Atom::known(name))?;
                        excluded = builder.cons(a, excluded)?;
                    }
                    let nil = builder.nil()?;
                    let map = builder.ordered_atom_map(&[
                        (Atom::known("excluded"), excluded),
                        (Atom::known("included"), nil),
                    ])?;
                    builder.select(map)
                }) {
                    Ok(outcome) => outcome,
                    Err(error) => selected_process_observation_install_failure(call, error),
                };
            }
            "scheduling_statistics" | "total_scheduling_statistics" => {
                return match call.return_built(args, &[], |builder| {
                    let zero = builder.small(0)?;
                    let mut list = builder.nil()?;
                    for name in [
                        "port",
                        "process_low",
                        "process_normal",
                        "process_high",
                        "process_max",
                    ] {
                        let tag = builder.atom(Atom::known(name))?;
                        let item = builder.tuple(&[tag, zero, zero])?;
                        list = builder.cons(item, list)?;
                    }
                    builder.select(list)
                }) {
                    Ok(outcome) => outcome,
                    Err(error) => selected_process_observation_install_failure(call, error),
                };
            }
            "decentralized_counter_groups_map" => Query::Host(Host::DecentralizedCounterGroupsMap),
            "reader_groups_map" => Query::Host(Host::ReaderGroupsMap),
            "cpu_quota" => Query::Host(Host::CpuQuota),
            "check_io" => Query::Host(Host::CheckIo),
            "heap_sizes" => Query::Vm(Vm::HeapSizes),
            "schedulers_state" => Query::Vm(Vm::SchedulersState),
            "all_schedulers_state" => Query::Vm(Vm::AllSchedulersState),
            "sequential_tracer" => Query::Vm(Vm::SequentialTracer),
            "procs" => Query::Vm(Vm::Procs),
            "loaded" => Query::Vm(Vm::Loaded),
            "dist" => Query::Vm(Vm::Dist),
            _ => return selected_process_observation_raise(call, ExceptionSpec::Badarg),
        },
        Ok(Ok(None)) => {
            let parsed = args.with_term_ref(0, |value| {
                let Some(arity) = value.tuple_arity()? else {
                    return Ok::<_, dreamvm_term::RegionSetTermProjectionRejection>(Err(
                        ExceptionSpec::Badarg,
                    ));
                };
                if arity == 0 {
                    return Ok(Err(ExceptionSpec::Badarg));
                }
                let head = value.with_tuple_element(0, |head| head.as_atom())?;
                if matches!(head, Some(Ok(Some(ref atom))) if atom.as_str() == "wordsize") {
                    if arity != 2 {
                        return Ok(Err(ExceptionSpec::Badarg));
                    }
                    return Ok(
                        match value.with_tuple_element(1, |selector| selector.as_atom())? {
                            Some(Ok(Some(atom))) if atom.as_str() == "internal" => {
                                Ok(Query::Identity(Identity::InternalWordSize))
                            }
                            Some(Ok(Some(atom))) if atom.as_str() == "external" => {
                                Ok(Query::Identity(Identity::ExternalWordSize))
                            }
                            Some(Ok(_)) => Err(ExceptionSpec::Badarg),
                            _ => Err(ExceptionSpec::RustPanic),
                        },
                    );
                }
                let is_internal = match head {
                    Some(Ok(Some(ref atom))) if atom.as_str() == "cpu_topology" => false,
                    Some(Ok(Some(ref atom))) if atom.as_str() == "internal_cpu_topology" => true,
                    Some(Ok(_)) => return Ok(Err(ExceptionSpec::Badarg)),
                    _ => return Ok(Err(ExceptionSpec::RustPanic)),
                };
                if arity != 2 {
                    return Ok(Err(ExceptionSpec::Badarg));
                }
                let selector = value.with_tuple_element(1, |selector| selector.as_atom())?;
                Ok(match selector {
                    Some(Ok(Some(atom))) => {
                        let query = match atom.as_str() {
                            "used" => Cpu::Used,
                            "detected" => Cpu::Detected,
                            "defined" => Cpu::Defined,
                            _ => return Ok(Err(ExceptionSpec::Badarg)),
                        };
                        if is_internal {
                            Ok(Query::InternalCpuTopology(query))
                        } else {
                            Ok(Query::CpuTopology(query))
                        }
                    }
                    Some(Ok(None)) => Err(ExceptionSpec::Badarg),
                    _ => Err(ExceptionSpec::RustPanic),
                })
            });
            match parsed {
                Ok(Ok(Ok(query))) => query,
                Ok(Ok(Err(exception))) => {
                    return selected_process_observation_raise(call, exception);
                }
                _ => return selected_process_observation_raise(call, ExceptionSpec::RustPanic),
            }
        }
        _ => return selected_process_observation_raise(call, ExceptionSpec::RustPanic),
    };
    let outcome = call
        .return_atom(args, Atom::known("ok"))
        .unwrap_or_else(|_| selected_process_observation_raise(call, ExceptionSpec::SystemLimit));
    if matches!(&outcome, dreamvm_bif_traits::NativeOutcome::Return(_)) {
        process
            .select_system_info(query)
            .expect("one selected process BIF installs at most one effect");
    }
    outcome
}

// ---------------------------------------------------------------------------
// erlang:statistics/1
// ---------------------------------------------------------------------------

/// Read completed collection work or VM-wide I/O byte totals.
///
/// `statistics(garbage_collection)` returns `{Collections, Words, 0}`.
/// `statistics(io)` returns `{{input, BytesIn}, {output, BytesOut}}`.
/// `statistics(wall_clock)` and `statistics(reductions)` return
/// `{Total, SinceLastCall}` from independent VM-wide baselines. Reductions
/// include work folded at completed scheduling boundaries. Exact reductions
/// also include the caller's current slot work, with an independent baseline.
/// `statistics(run_queue)` observes queued normal-scheduler work.
/// `statistics(context_switches)` returns `{OpenedProcessSlots, 0}`.
/// `statistics(microstate_accounting)` returns maps for normal scheduler homes
/// with measured `aux`, `emulator`, `gc`, `other`, and `sleep` counters.
/// `statistics(runtime)` reports user CPU milliseconds attributed to BEAM
/// scheduler steps and completed VM-attributed blocking callbacks. Other work outside those
/// boundaries is currently omitted. Hosts without user-mode thread sampling
/// raise `notsup`.
/// The current VM's accounting owners supply these observations.
/// Terminal, file, and modern socket NIF traffic bypasses port accounting,
/// matching OTP 29's `io.c` and `erl_bif_info.c::statistics_1`.
#[bif(
    module = "erlang",
    name = "statistics",
    arity = 1,
    cost = 1,
    wants_process = true
)]
fn bif_statistics_selected<'call>(
    caller: &Pid,
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    process: &mut ProcessBifContext<'_>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    use dreamvm_process::process_bif::SelectedStatisticsQuery as Query;
    if process.current_pid() != Some(caller) {
        return selected_process_observation_raise(call, ExceptionSpec::RustPanic);
    }
    let query = match args.with_term_ref(0, |value| value.as_atom()) {
        Ok(Ok(Some(key))) => match key.as_str() {
            "garbage_collection" => Query::GarbageCollection,
            "io" => Query::Io,
            "wall_clock" => Query::WallClock,
            "reductions" => Query::Reductions,
            "exact_reductions" => Query::ExactReductions,
            "run_queue" => Query::RunQueue,
            "run_queues" => Query::RunQueues,
            "runtime" => Query::Runtime,
            "context_switches" => Query::ContextSwitches,
            "microstate_accounting" => Query::MicrostateAccounting,
            "run_queue_lengths" => Query::RunQueueLengths {
                active: false,
                all: false,
            },
            "run_queue_lengths_all" => Query::RunQueueLengths {
                active: false,
                all: true,
            },
            "active_tasks" => Query::RunQueueLengths {
                active: true,
                all: false,
            },
            "active_tasks_all" => Query::RunQueueLengths {
                active: true,
                all: true,
            },
            "total_run_queue_lengths" => Query::TotalRunQueueLengths {
                active: false,
                all: false,
            },
            "total_run_queue_lengths_all" => Query::TotalRunQueueLengths {
                active: false,
                all: true,
            },
            "total_active_tasks" => Query::TotalRunQueueLengths {
                active: true,
                all: false,
            },
            "total_active_tasks_all" => Query::TotalRunQueueLengths {
                active: true,
                all: true,
            },
            "scheduler_wall_time" => Query::SchedulerWallTime { all: false },
            "scheduler_wall_time_all" => Query::SchedulerWallTime { all: true },
            _ => return selected_process_observation_raise(call, ExceptionSpec::Badarg),
        },
        Ok(Ok(None)) => return selected_process_observation_raise(call, ExceptionSpec::Badarg),
        _ => return selected_process_observation_raise(call, ExceptionSpec::RustPanic),
    };
    let outcome = call
        .return_atom(args, Atom::known("ok"))
        .unwrap_or_else(|rejection| {
            use dreamvm_bif_traits::NativeCallInstallRejection;
            let exception = match rejection {
                NativeCallInstallRejection::Allocation
                | NativeCallInstallRejection::Build(
                    dreamvm_term::RegionSetTermBuildRejection::Allocation
                    | dreamvm_term::RegionSetTermBuildRejection::Capacity,
                ) => ExceptionSpec::SystemLimit,
                _ => ExceptionSpec::RustPanic,
            };
            selected_process_observation_raise(call, exception)
        });
    if matches!(&outcome, dreamvm_bif_traits::NativeOutcome::Return(_)) {
        process
            .select_statistics(query)
            .expect("one selected process BIF installs at most one effect");
    }
    outcome
}

// ---------------------------------------------------------------------------
// erlang:node/0
// ---------------------------------------------------------------------------

/// `erlang:node/0` returns the live node atom for the calling VM.
///
/// A scheduler starts node-neutral. Distribution activation publishes the
/// configured node through the shared identity domain. OTP source:
/// `erts/emulator/beam/bif.c` `node_0` / `erts_this_node`.
#[bif(
    module = "erlang",
    name = "node",
    arity = 0,
    cost = 1,
    wants_process = true
)]
fn bif_node_0_selected<'call>(
    _caller: &Pid,
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    process: &mut ProcessBifContext<'_>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let node = crate::lifecycle::live_node_atom().unwrap_or_else(|| process.local_node());
    match call.return_atom(args, node) {
        Ok(outcome) => outcome,
        Err(_) => call
            .raise(ExceptionSpec::SystemLimit)
            .expect("a rejected node build leaves the exception terminal available"),
    }
}

fn selected_identity_channel(
    process: &mut ProcessBifContext<'_>,
    node: &Atom,
) -> Result<u32, ExceptionSpec> {
    if process.is_local_node(node) {
        return Ok(0);
    }
    process
        .intern_atom_name(node.as_str())
        .map_err(|_| ExceptionSpec::SystemLimit)?;
    dreamvm_term::atom_registry::try_intern_atom(node)
        .map(|atom| atom.index())
        .map_err(|_| ExceptionSpec::SystemLimit)
}

fn selected_text_node(
    process: &ProcessBifContext<'_>,
    channel: u64,
) -> Result<Option<(Atom, u32)>, ExceptionSpec> {
    if channel == 0 {
        return Ok(None);
    }
    let channel = u32::try_from(channel).map_err(|_| ExceptionSpec::Badarg)?;
    let node = process
        .text_channel_atom(channel)
        .ok_or(ExceptionSpec::Badarg)?;
    if process.is_local_node(&node) {
        return Ok(None);
    }
    let creation = process
        .identity_domain()
        .connected_node_entry(&node)
        .ok_or(ExceptionSpec::Badarg)?
        .creation;
    Ok(Some((node, creation)))
}

fn selected_identity_bytes(args: BifArgs<'_>, limit: usize) -> Result<Vec<u8>, ExceptionSpec> {
    args.with_term_ref(0, |term| {
        let mut bytes = Vec::new();
        bytes
            .try_reserve_exact(limit)
            .map_err(|_| ExceptionSpec::SystemLimit)?;
        let mut invalid = false;
        let visit = term
            .visit_list(limit + 1, |item| {
                let TermRefListItem::Element(value) = item else {
                    invalid = true;
                    return false;
                };
                let Some(byte) = value.as_small().and_then(|value| u8::try_from(value).ok()) else {
                    invalid = true;
                    return false;
                };
                if bytes.len() == limit {
                    invalid = true;
                    return false;
                }
                bytes.push(byte);
                true
            })
            .map_err(|_| ExceptionSpec::RustPanic)?;
        if invalid || !matches!(visit, RegionSetListVisit::Proper { .. }) {
            return Err(ExceptionSpec::Badarg);
        }
        // OTP parses a C string after copying the entire bounded proper list.
        if let Some(nul) = bytes.iter().position(|byte| *byte == 0) {
            bytes.truncate(nul);
        }
        Ok(bytes)
    })
    .map_err(|_| ExceptionSpec::RustPanic)?
}

fn text_decimal(bytes: &[u8]) -> Option<u64> {
    if bytes.is_empty() || !bytes.iter().all(u8::is_ascii_digit) {
        return None;
    }
    Some(bytes.iter().fold(0u64, |value, byte| {
        value.wrapping_mul(10).wrapping_add(u64::from(byte - b'0'))
    }))
}

fn selected_identity_text<'call>(
    kind: u8,
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    process: &mut ProcessBifContext<'_>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let text = args
        .with_term_ref(0, |term| -> Result<Vec<u8>, ExceptionSpec> {
            match kind {
                0 => {
                    let reference = if let Some(reference) = term
                        .with_ordinary_ref(Clone::clone)
                        .map_err(|_| ExceptionSpec::RustPanic)?
                    {
                        reference
                    } else {
                        term.with_magic_ref(|reference| reference.save_text_identity())
                            .map_err(|_| ExceptionSpec::RustPanic)?
                            .ok_or(ExceptionSpec::Badarg)?
                            .map_err(|_| ExceptionSpec::Badarg)?
                    };
                    let channel = selected_identity_channel(process, &reference.node_atom())?;
                    Ok(crate::term_printer::format_reference_identity(
                        channel, &reference,
                    ))
                }
                1 => {
                    let pid = term
                        .with_pid(Clone::clone)
                        .map_err(|_| ExceptionSpec::RustPanic)?
                        .ok_or(ExceptionSpec::Badarg)?;
                    let channel = selected_identity_channel(process, &pid.node_atom())?;
                    Ok(crate::term_printer::format_pid_identity(channel, &pid))
                }
                _ => {
                    let port = term
                        .as_port()
                        .map_err(|_| ExceptionSpec::RustPanic)?
                        .ok_or(ExceptionSpec::Badarg)?;
                    let channel = selected_identity_channel(process, &port.node_atom())?;
                    Ok(crate::term_printer::format_port_identity(channel, &port))
                }
            }
        })
        .map_err(|_| ExceptionSpec::RustPanic)
        .and_then(|text| text);
    let text = match text {
        Ok(text) => text,
        Err(error) => return selected_process_observation_raise(call, error),
    };
    match call.return_built(args, &[], move |builder| {
        let mut list = builder.nil()?;
        for byte in text.into_iter().rev() {
            let head = builder.small(i64::from(byte))?;
            list = builder.cons(head, list)?;
        }
        builder.select(list)
    }) {
        Ok(outcome) => outcome,
        Err(error) => selected_process_observation_install_failure(call, error),
    }
}

fn selected_parse_identity<'call>(
    kind: u8,
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    process: &mut ProcessBifContext<'_>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let parsed = (|| -> Result<_, ExceptionSpec> {
        let bytes = selected_identity_bytes(
            args,
            match kind {
                0 => 71,
                1 => 64,
                _ => 38,
            },
        )?;
        let prefix: &[u8] = match kind {
            0 => b"#Ref<",
            1 => b"<",
            _ => b"#Port<",
        };
        let inner = bytes
            .strip_prefix(prefix)
            .and_then(|bytes| bytes.strip_suffix(b">"))
            .ok_or(ExceptionSpec::Badarg)?;
        let mut numbers: smallvec::SmallVec<[u64; 6]> = smallvec::SmallVec::new();
        for part in inner.split(|byte| *byte == b'.') {
            if numbers.len() == 6 {
                return Err(ExceptionSpec::Badarg);
            }
            numbers.push(text_decimal(part).ok_or(ExceptionSpec::Badarg)?);
        }
        if !match kind {
            0 => (2..=6).contains(&numbers.len()),
            1 => numbers.len() == 3,
            _ => numbers.len() == 2,
        } {
            return Err(ExceptionSpec::Badarg);
        }
        if kind == 2 {
            numbers[0] = u64::from(numbers[0] as u32);
        }
        if kind == 0 && numbers.iter().any(|value| *value > u64::from(u32::MAX)) {
            return Err(ExceptionSpec::Badarg);
        }
        let remote = selected_text_node(process, numbers[0])?;
        Ok((numbers, remote))
    })();
    let (numbers, remote) = match parsed {
        Ok(value) => value,
        Err(error) => return selected_process_observation_raise(call, error),
    };
    let domain = process.identity_domain();
    let result = match kind {
        1 => {
            let pid = match remote {
                Some((node, creation)) => Ok(Pid::external(erly_symbols::Pid::new(
                    node,
                    numbers[1] as u32,
                    numbers[2] as u32,
                    creation,
                ))),
                None => u32::try_from(numbers[1])
                    .ok()
                    .zip(u32::try_from(numbers[2]).ok())
                    .and_then(|(id, serial)| domain.mint_pid(id, serial).ok())
                    .ok_or(()),
            };
            match pid {
                Ok(pid) => call.return_pid(args, pid),
                Err(()) => return selected_process_observation_raise(call, ExceptionSpec::Badarg),
            }
        }
        2 => {
            let port = match remote {
                Some((node, creation)) => Ok(Port::external(erly_symbols::Port::new(
                    node, numbers[1], creation,
                ))),
                None => domain.mint_port(numbers[1]).map_err(|_| ()),
            };
            let port = match port {
                Ok(port) => port,
                Err(()) => return selected_process_observation_raise(call, ExceptionSpec::Badarg),
            };
            call.return_built(args, &[], move |builder| {
                let value = builder.port(port)?;
                builder.select(value)
            })
        }
        _ => {
            let mut ids_storage = [0u32; 5];
            let ids = &mut ids_storage[..numbers.len() - 1];
            for (destination, value) in ids.iter_mut().zip(numbers[1..].iter().rev()) {
                *destination = *value as u32;
            }
            let (reference, payload) = match remote {
                Some((node, creation)) => {
                    let reference = erly_symbols::Ref::new(node, creation, ids)
                        .expect("validated ETF reference words");
                    (Ref::external(reference), None)
                }
                None => {
                    let Some(total) = process.text_ref_scheduler_count() else {
                        return selected_process_observation_raise(
                            call,
                            ExceptionSpec::SystemLimit,
                        );
                    };
                    let classified = domain.classify_local_text_ref(ids, total).ok();
                    let Some(classified) = classified else {
                        return selected_process_observation_raise(call, ExceptionSpec::Badarg);
                    };
                    let kind = classified.kind();
                    let reference = match domain.materialize_local_text_ref(classified) {
                        Ok(reference) => reference,
                        Err(_) => {
                            return selected_process_observation_raise(call, ExceptionSpec::Badarg);
                        }
                    };
                    let payload = if kind == LocalTextRefKind::MagicCandidate {
                        domain.recover_magic_reference(&reference)
                    } else {
                        None
                    };
                    (reference, payload)
                }
            };
            call.return_built(args, &[], move |builder| {
                let value = match payload {
                    Some(payload) => builder.magic_reference(reference, payload)?,
                    None => builder.reference(reference)?,
                };
                builder.select(value)
            })
        }
    };
    match result {
        Ok(outcome) => outcome,
        Err(error) => selected_process_observation_install_failure(call, error),
    }
}

/// Canonical OTP textual identity conversion through the lexical resident call.
#[bif(
    module = "erlang",
    name = "ref_to_list",
    arity = 1,
    cost = 1,
    wants_process = true
)]
fn bif_ref_to_list_selected<'call>(
    _caller: &Pid,
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    process: &mut ProcessBifContext<'_>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_identity_text(0, call, args, process)
}

/// Canonical OTP textual identity conversion through the lexical resident call.
#[bif(
    module = "erlang",
    name = "pid_to_list",
    arity = 1,
    cost = 1,
    wants_process = true
)]
fn bif_pid_to_list_selected<'call>(
    _caller: &Pid,
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    process: &mut ProcessBifContext<'_>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_identity_text(1, call, args, process)
}

/// Canonical OTP textual identity conversion through the lexical resident call.
#[bif(
    module = "erlang",
    name = "port_to_list",
    arity = 1,
    cost = 1,
    wants_process = true
)]
fn bif_port_to_list_selected<'call>(
    _caller: &Pid,
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    process: &mut ProcessBifContext<'_>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_identity_text(2, call, args, process)
}

/// Canonical OTP textual identity conversion through the lexical resident call.
#[bif(
    module = "erlang",
    name = "list_to_ref",
    arity = 1,
    cost = 1,
    wants_process = true
)]
fn bif_list_to_ref_selected<'call>(
    _caller: &Pid,
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    process: &mut ProcessBifContext<'_>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_parse_identity(0, call, args, process)
}

/// Canonical OTP textual identity conversion through the lexical resident call.
#[bif(
    module = "erlang",
    name = "list_to_pid",
    arity = 1,
    cost = 1,
    wants_process = true
)]
fn bif_list_to_pid_selected<'call>(
    _caller: &Pid,
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    process: &mut ProcessBifContext<'_>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_parse_identity(1, call, args, process)
}

/// Canonical OTP textual identity conversion through the lexical resident call.
#[bif(
    module = "erlang",
    name = "list_to_port",
    arity = 1,
    cost = 1,
    wants_process = true
)]
fn bif_list_to_port_selected<'call>(
    _caller: &Pid,
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    process: &mut ProcessBifContext<'_>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_parse_identity(2, call, args, process)
}

// erlang:send/2,3 and callable !/2 enter the same selected interpreter
// transaction as the send opcode, retaining its original arguments and reply.

// ---------------------------------------------------------------------------
// Chain B trace helper: emit spawn event
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// erts_internal:is_system_process/1
// ---------------------------------------------------------------------------

/// Query the target owner's immutable system-process classification.
///
/// Dead and stale local PIDs return false. Foreign PIDs and non-PIDs raise
/// badarg, matching OTP `erl_bif_info.c::erts_internal_is_system_process_1`.
#[bif(
    module = "erts_internal",
    name = "is_system_process",
    arity = 1,
    cost = 1,
    wants_process = true
)]
fn bif_erts_internal_is_system_process_selected<'call>(
    caller: &Pid,
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    process: &mut ProcessBifContext<'_>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let target = match args.with_term_ref(0, |value| value.with_pid(Clone::clone)) {
        Ok(Ok(Some(pid))) => pid,
        Ok(Ok(None)) => return selected_process_observation_raise(call, ExceptionSpec::Badarg),
        _ => return selected_process_observation_raise(call, ExceptionSpec::RustPanic),
    };
    if !process.is_local_pid(&target) {
        if !process.is_local_node(&target.node_atom()) {
            return selected_process_observation_raise(call, ExceptionSpec::Badarg);
        }
        return call
            .return_atom(args, Atom::known("false"))
            .unwrap_or_else(|error| selected_process_observation_install_failure(call, error));
    }
    if &target == caller {
        let Some(value) = process.current_system_process() else {
            return selected_process_observation_raise(call, ExceptionSpec::RustPanic);
        };
        return call
            .return_atom(args, Atom::known(if value { "true" } else { "false" }))
            .unwrap_or_else(|error| selected_process_observation_install_failure(call, error));
    }
    let wait = match process.select_system_process_query(target) {
        Ok(wait) => wait,
        Err(()) => return selected_process_observation_raise(call, ExceptionSpec::RustPanic),
    };
    dreamvm_bif_traits::NativeOutcome::TrapFuture(Box::pin(async move {
        let value = wait.await;
        dreamvm_error::TrapCompletion::Resume(dreamvm_error::resume::return_build(move |builder| {
            let value = builder.atom(Atom::known(if value { "true" } else { "false" }))?;
            builder.select_result(value)
        }))
    }))
}

// ---------------------------------------------------------------------------
// erlang:spawn_opt/4
// ---------------------------------------------------------------------------

const SPAWN_OPT4_COST: u32 = 5;

#[derive(Clone, Copy)]
enum SelectedSpawnParseFailure {
    Badarg,
    SystemLimit,
    Invariant,
}

#[derive(Default)]
struct SelectedSpawnOptions {
    opts: SpawnOpts,
    scheduler: Option<usize>,
    link: Option<dreamvm_process::SelectedLocalSpawnLink>,
    monitor: Option<dreamvm_process::SelectedLocalSpawnMonitor>,
    asynchronous: Option<dreamvm_process::SelectedLocalSpawnReply>,
}

fn selected_spawn_projection_failure(
    rejection: dreamvm_term::RegionSetTermProjectionRejection,
) -> SelectedSpawnParseFailure {
    match rejection {
        dreamvm_term::RegionSetTermProjectionRejection::Allocation => {
            SelectedSpawnParseFailure::SystemLimit
        }
        _ => SelectedSpawnParseFailure::Invariant,
    }
}

fn selected_spawn_list_end(end: RegionSetListVisit) -> Result<usize, SelectedSpawnParseFailure> {
    match end {
        RegionSetListVisit::Proper { elements } => Ok(elements),
        RegionSetListVisit::Improper { .. }
        | RegionSetListVisit::Stopped { .. }
        | RegionSetListVisit::Limit { .. }
        | RegionSetListVisit::Cycle { .. } => Err(SelectedSpawnParseFailure::Badarg),
    }
}

fn selected_spawn_atom(value: TermRef<'_>) -> Result<Option<Atom>, SelectedSpawnParseFailure> {
    value.as_atom().map_err(selected_spawn_projection_failure)
}

fn selected_spawn_tuple_key(value: TermRef<'_>) -> Result<Option<Atom>, SelectedSpawnParseFailure> {
    if value
        .tuple_arity()
        .map_err(selected_spawn_projection_failure)?
        != Some(2)
    {
        return Ok(None);
    }
    value
        .with_tuple_element(0, selected_spawn_atom)
        .map_err(selected_spawn_projection_failure)?
        .ok_or(SelectedSpawnParseFailure::Invariant)?
}

fn selected_spawn_small_nonnegative(
    value: TermRef<'_>,
) -> Result<usize, SelectedSpawnParseFailure> {
    value
        .as_small()
        .and_then(|value| usize::try_from(value).ok())
        .ok_or(SelectedSpawnParseFailure::Badarg)
}

fn selected_spawn_bool(value: TermRef<'_>) -> Result<bool, SelectedSpawnParseFailure> {
    match selected_spawn_atom(value)?.as_ref().map(Atom::as_str) {
        Some("true") => Ok(true),
        Some("false") => Ok(false),
        _ => Err(SelectedSpawnParseFailure::Badarg),
    }
}

fn selected_spawn_link_options(value: TermRef<'_>) -> Result<bool, SelectedSpawnParseFailure> {
    let mut priority = false;
    let mut failure = None;
    let end = value
        .visit_list(usize::MAX, |item| match item {
            TermRefListItem::Element(value) => {
                match selected_spawn_atom(value) {
                    Ok(Some(atom)) if atom.as_str() == "priority" => priority = true,
                    Ok(_) => failure = Some(SelectedSpawnParseFailure::Badarg),
                    Err(error) => failure = Some(error),
                }
                failure.is_none()
            }
            TermRefListItem::ImproperTail(_) => {
                failure = Some(SelectedSpawnParseFailure::Badarg);
                false
            }
        })
        .map_err(selected_spawn_projection_failure)?;
    if let Some(failure) = failure {
        return Err(failure);
    }
    selected_spawn_list_end(end)?;
    Ok(priority)
}

fn selected_spawn_monitor_options(
    value: TermRef<'_>,
    option_index: usize,
) -> Result<dreamvm_process::SelectedLocalSpawnMonitor, SelectedSpawnParseFailure> {
    use dreamvm_process::{SelectedLocalSpawnAliasMode as AliasMode, SelectedSpawnTagPath};

    let mut monitor = dreamvm_process::SelectedLocalSpawnMonitor {
        priority: false,
        alias: None,
        tag_path: None,
    };
    let mut failure = None;
    let mut nested_index = 0usize;
    let end = value
        .visit_list(usize::MAX, |item| match item {
            TermRefListItem::Element(option) => {
                let parsed = (|| {
                    if let Some(atom) = selected_spawn_atom(option)? {
                        return if atom.as_str() == "priority" {
                            monitor.priority = true;
                            Ok(())
                        } else {
                            Err(SelectedSpawnParseFailure::Badarg)
                        };
                    }
                    let key = selected_spawn_tuple_key(option)?
                        .ok_or(SelectedSpawnParseFailure::Badarg)?;
                    match key.as_str() {
                        "tag" => {
                            monitor.tag_path = Some(SelectedSpawnTagPath {
                                option_index,
                                monitor_option_index: nested_index,
                            });
                            Ok(())
                        }
                        "alias" => {
                            let mode = option
                                .with_tuple_element(1, selected_spawn_atom)
                                .map_err(selected_spawn_projection_failure)?
                                .ok_or(SelectedSpawnParseFailure::Invariant)??
                                .ok_or(SelectedSpawnParseFailure::Badarg)?;
                            monitor.alias = Some(match mode.as_str() {
                                "demonitor" => AliasMode::Demonitor,
                                "reply_demonitor" => AliasMode::ReplyDemonitor,
                                "explicit_unalias" => AliasMode::ExplicitUnalias,
                                _ => return Err(SelectedSpawnParseFailure::Badarg),
                            });
                            Ok(())
                        }
                        _ => Err(SelectedSpawnParseFailure::Badarg),
                    }
                })();
                if let Err(error) = parsed {
                    failure = Some(error);
                }
                nested_index += 1;
                failure.is_none()
            }
            TermRefListItem::ImproperTail(_) => {
                failure = Some(SelectedSpawnParseFailure::Badarg);
                false
            }
        })
        .map_err(selected_spawn_projection_failure)?;
    if let Some(failure) = failure {
        return Err(failure);
    }
    selected_spawn_list_end(end)?;
    Ok(monitor)
}

fn selected_spawn_option(
    option: TermRef<'_>,
    option_index: usize,
    parsed: &mut SelectedSpawnOptions,
) -> Result<(), SelectedSpawnParseFailure> {
    use dreamvm_process::SelectedLocalSpawnLink;

    if let Some(atom) = selected_spawn_atom(option)? {
        return match atom.as_str() {
            "link" => {
                // OTP's bare `link` sets SPO_LINK without clearing the
                // link_oflags installed by an earlier tuple-form option.
                parsed
                    .link
                    .get_or_insert(SelectedLocalSpawnLink { priority: false });
                Ok(())
            }
            "monitor" => {
                parsed.monitor = Some(dreamvm_process::SelectedLocalSpawnMonitor {
                    priority: false,
                    alias: None,
                    tag_path: None,
                });
                Ok(())
            }
            _ => Err(SelectedSpawnParseFailure::Badarg),
        };
    }
    let key = selected_spawn_tuple_key(option)?.ok_or(SelectedSpawnParseFailure::Badarg)?;
    option
        .with_tuple_element(1, |value| {
            match key.as_str() {
                "link" => {
                    parsed.link = Some(SelectedLocalSpawnLink {
                        priority: selected_spawn_link_options(value)?,
                    });
                }
                "monitor" => {
                    parsed.monitor = Some(selected_spawn_monitor_options(value, option_index)?);
                }
                "priority" => {
                    let priority =
                        selected_spawn_atom(value)?.ok_or(SelectedSpawnParseFailure::Badarg)?;
                    parsed.opts.priority = Some(match priority.as_str() {
                        "max" => ProcessPriority::Max,
                        "high" => ProcessPriority::High,
                        "normal" => ProcessPriority::Normal,
                        "low" => ProcessPriority::Low,
                        _ => return Err(SelectedSpawnParseFailure::Badarg),
                    });
                }
                "min_heap_size" => {
                    parsed.opts.min_heap_size = Some(selected_spawn_small_nonnegative(value)?);
                }
                "min_bin_vheap_size" => {
                    parsed.opts.min_bin_vheap_size = Some(selected_spawn_small_nonnegative(value)?);
                }
                "fullsweep_after" => {
                    parsed.opts.fullsweep_after =
                        Some((selected_spawn_small_nonnegative(value)? as u16) as u32);
                }
                "max_heap_size" => {
                    let heap_plan = selected_max_heap_size(value).map_err(|error| match error {
                        SelectedProcessFlagParseFailure::Badarg
                        | SelectedProcessFlagParseFailure::BadOption => {
                            SelectedSpawnParseFailure::Badarg
                        }
                        SelectedProcessFlagParseFailure::SystemLimit => {
                            SelectedSpawnParseFailure::SystemLimit
                        }
                        SelectedProcessFlagParseFailure::Invariant => {
                            SelectedSpawnParseFailure::Invariant
                        }
                    })?;
                    let SelectedProcessFlag::MaxHeapSize {
                        size,
                        kill,
                        error_logger,
                        include_shared_binaries,
                    } = heap_plan
                    else {
                        unreachable!("the max-heap parser only returns max-heap plans")
                    };
                    parsed.opts.max_heap_size = size;
                    parsed.opts.max_heap_size_kill = kill;
                    parsed.opts.max_heap_size_error_logger = error_logger;
                    parsed.opts.max_heap_size_include_shared_binaries = include_shared_binaries;
                }
                "message_queue_data" => {
                    let atom =
                        selected_spawn_atom(value)?.ok_or(SelectedSpawnParseFailure::Badarg)?;
                    parsed.opts.message_queue_data_off_heap = Some(match atom.as_str() {
                        "off_heap" => true,
                        "on_heap" => false,
                        _ => return Err(SelectedSpawnParseFailure::Badarg),
                    });
                }
                "async_dist" => parsed.opts.async_dist = Some(selected_spawn_bool(value)?),
                "scheduler" => {
                    let scheduler = selected_spawn_small_nonnegative(value)?;
                    let total = crate::vm_registries::current_or_fallback()
                        .total_schedulers
                        .load(std::sync::atomic::Ordering::Acquire);
                    if scheduler > total {
                        return Err(SelectedSpawnParseFailure::Badarg);
                    }
                    parsed.scheduler = Some(scheduler);
                }
                _ => return Err(SelectedSpawnParseFailure::Badarg),
            }
            Ok(())
        })
        .map_err(selected_spawn_projection_failure)?
        .ok_or(SelectedSpawnParseFailure::Invariant)?
}

/// Create a local child through the rooted spawn transaction.
///
/// OTP `bif.c::spawn_3` uses the default spawn options.
/// The scheduler publishes the caller PID result and child together.
#[bif(
    module = "erlang",
    name = "spawn",
    arity = 3,
    cost = 5,
    wants_process = true
)]
fn bif_spawn_3_selected<'call>(
    caller: &Pid,
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    process: &mut ProcessBifContext<'_>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_spawn_mfa(caller, call, args, process, None, false, false)
}

/// Create a local child through the rooted spawn transaction.
///
/// OTP `bif.c::spawn_link_3` uses the default spawn options with SPO_LINK.
/// The scheduler publishes the caller PID result and child together.
#[bif(
    module = "erlang",
    name = "spawn_link",
    arity = 3,
    cost = 5,
    wants_process = true
)]
fn bif_spawn_link_3_selected<'call>(
    caller: &Pid,
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    process: &mut ProcessBifContext<'_>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_spawn_mfa(caller, call, args, process, None, true, false)
}

/// Spawn a system child with its immutable classification set before publication.
///
/// OTP `erl_init.c::erts_internal_spawn_system_process_3` uses default spawn
/// options and `erl_spawn_system_process` classifies the new private process.
#[bif(
    module = "erts_internal",
    name = "spawn_system_process",
    arity = 3,
    cost = 5,
    wants_process = true
)]
fn bif_spawn_system_process_3_selected<'call>(
    caller: &Pid,
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    process: &mut ProcessBifContext<'_>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_spawn_mfa(caller, call, args, process, None, false, true)
}

/// Select one local child admission while the lexical argument cohort still
/// roots its exact MFA arguments and option terms. The scheduler replaces the
/// private placeholder with the PID terminal before publishing the child.
/// Invalid options retain OTP's `badopt` diagnostic cause, including calls
/// whose module, function or argument list is also invalid.
#[bif(
    module = "erlang",
    name = "spawn_opt",
    arity = 4,
    cost = SPAWN_OPT4_COST,
    wants_process = true
)]
fn bif_spawn_opt_4_selected<'call>(
    caller: &Pid,
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    process: &mut ProcessBifContext<'_>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_spawn_mfa(caller, call, args, process, Some(3), false, false)
}

fn selected_spawn_mfa<'call>(
    caller: &Pid,
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    process: &mut ProcessBifContext<'_>,
    options_argument: Option<usize>,
    link: bool,
    system_process: bool,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    if process.current_pid() != Some(caller) {
        return selected_process_observation_raise(call, ExceptionSpec::RustPanic);
    }
    let mut parsed = SelectedSpawnOptions {
        link: link.then_some(dreamvm_process::SelectedLocalSpawnLink { priority: false }),
        ..Default::default()
    };
    // OTP bif.c::spawn_opt_4 parses options independently of the MFA. Bad
    // argument types still take precedence, but retain the badopt cause when
    // the same call also has invalid options.
    let options = if let Some(options_argument) = options_argument {
        (|| {
            let mut option_failure = None;
            let mut option_index = 0usize;
            let end = args
                .with_term_ref(options_argument, |options| {
                    options.visit_list(usize::MAX, |item| match item {
                        TermRefListItem::Element(option) => {
                            if let Err(failure) =
                                selected_spawn_option(option, option_index, &mut parsed)
                            {
                                option_failure = Some(failure);
                            }
                            option_index += 1;
                            option_failure.is_none()
                        }
                        TermRefListItem::ImproperTail(_) => {
                            option_failure = Some(SelectedSpawnParseFailure::Badarg);
                            false
                        }
                    })
                })
                .map_err(|_| SelectedSpawnParseFailure::Invariant)?
                .map_err(selected_spawn_projection_failure)?;
            if let Some(failure) = option_failure {
                return Err(failure);
            }
            selected_spawn_list_end(end).map(|_| ())
        })()
    } else {
        Ok(())
    };
    let bad_options = match options {
        Ok(()) => parsed.opts.max_heap_size.is_some_and(|maximum| {
            maximum > 0
                && maximum < process.effective_local_spawn_min_heap_size(parsed.opts.min_heap_size)
        }),
        Err(SelectedSpawnParseFailure::Badarg) => true,
        Err(SelectedSpawnParseFailure::SystemLimit) => {
            return selected_process_observation_raise(call, ExceptionSpec::SystemLimit);
        }
        Err(SelectedSpawnParseFailure::Invariant) => {
            return selected_process_observation_raise(call, ExceptionSpec::RustPanic);
        }
    };
    let reject = |failure| match failure {
        SelectedSpawnParseFailure::Badarg if bad_options => ExceptionSpec::BadOption,
        SelectedSpawnParseFailure::Badarg => ExceptionSpec::Badarg,
        SelectedSpawnParseFailure::SystemLimit => ExceptionSpec::SystemLimit,
        SelectedSpawnParseFailure::Invariant => ExceptionSpec::RustPanic,
    };
    let module = match args.with_term_ref(0, selected_spawn_atom) {
        Ok(Ok(Some(module))) => module,
        Ok(Ok(None)) => {
            return selected_process_observation_raise(
                call,
                reject(SelectedSpawnParseFailure::Badarg),
            );
        }
        Ok(Err(failure)) => return selected_process_observation_raise(call, reject(failure)),
        Err(_) => return selected_process_observation_raise(call, ExceptionSpec::RustPanic),
    };
    let function = match args.with_term_ref(1, selected_spawn_atom) {
        Ok(Ok(Some(function))) => function,
        Ok(Ok(None)) => {
            return selected_process_observation_raise(
                call,
                reject(SelectedSpawnParseFailure::Badarg),
            );
        }
        Ok(Err(failure)) => return selected_process_observation_raise(call, reject(failure)),
        Err(_) => return selected_process_observation_raise(call, ExceptionSpec::RustPanic),
    };
    let arg_list = args.with_term_ref(2, |list| {
        list.visit_list(usize::MAX, |_| true)
            .map_err(selected_spawn_projection_failure)
            .and_then(selected_spawn_list_end)
    });
    let arity = match arg_list {
        Ok(Ok(arity)) => arity,
        Ok(Err(failure)) => return selected_process_observation_raise(call, reject(failure)),
        Err(_) => return selected_process_observation_raise(call, ExceptionSpec::RustPanic),
    };
    if bad_options {
        return selected_process_observation_raise(call, ExceptionSpec::BadOption);
    }
    let request = dreamvm_process::SelectedLocalSpawnRequest {
        module,
        function,
        args_argument: 2,
        options_argument,
        arity,
        system_process,
        opts: parsed.opts,
        scheduler: parsed.scheduler,
        link: parsed.link,
        monitor: parsed.monitor,
        asynchronous: parsed.asynchronous,
    };
    let outcome = match call.return_atom(args, Atom::known("ok")) {
        Ok(outcome) => outcome,
        Err(failure) => return selected_process_observation_install_failure(call, failure),
    };
    if matches!(&outcome, dreamvm_bif_traits::NativeOutcome::Return(_)) {
        process
            .select_local_spawn(request)
            .expect("one selected process BIF installs at most one effect");
    }
    outcome
}

/// Request a local asynchronous child through the same rooted spawn transaction.
#[bif(module = "erts_internal", name = "spawn_request", arity = 4,
      cost = SPAWN_OPT4_COST, wants_process = true)]
fn bif_spawn_request_4_selected<'call>(
    caller: &Pid,
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    process: &mut ProcessBifContext<'_>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_spawn_request_mfa(caller, call, args, process)
}

fn selected_spawn_request_atom<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    atom: &'static str,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    match call.return_atom(args, Atom::known(atom)) {
        Ok(outcome) => outcome,
        Err(failure) => selected_process_observation_install_failure(call, failure),
    }
}

fn selected_spawn_request_option(
    option: TermRef<'_>,
    option_index: usize,
    parsed: &mut SelectedSpawnOptions,
) -> Result<(), SelectedSpawnParseFailure> {
    let key = selected_spawn_tuple_key(option)?;
    if key
        .as_ref()
        .is_some_and(|key| matches!(key.as_str(), "reply" | "reply_tag"))
    {
        return option
            .with_tuple_element(1, |value| {
                let reply = parsed.asynchronous.as_mut().expect("async policy");
                if key.as_ref().is_some_and(|key| key.as_str() == "reply_tag") {
                    reply.tag_option_index = Some(option_index);
                    return Ok(());
                }
                let mode = selected_spawn_atom(value)?.ok_or(SelectedSpawnParseFailure::Badarg)?;
                (reply.success, reply.error) = match mode.as_str() {
                    "yes" => (true, true),
                    "no" => (false, false),
                    "success_only" => (true, false),
                    "error_only" => (false, true),
                    _ => return Err(SelectedSpawnParseFailure::Badarg),
                };
                Ok(())
            })
            .map_err(selected_spawn_projection_failure)?
            .ok_or(SelectedSpawnParseFailure::Invariant)?;
    }
    selected_spawn_option(option, option_index, parsed)
}

fn selected_spawn_request_mfa<'call>(
    caller: &Pid,
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    process: &mut ProcessBifContext<'_>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let reject = |failure| match failure {
        SelectedSpawnParseFailure::Badarg => ExceptionSpec::Badarg,
        SelectedSpawnParseFailure::SystemLimit => ExceptionSpec::SystemLimit,
        SelectedSpawnParseFailure::Invariant => ExceptionSpec::RustPanic,
    };
    if process.current_pid() != Some(caller) {
        return selected_process_observation_raise(call, ExceptionSpec::RustPanic);
    }
    let module = match args.with_term_ref(0, selected_spawn_atom) {
        Ok(Ok(Some(module))) => module,
        Ok(Ok(None)) => return selected_spawn_request_atom(call, args, "badarg"),
        Ok(Err(failure)) => return selected_process_observation_raise(call, reject(failure)),
        Err(_) => return selected_process_observation_raise(call, ExceptionSpec::RustPanic),
    };
    let function = match args.with_term_ref(1, selected_spawn_atom) {
        Ok(Ok(Some(function))) => function,
        Ok(Ok(None)) => return selected_spawn_request_atom(call, args, "badarg"),
        Ok(Err(failure)) => return selected_process_observation_raise(call, reject(failure)),
        Err(_) => return selected_process_observation_raise(call, ExceptionSpec::RustPanic),
    };
    let arg_list = args.with_term_ref(2, |list| {
        list.visit_list(usize::MAX, |_| true)
            .map_err(selected_spawn_projection_failure)
            .and_then(selected_spawn_list_end)
    });
    let arity = match arg_list {
        Ok(Ok(arity)) => arity,
        Ok(Err(SelectedSpawnParseFailure::Badarg)) => {
            return selected_spawn_request_atom(call, args, "badarg");
        }
        Ok(Err(failure)) => return selected_process_observation_raise(call, reject(failure)),
        Err(_) => return selected_process_observation_raise(call, ExceptionSpec::RustPanic),
    };
    let mut parsed = SelectedSpawnOptions {
        opts: SpawnOpts::default(),
        scheduler: None,
        link: None,
        monitor: None,
        asynchronous: Some(dreamvm_process::SelectedLocalSpawnReply {
            success: true,
            error: true,
            tag_option_index: None,
            bad_options: false,
        }),
    };
    {
        let options_argument = 3;
        let mut option_failure = None;
        let mut option_index = 0usize;
        let mut improper = false;
        let options = args.with_term_ref(options_argument, |options| {
            options.visit_list(usize::MAX, |item| match item {
                TermRefListItem::Element(option) => {
                    if let Err(failure) =
                        selected_spawn_request_option(option, option_index, &mut parsed)
                    {
                        if matches!(failure, SelectedSpawnParseFailure::Badarg) {
                            parsed
                                .asynchronous
                                .as_mut()
                                .expect("async policy")
                                .bad_options = true;
                        } else {
                            option_failure = Some(failure);
                        }
                    }
                    option_index += 1;
                    option_failure.is_none()
                }
                TermRefListItem::ImproperTail(_) => {
                    improper = true;
                    false
                }
            })
        });
        let option_end = match options {
            Ok(Ok(end)) => end,
            Ok(Err(rejection)) => {
                return selected_process_observation_raise(
                    call,
                    reject(selected_spawn_projection_failure(rejection)),
                );
            }
            Err(_) => return selected_process_observation_raise(call, ExceptionSpec::RustPanic),
        };
        if improper {
            return selected_spawn_request_atom(call, args, "badopt");
        }
        if let Some(failure) = option_failure {
            return selected_process_observation_raise(call, reject(failure));
        }
        if let Err(failure) = selected_spawn_list_end(option_end) {
            return match failure {
                SelectedSpawnParseFailure::Badarg => {
                    selected_spawn_request_atom(call, args, "badopt")
                }
                failure => selected_process_observation_raise(call, reject(failure)),
            };
        }
    }
    if parsed.opts.max_heap_size.is_some_and(|maximum| {
        maximum > 0
            && maximum < process.effective_local_spawn_min_heap_size(parsed.opts.min_heap_size)
    }) {
        parsed
            .asynchronous
            .as_mut()
            .expect("async policy")
            .bad_options = true;
    }
    let request = dreamvm_process::SelectedLocalSpawnRequest {
        module,
        function,
        args_argument: 2,
        options_argument: Some(3),
        arity,
        system_process: false,
        opts: parsed.opts,
        scheduler: parsed.scheduler,
        link: parsed.link,
        monitor: parsed.monitor,
        asynchronous: parsed.asynchronous,
    };
    let outcome = match call.return_atom(args, Atom::known("ok")) {
        Ok(outcome) => outcome,
        Err(failure) => return selected_process_observation_install_failure(call, failure),
    };
    if matches!(&outcome, dreamvm_bif_traits::NativeOutcome::Return(_)) {
        process
            .select_local_spawn(request)
            .expect("one selected process BIF installs at most one effect");
    }
    outcome
}

// ---------------------------------------------------------------------------
// erlang:is_process_alive/1
// ---------------------------------------------------------------------------

/// `erlang:is_process_alive/1` -- returns `true` if `Pid` refers to a
/// live local process, `false` otherwise.
///
/// OTP semantics (`erts/emulator/beam/erl_bif_info.c:4060`
/// `is_process_alive_1`): if the looked-up process has the
/// `ERTS_PSFLG_EXITING` flag set, OTP TRAPS to the
/// `erts_internal:is_process_alive/1` continuation which waits for
/// the exit to complete and then returns based on the final state --
/// effectively `false` for any Exiting process the caller observes.
/// Same for processes whose signal queue carries an unprocessed exit
/// signal.
///
/// The default heap boundary uses `ProcessTable::is_alive_observed` to
/// pre-compute the post-drain answer for an exiting process or a queued fatal
/// exit. The selected resident boundary instead inserts a rootless liveness
/// acknowledgement into the target's ordinary signal FIFO and parks the
/// caller. The target returns `true` only when that barrier drains after every
/// older signal; exit or queue retirement drops the acknowledgement and
/// returns `false`. This preserves OTP's signal-order trap without replaying
/// the BIF body or carrying a process-local term across the wait.
///
/// An EXTERNAL pid raises `badarg`, with one exception. `is_process_alive_1`
/// falls through its internal-pid branch to
///
/// ```c
/// if (is_external_pid(BIF_ARG_1)) {
///     if (external_pid_dist_entry(BIF_ARG_1) == erts_this_dist_entry)
///         BIF_RET(am_false); /* A pid from an old incarnation of this node */
/// }
/// BIF_ERROR(BIF_P, BADARG);
/// ```
///
/// so a pid naming ANOTHER node is `badarg` -- the BIF asks a local question
/// and refuses a pid it cannot answer it for -- while a pid naming THIS node
/// under a different creation is a dead process from a previous incarnation and
/// answers `false`. The dist entry is keyed by node name, not creation, so the
/// comparison is on the node atom alone. Both arms confirmed against the
/// pinned OTP 29.
///
/// Non-pid arguments raise `badarg` (OTP: `BIF_ERROR(BADARG)`).
///
/// OTP source: `erts/emulator/beam/erl_bif_info.c:4060`
/// (`is_process_alive_1`).
pub const IS_PROCESS_ALIVE_COST: u32 = 1;

/// The selected lexical row is the native provider for this MFA.
#[bif(
    module = "erlang",
    name = "is_process_alive",
    arity = 1,
    cost = IS_PROCESS_ALIVE_COST,
    wants_process = true
)]
fn bif_is_process_alive_selected<'call>(
    _caller: &Pid,
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    process: &mut ProcessBifContext<'_>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let liveness = match args.with_term_ref(0, |target| {
        target.with_pid(|target| process.process_liveness(target))
    }) {
        Ok(Ok(Some(liveness))) => liveness,
        Ok(Ok(None)) => {
            return call
                .raise(ExceptionSpec::Badarg)
                .expect("a non-pid leaves the exception terminal available");
        }
        Ok(Err(_)) | Err(_) => {
            return call
                .raise(ExceptionSpec::RustPanic)
                .expect("a rejected PID projection leaves the terminal available");
        }
    };

    match liveness {
        ProcessBifLiveness::Alive => call.return_bool(args, true).unwrap_or_else(|_| {
            call.raise(ExceptionSpec::SystemLimit)
                .expect("a rejected boolean build leaves the terminal available")
        }),
        ProcessBifLiveness::Remote => call
            .raise(ExceptionSpec::Badarg)
            .expect("a remote PID leaves the exception terminal available"),
        ProcessBifLiveness::Dispatch => call
            .raise(ExceptionSpec::RustPanic)
            .expect("a rejected liveness effect leaves the exception terminal available"),
        ProcessBifLiveness::Await(wait) => {
            dreamvm_bif_traits::NativeOutcome::TrapFuture(Box::pin(async move {
                let alive = wait.await;
                dreamvm_error::TrapCompletion::Resume(dreamvm_error::resume::return_build(
                    move |builder| {
                        let value =
                            builder.atom(Atom::known(if alive { "true" } else { "false" }))?;
                        builder.select_result(value)
                    },
                ))
            }))
        }
    }
}

// ---------------------------------------------------------------------------
// erlang:link/1
// ---------------------------------------------------------------------------

fn selected_relationship<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    process: &mut ProcessBifContext<'_>,
    options: bool,
    unlink: bool,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let priority = if options {
        dreamvm_process::process_bif::selected_link_priority(args)
    } else {
        Ok(false)
    };
    let (target, priority) = match priority {
        Err(error) => (Err(error), false),
        Ok(priority) => {
            let target = args
                .with_term_ref(0, |value| value.with_pid(Clone::clone))
                .map_err(crate::arith::selected_access_exception)
                .and_then(|target| target.map_err(crate::arith::selected_projection_exception))
                .and_then(|target| target.ok_or(ExceptionSpec::Badarg));
            (target, priority)
        }
    };
    let outcome = match call.return_atom(args, Atom::known("ok")) {
        Ok(outcome) => outcome,
        Err(error) => return selected_process_observation_install_failure(call, error),
    };
    process
        .select_relationship_attempt(target, priority, unlink)
        .expect("one relationship call retains one lexical decision");
    outcome
}

/// Link to a process with ordered target admission and OTP process tracing.
#[bif(
    module = "erlang",
    name = "link",
    arity = 1,
    cost = 1,
    wants_process = true
)]
fn bif_link_1_selected<'call>(
    _caller: &Pid,
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    process: &mut ProcessBifContext<'_>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_relationship(call, args, process, false, false)
}

/// Link with OTP's priority option and exact `badopt` validation.
#[bif(
    module = "erlang",
    name = "link",
    arity = 2,
    cost = 2,
    wants_process = true
)]
fn bif_link_2_selected<'call>(
    _caller: &Pid,
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    process: &mut ProcessBifContext<'_>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_relationship(call, args, process, true, false)
}

/// Begin an ordered unlink, retaining correlation until its acknowledgement.
#[bif(
    module = "erlang",
    name = "unlink",
    arity = 1,
    cost = 1,
    wants_process = true
)]
fn bif_unlink_1_selected<'call>(
    _caller: &Pid,
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    process: &mut ProcessBifContext<'_>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_relationship(call, args, process, false, true)
}

// Direct exits deliberately do not advance or propagate the caller's
// sequential token. OTP send_exit_signal_bif passes NIL into the local signal
// and erts_dsig_send_exit2 constructs the untraced distribution control.

fn selected_exit_signal_options(args: BifArgs<'_>) -> Result<bool, ExceptionSpec> {
    let mut priority = false;
    let mut failure = None;
    let end = args
        .with_term_ref(2, |options| {
            options.visit_list(usize::MAX, |item| match item {
                TermRefListItem::Element(option) => match option.as_atom() {
                    Ok(Some(atom)) if atom.as_str() == "priority" => {
                        priority = true;
                        true
                    }
                    Ok(_) => {
                        failure = Some(ExceptionSpec::BadOption);
                        false
                    }
                    Err(error) => {
                        failure = Some(crate::arith::selected_projection_exception(error));
                        false
                    }
                },
                TermRefListItem::ImproperTail(_) => {
                    failure = Some(ExceptionSpec::BadOption);
                    false
                }
            })
        })
        .map_err(crate::arith::selected_access_exception)?
        .map_err(crate::arith::selected_projection_exception)?;
    if let Some(failure) = failure {
        return Err(failure);
    }
    if !matches!(end, RegionSetListVisit::Proper { .. }) {
        return Err(ExceptionSpec::BadOption);
    }
    Ok(priority)
}

fn selected_exit_signal<'call>(
    caller: &Pid,
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    process: &mut ProcessBifContext<'_>,
    exit2: bool,
    options: bool,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    use dreamvm_process::process_bif::SelectedProcessExitTarget as Target;
    if process.current_pid() != Some(caller) {
        return selected_process_observation_raise(call, ExceptionSpec::RustPanic);
    }
    // OTP validates every option before looking at the target identity.
    let priority = if options {
        match selected_exit_signal_options(args) {
            Ok(priority) => priority,
            Err(failure) => return selected_process_observation_raise(call, failure),
        }
    } else {
        false
    };
    let target = args.with_term_ref(0, |value| {
        match value
            .class()
            .map_err(crate::arith::selected_projection_exception)?
        {
            LexicalTermClass::Pid => value
                .with_pid(Clone::clone)
                .map_err(crate::arith::selected_projection_exception)?
                .map(Target::Pid)
                .ok_or(ExceptionSpec::RustPanic),
            LexicalTermClass::Reference => value
                .with_ordinary_ref(Clone::clone)
                .map_err(crate::arith::selected_projection_exception)?
                .map_or(Ok(Target::Noop), |reference| Ok(Target::Alias(reference))),
            LexicalTermClass::Resource => Ok(Target::Noop),
            LexicalTermClass::Port => {
                let port = value
                    .as_port()
                    .map_err(crate::arith::selected_projection_exception)?
                    .ok_or(ExceptionSpec::RustPanic)?;
                match process.classify_exit_port(&port) {
                    Some(true) => Ok(Target::Port(port)),
                    Some(false) => Ok(Target::Noop),
                    None => Err(ExceptionSpec::Badarg),
                }
            }
            _ => Err(ExceptionSpec::Badarg),
        }
    });
    let target = match target {
        Ok(Ok(target)) => target,
        Ok(Err(failure)) => return selected_process_observation_raise(call, failure),
        Err(failure) => {
            return selected_process_observation_raise(
                call,
                crate::arith::selected_access_exception(failure),
            );
        }
    };
    let outcome = match call.return_bool(args, true) {
        Ok(outcome) => outcome,
        Err(failure) => return selected_process_observation_install_failure(call, failure),
    };
    if matches!(&outcome, dreamvm_bif_traits::NativeOutcome::Return(_)) {
        process
            .select_exit_signal(target, exit2, priority)
            .expect("one successful direct exit stages one owner effect");
    }
    outcome
}

/// Send a direct exit, retaining OTP's self-suicide behavior.
/// OTP source: bif.c::send_exit_signal_bif and exit_2.
#[bif(
    module = "erlang",
    name = "exit",
    arity = 2,
    cost = 1,
    wants_process = true
)]
fn bif_exit_2_selected<'call>(
    caller: &Pid,
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    process: &mut ProcessBifContext<'_>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_exit_signal(caller, call, args, process, true, false)
}

/// Send a direct exit with priority options validated before the target.
#[bif(
    module = "erlang",
    name = "exit",
    arity = 3,
    cost = 1,
    wants_process = true
)]
fn bif_exit_3_selected<'call>(
    caller: &Pid,
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    process: &mut ProcessBifContext<'_>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_exit_signal(caller, call, args, process, true, true)
}

/// Send a direct exit without exit/2's self-suicide behavior.
#[bif(
    module = "erlang",
    name = "exit_signal",
    arity = 2,
    cost = 1,
    wants_process = true
)]
fn bif_exit_signal_2_selected<'call>(
    caller: &Pid,
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    process: &mut ProcessBifContext<'_>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_exit_signal(caller, call, args, process, false, false)
}

/// Send a direct exit without self-suicide, with validated priority options.
#[bif(
    module = "erlang",
    name = "exit_signal",
    arity = 3,
    cost = 1,
    wants_process = true
)]
fn bif_exit_signal_3_selected<'call>(
    caller: &Pid,
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    process: &mut ProcessBifContext<'_>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_exit_signal(caller, call, args, process, false, true)
}

// ---------------------------------------------------------------------------
// erlang:monitor/2
// ---------------------------------------------------------------------------

/// `erlang:monitor/2` -- place a monitor from the calling process on `target`.
///
/// Generates a fresh `Ref`, records a live monitor on the caller and target,
/// and returns the `Ref`. A dead local target resolves immediately with
/// `noproc`. An external pid on an unnamed node is also valid and resolves
/// immediately with `noconnection`; the remote `{Name, Node}` form retains
/// OTP's distinct unnamed-node `badarg` behavior.
///
/// Only `process` monitors are accepted by this BIF.
///
/// Raises `badarg` if `type` is not the atom `process`, or if `target` is not
/// a pid, registered-name atom, or `{Name, Node}` tuple accepted by OTP.
///
/// OTP source: `erts/emulator/beam/bif.c` `monitor_2`.
/// `erl_proc_sig_queue.h:179` -- `ERTS_SIG_Q_OP_MONITOR (3)`.
///
/// Immediate failures enter the caller's ordered signal queue with the exact
/// monitor reference and target identity.
fn selected_monitor_target(
    target: TermRef<'_>,
    local_node: impl FnOnce() -> Atom,
) -> Result<SelectedMonitorTarget, ExceptionSpec> {
    match target
        .class()
        .map_err(crate::arith::selected_projection_exception)?
    {
        LexicalTermClass::Pid => target
            .with_pid(Clone::clone)
            .map_err(crate::arith::selected_projection_exception)?
            .map(SelectedMonitorTarget::Pid)
            .ok_or(ExceptionSpec::RustPanic),
        LexicalTermClass::Atom => target
            .as_atom()
            .map_err(crate::arith::selected_projection_exception)?
            .map(|name| SelectedMonitorTarget::Name {
                name,
                node: local_node(),
            })
            .ok_or(ExceptionSpec::RustPanic),
        LexicalTermClass::Tuple { arity: 2 } => {
            let name = target
                .with_tuple_element(0, |value| value.as_atom())
                .map_err(crate::arith::selected_projection_exception)?
                .ok_or(ExceptionSpec::RustPanic)?
                .map_err(crate::arith::selected_projection_exception)?
                .ok_or(ExceptionSpec::Badarg)?;
            let node = target
                .with_tuple_element(1, |value| value.as_atom())
                .map_err(crate::arith::selected_projection_exception)?
                .ok_or(ExceptionSpec::RustPanic)?
                .map_err(crate::arith::selected_projection_exception)?
                .ok_or(ExceptionSpec::Badarg)?;
            Ok(SelectedMonitorTarget::Name { name, node })
        }
        _ => Err(ExceptionSpec::Badarg),
    }
}

/// Monitor a process or the persistent `time_offset` of `clock_service`.
/// Clock changes deliver `{CHANGE, Ref, time_offset, clock_service, Offset}`
/// until the monitor is withdrawn. The scheduler commits the relation only
/// after the reference build and exact source roots have passed validation.
/// Invalid monitor kinds raise `badarg` with OTP's `badtype` diagnostic cause;
/// invalid targets retain the target-specific diagnostic.
#[bif(
    module = "erlang",
    name = "monitor",
    arity = 2,
    cost = 1,
    wants_process = true
)]
fn bif_monitor_2_selected<'call>(
    caller: &Pid,
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    process: &mut ProcessBifContext<'_>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_monitor(caller, call, args, process, false)
}

/// Monitor a process with priority, alias, and custom tag options.
///
/// For example, `monitor(process, Pid, [{tag, {request, Id}}, priority])`
/// delivers `{{request, Id}, Ref, process, Pid, Reason}`. Tags may be any
/// Erlang term, and the final `{tag, Term}` or `{alias, Mode}` option wins.
/// Alias modes are `demonitor`, `reply_demonitor`, and `explicit_unalias`.
/// A reply alias withdraws the monitor after its first delivered reply;
/// an explicit alias survives DOWN until `unalias/1`. Invalid options raise
/// `badarg` with OTP's `badopt` diagnostic cause, before validating the monitor
/// kind or target. A time-offset monitor accepts `clock_service` and delivers
/// each change with the same custom tag until demonitoring.
#[bif(
    module = "erlang",
    name = "monitor",
    arity = 3,
    cost = 1,
    wants_process = true
)]
fn bif_monitor_3_selected<'call>(
    caller: &Pid,
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    process: &mut ProcessBifContext<'_>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_monitor(caller, call, args, process, true)
}

fn selected_monitor<'call>(
    caller: &Pid,
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    process: &mut ProcessBifContext<'_>,
    with_options: bool,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    if process.current_pid() != Some(caller) {
        return selected_process_observation_raise(call, ExceptionSpec::RustPanic);
    }
    // OTP bif.c::monitor_3 parses options before entering monitor(), which
    // distinguishes an invalid type from an invalid target.
    let options = if with_options {
        match args.with_term_ref(2, |value| selected_spawn_monitor_options(value, 0)) {
            Ok(Ok(options)) => dreamvm_process::process_bif::SelectedProcessMonitorOptions {
                priority: options.priority,
                alias: options.alias,
                tag_option_index: options.tag_path.map(|path| path.monitor_option_index),
            },
            Ok(Err(SelectedSpawnParseFailure::Badarg)) => {
                return selected_process_observation_raise(call, ExceptionSpec::BadOption);
            }
            Ok(Err(SelectedSpawnParseFailure::SystemLimit)) => {
                return selected_process_observation_raise(call, ExceptionSpec::SystemLimit);
            }
            _ => return selected_process_observation_raise(call, ExceptionSpec::RustPanic),
        }
    } else {
        dreamvm_process::process_bif::SelectedProcessMonitorOptions::default()
    };
    let kind = match args.with_term_ref(0, |value| value.as_atom()) {
        Ok(Ok(Some(kind))) => kind,
        Ok(Ok(None)) => return selected_process_observation_raise(call, ExceptionSpec::BadType),
        _ => return selected_process_observation_raise(call, ExceptionSpec::RustPanic),
    };
    let target = if kind.as_str() == "process" {
        match args.with_term_ref(1, |value| {
            selected_monitor_target(value, || process.local_node())
        }) {
            Ok(Ok(target)) => target,
            Ok(Err(exception)) => return selected_process_observation_raise(call, exception),
            Err(_) => return selected_process_observation_raise(call, ExceptionSpec::RustPanic),
        }
    } else if kind.as_str() == "time_offset" {
        match args.with_term_ref(1, |value| value.as_atom()) {
            Ok(Ok(Some(target))) if target.as_str() == "clock_service" => {
                SelectedMonitorTarget::TimeOffset
            }
            Ok(Ok(_)) => return selected_process_observation_raise(call, ExceptionSpec::Badarg),
            _ => return selected_process_observation_raise(call, ExceptionSpec::RustPanic),
        }
    } else if kind.as_str() == "port" {
        // Admitted port targets use the canonical port provider. A rejected
        // target does not turn the recognized port kind into a type error.
        return selected_process_observation_raise(call, ExceptionSpec::Badarg);
    } else {
        return selected_process_observation_raise(call, ExceptionSpec::BadType);
    };
    if let SelectedMonitorTarget::Name { node, .. } = &target
        && node.as_str() != "nonode@nohost"
        && process.local_node().as_str() == "nonode@nohost"
    {
        // OTP bif.c::monitor rejects the remote tuple on an unnamed node.
        return selected_process_observation_raise(call, ExceptionSpec::Badarg);
    }
    let reference = if options.alias.is_some() {
        process
            .identity_domain()
            .mint_process_alias(caller)
            .expect("the selected monitor caller belongs to its VM")
    } else {
        process.mint_reference()
    };
    let result = call.return_built(args, &[], {
        let reference = reference.clone();
        move |builder| {
            let value = builder.reference(reference)?;
            builder.select(value)
        }
    });
    let outcome = match result {
        Ok(outcome) => outcome,
        Err(failure) => return selected_process_observation_install_failure(call, failure),
    };
    if matches!(&outcome, dreamvm_bif_traits::NativeOutcome::Return(_)) {
        process
            .select_monitor(reference, target, options)
            .expect("one selected process BIF installs at most one effect");
    }
    outcome
}

// ---------------------------------------------------------------------------
// erlang:demonitor/1
// ---------------------------------------------------------------------------

fn selected_demonitor_reference(
    args: BifArgs<'_>,
    process: &ProcessBifContext<'_>,
) -> Result<Option<Ref>, ExceptionSpec> {
    args.with_term_ref(0, |value| {
        match value
            .class()
            .map_err(crate::arith::selected_projection_exception)?
        {
            LexicalTermClass::Reference => {
                let reference = value
                    .with_ordinary_ref(Clone::clone)
                    .map_err(crate::arith::selected_projection_exception)?;
                match reference {
                    Some(reference) if process.accepts_demonitor_reference(&reference) => {
                        Ok(Some(reference))
                    }
                    Some(_) => Err(ExceptionSpec::Badarg),
                    // Magic references never name a process monitor. Keep the
                    // argument rooted for OTP's optional flush receive.
                    None => Ok(None),
                }
            }
            // Native resources are internal magic references in OTP.
            LexicalTermClass::Resource => Ok(None),
            _ => Err(ExceptionSpec::Badarg),
        }
    })
    .map_err(crate::arith::selected_access_exception)?
}

fn selected_demonitor_options(args: BifArgs<'_>) -> Result<(bool, bool), ExceptionSpec> {
    let mut flush = false;
    let mut info = false;
    let mut invalid = false;
    let mut projection_failure = None;
    let visited = args
        .with_term_ref(1, |value| {
            value.visit_list(usize::MAX, |item| match item {
                TermRefListItem::ImproperTail(_) => {
                    invalid = true;
                    false
                }
                TermRefListItem::Element(value) => match value.as_atom() {
                    Ok(Some(atom)) if atom.as_str() == "flush" => {
                        flush = true;
                        true
                    }
                    Ok(Some(atom)) if atom.as_str() == "info" => {
                        info = true;
                        true
                    }
                    Err(rejection) => {
                        projection_failure =
                            Some(crate::arith::selected_projection_exception(rejection));
                        false
                    }
                    _ => {
                        invalid = true;
                        false
                    }
                },
            })
        })
        .map_err(crate::arith::selected_access_exception)?
        .map_err(crate::arith::selected_projection_exception)?;
    if let Some(failure) = projection_failure {
        return Err(failure);
    }
    if invalid || !matches!(visited, RegionSetListVisit::Proper { .. }) {
        return Err(ExceptionSpec::Badarg);
    }
    Ok((flush, info))
}

fn selected_demonitor<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    process: &mut ProcessBifContext<'_>,
    options: bool,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let reference = match selected_demonitor_reference(args, process) {
        Ok(reference) => reference,
        Err(exception) => return selected_process_observation_raise(call, exception),
    };
    let (flush, info) = if options {
        match selected_demonitor_options(args) {
            Ok(options) => options,
            Err(exception) => return selected_process_observation_raise(call, exception),
        }
    } else {
        (false, false)
    };
    let active = reference
        .as_ref()
        .is_some_and(|reference| process.monitor_active(reference));
    let result = !info || active;
    let outcome = match call.return_bool(args, result) {
        Ok(outcome) => outcome,
        Err(failure) => return selected_process_observation_install_failure(call, failure),
    };
    if matches!(&outcome, dreamvm_bif_traits::NativeOutcome::Return(_)) {
        process
            .select_demonitor(reference, flush && !active, info)
            .expect("one selected process BIF installs at most one effect");
    }
    outcome
}

/// Cancel a process monitor, returning `true` even for an inactive reference.
///
/// OTP `bif.c::demonitor` accepts internal references, including magic
/// references, and stale external references from this node. References from
/// another node and non-references raise `badarg`.
#[bif(
    module = "erlang",
    name = "demonitor",
    arity = 1,
    cost = 1,
    wants_process = true
)]
fn bif_demonitor_1_selected<'call>(
    _caller: &Pid,
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    process: &mut ProcessBifContext<'_>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_demonitor(call, args, process, false)
}

// ---------------------------------------------------------------------------
// erlang:demonitor/2
// ---------------------------------------------------------------------------

/// Cancel a process monitor after validating the complete proper option list.
///
/// `info` reports whether the monitor is active. `flush` on an inactive
/// reference enters OTP's `erts_internal:flush_monitor_messages/3` receive
/// body, retaining the original reference and the prepared boolean result.
#[bif(
    module = "erlang",
    name = "demonitor",
    arity = 2,
    cost = 1,
    wants_process = true
)]
fn bif_demonitor_2_selected<'call>(
    _caller: &Pid,
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    process: &mut ProcessBifContext<'_>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_demonitor(call, args, process, true)
}

// ---------------------------------------------------------------------------
// erlang:monitor_node/{2,3} -- per-process node-down monitoring.
// ---------------------------------------------------------------------------

fn selected_monitor_node_options(args: BifArgs<'_>) -> Result<bool, ExceptionSpec> {
    let mut passive = false;
    let mut invalid = false;
    let mut rejection = None;
    let visited = args
        .with_term_ref(2, |options| {
            options.visit_list(usize::MAX, |item| match item {
                TermRefListItem::Element(value) => match value.as_atom() {
                    Ok(Some(atom)) if atom.as_str() == "allow_passive_connect" => {
                        passive = true;
                        true
                    }
                    Err(error) => {
                        rejection = Some(crate::arith::selected_projection_exception(error));
                        false
                    }
                    _ => {
                        invalid = true;
                        false
                    }
                },
                TermRefListItem::ImproperTail(_) => {
                    invalid = true;
                    false
                }
            })
        })
        .map_err(crate::arith::selected_access_exception)?
        .map_err(crate::arith::selected_projection_exception)?;
    if let Some(rejection) = rejection {
        return Err(rejection);
    }
    if invalid || !matches!(visited, RegionSetListVisit::Proper { .. }) {
        return Err(ExceptionSpec::BadOption);
    }
    Ok(passive)
}

fn selected_monitor_node<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    process: &mut ProcessBifContext<'_>,
    options: bool,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let passive = if options {
        match selected_monitor_node_options(args) {
            Ok(passive) => passive,
            Err(error) => return selected_process_observation_raise(call, error),
        }
    } else {
        false
    };
    let node = match args.with_term_ref(0, |value| value.as_atom()) {
        Ok(Ok(Some(node))) => node,
        Ok(Ok(None)) => return selected_process_observation_raise(call, ExceptionSpec::Badarg),
        Ok(Err(error)) => {
            return selected_process_observation_raise(
                call,
                crate::arith::selected_projection_exception(error),
            );
        }
        Err(error) => {
            return selected_process_observation_raise(
                call,
                crate::arith::selected_access_exception(error),
            );
        }
    };
    // OTP validates options and Node, then distribution liveness, then Bool.
    if node.as_str() != "nonode@nohost" && !crate::lifecycle::is_alive_override() {
        return selected_process_observation_raise(call, ExceptionSpec::ErrorName("notalive"));
    }
    let enabled = match args.with_term_ref(1, |value| value.as_atom()) {
        Ok(Ok(Some(flag))) if flag.as_str() == "true" => true,
        Ok(Ok(Some(flag))) if flag.as_str() == "false" => false,
        Ok(Ok(_)) => return selected_process_observation_raise(call, ExceptionSpec::Badarg),
        Ok(Err(error)) => {
            return selected_process_observation_raise(
                call,
                crate::arith::selected_projection_exception(error),
            );
        }
        Err(error) => {
            return selected_process_observation_raise(
                call,
                crate::arith::selected_access_exception(error),
            );
        }
    };
    if node == process.local_node() {
        return call
            .return_bool(args, true)
            .unwrap_or_else(|failure| selected_process_observation_install_failure(call, failure));
    }
    let mut connect = None;
    let mut fallback = false;
    if enabled && !crate::lifecycle::is_node_connected_bif(node.as_str()) {
        if passive {
            // OTP owns passive connection waiting and reinvokes monitor_node
            // only after the connection succeeds.
            fallback = true;
        } else if let Ok(name) = erly_symbols::NodeName::parse(node.as_str()) {
            match crate::vm_registries::current_or_fallback()
                .connect_state
                .prepare_auto_connect(name)
            {
                Ok(admission) => connect = Some(admission),
                Err(_) => {
                    return selected_process_observation_raise(call, ExceptionSpec::SystemLimit);
                }
            }
        } else {
            // An atom need not be a wire node name. OTP's failed auto-connect
            // fallback delivers {nodedown, Node} and returns true.
            fallback = true;
        }
    }
    let outcome = match call.return_bool(args, true) {
        Ok(outcome) => outcome,
        Err(failure) => return selected_process_observation_install_failure(call, failure),
    };
    if matches!(&outcome, dreamvm_bif_traits::NativeOutcome::Return(_)) {
        process
            .select_monitor_node(node, enabled, connect, fallback)
            .expect("one selected process BIF installs at most one effect");
    }
    outcome
}

/// Arm one node-disconnect watch, or remove one watch when `Flag` is `false`.
///
/// Repeated `true` calls stack and a disconnect delivers one `{nodedown, Node}`
/// per outstanding watch. Monitoring the current node returns `true` without
/// arming a watch. A remote node on a non-distributed VM raises `notalive`.
/// A cold node is connected through the VM's distribution owner; a failed
/// attempt delivers `nodedown` through the ordinary selected mailbox path.
///
/// OTP source: `erts/emulator/beam/dist.c::monitor_node`.
#[bif(
    module = "erlang",
    name = "monitor_node",
    arity = 2,
    cost = 1,
    wants_process = true
)]
fn bif_monitor_node_2_selected<'call>(
    _caller: &Pid,
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    process: &mut ProcessBifContext<'_>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_monitor_node(call, args, process, false)
}

/// Arm or remove a node watch after validating a proper option list.
///
/// `allow_passive_connect` enters OTP's `erlang:dmonitor_node/3` fallback when
/// the node is not connected yet. The original arguments stay rooted while
/// OTP's `net_kernel:passive_cnct/1` waits for the connection decision. Unknown
/// options and improper lists raise `badarg` with the `badopt` error-info cause.
///
/// OTP source: `dist.c::monitor_node` and preloaded `erlang:dmonitor_node/3`.
#[bif(
    module = "erlang",
    name = "monitor_node",
    arity = 3,
    cost = 1,
    wants_process = true
)]
fn bif_monitor_node_3_selected<'call>(
    _caller: &Pid,
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    process: &mut ProcessBifContext<'_>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_monitor_node(call, args, process, true)
}

// ---------------------------------------------------------------------------
// erts_internal:flush_monitor_messages/3
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// erlang:process_flag/2
// ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
enum SelectedProcessFlagParseFailure {
    Badarg,
    BadOption,
    SystemLimit,
    Invariant,
}

fn selected_process_flag_projection_failure(
    rejection: dreamvm_term::RegionSetTermProjectionRejection,
) -> SelectedProcessFlagParseFailure {
    match rejection {
        dreamvm_term::RegionSetTermProjectionRejection::Allocation => {
            SelectedProcessFlagParseFailure::SystemLimit
        }
        dreamvm_term::RegionSetTermProjectionRejection::OwnerStorageMalformed
        | dreamvm_term::RegionSetTermProjectionRejection::TupleIndexOutOfBounds { .. }
        | dreamvm_term::RegionSetTermProjectionRejection::TraversalControlMismatch => {
            SelectedProcessFlagParseFailure::Invariant
        }
    }
}

fn selected_process_flag_access_failure(
    rejection: BifArgAccessRejection,
) -> SelectedProcessFlagParseFailure {
    match rejection {
        BifArgAccessRejection::Projection(rejection) => {
            selected_process_flag_projection_failure(rejection)
        }
        BifArgAccessRejection::OutOfRange { .. }
        | BifArgAccessRejection::Resident(_)
        | BifArgAccessRejection::BackendInvariant => SelectedProcessFlagParseFailure::Invariant,
    }
}

fn selected_process_flag_bool(value: TermRef<'_>) -> Result<bool, SelectedProcessFlagParseFailure> {
    match value
        .as_atom()
        .map_err(selected_process_flag_projection_failure)?
        .as_ref()
        .map(Atom::as_str)
    {
        Some("true") => Ok(true),
        Some("false") => Ok(false),
        _ => Err(SelectedProcessFlagParseFailure::Badarg),
    }
}

fn selected_process_flag_nonnegative(
    value: TermRef<'_>,
) -> Result<usize, SelectedProcessFlagParseFailure> {
    value
        .as_small()
        .and_then(|value| usize::try_from(value).ok())
        .ok_or(SelectedProcessFlagParseFailure::Badarg)
}

fn selected_atom_map_atom(
    map: TermRef<'_>,
    key: &'static str,
    pair_limit: usize,
) -> Result<Option<Atom>, SelectedProcessFlagParseFailure> {
    let key = Atom::known(key);
    match map
        .atom_map_scalar(&key, pair_limit)
        .map_err(selected_process_flag_projection_failure)?
    {
        None => Ok(None),
        Some((Some(value), None)) => Ok(Some(value)),
        Some(_) => Err(SelectedProcessFlagParseFailure::Badarg),
    }
}

fn selected_max_heap_size(
    value: TermRef<'_>,
) -> Result<SelectedProcessFlag, SelectedProcessFlagParseFailure> {
    if let Some(size) = value.as_small() {
        let size = usize::try_from(size).map_err(|_| SelectedProcessFlagParseFailure::Badarg)?;
        return Ok(SelectedProcessFlag::MaxHeapSize {
            size: (size != 0).then_some(size),
            kill: None,
            error_logger: None,
            include_shared_binaries: None,
        });
    }
    let LexicalTermClass::Map { pairs } = value
        .class()
        .map_err(selected_process_flag_projection_failure)?
    else {
        return Err(SelectedProcessFlagParseFailure::Badarg);
    };
    let size = match value
        .atom_map_scalar(&Atom::known("size"), pairs)
        .map_err(selected_process_flag_projection_failure)?
    {
        Some((None, Some(size))) => {
            usize::try_from(size).map_err(|_| SelectedProcessFlagParseFailure::Badarg)?
        }
        _ => return Err(SelectedProcessFlagParseFailure::Badarg),
    };
    let bool_option = |key: &'static str| -> Result<Option<bool>, SelectedProcessFlagParseFailure> {
        match selected_atom_map_atom(value, key, pairs)? {
            None => Ok(None),
            Some(value) if value.as_str() == "true" => Ok(Some(true)),
            Some(value) if value.as_str() == "false" => Ok(Some(false)),
            Some(_) => Err(SelectedProcessFlagParseFailure::Badarg),
        }
    };
    Ok(SelectedProcessFlag::MaxHeapSize {
        size: (size != 0).then_some(size),
        kill: bool_option("kill")?,
        error_logger: bool_option("error_logger")?,
        include_shared_binaries: bool_option("include_shared_binaries")?,
    })
}

fn selected_monitor_nodes_options(
    flag: TermRef<'_>,
) -> Result<Option<MonitorNodesOpts>, SelectedProcessFlagParseFailure> {
    let class = flag
        .class()
        .map_err(selected_process_flag_projection_failure)?;
    let LexicalTermClass::Tuple { arity } = class else {
        return Ok(None);
    };
    if arity != 2 {
        return Err(SelectedProcessFlagParseFailure::BadOption);
    }
    let tag = flag
        .with_tuple_element(0, |tag| tag.as_atom())
        .map_err(selected_process_flag_projection_failure)?
        .ok_or(SelectedProcessFlagParseFailure::Invariant)?
        .map_err(selected_process_flag_projection_failure)?
        .ok_or(SelectedProcessFlagParseFailure::BadOption)?;
    if tag.as_str() != "monitor_nodes" {
        return Err(SelectedProcessFlagParseFailure::BadOption);
    }
    let options = flag
        .with_tuple_element(1, |options| {
            let class = options
                .class()
                .map_err(selected_process_flag_projection_failure)?;
            if matches!(class, LexicalTermClass::Nil) {
                return Ok(MonitorNodesOpts::BARE);
            }
            let LexicalTermClass::Map { pairs } = class else {
                return Err(SelectedProcessFlagParseFailure::Badarg);
            };
            let mut known = 0usize;
            let option_bool =
                |key: &'static str| -> Result<Option<bool>, SelectedProcessFlagParseFailure> {
                    selected_atom_map_atom(options, key, pairs)?.map_or(Ok(None), |value| {
                        match value.as_str() {
                            "true" => Ok(Some(true)),
                            "false" => Ok(Some(false)),
                            _ => Err(SelectedProcessFlagParseFailure::Badarg),
                        }
                    })
                };
            let list = match option_bool("list")? {
                None => false,
                Some(true) => {
                    known += 1;
                    true
                }
                Some(false) => return Err(SelectedProcessFlagParseFailure::Badarg),
            };
            let conn_id = match option_bool("connection_id")? {
                None => false,
                Some(value) => {
                    known += 1;
                    value
                }
            };
            let reason = match option_bool("nodedown_reason")? {
                None => false,
                Some(value) => {
                    known += 1;
                    value
                }
            };
            let node_type = match selected_atom_map_atom(options, "node_type", pairs)? {
                None => NodeTypeOpt::None,
                Some(value) => {
                    known += 1;
                    match value.as_str() {
                        "visible" => NodeTypeOpt::Visible,
                        "hidden" => NodeTypeOpt::Hidden,
                        "all" => NodeTypeOpt::All,
                        _ => return Err(SelectedProcessFlagParseFailure::Badarg),
                    }
                }
            };
            if known != pairs {
                return Err(SelectedProcessFlagParseFailure::Badarg);
            }
            Ok(MonitorNodesOpts {
                info_map: !list,
                conn_id,
                node_type,
                reason,
            })
        })
        .map_err(selected_process_flag_projection_failure)?
        .ok_or(SelectedProcessFlagParseFailure::Invariant)??;
    Ok(Some(options))
}

fn selected_process_flag_plan(
    args: BifArgs<'_>,
) -> Result<SelectedProcessFlag, SelectedProcessFlagParseFailure> {
    args.with_term_ref_pair(0, 1, |flag, value| {
        if let Some(options) = selected_monitor_nodes_options(flag)? {
            return Ok(SelectedProcessFlag::MonitorNodes {
                enabled: selected_process_flag_bool(value)?,
                options,
            });
        }
        let flag = flag
            .as_atom()
            .map_err(selected_process_flag_projection_failure)?
            .ok_or(SelectedProcessFlagParseFailure::BadOption)?;
        Ok(match flag.as_str() {
            "scheduler" => {
                SelectedProcessFlag::Scheduler(selected_process_flag_nonnegative(value)?)
            }
            "trap_exit" => SelectedProcessFlag::TrapExit(selected_process_flag_bool(value)?),
            "priority" => {
                let value = value
                    .as_atom()
                    .map_err(selected_process_flag_projection_failure)?
                    .ok_or(SelectedProcessFlagParseFailure::Badarg)?;
                SelectedProcessFlag::Priority(match value.as_str() {
                    "max" => ProcessPriority::Max,
                    "high" => ProcessPriority::High,
                    "normal" => ProcessPriority::Normal,
                    "low" => ProcessPriority::Low,
                    _ => return Err(SelectedProcessFlagParseFailure::Badarg),
                })
            }
            "async_dist" => SelectedProcessFlag::AsyncDist(selected_process_flag_bool(value)?),
            "error_handler" => SelectedProcessFlag::ErrorHandler(
                value
                    .as_atom()
                    .map_err(selected_process_flag_projection_failure)?
                    .ok_or(SelectedProcessFlagParseFailure::Badarg)?,
            ),
            "min_heap_size" => {
                SelectedProcessFlag::MinHeapSize(selected_process_flag_nonnegative(value)?)
            }
            "fullsweep_after" => SelectedProcessFlag::FullsweepAfter(
                selected_process_flag_nonnegative(value)? as u16 as u32,
            ),
            "min_bin_vheap_size" => {
                SelectedProcessFlag::MinBinVheapSize(selected_process_flag_nonnegative(value)?)
            }
            "max_heap_size" => return selected_max_heap_size(value),
            "message_queue_data" => {
                let value = value
                    .as_atom()
                    .map_err(selected_process_flag_projection_failure)?
                    .ok_or(SelectedProcessFlagParseFailure::Badarg)?;
                SelectedProcessFlag::MessageQueueDataOffHeap(match value.as_str() {
                    "on_heap" => false,
                    "off_heap" => true,
                    _ => return Err(SelectedProcessFlagParseFailure::Badarg),
                })
            }
            "sensitive" => SelectedProcessFlag::Sensitive(selected_process_flag_bool(value)?),
            "monitor_nodes" => SelectedProcessFlag::MonitorNodes {
                enabled: selected_process_flag_bool(value)?,
                options: MonitorNodesOpts::BARE,
            },
            "save_calls" => {
                let depth = selected_process_flag_nonnegative(value)?;
                if depth > 10_000 {
                    return Err(SelectedProcessFlagParseFailure::Badarg);
                }
                SelectedProcessFlag::SaveCalls(depth)
            }
            _ => return Err(SelectedProcessFlagParseFailure::BadOption),
        })
    })
    .map_err(selected_process_flag_access_failure)?
}

/// Selected current-process authority for `erlang:process_flag/2`.
#[bif(
    module = "erlang",
    name = "process_flag",
    arity = 2,
    cost = 1,
    wants_process = true
)]
fn bif_process_flag_selected<'call>(
    _caller: &Pid,
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    process: &mut ProcessBifContext<'_>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let plan = match selected_process_flag_plan(args) {
        Ok(plan) => plan,
        Err(rejection) => {
            let exception = match rejection {
                SelectedProcessFlagParseFailure::Badarg => ExceptionSpec::Badarg,
                SelectedProcessFlagParseFailure::BadOption => ExceptionSpec::BadOption,
                SelectedProcessFlagParseFailure::SystemLimit => ExceptionSpec::SystemLimit,
                SelectedProcessFlagParseFailure::Invariant => ExceptionSpec::RustPanic,
            };
            return call
                .raise(exception)
                .expect("an invalid process flag leaves the exception terminal available");
        }
    };
    let outcome = call
        .return_atom(args, Atom::known("ok"))
        .unwrap_or_else(|_| {
            call.raise(ExceptionSpec::SystemLimit)
                .expect("a rejected process-flag terminal leaves the exception terminal available")
        });
    if matches!(&outcome, dreamvm_bif_traits::NativeOutcome::Return(_)) {
        process
            .select_process_flag(plan)
            .expect("one selected process BIF installs at most one effect");
    }
    outcome
}

// ---------------------------------------------------------------------------
// erlang:process_info/2
// ---------------------------------------------------------------------------

fn selected_process_info_atom_request(atom: &Atom) -> Option<SelectedIntrospectRequest> {
    Some(match atom.as_str() {
        "current_stacktrace" => SelectedIntrospectRequest::CurrentStacktrace,
        "dictionary" => SelectedIntrospectRequest::Dictionary,
        "stack_size" => SelectedIntrospectRequest::StackSize,
        "catchlevel" => SelectedIntrospectRequest::CatchLevel,
        "label" => SelectedIntrospectRequest::Label,
        "backtrace" => SelectedIntrospectRequest::Backtrace,
        "current_function" => SelectedIntrospectRequest::CurrentFunction,
        "current_location" => SelectedIntrospectRequest::CurrentLocation,
        "garbage_collection_info" => SelectedIntrospectRequest::GcInfo,
        "registered_name"
        | "messages"
        | "links"
        | "monitors"
        | "priority"
        | "trap_exit"
        | "status"
        | "message_queue_len"
        | "heap_size"
        | "total_heap_size"
        | "reductions"
        | "memory"
        | "garbage_collection"
        | "error_handler"
        | "initial_call"
        | "monitored_by"
        | "last_calls"
        | "group_leader"
        | "suspending"
        | "trace"
        | "binary"
        | "sequential_trace_token"
        | "min_heap_size"
        | "min_bin_vheap_size"
        | "max_heap_size"
        | "message_queue_data"
        | "magic_ref"
        | "fullsweep_after"
        | "parent"
        | "async_dist"
        | "priority_messages" => SelectedIntrospectRequest::OwnerRead {
            request_argument: 1,
        },
        _ => return None,
    })
}

fn selected_process_info_key_is_valid(key: TermRef<'_>) -> Result<bool, ()> {
    if let Some(atom) = key.as_atom().map_err(|_| ())? {
        return Ok(selected_process_info_atom_request(&atom).is_some());
    }
    let Some(valid) = key
        .with_tuple(|tuple| {
            if tuple.arity() != 2 {
                return Ok(false);
            }
            let tag = tuple
                .with_element(0, |tag| tag.as_atom())
                .map_err(|_| ())?
                .map_err(|_| ())?;
            Ok(tag.is_some_and(|tag| tag.as_str() == "dictionary"))
        })
        .map_err(|_| ())?
    else {
        return Ok(false);
    };
    valid
}

// OTP pi_args[] decides whether even a missing target enters send_signal.
fn selected_process_info_force_signal(key: &str) -> bool {
    matches!(
        key,
        "current_function"
            | "messages"
            | "links"
            | "monitors"
            | "monitored_by"
            | "dictionary"
            | "memory"
            | "binary"
            | "backtrace"
            | "total_heap_size"
            | "suspending"
            | "current_location"
            | "current_stacktrace"
            | "magic_ref"
            | "label"
    )
}

fn selected_process_info_request(
    args: BifArgs<'_>,
) -> Result<(SelectedIntrospectRequest, u32, bool), ()> {
    args.with_term_ref(1, |key| {
        if let Some(atom) = key.as_atom().map_err(|_| ())? {
            return selected_process_info_atom_request(&atom)
                .map(|request| {
                    (
                        request,
                        1,
                        selected_process_info_force_signal(atom.as_str()),
                    )
                })
                .ok_or(());
        }
        let dictionary = key
            .with_tuple(|tuple| {
                if tuple.arity() != 2 {
                    return Ok(false);
                }
                let tag = tuple
                    .with_element(0, |tag| tag.as_atom())
                    .map_err(|_| ())?
                    .map_err(|_| ())?;
                Ok(tag.is_some_and(|tag| tag.as_str() == "dictionary"))
            })
            .map_err(|_| ())?
            .transpose()?;
        if dictionary == Some(true) {
            return Ok((
                SelectedIntrospectRequest::DictionaryKey {
                    request_argument: 1,
                    tuple_element: 1,
                },
                1,
                true,
            ));
        }

        let mut force_signal = false;
        let mut valid = true;
        let mut projection_failed = false;
        let mut charged_items = 0u32;
        let mut seen_atoms = Vec::<Atom>::new();
        let visit = key
            .visit_list(usize::MAX, |item| match item {
                TermRefListItem::Element(item) => {
                    match item.as_atom().map_err(|_| ()) {
                        Ok(Some(atom)) => {
                            if selected_process_info_atom_request(&atom).is_none() {
                                valid = false;
                                return false;
                            }
                            force_signal |= selected_process_info_force_signal(atom.as_str());
                            // OTP caches each ordinary atom key's value in
                            // part_res[ix]. Duplicates reuse that one billed
                            // process_info_aux call.
                            if !seen_atoms.contains(&atom) {
                                seen_atoms.push(atom);
                                charged_items = charged_items.saturating_add(1);
                            }
                            true
                        }
                        Ok(None) => match selected_process_info_key_is_valid(item) {
                            Ok(true) => {
                                force_signal = true;
                                // Tuple2 dictionary keys bypass part_res and
                                // call process_info_aux for every occurrence.
                                charged_items = charged_items.saturating_add(1);
                                true
                            }
                            Ok(false) => {
                                valid = false;
                                false
                            }
                            Err(()) => {
                                projection_failed = true;
                                false
                            }
                        },
                        Err(()) => {
                            projection_failed = true;
                            false
                        }
                    }
                }
                TermRefListItem::ImproperTail(_) => {
                    valid = false;
                    false
                }
            })
            .map_err(|_| ())?;
        if projection_failed || !valid {
            return Err(());
        }
        let RegionSetListVisit::Proper { .. } = visit else {
            return Err(());
        };
        Ok((
            SelectedIntrospectRequest::KeyList {
                request_argument: 1,
            },
            charged_items,
            force_signal,
        ))
    })
    .map_err(|_| ())?
}

fn selected_process_info_target(
    args: BifArgs<'_>,
    process: &ProcessBifContext<'_>,
) -> Result<dreamvm_process::SelectedProcessInfoTarget, ExceptionSpec> {
    match args.with_term_ref(0, |target| {
        target.with_pid(|target| {
            if selected_process_info_target_is_current(
                target,
                process.current_pid(),
                process.identity_domain(),
            ) {
                dreamvm_process::SelectedProcessInfoTarget::Current
            } else {
                dreamvm_process::SelectedProcessInfoTarget::Pid(target.clone())
            }
        })
    }) {
        Ok(Ok(Some(target))) => Ok(target),
        Ok(Ok(None)) => Err(ExceptionSpec::Badarg),
        Ok(Err(_)) | Err(_) => Err(ExceptionSpec::RustPanic),
    }
}

fn selected_process_info_target_is_current(
    target: &Pid,
    current: Option<&Pid>,
    identity_domain: &dreamvm_term::VmIdentityDomain,
) -> bool {
    let Some(target_parts) = target.local_parts(identity_domain) else {
        return false;
    };
    current.and_then(|current| current.local_parts(identity_domain)) == Some(target_parts)
}

/// `erlang:process_info/2` reads one process-information item or an ordered list.
///
/// A single key returns `{Key, Value}`, except an absent registered name returns
/// `[]`. A proper key list preserves order and duplicates, wrapping every item
/// as `{Key, Value}`. `{dictionary, Key}` looks up one process-dictionary entry.
/// Dead local processes and stale local PIDs return `undefined`. Unsupported
/// keys, improper lists, non-PIDs, and PIDs from another node raise `badarg`.
/// Keys are validated before checking whether a local target still exists.
/// Self queries retain the caller's current reduction budget. Requested values,
/// including `reductions`, are captured before the query's item work is charged.
///
/// OTP source: `erts/emulator/beam/erl_bif_info.c::process_info_bif`.
#[bif(
    module = "erlang",
    name = "process_info",
    arity = 2,
    cost = 0,
    wants_process = true
)]
fn bif_process_info_selected<'call>(
    _caller: &Pid,
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    process: &mut ProcessBifContext<'_>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let target = match selected_process_info_target(args, process) {
        Ok(target) => target,
        Err(error) => {
            return call
                .raise(error)
                .expect("a rejected process-info PID leaves the terminal available");
        }
    };
    let (request, items, force_signal) = match selected_process_info_request(args) {
        Ok(request) => request,
        Err(()) => {
            return call
                .raise(ExceptionSpec::Badarg)
                .expect("a rejected process-info key leaves the exception terminal available");
        }
    };
    if let Some(target_pid) = target.pid() {
        if !process.is_local_node(&target_pid.node_atom()) && !process.is_local_pid(target_pid) {
            return call
                .raise(ExceptionSpec::Badarg)
                .expect("a remote process-info target leaves the exception terminal available");
        }
        if !process.is_local_pid(target_pid) {
            return call
                .return_atom(args, Atom::known("undefined"))
                .unwrap_or_else(|_| {
                    call.raise(ExceptionSpec::SystemLimit).expect(
                        "a rejected undefined build leaves the exception terminal available",
                    )
                });
        }
    }
    let outcome = call
        .return_atom(args, Atom::known("ok"))
        .unwrap_or_else(|_| {
            call.raise(ExceptionSpec::SystemLimit)
                .expect("a refused query marker leaves its exception terminal")
        });
    if matches!(&outcome, dreamvm_bif_traits::NativeOutcome::Return(_)) {
        process
            .select_process_info(target, request, items, force_signal)
            .expect("one canonical process-info call selects one effect");
    }
    outcome
}

// ---------------------------------------------------------------------------
// erlang:process_info/1
// ---------------------------------------------------------------------------

/// `erlang:process_info/1` -- retrieve all default info items about a process.
///
/// Returns `[{Key, Value} | ...]` for the standard set of keys, or `undefined`
/// if the process does not exist.
///
/// The key list matches OTP's `pi_1_keys[]` from
/// `erts/emulator/beam/erl_bif_info.c::process_info_1`:
///
///   registered_name, current_function, initial_call, status, message_queue_len,
///   links, dictionary, trap_exit, error_handler, priority, group_leader,
///   total_heap_size, heap_size, stack_size, reductions, garbage_collection,
///   suspending
///
/// Each entry is always wrapped as a `{Key, Value}` tuple (the `ALWAYS_WRAP`
/// contract, same as the list-of-keys form of `process_info/2`).
///
/// OTP source: `erts/emulator/beam/erl_bif_info.c::process_info_1` --
///   `process_info_bif(BIF_P, BIF_ARG_1, pi_1_keys_list, 0, 0)`.
#[bif(
    module = "erlang",
    name = "process_info",
    arity = 1,
    cost = 0,
    wants_process = true
)]
fn bif_process_info_1_selected<'call>(
    _caller: &Pid,
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    process: &mut ProcessBifContext<'_>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let target = match selected_process_info_target(args, process) {
        Ok(target) => target,
        Err(error) => {
            return call
                .raise(error)
                .expect("a rejected process-info PID leaves the terminal available");
        }
    };
    if let Some(target_pid) = target.pid() {
        if !process.is_local_node(&target_pid.node_atom()) && !process.is_local_pid(target_pid) {
            return call
                .raise(ExceptionSpec::Badarg)
                .expect("a remote process-info target leaves the exception terminal available");
        }
        if !process.is_local_pid(target_pid) {
            return call
                .return_atom(args, Atom::known("undefined"))
                .unwrap_or_else(|_| {
                    call.raise(ExceptionSpec::SystemLimit).expect(
                        "a rejected undefined build leaves the exception terminal available",
                    )
                });
        }
    }
    let outcome = call
        .return_atom(args, Atom::known("ok"))
        .unwrap_or_else(|_| {
            call.raise(ExceptionSpec::SystemLimit)
                .expect("a refused query marker leaves its exception terminal")
        });
    if matches!(&outcome, dreamvm_bif_traits::NativeOutcome::Return(_)) {
        process
            .select_process_info(
                target,
                SelectedIntrospectRequest::DefaultList,
                PROCESS_INFO_DEFAULT_KEYS.len() as u32,
                true,
            )
            .expect("one canonical process-info call selects one effect");
    }
    outcome
}

// ---------------------------------------------------------------------------
// erlang:function_exported/3
// ---------------------------------------------------------------------------

/// `erlang:function_exported/3` checks the public builtins, then active code.
///
/// OTP observes the active code index and the public builtin set without
/// loading an absent module. Every small arity is narrowed through the same
/// 32-bit coordinate as OTP's C BIF, including its wrapping behavior.
/// OTP source: `erts/emulator/beam/bif.c::function_exported_3`.
#[bif(
    module = "erlang",
    name = "function_exported",
    arity = 3,
    cost = 1,
    wants_process = true
)]
fn bif_function_exported_selected<'call>(
    _caller: &Pid,
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    process: &mut ProcessBifContext<'_>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let module = match selected_process_observation_atom(args, 0) {
        Ok(value) => value,
        Err(exception) => return selected_process_observation_raise(call, exception),
    };
    let function = match selected_process_observation_atom(args, 1) {
        Ok(value) => value,
        Err(exception) => return selected_process_observation_raise(call, exception),
    };
    let arity = match args.with_term_ref(2, |arity| arity.as_small()) {
        Ok(Some(value)) => value as u32,
        Ok(None) => return selected_process_observation_raise(call, ExceptionSpec::Badarg),
        Err(dreamvm_bif_traits::BifArgAccessRejection::Projection(
            dreamvm_term::RegionSetTermProjectionRejection::Allocation,
        )) => {
            return selected_process_observation_raise(call, ExceptionSpec::SystemLimit);
        }
        Err(_) => return selected_process_observation_raise(call, ExceptionSpec::RustPanic),
    };
    let exported = is_builtin_atoms(&module, &function, arity)
        || process.current_module_exports(&module, &function, arity);
    match call.return_bool(args, exported) {
        Ok(outcome) => outcome,
        Err(failure) => selected_process_observation_install_failure(call, failure),
    }
}

fn selected_process_observation_atom(
    args: BifArgs<'_>,
    index: usize,
) -> Result<Atom, ExceptionSpec> {
    match args.with_term_ref(index, |value| value.as_atom()) {
        Ok(Ok(Some(value))) => Ok(value),
        Ok(Ok(None)) => Err(ExceptionSpec::Badarg),
        Ok(Err(dreamvm_term::RegionSetTermProjectionRejection::Allocation))
        | Err(dreamvm_bif_traits::BifArgAccessRejection::Projection(
            dreamvm_term::RegionSetTermProjectionRejection::Allocation,
        )) => Err(ExceptionSpec::SystemLimit),
        Ok(Err(_)) | Err(_) => Err(ExceptionSpec::RustPanic),
    }
}

fn selected_process_observation_install_failure<'call>(
    call: &mut NativeCall<'call>,
    failure: dreamvm_bif_traits::NativeCallInstallRejection,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let exception = match failure {
        dreamvm_bif_traits::NativeCallInstallRejection::Allocation
        | dreamvm_bif_traits::NativeCallInstallRejection::Build(
            dreamvm_term::RegionSetTermBuildRejection::Allocation,
        ) => ExceptionSpec::SystemLimit,
        _ => ExceptionSpec::RustPanic,
    };
    selected_process_observation_raise(call, exception)
}

fn selected_process_observation_raise<'call>(
    call: &mut NativeCall<'call>,
    exception: ExceptionSpec,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    call.raise(exception)
        .expect("a rejected process observation leaves the exception terminal available")
}

/// Check whether the active public BIF inventory contains an MFA.
///
/// Used by `erlang:function_exported/3` and native fun validation.
pub(crate) fn is_builtin_atoms(
    module_atom: &erly_symbols::Atom,
    function_atom: &erly_symbols::Atom,
    arity: u32,
) -> bool {
    use crate::dispatch::BIF_REGISTRY;
    // Check pure BIF registry.
    for entry in BIF_REGISTRY.iter() {
        if entry.visibility == BifVisibility::Public
            && entry.arity == arity
            && module_atom.as_str() == entry.module
            && function_atom.as_str() == entry.function
        {
            // ADR 0036: a capability-gated BIF is a builtin only on a VM that
            // enabled its tag. On a VM without it the BIF was filtered out of the
            // dispatch table, so introspection must agree it is absent -- "absent
            // means absent" across dispatch and `function_exported/3` alike.
            if let Some(tag) = entry.capability
                && !crate::vm_registries::current_or_fallback().has_test_capability(tag)
            {
                continue;
            }
            return true;
        }
    }
    // Check process BIF registry.

    for entry in PROCESS_BIF_REGISTRY.iter() {
        if entry.visibility == BifVisibility::Public
            && entry.arity == arity
            && module_atom.as_str() == entry.module
            && function_atom.as_str() == entry.function
        {
            return true;
        }
    }
    false
}

// ---------------------------------------------------------------------------
// erlang:read_timer/{1,2} and erlang:cancel_timer/{1,2}
// ---------------------------------------------------------------------------

/// Access one selected timer using OTP's synchronous `/1` contract.
///
/// A wheel-local access remains in the caller's current scheduler slot. A
/// sibling-home access parks through a typed result cell; the owner scheduler
/// performs the wheel operation once after that trap is installed.
fn selected_timer_access_sync<'call>(
    caller: &Pid,
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    process: &mut ProcessBifContext<'_>,
    cancel: bool,
    info: bool,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    if process.current_pid() != Some(caller) {
        return selected_process_observation_raise(call, ExceptionSpec::RustPanic);
    }
    let reference = match args.with_term_ref(0, selected_timer_reference) {
        Ok(Ok(reference)) => reference,
        Ok(Err(error)) => return selected_process_observation_raise(call, error),
        Err(_) => return selected_process_observation_raise(call, ExceptionSpec::RustPanic),
    };
    let Some(reference) = reference else {
        return call
            .return_atom(args, Atom::known("false"))
            .unwrap_or_else(|failure| selected_process_observation_install_failure(call, failure));
    };
    if dreamvm_timer::arming_home_of_ref(&reference).is_some_and(|home| {
        home >= crate::vm_registries::current_or_fallback()
            .total_schedulers
            .load(std::sync::atomic::Ordering::Acquire)
    }) {
        // OTP `access_bif_timer` takes its immediate no-timer arm when the
        // encoded scheduler id is outside `erts_no_schedulers`.
        return call
            .return_atom(args, Atom::known("false"))
            .unwrap_or_else(|failure| selected_process_observation_install_failure(call, failure));
    }
    match process.timer_access_route(&reference) {
        dreamvm_process::process_bif::SelectedTimerAccessRoute::NoTimer => call
            .return_atom(args, Atom::known("false"))
            .unwrap_or_else(|failure| selected_process_observation_install_failure(call, failure)),
        dreamvm_process::process_bif::SelectedTimerAccessRoute::Local => {
            let outcome = match call.return_atom(args, Atom::known("ok")) {
                Ok(outcome) => outcome,
                Err(failure) => return selected_process_observation_install_failure(call, failure),
            };
            if matches!(&outcome, dreamvm_bif_traits::NativeOutcome::Return(_)) {
                process
                    .select_local_timer_access(reference, cancel, info)
                    .expect("one selected process BIF installs at most one effect");
            }
            outcome
        }
        dreamvm_process::process_bif::SelectedTimerAccessRoute::Remote(arming_home) => {
            let wait = match process.select_remote_timer_access(arming_home, reference, cancel) {
                Ok(wait) => wait,
                Err(()) => {
                    return selected_process_observation_raise(call, ExceptionSpec::RustPanic);
                }
            };
            dreamvm_bif_traits::NativeOutcome::TrapFuture(Box::pin(async move {
                let remaining = wait.await;
                dreamvm_error::TrapCompletion::Resume(dreamvm_error::resume::return_build(
                    move |builder| {
                        let value = match (info, remaining) {
                            (false, _) => builder.atom(Atom::known("ok"))?,
                            (true, Some(ms)) => builder.unsigned_integer(ms)?,
                            (true, None) => builder.atom(Atom::known("false"))?,
                        };
                        builder.select_result(value)
                    },
                ))
            }))
        }
    }
}

/// Classify OTP references without exporting a resident term. A MagicRef is
/// still a reference, but cannot name an ordinary timer-wheel entry.
fn selected_timer_reference(value: TermRef<'_>) -> Result<Option<Ref>, ExceptionSpec> {
    let class = value.class().map_err(|_| ExceptionSpec::RustPanic)?;
    if class != LexicalTermClass::Reference {
        return Err(ExceptionSpec::Badarg);
    }
    if let Some(reference) = value
        .with_ordinary_ref(Clone::clone)
        .map_err(|_| ExceptionSpec::RustPanic)?
    {
        return Ok(Some(reference));
    }
    if value
        .with_magic_ref(|_| ())
        .map_err(|_| ExceptionSpec::RustPanic)?
        .is_some()
    {
        return Ok(None);
    }
    Err(ExceptionSpec::RustPanic)
}

fn selected_timer_access_async<'call>(
    caller: &Pid,
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    process: &mut ProcessBifContext<'_>,
    cancel: bool,
    info: bool,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    if process.current_pid() != Some(caller) {
        return selected_process_observation_raise(call, ExceptionSpec::RustPanic);
    }
    let mut reference = match args.with_term_ref(0, selected_timer_reference) {
        Ok(Ok(reference)) => reference,
        Ok(Err(error)) => return selected_process_observation_raise(call, error),
        Err(_) => return selected_process_observation_raise(call, ExceptionSpec::RustPanic),
    };
    if reference.as_ref().is_some_and(|reference| {
        dreamvm_timer::arming_home_of_ref(reference).is_some_and(|home| {
            home >= crate::vm_registries::current_or_fallback()
                .total_schedulers
                .load(std::sync::atomic::Ordering::Acquire)
        })
    }) {
        reference = None;
    }
    let arming_home = match reference
        .as_ref()
        .map(|reference| process.timer_access_route(reference))
    {
        None | Some(dreamvm_process::process_bif::SelectedTimerAccessRoute::NoTimer) => {
            reference = None;
            None
        }
        Some(dreamvm_process::process_bif::SelectedTimerAccessRoute::Local) => None,
        Some(dreamvm_process::process_bif::SelectedTimerAccessRoute::Remote(home)) => Some(home),
    };
    let outcome = match call.return_atom(args, Atom::known("ok")) {
        Ok(outcome) => outcome,
        Err(failure) => return selected_process_observation_install_failure(call, failure),
    };
    if matches!(&outcome, dreamvm_bif_traits::NativeOutcome::Return(_)) {
        process
            .select_async_timer_access(reference, arming_home, cancel, info)
            .expect("one selected process BIF installs at most one effect");
    }
    outcome
}

/// OTP `parse_bif_timer_options` validates the whole option list before the
/// timer reference. Repeated recognized options overwrite the previous value.
fn selected_timer_access_options(
    options: TermRef<'_>,
    allow_info: bool,
) -> Result<TimerInfoOpts, SelectedSpawnParseFailure> {
    let mut parsed = TimerInfoOpts::default();
    let mut failure = None;
    let end = options
        .visit_list(usize::MAX, |item| {
            let TermRefListItem::Element(option) = item else {
                failure = Some(SelectedSpawnParseFailure::Badarg);
                return false;
            };
            let parsed_option = (|| {
                let Some(fields) = option
                    .with_tuple(|tuple| {
                        if tuple.arity() != 2 {
                            return Err(SelectedSpawnParseFailure::Badarg);
                        }
                        let key = tuple
                            .with_element(0, |value| value.as_atom())
                            .map_err(selected_spawn_projection_failure)?
                            .map_err(selected_spawn_projection_failure)?
                            .ok_or(SelectedSpawnParseFailure::Badarg)?;
                        let value = tuple
                            .with_element(1, |value| value.as_atom())
                            .map_err(selected_spawn_projection_failure)?
                            .map_err(selected_spawn_projection_failure)?
                            .ok_or(SelectedSpawnParseFailure::Badarg)?;
                        Ok((key, value))
                    })
                    .map_err(selected_spawn_projection_failure)?
                else {
                    return Err(SelectedSpawnParseFailure::Badarg);
                };
                let (key, value) = fields?;
                let value = match value.as_str() {
                    "true" => true,
                    "false" => false,
                    _ => return Err(SelectedSpawnParseFailure::Badarg),
                };
                match key.as_str() {
                    "async" => parsed.async_mode = value,
                    "info" if allow_info => parsed.info = value,
                    _ => return Err(SelectedSpawnParseFailure::Badarg),
                }
                Ok(())
            })();
            if let Err(error) = parsed_option {
                failure = Some(error);
            }
            failure.is_none()
        })
        .map_err(selected_spawn_projection_failure)?;
    if let Some(failure) = failure {
        return Err(failure);
    }
    selected_spawn_list_end(end)?;
    Ok(parsed)
}

/// Selected synchronous `erlang:cancel_timer/1`.
#[bif(
    module = "erlang",
    name = "cancel_timer",
    arity = 1,
    cost = 0,
    wants_process = true
)]
fn bif_cancel_timer_1_selected<'call>(
    caller: &Pid,
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    process: &mut ProcessBifContext<'_>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_timer_access_sync(caller, call, args, process, true, true)
}

/// Selected synchronous `erlang:read_timer/1`.
#[bif(
    module = "erlang",
    name = "read_timer",
    arity = 1,
    cost = 0,
    wants_process = true
)]
fn bif_read_timer_1_selected<'call>(
    caller: &Pid,
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    process: &mut ProcessBifContext<'_>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_timer_access_sync(caller, call, args, process, false, true)
}

fn selected_timer_access_2<'call>(
    caller: &Pid,
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    process: &mut ProcessBifContext<'_>,
    cancel: bool,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    // OTP parses all options before it validates the reference argument.
    let options = match args.with_term_ref(1, |value| selected_timer_access_options(value, cancel))
    {
        Ok(Ok(options)) => options,
        Ok(Err(SelectedSpawnParseFailure::Badarg)) => {
            return selected_process_observation_raise(call, ExceptionSpec::Badarg);
        }
        Ok(Err(SelectedSpawnParseFailure::SystemLimit)) => {
            return selected_process_observation_raise(call, ExceptionSpec::SystemLimit);
        }
        Ok(Err(SelectedSpawnParseFailure::Invariant)) | Err(_) => {
            return selected_process_observation_raise(call, ExceptionSpec::RustPanic);
        }
    };
    if options.async_mode {
        selected_timer_access_async(caller, call, args, process, cancel, options.info)
    } else {
        selected_timer_access_sync(caller, call, args, process, cancel, options.info)
    }
}

/// Selected OTP `cancel_timer/2` options and info-message contract.
#[bif(
    module = "erlang",
    name = "cancel_timer",
    arity = 2,
    cost = 0,
    wants_process = true
)]
fn bif_cancel_timer_2_selected<'call>(
    caller: &Pid,
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    process: &mut ProcessBifContext<'_>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_timer_access_2(caller, call, args, process, true)
}

/// Selected OTP `read_timer/2`; `{info, Bool}` is invalid here.
#[bif(
    module = "erlang",
    name = "read_timer",
    arity = 2,
    cost = 0,
    wants_process = true
)]
fn bif_read_timer_2_selected<'call>(
    caller: &Pid,
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    process: &mut ProcessBifContext<'_>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_timer_access_2(caller, call, args, process, false)
}

/// Parsed timer-access options. `cancel_timer/2` accepts `{async, Bool}` and
/// `{info, Bool}`; `read_timer/2` accepts only `{async, Bool}`. OTP defaults:
/// `async=false`, `info=true`
/// (`erl_hl_timer.c` `parse_bif_timer_options`).
struct TimerInfoOpts {
    async_mode: bool,
    info: bool,
}

impl Default for TimerInfoOpts {
    /// OTP defaults: `async = false`, `info = true`
    /// (`erl_hl_timer.c` `parse_bif_timer_options`).
    fn default() -> Self {
        Self {
            async_mode: false,
            info: true,
        }
    }
}

/// Inclusive external monotonic millisecond bounds advertised by
/// `erlang:system_info(start_time/end_time)` on the nanosecond runtime.
///
/// OTP `erl_time.h` derives the external interval from its internal time
/// interval and epoch offset. These are the same signed bounds exposed by
/// DREAM's system information; they are not the unsigned wheel's epoch.
pub const TIMER_MONOTONIC_END_MS: u64 = 8_646_911_283_000;

const TIMER_MONOTONIC_START_MS: i64 = -576_460_752_000;

// OTP erl_hl_timer.c parses these options without a reduction bump.
fn selected_timer_options(args: BifArgs<'_>) -> Result<bool, ExceptionSpec> {
    let mut absolute = false;
    let mut failure = None;
    let end = args.with_term_ref(3, |options| {
        options.visit_list(usize::MAX, |item| match item {
            TermRefListItem::Element(option) => {
                let parsed = (|| {
                    let Some(fields) = option
                        .with_tuple(|tuple| {
                            if tuple.arity() != 2 {
                                return Err(ExceptionSpec::BadOption);
                            }
                            let key = tuple
                                .with_element(0, |key| key.as_atom())
                                .map_err(crate::arith::selected_projection_exception)?
                                .map_err(crate::arith::selected_projection_exception)?;
                            let value = tuple
                                .with_element(1, |value| value.as_atom())
                                .map_err(crate::arith::selected_projection_exception)?
                                .map_err(crate::arith::selected_projection_exception)?;
                            Ok((key, value))
                        })
                        .map_err(crate::arith::selected_projection_exception)?
                    else {
                        return Err(ExceptionSpec::BadOption);
                    };
                    let (key, value) = fields?;
                    if key.is_none_or(|key| key.as_str() != "abs") {
                        return Err(ExceptionSpec::BadOption);
                    }
                    match value.as_ref().map(Atom::as_str) {
                        Some("true") => absolute = true,
                        Some("false") => absolute = false,
                        _ => return Err(ExceptionSpec::BadOption),
                    }
                    Ok(())
                })();
                if let Err(error) = parsed {
                    failure = Some(error);
                    false
                } else {
                    true
                }
            }
            TermRefListItem::ImproperTail(_) => {
                failure = Some(ExceptionSpec::BadOption);
                false
            }
        })
    });
    let end = end
        .map_err(crate::arith::selected_access_exception)?
        .map_err(crate::arith::selected_projection_exception)?;
    if let Some(error) = failure {
        return Err(error);
    }
    if !matches!(end, RegionSetListVisit::Proper { .. }) {
        return Err(ExceptionSpec::BadOption);
    }
    Ok(absolute)
}

fn selected_timer_deadline(args: BifArgs<'_>, absolute: bool) -> Result<u64, ExceptionSpec> {
    use dreamvm_bif_traits::RegionSetIntegerSignMagnitude;
    let integer = args
        .with_term_ref(0, |time| time.integer_sign_magnitude())
        .map_err(crate::arith::selected_access_exception)?
        .map_err(crate::arith::selected_projection_exception)?;
    let time = match integer {
        RegionSetIntegerSignMagnitude::Nonnegative(value) => i64::try_from(value).ok(),
        RegionSetIntegerSignMagnitude::Negative(value) => i64::try_from(-(i128::from(value))).ok(),
        _ => None,
    }
    .ok_or(ExceptionSpec::TimerTime)?;
    if absolute {
        if time < TIMER_MONOTONIC_START_MS || time > TIMER_MONOTONIC_END_MS as i64 {
            return Err(ExceptionSpec::TimerTime);
        }
        // The canonical monotonic clock starts near zero. A valid negative
        // external deadline is already past, so it expires on the next sweep.
        Ok(u64::try_from(time).unwrap_or(0))
    } else {
        let delay = u64::try_from(time).map_err(|_| ExceptionSpec::TimerTime)?;
        dreamvm_timer::now_ms()
            .checked_add(delay)
            .filter(|deadline| *deadline <= TIMER_MONOTONIC_END_MS)
            .ok_or(ExceptionSpec::TimerTime)
    }
}

fn selected_arm_timer<'call>(
    caller: &Pid,
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    process: &mut ProcessBifContext<'_>,
    options: bool,
    kind: dreamvm_timer::DeliveryKind,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    use dreamvm_timer::SelectedTimerDestination;
    if process.current_pid() != Some(caller) {
        return selected_process_observation_raise(call, ExceptionSpec::RustPanic);
    }
    // OTP erl_hl_timer.c validates options, then Time, then Dest.
    let absolute = if options {
        match selected_timer_options(args) {
            Ok(absolute) => absolute,
            Err(error) => return selected_process_observation_raise(call, error),
        }
    } else {
        false
    };
    let deadline = match selected_timer_deadline(args, absolute) {
        Ok(deadline) => deadline,
        Err(error) => return selected_process_observation_raise(call, error),
    };
    let destination = match args.with_term_ref(1, |value| {
        match value
            .class()
            .map_err(crate::arith::selected_projection_exception)?
        {
            LexicalTermClass::Pid => value
                .with_pid(Clone::clone)
                .map_err(crate::arith::selected_projection_exception)?
                .map(SelectedTimerDestination::Pid)
                .ok_or(ExceptionSpec::RustPanic),
            LexicalTermClass::Atom => value
                .as_atom()
                .map_err(crate::arith::selected_projection_exception)?
                .map(SelectedTimerDestination::Name)
                .ok_or(ExceptionSpec::RustPanic),
            _ => Err(ExceptionSpec::Badarg),
        }
    }) {
        Ok(Ok(SelectedTimerDestination::Pid(pid))) if !process.is_local_pid(&pid) => {
            return selected_process_observation_raise(call, ExceptionSpec::Badarg);
        }
        Ok(Ok(destination)) => destination,
        Ok(Err(error)) => return selected_process_observation_raise(call, error),
        Err(error) => {
            return selected_process_observation_raise(
                call,
                crate::arith::selected_access_exception(error),
            );
        }
    };
    if matches!(&destination, SelectedTimerDestination::Pid(_)) {
        let wait = match process.select_recipient_timer(
            dreamvm_process::process_bif::SelectedStartTimerRequest {
                deadline,
                destination,
                message_argument: 2,
                kind,
            },
        ) {
            Ok(wait) => wait,
            Err(()) => return selected_process_observation_raise(call, ExceptionSpec::RustPanic),
        };
        return dreamvm_bif_traits::NativeOutcome::TrapFuture(Box::pin(async move {
            use dreamvm_resources::SelectedTimerArmResult;
            match wait.await {
                SelectedTimerArmResult::Armed(reference) => dreamvm_error::TrapCompletion::Resume(
                    dreamvm_error::resume::return_build(move |builder| {
                        let value = builder.reference(reference)?;
                        builder.select_result(value)
                    }),
                ),
                SelectedTimerArmResult::SystemLimit => dreamvm_error::TrapCompletion::Resume(
                    dreamvm_error::resume::raise_build(dreamvm_error::Class::Error, |builder| {
                        let value = builder.atom(Atom::known("system_limit"))?;
                        builder.select_result(value)
                    }),
                ),
            }
        }));
    }
    let outcome = match call.return_atom(args, Atom::known("ok")) {
        Ok(outcome) => outcome,
        Err(failure) => return selected_process_observation_install_failure(call, failure),
    };
    if matches!(&outcome, dreamvm_bif_traits::NativeOutcome::Return(_)) {
        process
            .select_start_timer(dreamvm_process::process_bif::SelectedStartTimerRequest {
                deadline,
                destination,
                message_argument: 2,
                kind,
            })
            .expect("one selected process BIF installs at most one effect");
    }
    outcome
}

/// Start a timer delivering `{timeout, Ref, Msg}` to a local PID or name.
///
/// `Time` is a nonnegative relative delay in milliseconds. The returned
/// reference identifies the timer for `read_timer` and `cancel_timer`.
/// `Msg` remains rooted until the scheduler gives its detached payload to
/// the timer wheel. Names are resolved when the timer fires.
/// Explicit suspension pauses timers addressed directly to the recipient.
/// Their old references then answer `false` to read or cancel; wrapped timeout
/// messages retain the original public reference after final resume.
#[bif(
    module = "erlang",
    name = "start_timer",
    arity = 3,
    cost = 0,
    wants_process = true
)]
fn bif_start_timer_3_selected<'call>(
    caller: &Pid,
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    process: &mut ProcessBifContext<'_>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_arm_timer(
        caller,
        call,
        args,
        process,
        false,
        dreamvm_timer::DeliveryKind::Wrapped,
    )
}

/// Start a wrapped timer with an optional absolute monotonic deadline.
///
/// `Options` is a proper list of `{abs, Bool}` pairs; the last pair wins.
/// With `abs=true`, `Time` is a signed millisecond deadline within the
/// `system_info(start_time/end_time)` interval. A valid past deadline fires
/// immediately. Otherwise `Time` is a nonnegative relative delay.
/// Invalid options and time raise `badarg` with `badopt` and `time` error-info
/// causes respectively. Options are validated before time and destination.
#[bif(
    module = "erlang",
    name = "start_timer",
    arity = 4,
    cost = 0,
    wants_process = true
)]
fn bif_start_timer_4_selected<'call>(
    caller: &Pid,
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    process: &mut ProcessBifContext<'_>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_arm_timer(
        caller,
        call,
        args,
        process,
        true,
        dreamvm_timer::DeliveryKind::Wrapped,
    )
}

/// Start a relative timer delivering `Msg` directly to a local PID or name.
///
/// The delay and destination have the same contracts as `start_timer/3`.
/// The returned reference supports `read_timer` and `cancel_timer`; the
/// delivered message contains no timer wrapper.
#[bif(
    module = "erlang",
    name = "send_after",
    arity = 3,
    cost = 0,
    wants_process = true
)]
fn bif_send_after_3_selected<'call>(
    caller: &Pid,
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    process: &mut ProcessBifContext<'_>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_arm_timer(
        caller,
        call,
        args,
        process,
        false,
        dreamvm_timer::DeliveryKind::Bare,
    )
}

/// Start a bare-message timer with `{abs, Bool}` options.
///
/// The last option wins. Signed absolute deadlines, relative delays,
/// validation order, and error-info causes follow `start_timer/4`.
#[bif(
    module = "erlang",
    name = "send_after",
    arity = 4,
    cost = 0,
    wants_process = true
)]
fn bif_send_after_4_selected<'call>(
    caller: &Pid,
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    process: &mut ProcessBifContext<'_>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_arm_timer(
        caller,
        call,
        args,
        process,
        true,
        dreamvm_timer::DeliveryKind::Bare,
    )
}

// ---------------------------------------------------------------------------
// erlang:register/2
// ---------------------------------------------------------------------------

/// Reduction cost for `erlang:register/2`.
pub const REGISTER_COST: u32 = 1;
/// Reduction cost for `erlang:unregister/1`.
pub const UNREGISTER_COST: u32 = 1;
/// Reduction cost for `erlang:whereis/1`.
pub const WHEREIS_COST: u32 = 1;
/// Reduction cost for `erlang:registered/0`.
pub const REGISTERED_COST: u32 = 2;

/// Register a local process or port through the canonical name transaction.
///
/// OTP `register.c::erts_register_name` owns the validation causes and emits
/// the process event on the process gaining its name.
#[bif(
    module = "erlang",
    name = "register",
    arity = 2,
    cost = 1,
    wants_process = true
)]
fn bif_register_selected<'call>(
    _caller: &Pid,
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    process: &mut ProcessBifContext<'_>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    use dreamvm_process::name_registry::SelectedNameRegistryOperation;
    let name = match selected_process_observation_atom(args, 0) {
        Ok(name) if name.as_str() != "undefined" => name,
        Ok(_) => return selected_process_observation_raise(call, ExceptionSpec::Badarg),
        Err(exception) => return selected_process_observation_raise(call, exception),
    };
    let target = args.with_term_ref(1, |value| {
        if let Some(pid) = value
            .with_pid(Clone::clone)
            .map_err(|_| ExceptionSpec::RustPanic)?
        {
            if pid.local_parts(process.identity_domain()).is_none() {
                return Err(ExceptionSpec::Badarg);
            }
            return Ok(RegName::Pid(pid));
        }
        let port = value
            .as_port()
            .map_err(|_| ExceptionSpec::RustPanic)?
            .ok_or(ExceptionSpec::Badarg)?;
        if port.local_parts(process.identity_domain()).is_none() {
            return Err(ExceptionSpec::Badarg);
        }
        Ok(RegName::Port(port))
    });
    let target = match target {
        Ok(Ok(target)) => target,
        Ok(Err(exception)) => return selected_process_observation_raise(call, exception),
        Err(_) => return selected_process_observation_raise(call, ExceptionSpec::RustPanic),
    };
    if process
        .select_name_registry(SelectedNameRegistryOperation::Register {
            name: AtomIndex::pack(name, 0, 0),
            target,
        })
        .is_err()
    {
        return selected_process_observation_raise(call, ExceptionSpec::RustPanic);
    }
    match call.return_atom(args, Atom::known("ok")) {
        Ok(outcome) => outcome,
        Err(failure) => selected_process_observation_install_failure(call, failure),
    }
}

/// Remove exactly the canonical owner observed by the name transaction.
///
/// OTP `register.c::erts_unregister_name` emits the process event on the
/// process losing its name. A missing registration raises `badarg`.
#[bif(
    module = "erlang",
    name = "unregister",
    arity = 1,
    cost = 1,
    wants_process = true
)]
fn bif_unregister_selected<'call>(
    _caller: &Pid,
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    process: &mut ProcessBifContext<'_>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    use dreamvm_process::name_registry::SelectedNameRegistryOperation;
    let name = match selected_process_observation_atom(args, 0) {
        Ok(name) => name,
        Err(exception) => return selected_process_observation_raise(call, exception),
    };
    if process
        .select_name_registry(SelectedNameRegistryOperation::Unregister {
            name: AtomIndex::pack(name, 0, 0),
        })
        .is_err()
    {
        return selected_process_observation_raise(call, ExceptionSpec::RustPanic);
    }
    match call.return_atom(args, Atom::known("ok")) {
        Ok(outcome) => outcome,
        Err(failure) => selected_process_observation_install_failure(call, failure),
    }
}

// ---------------------------------------------------------------------------
// erlang:whereis/1
// ---------------------------------------------------------------------------

/// `erlang:whereis/1` -- return the pid or port registered under `Name`.
///
/// Returns the `Pid` or `Port` if registered, or the atom `undefined` if not.
/// Does NOT raise `badarg` for an unregistered name; only for a non-atom arg.
///
/// OTP source: `erts/emulator/beam/bif.c::whereis_1` -- `is_not_atom` check
/// then `erts_whereis_name_to_id`, which returns either `rp->p->common.id`
/// (a pid) or `rp->pt->common.id` (a port), or `am_undefined` when not found
/// (`register.c::erts_whereis_name_to_id` initialises `res = am_undefined`).
/// The selected lexical row is the native provider for this MFA.
#[bif(
    module = "erlang",
    name = "whereis",
    arity = 1,
    cost = 1,
    wants_process = true
)]
fn bif_whereis_selected<'call>(
    _caller: &Pid,
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    process: &mut ProcessBifContext<'_>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let name = match selected_process_observation_atom(args, 0) {
        Ok(value) => value,
        Err(exception) => return selected_process_observation_raise(call, exception),
    };
    let outcome = match process.whereis_name(&name) {
        Some(RegName::Pid(pid)) => call.return_pid(args, pid),
        Some(RegName::Port(port)) => call.return_built(args, &[], move |builder| {
            let value = builder.port(port)?;
            builder.select(value)
        }),
        None => call.return_atom(args, Atom::known("undefined")),
    };
    match outcome {
        Ok(outcome) => outcome,
        Err(failure) => selected_process_observation_install_failure(call, failure),
    }
}

// ---------------------------------------------------------------------------
// erlang:registered/0
// ---------------------------------------------------------------------------

/// `erlang:registered/0` -- return a list of all registered names.
///
/// Returns a proper list of atoms; order is unspecified (matching OTP,
/// which iterates a hash table without ordering guarantees).
///
/// OTP source: `erts/emulator/beam/register.c::registered_0` -- walks
/// the `process_reg` hash table and collects all atom names.
/// Return the canonical registered names in the caller's destination heap.
#[bif(
    module = "erlang",
    name = "registered",
    arity = 0,
    cost = 2,
    wants_process = true
)]
fn bif_registered_selected<'call>(
    _caller: &Pid,
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    process: &mut ProcessBifContext<'_>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let names = match process.selected_registered_atoms() {
        Ok(names) => names,
        Err(_) => return selected_process_observation_raise(call, ExceptionSpec::SystemLimit),
    };
    match call.return_built(args, &[], move |builder| {
        let mut list = builder.nil()?;
        for name in names.into_iter().rev() {
            let name = builder.atom(name)?;
            list = builder.cons(name, list)?;
        }
        builder.select(list)
    }) {
        Ok(outcome) => outcome,
        Err(failure) => selected_process_observation_install_failure(call, failure),
    }
}

// ---------------------------------------------------------------------------
// erlang:processes/0
// ---------------------------------------------------------------------------

/// Return every live PID in the calling VM, including sibling-owned processes.
///
/// One fallible snapshot of the canonical VM live set supplies the destination
/// list. Ordering is unspecified; no scheduler-local list substitutes for it.
/// OTP source: `erts/emulator/beam/bif.c::processes_0` / `erts_ptab_list`.
#[bif(
    module = "erlang",
    name = "processes",
    arity = 0,
    cost = 4,
    wants_process = true
)]
fn bif_processes_selected<'call>(
    _caller: &Pid,
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    process: &mut ProcessBifContext<'_>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let pids = match process.try_vm_live_pids() {
        Ok(pids) => pids,
        Err(_) => return selected_process_observation_raise(call, ExceptionSpec::SystemLimit),
    };
    call.charge_extra_reductions(u32::try_from(pids.len()).unwrap_or(u32::MAX));
    match call.return_built(args, &[], move |builder| {
        let mut list = builder.nil()?;
        for pid in pids.into_iter().rev() {
            let pid = builder.pid(pid)?;
            list = builder.cons(pid, list)?;
        }
        builder.select(list)
    }) {
        Ok(outcome) => outcome,
        Err(failure) => selected_process_observation_install_failure(call, failure),
    }
}

// ---------------------------------------------------------------------------
// erts_internal:processes_next/1
// ---------------------------------------------------------------------------

/// Scan the calling VM's opaque integer process-table cursor.
/// The initial page includes every canonical live PID across all scheduler homes.
/// Page boundaries are emulator-dependent; the terminal cursor returns `none`.
/// OTP: `bif.c::erts_internal_processes_next_1`, `erl_ptab.c::erts_ptab_processes_next`.
#[bif(
    module = "erts_internal",
    name = "processes_next",
    arity = 1,
    cost = 1,
    wants_process = true
)]
pub fn bif_processes_next_1_selected<'call>(
    _caller: &Pid,
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    process: &mut ProcessBifContext<'_>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let limit = process.vm_process_iterator_limit();
    let cursor = match args.with_term_ref(0, |value| value.as_small()) {
        Ok(Some(value)) if value >= 0 && value <= i64::from(limit) => value as u32,
        Ok(_) => return selected_process_observation_raise(call, ExceptionSpec::Badarg),
        Err(_) => return selected_process_observation_raise(call, ExceptionSpec::RustPanic),
    };
    if cursor == limit {
        return match call.return_atom(args, Atom::known("none")) {
            Ok(outcome) => outcome,
            Err(rejection) => selected_process_observation_install_failure(call, rejection),
        };
    }
    let pids = match process.try_vm_process_iterator_pids(cursor) {
        Ok(pids) => pids,
        Err(_) => return selected_process_observation_raise(call, ExceptionSpec::SystemLimit),
    };
    call.charge_extra_reductions(u32::try_from(pids.len()).unwrap_or(u32::MAX).max(1));
    match call.return_built(args, &[], move |builder| {
        let index = builder.signed_integer(i64::from(limit))?;
        let mut list = builder.nil()?;
        for pid in pids.into_iter().rev() {
            let pid = builder.pid(pid)?;
            list = builder.cons(pid, list)?;
        }
        let result = builder.tuple(&[index, list])?;
        builder.select(result)
    }) {
        Ok(outcome) => outcome,
        Err(rejection) => selected_process_observation_install_failure(call, rejection),
    }
}

// ---------------------------------------------------------------------------
// erlang:processes_iterator/0 + erlang:processes_next/1 (OTP 28+)
// ---------------------------------------------------------------------------

/// Install the initial `{0, []}` process iterator in the caller's destination.
///
/// OTP source: `erts/preloaded/src/erlang.erl::processes_iterator/0`.
#[bif(module = "erlang", name = "processes_iterator", arity = 0, cost = 1)]
pub fn bif_processes_iterator_0_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    match call.return_built(args, &[], |builder| {
        let index = builder.signed_integer(0)?;
        let pids = builder.nil()?;
        let iterator = builder.tuple(&[index, pids])?;
        builder.select(iterator)
    }) {
        Ok(outcome) => outcome,
        Err(rejection) => call
            .raise(crate::arith::selected_install_exception(rejection))
            .expect("rejected iterator return leaves the exception terminal available"),
    }
}

// ---------------------------------------------------------------------------
// erlang:group_leader/0
// ---------------------------------------------------------------------------

/// Reduction cost for `erlang:group_leader/0`.
pub const GROUP_LEADER0_COST: u32 = 1;
/// Reduction cost for `erlang:group_leader/2`.
pub const GROUP_LEADER2_COST: u32 = 1;

/// Return the calling process's group leader PID for I/O routing.
///
/// For example, `group_leader()` identifies the process that receives ordinary
/// I/O requests. Children inherit their parent's group leader; a root process
/// without an explicit leader is its own group leader.
///
/// OTP source: `erts/emulator/beam/bif.c::group_leader_0`.
#[bif(
    module = "erlang",
    name = "group_leader",
    arity = 0,
    cost = 1,
    wants_process = true
)]
fn bif_group_leader_0_selected<'call>(
    caller: &Pid,
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    process: &mut ProcessBifContext<'_>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    if process.current_pid() != Some(caller) {
        return call
            .raise(ExceptionSpec::RustPanic)
            .expect("an invalid caller leaves the exception terminal available");
    }
    let Some(leader) = process.current_group_leader() else {
        return call
            .raise(ExceptionSpec::RustPanic)
            .expect("a missing caller leaves the exception terminal available");
    };
    match call.return_pid(args, leader) {
        Ok(outcome) => outcome,
        Err(_) => call
            .raise(ExceptionSpec::SystemLimit)
            .expect("a rejected PID build leaves the exception terminal available"),
    }
}

// ---------------------------------------------------------------------------
// erts_internal:garbage_collect/1
// ---------------------------------------------------------------------------

/// `erts_internal:garbage_collect(Mode) -> true`.
///
/// The pinned `erlang.erl:garbage_collect/0` body calls this with `major`;
/// `erlang.erl:garbage_collect/2` uses it for the synchronous self-GC path.
///
/// `Mode` must be the atom `major` or `minor`; other values raise `badarg`.
/// The scheduler honours `major` as a full sweep and `minor` as a young-
/// generation request (which may still escalate under the collector's normal
/// policy).
///
/// Returns `true` for either valid mode (per OTP spec).
///
/// OTP source: `erts/preloaded/src/erts_internal.erl:301`
///             (`-spec garbage_collect(Mode) -> 'true'`);
///             `erts/preloaded/src/erlang.erl:3047`
///             (`erlang:garbage_collect() -> erts_internal:garbage_collect(major)`).
/// The body selects only a rootless post-call effect. The scheduler first
/// commits the `true` terminal, then arms the requested collection and ends
/// the slot so GC runs before the caller executes its next instruction.
#[bif(
    module = "erts_internal",
    name = "garbage_collect",
    arity = 1,
    cost = 1,
    wants_process = true
)]
fn bif_erts_internal_garbage_collect_1_selected<'call>(
    _caller: &Pid,
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    process: &mut ProcessBifContext<'_>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let mode = match args.with_term_ref(0, |mode| mode.as_atom()) {
        Ok(Ok(Some(mode))) => match mode.as_str() {
            "major" => dreamvm_process::GcRequest::Major,
            "minor" => dreamvm_process::GcRequest::Minor,
            _ => {
                return call
                    .raise(ExceptionSpec::Badarg)
                    .expect("an invalid GC mode leaves the exception terminal available");
            }
        },
        Ok(Ok(None)) => {
            return call
                .raise(ExceptionSpec::Badarg)
                .expect("a non-atom GC mode leaves the exception terminal available");
        }
        Ok(Err(dreamvm_term::RegionSetTermProjectionRejection::Allocation))
        | Err(dreamvm_bif_traits::BifArgAccessRejection::Projection(
            dreamvm_term::RegionSetTermProjectionRejection::Allocation,
        )) => {
            return call
                .raise(ExceptionSpec::SystemLimit)
                .expect("a rejected GC-mode projection leaves the exception terminal available");
        }
        Ok(Err(_)) | Err(_) => {
            return call
                .raise(ExceptionSpec::RustPanic)
                .expect("an invalid GC-mode projection leaves the exception terminal available");
        }
    };
    let outcome = match call.return_atom(args, Atom::known("true")) {
        Ok(outcome) => outcome,
        Err(
            dreamvm_bif_traits::NativeCallInstallRejection::Allocation
            | dreamvm_bif_traits::NativeCallInstallRejection::Build(
                dreamvm_term::RegionSetTermBuildRejection::Allocation,
            ),
        ) => {
            return call
                .raise(ExceptionSpec::SystemLimit)
                .expect("a rejected true build leaves the exception terminal available");
        }
        Err(_) => {
            return call
                .raise(ExceptionSpec::RustPanic)
                .expect("an invalid true terminal leaves the exception terminal available");
        }
    };
    process
        .select_self_gc(mode)
        .expect("one selected process BIF installs at most one effect");
    outcome
}

/// Try changing a process's group leader without waiting for its owner.
/// A busy local owner returns `false`; the Erlang wrapper uses the reference
/// correlated signal form and waits for its exact completion in that case.
#[bif(
    module = "erts_internal",
    name = "group_leader",
    arity = 2,
    cost = 1,
    wants_process = true
)]
fn bif_internal_group_leader_selected<'call>(
    caller: &Pid,
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    process: &mut ProcessBifContext<'_>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_group_leader_request(caller, call, args, process, false)
}

/// Request a local group-leader change and receive `{Reference, Status}`.
/// The signal carries a prepared reply; successful acknowledgement follows
/// mutation by the target's resident owner.
#[bif(
    module = "erts_internal",
    name = "group_leader",
    arity = 3,
    cost = 1,
    wants_process = true
)]
fn bif_internal_group_leader_signal_selected<'call>(
    caller: &Pid,
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    process: &mut ProcessBifContext<'_>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_group_leader_request(caller, call, args, process, true)
}

fn selected_group_leader_request<'call>(
    caller: &Pid,
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    process: &mut ProcessBifContext<'_>,
    signal: bool,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    use dreamvm_process::process_bif::SelectedGroupLeaderOperation as Operation;
    if process.current_pid() != Some(caller) {
        return selected_process_observation_raise(call, ExceptionSpec::RustPanic);
    }
    let leader = args.with_term_ref(0, |value| value.with_pid(Clone::clone));
    let target = args.with_term_ref(1, |value| value.with_pid(Clone::clone));
    let (leader, target) = match (leader, target) {
        (Ok(Ok(Some(leader))), Ok(Ok(Some(target)))) => (leader, target),
        (Ok(Ok(_)), Ok(Ok(_))) if !signal => {
            return call
                .return_atom(args, Atom::known("badarg"))
                .unwrap_or_else(|error| selected_process_observation_install_failure(call, error));
        }
        (Ok(Ok(_)), Ok(Ok(_))) => {
            return selected_process_observation_raise(call, ExceptionSpec::Badarg);
        }
        _ => return selected_process_observation_raise(call, ExceptionSpec::RustPanic),
    };
    if !signal && !process.is_local_pid(&target) && process.is_local_node(&target.node_atom()) {
        // An external PID naming this VM is not an internal resident PID.
        return selected_process_observation_raise(call, ExceptionSpec::Badarg);
    }
    if signal {
        let reference = args.with_term_ref(2, |value| value.with_ordinary_ref(Clone::clone));
        if !process.is_local_pid(&target)
            || !matches!(reference, Ok(Ok(Some(ref reference))) if process.accepts_group_leader_reference(reference))
        {
            return selected_process_observation_raise(call, ExceptionSpec::Badarg);
        }
    }
    let operation = if signal {
        Operation::Request { leader, target }
    } else {
        Operation::Fast { leader, target }
    };
    match call.return_atom(args, Atom::known("ok")) {
        Ok(outcome) => {
            process
                .select_group_leader(operation)
                .expect("one terminal owns one group-leader effect");
            outcome
        }
        Err(error) => selected_process_observation_install_failure(call, error),
    }
}

// ---------------------------------------------------------------------------
// erts_internal:dist_spawn_request/4
// ---------------------------------------------------------------------------

/// `erts_internal:dist_spawn_request(Node, {M, F, A}, Opts, Tag) -> {Ref, MonOpt}
///  | badarg`.
///
/// The low-level dist-spawn entrypoint called by `erlang:spawn_opt/5` (and
/// transitively by `erlang:spawn/4`, `spawn_link/4`, `spawn_monitor/4`) when
/// the target `Node` is remote.
///
/// DREAM implementation:
/// - Validates `Node` is an atom, `{M, F, A}` is a 3-tuple of atom/atom/list.
/// - Generates a fresh correlation reference.
/// - Parses the `link` / `monitor` atoms out of `Opts` and carries them on the
///   queued `PendingDistSpawnRequest` so the daemon emits them in the
///   `DOP_SPAWN_REQUEST` option list. Without them the target node never
///   establishes the link/monitor and the reverse `DOP_EXIT` /
///   `DOP_MONITOR_P_EXIT` are never sent, so the initiator's `[link, monitor]`
///   `{'EXIT', ...}` / `{'DOWN', ...}` never arrive.
/// - Queues a `PendingDistSpawnRequest` in ProcessState's outbound distribution
///   authority for the daemon to drain and emit as
///   `DOP_SPAWN_REQUEST`.
/// - Returns the tag-dependent result that OTP's `erlang.erl` wrappers expect:
///   a **bare `Ref`** for `Tag == spawn_request` (the `spawn_request/4,5` body
///   guards on `is_reference(Ref)`), or `{Ref, MonOpt}` for `Tag ==
///   spawn_opt` (the `spawn_opt/5` body destructures `{Ref, MonOpt}`).
///   Returning the tuple unconditionally crashes the `spawn_request/5` caller
///   with `case_clause`, which silently kills the initiating process before any
///   reply can be matched.
///
/// The calling process then blocks in a `receive` matching `{spawn_reply, Ref,
/// ok, Pid}` or `{spawn_reply, Ref, error, Reason}` (per the OTP
/// `erlang:spawn_opt/5` / `spawn_request/5` bodies in preloaded `erlang.erl`).
///
/// OTP source: `erts/preloaded/src/erlang.erl` `spawn_opt/5` (line ~11052) and
/// `spawn_request/5` (line ~11443); `erts/emulator/beam/dist.c`
/// `erts_internal_dist_spawn_request_4` (line 5826) -- the `ok_result = ref`
/// (bare ref) vs `ok_result = TUPLE2(hp, ref, spawns_monitor)` branch on
/// `BIF_ARG_4 == am_spawn_request` (line 6070).
#[bif(
    module = "erts_internal",
    name = "dist_spawn_request",
    arity = 4,
    cost = 5,
    wants_process = true
)]
fn bif_erts_internal_dist_spawn_request_4_selected<'call>(
    _caller: &Pid,
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    process: &mut ProcessBifContext<'_>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let target_node = match args.with_term_ref(0, |node| node.as_atom()) {
        Ok(Ok(Some(node))) => match NodeName::parse(node.as_str()) {
            Ok(node) => node,
            Err(_) => {
                return call
                    .return_atom(args, Atom::known("badarg"))
                    .unwrap_or_else(|_| {
                        call.raise(ExceptionSpec::SystemLimit).expect(
                            "a rejected dist-spawn badarg return leaves the terminal available",
                        )
                    });
            }
        },
        Ok(Ok(None)) => {
            return call
                .return_atom(args, Atom::known("badarg"))
                .unwrap_or_else(|_| {
                    call.raise(ExceptionSpec::SystemLimit)
                        .expect("a rejected dist-spawn badarg return leaves the terminal available")
                });
        }
        Ok(Err(_)) | Err(_) => {
            return call
                .raise(ExceptionSpec::RustPanic)
                .expect("a rejected node projection leaves the exception terminal available");
        }
    };
    let mfa = args.with_term_ref(1, |mfa| {
        if mfa.tuple_arity().map_err(|_| ())? != Some(3) {
            return Ok(None);
        }
        let module = mfa
            .with_tuple_element(0, |module| module.as_atom())
            .map_err(|_| ())?
            .ok_or(())?
            .map_err(|_| ())?;
        let function = mfa
            .with_tuple_element(1, |function| function.as_atom())
            .map_err(|_| ())?
            .ok_or(())?
            .map_err(|_| ())?;
        Ok(match (module, function) {
            (Some(module), Some(function)) => Some((module, function)),
            _ => None,
        })
    });
    let (module, function) = match mfa {
        Ok(Ok(Some(mfa))) => mfa,
        Ok(Ok(None)) => {
            return call
                .raise(ExceptionSpec::Badarg)
                .expect("a malformed dist-spawn MFA leaves the exception terminal available");
        }
        Ok(Err(())) | Err(_) => {
            return call
                .raise(ExceptionSpec::RustPanic)
                .expect("a rejected MFA projection leaves the exception terminal available");
        }
    };
    let spawn_request_tag = match args.with_term_ref(3, |tag| tag.as_atom()) {
        Ok(Ok(tag)) => tag.is_some_and(|tag| tag.as_str() == "spawn_request"),
        Ok(Err(_)) | Err(_) => {
            return call
                .raise(ExceptionSpec::RustPanic)
                .expect("a rejected spawn tag projection leaves the exception terminal available");
        }
    };
    let admission =
        match process.select_dist_spawn_request(target_node, module, function, spawn_request_tag) {
            Ok(admission) => admission,
            Err(()) => {
                return call.raise(ExceptionSpec::RustPanic).expect(
                    "a rejected dist-spawn effect leaves the exception terminal available",
                );
            }
        };
    dreamvm_bif_traits::NativeOutcome::YieldingBifStart(SelectedDistSpawnSeed::start(
        admission.producer,
        admission.request_ref,
        spawn_request_tag,
    ))
}

const DIST_SPAWN_CELLS_PER_SLICE: usize = 1_024;

struct SelectedDistSpawnSeed {
    producer: SelectedDistSpawnTicketProducer,
    request_ref: Ref,
    spawn_request_tag: bool,
}

impl SelectedDistSpawnSeed {
    fn start(
        producer: SelectedDistSpawnTicketProducer,
        request_ref: Ref,
        spawn_request_tag: bool,
    ) -> YieldingBifStart {
        YieldingBifStart::new(Self {
            producer,
            request_ref,
            spawn_request_tag,
        })
    }
}

impl YieldingBifSeed for SelectedDistSpawnSeed {
    fn root_seed_count(&self) -> usize {
        5
    }

    fn root_seed(&self, index: usize) -> Option<YieldingRootSeed> {
        [
            YieldingRootSeed::Argument(1),
            YieldingRootSeed::Argument(2),
            YieldingRootSeed::Nil,
            YieldingRootSeed::Nil,
            YieldingRootSeed::Nil,
        ]
        .get(index)
        .copied()
    }

    fn bind(
        self: Box<Self>,
        roots: &[YieldingRootId],
        map_snapshots: &[dreamvm_error::YieldingMapSnapshotId],
    ) -> Result<Box<dyn YieldingBifContinuation>, YieldingResumeFailure> {
        let [mfa, options, reversed_options, wire_options, reply_tag] = roots else {
            return Err(YieldingResumeFailure::InvalidRoot);
        };
        if !map_snapshots.is_empty() {
            return Err(YieldingResumeFailure::InvalidRoot);
        }
        Ok(Box::new(SelectedDistSpawnContinuation {
            producer: self.producer,
            request_ref: self.request_ref,
            spawn_request_tag: self.spawn_request_tag,
            phase: SelectedDistSpawnPhase::Mfa,
            mfa: *mfa,
            args: None,
            args_cursor: None,
            options: *options,
            reversed_options: *reversed_options,
            wire_options: *wire_options,
            reply_tag: *reply_tag,
            monitor_tag: None,
            arity: 0,
            has_link: false,
            has_monitor: false,
            add_link: false,
            add_monitor: false,
            no_smsg: false,
            no_emsg: false,
            local_error: None,
        }))
    }
}

enum SelectedDistSpawnNestedOption {
    Link { cursor: YieldingRootId },
    Monitor { cursor: YieldingRootId },
}

enum SelectedDistSpawnPhase {
    Mfa,
    Args,
    Options,
    Nested(SelectedDistSpawnNestedOption),
    Reverse,
    Finish,
}

struct SelectedDistSpawnContinuation {
    producer: SelectedDistSpawnTicketProducer,
    request_ref: Ref,
    spawn_request_tag: bool,
    phase: SelectedDistSpawnPhase,
    mfa: YieldingRootId,
    args: Option<YieldingRootId>,
    args_cursor: Option<YieldingRootId>,
    options: YieldingRootId,
    reversed_options: YieldingRootId,
    wire_options: YieldingRootId,
    reply_tag: YieldingRootId,
    monitor_tag: Option<YieldingRootId>,
    arity: u32,
    has_link: bool,
    has_monitor: bool,
    add_link: bool,
    add_monitor: bool,
    no_smsg: bool,
    no_emsg: bool,
    local_error: Option<Atom>,
}

impl SelectedDistSpawnContinuation {
    fn prepend_root(
        context: &mut YieldingResumeContext<'_>,
        accumulator: YieldingRootId,
        value: YieldingRootId,
    ) -> Result<(), YieldingResumeFailure> {
        context.replace_root(accumulator, &[value, accumulator], |builder, roots| {
            let value = builder.existing(
                roots
                    .get(0)
                    .ok_or(dreamvm_term::RegionSetTermBuildRejection::InvalidBuiltTerm)?,
            )?;
            let tail = builder.existing(
                roots
                    .get(1)
                    .ok_or(dreamvm_term::RegionSetTermBuildRejection::InvalidBuiltTerm)?,
            )?;
            let list = builder.cons(value, tail)?;
            builder.select_result(list)
        })
    }

    fn prepend_atom(
        context: &mut YieldingResumeContext<'_>,
        accumulator: YieldingRootId,
        atom: &'static str,
    ) -> Result<(), YieldingResumeFailure> {
        context.replace_root(accumulator, &[accumulator], move |builder, roots| {
            let tail = builder.existing(
                roots
                    .get(0)
                    .ok_or(dreamvm_term::RegionSetTermBuildRejection::InvalidBuiltTerm)?,
            )?;
            let atom = builder.atom(Atom::known(atom))?;
            let list = builder.cons(atom, tail)?;
            builder.select_result(list)
        })
    }

    fn replace_with_root(
        context: &mut YieldingResumeContext<'_>,
        target: YieldingRootId,
        value: YieldingRootId,
    ) -> Result<(), YieldingResumeFailure> {
        context.replace_root(target, &[value], |builder, roots| {
            let value = builder.existing(
                roots
                    .get(0)
                    .ok_or(dreamvm_term::RegionSetTermBuildRejection::InvalidBuiltTerm)?,
            )?;
            builder.select_result(value)
        })
    }

    fn atom_is(
        context: &mut YieldingResumeContext<'_>,
        root: YieldingRootId,
        expected: &str,
    ) -> Result<bool, YieldingResumeFailure> {
        Ok(context
            .atom_identity(root)?
            .is_some_and(|atom| atom.as_str() == expected))
    }

    fn semantic_badarg(
        &self,
        context: &mut YieldingResumeContext<'_>,
        reductions: u32,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        if !self.producer.cancel() {
            return Err(YieldingResumeFailure::BackendInvariant);
        }
        context.return_term(&[], |builder, roots| {
            debug_assert!(roots.is_empty());
            let badarg = builder.atom(Atom::known("badarg"))?;
            builder.select_result(badarg)
        })?;
        Ok(YieldingBifStep::Complete { reductions })
    }

    fn mfa_badarg(
        &self,
        context: &mut YieldingResumeContext<'_>,
        reductions: u32,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        if !self.producer.cancel() {
            return Err(YieldingResumeFailure::BackendInvariant);
        }
        context.raise_badarg()?;
        Ok(YieldingBifStep::Complete { reductions })
    }

    fn option_badopt(&mut self) {
        self.local_error = Some(Atom::known("badopt"));
        self.phase = SelectedDistSpawnPhase::Finish;
    }

    fn set_reply_tag(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
        value: YieldingRootId,
    ) -> Result<(), YieldingResumeFailure> {
        Self::replace_with_root(context, self.reply_tag, value)
    }

    fn set_monitor_tag(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
        value: YieldingRootId,
    ) -> Result<(), YieldingResumeFailure> {
        if let Some(prior) = self.monitor_tag.replace(value) {
            context.release_root(prior)?;
        }
        Ok(())
    }

    fn finish(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
        reductions: u32,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        if self.local_error.is_some() && !self.spawn_request_tag {
            return self.semantic_badarg(context, reductions);
        }
        if self.local_error.is_none() {
            if self.add_monitor {
                Self::prepend_atom(context, self.wire_options, "monitor")?;
            }
            if self.add_link {
                Self::prepend_atom(context, self.wire_options, "link")?;
            }
        }
        let args = self.args.ok_or(YieldingResumeFailure::BackendInvariant)?;
        let mut root_ids = [args, self.wire_options, self.reply_tag, args];
        let count = if let Some(monitor_tag) = self.monitor_tag {
            root_ids[3] = monitor_tag;
            4
        } else {
            3
        };
        let mut owned = context.take_owned_roots(&root_ids[..count])?.into_iter();
        let args = owned
            .next()
            .ok_or(YieldingResumeFailure::BackendInvariant)?;
        let wire_options = owned
            .next()
            .ok_or(YieldingResumeFailure::BackendInvariant)?;
        let reply_tag = owned
            .next()
            .ok_or(YieldingResumeFailure::BackendInvariant)?;
        let monitor_tag = if self.monitor_tag.is_some() {
            Some(
                owned
                    .next()
                    .ok_or(YieldingResumeFailure::BackendInvariant)?,
            )
        } else {
            None
        };
        if owned.next().is_some() {
            return Err(YieldingResumeFailure::BackendInvariant);
        }
        self.producer
            .finish(
                self.arity,
                self.no_smsg,
                self.no_emsg,
                self.has_link,
                self.has_monitor,
                self.local_error.clone(),
                args,
                wire_options,
                reply_tag,
                monitor_tag,
            )
            .map_err(|_| YieldingResumeFailure::BackendInvariant)?;
        let request_ref = self.request_ref.clone();
        let return_tuple = !self.spawn_request_tag;
        let has_monitor = self.has_monitor;
        context.return_term(&[], move |builder, roots| {
            debug_assert!(roots.is_empty());
            let reference = builder.reference(request_ref)?;
            if return_tuple {
                let monitor =
                    builder.atom(Atom::known(if has_monitor { "true" } else { "false" }))?;
                let result = builder.tuple(&[reference, monitor])?;
                builder.select_result(result)
            } else {
                builder.select_result(reference)
            }
        })?;
        Ok(YieldingBifStep::Complete { reductions })
    }
}

impl YieldingBifContinuation for SelectedDistSpawnContinuation {
    fn resume(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        let mut work = 0usize;
        while work < DIST_SPAWN_CELLS_PER_SLICE {
            match &mut self.phase {
                SelectedDistSpawnPhase::Mfa => {
                    let args = context.retain_tuple_element(self.mfa, 2)?;
                    let cursor = context.retain_root(args)?;
                    context.release_root(self.mfa)?;
                    context.replace_root(self.reply_tag, &[], |builder, roots| {
                        debug_assert!(roots.is_empty());
                        let tag = builder.atom(Atom::known("spawn_reply"))?;
                        builder.select_result(tag)
                    })?;
                    self.args = Some(args);
                    self.args_cursor = Some(cursor);
                    self.phase = SelectedDistSpawnPhase::Args;
                }
                SelectedDistSpawnPhase::Args => {
                    let cursor = self
                        .args_cursor
                        .ok_or(YieldingResumeFailure::BackendInvariant)?;
                    match context.pop_list_root(cursor)? {
                        YieldingListCell::Cons { head } => {
                            context.release_root(head)?;
                            self.arity = self
                                .arity
                                .checked_add(1)
                                .ok_or(YieldingResumeFailure::Build)?;
                            work += 1;
                        }
                        YieldingListCell::Nil => {
                            context.release_root(cursor)?;
                            self.args_cursor = None;
                            self.phase = SelectedDistSpawnPhase::Options;
                        }
                        YieldingListCell::Improper => {
                            return self.mfa_badarg(context, (work as u32).div_ceil(16));
                        }
                    }
                }
                SelectedDistSpawnPhase::Options => {
                    let cell = context.pop_list_root(self.options)?;
                    let YieldingListCell::Cons { head } = cell else {
                        match cell {
                            YieldingListCell::Nil => {
                                let cursor = context.retain_root(self.reversed_options)?;
                                self.phase = SelectedDistSpawnPhase::Reverse;
                                context.release_root(self.options)?;
                                self.options = cursor;
                                continue;
                            }
                            YieldingListCell::Improper => {
                                return self.semantic_badarg(context, (work as u32).div_ceil(16));
                            }
                            YieldingListCell::Cons { .. } => unreachable!(),
                        }
                    };
                    work += 1;
                    if let Some(atom) = context.atom_identity(head)? {
                        match atom.as_str() {
                            "link" => self.has_link = true,
                            "monitor" => self.has_monitor = true,
                            _ => {}
                        }
                        Self::prepend_root(context, self.reversed_options, head)?;
                        context.release_root(head)?;
                        continue;
                    }
                    if context.tuple_arity(head)? != Some(2) {
                        Self::prepend_root(context, self.reversed_options, head)?;
                        context.release_root(head)?;
                        continue;
                    }
                    let key = context.retain_tuple_element(head, 0)?;
                    let key_atom = context.atom_identity(key)?;
                    let Some(key_atom) = key_atom else {
                        context.release_root(key)?;
                        Self::prepend_root(context, self.reversed_options, head)?;
                        context.release_root(head)?;
                        continue;
                    };
                    match key_atom.as_str() {
                        "reply_tag" => {
                            let value = context.retain_tuple_element(head, 1)?;
                            self.set_reply_tag(context, value)?;
                            context.release_root(value)?;
                            context.release_root(key)?;
                            context.release_root(head)?;
                        }
                        "reply" => {
                            let value = context.retain_tuple_element(head, 1)?;
                            match context.atom_identity(value)?.as_ref().map(Atom::as_str) {
                                Some("error_only") => {
                                    self.no_smsg = true;
                                    self.no_emsg = false;
                                }
                                Some("success_only") => {
                                    self.no_smsg = false;
                                    self.no_emsg = true;
                                }
                                Some("no") => {
                                    self.no_smsg = true;
                                    self.no_emsg = true;
                                }
                                Some("yes") => {
                                    self.no_smsg = false;
                                    self.no_emsg = false;
                                }
                                _ => self.option_badopt(),
                            }
                            context.release_root(value)?;
                            context.release_root(key)?;
                            context.release_root(head)?;
                        }
                        "link" | "monitor" => {
                            let cursor = context.retain_tuple_element(head, 1)?;
                            let nested = if key_atom.as_str() == "link" {
                                SelectedDistSpawnNestedOption::Link { cursor }
                            } else {
                                SelectedDistSpawnNestedOption::Monitor { cursor }
                            };
                            context.release_root(key)?;
                            context.release_root(head)?;
                            self.phase = SelectedDistSpawnPhase::Nested(nested);
                        }
                        _ => {
                            context.release_root(key)?;
                            Self::prepend_root(context, self.reversed_options, head)?;
                            context.release_root(head)?;
                        }
                    }
                }
                SelectedDistSpawnPhase::Nested(nested) => {
                    let cursor = match nested {
                        SelectedDistSpawnNestedOption::Link { cursor }
                        | SelectedDistSpawnNestedOption::Monitor { cursor } => *cursor,
                    };
                    match context.pop_list_root(cursor)? {
                        YieldingListCell::Nil => {
                            context.release_root(cursor)?;
                            match nested {
                                SelectedDistSpawnNestedOption::Link { .. } => {
                                    self.has_link = true;
                                    self.add_link = true;
                                }
                                SelectedDistSpawnNestedOption::Monitor { .. } => {
                                    self.has_monitor = true;
                                    self.add_monitor = true;
                                }
                            }
                            self.phase = SelectedDistSpawnPhase::Options;
                        }
                        YieldingListCell::Improper => {
                            self.option_badopt();
                        }
                        YieldingListCell::Cons { head } => {
                            work += 1;
                            match nested {
                                SelectedDistSpawnNestedOption::Link { .. } => {
                                    if !Self::atom_is(context, head, "priority")? {
                                        self.option_badopt();
                                    }
                                    context.release_root(head)?;
                                }
                                SelectedDistSpawnNestedOption::Monitor { .. } => {
                                    if Self::atom_is(context, head, "priority")? {
                                        context.release_root(head)?;
                                        continue;
                                    }
                                    if context.tuple_arity(head)? != Some(2) {
                                        context.release_root(head)?;
                                        self.option_badopt();
                                        continue;
                                    }
                                    let key = context.retain_tuple_element(head, 0)?;
                                    let value = context.retain_tuple_element(head, 1)?;
                                    if Self::atom_is(context, key, "tag")? {
                                        self.set_monitor_tag(context, value)?;
                                    } else if Self::atom_is(context, key, "alias")?
                                        && (Self::atom_is(context, value, "demonitor")?
                                            || Self::atom_is(context, value, "reply_demonitor")?
                                            || Self::atom_is(context, value, "explicit_unalias")?)
                                    {
                                        context.release_root(value)?;
                                    } else {
                                        context.release_root(value)?;
                                        self.option_badopt();
                                    }
                                    context.release_root(key)?;
                                    context.release_root(head)?;
                                }
                            }
                        }
                    }
                }
                SelectedDistSpawnPhase::Reverse => match context.pop_list_root(self.options)? {
                    YieldingListCell::Cons { head } => {
                        Self::prepend_root(context, self.wire_options, head)?;
                        context.release_root(head)?;
                        work += 1;
                    }
                    YieldingListCell::Nil => {
                        context.release_root(self.options)?;
                        context.release_root(self.reversed_options)?;
                        self.phase = SelectedDistSpawnPhase::Finish;
                    }
                    YieldingListCell::Improper => {
                        return Err(YieldingResumeFailure::BackendInvariant);
                    }
                },
                SelectedDistSpawnPhase::Finish => {
                    return self.finish(context, (work as u32).div_ceil(16));
                }
            }
        }
        Ok(YieldingBifStep::Yielded {
            reductions: (work as u32).div_ceil(16),
        })
    }
}

/// `erlang:spawn_request_abandon(ReqId) -> boolean()`.
///
/// Abandon a previously issued `spawn_request`. `ReqId` is the reference a prior
/// `spawn_request/2,3,4,5` returned in a call from THIS process. After a
/// successful abandon the caller is unaffected by the request's future direct
/// effects: no `spawn_reply` message is delivered and no origin monitor / custom
/// DOWN tag is installed when the (now-irrelevant) `DOP_SPAWN_REPLY` lands. The
/// request is not withdrawn -- the remote node may still create the child -- but
/// the spawn's direct effects on the caller are cancelled.
///
/// Returns:
/// - `true` -- the request was outstanding (no reply seen yet) and is now
///   abandoned.
/// - `false` -- `ReqId` does not correspond to an outstanding request from this
///   process (already replied, or never issued here).
/// - raises `error:badarg` if `ReqId` is not a reference.
///
/// This is the linchpin of the `rpc`/`erpc` timeout paths: `erpc:call/5` (and
/// `rpc:call/5`, which routes through `erpc` from OTP 27+) issues the remote
/// call as `spawn_request(N, erpc, execute_call, [...], [{reply, error_only},
/// monitor])` and, on its receive timeout, calls `spawn_request_abandon(ReqId)`
/// inside `erpc:result(timeout, ...)` -> `call_abandon/1` so the late reply
/// cannot reach the caller. The preloaded `erlang.erl` body is a
/// `nif_error(undefined)` stub (`erts/preloaded/src/erlang.erl:11497`), so
/// without this BIF every `rpc`/`erpc` timeout raised `error:undefined` instead
/// of `{badrpc, timeout}` / `error:{erpc, timeout}`.
///
/// DREAM tracks the initiator's outstanding reply state and any queued request.
/// Abandoning removes both. For a sent linked or monitored request, late reply
/// cleanup retains the peer and connection epoch in the VM-shared registry so
/// it can still settle after the requester exits.
///
/// OTP source: `erts/preloaded/src/erlang.erl` `spawn_request_abandon/1`
/// (~11451 doc, 11497 stub); `erts/emulator/beam/dist.c`
/// `spawn_request_abandon_1` removing the pending `ERTS_MON_TYPE_DIST_PROC`
/// monitor.
#[bif(
    module = "erlang",
    name = "spawn_request_abandon",
    arity = 1,
    cost = 2,
    wants_process = true
)]
fn bif_spawn_request_abandon_1_selected<'call>(
    caller: &Pid,
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    process: &mut ProcessBifContext<'_>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let reference = match args.with_term_ref(0, |value| value.with_ordinary_ref(Clone::clone)) {
        Ok(Ok(Some(reference))) => reference,
        Ok(Ok(None)) => {
            return call
                .raise(ExceptionSpec::Badarg)
                .expect("a non-reference leaves the exception terminal available");
        }
        Ok(Err(rejection)) => {
            return call
                .raise(crate::arith::selected_projection_exception(rejection))
                .expect("a rejected reference leaves the exception terminal available");
        }
        Err(rejection) => {
            return call
                .raise(crate::arith::selected_access_exception(rejection))
                .expect("a rejected argument leaves the exception terminal available");
        }
    };
    if process.current_pid() != Some(caller) {
        return call
            .raise(ExceptionSpec::RustPanic)
            .expect("one process BIF call has one current resident");
    }
    if process.select_dist_spawn_abandon(reference).is_err() {
        return call
            .raise(ExceptionSpec::SystemLimit)
            .expect("a refused selected effect leaves the exception terminal available");
    }
    call.return_bool(args, true).unwrap_or_else(|_| {
        call.raise(ExceptionSpec::SystemLimit)
            .expect("a rejected boolean leaves the exception terminal available")
    })
}

// ---------------------------------------------------------------------------
// erts_internal:spawn_request/4 -- LOCAL (same-node) async spawn
// ---------------------------------------------------------------------------

#[derive(Default)]
struct SelectedSuspendOptions {
    unless_suspending: bool,
    asynchronous: bool,
    tag_option_index: Option<usize>,
}

fn selected_suspend_options(options: TermRef<'_>) -> Result<SelectedSuspendOptions, ExceptionSpec> {
    let mut parsed = SelectedSuspendOptions::default();
    let mut index = 0usize;
    let mut failure = None;
    let visit = options
        .visit_list(usize::MAX, |item| {
            let parsed_option = (|| {
                let TermRefListItem::Element(option) = item else {
                    return Err(ExceptionSpec::Badarg);
                };
                if let Some(atom) = option
                    .as_atom()
                    .map_err(crate::arith::selected_projection_exception)?
                {
                    match atom.as_str() {
                        "unless_suspending" => parsed.unless_suspending = true,
                        "asynchronous" => parsed.asynchronous = true,
                        _ => return Err(ExceptionSpec::Badarg),
                    }
                } else if option
                    .tuple_arity()
                    .map_err(crate::arith::selected_projection_exception)?
                    == Some(2)
                {
                    let asynchronous = option
                        .with_tuple_element(0, |tag| tag.as_atom())
                        .map_err(crate::arith::selected_projection_exception)?
                        .ok_or(ExceptionSpec::Badarg)?
                        .map_err(crate::arith::selected_projection_exception)?
                        .is_some_and(|tag| tag.as_str() == "asynchronous");
                    if !asynchronous {
                        return Err(ExceptionSpec::Badarg);
                    }
                    parsed.asynchronous = true;
                    parsed.tag_option_index = Some(index);
                } else {
                    return Err(ExceptionSpec::Badarg);
                }
                index = index.checked_add(1).ok_or(ExceptionSpec::SystemLimit)?;
                Ok(())
            })();
            if let Err(error) = parsed_option {
                failure = Some(error);
                false
            } else {
                true
            }
        })
        .map_err(crate::arith::selected_projection_exception)?;
    if let Some(error) = failure {
        return Err(error);
    }
    if !matches!(visit, RegionSetListVisit::Proper { .. }) {
        return Err(ExceptionSpec::Badarg);
    }
    Ok(parsed)
}

fn selected_suspension_return_atom<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    atom: &'static str,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    call.return_built(args, &[], move |builder| {
        let value = builder.atom(Atom::known(atom))?;
        builder.select(value)
    })
    .unwrap_or_else(|_| selected_process_observation_raise(call, ExceptionSpec::SystemLimit))
}

fn selected_suspension_trap<'call>(
    wait: dreamvm_resources::ProcessSuspensionWait,
    internal: bool,
    asynchronous: bool,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    dreamvm_bif_traits::NativeOutcome::TrapFuture(Box::pin(async move {
        use dreamvm_resources::ProcessSuspensionResult as Result;
        let (atom, raises) = match wait.await {
            Result::True => ("true", false),
            Result::False | Result::DeadUnlessSuspending => ("false", false),
            Result::Badarg if asynchronous => ("true", false),
            Result::Badarg => ("badarg", !internal),
            Result::SystemLimit => ("system_limit", !internal),
            Result::Cancelled => panic!("a selected suspension request retired before settlement"),
        };
        let build = move |builder: &mut dreamvm_term::TermBuilder<'_>| {
            let value = builder.atom(Atom::known(atom))?;
            builder.select_result(value)
        };
        dreamvm_error::TrapCompletion::Resume(if raises {
            dreamvm_error::resume::raise_build(dreamvm_error::Class::Error, build)
        } else {
            dreamvm_error::resume::return_build(build)
        })
    }))
}

fn selected_suspension<'call>(
    caller: &Pid,
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    process: &mut ProcessBifContext<'_>,
    internal: bool,
    resume: bool,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    if process.current_pid() != Some(caller) {
        return selected_process_observation_raise(call, ExceptionSpec::RustPanic);
    }
    let target = match args.with_term_ref(0, |term| term.with_pid(Clone::clone)) {
        Ok(Ok(Some(target))) if target != *caller && process.is_local_pid(&target) => target,
        Ok(Ok(_)) => {
            return if internal {
                selected_suspension_return_atom(call, args, "badarg")
            } else {
                selected_process_observation_raise(call, ExceptionSpec::Badarg)
            };
        }
        _ => return selected_process_observation_raise(call, ExceptionSpec::RustPanic),
    };
    if resume {
        match process.current_suspend_origin_count(&target) {
            Some(0) => return selected_process_observation_raise(call, ExceptionSpec::Badarg),
            Some(_) => {}
            None => return selected_process_observation_raise(call, ExceptionSpec::RustPanic),
        }
    }
    let options = if internal {
        match args.with_term_ref(1, selected_suspend_options) {
            Ok(Ok(options)) => options,
            Ok(Err(ExceptionSpec::Badarg)) => {
                return selected_suspension_return_atom(call, args, "badopt");
            }
            Ok(Err(error)) => return selected_process_observation_raise(call, error),
            Err(_) => return selected_process_observation_raise(call, ExceptionSpec::RustPanic),
        }
    } else {
        SelectedSuspendOptions::default()
    };
    let operation = if resume {
        dreamvm_process::SelectedProcessSuspensionOperation::Resume
    } else {
        dreamvm_process::SelectedProcessSuspensionOperation::Suspend {
            unless_suspending: options.unless_suspending,
            asynchronous: options.asynchronous,
        }
    };
    match process.select_process_suspension(target, operation, options.tag_option_index) {
        Ok(wait) => selected_suspension_trap(wait, internal, options.asynchronous),
        Err(()) => selected_process_observation_raise(call, ExceptionSpec::RustPanic),
    }
}

/// Suspend a local peer and return `true` after its owner applies the hold.
///
/// Holds nest per caller. The target resumes after the same caller releases
/// its final hold, or when that caller exits. Self, foreign, and dead targets
/// raise `badarg`; exhausted admission or count capacity raises `system_limit`.
/// Mailbox delivery continues while ordinary receive execution is held.
/// Receive timer deadlines currently continue while the process is held.
#[bif(
    module = "erlang",
    name = "suspend_process",
    arity = 1,
    cost = 2,
    wants_process = true
)]
fn bif_suspend_process_1_selected<'call>(
    caller: &Pid,
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    process: &mut ProcessBifContext<'_>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_suspension(caller, call, args, process, false, false)
}

/// Release one matching caller-owned hold, rejecting a missing hold with badarg.
/// The caller validates its admitted count before selecting a target request,
/// retaining the original BIF frame on rejection.
#[bif(
    module = "erlang",
    name = "resume_process",
    arity = 1,
    cost = 2,
    wants_process = true
)]
fn bif_resume_process_1_selected<'call>(
    caller: &Pid,
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    process: &mut ProcessBifContext<'_>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_suspension(caller, call, args, process, false, true)
}

/// Back the Erlang wrappers with suspension options and asynchronous tags.
///
/// Accept a proper list of `unless_suspending`, `asynchronous`, and
/// `{asynchronous, Tag}`. The final tagged tuple supplies the message tag,
/// whose value may be any Erlang term. Synchronous calls wait for owner
/// completion; asynchronous calls return after admitting the ordered request.
#[bif(
    module = "erts_internal",
    name = "suspend_process",
    arity = 2,
    cost = 2,
    wants_process = true
)]
fn bif_erts_internal_suspend_process_2_selected<'call>(
    caller: &Pid,
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    process: &mut ProcessBifContext<'_>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_suspension(caller, call, args, process, true, false)
}

// ---------------------------------------------------------------------------
// Atom comparison helpers
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// erts_internal:request_system_task/3,4
// ---------------------------------------------------------------------------
//
// `erts_internal:request_system_task(Pid, Prio, Request)` -> `ok`
// `erts_internal:request_system_task(RequesterPid, Pid, Prio, Request)` -> `ok`
//
// The target executes a validated request against its own state. A reply is
// emitted only after the work completes.
//
// OTP source:
//   `erts/preloaded/src/erts_internal.erl` `request_system_task/{3,4}`;
//   `erts/emulator/beam/erl_process.c::erts_proc_sig_send_rpc_request`.
//
// BEAM semantics:
//   - If the target pid is alive, enqueue the signal and return `ok`.
//   - A dead target produces `{Tag, RequestId, false}` and the BIF returns `ok`.
//   - Priority is validated. DREAM's process-signal queue currently preserves
//     arrival order rather than maintaining OTP's separate system-task queues.
//   - Unknown request tags and malformed payloads raise `badarg`.

/// Reduction cost for `erts_internal:request_system_task/3,4`.
pub const REQUEST_SYSTEM_TASK_COST: u32 = 2;

fn selected_system_task_kind(
    args: BifArgs<'_>,
    request_argument: usize,
) -> Result<dreamvm_process::SystemTaskKind, ()> {
    args.with_term_ref(request_argument, |request| {
        if request.tuple_arity().map_err(|_| ())? != Some(3) {
            return Err(());
        }
        let tag = request
            .with_tuple_element(0, |tag| tag.as_atom())
            .map_err(|_| ())?
            .ok_or(())?
            .map_err(|_| ())?
            .ok_or(())?;
        match tag.as_str() {
            "garbage_collect" => {
                let mode = request
                    .with_tuple_element(2, |mode| mode.as_atom())
                    .map_err(|_| ())?
                    .ok_or(())?
                    .map_err(|_| ())?
                    .ok_or(())?;
                let mode = match mode.as_str() {
                    "minor" => dreamvm_process::GcRequest::Minor,
                    "major" => dreamvm_process::GcRequest::Major,
                    _ => return Err(()),
                };
                Ok(dreamvm_process::SystemTaskKind::GarbageCollect { mode })
            }
            "check_process_code" => {
                let module = request
                    .with_tuple_element(2, |module| module.as_atom())
                    .map_err(|_| ())?
                    .ok_or(())?
                    .map_err(|_| ())?
                    .ok_or(())?;
                Ok(dreamvm_process::SystemTaskKind::CheckProcessCode {
                    module: AtomIndex::pack(module, 0, 0),
                })
            }
            _ => Err(()),
        }
    })
    .map_err(|_| ())?
}

fn selected_system_task_priority(args: BifArgs<'_>, index: usize) -> Result<(), ()> {
    let priority = args
        .with_term_ref(index, |priority| priority.as_atom())
        .map_err(|_| ())?
        .map_err(|_| ())?
        .ok_or(())?;
    if matches!(
        priority.as_str(),
        "max" | "high" | "normal" | "low" | "inherit"
    ) {
        Ok(())
    } else {
        Err(())
    }
}

fn selected_system_task_pid(args: BifArgs<'_>, index: usize) -> Result<Pid, ()> {
    args.with_term_ref(index, |pid| pid.with_pid(Clone::clone))
        .map_err(|_| ())?
        .map_err(|_| ())?
        .ok_or(())
}

/// Selected lexical `erts_internal:request_system_task/3` implementation.
#[bif(
    module = "erts_internal",
    name = "request_system_task",
    arity = 3,
    cost = REQUEST_SYSTEM_TASK_COST,
    wants_process = true
)]
fn bif_erts_internal_request_system_task_3_selected<'call>(
    caller: &Pid,
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    process: &mut ProcessBifContext<'_>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let target = match selected_system_task_pid(args, 0) {
        Ok(target) => target,
        Err(()) => {
            return call
                .raise(ExceptionSpec::Badarg)
                .expect("a rejected target leaves the exception terminal available");
        }
    };
    if !process.is_local_pid(&target) {
        return call
            .raise(ExceptionSpec::Badarg)
            .expect("a remote target leaves the exception terminal available");
    }
    if selected_system_task_priority(args, 1).is_err() {
        return call
            .raise(ExceptionSpec::Badarg)
            .expect("a rejected priority leaves the exception terminal available");
    }
    let kind = match selected_system_task_kind(args, 2) {
        Ok(kind) => kind,
        Err(()) => {
            return call
                .raise(ExceptionSpec::Badarg)
                .expect("a rejected request leaves the exception terminal available");
        }
    };
    let outcome = call
        .return_atom(args, Atom::known("ok"))
        .unwrap_or_else(|_| {
            call.raise(ExceptionSpec::SystemLimit)
                .expect("a rejected ok terminal leaves the exception terminal available")
        });
    if matches!(&outcome, dreamvm_bif_traits::NativeOutcome::Return(_)) {
        process
            .select_system_task(target, caller.clone(), kind, 2)
            .expect("one selected process BIF installs at most one effect");
    }
    outcome
}

/// Selected lexical `erts_internal:request_system_task/4` implementation.
#[bif(
    module = "erts_internal",
    name = "request_system_task",
    arity = 4,
    cost = REQUEST_SYSTEM_TASK_COST,
    wants_process = true
)]
fn bif_erts_internal_request_system_task_4_selected<'call>(
    _caller: &Pid,
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    process: &mut ProcessBifContext<'_>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let requester = match selected_system_task_pid(args, 0) {
        Ok(requester) => requester,
        Err(()) => {
            return call
                .raise(ExceptionSpec::Badarg)
                .expect("a rejected requester leaves the exception terminal available");
        }
    };
    let target = match selected_system_task_pid(args, 1) {
        Ok(target) => target,
        Err(()) => {
            return call
                .raise(ExceptionSpec::Badarg)
                .expect("a rejected target leaves the exception terminal available");
        }
    };
    if !process.is_local_pid(&target) {
        return call
            .raise(ExceptionSpec::Badarg)
            .expect("a remote target leaves the exception terminal available");
    }
    if selected_system_task_priority(args, 2).is_err() {
        return call
            .raise(ExceptionSpec::Badarg)
            .expect("a rejected priority leaves the exception terminal available");
    }
    let kind = match selected_system_task_kind(args, 3) {
        Ok(kind) => kind,
        Err(()) => {
            return call
                .raise(ExceptionSpec::Badarg)
                .expect("a rejected request leaves the exception terminal available");
        }
    };
    let outcome = call
        .return_atom(args, Atom::known("ok"))
        .unwrap_or_else(|_| {
            call.raise(ExceptionSpec::SystemLimit)
                .expect("a rejected ok terminal leaves the exception terminal available")
        });
    if matches!(&outcome, dreamvm_bif_traits::NativeOutcome::Return(_)) {
        process
            .select_system_task(target, requester, kind, 3)
            .expect("one selected process BIF installs at most one effect");
    }
    outcome
}

// ---------------------------------------------------------------------------
// erlang:alias/0,1  (OTP 24+)
// ---------------------------------------------------------------------------
//
// Creates a new alias ref for the calling process. Sending a message to the
// alias ref (via `erlang:send/2` or `!`) delivers it to the owner's mailbox.
// The alias remains active until `erlang:unalias/1` is called, or until the
// process exits (cleanup handled at process exit via alias_table).
//
// Options (OTP 24+, extended in OTP 28+):
//  - `explicit_unalias` (default): only `unalias/1` deactivates the alias.
//  - `reply`: alias auto-deactivates when a message received via this alias is
//    admitted by the owner signal fold. Later alias messages drop.
//  - `priority` (OTP 28+ / EEP-76): creates a *priority alias*. A message sent
//    to it via `erlang:send(Alias, Msg, [priority])` is inserted ahead of
//    ordinary mailbox traffic (FIFO within the priority class). Registered as a
//    priority alias via `ProcessTable::insert_priority_alias`; the delivery
//    insertion is in `dreamvm-process` (`Inbox::push_priority_message`).
//
// `alias/0` is equivalent to `alias([explicit_unalias])` per OTP.
//
// OTP source: `erts/preloaded/src/erlang.erl` `alias/0,1`.
//             `erts/emulator/beam/erl_proc_sig_queue.c` alias registration.
//             `erts/emulator/beam/bif.c` `alias_1`.

/// Validate alias options in source order. OTP's last explicit mode wins.
fn selected_alias_options(args: BifArgs<'_>) -> Result<(bool, bool), ExceptionSpec> {
    let mut priority = false;
    let mut reply = false;
    let mut failure = None;
    let end = args
        .with_term_ref(0, |value| {
            value.visit_list(usize::MAX, |item| {
                let TermRefListItem::Element(value) = item else {
                    failure = Some(ExceptionSpec::Badarg);
                    return false;
                };
                match value.as_atom() {
                    Ok(Some(atom)) => match atom.as_str() {
                        "explicit_unalias" => reply = false,
                        "reply" => reply = true,
                        "priority" => priority = true,
                        _ => {
                            failure = Some(ExceptionSpec::Badarg);
                            return false;
                        }
                    },
                    Ok(None) => {
                        failure = Some(ExceptionSpec::Badarg);
                        return false;
                    }
                    Err(rejection) => {
                        failure = Some(crate::arith::selected_projection_exception(rejection));
                        return false;
                    }
                }
                true
            })
        })
        .map_err(crate::arith::selected_access_exception)?
        .map_err(crate::arith::selected_projection_exception)?;
    if let Some(failure) = failure {
        return Err(failure);
    }
    if !matches!(end, RegionSetListVisit::Proper { .. }) {
        return Err(ExceptionSpec::Badarg);
    }
    Ok((priority, reply))
}

fn selected_alias<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    process: &mut ProcessBifContext<'_>,
    options: bool,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let (priority, reply) = if options {
        match selected_alias_options(args) {
            Ok(options) => options,
            Err(exception) => return selected_process_observation_raise(call, exception),
        }
    } else {
        (false, false)
    };
    let owner = process.current_pid().expect("alias has a running process");
    let reference = process
        .identity_domain()
        .mint_process_alias(owner)
        .expect("the alias owner belongs to its VM");
    let outcome = match call.return_atom(args, Atom::known("ok")) {
        Ok(outcome) => outcome,
        Err(rejection) => return selected_process_observation_install_failure(call, rejection),
    };
    process
        .select_alias(
            dreamvm_process::process_bif::SelectedProcessAliasOperation::Create {
                reference,
                priority,
                reply,
            },
        )
        .expect("one alias call stages one exact effect");
    outcome
}

/// Create an explicit process alias using the calling VM's canonical registry.
#[bif(
    module = "erlang",
    name = "alias",
    arity = 0,
    cost = 2,
    wants_process = true
)]
fn bif_alias_0_selected<'call>(
    _caller: &Pid,
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    process: &mut ProcessBifContext<'_>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_alias(call, args, process, false)
}

/// Create an alias whose final mode and priority follow OTP bif.c::alias_1.
#[bif(
    module = "erlang",
    name = "alias",
    arity = 1,
    cost = 2,
    wants_process = true
)]
fn bif_alias_1_selected<'call>(
    _caller: &Pid,
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    process: &mut ProcessBifContext<'_>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_alias(call, args, process, true)
}

/// Deactivate a caller-owned alias after preparing its exact Boolean return.
#[bif(
    module = "erlang",
    name = "unalias",
    arity = 1,
    cost = 2,
    wants_process = true
)]
fn bif_unalias_selected<'call>(
    _caller: &Pid,
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    process: &mut ProcessBifContext<'_>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let reference = args
        .with_term_ref(0, |value| {
            match value
                .class()
                .map_err(crate::arith::selected_projection_exception)?
            {
                LexicalTermClass::Reference => value
                    .with_ordinary_ref(Clone::clone)
                    .map_err(crate::arith::selected_projection_exception),
                LexicalTermClass::Resource => Ok(None),
                _ => Err(ExceptionSpec::Badarg),
            }
        })
        .map_err(crate::arith::selected_access_exception)
        .and_then(|value| value);
    let reference = match reference {
        Ok(reference) => reference,
        Err(exception) => return selected_process_observation_raise(call, exception),
    };
    let outcome = match call.return_atom(args, Atom::known("ok")) {
        Ok(outcome) => outcome,
        Err(rejection) => return selected_process_observation_install_failure(call, rejection),
    };
    process
        .select_alias(
            dreamvm_process::process_bif::SelectedProcessAliasOperation::Remove { reference },
        )
        .expect("one unalias call stages one exact effect");
    outcome
}

// ---------------------------------------------------------------------------
// erts_internal:process_flag/3
// ---------------------------------------------------------------------------
//
/// Set save-calls depth locally or issue an ordered request to another process.
///
/// The loaded OTP wrapper owns the public receive and error framing. Self
/// returns synchronously; another local owner returns a reference followed by
/// an ordinary `{Ref, OldDepth | badarg}` message. Non-PIDs and external PIDs
/// return `badtype`. Invalid remote operations retain their signal ordering.
/// OTP 29.0.5: bif.c::erts_internal_process_flag_3 and process_flag_aux.
#[bif(
    module = "erts_internal",
    name = "process_flag",
    arity = 3,
    cost = 2,
    wants_process = true
)]
fn bif_process_flag_3_selected<'call>(
    caller: &Pid,
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    process: &mut ProcessBifContext<'_>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let target = match args.with_term_ref(0, |term| term.with_pid(Clone::clone)) {
        Ok(Ok(Some(target))) if process.is_local_pid(&target) => target,
        Ok(Ok(_)) => {
            return call
                .return_atom(args, Atom::known("badtype"))
                .unwrap_or_else(|failure| {
                    selected_process_observation_install_failure(call, failure)
                });
        }
        _ => return selected_process_observation_raise(call, ExceptionSpec::RustPanic),
    };
    let depth = match args.with_term_ref_pair(1, 2, |flag, value| {
        let flag = flag
            .as_atom()
            .map_err(selected_process_flag_projection_failure)?;
        if flag
            .as_ref()
            .is_none_or(|flag| flag.as_str() != "save_calls")
        {
            return Ok(None);
        }
        Ok(value
            .as_small()
            .and_then(|value| usize::try_from(value).ok())
            .filter(|depth| *depth <= 10_000))
    }) {
        Ok(Ok(depth)) => depth,
        Ok(Err(SelectedProcessFlagParseFailure::SystemLimit)) => {
            return selected_process_observation_raise(call, ExceptionSpec::SystemLimit);
        }
        _ => return selected_process_observation_raise(call, ExceptionSpec::RustPanic),
    };
    if &target == caller {
        let Some(depth) = depth else {
            return call
                .return_atom(args, Atom::known("badarg"))
                .unwrap_or_else(|failure| {
                    selected_process_observation_install_failure(call, failure)
                });
        };
        let outcome = call
            .return_atom(args, Atom::known("ok"))
            .unwrap_or_else(|failure| selected_process_observation_install_failure(call, failure));
        if matches!(&outcome, dreamvm_bif_traits::NativeOutcome::Return(_)) {
            process
                .select_process_flag(SelectedProcessFlag::SaveCalls(depth))
                .expect("one process BIF selects one effect");
        }
        return outcome;
    }
    let reference = process.mint_reference();
    let outcome = call
        .return_built(args, &[], |builder| {
            let reference = builder.reference(reference.clone())?;
            builder.select(reference)
        })
        .unwrap_or_else(|failure| selected_process_observation_install_failure(call, failure));
    if matches!(&outcome, dreamvm_bif_traits::NativeOutcome::Return(_)) {
        process
            .select_remote_process_flag(target, reference, depth)
            .expect("one process BIF selects one effect");
    }
    outcome
}

/// Reduction cost for `erts_internal:process_flag/3`.
pub const ERTS_INTERNAL_PROCESS_FLAG_3_COST: u32 = 2;

// ---------------------------------------------------------------------------
// erts_internal:process_display/2
// ---------------------------------------------------------------------------
//
// `erts_internal:process_display(Pid, Type) -> true | badarg | Ref`.
//
// Writes the target process's stack backtrace to stderr and returns `true`.
// The only valid `Type` is `backtrace`. Called from
// `erlang.erl:process_display/2`.
//
// OTP behaviour (`erts_internal_process_display_2` ->
// `process_display` -> `erts_stack_dump`): writes a human-readable stack dump
// to stderr -- a `Program counter:` line naming the current MFA, an
// `arity = N` line, then one line per stack frame (`yN:` slots and
// `SReturn addr (Mod:Fun/Arity + Off)` continuation pointers). Returns the
// atom `true`. badarg conditions: a non-internal (remote) pid -> `badarg`;
// `Type =/= backtrace` -> `badopt` (which `erlang:process_display/2` maps to
// `badarg`); an exiting/dead target -> `badarg`.
//
// The selected request uses the same ordered target-owner introspection lane
// as process_info. Its live Task snapshot is printed only after reply admission
// succeeds, before the prepared reply is committed.
//
// OTP source: `erts/emulator/beam/erl_bif_info.c` (`erts_internal_process_
// display_2`, `process_display`) + `erl_process.c` (`erts_stack_dump`,
// `erts_program_counter_info`) + `erl_process_dump.c` (`stack_element_dump`).

/// Reduction cost for `erts_internal:process_display/2`.
pub const ERTS_INTERNAL_PROCESS_DISPLAY_2_COST: u32 = 2;

/// Print a local process's live backtrace and return `true`.
///
/// Invalid display types return `badopt` before PID validation. Nonlocal,
/// absent, or exiting targets return `badarg`. The target's owner prints the
/// execution snapshot before replying through the ordered introspection lane.
#[bif(
    module = "erts_internal",
    name = "process_display",
    arity = 2,
    cost = 2,
    wants_process = true
)]
fn bif_process_display_selected<'call>(
    _caller: &Pid,
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    process: &mut ProcessBifContext<'_>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let valid_type = match args.with_term_ref(1, |kind| kind.as_atom()) {
        Ok(Ok(Some(atom))) => atom.as_str() == "backtrace",
        Ok(Ok(None)) => false,
        Ok(Err(_)) | Err(_) => {
            return call
                .raise(ExceptionSpec::RustPanic)
                .expect("a rejected display type projection retains its exception terminal");
        }
    };
    let target = if valid_type {
        match args.with_term_ref(0, |target| target.with_pid(Clone::clone)) {
            Ok(Ok(Some(target))) if process.is_local_pid(&target) => Some(target),
            Ok(Ok(_)) => None,
            Ok(Err(_)) | Err(_) => {
                return call
                    .raise(ExceptionSpec::RustPanic)
                    .expect("a rejected display PID projection retains its exception terminal");
            }
        }
    } else {
        None
    };
    let Some(target) = target else {
        return call
            .return_atom(
                args,
                Atom::known(if valid_type { "badarg" } else { "badopt" }),
            )
            .unwrap_or_else(|_| {
                call.raise(ExceptionSpec::SystemLimit)
                    .expect("a refused display result retains its exception terminal")
            });
    };
    let wait = match process.select_introspection(target, SelectedIntrospectRequest::ProcessDisplay)
    {
        Ok(wait) => wait,
        Err(()) => {
            return call
                .raise(ExceptionSpec::RustPanic)
                .expect("a refused display effect retains its exception terminal");
        }
    };
    dreamvm_bif_traits::NativeOutcome::TrapFuture(Box::pin(async move {
        match wait.await {
            dreamvm_resources::ResidentIntrospectResult::Undefined => {
                dreamvm_error::TrapCompletion::Resume(dreamvm_error::resume::return_build(
                    |builder| {
                        let result = builder.atom(Atom::known("badarg"))?;
                        builder.select_result(result)
                    },
                ))
            }
            dreamvm_resources::ResidentIntrospectResult::Term(value) => {
                dreamvm_error::TrapCompletion::Resume(dreamvm_error::resume::return_detached(value))
            }
            dreamvm_resources::ResidentIntrospectResult::DebuggerContextUnavailable
            | dreamvm_resources::ResidentIntrospectResult::TraceInfo(_) => {
                panic!("a display request receives only its own result purpose")
            }
        }
    }))
}

// ---------------------------------------------------------------------------
// erts_internal:is_process_alive/2
// ---------------------------------------------------------------------------
//
// `erts_internal:is_process_alive(Pid, Ref) -> ok`.
//
// The async form used by `erlang:is_process_alive/1` (via `erts_internal.erl`
// line 812) and by the remote-process-alive check path. In OTP, this sends an
// async "is alive?" signal to the target; when the target processes the signal
// it replies `{Ref, boolean()}` to the caller's mailbox.
//
// DREAM currently answers synchronously: it observes the target and injects
// `{Ref, true | false}` directly into the caller's mailbox. For a target owned
// by this scheduler, `is_alive_observed` includes queued fatal exits. For a
// sibling-owned target it can consult only the VM-wide live set, so it can
// transiently answer `true` before an earlier fatal signal on the owner's
// queue is drained. Unlike OTP's ordered target-signal request, the current
// sibling path is not a complete ordering barrier.
//
// `erlang:is_process_alive/1` is already wired as a PROCESS_BIF_REGISTRY entry
// that bypasses the Erlang wrapper entirely. The /2 form is wired here for
// cases where the OTP preloaded `erts_internal.erl` wrapper is executed
// directly (e.g., cross-node liveness queries through the distribution layer).
//
// OTP source: `erts/emulator/beam/erl_bif_info.c:4049`
//             (`erts_internal_is_process_alive_2`).
//             `erts/preloaded/src/erts_internal.erl:802`
//             (`erts_internal:is_process_alive/2` spec and wrapper).

/// Reduction cost for `erts_internal:is_process_alive/2`.
pub const ERTS_INTERNAL_IS_PROCESS_ALIVE_2_COST: u32 = 2;

// io:setopts / io:getopts -- per-process opts storage. See
// `crate::io_format` module docstring for the BEAM-compat rationale.

// ---------------------------------------------------------------------------
// ProcessBifEntry / ProcessBifTable
// ---------------------------------------------------------------------------

/// Process MFAs whose complete selected producer and consumer boundary is
/// lexical rather than term-slice based.
pub static PROCESS_BIF_REGISTRY: LazyLock<Vec<ProcessBifRegistration>> = LazyLock::new(|| {
    inventory::iter::<ProcessBifRegistration>()
        .copied()
        .collect()
});

/// Link and initialize the selected process-BIF inventory without constructing
/// a duplicate dispatch table.
///
/// Final composition calls this before building the lexical resolver. The
/// returned count makes the inventory reference observable to the linker; the
/// later [`ProcessBifTable`] reuses this same `LazyLock` allocation.
#[must_use]
pub fn selected_process_bif_link_anchor() -> usize {
    PROCESS_BIF_REGISTRY.len()
}

// ---------------------------------------------------------------------------
// Hand-written process-BIF registrations
// ---------------------------------------------------------------------------
//
// These six shims are NOT emitted by `#[bif]` -- their bodies collect signal
// wakeups locally then stash them on `ProcessTable::pending_wakeups`, a shape
// the macro's `wants_process` codegen cannot express. The macro therefore
// cannot auto-submit them; they carry explicit `inventory::submit!` blocks
// here so they land in the same `ProcessBifRegistration` collection as the
// 112 macro-generated `bif_*_shim` entries. `origin` is `module_path!()` for
// the two-origin collision diagnostic in `ProcessBifTable::new`.
//
// The cost each carries mirrors the constant the retired static array used.

/// A resolved process-BIF slot: the dispatchable function and its flat or
/// argument-dependent reduction cost.
///
/// The dispatch table owns a `Vec` of these. Process-aware BIFs from other
/// crates can land here alongside `erlang:*` because every crate submits
/// against the one shared
/// [`dreamvm_process::ProcessBifRegistration`] type, whose `func` is the shared
/// [`ProcessBifFn`] built from the lower-tier crates (`dreamvm-term`,
/// `dreamvm-process`, `dreamvm-error`). The canonical type lives in
/// `dreamvm-process` so sibling BIF crates need no dependency on this crate.
#[derive(Clone, Copy)]
struct ProcessBifSlot {
    rustler_call: Option<dreamvm_process::process_bif::SelectedRustlerCall>,
    cost_model: SelectedBifCostModel,
    /// Immutable call classification derived from this resolved row.
    call_facts: crate::dispatch::BifCallFacts,
    body: ProcessBifBody,
}

/// Cold inspection record for one resolved process-context BIF slot.
///
/// The runtime keeps this parallel to its compact dispatch slots. Tooling can
/// therefore inspect declaration metadata and construction-time provenance
/// without making the hot `cost`/`dispatch` slot carry identity strings.
#[derive(Debug, Clone, Copy)]
pub struct ProcessBifEntryView {
    /// Registration pole (`wants_process`).
    pub pole: BifCostPole,
    /// BEAM module name.
    pub module: &'static str,
    /// BEAM function name.
    pub function: &'static str,
    /// BEAM arity.
    pub arity: u32,

    /// Whether public calls or only the declaring module's NIF stub may resolve it.
    pub visibility: BifVisibility,
    /// Lexical model owned by a converted selected row.
    pub selected_cost_model: SelectedBifCostModel,
    /// Source declaration metadata retained for audit tooling.
    pub cost_metadata: BifCostMetadata,
    /// Why this executable model won during table construction.
    pub resolved_cost_provenance: ResolvedBifCostProvenance,
    /// Cargo package that owns the registration.
    pub native_impl: &'static str,
    /// Rust declaration origin used by exact overlay matching.
    pub origin: &'static str,
}

#[derive(Clone, Copy)]
enum ProcessBifBody {
    Selected(SelectedProcessBifFn),
}

/// The lexical process provider admitted by a process-context BIF slot.
/// [`ProcessBifTable::kind`] reports this classification before dispatch through
/// [`ProcessBifTable::dispatch_selected`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProcessBifKind {
    /// A selected lexical process body.
    SelectedTable,
}

type ProcessBifArityIndex = HashMap<u32, usize>;
type ProcessBifFunctionIndex = HashMap<&'static str, ProcessBifArityIndex>;
type ProcessBifModuleIndex = HashMap<&'static str, ProcessBifFunctionIndex>;

/// Runtime dispatch table for process-aware BIFs.
///
/// Collects [`PROCESS_BIF_REGISTRY`] into the lexical process resolver
/// and retains the same registrations for passive inspection.
pub struct ProcessBifTable {
    by_mfa: ProcessBifModuleIndex,
    slots: Vec<ProcessBifSlot>,
    inspection: Vec<ProcessBifEntryView>,
}

impl ProcessBifTable {
    /// Build the lexical process table with the default cost metadata.
    pub fn new() -> Self {
        Self::with_cost_overlay(EmbeddedBifCostOverlay::EMPTY)
    }

    /// Build the lexical process table against one executable-embedded cost
    /// overlay. Resolution is completed before the table is returned.
    pub fn with_cost_overlay(cost_overlay: EmbeddedBifCostOverlay) -> Self {
        Self::build(PROCESS_BIF_REGISTRY.iter().copied(), cost_overlay)
    }

    fn build(
        selected_regs: impl IntoIterator<Item = ProcessBifRegistration>,
        cost_overlay: EmbeddedBifCostOverlay,
    ) -> Self {
        cost_overlay.validate();
        let mut table = Self {
            by_mfa: HashMap::default(),
            slots: Vec::new(),
            inspection: Vec::new(),
        };
        let mut origins: HashMap<(&'static str, &'static str, u32), &'static str> =
            HashMap::default();

        for reg in selected_regs {
            let key = (reg.module, reg.function, reg.arity);
            if let Some(first_origin) = origins.get(&key) {
                panic!(
                    "duplicate process BIF registration for {}:{}/{}: claimed by both `{}` and `{}`",
                    reg.module, reg.function, reg.arity, first_origin, reg.origin,
                );
            }
            origins.insert(key, reg.origin);
            let idx = table.slots.len();
            if reg.visibility == BifVisibility::Public {
                table
                    .by_mfa
                    .entry(reg.module)
                    .or_default()
                    .entry(reg.function)
                    .or_default()
                    .insert(reg.arity, idx);
            }
            let resolved = dreamvm_bif_traits::resolve_bif_cost_for_pole(
                cost_overlay,
                BifCostPole::Process,
                reg.module,
                reg.function,
                reg.arity,
                reg.native_impl,
                reg.origin,
                reg.cost_model,
                reg.cost_metadata,
            );
            table.inspection.push(ProcessBifEntryView {
                pole: BifCostPole::Process,
                module: reg.module,
                function: reg.function,
                arity: reg.arity,
                visibility: reg.visibility,
                selected_cost_model: resolved.model,
                cost_metadata: reg.cost_metadata,
                resolved_cost_provenance: resolved.provenance,
                native_impl: reg.native_impl,
                origin: reg.origin,
            });
            table.slots.push(ProcessBifSlot {
                rustler_call: reg.rustler_call,
                cost_model: resolved.model,
                call_facts: crate::dispatch::BifCallFacts::new(
                    reg.module,
                    reg.function,
                    reg.arity,
                    reg.native_impl,
                    resolved.model,
                ),
                body: ProcessBifBody::Selected(reg.func),
            });
        }
        table
    }

    /// Inspect the identity, declaration metadata, and resolved cost of a slot.
    ///
    /// This is a cold-path view parallel to the compact dispatch slots.
    pub fn entry_view(&self, idx: usize) -> Option<ProcessBifEntryView> {
        self.inspection.get(idx).copied()
    }

    /// Classify the original registration through the shared OTP call policy.
    #[doc(hidden)]
    #[must_use]
    pub fn saved_call_dispatch(&self, idx: ProcessBifIndex) -> Option<crate::SavedCallDispatch> {
        Some(self.slots.get(idx.slot())?.call_facts.saved_call_dispatch)
    }

    /// Borrow the source-free Rustler callback metadata for one canonical slot.
    ///
    /// This is declaration metadata, not invocation authority. The caller must
    /// match its registration owner to an exact committed NIF module generation
    /// and retain that generation's resource capability before invoking the body.
    #[doc(hidden)]
    pub fn rustler_call(
        &self,
        idx: usize,
    ) -> Option<dreamvm_process::process_bif::SelectedRustlerCall> {
        self.slots.get(idx)?.rustler_call
    }

    /// Which borrow the body at `idx` needs. Read at the interpreter's dispatch
    /// site before taking the call-scoped resident borrow.
    /// Returns `None` for an out-of-range index.
    pub fn kind(&self, idx: usize) -> Option<ProcessBifKind> {
        self.slots.get(idx).map(|slot| match slot.body {
            ProcessBifBody::Selected(_) => ProcessBifKind::SelectedTable,
        })
    }

    /// Return a branded process slot after table validation.
    #[doc(hidden)]
    pub fn selected_index(&self, idx: usize) -> Option<ProcessBifIndex> {
        matches!(self.slots.get(idx)?.body, ProcessBifBody::Selected(_))
            .then(|| ProcessBifIndex::from_validated_slot(idx))
    }

    /// Look up a process BIF by MFA. Returns `Some(index)` on match.
    pub fn lookup(&self, module: &str, function: &str, arity: u32) -> Option<usize> {
        self.by_mfa
            .get(module)
            .and_then(|functions| functions.get(function))
            .and_then(|arities| arities.get(&arity))
            .copied()
    }

    /// Iterate the exact process-aware MFA surface admitted by this table.
    ///
    /// Public inspection rows are installed into `by_mfa` by the same
    /// construction pass. The iterator therefore has the same availability
    /// semantics as [`Self::lookup`] without exposing slot indices or bodies.
    #[doc(hidden)]
    pub fn iter_native_mfas(&self) -> impl Iterator<Item = (&str, &str, u32)> + '_ {
        self.inspection
            .iter()
            .filter(|entry| entry.visibility == BifVisibility::Public)
            .map(|entry| (entry.module, entry.function, entry.arity))
    }

    /// Resolve the immutable row once for the lexical call and its settlement.
    ///
    /// # Errors
    ///
    /// Returns a missing-entry fault if the index is not in this table.
    #[doc(hidden)]
    pub fn selected_row(
        &self,
        idx: ProcessBifIndex,
    ) -> Result<SelectedProcessBifRow<'_>, crate::dispatch::StatelessDispatchFault> {
        let slot = self.slots.get(idx.slot()).ok_or(
            crate::dispatch::StatelessDispatchFault::MissingEntry {
                index: idx.slot() as u32,
                inventory_len: self.slots.len(),
                extension_len: 0,
            },
        )?;
        Ok(SelectedProcessBifRow { idx, slot })
    }
}

/// Immutable selected row used for one process BIF invocation.
#[doc(hidden)]
pub struct SelectedProcessBifRow<'table> {
    idx: ProcessBifIndex,
    slot: &'table ProcessBifSlot,
}

/// A caught selected invocation tied to its original immutable row.
///
/// Only the row can construct this receipt. It keeps the exact terminal
/// state and debit until post-loan validation consumes the outcome.
#[doc(hidden)]
pub struct SelectedProcessBifInvocation<'table> {
    slot: &'table ProcessBifSlot,
    outcome: std::thread::Result<dreamvm_bif_traits::SelectedOwnedOutcome>,
    terminal_installed: bool,
    extra_reductions: u32,
}

impl<'table> SelectedProcessBifRow<'table> {
    /// Charge only the body when the call instruction owns the entry.
    #[doc(hidden)]
    #[must_use]
    pub fn external_call_body_cost(&self, declared: u32) -> u32 {
        if self.slot.call_facts.owns_call_entry {
            declared.saturating_sub(1)
        } else {
            declared
        }
    }

    /// Evaluate the cost while the caller's lexical argument loan is live.
    ///
    /// # Errors
    ///
    /// Returns the original panic payload if the cost callback panics.
    #[doc(hidden)]
    pub fn cost(&self, args: BifArgs<'_>) -> std::thread::Result<u32> {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            self.slot.cost_model.evaluate(args)
        }))
    }

    /// Invoke the body and retain its owned outcome or panic for settlement.
    #[doc(hidden)]
    pub fn invoke<'call>(
        &self,
        caller: &Pid,
        call: &mut NativeCall<'call>,
        args: BifArgs<'call>,
        process: &mut ProcessBifContext<'_>,
    ) -> SelectedProcessBifInvocation<'table> {
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let ProcessBifBody::Selected(body) = self.slot.body;
            body(caller, call, args, process).into_owned_outcome()
        }));
        SelectedProcessBifInvocation {
            slot: self.slot,
            outcome,
            terminal_installed: call.terminal_installed(),
            extra_reductions: call.take_extra_reductions(),
        }
    }

    /// Settle the body result after the argument loan has ended.
    ///
    /// # Errors
    ///
    /// Returns the original dispatch contract or panic-install fault with the
    /// captured extra reduction debit.
    ///
    /// # Panics
    ///
    /// Panics if the receipt belongs to a different selected row.
    #[doc(hidden)]
    pub fn finish(
        &self,
        invocation: SelectedProcessBifInvocation<'table>,
        call: &mut NativeCall<'_>,
        process: &mut ProcessBifContext<'_>,
    ) -> (
        Result<dreamvm_bif_traits::SelectedOwnedOutcome, crate::dispatch::StatelessDispatchFault>,
        u32,
    ) {
        assert!(
            std::ptr::eq(self.slot, invocation.slot),
            "selected BIF row changed before settlement"
        );
        let SelectedProcessBifInvocation {
            outcome,
            terminal_installed,
            extra_reductions,
            ..
        } = invocation;
        use dreamvm_bif_traits::SelectedOwnedOutcome as Outcome;
        let result = match outcome {
            Ok(outcome) => {
                let (name, synchronous) = match &outcome {
                    Outcome::NotHandled => ("NotHandled", false),
                    Outcome::Return => ("Return", true),
                    Outcome::Except => ("Except", true),
                    Outcome::TrapFuture(_) => ("TrapFuture", false),
                    Outcome::YieldingBifStart(_) => ("YieldingBifStart", false),
                    Outcome::MailboxAwaitStart(_) => ("MailboxAwaitStart", false),
                    Outcome::ExitBuild(_) => ("ExitBuild", false),
                };
                let fault = if synchronous != terminal_installed {
                    Some(crate::dispatch::StatelessDispatchFault::OutcomeContract {
                        index: self.idx.slot() as u32,
                        outcome: name,
                        terminal_installed,
                    })
                } else if !process.effect_matches_outcome(&outcome) {
                    Some(crate::dispatch::StatelessDispatchFault::OutcomeContract {
                        index: self.idx.slot() as u32,
                        outcome: "process_effect",
                        terminal_installed,
                    })
                } else {
                    None
                };
                if let Some(fault) = fault {
                    if !process.retain_owned_apply_failure(None, Some(outcome)) {
                        let _ = process.take_effect();
                    }
                    Err(fault)
                } else {
                    Ok(outcome)
                }
            }
            Err(incident) if !terminal_installed => {
                if !process.retain_owned_apply_failure(Some(incident), None) {
                    let _ = process.take_effect();
                }
                call.raise(ExceptionSpec::RustPanic)
                    .map(dreamvm_bif_traits::NativeOutcome::into_owned_outcome)
                    .map_err(|rejection| {
                        crate::dispatch::StatelessDispatchFault::PanicExceptionInstall {
                            index: self.idx.slot() as u32,
                            rejection,
                        }
                    })
            }
            Err(incident) => {
                if !process.retain_owned_apply_failure(Some(incident), None) {
                    let _ = process.take_effect();
                }
                Err(
                    crate::dispatch::StatelessDispatchFault::PanicAfterTerminal {
                        index: self.idx.slot() as u32,
                    },
                )
            }
        };
        (result, extra_reductions)
    }
}

impl Default for ProcessBifTable {
    fn default() -> Self {
        Self::new()
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod original_process_dispatch_tests {
    use super::*;

    use dreamvm_bif_traits::{
        BifArgAccessRejection, NativeCallBackend, NativeCallBackendRejection, NativeCallBrand,
        NativeOutcome, RegionTermRefPairVisitor, RegionTermRefVisitor, TermScope, TermScopeBackend,
    };
    use dreamvm_process::{ProcessTable, ResidentOps};
    use std::cell::Cell;
    use std::sync::Arc;

    thread_local! {
        static BODY_RUNS: Cell<u32> = const { Cell::new(0) };
        static FUTURE_DROPS: Cell<u32> = const { Cell::new(0) };
    }

    struct NoArguments;
    impl TermScopeBackend for NoArguments {
        fn argument_count(&self) -> usize {
            0
        }
        fn with_argument(
            &self,
            index: usize,
            _: &mut dyn RegionTermRefVisitor,
        ) -> Result<(), BifArgAccessRejection> {
            Err(BifArgAccessRejection::OutOfRange { index, len: 0 })
        }
        fn with_argument_pair(
            &self,
            left: usize,
            _: usize,
            _: &mut dyn RegionTermRefPairVisitor,
        ) -> Result<(), BifArgAccessRejection> {
            Err(BifArgAccessRejection::OutOfRange {
                index: left,
                len: 0,
            })
        }
        fn argument_structural_len(&self, index: usize) -> Result<u32, BifArgAccessRejection> {
            Err(BifArgAccessRejection::OutOfRange { index, len: 0 })
        }
    }

    #[derive(Default)]
    struct Terminal {
        exception: Option<ExceptionSpec>,
    }
    impl NativeCallBackend for Terminal {
        fn retain_pin(
            &mut self,
            _: dreamvm_term::RegionSetPinnedTerm,
        ) -> Result<usize, NativeCallBackendRejection> {
            Err(NativeCallBackendRejection::Invariant)
        }
        fn install_return_argument(&mut self, _: usize) -> bool {
            false
        }
        fn install_return_term(&mut self, _: dreamvm_term::RegionSetPinnedTerm) -> bool {
            false
        }
        fn install_return_build(
            &mut self,
            _: &[usize],
            _: Vec<usize>,
            _: dreamvm_term::PreparedTermBuildPlan,
        ) -> Result<(), NativeCallBackendRejection> {
            Err(NativeCallBackendRejection::Invariant)
        }
        fn install_return_nil(&mut self) -> bool {
            true
        }
        fn install_exception(
            &mut self,
            exception: ExceptionSpec,
            _: Option<dreamvm_term::RegionSetPinnedTerm>,
        ) -> bool {
            self.exception = Some(exception);
            true
        }
    }

    fn cost_panics(_: BifArgs<'_>) -> u32 {
        std::panic::panic_any("cost payload")
    }
    fn body_panics<'call>(
        _: &Pid,
        call: &mut NativeCall<'call>,
        _: BifArgs<'call>,
        _: &mut ProcessBifContext<'_>,
    ) -> NativeOutcome<'call> {
        BODY_RUNS.with(|runs| runs.set(runs.get() + 1));
        call.charge_extra_reductions(7);
        panic!("body panic")
    }
    fn body_panics_after_terminal<'call>(
        _: &Pid,
        call: &mut NativeCall<'call>,
        _: BifArgs<'call>,
        _: &mut ProcessBifContext<'_>,
    ) -> NativeOutcome<'call> {
        call.charge_extra_reductions(9);
        let _ = call.raise(ExceptionSpec::Badarg).unwrap();
        panic!("after terminal")
    }
    struct FutureOwner;
    impl Drop for FutureOwner {
        fn drop(&mut self) {
            FUTURE_DROPS.with(|drops| drops.set(drops.get() + 1));
        }
    }
    fn mismatched_future<'call>(
        _: &Pid,
        _: &mut NativeCall<'call>,
        _: BifArgs<'call>,
        process: &mut ProcessBifContext<'_>,
    ) -> NativeOutcome<'call> {
        process.select_yield().unwrap();
        let owner = FutureOwner;
        NativeOutcome::TrapFuture(Box::pin(async move {
            let _owner = owner;
            std::future::pending::<dreamvm_error::TrapCompletion>().await
        }))
    }
    fn mismatched_apply_future<'call>(
        _: &Pid,
        call: &mut NativeCall<'call>,
        args: BifArgs<'call>,
        process: &mut ProcessBifContext<'_>,
    ) -> NativeOutcome<'call> {
        let _ = process
            .apply(
                call,
                args,
                erly_symbols::Atom::known("erlang"),
                erly_symbols::Atom::known("self"),
                Vec::new(),
                |_| panic!("the rejected child must not resume"),
            )
            .unwrap();
        let owner = FutureOwner;
        NativeOutcome::TrapFuture(Box::pin(async move {
            let _owner = owner;
            std::future::pending::<dreamvm_error::TrapCompletion>().await
        }))
    }
    fn test_table(body: SelectedProcessBifFn, cost_model: SelectedBifCostModel) -> ProcessBifTable {
        let template = PROCESS_BIF_REGISTRY
            .iter()
            .find(|row| row.module == "erlang" && row.function == "process_info" && row.arity == 1)
            .copied()
            .unwrap();
        ProcessBifTable::build(
            [ProcessBifRegistration {
                module: "process_receipt_test",
                function: "run",
                arity: 0,
                func: body,
                cost_model,
                ..template
            }],
            EmbeddedBifCostOverlay::EMPTY,
        )
    }

    #[test]
    fn process_row_retains_cost_panic_and_body_failure_debits() {
        BODY_RUNS.with(|runs| runs.set(0));
        let table = test_table(
            body_panics,
            SelectedBifCostModel::NativeCallback {
                callback: cost_panics,
                expression: "panic",
            },
        );
        let row = table
            .selected_row(ProcessBifIndex::from_validated_slot(0))
            .unwrap();
        let brand = NativeCallBrand::new();
        let args_backend = NoArguments;
        let args = BifArgs::from_scope(TermScope::from_backend(&brand, &args_backend));
        let payload = row.cost(args).unwrap_err();
        assert_eq!(payload.downcast_ref::<&str>(), Some(&"cost payload"));
        assert_eq!(BODY_RUNS.with(Cell::get), 0);

        let mut local = ProcessTable::new(Arc::new(dreamvm_atom_table::AtomTable::default()));
        let caller = local.identity_domain().mint_pid(1, 0).unwrap();
        let mut ops = ResidentOps::bind(&mut local, None);
        let mut process = ProcessBifContext::from_resident_ops(&mut ops);
        let mut terminal = Terminal::default();
        let mut call = NativeCall::from_backend(&brand, &mut terminal);
        let receipt = row.invoke(&caller, &mut call, args, &mut process);
        let (outcome, debit) = row.finish(receipt, &mut call, &mut process);
        assert!(matches!(
            outcome,
            Ok(dreamvm_bif_traits::SelectedOwnedOutcome::Except)
        ));
        assert_eq!(debit, 7);
        assert_eq!(call.take_extra_reductions(), 0);
        drop(call);
        assert_eq!(terminal.exception, Some(ExceptionSpec::RustPanic));
        assert_eq!(BODY_RUNS.with(Cell::get), 1);
    }

    #[test]
    fn process_row_preserves_terminal_and_retires_mismatched_future_after_invocation() {
        let mut local = ProcessTable::new(Arc::new(dreamvm_atom_table::AtomTable::default()));
        let caller = local.identity_domain().mint_pid(1, 0).unwrap();
        let mut ops = ResidentOps::bind(&mut local, None);
        let mut process = ProcessBifContext::from_resident_ops(&mut ops);
        let brand = NativeCallBrand::new();
        let args_backend = NoArguments;
        let args = BifArgs::from_scope(TermScope::from_backend(&brand, &args_backend));
        let mut terminal = Terminal::default();
        let mut call = NativeCall::from_backend(&brand, &mut terminal);
        let table = test_table(
            body_panics_after_terminal,
            SelectedBifCostModel::Constant(1),
        );
        let row = table
            .selected_row(ProcessBifIndex::from_validated_slot(0))
            .unwrap();
        let receipt = row.invoke(&caller, &mut call, args, &mut process);
        let (outcome, debit) = row.finish(receipt, &mut call, &mut process);
        assert!(matches!(
            outcome,
            Err(crate::dispatch::StatelessDispatchFault::PanicAfterTerminal { .. })
        ));
        assert_eq!(debit, 9);
        assert_eq!(call.take_extra_reductions(), 0);
        drop(call);
        assert_eq!(terminal.exception, Some(ExceptionSpec::Badarg));

        let brand = NativeCallBrand::new();
        let args_backend = NoArguments;
        let args = BifArgs::from_scope(TermScope::from_backend(&brand, &args_backend));
        FUTURE_DROPS.with(|drops| drops.set(0));
        let table = test_table(mismatched_future, SelectedBifCostModel::Constant(1));
        let row = table
            .selected_row(ProcessBifIndex::from_validated_slot(0))
            .unwrap();
        let mut terminal = Terminal::default();
        let mut call = NativeCall::from_backend(&brand, &mut terminal);
        let receipt = row.invoke(&caller, &mut call, args, &mut process);
        assert_eq!(FUTURE_DROPS.with(Cell::get), 0);
        let (outcome, debit) = row.finish(receipt, &mut call, &mut process);
        assert!(matches!(
            outcome,
            Err(crate::dispatch::StatelessDispatchFault::OutcomeContract {
                outcome: "process_effect",
                ..
            })
        ));
        assert_eq!(debit, 0);
        assert_eq!(FUTURE_DROPS.with(Cell::get), 1);
        assert!(process.take_effect().is_none());
    }

    #[test]
    fn mismatched_apply_keeps_future_until_effect_retirement() {
        FUTURE_DROPS.with(|drops| drops.set(0));
        let mut local = ProcessTable::new(Arc::new(dreamvm_atom_table::AtomTable::default()));
        let caller = local.identity_domain().mint_pid(1, 0).unwrap();
        let mut ops = ResidentOps::bind(&mut local, None);
        let mut process = ProcessBifContext::from_resident_ops(&mut ops);
        let brand = NativeCallBrand::new();
        let args_backend = NoArguments;
        let args = BifArgs::from_scope(TermScope::from_backend(&brand, &args_backend));
        let mut terminal = Terminal::default();
        let mut call = NativeCall::from_backend(&brand, &mut terminal);
        let table = test_table(mismatched_apply_future, SelectedBifCostModel::Constant(1));
        let row = table
            .selected_row(ProcessBifIndex::from_validated_slot(0))
            .unwrap();
        let receipt = row.invoke(&caller, &mut call, args, &mut process);
        assert_eq!(FUTURE_DROPS.with(Cell::get), 0);
        let (outcome, _) = row.finish(receipt, &mut call, &mut process);
        assert!(matches!(
            outcome,
            Err(crate::dispatch::StatelessDispatchFault::OutcomeContract {
                outcome: "TrapFuture",
                ..
            })
        ));
        assert_eq!(FUTURE_DROPS.with(Cell::get), 0);
        let effect = process
            .take_effect()
            .expect("the original Apply owns the rejected future");
        drop(effect);
        assert_eq!(FUTURE_DROPS.with(Cell::get), 1);
    }

    #[test]
    fn process_info_self_target_requires_local_pid_provenance() {
        let identity_domain = dreamvm_term::VmIdentityDomain::new();
        let current = identity_domain.mint_pid(17, 2).unwrap();
        let external_same_wire = Pid::external(current.to_erly());
        assert_eq!(external_same_wire, current, "PID equality is wire based");
        assert!(selected_process_info_target_is_current(
            &current,
            Some(&current),
            &identity_domain
        ));
        assert!(!selected_process_info_target_is_current(
            &external_same_wire,
            Some(&current),
            &identity_domain
        ));

        let stale_local = identity_domain.mint_pid(18, 2).unwrap();
        assert!(!selected_process_info_target_is_current(
            &stale_local,
            Some(&current),
            &identity_domain
        ));
    }

    #[test]
    fn custom_provider_cannot_inherit_heavy_wrapper_policy_from_its_mfa() {
        let registration = PROCESS_BIF_REGISTRY
            .iter()
            .find(|row| row.module == "erlang" && row.function == "process_info" && row.arity == 1)
            .copied()
            .unwrap();
        let original = ProcessBifTable::build([registration], EmbeddedBifCostOverlay::EMPTY);
        let index = original
            .selected_index(original.lookup("erlang", "process_info", 1).unwrap())
            .unwrap();
        assert_eq!(
            original.saved_call_dispatch(index),
            Some(crate::SavedCallDispatch::Heavy)
        );
        let custom = ProcessBifTable::build(
            [ProcessBifRegistration {
                native_impl: "custom-provider",
                ..registration
            }],
            EmbeddedBifCostOverlay::EMPTY,
        );
        let index = custom
            .selected_index(custom.lookup("erlang", "process_info", 1).unwrap())
            .unwrap();
        assert_eq!(
            custom.saved_call_dispatch(index),
            Some(crate::SavedCallDispatch::Unclassified)
        );
    }
}
