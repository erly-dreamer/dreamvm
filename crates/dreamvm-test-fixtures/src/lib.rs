//! Committed BEAM bytecode fixtures and their loader API.
//!
//! Load compiled `.beam` modules produced by the pinned OTP toolchain without
//! running an Erlang compiler at test time. Each fixture keeps its source and
//! provenance under `fixtures/`; the bytes are embedded with `include_bytes!`,
//! so a lookup is a pointer return with no filesystem read at runtime.
//!
//! The registry spans instruction probes, full OTP behaviour scenarios,
//! compatibility oracles, scheduler and GC stress cases, release artifacts, and
//! benchmark workloads. Call [`fixture_bytes`] for a project fixture,
//! [`otp_fixture_bytes`] for a committed OTP module, or [`fixture_path`] when an
//! API needs the on-disk path; [`list_fixtures`] and [`list_otp_fixtures`]
//! enumerate the valid names.
//!
//! Regenerate the fixtures and their provenance with:
//!
//! ```console
//! cargo xtask gen-fixtures
//! ```
//!
//! Test-only: the crate embeds fixture bytes and exposes lookups, and ships no
//! runtime code.

use std::path::PathBuf;

// ---------------------------------------------------------------------------
// Embedded fixture bytes (compile-time; O(1) access at runtime).
// ---------------------------------------------------------------------------

static ON_DEMAND_REGISTRAR_PROBE_BEAM: &[u8] =
    include_bytes!("../fixtures/on_demand_registrar_probe.beam");

static TIME_OFFSET_MONITOR_ORACLE_BEAM: &[u8] =
    include_bytes!("../fixtures/time_offset_monitor_oracle.beam");

static BIF0_DISPATCH_PERF_BEAM: &[u8] = include_bytes!("../fixtures/bif0_dispatch_perf.beam");
static BOUNDED_DOCUMENT_PERF_BEAM: &[u8] = include_bytes!("../fixtures/bounded_document_perf.beam");
static BOUNDED_DOCUMENT_PERF_NATIVE_BEAM: &[u8] =
    include_bytes!("../fixtures/bounded_document_perf_native.beam");
static CRYPTO_CHACHA_DECRYPT_PERF_BEAM: &[u8] =
    include_bytes!("../fixtures/crypto_chacha_decrypt_perf.beam");
static ETS_FIXATION_EXIT_PERF_BEAM: &[u8] =
    include_bytes!("../fixtures/ets_fixation_exit_perf.beam");
static ETS_SLOT_RANK_PERF_BEAM: &[u8] = include_bytes!("../fixtures/ets_slot_rank_perf.beam");
static LISTS_SEQ_ADMISSION_PERF_BEAM: &[u8] =
    include_bytes!("../fixtures/lists_seq_admission_perf.beam");
static LISTS_SEQUENCE_BOUNDARIES_BEAM: &[u8] =
    include_bytes!("../fixtures/lists_sequence_boundaries.beam");
static LISTS_SUBTRACT_ROOTS_PERF_BEAM: &[u8] =
    include_bytes!("../fixtures/lists_subtract_roots_perf.beam");

static ARITH_BEAM: &[u8] = include_bytes!("../fixtures/arith.beam");
// Pinned-OTP real-BEAM differential for selected erlang:ceil/1.
static SELECTED_CEIL_ORACLE_BEAM: &[u8] = include_bytes!("../fixtures/selected_ceil_oracle.beam");
// Internal integer-parser protocol through a real call_ext to the OTP BIF.
static ERTS_INTERNAL_INTEGER_ORACLE_BEAM: &[u8] =
    include_bytes!("../fixtures/erts_internal_integer_oracle.beam");
// Local erlang:spawn_opt/4 semantics against pinned OTP.
static SELECTED_SPAWN_OPT_ORACLE_BEAM: &[u8] =
    include_bytes!("../fixtures/selected_spawn_opt_oracle.beam");
// Loader basename candidate order and uncommon-error logger terminals.
static COMPRESSED_LOADER_BEAM: &[u8] = include_bytes!("../fixtures/compressed_loader.beam");
static LOADER_CANDIDATE_ORACLE_BEAM: &[u8] =
    include_bytes!("../fixtures/loader_candidate_oracle.beam");
static APPLICATION_GET_ENV_PROBE_BEAM: &[u8] =
    include_bytes!("../fixtures/application_get_env_probe.beam");
static NET_KERNEL_VALUE_PROBE_BEAM: &[u8] =
    include_bytes!("../fixtures/net_kernel_value_probe.beam");
static REMOVED_GET_STACKTRACE_PROBE_BEAM: &[u8] =
    include_bytes!("../fixtures/removed_get_stacktrace_probe.beam");
static COMPARE_BEAM: &[u8] = include_bytes!("../fixtures/compare.beam");
static COMPARISON_BIF_SITES_BEAM: &[u8] = include_bytes!("../fixtures/comparison_bif_sites.beam");
static PORTABLE_HASH_SITES_BEAM: &[u8] = include_bytes!("../fixtures/portable_hash_sites.beam");
static COMPILED_MAGIC_REF_TEST_BEAM: &[u8] =
    include_bytes!("../fixtures/compiled_magic_ref_test.beam");
// cprof differential driver: runs the OTP `cprof` profiler (call-count
// breakpoints via erlang:trace_pattern(_, true, [call_count]) +
// erlang:trace_info(_, call_count)) over its own go/1 + helper/1 and returns
// the cprof:analyse/1 structure for a deterministic call-count differential
// against C BEAM. Source: sources/cprof_driver.erl.
static CPROF_DRIVER_BEAM: &[u8] = include_bytes!("../fixtures/cprof_driver.beam");
// Native-BIF precedence regression target. The loaded bytecode body has the
// same nif_error stub shape as an OTP C-BIF declaration; a registered native
// implementation of the same MFA must win at every dispatch entry point.
static D1C_STUB_BEAM: &[u8] = include_bytes!("../fixtures/d1c_stub.beam");
// eprof differential driver: runs the OTP `eprof` profiler (call_time
// breakpoints via erlang:trace_pattern(_, true, [call_time]) +
// erlang:trace_info(_, call_time)) over its own go/1 + helper/1 and returns the
// deterministic per-pid call counts for a differential against C BEAM (time is
// volatile and dropped). Source: sources/eprof_driver.erl.
static EPROF_DRIVER_BEAM: &[u8] = include_bytes!("../fixtures/eprof_driver.beam");
// fprof differential driver: runs the OTP `fprof` profiler over its own
// go/1 + helper/1 via the live tracer-process path (fprof:profile([start]) +
// fprof:trace([start, {tracer, Pid}, ...]) + return_to tracing with the
// {message,{{cp,{caller}}}} local match-spec), then fprof:analyse, and returns
// the deterministic per-MFA call counts parsed from the call-graph report (time
// is volatile and dropped). The tracer-process path avoids fprof's default
// `trace_file_drv` file-trace port. `run/1` takes a hermetic temporary
// directory for the analysis file.
// Source: sources/fprof_driver.erl.
static FPROF_DRIVER_BEAM: &[u8] = include_bytes!("../fixtures/fprof_driver.beam");
// tprof differential driver: runs the OTP 27+ unified `tprof` profiler over its
// own heap-allocating go/1 + alloc/1 recursion, once for each of the three
// profile types (call_count / call_time / call_memory), and returns the
// deterministic per-MFA hit counts (the volatile time/words measurement is
// dropped). On C BEAM all three types produce identical counts; the call_memory
// list catches missing per-call heap accounting: a VM with that bug returns an
// empty call_memory summary. Source:
// sources/tprof_driver.erl.
static TPROF_DRIVER_BEAM: &[u8] = include_bytes!("../fixtures/tprof_driver.beam");
// Conversion-BIF differential oracle: drives pid/ref/port <-> charlist
// conversion BIFs end-to-end and asserts the dense local channel number (0)
// and round-trip identity against OTP 29.0.5.
static CONV_BIF_ORACLE_BEAM: &[u8] = include_bytes!("../fixtures/conv_bif_oracle.beam");
// Public system-info differential: the value returned for
// `context_reductions` is the production BEAM scheduler slot budget.
static CONTEXT_REDUCTIONS_BEAM: &[u8] = include_bytes!("../fixtures/context_reductions.beam");
// Public-MFA differential for bounded os_mon/prim_file/prim_net edge semantics.
static BOUNDED_IO_PARITY_BEAM: &[u8] = include_bytes!("../fixtures/bounded_io_parity.beam");
// Public os:cmd framing, bounded reads, ordered merged output, status,
// scheduler liveness, and caller/child lifecycle differential.
// Source: sources/os_cmd_trap_parity.erl.
static OS_CMD_TRAP_PARITY_BEAM: &[u8] = include_bytes!("../fixtures/os_cmd_trap_parity.beam");
// Public-MFA differential oracle for lists:min/max numeric representatives,
// concat exception classes, and flatten/2 improper-tail preservation.
static LISTS_PARITY_EDGES_BEAM: &[u8] = include_bytes!("../fixtures/lists_parity_edges.beam");
// Structural allocator query and private error-frame differential.
static MEMORY_QUERY_PARITY_BEAM: &[u8] = include_bytes!("../fixtures/memory_query_parity.beam");
// Remote-monitor differential on an unnamed node: external pid returns a ref
// plus immediate noconnection, while {Name, RemoteNode} raises badarg.
static SELECTED_MESH_MONITOR_BEAM: &[u8] = include_bytes!("../fixtures/selected_mesh_monitor.beam");
static REMOTE_MONITOR_UNNAMED_BEAM: &[u8] =
    include_bytes!("../fixtures/remote_monitor_unnamed.beam");
// Public-MFA differential oracle for max-based rand handler bit extraction,
// including uniform_real_s refill, normal_s/1,3, and raw-state advancement.
static RAND_MAX_PARITY_BEAM: &[u8] = include_bytes!("../fixtures/rand_max_parity.beam");
// Public-MFA differential oracle for negative crypto key_integer conversion
// and first-element-dependent mixed-list validation.
static CRYPTO_NEGATIVE_KEY_INTEGER_BEAM: &[u8] =
    include_bytes!("../fixtures/crypto_negative_key_integer.beam");
// Public-MFA differential oracle requiring one metadata map for every hash and
// cipher advertised through crypto:supports/1.
static CRYPTO_INFO_COMPLETENESS_BEAM: &[u8] =
    include_bytes!("../fixtures/crypto_info_completeness.beam");
// Public-MFA differential for immutable streaming hash resources, SHAKE
// defaults/XOF output, iodata validation, and large-input behavior.
static CRYPTO_STREAMING_ORACLE_BEAM: &[u8] =
    include_bytes!("../fixtures/crypto_streaming_oracle.beam");
// Public AEAD differential for reusable GCM resources and short ChaCha tags.
static CRYPTO_AEAD_SELECTED_BEAM: &[u8] = include_bytes!("../fixtures/crypto_aead_selected.beam");
// Public PBKDF2 structured NIF errors through both direct and dirty paths.
static CRYPTO_PBKDF2_ERRORS_BEAM: &[u8] = include_bytes!("../fixtures/crypto_pbkdf2_errors.beam");
// Minimal module named `crypto` with the four streaming private-NIF markers.
// It isolates selected scheduler error-terminal composition from the unrelated
// imports in OTP's full crypto.beam.
static CRYPTO_BEAM: &[u8] = include_bytes!("../fixtures/crypto.beam");
// Public-MFA differential oracle for crypto.erl wrapper clauses and native
// provider error taxonomy, including exact structured reasons and stack tops.
static CRYPTO_WRAPPER_TAXONOMY_BEAM: &[u8] =
    include_bytes!("../fixtures/crypto_wrapper_taxonomy.beam");
// Two-live-VM CA-cache isolation probe. The public_key calls resolve to
// DREAM's native leaves; the fixture supplies a normal bytecode entry point so
// the regression runs through the scheduler's current-VM installation.
static CACERTS_VM_ISOLATION_PROBE_BEAM: &[u8] =
    include_bytes!("../fixtures/cacerts_vm_isolation_probe.beam");
// Public-MFA differential oracle for dirty CPU scheduler compatibility state:
// validation, prior-value return, live readback, proportional coupling to the
// normal online count, and sibling-scheduler/VM ownership.
static DIRTY_CPU_SCHEDULERS_ONLINE_BEAM: &[u8] =
    include_bytes!("../fixtures/dirty_cpu_schedulers_online.beam");
// Real-bytecode fairness and package-parity probe for the password NIF
// compatibility surface. Source: sources/password_fairness_probe.erl.
static PASSWORD_FAIRNESS_PROBE_BEAM: &[u8] =
    include_bytes!("../fixtures/password_fairness_probe.beam");
static PASSWORD_BCRYPT_STUB_BEAM: &[u8] = include_bytes!("../fixtures/password_bcrypt_stub.beam");
static PASSWORD_ARGON2_STUB_BEAM: &[u8] = include_bytes!("../fixtures/password_argon2_stub.beam");
// Exception-surface differential sweep: every auto-generated exception class
// caught with C:R:Stk, returning {Class, Reason, {M, F, ArgsOrArity}} so the
// reason term and top stacktrace frame can be diffed against OTP 29.0.5.
// Source: sources/exc_sweep.erl.
static EXC_SWEEP_BEAM: &[u8] = include_bytes!("../fixtures/exc_sweep.beam");
static EXCEPTIONS_BEAM: &[u8] = include_bytes!("../fixtures/exceptions.beam");
// Cross-module dispatch must honour the export table: a remote call /
// apply can reach only EXPORTED functions; a private function is reachable
// only via an intra-module `call`. Drives a private target via apply/3 and
// the `?MODULE:fn` (call_ext) form (both must raise undef) plus an exported
// target via apply (must return its value). Source: sources/export_table_gate.erl.
static EXPORT_TABLE_GATE_BEAM: &[u8] = include_bytes!("../fixtures/export_table_gate.beam");
// Stacktrace fidelity: {file, line} location slots on caught frames and the
// erlang:raise/3 trace round trip. Compiled with line info (erlc
// default) so the Line chunk threads through to the frame locations.
static STACKTRACE_FIDELITY_BEAM: &[u8] = include_bytes!("../fixtures/stacktrace_fidelity.beam");
// SSH KEXINIT decode regression: replays OTP's `ssh_message:decode/1`
// (`decode_kex_init/3`) on an OTP 29.0.5 `ssh:daemon` payload captured from the
// wire. It covers the post-quantum and strict-kex name lists, the 128-bit
// cookie, and the empty trailing language lists.
static SSH_KEXINIT_DECODE_BEAM: &[u8] = include_bytes!("../fixtures/ssh_kexinit_decode.beam");
// Cross-module try/catch over apply/3.
// `cross_module_try_caller` wraps `apply/3` of `cross_module_try_callee:F/0`
// in a try-catch, asserting the catch fires for error / throw / exit / a
// downstream case_clause. Each exception must propagate to the caller's
// try-handler.
static CROSS_MODULE_TRY_CALLER_BEAM: &[u8] =
    include_bytes!("../fixtures/cross_module_try_caller.beam");
static CROSS_MODULE_TRY_CALLEE_BEAM: &[u8] =
    include_bytes!("../fixtures/cross_module_try_callee.beam");
// `cross_module_ho_fun_caller` calls `cross_module_ho_fun_callee:min_clock/2`,
// whose body tail-calls a higher-order BIF (`maps:merge_with/3`) with a
// closure defined in the callee module. Regression fixture for the
// tail-HO-BIF cross-module closure dispatch bug: the closure resume must run
// against the callee's instruction stream, not the caller's.
static CROSS_MODULE_HO_FUN_CALLER_BEAM: &[u8] =
    include_bytes!("../fixtures/cross_module_ho_fun_caller.beam");
static CROSS_MODULE_HO_FUN_CALLEE_BEAM: &[u8] =
    include_bytes!("../fixtures/cross_module_ho_fun_callee.beam");
// Export-call-cache hot-reload regression trio (see
// `dreamvm-sched/tests/export_cache_reload.rs`). `xcache_caller:call_target/0`
// makes one cross-module `call_ext` into `xcache_target:val/0`, populating the
// per-callsite export cache. The two target generations are relabeled to
// `xcache_target` at test time (distinct source module names keep the fixture
// pipeline one-source-per-beam); gen1's `val/0` returns 1, gen2 exports `pad/0`
// ahead of `val/0` (shifting its entry offset) and returns 2 -- so a cache that
// failed to invalidate on reload would misdispatch or return the stale 1.
static XCACHE_CALLER_BEAM: &[u8] = include_bytes!("../fixtures/xcache_caller.beam");
static XCACHE_TARGET_GEN1_BEAM: &[u8] = include_bytes!("../fixtures/xcache_target_gen1.beam");
static XCACHE_TARGET_GEN2_BEAM: &[u8] = include_bytes!("../fixtures/xcache_target_gen2.beam");
// Two on-disk generations of one module for code-path reload tests. The v2
// fixture keeps its suffixed filename but declares `delete_reload_target`, so
// tests can stage either generation as `delete_reload_target.beam`.
static DELETE_RELOAD_TARGET_BEAM: &[u8] = include_bytes!("../fixtures/delete_reload_target.beam");
static DELETE_RELOAD_TARGET_V2_BEAM: &[u8] =
    include_bytes!("../fixtures/delete_reload_target_v2.beam");
static FACTORIAL_BEAM: &[u8] = include_bytes!("../fixtures/factorial.beam");
/// Type-chunk plumbing control: factorial.erl compiled `-compile([no_type_opt])`
/// so the emitted `.beam` carries no typed-register operands (empty operand
/// type-fact table on lowering). See `sources/factorial_no_type_opt.erl`.
static FACTORIAL_NO_TYPE_OPT_BEAM: &[u8] = include_bytes!("../fixtures/factorial_no_type_opt.beam");
// Daemon boot-action regression: both run/0 (`-run`) and run/1 (`-s`)
// synchronously wait for a native fiber body to finish.
static BOOT_ACTION_NATIVE_FIBER_BEAM: &[u8] =
    include_bytes!("../fixtures/boot_action_native_fiber.beam");
// Fiber process-home resolver callbacks. These deliberately return a pid from
// a non-pid name so tests cannot pass without executing whereis_name/1.
static FIBER_VIA_REGISTRY_BEAM: &[u8] = include_bytes!("../fixtures/fiber_via_registry.beam");
static EMBEDDED_SHUTDOWN_HOOK_BEAM: &[u8] =
    include_bytes!("../fixtures/embedded_shutdown_hook.beam");
// Host-runtime Node and typed-service probes. These stay committed so ordinary
// Rust test runs never discover or invoke an Erlang compiler.
static NATIVE_GET_STATE_PROBE_BEAM: &[u8] =
    include_bytes!("../fixtures/native_get_state_probe.beam");
// Real mailbox-await protocol driver for dreamvm_native:get_state/1,2. The
// target also serves the pinned-OTP sys:get_state protocol companion.
static DREAMVM_NATIVE_GET_STATE_MAILBOX_BEAM: &[u8] =
    include_bytes!("../fixtures/dreamvm_native_get_state_mailbox.beam");
// Real selected mailbox-await recipe and cross-module resume entries.
static MAILBOX_AWAIT_SELECTED_BEAM: &[u8] =
    include_bytes!("../fixtures/mailbox_await_selected.beam");
// Complete selected BEAM send-destination matrix. The fixture drives the
// `send` opcode and the external erlang:send/2,3 call shapes.
static SELECTED_SEND_DESTINATIONS_BEAM: &[u8] =
    include_bytes!("../fixtures/selected_send_destinations.beam");
// BEAM-to-Rust native-child contract probe. The host-runtime test binary
// supplies the inventory registration; this bytecode calls the public
// dreamvm:spawn_native/2,3 BIFs and observes exact failures and name cleanup.
static NATIVE_SPAWN_CONTRACT_BEAM: &[u8] = include_bytes!("../fixtures/native_spawn_contract.beam");
static NATIVE_SYS_SERVICE_BEAM: &[u8] = include_bytes!("../fixtures/native_sys_service.beam");
static NODE_EVAL_PROBE_BEAM: &[u8] = include_bytes!("../fixtures/node_eval_probe.beam");
// Live two-node host-call probe. The bytecode supplies process-context BIF
// calls that cannot be invoked directly through the off-VM eval facade.
static REMOTE_CALL_PROBE_HELPER_BEAM: &[u8] =
    include_bytes!("../fixtures/remote_call_probe_helper.beam");
static NAMED_BOOT_PROBE_BEAM: &[u8] = include_bytes!("../fixtures/named_boot_probe.beam");
// Cross-node message-order collector for the pillar-2 link-fault dogfood.
static MSG_PROBE_BEAM: &[u8] = include_bytes!("../fixtures/msg_probe.beam");
static NODE_IMPORT_PROBE_BEAM: &[u8] = include_bytes!("../fixtures/node_import_probe.beam");
static GLOBAL_BEAM: &[u8] = include_bytes!("../fixtures/global.beam");
/// Zstandard differential driver (`zstd:compress`/`decompress` via bytecode).
static ZSTD_PROBE_BEAM: &[u8] = include_bytes!("../fixtures/zstd_probe.beam");
// Exercises prim_file:* and erl_prim_loader:read_file/1 from interpreted Erlang.
static FILE_BIF_TEST_BEAM: &[u8] = include_bytes!("../fixtures/file_bif_test.beam");
// Exact +fnuw/+fnui/+fnue warning, ordering, and trap-settlement consumer.
static PRIM_FILE_LIST_DIR_WARNING_BEAM: &[u8] =
    include_bytes!("../fixtures/prim_file_list_dir_warning.beam");
// GC accounting observable probe (ADR 0008).
// Returns {ComputeResult, MinGcsBefore, MinGcsAfter, RedsBefore, RedsAfter}
// so the oracle test can assert correctness + accounting monotonicity.
static GC_STATS_PROBE_BEAM: &[u8] = include_bytes!("../fixtures/gc_stats_probe.beam");
static GC_STRESS_BEAM: &[u8] = include_bytes!("../fixtures/gc_stress.beam");
// Numeric edge controls for the selected native Small multiplication body.
static JIT_SMALL_MULTIPLY_BEAM: &[u8] = include_bytes!("../fixtures/jit_small_multiply.beam");

// Self-tail accumulator loop whose header uses `is_ge`, unlike gc_stress's
// `is_eq_exact`, so the unboxed type lattice stays
// active across iterations. run/2 is the gc_stress-equivalent workload; sum/3
// is a constant-addend loop for overflow-deopt testing.
static LATTICE_LOOP_BEAM: &[u8] = include_bytes!("../fixtures/lattice_loop.beam");
// Real X-register pressure for the RA-6 storage tournament. over8/9 crosses
// the small inline bank and over16/17 crosses the scheduler dirty cache.
static REGISTER_STORAGE_PRESSURE_BEAM: &[u8] =
    include_bytes!("../fixtures/register_storage_pressure.beam");
// Native-boundary attribution fixture. Its add_loop/2 body reaches the static
// counters:add/3 BIF through CallExt while retaining a local self-tail loop.
static SUBSYS_COUNTERS_BEAM: &[u8] = include_bytes!("../fixtures/subsys_counters.beam");
/// Complete ETF-BIF differential, including counters identity and yielding.
/// See `sources/counters_magic_ref_etf.erl`.
static COUNTERS_MAGIC_REF_ETF_BEAM: &[u8] =
    include_bytes!("../fixtures/counters_magic_ref_etf.beam");
// Allocation-pressure GC trigger: builds a large list in one
// tail-recursive cons burst and returns {MinGcsBefore, MinGcsAfter, ListLen}
// so the oracle can assert a GC fired during the build, not only
// after the whole list was consed.
static ALLOC_PRESSURE_PROBE_BEAM: &[u8] = include_bytes!("../fixtures/alloc_pressure_probe.beam");
// A compiler-emitted allocate_heap request larger than the default young heap.
// Returns the live list length together with OTP-observable heap sizing and GC
// cadence so the instruction-boundary reservation can be differentially tested.
static HEAP_NEED_PROBE_BEAM: &[u8] = include_bytes!("../fixtures/heap_need_probe.beam");
// statistics(garbage_collection | io) and system_profile/2 shapes for the
// differential oracle in statistics_profile_oracle.rs.
static STATISTICS_PROFILE_PROBE_BEAM: &[u8] =
    include_bytes!("../fixtures/statistics_profile_probe.beam");
// Run-queue statistics shapes and invariants for run_queue_oracle.rs.
static RUN_QUEUE_PROBE_BEAM: &[u8] = include_bytes!("../fixtures/run_queue_probe.beam");
static SCHEDULER_BINDING_PROBE_BEAM: &[u8] =
    include_bytes!("../fixtures/scheduler_binding_probe.beam");
static DIST_SPAWN_PLACEMENT_PROBE_BEAM: &[u8] =
    include_bytes!("../fixtures/dist_spawn_placement_probe.beam");
static GUARDS_BEAM: &[u8] = include_bytes!("../fixtures/guards.beam");
static RING_BEAM: &[u8] = include_bytes!("../fixtures/ring.beam");
static NESTED_RECEIVE_SAVEPTR_BEAM: &[u8] =
    include_bytes!("../fixtures/nested_receive_saveptr.beam");
static REF_REPLY_MATCH_BEAM: &[u8] = include_bytes!("../fixtures/ref_reply_match.beam");

// ---------------------------------------------------------------------------
// Benchmark workloads
//
// sieve: Sieve of Eratosthenes over a list; compute-bound list-allocation
//   stress. Used by crates/dreamvm/benches/sieve.rs at N=100/1000/5000.
//
// fib: naive doubly-recursive Fibonacci; fixnum only (no bignum). Isolates
//   function-call / recursion cost from the bignum confound that factorial
//   carries. Used by crates/dreamvm/benches/fib.rs at N=25/30/35 and by
//   scripts/perf-throughput.sh at N=35.
//
// ping_pong_bench: gen_server round-trip driver; calls g1_counter:increment/1
//   N times via gen_server:call/2. Used by benches/gen_server_ping_pong.rs
//   at N=10/100/1000. Requires the full OTP behaviour stack (gen_server, gen,
//   proc_lib, sys, logger, logger_config, logger_backend, logger_filters,
//   error_logger, maps, lists) pre-loaded alongside g1_counter.
// ---------------------------------------------------------------------------

static SIEVE_BEAM: &[u8] = include_bytes!("../fixtures/sieve.beam");
static FIB_BEAM: &[u8] = include_bytes!("../fixtures/fib.beam");
static JIT_BITMATCH_BEAM: &[u8] = include_bytes!("../fixtures/jit_bitmatch.beam");
static JIT_YTUPLE_BEAM: &[u8] = include_bytes!("../fixtures/jit_ytuple.beam");
static JIT_ERROR_TAIL_BEAM: &[u8] = include_bytes!("../fixtures/jit_error_tail.beam");
/// Real-bytecode driver and bytecode fallback for native external funs used as
/// higher-order map callbacks. The scheduler test overlays matching native
/// registrations to exercise both dirty/trapping and normal dispatch.
static NATIVE_HO_NATIVE_CALLBACK_BEAM: &[u8] =
    include_bytes!("../fixtures/native_ho_native_callback.beam");
static NATIVE_HO_NATIVE_TARGET_BEAM: &[u8] =
    include_bytes!("../fixtures/native_ho_native_target.beam");
/// Native records (OTP 29 typed records). Source: sources/native_records.erl.
static NATIVE_RECORDS_BEAM: &[u8] = include_bytes!("../fixtures/native_records.beam");
/// Live typed application-config facade probe. The driver changes a kernel
/// application value through the real application controller and calls a
/// macro-generated native BIF after each change.
static NATIVE_APP_ENV_FACADE_PROBE_BEAM: &[u8] =
    include_bytes!("../fixtures/native_app_env_facade_probe.beam");
/// Coverage-instrumented module as produced by `cover:compile_beam/1` (OTP 27+
/// native coverage: `executable_line` opcode markers). Regenerate it with
/// `fixtures/cover_gen/gen_cover_fixtures.escript`, not plain `erlc`.
static COVER_COMPILED_BEAM: &[u8] = include_bytes!("../fixtures/cover_compiled.beam");
/// Same module compiled with `+beam_debug_info` (`debug_line` opcode markers
/// for the line-level debugger). Companion to cover_compiled; same generator.
static DEBUG_LINE_COMPILED_BEAM: &[u8] = include_bytes!("../fixtures/debug_line_compiled.beam");
/// `erl_debugger` attach / breakpoint-hit / suspend / resume differential
/// fixture (OTP 28+ process debugger). Source: sources/erl_debugger_attach_test.erl.
static ERL_DEBUGGER_ATTACH_TEST_BEAM: &[u8] =
    include_bytes!("../fixtures/erl_debugger_attach_test.beam");
/// `erl_debugger` AUTO-HIT differential fixture: a line breakpoint installed
/// via `erl_debugger:breakpoint/3` (no explicit `erts_internal:breakpoint/4`)
/// suspends a worker running the instrumented line. Compiled with
/// `+beam_debug_info`; recipe: fixtures/autohit_gen/gen.escript.
static ERL_DEBUGGER_AUTOHIT_TEST_BEAM: &[u8] =
    include_bytes!("../fixtures/erl_debugger_autohit_test.beam");
/// `erl_debugger` breakpoint-ENUMERATION differential fixture:
/// `erl_debugger:breakpoints/1,3` plus `breakpoint/3`'s line-level verdict
/// taxonomy. Compiled with `+beam_debug_info`; recipe:
/// fixtures/autohit_gen/gen.escript.
static ERL_DEBUGGER_BREAKPOINTS_TEST_BEAM: &[u8] =
    include_bytes!("../fixtures/erl_debugger_breakpoints_test.beam");
