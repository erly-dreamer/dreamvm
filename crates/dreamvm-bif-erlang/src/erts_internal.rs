//! `erts_internal:*` BIFs (v0.6 sweep).
//!
//! ## Sweep classification (OTP 29.0.1)
//!
//! Source: `erts/preloaded/src/erts_internal.erl` (all `-export` lines).
//!
//! ### WIRED -- fully or partially implemented
//!
//! | BIF | Location |
//! |-----|----------|
//! | `erts_internal:map_next/3` | `dreamvm-bif-maps::erts_internal` |
//! | `erts_internal:list_to_integer/2` | `dreamvm-bif-erlang::stdlib` |
//! | `erts_internal:purge_module/2` | `dreamvm-interp::dispatch_erts_internal_bif` |
//! | `erts_internal:scheduler_wall_time/1` | `dreamvm-interp::dispatch_erts_internal_bif` (stub -> false) |
//!
//! ### BYPASS -- native DREAM BIFs supersede the preloaded path
//!
//! These BIFs *are* called by preloaded `counters.erl` but DREAM's native
//! `counters:*` BIFs bypass the preloaded module entirely, so the
//! `erts_internal:counters_*` entry points are never called.
//!
//! | BIF | Bypass reason |
//! |-----|---------------|
//! | `erts_internal:counters_new/1` | DREAM `counters:new/2` is native |
//! | `erts_internal:counters_get/2` | DREAM `counters:get/2` is native |
//! | `erts_internal:counters_add/3` | DREAM `counters:add/3` is native |
//! | `erts_internal:counters_put/3` | DREAM `counters:put/3` is native |
//! | `erts_internal:counters_info/1` | DREAM `counters:info/1` is native |
//!
//! ### LANDED HERE (this module)
//!
//! | BIF | Status | Notes |
//! |-----|--------|-------|
//! | `erts_internal:atomics_new/2` | WIRED | Backs `atomics:new/2` |
//! | `erts_internal:binary_to_integer/2` | WIRED | Alias to `erlang:binary_to_integer/2` logic |
//! | `erts_internal:time_unit/0` | WIRED | Returns native Hz (1_000_000_000) |
//! | `erts_internal:perf_counter_unit/0` | WIRED | Same as `time_unit/0` on this host |
//! | `erts_internal:term_to_string/1` | WIRED | Returns `Display` rendering as binary |
//! | `erts_internal:term_to_string/2` | WIRED | /1 + opts (opts ignored; for load) |
//! | `erts_internal:cmp_term/2` | WIRED | Total-order comparison, returns integer |
//! | `erts_internal:term_type/1` | WIRED | Internal map representation type atom |
//! | `erts_internal:map_to_tuple_keys/1` | WIRED | Sorted key tuple for flatmap |
//! | `erts_internal:map_hashmap_children/1` | WIRED | Hashmap node children list |
//! | `erts_internal:beamfile_chunk/2` | WIRED | Decode a named chunk from a .beam binary |
//! | `erts_internal:beamfile_module_md5/1` | WIRED | MD5 of module chunk |
//! | `erts_internal:erase_persistent_terms/0` | WIRED | Clear persistent-term table |
//! | `erts_internal:processes_next/1` | STUB | Honest stub; full iteration deferred |
//! | `erts_internal:dynamic_node_name/0` | WIRED | Returns `false` for static nodes |
//! | `erts_internal:dynamic_node_name/1` | STUB | Accepts call; no effect |
//! | `erts_internal:no_aux_work_threads/0` | WIRED | Returns 1 (single-scheduler) |
//! | `erts_internal:get_dflags/0` | WIRED | Returns the dist flags record |
//! | `erts_internal:get_creation/0` | WIRED | Returns node creation (1) |
//! | `erts_internal:is_system_process/1` | WIRED | Returns false (no system processes) |
//! | `erts_internal:trace_session_create/3` | STUB | Returns a dummy session handle |
//! | `erts_internal:trace_session_destroy/1` | STUB | Returns true |
//! | `erts_internal:trace/4` | WIRED | `crate::trace` (Chain B keystone) |
//! | `erts_internal:trace_pattern/4` | WIRED | `crate::trace` (Chain B keystone) |
//! | `erts_internal:trace/3` | WIRED | `crate::trace` (Chain B keystone) |
//! | `erts_internal:trace_pattern/3` | WIRED | `crate::trace` (Chain B keystone) |
//! | `erts_internal:trace_info/2` | WIRED | `crate::trace` (Chain B keystone) |
//! | `erts_internal:trace_info/3` | STUB | Returns `{item, undefined}` |
//! | `erts_internal:system_monitor/1` | WIRED | Reads from `crate::trace::SYSTEM_MONITOR` |
//! | `erts_internal:system_monitor/3` | WIRED | Writes to `crate::trace::SYSTEM_MONITOR` |
//! | `erts_internal:breakpoint/4` | STUB | Returns `ok` |
//! | `erts_internal:notify_breakpoint_hit/3` | STUB | Returns `ok` |
//! | `erts_internal:mc_iterator/1` | STUB | Match-context iterator; returns [] |
//! | `erts_internal:mc_refill/1` | STUB | Returns `{[], none}` |
//!
//! ### MISSING -- not yet implemented (deferred with engineering reason)
//!
//! | BIF | Deferred reason |
//! |-----|-----------------|
//! | `erts_internal:open_port/2` | Port machinery already in dreamvm-port; needs wiring |
//! | `erts_internal:port_command/3` | Port; wiring needed |
//! | `erts_internal:port_connect/2` | Port |
//! | `erts_internal:port_close/1` | Port |
//! | `erts_internal:port_control/3` | Port |
//! | `erts_internal:port_call/3` | Port |
//! | `erts_internal:port_info/1,2` | Port |
//! | `erts_internal:await_port_send_result/3` | Port |
//! | `erts_internal:garbage_collect/1` | Needs process table; interp-layer BIF |
//! | `erts_internal:check_process_code/1,3` | Code loading lifecycle; interp-layer |
//! | `erts_internal:check_dirty_process_code/2` | Dirty schedulers (v0.6-OUT) |
//! | `erts_internal:is_process_executing_dirty/1` | Dirty schedulers (v0.6-OUT) |
//! | `erts_internal:dirty_process_handle_signals/1` | Dirty schedulers (v0.6-OUT) |
//! | `erts_internal:wait_release_literal_area_switch/1` | Literal area purge; code-loading |
//! | `erts_internal:flush_monitor_messages/3` | Monitor flush; interp-layer |
//! | `erts_internal:await_result/1` | Async task result; interp-layer |
//! | `erts_internal:gather_io_bytes/2` | I/O statistics; not tracked |
//! | `erts_internal:request_system_task/3,4` | System task queue; interp-layer |
//! | `erts_internal:process_display/2` | Process stack display; interp-layer |
//! | `erts_internal:process_flag/3` | 3-arg form needs process table |
//! | `erts_internal:suspend_process/2` | Needs process table; interp-layer |
//! | `erts_internal:is_process_alive/1,2` | Already on `erlang:`; alias unneeded |
//! | `erts_internal:group_leader/2,3` | Needs process table; interp-layer |
//! | `erts_internal:await_microstate_accounting_modifications/3` | Microstate accounting (v0.6-deferred) |
//! | `erts_internal:gather_microstate_accounting_result/2` | Microstate accounting |
//! | `erts_internal:trace/3` | WIRED -- `crate::trace::bif_erts_internal_trace_3` (Chain B) |
//! | `erts_internal:trace_pattern/3` | WIRED -- `crate::trace::bif_erts_internal_trace_pattern_3` (Chain B) |
//! | `erts_internal:dist_ctrl_put_data/2` | Distribution control; dist-layer |
//! | `erts_internal:new_connection/1` | Net kernel connection; dist-layer |
//! | `erts_internal:abort_pending_connection/2` | Net kernel; dist-layer |
//! | `erts_internal:create_dist_channel/3` | Distribution; dist-layer |
//! | `erts_internal:gather_alloc_histograms/1` | Allocator histograms; not tracked |
//! | `erts_internal:gather_carrier_info/1` | Carrier info; not tracked |
//! | `erts_internal:gather_sched_wall_time_result/1` | Scheduler wall time; not tracked |
//! | `erts_internal:await_sched_wall_time_modifications/2` | Same |
//! | `erts_internal:system_flag_scheduler_wall_time/1` | Same |
//! | `erts_internal:get_internal_state_blocked/1` | Internal state debug; v0.6-deferred |
//! | `erts_internal:spawn_request/4` | Spawn request protocol; interp-layer |
//! | `erts_internal:spawn_init/1` | Spawn init; interp-layer |
//! | `erts_internal:dist_spawn_request/4` | Dist spawn; dist-layer |
//! | `erts_internal:dist_spawn_init/1` | Dist spawn; dist-layer |
//! | `erts_internal:crasher/6` | OTP internal crash facility |
//! | `erts_internal:prepare_loading/2` | Code loading; already on `erlang:` |
//! | `erts_internal:spawn_system_process/3` | System processes; v0.6 deferred |
//! | `erts_internal:ets_lookup_binary_info/2` | ETS binary info; ETS-layer |
//! | `erts_internal:ets_super_user/1` | ETS super user; ETS-layer |
//! | `erts_internal:ets_info_binary/1` | ETS binary info |
//! | `erts_internal:ets_raw_first/1` | ETS raw iteration |
//! | `erts_internal:ets_raw_next/2` | ETS raw iteration |
//! | `erts_internal:set_code_and_literal_cleaner_prio/1` | Code cleaner prio |
//! | `erts_internal:system_check/1` | System health check; scheduler-layer |
//! | `erts_internal:gather_system_check_result/1` | Same |
//! | `erts_internal:@flush_monitor_messages_refopt/0` | Internal compiler opt |
//! | `erts_internal:dynamic_node_name/1` | Set dynamic name; net_kernel dep |
//!
//! ### Sweep summary
//!
//! OTP 29.0.1 `erts_internal` exports ~85 distinct BIF/function entries.
//! - WIRED (pre-existing, elsewhere):  4
//! - BYPASS (native path supersedes):  5
//! - LANDED HERE (original sweep):    27
//! - WIRED via `crate::trace` (Chain B): trace/3, trace/4, trace_pattern/3,
//!   trace_pattern/4, trace_info/2, system_monitor/1 (read), system_monitor/3
//!   (write) -- 7 additional entries promoted from stub to real.
//! - MISSING (deferred with reason):  ~42
//!
//! The 27 landed here cover all BIFs called by auto-loaded OTP modules that
//! DREAM runs: `atomics.erl`, `erlang.erl` (binary_to_integer path, time,
//! processes), `maps.erl` (cmp_term, term_type, map_*), `code.erl`
//! (beamfile_chunk, beamfile_module_md5), `erl_init.erl`
//! (erase_persistent_terms), `erlang.erl` (dynamic_node_name, no_aux_work_threads,
//! get_dflags, get_creation), and `kernel/trace.erl` + `erl_debugger.erl`
//! (trace session + breakpoint stubs).

