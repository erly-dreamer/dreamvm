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

use std::sync::{Arc, LazyLock, Mutex, OnceLock};

use dreamvm_bif_macro::bif;
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_bif_traits::{
    BifArgAccessRejection, BifArgs, BifCostModel as SelectedBifCostModel, ExceptionSpec,
    NativeCall, TermRef, TermRefListItem, TermRefListVisit,
};
use dreamvm_bif_traits::{
    BifCostMetadata, BifCostPole, BifVisibility, EmbeddedBifCostOverlay, ResolvedBifCostProvenance,
};
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_bif_traits::{EnvBifFn, EnvBifRegistration, EnvOps};
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_error::{BifCostModel, Exception, NativeOutcome};
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_error::{
    YieldingBifContinuation, YieldingBifSeed, YieldingBifStart, YieldingBifStep, YieldingListCell,
    YieldingResumeContext, YieldingResumeFailure, YieldingRootId, YieldingRootSeed,
};
// Cross-module `wants_process` shims (io / rand / trace / binary_to_term /
// system_flag) are no longer imported here: the `#[bif]` macro now emits their
// `ProcessBifRegistration` submission in each shim's owning module, so the
// process-BIF collection picks them up via `inventory` without this module
// naming them. Process-aware registrations remain owned by their producers.
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_process::process_bif::SelectedMonitorTarget;
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_process::{
    ExitReason, MonitorRef, NameRegError, OutgoingMonitorTarget, ProcessBifFn,
    ProcessBifRegistration, ProcessStatus, ResidentOps, SpawnIntent, SpawnLimitError,
};
use dreamvm_process::{MonitorNodesOpts, NodeTypeOpt, ProcessPriority, RegName, SpawnOpts};
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_process::{
    ProcessBifContext, ProcessBifIndex, ProcessBifLiveness, SelectedDistSpawnTicketProducer,
    SelectedIntrospectRequest, SelectedProcessBifFn, SelectedProcessBifRegistration,
    SelectedProcessFlag,
};
#[cfg(test)]
use dreamvm_process::{ProcessTable, Signal};
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_term::LexicalTermClass;
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_term::{Arena, OffHeapTerm, ReprOwned, ReprView, Term};
use dreamvm_term::{AtomIndex, LocalTextRefKind, Pid, Port, Ref};
#[cfg(any(test, feature = "term-heap-kernel-migration"))]
use erly_symbols::Atom;
use erly_symbols::NodeName;
#[cfg(test)]
use erly_symbols::Pid as ErlPid;
#[cfg(test)]
use erly_symbols::Port as ErlPort;
#[cfg(test)]
use erly_symbols::Ref as ErlRef;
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

/// Non-distributed node atom used by source-erased test fixtures.
///
/// Runtime ref minting uses `VmIdentityDomain`; this helper names only the
/// canonical projection expected before distribution starts.
#[cfg(test)]
fn nonode_atom() -> &'static Atom {
    static NODE: OnceLock<Atom> = OnceLock::new();
    NODE.get_or_init(|| {
        "nonode@nohost"
            .parse::<Atom>()
            .expect("static node name is valid")
    })
}

/// Issue a fresh unique `erly_symbols::Ref` for a monitor / `spawn_monitor`.
///
/// Draws from the single node-wide ref counter in `dreamvm-term`
/// ([`dreamvm_term::next_ref_counter`]) shared with `make_ref/0` and timer
/// refs, so a monitor ref can never be byte-identical to a `make_ref/0` call
/// tag flowing through the same mailbox -- the silent-corruption hazard on
/// the `gen_server` path. The 64-bit counter is mapped into OTP's three id
/// words, so distinct counters stay distinct across both the 18-bit first-word
/// limit and the `u32::MAX` boundary.
///
/// OTP uses a per-scheduler counter (`erl_process.h` `make_ref_` macro);
/// DREAM uses one global atomic since the node-drive loop is single-threaded.
///
/// The returned Internal ref retains the table's identity domain. Refs minted
/// on either side of a naming transition therefore keep the same local
/// monitor, alias, timer, and device authority while their boundary projection
/// follows the domain's current wire identity.
fn fresh_ref(table: &dreamvm_process::ResidentOps<'_>) -> Ref {
    let counter = dreamvm_term::next_ref_counter();
    let words = dreamvm_term::ref_counter_words(counter);
    table
        .identity_domain()
        .mint_ref(words)
        .expect("fresh_ref: three reference words are valid")
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn local_pid_key(pid: &Pid, table: &dreamvm_process::ResidentOps<'_>) -> Result<Pid, Exception> {
    pid.local_parts(table.identity_domain())
        .ok_or_else(Exception::badarg_no_interner)?;
    Ok(pid.clone())
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn local_ref_key(
    reference: &Ref,
    table: &dreamvm_process::ResidentOps<'_>,
) -> Result<Ref, Exception> {
    reference
        .local_parts(table.identity_domain())
        .ok_or_else(Exception::badarg_no_interner)?;
    Ok(reference.clone())
}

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
/// Reduction cost for `erlang:process_info/2`.
pub const PROCESS_INFO_COST: u32 = 2;
/// Reduction cost for `erlang:process_info/1` (all-keys form -- more expensive).
pub const PROCESS_INFO_1_COST: u32 = 4;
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

/// Walk a proper list `Term` and collect its elements into a `Vec<Term>`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn collect_list(t: &Term) -> Vec<Term> {
    let mut result = Vec::new();
    let mut current = t;
    loop {
        match current.view() {
            ReprView::Nil => break,
            ReprView::Cons(cell_h, cell_t) => {
                result.push(cell_h.clone());
                current = cell_t;
            }
            _ => break,
        }
    }
    result
}

/// Intern an atom from a static byte string using a `OnceLock` cache.
///
/// Skips the per-init `AtomTable` allocation dance that the original
/// shape used (interning into a throwaway `AtomTable::default()` then
/// dropping it). `AtomIndex` equality is on the canonical
/// `erly_symbols::Atom`, not on the packed table index, so a synthetic
/// pack with `(index=0, generation=0)` is interchangeable with one
/// produced by a real intern -- the comparison still resolves to
/// canonical-atom equality (see `dreamvm-term::atom_index::PartialEq`).
macro_rules! cached_atom {
    ($name:expr) => {{
        use dreamvm_term::{AtomIndex, Term};
        use std::sync::OnceLock;
        static IDX: OnceLock<AtomIndex> = OnceLock::new();
        let idx = IDX.get_or_init(|| {
            let atom = erly_symbols::Atom::from_utf8($name.as_bytes())
                .expect(concat!($name, " is a valid atom"));
            AtomIndex::pack(atom, 0, 0)
        });
        Term::atom_indexed(idx.clone())
    }};
}

// ---------------------------------------------------------------------------
// erlang:self/0
// ---------------------------------------------------------------------------

/// `erlang:self/0` returns the calling process's canonical PID.
///
/// OTP source: `erts/emulator/beam/bif.c` `self_0` returns
/// `BIF_P->common.id`.
#[cfg(feature = "term-heap-kernel-migration")]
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
#[cfg(feature = "term-heap-kernel-migration")]
#[bif(module = "erlang", name = "system_info", arity = 1, cost = 1, wants_process = true)]
fn bif_system_info_selected<'call>(
    caller: &Pid,
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    process: &mut ProcessBifContext<'_>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    use dreamvm_process::process_bif::{SelectedSystemInfoQuery as Query, SelectedCpuTopologyQuery as Cpu};
    use dreamvm_process::process_bif::SelectedSystemInfoIdentityQuery as Identity;
    use dreamvm_process::process_bif::SelectedSystemInfoHostQuery as Host;
    use dreamvm_process::process_bif::SelectedSystemInfoVmQuery as Vm;
    if process.current_pid() != Some(caller) {
        return selected_process_observation_raise(call, ExceptionSpec::RustPanic);
    }
    if let Some(outcome) = crate::allocator::selected(call, args, process) {
        return outcome;
    }
    let query = match args.with_term_ref(0, |value| value.as_atom()) {
        Ok(Ok(Some(key))) => match key.as_str() {
            "otp_release" => Query::Identity(Identity::OtpRelease),
            "system_version" => Query::Identity(Identity::SystemVersion),
            "version" => Query::Identity(Identity::ErtsVersion),
            "driver_version" => Query::Identity(Identity::DriverVersion),
            "nif_version" => Query::Identity(Identity::NifVersion),
            "machine" => Query::Identity(Identity::Machine),
            "wordsize" => Query::Identity(Identity::InternalWordSize),
            "logical_processors" => Query::Host(Host::LogicalProcessors),
            "logical_processors_available" | "logical_processors_online" => Query::Host(Host::AvailableProcessors),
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
            "scheduler_bind_type" => Query::Vm(Vm::SchedulerBindType),
            "scheduler_bindings" => Query::Vm(Vm::SchedulerBindings),
            "context_reductions" => Query::Vm(Vm::ContextReductions),
            "scheduler_id" => Query::Vm(Vm::SchedulerId),
            "ets_count" | "ets_limit" => {
                use dreamvm_process::process_bif::SelectedEtsSystemInfoQuery as Ets;
                let query = if key.as_str() == "ets_count" { Ets::Count } else { Ets::Limit };
                let value = match process.ets_system_info(query) {
                    Ok(value) => value,
                    Err(error) => return selected_process_observation_raise(call, error),
                };
                Query::Vm(if key.as_str() == "ets_count" { Vm::EtsCount(value) } else { Vm::EtsLimit(value) })
            }
            "ets_always_compress" => Query::Vm(Vm::EtsAlwaysCompress),
            "port_count" => Query::Vm(Vm::PortCount),
            "port_limit" => Query::Vm(Vm::PortLimit),
            "process_count" => Query::Vm(Vm::ProcessCount),
            "process_limit" => Query::Vm(Vm::ProcessLimit),
            "atom_count" => Query::Vm(Vm::AtomCount),
            "atom_limit" => Query::Vm(Vm::AtomLimit),
            "schedulers" | "run_queues" => Query::Vm(Vm::Schedulers),
            "schedulers_online" => Query::Vm(Vm::SchedulersOnline),
            "dirty_cpu_schedulers" => Query::Vm(Vm::DirtyCpuSchedulers),
            "dirty_cpu_schedulers_online" => Query::Vm(Vm::DirtyCpuSchedulersOnline),
            "garbage_collection" => Query::Vm(Vm::GarbageCollection),
            "fullsweep_after" => Query::Vm(Vm::FullSweepAfter),
            "min_heap_size" => Query::Vm(Vm::MinHeapSize),
            "min_bin_vheap_size" => Query::Vm(Vm::MinBinVHeapSize),
            "max_heap_size" => Query::Vm(Vm::MaxHeapSize),
            "wordsize_internal" | "wordsize_external" => return selected_process_observation_raise(call, ExceptionSpec::Badarg),
            "build_type" => Query::BuildType,
            "emu_type" => Query::EmulatorType,
            "emu_flavor" => Query::EmulatorFlavor,
            "debug_compiled" => Query::DebugCompiled,
            "lock_checking" => Query::LockChecking,
            "cpu_topology" => Query::CpuTopology(Cpu::Used),
            "defined_cpu_topology" | "cpu_topology_used" | "cpu_topology_detected" | "cpu_topology_defined" => {
                return selected_process_observation_raise(call, ExceptionSpec::Badarg);
            }
            // The generic and VM-owned reader is unfinished. This producer is
            // extended in place when that authority is closed; no raw fallback.
            _ => return selected_process_observation_raise(call, ExceptionSpec::RustPanic),
        },
        Ok(Ok(None)) => {
            let parsed = args.with_term_ref(0, |value| {
                let Some(arity) = value.tuple_arity()? else { return Ok::<_, dreamvm_term::RegionSetTermProjectionRejection>(Err(ExceptionSpec::Badarg)); };
                if arity == 0 { return Ok(Err(ExceptionSpec::Badarg)); }
                let head = value.with_tuple_element(0, |head| head.as_atom())?;
                if matches!(head, Some(Ok(Some(ref atom))) if atom.as_str() == "wordsize") {
                    if arity != 2 { return Ok(Err(ExceptionSpec::Badarg)); }
                    return Ok(match value.with_tuple_element(1, |selector| selector.as_atom())? {
                        Some(Ok(Some(atom))) if atom.as_str() == "internal" => Ok(Query::Identity(Identity::InternalWordSize)),
                        Some(Ok(Some(atom))) if atom.as_str() == "external" => Ok(Query::Identity(Identity::ExternalWordSize)),
                        Some(Ok(_)) => Err(ExceptionSpec::Badarg),
                        _ => Err(ExceptionSpec::RustPanic),
                    });
                }
                if !matches!(head, Some(Ok(Some(ref atom))) if atom.as_str() == "cpu_topology") {
                    return Ok(Err(ExceptionSpec::RustPanic));
                }
                if arity != 2 { return Ok(Err(ExceptionSpec::Badarg)); }
                let selector = value.with_tuple_element(1, |selector| selector.as_atom())?;
                Ok(match selector {
                    Some(Ok(Some(atom))) => match atom.as_str() {
                        "used" => Ok(Query::CpuTopology(Cpu::Used)),
                        "detected" => Ok(Query::CpuTopology(Cpu::Detected)),
                        "defined" => Ok(Query::CpuTopology(Cpu::Defined)),
                        _ => Err(ExceptionSpec::Badarg),
                    },
                    Some(Ok(None)) => Err(ExceptionSpec::Badarg),
                    _ => Err(ExceptionSpec::RustPanic),
                })
            });
            match parsed {
                Ok(Ok(Ok(query))) => query,
                Ok(Ok(Err(exception))) => return selected_process_observation_raise(call, exception),
                _ => return selected_process_observation_raise(call, ExceptionSpec::RustPanic),
            }
        }
        _ => return selected_process_observation_raise(call, ExceptionSpec::RustPanic),
    };
    let outcome = call.return_atom(args, Atom::known("ok")).unwrap_or_else(|_| {
        selected_process_observation_raise(call, ExceptionSpec::SystemLimit)
    });
    if matches!(&outcome, dreamvm_bif_traits::NativeOutcome::Return(_)) {
        process.select_system_info(query)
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
/// include work folded at completed scheduling boundaries.
/// The current VM's existing accounting owners supply both observations.
/// Terminal, file, and modern socket NIF traffic bypasses port accounting,
/// matching OTP 29's `io.c` and `erl_bif_info.c::statistics_1`.
#[cfg(feature = "term-heap-kernel-migration")]
#[bif(module = "erlang", name = "statistics", arity = 1, cost = 1, wants_process = true)]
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
            // These valid queries still require their selected owner joins.
            "runtime" | "exact_reductions"
            | "context_switches" | "run_queue" | "run_queue_lengths"
            | "run_queue_lengths_all" | "active_tasks" | "active_tasks_all"
            | "total_run_queue_lengths" | "total_active_tasks" | "run_queues"
            | "scheduler_wall_time" | "scheduler_wall_time_all"
            | "microstate_accounting" => {
                return selected_process_observation_raise(call, ExceptionSpec::RustPanic);
            }
            _ => return selected_process_observation_raise(call, ExceptionSpec::Badarg),
        },
        Ok(Ok(None)) => return selected_process_observation_raise(call, ExceptionSpec::Badarg),
        _ => return selected_process_observation_raise(call, ExceptionSpec::RustPanic),
    };
    let outcome = call.return_atom(args, Atom::known("ok")).unwrap_or_else(|rejection| {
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
        process.select_statistics(query)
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
#[cfg(feature = "term-heap-kernel-migration")]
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

#[cfg(feature = "term-heap-kernel-migration")]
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

#[cfg(feature = "term-heap-kernel-migration")]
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
        .text_identity_domain()
        .connected_node_entry(&node)
        .ok_or(ExceptionSpec::Badarg)?
        .creation;
    Ok(Some((node, creation)))
}

#[cfg(feature = "term-heap-kernel-migration")]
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
        if invalid || !matches!(visit, TermRefListVisit::Proper { .. }) {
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

#[cfg(feature = "term-heap-kernel-migration")]
fn text_decimal(bytes: &[u8]) -> Option<u64> {
    if bytes.is_empty() || !bytes.iter().all(u8::is_ascii_digit) {
        return None;
    }
    Some(bytes.iter().fold(0u64, |value, byte| {
        value.wrapping_mul(10).wrapping_add(u64::from(byte - b'0'))
    }))
}

#[cfg(feature = "term-heap-kernel-migration")]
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

#[cfg(feature = "term-heap-kernel-migration")]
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
        let mut numbers = Vec::new();
        numbers
            .try_reserve_exact(6)
            .map_err(|_| ExceptionSpec::SystemLimit)?;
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
    let domain = process.text_identity_domain();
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
#[cfg(feature = "term-heap-kernel-migration")]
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
#[cfg(feature = "term-heap-kernel-migration")]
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
#[cfg(feature = "term-heap-kernel-migration")]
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
#[cfg(feature = "term-heap-kernel-migration")]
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
#[cfg(feature = "term-heap-kernel-migration")]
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
#[cfg(feature = "term-heap-kernel-migration")]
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
// transaction as the send opcode. There is no owning-Term callback route.

// ---------------------------------------------------------------------------
// Chain B trace helper: emit spawn event
// ---------------------------------------------------------------------------

/// Emit `{trace, ParentPid, spawn, ChildPid, {M, F, Args}}` if the parent
/// has `TRACE_PROCS` set, and -- when `link` -- the paired
/// `{trace, ParentPid, link, ChildPid}` event right after.
///
/// Called after the child PID has been allocated and recorded in the table.
///
/// OTP: `erl_process.c:12885-12887` (the `F_TRACE_PROCS` parent branch of
/// `erl_create_process`): `trace_proc_spawn(parent, am_spawn, ...)` then, when
/// `SPO_LINK`, `trace_proc(parent, ..., am_link, child)`. The `spawn` event
/// precedes the `link` event.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn maybe_emit_spawn_trace(
    table: &mut dreamvm_process::ResidentOps<'_>,
    parent: &Pid,
    child: &Pid,
    module: &Term,
    function: &Term,
    args: Term,
    link: bool,
) {
    use crate::trace::{emit_proc_event, emit_spawn_event, process_trace_pair};
    use dreamvm_trace::flags::TRACE_PROCS;

    let (tf, tracer) = process_trace_pair(table, parent);
    if tf & TRACE_PROCS == 0 {
        return;
    }
    let Some(tracer_pid) = tracer else { return };

    let mod_name = match module.view() {
        ReprView::Atom(a) => a.atom().as_str().to_string(),
        _ => return,
    };
    let fun_name = match function.view() {
        ReprView::Atom(a) => a.atom().as_str().to_string(),
        _ => return,
    };
    emit_spawn_event(
        table,
        parent,
        &tracer_pid,
        child,
        &mod_name,
        &fun_name,
        args,
    );

    // A linked spawn delivers `link` on the parent, paired right after `spawn`
    // (OTP `erl_process.c:12887`, the `SPO_LINK` arm).
    if link {
        emit_proc_event(table, parent, &tracer_pid, "link", Term::pid(child.clone()));
    }
}

/// Emit the child-side `{trace, ChildPid, spawned, ParentPid, {M, F, Args}}`
/// event (and, when `link`, the `{trace, ChildPid, getting_linked, ParentPid}`
/// event) if the CHILD now carries `TRACE_PROCS` -- i.e. it inherited tracing
/// from a `set_on_spawn` / `set_on_first_spawn` parent.
///
/// Must be called AFTER [`inherit_spawn_trace`] (so the child's flags + tracer
/// are set) and AFTER [`maybe_emit_spawn_trace`] (so the parent's `spawn` /
/// `link` events precede the child's `spawned` / `getting_linked`, matching the
/// OTP ordering in `erl_create_process`).
///
/// OTP: `erl_process.c:12889-12901` -- the `ERTS_IS_P_TRACED_FL(p,
/// F_TRACE_PROCS)` branch emits `trace_proc_spawn(p, am_spawned, parent_id, ...)`
/// then, when linked, `trace_proc(p, ..., am_getting_linked, parent_id)`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn maybe_emit_spawned_trace(
    table: &mut dreamvm_process::ResidentOps<'_>,
    parent: &Pid,
    child: &Pid,
    module: &Term,
    function: &Term,
    args: Term,
    link: bool,
) {
    use crate::trace::{emit_proc_event, emit_spawned_event, process_trace_pair};
    use dreamvm_trace::flags::TRACE_PROCS;

    let (tf, tracer) = process_trace_pair(table, child);
    if tf & TRACE_PROCS == 0 {
        return;
    }
    let Some(tracer_pid) = tracer else { return };

    let mod_name = match module.view() {
        ReprView::Atom(a) => a.atom().as_str().to_string(),
        _ => return,
    };
    let fun_name = match function.view() {
        ReprView::Atom(a) => a.atom().as_str().to_string(),
        _ => return,
    };
    emit_spawned_event(
        table,
        child,
        &tracer_pid,
        parent,
        &mod_name,
        &fun_name,
        args,
    );

    // A linked spawn also delivers `getting_linked` on the child (paired with
    // the parent's `link`). OTP: `trace_proc(p, ..., am_getting_linked,
    // parent_id)` in the same branch.
    if link {
        emit_proc_event(
            table,
            child,
            &tracer_pid,
            "getting_linked",
            Term::pid(parent.clone()),
        );
    }
}

/// Propagate `set_on_spawn` / `set_on_first_spawn` (and, when `link`, the
/// `set_on_link` / `set_on_first_link`) trace flags + tracer from a parent to a
/// freshly-spawned child.
///
/// When a parent is traced with `F_TRACE_SOS`/`SOS1` (or `SOL`/`SOL1` and the
/// spawn links), the child inherits the parent's `TRACEE_FLAGS` subset of trace
/// flags and the parent's tracer. The `*_first_*` variants are one-shot: after
/// the first inheriting spawn/link, `SOS1|SOS` (resp. `SOL1|SOL`) clear on BOTH
/// the child (so it does not re-propagate) and the parent (so only the first
/// child inherits).
///
/// DREAM stores effective trace flags + tracer once on the PCB (the union the
/// session-resolution layer reads at emit time), so this is a single-ref port
/// of OTP's per-`ErtsTracerRef` loop.
///
/// OTP source: `erl_process.c:12684-12718` (`erl_create_process`) -- the
/// `ERTS_IS_P_TRACED_FL(parent, F_TRACE_SOS|F_TRACE_SOS1) || (SPO_LINK && ...)`
/// gate, `c_ref->flags = p_ref->flags & TRACEE_FLAGS`, the tracer copy, and the
/// `SOS1`/`SOL1` self-clearing on both child and parent. For the link path the
/// same shape lives in `erl_proc_sig_queue.c:602-669` (`sig_enqueue_trace`).
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn inherit_spawn_trace(
    table: &mut dreamvm_process::ResidentOps<'_>,
    parent: &Pid,
    child: &Pid,
    link: bool,
) {
    use dreamvm_trace::flags::{TRACE_SOL, TRACE_SOL1, TRACE_SOS, TRACE_SOS1, TRACEE_FLAGS};

    let (parent_flags, parent_tracer) = crate::trace::process_trace_pair(table, parent);
    if parent_flags == 0 {
        return;
    }

    let sos = parent_flags & (TRACE_SOS | TRACE_SOS1) != 0;
    let sol = link && parent_flags & (TRACE_SOL | TRACE_SOL1) != 0;
    if !sos && !sol {
        return;
    }

    // The child inherits the tracee subset of the parent's flags + the tracer.
    // OTP: `c_ref->flags = p_ref->flags & TRACEE_FLAGS`.
    let mut child_flags = parent_flags & TRACEE_FLAGS;

    // One-shot clearing for the `*_first_*` variants: the inheriting spawn/link
    // is the last one, so SOS1|SOS (resp. SOL1|SOL) clear on both sides.
    let mut parent_clear = 0u32;
    if parent_flags & TRACE_SOS1 != 0 {
        child_flags &= !(TRACE_SOS1 | TRACE_SOS);
        parent_clear |= TRACE_SOS1 | TRACE_SOS;
    }
    if sol && parent_flags & TRACE_SOL1 != 0 {
        child_flags &= !(TRACE_SOL1 | TRACE_SOL);
        parent_clear |= TRACE_SOL1 | TRACE_SOL;
    }

    table.inherit_process_trace(child, child_flags, parent_tracer, parent, parent_clear);
}

// ---------------------------------------------------------------------------
// erts_internal:is_system_process/1
// ---------------------------------------------------------------------------

/// Query the target owner's immutable system-process classification.
///
/// Dead and stale local PIDs return false. Foreign PIDs and non-PIDs raise
/// badarg, matching OTP `erl_bif_info.c::erts_internal_is_system_process_1`.
#[cfg(feature = "term-heap-kernel-migration")]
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

#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Clone, Copy)]
enum SelectedSpawnParseFailure {
    Badarg,
    SystemLimit,
    Invariant,
}