/// Cross-module native records (OTP 29). `xrec_defs` DEFINES + exports a
/// record; `xrec_user` constructs / reads / serialises it via the external
/// `#xrec_defs:vec{}` form. Sources: sources/xrec_defs.erl, sources/xrec_user.erl.
static XREC_DEFS_BEAM: &[u8] = include_bytes!("../fixtures/xrec_defs.beam");
static XREC_USER_BEAM: &[u8] = include_bytes!("../fixtures/xrec_user.beam");
// JIT Shape-1 recursion-unwind validation fixtures (non-tail self-recursion).
static REC_RAISE_BEAM: &[u8] = include_bytes!("../fixtures/rec_raise.beam");
static REC_HOLD_BEAM: &[u8] = include_bytes!("../fixtures/rec_hold.beam");
// JIT mutual-recursion validation fixture.
static REC_MUTUAL_BEAM: &[u8] = include_bytes!("../fixtures/rec_mutual.beam");
// JIT recursion-mode Y-register get_list/put_list validation fixture: `copy/1`
// saves the list head in a Y slot across the recursive call and re-conses it
// (`get_list {x,0},{y,0},{x,0}` + `put_list {y,0},{x,0},{x,0}`) -- sieve's
// saved-P shape minus the list-comprehension helper. Source: sources/rec_saved_y.erl.
static REC_SAVED_Y_BEAM: &[u8] = include_bytes!("../fixtures/rec_saved_y.beam");
// JIT call-path benchmark fixtures (crates/dreamvm/benches/jit_call_paths.rs):
// a non-self tail-call chain, a cross-module CallExt loop, and an acyclic
// native CallExt caller. See each source for the workload details.
static JIT_TAILCHAIN_BEAM: &[u8] = include_bytes!("../fixtures/jit_tailchain.beam");
static JIT_CALLEXT_A_BEAM: &[u8] = include_bytes!("../fixtures/jit_callext_a.beam");
static JIT_CALLEXT_B_BEAM: &[u8] = include_bytes!("../fixtures/jit_callext_b.beam");
static JIT_CALLEXT_B_V2_BEAM: &[u8] = include_bytes!("../fixtures/jit_callext_b_v2.beam");
static JIT_CALLEXT_NATIVE_DRV_BEAM: &[u8] =
    include_bytes!("../fixtures/jit_callext_native_drv.beam");
static JIT_CALLEXT_NATIVE_A_BEAM: &[u8] = include_bytes!("../fixtures/jit_callext_native_a.beam");
static JIT_NESTED_EXTERNAL_A_BEAM: &[u8] = include_bytes!("../fixtures/jit_nested_external_a.beam");
static JIT_NESTED_EXTERNAL_B_BEAM: &[u8] = include_bytes!("../fixtures/jit_nested_external_b.beam");
static JIT_NESTED_EXTERNAL_DRV_BEAM: &[u8] =
    include_bytes!("../fixtures/jit_nested_external_drv.beam");
// Gate-2 A0 dispatch-slot workload: driver loop -> jit_slot_caller:hot/1
// (K=4 slot-resolved cross-module calls) -> jit_slot_callee:mix/2 (a real,
// non-inlinable, non-raw-fixnum leaf entered through its own frame). See each
// source for the A0 measurement rationale.
static JIT_SLOT_DRV_BEAM: &[u8] = include_bytes!("../fixtures/jit_slot_drv.beam");
static JIT_SLOT_CALLER_BEAM: &[u8] = include_bytes!("../fixtures/jit_slot_caller.beam");
static JIT_SLOT_CALLEE_BEAM: &[u8] = include_bytes!("../fixtures/jit_slot_callee.beam");
// Heap-exit argument-preservation repro: a body-recursive builder calling a
// small guarded same-module constructor must not re-enter the constructor
// with its own result after a mid-region heap exit (the dialyzer erl_types
// `t_atom` double-wrap miscompile). Source: sources/jit_heap_exit_call_args.erl.
static JIT_HEAP_EXIT_CALL_ARGS_BEAM: &[u8] =
    include_bytes!("../fixtures/jit_heap_exit_call_args.beam");
// Two recursion SCCs that share one literal-building call-out: the buggy cache
// drained both native call-out copies under the same key, dropping one while its
// SCC's baked code still referenced its pinned literals (use-after-free in
// `shim_put_tuple`). Source: sources/jit_shared_callout_literals.erl.
static JIT_SHARED_CALLOUT_LITERALS_BEAM: &[u8] =
    include_bytes!("../fixtures/jit_shared_callout_literals.beam");
// Gate-2 A1 regression: a recursion SCC whose non-member call-out makes a
// multi-arg cross-module call whose arg staging clobbers the call-out's input
// register (the `inet_dns` `hexstr`/`io_lib:format` silent miscompile). DREAM
// keeps such a call-out on the interpreter; the result must match the
// interpreter. Sources: sources/jit_recursion_callout_ext.erl (+ _leaf.erl).
static JIT_RECURSION_CALLOUT_EXT_BEAM: &[u8] =
    include_bytes!("../fixtures/jit_recursion_callout_ext.beam");
static JIT_RECURSION_CALLOUT_LEAF_BEAM: &[u8] =
    include_bytes!("../fixtures/jit_recursion_callout_leaf.beam");
static CALL_EXT_APPEND_PROBE_BEAM: &[u8] = include_bytes!("../fixtures/call_ext_append_probe.beam");
static CALLEXT_BIF_LOOP_BEAM: &[u8] = include_bytes!("../fixtures/callext_bif_loop.beam");
// Real CallExt effects whose old process-dictionary values expose callback
// replay and caller-suffix replay. The target is a separate BEAM module so the
// caller exercises a canonical cross-module handoff.
static TERM_CALLEXT_EFFECT_PROBE_BEAM: &[u8] =
    include_bytes!("../fixtures/term_call_ext_effect_probe.beam");
static TERM_CALLEXT_EFFECT_TARGET_BEAM: &[u8] =
    include_bytes!("../fixtures/term_call_ext_effect_target.beam");
static PING_PONG_BENCH_BEAM: &[u8] = include_bytes!("../fixtures/ping_pong_bench.beam");

// Multi-scheduler fairness fixtures.
static FAIRNESS_BALANCED_BEAM: &[u8] = include_bytes!("../fixtures/fairness_balanced.beam");
static FAIRNESS_LENGTH_BEAM: &[u8] = include_bytes!("../fixtures/fairness_length.beam");
static FAIRNESS_PRODUCER_CONSUMER_BEAM: &[u8] =
    include_bytes!("../fixtures/fairness_producer_consumer.beam");
static FAIRNESS_SPAWN_BURST_BEAM: &[u8] = include_bytes!("../fixtures/fairness_spawn_burst.beam");

// ---------------------------------------------------------------------------
// User-written OTP callback modules (compiled from sources/g1_*.erl).
// OTP 29.0.5, stdlib-8.0.
// ---------------------------------------------------------------------------

static G1_COUNTER_BEAM: &[u8] = include_bytes!("../fixtures/g1_counter.beam");
static NATIVE_GEN_SERVER_TRANSACTION_BEAM: &[u8] =
    include_bytes!("../fixtures/native_gen_server_transaction.beam");
static G1_CRASHER_BEAM: &[u8] = include_bytes!("../fixtures/g1_crasher.beam");
static G1_SUPERVISOR_BEAM: &[u8] = include_bytes!("../fixtures/g1_supervisor.beam");
static G1_APP_BEAM: &[u8] = include_bytes!("../fixtures/g1_app.beam");
// Exercises gen_server start_link/call/cast/stop.
static G1B_DRIVER_BEAM: &[u8] = include_bytes!("../fixtures/g1b_driver.beam");
// Supervisor lifecycle driver and dedicated callback
// (`g1_supervisor_drv` wraps `g1_counter` so an external exit(P, kill)
// drives the restart path without needing the crasher gen_server).
static G1D_SUP_DRIVER_BEAM: &[u8] = include_bytes!("../fixtures/g1d_sup_driver.beam");
static G1_SUPERVISOR_DRV_BEAM: &[u8] = include_bytes!("../fixtures/g1_supervisor_drv.beam");
static G1D_SUP_SMOKE_BEAM: &[u8] = include_bytes!("../fixtures/g1d_sup_smoke.beam");
static G1D_SUP_PROBE_BEAM: &[u8] = include_bytes!("../fixtures/g1d_sup_probe.beam");
// An OTP supervisor owns a child gen_server end to end: start and call the
// child, kill it, let the supervisor
// restarts it, then call the restarted child (fresh state). Reuses the
// committed g1_supervisor_drv and g1_counter callbacks.
static C12_SUP_GEN_SERVER_DRIVER_BEAM: &[u8] =
    include_bytes!("../fixtures/c12_sup_gen_server_driver.beam");
// gen_statem two-state on/off FSM callback.
static G1D_STATEM_BEAM: &[u8] = include_bytes!("../fixtures/g1d_statem.beam");
// Config reload: prep_config_change/0, change_application_data/2,
// and config_change/1. The callback module omits the optional config_change/3
// callback, exercising the undef-catch->ok path.
static CFG_RELOAD_DRIVER_BEAM: &[u8] = include_bytes!("../fixtures/cfg_reload_driver.beam");
static CFG_RELOAD_CB_BEAM: &[u8] = include_bytes!("../fixtures/cfg_reload_cb.beam");
// Config reload callback variant: exports config_change/3 and verifies OTP's
// do_config_change actually invokes it (application_controller.erl:1823).
static CFG_RELOAD_DRIVER_V2_BEAM: &[u8] = include_bytes!("../fixtures/cfg_reload_driver_v2.beam");
static CFG_RELOAD_CB_V2_BEAM: &[u8] = include_bytes!("../fixtures/cfg_reload_cb_v2.beam");

// ---------------------------------------------------------------------------
// Structural opcode coverage
// Exercises the 14 structural opcodes: jump, case_end, get_hd/tl/list,
// get_map_elements, put_map_assoc/exact, is_map/is_tuple, select_tuple_arity,
// trim, update_record, wait_timeout.
// ---------------------------------------------------------------------------

static JUMP_TEST_BEAM: &[u8] = include_bytes!("../fixtures/jump_test.beam");
static FUNCTION_CLAUSE_TEST_BEAM: &[u8] = include_bytes!("../fixtures/function_clause_test.beam");
static CONS_OPS_TEST_BEAM: &[u8] = include_bytes!("../fixtures/cons_ops_test.beam");
static FUN_CALL_TEST_BEAM: &[u8] = include_bytes!("../fixtures/fun_call_test.beam");
static FUN_ROUNDTRIP_APPLY_TEST_BEAM: &[u8] =
    include_bytes!("../fixtures/fun_roundtrip_apply_test.beam");
static FOLDL_CLOSURE_ENV_TEST_BEAM: &[u8] =
    include_bytes!("../fixtures/foldl_closure_env_test.beam");
static PARALLEL_POOL_APPLY_TEST_BEAM: &[u8] =
    include_bytes!("../fixtures/parallel_pool_apply_test.beam");
// A dynamically built fun that mirrors the meck/proper apply pattern and
// blocks in a `receive` (the meck mock / gen_server pattern), applied via
// apply/2, erlang:apply/3->fun, direct call, and nested apply. The applied fun
// must suspend on the empty mailbox and resume with its captured environment and X registers
// intact -- identical to a direct-call trap+resume. Source:
// sources/meck_apply_fun_trap_test.erl.
static MECK_APPLY_FUN_TRAP_TEST_BEAM: &[u8] =
    include_bytes!("../fixtures/meck_apply_fun_trap_test.beam");
// EEP-76 priority messages (OTP 28+): priority-alias sends land ahead of
// ordinary mailbox traffic (FIFO within class). Drives alias([priority]) +
// erlang:send(Alias, Msg, [priority]) and the two negative controls.
static EEP76_PRIORITY_MSG_TEST_BEAM: &[u8] =
    include_bytes!("../fixtures/eep76_priority_msg_test.beam");
// Dynamic-apply intercept-dispatch consolidation: direct vs apply differential
// for the previously-diverging intercept families (erlang:hibernate/3,
// code:soft_purge/1 + code:purge/1, maps:iterator/2 fun-comparator HO form).
static APPLY_INTERCEPT_DISPATCH_TEST_BEAM: &[u8] =
    include_bytes!("../fixtures/apply_intercept_dispatch_test.beam");
static MAP_OPS_TEST_BEAM: &[u8] = include_bytes!("../fixtures/map_ops_test.beam");
static GET_MAP_ELEMENTS_SEQUENTIAL_BEAM: &[u8] =
    include_bytes!("../fixtures/get_map_elements_sequential.beam");
static INIT_GET_ARGUMENT_PROBE_BEAM: &[u8] =
    include_bytes!("../fixtures/init_get_argument_probe.beam");
static MAPS_FOLD_THROW_PROBE_BEAM: &[u8] = include_bytes!("../fixtures/maps_fold_throw_probe.beam");
// Large-map iteration order and cross-path map equality.
static MAP_LARGE_ITERATION_BEAM: &[u8] = include_bytes!("../fixtures/map_large_iteration.beam");
static MAP_SNAPSHOT_PERF_BEAM: &[u8] = include_bytes!("../fixtures/map_snapshot_perf.beam");
static MAP_COMPARE_BEAM: &[u8] = include_bytes!("../fixtures/map_compare.beam");
// Map term-ordering differential: size, then keys in ascending term order,
// then values in ascending key order, driven through `<`, `lists:sort/1`,
// `ordsets`, `gb_trees`, `gb_sets`, and ETS `ordered_set`. `check/0` compares
// `run/0` against the OTP 29.0.5 result the module carries.
static MAP_TERM_ORDER_DIFF_BEAM: &[u8] = include_bytes!("../fixtures/map_term_order_diff.beam");
// Map enumeration over a map whose keys are 2-tuples
// (the Phoenix.Tracker.State.replicas shape) must yield {Key, Value}
// association data via every path -- maps:fold/3, next/1, to_list/1, and the
// `K := V <- Map` generator -- never a bare key.
static MAP_ENUM_TUPLEKEY_BEAM: &[u8] = include_bytes!("../fixtures/map_enum_tuplekey.beam");
static SELECT_ARITY_TEST_BEAM: &[u8] = include_bytes!("../fixtures/select_arity_test.beam");
static TRIM_TEST_BEAM: &[u8] = include_bytes!("../fixtures/trim_test.beam");
static TRY_CATCH_TEST_BEAM: &[u8] = include_bytes!("../fixtures/try_catch_test.beam");
static UPDATE_RECORD_TEST_BEAM: &[u8] = include_bytes!("../fixtures/update_record_test.beam");
static WAIT_TIMEOUT_TEST_BEAM: &[u8] = include_bytes!("../fixtures/wait_timeout_test.beam");

// ---------------------------------------------------------------------------
// Selective-receive marker opcodes
// Exercises recv_marker_reserve, recv_marker_bind, recv_marker_use,
// recv_marker_clear (all four selective-receive marker opcodes).
// ---------------------------------------------------------------------------

static RECV_MARKER_TEST_BEAM: &[u8] = include_bytes!("../fixtures/recv_marker_test.beam");

// ---------------------------------------------------------------------------
// ETS basic round trip
// Exercises ets:new/2, ets:insert/2, ets:lookup/2, ets:delete/1 from
// interpreted bytecode via Vm::run_scheduled.
// ---------------------------------------------------------------------------

static ETS_BASIC_TEST_BEAM: &[u8] = include_bytes!("../fixtures/ets_basic_test.beam");

// Numeric binding order, repeated variables, wildcards, and nested map values.
static ETS_MATCH_BINDINGS_TEST_BEAM: &[u8] =
    include_bytes!("../fixtures/ets_match_bindings_test.beam");

// Repeated real match bindings with retained graph/mailbox and GC controls.
static ETS_BINDING_SCOPE_PROBE_BEAM: &[u8] =
    include_bytes!("../fixtures/ets_binding_scope_probe.beam");

// ---------------------------------------------------------------------------
// Magic-reference conformance (ADR 0013, section 3)
// Exercises is_reference/1 on the unnamed-table tid and on a compiled
// match-spec handle (ets:match_spec_compile/1), plus the round-trip that
// both remain usable for their respective ets:*/N operations.
// ---------------------------------------------------------------------------

static ETS_MAGIC_REF_TEST_BEAM: &[u8] = include_bytes!("../fixtures/ets_magic_ref_test.beam");

// ---------------------------------------------------------------------------
// Resource-reference conformance
// Exercises both the is_reference guard opcode and dynamically dispatched
// erlang:is_reference/1 on the resource returned by atomics:new/2.
// ---------------------------------------------------------------------------

static RESOURCE_REFERENCE_TEST_BEAM: &[u8] =
    include_bytes!("../fixtures/resource_reference_test.beam");

static RESOURCE_TABLE_DIAGNOSTICS_BEAM: &[u8] =
    include_bytes!("../fixtures/resource_table_diagnostics.beam");

// ---------------------------------------------------------------------------
// Receive parking inside ets:foldl.
// The closure does `receive after 0` on every element, exercising the
// trap-and-resume substrate (PendingApplyFun and WaitingForTimeout).
// ---------------------------------------------------------------------------

static ETS_FOLDL_RECEIVE_PARK_TEST_BEAM: &[u8] =
    include_bytes!("../fixtures/ets_foldl_receive_park_test.beam");

// ets:foldl threads a heap-record accumulator through a deep
// pure-Erlang callback call (the `dialyzer_codeserver:ets_dict_to_dict/1`
// shape). The callback GCs mid-fold; the accumulator must survive.
static ETS_FOLDL_DEEP_ACC_TEST_BEAM: &[u8] =
    include_bytes!("../fixtures/ets_foldl_deep_acc_test.beam");

// `ets:foldl/3` reached through a tail call (`call_ext_only`), threading an
// accumulator through `dict:store/3` -- the `dialyzer_codeserver:
// ets_dict_to_dict/1` shape that gates the dialyzer PLT build. The tail
// dispatch arm popped the closure-entry sentinel and resumed at the closure
// entry instead of the caller, crashing the fold with function_clause /
// {badrecord, ...}.
static ETS_FOLDL_TAIL_CALL_RESUME_TEST_BEAM: &[u8] =
    include_bytes!("../fixtures/ets_foldl_tail_call_resume_test.beam");

// ---------------------------------------------------------------------------
// Nested higher-order BIF continuations.
// An outer ets:foldl whose closure calls an inner ets:foldl -- exercises the
// `Vec<PendingApplyFun>` stack. The inner fold must not overwrite the outer
// continuation.
// ---------------------------------------------------------------------------

static NESTED_HO_BIF_TEST_BEAM: &[u8] = include_bytes!("../fixtures/nested_ho_bif_test.beam");

// Typed conversion fixture: echo/1 round-trips any term; make_point/2
// builds a map the Erlang way; sum_point/1 consumes a map. Lets dreamvm-nif's
// Decode and Encode exercise a real VM round trip (ADR 0025).
static NIF_CONVERT_FIXTURE_BEAM: &[u8] = include_bytes!("../fixtures/nif_convert_fixture.beam");

// Resource fixture: echo/1 round-trips a Rust-built Resource<T> term
// through real bytecode; resource_info/0,1 call the first-party
// `dreamvm:resource_info` observability BIFs so the native dispatch route is
// exercised end to end (ADR 0025).
static NIF_RESOURCE_FIXTURE_BEAM: &[u8] = include_bytes!("../fixtures/nif_resource_fixture.beam");

// ---------------------------------------------------------------------------
// on_load execution
//
// Two fixtures exercise the on_load hook protocol:
//   - `on_load_ok`: `-on_load(init/0)` where `init/0` writes to
//     `persistent_term` and returns `ok`, checking that side
//     effects land before the module is visible.
//   - `on_load_fail`: `-on_load(init/0)` where `init/0` returns
//     `{error, init_failed}`, checking that the module is rolled back (stays
//     undef) when the hook returns non-ok.
//
// OTP reference: code_server.erl:schedule_on_load, beam_bif_load.c,
// erts_code_purger.erl:do_finish_after_on_load.
// ---------------------------------------------------------------------------

static ON_LOAD_OK_BEAM: &[u8] = include_bytes!("../fixtures/on_load_ok.beam");
static ON_LOAD_FAIL_BEAM: &[u8] = include_bytes!("../fixtures/on_load_fail.beam");
static ON_LOAD_DRIVER_BEAM: &[u8] = include_bytes!("../fixtures/on_load_driver.beam");
static ON_LOAD_WAITER_DRIVER_BEAM: &[u8] = include_bytes!("../fixtures/on_load_waiter_driver.beam");
static ON_LOAD_FAIL_DRIVER_BEAM: &[u8] = include_bytes!("../fixtures/on_load_fail_driver.beam");
static NATIVE_WRAPPER_CALL_BEAM: &[u8] = include_bytes!("../fixtures/native_wrapper_call.beam");

// ---------------------------------------------------------------------------
// BigInt literal coverage fixture.
// `pair/0` returns a tuple of two bignums, which the OTP compiler emits into
// the LitT chunk as an ETF term carrying SMALL_BIG_EXT / LARGE_BIG_EXT
// entries. Loading this module exercises the IR loader's `E::BigInt` literal
// path (`erly_etf_term_to_dream_term`).
// ---------------------------------------------------------------------------

static BIGNUM_LITERAL_BEAM: &[u8] = include_bytes!("../fixtures/bignum_literal.beam");

// ---------------------------------------------------------------------------
// Inline wide-integer operand coverage fixture.
// Each function returns or operates on an inline integer constant that the
// OTP compiler folds into an `i`-tag operand wider than i64. erly-beam-disasm
// erly-beam-disasm yields `Operand::BigInteger`, which the IR lowerer must
// promote to a full-precision `Repr::BigInt` while honouring eager demote
// (i64::MAX stays a small Int). Distinct from the LitT ETF path above.
// ---------------------------------------------------------------------------

static BIGNUM_INLINE_BEAM: &[u8] = include_bytes!("../fixtures/bignum_inline.beam");

// ---------------------------------------------------------------------------
// Arithmetic coverage fixtures.
// `bignum_arith` exercises bignum promotion (small operands -> bignum result)
// and bignum-to-bignum limb-level arithmetic. `float_arith` exercises the
// float-arithmetic opcode family (fadd/fsub/fmul/fdiv/trunc/round/float), an
// instruction set entirely separate from the integer arithmetic path.
// ---------------------------------------------------------------------------

static BIGNUM_ARITH_BEAM: &[u8] = include_bytes!("../fixtures/bignum_arith.beam");
static FLOAT_ARITH_BEAM: &[u8] = include_bytes!("../fixtures/float_arith.beam");
static LOGGER_CALLS_BEAM: &[u8] = include_bytes!("../fixtures/logger_calls.beam");
// Telemetry handler attach-and-execute probe.
// The probe calls telemetry:attach/4 from inside a lists:foreach closure to
// exercise the apply_fun trap+resume path that replaced the no-op intercepts.
// Telemetry module files (telemetry.beam, telemetry_handler_table.beam, etc.)
// are loaded from the acceptance phoenix_app _build tree at test time.
static TELEMETRY_HANDLER_FIRE_PROBE_BEAM: &[u8] =
    include_bytes!("../fixtures/telemetry_handler_fire_probe.beam");

// Phoenix-feature follow-on: telemetry:attach_many/4 + detach/1 round-trip.
// Exercises the multi-event attach path (insert_many in telemetry_handler_table)
// and the detach path that purges all events for a given handler id.
// Three events attached in one call; each fired and asserted; then detached and
// confirmed silent.
static TELEMETRY_ATTACH_MANY_PROBE_BEAM: &[u8] =
    include_bytes!("../fixtures/telemetry_attach_many_probe.beam");

// ---------------------------------------------------------------------------
// Binary pattern matching
// Exercises bs_start_match3, the bs_match command interpreter, and bs_get_tail
// on byte-aligned binaries (the HTTP/header/proc_lib parsing shape).
// ---------------------------------------------------------------------------
static BIN_MATCH_BEAM: &[u8] = include_bytes!("../fixtures/bin_match.beam");

// ---------------------------------------------------------------------------
// Matching sub-byte BitBinary tails
// Clauses that bind a genuinely non-byte-aligned sub-binary (<<Tag:3,
// Rest/bitstring>>) and re-match it. Drives bs_match Binary/get_tail,
// bs_get_binary2 (fixed
// sub-byte), bs_start_match4 seeding from a BitBinary, and the transitively
// unblocked bs_get_integer2 (unaligned) / bs_get_utf8 / bs_get_utf16 /
// bs_get_float2 in a clause that also binds a sub-byte tail.
// ---------------------------------------------------------------------------
static BIN_MATCH_BITS_BEAM: &[u8] = include_bytes!("../fixtures/bin_match_bits.beam");

// ---------------------------------------------------------------------------
// A failed sub-byte `bs_match` must leave the source
// binary intact for the next clause. The OTP compiler saves the start position
// (bs_get_position) before the match and restores it (bs_set_position) on the
// fail label, then bs_get_tail rebinds the original binary. This behavior is
// required by failable sub-byte clauses such as hpax/HPACK HTTP/2 header
// decoding. Oracle values are
// pinned against OTP 29.0.5 in interp_oracle.toml.
// ---------------------------------------------------------------------------
// ---------------------------------------------------------------------------
// Bit-syntax float matching and non-finite-value rejection.
// Matching `<<F:N/float>>` (16/32/64) against NaN or +/-inf bytes must FAIL the
// clause (OTP's erts_bs_get_float_2 ERTS_FP_ERROR_THOROUGH -> THE_NON_VALUE,
// erl_bits.c:574-592), not bind the non-finite float. Construction of a
// non-finite float is allowed; only the match side rejects it. Pinned against
// OTP 29.0.5 in interp_oracle.toml.
// ---------------------------------------------------------------------------
static BS_FLOAT_MATCH_BEAM: &[u8] = include_bytes!("../fixtures/bs_float_match.beam");

static BS_MATCH_FAIL_RESTORE_BEAM: &[u8] = include_bytes!("../fixtures/bs_match_fail_restore.beam");

static BS_U64_FASTPATH_BEAM: &[u8] = include_bytes!("../fixtures/bs_u64_fastpath.beam");

// Standalone match-side field-size classification.
// The hand-assembled fixture retains bs_get_binary2, bs_get_integer2,
// bs_get_float2, and bs_skip_bits2 so the pinned OTP oracle reaches
// BS_GET_FIELD_SIZE for dynamic runtime operands.
static BS_MATCH_FIELD_SIZE_BEAM: &[u8] = include_bytes!("../fixtures/bs_match_field_size.beam");
// OTP compiles the oversized tail tests with TAG_o operands in a combined
// bs_match command list. The VM must load them and take the match-failure edge.
static BS_MATCH_HUGE_TAIL_BEAM: &[u8] = include_bytes!("../fixtures/bs_match_huge_tail.beam");
// ---------------------------------------------------------------------------
// Type and size BIFs on sub-byte BitBinary values
// Exercises bit_size/1, byte_size/1, and is_binary/1 on Repr::BitBinary
// values produced by the match path, plus byte-aligned controls.
// Sub-byte tails are extracted via bs_match / bs_get_tail from byte-aligned
// binary inputs; the tail crosses a function boundary to prevent compile-time
// constant folding. The BIF behavior is verified
// against the expected OTP 29.0.5 values in interp_oracle.toml.
// ---------------------------------------------------------------------------
static BITSTRING_PREDICATES_BEAM: &[u8] = include_bytes!("../fixtures/bitstring_predicates.beam");

// ---------------------------------------------------------------------------
// Whole-byte consumers receiving sub-byte values
// Sweeps the whole-byte-only consumers that must badarg on a sub-byte
// Repr::BitBinary (binary_to_list/1, binary_to_atom/2, binary_part/3), the
// split_binary/2 path that ACCEPTS a sub-byte bitstring (second half may be
// sub-byte), and the binary:decode_hex CONSTRUCT mechanism end-to-end
// (`<<Acc/binary-unit:4, N:4>>` builds an intermediate sub-byte bitstring and
// lands a byte-aligned result). Oracle values pinned against OTP 29.0.5 in
// interp_oracle.toml.
// ---------------------------------------------------------------------------
static BITSTRING_BADARG_BEAM: &[u8] = include_bytes!("../fixtures/bitstring_badarg.beam");

// ---------------------------------------------------------------------------
// Non-ASCII JSON encode/decode differential
// Exercises OTP 27+ `json.beam` (pure Erlang, auto-loads) on non-ASCII UTF-8
// inputs: \uXXXX escape decoding (hex_to_int + <<SAcc/binary, CP/utf8>>
// construction), raw multi-byte UTF-8 via the utf8t/utf8s table path, surrogate
// pair decoding (U+1F600 via D83D/DE00), array of unicode strings, map decode
// with unicode key (extracted by known key bytes), and encode/decode round-trips
// for 2-, 3-, and 4-byte UTF-8 binaries. Expected values are pinned against
// OTP 29.0.5 in interp_oracle.toml.
// ---------------------------------------------------------------------------
static JSON_DECODE_UNICODE_BEAM: &[u8] = include_bytes!("../fixtures/json_decode_unicode.beam");

