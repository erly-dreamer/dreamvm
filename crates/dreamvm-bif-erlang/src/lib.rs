//! BIF implementations for Erlang and closely related runtime modules.
//!
//! This crate contains arithmetic, comparison, process, tracing, code-loading,
//! binary, Unicode, regular-expression, terminal, and zlib operations used by
//! DREAM's BEAM runtime. BIFs are registered by module/function/arity and
//! resolved into a VM-local [`BifTable`] during startup.
//!
//! Most BIF bodies use `#[dreamvm_bif_macro::bif]`. The macro generates the
//! scheduler wrapper, reduction-cost function, and link-time registration.
//! Operations that require a process table or an [`Env`](dreamvm_bif_traits::Env)
//! use the separate process-aware registries exported by this crate.
//!
//! ## Runtime boundaries
//!
//! The scheduler remains the owner of process state. Process-aware BIFs receive
//! that state through explicit traits and tables rather than reaching into the
//! interpreter. I/O-capable operations either return a trap for asynchronous
//! work or use the runtime-owned host abstractions for their subsystem.
//!
//! Safe Rust is the default. Two modules contain narrowly scoped FFI under ADR
//! 0021: `zlib_deflate_ffi` preserves live `deflateParams/3` stream semantics,
//! and `wcwidth_ffi` uses the same host `wcwidth(3)` behavior as OTP's terminal
//! code. The optional `c-pcre2` feature uses PCRE2 through its safe Rust wrapper
//! for regex features the default backend cannot represent.
//!
//! ## Verification
//!
//! Unit and integration tests cover dispatch shape and local invariants. Oracle
//! and differential tests compare BEAM-visible results with the OTP version
//! pinned by `mise.toml`. Run `cargo test -p dreamvm-bif-erlang`; enable
//! `c-pcre2` separately when changing the optional regex backend.

// Safe Rust is the default. The crate uses `unsafe_code = "deny"` so the two
// ADR 0021 FFI modules can open only their own audited blocks. No other module
// should contain unsafe code.

mod arith;
mod binary_mod;
mod bitwise;
pub mod breakpoint;
mod canonical_bifs;
mod checksum;
mod cmp;
mod counters;
pub mod debugger;
mod decode_packet;
mod dispatch;
mod dist_ctrl;
mod dreamvm_mod;
mod dreamvm_test;
mod erl_debugger;
mod erts_debug;
mod erts_internal;
mod exc;
pub mod export_registry;
mod int_fast;
pub(crate) mod io_format;
// VM-owned state named by `erlang:prepare_loading/2` reference handles.
// `dreamvm-interp` receives the typed owner explicitly for `finish_loading/1`.
pub mod lifecycle;
mod magic_ref;
mod math_mod;
pub mod msacc;
mod numeric;
pub mod os_info;
mod phash2;
pub mod prepared_code;
mod prim_buffer;
pub mod prim_tty;
pub mod process;
mod rand_mod;
mod re;
pub mod scheduler_wall_time;
pub mod seq_trace;
pub(crate) mod stdlib;
pub mod system_profile;
mod term_to_binary;
pub(crate) mod time_calendar;
pub mod trace;
mod type_tests;
mod unicode;
pub mod vm_registries;
mod wcwidth_ffi;
mod zlib_deflate_ffi;
mod zlib_mod;