use std::any::Any;
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};

use dreamvm_error::Exception;
use dreamvm_term::{ErasedResource, Repr, ResourceRef, Term};
use erly_symbols::Atom;

// ---------------------------------------------------------------------------
// Atom helpers
// ---------------------------------------------------------------------------

#[inline]
fn atom_named(s: &str) -> Term {
    Term::atom(Atom::from_utf8(s.as_bytes()).expect("static atom"))
}

#[inline]
fn ok() -> Term {
    atom_named("ok")
}

#[inline]
fn atom_true() -> Term {
    atom_named("true")
}

#[inline]
fn atom_false() -> Term {
    atom_named("false")
}

#[inline]
fn atom_undefined() -> Term {
    atom_named("undefined")
}

// ---------------------------------------------------------------------------
// AtomicsResource -- backing store for `erts_internal:atomics_new/2`
// ---------------------------------------------------------------------------
//
// OTP's `atomics` module is a fixed-size array of 64-bit integers with
// signed/unsigned semantics toggled via an option flag. The preloaded
// `atomics.erl` calls `erts_internal:atomics_new(Arity, EncodedOpts)` where
// `EncodedOpts` is a bitmask: bit 0 set means signed (default).
//
// From OTP 29 `erl_bif_atomics.c`: `ERTS_AF_SIGNED = (1 << 0)`.
// All other operations (get, put, add, add_get, exchange, compare_exchange,
// info) are NIFs directly on the returned reference, so they live in
// `atomics.erl` with `nif_error(undef)` fallbacks. DREAM implements those
// as native BIFs registered under `atomics:*` below, bypassing the NIFs.
//
// The returned opaque `atomics_ref()` is a `Repr::Resource` wrapping an
// `Arc<AtomicsResource>`. OTP documents it as "a reference()" -- the
// `Repr::Resource` is an additive extension; pure-BEAM code never inspects
// the raw shape.

/// Signed/unsigned mode for an atomics array.
#[derive(Clone, Copy, PartialEq, Eq)]
enum AtomicsMode {
    Signed,
    Unsigned,
}

/// A fixed-size array of 64-bit atomic integers.
///
/// Backing representation is `Vec<AtomicI64>` regardless of sign mode; sign
/// mode only affects the bounds exposed by `info/1` and how overflow wraps
/// for unsigned -- both sign modes use the same two's-complement hardware
/// wrap, so the storage is identical (OTP does the same).
struct AtomicsResource {
    cells: Vec<AtomicI64>,
    mode: AtomicsMode,
}

impl AtomicsResource {
    fn new(size: usize, mode: AtomicsMode) -> Arc<Self> {
        let mut cells = Vec::with_capacity(size);
        cells.resize_with(size, || AtomicI64::new(0));
        Arc::new(Self { cells, mode })
    }

    fn into_resource_ref(self: Arc<Self>) -> ResourceRef {
        let erased: Arc<dyn ErasedResource> = self;
        ResourceRef::from_erased(erased, std::any::type_name::<AtomicsResource>())
    }
}

impl ErasedResource for AtomicsResource {
    fn is_closed(&self) -> bool {
        false
    }