// ---------------------------------------------------------------------------
// OTP `json` encode/decode byte and structure differential.
// Covers encode key
// ordering (small-map term order), float formatting (~p shortest), string
// escaping (quote/backslash/control/raw-unicode), decode int-vs-float, surrogate
// pairs, whitespace tolerance, duplicate keys, and the decode error reason
// shapes (error:unexpected_end / error:{invalid_byte, B}). All values pinned
// against OTP 29.0.5 in interp_oracle.toml. Requires otp/json on the path.
// ---------------------------------------------------------------------------
static JSON_DIFFERENTIAL_BEAM: &[u8] = include_bytes!("../fixtures/json_differential.beam");
// ---------------------------------------------------------------------------
// OTP `json` encode/2 (custom encoder) and decode/3 (custom decoder map)
// differential. Extends json_differential to the higher-order surfaces:
// custom atom / null encoding via encode/2, encode_key_value_list/2, and the
// decode/3 decoder-map callbacks (object_push/3, object_finish/2,
// array_push/2, array_finish/2, custom null/float/string). All values pinned
// against OTP 29.0.5 in interp_oracle.toml. Requires otp/json on the path.
// ---------------------------------------------------------------------------
static JSON_ENCODE2_DECODE3_BEAM: &[u8] = include_bytes!("../fixtures/json_encode2_decode3.beam");
// ---------------------------------------------------------------------------
// OTP `base64` encode/decode differential.
// Sweeps encode/1,2 (urlsafe + padding options), decode/1,2, mime_decode/1,
// encode_to_string/1, decode_to_string/1, mime_decode_to_string/1,
// round-trip identity, and the four distinct error shapes (badarg / badarith /
// function_clause / missing_padding). All values pinned against OTP 29.0.5
// in interp_oracle.toml. Requires otp/base64 on the path.
// ---------------------------------------------------------------------------
static BASE64_DIFFERENTIAL_BEAM: &[u8] = include_bytes!("../fixtures/base64_differential.beam");

// ---------------------------------------------------------------------------
// OTP uri_string (RFC 3986) parse/recompose/normalize/percent-coding
// differential. Drives the committed otp/uri_string.beam (+ its pure-Erlang
// deps string/unicode/binary/proplists) and asserts byte/structural equality
// with OTP 29.0.5 -- including the error-VALUE tuple shapes (uri_string never
// raises) and the absent-component contract (parse omits missing components).
// All values pinned in interp_oracle.toml.
// ---------------------------------------------------------------------------
static URI_STRING_DIFFERENTIAL_BEAM: &[u8] =
    include_bytes!("../fixtures/uri_string_differential.beam");

// ---------------------------------------------------------------------------
// string_differential fixture: OTP `string` (Unicode-aware grapheme API)
// differential surface. Drives the committed otp/string.beam (+ its
// pure-Erlang deps unicode_util/unicode/binary/lists) on DREAM and asserts
// byte/structural equality with the OTP 29.0.5 oracle. The only native
// surface under `string` is `unicode:characters_to_*` (a DREAM BIF); a
// divergence here roots there or in the interpreter, never in a DREAM
// reimplementation of `string`. All values pinned in the dedicated oracle
// test `dreamvm-interp/tests/string_differential_oracle.rs`.
// ---------------------------------------------------------------------------
static STRING_DIFFERENTIAL_BEAM: &[u8] = include_bytes!("../fixtures/string_differential.beam");

// ---------------------------------------------------------------------------
// bs_test_tail2 standalone tail-size assertion.
// Exercises the pre-OTP-25 form of the exact-remaining-bits check. OTP 25+
// compilers fold this into bs_match's ensure_exactly command; the standalone
// opcode still appears in .beam files compiled with OTP <= 24.
// Fixture compiled from a hand-crafted .S file (sources/bs_test_tail2_fixture.S)
// since no OTP 25+ compiler emits the standalone opcode.
// ---------------------------------------------------------------------------
static BS_TEST_TAIL2_FIXTURE_BEAM: &[u8] = include_bytes!("../fixtures/bs_test_tail2_fixture.beam");

// ---------------------------------------------------------------------------
// Binary construction
// Exercises the bs_create_bin combined opcode across integer (big/little),
// binary/all, utf8, float, string-literal, append, and sub-byte WS-header
// segments. OTP 28 emits only bs_create_bin for construction.
// ---------------------------------------------------------------------------
static BIN_CONSTRUCT_BEAM: &[u8] = include_bytes!("../fixtures/bin_construct.beam");

// ---------------------------------------------------------------------------
// Sub-byte binary construction results
// Each clause constructs a genuinely
// non-byte-aligned bitstring via bs_create_bin (BinaryBuilder::finish now
// returns Term::bitstring, demoting byte-aligned results to Repr::Binary and
// keeping sub-byte results as Repr::BitBinary; BuildError::Unaligned deleted).
// Exercises sub-byte integer segments, a binary/bitstring segment over a
// sub-byte BitBinary source (concat), appending a sub-byte field to a whole
// binary, and the canonical-demote control (a byte-multiple construction comes
// back as Repr::Binary). Each function re-matches the constructed value back
// into the integers it was built from.
// ---------------------------------------------------------------------------
static BIN_CONSTRUCT_BITS_BEAM: &[u8] = include_bytes!("../fixtures/bin_construct_bits.beam");

// ---------------------------------------------------------------------------
// bs_skip_utf16 and bs_skip_utf32 opcode coverage.
// Exercises the skip (discard-without-binding) forms of the UTF-16 and UTF-32
// match opcodes across big-endian and little-endian variants, BMP and
// supplementary codepoints, and truncation / invalid-codepoint rejection.
// OTP source: emu/ops.tab:1292 (bs_skip_utf16), emu/ops.tab:1305 (bs_skip_utf32).
// ---------------------------------------------------------------------------
static BS_SKIP_UTF_TEST_BEAM: &[u8] = include_bytes!("../fixtures/bs_skip_utf_test.beam");

// ---------------------------------------------------------------------------
// maps:iterator/2 with a function comparator. Exercises the CallExt
// routing that sends the fun-Order form to the maps HO BIF table (the
// atom-Order forms stay on the regular maps:iterator/2 BIF). Each function
// builds a map, makes a fun-ordered iterator, and walks it with maps:next/1.
// ---------------------------------------------------------------------------
static MAPS_ITERATOR_FUN_BEAM: &[u8] = include_bytes!("../fixtures/maps_iterator_fun.beam");

// ---------------------------------------------------------------------------
// maps_advanced_diff -- differential battery for advanced maps:* functions
// (groups_from_list/2,3, intersect/2, intersect_with/3, merge_with/3,
// update_with/3,4, filter/2, filtermap/2, map/2, fold/3, foreach/2, with/2,
// without/2, take/2, keys/values/to_list mutual-order consistency,
// iterator/2 ordered/reversed) vs OTP 29.0.5. Driven by the harness in
// crates/dreamvm-bif-maps/tests/maps_advanced_diff.rs.
// ---------------------------------------------------------------------------
static MAPS_ADVANCED_DIFF_BEAM: &[u8] = include_bytes!("../fixtures/maps_advanced_diff.beam");

// ---------------------------------------------------------------------------
// put_record opcode coverage for OTP native-record construction and update.
//
// The fixture exports `make/2` (fresh creation, `Src=nil`) and `update/3`
// (copy-update, `Src=register`).
//
// DREAM currently raises `error:{badrecord, Id}` when opcode 189 is reached;
// This fixture checks loader acceptance rather than execution correctness.
//
// OTP source: `erts/emulator/beam/erl_record.c`
//   `erl_create_local_native_record`, `erl_update_native_record`;
//   `lib/compiler/src/genop.tab` opcode 189.
// Compiled against OTP 29.0.5 (mise-pinned).
// ---------------------------------------------------------------------------
static PUT_RECORD_TEST_BEAM: &[u8] = include_bytes!("../fixtures/put_record_test.beam");

// ---------------------------------------------------------------------------
// bs_init_writable + private_append performance fixture.
// Exercises the buffer-coalescing fast path: bs_init_writable pre-allocates
// a Vec<u8>, and each bs_create_bin with private_append TAKES the Vec from
// the register (O(1)) rather than cloning it (O(N)), giving O(total_size)
// for the hot <<Acc/binary, X>> loop.
// OTP: bs_instrs.tab:285 (erts_bs_init_writable), beam_ssa_codegen.erl
// (private_append SSA uniqueness analysis).
// ---------------------------------------------------------------------------
static WRITABLE_BINARY_BEAM: &[u8] = include_bytes!("../fixtures/writable_binary.beam");

// ---------------------------------------------------------------------------
// gen_server code_change/3 lifecycle
// Exercises code_change/3 callback via sys:suspend + sys:change_code +
// sys:resume; validates the full gen_server system_code_change/4 chain.
// OTP: gen_server.erl:2667, sys.erl:do_cmd/8 (suspended + change_code arm).
// ---------------------------------------------------------------------------

static G3_CODE_CHANGE_TEST_BEAM: &[u8] = include_bytes!("../fixtures/g3_code_change_test.beam");

// ---------------------------------------------------------------------------
// Two-phase rolling-upgrade sentinel (v1 and v2)
//
// `dreamvm_rolling_sentinel` (v1) exports `which/0 -> v1`.
// `dreamvm_rolling_sentinel_v2` has the same *module name* (`dreamvm_rolling_sentinel`)
// but returns `v2` from `which/0`. Both are needed by the 2PC rolling-upgrade
// test in `crates/dreamvm-code-server-cluster/tests/rolling_upgrade_2pc.rs`:
// the test pre-loads v1 on every node, then runs a two-phase reload with v2 bytecode
// and asserts atomicity before/after the commit across all 3 instances.
// ---------------------------------------------------------------------------

static DREAMVM_ROLLING_SENTINEL_BEAM: &[u8] =
    include_bytes!("../fixtures/dreamvm_rolling_sentinel.beam");
static DREAMVM_ROLLING_SENTINEL_V2_BEAM: &[u8] =
    include_bytes!("../fixtures/dreamvm_rolling_sentinel_v2.beam");

// ---------------------------------------------------------------------------
// code_change/3 error paths
// Verify OTP semantics for the three code_change failure modes:
//   g3_cc_error_test:     code_change/3 returns {error, Reason}
//                         -> sys:change_code returns {error, {error, Reason}}
//                         -> server survives, state unchanged.
//   g3_cc_exception_test: code_change/3 raises error:badarg
//                         -> sys:change_code returns {error, {'EXIT', {badarg, _}}}
//                         -> server survives, state unchanged.
//   g3_cc_undef_test:     code_change/3 not exported (undef)
//                         -> sys:change_code returns {error, {'EXIT', {undef, _}}}
//                         -> server survives, state unchanged.
// OTP: gen_server.erl:2668 (catch), sys.erl:do_change_code/5 (error wrapping).
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// gen_statem code_change/4
// Exercises code_change/4 (arity 4, not 3) via sys:change_code on a gen_statem.
// OTP: gen_statem:system_code_change/4 (gen_statem.erl:3398) dispatches
//   try Module:code_change(OldVsn, State, Data, Extra) -> {ok, NewState, NewData}.
// The 3-tuple return shape distinguishes gen_statem from gen_server's 2-tuple.
// ---------------------------------------------------------------------------

static G3_STATEM_CC_TEST_BEAM: &[u8] = include_bytes!("../fixtures/g3_statem_cc_test.beam");

// ---------------------------------------------------------------------------
// gen_statem callback modes and actions
//
// Five probes cover the two callback modes and four advanced features that
// often break independently:
//   g6_statem_hef          -- handle_event_function mode (single handle_event/4
//                             dispatcher; state can be any term).
//   g6_statem_state_enter  -- state_enter callbacks ([state_functions, state_enter]
//                             mode; enter event fires on every state entry).
//   g6_statem_postpone     -- postpone action (deferred event retried on next
//                             state transition).
//   g6_statem_next_event   -- next_event action (synthetic internal events
//                             injected before queued external events).
//   g6_statem_timeouts     -- three timeout types: event_timeout (integer
//                             shorthand), state_timeout, generic_timeout;
//                             all use Time=0 for deterministic immediate firing.
//
// The g6_statem_adv_* probes drive additional callback semantics against
// the timer wheel and check callback and timeout ordering that
// routes into DREAM's timer + selective-receive BIFs (gen_statem itself runs
// as OTP stdlib bytecode, so any divergence is in the underlying substrate):
//   g6_statem_adv_postpone_order  -- postpone re-delivery is FIFO and ahead
//                                    of events queued after the transition.
//   g6_statem_adv_state_timeout   -- state_timeout survives unrelated events,
//                                    {state_timeout, cancel}, and
//                                    {state_timeout, update, _}.
//   g6_statem_adv_event_timeout   -- event_timeout cancelled by any event.
//   g6_statem_adv_named_timeouts  -- two named timeouts are independent and
//                                    fire in deadline order.
//   g6_statem_adv_next_event_order-- injected internals process in list order
//                                    after the already-queued external event.
//   g6_statem_adv_state_enter     -- enter fires on init + state change only,
//                                    not on keep_state.
//   g6_statem_adv_repeat_state    -- repeat_state re-fires the enter callback.
//   g6_statem_adv_stop_and_reply  -- {stop_and_reply, R, Replies, D} answers
//                                    the call, then terminates (terminate/3
//                                    runs, the server is gone after).
//   g6_statem_adv_enter_loop      -- gen_statem:enter_loop/4,5 turns a
//                                    proc_lib process into a live state machine
//                                    (anonymous + {local, Name}-registered).
//   g6_statem_adv_format_status   -- map-form format_status/1 scrubs a secret
//                                    from the Data section of sys:get_status/1.
//
// Each probe exports run/0 -> pass | <crash>.
//
// OTP citations:
//   handle_event_function   -- gen_statem.erl:723
//   state_enter flag        -- gen_statem.erl:728
//   postpone action         -- gen_statem.erl:851
//   next_event action       -- gen_statem.erl:1103
//   timeout action shapes   -- gen_statem.erl:1180, 1188, 1196
// ---------------------------------------------------------------------------

static G6_STATEM_HEF_BEAM: &[u8] = include_bytes!("../fixtures/g6_statem_hef.beam");
static G6_STATEM_STATE_ENTER_BEAM: &[u8] = include_bytes!("../fixtures/g6_statem_state_enter.beam");
static G6_STATEM_POSTPONE_BEAM: &[u8] = include_bytes!("../fixtures/g6_statem_postpone.beam");
static G6_STATEM_NEXT_EVENT_BEAM: &[u8] = include_bytes!("../fixtures/g6_statem_next_event.beam");
static G6_STATEM_TIMEOUTS_BEAM: &[u8] = include_bytes!("../fixtures/g6_statem_timeouts.beam");
static G6_STATEM_ADV_POSTPONE_ORDER_BEAM: &[u8] =
    include_bytes!("../fixtures/g6_statem_adv_postpone_order.beam");
static G6_STATEM_ADV_STATE_TIMEOUT_BEAM: &[u8] =
    include_bytes!("../fixtures/g6_statem_adv_state_timeout.beam");
static G6_STATEM_ADV_EVENT_TIMEOUT_BEAM: &[u8] =
    include_bytes!("../fixtures/g6_statem_adv_event_timeout.beam");
static G6_STATEM_ADV_NAMED_TIMEOUTS_BEAM: &[u8] =
    include_bytes!("../fixtures/g6_statem_adv_named_timeouts.beam");
static G6_STATEM_ADV_NEXT_EVENT_ORDER_BEAM: &[u8] =
    include_bytes!("../fixtures/g6_statem_adv_next_event_order.beam");
static G6_STATEM_ADV_STATE_ENTER_BEAM: &[u8] =
    include_bytes!("../fixtures/g6_statem_adv_state_enter.beam");
static G6_STATEM_ADV_REPEAT_STATE_BEAM: &[u8] =
    include_bytes!("../fixtures/g6_statem_adv_repeat_state.beam");
static G6_STATEM_ADV_STOP_AND_REPLY_BEAM: &[u8] =
    include_bytes!("../fixtures/g6_statem_adv_stop_and_reply.beam");
static G6_STATEM_ADV_ENTER_LOOP_BEAM: &[u8] =
    include_bytes!("../fixtures/g6_statem_adv_enter_loop.beam");
static G6_STATEM_ADV_FORMAT_STATUS_BEAM: &[u8] =
    include_bytes!("../fixtures/g6_statem_adv_format_status.beam");

/// Phoenix-Channel-like gen_statem composed stress probe: drives a single
/// interleaved event sequence (postponed pushes + postponed await CALLS, a
/// transition that carries a next_event, state_enter callbacks, and a generic
/// heartbeat timeout) and checks the OTP-29.0.5 callback,
/// transition / timeout trace. Pins the postpone-vs-next_event-vs-state_enter
/// ordering and reply-from-a-different-state contract that Phoenix Channels
/// lean on. Any divergence routes into DREAM's timer / message-ordering /
/// selective-receive BIFs (gen_statem runs as OTP stdlib bytecode).
static PHX_CHANNEL_STRESS_BEAM: &[u8] = include_bytes!("../fixtures/phx_channel_stress.beam");

/// gen_statem composed stress probe: call-timeout-mid-processing + the async
/// request/response surface. A short-timeout `call` expires while the server is
/// busy (caller gets exit:{timeout,_}; the late reply is dropped via the
/// deactivated alias so the mailbox stays clean), then send_request /
/// receive_response / check_response exercise the async req-resp path. Drives
/// DREAM's monitor / alias / timer / selective-receive BIFs.
static STATEM_CALL_TIMEOUT_ASYNC_BEAM: &[u8] =
    include_bytes!("../fixtures/statem_call_timeout_async.beam");

/// gen_statem composed stress probe: same-slot multi-timeout ordering, an
/// immediate next_event vs three zero-deadline generic timeouts, and
/// hibernate-then-timeout wakeup. Verifies that monitor/hibernate
/// interaction wakes the process for a real-deadline timeout while hibernating.
/// Self-asserts the OTP-29.0.5 trace; divergence routes into DREAM's timer /
/// message-ordering / selective-receive BIFs.
static STATEM_HIBERNATE_SLOTS_BEAM: &[u8] =
    include_bytes!("../fixtures/statem_hibernate_slots.beam");

/// Hibernation behavior checked against OTP 29 for both
/// `erlang:hibernate/0` (the OTP-28+ `i_hibernate` instruction) and
/// `erlang:hibernate/3` (the BIF): full-sweep shrinking
/// (`erts_garbage_collect_hibernate`, `erl_gc.c:973` -- BEAM-visible through
/// `process_info(P, total_heap_size)`) and the non-empty-mailbox guard
/// (`erts_hibernate` skips the GC and stays runnable when anything is already
/// queued, `beam_common.c:1568`). `probe/0` returns `ok` only when both
/// contracts hold for both arities.
// Real hibernate entry/continuation fixture, pinned OTP 29.0.5.
static HIBERNATE_ENTRY_BEAM: &[u8] = include_bytes!("../fixtures/hibernate_entry.beam");

static HIBERNATE_RECLAIM_BEAM: &[u8] = include_bytes!("../fixtures/hibernate_reclaim.beam");

/// gen_statem composed stress probe: a state_timeout that fires while events
/// sit postponed (the postpones are keep_state, so the deadline survives), then
/// those postponed events re-deliver across a repeat_state re-entry. Pins the
/// state_timeout-survives-postpone + postpone-queue-across-repeat_state ordering
/// on DREAM's timer / message-ordering / selective-receive BIFs.
static STATEM_STATE_TIMEOUT_POSTPONE_BEAM: &[u8] =
    include_bytes!("../fixtures/statem_state_timeout_postpone.beam");

// ---------------------------------------------------------------------------
// Process-model fixtures: async unlink protocol, error_handler flag,
// max_heap_size flag.
// ---------------------------------------------------------------------------

/// Closure-spawn scheduling regression: a `spawn(fun)` / `spawn_link(fun)`
/// child must be enqueued on the run queue and run its closure body. Isolates
/// the "closure child actually runs" behaviour from the unlink machinery.
static CLOSURE_SPAWN_RUNS_BEAM: &[u8] = include_bytes!("../fixtures/closure_spawn_runs.beam");

/// Runtime match-spec nesting and validation differential, invoked as main([]).
static ETS_MATCH_SPEC_NESTING_PROBE_BEAM: &[u8] =
    include_bytes!("../fixtures/ets_match_spec_nesting_probe.beam");

/// Process-edge behavior differential, invoked as main([]) on both VMs.
static PROCESS_EDGE_PARITY_PROBE_BEAM: &[u8] =
    include_bytes!("../fixtures/process_edge_parity_probe.beam");

/// Pending-spawn suspension differential: a hold taken after `spawn/3`
/// returns but before the child's first slot survives task activation, keeps
/// the child off the run queue, and clears only on `resume_process/1`.
static PENDING_SPAWN_SUSPEND_BEAM: &[u8] = include_bytes!("../fixtures/pending_spawn_suspend.beam");

/// `max_heap_size` charges an on-heap mailbox the way OTP does: queued words
/// count once in young usage, and the check adds the prospective new heap
/// block on top, so a parked receiver dies once roughly twice its queued
/// words exceed the limit. An off-heap mailbox stays outside the limit.
static MAX_HEAP_SIZE_MAILBOX_ACCOUNTING_BEAM: &[u8] =
    include_bytes!("../fixtures/max_heap_size_mailbox_accounting.beam");

/// Parked-receive suspension differential: nested holds cover a process
/// already in `Waiting`, retain messages without running it, and release only
/// after the last matching resume.
static WAITING_SUSPEND_BEAM: &[u8] = include_bytes!("../fixtures/waiting_suspend.beam");

/// Selected process BIF wrappers with resident identities authored in BEAM.
static PROCESS_BIFS_SELECTED_BEAM: &[u8] = include_bytes!("../fixtures/process_bifs_selected.beam");

/// Real selected profile, monitor and timer producers for scheduler routing tests.
static RUNTIME_AUTHORITY_ROUTES_BEAM: &[u8] =
    include_bytes!("../fixtures/runtime_authority_routes.beam");

/// Thin CallExt wrapper around the `unicode:characters_to_{binary,list}/{1,2,3}`
/// chardata-conversion surface. Drives the conversions through the production
/// dispatch path so DREAM's native BIFs shadow the loaded `unicode.beam` as they
/// do in production (entering `unicode.beam` directly hits its `nif_error`
/// stubs). Exercised by `crates/dreamvm/tests/unicode_conversion_oracle.rs`.
static UNICODE_CONV_WRAPPER_BEAM: &[u8] = include_bytes!("../fixtures/unicode_conv_wrapper.beam");

/// Async unlink protocol: link/unlink with concurrent exit; verifies ack semantics.
/// OTP `bif.c::unlink_1` + `erl_proc_sig_queue.c` UNLINK / UNLINK_ACK drain.
static UNLINK_ACK_PROTOCOL_BEAM: &[u8] = include_bytes!("../fixtures/unlink_ack_protocol.beam");

/// Unlink-before-kill BEAM-compat regression: a non-trapping caller does
/// `spawn_link(P)`, `unlink(P)`, `exit(P, kill)`, then `spawn_link(P2)`. The
/// caller must survive: per OTP, `unlink/1` severs the caller's half of the
/// link from the caller's view immediately, so the `kill` exit propagated back
/// over the now-severed link is discarded. OTP `erl_proc_sig_queue.c`
/// exit-signal handler: `unlinking` link -> `ignore = destroy = 1`.
static UNLINK_KILL_SEVER_BEAM: &[u8] = include_bytes!("../fixtures/unlink_kill_sever.beam");

/// kill_uncatchable_in_receive: an `exit(Child, kill)` to a process parked in a
/// `receive` (with or without `after`) must terminate it untrappably, never as
/// a catchable `exit:killed` an enclosing `try` can swallow. The supervisor
/// force-kill escalation path. OTP `erl_proc_sig_queue.c:4768-4782`:
/// `erts_set_self_exiting(c_p, killed)`, bypassing the catch stack (EXF_PANIC).
static KILL_UNCATCHABLE_IN_RECEIVE_BEAM: &[u8] =
    include_bytes!("../fixtures/kill_uncatchable_in_receive.beam");

/// error_handler flag: set process_flag(error_handler, M); call undefined function.
/// OTP `bif.c::process_flag_2` am_error_handler arm; `beam_common.c::call_error_handler`.
static ERROR_HANDLER_FLAG_BEAM: &[u8] = include_bytes!("../fixtures/error_handler_flag.beam");

// Selected erlang:process_flag/2 lexical CallExt and OTP differential oracle.
// Source: sources/process_flag_selected.erl. OTP 29.0.5.
static PROCESS_FLAG_SELECTED_BEAM: &[u8] = include_bytes!("../fixtures/process_flag_selected.beam");

/// Current-consumer coverage for process-owned heap and mailbox flags. The
/// fixture installs each policy through `erlang:process_flag/2`, then exercises
/// minor/full GC floors, binary-vheap pressure, and shared-binary max charging.
static PROCESS_FLAG_HEAP_POLICY_BEAM: &[u8] =
    include_bytes!("../fixtures/process_flag_heap_policy.beam");

/// Cross-process `process_info(B, current_stacktrace)` snapshot oracle
/// (ADR 0016). A introspects B parked in a known non-tail call chain; the
/// reply is served through the process introspection signal.
static PROCESS_INFO_CROSS_STACKTRACE_BEAM: &[u8] =
    include_bytes!("../fixtures/process_info_cross_stacktrace.beam");

/// Registered-name monitor identity across reassignment, exit, and demonitor.
static REGISTERED_NAME_MONITOR_IDENTITY_BEAM: &[u8] =
    include_bytes!("../fixtures/registered_name_monitor_identity.beam");

/// Cross-process `process_info/2` snapshot oracle for `dictionary`,
/// `{dictionary, Key}`,
/// `stack_size`, `catchlevel`, `label`, `backtrace`. A introspects B (parked in
/// a `receive` inside a live `try`, with a seeded pdict + process label); the
/// replies are served through the process introspection signal and shared builder.
static PROCESS_INFO_CROSS_O4B_BEAM: &[u8] =
    include_bytes!("../fixtures/process_info_cross_o4b.beam");

/// Cross-process `process_info/2` snapshot oracle for `current_function`,
/// `current_location`,
/// `garbage_collection_info`. A introspects B (parked in a `receive` at the
/// innermost frame of a known call chain), plus a self
/// garbage_collection_info probe; the replies are served through the
/// introspection signal + shared builder.
static PROCESS_INFO_CROSS_O4C_BEAM: &[u8] =
    include_bytes!("../fixtures/process_info_cross_o4c.beam");

/// Cross-process `process_info(B, [Key, ...])` list-form oracle (ADR 0016).
/// A introspects B parked in a known non-tail chain
/// with a mix of snapshot keys (current_stacktrace, dictionary) and ordinary
/// keys (messages, registered_name, status); the list form must return the
/// same `{Key, Value}` pairs, in the same order, as N single-key calls.
/// See `sources/process_info_cross_list.erl`.
static PROCESS_INFO_CROSS_LIST_BEAM: &[u8] =
    include_bytes!("../fixtures/process_info_cross_list.beam");

/// Cross-process `process_info/2` over a target with no scheduled task. Folds
/// single-key and list snapshot forms over the whole process list, including a
/// runtime helper that never runs a slot, and checks that no call hangs. See
/// `sources/process_info_taskless.erl`.
static PROCESS_INFO_TASKLESS_BEAM: &[u8] = include_bytes!("../fixtures/process_info_taskless.beam");

/// `process_info(self(), [dictionary | _])` must return the live process
/// dictionary. See
/// `sources/process_info_self_list_dict.erl`.
static PROCESS_INFO_SELF_LIST_DICT_BEAM: &[u8] =
    include_bytes!("../fixtures/process_info_self_list_dict.beam");

/// Cross-process `process_info/2` over hibernated, suspended, and waiting
/// states. A hibernated or suspended target never reaches a
/// dispatch slot, so its snapshot keys are served from saved task state; this
/// fixture pins the OTP 29.0.5 values (hibernate -> `{erlang, hibernate, 3}` +
/// `{status, waiting}`; suspend -> `{status, suspended}` + the parked frame).
/// See `sources/process_info_blocked_states.erl`.
static PROCESS_INFO_BLOCKED_STATES_BEAM: &[u8] =
    include_bytes!("../fixtures/process_info_blocked_states.beam");

/// Real-BEAM endpoints for the selected cross-scheduler `process_info/2`
/// transport oracle. The Rust harness fixes target and requester placement,
/// while this module supplies a receive-parked target, an acknowledged
/// ordinary marker, a real process-info caller, and caller-mailbox preservation
/// across the request/reply trap. Real `exit(Target, kill)` callers preserve
/// legacy/default parity coverage but remain outside the selected direct
/// ProcessBIF cut, whose exact close tests inject the production signal shape.
/// Hibernated, suspended, and sensitive targets cover off-slot service and
/// OTP's diagnostic scrubbing rules. See
/// `sources/process_info_selected_transport.erl`.
static PROCESS_INFO_SELECTED_TRANSPORT_BEAM: &[u8] =
    include_bytes!("../fixtures/process_info_selected_transport.beam");

/// A receive-parked real-BEAM `ports/0` caller for selected direct-port
/// term-build success and post-build arm-refusal settlement. See
/// `sources/selected_port_build_retirement.erl`.
static SELECTED_PORT_BUILD_RETIREMENT_BEAM: &[u8] =
    include_bytes!("../fixtures/selected_port_build_retirement.beam");

/// Socket address validation and descriptor origin/lifetime differential probe.
/// Both CLI engines execute this same compiled escript body.
static DREAM_SOCKET_SOCKADDR_CTYPE_PROBE_BEAM: &[u8] =
    include_bytes!("../fixtures/dream_socket_sockaddr_ctype_probe.beam");