#[cfg(feature = "term-heap-kernel-migration")]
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

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_spawn_list_end(end: TermRefListVisit) -> Result<usize, SelectedSpawnParseFailure> {
    match end {
        TermRefListVisit::Proper { elements } => Ok(elements),
        TermRefListVisit::Improper { .. }
        | TermRefListVisit::Stopped { .. }
        | TermRefListVisit::Limit { .. }
        | TermRefListVisit::Cycle { .. } => Err(SelectedSpawnParseFailure::Badarg),
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_spawn_atom(value: TermRef<'_>) -> Result<Option<Atom>, SelectedSpawnParseFailure> {
    value.as_atom().map_err(selected_spawn_projection_failure)
}

#[cfg(feature = "term-heap-kernel-migration")]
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

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_spawn_small_nonnegative(
    value: TermRef<'_>,
) -> Result<usize, SelectedSpawnParseFailure> {
    value
        .as_small()
        .and_then(|value| usize::try_from(value).ok())
        .ok_or(SelectedSpawnParseFailure::Badarg)
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_spawn_bool(value: TermRef<'_>) -> Result<bool, SelectedSpawnParseFailure> {
    match selected_spawn_atom(value)?.as_ref().map(Atom::as_str) {
        Some("true") => Ok(true),
        Some("false") => Ok(false),
        _ => Err(SelectedSpawnParseFailure::Badarg),
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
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

#[cfg(feature = "term-heap-kernel-migration")]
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

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_spawn_option(
    option: TermRef<'_>,
    option_index: usize,
    request: &mut dreamvm_process::SelectedLocalSpawnRequest,
) -> Result<(), SelectedSpawnParseFailure> {
    use dreamvm_process::SelectedLocalSpawnLink;

    if let Some(atom) = selected_spawn_atom(option)? {
        return match atom.as_str() {
            "link" => {
                // OTP's bare `link` sets SPO_LINK without clearing the
                // link_oflags installed by an earlier tuple-form option.
                request
                    .link
                    .get_or_insert(SelectedLocalSpawnLink { priority: false });
                Ok(())
            }
            "monitor" => {
                request.monitor = Some(dreamvm_process::SelectedLocalSpawnMonitor {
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
                    request.link = Some(SelectedLocalSpawnLink {
                        priority: selected_spawn_link_options(value)?,
                    });
                }
                "monitor" => {
                    request.monitor = Some(selected_spawn_monitor_options(value, option_index)?);
                }
                "priority" => {
                    let priority =
                        selected_spawn_atom(value)?.ok_or(SelectedSpawnParseFailure::Badarg)?;
                    request.opts.priority = Some(match priority.as_str() {
                        "max" => ProcessPriority::Max,
                        "high" => ProcessPriority::High,
                        "normal" => ProcessPriority::Normal,
                        "low" => ProcessPriority::Low,
                        _ => return Err(SelectedSpawnParseFailure::Badarg),
                    });
                }
                "min_heap_size" => {
                    request.opts.min_heap_size = Some(selected_spawn_small_nonnegative(value)?);
                }
                "min_bin_vheap_size" => {
                    request.opts.min_bin_vheap_size =
                        Some(selected_spawn_small_nonnegative(value)?);
                }
                "fullsweep_after" => {
                    request.opts.fullsweep_after =
                        Some((selected_spawn_small_nonnegative(value)? as u16) as u32);
                }
                "max_heap_size" => {
                    let parsed = selected_max_heap_size(value).map_err(|error| match error {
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
                    } = parsed
                    else {
                        unreachable!("the max-heap parser only returns max-heap plans")
                    };
                    request.opts.max_heap_size = size;
                    request.opts.max_heap_size_kill = kill;
                    request.opts.max_heap_size_error_logger = error_logger;
                    request.opts.max_heap_size_include_shared_binaries = include_shared_binaries;
                }
                "message_queue_data" => {
                    let atom =
                        selected_spawn_atom(value)?.ok_or(SelectedSpawnParseFailure::Badarg)?;
                    request.opts.message_queue_data_off_heap = Some(match atom.as_str() {
                        "off_heap" => true,
                        "on_heap" => false,
                        _ => return Err(SelectedSpawnParseFailure::Badarg),
                    });
                }
                "async_dist" => request.opts.async_dist = Some(selected_spawn_bool(value)?),
                "scheduler" => {
                    let scheduler = selected_spawn_small_nonnegative(value)?;
                    let total = crate::vm_registries::current_or_fallback()
                        .total_schedulers
                        .load(std::sync::atomic::Ordering::Acquire);
                    if scheduler > total {
                        return Err(SelectedSpawnParseFailure::Badarg);
                    }
                    request.scheduler = Some(scheduler);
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
#[cfg(feature = "term-heap-kernel-migration")]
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
#[cfg(feature = "term-heap-kernel-migration")]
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
#[cfg(feature = "term-heap-kernel-migration")]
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
#[cfg(feature = "term-heap-kernel-migration")]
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

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_spawn_mfa<'call>(
    caller: &Pid,
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    process: &mut ProcessBifContext<'_>,
    options_argument: Option<usize>,
    link: bool,
    system_process: bool,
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
        Ok(Ok(None)) => return selected_process_observation_raise(call, ExceptionSpec::Badarg),
        Ok(Err(failure)) => return selected_process_observation_raise(call, reject(failure)),
        Err(_) => return selected_process_observation_raise(call, ExceptionSpec::RustPanic),
    };
    let function = match args.with_term_ref(1, selected_spawn_atom) {
        Ok(Ok(Some(function))) => function,
        Ok(Ok(None)) => return selected_process_observation_raise(call, ExceptionSpec::Badarg),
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
    let mut request = dreamvm_process::SelectedLocalSpawnRequest {
        module,
        function,
        args_argument: 2,
        arity,
        system_process,
        opts: SpawnOpts::default(),
        scheduler: None,
        link: link.then_some(dreamvm_process::SelectedLocalSpawnLink { priority: false }),
        monitor: None,
    };
    if let Some(options_argument) = options_argument {
        let mut option_failure = None;
        let mut option_index = 0usize;
        let options = args.with_term_ref(options_argument, |options| {
            options.visit_list(usize::MAX, |item| match item {
                TermRefListItem::Element(option) => {
                    if let Err(failure) = selected_spawn_option(option, option_index, &mut request)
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
        if let Some(failure) = option_failure {
            return selected_process_observation_raise(call, reject(failure));
        }
        if let Err(failure) = selected_spawn_list_end(option_end) {
            return selected_process_observation_raise(call, reject(failure));
        }
    }
    if request.opts.max_heap_size.is_some_and(|maximum| {
        maximum > 0
            && maximum < process.effective_local_spawn_min_heap_size(request.opts.min_heap_size)
    }) {
        return selected_process_observation_raise(call, ExceptionSpec::Badarg);
    }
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
#[cfg(feature = "term-heap-kernel-migration")]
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
    let target = match args.with_term_ref(0, |target| target.with_pid(Clone::clone)) {
        Ok(Ok(Some(target))) => target,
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

    match process.process_liveness(&target) {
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

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_link_priority(args: BifArgs<'_>) -> Result<bool, ExceptionSpec> {
    let mut priority = false;
    let mut failure = None;
    let end = args.with_term_ref(1, |options| {
        options.visit_list(usize::MAX, |item| {
            let TermRefListItem::Element(option) = item else {
                failure = Some(ExceptionSpec::BadOption);
                return false;
            };
            match option.as_atom() {
                Ok(Some(atom)) if atom.as_str() == "priority" => priority = true,
                Ok(_) => {
                    failure = Some(ExceptionSpec::BadOption);
                    return false;
                }
                Err(error) => {
                    failure = Some(crate::arith::selected_projection_exception(error));
                    return false;
                }
            }
            true
        })
    }).map_err(crate::arith::selected_access_exception)?
        .map_err(crate::arith::selected_projection_exception)?;
    if let Some(failure) = failure { return Err(failure); }
    if !matches!(end, TermRefListVisit::Proper { .. }) {
        return Err(ExceptionSpec::BadOption);
    }
    Ok(priority)
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_relationship<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    process: &mut ProcessBifContext<'_>,
    options: bool,
    unlink: bool,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let priority = if options { selected_link_priority(args) } else { Ok(false) };
    let (target, priority) = match priority {
        Err(error) => (Err(error), false),
        Ok(priority) => {
            let target = args.with_term_ref(0, |value| value.with_pid(Clone::clone))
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
    process.select_relationship_attempt(target, priority, unlink)
        .expect("one relationship call retains one lexical decision");
    outcome
}

/// Link to a process with ordered target admission and OTP process tracing.
#[cfg(feature = "term-heap-kernel-migration")]
#[bif(module = "erlang", name = "link", arity = 1, cost = 2, wants_process = true)]
fn bif_link_1_selected<'call>(
    _caller: &Pid, call: &mut NativeCall<'call>, args: BifArgs<'call>,
    process: &mut ProcessBifContext<'_>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_relationship(call, args, process, false, false)
}

/// Link with OTP's priority option and exact `badopt` validation.
#[cfg(feature = "term-heap-kernel-migration")]
#[bif(module = "erlang", name = "link", arity = 2, cost = 2, wants_process = true)]
fn bif_link_2_selected<'call>(
    _caller: &Pid, call: &mut NativeCall<'call>, args: BifArgs<'call>,
    process: &mut ProcessBifContext<'_>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_relationship(call, args, process, true, false)
}

/// Begin an ordered unlink, retaining correlation until its acknowledgement.
#[cfg(feature = "term-heap-kernel-migration")]
#[bif(module = "erlang", name = "unlink", arity = 1, cost = 2, wants_process = true)]
fn bif_unlink_1_selected<'call>(
    _caller: &Pid, call: &mut NativeCall<'call>, args: BifArgs<'call>,
    process: &mut ProcessBifContext<'_>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_relationship(call, args, process, false, true)
}

// Direct exits deliberately do not advance or propagate the caller's
// sequential token. OTP send_exit_signal_bif passes NIL into the local signal
// and erts_dsig_send_exit2 constructs the untraced distribution control.
#[cfg(feature = "term-heap-kernel-migration")]
fn selected_exit_signal_options(args: BifArgs<'_>) -> Result<bool, ExceptionSpec> {
    let mut priority = false;
    let mut failure = None;
    let end = args.with_term_ref(2, |options| {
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
    }).map_err(crate::arith::selected_access_exception)?
        .map_err(crate::arith::selected_projection_exception)?;
    if let Some(failure) = failure {
        return Err(failure);
    }
    if !matches!(end, TermRefListVisit::Proper { .. }) {
        return Err(ExceptionSpec::BadOption);
    }
    Ok(priority)
}

#[cfg(feature = "term-heap-kernel-migration")]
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
        match value.class().map_err(crate::arith::selected_projection_exception)? {
            LexicalTermClass::Pid => value.with_pid(Clone::clone)
                .map_err(crate::arith::selected_projection_exception)?
                .map(Target::Pid).ok_or(ExceptionSpec::RustPanic),
            LexicalTermClass::Reference => value.with_ordinary_ref(Clone::clone)
                .map_err(crate::arith::selected_projection_exception)?
                .map_or(Ok(Target::Noop), |reference| Ok(Target::Alias(reference))),
            LexicalTermClass::Resource => Ok(Target::Noop),
            LexicalTermClass::Port => {
                let port = value.as_port().map_err(crate::arith::selected_projection_exception)?
                    .ok_or(ExceptionSpec::RustPanic)?;
                match process.classify_exit_port(&port) {
                    Some(true) => Ok(Target::Port(port)),
                    Some(false) => Ok(Target::Noop),
                    None => Err(ExceptionSpec::Badarg),
                }
            },
            _ => Err(ExceptionSpec::Badarg),
        }
    });
    let target = match target {
        Ok(Ok(target)) => target,
        Ok(Err(failure)) => return selected_process_observation_raise(call, failure),
        Err(failure) => return selected_process_observation_raise(call,
            crate::arith::selected_access_exception(failure)),
    };
    let outcome = match call.return_bool(args, true) {
        Ok(outcome) => outcome,
        Err(failure) => return selected_process_observation_install_failure(call, failure),
    };
    if matches!(&outcome, dreamvm_bif_traits::NativeOutcome::Return(_)) {
        process.select_exit_signal(target, exit2, priority)
            .expect("one successful direct exit stages one owner effect");
    }
    outcome
}

/// Send a direct exit, retaining OTP's self-suicide behavior.
/// OTP source: bif.c::send_exit_signal_bif and exit_2.
#[cfg(feature = "term-heap-kernel-migration")]
#[bif(module = "erlang", name = "exit", arity = 2, cost = 1, wants_process = true)]
fn bif_exit_2_selected<'call>(caller: &Pid, call: &mut NativeCall<'call>, args: BifArgs<'call>, process: &mut ProcessBifContext<'_>) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_exit_signal(caller, call, args, process, true, false)
}

/// Send a direct exit with priority options validated before the target.
#[cfg(feature = "term-heap-kernel-migration")]
#[bif(module = "erlang", name = "exit", arity = 3, cost = 1, wants_process = true)]
fn bif_exit_3_selected<'call>(caller: &Pid, call: &mut NativeCall<'call>, args: BifArgs<'call>, process: &mut ProcessBifContext<'_>) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_exit_signal(caller, call, args, process, true, true)
}

/// Send a direct exit without exit/2's self-suicide behavior.
#[cfg(feature = "term-heap-kernel-migration")]
#[bif(module = "erlang", name = "exit_signal", arity = 2, cost = 1, wants_process = true)]
fn bif_exit_signal_2_selected<'call>(caller: &Pid, call: &mut NativeCall<'call>, args: BifArgs<'call>, process: &mut ProcessBifContext<'_>) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_exit_signal(caller, call, args, process, false, false)
}

/// Send a direct exit without self-suicide, with validated priority options.
#[cfg(feature = "term-heap-kernel-migration")]
#[bif(module = "erlang", name = "exit_signal", arity = 3, cost = 1, wants_process = true)]
fn bif_exit_signal_3_selected<'call>(caller: &Pid, call: &mut NativeCall<'call>, args: BifArgs<'call>, process: &mut ProcessBifContext<'_>) -> dreamvm_bif_traits::NativeOutcome<'call> {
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
#[cfg(feature = "term-heap-kernel-migration")]
fn selected_monitor_target(
    target: TermRef<'_>,
    local_node: &Atom,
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
                node: local_node.clone(),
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

/// Lexical process-monitor producer. The scheduler commits the relation only
/// after the reference build and exact source roots have passed validation.
#[cfg(feature = "term-heap-kernel-migration")]
#[bif(
    module = "erlang",
    name = "monitor",
    arity = 2,
    cost = 3,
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
/// `badarg`. This selected producer implements process targets.
#[cfg(feature = "term-heap-kernel-migration")]
#[bif(module = "erlang", name = "monitor", arity = 3, cost = 3, wants_process = true)]
fn bif_monitor_3_selected<'call>(caller: &Pid, call: &mut NativeCall<'call>, args: BifArgs<'call>, process: &mut ProcessBifContext<'_>) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_monitor(caller, call, args, process, true)
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_monitor<'call>(caller: &Pid, call: &mut NativeCall<'call>, args: BifArgs<'call>, process: &mut ProcessBifContext<'_>, with_options: bool) -> dreamvm_bif_traits::NativeOutcome<'call> {
    if process.current_pid() != Some(caller) {
        return selected_process_observation_raise(call, ExceptionSpec::RustPanic);
    }
    let kind = match args.with_term_ref(0, |value| value.as_atom()) {
        Ok(Ok(Some(kind))) => kind,
        Ok(Ok(None)) => return selected_process_observation_raise(call, ExceptionSpec::Badarg),
        _ => return selected_process_observation_raise(call, ExceptionSpec::RustPanic),
    };
    let target = if kind.as_str() == "process" {
        match args.with_term_ref(1, |value| {
            selected_monitor_target(value, &process.local_node())
        }) {
            Ok(Ok(target)) => target,
            Ok(Err(exception)) => return selected_process_observation_raise(call, exception),
            Err(_) => return selected_process_observation_raise(call, ExceptionSpec::RustPanic),
        }
    } else if kind.as_str() == "time_offset" {
        // The selected runtime has no time-offset change or cancellation
        // authority yet. Never publish an untracked reference.
        return selected_process_observation_raise(call, ExceptionSpec::RustPanic);
    } else {
        return selected_process_observation_raise(call, ExceptionSpec::Badarg);
    };
    if let SelectedMonitorTarget::Name { node, .. } = &target
        && node.as_str() != "nonode@nohost"
        && process.local_node().as_str() == "nonode@nohost"
    {
        // OTP bif.c::monitor rejects the remote tuple on an unnamed node.
        return selected_process_observation_raise(call, ExceptionSpec::Badarg);
    }
    let options = if with_options {
        match args.with_term_ref(2, |value| selected_spawn_monitor_options(value, 0)) {
            Ok(Ok(options)) => dreamvm_process::process_bif::SelectedProcessMonitorOptions {
                priority: options.priority,
                alias: options.alias,
                tag_option_index: options.tag_path.map(|path| path.monitor_option_index),
            },
            Ok(Err(SelectedSpawnParseFailure::Badarg)) => return selected_process_observation_raise(call, ExceptionSpec::Badarg),
            Ok(Err(SelectedSpawnParseFailure::SystemLimit)) => return selected_process_observation_raise(call, ExceptionSpec::SystemLimit),
            _ => return selected_process_observation_raise(call, ExceptionSpec::RustPanic),
        }
    } else {
        dreamvm_process::process_bif::SelectedProcessMonitorOptions::default()
    };
    let reference = process.mint_monitor_reference();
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

/// Set up the cross-node `{Name, Node}` remote-monitor (the remote arm of
/// `monitor/2,3`): queue the outbound name-target `DOP_MONITOR_P`, record the
/// watcher-side typed `{Name, Node}` target in `monitors_out`, and auto-connect
/// the peer. No placeholder pid is manufactured for a registered name.
///
/// Shared by the `monitor/2,3` BIF and the native `Env::monitor_name` verb
/// (v0.8 C6), so a native process monitors a remote registered name through the
/// identical path a BEAM process does. The DOWN fold is ALREADY tier-shared: on
/// the target's exit (or `noconnection`) the router stages a `Signal::Down` into
/// the watcher's inbox, which a native process drains as a `{'DOWN', Ref,
/// process, {Name, Node}, Reason}` message -- no extra native wiring.
///
/// `mref` is the caller-minted correlation ref. First clears any monitor tag
/// stored under `mref` so a rejected setup leaks nothing.
///
/// OTP source: `erts/emulator/beam/bif.c` `monitor_2` -- the `is_external` /
/// `erts_monitor_dist` path with the watched term set to the registered name.
///
/// # Errors
///
/// Returns `Err` with a `badarg` [`Exception`] when the local node is not
/// distributed (OTP's tuple-form precheck in `bif.c`), or when `node_idx`'s
/// atom fails to parse as a [`NodeName`].
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub fn setup_remote_name_monitor(
    table: &mut dreamvm_process::ResidentOps<'_>,
    watcher: &Pid,
    name_idx: &dreamvm_term::AtomIndex,
    node_idx: &dreamvm_term::AtomIndex,
    mref: &Ref,
) -> Result<(), Exception> {
    // Distribution must be started. OTP's `bif.c::monitor` applies a dedicated
    // `tpl[2] != am_Noname && !erts_is_this_node_alive()` -> badarg precheck to
    // `{Name, RemoteNode}`. The `am_Noname` exemption never reaches here: on a
    // node that is not alive `nonode@nohost` IS `node()`, so the caller's
    // local-node test already routed it to the registry path. That check does
    // not apply to an external pid, which reaches `erts_dsig_prepare` and
    // resolves with noconnection instead. Without this tuple-form guard DREAM
    // would queue a `PendingDistMonitor` the absent daemon never flushes.
    if !crate::lifecycle::is_alive_override() {
        table.remove_monitor_tag(mref);
        return Err(Exception::badarg_no_interner());
    }
    // Cross-node name monitor: queue an outbound name-target `DOP_MONITOR_P` and
    // record the watcher-side bookkeeping. The queued carrier retains the
    // registered-name role directly; the process-local monitor map retains
    // that semantic object without fabricating a process pid.
    let node_atom = node_idx.atom().clone();
    let name_atom = name_idx.atom().clone();
    NodeName::parse(node_atom.as_str()).map_err(|_| Exception::badarg_no_interner())?;
    table.queue_dist_monitor(dreamvm_process::PendingDistMonitor {
        watcher: watcher.clone(),
        target: dreamvm_process::DistMonitorTarget::Name {
            node: node_atom.clone(),
            name: name_atom,
        },
        ref_: mref.clone(),
    });
    table.record_outgoing_monitor(
        watcher,
        mref.clone(),
        OutgoingMonitorTarget::Name {
            name: name_idx.clone(),
            node: node_idx.clone(),
            resolved_local_pid: None,
        },
    );
    // Auto-connect: monitoring `{Name, Node}` on a not-yet-connected node
    // TRIGGERS the connection in OTP (`erts_monitor` -> `erts_dsig_prepare`
    // initiates setup). DREAM's dist transport lives at layer 9, so enqueue the
    // dial for the daemon serve loop (it dials BEFORE flushing this
    // `PendingDistMonitor`, so the monitor rides a live link).
    if !crate::lifecycle::is_node_connected_bif(node_atom.as_str()) {
        crate::lifecycle::enqueue_auto_connect(node_atom.as_str());
    }
    Ok(())
}

/// Release protocol-owned routing state after a native mailbox await resolves.
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub fn cleanup_mailbox_await(
    caller: &Pid,
    spec: &dreamvm_error::MailboxAwait,
    table: &mut dreamvm_process::ResidentOps<'_>,
) {
    let dreamvm_error::MailboxAwaitCleanup::Monitor(cleanup) = &spec.cleanup else {
        return;
    };
    let alias = &cleanup.alias;
    let monitor = &cleanup.monitor;
    let target = &cleanup.target;
    if caller.local_parts(table.identity_domain()).is_none() {
        return;
    }
    if target.local_parts(table.identity_domain()).is_none() {
        if NodeName::parse(target.node_atom().as_str()).is_ok() {
            table.queue_dist_demonitor(dreamvm_process::PendingDistDemonitor {
                watcher: caller.clone(),
                target: dreamvm_process::DistMonitorTarget::Pid(target.clone()),
                ref_: monitor.clone(),
            });
        }
    } else {
        table.route_sibling_demonitor(target.clone(), monitor.clone());
    }
    table.demonitor(caller, target, &MonitorRef(monitor.clone()), true);
    if let Some(alias) = alias {
        table.remove_alias(alias);
    }
}

/// The `{alias, Mode}` sub-option of `erlang:monitor/3` (OTP 24+).
///
/// Mirrors OTP's `ERTS_ML_STATE_ALIAS_MASK` states (`erl_monitor_link.h:488-495`,
/// selected in `bif.c:718-732`). All three register the returned ref as an alias
/// in the node-global alias table; they differ only in WHEN the alias
/// deactivates:
///
/// - [`ExplicitUnalias`](AliasMode::ExplicitUnalias) (`ERTS_ML_STATE_ALIAS_UNALIAS`):
///   the alias stays active until an explicit `unalias/1`. On DOWN, OTP REPLACES
///   the monitor with a standalone `ERTS_MON_TYPE_ALIAS` monitor -- the alias
///   survives the DOWN (`erl_proc_sig_queue.c:6459-6474`).
/// - [`Demonitor`](AliasMode::Demonitor) (`ERTS_ML_STATE_ALIAS_DEMONITOR`): the
///   alias deactivates when the monitor fires its DOWN. This is what `gen:call/3`
///   mints (`gen.erl` `do_call/4`). On DOWN the monitor (and its alias) is
///   deleted (`erl_proc_sig_queue.c:6476-6483`).
/// - [`ReplyDemonitor`](AliasMode::ReplyDemonitor) (`ERTS_ML_STATE_ALIAS_ONCE`):
///   deactivates on the FIRST message delivered via the alias AND on DOWN, and
///   auto-removes the monitor at the same time. The DOWN-side deactivation is
///   identical to `Demonitor` and IS handled here; the delivery-side
///   once-deactivation + auto-demonitor is handled at receiver-side
///   alias-message conversion in `dreamvm-interp`, keyed by the persisted
///   [`dreamvm_process::AliasMonitorMode`].
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[cfg(not(feature = "term-heap-kernel-migration"))]
enum AliasMode {
    ExplicitUnalias,
    Demonitor,
    ReplyDemonitor,
}

/// Parsed monitor options.
#[cfg(not(feature = "term-heap-kernel-migration"))]
struct MonitorOpts {
    /// The `{alias, Mode}` sub-option, if present (OTP 24+). `Some(mode)` -> the
    /// returned ref is registered as an alias; `mode` controls deactivation.
    alias: Option<AliasMode>,
    /// The `{tag, T}` custom DOWN tag, if given (OTP 24+). `None` -> default
    /// `'DOWN'`. Any term is accepted as the tag.
    tag: Option<Term>,
    /// `true` if the `priority` bare-atom option was present (EEP-76). Marks the
    /// monitor so its DOWN is delivered priority (ahead of ordinary messages).
    priority: bool,
}

/// Parse retained legacy spawn-request monitor options.
///
/// Selected public monitor calls use the lexical parser shared with spawn.
/// This owning-term parser remains for the raw spawn-request consumer.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn parse_monitor_opts(opts: &Term) -> Result<MonitorOpts, Exception> {
    if let Some(result) = parse_monitor_opts_alias_demonitor(opts) {
        return Ok(result);
    }

    let mut result = MonitorOpts {
        alias: None,
        tag: None,
        priority: false,
    };
    let mut cur = opts;
    loop {
        match cur.view() {
            ReprView::Nil => break,
            ReprView::Cons(cell_h, cell_t) => {
                match cell_h.view() {
                    // Bare atom options.
                    ReprView::Atom(_) if is_atom_named(cell_h, "priority") => {
                        // EEP-76: mark the monitor so its DOWN delivers priority
                        // (ahead of ordinary messages). OTP `ERTS_ML_FLG_PRIO_ML`
                        // (`bif.c::erts_monitor_opts`).
                        result.priority = true;
                    }
                    // Tuple options: {Key, Val}.
                    ReprView::Tuple(elems) if elems.len() == 2 => {
                        if is_atom_named(&elems[0], "alias") {
                            // {alias, Mode}: retain the mode so the DOWN drain can
                            // deactivate a demonitor-class alias (OTP `bif.c:718-732`
                            // selects the ERTS_ML_STATE_ALIAS_MASK state). An
                            // unrecognised Mode is badarg, matching OTP's default arm.
                            result.alias = Some(if is_atom_named(&elems[1], "demonitor") {
                                AliasMode::Demonitor
                            } else if is_atom_named(&elems[1], "reply_demonitor") {
                                AliasMode::ReplyDemonitor
                            } else if is_atom_named(&elems[1], "explicit_unalias") {
                                AliasMode::ExplicitUnalias
                            } else {
                                return Err(Exception::badarg_no_interner());
                            });
                        } else if is_atom_named(&elems[0], "tag") {
                            // {tag, T}: customise the monitor's DOWN tag (OTP 24+).
                            // Any term is a valid tag; the last one wins (OTP keeps
                            // the final {tag,_} in the option list).
                            result.tag = Some(elems[1].clone());
                        } else {
                            return Err(Exception::badarg_no_interner());
                        }
                    }
                    _ => return Err(Exception::badarg_no_interner()),
                }
                cur = cell_t;
            }
            _ => return Err(Exception::badarg_no_interner()),
        }
    }
    Ok(result)
}

#[inline]
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn parse_monitor_opts_alias_demonitor(opts: &Term) -> Option<MonitorOpts> {
    let ReprView::Cons(cell_h, cell_t) = opts.view() else {
        return None;
    };
    if !matches!(cell_t.view(), ReprView::Nil) {
        return None;
    }

    let ReprView::Tuple(elems) = cell_h.view() else {
        return None;
    };
    if elems.len() != 2
        || !is_atom_named(&elems[0], "alias")
        || !is_atom_named(&elems[1], "demonitor")
    {
        return None;
    }

    Some(MonitorOpts {
        alias: Some(AliasMode::Demonitor),
        tag: None,
        priority: false,
    })
}

// ---------------------------------------------------------------------------
// erlang:demonitor/1
// ---------------------------------------------------------------------------

#[cfg(feature = "term-heap-kernel-migration")]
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

#[cfg(feature = "term-heap-kernel-migration")]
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
    if invalid || !matches!(visited, TermRefListVisit::Proper { .. }) {
        return Err(ExceptionSpec::Badarg);
    }
    Ok((flush, info))
}

#[cfg(feature = "term-heap-kernel-migration")]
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
#[cfg(feature = "term-heap-kernel-migration")]
#[bif(
    module = "erlang",
    name = "demonitor",
    arity = 1,
    cost = 2,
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
#[cfg(feature = "term-heap-kernel-migration")]
#[bif(
    module = "erlang",
    name = "demonitor",
    arity = 2,
    cost = 2,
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

#[cfg(feature = "term-heap-kernel-migration")]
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
    if invalid || !matches!(visited, TermRefListVisit::Proper { .. }) {
        return Err(ExceptionSpec::BadOption);
    }
    Ok(passive)
}

#[cfg(feature = "term-heap-kernel-migration")]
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
#[cfg(feature = "term-heap-kernel-migration")]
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
#[cfg(feature = "term-heap-kernel-migration")]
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

/// `erts_internal:flush_monitor_messages(Ref, Multi, Reply) -> Reply | Default`.
///
/// Drains `{'DOWN', Ref, _, _, _}`-shaped messages from the calling process's
/// mailbox.  Called by `erlang:demonitor/2` when the `[flush]` option is set
/// and the monitor has already triggered (or may have triggered) -- the DOWN
/// message may already be queued before `demonitor` had a chance to cancel it.
///
/// Arguments:
/// - `Ref`   -- the monitor reference to flush.
/// - `Multi` -- `false` means drain at most one match; any other value means
///              drain all matches (the recursive-receive loop from OTP).
/// - `Reply` -- the term to return when at least one match was drained.
///
/// Returns `Reply` if one-or-more messages were drained; `Default` (`Reply` is
/// the third arg and there is no separate `Default` in the call -- the BIF
/// always returns the third arg regardless of whether anything was flushed,
/// which is why the spec says `-> term()` and callers ignore the return value
/// except for testing purposes).  The name "Reply" in the OTP spec is the
/// return value when a DOWN was found; the caller (erlang:demonitor) does not
/// inspect the return of flush_monitor_messages at all -- it only cares that
/// the mailbox is drained.
///
/// BEAM-faithful: scans from the save pointer (matching OTP's
/// `receive ... after 0 ->` semantics which also start from the save pointer).
///
/// OTP source: `erts/preloaded/src/erts_internal.erl:523`
/// (`flush_monitor_messages/3`).
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[bif(
    module = "erts_internal",
    name = "flush_monitor_messages",
    arity = 3,
    cost = 2,
    wants_process = true
)]
fn bif_erts_internal_flush_monitor_messages(
    caller: &Pid,
    mref_term: Term,
    multi: Term,
    reply: Term,
    table: &mut dreamvm_process::ResidentOps<'_>,
) -> Result<Term, Exception> {
    // Validate the ref argument.
    let target_ref = match mref_term.view() {
        ReprView::Ref(r) => r.clone(),
        _ => return Err(Exception::badarg_no_interner()),
    };

    // Parse Multi: the atom `false` means drain at most one message;
    // everything else (including `true`) means drain all matches.
    let drain_all = !is_atom_named(&multi, "false");

    let caller_erl = local_pid_key(caller, table)?;
    table.flush_monitor_messages(&caller_erl, &target_ref, drain_all);

    Ok(reply)
}

// ---------------------------------------------------------------------------
// erlang:process_flag/2
// ---------------------------------------------------------------------------

#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Clone, Copy)]
enum SelectedProcessFlagParseFailure {
    Badarg,
    BadOption,
    SystemLimit,
    Invariant,
}

#[cfg(feature = "term-heap-kernel-migration")]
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

#[cfg(feature = "term-heap-kernel-migration")]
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

#[cfg(feature = "term-heap-kernel-migration")]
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

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_process_flag_nonnegative(
    value: TermRef<'_>,
) -> Result<usize, SelectedProcessFlagParseFailure> {
    value
        .as_small()
        .and_then(|value| usize::try_from(value).ok())
        .ok_or(SelectedProcessFlagParseFailure::Badarg)
}

#[cfg(feature = "term-heap-kernel-migration")]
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

#[cfg(feature = "term-heap-kernel-migration")]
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

#[cfg(feature = "term-heap-kernel-migration")]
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

#[cfg(feature = "term-heap-kernel-migration")]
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
#[cfg(feature = "term-heap-kernel-migration")]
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

#[cfg(feature = "term-heap-kernel-migration")]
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
        | "priority_messages" => SelectedIntrospectRequest::OwnerLayer6 {
            request_argument: 1,
        },
        _ => return None,
    })
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_process_info_key_is_valid(key: TermRef<'_>) -> Result<bool, ()> {
    if let Some(atom) = key.as_atom().map_err(|_| ())? {
        return Ok(selected_process_info_atom_request(&atom).is_some());
    }
    if key.tuple_arity().map_err(|_| ())? != Some(2) {
        return Ok(false);
    }
    key.with_tuple_element(0, |tag| {
        tag.as_atom()
            .map(|tag| tag.is_some_and(|tag| tag.as_str() == "dictionary"))
            .map_err(|_| ())
    })
    .map_err(|_| ())?
    .ok_or(())?
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_process_info_request(args: BifArgs<'_>) -> Result<SelectedIntrospectRequest, ()> {
    args.with_term_ref(1, |key| {
        if let Some(atom) = key.as_atom().map_err(|_| ())? {
            return selected_process_info_atom_request(&atom).ok_or(());
        }
        if key.tuple_arity().map_err(|_| ())? == Some(2) {
            let dictionary = key
                .with_tuple_element(0, |tag| tag.as_atom())
                .map_err(|_| ())?
                .ok_or(())?
                .map_err(|_| ())?
                .is_some_and(|tag| tag.as_str() == "dictionary");
            return dictionary
                .then_some(SelectedIntrospectRequest::DictionaryKey {
                    request_argument: 1,
                    tuple_element: 1,
                })
                .ok_or(());
        }

        let mut valid = true;
        let mut projection_failed = false;
        let visit = key
            .visit_list(usize::MAX, |item| match item {
                TermRefListItem::Element(item) => match selected_process_info_key_is_valid(item) {
                    Ok(true) => true,
                    Ok(false) => {
                        valid = false;
                        false
                    }
                    Err(()) => {
                        projection_failed = true;
                        false
                    }
                },
                TermRefListItem::ImproperTail(_) => {
                    valid = false;
                    false
                }
            })
            .map_err(|_| ())?;
        if projection_failed || !valid || !matches!(visit, TermRefListVisit::Proper { .. }) {
            return Err(());
        }
        Ok(SelectedIntrospectRequest::KeyList {
            request_argument: 1,
        })
    })
    .map_err(|_| ())?
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_process_info_trap<'call>(
    wait: dreamvm_resources::ResidentIntrospectReplyWait,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    dreamvm_bif_traits::NativeOutcome::TrapFuture(Box::pin(async move {
        match wait.await {
            dreamvm_resources::ResidentIntrospectResult::Undefined => {
                dreamvm_error::TrapCompletion::Resume(dreamvm_error::resume::return_build(
                    |builder| {
                        let value = builder.atom(Atom::known("undefined"))?;
                        builder.select_result(value)
                    },
                ))
            }
            dreamvm_resources::ResidentIntrospectResult::TraceInfo(_) => {
                panic!("a process-info request receives only its own result purpose")
            }
            dreamvm_resources::ResidentIntrospectResult::Term(value) => {
                dreamvm_error::TrapCompletion::Resume(dreamvm_error::resume::return_detached(value))
            }
        }
    }))
}

/// `erlang:process_info/2` reads one process-information item or an ordered list.
///
/// A single key returns `{Key, Value}`, except an absent registered name returns
/// `[]`. A proper key list preserves order and duplicates, wrapping every item
/// as `{Key, Value}`. `{dictionary, Key}` looks up one process-dictionary entry.
/// Dead local processes and stale local PIDs return `undefined`. Unsupported
/// keys, improper lists, non-PIDs, and PIDs from another node raise `badarg`.
/// Keys are validated before checking whether a local target still exists.
///
/// OTP source: `erts/emulator/beam/erl_bif_info.c::process_info_bif`.
#[cfg(feature = "term-heap-kernel-migration")]
#[bif(
    module = "erlang",
    name = "process_info",
    arity = 2,
    cost = 2,
    wants_process = true
)]
fn bif_process_info_selected<'call>(
    _caller: &Pid,
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    process: &mut ProcessBifContext<'_>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let target = match args.with_term_ref(0, |target| target.with_pid(Clone::clone)) {
        Ok(Ok(Some(target))) => target,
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
    let request = match selected_process_info_request(args) {
        Ok(request) => request,
        Err(()) => {
            return call
                .raise(ExceptionSpec::Badarg)
                .expect("a rejected process-info key leaves the exception terminal available");
        }
    };
    if !process.is_local_node(&target.node_atom()) && !process.is_local_pid(&target) {
        return call
            .raise(ExceptionSpec::Badarg)
            .expect("a remote process-info target leaves the exception terminal available");
    }
    if !process.is_local_pid(&target) {
        return call
            .return_atom(args, Atom::known("undefined"))
            .unwrap_or_else(|_| {
                call.raise(ExceptionSpec::SystemLimit)
                    .expect("a rejected undefined build leaves the exception terminal available")
            });
    }
    let wait = match process.select_introspection(target, request) {
        Ok(wait) => wait,
        Err(()) => {
            return call
                .raise(ExceptionSpec::RustPanic)
                .expect("a rejected introspection effect leaves the terminal available");
        }
    };
    selected_process_info_trap(wait)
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
#[cfg(feature = "term-heap-kernel-migration")]
#[bif(
    module = "erlang",
    name = "process_info",
    arity = 1,
    cost = 4,
    wants_process = true
)]
fn bif_process_info_1_selected<'call>(
    _caller: &Pid,
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    process: &mut ProcessBifContext<'_>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let target = match args.with_term_ref(0, |target| target.with_pid(Clone::clone)) {
        Ok(Ok(Some(target))) => target,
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
    if !process.is_local_node(&target.node_atom()) && !process.is_local_pid(&target) {
        return call
            .raise(ExceptionSpec::Badarg)
            .expect("a remote process-info target leaves the exception terminal available");
    }
    if !process.is_local_pid(&target) {
        return call
            .return_atom(args, Atom::known("undefined"))
            .unwrap_or_else(|_| {
                call.raise(ExceptionSpec::SystemLimit)
                    .expect("a rejected undefined build leaves the exception terminal available")
            });
    }
    let wait = match process.select_introspection(target, SelectedIntrospectRequest::DefaultList) {
        Ok(wait) => wait,
        Err(()) => {
            return call
                .raise(ExceptionSpec::RustPanic)
                .expect("a rejected introspection effect leaves the terminal available");
        }
    };
    selected_process_info_trap(wait)
}