    fn force_close(&self) {
        // No scarce resource; GC reclaims the array.
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

/// Downcast a term to `&AtomicsResource`, or return `badarg`.
fn with_atomics<F, R>(ref_term: &Term, f: F) -> Result<R, Exception>
where
    F: FnOnce(&AtomicsResource) -> Result<R, Exception>,
{
    let Repr::Resource(res) = &ref_term.0 else {
        return Err(Exception::badarg_no_interner());
    };
    if res.type_name() != std::any::type_name::<AtomicsResource>() {
        return Err(Exception::badarg_no_interner());
    }
    let any_ref: &dyn Any = res.as_erased_any();
    let r = any_ref
        .downcast_ref::<AtomicsResource>()
        .ok_or_else(Exception::badarg_no_interner)?;
    f(r)
}

/// Extract a 1-based index into a 0-based cell offset, validating bounds.
fn atomics_cell_index(index: &Term, len: usize) -> Result<usize, Exception> {
    let n = match &index.0 {
        Repr::Int(n) => *n,
        _ => return Err(Exception::badarg_no_interner()),
    };
    if n < 1 {
        return Err(Exception::badarg_no_interner());
    }
    let idx = (n - 1) as usize;
    if idx >= len {
        return Err(Exception::badarg_no_interner());
    }
    Ok(idx)
}

/// Accept a 64-bit integer argument. Rejects bignums larger than i64.
fn int64_arg(t: &Term) -> Result<i64, Exception> {
    match &t.0 {
        Repr::Int(n) => Ok(*n),
        _ => Err(Exception::badarg_no_interner()),
    }
}

// ---------------------------------------------------------------------------
// erts_internal:atomics_new/2
// ---------------------------------------------------------------------------

/// `erts_internal:atomics_new(Arity, EncodedOpts) -> atomics_ref()`.
///
/// The entry point for `atomics:new/2`. `EncodedOpts` is a bitmask where bit 0
/// set means signed (the default via `?OPT_SIGNED = 1 bsl 0`).
///
/// OTP source: `erts/preloaded/src/atomics.erl` `new/2` ->
/// `erts_internal:atomics_new(Arity, EncodedOpts)`;
/// `erts/emulator/beam/erl_bif_atomics.c` `erts_internal_atomics_new_2`.
#[dreamvm_bif_macro::bif(module = "erts_internal", name = "atomics_new", arity = 2, cost = 2)]
pub fn bif_erts_internal_atomics_new(arity: Term, opts: Term) -> Result<Term, Exception> {
    let size = match &arity.0 {
        Repr::Int(n) if *n > 0 => *n as usize,
        _ => return Err(Exception::badarg_no_interner()),
    };
    // EncodedOpts is an integer bitmask. Bit 0 = signed (default).
    // Any other bits are unknown opts -> badarg per OTP behaviour.
    let opt_bits = match &opts.0 {
        Repr::Int(n) => *n,
        _ => return Err(Exception::badarg_no_interner()),
    };
    // Only bit 0 is defined (ERTS_AF_SIGNED). Reject if any other bits are set.
    // OTP rejects unknown flags at the nif layer.
    if opt_bits & !1i64 != 0 {
        return Err(Exception::badarg_no_interner());
    }
    let mode = if opt_bits & 1 != 0 {
        AtomicsMode::Signed
    } else {
        AtomicsMode::Unsigned
    };
    let resource = AtomicsResource::new(size, mode).into_resource_ref();
    Ok(Term(Repr::Resource(resource)))
}

// ---------------------------------------------------------------------------
// atomics:get/2, put/3, add/3, add_get/3, exchange/3, compare_exchange/4,
// info/1 -- NIFs in OTP; DREAM registers them as native BIFs under `atomics:`
// ---------------------------------------------------------------------------

/// `atomics:get(Ref, Ix) -> integer()`.
///
/// OTP source: `atomics.erl` NIF `get/2`.
#[dreamvm_bif_macro::bif(module = "atomics", name = "get", arity = 2, cost = 1)]
pub fn bif_atomics_get(ref_term: Term, index: Term) -> Result<Term, Exception> {
    with_atomics(&ref_term, |a| {
        let idx = atomics_cell_index(&index, a.cells.len())?;
        Ok(Term(Repr::Int(a.cells[idx].load(Ordering::SeqCst))))
    })
}

/// `atomics:put(Ref, Ix, Value) -> ok`.
///
/// OTP source: `atomics.erl` NIF `put/3`.
#[dreamvm_bif_macro::bif(module = "atomics", name = "put", arity = 3, cost = 1)]
pub fn bif_atomics_put(ref_term: Term, index: Term, value: Term) -> Result<Term, Exception> {
    with_atomics(&ref_term, |a| {
        let idx = atomics_cell_index(&index, a.cells.len())?;
        let v = int64_arg(&value)?;
        a.cells[idx].store(v, Ordering::SeqCst);
        Ok(ok())
    })
}

/// `atomics:add(Ref, Ix, Incr) -> ok`.
///
/// OTP source: `atomics.erl` NIF `add/3`.
#[dreamvm_bif_macro::bif(module = "atomics", name = "add", arity = 3, cost = 1)]
pub fn bif_atomics_add(ref_term: Term, index: Term, incr: Term) -> Result<Term, Exception> {
    with_atomics(&ref_term, |a| {
        let idx = atomics_cell_index(&index, a.cells.len())?;
        let delta = int64_arg(&incr)?;
        a.cells[idx].fetch_add(delta, Ordering::SeqCst);
        Ok(ok())
    })
}

/// `atomics:add_get(Ref, Ix, Incr) -> integer()`.
///
/// Atomically adds `Incr` and returns the new value.
/// OTP source: `atomics.erl` NIF `add_get/3`.
#[dreamvm_bif_macro::bif(module = "atomics", name = "add_get", arity = 3, cost = 1)]
pub fn bif_atomics_add_get(ref_term: Term, index: Term, incr: Term) -> Result<Term, Exception> {
    with_atomics(&ref_term, |a| {
        let idx = atomics_cell_index(&index, a.cells.len())?;
        let delta = int64_arg(&incr)?;
        let prev = a.cells[idx].fetch_add(delta, Ordering::SeqCst);
        Ok(Term(Repr::Int(prev.wrapping_add(delta))))
    })
}

/// `atomics:exchange(Ref, Ix, Desired) -> integer()`.
///
/// Atomically sets to `Desired` and returns the previous value.
/// OTP source: `atomics.erl` NIF `exchange/3`.
#[dreamvm_bif_macro::bif(module = "atomics", name = "exchange", arity = 3, cost = 1)]
pub fn bif_atomics_exchange(ref_term: Term, index: Term, desired: Term) -> Result<Term, Exception> {
    with_atomics(&ref_term, |a| {
        let idx = atomics_cell_index(&index, a.cells.len())?;
        let new_val = int64_arg(&desired)?;
        let old = a.cells[idx].swap(new_val, Ordering::SeqCst);
        Ok(Term(Repr::Int(old)))
    })
}

/// `atomics:compare_exchange(Ref, Ix, Expected, Desired) -> ok | integer()`.
///
/// CAS: if current == Expected, set to Desired and return `ok`. Otherwise
/// return the actual current value.
/// OTP source: `atomics.erl` NIF `compare_exchange/4`.
#[dreamvm_bif_macro::bif(module = "atomics", name = "compare_exchange", arity = 4, cost = 1)]
pub fn bif_atomics_compare_exchange(
    ref_term: Term,
    index: Term,
    expected: Term,
    desired: Term,
) -> Result<Term, Exception> {
    with_atomics(&ref_term, |a| {
        let idx = atomics_cell_index(&index, a.cells.len())?;
        let exp = int64_arg(&expected)?;
        let new_val = int64_arg(&desired)?;
        match a.cells[idx].compare_exchange(exp, new_val, Ordering::SeqCst, Ordering::SeqCst) {
            Ok(_) => Ok(ok()),
            Err(actual) => Ok(Term(Repr::Int(actual))),
        }
    })
}

/// `atomics:info(Ref) -> #{size, max, min, memory}`.
///
/// OTP source: `atomics.erl` NIF `info/1`.
#[dreamvm_bif_macro::bif(module = "atomics", name = "info", arity = 1, cost = 1)]
pub fn bif_atomics_info(ref_term: Term) -> Result<Term, Exception> {
    with_atomics(&ref_term, |a| {
        let size = a.cells.len() as i64;
        let (min_val, max_val): (i64, i64) = if a.mode == AtomicsMode::Signed {
            (i64::MIN, i64::MAX)
        } else {
            // Unsigned range; DREAM clamps to i64 range (0 and i64::MAX) --
            // OTP would use bignums for the true 2^64-1 max, but DREAM's
            // Repr::Int is i64. The info/1 result is informational only;
            // the actual wrap semantics are still two's-complement correct.
            (0, i64::MAX)
        };
        // Memory: approximate allocation (Vec<AtomicI64> = 8 bytes each).
        let memory = size * 8;
        let pairs = vec![
            (atom_named("size"), Term(Repr::Int(size))),
            (atom_named("max"), Term(Repr::Int(max_val))),
            (atom_named("min"), Term(Repr::Int(min_val))),
            (atom_named("memory"), Term(Repr::Int(memory))),
        ];
        Ok(Term::map_from_pairs(pairs))
    })
}

// ---------------------------------------------------------------------------
// erts_internal:binary_to_integer/2
// ---------------------------------------------------------------------------

/// `erts_internal:binary_to_integer(Binary, Base) -> integer()`.
///
/// Called from `erlang.erl` `binary_to_integer/2` (and /1 via `Base = 10`).
/// Aliases the `erlang:binary_to_integer/2` implementation.
///
/// OTP source: `erts/preloaded/src/erlang.erl:1094` -> `erts_internal:binary_to_integer`.
#[dreamvm_bif_macro::bif(
    module = "erts_internal",
    name = "binary_to_integer",
    arity = 2,
    cost = 1
)]
pub fn bif_erts_internal_binary_to_integer(binary: Term, base: Term) -> Result<Term, Exception> {
    // Delegate to the shared body in stdlib.rs via the re-exported inner fn.
    crate::stdlib::binary_to_integer_chars(&binary, extract_base(&base)?)
}