/// Scalar socket-option codecs, kernel results, and rejection-shape oracle.
static DREAM_SOCKET_OPTION_TABLE_PROBE_BEAM: &[u8] =
    include_bytes!("../fixtures/dream_socket_option_table_probe.beam");

/// Classic socket-option live reads, raw encoding, and error-prefix oracle.
static DREAM_INET_SOCKET_OPTS_PROBE_BEAM: &[u8] =
    include_bytes!("../fixtures/dream_inet_socket_opts_probe.beam");

/// Structured IP socket-option codecs and kernel-result oracle.
static DREAM_SOCKET_IP_STRUCTURED_OPTS_PROBE_BEAM: &[u8] =
    include_bytes!("../fixtures/dream_socket_ip_structured_opts_probe.beam");

/// Complete selected lexical counters MagicRef fixture. It covers every public
/// counters MFA, exact error metadata, a forced once-terminal retry, and a
/// payload-bearing reference crossing scheduler homes. `add/3` and `sub/3`
/// wrap at 64 bits, while `put/3` accepts only signed 64-bit values. See
/// `sources/selected_counters_magic_ref.erl`.
static SELECTED_COUNTERS_MAGIC_REF_BEAM: &[u8] =
    include_bytes!("../fixtures/selected_counters_magic_ref.beam");

/// `soft_purge` / `check_process_code` live-frame correctness oracle
/// (ADR 0016): a worker parked with a live frame in the old
/// instance of a module across a hot reload must keep `code:soft_purge/1` from
/// succeeding (`false`); once the worker exits, soft_purge succeeds (`true`).
/// This models a Phoenix rolling reload. Driven by
/// `dreamvm-sched/tests/purge_live_frame_oracle.rs`, which stages the two
/// generations.
static PURGE_LIVE_FRAME_BEAM: &[u8] = include_bytes!("../fixtures/purge_live_frame.beam");
static RAISE_RERAISE_TEST_BEAM: &[u8] = include_bytes!("../fixtures/raise_reraise_test.beam");
/// try/after re-raise class preservation: the 2-arg `raise` instruction must
/// keep the in-flight exception's class through an `after` block that clobbers
/// X[0]. See `sources/try_after_reraise_class.erl`.
static TRY_AFTER_RERAISE_CLASS_BEAM: &[u8] =
    include_bytes!("../fixtures/try_after_reraise_class.beam");

/// max_heap_size flag: set max_heap_size; allocate beyond it; assert kill.
/// OTP `bif.c::process_flag_2` am_max_heap_size arm; `erl_gc.c` kill path.
static MAX_HEAP_SIZE_FLAG_BEAM: &[u8] = include_bytes!("../fixtures/max_heap_size_flag.beam");

/// `max_heap_size` monitor regression: monitor a process killed
/// by max_heap_size enforcement; assert DOWN reason = `killed`.
/// OTP `erl_gc.c:1177` `erts_set_self_exiting(c_p, am_killed)`; gc_SUITE:202.
static MAX_HEAP_SIZE_MONITOR_DOWN_BEAM: &[u8] =
    include_bytes!("../fixtures/max_heap_size_monitor_down.beam");

/// An on-heap mailbox contributes to `max_heap_size`, so the flood is killed.
/// OTP `erl_gc.c:616-625` (msgq fold) + `:1174-1177` (kill, reason `killed`).
static MAX_HEAP_SIZE_MAILBOX_FLOOD_BEAM: &[u8] =
    include_bytes!("../fixtures/max_heap_size_mailbox_flood.beam");

/// An off-heap mailbox does not contribute to `max_heap_size`, so the
/// same flood survives. OTP `erl_message.c:667-686` (off-heap, never folded).
static MAX_HEAP_SIZE_OFFHEAP_MAILBOX_BEAM: &[u8] =
    include_bytes!("../fixtures/max_heap_size_offheap_mailbox.beam");

/// Additive max_message_queue_len cap. Cap armed -> consumer dies with
/// `{message_queue_overflow, N}`; cap off -> drains in FIFO order (== C BEAM).
static MAILBOX_CAP_OVERFLOW_BEAM: &[u8] = include_bytes!("../fixtures/mailbox_cap_overflow.beam");

/// With the cap armed but mailbox kept under it, FIFO and selective-receive
/// semantics are untouched (the cap is a kill backstop, not a mailbox mutation).
static MAILBOX_CAP_FIFO_INTACT_BEAM: &[u8] =
    include_bytes!("../fixtures/mailbox_cap_fifo_intact.beam");

// Trace hooks: emit_return_to, emit_send, emit_recv, emit_spawn, emit_exit, emit_gc.
static TRACE_EVENTS_BEAM: &[u8] = include_bytes!("../fixtures/trace_events.beam");

// `erlang:trace_pattern/3` wildcard match-count differential: a module wildcard
// pattern returns the number of functions matched (exported for `global`, all
// for `[local]` / `[call_count]`), not a constant 1. Driven by
// trace_pattern_count_oracle.rs (full-boot harness, fixture traces itself).
static TRACE_PATTERN_COUNT_BEAM: &[u8] = include_bytes!("../fixtures/trace_pattern_count.beam");

// Trace match-spec evaluation (guard gating, return_trace, message).
static TRACE_MATCHSPEC_BEAM: &[u8] = include_bytes!("../fixtures/trace_matchspec.beam");

// Trace-event completeness, including process sub-events
// (register/unregister/link/unlink), the `{trace_ts, ...}` timestamp 5-tuple,
// and the scheduler `running` in/out events.
static TRACE_O2_EVENTS_BEAM: &[u8] = include_bytes!("../fixtures/trace_o2_events.beam");

// Built-in process-tracer self-delivery semantics: installing self as tracer
// succeeds but suppresses delivery, while a distinct tracer still receives
// the forced collection's start/end pair.
static TRACE_SELF_GC_BEAM: &[u8] = include_bytes!("../fixtures/trace_self_gc.beam");

// set_on_link / set_on_first_link trace-flag inheritance: a SOL/SOL1-traced
// linker links to two parked targets; each target inherits the linker's procs
// flag + tracer at link time and emits its own register/unregister procs pair
// (SOL1 -> only the first target). Driven by the SOS/SOL inheritance oracle.
static TRACE_SOL_EVENTS_BEAM: &[u8] = include_bytes!("../fixtures/trace_sol_events.beam");

// set_on_spawn / set_on_first_spawn trace-flag inheritance: a SOS/SOS1-traced
// parent spawns two children; each inherits the parent's procs flag + tracer at
// spawn and emits its own register/unregister procs pair (SOS1 -> only the
// first child). Driven by the SOS/SOL inheritance oracle.
static TRACE_SOS_EVENTS_BEAM: &[u8] = include_bytes!("../fixtures/trace_sos_events.beam");

// spawn_link parent-side procs events: a `[procs]`-traced parent does a linked
// spawn in both the MFA form (spawn_link/3) and the fun form (spawn_link/1).
// Each emits a parent-side `spawn` + `link` pair; the fun-form spawn MFA is
// `{erlang, apply, [Fun, []]}`. Driven by the spawn_link trace oracle.
static TRACE_SPAWN_LINK_EVENTS_BEAM: &[u8] =
    include_bytes!("../fixtures/trace_spawn_link_events.beam");

// seq_trace event surface: a single process with an active token + send/receive/
// print flags self-sends, receives, and prints, so the node-global system seq
// tracer collects the `{seq_trace, Label, {send|receive|print, ...}}` events.
// Driven by the `seq_trace_send_recv` scenario in the trace differential oracle.
static SEQ_TRACE_EVENTS_BEAM: &[u8] = include_bytes!("../fixtures/seq_trace_events.beam");

// ---------------------------------------------------------------------------
// gen_event lifecycle
//
// Exercises the full gen_event lifecycle: start, add_handler, which_handlers,
// notify, sync_notify, call, swap_handler, delete_handler, stop.
// Source: sources/gen_event_probe.erl.
// Compiled against OTP 29.0.5 (mise-pinned).
// ---------------------------------------------------------------------------
static GEN_EVENT_PROBE_BEAM: &[u8] = include_bytes!("../fixtures/gen_event_probe.beam");

// Stock counterpart for the public Rust-authored gen_event handler example.
static NATIVE_EVENT_HANDLER_BEAM: &[u8] = include_bytes!("../fixtures/native_event_handler.beam");

// ---------------------------------------------------------------------------
// gen_event supervised-handler crash semantics.
// Checks that add_sup_handler delivers {gen_event_EXIT, Handler, Reason} on handler
// crash, handler-crash isolation (a sibling plain handler survives + the
// manager stays alive), and the remove_handler return form.
// Source: sources/ge_sup_driver.erl. Compiled against OTP 29.0.5 (mise-pinned).
// ---------------------------------------------------------------------------
static GE_SUP_DRIVER_BEAM: &[u8] = include_bytes!("../fixtures/ge_sup_driver.beam");

// ---------------------------------------------------------------------------
// os_mon application and LiveDashboard callback probe.
//
// Checks that application:ensure_all_started(os_mon) succeeds without C ports
// and that Phoenix LiveDashboard's os_mon_callback/0 MFA sequence
// (cpu_sup:util/1, disksup:get_disk_data/0, cpu_sup:avg1..15/0, nprocs/0,
// memsup:get_system_memory_data/0) returns the expected data shapes through the
// registered native services. It also checks public/direct cache identity and
// per-caller CPU monitor cleanup.
//
// Used by crates/dreamvm/tests/os_mon_callback_probe.rs.
// Source: sources/os_mon_callback_probe.erl.
// Compiled against OTP 29.0.5 (mise-pinned).
// ---------------------------------------------------------------------------
static OS_MON_CALLBACK_PROBE_BEAM: &[u8] = include_bytes!("../fixtures/os_mon_callback_probe.beam");

// ---------------------------------------------------------------------------
// dets lifecycle
//
// Exercises the minimal dets path on DREAM:
//   open_file -> insert -> lookup -> close
//
// Used by crates/dreamvm/tests/dets_probe.rs.
// Source: sources/dets_probe.erl.
// Compiled against OTP 29.0.5 (mise-pinned).
// ---------------------------------------------------------------------------
static DBG_TRACE_SMOKE_BEAM: &[u8] = include_bytes!("../fixtures/dbg_trace_smoke.beam");
// :dbg empty-match-spec (`dbg:tpl(M, F, [])`) call-trace smoke. Drives the
// EMPTY match-spec `[]` path -- which OTP treats as the unconditional
// `[{'_', [], []}]` shortway -- through the real trace BIFs from bytecode.
// Source: sources/dbg_tpl_empty_ms.erl. Compiled against OTP 29.0.5.
static DBG_TPL_EMPTY_MS_BEAM: &[u8] = include_bytes!("../fixtures/dbg_tpl_empty_ms.beam");
// Selected lexical call matcher and trace-before-body ordering differential.
// Sources: sources/selected_call_trace{,_peer}.erl. Compiled against OTP 29.0.5.
static SELECTED_CALL_TRACE_BEAM: &[u8] = include_bytes!("../fixtures/selected_call_trace.beam");
static SELECTED_CALL_TRACE_PEER_BEAM: &[u8] =
    include_bytes!("../fixtures/selected_call_trace_peer.beam");
// Selected exception-from ordering across caught handlers and owner exit.
// Source: sources/selected_exception_trace.erl. Compiled against OTP 29.0.5.
static SELECTED_EXCEPTION_TRACE_BEAM: &[u8] =
    include_bytes!("../fixtures/selected_exception_trace.beam");
static TRACE_PORT_LIFECYCLE_BEAM: &[u8] = include_bytes!("../fixtures/trace_port_lifecycle.beam");
static TRACE_SESSION_SMOKE_BEAM: &[u8] = include_bytes!("../fixtures/trace_session_smoke.beam");
static TRACE_INFO_READBACK_BEAM: &[u8] = include_bytes!("../fixtures/trace_info_readback.beam");
static TPL_TAIL_CALL_BEAM: &[u8] = include_bytes!("../fixtures/tpl_tail_call.beam");
// Ordinary signal boundaries compiled against the pinned OTP.
static SIGNAL_DRAIN_SITES_BEAM: &[u8] = include_bytes!("../fixtures/signal_drain_sites.beam");
// Ordinary execution roots retained across explicit GC, compiled with pinned OTP.
static OBSERVED_GC_BEAM: &[u8] = include_bytes!("../fixtures/observed_gc.beam");
static ASYNC_BIF_TRAP_BEAM: &[u8] = include_bytes!("../fixtures/async_bif_trap.beam");
static PENDING_TRAP_RESUME_BEAM: &[u8] = include_bytes!("../fixtures/pending_trap_resume.beam");
static TPL_WHITELIST_BEAM: &[u8] = include_bytes!("../fixtures/tpl_whitelist.beam");
static TPL_BARE_LOCAL_BEAM: &[u8] = include_bytes!("../fixtures/tpl_bare_local.beam");
static TPL_XMOD_DRIVER_BEAM: &[u8] = include_bytes!("../fixtures/tpl_xmod_driver.beam");
static TPL_XMOD_CALLEE_BEAM: &[u8] = include_bytes!("../fixtures/tpl_xmod_callee.beam");
static DETS_PROBE_BEAM: &[u8] = include_bytes!("../fixtures/dets_probe.beam");

// ---------------------------------------------------------------------------
// ct_util startup
//
// Exercises the ct_util:start/1 path, including os:timestamp/0,
// init:script_id/0, code:objfile_extension/0, and io:format/3 with a prim_file
// descriptor. The probe calls ct_util:start/1 with a
// tmp log dir, waits for the ct_util_server to become registered, then stops
// cleanly via ct_util:stop/1.
//
// Used by crates/dreamvm/tests/ct_util_probe.rs.
// Source: sources/ct_util_probe.erl.
// Compiled against OTP 29.0.5 (mise-pinned).
// ---------------------------------------------------------------------------
static CT_UTIL_PROBE_BEAM: &[u8] = include_bytes!("../fixtures/ct_util_probe.beam");
static TRIVIAL_SUITE_BEAM: &[u8] = include_bytes!("../fixtures/trivial_SUITE.beam");
// Common Test deep-surface suite: exercises groups, an explicit `{skip,_}`
// return, `ct:fail/1`, `ct:comment/1`, init/end callback ordering (asserted
// in-band), `ct:get_config`, and `ct:pal`/`ct:log`. OTP 29.0.5 oracle:
// `ct:run_test/1 -> {5,2,{1,0}}` (5 ok, 2 failed, 1 user-skip of 8 cases).
// Source: sources/deep_SUITE.erl + the deep_SUITE.cfg require-config file.
static DEEP_SUITE_BEAM: &[u8] = include_bytes!("../fixtures/deep_SUITE.beam");
static DEEP_SUITE_CFG: &[u8] = include_bytes!("../fixtures/deep_SUITE.cfg");
// Common Test timetrap suite: one in-budget case + one that exceeds a 2s
// timetrap. The over-budget case must be killed by the parked timetrap
// watchdog and counted Failed. OTP 29.0.5
// oracle: `ct:run_test/1 -> {1,1,{0,0}}`. Source: sources/timetrap_SUITE.erl.
static TIMETRAP_SUITE_BEAM: &[u8] = include_bytes!("../fixtures/timetrap_SUITE.beam");
// Common Test framework-feature suites (ct/eunit differential sweep).
// `hooks_SUITE` exercises the full ct_hooks (CTH) callback sequence via a
// `{ct_hooks, [ct_hooks_cth]}` in suite/0; the 23-callback order + the
// `{2,1,{0,0}}` result tuple are the OTP 29.0.5 oracle. `groups_SUITE`
// exercises nested groups, a `[parallel]` inner group, and
// `{save_config,_}`/`saved_config` threading (oracle `{7,0,{0,0}}`).
// `skip_split_SUITE` exercises the UserSkip-vs-AutoSkip split in the
// `{Ok,Failed,{UserSkip,AutoSkip}}` tuple: init_per_group crash -> auto_skip,
// init_per_group `{skip,_}` -> user_skip (oracle `{1,0,{1,1}}`).
static HOOKS_SUITE_BEAM: &[u8] = include_bytes!("../fixtures/hooks_SUITE.beam");
static CT_HOOKS_CTH_BEAM: &[u8] = include_bytes!("../fixtures/ct_hooks_cth.beam");
static GROUPS_SUITE_BEAM: &[u8] = include_bytes!("../fixtures/groups_SUITE.beam");
static SKIP_SPLIT_SUITE_BEAM: &[u8] = include_bytes!("../fixtures/skip_split_SUITE.beam");
// Common Test comprehensive discovery suite: covers all/0, suite/0, groups/0,
// init/end_per_{suite,group,testcase}, require'd config, ct:pal/ct:log,
// ct:comment, ct:fail, erlang:error crash, explicit {skip,_} return, a two-case
// group, and a per-testcase timetrap override + over-budget case. OTP 29.0.5
// oracle: `ct:run_test/1 -> {5,3,{1,0}}` (5 ok, 3 failed, 1 user-skip of 9
// cases, exit 1). Source: sources/discovery_SUITE.erl + discovery_SUITE.cfg.
static DISCOVERY_SUITE_BEAM: &[u8] = include_bytes!("../fixtures/discovery_SUITE.beam");
static DISCOVERY_SUITE_CFG: &[u8] = include_bytes!("../fixtures/discovery_SUITE.cfg");
// eunit framework-feature driver: runs eunit:test/2 over generators + setup/
// foreach fixtures and self-asserts the ok|error result contract plus the
// ?assert* macro failure-term shapes ({assertEqual,[...]}, {assert,[...]},
// {assertMatch,[...]}, {assertException,[...]}) against the OTP 29.0.5 oracle.
static EUNIT_FRAMEWORK_DRIVER_BEAM: &[u8] =
    include_bytes!("../fixtures/eunit_framework_driver.beam");

// ---------------------------------------------------------------------------
// inets boot and httpd round trip
//
// Exercises the inets application boot chain through DREAM:
//   application:start(inets) -> inets:start(httpd, Config) ->
//   httpd:info(Pid, [port]) -> httpc:request(Url) -> 200 ->
//   application:stop(inets)
//
// Used by crates/dreamvm/tests/inets_probe.rs.
// Source: sources/inets_probe.erl.
// Compiled against OTP 29.0.5 (mise-pinned).
// ---------------------------------------------------------------------------
static INETS_PROBE_BEAM: &[u8] = include_bytes!("../fixtures/inets_probe.beam");

// ---------------------------------------------------------------------------
// inets_with_active_check: active-mode delivery within the inets boot context.
// Starts inets+httpd then does a direct TCP active-mode round-trip (not httpc).
// Source: sources/inets_with_active_check.erl.
// ---------------------------------------------------------------------------
static INETS_WITH_ACTIVE_CHECK_BEAM: &[u8] =
    include_bytes!("../fixtures/inets_with_active_check.beam");

// ---------------------------------------------------------------------------
// httpc_surface: deep differential probe of the httpc HTTP client. Drives
// httpc:request through GET/POST/HEAD/DELETE, the result-tuple shape, body_format
// string/binary, full_result, the async {sync,false} form, content-length +
// chunked bodies, the 404 body, and the connection-refused error shape -- all
// against a hand-rolled in-process gen_tcp HTTP/1.1 responder. Every assertion
// matches C BEAM on OTP 29.0.5.
// Source: sources/httpc_surface.erl.
// ---------------------------------------------------------------------------
static HTTPC_SURFACE_BEAM: &[u8] = include_bytes!("../fixtures/httpc_surface.beam");

// ---------------------------------------------------------------------------
// Additional httpc HTTP client differential cases. Layers
// on top of httpc_surface: autoredirect (301/302/303/307/308 method+body
// rules, autoredirect=false, the no-error redirect cap), the cookie store +
// resend, the {stream,self} and {stream,{self,once}} async message shapes,
// async cancel_request, keep-alive connection reuse, named profiles,
// get_options defaults, and gzip-is-not-decompressed. Every assertion matches
// C BEAM (OTP 29.0.5 / inets-9.7). Source: sources/httpc_client_deep.erl.
// ---------------------------------------------------------------------------
static HTTPC_CLIENT_DEEP_BEAM: &[u8] = include_bytes!("../fixtures/httpc_client_deep.beam");

// ---------------------------------------------------------------------------
// httpd_serve_probe: differential probe of the inets `httpd` HTTP SERVER.
// Boots httpd on a loopback port serving a hermetic tempdir, then drives raw
// gen_tcp HTTP/1.1 requests (GET file/200, missing/404, HEAD, dir/403) at its
// own server and writes the normalized response bytes. Run on DREAM and C BEAM
// from the same fixture; the byte streams are compared.
// Used by crates/dreamvm/tests/httpd_serve_diff.rs.
// Source: sources/httpd_serve_probe.erl.
// ---------------------------------------------------------------------------
static HTTPD_SERVE_PROBE_BEAM: &[u8] = include_bytes!("../fixtures/httpd_serve_probe.beam");

// ---------------------------------------------------------------------------
// httpd_https_probe: differential probe of the inets `httpd` HTTP SERVER over
// HTTPS (the `{socket_type, {essl, SslOpts}}` config). Boots httpd on a loopback
// TLS socket with a self-signed cert/key, then drives raw `ssl:connect`
// HTTP/1.1 requests (static GET/200, mod_esi dynamic, missing/404, keep-alive
// over one TLS session, large ~40KiB response) at its own server and writes the
// normalized response bytes. This exercises the TLS-over-httpd integration:
// ssl:listen/transport_accept/handshake/controlling_process/setopts/recv/send/
// close plus the in-VM SSL client. Run on DREAM and C BEAM from the same
// fixture; the byte streams are compared.
// httpd_https_esi is the mod_esi callback module the /esi scenario dispatches to.
// Used by crates/dreamvm/tests/httpd_https_diff.rs.
// Source: sources/httpd_https_probe.erl + sources/httpd_https_esi.erl.
// ---------------------------------------------------------------------------
static HTTPD_HTTPS_PROBE_BEAM: &[u8] = include_bytes!("../fixtures/httpd_https_probe.beam");
static HTTPD_HTTPS_ESI_BEAM: &[u8] = include_bytes!("../fixtures/httpd_https_esi.beam");

// ---------------------------------------------------------------------------
// httpd_modchain_probe: differential probe of the inets `httpd` request
// pipeline. Boots httpd with the full mod chain (mod_alias / mod_esi /
// mod_auth / mod_range / mod_responsecontrol / mod_get / mod_head) and drives
// raw gen_tcp HTTP/1.1 requests exercising each: URL rewrite, dynamic Erlang
// handlers (chunked + status override + crash->500), Range->206, conditional
// GET->304, and Basic-auth (401/200/401). Run on DREAM and C BEAM from the
// same fixture; the normalized byte streams are compared.
// httpd_esi_callbacks is the ESI callback module mod_esi dispatches to.
// Used by crates/dreamvm/tests/httpd_modchain_diff.rs.
// Sources: sources/httpd_modchain_probe.erl, sources/httpd_esi_callbacks.erl.
// ---------------------------------------------------------------------------
static HTTPD_MODCHAIN_PROBE_BEAM: &[u8] = include_bytes!("../fixtures/httpd_modchain_probe.beam");
static HTTPD_ESI_CALLBACKS_BEAM: &[u8] = include_bytes!("../fixtures/httpd_esi_callbacks.beam");

// ---------------------------------------------------------------------------
// httpd_cgi_probe: differential probe of inets `mod_cgi`. Boots httpd with a
// `{script_alias, {"/cgi-bin/", Dir}}` and mod_cgi in the chain, seeds an
// on-disk executable `/bin/sh` CGI script, and drives raw gen_tcp HTTP
// requests: GET (CGI env-var passing), POST (entity body on the script's
// stdin), a `Status:` CGI header -> HTTP 201, and HEAD. The script is exec'd
// via `open_port({spawn, Script}, [binary, stream, {cd, Dir}, {env, Env}])`.
// Run on DREAM and C BEAM from the same fixture; the normalized
// byte-streams are diffed. Used by crates/dreamvm/tests/httpd_cgi_diff.rs.
// Source: sources/httpd_cgi_probe.erl.
// ---------------------------------------------------------------------------
static HTTPD_CGI_PROBE_BEAM: &[u8] = include_bytes!("../fixtures/httpd_cgi_probe.beam");

// ---------------------------------------------------------------------------
// tcp_active_once_probe: isolated active-mode socket delivery probe.
// Tests: listen + spawn-writer + connect + {active, once} + receive {tcp,...}.
// Source: sources/tcp_active_once_probe.erl.
// ---------------------------------------------------------------------------
static TCP_ACTIVE_ONCE_PROBE_BEAM: &[u8] = include_bytes!("../fixtures/tcp_active_once_probe.beam");

// ---------------------------------------------------------------------------
// tcp_active_idle_park_liveness: active-mode delivery when the owner genuinely
// parks idle. The peer delays ~800 ms before sending, so the owner (armed
// {active, once} and blocked in receive) drains the run queue and the
// scheduler parks idle. Pins the active-mode reader-waker seam under the real
// `Scheduler::run_entry` loop -- the idle path that exposed the TLS-acceptor
// liveness bug, which `BootExecutor`'s has_trap_waiting re-poll masks.
// Source: sources/tcp_active_idle_park_liveness.erl.
// ---------------------------------------------------------------------------
static TCP_ACTIVE_IDLE_PARK_LIVENESS_BEAM: &[u8] =
    include_bytes!("../fixtures/tcp_active_idle_park_liveness.beam");

// ---------------------------------------------------------------------------
// tcp_active_controlling_process_probe: controlling_process + active-mode.
// Tests the acceptor -> handler ownership transfer + {active, once} path.
// Source: sources/tcp_active_controlling_process_probe.erl.
// ---------------------------------------------------------------------------
static TCP_ACTIVE_CONTROLLING_PROCESS_PROBE_BEAM: &[u8] =
    include_bytes!("../fixtures/tcp_active_controlling_process_probe.beam");

// ---------------------------------------------------------------------------
// tcp_client_active_probe: connect/4 + send + {active, once} + receive.
// Mirrors the httpc_handler scenario in inets step 4.
// Source: sources/tcp_client_active_probe.erl.
// ---------------------------------------------------------------------------
static TCP_CLIENT_ACTIVE_PROBE_BEAM: &[u8] =
    include_bytes!("../fixtures/tcp_client_active_probe.beam");

// ---------------------------------------------------------------------------
// ranch_acceptor_model_echo: ranch 2.2.0's TCP acceptor model over gen_tcp.
// Acceptor proc accepts + controlling_process handoff to a spawned protocol
// proc; the protocol proc runs a passive recv/send echo loop; a client does a
// full round-trip. Pins the gen_tcp / inet BIF surface ranch's acceptor pool
// exercises (the real ranch 2.2.0 lib runs green on DREAM end-to-end). Source:
// sources/ranch_acceptor_model_echo.erl.
// ---------------------------------------------------------------------------
static RANCH_ACCEPTOR_MODEL_ECHO_BEAM: &[u8] =
    include_bytes!("../fixtures/ranch_acceptor_model_echo.beam");

// ---------------------------------------------------------------------------
// sources/tls_acceptor_failed_handshake_liveness.erl.
// ---------------------------------------------------------------------------
static TLS_ACCEPTOR_FAILED_HANDSHAKE_LIVENESS_BEAM: &[u8] =
    include_bytes!("../fixtures/tls_acceptor_failed_handshake_liveness.beam");

// ---------------------------------------------------------------------------
// tcp_active_wait_infinity_probe: tests {active, once} with 'after infinity'.
// Mirrors the gen_server loop's 'after infinity' receive path.
// Source: sources/tcp_active_wait_infinity_probe.erl.
// ---------------------------------------------------------------------------
static TCP_ACTIVE_WAIT_INFINITY_PROBE_BEAM: &[u8] =
    include_bytes!("../fixtures/tcp_active_wait_infinity_probe.beam");

// ---------------------------------------------------------------------------
// tcp_two_active_sockets_probe: two simultaneous active-mode sockets.
// Tests the httpc_handler (client) + httpd_request_handler (server) scenario.
// Source: sources/tcp_two_active_sockets_probe.erl.
// ---------------------------------------------------------------------------
static TCP_TWO_ACTIVE_SOCKETS_PROBE_BEAM: &[u8] =
    include_bytes!("../fixtures/tcp_two_active_sockets_probe.beam");

// ---------------------------------------------------------------------------
// tcp_active_with_trap_waiting: active-mode delivery with a TrapWaiting bg process.
// Tests that socket delivery still works when another process is TrapWaiting.
// Source: sources/tcp_active_with_trap_waiting.erl.
// ---------------------------------------------------------------------------
static TCP_ACTIVE_WITH_TRAP_WAITING_BEAM: &[u8] =
    include_bytes!("../fixtures/tcp_active_with_trap_waiting.beam");

// ---------------------------------------------------------------------------
// #80 logger_olp probe: exercises the BIF primitives logger_olp's overload
// detection depends on (process_info mql, monotonic_time, persistent_term
// mode storage, process_flag priority/message_queue_data).
// Compiled from sources/logger_olp_probe.erl against OTP 29.0.5.
// ---------------------------------------------------------------------------
static LOGGER_OLP_PROBE_BEAM: &[u8] = include_bytes!("../fixtures/logger_olp_probe.beam");