/// Build a proper Erlang list from a Vec of Terms.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn terms_to_list(mut v: Vec<Term>) -> Term {
    let mut result = Term::nil();
    while let Some(t) = v.pop() {
        result = Term::cons(t, result);
    }
    result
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
#[cfg(feature = "term-heap-kernel-migration")]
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

#[cfg(feature = "term-heap-kernel-migration")]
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

#[cfg(feature = "term-heap-kernel-migration")]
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

#[cfg(feature = "term-heap-kernel-migration")]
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
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    for entry in PROCESS_BIF_REGISTRY.iter() {
        if entry.arity == arity
            && module_atom.as_str() == entry.module
            && function_atom.as_str() == entry.function
        {
            return true;
        }
    }
    #[cfg(feature = "term-heap-kernel-migration")]
    for entry in SELECTED_PROCESS_BIF_REGISTRY.iter() {
        if entry.arity == arity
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
#[cfg(feature = "term-heap-kernel-migration")]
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
#[cfg(feature = "term-heap-kernel-migration")]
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

#[cfg(feature = "term-heap-kernel-migration")]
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
#[cfg(feature = "term-heap-kernel-migration")]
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
                if option
                    .tuple_arity()
                    .map_err(selected_spawn_projection_failure)?
                    != Some(2)
                {
                    return Err(SelectedSpawnParseFailure::Badarg);
                }
                let key = option
                    .with_tuple_element(0, |value| value.as_atom())
                    .map_err(selected_spawn_projection_failure)?
                    .ok_or(SelectedSpawnParseFailure::Invariant)?
                    .map_err(selected_spawn_projection_failure)?
                    .ok_or(SelectedSpawnParseFailure::Badarg)?;
                let value = option
                    .with_tuple_element(1, |value| value.as_atom())
                    .map_err(selected_spawn_projection_failure)?
                    .ok_or(SelectedSpawnParseFailure::Invariant)?
                    .map_err(selected_spawn_projection_failure)?
                    .ok_or(SelectedSpawnParseFailure::Badarg)?;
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
#[cfg(feature = "term-heap-kernel-migration")]
#[bif(
    module = "erlang",
    name = "cancel_timer",
    arity = 1,
    cost = 1,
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
#[cfg(feature = "term-heap-kernel-migration")]
#[bif(
    module = "erlang",
    name = "read_timer",
    arity = 1,
    cost = 1,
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

#[cfg(feature = "term-heap-kernel-migration")]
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
#[cfg(feature = "term-heap-kernel-migration")]
#[bif(
    module = "erlang",
    name = "cancel_timer",
    arity = 2,
    cost = 1,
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
#[cfg(feature = "term-heap-kernel-migration")]
#[bif(
    module = "erlang",
    name = "read_timer",
    arity = 2,
    cost = 1,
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
#[cfg(feature = "term-heap-kernel-migration")]
struct TimerInfoOpts {
    async_mode: bool,
    info: bool,
}

#[cfg(feature = "term-heap-kernel-migration")]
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
#[cfg(feature = "term-heap-kernel-migration")]
const TIMER_MONOTONIC_START_MS: i64 = -576_460_752_000;

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_timer_options(
    call: &mut NativeCall<'_>,
    args: BifArgs<'_>,
) -> Result<bool, ExceptionSpec> {
    let mut absolute = false;
    let mut failure = None;
    let mut visited = 0u32;
    let end = args.with_term_ref(3, |options| {
        options.visit_list(usize::MAX, |item| match item {
            TermRefListItem::Element(option) => {
                visited = visited.saturating_add(1);
                let parsed = (|| {
                    if option
                        .tuple_arity()
                        .map_err(crate::arith::selected_projection_exception)?
                        != Some(2)
                    {
                        return Err(ExceptionSpec::BadOption);
                    }
                    let key = option
                        .with_tuple_element(0, |key| key.as_atom())
                        .map_err(crate::arith::selected_projection_exception)?
                        .ok_or(ExceptionSpec::RustPanic)?
                        .map_err(crate::arith::selected_projection_exception)?;
                    if !key.is_some_and(|key| key.as_str() == "abs") {
                        return Err(ExceptionSpec::BadOption);
                    }
                    let value = option
                        .with_tuple_element(1, |value| value.as_atom())
                        .map_err(crate::arith::selected_projection_exception)?
                        .ok_or(ExceptionSpec::RustPanic)?
                        .map_err(crate::arith::selected_projection_exception)?;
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
    // The dynamic descriptor charges its bounded prefix. Account for the
    // remaining actual parser work, including a terminal validation failure.
    call.charge_extra_reductions(
        visited.saturating_sub(dreamvm_bif_traits::BIF_COST_LIST_CELL_LIMIT),
    );
    let end = end
        .map_err(crate::arith::selected_access_exception)?
        .map_err(crate::arith::selected_projection_exception)?;
    if let Some(error) = failure {
        return Err(error);
    }
    if !matches!(end, TermRefListVisit::Proper { .. }) {
        return Err(ExceptionSpec::BadOption);
    }
    Ok(absolute)
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_timer_deadline(args: BifArgs<'_>, absolute: bool) -> Result<u64, ExceptionSpec> {
    use dreamvm_bif_traits::TermIntegerSignMagnitude;
    let integer = args
        .with_term_ref(0, |time| time.integer_sign_magnitude())
        .map_err(crate::arith::selected_access_exception)?
        .map_err(crate::arith::selected_projection_exception)?;
    let time = match integer {
        TermIntegerSignMagnitude::Nonnegative(value) => i64::try_from(value).ok(),
        TermIntegerSignMagnitude::Negative(value) => i64::try_from(-(i128::from(value))).ok(),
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

#[cfg(feature = "term-heap-kernel-migration")]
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
        match selected_timer_options(call, args) {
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
#[cfg(feature = "term-heap-kernel-migration")]
#[bif(
    module = "erlang",
    name = "start_timer",
    arity = 3,
    cost = 1,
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
#[cfg(feature = "term-heap-kernel-migration")]
#[bif(
    module = "erlang",
    name = "start_timer",
    arity = 4,
    cost = "1 + len(arg4)",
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
#[cfg(feature = "term-heap-kernel-migration")]
#[bif(
    module = "erlang",
    name = "send_after",
    arity = 3,
    cost = 1,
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
#[cfg(feature = "term-heap-kernel-migration")]
#[bif(
    module = "erlang",
    name = "send_after",
    arity = 4,
    cost = "1 + len(arg4)",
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
#[cfg(feature = "term-heap-kernel-migration")]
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
            if pid.local_parts(process.text_identity_domain()).is_none() {
                return Err(ExceptionSpec::Badarg);
            }
            return Ok(RegName::Pid(pid));
        }
        let port = value
            .as_port()
            .map_err(|_| ExceptionSpec::RustPanic)?
            .ok_or(ExceptionSpec::Badarg)?;
        if port.local_parts(process.text_identity_domain()).is_none() {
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
#[cfg(feature = "term-heap-kernel-migration")]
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
#[cfg(feature = "term-heap-kernel-migration")]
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
#[cfg(feature = "term-heap-kernel-migration")]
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
#[cfg(feature = "term-heap-kernel-migration")]
#[bif(module = "erlang", name = "processes", arity = 0, cost = 4, wants_process = true)]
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

/// `erts_internal:processes_next(IterRef) -> {NewIterRef, [Pid,...]} | none`.
///
/// Underlying iterator for `erlang:processes_next/1` (OTP 28+). The
/// `erlang:processes_next` Erlang wrapper maintains a local `{IterRef, [Pid|Rest]}`
/// state tuple; when the local list runs dry it calls this BIF to get the next
/// batch.
///
/// Protocol (from `erts/preloaded/src/erlang.erl:5651-5666`):
/// - `IterRef = 0` (initial, from `processes_iterator/0`) → return the full
///   snapshot as one batch: `{1, [Pid,...]}`.
/// - `IterRef != 0` (already delivered a batch) → return `none` (exhausted).
///
/// The snapshot is a point-in-time collection of live pids at the moment of
/// the first call; no cursor state is preserved across BIF calls. That is
/// consistent with the OTP contract ("all pids alive when
/// `processes_iterator/0` was called and still alive at some point during
/// iteration will appear in the results"), and it must come from the same
/// node-wide live set `erlang:processes/0` reads -- an iterator that walked
/// only the caller's scheduler would contradict the list BIF it is the
/// streaming form of.
///
/// Needs `wants_process = true` for `ProcessTable` access; registered in
/// `PROCESS_BIF_REGISTRY` rather than the stateless `BifTable`.
///
/// OTP source: `erts/emulator/beam/erl_bif_info.c::processes_next_1`;
/// `erts/preloaded/src/erlang.erl:5651` (wrapper);
/// `erts/preloaded/src/erts_internal.erl:1176` (spec).
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[bif(
    module = "erts_internal",
    name = "processes_next",
    arity = 1,
    cost = 4,
    wants_process = true
)]
fn bif_erts_internal_processes_next(
    _caller: &Pid,
    iter_ref: Term,
    table: &mut dreamvm_process::ResidentOps<'_>,
) -> Result<Term, Exception> {
    // Validate: input must be an integer (the IterRef from processes_iterator/0
    // is `{0, []}`, so the IterRef integer is extracted by the Erlang wrapper).
    let ref_val = match iter_ref.view() {
        ReprView::Int(n) => n,
        _ => return Err(Exception::badarg_no_interner()),
    };

    if ref_val != 0 {
        // IterRef is non-zero: we already delivered the snapshot; return none.
        return Ok(Term::atom(
            erly_symbols::Atom::from_utf8(b"none").expect("static atom"),
        ));
    }

    // IterRef == 0: collect the entire live pid snapshot in one batch.
    // The Erlang wrapper will cache the list and drain it without calling back
    // into this BIF until the list is exhausted. On exhaustion it calls with
    // the returned IterRef (1), which hits the `ref_val != 0` branch above.
    let pids = table
        .vm_live_pids()
        .into_iter()
        .map(Term::pid)
        .collect::<Vec<_>>();
    let pid_list = terms_to_list(pids);

    // Return {1, [pid1, pid2, ...]} -- IterRef=1 marks "batch delivered".
    Ok(Term::tuple(vec![Term::int(1), pid_list]))
}

// ---------------------------------------------------------------------------
// erlang:processes_iterator/0 + erlang:processes_next/1 (OTP 28+)
// ---------------------------------------------------------------------------

/// Install the initial `{0, []}` process iterator in the caller's destination.
///
/// OTP source: `erts/preloaded/src/erlang.erl::processes_iterator/0`.
#[cfg(feature = "term-heap-kernel-migration")]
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

/// `erlang:processes_next/1(IterRef)` -- consume the OTP-shaped iterator
/// `{IterRef, [Pid | Pids]}`.
///
/// Returns `{Pid, {IterRef, Pids}}` while the tail still has pids;
/// otherwise refills from `erts_internal:processes_next/1`. The first call
/// (with iter `{0, []}`) reaches the refill path which produces the full
/// snapshot in a single batch (see `bif_erts_internal_processes_next`).
///
/// OTP source: `erts/preloaded/src/erlang.erl::processes_next/1`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[bif(
    module = "erlang",
    name = "processes_next",
    arity = 1,
    cost = 2,
    wants_process = true
)]
fn bif_processes_next_1(
    caller: &Pid,
    iter: Term,
    table: &mut dreamvm_process::ResidentOps<'_>,
) -> Result<Term, Exception> {
    let none_atom = || Term::atom(erly_symbols::Atom::from_utf8(b"none").expect("static atom"));
    // Match `{IterRef, [Pid|Pids]}` or `{IterRef, []}`.
    let (iter_ref_term, pids_list) = match iter.view() {
        ReprView::Tuple(elems) if elems.len() == 2 => (elems[0].clone(), elems[1].clone()),
        _ => return Err(Exception::badarg_no_interner()),
    };
    let iter_ref_val = match iter_ref_term.view() {
        ReprView::Int(n) => n,
        _ => return Err(Exception::badarg_no_interner()),
    };
    match pids_list.into_repr_owned() {
        ReprOwned::Cons(cell_h, cell_t) => {
            let (head, tail) = (cell_h, cell_t);
            // Validate head is a pid; rest stays untouched.
            if !matches!(head.view(), ReprView::Pid(_)) {
                return Err(Exception::badarg_no_interner());
            }
            Ok(Term::tuple(vec![
                head,
                Term::tuple(vec![iter_ref_term, tail]),
            ]))
        }
        ReprOwned::Nil => {
            // Refill from erts_internal:processes_next/1.
            let refill =
                bif_erts_internal_processes_next_inner(caller, Term::int(iter_ref_val), table)?;
            match refill.into_repr_owned() {
                ReprOwned::Atom(a) if a.atom().as_str() == "none" => Ok(none_atom()),
                ReprOwned::Tuple(mut elems) if elems.len() == 2 => {
                    let pid_list = elems.pop().expect("len 2");
                    let new_iter_ref = elems.pop().expect("len 2");
                    match pid_list.into_repr_owned() {
                        ReprOwned::Cons(cell_h, cell_t) => {
                            let (head, tail) = (cell_h, cell_t);
                            Ok(Term::tuple(vec![
                                head,
                                Term::tuple(vec![new_iter_ref, tail]),
                            ]))
                        }
                        // Refill returned an empty list -- recurse with new iter
                        // (matches OTP's processes_next({IterRef, []}) recursive
                        // call).
                        ReprOwned::Nil => bif_processes_next_1_inner(
                            caller,
                            Term::tuple(vec![new_iter_ref, Term::nil()]),
                            table,
                        ),
                        _ => Err(Exception::badarg_no_interner()),
                    }
                }
                _ => Err(Exception::badarg_no_interner()),
            }
        }
        _ => Err(Exception::badarg_no_interner()),
    }
}

// ---------------------------------------------------------------------------
// erlang:group_leader/0
// ---------------------------------------------------------------------------

/// Reduction cost for `erlang:group_leader/0`.
pub const GROUP_LEADER0_COST: u32 = 1;
/// Reduction cost for `erlang:group_leader/2`.
pub const GROUP_LEADER2_COST: u32 = 1;

/// `erlang:group_leader/0` -- return the calling process's group leader pid.
///
/// OTP: `BIF_P->group_leader` (`bif.c::group_leader_0`). Every BEAM process
/// has a GL field used for I/O redirection. When the field has never been
/// explicitly set (v0.5: `group_leader` is `None`) the OTP-faithful fallback
/// is `self()`: the root process is its own GL (`erl_process.c` initialises
/// new processes with the parent's GL; the root process gets itself).
///
/// OTP source: `erts/emulator/beam/bif.c` `group_leader_0`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[bif(
    module = "erlang",
    name = "group_leader",
    arity = 0,
    cost = 1,
    wants_process = true
)]
fn bif_group_leader_0(
    caller: &Pid,
    table: &mut dreamvm_process::ResidentOps<'_>,
) -> Result<Term, Exception> {
    let caller_erl = local_pid_key(caller, table)?;
    let gl_pid = table
        .group_leader(&caller_erl)
        .unwrap_or_else(|| caller.clone());
    Ok(Term::pid(gl_pid))
}

// ---------------------------------------------------------------------------
// erlang:group_leader/2
// ---------------------------------------------------------------------------

/// `erlang:group_leader/2` -- set the group leader for a process.
///
/// `(Leader::pid(), Pid::pid())` -- sets `Pid`'s GL to `Leader`.
/// Returns `true` on success.
///
/// Raises `error:badarg` if:
/// - Either arg is not a pid.
/// - `Pid` names a process that is not alive.
///
/// `Leader` may be a local or external pid. OTP validates that it is a pid but
/// deliberately stores a non-local pid unchanged; `rpc` relies on this when it
/// makes the caller's remote group leader the leader of a local worker process.
///
/// OTP source: `erlang:group_leader/2` is Erlang-level
/// (`erts/preloaded/src/erlang.erl:3328`) over two BIFs, and it is SYNCHRONOUS
/// either way it goes. `erts_internal:group_leader/2`
/// (`erts/emulator/beam/bif.c:4904`) takes the target's main lock with
/// `erts_try_lock_sig_free_proc` (`erl_process.c:14831`) and runs
/// `erts_set_group_leader` in the CALLER's context, answering `true`, the atom
/// `badarg` when the target is gone, or `false` when the lock or the target's
/// signal queue is busy. On `false` the wrapper falls back to
/// `erts_internal:group_leader/3` (`bif.c:4888`), which queues a signal
/// carrying the caller's pid and a reply ref
/// (`erl_proc_sig_queue.c:2970`), and then blocks in `receive {Ref, Res}`;
/// the target's handler applies the change and replies `{Ref, true}` or
/// `{Ref, badarg}` (`handle_group_leader`, `group_leader_reply`). So when the
/// call returns `true` the change is already in effect, and a target that is
/// not alive is a `badarg` exception rather than a queued no-op.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[bif(
    module = "erlang",
    name = "group_leader",
    arity = 2,
    cost = 1,
    wants_process = true
)]
pub fn bif_group_leader_2(
    _caller: &Pid,
    leader: Term,
    pid_term: Term,
    table: &mut dreamvm_process::ResidentOps<'_>,
) -> Result<Term, Exception> {
    let leader = match leader.view() {
        ReprView::Pid(p) => p.clone(),
        _ => return Err(Exception::badarg_no_interner()),
    };
    let target = match pid_term.view() {
        ReprView::Pid(p) if p.local_parts(table.identity_domain()).is_some() => p.clone(),
        _ => return Err(Exception::badarg_no_interner()),
    };
    let target_erl = target.clone();
    // A target owned by a *sibling* scheduler is absent from THIS scheduler's
    // table, so the bare `set_group_leader` below would MISS and raise a
    // spurious `badarg` for a live process homed elsewhere. Route it through the
    // same `try_route_cross_sched` seam the other cross-scheduler signals use:
    // the owning scheduler stages a `Signal::SetGroupLeader` into the target's
    // queue, and the target applies it the next time it drains. At N=1 no outbox
    // is installed, so the routing attempt declines and this takes the local
    // path.
    //
    // A dead sibling-owned target also declines: the pid directory is the
    // liveness oracle, `deliver_cross_sched_via_producer` refuses a `NotLive`
    // route, and the call falls through to the local miss and the `badarg` OTP
    // raises. That half matches.
    //
    // The routed path is NOT synchronous, and OTP's is (see above): the change
    // lands when the target next runs rather than before this returns. Closing
    // that needs a reply ref on the cross-scheduler signal and a trap here, and
    // the reply half is owned by the scheduler rather than by this BIF.
    if table.route_sibling_group_leader(target.clone(), leader.clone()) {
        return Ok(cached_atom!("true"));
    }
    if !table.set_group_leader(&target_erl, leader) {
        return Err(Exception::badarg_no_interner());
    }
    Ok(cached_atom!("true"))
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
#[cfg(feature = "term-heap-kernel-migration")]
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

// ---------------------------------------------------------------------------
// erts_internal:group_leader/2
// ---------------------------------------------------------------------------

/// `erts_internal:group_leader(GroupLeader, Pid) -> true | false | badarg`.
///
/// Called from `erlang.erl:group_leader/2` as the fast synchronous path.
/// Sets the group leader of `Pid` to `GroupLeader`.
///
/// Return semantics (from OTP `bif.c::group_leader_2` and `erlang.erl`):
/// - `true`   -- local Pid found and GL updated.
/// - `false`  -- Pid is on a remote node (async via `/3` needed). DREAM is
///              single-node so this branch never fires; included for
///              completeness.
/// - `badarg` -- Pid or GL is not a pid, or Pid names a dead process.
///
/// The caller (`erlang.erl:group_leader/2`) converts a `badarg` return value
/// into `error(badarg)`. It is not raised as an exception by this BIF itself;
/// the Erlang wrapper handles the escalation. DREAM raises `error:badarg`
/// directly (since the preloaded `erlang.erl` path is bypassed by the native
/// `erlang:group_leader/2` BIF in `PROCESS_BIF_REGISTRY`), but this native
/// `erts_internal` form matches OTP's contract of returning the atom `badarg`
/// rather than raising.
///
/// OTP source: `erts/preloaded/src/erts_internal.erl:787`
///             (`-spec group_leader(GL, Pid) -> true | false | badarg`);
///             `erts/preloaded/src/erlang.erl:3328` (caller).
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[bif(
    module = "erts_internal",
    name = "group_leader",
    arity = 2,
    cost = 1,
    wants_process = true
)]
fn bif_erts_internal_group_leader_2(
    _caller: &Pid,
    gl: Term,
    pid_term: Term,
    table: &mut dreamvm_process::ResidentOps<'_>,
) -> Result<Term, Exception> {
    // Both args must be pids.
    let leader = match gl.view() {
        ReprView::Pid(p) => p.clone(),
        _ => return Ok(cached_atom!("badarg")),
    };
    let target = match pid_term.view() {
        ReprView::Pid(p) if p.local_parts(table.identity_domain()).is_some() => p.clone(),
        _ => return Ok(cached_atom!("badarg")),
    };
    let target_erl = target.clone();
    // Look up the target; dead pid -> return badarg atom (not an exception).
    if !table.set_group_leader(&target_erl, leader) {
        return Ok(cached_atom!("badarg"));
    }
    Ok(cached_atom!("true"))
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
#[cfg(feature = "term-heap-kernel-migration")]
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

#[cfg(feature = "term-heap-kernel-migration")]
const DIST_SPAWN_CELLS_PER_SLICE: usize = 1_024;

#[cfg(feature = "term-heap-kernel-migration")]
struct SelectedDistSpawnSeed {
    producer: SelectedDistSpawnTicketProducer,
    request_ref: Ref,
    spawn_request_tag: bool,
}

#[cfg(feature = "term-heap-kernel-migration")]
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

#[cfg(feature = "term-heap-kernel-migration")]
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

#[cfg(feature = "term-heap-kernel-migration")]
enum SelectedDistSpawnNestedOption {
    Link { cursor: YieldingRootId },
    Monitor { cursor: YieldingRootId },
}

#[cfg(feature = "term-heap-kernel-migration")]
enum SelectedDistSpawnPhase {
    Mfa,
    Args,
    Options,
    Nested(SelectedDistSpawnNestedOption),
    Reverse,
    Finish,
}

#[cfg(feature = "term-heap-kernel-migration")]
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

#[cfg(feature = "term-heap-kernel-migration")]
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
        let mut root_ids = vec![args, self.wire_options, self.reply_tag];
        if let Some(monitor_tag) = self.monitor_tag {
            root_ids.push(monitor_tag);
        }
        let mut owned = context.take_owned_roots(&root_ids)?.into_iter();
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

#[cfg(feature = "term-heap-kernel-migration")]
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
/// DREAM tracks an outstanding remote request by process-owned initiator reply
/// state (recorded for every connected request), the as-yet-unflushed
/// `pending_dist_spawn_requests` entry, or the origin monitor the confirming
/// reply would key on. Abandoning removes the reply state and any not-yet-sent
/// pending request, and leaves a process-owned abandonment marker so the inbound
/// `DOP_SPAWN_REPLY` handlers drop the reply with no side effect. Both pieces
/// remain with the fixed resident and disappear on requester exit.
///
/// OTP source: `erts/preloaded/src/erlang.erl` `spawn_request_abandon/1`
/// (~11451 doc, 11497 stub); `erts/emulator/beam/dist.c`
/// `spawn_request_abandon_1` removing the pending `ERTS_MON_TYPE_DIST_PROC`
/// monitor.
#[cfg(feature = "term-heap-kernel-migration")]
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
    let Some(abandoned) = process.abandon_dist_spawn_request(&reference) else {
        return call
            .raise(ExceptionSpec::RustPanic)
            .expect("one process BIF call has one current resident");
    };
    call.return_bool(args, abandoned).unwrap_or_else(|_| {
        call.raise(ExceptionSpec::SystemLimit)
            .expect("a rejected boolean leaves the exception terminal available")
    })
}

// ---------------------------------------------------------------------------
// erts_internal:spawn_request/4 -- LOCAL (same-node) async spawn
// ---------------------------------------------------------------------------

/// Walk a list `Term`; return `Some(len)` for a proper list, `None` for an
/// improper list (a cons whose final tail is not `nil`). Mirrors OTP's
/// `erts_list_length`, which returns a negative value for an improper list.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn proper_list_length(t: &Term) -> Option<usize> {
    let mut n = 0usize;
    let mut current = t.clone();
    loop {
        match current.view() {
            ReprView::Nil => return Some(n),
            ReprView::Cons(_, tail) => {
                n += 1;
                current = tail.clone();
            }
            _ => return None,
        }
    }
}

/// `erts_internal:spawn_request(Module, Function, ArgList, Opts) -> reference()
///  | badarg | badopt`.
///
/// The local (same-node) async-spawn entrypoint. OTP's preloaded
/// `erlang.erl` `spawn_request/5` routes to `erlang:spawn_request/4` when
/// `Node =:= node()`, which in turn calls this `erts_internal` BIF.
///
/// OTP behaviour (`erts/emulator/beam/bif.c` `erts_internal_spawn_request_4`),
/// pinned against OTP 29.0.5:
///
/// - Validates `Module` is an atom, `Function` is an atom, and `ArgList` is a
///   *proper* list (`erts_list_length(A) >= 0`). Any of these failing returns
///   the `badarg` atom (NOT an exception); the Erlang wrapper then raises
///   `error:badarg`.
/// - Parses the options. A non-proper option list -> `badopt`.
/// - **Does NOT check that the function arity matches `length(ArgList)`.** A
///   mismatch (e.g. `io:format/9`, which does not exist) is NOT a `badarg`:
///   the BIF spawns a child running `erts_internal:spawn_init({M,F,A})`
///   (`apply(M,F,A)`), sends a *success* spawn_reply, and the doomed child
///   then crashes with `undef`. The failure is asynchronous.
/// - On success, spawns the child, optionally sets up a `monitor` (using the
///   returned reference as the monitor ref) and/or a `link`, sends
///   `{Tag, Ref, ok, ChildPid}` (the success spawn_reply) to the caller
///   unless `reply` is `no`/`error_only`, and returns the `Ref`.
///
/// DREAM models the child via `SpawnIntent::Mfa` (the same mechanism
/// `erlang:spawn_opt/4` uses); the child runs the MFA directly, which is
/// behaviourally identical to OTP's `erts_internal:spawn_init({M,F,A})`
/// trampoline.
///
/// The success reply is delivered to the caller's mailbox *before* this BIF
/// returns, satisfying OTP's ordering guarantee that the spawn_reply arrives
/// before any signal (e.g. the monitor DOWN) from the newly spawned process.
///
/// OTP source: `erts/preloaded/src/erlang.erl` `spawn_request/4,5`;
/// `erts/emulator/beam/bif.c:1068` `erts_internal_spawn_request_4`;
/// `erts/preloaded/src/erts_internal.erl:1011` `spawn_init({M,F,A}) ->
/// apply(M, F, A)`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[bif(
    module = "erts_internal",
    name = "spawn_request",
    arity = 4,
    cost = SPAWN_COST,
    wants_process = true
)]
fn bif_erts_internal_spawn_request_4(
    caller: &Pid,
    module: Term,
    function: Term,
    args_term: Term,
    opts_term: Term,
    table: &mut dreamvm_process::ResidentOps<'_>,
) -> Result<Term, Exception> {
    // --- Validation (mirrors the C BIF fail order: bad types, then bad opts).
    // These return the `badarg`/`badopt` atom (not an exception) so the
    // Erlang wrapper in `erlang.erl` can detect and re-raise.
    let module_idx = match module.view() {
        ReprView::Atom(a) => a.clone(),
        _ => return Ok(cached_atom!("badarg")),
    };
    let func_idx = match function.view() {
        ReprView::Atom(a) => a.clone(),
        _ => return Ok(cached_atom!("badarg")),
    };
    // ArgList must be a *proper* list. An improper list ([a|b]) -> badarg.
    if proper_list_length(&args_term).is_none() {
        return Ok(cached_atom!("badarg"));
    }

    // --- Parse the options. We honour the opts the local fast-path needs:
    // `monitor`, `{monitor, _}`, `link`, `{reply_tag, T}`, `{reply, R}`.
    // A non-proper option list is `badopt`. Other well-formed options are
    // accepted (OTP defers their validation; unknown ones become `badopt`
    // only on the receiving node for dist spawns -- on the local node they
    // are silently accepted for forward-compat).
    let mut do_link = false;
    let mut do_monitor = false;
    let mut reply_tag = cached_atom!("spawn_reply");
    // `{monitor, [{tag, T}]}` custom DOWN tag, recorded in `monitor_tags` after
    // the monitor is installed so the child's DOWN carries `T` not `'DOWN'`.
    let mut monitor_tag: Option<Term> = None;
    // Default reply == yes: send the success message.
    let mut send_success = true;
    let mut cur = opts_term.clone();
    loop {
        match cur.view() {
            ReprView::Nil => break,
            ReprView::Cons(head, tail) => {
                if is_atom_named(head, "link") {
                    do_link = true;
                } else if is_atom_named(head, "monitor") {
                    do_monitor = true;
                } else if let ReprView::Tuple(elems) = head.view() {
                    if elems.len() == 2 {
                        if is_atom_named(&elems[0], "monitor") {
                            // {monitor, MonitorOpts} -- set up a monitor, honouring
                            // the OTP 24+ `{tag, T}` custom DOWN tag. OTP's
                            // `erts_monitor_opts` extracts the tag here
                            // (`erl_process.c:12408`) and sets it on the spawned
                            // monitor so the DOWN renames `'DOWN'` -> `T`.
                            do_monitor = true;
                            monitor_tag = parse_monitor_opts(&elems[1])?.tag;
                        } else if is_atom_named(&elems[0], "reply_tag") {
                            reply_tag = elems[1].clone();
                        } else if is_atom_named(&elems[0], "reply") {
                            // yes -> send success; no/error_only -> suppress
                            // the local success message; success_only -> send.
                            // (A local spawn always succeeds, so the error branch
                            // never fires; `success_only`/`yes` leave success on.)
                            if is_atom_named(&elems[1], "no")
                                || is_atom_named(&elems[1], "error_only")
                            {
                                send_success = false;
                            }
                        }
                        // Other 2-tuple options accepted (forward-compat).
                    } else {
                        return Ok(cached_atom!("badopt"));
                    }
                }
                // Other option shapes accepted (forward-compat).
                cur = tail.clone();
            }
            // Non-proper option list -> badopt.
            _ => return Ok(cached_atom!("badopt")),
        }
    }

    let intent = SpawnIntent::mfa(module_idx, func_idx, collect_list(&args_term));

    // --- Admit the child running the MFA (OTP's `spawn_init({M,F,A})`).
    let child_erl = if do_link {
        match table.try_spawn_beam_link(caller, SpawnOpts::default(), intent) {
            Ok(Some(pid)) => pid,
            Err(SpawnLimitError) => return Err(Exception::system_limit_no_interner()),
            Ok(None) => return Err(Exception::badarg_no_interner()),
        }
    } else {
        match table.try_spawn_beam_from(caller, SpawnOpts::default(), intent) {
            Ok(pid) => pid,
            Err(SpawnLimitError) => return Err(Exception::system_limit_no_interner()),
        }
    };
    let child_pid = child_erl.clone();

    // Propagate parent trace flags + emit the spawn trace event (same as the
    // other spawn paths).
    inherit_spawn_trace(table, caller, &child_pid, do_link);
    maybe_emit_spawn_trace(
        table,
        caller,
        &child_pid,
        &module,
        &function,
        args_term.clone(),
        do_link,
    );
    // Child-side `spawned` (+ `getting_linked` when linked) when the child
    // inherited TRACE_PROCS via set_on_spawn.
    maybe_emit_spawned_trace(
        table,
        caller,
        &child_pid,
        &module,
        &function,
        args_term.clone(),
        do_link,
    );

    let child_pid_term = Term::pid(child_pid.clone());

    // The returned reference doubles as the monitor reference when the
    // `monitor` option is present (OTP guarantee).
    let request_ref = fresh_ref(table);
    let ref_term = Term::reference(request_ref.clone());

    if do_monitor {
        table.monitor(caller, &child_pid, request_ref.clone());
        // Record the OTP 24+ `{monitor, [{tag, T}]}` custom DOWN tag keyed by the
        // spawn/monitor ref so the child's DOWN renames `'DOWN'` -> `T`. Detach
        // off-heap (retained until the monitor fires/demonitors -- the same
        // discipline as `erlang:monitor/3`'s tag).
        if let Some(tag) = monitor_tag {
            let tag_off = dreamvm_term::OffHeapTerm::detach(&tag);
            table.insert_monitor_tag(request_ref, tag_off);
        }
    }

    // Deliver the success spawn_reply to the caller's own mailbox BEFORE
    // returning, so it is ordered ahead of the child's monitor DOWN (OTP's
    // "spawn reply delivered before any other signals" guarantee). Suppressed
    // when `reply` is `no` / `error_only`.
    if send_success {
        let caller_pid_term = Term::pid(caller.clone());
        let reply_msg = Term::tuple(vec![
            reply_tag,
            ref_term.clone(),
            cached_atom!("ok"),
            child_pid_term,
        ]);
        deliver_send(caller, &caller_pid_term, &reply_msg, table, false)?;
    }

    Ok(ref_term)
}

#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Default)]
struct SelectedSuspendOptions {
    unless_suspending: bool,
    asynchronous: bool,
    tag_option_index: Option<usize>,
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_suspend_options(options: TermRef<'_>) -> Result<SelectedSuspendOptions, ExceptionSpec> {
    let mut parsed = SelectedSuspendOptions::default();
    let mut index = 0usize;
    let mut failure = None;
    let visit = options.visit_list(usize::MAX, |item| {
        let parsed_option = (|| {
            let TermRefListItem::Element(option) = item else { return Err(ExceptionSpec::Badarg); };
            if let Some(atom) = option.as_atom().map_err(crate::arith::selected_projection_exception)? {
                match atom.as_str() {
                    "unless_suspending" => parsed.unless_suspending = true,
                    "asynchronous" => parsed.asynchronous = true,
                    _ => return Err(ExceptionSpec::Badarg),
                }
            } else if option.tuple_arity().map_err(crate::arith::selected_projection_exception)? == Some(2) {
                let asynchronous = option.with_tuple_element(0, |tag| tag.as_atom())
                    .map_err(crate::arith::selected_projection_exception)?
                    .ok_or(ExceptionSpec::Badarg)?
                    .map_err(crate::arith::selected_projection_exception)?
                    .is_some_and(|tag| tag.as_str() == "asynchronous");
                if !asynchronous { return Err(ExceptionSpec::Badarg); }
                parsed.asynchronous = true;
                parsed.tag_option_index = Some(index);
            } else {
                return Err(ExceptionSpec::Badarg);
            }
            index = index.checked_add(1).ok_or(ExceptionSpec::SystemLimit)?;
            Ok(())
        })();
        if let Err(error) = parsed_option { failure = Some(error); false } else { true }
    }).map_err(crate::arith::selected_projection_exception)?;
    if let Some(error) = failure { return Err(error); }
    if !matches!(visit, TermRefListVisit::Proper { .. }) { return Err(ExceptionSpec::Badarg); }
    Ok(parsed)
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_suspension_return_atom<'call>(call: &mut NativeCall<'call>, args: BifArgs<'call>, atom: &'static str) -> dreamvm_bif_traits::NativeOutcome<'call> {
    call.return_built(args, &[], move |builder| {
        let value = builder.atom(Atom::known(atom))?;
        builder.select(value)
    }).unwrap_or_else(|_| selected_process_observation_raise(call, ExceptionSpec::SystemLimit))
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_suspension_trap<'call>(wait: dreamvm_resources::ProcessSuspensionWait, internal: bool, asynchronous: bool) -> dreamvm_bif_traits::NativeOutcome<'call> {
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

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_suspension<'call>(caller: &Pid, call: &mut NativeCall<'call>, args: BifArgs<'call>, process: &mut ProcessBifContext<'_>, internal: bool, resume: bool) -> dreamvm_bif_traits::NativeOutcome<'call> {
    if process.current_pid() != Some(caller) { return selected_process_observation_raise(call, ExceptionSpec::RustPanic); }
    let target = match args.with_term_ref(0, |term| term.with_pid(Clone::clone)) {
        Ok(Ok(Some(target))) if target != *caller && process.is_local_pid(&target) => target,
        Ok(Ok(_)) => return if internal { selected_suspension_return_atom(call, args, "badarg") } else { selected_process_observation_raise(call, ExceptionSpec::Badarg) },
        _ => return selected_process_observation_raise(call, ExceptionSpec::RustPanic),
    };
    let options = if internal {
        match args.with_term_ref(1, selected_suspend_options) {
            Ok(Ok(options)) => options,
            Ok(Err(ExceptionSpec::Badarg)) => return selected_suspension_return_atom(call, args, "badopt"),
            Ok(Err(error)) => return selected_process_observation_raise(call, error),
            Err(_) => return selected_process_observation_raise(call, ExceptionSpec::RustPanic),
        }
    } else { SelectedSuspendOptions::default() };
    let operation = if resume { dreamvm_process::SelectedProcessSuspensionOperation::Resume } else {
        dreamvm_process::SelectedProcessSuspensionOperation::Suspend { unless_suspending: options.unless_suspending, asynchronous: options.asynchronous }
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
#[cfg(feature = "term-heap-kernel-migration")]
#[bif(module = "erlang", name = "suspend_process", arity = 1, cost = 2, wants_process = true)]
fn bif_suspend_process_1_selected<'call>(caller: &Pid, call: &mut NativeCall<'call>, args: BifArgs<'call>, process: &mut ProcessBifContext<'_>) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_suspension(caller, call, args, process, false, false)
}

/// Release one matching caller-owned hold, rejecting a missing hold with badarg.
#[cfg(feature = "term-heap-kernel-migration")]
#[bif(module = "erlang", name = "resume_process", arity = 1, cost = 2, wants_process = true)]
fn bif_resume_process_1_selected<'call>(caller: &Pid, call: &mut NativeCall<'call>, args: BifArgs<'call>, process: &mut ProcessBifContext<'_>) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_suspension(caller, call, args, process, false, true)
}

/// Back the Erlang wrappers with suspension options and asynchronous tags.
///
/// Accept a proper list of `unless_suspending`, `asynchronous`, and
/// `{asynchronous, Tag}`. The final tagged tuple supplies the message tag,
/// whose value may be any Erlang term. Synchronous calls wait for owner
/// completion; asynchronous calls return after admitting the ordered request.
#[cfg(feature = "term-heap-kernel-migration")]
#[bif(module = "erts_internal", name = "suspend_process", arity = 2, cost = 2, wants_process = true)]
fn bif_erts_internal_suspend_process_2_selected<'call>(caller: &Pid, call: &mut NativeCall<'call>, args: BifArgs<'call>, process: &mut ProcessBifContext<'_>) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_suspension(caller, call, args, process, true, false)
}