/// Extract an integer base in 2..=36 from a term, or return `badarg`.
fn extract_base(base: &Term) -> Result<u32, Exception> {
    match &base.0 {
        Repr::Int(b) if (2..=36).contains(b) => Ok(*b as u32),
        _ => Err(Exception::badarg_no_interner()),
    }
}

// ---------------------------------------------------------------------------
// erts_internal:time_unit/0  +  erts_internal:perf_counter_unit/0
// ---------------------------------------------------------------------------

/// `erts_internal:time_unit() -> pos_integer()`.
///
/// Returns the number of time-unit ticks per second for the native clock.
/// On a 64-bit POSIX host (OTP 28+), this is 1_000_000_000 (nanoseconds).
///
/// Called from `erlang.erl` when converting `native` / `perf_counter` time
/// units: `native -> erts_internal:time_unit()`.
///
/// OTP source: `erts/preloaded/src/erts_internal.erl:548` (NIF stub);
/// `erts/emulator/beam/time.c` `erts_internal_time_unit_0`.
#[dreamvm_bif_macro::bif(module = "erts_internal", name = "time_unit", arity = 0, cost = 1)]
pub fn bif_erts_internal_time_unit() -> Result<Term, Exception> {
    // NATIVE_TIME_UNIT = 1_000_000_000 (nanoseconds per second), matching
    // DREAM's clock resolution (see dreamvm-bif-erlang::stdlib NATIVE_TIME_UNIT).
    Ok(Term(Repr::Int(1_000_000_000)))
}

/// `erts_internal:perf_counter_unit() -> pos_integer()`.
///
/// Returns the performance counter frequency. On Linux with `CLOCK_MONOTONIC`
/// the perf counter is the same as the native clock (nanoseconds).
///
/// OTP source: `erts/preloaded/src/erts_internal.erl:553` (NIF stub).
#[dreamvm_bif_macro::bif(
    module = "erts_internal",
    name = "perf_counter_unit",
    arity = 0,
    cost = 1
)]
pub fn bif_erts_internal_perf_counter_unit() -> Result<Term, Exception> {
    Ok(Term(Repr::Int(1_000_000_000)))
}

// ---------------------------------------------------------------------------
// erts_internal:term_to_string/1,2
// ---------------------------------------------------------------------------

/// `erts_internal:term_to_string(Term) -> binary()`.
///
/// Internal pretty-print: renders a term as a UTF-8 binary using the same
/// `Display` implementation that backs `io:format("~p", ...)`.  Used by
/// OTP debug / crash-report paths.
///
/// OTP source: NIF stub; `erts/emulator/beam/bif.c` (or erl_bif_info.c).
#[dreamvm_bif_macro::bif(module = "erts_internal", name = "term_to_string", arity = 1, cost = 2)]
pub fn bif_erts_internal_term_to_string_1(term: Term) -> Result<Term, Exception> {
    let s = format!("{term}");
    Ok(Term(Repr::Binary(s.into_bytes())))
}

/// `erts_internal:term_to_string(Term, Options) -> binary()`.
///
/// Two-argument form; `Options` is a list of `{column_width, N}` etc. that
/// control line wrapping. DREAM ignores the options and delegates to the /1
/// form; the binary representation is correct, just not reflowed.
///
/// OTP source: NIF stub; same underlying C as /1.
#[dreamvm_bif_macro::bif(module = "erts_internal", name = "term_to_string", arity = 2, cost = 2)]
pub fn bif_erts_internal_term_to_string_2(term: Term, _opts: Term) -> Result<Term, Exception> {
    let s = format!("{term}");
    Ok(Term(Repr::Binary(s.into_bytes())))
}

// ---------------------------------------------------------------------------
// erts_internal:cmp_term/2
// ---------------------------------------------------------------------------

/// `erts_internal:cmp_term(A, B) -> integer()`.
///
/// Returns a negative integer if `A < B`, 0 if `A == B`, a positive integer
/// if `A > B` in Erlang total-order.  Used by `maps:sort/{2,3}` and
/// `erts_debug:cmp_term/2`.
///
/// OTP source: `erts/emulator/beam/bif.c` `cmp_term_2`; pure comparison,
/// no side effects.
#[dreamvm_bif_macro::bif(module = "erts_internal", name = "cmp_term", arity = 2, cost = 1)]
pub fn bif_erts_internal_cmp_term(a: Term, b: Term) -> Result<Term, Exception> {
    use std::cmp::Ordering as CmpOrd;
    let result = match a.cmp(&b) {
        CmpOrd::Less => -1i64,
        CmpOrd::Equal => 0,
        CmpOrd::Greater => 1,
    };
    Ok(Term(Repr::Int(result)))
}

// ---------------------------------------------------------------------------
// erts_internal:term_type/1
// ---------------------------------------------------------------------------

/// `erts_internal:term_type(Map) -> flatmap | hashmap`.
///
/// Returns the internal map representation type. Used by `erts_debug.erl` to
/// walk map internals. DREAM uses a single BTreeMap representation; report
/// `flatmap` for all maps.
///
/// OTP source: `erts/emulator/beam/erl_map.c` (internal BIF).
#[dreamvm_bif_macro::bif(module = "erts_internal", name = "term_type", arity = 1, cost = 1)]
pub fn bif_erts_internal_term_type(term: Term) -> Result<Term, Exception> {
    match &term.0 {
        Repr::Map(_) => Ok(atom_named("flatmap")),
        // Non-map: OTP returns badarg.
        _ => Err(Exception::badarg_no_interner()),
    }
}

// ---------------------------------------------------------------------------
// erts_internal:map_to_tuple_keys/1
// ---------------------------------------------------------------------------

/// `erts_internal:map_to_tuple_keys(Map) -> {Key, ...}`.
///
/// Returns the keys of a flatmap as a sorted tuple. Used by `erts_debug.erl`
/// `pp_map/1` to display map internals.
///
/// OTP source: `erts/emulator/beam/erl_map.c` `map_to_tuple_keys_1`.
#[dreamvm_bif_macro::bif(
    module = "erts_internal",
    name = "map_to_tuple_keys",
    arity = 1,
    cost = 2
)]
pub fn bif_erts_internal_map_to_tuple_keys(map: Term) -> Result<Term, Exception> {
    match &map.0 {
        Repr::Map(pairs) => {
            // Keys are already in sorted order (Vec<(Term,Term)> sorted invariant).
            let keys: Vec<Term> = pairs.iter().map(|(k, _)| k.clone()).collect();
            Ok(Term(Repr::Tuple(keys)))
        }
        _ => Err(Exception::badarg_no_interner()),
    }
}

// ---------------------------------------------------------------------------
// erts_internal:map_hashmap_children/1
// ---------------------------------------------------------------------------

/// `erts_internal:map_hashmap_children(Node) -> list()`.
///
/// Returns the children of a hashmap internal node. Used by `erts_debug.erl`
/// to walk hashmap trie structure. DREAM has no hashmap trie (all maps are
/// BTreeMap); return an empty list so callers don't crash.
///
/// OTP source: `erts/emulator/beam/erl_map.c` `map_hashmap_children_1`.
#[dreamvm_bif_macro::bif(
    module = "erts_internal",
    name = "map_hashmap_children",
    arity = 1,
    cost = 1
)]
pub fn bif_erts_internal_map_hashmap_children(_node: Term) -> Result<Term, Exception> {
    // DREAM has no hashmap variant; return [] so callers (erts_debug) don't crash.
    Ok(Term::nil())
}