// ---------------------------------------------------------------------------
// HO BIF differential oracle fixture (ADR 0008).
//
// Each exported function calls one higher-order BIF (lists:map/2,
// lists:foldl/3, lists:foldr/3, lists:filter/2, lists:foreach/2,
// lists:filtermap/2, lists:all/2, lists:any/2, maps:map/2, maps:filter/2,
// maps:fold/3) with a concrete fun and returns the OTP-canonical result.
//
// Requires otp/lists.beam and otp/maps.beam to be preloaded.
//
// OTP version: 29.0.5.
// Source: sources/ho_bif_oracle.erl.
// ---------------------------------------------------------------------------
static HO_BIF_ORACLE_BEAM: &[u8] = include_bytes!("../fixtures/ho_bif_oracle.beam");

// Broad higher-order BIF differential fixture (ADR 0008). Companion to
// ho_bif_oracle: comprehensively covers the fun-driven lists/maps surface plus
// the stress behaviours where native HO BIFs most easily diverge from C BEAM --
// a fun that raises (exact class+reason propagation), a fun that returns the
// wrong shape (OTP-transformed reasons), the empty case, a large collection
// (forces preemption / yield mid-fold via trap/resume), and ordering
// (foldl/foldr, sort/usort stability, mapfoldl/r). Requires otp/lists.beam and
// otp/maps.beam preloaded. Source: sources/ho_bif_oracle_ext.erl. OTP 29.0.5.
static HO_BIF_ORACLE_EXT_BEAM: &[u8] = include_bytes!("../fixtures/ho_bif_oracle_ext.beam");

// Exact closure fixture for every `ho_only` row in
// dreamvm-bif-lists/tests/oracles/lists_oracle.toml. The test-harness replay
// dispatches each export through the scheduler and applies the shared exact
// value/exception assertion. Source: sources/lists_ho_oracle.erl. OTP 29.0.5.
static LISTS_HO_ORACLE_BEAM: &[u8] = include_bytes!("../fixtures/lists_ho_oracle.beam");

// Real-bytecode selected erlang:list_to_tuple/1 result and failure oracle.
// Source: sources/list_to_tuple_selected.erl. OTP 29.0.5.
static LIST_TO_TUPLE_SELECTED_BEAM: &[u8] =
    include_bytes!("../fixtures/list_to_tuple_selected.beam");

// Actual shutdown hook completion and reduction-budget exhaustion entries.
// Source: sources/shutdown_drain_hooks.erl. OTP 29.0.5.
static SHUTDOWN_DRAIN_HOOKS_BEAM: &[u8] = include_bytes!("../fixtures/shutdown_drain_hooks.beam");

// Public init subscription used by independent-VM startup gate tests.
// Source: sources/init_started_gate.erl. OTP 29.0.5.
static INIT_STARTED_GATE_BEAM: &[u8] = include_bytes!("../fixtures/init_started_gate.beam");

// Trace-pattern validation, publication, and breakpoint-class differential.
// Source: sources/dream_trace_pattern_profile_probe.erl. OTP 29.0.5.
static DREAM_TRACE_PATTERN_PROFILE_PROBE_BEAM: &[u8] =
    include_bytes!("../fixtures/dream_trace_pattern_profile_probe.beam");

// Real custom Rustler tracer callback and association oracle.
// Source: sources/selected_custom_tracer.erl. OTP 29.0.5.
static SELECTED_CUSTOM_TRACER_BEAM: &[u8] =
    include_bytes!("../fixtures/selected_custom_tracer.beam");

// Real Rustler initialization target for the custom tracer oracle.
// Source: sources/Elixir.PortedNif.Native.erl. OTP 29.0.5.
static SELECTED_CUSTOM_TRACER_NATIVE_BEAM: &[u8] =
    include_bytes!("../fixtures/Elixir.PortedNif.Native.beam");

// Selected persistent-term bounded Hybrid detach and table round-trip oracle.
// Source: sources/selected_persistent_term_hybrid_detach.erl. OTP 29.0.5.
static SELECTED_PERSISTENT_TERM_HYBRID_DETACH_BEAM: &[u8] =
    include_bytes!("../fixtures/selected_persistent_term_hybrid_detach.beam");

// Selected process-local garbage-collection settlement and continuation
// oracle. Source: sources/selected_self_gc_settlement.erl. OTP 29.0.5.
static SELECTED_SELF_GC_SETTLEMENT_BEAM: &[u8] =
    include_bytes!("../fixtures/selected_self_gc_settlement.beam");

// Selected erlang:yield/0 ordinary/deferred-tail settlement and scheduler
// boundary oracle. Source: sources/selected_yield_settlement.erl. OTP 29.0.5.
static SELECTED_YIELD_SETTLEMENT_BEAM: &[u8] =
    include_bytes!("../fixtures/selected_yield_settlement.beam");

// Real selected inbox GC and timer authority fixture. Source:
// sources/selected_inbox_timer_authority.erl. OTP 29.0.5.
static SELECTED_INBOX_TIMER_AUTHORITY_BEAM: &[u8] =
    include_bytes!("../fixtures/selected_inbox_timer_authority.beam");

// Selected receive-candidate source-stability oracle. Source:
// sources/selected_receive_candidate_source_stability.erl. OTP 29.0.5.
static SELECTED_RECEIVE_CANDIDATE_SOURCE_STABILITY_BEAM: &[u8] =
    include_bytes!("../fixtures/selected_receive_candidate_source_stability.beam");
// Selected lexical process-BIF oracle for exact name-registry identity results
// and current-generation export visibility. Source:
// sources/selected_name_export_observation.erl. OTP 29.0.5.
static SELECTED_NAME_EXPORT_OBSERVATION_BEAM: &[u8] =
    include_bytes!("../fixtures/selected_name_export_observation.beam");

// Preemption and park-survival coverage for yieldable native higher-order BIFs.
// Source: sources/ho_bif_preempt.erl. OTP version: 29.0.5.
static HO_BIF_PREEMPT_BEAM: &[u8] = include_bytes!("../fixtures/ho_bif_preempt.beam");

// Size-proportional BIF reduction-cost differential probe.
// Source: sources/bif_reduction_cost.erl. OTP version: 29.0.5.
static BIF_REDUCTION_COST_BEAM: &[u8] = include_bytes!("../fixtures/bif_reduction_cost.beam");

/// system_monitor large_heap hook: set threshold, grow heap, assert monitor msg.
/// OTP `erl_gc.c:884-888` + `erl_trace.c::monitor_large_heap_session`.
static SYSTEM_MONITOR_LARGE_HEAP_BEAM: &[u8] =
    include_bytes!("../fixtures/system_monitor_large_heap.beam");

/// system_monitor long_gc hook: set 0ms threshold, run GC, assert monitor msg.
/// OTP `erl_gc.c:873-882` + `erl_trace.c::monitor_long_gc_session`.
static SYSTEM_MONITOR_LONG_GC_BEAM: &[u8] =
    include_bytes!("../fixtures/system_monitor_long_gc.beam");

/// system_monitor long_schedule hook: set 0ms threshold, busy-loop, assert msg.
/// OTP `beam_common.c:347` `check_monitor_long_schedule`.
static SYSTEM_MONITOR_LONG_SCHEDULE_BEAM: &[u8] =
    include_bytes!("../fixtures/system_monitor_long_schedule.beam");

/// Public system-task wrapper liveness over every visible local process.
/// Source: sources/system_task_liveness.erl.
static SYSTEM_TASK_LIVENESS_BEAM: &[u8] = include_bytes!("../fixtures/system_task_liveness.beam");

/// system_monitor long_message_queue hook (OTP 29): set {Off,On} watermarks,
/// flood + drain a victim's mailbox, assert the edge-triggered {true, false}
/// pair. OTP `erl_proc_sig_queue.h:1979-1993` + `erl_trace.c:1865-1925`.
static SYSTEM_MONITOR_LONG_MESSAGE_QUEUE_BEAM: &[u8] =
    include_bytes!("../fixtures/system_monitor_long_message_queue.beam");

static G3_CC_ERROR_TEST_BEAM: &[u8] = include_bytes!("../fixtures/g3_cc_error_test.beam");
static G3_CC_EXCEPTION_TEST_BEAM: &[u8] = include_bytes!("../fixtures/g3_cc_exception_test.beam");
static G3_CC_UNDEF_TEST_BEAM: &[u8] = include_bytes!("../fixtures/g3_cc_undef_test.beam");

// ---------------------------------------------------------------------------
// Release-handler `sys` call-chain fixtures.
// A driver drives the relup suspend -> change_code -> resume cycle over a real
// gen_server, gen_statem, and supervisor on DREAM's interpreter, asserting the
// exact `sys:get_status/1` 5-element shape (the shape release_handler_1
// pattern-matches), the running->suspended->running SysState transition, and
// the behaviour-correct code_change routing (gen_server code_change/3 vs
// gen_statem code_change/4 vs supervisor:code_change/3).
// Compiled from sources/r2_sys_*.erl against OTP 29.0.5.
// ---------------------------------------------------------------------------
static R2_SYS_CHAIN_DRIVER_BEAM: &[u8] = include_bytes!("../fixtures/r2_sys_chain_driver.beam");
static R2_SYS_GEN_SERVER_BEAM: &[u8] = include_bytes!("../fixtures/r2_sys_gen_server.beam");
static R2_SYS_GEN_STATEM_BEAM: &[u8] = include_bytes!("../fixtures/r2_sys_gen_statem.beam");
static R2_SYS_SUPERVISOR_BEAM: &[u8] = include_bytes!("../fixtures/r2_sys_supervisor.beam");

// ---------------------------------------------------------------------------
// `sys` introspection differential: replace_state / statistics / log /
// get_state-2 / get_status-2 / no_debug over a real gen_server. Driver and
// callback module.
// Compiled from sources/sys_adv_*.erl against OTP 29.0.5.
// ---------------------------------------------------------------------------
static SYS_ADV_DRIVER_BEAM: &[u8] = include_bytes!("../fixtures/sys_adv_driver.beam");
static SYS_ADV_SRV_BEAM: &[u8] = include_bytes!("../fixtures/sys_adv_srv.beam");

// ---------------------------------------------------------------------------
// `proc_lib` differential: $ancestors / $initial_call seeding,
// initial_call/1, translate_initial_call/1 (incl. gen_server -> user module),
// the init_ack handshake, and proc_lib:format/1 on a crash report (the suspect
// VM-crash path). Source: sources/proc_lib_adv_driver.erl, OTP 29.0.5.
// ---------------------------------------------------------------------------
static PROC_LIB_ADV_DRIVER_BEAM: &[u8] = include_bytes!("../fixtures/proc_lib_adv_driver.beam");

// ---------------------------------------------------------------------------
// Additional `proc_lib` coverage: start/3 init-failure, start/4 timeout,
// set_label/get_label (self + cross-process), hibernate/3, stop/1.
// Source: sources/proc_lib_ext_driver.erl + proc_lib_ext_gs.erl, OTP 29.0.5.
// ---------------------------------------------------------------------------
static PROC_LIB_EXT_DRIVER_BEAM: &[u8] = include_bytes!("../fixtures/proc_lib_ext_driver.beam");
static PROC_LIB_EXT_GS_BEAM: &[u8] = include_bytes!("../fixtures/proc_lib_ext_gs.beam");

// ---------------------------------------------------------------------------
// gen:call/4 error-shape differential: noproc and timeout exit reasons.
// Source: sources/gen_call_error_driver.erl, OTP 29.0.5.
// ---------------------------------------------------------------------------
static GEN_CALL_ERROR_DRIVER_BEAM: &[u8] = include_bytes!("../fixtures/gen_call_error_driver.beam");

// ---------------------------------------------------------------------------
// supervisor_bridge:start_link/2 differential: bridge a non-OTP process under
// a supervisor. Source: sources/sb_bridge_cb.erl + supervisor_bridge_driver.erl,
// OTP 29.0.5.
// ---------------------------------------------------------------------------
static SB_BRIDGE_CB_BEAM: &[u8] = include_bytes!("../fixtures/sb_bridge_cb.beam");
static SUPERVISOR_BRIDGE_DRIVER_BEAM: &[u8] =
    include_bytes!("../fixtures/supervisor_bridge_driver.beam");

// ---------------------------------------------------------------------------
// End-to-end `install_release` fixtures.
//
// A two-version OTP application (`r3_relup_app`) whose supervised gen_server
// (`r3_relup_server`) is upgraded v1 -> v2 over a real `systools:make_relup`
// relup. The probe boots the app through the application_controller, then runs
// OTP's own `release_handler_1:eval_script/5` over the committed relup's
// up-script -- load_object_code + suspend + load + code_change + resume -- and
// asserts the gen_server's post-upgrade state matches C BEAM.
//
// `r3_relup_server` (v1, -vsn("1")) holds state {Count, v1}.
// `r3_relup_server_v2` has the same module name (`r3_relup_server`, -vsn("2"))
// compiled from a separate source so both versions coexist in the fixture dir
// (the mismatched-module compile pattern, like dreamvm_rolling_sentinel_v2).
// Its code_change/3 transforms {Count, v1} -> {Count, v2, {OldVsn, Extra}}.
//
// The relup + RELEASES data files live under fixtures/r3/ and are generated by
// the reproducible sources/r3_make_relup.escript.
// Compiled from sources/r3_relup_*.erl against OTP 29.0.5.
// ---------------------------------------------------------------------------
static R3_INSTALL_RELEASE_DRIVER_BEAM: &[u8] =
    include_bytes!("../fixtures/r3_install_release_driver.beam");
static R3_RELUP_SERVER_BEAM: &[u8] = include_bytes!("../fixtures/r3_relup_server.beam");
static R3_RELUP_SERVER_V2_BEAM: &[u8] = include_bytes!("../fixtures/r3_relup_server_v2.beam");
static R3_RELUP_SUP_BEAM: &[u8] = include_bytes!("../fixtures/r3_relup_sup.beam");
static R3_RELUP_APP_BEAM: &[u8] = include_bytes!("../fixtures/r3_relup_app.beam");

/// Relup restart-instruction error probe. Checks that
/// `release_handler:install_release/1` answers `{error, no_erts_upgrade_path}`
/// for an ERTS-mismatched target release, and `heart:set_cmd/1` (etc.) no
/// longer crash with `badarg` now that DREAM never runs a `heart` process.
/// Source: sources/release_restart_intercept_test.erl.
static RELEASE_RESTART_INTERCEPT_TEST_BEAM: &[u8] =
    include_bytes!("../fixtures/release_restart_intercept_test.beam");

/// systools:make_script BUILD-side driver: runs `systools:make_script/2` over a
/// `.rel` file and returns the generated `.script` term + `.boot` bytes for a
/// byte-differential against C BEAM. Source: sources/systools_make_script_driver.erl.
static SYSTOOLS_MAKE_SCRIPT_DRIVER_BEAM: &[u8] =
    include_bytes!("../fixtures/systools_make_script_driver.beam");

/// systools:make_relup BUILD-side driver: runs `systools:make_relup/4` over two
/// `.rel` files + appups and returns the generated relup term for a
/// byte-differential against C BEAM. Source: sources/systools_make_relup_driver.erl.
static SYSTOOLS_MAKE_RELUP_DRIVER_BEAM: &[u8] =
    include_bytes!("../fixtures/systools_make_relup_driver.beam");

/// v1 module for the make_relup probe (`-vsn("1")`). The relapp the relup
/// upgrades. Source: sources/systools_relup_mod.erl.
static SYSTOOLS_RELUP_MOD_BEAM: &[u8] = include_bytes!("../fixtures/systools_relup_mod.beam");

/// v2 counterpart of `systools_relup_mod` (same module name, `-vsn("2")`).
/// Compiled to a distinct stem so both versions commit; the probe writes its
/// bytes as the relapp-2 `systools_relup_mod.beam`. Source:
/// sources/systools_relup_mod_v2.erl.
static SYSTOOLS_RELUP_MOD_V2_BEAM: &[u8] = include_bytes!("../fixtures/systools_relup_mod_v2.beam");

/// Second module for the make_relup probe's richer appup: ADDED in the v2
/// upgrade + DELETED in the downgrade. Source: sources/systools_relup_extra.erl.
static SYSTOOLS_RELUP_EXTRA_BEAM: &[u8] = include_bytes!("../fixtures/systools_relup_extra.beam");

// ---------------------------------------------------------------------------
// Distributed-application placement fixtures. A minimal `{distributed, ...}`
// application and a driver check
// dreamvm_dist_ac's boot-time primary-node placement through the real
// application_controller.beam. Compiled from sources/r5_dist_app*.erl.
// ---------------------------------------------------------------------------
static R5_DIST_APP_BEAM: &[u8] = include_bytes!("../fixtures/r5_dist_app.beam");
static R5_DIST_APP_SUP_BEAM: &[u8] = include_bytes!("../fixtures/r5_dist_app_sup.beam");
static R5_DIST_APP_SERVER_BEAM: &[u8] = include_bytes!("../fixtures/r5_dist_app_server.beam");
static R5_DIST_APP_DRIVER_BEAM: &[u8] = include_bytes!("../fixtures/r5_dist_app_driver.beam");

// Outbound cross-node exit/2 / link/1 / unlink/1 2-daemon differential driver.
// Loaded on both daemons; the actor node drives the live signals against a
// target pid on the peer. Compiled from sources/dist_exit_link_drv.erl; the
// committed oracle is sources/dist_exit_link_make_oracle.escript -> C BEAM.
static DIST_EXIT_LINK_DRV_BEAM: &[u8] = include_bytes!("../fixtures/dist_exit_link_drv.beam");
// Remote monitor-establishment failure probe: observes the exact tagged
// `{Name, Node}` DOWN and whether each monitor-alias mode accepts a later send.
// Source: sources/dist_monitor_failure_probe.erl.
static DIST_MONITOR_FAILURE_PROBE_BEAM: &[u8] =
    include_bytes!("../fixtures/dist_monitor_failure_probe.beam");
// Public same-node distribution probe: connect_node(node()) and stale-
// creation external-pid monitors, followed by node/kernel/file liveness checks.
// Source: sources/self_node_routing.erl.
static SELF_NODE_ROUTING_BEAM: &[u8] = include_bytes!("../fixtures/self_node_routing.beam");

// Release artifact data generated by sources/r3_make_relup.escript.
// Not `.beam`; committed so the probe reads the systools relup and
// the RELEASES registry erly-release observes.
static R3_RELUP_DATA: &[u8] = include_bytes!("../fixtures/r3/relup");
static R3_RELEASES_DATA: &[u8] = include_bytes!("../fixtures/r3/RELEASES");

// ---------------------------------------------------------------------------
// RELEASES lifecycle fixtures
// The driver replays release_handler's set_status/3 transitions over #release{}
// records and serialises each step with release_handler:do_write_release/3 --
// OTP's own writer running unmodified on DREAM. The three RELEASES.* byte
// snapshots are the C BEAM differential oracle (generated by
// sources/r4_make_oracle.escript on pinned OTP 29.0.5, running the same
// lifecycle); the probe asserts DREAM's written bytes equal these.
// ---------------------------------------------------------------------------
static R4_RELEASES_LIFECYCLE_DRIVER_BEAM: &[u8] =
    include_bytes!("../fixtures/r4_releases_lifecycle_driver.beam");

// Oracle byte snapshots, one per RELEASES write transition. These are C BEAM
// outputs rather than `.beam` fixtures.
static R4_RELEASES_SET_UNPACKED_DATA: &[u8] =
    include_bytes!("../fixtures/r4/RELEASES.set_unpacked");
static R4_RELEASES_MAKE_PERMANENT_DATA: &[u8] =
    include_bytes!("../fixtures/r4/RELEASES.make_permanent");
static R4_RELEASES_FALLBACK_DATA: &[u8] = include_bytes!("../fixtures/r4/RELEASES.fallback");

// ---------------------------------------------------------------------------
// Supervisor restart intensity
// Exercises the exceeded-intensity path in supervisor.erl:add_restart/1.
// With intensity=2,period=5: three kills within the window exceed the limit;
// the supervisor terminates itself with reason `shutdown`.
// OTP: supervisor.erl:add_restart/1, restart/2.
// ---------------------------------------------------------------------------

static G4_MAX_RESTART_SUP_BEAM: &[u8] = include_bytes!("../fixtures/g4_max_restart_sup.beam");
static G4_MAX_RESTART_DRIVER_BEAM: &[u8] = include_bytes!("../fixtures/g4_max_restart_driver.beam");
// proc_lib:my_info_1/3-shaped self-introspection during a process's own
// termination code: `process_info(self(), [registered_name, dictionary,
// messages, ...])` must read live state, not `undefined`.
static PROC_INFO_SELF_MY_INFO_BEAM: &[u8] =
    include_bytes!("../fixtures/proc_info_self_my_info.beam");
// Restart intensity with a self-crashing child (proc_lib crash-report
// path), distinct from g4's external `exit(Pid, kill)` (which bypasses the
// crash report). Exercises `process_info(self(), ...)`-during-own-termination.
static G6_CRASH_INTENSITY_SUP_BEAM: &[u8] =
    include_bytes!("../fixtures/g6_crash_intensity_sup.beam");
static G6_SELF_CRASHER_BEAM: &[u8] = include_bytes!("../fixtures/g6_self_crasher.beam");
static G6_CRASH_INTENSITY_DRIVER_BEAM: &[u8] =
    include_bytes!("../fixtures/g6_crash_intensity_driver.beam");

// ---------------------------------------------------------------------------
// Supervisor strategy probes: one_for_all, rest_for_one, simple_one_for_one.
//
// Three strategy-specific supervisor callbacks + drivers that exercise:
//   g5_one_for_all_sup    -- two permanent workers; crash one -> both restart.
//   g5_one_for_all_driver -- drives the crash + asserts both pids changed.
//   g5_rest_for_one_sup   -- three permanent workers in order A, B, C;
//                            crash B -> B and C restart, A keeps its pid.
//   g5_rest_for_one_driver -- drives the crash + asserts selective restart.
//   g5_simple_one_for_one_sup    -- template-only; no pre-started children.
//   g5_simple_one_for_one_driver -- start_child/2 spawns workers dynamically;
//                                   crash one -> supervisor restarts it.
//
// OTP source:
//   supervisor.erl:restart/4 (one_for_all, rest_for_one, simple_one_for_one arms)
//   supervisor.erl:restart_multiple_children/3
//   supervisor.erl:split_child/2
// ---------------------------------------------------------------------------

static G5_ONE_FOR_ALL_SUP_BEAM: &[u8] = include_bytes!("../fixtures/g5_one_for_all_sup.beam");
static G5_ONE_FOR_ALL_DRIVER_BEAM: &[u8] = include_bytes!("../fixtures/g5_one_for_all_driver.beam");
static G5_REST_FOR_ONE_SUP_BEAM: &[u8] = include_bytes!("../fixtures/g5_rest_for_one_sup.beam");
static G5_REST_FOR_ONE_DRIVER_BEAM: &[u8] =
    include_bytes!("../fixtures/g5_rest_for_one_driver.beam");
static G5_SIMPLE_ONE_FOR_ONE_SUP_BEAM: &[u8] =
    include_bytes!("../fixtures/g5_simple_one_for_one_sup.beam");
static G5_SIMPLE_ONE_FOR_ONE_DRIVER_BEAM: &[u8] =
    include_bytes!("../fixtures/g5_simple_one_for_one_driver.beam");

// Additional supervisor semantics: restart-type matrix
// (transient/temporary), auto_shutdown, and introspection-API shapes.
// All four drivers are differential against OTP 29.0.5 (each returns
// `pass` only when DREAM's observable behaviour matches the OTP oracle).
static G7_EXIT_WORKER_BEAM: &[u8] = include_bytes!("../fixtures/g7_exit_worker.beam");
static G7_TRANSIENT_SUP_BEAM: &[u8] = include_bytes!("../fixtures/g7_transient_sup.beam");
static G7_TRANSIENT_DRIVER_BEAM: &[u8] = include_bytes!("../fixtures/g7_transient_driver.beam");
static G7_TEMPORARY_SUP_BEAM: &[u8] = include_bytes!("../fixtures/g7_temporary_sup.beam");
static G7_TEMPORARY_DRIVER_BEAM: &[u8] = include_bytes!("../fixtures/g7_temporary_driver.beam");
static G7_AUTO_SHUTDOWN_SUP_BEAM: &[u8] = include_bytes!("../fixtures/g7_auto_shutdown_sup.beam");
static G7_AUTO_SHUTDOWN_DRIVER_BEAM: &[u8] =
    include_bytes!("../fixtures/g7_auto_shutdown_driver.beam");
static G7_INTROSPECT_DRIVER_BEAM: &[u8] = include_bytes!("../fixtures/g7_introspect_driver.beam");
static G7_ORDER_WORKER_BEAM: &[u8] = include_bytes!("../fixtures/g7_order_worker.beam");
static G7_ORDER_SUP_BEAM: &[u8] = include_bytes!("../fixtures/g7_order_sup.beam");
static G7_BRUTAL_SUP_BEAM: &[u8] = include_bytes!("../fixtures/g7_brutal_sup.beam");
static G7_SHUTDOWN_ORDER_DRIVER_BEAM: &[u8] =
    include_bytes!("../fixtures/g7_shutdown_order_driver.beam");

// Supervision-tree graceful-shutdown probe: an `:infinity`-shutdown child that
// traps exits and is parked in `gen_tcp:accept` (a never-resolving async-I/O
// BIF trap) when the supervisor stops it. The minimal shrink of the
// ThousandIsland/Bandit `application:stop/1` hang -- an exit signal must abort
// the trap-parked blocking BIF so the child terminates and the supervisor's
// `terminate_children` (with `shutdown => infinity`, no kill fallback) returns.
static SUP_INFINITY_ACCEPT_CHILD_BEAM: &[u8] =
    include_bytes!("../fixtures/sup_infinity_accept_child.beam");
static SUP_INFINITY_ACCEPT_SUP_BEAM: &[u8] =
    include_bytes!("../fixtures/sup_infinity_accept_sup.beam");
static SUP_INFINITY_ACCEPT_DRIVER_BEAM: &[u8] =
    include_bytes!("../fixtures/sup_infinity_accept_driver.beam");

// Composed gen_server, sys, and proc_lib stress sequence. A feature-rich
// worker (gss_worker), its supervised+registered variant (gss_worker_named),
// a one_for_one supervisor (gss_sup), and the interleaved-sequence driver
// (gss_composed_driver) that self-checks every leg against OTP 29.0.5.
static GSS_WORKER_BEAM: &[u8] = include_bytes!("../fixtures/gss_worker.beam");
static GSS_WORKER_NAMED_BEAM: &[u8] = include_bytes!("../fixtures/gss_worker_named.beam");
static GSS_SUP_BEAM: &[u8] = include_bytes!("../fixtures/gss_sup.beam");
static GSS_COMPOSED_DRIVER_BEAM: &[u8] = include_bytes!("../fixtures/gss_composed_driver.beam");

// Legacy format_status/2 get_status path. A gen_server
// that exports format_status/2 but not /1, exercising the {false, true}
// branch of gen:format_status/4 -- Mod:format_status(Opt, [PDict, State]) is
// invoked and its return spliced into sys:get_status's Misc as '$status'. The
// callback scrubs a secret key to 'GONE'. gss_fs2_driver drives get_state /
// replace_state / get_status and self-checks against OTP 29.0.5.
static GSS_FS2_WORKER_BEAM: &[u8] = include_bytes!("../fixtures/gss_fs2_worker.beam");
static GSS_FS2_DRIVER_BEAM: &[u8] = include_bytes!("../fixtures/gss_fs2_driver.beam");

// ---------------------------------------------------------------------------
// OTP behaviour modules from the pinned OTP installation.
// Source: OTP 29.0.5, stdlib-8.0, kernel-11.0.1.
// These are the canonical .beam files DREAM must be compatible with.
// ---------------------------------------------------------------------------

static OTP_GEN_SERVER_BEAM: &[u8] = include_bytes!("../fixtures/otp/gen_server.beam");
static OTP_GEN_BEAM: &[u8] = include_bytes!("../fixtures/otp/gen.beam");
static OTP_GEN_EVENT_BEAM: &[u8] = include_bytes!("../fixtures/otp/gen_event.beam");
static OTP_GEN_STATEM_BEAM: &[u8] = include_bytes!("../fixtures/otp/gen_statem.beam");
static OTP_PROC_LIB_BEAM: &[u8] = include_bytes!("../fixtures/otp/proc_lib.beam");
static OTP_SUPERVISOR_BEAM: &[u8] = include_bytes!("../fixtures/otp/supervisor.beam");
static OTP_APPLICATION_BEAM: &[u8] = include_bytes!("../fixtures/otp/application.beam");
static OTP_APPLICATION_CONTROLLER_BEAM: &[u8] =
    include_bytes!("../fixtures/otp/application_controller.beam");
