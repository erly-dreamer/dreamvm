//! `dreamvm-bif-erlang`: `erlang:` module BIFs, v0.2.
// Per ADR 0009: safe Rust is the default; `unsafe` requires a per-crate
// feature gate with benchmark evidence (>=20% on a realistic workload).
// This crate has no unsafe code and enforces that at compile time.
#![forbid(unsafe_code)]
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
mod decode_packet;
mod dispatch;
mod dist_ctrl;
mod erts_debug;
mod erts_internal;
mod exc;
pub mod export_registry;
mod int_fast;
pub(crate) mod io_format;
pub mod lifecycle;
mod math_mod;
pub mod msacc;
mod numeric;
pub mod os_info;
mod phash2;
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
mod zlib_mod;

pub use dispatch::{BIF_REGISTRY, BifEntry, BifEntryView, BifFn, BifTable, ExtBifEntry};
pub use export_registry::ExportRegistry;
pub use int_fast::IntFastOp;
pub use lifecycle::{
    HaltAction, NetKernelStartReq, NodeFlagChange, drain_disconnect_requests,
    drain_net_kernel_start_requests, drain_node_flag_changes, get_default_cookie,
    parse_halt_options, parse_halt_status, request_net_kernel_start, update_node_pool,
};
pub use process::{
    CANCEL_TIMER_COST,
    DEMONITOR1_COST,
    DEMONITOR2_COST,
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
    ProcessBifEntry,
    ProcessBifFn,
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

// Boot-time installer for the standard_io / standard_error default encoding
// (`unicode` under a valid installed UTF-8 locale, else `latin1`). The daemon
// probes the host locale codeset once at boot and calls this, mirroring
// `dreamvm-bif-file::set_native_name_encoding`. See `io_format`'s
// "Boot-installed standard_io / standard_error default encoding" section.
pub use io_format::set_stdio_default_encoding_unicode;