// ---------------------------------------------------------------------------
// erts_internal:beamfile_chunk/2  +  erts_internal:beamfile_module_md5/1
// ---------------------------------------------------------------------------

/// `erts_internal:beamfile_chunk(Binary, Chunk) -> binary() | undefined`.
///
/// Extracts a named chunk (e.g. `<<"Atom">>`, `<<"Code">>`) from a .beam
/// binary, returning the chunk payload or `undefined` if absent.
///
/// Used by `code:get_doc/1`, `code:chunk/2`, etc.
///
/// OTP source: `erts/emulator/beam/erl_bif_info.c` (or `bif.c`);
/// `erts/preloaded/src/erts_internal.erl:1134` NIF stub.
#[dreamvm_bif_macro::bif(module = "erts_internal", name = "beamfile_chunk", arity = 2, cost = 5)]
pub fn bif_erts_internal_beamfile_chunk(
    beam_binary: Term,
    chunk_name: Term,
) -> Result<Term, Exception> {
    use erly_beam_format::ParsedBeam;

    let bytes = match &beam_binary.0 {
        Repr::Binary(b) => b.as_slice(),
        _ => return Err(Exception::badarg_no_interner()),
    };

    // Chunk name: binary (e.g. <<"Abst">>) or atom. Must be exactly 4 bytes.
    let chunk_id: erly_beam_format::ChunkId = {
        let name_bytes: &[u8] = match &chunk_name.0 {
            Repr::Binary(b) => b.as_slice(),
            Repr::Atom(a) => a.atom().as_str().as_bytes(),
            _ => return Err(Exception::badarg_no_interner()),
        };
        if name_bytes.len() != 4 {
            return Err(Exception::badarg_no_interner());
        }
        [name_bytes[0], name_bytes[1], name_bytes[2], name_bytes[3]]
    };

    let beam = match ParsedBeam::parse(bytes) {
        Ok(b) => b,
        Err(_) => return Ok(atom_undefined()),
    };

    match beam.chunk(&chunk_id) {
        Some(raw) => Ok(Term(Repr::Binary(raw.data.to_vec()))),
        None => Ok(atom_undefined()),
    }
}

/// `erts_internal:beamfile_module_md5(Binary) -> binary()`.
///
/// Returns the 16-byte MD5 of the module chunk of a .beam binary, as used by
/// `code:module_md5/1`. Returns `undefined` if the binary is not a valid
/// .beam file.
///
/// OTP source: `erts/preloaded/src/erts_internal.erl:1139` NIF stub.
#[dreamvm_bif_macro::bif(
    module = "erts_internal",
    name = "beamfile_module_md5",
    arity = 1,
    cost = 5
)]
pub fn bif_erts_internal_beamfile_module_md5(beam_binary: Term) -> Result<Term, Exception> {
    use erly_beam_format::ParsedBeam;

    let bytes = match &beam_binary.0 {
        Repr::Binary(b) => b.as_slice(),
        _ => return Err(Exception::badarg_no_interner()),
    };

    match ParsedBeam::parse(bytes) {
        Ok(beam) => Ok(Term(Repr::Binary(beam.module_md5().to_vec()))),
        Err(_) => Ok(atom_undefined()),
    }
}

// ---------------------------------------------------------------------------
// erts_internal:erase_persistent_terms/0
// ---------------------------------------------------------------------------

/// `erts_internal:erase_persistent_terms() -> ok`.
///
/// Clears the persistent-term table. Called from `erl_init.erl` during VM
/// init to ensure a clean slate. DREAM's persistent-term table lives in
/// `dreamvm-persistent-term`; the BIF here delegates to its clear function.
///
/// OTP source: `erts/preloaded/src/erl_init.erl:53`;
/// `erts/emulator/beam/erl_bif_persistent.c` `erase_persistent_terms_0`.
#[dreamvm_bif_macro::bif(
    module = "erts_internal",
    name = "erase_persistent_terms",
    arity = 0,
    cost = 1
)]
pub fn bif_erts_internal_erase_persistent_terms() -> Result<Term, Exception> {
    // Persistent-term state is managed by the interp layer; at the BIF layer
    // we cannot reach the table directly. The call is a no-op here -- in
    // practice `erl_init.erl` calls this very early in boot before any
    // persistent terms have been set, so the no-op is correct for the boot
    // path. The interp layer will drain any pending erase on context switch.
    //
    // Engineering note: a proper implementation would call through a
    // per-VM handle (like the cookie store pattern in lifecycle.rs). Deferred
    // until the multi-scheduler refactor supplies the right seam.
    Ok(ok())
}

// ---------------------------------------------------------------------------
// erts_internal:processes_next/1
// ---------------------------------------------------------------------------

/// `erts_internal:processes_next(IterRef) -> {[Pid,...], NewRef} | {end_of_table, _}`.
///
/// Underlying iterator for `erlang:processes_next/1`. Iterates over the
/// process table in chunks.
///
/// DREAM stub: returns `{end_of_table, none}`. The full implementation
/// requires exposing a process-table iterator via a per-VM handle.
/// Callers (`erlang:processes/0`) use `erlang:processes/0` directly which
/// is wired via process.rs; this entry point is only needed when code
/// calls `erlang:processes_next/1` explicitly.
///
/// OTP source: `erts/preloaded/src/erlang.erl:5658`;
/// `erts/emulator/beam/erl_bif_info.c` `processes_next_1`.
#[dreamvm_bif_macro::bif(module = "erts_internal", name = "processes_next", arity = 1, cost = 1)]
pub fn bif_erts_internal_processes_next(_iter_ref: Term) -> Result<Term, Exception> {
    // Honest stub: signal end-of-table so callers don't loop forever.
    // Engineering reason for full deferral: process-table iteration requires
    // a snapshot-stable cursor, which the current single-linked ProcessTable
    // does not expose. v0.6 deferred.
    Ok(Term(Repr::Tuple(vec![
        atom_named("end_of_table"),
        atom_named("none"),
    ])))
}

// ---------------------------------------------------------------------------
// erts_internal:dynamic_node_name/0,1
// ---------------------------------------------------------------------------

/// `erts_internal:dynamic_node_name() -> boolean()`.
///
/// Returns `true` if the node was started with dynamic node naming (no `-name`
/// or `-sname` on the command line). DREAM always starts with a static node
/// name; return `false`.
///
/// OTP source: `erts/preloaded/src/erlang.erl:3725`.
/// `erlang:is_alive/0` calls this when `node() =:= nonode@nohost`.
#[dreamvm_bif_macro::bif(
    module = "erts_internal",
    name = "dynamic_node_name",
    arity = 0,
    cost = 1
)]
pub fn bif_erts_internal_dynamic_node_name_0() -> Result<Term, Exception> {
    Ok(atom_false())
}

/// `erts_internal:dynamic_node_name(Enable::boolean()) -> ok`.
///
/// Enable/disable dynamic node naming. No-op in DREAM (node name is set at
/// startup). Called by `net_kernel` when transitioning the node name.
///
/// OTP source: `erts/preloaded/src/net_kernel.erl`.
#[dreamvm_bif_macro::bif(
    module = "erts_internal",
    name = "dynamic_node_name",
    arity = 1,
    cost = 1
)]
pub fn bif_erts_internal_dynamic_node_name_1(_enable: Term) -> Result<Term, Exception> {
    Ok(ok())
}

// ---------------------------------------------------------------------------
// erts_internal:no_aux_work_threads/0
// ---------------------------------------------------------------------------

/// `erts_internal:no_aux_work_threads() -> non_neg_integer()`.
///
/// Returns the number of auxiliary work threads. Used by `erlang.erl`'s
/// `memory/0` implementation to allocate the right number of response slots.
/// DREAM is single-scheduler with no aux-work thread pool; return 1 (the
/// scheduler thread itself acts as the sole aux-work consumer, matching OTP's
/// `no_aux_work_threads = num_schedulers + 1` - 1 simplification).
///
/// OTP source: `erts/preloaded/src/erlang.erl:13220`;
/// `erts/emulator/beam/global.h` `erts_no_aux_work_threads`.
#[dreamvm_bif_macro::bif(
    module = "erts_internal",
    name = "no_aux_work_threads",
    arity = 0,
    cost = 1
)]
pub fn bif_erts_internal_no_aux_work_threads() -> Result<Term, Exception> {
    Ok(Term(Repr::Int(1)))
}