static OTP_CODE_BEAM: &[u8] = include_bytes!("../fixtures/otp/code.beam");
static OTP_CRYPTO_BEAM: &[u8] = include_bytes!("../fixtures/otp/crypto.beam");
static OTP_ERROR_LOGGER_BEAM: &[u8] = include_bytes!("../fixtures/otp/error_logger.beam");
static OTP_ERLANG_BEAM: &[u8] = include_bytes!("../fixtures/otp/erlang.beam");
static OTP_ERTS_INTERNAL_BEAM: &[u8] = include_bytes!("../fixtures/otp/erts_internal.beam");
static OTP_ETS_BEAM: &[u8] = include_bytes!("../fixtures/otp/ets.beam");
static OTP_LOGGER_BEAM: &[u8] = include_bytes!("../fixtures/otp/logger.beam");
static OTP_LISTS_BEAM: &[u8] = include_bytes!("../fixtures/otp/lists.beam");
static OTP_ERL_TRACER_BEAM: &[u8] = include_bytes!("../fixtures/otp/erl_tracer.beam");
static OTP_MAPS_BEAM: &[u8] = include_bytes!("../fixtures/otp/maps.beam");
// Ordered containers built on BEAM term order; the map term-ordering
// differential drives them to prove one comparator backs them all.
static OTP_ORDSETS_BEAM: &[u8] = include_bytes!("../fixtures/otp/ordsets.beam");
static OTP_GB_TREES_BEAM: &[u8] = include_bytes!("../fixtures/otp/gb_trees.beam");
static OTP_GB_SETS_BEAM: &[u8] = include_bytes!("../fixtures/otp/gb_sets.beam");
// Real OTP `dict`, including the `ets:foldl(..,dict:store(..),dict:new(),T)`
// callback the Dialyzer code server runs (`ets_dict_to_dict/1`).
static OTP_DICT_BEAM: &[u8] = include_bytes!("../fixtures/otp/dict.beam");
static OTP_IO_BEAM: &[u8] = include_bytes!("../fixtures/otp/io.beam");
static OTP_IO_LIB_BEAM: &[u8] = include_bytes!("../fixtures/otp/io_lib.beam");
// OTP `base64` (pure Erlang; stdlib-8.0).  Required by the
// base64_differential fixture in the interp oracle.
static OTP_BASE64_BEAM: &[u8] = include_bytes!("../fixtures/otp/base64.beam");
// OTP 27+ json module (pure Erlang; binary pattern matching + unicode).
// Required by the json_decode_unicode fixture in the interp oracle.
static OTP_JSON_BEAM: &[u8] = include_bytes!("../fixtures/otp/json.beam");
// OTP `uri_string` (RFC 3986; pure Erlang, stdlib). Required by the
// uri_string_differential fixture in the interp oracle. Its pure-Erlang deps
// (string, unicode, binary, proplists) ship alongside; the BIF-backed callees
// (erlang, lists, maps) resolve natively.
static OTP_URI_STRING_BEAM: &[u8] = include_bytes!("../fixtures/otp/uri_string.beam");
static OTP_STRING_BEAM: &[u8] = include_bytes!("../fixtures/otp/string.beam");
static OTP_UNICODE_BEAM: &[u8] = include_bytes!("../fixtures/otp/unicode.beam");
static OTP_BINARY_BEAM: &[u8] = include_bytes!("../fixtures/otp/binary.beam");
static OTP_PROPLISTS_BEAM: &[u8] = include_bytes!("../fixtures/otp/proplists.beam");
static OTP_UNICODE_UTIL_BEAM: &[u8] = include_bytes!("../fixtures/otp/unicode_util.beam");
static OTP_SETS_BEAM: &[u8] = include_bytes!("../fixtures/otp/sets.beam");
static OTP_SYS_BEAM: &[u8] = include_bytes!("../fixtures/otp/sys.beam");
static OTP_LOGGER_CONFIG_BEAM: &[u8] = include_bytes!("../fixtures/otp/logger_config.beam");
static OTP_LOGGER_BACKEND_BEAM: &[u8] = include_bytes!("../fixtures/otp/logger_backend.beam");
static OTP_LOGGER_FILTERS_BEAM: &[u8] = include_bytes!("../fixtures/otp/logger_filters.beam");
static OTP_LOGGER_OLP_BEAM: &[u8] = include_bytes!("../fixtures/otp/logger_olp.beam");

// ---------------------------------------------------------------------------
// Rust/BEAM process convergence (ADR 0045) semantic fixtures.
//
// These pin the pinned-OTP MEANING of "the applied code runs as the applying
// process" under the process contract in
// docs/design/process/rust-beam-process-convergence.md. They are pure BEAM on purpose:
// they state the contract a converged native process must satisfy, and every
// returned term is a relation or a count so a DREAM/OTP differential compares
// semantics rather than pid and ref representation.
// ---------------------------------------------------------------------------

// Applying identity: an apply, a local fun, an external fun and a received fun
// all run as the calling process; a spawn does not. Source:
// sources/convergence_apply_identity.erl.
static CONVERGENCE_APPLY_IDENTITY_BEAM: &[u8] =
    include_bytes!("../fixtures/convergence_apply_identity.beam");
// One ordered mailbox across the apply boundary: visibility in both
// directions, FIFO, message_queue_len, and selective-receive save position.
// Source: sources/convergence_apply_mailbox.erl.
static CONVERGENCE_APPLY_MAILBOX_BEAM: &[u8] =
    include_bytes!("../fixtures/convergence_apply_mailbox.beam");
// One process-local state authority: dictionary reads, writes, erase and
// process flags cross the apply boundary in both directions. Source:
// sources/convergence_apply_pdict.erl.
static CONVERGENCE_APPLY_PDICT_BEAM: &[u8] =
    include_bytes!("../fixtures/convergence_apply_pdict.beam");
// Exact process-dictionary equality and all seven dynamic apply MFAs. Source:
// sources/selected_process_dictionary.erl.
static SELECTED_PROCESS_DICTIONARY_BEAM: &[u8] =
    include_bytes!("../fixtures/selected_process_dictionary.beam");
// One exception edge: class, reason and the CALLER's own stack frame after a
// raise inside an applied target. Source:
// sources/convergence_apply_exception.erl.
static CONVERGENCE_APPLY_EXCEPTION_BEAM: &[u8] =
    include_bytes!("../fixtures/convergence_apply_exception.beam");
// Fun identity and higher-order provenance, including OTP 27+'s creator-pid
// normalisation to the local init process. Source:
// sources/convergence_fun_identity.erl.
static CONVERGENCE_FUN_IDENTITY_BEAM: &[u8] =
    include_bytes!("../fixtures/convergence_fun_identity.beam");
// Reload, soft purge, hard purge, missing code and the two stale-fun edges.
// Drives the two convergence_fun_gen generations below. Source:
// sources/convergence_fun_lifecycle.erl.
static CONVERGENCE_FUN_LIFECYCLE_BEAM: &[u8] =
    include_bytes!("../fixtures/convergence_fun_lifecycle.beam");
// Generations 1 and 2 of the reload target. BOTH declare
// -module(convergence_fun_gen) (the mismatched-module compile pattern), so
// neither appears in list_fixtures: there is deliberately no
// convergence_fun_gen.beam on any code path, which keeps the lifecycle
// differential hermetic against autoload. Sources:
// sources/convergence_fun_gen_v1.erl, sources/convergence_fun_gen_v2.erl.
static CONVERGENCE_FUN_GEN_V1_BEAM: &[u8] =
    include_bytes!("../fixtures/convergence_fun_gen_v1.beam");
static CONVERGENCE_FUN_GEN_V2_BEAM: &[u8] =
    include_bytes!("../fixtures/convergence_fun_gen_v2.beam");
// The distribution half of the fun semantics: which node's code a received
// fun resolves against, what a receiver does with a generation it has never
// loaded, and whose init process `fun_info(Fun, pid)` names once a fun has
// crossed a wire. Drives the two convergence_fun_gen generations above from
// both ends of a two-node topology. Source: sources/convergence_fun_dist.erl.
static CONVERGENCE_FUN_DIST_BEAM: &[u8] = include_bytes!("../fixtures/convergence_fun_dist.beam");
// Real OTP application, compiled Rust child and structured logger consumer.
static CONVERGENCE_HOSTED_APPLICATION_BEAM: &[u8] =
    include_bytes!("../fixtures/convergence_hosted_application.beam");
// The application-shaped mixed-loop target: yielding, collecting, receiving
// and served-process entry points called both by the pure-BEAM differential
// and by the Rust-side native loop. Source:
// sources/convergence_mixed_target.erl.
static CONVERGENCE_MIXED_TARGET_BEAM: &[u8] =
    include_bytes!("../fixtures/convergence_mixed_target.beam");
// A distinct defining generation for cached local closure lifecycle tests.
static CONVERGENCE_MIXED_TARGET_V2_BEAM: &[u8] =
    include_bytes!("../fixtures/convergence_mixed_target_v2.beam");
// Priority message reception: the two-sided opt-in rule, queue jumping,
// selective-receive preference and the process_info flag that reports the
// state. Source: sources/convergence_priority_messages.erl.
static CONVERGENCE_PRIORITY_MESSAGES_BEAM: &[u8] =
    include_bytes!("../fixtures/convergence_priority_messages.beam");

// ---------------------------------------------------------------------------
// Public API
// ---------------------------------------------------------------------------

