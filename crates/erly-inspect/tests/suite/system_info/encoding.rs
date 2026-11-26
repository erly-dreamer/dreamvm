use erly_etf::{BigInt, Sign, Term, encode_with_prefix};
use erly_inspect::system_info::{
    CpuTopologyVariant, MaxHeapSize, MaxHeapSizeOptions, MemoryType, MicrostateAccountingAction,
    MultiSchedulingBlockState, NodeFilter, NodesInfoOptions, RpcEnvelope, StatisticsKey,
    SystemFlag, SystemInfoError, SystemInfoKey, SystemInfoValue, encode_memory_call,
    encode_memory_one_call, encode_nodes_call, encode_nodes_filtered_call,
    encode_nodes_with_info_call, encode_statistics_call, encode_system_flag_call,
    encode_system_info_call, parse_system_info_reply,
};
use erly_symbols::Atom;

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn atom_term(s: &str) -> Term {
    Term::Atom(Atom::known(s))
}

/// Extract the single argument from a one-arg proper call list.
fn single_arg(env: &RpcEnvelope) -> &Term {
    match &env.args {
        Term::List { elements, tail } => {
            assert!(
                matches!(tail.as_ref(), Term::Nil),
                "expected proper one-arg list with Nil tail, got {tail:?}"
            );
            assert_eq!(
                elements.len(),
                1,
                "expected one arg, got {}",
                elements.len()
            );
            &elements[0]
        }
        other => panic!("expected list args, got {other:?}"),
    }
}