// ---------------------------------------------------------------------------
// Atom comparison helpers
// ---------------------------------------------------------------------------

/// Returns `true` if `term` is an atom with the given name.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn is_atom_named(term: &Term, name: &str) -> bool {
    matches!(term.view(), ReprView::Atom(a) if is_atom_named_idx(a, name))
}

/// Returns `true` if an `AtomIndex` refers to the atom with the given name.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn is_atom_named_idx(a: &dreamvm_term::AtomIndex, name: &str) -> bool {
    a.atom().as_str() == name
}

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

#[cfg(feature = "term-heap-kernel-migration")]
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

#[cfg(feature = "term-heap-kernel-migration")]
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

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_system_task_pid(args: BifArgs<'_>, index: usize) -> Result<Pid, ()> {
    args.with_term_ref(index, |pid| pid.with_pid(Clone::clone))
        .map_err(|_| ())?
        .map_err(|_| ())?
        .ok_or(())
}

/// Selected lexical `erts_internal:request_system_task/3` implementation.
#[cfg(feature = "term-heap-kernel-migration")]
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
#[cfg(feature = "term-heap-kernel-migration")]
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
#[cfg(feature = "term-heap-kernel-migration")]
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
    if !matches!(end, TermRefListVisit::Proper { .. }) {
        return Err(ExceptionSpec::Badarg);
    }
    Ok((priority, reply))
}

#[cfg(feature = "term-heap-kernel-migration")]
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
    let reference = process.mint_monitor_reference();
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
#[cfg(feature = "term-heap-kernel-migration")]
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
#[cfg(feature = "term-heap-kernel-migration")]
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
#[cfg(feature = "term-heap-kernel-migration")]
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
// Three-argument form: `erts_internal:process_flag(Pid, Flag, Value) -> OldValue | badarg`.
//
// This is the cross-process variant of `erlang:process_flag/2`. OTP supports
// exactly one flag here: `save_calls` (the number of recent-call entries to
// buffer per process). The /3 form is called by `erlang.erl:process_flag/3`
// (line 5523 in OTP 29).
//
// BEAM semantics (OTP 29, `erts/emulator/beam/bif.c:process_flag_3`):
//   - If `Pid == self()`, execute synchronously on the calling process (same as /2).
//   - If `Pid` is a remote pid, return `badtype` (callers escalate to `badarg`).
//   - Dead or unknown pid: return `badarg` atom.
//   - Flag other than `save_calls`: return `badarg` atom.
//   - Success: return the previous value as an integer.
//
// DREAM simplification: DREAM is single-node; all pids are "local". The cross-
// process write is safe inside the BIF body because DREAM's scheduler is
// single-threaded: the target process is not running while the BIF executes.
//
// OTP source: `erts/emulator/beam/bif.c` `erts_internal_process_flag_3` (line 2252);
//             `bif.c:process_flag_aux` (line 1886, `save_calls` arm);
//             `erts/preloaded/src/erlang.erl` `process_flag/3` (line 5519).

/// Reduction cost for `erts_internal:process_flag/3`.
pub const ERTS_INTERNAL_PROCESS_FLAG_3_COST: u32 = 2;

/// `erts_internal:process_flag(Pid, Flag, Value) -> OldValue | badarg | badtype`.
///
/// Sets `Flag` on process `Pid` to `Value`, returning the previous value.
/// Called by `erlang.erl:process_flag/3` (OTP 29, line 5519).
///
/// Only the `save_calls` flag is supported (matching OTP's contract for the /3
/// form). Any other flag returns the atom `badarg`; a non-pid first argument
/// returns the atom `badtype`.
///
/// OTP source: `erts/emulator/beam/bif.c:2252` (`erts_internal_process_flag_3`);
///             `bif.c:1886` (`process_flag_aux`, `am_save_calls` arm).
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[bif(
    module = "erts_internal",
    name = "process_flag",
    arity = 3,
    cost = ERTS_INTERNAL_PROCESS_FLAG_3_COST,
    wants_process = true
)]
fn bif_erts_internal_process_flag_3(
    caller: &Pid,
    pid_term: Term,
    flag: Term,
    value: Term,
    table: &mut dreamvm_process::ResidentOps<'_>,
) -> Result<Term, Exception> {
    // OTP returns `badtype` (not `badarg`) for a non-pid first argument;
    // `erlang:process_flag/3` converts `badtype` into `badarg_with_cause`.
    let target_erl = match pid_term.view() {
        ReprView::Pid(p) if p.local_parts(table.identity_domain()).is_some() => p.clone(),
        ReprView::Pid(_) => return Ok(cached_atom!("badarg")),
        _ => return Ok(cached_atom!("badtype")),
    };

    // Only `save_calls` is valid for the /3 form (OTP contract).
    if !is_atom_named(&flag, "save_calls") {
        return Ok(cached_atom!("badarg"));
    }

    // Parse the new depth: must be a non-negative integer in [0, 10000].
    const MAX_SAVE_CALLS: usize = 10_000;
    let new_depth = match value.view() {
        ReprView::Int(n) if n >= 0 => (n as usize).min(MAX_SAVE_CALLS),
        _ => return Ok(cached_atom!("badarg")),
    };

    // Look up the target. For self-flag, we use the same path (the single-
    // scheduler guarantee means the target cannot be running concurrently).
    let _ = caller; // suppress unused warning; used for guard context only

    let Some(prev_depth) = table.set_save_calls(&target_erl, new_depth) else {
        // Dead or unknown pid -> badarg atom (not an exception), matching OTP.
        return Ok(cached_atom!("badarg"));
    };
    Ok(Term::from(prev_depth as i64))
}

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
// DREAM implementation: the live execution stack (instruction pointer, CP,
// y-registers) lives on the interpreter's `ProcessImpl` at layer 7, which is
// not reachable from a `ProcessTable`-only BIF body. What IS reachable on the
// target `Process` from this layer is its spawn point (`initial_call`) and the
// `last_calls` ring buffer (the most recent MFAs it executed, recorded when
// `process_flag(save_calls, N)` is enabled). DREAM emits the best faithful
// backtrace it can produce from that vantage, formatted OTP-shaped, to stderr.
// This is intentionally shallower than C BEAM's frame-by-frame dump; deepening
// it to true source-line-accurate frames is the separate stacktrace-depth
// backlog item (it needs layer-7 interpreter cooperation). The exact stderr
// text is not byte-identical to C BEAM -- it is a human-readable debug dump,
// not a structured term -- but it is OTP-shaped (the same line vocabulary) so
// it reads naturally to anyone who knows the C BEAM output.
//
// OTP source: `erts/emulator/beam/erl_bif_info.c` (`erts_internal_process_
// display_2`, `process_display`) + `erl_process.c` (`erts_stack_dump`,
// `erts_program_counter_info`) + `erl_process_dump.c` (`stack_element_dump`).

/// Reduction cost for `erts_internal:process_display/2`.
pub const ERTS_INTERNAL_PROCESS_DISPLAY_2_COST: u32 = 2;

/// Resolves an `AtomIndex` to its name for the human-readable `process_display`
/// dump. The AtomIndex carries the canonical name; read it directly. A
/// by_index table lookup would miss post the immediate-atom flip: a Term-atom's
/// index is a process-global registry index, not this table's.
fn process_display_atom_name(
    _table: &dreamvm_process::ResidentOps<'_>,
    idx: &dreamvm_term::AtomIndex,
) -> String {
    idx.atom().as_str().to_string()
}

/// Formats one `{Module, Function, Arity}` triple OTP-shaped (`Mod:Fun/Arity`).
fn process_display_format_mfa(
    table: &dreamvm_process::ResidentOps<'_>,
    mfa: &(dreamvm_term::AtomIndex, dreamvm_term::AtomIndex, u32),
) -> String {
    let (m, f, a) = mfa;
    format!(
        "{}:{}/{}",
        process_display_atom_name(table, m),
        process_display_atom_name(table, f),
        a
    )
}

/// Builds the OTP-shaped backtrace text for `target`, using the call info
/// reachable from the `ProcessTable` layer (`initial_call` + `last_calls`).
///
/// The output mirrors C BEAM's `erts_stack_dump` line vocabulary:
///   `Program counter: <Mod:Fun/Arity>` (the most recent call, or the spawn
///   point if no calls were recorded), an `arity = N` line, then one
///   `SReturn addr (Mod:Fun/Arity)` line per recorded older frame (newest
///   first), and finally the `Spawned as:` initial call. When `save_calls`
///   recording is not enabled there are no recorded frames, so the dump is the
///   spawn point alone -- which is the deepest stack info DREAM can reach for a
///   cross-process target without layer-7 cooperation.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn process_display_backtrace_text(
    table: &dreamvm_process::ResidentOps<'_>,
    target_pid: &Pid,
    target: &dreamvm_process::ResidentInfoSnapshot,
) -> String {
    use std::fmt::Write;

    let mut out = String::new();
    let pid_id = target_pid.id();
    let _ = writeln!(out, "=proc_stack:<{pid_id}>");

    // `last_calls` is ordered oldest-first (VecDeque front = oldest). The most
    // recent call is the back; that is the program counter analogue.
    let newest = target.last_calls.last();
    match newest {
        Some(mfa) => {
            let _ = writeln!(
                out,
                "Program counter: {}",
                process_display_format_mfa(table, mfa)
            );
            let _ = writeln!(out, "arity = {}", mfa.2);
        }
        None => match &target.initial_call {
            Some(mfa) => {
                let _ = writeln!(
                    out,
                    "Program counter: {}",
                    process_display_format_mfa(table, mfa)
                );
                let _ = writeln!(out, "arity = {}", mfa.2);
            }
            None => {
                let _ = writeln!(out, "Program counter: unknown function");
                let _ = writeln!(out, "arity = 0");
            }
        },
    }

    // Older recorded frames as continuation-pointer lines, newest first
    // (skipping the program-counter frame already printed above).
    for mfa in target.last_calls.iter().rev().skip(1) {
        let _ = writeln!(
            out,
            "SReturn addr ({})",
            process_display_format_mfa(table, mfa)
        );
    }

    if let Some(mfa) = &target.initial_call {
        let _ = writeln!(
            out,
            "Spawned as: {}",
            process_display_format_mfa(table, mfa)
        );
    }

    out
}