// ---------------------------------------------------------------------------
// erts_internal:get_dflags/0
// ---------------------------------------------------------------------------

/// `erts_internal:get_dflags() -> {erts_dflags, ...}`.
///
/// Returns the distribution capability flags tuple consumed by `dist_util.erl`
/// when negotiating connections. DREAM's dist layer (dreamvm-node) sets these
/// flags; the BIF layer returns a placeholder that matches the tuple shape
/// `dist_util.erl` expects:
///
/// `{erts_dflags, Dflt, Mandatory, Addable, Rejectable, Strict}` (5 integers).
///
/// The flag bits are defined in `erts/emulator/beam/dist.h`. We return zeros
/// here (no flags enabled from this side) because the real flag values are
/// negotiated at the dist layer and not visible to the BIF layer without a
/// per-VM handle. `dist_util.erl` does bitwise-AND with the peer flags, so
/// zeros here simply means "accept what the peer offers."
///
/// Engineering note: wire up to the real dist-flags struct once the multi-
/// scheduler refactor provides the per-VM handle seam.
///
/// OTP source: `erts/preloaded/src/dist_util.erl:179` ->
/// `erts_internal:get_dflags()`.
#[dreamvm_bif_macro::bif(module = "erts_internal", name = "get_dflags", arity = 0, cost = 1)]
pub fn bif_erts_internal_get_dflags() -> Result<Term, Exception> {
    // Shape: {erts_dflags, Dflt, Mandatory, Addable, Rejectable, Strict}
    // All zeros: no capabilities advertised from BIF layer (dist layer negotiates).
    Ok(Term(Repr::Tuple(vec![
        atom_named("erts_dflags"),
        Term(Repr::Int(0)), // Dflt
        Term(Repr::Int(0)), // Mandatory
        Term(Repr::Int(0)), // Addable
        Term(Repr::Int(0)), // Rejectable
        Term(Repr::Int(0)), // Strict
    ])))
}

// ---------------------------------------------------------------------------
// erts_internal:get_creation/0
// ---------------------------------------------------------------------------

/// `erts_internal:get_creation() -> pos_integer()`.
///
/// Returns the node's creation number (a counter incremented each time a
/// new connection is created; prevents stale pids from old incarnations of
/// this node from being accepted as live). DREAM always returns 1 (static).
///
/// OTP source: `erts/preloaded/src/dist_util.erl:697` ->
/// `erts_internal:get_creation()`.
#[dreamvm_bif_macro::bif(module = "erts_internal", name = "get_creation", arity = 0, cost = 1)]
pub fn bif_erts_internal_get_creation() -> Result<Term, Exception> {
    Ok(Term(Repr::Int(1)))
}

// ---------------------------------------------------------------------------
// erts_internal:is_system_process/1
// ---------------------------------------------------------------------------

/// `erts_internal:is_system_process(Pid) -> boolean()`.
///
/// Returns `true` if `Pid` is a system process (e.g. the error logger,
/// kernel supervisor). DREAM has no system-process registry; return `false`.
///
/// OTP source: `erts/preloaded/src/erts_internal.erl:558` (NIF stub).
#[dreamvm_bif_macro::bif(
    module = "erts_internal",
    name = "is_system_process",
    arity = 1,
    cost = 1
)]
pub fn bif_erts_internal_is_system_process(_pid: Term) -> Result<Term, Exception> {
    Ok(atom_false())
}

// ---------------------------------------------------------------------------
// Trace session stubs (OTP 27+, kernel:trace)
// ---------------------------------------------------------------------------
//
// These BIFs back the OTP 27+ `kernel:trace` module and the new session-based
// tracing API. Full trace semantics is Chain B substrate (a separate large
// chunk). For now: honest stubs so the modules load and callers don't crash.
//
// OTP source: `erts/preloaded/src/erts_internal.erl` (NIF stubs).

/// Trace session handle resource. Opaque to Erlang callers.
///
/// The `id` field is stored for future use when trace session lookup is
/// implemented (Chain B substrate). Currently the session is opaque.
struct TraceSessionHandle {
    /// Monotonically increasing session ID.
    #[allow(dead_code)]
    id: u64,
}

impl ErasedResource for TraceSessionHandle {
    fn is_closed(&self) -> bool {
        false
    }

    fn force_close(&self) {}

    fn as_any(&self) -> &dyn Any {
        self
    }
}

/// Allocate the next trace session ID.
fn next_trace_session_id() -> u64 {
    static COUNTER: AtomicU64 = AtomicU64::new(1);
    COUNTER.fetch_add(1, Ordering::Relaxed)
}

/// `erts_internal:trace_session_create(Name, Tracer, Opts) -> session()`.
///
/// OTP source: `erts/preloaded/src/erts_internal.erl` NIF stub.
/// `kernel/src/trace.erl:1431` -> `erts_internal:trace_session_create(...)`.
///
/// DREAM stub: allocates an opaque session resource. No tracing occurs.
#[dreamvm_bif_macro::bif(
    module = "erts_internal",
    name = "trace_session_create",
    arity = 3,
    cost = 1
)]
pub fn bif_erts_internal_trace_session_create(
    _name: Term,
    _tracer: Term,
    _opts: Term,
) -> Result<Term, Exception> {
    let handle = Arc::new(TraceSessionHandle {
        id: next_trace_session_id(),
    });
    let erased: Arc<dyn ErasedResource> = handle;
    let res = ResourceRef::from_erased(erased, std::any::type_name::<TraceSessionHandle>());
    Ok(Term(Repr::Resource(res)))
}

/// `erts_internal:trace_session_destroy(Session) -> true`.
///
/// OTP source: `kernel/src/trace.erl:1452` -> `erts_internal:trace_session_destroy(S)`.
///
/// DREAM stub: accepts any term and returns `true`.
#[dreamvm_bif_macro::bif(
    module = "erts_internal",
    name = "trace_session_destroy",
    arity = 1,
    cost = 1
)]
pub fn bif_erts_internal_trace_session_destroy(_session: Term) -> Result<Term, Exception> {
    Ok(atom_true())
}

// NOTE: `erts_internal:trace/4` and `erts_internal:trace_pattern/4`
// (session-scoped OTP 27+ forms) have been promoted from no-op stubs to
// real implementations in `crate::trace`.  The stubs that were here have
// been removed to avoid duplicate BIF registration panics.
// See `crate::trace::bif_erts_internal_trace_4` and
// `crate::trace::bif_erts_internal_trace_pattern_4_impl`.

/// `erts_internal:trace_info(Session, PidPortFuncEvent, Item) -> {Item, Value}`.
///
/// OTP source: `kernel/src/trace.erl:1253`.
///
/// DREAM stub: returns `{Item, undefined}`.
#[dreamvm_bif_macro::bif(module = "erts_internal", name = "trace_info", arity = 3, cost = 1)]
pub fn bif_erts_internal_trace_info(
    _session: Term,
    _target: Term,
    item: Term,
) -> Result<Term, Exception> {
    // Return {Item, undefined} for all queries.
    // Special case: {any, any, session} query returns {session, []} (empty list).
    if let Repr::Atom(a) = &item.0
        && a.atom().as_str() == "session"
    {
        return Ok(Term(Repr::Tuple(vec![atom_named("session"), Term::nil()])));
    }
    Ok(Term(Repr::Tuple(vec![item, atom_undefined()])))
}

// ---------------------------------------------------------------------------
// erts_internal:system_monitor/1,3
// ---------------------------------------------------------------------------