/// Returns the committed `.beam` bytes for the named fixture.
///
/// Bytes are embedded at compile time via `include_bytes!`; the call is a
/// table lookup plus a pointer return -- O(1), no I/O.
///
/// # Panics
///
/// Panics if `name` is not a known fixture. This is test-only infrastructure;
/// an unknown fixture name is a test-author error, not a recoverable condition.
/// Call `list_fixtures()` to enumerate valid names.
pub fn fixture_bytes(name: &str) -> &'static [u8] {
    match name {
        "bif0_dispatch_perf" => BIF0_DISPATCH_PERF_BEAM,
        "bounded_document_perf" => BOUNDED_DOCUMENT_PERF_BEAM,
        "bounded_document_perf_native" => BOUNDED_DOCUMENT_PERF_NATIVE_BEAM,
        "crypto_chacha_decrypt_perf" => CRYPTO_CHACHA_DECRYPT_PERF_BEAM,
        "ets_fixation_exit_perf" => ETS_FIXATION_EXIT_PERF_BEAM,
        "ets_slot_rank_perf" => ETS_SLOT_RANK_PERF_BEAM,
        "lists_seq_admission_perf" => LISTS_SEQ_ADMISSION_PERF_BEAM,
        "lists_sequence_boundaries" => LISTS_SEQUENCE_BOUNDARIES_BEAM,
        "lists_subtract_roots_perf" => LISTS_SUBTRACT_ROOTS_PERF_BEAM,
        "arith" => ARITH_BEAM,
        "application_get_env_probe" => APPLICATION_GET_ENV_PROBE_BEAM,
        "compare" => COMPARE_BEAM,
        "comparison_bif_sites" => COMPARISON_BIF_SITES_BEAM,
        "compiled_magic_ref_test" => COMPILED_MAGIC_REF_TEST_BEAM,
        "cprof_driver" => CPROF_DRIVER_BEAM,
        "d1c_stub" => D1C_STUB_BEAM,
        "eprof_driver" => EPROF_DRIVER_BEAM,
        "ets_match_spec_nesting_probe" => ETS_MATCH_SPEC_NESTING_PROBE_BEAM,
        "fprof_driver" => FPROF_DRIVER_BEAM,
        "tprof_driver" => TPROF_DRIVER_BEAM,
        "conv_bif_oracle" => CONV_BIF_ORACLE_BEAM,
        "context_reductions" => CONTEXT_REDUCTIONS_BEAM,
        "bounded_io_parity" => BOUNDED_IO_PARITY_BEAM,
        "os_cmd_trap_parity" => OS_CMD_TRAP_PARITY_BEAM,
        "lists_parity_edges" => LISTS_PARITY_EDGES_BEAM,
        "memory_query_parity" => MEMORY_QUERY_PARITY_BEAM,
        "remote_monitor_unnamed" => REMOTE_MONITOR_UNNAMED_BEAM,
        "selected_mesh_monitor" => SELECTED_MESH_MONITOR_BEAM,
        "removed_get_stacktrace_probe" => REMOVED_GET_STACKTRACE_PROBE_BEAM,
        "rand_max_parity" => RAND_MAX_PARITY_BEAM,
        "crypto_info_completeness" => CRYPTO_INFO_COMPLETENESS_BEAM,
        "crypto_negative_key_integer" => CRYPTO_NEGATIVE_KEY_INTEGER_BEAM,
        "crypto" => CRYPTO_BEAM,
        "crypto_streaming_oracle" => CRYPTO_STREAMING_ORACLE_BEAM,
        "crypto_aead_selected" => CRYPTO_AEAD_SELECTED_BEAM,
        "crypto_pbkdf2_errors" => CRYPTO_PBKDF2_ERRORS_BEAM,
        "crypto_wrapper_taxonomy" => CRYPTO_WRAPPER_TAXONOMY_BEAM,
        "cacerts_vm_isolation_probe" => CACERTS_VM_ISOLATION_PROBE_BEAM,
        "dirty_cpu_schedulers_online" => DIRTY_CPU_SCHEDULERS_ONLINE_BEAM,
        "exc_sweep" => EXC_SWEEP_BEAM,
        "exceptions" => EXCEPTIONS_BEAM,
        "export_table_gate" => EXPORT_TABLE_GATE_BEAM,
        "stacktrace_fidelity" => STACKTRACE_FIDELITY_BEAM,
        "ssh_kexinit_decode" => SSH_KEXINIT_DECODE_BEAM,
        "cross_module_try_caller" => CROSS_MODULE_TRY_CALLER_BEAM,
        "cross_module_try_callee" => CROSS_MODULE_TRY_CALLEE_BEAM,
        "cross_module_ho_fun_caller" => CROSS_MODULE_HO_FUN_CALLER_BEAM,
        "cross_module_ho_fun_callee" => CROSS_MODULE_HO_FUN_CALLEE_BEAM,
        "xcache_caller" => XCACHE_CALLER_BEAM,
        "xcache_target_gen1" => XCACHE_TARGET_GEN1_BEAM,
        "xcache_target_gen2" => XCACHE_TARGET_GEN2_BEAM,
        "delete_reload_target" => DELETE_RELOAD_TARGET_BEAM,
        "delete_reload_target_v2" => DELETE_RELOAD_TARGET_V2_BEAM,
        "compressed_loader" => COMPRESSED_LOADER_BEAM,
        "factorial" => FACTORIAL_BEAM,
        "factorial_no_type_opt" => FACTORIAL_NO_TYPE_OPT_BEAM,
        "boot_action_native_fiber" => BOOT_ACTION_NATIVE_FIBER_BEAM,
        "fiber_via_registry" => FIBER_VIA_REGISTRY_BEAM,
        "embedded_shutdown_hook" => EMBEDDED_SHUTDOWN_HOOK_BEAM,
        "dreamvm_native_get_state_mailbox" => DREAMVM_NATIVE_GET_STATE_MAILBOX_BEAM,
        "mailbox_await_selected" => MAILBOX_AWAIT_SELECTED_BEAM,
        "selected_send_destinations" => SELECTED_SEND_DESTINATIONS_BEAM,
        "native_get_state_probe" => NATIVE_GET_STATE_PROBE_BEAM,
        "native_event_handler" => NATIVE_EVENT_HANDLER_BEAM,
        "native_spawn_contract" => NATIVE_SPAWN_CONTRACT_BEAM,
        "native_sys_service" => NATIVE_SYS_SERVICE_BEAM,
        "net_kernel_value_probe" => NET_KERNEL_VALUE_PROBE_BEAM,
        "node_eval_probe" => NODE_EVAL_PROBE_BEAM,
        "remote_call_probe_helper" => REMOTE_CALL_PROBE_HELPER_BEAM,
        "named_boot_probe" => NAMED_BOOT_PROBE_BEAM,
        "msg_probe" => MSG_PROBE_BEAM,
        "node_import_probe" => NODE_IMPORT_PROBE_BEAM,
        "global" => GLOBAL_BEAM,
        "zstd_probe" => ZSTD_PROBE_BEAM,
        "file_bif_test" => FILE_BIF_TEST_BEAM,
        "prim_file_list_dir_warning" => PRIM_FILE_LIST_DIR_WARNING_BEAM,
        "gc_stats_probe" => GC_STATS_PROBE_BEAM,
        "gc_stress" => GC_STRESS_BEAM,
        "jit_small_multiply" => JIT_SMALL_MULTIPLY_BEAM,
        "lattice_loop" => LATTICE_LOOP_BEAM,
        "register_storage_pressure" => REGISTER_STORAGE_PRESSURE_BEAM,
        "subsys_counters" => SUBSYS_COUNTERS_BEAM,
        "counters_magic_ref_etf" => COUNTERS_MAGIC_REF_ETF_BEAM,
        "alloc_pressure_probe" => ALLOC_PRESSURE_PROBE_BEAM,
        "heap_need_probe" => HEAP_NEED_PROBE_BEAM,
        "guards" => GUARDS_BEAM,
        "ring" => RING_BEAM,
        "nested_receive_saveptr" => NESTED_RECEIVE_SAVEPTR_BEAM,
        "ref_reply_match" => REF_REPLY_MATCH_BEAM,
        // Benchmark fixtures.
        "sieve" => SIEVE_BEAM,
        "fib" => FIB_BEAM,
        "native_ho_native_callback" => NATIVE_HO_NATIVE_CALLBACK_BEAM,
        "native_ho_native_target" => NATIVE_HO_NATIVE_TARGET_BEAM,
        "native_records" => NATIVE_RECORDS_BEAM,
        "native_app_env_facade_probe" => NATIVE_APP_ENV_FACADE_PROBE_BEAM,
        // Coverage-instrumentation opcode fixtures (executable_line / debug_line).
        "cover_compiled" => COVER_COMPILED_BEAM,
        "debug_line_compiled" => DEBUG_LINE_COMPILED_BEAM,
        "erl_debugger_attach_test" => ERL_DEBUGGER_ATTACH_TEST_BEAM,
        "erl_debugger_autohit_test" => ERL_DEBUGGER_AUTOHIT_TEST_BEAM,
        "erl_debugger_breakpoints_test" => ERL_DEBUGGER_BREAKPOINTS_TEST_BEAM,
        "xrec_defs" => XREC_DEFS_BEAM,
        "xrec_user" => XREC_USER_BEAM,
        // JIT recursion-unwind fixtures.
        "rec_raise" => REC_RAISE_BEAM,
        "rec_hold" => REC_HOLD_BEAM,
        "rec_mutual" => REC_MUTUAL_BEAM,
        "rec_saved_y" => REC_SAVED_Y_BEAM,
        "jit_tailchain" => JIT_TAILCHAIN_BEAM,
        "jit_bitmatch" => JIT_BITMATCH_BEAM,
        "jit_ytuple" => JIT_YTUPLE_BEAM,
        "jit_error_tail" => JIT_ERROR_TAIL_BEAM,
        "jit_callext_a" => JIT_CALLEXT_A_BEAM,
        "jit_callext_b" => JIT_CALLEXT_B_BEAM,
        "jit_callext_b_v2" => JIT_CALLEXT_B_V2_BEAM,
        "jit_callext_native_drv" => JIT_CALLEXT_NATIVE_DRV_BEAM,
        "jit_callext_native_a" => JIT_CALLEXT_NATIVE_A_BEAM,
        "jit_nested_external_a" => JIT_NESTED_EXTERNAL_A_BEAM,
        "jit_nested_external_b" => JIT_NESTED_EXTERNAL_B_BEAM,
        "jit_nested_external_drv" => JIT_NESTED_EXTERNAL_DRV_BEAM,
        "jit_slot_drv" => JIT_SLOT_DRV_BEAM,
        "jit_slot_caller" => JIT_SLOT_CALLER_BEAM,
        "jit_slot_callee" => JIT_SLOT_CALLEE_BEAM,
        "jit_heap_exit_call_args" => JIT_HEAP_EXIT_CALL_ARGS_BEAM,
        "jit_shared_callout_literals" => JIT_SHARED_CALLOUT_LITERALS_BEAM,
        "jit_recursion_callout_ext" => JIT_RECURSION_CALLOUT_EXT_BEAM,
        "jit_recursion_callout_leaf" => JIT_RECURSION_CALLOUT_LEAF_BEAM,
        "call_ext_append_probe" => CALL_EXT_APPEND_PROBE_BEAM,
        "callext_bif_loop" => CALLEXT_BIF_LOOP_BEAM,
        "term_call_ext_effect_probe" => TERM_CALLEXT_EFFECT_PROBE_BEAM,
        "term_call_ext_effect_target" => TERM_CALLEXT_EFFECT_TARGET_BEAM,
        "ping_pong_bench" => PING_PONG_BENCH_BEAM,
        "portable_hash_sites" => PORTABLE_HASH_SITES_BEAM,
        // Multi-scheduler fairness fixtures.
        "fairness_balanced" => FAIRNESS_BALANCED_BEAM,
        "fairness_length" => FAIRNESS_LENGTH_BEAM,
        "fairness_producer_consumer" => FAIRNESS_PRODUCER_CONSUMER_BEAM,
        "fairness_spawn_burst" => FAIRNESS_SPAWN_BURST_BEAM,
        // User-written OTP callback modules.
        "g1_counter" => G1_COUNTER_BEAM,
        "native_gen_server_transaction" => NATIVE_GEN_SERVER_TRANSACTION_BEAM,
        "g1_crasher" => G1_CRASHER_BEAM,
        "g1_supervisor" => G1_SUPERVISOR_BEAM,
        "g1_app" => G1_APP_BEAM,
        // gen_server lifecycle driver.
        "g1b_driver" => G1B_DRIVER_BEAM,
        // Supervisor lifecycle driver and callback.
        "g1d_sup_driver" => G1D_SUP_DRIVER_BEAM,
        "g1_supervisor_drv" => G1_SUPERVISOR_DRV_BEAM,
        "g1d_sup_smoke" => G1D_SUP_SMOKE_BEAM,
        "g1d_sup_probe" => G1D_SUP_PROBE_BEAM,
        // Supervisor and child gen_server call across restart (ADR 0015).
        "c12_sup_gen_server_driver" => C12_SUP_GEN_SERVER_DRIVER_BEAM,
        "g1d_statem" => G1D_STATEM_BEAM,
        // Config reload driver + callback module.
        "cfg_reload_driver" => CFG_RELOAD_DRIVER_BEAM,
        "cfg_reload_cb" => CFG_RELOAD_CB_BEAM,
        // Config reload callback variant; exercises callback invocation.
        "cfg_reload_driver_v2" => CFG_RELOAD_DRIVER_V2_BEAM,
        "cfg_reload_cb_v2" => CFG_RELOAD_CB_V2_BEAM,
        // Non-ASCII JSON encode/decode differential.
        "json_decode_unicode" => JSON_DECODE_UNICODE_BEAM,
        // OTP JSON byte and structure differential.
        "json_differential" => JSON_DIFFERENTIAL_BEAM,
        // json:encode/2 and json:decode/3 callback differential.
        "json_encode2_decode3" => JSON_ENCODE2_DECODE3_BEAM,
        // OTP base64 encode/decode differential.
        "base64_differential" => BASE64_DIFFERENTIAL_BEAM,
        // OTP uri_string byte and structure differential.
        "uri_string_differential" => URI_STRING_DIFFERENTIAL_BEAM,
        "string_differential" => STRING_DIFFERENTIAL_BEAM,
        // Structural opcode coverage.
        "jump_test" => JUMP_TEST_BEAM,
        "function_clause_test" => FUNCTION_CLAUSE_TEST_BEAM,
        "cons_ops_test" => CONS_OPS_TEST_BEAM,
        // Fun-call opcode coverage.
        "fun_call_test" => FUN_CALL_TEST_BEAM,
        // Wire-decoded fun apply: a closure round-tripped through
        // term_to_binary/binary_to_term then applied (the `erpc:call(Peer, Fun)`
        // resolution fix).
        "fun_roundtrip_apply_test" => FUN_ROUNDTRIP_APPLY_TEST_BEAM,
        // Closure with an environment passed to lists:foldl/3.
        "foldl_closure_env_test" => FOLDL_CLOSURE_ENV_TEST_BEAM,
        "parallel_pool_apply_test" => PARALLEL_POOL_APPLY_TEST_BEAM,
        "password_argon2_stub" => PASSWORD_ARGON2_STUB_BEAM,
        "password_bcrypt_stub" => PASSWORD_BCRYPT_STUB_BEAM,
        "password_fairness_probe" => PASSWORD_FAIRNESS_PROBE_BEAM,
        "meck_apply_fun_trap_test" => MECK_APPLY_FUN_TRAP_TEST_BEAM,
        "eep76_priority_msg_test" => EEP76_PRIORITY_MSG_TEST_BEAM,
        "phx_channel_stress" => PHX_CHANNEL_STRESS_BEAM,
        "statem_call_timeout_async" => STATEM_CALL_TIMEOUT_ASYNC_BEAM,
        "statem_hibernate_slots" => STATEM_HIBERNATE_SLOTS_BEAM,
        "hibernate_entry" => HIBERNATE_ENTRY_BEAM,
        "hibernate_reclaim" => HIBERNATE_RECLAIM_BEAM,
        "statem_state_timeout_postpone" => STATEM_STATE_TIMEOUT_POSTPONE_BEAM,
        "apply_intercept_dispatch_test" => APPLY_INTERCEPT_DISPATCH_TEST_BEAM,
        // Selective-receive marker opcodes.
        "recv_marker_test" => RECV_MARKER_TEST_BEAM,
        "init_get_argument_probe" => INIT_GET_ARGUMENT_PROBE_BEAM,
        "map_ops_test" => MAP_OPS_TEST_BEAM,
        "get_map_elements_sequential" => GET_MAP_ELEMENTS_SEQUENTIAL_BEAM,
        "map_term_order_diff" => MAP_TERM_ORDER_DIFF_BEAM,
        "maps_fold_throw_probe" => MAPS_FOLD_THROW_PROBE_BEAM,
        // Large-map iteration order and cross-path equality.
        "map_large_iteration" => MAP_LARGE_ITERATION_BEAM,
        "map_snapshot_perf" => MAP_SNAPSHOT_PERF_BEAM,
        "map_compare" => MAP_COMPARE_BEAM,
        "map_enum_tuplekey" => MAP_ENUM_TUPLEKEY_BEAM,
        // ETS basic round trip.
        "ets_basic_test" => ETS_BASIC_TEST_BEAM,
        "ets_match_bindings_test" => ETS_MATCH_BINDINGS_TEST_BEAM,
        "ets_binding_scope_probe" => ETS_BINDING_SCOPE_PROBE_BEAM,
        // Magic-reference conformance (ADR 0013, section 3).
        "ets_magic_ref_test" => ETS_MAGIC_REF_TEST_BEAM,
        "resource_reference_test" => RESOURCE_REFERENCE_TEST_BEAM,
        "resource_table_diagnostics" => RESOURCE_TABLE_DIAGNOSTICS_BEAM,
        // Receive parking inside ets:foldl.
        "ets_foldl_receive_park_test" => ETS_FOLDL_RECEIVE_PARK_TEST_BEAM,
        // ets:foldl deep-callback record-accumulator threading.
        "ets_foldl_deep_acc_test" => ETS_FOLDL_DEEP_ACC_TEST_BEAM,
        // ets:foldl reached via a tail call (call_ext_only), threading a
        // dict accumulator -- the dialyzer_codeserver:ets_dict_to_dict/1 shape.
        "ets_foldl_tail_call_resume_test" => ETS_FOLDL_TAIL_CALL_RESUME_TEST_BEAM,
        // Nested higher-order BIF stack.
        "nested_ho_bif_test" => NESTED_HO_BIF_TEST_BEAM,
        "nif_convert_fixture" => NIF_CONVERT_FIXTURE_BEAM,
        "nif_resource_fixture" => NIF_RESOURCE_FIXTURE_BEAM,
        // on_load execution fixtures.
        "on_load_ok" => ON_LOAD_OK_BEAM,
        "on_load_fail" => ON_LOAD_FAIL_BEAM,
        "on_load_driver" => ON_LOAD_DRIVER_BEAM,
        "on_load_waiter_driver" => ON_LOAD_WAITER_DRIVER_BEAM,
        "on_load_fail_driver" => ON_LOAD_FAIL_DRIVER_BEAM,
        "native_wrapper_call" => NATIVE_WRAPPER_CALL_BEAM,
        // BigInt ETF-literal loader coverage.
        "binary_scanner_reuse" => include_bytes!("../fixtures/binary_scanner_reuse.beam"),
        "bin_match" => BIN_MATCH_BEAM,
        // Sub-byte BitBinary match tails.
        "bin_match_bits" => BIN_MATCH_BITS_BEAM,
        // Bit-syntax sweep: float-segment match rejects NaN / +/-inf.
        "bs_float_match" => BS_FLOAT_MATCH_BEAM,
        // Dynamic standalone match-side field-size classification.
        "bs_match_field_size" => BS_MATCH_FIELD_SIZE_BEAM,
        "bs_match_huge_tail" => BS_MATCH_HUGE_TAIL_BEAM,
        // A failed sub-byte bs_match must restore the source binary.
        "bs_match_fail_restore" => BS_MATCH_FAIL_RESTORE_BEAM,
        // u64 integer field extraction and construction.
        "bs_u64_fastpath" => BS_U64_FASTPATH_BEAM,
        // Type and size BIFs on BitBinary.
        "bitstring_predicates" => BITSTRING_PREDICATES_BEAM,
        // Whole-byte consumers and the decode_hex path.
        "bitstring_badarg" => BITSTRING_BADARG_BEAM,
        // bs_test_tail2 standalone tail-size assertion.
        "bs_test_tail2_fixture" => BS_TEST_TAIL2_FIXTURE_BEAM,
        // Binary construction.
        "bin_construct" => BIN_CONSTRUCT_BEAM,
        // Sub-byte BitBinary construction results.
        "bin_construct_bits" => BIN_CONSTRUCT_BITS_BEAM,
        // bs_skip_utf16 and bs_skip_utf32.
        "bs_skip_utf_test" => BS_SKIP_UTF_TEST_BEAM,
        // maps:iterator/2 with a function comparator.
        "maps_iterator_fun" => MAPS_ITERATOR_FUN_BEAM,
        "maps_advanced_diff" => MAPS_ADVANCED_DIFF_BEAM,
        // (registration order is dispatch-only; see ALL_FIXTURES for the
        // sorted public list.)
        // put_record loader coverage for OTP native records.
        "put_record_test" => PUT_RECORD_TEST_BEAM,
        // bs_init_writable + private_append fast path.
        "writable_binary" => WRITABLE_BINARY_BEAM,
        "bignum_literal" => BIGNUM_LITERAL_BEAM,
        "bignum_inline" => BIGNUM_INLINE_BEAM,
        // Arithmetic coverage: bignum promotion + bignum-to-bignum, floats.
        "bignum_arith" => BIGNUM_ARITH_BEAM,
        "float_arith" => FLOAT_ARITH_BEAM,
        "logger_calls" => LOGGER_CALLS_BEAM,
        // Telemetry handler attach-and-execute probe.
        "telemetry_handler_fire_probe" => TELEMETRY_HANDLER_FIRE_PROBE_BEAM,
        // Phoenix-feature follow-on: attach_many/4 + detach/1 round-trip.
        "telemetry_attach_many_probe" => TELEMETRY_ATTACH_MANY_PROBE_BEAM,
        // Process-model fixtures.
        "closure_spawn_runs" => CLOSURE_SPAWN_RUNS_BEAM,
        "pending_spawn_suspend" => PENDING_SPAWN_SUSPEND_BEAM,
        "max_heap_size_mailbox_accounting" => MAX_HEAP_SIZE_MAILBOX_ACCOUNTING_BEAM,
        "waiting_suspend" => WAITING_SUSPEND_BEAM,
        "runtime_authority_routes" => RUNTIME_AUTHORITY_ROUTES_BEAM,
        "process_bifs_selected" => PROCESS_BIFS_SELECTED_BEAM,
        "process_edge_parity_probe" => PROCESS_EDGE_PARITY_PROBE_BEAM,
        "unicode_conv_wrapper" => UNICODE_CONV_WRAPPER_BEAM,
        "unlink_ack_protocol" => UNLINK_ACK_PROTOCOL_BEAM,
        "unlink_kill_sever" => UNLINK_KILL_SEVER_BEAM,
        "kill_uncatchable_in_receive" => KILL_UNCATCHABLE_IN_RECEIVE_BEAM,
        "error_handler_flag" => ERROR_HANDLER_FLAG_BEAM,
        "process_flag_heap_policy" => PROCESS_FLAG_HEAP_POLICY_BEAM,
        "process_flag_selected" => PROCESS_FLAG_SELECTED_BEAM,
        "process_info_cross_stacktrace" => PROCESS_INFO_CROSS_STACKTRACE_BEAM,
        "registered_name_monitor_identity" => REGISTERED_NAME_MONITOR_IDENTITY_BEAM,
        "process_info_cross_o4b" => PROCESS_INFO_CROSS_O4B_BEAM,
        "process_info_cross_o4c" => PROCESS_INFO_CROSS_O4C_BEAM,
        "process_info_cross_list" => PROCESS_INFO_CROSS_LIST_BEAM,
        "process_info_taskless" => PROCESS_INFO_TASKLESS_BEAM,
        "process_info_self_list_dict" => PROCESS_INFO_SELF_LIST_DICT_BEAM,
        "process_info_blocked_states" => PROCESS_INFO_BLOCKED_STATES_BEAM,
        "process_info_selected_transport" => PROCESS_INFO_SELECTED_TRANSPORT_BEAM,
        "selected_port_build_retirement" => SELECTED_PORT_BUILD_RETIREMENT_BEAM,
        "dream_socket_sockaddr_ctype_probe" => DREAM_SOCKET_SOCKADDR_CTYPE_PROBE_BEAM,
        "dream_socket_option_table_probe" => DREAM_SOCKET_OPTION_TABLE_PROBE_BEAM,
        "dream_inet_socket_opts_probe" => DREAM_INET_SOCKET_OPTS_PROBE_BEAM,
        "dream_socket_ip_structured_opts_probe" => DREAM_SOCKET_IP_STRUCTURED_OPTS_PROBE_BEAM,
        "selected_counters_magic_ref" => SELECTED_COUNTERS_MAGIC_REF_BEAM,
        "purge_live_frame" => PURGE_LIVE_FRAME_BEAM,
        "raise_reraise_test" => RAISE_RERAISE_TEST_BEAM,
        "try_after_reraise_class" => TRY_AFTER_RERAISE_CLASS_BEAM,
        "max_heap_size_flag" => MAX_HEAP_SIZE_FLAG_BEAM,
        "max_heap_size_monitor_down" => MAX_HEAP_SIZE_MONITOR_DOWN_BEAM,
        "max_heap_size_mailbox_flood" => MAX_HEAP_SIZE_MAILBOX_FLOOD_BEAM,
        "max_heap_size_offheap_mailbox" => MAX_HEAP_SIZE_OFFHEAP_MAILBOX_BEAM,
        "mailbox_cap_overflow" => MAILBOX_CAP_OVERFLOW_BEAM,
        "mailbox_cap_fifo_intact" => MAILBOX_CAP_FIFO_INTACT_BEAM,
        // statistics(gc|io) and system_profile shapes.
        "statistics_profile_probe" => STATISTICS_PROFILE_PROBE_BEAM,
        // Run-queue statistics shapes and invariants.
        "run_queue_probe" => RUN_QUEUE_PROBE_BEAM,
        "scheduler_binding_probe" => SCHEDULER_BINDING_PROBE_BEAM,
        "dist_spawn_placement_probe" => DIST_SPAWN_PLACEMENT_PROBE_BEAM,
        // system_monitor hooks.
        "system_monitor_large_heap" => SYSTEM_MONITOR_LARGE_HEAP_BEAM,
        "system_monitor_long_gc" => SYSTEM_MONITOR_LONG_GC_BEAM,
        "system_monitor_long_schedule" => SYSTEM_MONITOR_LONG_SCHEDULE_BEAM,
        "system_monitor_long_message_queue" => SYSTEM_MONITOR_LONG_MESSAGE_QUEUE_BEAM,
        "system_task_liveness" => SYSTEM_TASK_LIVENESS_BEAM,
        // code_change/3 failure paths.
        "g3_cc_error_test" => G3_CC_ERROR_TEST_BEAM,
        "g3_cc_exception_test" => G3_CC_EXCEPTION_TEST_BEAM,
        "g3_cc_undef_test" => G3_CC_UNDEF_TEST_BEAM,
        // sys protocol fidelity fixtures.
        "r2_sys_chain_driver" => R2_SYS_CHAIN_DRIVER_BEAM,
        "r2_sys_gen_server" => R2_SYS_GEN_SERVER_BEAM,
        "r2_sys_gen_statem" => R2_SYS_GEN_STATEM_BEAM,
        "r2_sys_supervisor" => R2_SYS_SUPERVISOR_BEAM,
        // Additional gen_event, proc_lib, and sys differentials.
        "ge_sup_driver" => GE_SUP_DRIVER_BEAM,
        "proc_lib_adv_driver" => PROC_LIB_ADV_DRIVER_BEAM,
        "sys_adv_driver" => SYS_ADV_DRIVER_BEAM,
        "sys_adv_srv" => SYS_ADV_SRV_BEAM,
        // proc_lib start, timeout, label, hibernate, and stop differential.
        "proc_lib_ext_driver" => PROC_LIB_EXT_DRIVER_BEAM,
        "proc_lib_ext_gs" => PROC_LIB_EXT_GS_BEAM,
        // gen:call/4 error-shape: noproc and timeout exits.
        "gen_call_error_driver" => GEN_CALL_ERROR_DRIVER_BEAM,
        // supervisor_bridge differential.
        "sb_bridge_cb" => SB_BRIDGE_CB_BEAM,
        "supervisor_bridge_driver" => SUPERVISOR_BRIDGE_DRIVER_BEAM,
        // install_release lifecycle fixtures.
        "r3_install_release_driver" => R3_INSTALL_RELEASE_DRIVER_BEAM,
        "r3_relup_server" => R3_RELUP_SERVER_BEAM,
        "r3_relup_server_v2" => R3_RELUP_SERVER_V2_BEAM,
        "r3_relup_sup" => R3_RELUP_SUP_BEAM,
        "r3_relup_app" => R3_RELUP_APP_BEAM,
        // Relup restart-instruction error probe.
        "release_restart_intercept_test" => RELEASE_RESTART_INTERCEPT_TEST_BEAM,
        // systools make_script and make_relup drivers.
        "systools_make_script_driver" => SYSTOOLS_MAKE_SCRIPT_DRIVER_BEAM,
        "systools_make_relup_driver" => SYSTOOLS_MAKE_RELUP_DRIVER_BEAM,
        "systools_relup_mod" => SYSTOOLS_RELUP_MOD_BEAM,
        "systools_relup_mod_v2" => SYSTOOLS_RELUP_MOD_V2_BEAM,
        "systools_relup_extra" => SYSTOOLS_RELUP_EXTRA_BEAM,
        // Distributed-application placement fixtures.
        "r5_dist_app" => R5_DIST_APP_BEAM,
        "r5_dist_app_sup" => R5_DIST_APP_SUP_BEAM,
        "r5_dist_app_server" => R5_DIST_APP_SERVER_BEAM,
        "r5_dist_app_driver" => R5_DIST_APP_DRIVER_BEAM,
        // Outbound cross-node exit/2 / link/1 / unlink/1 2-daemon driver.
        "dist_exit_link_drv" => DIST_EXIT_LINK_DRV_BEAM,
        "dist_monitor_failure_probe" => DIST_MONITOR_FAILURE_PROBE_BEAM,
        "self_node_routing" => SELF_NODE_ROUTING_BEAM,
        "r4_releases_lifecycle_driver" => R4_RELEASES_LIFECYCLE_DRIVER_BEAM,
        "g3_code_change_test" => G3_CODE_CHANGE_TEST_BEAM,
        // gen_statem code_change/4 fixture.
        "g3_statem_cc_test" => G3_STATEM_CC_TEST_BEAM,
        // gen_statem callback modes and actions.
        "g6_statem_hef" => G6_STATEM_HEF_BEAM,
        "g6_statem_state_enter" => G6_STATEM_STATE_ENTER_BEAM,
        "g6_statem_postpone" => G6_STATEM_POSTPONE_BEAM,
        "g6_statem_next_event" => G6_STATEM_NEXT_EVENT_BEAM,
        "g6_statem_timeouts" => G6_STATEM_TIMEOUTS_BEAM,
        // Additional gen_statem timer and ordering probes.
        "g6_statem_adv_postpone_order" => G6_STATEM_ADV_POSTPONE_ORDER_BEAM,
        "g6_statem_adv_state_timeout" => G6_STATEM_ADV_STATE_TIMEOUT_BEAM,
        "g6_statem_adv_event_timeout" => G6_STATEM_ADV_EVENT_TIMEOUT_BEAM,
        "g6_statem_adv_named_timeouts" => G6_STATEM_ADV_NAMED_TIMEOUTS_BEAM,
        "g6_statem_adv_next_event_order" => G6_STATEM_ADV_NEXT_EVENT_ORDER_BEAM,
        "g6_statem_adv_state_enter" => G6_STATEM_ADV_STATE_ENTER_BEAM,
        "g6_statem_adv_repeat_state" => G6_STATEM_ADV_REPEAT_STATE_BEAM,
        "g6_statem_adv_stop_and_reply" => G6_STATEM_ADV_STOP_AND_REPLY_BEAM,
        "g6_statem_adv_enter_loop" => G6_STATEM_ADV_ENTER_LOOP_BEAM,
        "g6_statem_adv_format_status" => G6_STATEM_ADV_FORMAT_STATUS_BEAM,
        // Two-phase rolling-upgrade sentinel.
        // v1: `which/0 -> v1`. v2: same module name, `which/0 -> v2`.
        "dreamvm_rolling_sentinel" => DREAMVM_ROLLING_SENTINEL_BEAM,
        "dreamvm_rolling_sentinel_v2" => DREAMVM_ROLLING_SENTINEL_V2_BEAM,
        // Supervisor restart intensity.
        "g4_max_restart_sup" => G4_MAX_RESTART_SUP_BEAM,
        "g4_max_restart_driver" => G4_MAX_RESTART_DRIVER_BEAM,
        "proc_info_self_my_info" => PROC_INFO_SELF_MY_INFO_BEAM,
        "g6_crash_intensity_sup" => G6_CRASH_INTENSITY_SUP_BEAM,
        "g6_self_crasher" => G6_SELF_CRASHER_BEAM,
        "g6_crash_intensity_driver" => G6_CRASH_INTENSITY_DRIVER_BEAM,
        // Supervisor strategy probes.
        "g5_one_for_all_sup" => G5_ONE_FOR_ALL_SUP_BEAM,
        "g5_one_for_all_driver" => G5_ONE_FOR_ALL_DRIVER_BEAM,
        "g5_rest_for_one_sup" => G5_REST_FOR_ONE_SUP_BEAM,
        "g5_rest_for_one_driver" => G5_REST_FOR_ONE_DRIVER_BEAM,
        "g5_simple_one_for_one_sup" => G5_SIMPLE_ONE_FOR_ONE_SUP_BEAM,
        "g5_simple_one_for_one_driver" => G5_SIMPLE_ONE_FOR_ONE_DRIVER_BEAM,
        "g7_exit_worker" => G7_EXIT_WORKER_BEAM,
        "g7_transient_sup" => G7_TRANSIENT_SUP_BEAM,
        "g7_transient_driver" => G7_TRANSIENT_DRIVER_BEAM,
        "g7_temporary_sup" => G7_TEMPORARY_SUP_BEAM,
        "g7_temporary_driver" => G7_TEMPORARY_DRIVER_BEAM,
        "g7_auto_shutdown_sup" => G7_AUTO_SHUTDOWN_SUP_BEAM,
        "g7_auto_shutdown_driver" => G7_AUTO_SHUTDOWN_DRIVER_BEAM,
        "g7_introspect_driver" => G7_INTROSPECT_DRIVER_BEAM,
        "g7_order_worker" => G7_ORDER_WORKER_BEAM,
        "g7_order_sup" => G7_ORDER_SUP_BEAM,
        "g7_brutal_sup" => G7_BRUTAL_SUP_BEAM,
        "g7_shutdown_order_driver" => G7_SHUTDOWN_ORDER_DRIVER_BEAM,
        "sup_infinity_accept_child" => SUP_INFINITY_ACCEPT_CHILD_BEAM,
        "sup_infinity_accept_sup" => SUP_INFINITY_ACCEPT_SUP_BEAM,
        "sup_infinity_accept_driver" => SUP_INFINITY_ACCEPT_DRIVER_BEAM,
        "gss_worker" => GSS_WORKER_BEAM,
        "gss_worker_named" => GSS_WORKER_NAMED_BEAM,
        "gss_sup" => GSS_SUP_BEAM,
        "gss_composed_driver" => GSS_COMPOSED_DRIVER_BEAM,
        "gss_fs2_worker" => GSS_FS2_WORKER_BEAM,
        "gss_fs2_driver" => GSS_FS2_DRIVER_BEAM,
        "select_arity_test" => SELECT_ARITY_TEST_BEAM,
        "trim_test" => TRIM_TEST_BEAM,
        "try_catch_test" => TRY_CATCH_TEST_BEAM,
        "update_record_test" => UPDATE_RECORD_TEST_BEAM,
        "wait_timeout_test" => WAIT_TIMEOUT_TEST_BEAM,
        // gen_event verification probe.
        "gen_event_probe" => GEN_EVENT_PROBE_BEAM,
        // os_mon application and LiveDashboard callback probe.
        "os_mon_callback_probe" => OS_MON_CALLBACK_PROBE_BEAM,
        // ct_util startup probe.
        "ct_util_probe" => CT_UTIL_PROBE_BEAM,
        // Small Common Test suite: two passing and two failing cases.
        "trivial_SUITE" => TRIVIAL_SUITE_BEAM,
        // Common Test deep-surface suite (groups/skip/ct:fail/comment/config).
        "deep_SUITE" => DEEP_SUITE_BEAM,
        // Common Test timetrap suite.
        "timetrap_SUITE" => TIMETRAP_SUITE_BEAM,
        // Common Test framework-feature suites (ct/eunit differential sweep).
        "hooks_SUITE" => HOOKS_SUITE_BEAM,
        "ct_hooks_cth" => CT_HOOKS_CTH_BEAM,
        "groups_SUITE" => GROUPS_SUITE_BEAM,
        "skip_split_SUITE" => SKIP_SPLIT_SUITE_BEAM,
        // Common Test comprehensive discovery suite (all CT surfaces).
        "discovery_SUITE" => DISCOVERY_SUITE_BEAM,
        // eunit framework-feature driver (generators/fixtures/assert shapes).
        "eunit_framework_driver" => EUNIT_FRAMEWORK_DRIVER_BEAM,
        // :dbg and recon-style trace smoke.
        "dbg_trace_smoke" => DBG_TRACE_SMOKE_BEAM,
        // :dbg empty-match-spec (`dbg:tpl(M, F, [])`) call-trace smoke.
        "dbg_tpl_empty_ms" => DBG_TPL_EMPTY_MS_BEAM,
        "selected_call_trace" => SELECTED_CALL_TRACE_BEAM,
        "selected_call_trace_peer" => SELECTED_CALL_TRACE_PEER_BEAM,
        "selected_exception_trace" => SELECTED_EXCEPTION_TRACE_BEAM,
        // Session-scoped trace smoke (trace:* / erts_internal:trace/4).
        "trace_port_lifecycle" => TRACE_PORT_LIFECYCLE_BEAM,
        "trace_session_smoke" => TRACE_SESSION_SMOKE_BEAM,
        // erlang:trace/3 flag validation + trace_info/2 MFA read-back.
        "trace_info_readback" => TRACE_INFO_READBACK_BEAM,
        // dbg:tpl local tail-call trace regression.
        "tpl_tail_call" => TPL_TAIL_CALL_BEAM,
        // dbg:tpl call-trace pattern whitelist: `call` flag without a pattern
        // traces nothing; only the patterned MFA fires.
        "signal_drain_sites" => SIGNAL_DRAIN_SITES_BEAM,
        "observed_gc" => OBSERVED_GC_BEAM,
        "async_bif_trap" => ASYNC_BIF_TRAP_BEAM,
        "pending_trap_resume" => PENDING_TRAP_RESUME_BEAM,
        "tpl_whitelist" => TPL_WHITELIST_BEAM,
        // bare `trace_pattern(MFA, true, [local])` non-tail call delivery.
        "tpl_bare_local" => TPL_BARE_LOCAL_BEAM,
        // dbg:tpl cross-module tail-call trace regression.
        "tpl_xmod_driver" => TPL_XMOD_DRIVER_BEAM,
        "tpl_xmod_callee" => TPL_XMOD_CALLEE_BEAM,
        // dets lifecycle probe.
        "dets_probe" => DETS_PROBE_BEAM,
        // inets boot and httpd round trip.
        "inets_probe" => INETS_PROBE_BEAM,
        // Active-mode delivery check within the inets boot context.
        "inets_with_active_check" => INETS_WITH_ACTIVE_CHECK_BEAM,
        // httpc HTTP client surface differential.
        "httpc_surface" => HTTPC_SURFACE_BEAM,
        // Additional httpc behaviors: redirects, cookies,
        // streaming, async cancel, keep-alive, profiles, gzip.
        "httpc_client_deep" => HTTPC_CLIENT_DEEP_BEAM,
        // inets httpd file-serving differential.
        "httpd_serve_probe" => HTTPD_SERVE_PROBE_BEAM,
        // inets httpd HTTPS differential.
        "httpd_https_probe" => HTTPD_HTTPS_PROBE_BEAM,
        "httpd_https_esi" => HTTPD_HTTPS_ESI_BEAM,
        "httpd_modchain_probe" => HTTPD_MODCHAIN_PROBE_BEAM,
        "httpd_esi_callbacks" => HTTPD_ESI_CALLBACKS_BEAM,
        // Differential probe of inets mod_cgi (external executable CGI scripts).
        "httpd_cgi_probe" => HTTPD_CGI_PROBE_BEAM,
        // Isolated active-mode socket delivery probe.
        "tcp_active_once_probe" => TCP_ACTIVE_ONCE_PROBE_BEAM,
        "tcp_active_idle_park_liveness" => TCP_ACTIVE_IDLE_PARK_LIVENESS_BEAM,
        // controlling_process + active-mode probe.
        "tcp_active_controlling_process_probe" => TCP_ACTIVE_CONTROLLING_PROCESS_PROBE_BEAM,
        // connect/4 + send + {active, once} + receive probe (httpc_handler scenario).
        "tcp_client_active_probe" => TCP_CLIENT_ACTIVE_PROBE_BEAM,
        // ranch 2.2.0 acceptor model over gen_tcp (accept + controlling_process
        // handoff + passive recv/send echo loop).
        "ranch_acceptor_model_echo" => RANCH_ACCEPTOR_MODEL_ECHO_BEAM,
        // Persistent TLS acceptor liveness after a failed handshake: the loop
        // must keep accepting new connections after a client is rejected.
        "tls_acceptor_failed_handshake_liveness" => TLS_ACCEPTOR_FAILED_HANDSHAKE_LIVENESS_BEAM,
        // {active, once} with 'after infinity' receive (gen_server loop scenario).
        "tcp_active_wait_infinity_probe" => TCP_ACTIVE_WAIT_INFINITY_PROBE_BEAM,
        // Two simultaneous active-mode sockets (httpc_handler + httpd_request_handler).
        "tcp_two_active_sockets_probe" => TCP_TWO_ACTIVE_SOCKETS_PROBE_BEAM,
        // Active-mode delivery with background TrapWaiting process.
        "tcp_active_with_trap_waiting" => TCP_ACTIVE_WITH_TRAP_WAITING_BEAM,
        // OTP behaviour modules (OTP 29.0.5, stdlib-8.0, kernel-11.0.1).
        "seq_trace_events" => SEQ_TRACE_EVENTS_BEAM,
        "trace_events" => TRACE_EVENTS_BEAM,
        "trace_pattern_count" => TRACE_PATTERN_COUNT_BEAM,
        "trace_matchspec" => TRACE_MATCHSPEC_BEAM,
        "trace_o2_events" => TRACE_O2_EVENTS_BEAM,
        "trace_self_gc" => TRACE_SELF_GC_BEAM,
        "trace_sol_events" => TRACE_SOL_EVENTS_BEAM,
        "trace_sos_events" => TRACE_SOS_EVENTS_BEAM,
        "trace_spawn_link_events" => TRACE_SPAWN_LINK_EVENTS_BEAM,
        "logger_olp_probe" => LOGGER_OLP_PROBE_BEAM,
        "ho_bif_oracle" => HO_BIF_ORACLE_BEAM,
        "ho_bif_oracle_ext" => HO_BIF_ORACLE_EXT_BEAM,
        "lists_ho_oracle" => LISTS_HO_ORACLE_BEAM,
        "list_to_tuple_selected" => LIST_TO_TUPLE_SELECTED_BEAM,
        "selected_name_export_observation" => SELECTED_NAME_EXPORT_OBSERVATION_BEAM,
        "shutdown_drain_hooks" => SHUTDOWN_DRAIN_HOOKS_BEAM,
        "init_started_gate" => INIT_STARTED_GATE_BEAM,
        "dream_trace_pattern_profile_probe" => DREAM_TRACE_PATTERN_PROFILE_PROBE_BEAM,
        "selected_custom_tracer" => SELECTED_CUSTOM_TRACER_BEAM,
        "Elixir.PortedNif.Native" => SELECTED_CUSTOM_TRACER_NATIVE_BEAM,
        "selected_persistent_term_hybrid_detach" => SELECTED_PERSISTENT_TERM_HYBRID_DETACH_BEAM,
        "selected_self_gc_settlement" => SELECTED_SELF_GC_SETTLEMENT_BEAM,
        "on_demand_registrar_probe" => ON_DEMAND_REGISTRAR_PROBE_BEAM,
        "time_offset_monitor_oracle" => TIME_OFFSET_MONITOR_ORACLE_BEAM,
        "selected_ceil_oracle" => SELECTED_CEIL_ORACLE_BEAM,
        "erts_internal_integer_oracle" => ERTS_INTERNAL_INTEGER_ORACLE_BEAM,
        "selected_spawn_opt_oracle" => SELECTED_SPAWN_OPT_ORACLE_BEAM,
        "loader_candidate_oracle" => LOADER_CANDIDATE_ORACLE_BEAM,
        "selected_yield_settlement" => SELECTED_YIELD_SETTLEMENT_BEAM,
        "selected_inbox_timer_authority" => SELECTED_INBOX_TIMER_AUTHORITY_BEAM,
        "selected_receive_candidate_source_stability" => {
            SELECTED_RECEIVE_CANDIDATE_SOURCE_STABILITY_BEAM
        }
        "ho_bif_preempt" => HO_BIF_PREEMPT_BEAM,
        "bif_reduction_cost" => BIF_REDUCTION_COST_BEAM,
        "otp/dict" => OTP_DICT_BEAM,
        "otp/gen_server" => OTP_GEN_SERVER_BEAM,
        "otp/gen" => OTP_GEN_BEAM,
        "otp/gen_event" => OTP_GEN_EVENT_BEAM,
        "otp/gen_statem" => OTP_GEN_STATEM_BEAM,
        "otp/proc_lib" => OTP_PROC_LIB_BEAM,
        "otp/supervisor" => OTP_SUPERVISOR_BEAM,
        "otp/application" => OTP_APPLICATION_BEAM,
        "otp/application_controller" => OTP_APPLICATION_CONTROLLER_BEAM,
        "otp/code" => OTP_CODE_BEAM,
        "otp/crypto" => OTP_CRYPTO_BEAM,
        "otp/error_logger" => OTP_ERROR_LOGGER_BEAM,
        "otp/erlang" => OTP_ERLANG_BEAM,
        "otp/erts_internal" => OTP_ERTS_INTERNAL_BEAM,
        "otp/ets" => OTP_ETS_BEAM,
        "otp/logger" => OTP_LOGGER_BEAM,
        "otp/lists" => OTP_LISTS_BEAM,
        "otp/erl_tracer" => OTP_ERL_TRACER_BEAM,
        "otp/maps" => OTP_MAPS_BEAM,
        "otp/io" => OTP_IO_BEAM,
        "otp/io_lib" => OTP_IO_LIB_BEAM,
        "otp/base64" => OTP_BASE64_BEAM,
        "otp/json" => OTP_JSON_BEAM,
        "otp/uri_string" => OTP_URI_STRING_BEAM,
        "otp/string" => OTP_STRING_BEAM,
        "otp/unicode" => OTP_UNICODE_BEAM,
        "otp/binary" => OTP_BINARY_BEAM,
        "otp/proplists" => OTP_PROPLISTS_BEAM,
        "otp/unicode_util" => OTP_UNICODE_UTIL_BEAM,
        "otp/sets" => OTP_SETS_BEAM,
        "otp/sys" => OTP_SYS_BEAM,
        "otp/logger_config" => OTP_LOGGER_CONFIG_BEAM,
        "otp/logger_backend" => OTP_LOGGER_BACKEND_BEAM,
        "otp/logger_filters" => OTP_LOGGER_FILTERS_BEAM,
        "otp/logger_olp" => OTP_LOGGER_OLP_BEAM,
        "convergence_apply_identity" => CONVERGENCE_APPLY_IDENTITY_BEAM,
        "convergence_apply_mailbox" => CONVERGENCE_APPLY_MAILBOX_BEAM,
        "convergence_apply_pdict" => CONVERGENCE_APPLY_PDICT_BEAM,
        "selected_process_dictionary" => SELECTED_PROCESS_DICTIONARY_BEAM,
        "convergence_apply_exception" => CONVERGENCE_APPLY_EXCEPTION_BEAM,
        "convergence_fun_identity" => CONVERGENCE_FUN_IDENTITY_BEAM,
        "convergence_fun_lifecycle" => CONVERGENCE_FUN_LIFECYCLE_BEAM,
        "convergence_fun_gen_v1" => CONVERGENCE_FUN_GEN_V1_BEAM,
        "convergence_fun_gen_v2" => CONVERGENCE_FUN_GEN_V2_BEAM,
        "convergence_fun_dist" => CONVERGENCE_FUN_DIST_BEAM,
        "convergence_hosted_application" => CONVERGENCE_HOSTED_APPLICATION_BEAM,
        "convergence_mixed_target" => CONVERGENCE_MIXED_TARGET_BEAM,
        "native_boundary_mixed" => include_bytes!("../fixtures/native_boundary_mixed.beam"),
        "native_resource_shutdown" => include_bytes!("../fixtures/native_resource_shutdown.beam"),
        "native_tls_shutdown" => include_bytes!("../fixtures/native_tls_shutdown.beam"),
        "convergence_mixed_target_v2" => CONVERGENCE_MIXED_TARGET_V2_BEAM,
        "convergence_priority_messages" => CONVERGENCE_PRIORITY_MESSAGES_BEAM,
        other => panic!(
            "unknown fixture: {other:?}; known fixtures: {known:?}",
            known = list_fixtures()
        ),
    }
}