/// `erts_internal:process_display(Pid, Type) -> true | badarg`.
///
/// Writes the target process's stack backtrace to stderr (OTP-shaped, see the
/// module-level note for DREAM's reachable depth) and returns the atom `true`.
/// Returns the atom `badarg` for a non-pid / remote pid / dead target, and the
/// atom `badopt` for any `Type` other than `backtrace` (which
/// `erlang:process_display/2` converts to `badarg`).
///
/// OTP source: `erts/emulator/beam/erl_bif_info.c`
///             (`erts_internal_process_display_2`).
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[bif(
    module = "erts_internal",
    name = "process_display",
    arity = 2,
    cost = ERTS_INTERNAL_PROCESS_DISPLAY_2_COST,
    wants_process = true
)]
fn bif_erts_internal_process_display_2(
    _caller: &Pid,
    pid_term: Term,
    type_term: Term,
    table: &mut dreamvm_process::ResidentOps<'_>,
) -> Result<Term, Exception> {
    // OTP returns `badopt` (not `badarg`) for unknown Type; `erlang.erl:
    // process_display/2` converts `badopt` into `badarg_with_cause`.
    if !is_atom_named(&type_term, "backtrace") {
        return Ok(cached_atom!("badopt"));
    }

    let target_erl = match pid_term.view() {
        ReprView::Pid(p) if p.local_parts(table.identity_domain()).is_some() => p.clone(),
        ReprView::Pid(_) => return Ok(cached_atom!("badarg")),
        _ => return Ok(cached_atom!("badarg")),
    };

    // OTP: `is_not_internal_pid(BIF_ARG_1)` -> badarg. A remote (non-local)
    // pid is rejected; process_display only inspects local processes.
    // OTP: an exiting/dead target yields badarg (the RPC request returns
    // `THE_NON_VALUE`, mapped to `am_badarg`).
    let dump = match table.resident_info(&target_erl) {
        Some(target) => process_display_backtrace_text(table, &target_erl, &target),
        None => return Ok(cached_atom!("badarg")),
    };

    // Write the backtrace to stderr, matching OTP's `ERTS_PRINT_STDERR` sink.
    eprint!("{dump}");

    Ok(cached_atom!("true"))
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

/// `erts_internal:is_process_alive(Pid, Ref) -> ok`.
///
/// Delivers `{Ref, true | false}` to the calling process's mailbox and returns
/// `ok`. DREAM currently answers synchronously. For a sibling-owned target,
/// this can transiently report `true` while an earlier fatal signal remains
/// queued at that target's owner; OTP orders the request through that queue.
///
/// OTP source: `erts/emulator/beam/erl_bif_info.c:4049`
///             (`erts_internal_is_process_alive_2`).
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[bif(
    module = "erts_internal",
    name = "is_process_alive",
    arity = 2,
    cost = ERTS_INTERNAL_IS_PROCESS_ALIVE_2_COST,
    wants_process = true
)]
fn bif_erts_internal_is_process_alive_2(
    caller: &Pid,
    pid_term: Term,
    ref_term: Term,
    table: &mut dreamvm_process::ResidentOps<'_>,
) -> Result<Term, Exception> {
    // Both arguments must be the right types (OTP raises badarg otherwise).
    // OTP's guard is `!is_internal_pid(ARG1) || !is_internal_ordinary_ref(ARG2)`,
    // so unlike `erlang:is_process_alive/1` this form has no old-incarnation
    // arm: an external pid is badarg outright. It is only ever reached from the
    // preloaded `erts_internal:is_process_alive/1` wrapper, which the
    // internal-pid trap arm of `is_process_alive_1` calls.
    let target = match pid_term.view() {
        ReprView::Pid(p) if p.local_parts(table.identity_domain()).is_some() => p.clone(),
        _ => return Err(Exception::badarg_no_interner()),
    };
    // Verify the second argument is a reference (OTP contract).
    if !matches!(ref_term.view(), ReprView::Ref(_)) {
        return Err(Exception::badarg_no_interner());
    }

    // Observed liveness, not the raw status flag: in OTP this request is
    // delivered THROUGH the target's signal queue, so an earlier queued exit is
    // processed first and a doomed target answers `false`
    // (`erl_bif_info.c:4049` -> `erts_proc_sig_send_is_alive_request`). DREAM
    // resolves synchronously, so `is_alive_observed` pre-computes that same
    // post-drain answer (see `ProcessTable::is_alive_observed`).
    let alive = table.is_alive_observed(&target);
    let result_atom = if alive {
        cached_atom!("true")
    } else {
        cached_atom!("false")
    };

    // Inject {Ref, true|false} into the caller's mailbox. The caller is
    // parked in `receive {Ref, Res} -> Res end` (erts_internal.erl:815).
    let reply = Term::tuple(vec![ref_term, result_atom]);
    let caller_erl = local_pid_key(caller, table)?;
    // The caller is Running (it is executing this BIF), so no wakeup needed.
    table.deliver_self_reply(&caller_erl, reply);

    Ok(cached_atom!("ok"))
}

// io:setopts / io:getopts -- per-process opts storage. See
// `crate::io_format` module docstring for the BEAM-compat rationale.

// ---------------------------------------------------------------------------
// ProcessBifEntry / ProcessBifTable
// ---------------------------------------------------------------------------

/// All process-aware BIFs linked into this binary, collected from the
/// `ProcessBifRegistration` inventory.
///
/// Populated on first access by walking
/// `inventory::iter::<ProcessBifRegistration>()`, which gathers every
/// `#[bif(..., wants_process)]` submissions across all linked crates. Because `inventory` collects per binary, a production
/// node may see process BIF entries from sibling crates; an isolated
/// `dreamvm-bif-erlang` unit-test binary sees only its linked providers.
///
/// This replaces the hand-curated `&[ProcessBifEntry]` static array. It exists
/// for the consumers that walked that array by MFA -- the process-BIF resolver
/// (`BifTable::extend_process_bif_resolver`), `is_builtin`/`function_exported`
/// membership, and the xtask duplicate/gap sweeps. The runtime dispatch path is
/// [`ProcessBifTable`], which builds directly from the same inventory.
///
/// Membership means the linked binary has a native provider. The resolver and
/// `function_exported` use the same inventory for the `io:*` and `rand:*`
/// process BIFs that this crate supplies.
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub static PROCESS_BIF_REGISTRY: LazyLock<Vec<ProcessBifRegistration>> = LazyLock::new(|| {
    inventory::iter::<ProcessBifRegistration>()
        .copied()
        .collect()
});

/// The collected `#[bif(wants_env = true)]` registrations -- the Env-holding
/// pole of the process-context BIF surface.
///
/// A separate inventory from [`PROCESS_BIF_REGISTRY`] because the body
/// signature differs (`&mut dyn EnvOps` in place of the `(&Pid, &mut
/// ProcessTable)` pair), but folded into the SAME [`ProcessBifTable`] index
/// space, immediately AFTER the process registrations. That ordering is
/// load-bearing: `BifTable::extend_process_bif_resolver` assigns sentinel
/// indices by registry offset, so appending (never interleaving) keeps every
/// existing process-BIF slot index stable and gives each env BIF a slot the
/// same resolver can hint.
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub static ENV_BIF_REGISTRY: LazyLock<Vec<EnvBifRegistration>> =
    LazyLock::new(|| inventory::iter::<EnvBifRegistration>().copied().collect());

/// Process MFAs whose complete selected producer and consumer boundary is
/// lexical rather than term-slice based.
#[cfg(feature = "term-heap-kernel-migration")]
pub static SELECTED_PROCESS_BIF_REGISTRY: LazyLock<Vec<SelectedProcessBifRegistration>> =
    LazyLock::new(|| {
        inventory::iter::<SelectedProcessBifRegistration>()
            .copied()
            .collect()
    });

/// Link and initialize the selected process-BIF inventory without constructing
/// a duplicate dispatch table.
///
/// Final composition calls this before building the lexical resolver. The
/// returned count makes the inventory reference observable to the linker; the
/// later [`ProcessBifTable`] reuses this same `LazyLock` allocation.
#[cfg(feature = "term-heap-kernel-migration")]
#[must_use]
pub fn selected_process_bif_link_anchor() -> usize {
    SELECTED_PROCESS_BIF_REGISTRY.len()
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
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    cost_model: BifCostModel,
    #[cfg(feature = "term-heap-kernel-migration")]
    cost_model: SelectedBifCostModel,
    body: ProcessBifBody,
}

/// Cold inspection record for one resolved process-context BIF slot.
///
/// The runtime keeps this parallel to its compact dispatch slots. Tooling can
/// therefore inspect declaration metadata and construction-time provenance
/// without making the hot `cost`/`dispatch` slot carry identity strings.
#[derive(Debug, Clone, Copy)]
pub struct ProcessBifEntryView {
    /// Registration pole (`wants_process` or `wants_env`).
    pub pole: BifCostPole,
    /// BEAM module name.
    pub module: &'static str,
    /// BEAM function name.
    pub function: &'static str,
    /// BEAM arity.
    pub arity: u32,
    /// Executable model stored in the hot slot.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub cost_model: BifCostModel,
    /// Lexical model owned by a converted selected row.
    #[cfg(feature = "term-heap-kernel-migration")]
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

/// Which pole a process-context BIF's body belongs to.
///
/// Both poles need the executing process's identity and mutable node state;
/// they differ in HOW they receive it. `Table` is the original
/// `wants_process` shape (a `&Pid` and a raw `&mut dreamvm_process::ResidentOps<'_>`). `Env` is the
/// `wants_env` shape: one erased [`EnvOps`](dreamvm_bif_traits::EnvOps) handle
/// the interpreter builds from the executing process plus its `ProcessBifCtx`.
///
/// The interpreter branches on this to decide which borrow to hand the body --
/// [`ProcessBifTable::kind`] answers in one load, no vtable and no lookup.
#[derive(Clone, Copy)]
#[cfg(not(feature = "term-heap-kernel-migration"))]
enum ProcessBifBody {
    Table(ProcessBifFn),
    Env(EnvBifFn),
}

#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Clone, Copy)]
enum ProcessBifBody {
    Selected(SelectedProcessBifFn),
}

/// Which borrow a process-context BIF slot's body needs, as reported by
/// [`ProcessBifTable::kind`]. The interpreter's dispatch site reads this BEFORE
/// taking any borrow, then routes to [`ProcessBifTable::dispatch`] (the
/// `ProcessTable` path) or [`ProcessBifTable::dispatch_env`] (the `Env` path).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProcessBifKind {
    /// `#[bif(wants_process = true)]`: the body drives `&mut dreamvm_process::ResidentOps<'_>`.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    Table,
    /// A selected lexical process body.
    #[cfg(feature = "term-heap-kernel-migration")]
    SelectedTable,
    /// `#[bif(wants_env = true)]`: the body drives `&mut dyn EnvOps`.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    Env,
}

type ProcessBifArityIndex = HashMap<u32, usize>;
type ProcessBifFunctionIndex = HashMap<&'static str, ProcessBifArityIndex>;
type ProcessBifModuleIndex = HashMap<&'static str, ProcessBifFunctionIndex>;

/// Runtime dispatch table for process-aware BIFs.
///
/// Default builds collect `PROCESS_BIF_REGISTRY` and `ENV_BIF_REGISTRY`
/// and preserve the existing process and environment callback ABIs. Selected
/// builds collect only `SELECTED_PROCESS_BIF_REGISTRY`. A legacy inventory
/// contribution from any linked crate therefore cannot enter the selected
/// resolver or table.
pub struct ProcessBifTable {
    by_mfa: ProcessBifModuleIndex,
    slots: Vec<ProcessBifSlot>,
    inspection: Vec<ProcessBifEntryView>,
}

impl ProcessBifTable {
    /// Build the process table for the active provider.
    ///
    /// Default builds walk the legacy process and environment inventories.
    /// Selected builds walk only the lexical process inventory. The matching
    /// resolver uses the same provider-specific traversal and slot order.
    pub fn new() -> Self {
        Self::with_cost_overlay(EmbeddedBifCostOverlay::EMPTY)
    }

    /// Build both process-context poles against one executable-embedded cost
    /// overlay. Resolution is completed before the table is returned.
    pub fn with_cost_overlay(cost_overlay: EmbeddedBifCostOverlay) -> Self {
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        {
            Self::build(
                PROCESS_BIF_REGISTRY.iter().copied(),
                ENV_BIF_REGISTRY.iter().copied(),
                cost_overlay,
            )
        }
        #[cfg(feature = "term-heap-kernel-migration")]
        {
            Self::build(SELECTED_PROCESS_BIF_REGISTRY.iter().copied(), cost_overlay)
        }
    }

    /// Build the table from an explicit sequence of registrations.
    ///
    /// `new` delegates here with the global inventory; split out so the
    /// duplicate-MFA collision path is unit-testable with constructed input
    /// (the global inventory is collision-free by construction, so a collision
    /// cannot be provoked through `new`).
    ///
    /// A duplicate MFA is a framework-invariant violation and panics loudly,
    /// naming BOTH registration origins (`module_path!()` captured at each
    /// submission site). A cross-crate collision -- two crates both claiming one
    /// MFA -- is exactly what the two-origin message pinpoints; the old
    /// static-array path could only name the last writer.
    #[cfg(all(test, not(feature = "term-heap-kernel-migration")))]
    fn from_registrations(regs: impl IntoIterator<Item = ProcessBifRegistration>) -> Self {
        Self::build(regs, std::iter::empty(), EmbeddedBifCostOverlay::EMPTY)
    }

    #[cfg(all(test, not(feature = "term-heap-kernel-migration")))]
    fn from_registrations_with_overlay(
        process_regs: impl IntoIterator<Item = ProcessBifRegistration>,
        env_regs: impl IntoIterator<Item = EnvBifRegistration>,
        cost_overlay: EmbeddedBifCostOverlay,
    ) -> Self {
        Self::build(process_regs, env_regs, cost_overlay)
    }

    #[cfg(all(test, feature = "term-heap-kernel-migration"))]
    fn from_selected_registrations(
        regs: impl IntoIterator<Item = SelectedProcessBifRegistration>,
    ) -> Self {
        Self::build(regs, EmbeddedBifCostOverlay::EMPTY)
    }

    /// Build the table from both poles' registrations: the `wants_process`
    /// bodies first, then the `wants_env` ones.
    ///
    /// The order is load-bearing -- see [`ENV_BIF_REGISTRY`]. Both poles share
    /// ONE MFA namespace, so a `wants_env` BIF that claims an MFA a
    /// `wants_process` BIF already owns is the same duplicate-registration
    /// invariant violation as a collision within either pole, and panics with
    /// both origins named.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn build(
        process_regs: impl IntoIterator<Item = ProcessBifRegistration>,
        env_regs: impl IntoIterator<Item = EnvBifRegistration>,
        cost_overlay: EmbeddedBifCostOverlay,
    ) -> Self {
        cost_overlay.validate();
        let mut table = Self {
            by_mfa: HashMap::default(),
            slots: Vec::new(),
            inspection: Vec::new(),
        };
        // First-seen origin per MFA, kept only to name both sides of a
        // collision. Parallel to `by_mfa` (same keys); not stored on the slot
        // because the hot dispatch path never needs it.
        let mut origins: HashMap<(&'static str, &'static str, u32), &'static str> =
            HashMap::default();
        let entries = process_regs
            .into_iter()
            .map(|reg| {
                (
                    (reg.module, reg.function, reg.arity),
                    BifCostPole::Process,
                    reg.cost_model,
                    reg.cost_metadata,
                    ProcessBifBody::Table(reg.func),
                    reg.native_impl,
                    reg.origin,
                )
            })
            .chain(env_regs.into_iter().map(|reg| {
                (
                    (reg.module, reg.function, reg.arity),
                    BifCostPole::Env,
                    reg.cost_model,
                    reg.cost_metadata,
                    ProcessBifBody::Env(reg.func),
                    reg.native_impl,
                    reg.origin,
                )
            }));
        for (key, pole, source_model, cost_metadata, body, native_impl, origin) in entries {
            let (module, function, arity) = key;
            if let Some(first_origin) = origins.get(&key) {
                panic!(
                    "duplicate process BIF registration for {module}:{function}/{arity}: \
                     claimed by both `{first_origin}` and `{origin}`",
                );
            }
            origins.insert(key, origin);
            let idx = table.slots.len();
            table
                .by_mfa
                .entry(module)
                .or_default()
                .entry(function)
                .or_default()
                .insert(arity, idx);
            let resolved = cost_overlay.resolve(
                pole,
                module,
                function,
                arity,
                native_impl,
                origin,
                source_model,
                cost_metadata,
            );
            table.inspection.push(ProcessBifEntryView {
                pole,
                module,
                function,
                arity,
                cost_model: resolved.model,
                cost_metadata,
                resolved_cost_provenance: resolved.provenance,
                native_impl,
                origin,
            });
            table.slots.push(ProcessBifSlot {
                cost_model: resolved.model,
                body,
            });
        }
        table
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    fn build(
        selected_regs: impl IntoIterator<Item = SelectedProcessBifRegistration>,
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
            table
                .by_mfa
                .entry(reg.module)
                .or_default()
                .entry(reg.function)
                .or_default()
                .insert(reg.arity, idx);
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
                selected_cost_model: resolved.model,
                cost_metadata: reg.cost_metadata,
                resolved_cost_provenance: resolved.provenance,
                native_impl: reg.native_impl,
                origin: reg.origin,
            });
            table.slots.push(ProcessBifSlot {
                cost_model: resolved.model,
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

    /// Which borrow the body at `idx` needs. Read at the interpreter's dispatch
    /// site BEFORE any borrow is taken, so the site can build an `Env` only for
    /// the slots that want one. `None` for an out-of-range index.
    pub fn kind(&self, idx: usize) -> Option<ProcessBifKind> {
        self.slots.get(idx).map(|slot| match slot.body {
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            ProcessBifBody::Table(_) => ProcessBifKind::Table,
            #[cfg(feature = "term-heap-kernel-migration")]
            ProcessBifBody::Selected(_) => ProcessBifKind::SelectedTable,
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            ProcessBifBody::Env(_) => ProcessBifKind::Env,
        })
    }

    /// Return a branded process slot after table validation.
    #[cfg(feature = "term-heap-kernel-migration")]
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
    /// Every inspection row is installed into `by_mfa` by the same
    /// construction pass. The iterator therefore has the same availability
    /// semantics as [`Self::lookup`] without exposing slot indices or bodies.
    #[doc(hidden)]
    pub fn iter_native_mfas(&self) -> impl Iterator<Item = (&str, &str, u32)> + '_ {
        self.inspection
            .iter()
            .map(|entry| (entry.module, entry.function, entry.arity))
    }

    /// Evaluate the reduction cost for a process BIF against its live
    /// arguments. Dynamic registrations use their callback; flat registrations
    /// return the stored constant. `None` indicates an out-of-range index.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn cost(&self, idx: usize, args: &[Term]) -> Option<u32> {
        let slot = self.slots.get(idx)?;
        Some(slot.cost_model.evaluate(args))
    }

    /// Evaluate one converted process row against its lexical arguments.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub fn selected_cost(
        &self,
        idx: ProcessBifIndex,
        args: BifArgs<'_>,
    ) -> Result<u32, crate::dispatch::StatelessDispatchFault> {
        let slot = self.slots.get(idx.slot()).ok_or(
            crate::dispatch::StatelessDispatchFault::MissingEntry {
                index: idx.slot() as u32,
                inventory_len: self.slots.len(),
                extension_len: 0,
            },
        )?;
        let model = slot.cost_model;
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| model.evaluate(args))).map_err(
            |_| crate::dispatch::StatelessDispatchFault::CostCallbackPanicked {
                index: idx.slot() as u32,
            },
        )
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    fn selected_outcome_contract<'call>(
        idx: ProcessBifIndex,
        call: &NativeCall<'call>,
        outcome: &dreamvm_bif_traits::NativeOutcome<'call>,
    ) -> Result<(), crate::dispatch::StatelessDispatchFault> {
        let (name, synchronous) = match outcome {
            dreamvm_bif_traits::NativeOutcome::NotHandled => ("NotHandled", false),
            dreamvm_bif_traits::NativeOutcome::Return(_) => ("Return", true),
            dreamvm_bif_traits::NativeOutcome::Except(_) => ("Except", true),
            dreamvm_bif_traits::NativeOutcome::TrapFuture(_) => ("TrapFuture", false),
            dreamvm_bif_traits::NativeOutcome::YieldingBifStart(_) => ("YieldingBifStart", false),
            dreamvm_bif_traits::NativeOutcome::MailboxAwaitStart(_) => ("MailboxAwaitStart", false),
            dreamvm_bif_traits::NativeOutcome::ExitBuild(_) => ("ExitBuild", false),
        };
        let terminal_installed = call.terminal_installed();
        if synchronous != terminal_installed {
            return Err(crate::dispatch::StatelessDispatchFault::OutcomeContract {
                index: idx.slot() as u32,
                outcome: name,
                terminal_installed,
            });
        }
        Ok(())
    }

    /// Dispatch a process BIF by index.
    ///
    /// The body invocation is wrapped in [`std::panic::catch_unwind`], the same
    /// panic isolation [`crate::dispatch::BifTable::dispatch`] applies to the
    /// `BifFn` path: a panic inside a process-context BIF body (`spawn/3`,
    /// `monitor/2`, `exit/2`, ...) is converted to a catchable
    /// `error:rust_panic` rather than unwinding through the scheduler thread
    /// and crashing the whole VM. Resolving the index is still fail-fast: an
    /// out-of-range `idx` is a framework-invariant violation the interpreter
    /// cannot reach from valid user bytecode, so it stays a loud panic outside
    /// the catch.
    ///
    /// Mutating `ProcessTable` across the unwind means a body that panicked
    /// mid-mutation can leave the table partially updated -- a real cost the
    /// `AssertUnwindSafe` acknowledges. A torn table on one process's signal is
    /// strictly better than a dead VM that takes every process down with it
    /// (`docs/stewardship/resilience.md`: a crashing process is normal BEAM,
    /// a crashing VM is a bug); a panicking BIF body is itself the DREAM bug to
    /// fix, surfaced loudly in debug builds.
    ///
    /// # Panics
    ///
    /// Panics if `idx` is out of range for `self.slots`, or if the slot at
    /// `idx` is an `Env`-pole (`wants_env`) body rather than a `Table`-pole
    /// (`wants_process`) one -- both are framework-invariant violations the
    /// interpreter cannot reach from valid user bytecode, so they stay loud
    /// panics outside the `catch_unwind` boundary that isolates the BIF body
    /// itself.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn dispatch(
        &self,
        idx: usize,
        caller: &Pid,
        args: &[Term],
        residents: &mut ResidentOps<'_>,
    ) -> NativeOutcome {
        let slot = self.slots.get(idx).unwrap_or_else(|| {
            panic!(
                "ProcessBifTable index {} out of range (len {})",
                idx,
                self.slots.len()
            )
        });
        let ProcessBifBody::Table(func) = slot.body else {
            panic!(
                "ProcessBifTable::dispatch on an Env-pole slot ({idx}) -- the interpreter must \
                 consult `kind` and route a `wants_env` body to `dispatch_env`"
            );
        };
        Self::dispatch_isolated(|| func(caller, args, residents))
    }

    /// Dispatch one converted lexical process row.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub fn dispatch_selected<'call>(
        &self,
        idx: ProcessBifIndex,
        caller: &Pid,
        call: &mut NativeCall<'call>,
        args: BifArgs<'call>,
        process: &mut ProcessBifContext<'_>,
    ) -> Result<dreamvm_bif_traits::NativeOutcome<'call>, crate::dispatch::StatelessDispatchFault>
    {
        let slot = self.slots.get(idx.slot()).ok_or(
            crate::dispatch::StatelessDispatchFault::MissingEntry {
                index: idx.slot() as u32,
                inventory_len: self.slots.len(),
                extension_len: 0,
            },
        )?;
        let ProcessBifBody::Selected(func) = slot.body else {
            return Err(
                crate::dispatch::StatelessDispatchFault::ProcessBifSentinel {
                    index: idx.slot() as u32,
                },
            );
        };
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            func(caller, call, args, process)
        }));
        match outcome {
            Ok(outcome) => {
                if let Err(fault) = Self::selected_outcome_contract(idx, call, &outcome) {
                    let _ = process.take_effect();
                    return Err(fault);
                }
                if !process.effect_matches_outcome(&outcome) {
                    let _ = process.take_effect();
                    return Err(crate::dispatch::StatelessDispatchFault::OutcomeContract {
                        index: idx.slot() as u32,
                        outcome: "process_effect",
                        terminal_installed: call.terminal_installed(),
                    });
                }
                Ok(outcome)
            }
            Err(_) if !call.terminal_installed() => {
                let _ = process.take_effect();
                call.raise(ExceptionSpec::RustPanic).map_err(|rejection| {
                    crate::dispatch::StatelessDispatchFault::PanicExceptionInstall {
                        index: idx.slot() as u32,
                        rejection,
                    }
                })
            }
            Err(_) => {
                let _ = process.take_effect();
                Err(
                    crate::dispatch::StatelessDispatchFault::PanicAfterTerminal {
                        index: idx.slot() as u32,
                    },
                )
            }
        }
    }

    /// Dispatch an Env-holding (`wants_env`) process BIF by index.
    ///
    /// The `Env`-pole twin of [`Self::dispatch`]: same index space, same cost
    /// accounting, same panic isolation -- the body just receives the erased
    /// [`EnvOps`] handle instead of a raw
    /// `&mut dreamvm_process::ResidentOps<'_>`. The caller (the interpreter) owns constructing the
    /// `Env`, because only it can name the concrete `ProcessImpl` / `ProcessBifCtx`
    /// pair the `Env` borrows.
    ///
    /// # Panics
    ///
    /// Panics if `idx` is out of range for `self.slots`, or if the slot at
    /// `idx` is a `Table`-pole (`wants_process`) body rather than an
    /// `Env`-pole (`wants_env`) one -- the same framework-invariant
    /// violations [`Self::dispatch`] guards against, mirrored for the other
    /// pole.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn dispatch_env(&self, idx: usize, env: &mut dyn EnvOps, args: &[Term]) -> NativeOutcome {
        let slot = self.slots.get(idx).unwrap_or_else(|| {
            panic!(
                "ProcessBifTable index {} out of range (len {})",
                idx,
                self.slots.len()
            )
        });
        let ProcessBifBody::Env(func) = slot.body else {
            panic!(
                "ProcessBifTable::dispatch_env on a Table-pole slot ({idx}) -- the interpreter \
                 must consult `kind` and route a `wants_process` body to `dispatch`"
            );
        };
        Self::dispatch_isolated(|| func(env, args))
    }

    /// Invoke a process-BIF body `call`, isolating a panic into a typed
    /// `error:rust_panic` exception (same shape as
    /// [`crate::dispatch::BifTable::dispatch`]).
    ///
    /// Split out from [`Self::dispatch`] so the panic-isolation contract is
    /// unit-testable: the static `PROCESS_BIF_REGISTRY` holds no panicking
    /// body to drive through the public API, so the test passes a panicking
    /// closure directly. On a caught panic the offending process raises and
    /// the scheduler thread (and VM) survives.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn dispatch_isolated(call: impl FnOnce() -> NativeOutcome) -> NativeOutcome {
        match std::panic::catch_unwind(std::panic::AssertUnwindSafe(call)) {
            Ok(outcome) => outcome,
            Err(payload) => {
                // Report the payload. The daemon's panic hook deliberately
                // stays silent for a panic a `CaughtDispatch` guard is about to
                // isolate (resilience.md P6), so this log is the ONLY place the
                // message survives -- discarding it left "a DREAM bug happened
                // somewhere" as the entire diagnostic, in both build profiles.
                let message = payload
                    .downcast_ref::<&str>()
                    .copied()
                    .or_else(|| payload.downcast_ref::<String>().map(String::as_str))
                    .unwrap_or("<non-string panic payload>");
                tracing::error!(
                    panic = message,
                    "process BIF body panicked during dispatch; isolated to error:rust_panic \
                     so the scheduler thread and VM survive (the offending process raises \
                     instead). A panicking BIF body is a DREAM bug."
                );
                NativeOutcome::Except(crate::dispatch::rust_panic_exception())
            }
        }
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
mod tests {
    use super::*;
    use dreamvm_atom_table::AtomTable;
    use std::cell::RefCell;
    use std::sync::Arc;

    thread_local! {
        static TEST_IDENTITY_DOMAIN: RefCell<Option<dreamvm_term::VmIdentityDomain>> =
            const { RefCell::new(None) };
    }

    fn make_table() -> ProcessTable {
        make_table_with_atoms(Arc::new(AtomTable::default()))
    }

    fn make_table_with_atoms(atoms: Arc<AtomTable>) -> ProcessTable {
        let domain = dreamvm_term::VmIdentityDomain::new();
        TEST_IDENTITY_DOMAIN.with(|slot| *slot.borrow_mut() = Some(domain.clone()));
        ProcessTable::new_in_domain(atoms, domain)
    }