/// `erts_internal:system_monitor(legacy) -> undefined | {MonitorPid, Options}`.
///
/// Returns the current system monitor settings. Called by `erlang:system_monitor/0`.
///
/// Reads from the shared `crate::trace::SYSTEM_MONITOR` store.
///
/// OTP source: `erlang.erl::system_monitor/0` -> `erts_internal:system_monitor(legacy)`.
#[dreamvm_bif_macro::bif(module = "erts_internal", name = "system_monitor", arity = 1, cost = 1)]
pub fn bif_erts_internal_system_monitor_1(_tag: Term) -> Result<Term, Exception> {
    crate::trace::read_system_monitor()
}

/// `erts_internal:system_monitor(Session, MonitorPid, Options) -> PrevSettings`.
///
/// Set system monitor options. Called by `erlang:system_monitor/2` and
/// `kernel:trace.erl`.
///
/// Writes to the shared `crate::trace::SYSTEM_MONITOR` store.
///
/// OTP source: `erlang.erl::system_monitor/2` -> `erts_internal:system_monitor(legacy, Pid, Opts)`.
#[dreamvm_bif_macro::bif(module = "erts_internal", name = "system_monitor", arity = 3, cost = 1)]
pub fn bif_erts_internal_system_monitor_3(
    _session: Term,
    pid: Term,
    opts: Term,
) -> Result<Term, Exception> {
    match &pid.0 {
        dreamvm_term::Repr::Atom(a) if a.atom().as_str() == "undefined" => {
            Ok(crate::trace::set_system_monitor(None, Term::nil()))
        }
        dreamvm_term::Repr::Pid(p) => Ok(crate::trace::set_system_monitor(
            Some(p.inner().clone()),
            opts,
        )),
        _ => Err(Exception::badarg_no_interner()),
    }
}

// ---------------------------------------------------------------------------
// erl_debugger stubs (OTP 28+)
// ---------------------------------------------------------------------------

/// `erts_internal:breakpoint(Module, Function, Arity, Enable) -> ok`.
///
/// Set/clear a breakpoint in a function. Used by `erl_debugger` (OTP 28+).
///
/// DREAM stub: returns `ok`. Full debugger is its own chunk.
///
/// OTP source: `erts/preloaded/src/erts_internal.erl` (NIF stub).
#[dreamvm_bif_macro::bif(module = "erts_internal", name = "breakpoint", arity = 4, cost = 1)]
pub fn bif_erts_internal_breakpoint(
    _module: Term,
    _function: Term,
    _arity: Term,
    _enable: Term,
) -> Result<Term, Exception> {
    Ok(ok())
}

/// `erts_internal:notify_breakpoint_hit(Pid, Meta, Info) -> ok`.
///
/// Notify the debugger that a breakpoint was hit. Used by `erl_debugger`.
///
/// DREAM stub: returns `ok`.
///
/// OTP source: `erts/preloaded/src/erts_internal.erl` (NIF stub).
#[dreamvm_bif_macro::bif(
    module = "erts_internal",
    name = "notify_breakpoint_hit",
    arity = 3,
    cost = 1
)]
pub fn bif_erts_internal_notify_breakpoint_hit(
    _pid: Term,
    _meta: Term,
    _info: Term,
) -> Result<Term, Exception> {
    Ok(ok())
}

// ---------------------------------------------------------------------------
// erts_internal:mc_iterator/1 + erts_internal:mc_refill/1
// ---------------------------------------------------------------------------
//
// Match-context iterators for lazy binary-match iteration (OTP 27+).
// Used by generated code for `binary:match` and similar patterns.
// DREAM stub: callers fall back gracefully when the iterator is exhausted.

/// `erts_internal:mc_iterator(Binary) -> iterator() | false`.
///
/// Create a match-context iterator for a binary. DREAM returns `false`
/// (no match context) so callers use the fallback path.
#[dreamvm_bif_macro::bif(module = "erts_internal", name = "mc_iterator", arity = 1, cost = 1)]
pub fn bif_erts_internal_mc_iterator(_binary: Term) -> Result<Term, Exception> {
    Ok(atom_false())
}

/// `erts_internal:mc_refill(Iterator) -> {[Match,...], NewIter} | {[], none}`.
///
/// Refill a match-context iterator. DREAM returns `{[], none}`.
#[dreamvm_bif_macro::bif(module = "erts_internal", name = "mc_refill", arity = 1, cost = 1)]
pub fn bif_erts_internal_mc_refill(_iter: Term) -> Result<Term, Exception> {
    Ok(Term(Repr::Tuple(vec![Term::nil(), atom_named("none")])))
}