pub use dispatch::{
    AppendOpDirectResult, BIF_REGISTRY, BifEntry, BifEntryView, BifFn, BifTable,
    dispatch_append_op_direct,
};
pub use dreamvm_test::native_module_present;
pub use export_registry::ExportRegistry;
pub use int_fast::IntFastOp;
pub use lifecycle::{
    ConnectReq, ConnectedPeers, HaltAction, NetKernelStartQueue, NetKernelStartReq, NodeFlagChange,
    connected_peers_snapshot, drain_net_kernel_start_requests, get_default_cookie,
    parse_halt_options, parse_halt_status, request_net_kernel_start, update_node_pool,
};
/// The scheduler-callable OS-signal watcher arming used by `Env::trap_signal`.
pub use stdlib::arm_signal_watcher;
// The process-aware BIF registration types live in `dreamvm-process` (shared
// with `dreamvm-bif-ssl`, which cannot depend on this crate). Re-exported here
// for backward compatibility with downstream consumers that referenced
// `dreamvm_bif_erlang::ProcessBifFn`.
pub use dreamvm_process::{ProcessBifFn, ProcessBifRegistration};
pub use process::{
    CANCEL_TIMER_COST,
    DEMONITOR1_COST,
    DEMONITOR2_COST,
    ENV_BIF_REGISTRY,
    // OTP 29.0 exit_signal/{2,3} cost.
    EXIT_SIGNAL_COST,
    EXIT2_COST,
    FUNCTION_EXPORTED_COST,
    // Process ownership and garbage-collection costs.
    GARBAGE_COLLECT0_COST,
    GROUP_LEADER0_COST,
    GROUP_LEADER2_COST,
    LINK_COST,
    MONITOR2_COST,
    MONITOR3_COST,
    PROCESS_BIF_REGISTRY,
    PROCESS_FLAG_COST,
    PROCESS_INFO_COST,
    ProcessBifEntryView,
    ProcessBifKind,
    ProcessBifTable,
    // Name-registry BIF costs.
    REGISTER_COST,
    REGISTERED_COST,
    // Core process BIF costs.
    SELF_COST,
    SEND_AFTER_COST,
    SEND_COST,
    // Spawn and messaging costs.
    SEND3_COST,
    SPAWN_COST,
    SPAWN_LINK_COST,
    UNLINK_COST,
    UNREGISTER_COST,
    WHEREIS_COST,
    // Cross-scheduler routing helpers exposed for the multi-scheduler integration
    // tests (the BIF bodies route a `CrossSchedSignal` when the target is owned by
    // a sibling scheduler; the tests drive these primitives across two real tables).
    bif_group_leader_2_inner,
    demonitor_impl,
    // Public helper for exit/2 signal dispatch (used by the signal-queue integration).
    do_exit_2,
    // Narrow seam for the interp's `process_info(self(), [...])` list-form
    // intercept (serves layer-6 keys the interp delegates).
    process_info_single_key,
};
pub use vm_registries::{VmRegistries, clear_current_vm, current_vm, set_current_vm};

// Rust-callable twins of term services implemented by this crate. `phash2`
// lets native code use BEAM's portable hash; the encoding surface exposes the
// same external-term options as `term_to_binary`.
pub use dreamvm_etf::MinorVersion;
pub use phash2::{phash2, phash2_range};
/// Rustler `Env::binary_to_term` compatibility plumbing.
///
/// DREAM-native BIFs should accept typed `dreamvm-nif` arguments. Runtime code
/// that owns ETF bytes should use
/// [`dreamvm_etf::binary_to_term_with_opts`] or
/// [`dreamvm_etf::binary_to_term_used_with_opts`]; BEAM code should call
/// `erlang:binary_to_term/1,2`.
#[doc(hidden)]
pub use term_to_binary::decode_nif_external_term;
pub use term_to_binary::{EncodeError, EncodeOptions, term_to_external};

// Boot-time installer for the standard_io / standard_error default encoding
// (`unicode` under a valid installed UTF-8 locale, else `latin1`). The daemon
// probes the host locale codeset once at boot and calls this, mirroring
// `dreamvm-bif-file::set_native_name_encoding`. See `io_format`'s
// "Boot-installed standard_io / standard_error default encoding" section.
pub use io_format::set_stdio_default_encoding_unicode;

// Boot-time installer for the node-wide printable-character range (`+pc
// latin1|unicode`). The daemon parses the `+pc` flag and calls this so
// `io:printable_range/0` reports it and the `~tp`/`~tP` heuristic honours it,
// mirroring `set_stdio_default_encoding_unicode` above.
pub use io_format::set_printable_range_unicode;
