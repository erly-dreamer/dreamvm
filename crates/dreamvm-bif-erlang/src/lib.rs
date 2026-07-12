//! `dreamvm-bif-erlang`: `erlang:` module BIFs, v0.2.
// Safe Rust is the default. The workspace forbids `unsafe`; this crate downgrades
// that to `unsafe_code = "deny"` (in `Cargo.toml`) so two audited modules can each
// open it with a narrow `#[allow(unsafe_code)]`:
// - `zlib_deflate_ffi` wraps libz-sys's `z_stream` for `zlib:deflateParams/3`
//   mid-stream continuity, the ONLY way to match OTP's live `deflateParams` (no
//   safe wrapper exists; the C zlib backend errors and the pure-Rust zlib-rs
//   backend is not byte-identical to OTP).
// - `wcwidth_ffi` calls the host libc `wcwidth(3)` for `prim_tty:wcwidth/1` so
//   REPL column math matches the same host's C BEAM glibc tables (no safe wrapper
//   exists; `unicode-width`'s UAX#11 disagrees with glibc).
// Both are necessary-FFI unsafe per ADR 0021, NOT perf-unsafe (ADR 0009). No
// `unsafe` appears anywhere else in the crate.
//!
//! ## What this crate is
//!
//! Native Rust implementations of the 18 `erlang:` BIFs exercised by the
//! factorial run path: integer arithmetic, integer comparison, two type-test
//! guards, and the three exception-raising BIFs.
//!
//! v0.2: all BIF bodies are written via `#[dreamvm_bif_macro::bif]` (ADR 0003).
//! The macro generates:
//! - `<name>_inner(arg1, ...) -> Result<Term, Exception>` -- the raw body.
//! - `<name>_cost(&arg1, ...) -> u32` -- the cost function.
//! - `<name>_bif<P, Proc>(process: &mut Proc, args: &[Term]) -> Term` -- the
//!   per-pool generic wrapper (P: SchedulingPolicy, Proc: BifProcess).
//!
//! The shim (`<name>_shim`) is submitted to the inventory via
//! `inventory::submit!{ BifRegistration { ... } }`. The `_bif` wrappers are
//! available for direct use by callers with a concrete `Proc` type.
//!
//! ## Dispatch model (v0.2+)
//!
//! Each `#[bif]`-annotated function emits an `inventory::submit!` at link
//! time. At VM startup, [`BifTable::new`] walks `inventory::iter()` and
//! builds a [`HashMap`] keyed by `(module, function, arity)` MFA. The
//! returned [`BifRef`] is an index into the table's internal Vec; it is
//! stable within a VM instance but re-resolved on restart.
//!
//! ## Layer
//!
//! Layer 6 (see ADR 0001 and `crates/xtask/src/main.rs::layer_map`). Depends
//! on `dreamvm-bif-traits` (layer 5), `dreamvm-term` (layer 4), and
//! `dreamvm-error` (layer 5). Does not depend on `dreamvm-interp`; the
//! dependency flows the other way.
//!
//! ## Runtime stance
//!
//! Sans-io. Pure function calls; no I/O, no async, no `tokio`. Per ADR 0002.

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
mod erl_debugger;
mod erts_debug;
mod erts_internal;
mod exc;
pub mod export_registry;
mod int_fast;
pub(crate) mod io_format;
// The `erlang:prepare_loading/2` loader-state registry: the handle is a
// REFERENCE (OTP `-opaque prepared_code() :: reference()`), and this is the
// state it names. `dreamvm-interp`'s `finish_loading/1` intercept consumes it.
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
    AppendOpDirectResult, BIF_REGISTRY, BifEntry, BifEntryView, BifFn, BifTable, ExtBifEntry,
    dispatch_append_op_direct,
};
pub use export_registry::ExportRegistry;
pub use int_fast::IntFastOp;
pub use lifecycle::{
    ConnectReq, ConnectedPeers, HaltAction, NetKernelStartReq, NodeFlagChange,
    clear_connect_pending, connected_peers_snapshot, drain_connect_requests,
    drain_disconnect_requests, drain_net_kernel_start_requests, drain_node_flag_changes,
    get_default_cookie, parse_halt_options, parse_halt_status, request_net_kernel_start,
    update_node_pool,
};
/// The scheduler-callable OS-signal watcher arming (v0.8 C7 `Env::trap_signal`).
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
    // v0.5 Phase 2 batch 5: group_leader + garbage_collect costs.
    GARBAGE_COLLECT0_COST,
    GARBAGE_COLLECT1_COST,
    GROUP_LEADER0_COST,
    GROUP_LEADER2_COST,
    LINK_COST,
    MONITOR2_COST,
    MONITOR3_COST,
    PROCESS_BIF_REGISTRY,
    PROCESS_FLAG_COST,
    PROCESS_INFO_COST,
    ProcessBifKind,
    ProcessBifTable,
    // v0.4 name registry BIF costs.
    REGISTER_COST,
    REGISTERED_COST,
    // Reduction costs for the migrated v0.2 BIFs (preserved for backward compat).
    SELF_COST,
    SEND_AFTER_COST,
    SEND_COST,
    // v0.3 BIF costs.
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

// v0.8 B6 term services: Rust-callable twins of the observability/codec BIFs,
// exposed at the same layer as the BIF bodies they share machinery with (the
// public interop crate re-exports these once it is born in B1). `phash2` lets
// native code join the BEAM cluster's portable-hash ring; the encode surface
// gives content-addressing / signing consumers the `term_to_binary` guarantees
// by name.
pub use dreamvm_etf::MinorVersion;
pub use phash2::{phash2, phash2_range};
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