    struct CurrentVmGuard {
        previous: Option<Arc<crate::vm_registries::VmRegistries>>,
    }

    impl CurrentVmGuard {
        fn unnamed() -> Self {
            let previous = crate::vm_registries::current_vm();
            crate::vm_registries::set_current_vm(Arc::new(
                crate::vm_registries::VmRegistries::new(),
            ));
            Self { previous }
        }

        fn with_scheduler_counts(total: usize, online: usize) -> Self {
            assert!(online <= total);
            let previous = crate::vm_registries::current_vm();
            let vm = Arc::new(crate::vm_registries::VmRegistries::new());
            vm.total_schedulers
                .store(total, std::sync::atomic::Ordering::Relaxed);
            vm.online_schedulers
                .store(online, std::sync::atomic::Ordering::Relaxed);
            crate::vm_registries::set_current_vm(vm);
            Self { previous }
        }
    }

    impl Drop for CurrentVmGuard {
        fn drop(&mut self) {
            if let Some(previous) = self.previous.take() {
                crate::vm_registries::set_current_vm(previous);
            } else {
                crate::vm_registries::clear_current_vm();
            }
        }
    }

    fn with_test_domain<T>(f: impl FnOnce(&dreamvm_term::VmIdentityDomain) -> T) -> T {
        TEST_IDENTITY_DOMAIN.with(|slot| {
            let domain = slot.borrow();
            f(domain
                .as_ref()
                .expect("make_table must establish the test identity domain first"))
        })
    }

    fn internal_pid(pid: ErlPid) -> Pid {
        with_test_domain(|domain| {
            domain
                .mint_pid(pid.id(), pid.serial())
                .expect("test pid fields are valid")
        })
    }

    fn external_pid(pid: ErlPid) -> Pid {
        Pid::external(pid)
    }

    fn internal_ref(reference: ErlRef) -> Ref {
        with_test_domain(|domain| {
            domain
                .classify_ref(reference, None)
                .expect("source-erased test reference belongs to this domain")
        })
    }

    fn external_ref(reference: ErlRef) -> Ref {
        Ref::external(reference)
    }

    fn internal_port(port: ErlPort) -> Port {
        with_test_domain(|domain| domain.mint_port(port.id()).expect("test port id is valid"))
    }

    fn make_pid() -> Pid {
        static NEXT_TEST_PID_ID: std::sync::atomic::AtomicU32 =
            std::sync::atomic::AtomicU32::new(1 << 27);
        let id = NEXT_TEST_PID_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        with_test_domain(|domain| {
            domain
                .mint_pid(id, 0)
                .expect("generated test pid fields are valid")
        })
    }

    /// Unwrap a synchronously-returned `NativeOutcome::Return` value. The local
    /// (self-owned target) suspend / resume paths never trap, so their inner-BIF
    /// results are always `Return`; a `Trap` here is a bug in the test's setup
    /// (an accidental sibling-owned target).
    fn ret(outcome: NativeOutcome) -> Term {
        match outcome {
            NativeOutcome::Return(t) => t,
            other => panic!("expected NativeOutcome::Return, got {other:?}"),
        }
    }

    fn atom_term(table: &Arc<AtomTable>, s: &str) -> Term {
        let idx = table.intern(s).unwrap();
        Term::atom_indexed(idx)
    }

    #[test]
    fn atom_name_helpers_compare_canonical_atom_not_packed_bits() {
        let atom = erly_symbols::Atom::from_utf8(b"ok").unwrap();
        let idx_a = dreamvm_term::AtomIndex::pack(atom.clone(), 1, 0);
        let idx_b = dreamvm_term::AtomIndex::pack(atom, 99, 15);

        assert!(is_atom_named_idx(&idx_a, "ok"));
        assert!(is_atom_named_idx(&idx_b, "ok"));
        assert!(!is_atom_named_idx(&idx_a, "error"));
        assert!(is_atom_named(&Term::atom_indexed(idx_a), "ok"));
        assert!(!is_atom_named(&Term::int(0), "ok"));
    }

    /// The collected `PROCESS_BIF_REGISTRY` view and the dispatch table agree:
    /// every registration resolves in `ProcessBifTable`. Guards against a
    /// collection/dispatch skew after the static array's retirement (both now
    /// read the same inventory, so this must hold by construction).
    #[test]
    fn collected_registry_agrees_with_dispatch_table() {
        let t = ProcessBifTable::new();
        for reg in PROCESS_BIF_REGISTRY.iter() {
            assert!(
                t.lookup(reg.module, reg.function, reg.arity).is_some(),
                "{}:{}/{} is in the collected registry but not the dispatch table",
                reg.module,
                reg.function,
                reg.arity,
            );
        }
        // The macro-suppression is fully lifted: the erlang test binary sees
        // the full native process surface. `erlang:garbage_collect/1` is
        // intentionally absent because OTP implements it in `erlang.erl`.
        assert!(
            PROCESS_BIF_REGISTRY.len() >= 117,
            "expected >= 117 collected process BIFs, got {}",
            PROCESS_BIF_REGISTRY.len(),
        );
    }

    // -----------------------------------------------------------------------
    // Panic isolation on the process-context dispatch chokepoint.
    //
    // The sibling of the BifTable::dispatch isolation: a panicking
    // process-BIF body (spawn/3, monitor/2, exit/2, ...) must surface as a
    // catchable error:rust_panic, not unwind through the scheduler thread and
    // crash the VM. The static PROCESS_BIF_REGISTRY holds no panicking body to
    // drive through the public dispatch() API, so the contract is exercised
    // through the extracted `dispatch_isolated` seam with a panicking closure.
    // -----------------------------------------------------------------------

    #[test]
    fn dispatch_isolates_a_panicking_process_bif_body_into_a_typed_error() {
        // Pre-fix: (entry.func)(...) ran without catch_unwind, so a panicking
        // body unwound through dispatch -> the scheduler thread -> killed the
        // VM. Post-fix: the panic is caught and returned as
        // Err(error:rust_panic); this test process survives and the
        // interpreter's Err(exc) arm crashes only the offending process.
        let result = ProcessBifTable::dispatch_isolated(|| {
            panic!("simulated process-BIF body panic reachable from user bytecode");
        });

        let exc = result.into_sync_result().expect_err(
            "a panicking process-BIF body must surface as Err(Exception), not unwind through \
             dispatch",
        );
        assert_eq!(
            exc.class,
            dreamvm_error::Class::Error,
            "an isolated process-BIF-body panic raises class error (OTP NIF-panic discipline)"
        );
        match exc.value.view() {
            ReprView::Atom(a) => assert_eq!(
                a.atom().as_str(),
                "rust_panic",
                "the isolated panic must raise error:rust_panic (same shape as BifTable::dispatch)"
            ),
            other => panic!("expected an atom reason, got {other:?}"),
        }
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    mod selected_effect_transactionality {
        use super::*;
        use dreamvm_bif_traits::{
            BifArgAccessRejection, NativeCallBackend, NativeCallBrand, RegionTermRefPairVisitor,
            RegionTermRefVisitor, TermScope, TermScopeBackend,
        };

        struct EmptyArgs;

        impl TermScopeBackend for EmptyArgs {
            fn argument_count(&self) -> usize {
                0
            }

            fn with_argument(
                &self,
                index: usize,
                _visitor: &mut dyn RegionTermRefVisitor,
            ) -> Result<(), BifArgAccessRejection> {
                Err(BifArgAccessRejection::OutOfRange { index, len: 0 })
            }

            fn with_argument_pair(
                &self,
                left: usize,
                _right: usize,
                _visitor: &mut dyn RegionTermRefPairVisitor,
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
        struct RecordingCall {
            exception: Option<ExceptionSpec>,
        }

        impl NativeCallBackend for RecordingCall {
            fn retain_pin(
                &mut self,
                _value: dreamvm_term::RegionSetPinnedTerm,
            ) -> Result<usize, dreamvm_bif_traits::NativeCallBackendRejection> {
                Err(dreamvm_bif_traits::NativeCallBackendRejection::Invariant)
            }

            fn install_return_argument(&mut self, _index: usize) -> bool {
                false
            }

            fn install_return_term(&mut self, _value: dreamvm_term::RegionSetPinnedTerm) -> bool {
                false
            }

            fn install_return_build(
                &mut self,
                _arguments: &[usize],
                _pins: &[usize],
                _plan: dreamvm_term::PreparedTermBuildPlan,
            ) -> Result<(), dreamvm_bif_traits::NativeCallBackendRejection> {
                Err(dreamvm_bif_traits::NativeCallBackendRejection::Invariant)
            }

            fn install_exception(
                &mut self,
                exception: ExceptionSpec,
                _value: Option<dreamvm_term::RegionSetPinnedTerm>,
            ) -> bool {
                self.exception = Some(exception);
                true
            }
        }

        fn select_system_effect(process: &mut ProcessBifContext<'_>, caller: &Pid) {
            process
                .select_system_task(
                    caller.clone(),
                    caller.clone(),
                    dreamvm_process::SystemTaskKind::GarbageCollect {
                        mode: dreamvm_process::GcRequest::Major,
                    },
                    0,
                )
                .expect("one test effect slot is empty");
        }

        fn effect_then_panic<'call>(
            caller: &Pid,
            _call: &mut NativeCall<'call>,
            _args: BifArgs<'call>,
            process: &mut ProcessBifContext<'_>,
        ) -> dreamvm_bif_traits::NativeOutcome<'call> {
            select_system_effect(process, caller);
            panic!("effect then panic")
        }

        fn effect_then_terminal_then_panic<'call>(
            caller: &Pid,
            call: &mut NativeCall<'call>,
            _args: BifArgs<'call>,
            process: &mut ProcessBifContext<'_>,
        ) -> dreamvm_bif_traits::NativeOutcome<'call> {
            select_system_effect(process, caller);
            let _ = call.raise(ExceptionSpec::Badarg);
            panic!("effect then terminal then panic")
        }