/// Returns the committed `deep_SUITE.cfg` bytes -- the Common Test
/// `ct:require`/`ct:get_config` config file consumed by `deep_SUITE`'s
/// `tc_config` case (it asserts `ct:get_config(deep_key) == grpval`). Not a
/// `.beam`; a `{Key, Value}.`-term file passed to `ct_run -config <path>`.
///
/// O(1): returns a compile-time-embedded `&'static [u8]`.
pub fn deep_suite_cfg_bytes() -> &'static [u8] {
    DEEP_SUITE_CFG
}

/// Returns the `.cfg` config file for the `discovery_SUITE` Common Test suite.
/// Contains `{discovery_key, discovery_val}.` -- the required config entry
/// exercised by `tc_config_require` via `ct:get_config(discovery_key)`.
/// Not a `.beam`; a `{Key, Value}.`-term file passed to `ct_run -config <path>`.
///
/// O(1): returns a compile-time-embedded `&'static [u8]`.
pub fn discovery_suite_cfg_bytes() -> &'static [u8] {
    DISCOVERY_SUITE_CFG
}

/// Returns the committed `relup` bytes (the `systools:make_relup` output for
/// the `r3_relup_app` v1 -> v2 upgrade). Not a `.beam`; a `file:consult/1`-
/// readable upgrade-script term generated by `sources/r3_make_relup.escript`.
///
/// O(1): returns a compile-time-embedded `&'static [u8]`.
pub fn r3_relup_bytes() -> &'static [u8] {
    R3_RELUP_DATA
}

/// Returns the committed `RELEASES` registry bytes (the
/// `release_handler`-format registry recording the v1 release as `permanent`
/// and the v2 release as `unpacked`). Generated by
/// `sources/r3_make_relup.escript`.
///
/// O(1): returns a compile-time-embedded `&'static [u8]`.
pub fn r3_releases_bytes() -> &'static [u8] {
    R3_RELEASES_DATA
}

/// C BEAM `RELEASES`-byte oracle snapshots for the release lifecycle
/// differential. Each variant maps to one `RELEASES` write transition the
/// `release_handler` state machine produces, captured by
/// `sources/r4_make_oracle.escript` running the identical lifecycle on the
/// pinned OTP 29.0.5.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum R4ReleasesStep {
    /// `[v2 unpacked, v1 permanent]` -- the post-`set_unpacked` / pre-install
    /// state (`do_unpack_release` prepends the new release as `unpacked`).
    SetUnpacked,
    /// `[v2 permanent, v1 old]` -- after `make_permanent(v2)`
    /// (`do_make_permanent` -> `set_status(permanent)`: the prior permanent
    /// becomes `old`).
    MakePermanent,
    /// `[v2 old, v1 permanent]` -- after the fallback `reboot_old_release(v1)`
    /// (`do_reboot_old_release` -> `set_status(permanent)`: v1 back to
    /// permanent, v2 demoted to `old`).
    Fallback,
}

/// Returns the committed C BEAM `RELEASES`-byte oracle for one lifecycle
/// transition (see [`R4ReleasesStep`]).
///
/// O(1): returns a compile-time-embedded `&'static [u8]`.
pub fn r4_releases_oracle_bytes(step: R4ReleasesStep) -> &'static [u8] {
    match step {
        R4ReleasesStep::SetUnpacked => R4_RELEASES_SET_UNPACKED_DATA,
        R4ReleasesStep::MakePermanent => R4_RELEASES_MAKE_PERMANENT_DATA,
        R4ReleasesStep::Fallback => R4_RELEASES_FALLBACK_DATA,
    }
}

/// Returns the on-disk path to the named fixture's `.beam` file.
///
/// The path is derived from `CARGO_MANIFEST_DIR` at build time and is stable
/// across `cargo` invocations. Useful for tests that load via the filesystem
/// rather than embedded bytes.
///
/// O(1): constructs a `PathBuf` from a compile-time string; no filesystem
/// access occurs.
///
/// # Panics
///
/// Panics if `name` is not a known fixture (same discipline as `fixture_bytes`).
/// Note: this only supports flat fixture names. For OTP fixtures (paths like
/// `otp/gen_server`), use `fixture_bytes` and `Vm::load_bytes` instead.
pub fn fixture_path(name: &str) -> PathBuf {
    // Validate that the name is known before constructing the path.
    // This keeps the failure mode consistent with fixture_bytes.
    let _ = fixture_bytes(name);
    let manifest_dir = env!("CARGO_MANIFEST_DIR");
    PathBuf::from(manifest_dir)
        .join("fixtures")
        .join(format!("{name}.beam"))
}

/// Returns primary fixture names in deterministic (sorted) order.
///
/// Secondary generations that declare the same BEAM module as another fixture
/// remain available through [`fixture_bytes`] but are omitted here. Consumers
/// that build a module registry need one entry per module name.
///
/// O(1): returns a reference to a `&'static` slice of string literals.
pub fn list_fixtures() -> &'static [&'static str] {
    // convergence_fun_gen_v1 and convergence_fun_gen_v2 both declare
    // -module(convergence_fun_gen) and are intentionally reachable only
    // through fixture_bytes / fixture_path: the lifecycle differential
    // installs both with code:load_binary/3 and must not find a
    // convergence_fun_gen.beam to autoload.
    // delete_reload_target_v2 declares the same module and is intentionally
    // available only through fixture_bytes("delete_reload_target_v2").
    // dreamvm_rolling_sentinel_v2 is intentionally absent from list_fixtures().
    // It shares the module name `dreamvm_rolling_sentinel` with the v1 fixture;
    // including it would cause registry_iter_is_deterministic_and_complete in
    // dreamvm-loader to fail (two fixtures, one module name -> registry count < list
    // count). Access v2 bytes via fixture_bytes("dreamvm_rolling_sentinel_v2").
    // r3_relup_server_v2 is intentionally absent from list_fixtures() for
    // the same reason as dreamvm_rolling_sentinel_v2: it shares the module
    // name `r3_relup_server` with the v1 fixture, so including it would make
    // the loader registry-determinism test see two fixtures for one module.
    // Access v2 bytes via fixture_bytes("r3_relup_server_v2").
    // systools_relup_mod_v2 is intentionally absent from list_fixtures():
    // it shares the module name `systools_relup_mod` with the v1 fixture
    // (same reason as r3_relup_server_v2), so listing it would make the
    // loader registry-determinism test see two fixtures for one module.
    // Access its bytes via fixture_bytes("systools_relup_mod_v2").
    // The minimal flat `crypto` probe and pinned OTP `crypto` share a module.
    // Keep the probe reachable through fixture_bytes/fixture_path("crypto"),
    // and list only the canonical OTP module for registry construction.
    &[
        "Elixir.PortedNif.Native",
        "alloc_pressure_probe",
        "application_get_env_probe",
        "apply_intercept_dispatch_test",
        "arith",
        "async_bif_trap",
        "base64_differential",
        "bif0_dispatch_perf",
        "bif_reduction_cost",
        "bignum_arith",
        "bignum_inline",
        "bignum_literal",
        "bin_construct",
        "bin_construct_bits",
        "bin_match",
        "bin_match_bits",
        "binary_scanner_reuse",
        "bitstring_badarg",
        "bitstring_predicates",
        "boot_action_native_fiber",
        "bounded_document_perf",
        "bounded_document_perf_native",
        "bounded_io_parity",
        "bs_float_match",
        "bs_match_fail_restore",
        "bs_match_field_size",
        "bs_match_huge_tail",
        "bs_skip_utf_test",
        "bs_test_tail2_fixture",
        "bs_u64_fastpath",
        "c12_sup_gen_server_driver",
        "cacerts_vm_isolation_probe",
        "call_ext_append_probe",
        "cfg_reload_cb",
        "cfg_reload_cb_v2",
        "cfg_reload_driver",
        "cfg_reload_driver_v2",
        "closure_spawn_runs",
        "compare",
        "comparison_bif_sites",
        "compiled_magic_ref_test",
        "compressed_loader",
        "cons_ops_test",
        "context_reductions",
        "conv_bif_oracle",
        "convergence_apply_exception",
        "convergence_apply_identity",
        "convergence_apply_mailbox",
        "convergence_apply_pdict",
        "convergence_fun_dist",
        "convergence_fun_identity",
        "convergence_fun_lifecycle",
        "convergence_hosted_application",
        "convergence_mixed_target",
        "convergence_priority_messages",
        "counters_magic_ref_etf",
        "cover_compiled",
        "cprof_driver",
        "cross_module_ho_fun_callee",
        "cross_module_ho_fun_caller",
        "cross_module_try_callee",
        "cross_module_try_caller",
        "crypto_aead_selected",
        "crypto_chacha_decrypt_perf",
        "crypto_info_completeness",
        "crypto_negative_key_integer",
        "crypto_pbkdf2_errors",
        "crypto_streaming_oracle",
        "crypto_wrapper_taxonomy",
        "ct_hooks_cth",
        "ct_util_probe",
        "d1c_stub",
        "dbg_tpl_empty_ms",
        "dbg_trace_smoke",
        "debug_line_compiled",
        "deep_SUITE",
        "delete_reload_target",
        "dets_probe",
        "dirty_cpu_schedulers_online",
        "dist_monitor_failure_probe",
        "dist_spawn_placement_probe",
        "dream_inet_socket_opts_probe",
        "dream_socket_ip_structured_opts_probe",
        "dream_socket_option_table_probe",
        "dream_socket_sockaddr_ctype_probe",
        "dream_trace_pattern_profile_probe",
        "dreamvm_native_get_state_mailbox",
        "dreamvm_rolling_sentinel",
        "eep76_priority_msg_test",
        "embedded_shutdown_hook",
        "eprof_driver",
        "erl_debugger_attach_test",
        "erl_debugger_autohit_test",
        "erl_debugger_breakpoints_test",
        "error_handler_flag",
        "erts_internal_integer_oracle",
        "ets_basic_test",
        "ets_binding_scope_probe",
        "ets_fixation_exit_perf",
        "ets_foldl_deep_acc_test",
        "ets_foldl_receive_park_test",
        "ets_foldl_tail_call_resume_test",
        "ets_magic_ref_test",
        "ets_match_bindings_test",
        "ets_match_spec_nesting_probe",
        "ets_slot_rank_perf",
        "eunit_framework_driver",
        "exc_sweep",
        "exceptions",
        "export_table_gate",
        "factorial",
        "factorial_no_type_opt",
        "fairness_balanced",
        "fairness_length",
        "fairness_producer_consumer",
        "fairness_spawn_burst",
        "fib",
        "fiber_via_registry",
        "file_bif_test",
        "float_arith",
        "foldl_closure_env_test",
        "fprof_driver",
        "fun_call_test",
        "fun_roundtrip_apply_test",
        "function_clause_test",
        "g1_app",
        "g1_counter",
        "g1_crasher",
        "g1_supervisor",
        "g1_supervisor_drv",
        "g1b_driver",
        "g1d_statem",
        "g1d_sup_driver",
        "g1d_sup_probe",
        "g1d_sup_smoke",
        "g3_cc_error_test",
        "g3_cc_exception_test",
        "g3_cc_undef_test",
        "g3_code_change_test",
        "g3_statem_cc_test",
        "g4_max_restart_driver",
        "g4_max_restart_sup",
        "g5_one_for_all_driver",
        "g5_one_for_all_sup",
        "g5_rest_for_one_driver",
        "g5_rest_for_one_sup",
        "g5_simple_one_for_one_driver",
        "g5_simple_one_for_one_sup",
        "g6_crash_intensity_driver",
        "g6_crash_intensity_sup",
        "g6_self_crasher",
        "g6_statem_adv_enter_loop",
        "g6_statem_adv_event_timeout",
        "g6_statem_adv_format_status",
        "g6_statem_adv_named_timeouts",
        "g6_statem_adv_next_event_order",
        "g6_statem_adv_postpone_order",
        "g6_statem_adv_repeat_state",
        "g6_statem_adv_state_enter",
        "g6_statem_adv_state_timeout",
        "g6_statem_adv_stop_and_reply",
        "g6_statem_hef",
        "g6_statem_next_event",
        "g6_statem_postpone",
        "g6_statem_state_enter",
        "g6_statem_timeouts",
        "gc_stats_probe",
        "gc_stress",
        "gen_event_probe",
        "get_map_elements_sequential",
        "global",
        "groups_SUITE",
        "guards",
        "heap_need_probe",
        "hibernate_entry",
        "hibernate_reclaim",
        "ho_bif_oracle",
        "ho_bif_oracle_ext",
        "ho_bif_preempt",
        "hooks_SUITE",
        "httpc_client_deep",
        "httpc_surface",
        "httpd_cgi_probe",
        "httpd_esi_callbacks",
        "httpd_modchain_probe",
        "httpd_serve_probe",
        "inets_probe",
        "inets_with_active_check",
        "init_get_argument_probe",
        "init_started_gate",
        "jit_bitmatch",
        "jit_nested_external_a",
        "jit_nested_external_b",
        "jit_nested_external_drv",
        "jit_small_multiply",
        "json_decode_unicode",
        "json_differential",
        "json_encode2_decode3",
        "jump_test",
        "kill_uncatchable_in_receive",
        "list_to_tuple_selected",
        "lists_ho_oracle",
        "lists_parity_edges",
        "lists_seq_admission_perf",
        "lists_sequence_boundaries",
        "lists_subtract_roots_perf",
        "loader_candidate_oracle",
        "logger_calls",
        "logger_olp_probe",
        "mailbox_await_selected",
        "mailbox_cap_fifo_intact",
        "mailbox_cap_overflow",
        "map_compare",
        "map_enum_tuplekey",
        "map_large_iteration",
        "map_ops_test",
        "map_snapshot_perf",
        "map_term_order_diff",
        "maps_advanced_diff",
        "maps_fold_throw_probe",
        "maps_iterator_fun",
        "max_heap_size_flag",
        "max_heap_size_mailbox_accounting",
        "max_heap_size_mailbox_flood",
        "max_heap_size_monitor_down",
        "max_heap_size_offheap_mailbox",
        "meck_apply_fun_trap_test",
        "memory_query_parity",
        "named_boot_probe",
        "native_app_env_facade_probe",
        "native_boundary_mixed",
        "native_event_handler",
        "native_gen_server_transaction",
        "native_get_state_probe",
        "native_ho_native_callback",
        "native_ho_native_target",
        "native_records",
        "native_resource_shutdown",
        "native_spawn_contract",
        "native_sys_service",
        "native_tls_shutdown",
        "native_wrapper_call",
        "nested_ho_bif_test",
        "nested_receive_saveptr",
        "net_kernel_value_probe",
        "nif_convert_fixture",
        "nif_resource_fixture",
        "node_eval_probe",
        "node_import_probe",
        "observed_gc",
        "on_demand_registrar_probe",
        "on_load_fail",
        "on_load_ok",
        "os_cmd_trap_parity",
        "os_mon_callback_probe",
        "otp/application",
        "otp/application_controller",
        "otp/base64",
        "otp/binary",
        "otp/code",
        "otp/crypto",
        "otp/dict",
        "otp/erl_tracer",
        "otp/erlang",
        "otp/error_logger",
        "otp/erts_internal",
        "otp/ets",
        "otp/gen",
        "otp/gen_event",
        "otp/gen_server",
        "otp/gen_statem",
        "otp/io",
        "otp/io_lib",
        "otp/json",
        "otp/lists",
        "otp/logger",
        "otp/logger_backend",
        "otp/logger_config",
        "otp/logger_filters",
        "otp/logger_olp",
        "otp/maps",
        "otp/proc_lib",
        "otp/proplists",
        "otp/sets",
        "otp/string",
        "otp/supervisor",
        "otp/sys",
        "otp/unicode",
        "otp/unicode_util",
        "otp/uri_string",
        "parallel_pool_apply_test",
        "password_argon2_stub",
        "password_bcrypt_stub",
        "password_fairness_probe",
        "pending_spawn_suspend",
        "pending_trap_resume",
        "phx_channel_stress",
        "ping_pong_bench",
        "portable_hash_sites",
        "prim_file_list_dir_warning",
        "proc_info_self_my_info",
        "process_bifs_selected",
        "process_edge_parity_probe",
        "process_flag_heap_policy",
        "process_flag_selected",
        "process_info_cross_list",
        "process_info_cross_o4b",
        "process_info_cross_o4c",
        "process_info_cross_stacktrace",
        "process_info_selected_transport",
        "process_info_self_list_dict",
        "purge_live_frame",
        "put_record_test",
        "r2_sys_chain_driver",
        "r2_sys_gen_server",
        "r2_sys_gen_statem",
        "r2_sys_supervisor",
        "r3_install_release_driver",
        "r3_relup_app",
        "r3_relup_server",
        "r3_relup_sup",
        "r4_releases_lifecycle_driver",
        "raise_reraise_test",
        "ranch_acceptor_model_echo",
        "rand_max_parity",
        "rec_hold",
        "rec_mutual",
        "rec_raise",
        "rec_saved_y",
        "recv_marker_test",
        "ref_reply_match",
        "register_storage_pressure",
        "registered_name_monitor_identity",
        "release_restart_intercept_test",
        "remote_call_probe_helper",
        "remote_monitor_unnamed",
        "removed_get_stacktrace_probe",
        "resource_reference_test",
        "resource_table_diagnostics",
        "ring",
        "run_queue_probe",
        "runtime_authority_routes",
        "scheduler_binding_probe",
        "select_arity_test",
        "selected_call_trace",
        "selected_call_trace_peer",
        "selected_ceil_oracle",
        "selected_counters_magic_ref",
        "selected_custom_tracer",
        "selected_exception_trace",
        "selected_inbox_timer_authority",
        "selected_mesh_monitor",
        "selected_name_export_observation",
        "selected_persistent_term_hybrid_detach",
        "selected_port_build_retirement",
        "selected_process_dictionary",
        "selected_receive_candidate_source_stability",
        "selected_self_gc_settlement",
        "selected_send_destinations",
        "selected_spawn_opt_oracle",
        "selected_yield_settlement",
        "self_node_routing",
        "seq_trace_events",
        "shutdown_drain_hooks",
        "sieve",
        "signal_drain_sites",
        "skip_split_SUITE",
        "ssh_kexinit_decode",
        "statem_call_timeout_async",
        "statem_hibernate_slots",
        "statem_state_timeout_postpone",
        "statistics_profile_probe",
        "string_differential",
        "subsys_counters",
        "sup_infinity_accept_child",
        "sup_infinity_accept_driver",
        "sup_infinity_accept_sup",
        "system_monitor_large_heap",
        "system_monitor_long_gc",
        "system_monitor_long_message_queue",
        "system_monitor_long_schedule",
        "system_task_liveness",
        "systools_make_relup_driver",
        "systools_make_script_driver",
        "systools_relup_extra",
        "systools_relup_mod",
        "tcp_active_controlling_process_probe",
        "tcp_active_idle_park_liveness",
        "tcp_active_once_probe",
        "tcp_active_wait_infinity_probe",
        "tcp_active_with_trap_waiting",
        "tcp_client_active_probe",
        "tcp_two_active_sockets_probe",
        "telemetry_attach_many_probe",
        "telemetry_handler_fire_probe",
        "term_call_ext_effect_probe",
        "term_call_ext_effect_target",
        "time_offset_monitor_oracle",
        "timetrap_SUITE",
        "tpl_bare_local",
        "tpl_tail_call",
        "tpl_whitelist",
        "tpl_xmod_callee",
        "tpl_xmod_driver",
        "tprof_driver",
        "trace_events",
        "trace_info_readback",
        "trace_matchspec",
        "trace_o2_events",
        "trace_pattern_count",
        "trace_port_lifecycle",
        "trace_self_gc",
        "trace_session_smoke",
        "trace_sol_events",
        "trace_sos_events",
        "trim_test",
        "trivial_SUITE",
        "try_after_reraise_class",
        "try_catch_test",
        "unicode_conv_wrapper",
        "unlink_ack_protocol",
        "unlink_kill_sever",
        "update_record_test",
        "uri_string_differential",
        "wait_timeout_test",
        "waiting_suspend",
        "writable_binary",
        "xrec_defs",
        "xrec_user",
    ]
}

/// Returns fixture bytes for a named OTP behaviour module.
///
/// Convenience wrapper over `fixture_bytes("otp/<name>")`.
/// Returns `None` if the name is not a recognised OTP fixture.
/// Unlike `fixture_bytes`, this function does not panic -- it returns
/// `None` for unknown names so callers can enumerate gracefully.
pub fn otp_fixture_bytes(name: &str) -> Option<&'static [u8]> {
    match name {
        "gen_server" => Some(OTP_GEN_SERVER_BEAM),
        "gen" => Some(OTP_GEN_BEAM),
        "gen_event" => Some(OTP_GEN_EVENT_BEAM),
        "gen_statem" => Some(OTP_GEN_STATEM_BEAM),
        "proc_lib" => Some(OTP_PROC_LIB_BEAM),
        "supervisor" => Some(OTP_SUPERVISOR_BEAM),
        "application" => Some(OTP_APPLICATION_BEAM),
        "application_controller" => Some(OTP_APPLICATION_CONTROLLER_BEAM),
        "code" => Some(OTP_CODE_BEAM),
        "crypto" => Some(OTP_CRYPTO_BEAM),
        "dict" => Some(OTP_DICT_BEAM),
        "error_logger" => Some(OTP_ERROR_LOGGER_BEAM),
        "erlang" => Some(OTP_ERLANG_BEAM),
        "erts_internal" => Some(OTP_ERTS_INTERNAL_BEAM),
        "ets" => Some(OTP_ETS_BEAM),
        "logger" => Some(OTP_LOGGER_BEAM),
        "lists" => Some(OTP_LISTS_BEAM),
        "erl_tracer" => Some(OTP_ERL_TRACER_BEAM),
        "maps" => Some(OTP_MAPS_BEAM),
        "ordsets" => Some(OTP_ORDSETS_BEAM),
        "gb_trees" => Some(OTP_GB_TREES_BEAM),
        "gb_sets" => Some(OTP_GB_SETS_BEAM),
        "io" => Some(OTP_IO_BEAM),
        "io_lib" => Some(OTP_IO_LIB_BEAM),
        "base64" => Some(OTP_BASE64_BEAM),
        "json" => Some(OTP_JSON_BEAM),
        "uri_string" => Some(OTP_URI_STRING_BEAM),
        "string" => Some(OTP_STRING_BEAM),
        "unicode" => Some(OTP_UNICODE_BEAM),
        "binary" => Some(OTP_BINARY_BEAM),
        "proplists" => Some(OTP_PROPLISTS_BEAM),
        "unicode_util" => Some(OTP_UNICODE_UTIL_BEAM),
        "sets" => Some(OTP_SETS_BEAM),
        "logger_config" => Some(OTP_LOGGER_CONFIG_BEAM),
        "logger_backend" => Some(OTP_LOGGER_BACKEND_BEAM),
        "logger_filters" => Some(OTP_LOGGER_FILTERS_BEAM),
        "logger_olp" => Some(OTP_LOGGER_OLP_BEAM),
        "sys" => Some(OTP_SYS_BEAM),
        _ => None,
    }
}

/// Returns the names of all OTP fixture modules in sorted order.
///
/// O(1): returns a reference to a `&'static` slice.
pub fn list_otp_fixtures() -> &'static [&'static str] {
    &[
        "application",
        "application_controller",
        "base64",
        "binary",
        "code",
        "crypto",
        "dict",
        "erl_tracer",
        "erlang",
        "error_logger",
        "erts_internal",
        "ets",
        "gb_sets",
        "gb_trees",
        "gen",
        "gen_event",
        "gen_server",
        "gen_statem",
        "io",
        "io_lib",
        "json",
        "lists",
        "logger",
        "logger_backend",
        "logger_config",
        "logger_filters",
        "logger_olp",
        "maps",
        "ordsets",
        "proc_lib",
        "proplists",
        "sets",
        "string",
        "supervisor",
        "sys",
        "unicode",
        "unicode_util",
        "uri_string",
    ]
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn list_fixtures_returns_expected_names_in_sorted_order() {
        let names = list_fixtures();
        // Assert the useful registry invariants instead of coupling the test to
        // a fixture count that changes whenever coverage grows.
        assert!(!names.is_empty(), "fixture registry must not be empty");
        let mut sorted = names.to_vec();
        sorted.sort_unstable();
        assert_eq!(
            names,
            sorted.as_slice(),
            "fixture names must be in sorted order"
        );
        sorted.dedup();
        assert_eq!(
            sorted.len(),
            names.len(),
            "fixture registry must not register a name twice; got {names:?}"
        );
        // Spot-check key names.
        assert!(names.contains(&"factorial"), "must include factorial");
        assert!(names.contains(&"g1_counter"), "must include g1_counter");
        assert!(
            names.contains(&"otp/gen_server"),
            "must include otp/gen_server"
        );
        assert!(
            names.contains(&"otp/supervisor"),
            "must include otp/supervisor"
        );
    }

    #[test]
    fn list_otp_fixtures_returns_names_in_sorted_order() {
        let names = list_otp_fixtures();
        let mut sorted = names.to_vec();
        sorted.sort_unstable();
        assert_eq!(
            names,
            sorted.as_slice(),
            "OTP fixture names must be in sorted order"
        );
    }

    #[test]
    fn fixture_bytes_factorial_starts_with_beam_magic() {
        let bytes = fixture_bytes("factorial");
        assert!(!bytes.is_empty(), "factorial.beam must be non-empty");
        assert!(
            bytes.starts_with(b"FOR1"),
            "factorial.beam must start with BEAM IFF magic b\"FOR1\", got {:?}",
            &bytes[..bytes.len().min(4)]
        );
    }

    #[test]
    fn fixture_bytes_all_fixtures_are_non_empty_and_valid_beam() {
        for &name in list_fixtures() {
            let bytes = fixture_bytes(name);
            assert!(!bytes.is_empty(), "{name}.beam must be non-empty");
            assert!(
                bytes.starts_with(b"FOR1") || bytes.starts_with(b"\x1f\x8b\x08"),
                "{name}.beam must use BEAM IFF or compiler gzip framing"
            );
        }
    }

    #[test]
    fn fixture_path_factorial_ends_with_expected_suffix_and_file_exists() {
        let path = fixture_path("factorial");
        assert!(
            path.ends_with("fixtures/factorial.beam"),
            "fixture_path(\"factorial\") should end with fixtures/factorial.beam, got {path:?}"
        );
        assert!(
            path.exists(),
            "fixture_path(\"factorial\") must point to an existing file: {path:?}"
        );
    }

    #[test]
    fn process_model_and_system_monitor_fixtures_are_registered() {
        // These fixtures are reachable via `fixture_bytes()` and have committed
        // sources + `.beam` outputs, but were never added to `list_fixtures()`.
        // That omission let them escape the registry-driven coverage tests
        // (valid-BEAM, disk-existence) and the loader's registry-completeness
        // gate. They have distinct module names, so registering them is safe.
        for &name in &[
            "unlink_ack_protocol",
            "error_handler_flag",
            "max_heap_size_flag",
            "max_heap_size_monitor_down",
            "system_monitor_large_heap",
            "system_monitor_long_gc",
            "system_monitor_long_schedule",
            "system_monitor_long_message_queue",
        ] {
            assert!(
                list_fixtures().contains(&name),
                "{name:?} is reachable via fixture_bytes() but missing from \
                 list_fixtures(); registry coverage tests never see it"
            );
        }
    }

    #[test]
    fn every_flat_fixture_exists_on_disk_and_otp_fixtures_resolve() {
        // Drive coverage off `list_fixtures()` itself rather than a hardcoded
        // parallel list. A hardcoded list silently drifts: a fixture added to
        // the registry but omitted from the list escapes disk-existence
        // coverage. Iterating the registry closes that gap and matches the
        // scope doc's "Definition of done": every name `list_fixtures()`
        // returns resolves on disk.
        //
        // `fixture_path` panics on OTP-namespaced names (paths like
        // `otp/gen_server` carry a slash and are loaded via embedded bytes),
        // so split the two cases: flat names go through `fixture_path` (which
        // proves the on-disk `.beam` exists); OTP names resolve their on-disk
        // path under `fixtures/otp/` directly.
        let manifest_dir = env!("CARGO_MANIFEST_DIR");
        for &name in list_fixtures() {
            if let Some(otp_name) = name.strip_prefix("otp/") {
                let path = PathBuf::from(manifest_dir)
                    .join("fixtures")
                    .join("otp")
                    .join(format!("{otp_name}.beam"));
                assert!(
                    path.exists(),
                    "OTP fixture {name:?} must point to an existing file: {path:?}"
                );
            } else {
                let path = fixture_path(name);
                assert!(
                    path.exists(),
                    "fixture_path({name:?}) must point to an existing file: {path:?}"
                );
            }
        }
    }

    #[test]
    fn otp_fixture_bytes_all_modules_are_valid_beam() {
        for &name in list_otp_fixtures() {
            let bytes = otp_fixture_bytes(name)
                .unwrap_or_else(|| panic!("otp_fixture_bytes({name:?}) must return Some"));
            assert!(!bytes.is_empty(), "otp/{name}.beam must be non-empty");
            assert!(
                bytes.starts_with(b"FOR1"),
                "otp/{name}.beam must start with BEAM IFF magic b\"FOR1\""
            );
        }
    }

    #[test]
    #[should_panic(expected = "unknown fixture")]
    fn fixture_bytes_panics_on_unknown_name() {
        let _ = fixture_bytes("unknown");
    }

    #[test]
    #[should_panic(expected = "unknown fixture")]
    fn fixture_path_panics_on_unknown_name() {
        let _ = fixture_path("unknown");
    }
}