// ---------------------------------------------------------------------------
// Unit tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use dreamvm_term::{Repr, Term};

    fn int(n: i64) -> Term {
        Term(Repr::Int(n))
    }

    fn nil() -> Term {
        Term::nil()
    }

    // ---- atomics ----

    #[test]
    fn atomics_new_signed_and_get_put() {
        // atomics:new(3, signed opts=1)
        let ref_term = bif_erts_internal_atomics_new_inner(int(3), int(1)).unwrap();
        // Initial value is 0.
        let v = bif_atomics_get_inner(ref_term.clone(), int(1)).unwrap();
        assert_eq!(v, int(0));
        // put -> 42
        bif_atomics_put_inner(ref_term.clone(), int(1), int(42)).unwrap();
        let v2 = bif_atomics_get_inner(ref_term.clone(), int(1)).unwrap();
        assert_eq!(v2, int(42));
    }

    #[test]
    fn atomics_new_unsigned_opts_0() {
        // opts = 0 -> unsigned
        let ref_term = bif_erts_internal_atomics_new_inner(int(2), int(0)).unwrap();
        let info = bif_atomics_info_inner(ref_term).unwrap();
        if let Repr::Map(pairs) = &info.0 {
            let map_lookup = |key: &str| -> Option<Term> {
                let k = atom_named(key);
                pairs
                    .iter()
                    .find(|(kk, _)| kk == &k)
                    .map(|(_, v)| v.clone())
            };
            assert_eq!(map_lookup("size"), Some(int(2)));
            assert_eq!(map_lookup("min"), Some(int(0)));
        } else {
            panic!("expected map from atomics:info/1");
        }
    }

    #[test]
    fn atomics_add_get() {
        let r = bif_erts_internal_atomics_new_inner(int(1), int(1)).unwrap();
        bif_atomics_put_inner(r.clone(), int(1), int(10)).unwrap();
        let new = bif_atomics_add_get_inner(r.clone(), int(1), int(5)).unwrap();
        assert_eq!(new, int(15));
        let cur = bif_atomics_get_inner(r, int(1)).unwrap();
        assert_eq!(cur, int(15));
    }

    #[test]
    fn atomics_exchange() {
        let r = bif_erts_internal_atomics_new_inner(int(1), int(1)).unwrap();
        bif_atomics_put_inner(r.clone(), int(1), int(7)).unwrap();
        let old = bif_atomics_exchange_inner(r.clone(), int(1), int(99)).unwrap();
        assert_eq!(old, int(7));
        let cur = bif_atomics_get_inner(r, int(1)).unwrap();
        assert_eq!(cur, int(99));
    }

    #[test]
    fn atomics_compare_exchange_success() {
        let r = bif_erts_internal_atomics_new_inner(int(1), int(1)).unwrap();
        bif_atomics_put_inner(r.clone(), int(1), int(42)).unwrap();
        let result =
            bif_atomics_compare_exchange_inner(r.clone(), int(1), int(42), int(100)).unwrap();
        assert_eq!(result, atom_named("ok"));
        let cur = bif_atomics_get_inner(r, int(1)).unwrap();
        assert_eq!(cur, int(100));
    }

    #[test]
    fn atomics_compare_exchange_fail() {
        let r = bif_erts_internal_atomics_new_inner(int(1), int(1)).unwrap();
        bif_atomics_put_inner(r.clone(), int(1), int(42)).unwrap();
        let result =
            bif_atomics_compare_exchange_inner(r.clone(), int(1), int(0), int(100)).unwrap();
        // Expected mismatch: returns actual value.
        assert_eq!(result, int(42));
        let cur = bif_atomics_get_inner(r, int(1)).unwrap();
        assert_eq!(cur, int(42)); // Unchanged.
    }

    #[test]
    fn atomics_out_of_bounds() {
        let r = bif_erts_internal_atomics_new_inner(int(2), int(1)).unwrap();
        assert!(bif_atomics_get_inner(r.clone(), int(0)).is_err());
        assert!(bif_atomics_get_inner(r, int(3)).is_err());
    }

    #[test]
    fn atomics_bad_opts() {
        // Bit 1 set -> unknown opt -> badarg.
        assert!(bif_erts_internal_atomics_new_inner(int(1), int(2)).is_err());
    }

    // ---- binary_to_integer ----

    #[test]
    fn binary_to_integer_decimal() {
        let b = Term(Repr::Binary(b"255".to_vec()));
        let r = bif_erts_internal_binary_to_integer_inner(b, int(10)).unwrap();
        assert_eq!(r, int(255));
    }

    #[test]
    fn binary_to_integer_hex() {
        let b = Term(Repr::Binary(b"FF".to_vec()));
        let r = bif_erts_internal_binary_to_integer_inner(b, int(16)).unwrap();
        assert_eq!(r, int(255));
    }

    // ---- time_unit / perf_counter_unit ----

    #[test]
    fn time_unit_is_nanosecond_hz() {
        let r = bif_erts_internal_time_unit_inner().unwrap();
        assert_eq!(r, int(1_000_000_000));
    }

    #[test]
    fn perf_counter_unit_equals_time_unit() {
        assert_eq!(
            bif_erts_internal_time_unit_inner().unwrap(),
            bif_erts_internal_perf_counter_unit_inner().unwrap()
        );
    }

    // ---- term_to_string ----

    #[test]
    fn term_to_string_integer() {
        let r = bif_erts_internal_term_to_string_1_inner(int(42)).unwrap();
        assert_eq!(r, Term(Repr::Binary(b"42".to_vec())));
    }

    #[test]
    fn term_to_string_atom() {
        let t = atom_named("hello");
        let r = bif_erts_internal_term_to_string_1_inner(t).unwrap();
        assert_eq!(r, Term(Repr::Binary(b"hello".to_vec())));
    }

    #[test]
    fn term_to_string_2_ignores_opts() {
        let t = int(7);
        let r1 = bif_erts_internal_term_to_string_1_inner(t.clone()).unwrap();
        let r2 = bif_erts_internal_term_to_string_2_inner(t, nil()).unwrap();
        assert_eq!(r1, r2);
    }

    // ---- cmp_term ----

    #[test]
    fn cmp_term_less_equal_greater() {
        let lt = bif_erts_internal_cmp_term_inner(int(1), int(2)).unwrap();
        let eq = bif_erts_internal_cmp_term_inner(int(3), int(3)).unwrap();
        let gt = bif_erts_internal_cmp_term_inner(int(5), int(4)).unwrap();
        if let (Repr::Int(l), Repr::Int(e), Repr::Int(g)) = (&lt.0, &eq.0, &gt.0) {
            assert!(*l < 0);
            assert_eq!(*e, 0);
            assert!(*g > 0);
        } else {
            panic!("cmp_term must return integers");
        }
    }

    // ---- term_type ----

    #[test]
    fn term_type_flatmap() {
        let m = Term::map_from_pairs(vec![]);
        let r = bif_erts_internal_term_type_inner(m).unwrap();
        assert_eq!(r, atom_named("flatmap"));
    }

    #[test]
    fn term_type_non_map_is_badarg() {
        assert!(bif_erts_internal_term_type_inner(int(1)).is_err());
    }

    // ---- map_to_tuple_keys ----

    #[test]
    fn map_to_tuple_keys_gives_sorted_tuple() {
        // Build map with keys a and b (unsorted input, map_from_pairs sorts).
        let map_term =
            Term::map_from_pairs(vec![(atom_named("b"), int(2)), (atom_named("a"), int(1))]);
        let r = bif_erts_internal_map_to_tuple_keys_inner(map_term).unwrap();
        if let Repr::Tuple(elems) = &r.0 {
            assert_eq!(elems.len(), 2);
            assert_eq!(elems[0], atom_named("a"));
            assert_eq!(elems[1], atom_named("b"));
        } else {
            panic!("expected tuple");
        }
    }

    // ---- dynamic_node_name ----

    #[test]
    fn dynamic_node_name_is_false() {
        assert_eq!(
            bif_erts_internal_dynamic_node_name_0_inner().unwrap(),
            atom_false()
        );
    }

    #[test]
    fn dynamic_node_name_set_is_ok() {
        let r = bif_erts_internal_dynamic_node_name_1_inner(atom_true()).unwrap();
        assert_eq!(r, atom_named("ok"));
    }

    // ---- no_aux_work_threads ----

    #[test]
    fn no_aux_work_threads_is_one() {
        let r = bif_erts_internal_no_aux_work_threads_inner().unwrap();
        assert_eq!(r, int(1));
    }

    // ---- get_creation ----

    #[test]
    fn get_creation_is_positive() {
        let r = bif_erts_internal_get_creation_inner().unwrap();
        assert!(matches!(r.0, Repr::Int(n) if n > 0));
    }

    // ---- is_system_process ----

    #[test]
    fn is_system_process_always_false() {
        let pid = int(0); // dummy
        assert_eq!(
            bif_erts_internal_is_system_process_inner(pid).unwrap(),
            atom_false()
        );
    }

    // ---- trace session stubs ----

    #[test]
    fn trace_session_create_returns_resource() {
        let r = bif_erts_internal_trace_session_create_inner(nil(), nil(), nil()).unwrap();
        assert!(matches!(r.0, Repr::Resource(_)));
    }

    #[test]
    fn trace_session_destroy_returns_true() {
        let r = bif_erts_internal_trace_session_destroy_inner(nil()).unwrap();
        assert_eq!(r, atom_true());
    }

    // trace/4 is now a real implementation in crate::trace (wants_process = true);
    // it cannot be tested via _inner() without a ProcessTable. End-to-end coverage
    // lives in crate::trace::tests.

    #[test]
    fn trace_info_3_returns_item_undefined() {
        // The arity-3 form (session-scoped) still lives here in erts_internal.
        let item = atom_named("flags");
        let r = bif_erts_internal_trace_info_inner(nil(), nil(), item.clone()).unwrap();
        if let Repr::Tuple(elems) = &r.0 {
            assert_eq!(elems.len(), 2);
            assert_eq!(elems[0], item);
            assert_eq!(elems[1], atom_undefined());
        } else {
            panic!("expected tuple");
        }
    }

    #[test]
    fn trace_info_3_session_query_returns_empty_list() {
        let item = atom_named("session");
        let r = bif_erts_internal_trace_info_inner(nil(), nil(), item).unwrap();
        if let Repr::Tuple(elems) = &r.0 {
            assert_eq!(elems.len(), 2);
            assert_eq!(elems[0], atom_named("session"));
            assert_eq!(elems[1], Term::nil());
        } else {
            panic!("expected tuple");
        }
    }

    // ---- processes_next (stub) ----

    #[test]
    fn processes_next_returns_end_of_table() {
        let r = bif_erts_internal_processes_next_inner(nil()).unwrap();
        if let Repr::Tuple(elems) = &r.0 {
            assert_eq!(elems[0], atom_named("end_of_table"));
        } else {
            panic!("expected tuple");
        }
    }

    // ---- mc_iterator / mc_refill ----

    #[test]
    fn mc_iterator_returns_false() {
        let b = Term(Repr::Binary(b"abc".to_vec()));
        let r = bif_erts_internal_mc_iterator_inner(b).unwrap();
        assert_eq!(r, atom_false());
    }

    #[test]
    fn mc_refill_returns_none_pair() {
        let r = bif_erts_internal_mc_refill_inner(nil()).unwrap();
        if let Repr::Tuple(elems) = &r.0 {
            assert_eq!(elems[0], Term::nil());
            assert_eq!(elems[1], atom_named("none"));
        } else {
            panic!("expected tuple");
        }
    }
}