/// Extract two args from a two-arg call list. The outer list must be
/// proper: the OTP BIF callers these fixtures pin take proper argument
/// lists, so an improper tail would change the wire shape under test.
fn two_args(env: &RpcEnvelope) -> (&Term, &Term) {
    match &env.args {
        Term::List { elements, tail } => {
            assert!(
                matches!(tail.as_ref(), Term::Nil),
                "expected proper two-arg list with Nil tail, got {tail:?}"
            );
            assert_eq!(elements.len(), 2, "expected two args");
            (&elements[0], &elements[1])
        }
        other => panic!("expected list args, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// system_info encoder
// ---------------------------------------------------------------------------

fn system_info_wire(key: SystemInfoKey) -> Term {
    let env = encode_system_info_call(key);
    assert_eq!(env.module.as_str(), "erlang");
    assert_eq!(env.function.as_str(), "system_info");
    assert_eq!(env.label, "erlang:system_info");
    single_arg(&env).clone()
}

#[test]
fn system_info_key_system_version() {
    assert_eq!(
        system_info_wire(SystemInfoKey::SystemVersion),
        atom_term("system_version")
    );
}

#[test]
fn system_info_key_otp_release() {
    assert_eq!(
        system_info_wire(SystemInfoKey::OtpRelease),
        atom_term("otp_release")
    );
}

#[test]
fn system_info_key_version() {
    assert_eq!(
        system_info_wire(SystemInfoKey::Version),
        atom_term("version")
    );
}

#[test]
fn system_info_key_system_architecture() {
    assert_eq!(
        system_info_wire(SystemInfoKey::SystemArchitecture),
        atom_term("system_architecture")
    );
}

#[test]
fn system_info_key_machine() {
    assert_eq!(
        system_info_wire(SystemInfoKey::Machine),
        atom_term("machine")
    );
}

#[test]
fn system_info_key_driver_version() {
    assert_eq!(
        system_info_wire(SystemInfoKey::DriverVersion),
        atom_term("driver_version")
    );
}

#[test]
fn system_info_key_nif_version() {
    assert_eq!(
        system_info_wire(SystemInfoKey::NifVersion),
        atom_term("nif_version")
    );
}

#[test]
fn system_info_key_emu_flavor() {
    assert_eq!(
        system_info_wire(SystemInfoKey::EmuFlavor),
        atom_term("emu_flavor")
    );
}

#[test]
fn system_info_key_emu_type() {
    assert_eq!(
        system_info_wire(SystemInfoKey::EmuType),
        atom_term("emu_type")
    );
}

#[test]
fn system_info_key_build_type() {
    assert_eq!(
        system_info_wire(SystemInfoKey::BuildType),
        atom_term("build_type")
    );
}

#[test]
fn system_info_key_compat_rel() {
    assert_eq!(
        system_info_wire(SystemInfoKey::CompatRel),
        atom_term("compat_rel")
    );
}

#[test]
fn system_info_key_os_type() {
    assert_eq!(
        system_info_wire(SystemInfoKey::OsType),
        atom_term("os_type")
    );
}

#[test]
fn system_info_key_os_version() {
    assert_eq!(
        system_info_wire(SystemInfoKey::OsVersion),
        atom_term("os_version")
    );
}

#[test]
fn system_info_key_endian() {
    assert_eq!(system_info_wire(SystemInfoKey::Endian), atom_term("endian"));
}

#[test]
fn system_info_key_break_ignored() {
    assert_eq!(
        system_info_wire(SystemInfoKey::BreakIgnored),
        atom_term("break_ignored")
    );
}

#[test]
fn system_info_key_process_count() {
    assert_eq!(
        system_info_wire(SystemInfoKey::ProcessCount),
        atom_term("process_count")
    );
}

#[test]
fn system_info_key_process_limit() {
    assert_eq!(
        system_info_wire(SystemInfoKey::ProcessLimit),
        atom_term("process_limit")
    );
}

#[test]
fn system_info_key_port_count() {
    assert_eq!(
        system_info_wire(SystemInfoKey::PortCount),
        atom_term("port_count")
    );
}

#[test]
fn system_info_key_port_limit() {
    assert_eq!(
        system_info_wire(SystemInfoKey::PortLimit),
        atom_term("port_limit")
    );
}

#[test]
fn system_info_key_atom_count() {
    assert_eq!(
        system_info_wire(SystemInfoKey::AtomCount),
        atom_term("atom_count")
    );
}

#[test]
fn system_info_key_atom_limit() {
    assert_eq!(
        system_info_wire(SystemInfoKey::AtomLimit),
        atom_term("atom_limit")
    );
}

#[test]
fn system_info_key_ets_count() {
    assert_eq!(
        system_info_wire(SystemInfoKey::EtsCount),
        atom_term("ets_count")
    );
}

#[test]
fn system_info_key_ets_limit() {
    assert_eq!(
        system_info_wire(SystemInfoKey::EtsLimit),
        atom_term("ets_limit")
    );
}

#[test]
fn system_info_key_ets_realloc_moves() {
    assert_eq!(
        system_info_wire(SystemInfoKey::EtsReallocMoves),
        atom_term("ets_realloc_moves")
    );
}

#[test]
fn system_info_key_ets_always_compress() {
    assert_eq!(
        system_info_wire(SystemInfoKey::EtsAlwaysCompress),
        atom_term("ets_always_compress")
    );
}

#[test]
fn system_info_key_schedulers() {
    assert_eq!(
        system_info_wire(SystemInfoKey::Schedulers),
        atom_term("schedulers")
    );
}

#[test]
fn system_info_key_schedulers_online() {
    assert_eq!(
        system_info_wire(SystemInfoKey::SchedulersOnline),
        atom_term("schedulers_online")
    );
}

#[test]
fn system_info_key_logical_processors() {
    assert_eq!(
        system_info_wire(SystemInfoKey::LogicalProcessors),
        atom_term("logical_processors")
    );
}

#[test]
fn system_info_key_logical_processors_online() {
    assert_eq!(
        system_info_wire(SystemInfoKey::LogicalProcessorsOnline),
        atom_term("logical_processors_online")
    );
}

#[test]
fn system_info_key_logical_processors_available() {
    assert_eq!(
        system_info_wire(SystemInfoKey::LogicalProcessorsAvailable),
        atom_term("logical_processors_available")
    );
}

#[test]
fn system_info_key_dirty_cpu_schedulers() {
    assert_eq!(
        system_info_wire(SystemInfoKey::DirtyCpuSchedulers),
        atom_term("dirty_cpu_schedulers")
    );
}

#[test]
fn system_info_key_dirty_cpu_schedulers_online() {
    assert_eq!(
        system_info_wire(SystemInfoKey::DirtyCpuSchedulersOnline),
        atom_term("dirty_cpu_schedulers_online")
    );
}

#[test]
fn system_info_key_dirty_io_schedulers() {
    assert_eq!(
        system_info_wire(SystemInfoKey::DirtyIoSchedulers),
        atom_term("dirty_io_schedulers")
    );
}

#[test]
fn system_info_key_smp_support() {
    assert_eq!(
        system_info_wire(SystemInfoKey::SmpSupport),
        atom_term("smp_support")
    );
}

#[test]
fn system_info_key_wordsize() {
    assert_eq!(
        system_info_wire(SystemInfoKey::Wordsize),
        atom_term("wordsize")
    );
}

#[test]
fn system_info_key_heap_sizes() {
    assert_eq!(
        system_info_wire(SystemInfoKey::HeapSizes),
        atom_term("heap_sizes")
    );
}

#[test]
fn system_info_key_creation() {
    assert_eq!(
        system_info_wire(SystemInfoKey::Creation),
        atom_term("creation")
    );
}

#[test]
fn system_info_key_start_time() {
    assert_eq!(
        system_info_wire(SystemInfoKey::StartTime),
        atom_term("start_time")
    );
}

#[test]
fn system_info_key_end_time() {
    assert_eq!(
        system_info_wire(SystemInfoKey::EndTime),
        atom_term("end_time")
    );
}

#[test]
fn system_info_key_time_correction() {
    assert_eq!(
        system_info_wire(SystemInfoKey::TimeCorrection),
        atom_term("time_correction")
    );
}

#[test]
fn system_info_key_time_offset() {
    assert_eq!(
        system_info_wire(SystemInfoKey::TimeOffset),
        atom_term("time_offset")
    );
}

#[test]
fn system_info_key_time_warp_mode() {
    assert_eq!(
        system_info_wire(SystemInfoKey::TimeWarpMode),
        atom_term("time_warp_mode")
    );
}

#[test]
fn system_info_key_async_dist() {
    assert_eq!(
        system_info_wire(SystemInfoKey::AsyncDist),
        atom_term("async_dist")
    );
}

#[test]
fn system_info_key_kernel_poll() {
    assert_eq!(
        system_info_wire(SystemInfoKey::KernelPoll),
        atom_term("kernel_poll")
    );
}

#[test]
fn system_info_key_debug_compiled() {
    assert_eq!(
        system_info_wire(SystemInfoKey::DebugCompiled),
        atom_term("debug_compiled")
    );
}

#[test]
fn system_info_key_thread_pool_size() {
    assert_eq!(
        system_info_wire(SystemInfoKey::ThreadPoolSize),
        atom_term("thread_pool_size")
    );
}

// Widened keys -- atom-name wire mapping.
#[test]
fn system_info_key_allocated_areas() {
    assert_eq!(
        system_info_wire(SystemInfoKey::AllocatedAreas),
        atom_term("allocated_areas")
    );
}

#[test]
fn system_info_key_allocator() {
    assert_eq!(
        system_info_wire(SystemInfoKey::Allocator),
        atom_term("allocator")
    );
}

#[test]
fn system_info_key_alloc_util_allocators() {
    assert_eq!(
        system_info_wire(SystemInfoKey::AllocUtilAllocators),
        atom_term("alloc_util_allocators")
    );
}

#[test]
fn system_info_key_c_compiler_used() {
    assert_eq!(
        system_info_wire(SystemInfoKey::CCompilerUsed),
        atom_term("c_compiler_used")
    );
}

#[test]
fn system_info_key_check_io() {
    assert_eq!(
        system_info_wire(SystemInfoKey::CheckIo),
        atom_term("check_io")
    );
}

#[test]
fn system_info_key_cpu_topology() {
    assert_eq!(
        system_info_wire(SystemInfoKey::CpuTopology),
        atom_term("cpu_topology")
    );
}

#[test]
fn system_info_key_cpu_quota() {
    assert_eq!(
        system_info_wire(SystemInfoKey::CpuQuota),
        atom_term("cpu_quota")
    );
}

#[test]
fn system_info_key_delayed_node_table_gc() {
    assert_eq!(
        system_info_wire(SystemInfoKey::DelayedNodeTableGc),
        atom_term("delayed_node_table_gc")
    );
}

#[test]
fn system_info_key_dist() {
    assert_eq!(system_info_wire(SystemInfoKey::Dist), atom_term("dist"));
}

#[test]
fn system_info_key_dist_buf_busy_limit() {
    assert_eq!(
        system_info_wire(SystemInfoKey::DistBufBusyLimit),
        atom_term("dist_buf_busy_limit")
    );
}

#[test]
fn system_info_key_dist_ctrl() {
    assert_eq!(
        system_info_wire(SystemInfoKey::DistCtrl),
        atom_term("dist_ctrl")
    );
}

#[test]
fn system_info_key_dynamic_trace() {
    assert_eq!(
        system_info_wire(SystemInfoKey::DynamicTrace),
        atom_term("dynamic_trace")
    );
}

#[test]
fn system_info_key_dynamic_trace_probes() {
    assert_eq!(
        system_info_wire(SystemInfoKey::DynamicTraceProbes),
        atom_term("dynamic_trace_probes")
    );
}

#[test]
fn system_info_key_eager_check_io() {
    assert_eq!(
        system_info_wire(SystemInfoKey::EagerCheckIo),
        atom_term("eager_check_io")
    );
}

#[test]
fn system_info_key_embedded_3pps() {
    assert_eq!(
        system_info_wire(SystemInfoKey::Embedded3pps),
        atom_term("embedded_3pps")
    );
}

#[test]
fn system_info_key_fullsweep_after() {
    assert_eq!(
        system_info_wire(SystemInfoKey::FullsweepAfter),
        atom_term("fullsweep_after")
    );
}

#[test]
fn system_info_key_garbage_collection() {
    assert_eq!(
        system_info_wire(SystemInfoKey::GarbageCollection),
        atom_term("garbage_collection")
    );
}

#[test]
fn system_info_key_halt_flush_timeout() {
    assert_eq!(
        system_info_wire(SystemInfoKey::HaltFlushTimeout),
        atom_term("halt_flush_timeout")
    );
}

#[test]
fn system_info_key_heap_type() {
    assert_eq!(
        system_info_wire(SystemInfoKey::HeapType),
        atom_term("heap_type")
    );
}

#[test]
fn system_info_key_info() {
    assert_eq!(system_info_wire(SystemInfoKey::Info), atom_term("info"));
}

#[test]
fn system_info_key_loaded() {
    assert_eq!(system_info_wire(SystemInfoKey::Loaded), atom_term("loaded"));
}

#[test]
fn system_info_key_max_heap_size() {
    assert_eq!(
        system_info_wire(SystemInfoKey::MaxHeapSize),
        atom_term("max_heap_size")
    );
}

#[test]
fn system_info_key_message_queue_data() {
    assert_eq!(
        system_info_wire(SystemInfoKey::MessageQueueData),
        atom_term("message_queue_data")
    );
}

#[test]
fn system_info_key_min_heap_size() {
    assert_eq!(
        system_info_wire(SystemInfoKey::MinHeapSize),
        atom_term("min_heap_size")
    );
}

#[test]
fn system_info_key_min_bin_vheap_size() {
    assert_eq!(
        system_info_wire(SystemInfoKey::MinBinVheapSize),
        atom_term("min_bin_vheap_size")
    );
}

#[test]
fn system_info_key_modified_timing_level() {
    assert_eq!(
        system_info_wire(SystemInfoKey::ModifiedTimingLevel),
        atom_term("modified_timing_level")
    );
}

#[test]
fn system_info_key_multi_scheduling() {
    assert_eq!(
        system_info_wire(SystemInfoKey::MultiScheduling),
        atom_term("multi_scheduling")
    );
}

#[test]
fn system_info_key_multi_scheduling_blockers() {
    assert_eq!(
        system_info_wire(SystemInfoKey::MultiSchedulingBlockers),
        atom_term("multi_scheduling_blockers")
    );
}

#[test]
fn system_info_key_normal_multi_scheduling_blockers() {
    assert_eq!(
        system_info_wire(SystemInfoKey::NormalMultiSchedulingBlockers),
        atom_term("normal_multi_scheduling_blockers")
    );
}

#[test]
fn system_info_key_os_monotonic_time_source() {
    assert_eq!(
        system_info_wire(SystemInfoKey::OsMonotonicTimeSource),
        atom_term("os_monotonic_time_source")
    );
}

#[test]
fn system_info_key_os_system_time_source() {
    assert_eq!(
        system_info_wire(SystemInfoKey::OsSystemTimeSource),
        atom_term("os_system_time_source")
    );
}

#[test]
fn system_info_key_outstanding_system_requests_limit() {
    assert_eq!(
        system_info_wire(SystemInfoKey::OutstandingSystemRequestsLimit),
        atom_term("outstanding_system_requests_limit")
    );
}

#[test]
fn system_info_key_port_parallelism() {
    assert_eq!(
        system_info_wire(SystemInfoKey::PortParallelism),
        atom_term("port_parallelism")
    );
}

#[test]
fn system_info_key_procs() {
    assert_eq!(system_info_wire(SystemInfoKey::Procs), atom_term("procs"));
}

#[test]
fn system_info_key_scheduler_bind_type() {
    assert_eq!(
        system_info_wire(SystemInfoKey::SchedulerBindType),
        atom_term("scheduler_bind_type")
    );
}

#[test]
fn system_info_key_scheduler_bindings() {
    assert_eq!(
        system_info_wire(SystemInfoKey::SchedulerBindings),
        atom_term("scheduler_bindings")
    );
}

#[test]
fn system_info_key_scheduler_id() {
    assert_eq!(
        system_info_wire(SystemInfoKey::SchedulerId),
        atom_term("scheduler_id")
    );
}

#[test]
fn system_info_key_sequential_tracer() {
    assert_eq!(
        system_info_wire(SystemInfoKey::SequentialTracer),
        atom_term("sequential_tracer")
    );
}

#[test]
fn system_info_key_snifs() {
    assert_eq!(system_info_wire(SystemInfoKey::Snifs), atom_term("snifs"));
}

#[test]
fn system_info_key_system_logger() {
    assert_eq!(
        system_info_wire(SystemInfoKey::SystemLogger),
        atom_term("system_logger")
    );
}

#[test]
fn system_info_key_threads() {
    assert_eq!(
        system_info_wire(SystemInfoKey::Threads),
        atom_term("threads")
    );
}

#[test]
fn system_info_key_tolerant_timeofday() {
    assert_eq!(
        system_info_wire(SystemInfoKey::TolerantTimeofday),
        atom_term("tolerant_timeofday")
    );
}

#[test]
fn system_info_key_trace_control_word() {
    assert_eq!(
        system_info_wire(SystemInfoKey::TraceControlWord),
        atom_term("trace_control_word")
    );
}

#[test]
fn system_info_key_update_cpu_info() {
    assert_eq!(
        system_info_wire(SystemInfoKey::UpdateCpuInfo),
        atom_term("update_cpu_info")
    );
}

// ---------------------------------------------------------------------------
// statistics encoder
// ---------------------------------------------------------------------------

fn statistics_wire(key: StatisticsKey) -> Term {
    let env = encode_statistics_call(key);
    assert_eq!(env.module.as_str(), "erlang");
    assert_eq!(env.function.as_str(), "statistics");
    assert_eq!(env.label, "erlang:statistics");
    single_arg(&env).clone()
}

#[test]
fn statistics_key_context_switches() {
    assert_eq!(
        statistics_wire(StatisticsKey::ContextSwitches),
        atom_term("context_switches")
    );
}

#[test]
fn statistics_key_exact_reductions() {
    assert_eq!(
        statistics_wire(StatisticsKey::ExactReductions),
        atom_term("exact_reductions")
    );
}

#[test]
fn statistics_key_garbage_collection() {
    assert_eq!(
        statistics_wire(StatisticsKey::GarbageCollection),
        atom_term("garbage_collection")
    );
}

#[test]
fn statistics_key_io() {
    assert_eq!(statistics_wire(StatisticsKey::Io), atom_term("io"));
}

#[test]
fn statistics_key_reductions() {
    assert_eq!(
        statistics_wire(StatisticsKey::Reductions),
        atom_term("reductions")
    );
}

#[test]
fn statistics_key_run_queue() {
    assert_eq!(
        statistics_wire(StatisticsKey::RunQueue),
        atom_term("run_queue")
    );
}

#[test]
fn statistics_key_run_queue_lengths() {
    assert_eq!(
        statistics_wire(StatisticsKey::RunQueueLengths),
        atom_term("run_queue_lengths")
    );
}

#[test]
fn statistics_key_run_queue_lengths_all() {
    assert_eq!(
        statistics_wire(StatisticsKey::RunQueueLengthsAll),
        atom_term("run_queue_lengths_all")
    );
}

#[test]
fn statistics_key_total_active_tasks() {
    assert_eq!(
        statistics_wire(StatisticsKey::TotalActiveTasks),
        atom_term("total_active_tasks")
    );
}

#[test]
fn statistics_key_total_active_tasks_all() {
    assert_eq!(
        statistics_wire(StatisticsKey::TotalActiveTasksAll),
        atom_term("total_active_tasks_all")
    );
}

#[test]
fn statistics_key_total_run_queue_lengths() {
    assert_eq!(
        statistics_wire(StatisticsKey::TotalRunQueueLengths),
        atom_term("total_run_queue_lengths")
    );
}

#[test]
fn statistics_key_total_run_queue_lengths_all() {
    assert_eq!(
        statistics_wire(StatisticsKey::TotalRunQueueLengthsAll),
        atom_term("total_run_queue_lengths_all")
    );
}

#[test]
fn statistics_key_runtime() {
    assert_eq!(
        statistics_wire(StatisticsKey::Runtime),
        atom_term("runtime")
    );
}

#[test]
fn statistics_key_scheduler_wall_time() {
    assert_eq!(
        statistics_wire(StatisticsKey::SchedulerWallTime),
        atom_term("scheduler_wall_time")
    );
}

#[test]
fn statistics_key_scheduler_wall_time_all() {
    assert_eq!(
        statistics_wire(StatisticsKey::SchedulerWallTimeAll),
        atom_term("scheduler_wall_time_all")
    );
}

#[test]
fn statistics_key_wall_clock() {
    assert_eq!(
        statistics_wire(StatisticsKey::WallClock),
        atom_term("wall_clock")
    );
}

#[test]
fn statistics_key_active_tasks() {
    assert_eq!(
        statistics_wire(StatisticsKey::ActiveTasks),
        atom_term("active_tasks")
    );
}

#[test]
fn statistics_key_active_tasks_all() {
    assert_eq!(
        statistics_wire(StatisticsKey::ActiveTasksAll),
        atom_term("active_tasks_all")
    );
}

#[test]
fn statistics_key_microstate_accounting() {
    assert_eq!(
        statistics_wire(StatisticsKey::MicrostateAccounting),
        atom_term("microstate_accounting")
    );
}

// ---------------------------------------------------------------------------
// memory encoders
// ---------------------------------------------------------------------------

#[test]
fn memory_call_has_nil_args() {
    let env = encode_memory_call();
    assert_eq!(env.module.as_str(), "erlang");
    assert_eq!(env.function.as_str(), "memory");
    assert_eq!(env.label, "erlang:memory");
    assert_eq!(env.args, Term::Nil);
}

fn memory_one_wire(ty: MemoryType) -> Term {
    let env = encode_memory_one_call(ty);
    assert_eq!(env.module.as_str(), "erlang");
    assert_eq!(env.function.as_str(), "memory");
    single_arg(&env).clone()
}

#[test]
fn memory_type_total() {
    assert_eq!(memory_one_wire(MemoryType::Total), atom_term("total"));
}

#[test]
fn memory_type_processes() {
    assert_eq!(
        memory_one_wire(MemoryType::Processes),
        atom_term("processes")
    );
}

#[test]
fn memory_type_processes_used() {
    assert_eq!(
        memory_one_wire(MemoryType::ProcessesUsed),
        atom_term("processes_used")
    );
}

#[test]
fn memory_type_system() {
    assert_eq!(memory_one_wire(MemoryType::System), atom_term("system"));
}

#[test]
fn memory_type_atom() {
    assert_eq!(memory_one_wire(MemoryType::Atom), atom_term("atom"));
}

#[test]
fn memory_type_atom_used() {
    assert_eq!(
        memory_one_wire(MemoryType::AtomUsed),
        atom_term("atom_used")
    );
}

#[test]
fn memory_type_binary() {
    assert_eq!(memory_one_wire(MemoryType::Binary), atom_term("binary"));
}

#[test]
fn memory_type_code() {
    assert_eq!(memory_one_wire(MemoryType::Code), atom_term("code"));
}

#[test]
fn memory_type_ets() {
    assert_eq!(memory_one_wire(MemoryType::Ets), atom_term("ets"));
}

// ---------------------------------------------------------------------------
// nodes encoders
// ---------------------------------------------------------------------------

#[test]
fn nodes_call_has_nil_args() {
    let env = encode_nodes_call();
    assert_eq!(env.module.as_str(), "erlang");
    assert_eq!(env.function.as_str(), "nodes");
    assert_eq!(env.label, "erlang:nodes");
    assert_eq!(env.args, Term::Nil);
}

#[test]
fn nodes_filtered_visible() {
    let env = encode_nodes_filtered_call(&NodeFilter::Visible).unwrap();
    assert_eq!(single_arg(&env), &atom_term("visible"));
}

#[test]
fn nodes_filtered_hidden() {
    let env = encode_nodes_filtered_call(&NodeFilter::Hidden).unwrap();
    assert_eq!(single_arg(&env), &atom_term("hidden"));
}

#[test]
fn nodes_filtered_connected() {
    let env = encode_nodes_filtered_call(&NodeFilter::Connected).unwrap();
    assert_eq!(single_arg(&env), &atom_term("connected"));
}

#[test]
fn nodes_filtered_this() {
    let env = encode_nodes_filtered_call(&NodeFilter::This).unwrap();
    assert_eq!(single_arg(&env), &atom_term("this"));
}

#[test]
fn nodes_filtered_known() {
    let env = encode_nodes_filtered_call(&NodeFilter::Known).unwrap();
    assert_eq!(single_arg(&env), &atom_term("known"));
}

#[test]
fn nodes_filtered_multi_produces_list() {
    let env = encode_nodes_filtered_call(&NodeFilter::Multi(vec![
        NodeFilter::Visible,
        NodeFilter::Hidden,
    ]))
    .unwrap();
    let arg = single_arg(&env);
    // The whole inner filter term is pinned, terminator included: a
    // nonempty tail would still be an atom list but not the OTP
    // argument shape.
    assert_eq!(
        arg,
        &Term::List {
            elements: vec![atom_term("visible"), atom_term("hidden")],
            tail: Box::new(Term::Nil),
        }
    );
}

#[test]
fn nodes_with_info_encodes_opts_as_map() {
    // Per the OTP spec at erlang.erl:11630, InfoOpts is a map
    // `#{connection_id => boolean(), node_type => boolean()}`,
    // not a proplist. Encoding as a list surfaces as `badarg`.
    let opts = NodesInfoOptions {
        connection_id: true,
        node_type: true,
    };
    let env = encode_nodes_with_info_call(&NodeFilter::Visible, &opts).unwrap();
    let (filter_arg, opts_arg) = two_args(&env);
    assert_eq!(filter_arg, &atom_term("visible"));
    match opts_arg {
        Term::Map(pairs) => {
            assert_eq!(pairs.len(), 2);
            assert!(
                pairs.iter().any(|(k, v)| matches!(
                    (k, v),
                    (Term::Atom(a), Term::Atom(b))
                        if a.as_str() == "connection_id" && b.as_str() == "true"
                )),
                "missing connection_id => true entry: {pairs:?}"
            );
            assert!(
                pairs.iter().any(|(k, v)| matches!(
                    (k, v),
                    (Term::Atom(a), Term::Atom(b))
                        if a.as_str() == "node_type" && b.as_str() == "true"
                )),
                "missing node_type => true entry: {pairs:?}"
            );
        }
        other => panic!("expected Map opts, got {other:?}"),
    }
}

#[test]
fn nodes_with_info_no_opts_produces_empty_map() {
    let opts = NodesInfoOptions::default();
    let env = encode_nodes_with_info_call(&NodeFilter::Visible, &opts).unwrap();
    let (_, opts_arg) = two_args(&env);
    match opts_arg {
        Term::Map(pairs) => assert!(pairs.is_empty(), "expected empty map, got {pairs:?}"),
        other => panic!("expected empty Map, got {other:?}"),
    }
}

#[test]
fn nodes_with_info_only_connection_id() {
    let opts = NodesInfoOptions {
        connection_id: true,
        node_type: false,
    };
    let env = encode_nodes_with_info_call(&NodeFilter::Connected, &opts).unwrap();
    let (filter_arg, opts_arg) = two_args(&env);
    // The selector is part of the wire shape under test.
    assert_eq!(filter_arg, &atom_term("connected"));
    // Compare the exact sole option pair: a different key, a value
    // other than `true`, or an extra entry must fail.
    assert_eq!(
        opts_arg,
        &Term::Map(vec![(atom_term("connection_id"), atom_term("true"))])
    );
}

// ---------------------------------------------------------------------------
// system_flag encoder
// ---------------------------------------------------------------------------

#[test]
fn system_flag_backtrace_depth() {
    let env = encode_system_flag_call(&SystemFlag::BacktraceDepth(20)).unwrap();
    let (flag, val) = two_args(&env);
    assert_eq!(flag, &atom_term("backtrace_depth"));
    assert_eq!(val, &Term::Integer(20));
}

#[test]
fn system_flag_fullsweep_after() {
    let env = encode_system_flag_call(&SystemFlag::FullsweepAfter(65535)).unwrap();
    let (flag, val) = two_args(&env);
    assert_eq!(flag, &atom_term("fullsweep_after"));
    assert_eq!(val, &Term::Integer(65535));
}

#[test]
fn system_flag_min_heap_size() {
    let env = encode_system_flag_call(&SystemFlag::MinHeapSize(233)).unwrap();
    let (flag, val) = two_args(&env);
    assert_eq!(flag, &atom_term("min_heap_size"));
    assert_eq!(val, &Term::Integer(233));
}

#[test]
fn system_flag_min_bin_vheap_size() {
    let env = encode_system_flag_call(&SystemFlag::MinBinVHeapSize(46422)).unwrap();
    let (flag, val) = two_args(&env);
    assert_eq!(flag, &atom_term("min_bin_vheap_size"));
    assert_eq!(val, &Term::Integer(46422));
}

#[test]
fn system_flag_max_heap_size_integer_form() {
    let env = encode_system_flag_call(&SystemFlag::MaxHeapSize(MaxHeapSize::Size(1_000))).unwrap();
    let (flag, val) = two_args(&env);
    assert_eq!(flag, &atom_term("max_heap_size"));
    assert_eq!(val, &Term::Integer(1_000));
}

#[test]
fn system_flag_max_heap_size_map_omits_unspecified_options() {
    let env = encode_system_flag_call(&SystemFlag::MaxHeapSize(MaxHeapSize::Options(
        MaxHeapSizeOptions::new(2_000),
    )))
    .unwrap();
    let (_, val) = two_args(&env);
    assert_eq!(
        val,
        &Term::Map(vec![(atom_term("size"), Term::Integer(2_000))])
    );
}

#[test]
fn system_flag_max_heap_size_map_encodes_all_options() {
    // Two exact-map cases with complementary presence and values so a
    // swapped encoding of any two of the three boolean fields fails:
    // the first separates include_shared_binaries from kill, the
    // second separates error_logger from kill while omitting
    // include_shared_binaries.
    for (kill, error_logger, include_shared_binaries, expected) in [
        (
            Some(false),
            Some(true),
            Some(true),
            vec![
                (atom_term("size"), Term::Integer(3_000)),
                (atom_term("kill"), atom_term("false")),
                (atom_term("error_logger"), atom_term("true")),
                (atom_term("include_shared_binaries"), atom_term("true")),
            ],
        ),
        (
            Some(true),
            Some(false),
            None,
            vec![
                (atom_term("size"), Term::Integer(3_000)),
                (atom_term("kill"), atom_term("true")),
                (atom_term("error_logger"), atom_term("false")),
            ],
        ),
    ] {
        let env = encode_system_flag_call(&SystemFlag::MaxHeapSize(MaxHeapSize::Options(
            MaxHeapSizeOptions {
                size: 3_000,
                kill,
                error_logger,
                include_shared_binaries,
            },
        )))
        .unwrap();
        let (_, val) = two_args(&env);
        assert_eq!(val, &Term::Map(expected));
    }
}

#[test]
fn system_flag_scheduler_wall_time_true() {
    let env = encode_system_flag_call(&SystemFlag::SchedulerWallTime(true)).unwrap();
    let (flag, val) = two_args(&env);
    assert_eq!(flag, &atom_term("scheduler_wall_time"));
    assert_eq!(val, &atom_term("true"));
}

#[test]
fn system_flag_scheduler_wall_time_false() {
    let env = encode_system_flag_call(&SystemFlag::SchedulerWallTime(false)).unwrap();
    let (_, val) = two_args(&env);
    assert_eq!(val, &atom_term("false"));
}

#[test]
fn system_flag_microstate_accounting_true() {
    let env = encode_system_flag_call(&SystemFlag::MicrostateAccounting(
        MicrostateAccountingAction::TrueAction,
    ))
    .unwrap();
    let (flag, val) = two_args(&env);
    assert_eq!(flag, &atom_term("microstate_accounting"));
    assert_eq!(val, &atom_term("true"));
}

#[test]
fn system_flag_microstate_accounting_false() {
    let env = encode_system_flag_call(&SystemFlag::MicrostateAccounting(
        MicrostateAccountingAction::FalseAction,
    ))
    .unwrap();
    let (_, val) = two_args(&env);
    assert_eq!(val, &atom_term("false"));
}

#[test]
fn system_flag_microstate_accounting_reset() {
    let env = encode_system_flag_call(&SystemFlag::MicrostateAccounting(
        MicrostateAccountingAction::Reset,
    ))
    .unwrap();
    let (_, val) = two_args(&env);
    assert_eq!(val, &atom_term("reset"));
}

#[test]
fn system_flag_schedulers_online() {
    let env = encode_system_flag_call(&SystemFlag::SchedulersOnline(4)).unwrap();
    let (flag, val) = two_args(&env);
    assert_eq!(flag, &atom_term("schedulers_online"));
    assert_eq!(val, &Term::Integer(4));
}

#[test]
fn system_flag_dirty_cpu_schedulers_online() {
    let env = encode_system_flag_call(&SystemFlag::DirtyCpuSchedulersOnline(2)).unwrap();
    let (flag, val) = two_args(&env);
    assert_eq!(flag, &atom_term("dirty_cpu_schedulers_online"));
    assert_eq!(val, &Term::Integer(2));
}

#[test]
fn system_flag_multi_scheduling_block() {
    let env = encode_system_flag_call(&SystemFlag::MultiScheduling(
        MultiSchedulingBlockState::Block,
    ))
    .unwrap();
    let (flag, val) = two_args(&env);
    assert_eq!(flag, &atom_term("multi_scheduling"));
    assert_eq!(val, &atom_term("block"));
}

#[test]
fn system_flag_multi_scheduling_unblock() {
    let env = encode_system_flag_call(&SystemFlag::MultiScheduling(
        MultiSchedulingBlockState::Unblock,
    ))
    .unwrap();
    let (_, val) = two_args(&env);
    assert_eq!(val, &atom_term("unblock"));
}

#[test]
fn system_flag_multi_scheduling_block_normal() {
    let env = encode_system_flag_call(&SystemFlag::MultiScheduling(
        MultiSchedulingBlockState::BlockNormal,
    ))
    .unwrap();
    let (_, val) = two_args(&env);
    assert_eq!(val, &atom_term("block_normal"));
}

#[test]
fn system_flag_multi_scheduling_unblock_normal() {
    let env = encode_system_flag_call(&SystemFlag::MultiScheduling(
        MultiSchedulingBlockState::UnblockNormal,
    ))
    .unwrap();
    let (_, val) = two_args(&env);
    assert_eq!(val, &atom_term("unblock_normal"));
}

#[test]
fn system_flag_outstanding_system_requests_limit() {
    let env = encode_system_flag_call(&SystemFlag::OutstandingSystemRequestsLimit(100)).unwrap();
    let (flag, val) = two_args(&env);
    assert_eq!(flag, &atom_term("outstanding_system_requests_limit"));
    assert_eq!(val, &Term::Integer(100));
}

#[test]
fn system_flag_trace_control_word_supports_full_u32_range() {
    let env = encode_system_flag_call(&SystemFlag::TraceControlWord(u32::MAX)).unwrap();
    let (flag, val) = two_args(&env);
    assert_eq!(flag, &atom_term("trace_control_word"));
    assert_eq!(
        val,
        &Term::BigInt(BigInt {
            sign: Sign::Positive,
            digits: vec![0xff; 4],
        })
    );
}

#[test]
fn system_flag_time_offset_finalizes() {
    let env = encode_system_flag_call(&SystemFlag::TimeOffsetFinalize).unwrap();
    let (flag, val) = two_args(&env);
    assert_eq!(flag, &atom_term("time_offset"));
    assert_eq!(val, &atom_term("finalize"));
}

#[test]
fn heap_size_flags_reject_values_that_are_not_otp_small_integers() {
    // min_heap_size / min_bin_vheap_size are guarded at i32. max_heap_size
    // is not: its accepted range and reported previous policies exceed
    // i32 and encode as BigInt (see the lossless-encoding tests below).
    let values = [
        SystemFlag::MinHeapSize(i32::MAX as u32 + 1),
        SystemFlag::MinBinVHeapSize(i32::MAX as u32 + 1),
    ];
    let expected_flags = ["min_heap_size", "min_bin_vheap_size"];
    for (flag, expected_flag) in values.into_iter().zip(expected_flags) {
        let err = encode_system_flag_call(&flag).unwrap_err();
        assert!(matches!(
            err,
            SystemInfoError::FlagValueOverflow {
                flag,
                value
            } if flag == expected_flag && value == i32::MAX as u32 + 1
        ));
    }
}

#[test]
fn system_flag_max_heap_size_above_u32_encodes_losslessly() {
    // A live OTP 29 peer accepts and reports sizes well above the u32
    // range (verified up to 2^58); the setter reply must round-trip
    // through the typed API. 2^32 encodes as SMALL_BIG_EXT little-endian.
    let env = encode_system_flag_call(&SystemFlag::MaxHeapSize(MaxHeapSize::Size(4_294_967_296)))
        .unwrap();
    let (flag, val) = two_args(&env);
    assert_eq!(flag, &atom_term("max_heap_size"));
    assert_eq!(
        val,
        &Term::BigInt(BigInt {
            sign: Sign::Positive,
            digits: vec![0x00, 0x00, 0x00, 0x00, 0x01],
        }),
        "expected BigInt for 2^32, got {val:?}"
    );
}

#[test]
fn system_flag_max_heap_size_map_above_u32_encodes_losslessly() {
    let env = encode_system_flag_call(&SystemFlag::MaxHeapSize(MaxHeapSize::Options(
        MaxHeapSizeOptions::new(1_152_921_504_606_846_976),
    )))
    .unwrap();
    let (_, val) = two_args(&env);
    assert_eq!(
        val,
        &Term::Map(vec![(
            atom_term("size"),
            Term::BigInt(BigInt {
                sign: Sign::Positive,
                digits: 1_152_921_504_606_846_976u64.to_le_bytes().to_vec(),
            }),
        )])
    );
}

#[test]
fn system_flag_backtrace_depth_above_i32_max_encodes_as_bigint() {
    // OTP spec: backtrace_depth :: non_neg_integer() -- no upper cap.
    // 3_000_000_000 (0xB2D05E00) exceeds i32::MAX and must encode as
    // Term::BigInt (SMALL_BIG_EXT on the wire), not be rejected.
    // Little-endian base-256: [0x00, 0x5E, 0xD0, 0xB2].
    let env = encode_system_flag_call(&SystemFlag::BacktraceDepth(3_000_000_000u32)).unwrap();
    let (flag, val) = two_args(&env);
    assert_eq!(flag, &atom_term("backtrace_depth"));
    assert_eq!(
        val,
        &Term::BigInt(BigInt {
            sign: Sign::Positive,
            digits: vec![0x00, 0x5E, 0xD0, 0xB2],
        }),
        "expected BigInt for 3_000_000_000, got {val:?}"
    );
}

#[test]
fn system_flag_fullsweep_after_above_i32_max_encodes_as_bigint() {
    // OTP spec: fullsweep_after :: non_neg_integer() -- no upper cap.
    // Same encoding path as BacktraceDepth; verify the second flag independently.
    let env = encode_system_flag_call(&SystemFlag::FullsweepAfter(3_000_000_000u32)).unwrap();
    let (flag, val) = two_args(&env);
    assert_eq!(flag, &atom_term("fullsweep_after"));
    assert_eq!(
        val,
        &Term::BigInt(BigInt {
            sign: Sign::Positive,
            digits: vec![0x00, 0x5E, 0xD0, 0xB2],
        }),
        "expected BigInt for 3_000_000_000, got {val:?}"
    );
}

#[test]
fn system_flag_nonneg_integer_bigint_round_trips_to_small_big_ext() {
    // Verify the BigInt Term encodes to SMALL_BIG_EXT bytes: tag=110,
    // n=4 (digit count), sign=0 (positive), then the four LE digits.
    let env = encode_system_flag_call(&SystemFlag::BacktraceDepth(3_000_000_000u32)).unwrap();
    let (_, val) = two_args(&env);
    let bytes = encode_with_prefix(val);
    // ETF version prefix (131) + SMALL_BIG_EXT (110) + n=4 + sign=0 + digits
    assert_eq!(
        bytes,
        vec![131, 110, 4, 0, 0x00, 0x5E, 0xD0, 0xB2],
        "unexpected ETF bytes: {bytes:?}"
    );
}

#[test]
fn system_flag_schedulers_online_at_i32_max_is_accepted() {
    // The boundary: i32::MAX must encode correctly.
    let env = encode_system_flag_call(&SystemFlag::SchedulersOnline(i32::MAX as u32)).unwrap();
    let (_, val) = two_args(&env);
    assert_eq!(val, &Term::Integer(i32::MAX));
}

#[test]
fn system_flag_schedulers_online_above_i32_max_is_rejected() {
    let err =
        encode_system_flag_call(&SystemFlag::SchedulersOnline(i32::MAX as u32 + 1)).unwrap_err();
    assert!(
        matches!(
            err,
            SystemInfoError::FlagValueOverflow {
                flag: "schedulers_online",
                ..
            }
        ),
        "expected FlagValueOverflow, got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// Round-trip: encode then decode
//
// The encoder produces a Term (via the key atom in the RpcEnvelope args);
// the decoder accepts a Term that OTP returns for the same key. Here we
// use a simulated "OTP replied with the expected shape" term and verify
// that the key the encoder selected is the same atom the decoder accepts
// for a representative reply. This confirms encoder and decoder agree on
// the wire shape for each key family.
// ---------------------------------------------------------------------------

const SYSTEM_INFO: &str = "erlang:system_info";

#[test]
fn round_trip_system_info_string_key() {
    // Encoder selects the atom; decoder accepts a binary reply for the same key.
    let env = encode_system_info_call(SystemInfoKey::OtpRelease);
    let key_atom = single_arg(&env);
    assert_eq!(key_atom, &atom_term("otp_release"));

    // Simulate OTP reply: a binary string.
    let otp_reply = erly_etf::Term::Binary(b"28".to_vec());
    let val = parse_system_info_reply(otp_reply, SystemInfoKey::OtpRelease, SYSTEM_INFO).unwrap();
    assert!(
        matches!(&val, SystemInfoValue::String(s) if s == "28"),
        "unexpected value: {val:?}"
    );
}

#[test]
fn round_trip_system_info_unsigned_integer_key() {
    // Schedulers returns a non_neg_integer.
    let env = encode_system_info_call(SystemInfoKey::Schedulers);
    assert_eq!(single_arg(&env), &atom_term("schedulers"));

    let otp_reply = erly_etf::Term::Integer(8);
    let val = parse_system_info_reply(otp_reply, SystemInfoKey::Schedulers, SYSTEM_INFO).unwrap();
    assert!(
        matches!(val, SystemInfoValue::UnsignedInteger(8)),
        "unexpected value: {val:?}"
    );
}

#[test]
fn round_trip_statistics_key() {
    // Encoder picks the atom; decoder accepts the pair shape for the same key.
    use erly_inspect::system_info::{StatisticsValue, parse_statistics_reply};

    let env = encode_statistics_call(StatisticsKey::Runtime);
    assert_eq!(single_arg(&env), &atom_term("runtime"));

    // OTP returns {Total, SinceLastCall} for runtime.
    let otp_reply = erly_etf::Term::Tuple(vec![
        erly_etf::Term::Integer(1000),
        erly_etf::Term::Integer(200),
    ]);
    let val =
        parse_statistics_reply(otp_reply, StatisticsKey::Runtime, "erlang:statistics").unwrap();
    assert!(
        matches!(val, StatisticsValue::Pair(1000, 200)),
        "unexpected value: {val:?}"
    );
}

#[test]
fn round_trip_memory_one() {
    // Encoder picks the type atom; decoder accepts the integer reply.
    use erly_inspect::system_info::parse_memory_one_reply;

    let env = encode_memory_one_call(MemoryType::Total);
    assert_eq!(single_arg(&env), &atom_term("total"));

    let otp_reply = erly_etf::Term::Integer(1_048_576);
    let bytes = parse_memory_one_reply(otp_reply, MemoryType::Total, "erlang:memory").unwrap();
    assert_eq!(bytes, 1_048_576u64);
}

// ---------------------------------------------------------------------------
// nodes encoder: nested Multi is a typed error, not a panic
//
// OTP's nodes/1 accepts a single atom or a flat list of atoms. Nesting
// Multi(vec![Multi(...)]) has no OTP counterpart; the encoder must surface
// a typed error rather than panic via .expect(), because NodeFilter is
// user-constructible. Per `CONTRIBUTING.md`: "unwrap on
// user-supplied input is never."
// ---------------------------------------------------------------------------

#[test]
fn nodes_filtered_nested_multi_is_err_not_panic() {
    // Pre-fix: encode_nodes_filtered_call panicked via .expect() on nested Multi.
    // Post-fix: returns Err(SystemInfoError::NestedMultiFilter).
    let nested = NodeFilter::Multi(vec![NodeFilter::Multi(vec![NodeFilter::Visible])]);
    let result = encode_nodes_filtered_call(&nested);
    assert!(
        matches!(result, Err(SystemInfoError::NestedMultiFilter)),
        "expected Err(NestedMultiFilter), got {result:?}"
    );
}

#[test]
fn nodes_with_info_nested_multi_is_err_not_panic() {
    let nested = NodeFilter::Multi(vec![
        NodeFilter::Multi(vec![NodeFilter::Visible, NodeFilter::Hidden]),
        NodeFilter::This,
    ]);
    let opts = NodesInfoOptions::default();
    let result = encode_nodes_with_info_call(&nested, &opts);
    assert!(
        matches!(result, Err(SystemInfoError::NestedMultiFilter)),
        "expected Err(NestedMultiFilter), got {result:?}"
    );
}

// ---------------------------------------------------------------------------
// system_info: parameterized tuple-form keys
//
// These keys encode as {KeyAtom, ArgAtom} 2-tuples, not bare atoms.
// OTP spec: erlang.erl:10419-10505; C dispatch: erl_bif_info.c:2508-2545.
// ---------------------------------------------------------------------------

fn system_info_tuple_arg(key: SystemInfoKey) -> (Term, Term) {
    let env = encode_system_info_call(key);
    assert_eq!(env.module.as_str(), "erlang");
    assert_eq!(env.function.as_str(), "system_info");
    assert_eq!(env.label, "erlang:system_info");
    // The single arg is a 2-tuple {KeyAtom, ArgAtom}.
    match single_arg(&env) {
        Term::Tuple(elems) => {
            assert_eq!(elems.len(), 2, "expected 2-tuple, got {elems:?}");
            (elems[0].clone(), elems[1].clone())
        }
        other => panic!("expected Tuple arg for parameterized key, got {other:?}"),
    }
}

#[test]
fn system_info_key_wordsize_internal_encodes_tuple() {
    let (key, arg) = system_info_tuple_arg(SystemInfoKey::WordsizeInternal);
    assert_eq!(key, atom_term("wordsize"));
    assert_eq!(arg, atom_term("internal"));
}

#[test]
fn system_info_key_wordsize_external_encodes_tuple() {
    let (key, arg) = system_info_tuple_arg(SystemInfoKey::WordsizeExternal);
    assert_eq!(key, atom_term("wordsize"));
    assert_eq!(arg, atom_term("external"));
}

#[test]
fn system_info_key_allocator_info_encodes_tuple() {
    let alloc_atom = erly_symbols::Atom::from_utf8(b"binary_alloc").unwrap();
    let (key, arg) = system_info_tuple_arg(SystemInfoKey::AllocatorInfo(alloc_atom.clone()));
    assert_eq!(key, atom_term("allocator"));
    assert_eq!(arg, Term::Atom(alloc_atom));
}

#[test]
fn system_info_key_allocator_sizes_encodes_tuple() {
    let alloc_atom = erly_symbols::Atom::from_utf8(b"binary_alloc").unwrap();
    let (key, arg) = system_info_tuple_arg(SystemInfoKey::AllocatorSizes(alloc_atom.clone()));
    assert_eq!(key, atom_term("allocator_sizes"));
    assert_eq!(arg, Term::Atom(alloc_atom));
}

#[test]
fn system_info_key_cpu_topology_defined_encodes_tuple() {
    let (key, arg) = system_info_tuple_arg(SystemInfoKey::CpuTopologyVariant(
        CpuTopologyVariant::Defined,
    ));
    assert_eq!(key, atom_term("cpu_topology"));
    assert_eq!(arg, atom_term("defined"));
}

#[test]
fn system_info_key_cpu_topology_detected_encodes_tuple() {
    let (key, arg) = system_info_tuple_arg(SystemInfoKey::CpuTopologyVariant(
        CpuTopologyVariant::Detected,
    ));
    assert_eq!(key, atom_term("cpu_topology"));
    assert_eq!(arg, atom_term("detected"));
}

#[test]
fn system_info_key_cpu_topology_used_encodes_tuple() {
    let (key, arg) =
        system_info_tuple_arg(SystemInfoKey::CpuTopologyVariant(CpuTopologyVariant::Used));
    assert_eq!(key, atom_term("cpu_topology"));
    assert_eq!(arg, atom_term("used"));
}