        fn effect_then_except<'call>(
            caller: &Pid,
            call: &mut NativeCall<'call>,
            _args: BifArgs<'call>,
            process: &mut ProcessBifContext<'_>,
        ) -> dreamvm_bif_traits::NativeOutcome<'call> {
            select_system_effect(process, caller);
            call.raise(ExceptionSpec::Badarg)
                .expect("exception terminal installs")
        }

        fn registration(
            function: &'static str,
            func: SelectedProcessBifFn,
        ) -> SelectedProcessBifRegistration {
            SelectedProcessBifRegistration {
                module: "effect_test",
                function,
                arity: 0,
                cost_model: SelectedBifCostModel::Constant(1),
                cost_metadata: BifCostMetadata::legacy(),
                func,
                origin: module_path!(),
                native_impl: env!("CARGO_PKG_NAME"),
            }
        }

        #[derive(Debug, PartialEq, Eq)]
        enum ProbeOutcome {
            Except,
            PanicAfterTerminal,
            ProcessEffectFault,
            Other,
        }

        fn dispatch_probe(
            func: SelectedProcessBifFn,
        ) -> (ProbeOutcome, Option<ExceptionSpec>, bool) {
            let table = ProcessBifTable::from_selected_registrations([registration("probe", func)]);
            let index = table.lookup("effect_test", "probe", 0).unwrap();
            let index = table.selected_index(index).unwrap();
            let mut residents = make_table();
            let caller = residents.spawn(dreamvm_process::SpawnOpts::default());
            let mut ops = ResidentOps::bind(&mut residents, None);
            let mut process = ProcessBifContext::from_resident_ops(&mut ops);
            let brand = NativeCallBrand::new();
            let arguments = EmptyArgs;
            let args = BifArgs::from_scope(TermScope::from_backend(&brand, &arguments));
            let mut recording = RecordingCall::default();
            let mut call = NativeCall::from_backend(&brand, &mut recording);
            let result = table.dispatch_selected(index, &caller, &mut call, args, &mut process);
            drop(call);
            let effect_cleared = process.take_effect().is_none();
            let outcome = match result {
                Ok(dreamvm_bif_traits::NativeOutcome::Except(_)) => ProbeOutcome::Except,
                Err(crate::dispatch::StatelessDispatchFault::PanicAfterTerminal { .. }) => {
                    ProbeOutcome::PanicAfterTerminal
                }
                Err(crate::dispatch::StatelessDispatchFault::OutcomeContract {
                    outcome: "process_effect",
                    ..
                }) => ProbeOutcome::ProcessEffectFault,
                _ => ProbeOutcome::Other,
            };
            (outcome, recording.exception, effect_cleared)
        }

        #[test]
        fn process_effect_is_cleared_on_panic_and_except_contract_faults() {
            let (before_terminal, exception, cleared) = dispatch_probe(effect_then_panic);
            assert_eq!(before_terminal, ProbeOutcome::Except);
            assert_eq!(exception, Some(ExceptionSpec::RustPanic));
            assert!(cleared);

            let (after_terminal, exception, cleared) =
                dispatch_probe(effect_then_terminal_then_panic);
            assert_eq!(after_terminal, ProbeOutcome::PanicAfterTerminal);
            assert_eq!(exception, Some(ExceptionSpec::Badarg));
            assert!(cleared);

            let (except, exception, cleared) = dispatch_probe(effect_then_except);
            assert_eq!(except, ProbeOutcome::ProcessEffectFault);
            assert_eq!(exception, Some(ExceptionSpec::Badarg));
            assert!(cleared);
        }
    }

    #[test]
    fn mailbox_await_cleanup_requires_the_exact_caller_domain() {
        let mut table = make_table();
        let caller = table.spawn(SpawnOpts::default());
        let target = table.spawn(SpawnOpts::default());
        let alias = table.mint_ref();
        let monitor = table.mint_ref();
        assert!(table.insert_alias(alias.clone(), caller.clone()));

        let spec = dreamvm_error::MailboxAwait::new([monitor.clone()], None).with_monitor_cleanup(
            monitor,
            target,
            Some(alias.clone()),
        );
        let (id, serial) = caller
            .local_parts(table.identity_domain())
            .expect("spawned caller belongs to the table");
        let foreign_domain = dreamvm_term::VmIdentityDomain::new();
        let foreign_caller = foreign_domain
            .mint_pid(id, serial)
            .expect("matching visible pid fields are valid");

        cleanup_mailbox_await(
            &foreign_caller,
            &spec,
            &mut dreamvm_process::ResidentOps::bind(&mut table, None),
        );
        assert_eq!(
            table.resolve_alias(&alias),
            Some(caller.clone()),
            "a foreign wrapper with matching visible fields must not release local state"
        );

        cleanup_mailbox_await(
            &caller,
            &spec,
            &mut dreamvm_process::ResidentOps::bind(&mut table, None),
        );
        assert!(
            table.resolve_alias(&alias).is_none(),
            "the exact local caller releases its protocol-owned alias"
        );
    }

    // -----------------------------------------------------------------------
    // erlang:ref_to_list/1, pid_to_list/1, port_to_list/1
    // -----------------------------------------------------------------------

    fn make_named_table(node: &str) -> ProcessTable {
        make_named_table_with_creation(node, 4)
    }

    fn make_named_table_with_creation(node: &str, creation: u32) -> ProcessTable {
        let domain = dreamvm_term::VmIdentityDomain::new();
        let token = domain.begin_distribution_incarnation().unwrap();
        let node = erly_symbols::NodeName::parse(node).unwrap();
        let mut reservation = dreamvm_term::NodeIdentityReservation::select(node, creation);
        domain
            .activate_distribution(&token, &mut reservation)
            .unwrap();
        let table = ProcessTable::new_in_domain(Arc::new(AtomTable::default()), domain);
        TEST_IDENTITY_DOMAIN
            .with(|slot| *slot.borrow_mut() = Some(table.identity_domain().clone()));
        table
    }

    /// RAII guard that puts the VM-global distribution state into a "distributed,
    /// `peer` connected" posture for the duration of a test, then tears it down.
    ///
    /// The cross-node `dist_spawn_request` / `monitor(process, {Name, Node})`
    /// BIFs short-circuit to an immediate `noconnection` (or `badarg` when not
    /// alive) unless the target node is in the connection pool snapshot and the
    /// VM is alive -- the OTP `erts_dsig_prepare` NOT_ALIVE / NOT_CONNECTED gate.
    /// Tests that assert the daemon-flush *queue* path therefore have to seed the
    /// connected posture.
    ///
    /// Installs a fresh per-test `VmRegistries` via `set_current_vm` so the
    /// `is_alive` flag, node pool, and disconnect queue the guard writes (via
    /// `current_or_fallback`) are test-private; parallel test threads see
    /// distinct Arcs, so no serialisation is needed. Replaces the former
    /// `test_global_lock` now that every lifecycle static is per-VM.
    struct ConnectedPeerGuard {
        _connection: dreamvm_term::VmNodeConnectionLease,
    }

    impl ConnectedPeerGuard {
        fn new(peer: &str) -> Self {
            let domain = dreamvm_term::VmIdentityDomain::new();
            let vm = std::sync::Arc::new(
                crate::vm_registries::VmRegistries::with_spawn_defaults_environment_and_identity(
                    std::sync::Arc::new(dreamvm_process::SpawnDefaultsStore::new()),
                    std::sync::Arc::new(dreamvm_resources::env_store::EnvStore::from_host()),
                    domain.clone(),
                ),
            );
            crate::vm_registries::set_current_vm(std::sync::Arc::clone(&vm));
            crate::lifecycle::set_is_alive_override(true);
            let connection = domain
                .prepare_node_entry(peer.parse().unwrap())
                .unwrap()
                .commit_pending()
                .publish_connection(7, dreamvm_term::VmNodeVisibility::Visible)
                .unwrap();
            ConnectedPeerGuard {
                _connection: connection,
            }
        }
    }

    impl Drop for ConnectedPeerGuard {
        fn drop(&mut self) {
            crate::vm_registries::clear_current_vm();
        }
    }

    // C6: the shared remote-name-monitor setup (called by both `monitor/2`'s
    // remote arm and the native `Env::monitor_name` verb) queues the outbound
    // name-target monitor and records the watcher-side `{Name, Node}` DOWN
    // bookkeeping.
    #[test]
    fn setup_remote_name_monitor_queues_and_records_the_watcher_bookkeeping() {
        let _guard = ConnectedPeerGuard::new("worker@host");
        let mut pt = make_table();
        let watcher = pt.spawn(dreamvm_process::SpawnOpts::default());

        let name_term = Term::atom("planner".parse().unwrap());
        let node_term = Term::atom("worker@host".parse().unwrap());
        let (ReprView::Atom(name_idx), ReprView::Atom(node_idx)) =
            (name_term.view(), node_term.view())
        else {
            unreachable!("both are atoms");
        };
        let mref = fresh_ref(&dreamvm_process::ResidentOps::bind(&mut pt, None));

        setup_remote_name_monitor(
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
            &watcher,
            name_idx,
            node_idx,
            &mref,
        )
        .expect("distribution is alive (ConnectedPeerGuard), so setup succeeds");

        assert_eq!(
            pt.pending_dist_monitors.len(),
            1,
            "one outbound monitor queued"
        );
        let pm = &pt.pending_dist_monitors[0];
        assert_eq!(pm.ref_, mref);
        assert!(matches!(
            &pm.target,
            dreamvm_process::DistMonitorTarget::Name { node, name }
                if node.as_str() == "worker@host" && name.as_str() == "planner"
        ));

        let watcher_proc = pt.get(&watcher).expect("watcher exists");
        let rare = watcher_proc
            .rare_opt()
            .expect("bookkeeping created rare state");
        assert!(
            rare.monitors_out.contains_key(&mref),
            "monitors_out records the ref for demonitor/1,2"
        );
        assert!(matches!(
            rare.monitors_out.get(&mref),
            Some(OutgoingMonitorTarget::Name {
                name,
                node,
                resolved_local_pid: None,
            }) if name.atom().as_str() == "planner" && node.atom().as_str() == "worker@host"
        ));
    }

    // C6: a remote-name monitor on a non-distributed node is `error:badarg`
    // (OTP's tuple-form unnamed-node precheck) and queues NOTHING.
    #[test]
    fn setup_remote_name_monitor_on_a_non_distributed_node_is_badarg() {
        let mut pt = make_table();
        let watcher = pt.spawn(dreamvm_process::SpawnOpts::default());
        let name_term = Term::atom("planner".parse().unwrap());
        let node_term = Term::atom("worker@host".parse().unwrap());
        let (ReprView::Atom(name_idx), ReprView::Atom(node_idx)) =
            (name_term.view(), node_term.view())
        else {
            unreachable!("both are atoms");
        };
        let mref = fresh_ref(&dreamvm_process::ResidentOps::bind(&mut pt, None));
        assert!(
            setup_remote_name_monitor(
                &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
                &watcher,
                name_idx,
                node_idx,
                &mref
            )
            .is_err(),
            "not-alive -> badarg"
        );
        assert!(
            pt.pending_dist_monitors.is_empty(),
            "a rejected setup leaks no queued monitor"
        );
    }

    // -----------------------------------------------------------------------
    // erlang:send/2
    // -----------------------------------------------------------------------

    // -----------------------------------------------------------------------
    // erlang:send/3
    // -----------------------------------------------------------------------

    // -----------------------------------------------------------------------
    // erlang:link/1 and erlang:unlink/1
    // -----------------------------------------------------------------------









    // -----------------------------------------------------------------------
    // Outbound cross-node exit/link/unlink (Gate-1 gap):
    // link/1, unlink/1, exit/2 to a REMOTE pid park a PendingDist* entry for
    // the daemon to flush as DOP_LINK / DOP_UNLINK_ID / DOP_EXIT2, and
    // maintain the local link-table half so a later peer death delivers EXIT.
    // OTP: `bif.c::link_opt` (is_external_pid branch), `bif.c::unlink_1`,
    // `bif.c::exit_2` -> `erts_dsig_send_{link,unlink,exit2}`.
    // -----------------------------------------------------------------------

    fn remote_pid(num: u32) -> Pid {
        let remote_node: erly_symbols::Atom = "n2@host".parse().unwrap();
        external_pid(erly_symbols::Pid::new(remote_node, num, 0, 1))
    }

















    /// Construct a dead PID that is not in the process table.
    fn make_dead_pid() -> Pid {
        use erly_symbols::Atom;
        let node = "nonode@nohost".parse::<Atom>().expect("valid atom");
        internal_pid(erly_symbols::Pid::new(node, 9999, 9999, 0))
    }





    // -----------------------------------------------------------------------
    // erlang:exit/2
    // -----------------------------------------------------------------------





    // -----------------------------------------------------------------------
    // erlang:exit/3 [priority]  (EEP-76 -- alias-only priority)
    // -----------------------------------------------------------------------



















    // -----------------------------------------------------------------------
    // erlang:monitor/2
    // -----------------------------------------------------------------------



    /// Extract the object (4th element) of the single `{'DOWN', Ref, process,
    /// Object, Reason}` message in a process's mailbox.
    fn sole_down_object(pt: &ProcessTable, pid: &Pid) -> Term {
        let proc = pt.get(pid).expect("process exists");
        let msgs = proc.inbox.peek_all();
        assert_eq!(msgs.len(), 1, "expected exactly one DOWN message");
        let ReprView::Tuple(elems) = msgs[0].view() else {
            panic!("DOWN message must be a tuple, got {:?}", msgs[0]);
        };
        assert_eq!(elems.len(), 5, "DOWN tuple must be a 5-tuple");
        assert!(is_atom_named(&elems[0], "DOWN"));
        elems[3].clone()
    }

    // -----------------------------------------------------------------------
    // erts_internal:is_process_alive/2
    // -----------------------------------------------------------------------

    /// `erts_internal:is_process_alive/2` has no old-incarnation arm: OTP's
    /// guard is `!is_internal_pid(ARG1) || !is_internal_ordinary_ref(ARG2)`, so
    /// any external pid is `badarg`. It is only reached from the preloaded
    /// wrapper that the internal-pid trap arm of `is_process_alive_1` calls.
    #[test]
    fn erts_internal_is_process_alive_2_rejects_any_external_pid() {
        let mut pt = make_table();
        let caller = pt.spawn(SpawnOpts::default());
        let reply_ref = Term::reference(fresh_ref(&dreamvm_process::ResidentOps::bind(
            &mut pt, None,
        )));
        let foreign = Term::pid(dreamvm_term::Pid::external(erly_symbols::Pid::new(
            pt.local_node(),
            1,
            0,
            u32::MAX,
        )));
        assert!(
            bif_erts_internal_is_process_alive_2_inner(
                &caller,
                foreign,
                reply_ref,
                &mut dreamvm_process::ResidentOps::bind(&mut pt, None)
            )
            .is_err(),
            "the /2 form badargs on any external pid"
        );
    }

    // -----------------------------------------------------------------------
    // Exiting-state gates on process-introspection BIFs
    //
    // OTP routes `process_info`, `link`, `monitor`, `unlink`, `exit/2`
    // through `ERTS_PSFLG_EXITING` checks (see
    // `erts/emulator/beam/erl_bif_info.c::process_info_aux` and
    // `erl_proc_sig_queue.c`). DREAM approximates by treating
    // `ProcessStatus::Exiting(_)` as not-alive via
    // `ProcessTable::is_alive`. These tests pin the observable behaviour
    // for each BIF using a direct transition to `Exiting`.
    // -----------------------------------------------------------------------

    /// Helper: spawn a process and force it into the Exiting state.
    fn make_exiting_pid(pt: &mut ProcessTable) -> Pid {
        let target = pt.spawn(SpawnOpts::default());
        if let Some(proc) = pt.get_mut(&target) {
            proc.transition_to_exiting(
                dreamvm_process::ExitReason::Abnormal(Term::int(1)).as_exit_status(),
            );
        }
        target
    }









    // -----------------------------------------------------------------------
    // erlang:cancel_timer/2
    // -----------------------------------------------------------------------

    #[test]
    fn cancel_timer_with_no_timer_returns_false() {
        let mut pt = make_table();
        let caller = make_pid();
        let r = fresh_ref(&dreamvm_process::ResidentOps::bind(&mut pt, None));
        let ref_term = Term::reference(r);

        let result = ret(bif_cancel_timer_inner(
            &caller,
            ref_term,
            Term::nil(),
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap());
        assert!(
            is_atom_named(&result, "false"),
            "cancel_timer must return false when no timer exists"
        );
    }

    #[test]
    fn cancel_timer_non_ref_raises_badarg() {
        let mut pt = make_table();
        let caller = make_pid();
        let err = bif_cancel_timer_inner(
            &caller,
            Term::from(42i64),
            Term::nil(),
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap_err();
        assert!(matches!(err.class, dreamvm_error::Class::Error));
    }

    #[test]
    fn cancel_timer_async_true_returns_ok() {
        // {async, true} (default info=true): per OTP
        // `erts/emulator/beam/erl_hl_timer.c`, the call returns `ok`
        // synchronously and a `{cancel_timer, Ref, Result}` info message is
        // delivered later. Here the ref is for no live timer, so the info
        // message carries `false`. gen_server's `cancel_timer/1`
        // (lib/stdlib/src/gen_server.erl:2351) asserts
        // `ok = erlang:cancel_timer(TRef, [{async, true}, {info, false}])`.
        let mut pt = make_table();
        let caller = make_pid();
        let at = AtomTable::default();
        let r = fresh_ref(&dreamvm_process::ResidentOps::bind(&mut pt, None));
        let ref_term = Term::reference(r);
        // Build [{async, true}] option list.
        let async_atom = Term::atom_indexed(at.intern("async").unwrap());
        let true_atom = Term::atom_indexed(at.intern("true").unwrap());
        let opt = Term::tuple(vec![async_atom, true_atom]);
        let opts = Term::cons(opt, Term::nil());

        let result = ret(bif_cancel_timer_inner(
            &caller,
            ref_term,
            opts,
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap());
        // Expect `ok` (async path return) -- not `false` (sync path return).
        assert!(
            matches!(result.view(), ReprView::Atom(a) if a.atom().as_str() == "ok"),
            "cancel_timer with {{async, true}} must return `ok` synchronously, got: {result:?}"
        );
    }

    #[test]
    fn cancel_timer_async_false_returns_false() {
        // {async, false} is the synchronous path -- accepted.
        let mut pt = make_table();
        let caller = make_pid();
        let at = AtomTable::default();
        let r = fresh_ref(&dreamvm_process::ResidentOps::bind(&mut pt, None));
        let ref_term = Term::reference(r);
        let async_atom = Term::atom_indexed(at.intern("async").unwrap());
        let false_atom = Term::atom_indexed(at.intern("false").unwrap());
        let opt = Term::tuple(vec![async_atom, false_atom]);
        let opts = Term::cons(opt, Term::nil());

        let result = ret(bif_cancel_timer_inner(
            &caller,
            ref_term,
            opts,
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap());
        assert!(
            is_atom_named(&result, "false"),
            "cancel_timer with {{async, false}} must return false (no timer set)"
        );
    }

    // -----------------------------------------------------------------------
    // start_timer / read_timer / cancel_timer round-trips (real wheel)
    // -----------------------------------------------------------------------

    /// A pid `Term` destination for a timer (the pid need not be live in the
    /// table for the wheel-level round-trip; delivery is tested at the
    /// scheduler layer).
    fn dest_pid_term() -> Term {
        Term::pid(make_pid())
    }

    #[test]
    fn cancel_timer_async_info_delivers_info_message_to_caller() {
        // {async, true} with default info=true: returns `ok` synchronously and
        // delivers `{cancel_timer, Ref, Result}` to the caller's mailbox.
        // OTP `erl_hl_timer.c` `send_async_info` / `no_timer_result`.
        let mut pt = make_table();
        // Caller must be live in the table to receive the info message.
        let caller_pid = pt.spawn(SpawnOpts::default());
        let caller = caller_pid.clone();
        let at = AtomTable::default();
        let r = fresh_ref(&dreamvm_process::ResidentOps::bind(&mut pt, None));
        let ref_term = Term::reference(r);
        let async_atom = Term::atom_indexed(at.intern("async").unwrap());
        let true_atom = Term::atom_indexed(at.intern("true").unwrap());
        let opt = Term::tuple(vec![async_atom, true_atom]);
        let opts = Term::cons(opt, Term::nil());

        let result = ret(bif_cancel_timer_inner(
            &caller,
            ref_term,
            opts,
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap());
        assert!(
            is_atom_named(&result, "ok"),
            "async returns ok synchronously"
        );

        // The caller's mailbox must hold {cancel_timer, Ref, false}.
        let proc = pt.get(&caller_pid).expect("caller live");
        let msgs = proc.inbox.peek_all();
        let msg = msgs
            .first()
            .expect("async+info must deliver an info message");
        match msg.view() {
            ReprView::Tuple(elems) if elems.len() == 3 => {
                assert!(is_atom_named(&elems[0], "cancel_timer"));
                assert!(matches!(elems[1].view(), ReprView::Ref(_)));
                assert!(
                    is_atom_named(&elems[2], "false"),
                    "no live timer -> result is false"
                );
            }
            other => panic!("expected {{cancel_timer, Ref, false}}, got {other:?}"),
        }
    }

    #[test]
    fn cancel_timer_async_info_false_returns_ok_with_no_message() {
        // {async, true}, {info, false}: returns `ok`, delivers nothing
        // (the gen_server cancel_timer/1 path).
        let mut pt = make_table();
        let caller_pid = pt.spawn(SpawnOpts::default());
        let caller = caller_pid.clone();
        let at = AtomTable::default();
        let r = fresh_ref(&dreamvm_process::ResidentOps::bind(&mut pt, None));
        let ref_term = Term::reference(r);
        let mk = |k: &str, v: &str| {
            Term::tuple(vec![
                Term::atom_indexed(at.intern(k).unwrap()),
                Term::atom_indexed(at.intern(v).unwrap()),
            ])
        };
        let opts = Term::cons(
            mk("async", "true"),
            Term::cons(mk("info", "false"), Term::nil()),
        );

        let result = ret(bif_cancel_timer_inner(
            &caller,
            ref_term,
            opts,
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap());
        assert!(is_atom_named(&result, "ok"));
        let proc = pt.get(&caller_pid).expect("caller live");
        assert_eq!(
            proc.inbox.message_len(),
            0,
            "{{info, false}} must suppress the info message"
        );
    }

    #[test]
    fn read_timer_unknown_option_raises_badarg() {
        let mut pt = make_table();
        let caller = make_pid();
        let at = AtomTable::default();
        let r = fresh_ref(&dreamvm_process::ResidentOps::bind(&mut pt, None));
        let ref_term = Term::reference(r);
        let bogus = Term::tuple(vec![
            Term::atom_indexed(at.intern("bogus").unwrap()),
            Term::atom_indexed(at.intern("true").unwrap()),
        ]);
        let opts = Term::cons(bogus, Term::nil());
        let err = bif_read_timer_inner(
            &caller,
            ref_term,
            opts,
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap_err();
        assert!(matches!(err.class, dreamvm_error::Class::Error));
    }

    #[test]
    fn read_timer_rejects_cancel_only_info_option() {
        let mut pt = make_table();
        let caller = make_pid();
        let at = AtomTable::default();
        let ref_term = Term::reference(fresh_ref(&dreamvm_process::ResidentOps::bind(
            &mut pt, None,
        )));
        let info = Term::tuple(vec![
            Term::atom_indexed(at.intern("info").unwrap()),
            Term::atom_indexed(at.intern("false").unwrap()),
        ]);
        let opts = Term::cons(info, Term::nil());

        let err = bif_read_timer_inner(
            &caller,
            ref_term,
            opts,
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .expect_err("read_timer/2 accepts only the async option");
        assert!(matches!(err.class, dreamvm_error::Class::Error));
    }

    #[test]
    fn read_timer_async_option_returns_ok_and_delivers_result_message() {
        let mut pt = make_table();
        let caller = pt.spawn(SpawnOpts::default());
        let at = AtomTable::default();
        let timer_ref = Term::reference(fresh_ref(&dreamvm_process::ResidentOps::bind(
            &mut pt, None,
        )));
        let async_opt = Term::tuple(vec![
            Term::atom_indexed(at.intern("async").unwrap()),
            Term::atom_indexed(at.intern("true").unwrap()),
        ]);

        let result = ret(bif_read_timer_inner(
            &caller,
            timer_ref.clone(),
            Term::cons(async_opt, Term::nil()),
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .expect("{async, true} is read_timer/2's supported option"));
        assert!(is_atom_named(&result, "ok"));

        let messages = pt.get(&caller).unwrap().inbox.peek_all();
        let ReprView::Tuple(parts) = messages[0].view() else {
            panic!("read_timer async reply must be a tuple")
        };
        assert_eq!(parts.len(), 3);
        assert!(is_atom_named(&parts[0], "read_timer"));
        assert_eq!(parts[1], timer_ref);
        assert!(is_atom_named(&parts[2], "false"));
    }

    #[test]
    fn process_bif_table_lookup_finds_migrated_bifs() {
        let t = ProcessBifTable::new();
        assert!(t.lookup("erlang", "self", 0).is_some());
        assert!(t.lookup("erlang", "send", 2).is_some());
        assert!(t.lookup("erlang", "spawn", 3).is_some());
    }

    #[test]
    fn process_bif_table_lookup_finds_v3_bifs() {
        let t = ProcessBifTable::new();
        assert!(t.lookup("erlang", "spawn_link", 3).is_some());
        assert!(t.lookup("erlang", "link", 1).is_some());
        assert!(t.lookup("erlang", "unlink", 1).is_some());
        assert!(t.lookup("erlang", "exit", 2).is_some());
        assert!(t.lookup("erlang", "monitor", 2).is_some());
        assert!(t.lookup("erlang", "monitor", 3).is_some());
        assert!(t.lookup("erlang", "process_flag", 2).is_some());
        assert!(t.lookup("erlang", "process_info", 2).is_some());
        assert!(t.lookup("erlang", "function_exported", 3).is_some());
        assert!(t.lookup("erlang", "cancel_timer", 2).is_some());
        assert!(t.lookup("erlang", "send", 3).is_some());
        // v0.4 send_after BIFs.
        assert!(t.lookup("erlang", "send_after", 3).is_some());
        assert!(t.lookup("erlang", "send_after", 4).is_some());
    }

    #[test]
    fn process_bif_table_lookup_unknown_returns_none() {
        let t = ProcessBifTable::new();
        assert!(t.lookup("erlang", "nonexistent", 0).is_none());
    }

    #[test]
    fn process_and_env_poles_resolve_the_same_embedded_overlay_at_construction() {
        fn process_body(
            _caller: &Pid,
            _args: &[Term],
            _table: &mut dreamvm_process::ResidentOps<'_>,
        ) -> NativeOutcome {
            NativeOutcome::Return(Term::nil())
        }
        fn env_body(_env: &mut dyn EnvOps, _args: &[Term]) -> NativeOutcome {
            NativeOutcome::Return(Term::nil())
        }
        const DEFAULT_METADATA: BifCostMetadata = BifCostMetadata::declared(
            dreamvm_error::DeclaredBifCostProvenance::Default,
            dreamvm_error::ReductionChargeOwner::DispatchDescriptor,
            dreamvm_error::BifSchedule::Normal,
            dreamvm_error::NativeAuthoringSurface::DreamBif,
            dreamvm_error::DeclaredBifCostKind::Default,
            None,
        );
        static ROWS: [dreamvm_error::EmbeddedBifCost; 2] = [
            dreamvm_error::EmbeddedBifCost {
                pole: BifCostPole::Process,
                module: "overlay",
                function: "process",
                arity: 0,
                native_impl: "overlay-native",
                origin: "overlay::process",
                cost: 21,
            },
            dreamvm_error::EmbeddedBifCost {
                pole: BifCostPole::Env,
                module: "overlay",
                function: "env",
                arity: 0,
                native_impl: "overlay-native",
                origin: "overlay::env",
                cost: 34,
            },
        ];
        let table = ProcessBifTable::from_registrations_with_overlay(
            [ProcessBifRegistration {
                module: "overlay",
                function: "process",
                arity: 0,
                cost_model: BifCostModel::Constant(1),
                cost_metadata: DEFAULT_METADATA,
                func: process_body,
                origin: "overlay::process",
                native_impl: "overlay-native",
            }],
            [EnvBifRegistration {
                module: "overlay",
                function: "env",
                arity: 0,
                cost_model: BifCostModel::Constant(1),
                cost_metadata: DEFAULT_METADATA,
                func: env_body,
                origin: "overlay::env",
                native_impl: "overlay-native",
            }],
            EmbeddedBifCostOverlay::new(&ROWS),
        );

        let process = table.lookup("overlay", "process", 0).expect("process row");
        let env = table.lookup("overlay", "env", 0).expect("env row");
        assert_eq!(table.cost(process, &[]), Some(21));
        assert_eq!(table.cost(env, &[]), Some(34));
        let process_view = table.entry_view(process).expect("process inspection");
        let env_view = table.entry_view(env).expect("env inspection");
        assert_eq!(process_view.pole, BifCostPole::Process);
        assert_eq!(env_view.pole, BifCostPole::Env);
        assert_eq!(
            process_view.resolved_cost_provenance,
            ResolvedBifCostProvenance::EmbeddedOverlay
        );
        assert_eq!(
            env_view.resolved_cost_provenance,
            ResolvedBifCostProvenance::EmbeddedOverlay
        );
        assert_eq!(process_view.cost_metadata, DEFAULT_METADATA);
        assert_eq!(env_view.cost_metadata, DEFAULT_METADATA);
    }

    /// A foreign crate's process-aware BIF aggregates into the table via the
    /// shared `ProcessBifRegistration` inventory (in production, `inventory`
    /// picks it up automatically; here `from_registrations` stands in for the
    /// global collection). After aggregation the foreign MFA resolves, carries
    /// its registry cost, and dispatches to its body.
    #[test]
    fn from_registrations_aggregates_a_foreign_process_bif() {
        fn erlang_self(
            _caller: &Pid,
            _args: &[Term],
            _table: &mut dreamvm_process::ResidentOps<'_>,
        ) -> NativeOutcome {
            NativeOutcome::Return(Term::int(1))
        }
        fn foreign_bif(
            _caller: &Pid,
            _args: &[Term],
            _table: &mut dreamvm_process::ResidentOps<'_>,
        ) -> NativeOutcome {
            NativeOutcome::Return(Term::int(99))
        }

        let t = ProcessBifTable::from_registrations([
            ProcessBifRegistration {
                module: "erlang",
                function: "self",
                arity: 0,
                cost_model: dreamvm_error::BifCostModel::Constant(1),
                cost_metadata: dreamvm_error::BifCostMetadata::legacy(),
                func: erlang_self,
                origin: "test::erlang",
                native_impl: "test-erlang",
            },
            ProcessBifRegistration {
                module: "ssl",
                function: "controlling_process",
                arity: 2,
                cost_model: dreamvm_error::BifCostModel::Constant(5),
                cost_metadata: dreamvm_error::BifCostMetadata::legacy(),
                func: foreign_bif,
                origin: "test::ssl",
                native_impl: "test-ssl",
            },
        ]);

        // Both the seed erlang:* surface and the foreign MFA resolve.
        assert!(t.lookup("erlang", "self", 0).is_some());
        let idx = t
            .lookup("ssl", "controlling_process", 2)
            .expect("foreign MFA must resolve after aggregation");
        assert_eq!(
            t.cost(idx, &[]),
            Some(5),
            "a flat registration must evaluate to its stored cost"
        );
        let view = t.entry_view(idx).expect("cold inspection view");
        assert_eq!(view.pole, BifCostPole::Process);
        assert_eq!(view.native_impl, "test-ssl");
        assert_eq!(view.origin, "test::ssl");
        assert_eq!(view.cost_metadata, BifCostMetadata::legacy());
        assert_eq!(
            view.resolved_cost_provenance,
            ResolvedBifCostProvenance::SourceExplicit,
            "legacy and SSL-style hand registrations stay source-authoritative",
        );

        let at = Arc::new(AtomTable::default());
        let mut pt = make_table_with_atoms(Arc::clone(&at));
        let caller = make_pid();
        let result = t.dispatch(
            idx,
            &caller,
            &[],
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        );
        assert!(
            matches!(result, NativeOutcome::Return(term) if term == Term::int(99)),
            "dispatch must run the aggregated foreign body"
        );
    }

    /// A duplicate MFA across registrations is a framework-invariant violation:
    /// table construction must panic loudly, naming BOTH registration origins
    /// (the diagnostic the unified inventory path enables -- the retired static
    /// array could only name the last writer).
    #[test]
    #[should_panic(expected = "duplicate process BIF registration for erlang:self/0")]
    fn from_registrations_panics_on_duplicate_mfa_naming_both_origins() {
        fn a(
            _caller: &Pid,
            _args: &[Term],
            _table: &mut dreamvm_process::ResidentOps<'_>,
        ) -> NativeOutcome {
            NativeOutcome::Return(Term::nil())
        }
        fn b(
            _caller: &Pid,
            _args: &[Term],
            _table: &mut dreamvm_process::ResidentOps<'_>,
        ) -> NativeOutcome {
            NativeOutcome::Return(Term::nil())
        }
        // Both origins must appear in the message. `should_panic` matches the
        // MFA prefix; the full message also carries `origin_alpha` and
        // `origin_beta` (asserted by catching below is not possible with
        // should_panic, so the prefix match + the message format in
        // `from_registrations` is the contract).
        let _ = ProcessBifTable::from_registrations([
            ProcessBifRegistration {
                module: "erlang",
                function: "self",
                arity: 0,
                cost_model: dreamvm_error::BifCostModel::Constant(1),
                cost_metadata: dreamvm_error::BifCostMetadata::legacy(),
                func: a,
                origin: "origin_alpha",
                native_impl: "test-alpha",
            },
            ProcessBifRegistration {
                module: "erlang",
                function: "self",
                arity: 0,
                cost_model: dreamvm_error::BifCostModel::Constant(1),
                cost_metadata: dreamvm_error::BifCostMetadata::legacy(),
                func: b,
                origin: "origin_beta",
                native_impl: "test-beta",
            },
        ]);
    }

    /// The two-origin collision message names BOTH culprits (the point of the
    /// `origin` field). `should_panic` can only match a substring, so this
    /// catches the panic payload and asserts both origins are present.
    #[test]
    fn collision_message_names_both_origins() {
        fn a(
            _caller: &Pid,
            _args: &[Term],
            _table: &mut dreamvm_process::ResidentOps<'_>,
        ) -> NativeOutcome {
            NativeOutcome::Return(Term::nil())
        }
        let payload = std::panic::catch_unwind(|| {
            ProcessBifTable::from_registrations([
                ProcessBifRegistration {
                    module: "erlang",
                    function: "self",
                    arity: 0,
                    cost_model: dreamvm_error::BifCostModel::Constant(1),
                    cost_metadata: dreamvm_error::BifCostMetadata::legacy(),
                    func: a,
                    origin: "origin_alpha",
                    native_impl: "test-alpha",
                },
                ProcessBifRegistration {
                    module: "erlang",
                    function: "self",
                    arity: 0,
                    cost_model: dreamvm_error::BifCostModel::Constant(1),
                    cost_metadata: dreamvm_error::BifCostMetadata::legacy(),
                    func: a,
                    origin: "origin_beta",
                    native_impl: "test-beta",
                },
            ]);
        })
        .expect_err("a duplicate MFA must panic");
        let msg = payload
            .downcast_ref::<String>()
            .map(String::as_str)
            .or_else(|| payload.downcast_ref::<&str>().copied())
            .unwrap_or("");
        assert!(
            msg.contains("origin_alpha") && msg.contains("origin_beta"),
            "collision message must name both origins, got: {msg}"
        );
    }

    // -----------------------------------------------------------------------
    // erlang:register/2, erlang:whereis/1, erlang:unregister/1,
    // erlang:registered/0  (B.4)
    // -----------------------------------------------------------------------

    // Registered-name providers use only the selected process inventory.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[test]
    fn process_bif_table_lookup_finds_registry_bifs() {
        let t = ProcessBifTable::new();
        assert!(t.lookup("erlang", "register", 2).is_some());
        assert!(t.lookup("erlang", "unregister", 1).is_some());
        #[cfg(feature = "term-heap-kernel-migration")]
        assert!(t.lookup("erlang", "whereis", 1).is_some());
        assert!(t.lookup("erlang", "registered", 0).is_some());
    }

    // -----------------------------------------------------------------------
    // fresh_ref -- non-distributed projection contract
    //
    // An Internal ref minted while its VM is non-distributed projects
    // `nonode@nohost`/creation 0. Its stored authority is the VM domain, not
    // those projected fields; later distribution activation changes the
    // boundary projection without rewriting the ref.
    // -----------------------------------------------------------------------

    /// An unnamed `fresh_ref` has the canonical non-distributed projection.
    #[test]
    fn fresh_ref_carries_nonode_sentinel() {
        let mut pt = make_table();
        let r = fresh_ref(&dreamvm_process::ResidentOps::bind(&mut pt, None));
        assert_eq!(
            r.node_atom().as_str(),
            "nonode@nohost",
            "fresh_ref must embed the nonode@nohost sentinel so \
             local_identity::resolve rewrites it to the live node on the wire"
        );
        assert_eq!(r.creation(), 0, "pre-distribution creation must be 0");
        assert_eq!(
            r.ids().len(),
            3,
            "ref must have 3 id words (NEWER_REFERENCE_EXT wire shape)"
        );
    }

    #[test]
    fn fresh_ref_keeps_internal_identity_after_naming() {
        let mut pt = make_table();
        let vm = Arc::new(crate::vm_registries::VmRegistries::new());
        crate::lifecycle::seed_live_node(&vm, "dynamic-name@host");
        crate::vm_registries::set_current_vm(vm);

        let r = fresh_ref(&dreamvm_process::ResidentOps::bind(&mut pt, None));
        crate::vm_registries::clear_current_vm();

        assert_eq!(r.node_atom().as_str(), "nonode@nohost");
    }

    #[test]
    fn fresh_ref_ignores_unrelated_global_static_identity() {
        let mut pt = make_table();
        let vm = Arc::new(crate::vm_registries::VmRegistries::new());
        crate::lifecycle::seed_live_node(&vm, "static-name@host");
        crate::vm_registries::set_current_vm(vm);

        let r = fresh_ref(&dreamvm_process::ResidentOps::bind(&mut pt, None));
        crate::vm_registries::clear_current_vm();

        assert_eq!(r.node_atom().as_str(), "nonode@nohost");
    }

    /// Two consecutive `fresh_ref` calls produce distinct refs (counter monotonicity).
    #[test]
    fn fresh_ref_is_unique_across_calls() {
        let mut pt = make_table();
        let r1 = fresh_ref(&dreamvm_process::ResidentOps::bind(&mut pt, None));
        let r2 = fresh_ref(&dreamvm_process::ResidentOps::bind(&mut pt, None));
        assert_ne!(
            r1.ids(),
            r2.ids(),
            "consecutive fresh_refs must have different id words"
        );
    }

    #[test]
    fn parse_monitor_opts_accepts_alias_demonitor_gen_call_shape() {
        let at = Arc::new(AtomTable::default());
        let alias_atom = Term::atom_indexed(at.intern("alias").unwrap());
        let demonitor_atom = Term::atom_indexed(at.intern("demonitor").unwrap());
        let opts = Term::cons(Term::tuple2(alias_atom, demonitor_atom), Term::nil());

        let parsed = parse_monitor_opts(&opts).unwrap();

        assert_eq!(parsed.alias, Some(AliasMode::Demonitor));
        assert_eq!(parsed.tag, None);
        assert!(!parsed.priority);
    }













    /// Extract the first element (the tag) of the sole DOWN message in a
    /// process's mailbox.
    fn sole_down_tag(pt: &ProcessTable, pid: &Pid) -> Term {
        let proc = pt.get(pid).expect("process exists");
        let msgs = proc.inbox.peek_all();
        assert_eq!(msgs.len(), 1, "expected exactly one DOWN message");
        let ReprView::Tuple(elems) = msgs[0].view() else {
            panic!("DOWN message must be a tuple, got {:?}", msgs[0]);
        };
        assert_eq!(elems.len(), 5, "DOWN tuple must be a 5-tuple");
        elems[0].clone()
    }





    // -----------------------------------------------------------------------
    // erts_internal:processes_next/1
    // -----------------------------------------------------------------------

    /// Collect the pid-list from a `{IterRef, [Pid,...]}` tuple or panic.
    fn extract_pid_list(t: &Term) -> Vec<Term> {
        match t.view() {
            ReprView::Tuple(elems) if elems.len() == 2 => {
                let mut pids = Vec::new();
                let mut cur = &elems[1];
                loop {
                    match cur.view() {
                        ReprView::Nil => break,
                        ReprView::Cons(cell_h, cell_t) => {
                            pids.push(cell_h.clone());
                            cur = cell_t;
                        }
                        _ => panic!("improper list in processes_next result"),
                    }
                }
                pids
            }
            _ => panic!("expected {{IterRef, [Pids...]}} tuple, got {:?}", t),
        }
    }

    #[test]
    fn processes_next_returns_none_on_nonzero_iter_ref() {
        let mut pt = make_table();
        let caller = make_pid();
        // IterRef = 1 (non-zero) -> already exhausted -> none
        let result = bif_erts_internal_processes_next_inner(
            &caller,
            Term::int(1),
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap();
        assert_eq!(
            result,
            Term::atom(erly_symbols::Atom::from_utf8(b"none").unwrap()),
            "processes_next with non-zero IterRef must return none"
        );
    }

    #[test]
    fn processes_next_returns_tuple_on_zero_iter_ref_empty_table() {
        let mut pt = make_table();
        let caller = make_pid();
        // IterRef = 0, table empty -> {1, []}
        let result = bif_erts_internal_processes_next_inner(
            &caller,
            Term::int(0),
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap();
        // Must be {1, []}
        if let ReprView::Tuple(elems) = result.view() {
            assert_eq!(elems.len(), 2);
            assert_eq!(elems[0], Term::int(1));
            assert!(matches!(elems[1].view(), ReprView::Nil));
        } else {
            panic!("expected tuple, got {:?}", result);
        }
    }

    #[test]
    fn processes_next_iterates_through_known_pids() {
        let atom_table = Arc::new(AtomTable::default());
        let mut pt = make_table_with_atoms(atom_table.clone());

        // Spawn two processes so they appear in the table.
        pt.spawn(SpawnOpts::default());
        pt.spawn(SpawnOpts::default());

        let caller = make_pid();

        // First call: IterRef = 0 -> should return all pids in one batch.
        let batch = bif_erts_internal_processes_next_inner(
            &caller,
            Term::int(0),
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap();
        let pids = extract_pid_list(&batch);
        assert_eq!(pids.len(), 2, "first batch must contain all 2 spawned pids");
        // All returned terms must be Pid variants.
        for p in &pids {
            assert!(
                matches!(p.view(), ReprView::Pid(_)),
                "each element must be a pid term"
            );
        }

        // Second call: IterRef = 1 (returned by first batch) -> none.
        let done = bif_erts_internal_processes_next_inner(
            &caller,
            Term::int(1),
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap();
        assert_eq!(
            done,
            Term::atom(erly_symbols::Atom::from_utf8(b"none").unwrap()),
            "second call must return none (iterator exhausted)"
        );
    }

    #[test]
    fn processes_next_badarg_on_non_integer() {
        let mut pt = make_table();
        let caller = make_pid();
        // Atom input -> badarg
        let err = bif_erts_internal_processes_next_inner(
            &caller,
            Term::atom(erly_symbols::Atom::from_utf8(b"start").unwrap()),
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        );
        assert!(err.is_err(), "non-integer IterRef must return badarg");
    }

    // -----------------------------------------------------------------------
    // erts_internal:group_leader/2
    // -----------------------------------------------------------------------

    /// `erts_internal:group_leader(GL, Pid)` returns `true` and updates the
    /// group_leader field on the target process.
    #[test]
    fn erts_internal_group_leader_2_sets_gl_and_returns_true() {
        let mut pt = make_table();
        let caller_erl = pt.spawn(SpawnOpts::default());
        let target_erl = pt.spawn(SpawnOpts::default());
        let gl_erl = pt.spawn(SpawnOpts::default());
        let caller = caller_erl;

        let gl_term = Term::pid(gl_erl.clone());
        let target_term = Term::pid(target_erl.clone());

        let result = bif_erts_internal_group_leader_2_inner(
            &caller,
            gl_term,
            target_term,
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap();
        assert_eq!(
            result,
            cached_atom!("true"),
            "group_leader/2 must return true for a live pid"
        );
        let stored_gl = pt.get(&target_erl).unwrap().group_leader.clone();
        assert_eq!(
            stored_gl,
            Some(gl_erl),
            "group_leader field must be updated to the new GL"
        );
    }

    /// `erts_internal:group_leader(GL, DeadPid)` returns the atom `badarg`.
    #[test]
    fn erts_internal_group_leader_2_dead_pid_returns_badarg_atom() {
        let mut pt = make_table();
        let caller_erl = pt.spawn(SpawnOpts::default());
        let gl_erl = pt.spawn(SpawnOpts::default());
        let caller = caller_erl;

        let gl_term = Term::pid(gl_erl);
        let dead_term = Term::pid(make_pid());

        let result = bif_erts_internal_group_leader_2_inner(
            &caller,
            gl_term,
            dead_term,
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap();
        assert!(
            matches!(result.view(), ReprView::Atom(a) if a.atom().as_str() == "badarg"),
            "group_leader/2 on a dead pid must return the atom badarg, got {result:?}"
        );
    }

    /// `erts_internal:group_leader(GL, NonPid)` returns the atom `badarg`.
    #[test]
    fn erts_internal_group_leader_2_non_pid_arg_returns_badarg_atom() {
        let mut pt = make_table();
        let caller_erl = pt.spawn(SpawnOpts::default());
        let gl_erl = pt.spawn(SpawnOpts::default());
        let caller = caller_erl;

        let gl_term = Term::pid(gl_erl);
        let non_pid = Term::int(42);

        let result = bif_erts_internal_group_leader_2_inner(
            &caller,
            gl_term,
            non_pid,
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap();
        assert!(
            matches!(result.view(), ReprView::Atom(a) if a.atom().as_str() == "badarg"),
            "group_leader/2 with non-pid target must return the atom badarg"
        );
    }

    // -----------------------------------------------------------------------
    // erts_internal:spawn_system_process/3  +  erts_internal:is_system_process/1
    // -----------------------------------------------------------------------

    // -----------------------------------------------------------------------
    // erlang:link/2  (OTP 28+ options form)
    // -----------------------------------------------------------------------







    // -----------------------------------------------------------------------
    // erts_internal:process_flag/3
    // -----------------------------------------------------------------------

    /// `erts_internal:process_flag(Pid, save_calls, N)` sets the save_calls
    /// depth on the target process and returns the previous depth.
    ///
    /// OTP source: `erts/emulator/beam/bif.c:2252` (`erts_internal_process_flag_3`).
    #[test]
    fn erts_internal_process_flag_3_save_calls_round_trip() {
        let mut pt = make_table();
        let caller_erl = pt.spawn(SpawnOpts::default());
        let target_erl = pt.spawn(SpawnOpts::default());
        let caller = caller_erl;
        let target_term = Term::pid(target_erl.clone());
        let flag = cached_atom!("save_calls");

        // Set depth to 10; prior depth is 0 (disabled).
        let prev = bif_erts_internal_process_flag_3_inner(
            &caller,
            target_term.clone(),
            flag.clone(),
            Term::from(10_i64),
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .expect("process_flag/3 must not raise");
        assert_eq!(prev, Term::from(0_i64), "prior depth must be 0 (disabled)");
        assert_eq!(
            pt.get(&target_erl).unwrap().flags.save_calls_depth,
            Some(10),
            "save_calls_depth must be set to 10"
        );

        // Set depth to 5; prior depth is 10.
        let prev2 = bif_erts_internal_process_flag_3_inner(
            &caller,
            target_term.clone(),
            flag.clone(),
            Term::from(5_i64),
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .expect("process_flag/3 must not raise");
        assert_eq!(prev2, Term::from(10_i64), "prior depth must be 10");

        // Disable by setting 0; prior depth is 5.
        let prev3 = bif_erts_internal_process_flag_3_inner(
            &caller,
            target_term,
            flag,
            Term::from(0_i64),
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .expect("process_flag/3 must not raise");
        assert_eq!(prev3, Term::from(5_i64), "prior depth must be 5");
        assert_eq!(
            pt.get(&target_erl).unwrap().flags.save_calls_depth,
            None,
            "save_calls_depth must be disabled"
        );
    }

    /// `erts_internal:process_flag/3` returns `badtype` for a non-pid first arg.
    ///
    /// OTP: `bif.c:2252` returns `am_badtype` when `is_not_internal_pid(BIF_ARG_1)`.
    #[test]
    fn erts_internal_process_flag_3_non_pid_returns_badtype() {
        let mut pt = make_table();
        let caller_erl = pt.spawn(SpawnOpts::default());
        let caller = caller_erl;

        let result = bif_erts_internal_process_flag_3_inner(
            &caller,
            Term::from(42_i64), // not a pid
            cached_atom!("save_calls"),
            Term::from(10_i64),
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .expect("must not raise");
        assert!(
            matches!(result.view(), ReprView::Atom(a) if a.atom().as_str() == "badtype"),
            "non-pid must return badtype atom, got {result:?}"
        );
    }

    /// `erts_internal:process_flag/3` returns `badarg` for a dead/unknown pid.
    #[test]
    fn erts_internal_process_flag_3_dead_pid_returns_badarg() {
        let mut pt = make_table();
        let caller_erl = pt.spawn(SpawnOpts::default());
        let caller = caller_erl;
        let dead_term = Term::pid(make_pid());

        let result = bif_erts_internal_process_flag_3_inner(
            &caller,
            dead_term,
            cached_atom!("save_calls"),
            Term::from(10_i64),
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .expect("must not raise");
        assert!(
            matches!(result.view(), ReprView::Atom(a) if a.atom().as_str() == "badarg"),
            "dead pid must return badarg atom, got {result:?}"
        );
    }

    /// `erts_internal:process_flag/3` returns `badarg` for an unsupported flag.
    ///
    /// OTP: only `save_calls` is valid for the /3 form.
    #[test]
    fn erts_internal_process_flag_3_unsupported_flag_returns_badarg() {
        let mut pt = make_table();
        let caller_erl = pt.spawn(SpawnOpts::default());
        let target_erl = pt.spawn(SpawnOpts::default());
        let caller = caller_erl;
        let target_term = Term::pid(target_erl);

        let result = bif_erts_internal_process_flag_3_inner(
            &caller,
            target_term,
            cached_atom!("trap_exit"), // valid for /2 but not /3
            cached_atom!("true"),
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .expect("must not raise");
        assert!(
            matches!(result.view(), ReprView::Atom(a) if a.atom().as_str() == "badarg"),
            "unsupported flag must return badarg atom, got {result:?}"
        );
    }

    // -----------------------------------------------------------------------
    // erts_internal:is_process_alive/2
    // -----------------------------------------------------------------------

    /// `erts_internal:is_process_alive(AlivePid, Ref)` delivers `{Ref, true}`
    /// to the caller's mailbox and returns `ok`.
    ///
    /// OTP source: `erts/emulator/beam/erl_bif_info.c:4049`
    ///             (`erts_internal_is_process_alive_2`).
    #[test]
    fn erts_internal_is_process_alive_2_alive_delivers_true_and_returns_ok() {
        let mut pt = make_table();
        let caller_erl = pt.spawn(SpawnOpts::default());
        let target_erl = pt.spawn(SpawnOpts::default());
        let caller = caller_erl.clone();
        let target_term = Term::pid(target_erl);

        let r = fresh_ref(&dreamvm_process::ResidentOps::bind(&mut pt, None));
        let ref_term = Term::reference(r.clone());

        let result = bif_erts_internal_is_process_alive_2_inner(
            &caller,
            target_term,
            ref_term,
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .expect("must not raise");
        assert_eq!(result, cached_atom!("ok"), "must return ok");

        // Caller's mailbox must contain {Ref, true}.
        let messages = pt.get(&caller_erl).unwrap().inbox.peek_all();
        assert_eq!(messages.len(), 1, "mailbox must have exactly one message");
        let msg = &messages[0];
        if let ReprView::Tuple(elems) = msg.view() {
            assert_eq!(elems.len(), 2, "reply must be a 2-tuple");
            assert!(
                matches!(elems[0].view(), ReprView::Ref(rr) if rr == &r),
                "first element must be the ref"
            );
            assert_eq!(
                elems[1],
                cached_atom!("true"),
                "second element must be true for a live pid"
            );
        } else {
            panic!("reply must be a tuple, got {:?}", msg);
        }
    }

    /// `erts_internal:is_process_alive(DeadPid, Ref)` delivers `{Ref, false}`
    /// to the caller's mailbox and returns `ok`.
    #[test]
    fn erts_internal_is_process_alive_2_dead_delivers_false_and_returns_ok() {
        let mut pt = make_table();
        let caller_erl = pt.spawn(SpawnOpts::default());
        let caller = caller_erl.clone();
        let dead_term = Term::pid(make_pid());

        let r = fresh_ref(&dreamvm_process::ResidentOps::bind(&mut pt, None));
        let ref_term = Term::reference(r.clone());

        let result = bif_erts_internal_is_process_alive_2_inner(
            &caller,
            dead_term,
            ref_term,
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .expect("must not raise");
        assert_eq!(result, cached_atom!("ok"));

        let messages = pt.get(&caller_erl).unwrap().inbox.peek_all();
        assert_eq!(messages.len(), 1);
        let msg = &messages[0];
        if let ReprView::Tuple(elems) = msg.view() {
            assert_eq!(
                elems[1],
                cached_atom!("false"),
                "dead pid must deliver false"
            );
        } else {
            panic!("reply must be a tuple");
        }
    }

    /// `erts_internal:is_process_alive/2` raises `badarg` for a non-pid first arg.
    #[test]
    fn erts_internal_is_process_alive_2_non_pid_raises_badarg() {
        let mut pt = make_table();
        let caller_erl = pt.spawn(SpawnOpts::default());
        let caller = caller_erl;
        let r = fresh_ref(&dreamvm_process::ResidentOps::bind(&mut pt, None));
        let ref_term = Term::reference(r);

        let err = bif_erts_internal_is_process_alive_2_inner(
            &caller,
            Term::from(42_i64),
            ref_term,
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .expect_err("non-pid must raise badarg");
        assert!(
            matches!(err.class, dreamvm_error::Class::Error),
            "expected error class"
        );
    }

    // -----------------------------------------------------------------------
    // erts_internal:spawn_request/4 (local async spawn)
    //
    // The full-stack interpreted differential against OTP 29.0.5 lives in
    // `dreamvm-sched/tests/local_spawn_request.rs`. These unit tests pin the
    // synchronous validation + spawn/monitor/reply wiring at the BIF body
    // level (the inputs the .beam fixtures cannot easily reach).
    //
    // OTP source: `erts/emulator/beam/bif.c:1068` `erts_internal_spawn_request_4`.
    // -----------------------------------------------------------------------

    /// A list with a `nil`-terminated tail is proper; a cons with a non-nil
    /// tail is improper (mirrors OTP `erts_list_length` < 0).
    #[test]
    fn proper_list_length_distinguishes_proper_and_improper() {
        assert_eq!(proper_list_length(&Term::nil()), Some(0));
        let two = Term::cons(Term::int(1), Term::cons(Term::int(2), Term::nil()));
        assert_eq!(proper_list_length(&two), Some(2));
        // Improper: [1 | 2]
        let improper = Term::cons(Term::int(1), Term::int(2));
        assert_eq!(proper_list_length(&improper), None);
        // A bare non-list is not a list.
        assert_eq!(proper_list_length(&Term::int(7)), None);
    }

    /// A non-atom Module returns the `badarg` ATOM (not an exception): OTP's
    /// C BIF returns `am_badarg` so the `erlang.erl` wrapper can re-raise.
    #[test]
    fn spawn_request_non_atom_module_returns_badarg_atom() {
        let at = Arc::new(AtomTable::default());
        let mut pt = make_table_with_atoms(Arc::clone(&at));
        let caller = pt.spawn(SpawnOpts::default());

        let result = bif_erts_internal_spawn_request_4_inner(
            &caller,
            Term::int(123), // Module is not an atom
            atom_term(&at, "child"),
            Term::nil(),
            Term::nil(),
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .expect("validation failure returns Ok(atom), not Err");
        assert!(
            matches!(result.view(), ReprView::Atom(a) if a.atom().as_str() == "badarg"),
            "non-atom Module must return the `badarg` atom, got {result:?}"
        );
    }

    /// A non-atom Function likewise returns the `badarg` atom.
    #[test]
    fn spawn_request_non_atom_function_returns_badarg_atom() {
        let at = Arc::new(AtomTable::default());
        let mut pt = make_table_with_atoms(Arc::clone(&at));
        let caller = pt.spawn(SpawnOpts::default());

        let result = bif_erts_internal_spawn_request_4_inner(
            &caller,
            atom_term(&at, "mymod"),
            Term::int(7), // Function is not an atom
            Term::nil(),
            Term::nil(),
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .expect("validation failure returns Ok(atom)");
        assert!(
            matches!(result.view(), ReprView::Atom(a) if a.atom().as_str() == "badarg"),
            "non-atom Function must return the `badarg` atom, got {result:?}"
        );
    }

    /// An improper ArgList returns the `badarg` atom. This is the ONE input
    /// `spawn_request` rejects synchronously; an arity-vs-arglist *mismatch*
    /// (a proper list of the wrong length) is NOT rejected here.
    #[test]
    fn spawn_request_improper_arglist_returns_badarg_atom() {
        let at = Arc::new(AtomTable::default());
        let mut pt = make_table_with_atoms(Arc::clone(&at));
        let caller = pt.spawn(SpawnOpts::default());

        let improper = Term::cons(Term::int(1), Term::int(2)); // [1|2]
        let result = bif_erts_internal_spawn_request_4_inner(
            &caller,
            atom_term(&at, "mymod"),
            atom_term(&at, "f"),
            improper,
            Term::nil(),
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .expect("validation failure returns Ok(atom)");
        assert!(
            matches!(result.view(), ReprView::Atom(a) if a.atom().as_str() == "badarg"),
            "improper ArgList must return the `badarg` atom, got {result:?}"
        );
    }

    /// A valid call returns a reference, spawns a child carrying the MFA
    /// spawn-intent, sets up a monitor keyed on the returned ref, and
    /// delivers the `{spawn_reply, Ref, ok, Pid}` success message to the
    /// caller's own mailbox (OTP's "reply before any other signal" order).
    #[test]
    fn spawn_request_with_monitor_spawns_child_monitors_and_replies() {
        let at = Arc::new(AtomTable::default());
        let mut pt = make_table_with_atoms(Arc::clone(&at));
        let caller = pt.spawn(SpawnOpts::default());

        let opts = Term::cons(atom_term(&at, "monitor"), Term::nil());
        let result = bif_erts_internal_spawn_request_4_inner(
            &caller,
            atom_term(&at, "mymod"),
            atom_term(&at, "child"),
            Term::nil(),
            opts,
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .expect("valid spawn_request must succeed");

        // Returns a reference (the request id, doubling as the monitor ref).
        let req_ref = match result.view() {
            ReprView::Ref(r) => r.clone(),
            other => panic!("spawn_request must return a reference, got {other:?}"),
        };

        // A new child exists with the MFA spawn-intent (parent excluded).
        let child = pt
            .iter_pids()
            .find(|p| p != &caller)
            .expect("a child process must have been spawned");
        let child_proc = pt.get(&child).expect("child present");
        match &child_proc.spawn_intent {
            Some(SpawnIntent::Mfa { function, .. }) => {
                assert!(
                    is_atom_named_idx(function, "child"),
                    "child must run mymod:child/0"
                );
            }
            other => panic!("child must carry an MFA spawn-intent, got {other:?}"),
        }

        // The caller's mailbox holds the success spawn_reply, ref-correlated.
        let caller_proc = pt.get(&caller).expect("caller present");
        assert_eq!(
            caller_proc.inbox.message_len(),
            1,
            "the success spawn_reply must be delivered to the caller"
        );
        let msg = caller_proc
            .inbox
            .message_iter()
            .next()
            .expect("one message");
        let ReprView::Tuple(elems) = msg.view() else {
            panic!("spawn_reply must be a tuple, got {msg:?}");
        };
        assert_eq!(elems.len(), 4, "{{spawn_reply, Ref, ok, Pid}}");
        assert!(
            is_atom_named(&elems[0], "spawn_reply"),
            "default reply tag is spawn_reply"
        );
        assert!(
            matches!(elems[1].view(), ReprView::Ref(r) if r == &req_ref),
            "the reply ref must equal the returned request ref"
        );
        assert!(is_atom_named(&elems[2], "ok"), "a local spawn succeeds");
        assert!(
            matches!(elems[3].view(), ReprView::Pid(p) if p == &child),
            "the reply must carry the child pid"
        );

        // The monitor is recorded on the caller, keyed on the request ref.
        // `monitors_out` keys on the canonical `erly_symbols::Ref`; unwrap
        // the in-VM `dreamvm_term::Ref` wrapper.
        assert!(
            caller_proc
                .rare_opt()
                .is_some_and(|r| r.monitors_out.contains_key(&req_ref)),
            "the `monitor` option must install a monitor keyed on the request ref"
        );
    }

    /// `{reply, no}` suppresses the success message; the spawn still happens
    /// and a reference is still returned.
    #[test]
    fn spawn_request_reply_no_suppresses_success_message() {
        let at = Arc::new(AtomTable::default());
        let mut pt = make_table_with_atoms(Arc::clone(&at));
        let caller = pt.spawn(SpawnOpts::default());

        let reply_opt = Term::tuple(vec![atom_term(&at, "reply"), atom_term(&at, "no")]);
        let opts = Term::cons(reply_opt, Term::nil());
        let result = bif_erts_internal_spawn_request_4_inner(
            &caller,
            atom_term(&at, "mymod"),
            atom_term(&at, "child"),
            Term::nil(),
            opts,
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .expect("valid spawn_request must succeed");
        assert!(
            matches!(result.view(), ReprView::Ref(_)),
            "spawn_request still returns a reference under {{reply, no}}"
        );

        let caller_proc = pt.get(&caller).expect("caller present");
        assert_eq!(
            caller_proc.inbox.message_len(),
            0,
            "{{reply, no}} must suppress the success spawn_reply"
        );
    }

    /// Drive the local `spawn_request/4` and return `(returned_ref, mailbox)`.
    fn local_spawn_request(at: &Arc<AtomTable>, pt: &mut ProcessTable, opts: Term) -> (Term, Pid) {
        let caller = pt.spawn(SpawnOpts::default());
        let result = bif_erts_internal_spawn_request_4_inner(
            &caller,
            atom_term(at, "mymod"),
            atom_term(at, "child"),
            Term::nil(),
            opts,
            &mut dreamvm_process::ResidentOps::bind(pt, None),
        )
        .expect("valid spawn_request must succeed");
        assert!(
            matches!(result.view(), ReprView::Ref(_)),
            "spawn_request returns a reference"
        );
        (result, caller)
    }

    /// `{reply_tag, T}` renames the success spawn_reply's first element to `T`.
    /// OTP `erl_process.c:12391` (`am_reply_tag` -> `*tag = val`) +
    /// `erts_send_local_spawn_reply` building `TUPLE4(tag, ref, ok, pid)`.
    #[test]
    fn spawn_request_custom_reply_tag_renames_the_success_message() {
        let at = Arc::new(AtomTable::default());
        let mut pt = make_table_with_atoms(Arc::clone(&at));
        let reply_opt = Term::tuple(vec![atom_term(&at, "reply_tag"), atom_term(&at, "myreply")]);
        let opts = Term::cons(reply_opt, Term::nil());
        let (req, caller) = local_spawn_request(&at, &mut pt, opts);

        let caller_proc = pt.get(&caller).expect("caller present");
        let msg = caller_proc
            .inbox
            .message_iter()
            .next()
            .expect("one message");
        let ReprView::Tuple(elems) = msg.view() else {
            panic!("spawn_reply must be a tuple, got {msg:?}");
        };
        assert_eq!(elems.len(), 4, "{{Tag, Ref, ok, Pid}}");
        assert!(
            is_atom_named(&elems[0], "myreply"),
            "the custom reply tag must replace `spawn_reply`, got {:?}",
            elems[0]
        );
        assert!(
            matches!((elems[1].view(), req.view()), (ReprView::Ref(a), ReprView::Ref(b)) if a == b),
            "ref-correlated to the returned request id"
        );
        assert!(is_atom_named(&elems[2], "ok"));
    }

    /// `{reply, success_only}` still delivers the success message on a local
    /// (always-succeeding) spawn. OTP `erl_process.c:12378`: success_only sets
    /// `SPO_NO_EMSG` only, leaving `SPO_NO_SMSG` clear -> the success reply fires.
    #[test]
    fn spawn_request_reply_success_only_still_delivers_success() {
        let at = Arc::new(AtomTable::default());
        let mut pt = make_table_with_atoms(Arc::clone(&at));
        let reply_opt = Term::tuple(vec![
            atom_term(&at, "reply"),
            atom_term(&at, "success_only"),
        ]);
        let opts = Term::cons(reply_opt, Term::nil());
        let (_req, caller) = local_spawn_request(&at, &mut pt, opts);

        let caller_proc = pt.get(&caller).expect("caller present");
        assert_eq!(
            caller_proc.inbox.message_len(),
            1,
            "{{reply, success_only}} must still deliver the success spawn_reply"
        );
    }

    /// `{reply, error_only}` suppresses the success message (a local spawn
    /// always succeeds, so nothing is delivered). OTP `erl_process.c:12372`:
    /// error_only sets `SPO_NO_SMSG`. With `monitor`, the result reaches the
    /// caller via the monitor DOWN -- the exact `sr_default` shape.
    #[test]
    fn spawn_request_reply_error_only_suppresses_success_and_monitors() {
        let at = Arc::new(AtomTable::default());
        let mut pt = make_table_with_atoms(Arc::clone(&at));
        let reply_opt = Term::tuple(vec![atom_term(&at, "reply"), atom_term(&at, "error_only")]);
        let opts = Term::cons(
            reply_opt,
            Term::cons(atom_term(&at, "monitor"), Term::nil()),
        );
        let (req, caller) = local_spawn_request(&at, &mut pt, opts);
        let req_ref = match req.view() {
            ReprView::Ref(r) => r.clone(),
            other => panic!("expected ref, got {other:?}"),
        };

        let caller_proc = pt.get(&caller).expect("caller present");
        assert_eq!(
            caller_proc.inbox.message_len(),
            0,
            "{{reply, error_only}} must suppress the success spawn_reply"
        );
        assert!(
            caller_proc
                .rare_opt()
                .is_some_and(|r| r.monitors_out.contains_key(&req_ref)),
            "the `monitor` option must install a monitor keyed on the request ref"
        );
    }

    /// `{monitor, [{tag, T}]}` records `T` as the custom DOWN tag for the
    /// spawn/monitor ref, so the child's DOWN renames `'DOWN'` -> `T`. This is
    /// the `sr_customtag` shape. OTP `erl_process.c:12408` (`erts_monitor_opts`
    /// extracts the tag) + `erl_process.c:12940` (sets `so->monitor_tag`).
    #[test]
    fn spawn_request_monitor_with_tag_records_custom_down_tag() {
        let at = Arc::new(AtomTable::default());
        let mut pt = make_table_with_atoms(Arc::clone(&at));
        let tag_opt = Term::tuple(vec![atom_term(&at, "tag"), atom_term(&at, "mytag")]);
        let mon_opt = Term::tuple(vec![
            atom_term(&at, "monitor"),
            Term::cons(tag_opt, Term::nil()),
        ]);
        let opts = Term::cons(mon_opt, Term::nil());
        let (req, caller) = local_spawn_request(&at, &mut pt, opts);
        let req_ref = match req.view() {
            ReprView::Ref(r) => r.clone(),
            other => panic!("expected ref, got {other:?}"),
        };

        // The monitor is installed and the custom DOWN tag is recorded keyed by
        // the spawn ref (the DOWN-build sites consult `monitor_tags`).
        let caller_proc = pt.get(&caller).expect("caller present");
        assert!(
            caller_proc
                .rare_opt()
                .is_some_and(|r| r.monitors_out.contains_key(&req_ref)),
            "the {{monitor, _}} option must install a monitor"
        );
        let recorded = pt
            .monitor_tags
            .get(&req_ref)
            .expect("the {{tag, T}} custom DOWN tag must be recorded for the spawn ref");
        assert!(
            is_atom_named(recorded, "mytag"),
            "the recorded DOWN tag must be `mytag`, got {recorded:?}"
        );
    }

    /// The timer detach (now `OffHeapTerm::detach`, the type the wheel takes)
    /// produces an independent (`=:=`) copy of the timer's Dest/Msg. Under the C4
    /// copying collector the timer wheel is non-root storage that outlives the
    /// arming process's slot-boundary GC, so the stored terms MUST be
    /// heap-independent (off-heap) -- a process GC that bulk-reclaims the arming
    /// process's young `Region` would otherwise leave the pending timer's
    /// Dest/Msg pointing at freed cells (the producer-side reclaim UAF design
    /// section 3 governs). This asserts the detach copy is value-equal and
    /// survives dropping the originals.
    ///
    /// Flip-OFF this is `clone`; the assertion holds in both builds (the move
    /// path is value-preserving), so it documents intent without gating on the
    /// feature.
    #[test]
    fn timer_detach_yields_independent_copy() {
        let at = Arc::new(AtomTable::default());
        // A registered-name (atom) Dest -- the same detach path as a pid Dest,
        // without needing a ProcessTable to mint a pid.
        let dest = atom_term(&at, "some_server");
        // A list message [1, 2, 3] -- the cons-spine shape that is arena-resident
        // under the flip and would dangle if stored without detach.
        let msg = Term::cons(
            Term::int(1),
            Term::cons(Term::int(2), Term::cons(Term::int(3), Term::nil())),
        );
        let dest_expect = dest.clone();
        let msg_expect = msg.clone();

        // Exactly what the `start_timer` / `send_after` BIFs do at the wheel
        // boundary now that `TimerWheel::start` takes `OffHeapTerm`.
        let d2 = OffHeapTerm::detach(&dest).into_term();
        let m2 = OffHeapTerm::detach(&msg).into_term();

        // The copies are value-equal to the originals.
        assert_eq!(d2, dest_expect, "detached Dest must be =:= the original");
        assert_eq!(m2, msg_expect, "detached Msg must be =:= the original");

        // Dropping the source-equal terms leaves the detached copies whole
        // (independent spine).
        drop(dest_expect);
        drop(msg_expect);
        let mut walk = &m2;
        let mut expect = 1i64;
        while let ReprView::Cons(h, t) = walk.view() {
            assert_eq!(h.as_int(), Some(expect));
            expect += 1;
            walk = t;
        }
        assert_eq!(expect, 4, "detached Msg spine [1,2,3] intact after drops");
    }

    // -----------------------------------------------------------------------
    // erts_internal:process_display/2 -- backtrace text formatting.
    //
    // The pure formatter is unit-tested directly so the OTP-shaped line
    // vocabulary is asserted without racing on a captured stderr stream
    // (parallel cargo tests share the real fd). The end-to-end dispatch path
    // -- return atom + that this writes to stderr -- is covered in the
    // process_bifs integration test.
    // -----------------------------------------------------------------------

    fn intern(table: &Arc<AtomTable>, s: &str) -> dreamvm_term::AtomIndex {
        table.intern(s).unwrap()
    }

    #[test]
    fn process_display_backtrace_text_uses_initial_call_when_no_recorded_calls() {
        let atoms = Arc::new(AtomTable::default());
        let mut pt = make_table_with_atoms(Arc::clone(&atoms));
        let pid = pt.spawn(SpawnOpts::default());

        // No save_calls recording -> the spawn point is the deepest reachable
        // frame. Set initial_call directly (the scheduler does this at spawn).
        let m = intern(&atoms, "my_server");
        let f = intern(&atoms, "init");
        pt.get_mut(&pid).unwrap().initial_call = Some((m, f, 1));

        let dump = {
            let resident_ops = dreamvm_process::ResidentOps::bind(&mut pt, None);
            let target = resident_ops.resident_info(&pid).unwrap();
            process_display_backtrace_text(&resident_ops, &pid, &target)
        };

        // OTP line vocabulary: =proc_stack:, Program counter:, arity =, and
        // Spawned as: -- the program counter falls back to the spawn point.
        assert!(dump.contains("=proc_stack:"), "dump:\n{dump}");
        assert!(
            dump.contains("Program counter: my_server:init/1"),
            "dump:\n{dump}"
        );
        assert!(dump.contains("arity = 1"), "dump:\n{dump}");
        assert!(
            dump.contains("Spawned as: my_server:init/1"),
            "dump:\n{dump}"
        );
        assert!(!dump.is_empty(), "backtrace dump must be non-empty");
    }

    #[test]
    fn process_display_backtrace_text_walks_recorded_call_frames_newest_first() {
        let atoms = Arc::new(AtomTable::default());
        let mut pt = make_table_with_atoms(Arc::clone(&atoms));
        let pid = pt.spawn(SpawnOpts::default());

        let (gm, gf) = (intern(&atoms, "gen_server"), intern(&atoms, "loop"));
        let (lm, lf) = (intern(&atoms, "lists"), intern(&atoms, "foldl"));
        let (mm, mf) = (intern(&atoms, "maps"), intern(&atoms, "get"));

        {
            let proc = pt.get_mut(&pid).unwrap();
            proc.flags.save_calls_depth = Some(8);
            // VecDeque is oldest-first; push oldest..newest.
            let buf = &mut proc.rare_mut().last_calls;
            buf.push_back((gm, gf, 0)); // oldest
            buf.push_back((lm, lf, 3));
            buf.push_back((mm, mf, 2)); // newest
        }

        let dump = {
            let resident_ops = dreamvm_process::ResidentOps::bind(&mut pt, None);
            let target = resident_ops.resident_info(&pid).unwrap();
            process_display_backtrace_text(&resident_ops, &pid, &target)
        };

        // Newest recorded call is the program counter.
        assert!(
            dump.contains("Program counter: maps:get/2"),
            "dump:\n{dump}"
        );
        assert!(dump.contains("arity = 2"), "dump:\n{dump}");
        // Older frames appear as SReturn-addr lines, newest-first.
        assert!(
            dump.contains("SReturn addr (lists:foldl/3)"),
            "dump:\n{dump}"
        );
        assert!(
            dump.contains("SReturn addr (gen_server:loop/0)"),
            "dump:\n{dump}"
        );
        // Ordering: lists:foldl (newer) precedes gen_server:loop (older).
        let foldl_at = dump.find("lists:foldl").unwrap();
        let loop_at = dump.find("gen_server:loop").unwrap();
        assert!(
            foldl_at < loop_at,
            "newer frame must precede older:\n{dump}"
        );
    }
}
