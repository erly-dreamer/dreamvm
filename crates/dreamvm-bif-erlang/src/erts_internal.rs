//! Runtime support for OTP's internal `erts_internal` module.
//!
//! OTP preloaded modules call this surface for low-level term operations,
//! runtime queries, and services that C BEAM normally implements inside ERTS.
//! This module owns the stateless entries and the entries backed by
//! [`crate::VmRegistries`]. It also implements the native `atomics` resource
//! and its public `atomics:*` operations.
//!
//! ## Dispatch boundaries
//!
//! An `erts_internal` export does not necessarily have a BIF body here:
//!
//! - Process-table operations such as garbage collection, process flags, and
//!   monitor cleanup live in [`crate::process`].
//! - Trace operations and system-monitor state live in [`crate::trace`].
//! - Map iteration lives in `dreamvm-bif-maps`.
//! - Port operations, code scans, ETS iteration, distribution work, and
//!   debugger notifications that need scheduler state are intercepted by
//!   `dreamvm-interp`.
//! - Pure Erlang exports run from OTP's preloaded `erts_internal.beam` module.
//! - DREAM registers `counters:*` directly, so it does not route those calls
//!   through OTP's `erts_internal:counters_*` helpers.
//!
//! Keep these ownership boundaries explicit. A stateless fallback must not be
//! described as the scheduler-aware implementation that intercepts it.
//!
//! ## Compatibility limitations
//!
//! Several entries preserve the return shape expected by OTP callers without
//! providing the corresponding C BEAM subsystem:
//!
//! - Allocator and carrier instrumentation report `not_enabled` through a
//!   zero-message result because DREAM has no allocator histograms.
//! - ETS binary introspection returns empty lists, and literal-area and code
//!   cleaner operations are no-ops.
//! - Dirty-scheduler requests remain on the normal scheduler. Scheduler wall
//!   time collection helpers return disabled or empty results.
//! - `new_connection/1`, `abort_pending_connection/2`, and
//!   `create_dist_channel/3` return compatibility placeholders; actual
//!   connection driving is owned by the runtime's distribution layer.
//! - Off-scheduler port fallbacks raise `badarg`. The interpreter owns the
//!   scheduler-aware port path, including the IP trace driver's control
//!   callback. The flat `port_control/3` fallback and `port_call/3` return
//!   OTP's `badarg` sentinel; the public `erlang` wrappers turn it into an
//!   exception.
//!
//! Function documentation below states each fallback's exact behavior. OTP's
//! pinned `erts_internal.erl` and ERTS implementation remain the authority for
//! argument validation, return shapes, and errors.

use std::any::Any;
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};

use dreamvm_bif_traits::EnvOps;
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_bif_traits::{
    BifArgs, ExceptionSpec, NativeCall, NativeCallInstallRejection, NativeOutcome,
};
use dreamvm_error::Exception;
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_error::{
    YieldingBifContinuation, YieldingBifSeed, YieldingBifStart, YieldingBifStep,
    YieldingMapSnapshotId, YieldingResumeContext, YieldingResumeFailure, YieldingRootId,
    YieldingRootSeed,
};
use dreamvm_term::{ErasedResource, ReprView, ResourceRef, Term};
use erly_symbols::Atom;

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_scalar_install_failure<'call>(
    call: &mut NativeCall<'call>,
    rejection: NativeCallInstallRejection,
) -> NativeOutcome<'call> {
    let exception = match rejection {
        NativeCallInstallRejection::Allocation
        | NativeCallInstallRejection::Build(
            dreamvm_term::RegionSetTermBuildRejection::Allocation
            | dreamvm_term::RegionSetTermBuildRejection::Capacity,
        ) => ExceptionSpec::SystemLimit,
        NativeCallInstallRejection::ForeignCall
        | NativeCallInstallRejection::ArgumentOutOfRange
        | NativeCallInstallRejection::TerminalAlreadyInstalled
        | NativeCallInstallRejection::BackendInvariant
        | NativeCallInstallRejection::Build(_) => ExceptionSpec::RustPanic,
    };
    call.raise(exception)
        .expect("a rejected scalar BIF leaves the exception terminal available")
}

// ---------------------------------------------------------------------------
// Atom helpers
// ---------------------------------------------------------------------------

#[inline]
fn atom_named(s: &str) -> Term {
    Term::atom(Atom::from_utf8(s.as_bytes()).expect("static atom"))
}

/// The `ok` result atom. Returned by `atomics:add/3`, `put/3`, `sub/3`,
/// `exchange/3`, and `compare_exchange/4`, so on an `atomics:add` storm this is
/// a hot path. `Term::cached_ok()` returns the immediate atom word without an
/// atom-registry lookup.
#[inline]
fn ok() -> Term {
    Term::cached_ok()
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
// All other operations (get, put, add, add_get, sub, sub_get, exchange,
// compare_exchange, info) are either NIFs (`nif_error(undef)` fallbacks) or
// pure Erlang wrappers (sub/3, sub_get/3 delegate to add/3 and add_get/3).
// DREAM implements all of them as native BIFs registered under `atomics:*`
// below, bypassing both the NIFs and the Erlang wrappers.
// `atomics:new/2` is also registered natively (it's a thin Erlang wrapper in
// OTP that calls `erts_internal:atomics_new/2`; since DREAM bypasses atomics.erl,
// the native registration is required).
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
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn new(size: usize, mode: AtomicsMode) -> Arc<Self> {
        let mut cells = Vec::with_capacity(size);
        cells.resize_with(size, || AtomicI64::new(0));
        Arc::new(Self { cells, mode })
    }

    fn into_resource_ref(self: Arc<Self>) -> ResourceRef {
        let erased: Arc<dyn ErasedResource> = self;
        ResourceRef::from_erased(erased, std::any::type_name::<AtomicsResource>())
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    fn try_new(
        size: usize,
        mode: AtomicsMode,
    ) -> Result<Arc<Self>, std::collections::TryReserveError> {
        let mut cells = Vec::new();
        cells.try_reserve_exact(size)?;
        cells.resize_with(size, || AtomicI64::new(0));
        Ok(Arc::new(Self { cells, mode }))
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
#[path = "atomics_selected.rs"]
mod atomics_selected;
#[cfg(feature = "term-heap-kernel-migration")]
pub use atomics_selected::*;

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
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn with_atomics<F, R>(ref_term: &Term, f: F) -> Result<R, Exception>
where
    F: FnOnce(&AtomicsResource) -> Result<R, Exception>,
{
    let ReprView::Resource(res) = ref_term.view() else {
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
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn atomics_cell_index(index: &Term, len: usize) -> Result<usize, Exception> {
    let n = match index.view() {
        ReprView::Int(n) => n,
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

/// Extract a `num_bigint::BigInt` from an integer term, or `badarg`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn int_bigint(t: &Term) -> Result<num_bigint::BigInt, Exception> {
    match t.view() {
        ReprView::Int(n) => Ok(num_bigint::BigInt::from(n)),
        ReprView::BigInt(n) => Ok(n.clone()),
        _ => Err(Exception::badarg_no_interner()),
    }
}

/// Decode a *value* argument (`put` / `exchange` desired / `compare_exchange`
/// expected & desired), returning the raw 64-bit pattern to store.
///
/// OTP `get_value` (`erl_bif_atomics.c:111`): signed arrays use `term_to_Sint64`
/// (range `-2^63 .. 2^63-1`); unsigned arrays use `term_to_Uint64`
/// (range `0 .. 2^64-1`). Anything outside the declared range is `badarg`.
/// The stored bits are identical (two's-complement) regardless of mode.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn value_arg(mode: AtomicsMode, t: &Term) -> Result<i64, Exception> {
    // Fast path: a small integer decodes without allocating a `BigInt`. Small
    // ints are i61-bounded, so a signed store always fits; an unsigned store
    // fits iff it is non-negative (a negative small int is out of `Uint64`).
    if let ReprView::Int(n) = t.view() {
        return match mode {
            AtomicsMode::Signed => Ok(n),
            AtomicsMode::Unsigned if n >= 0 => Ok(n),
            AtomicsMode::Unsigned => Err(Exception::badarg_no_interner()),
        };
    }
    let n = int_bigint(t)?;
    match mode {
        AtomicsMode::Signed => {
            num_traits::ToPrimitive::to_i64(&n).ok_or_else(Exception::badarg_no_interner)
        }
        AtomicsMode::Unsigned => num_traits::ToPrimitive::to_u64(&n)
            .map(|u| u as i64)
            .ok_or_else(Exception::badarg_no_interner),
    }
}

/// Decode an *increment* argument (`add` / `add_get` / `sub` / `sub_get`),
/// returning the raw 64-bit pattern to add.
///
/// OTP `get_incr` (`erl_bif_atomics.c:119`) is `term_to_Sint64 ||
/// term_to_Uint64`: the increment may be any signed *or* unsigned 64-bit value
/// (`-2^63 .. 2^64-1`). It is applied as a two's-complement 64-bit add. So
/// `add(_, _, 2^64-1)` is the same as adding the bit pattern `-1`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn incr_arg(t: &Term) -> Result<i64, Exception> {
    // Fast path: a small-integer increment is already a valid `Sint64`. This is
    // the atomics:add / add_get hot path, so skip the per-call `BigInt`.
    if let ReprView::Int(n) = t.view() {
        return Ok(n);
    }
    let n = int_bigint(t)?;
    if let Some(s) = num_traits::ToPrimitive::to_i64(&n) {
        return Ok(s);
    }
    num_traits::ToPrimitive::to_u64(&n)
        .map(|u| u as i64)
        .ok_or_else(Exception::badarg_no_interner)
}

/// Decode a *decrement* argument for `sub` / `sub_get`, returning the raw
/// 64-bit pattern of `-Decr` to add.
///
/// OTP `atomics:sub/3` is the Erlang wrapper `add(Ref, Ix, -Decr)`: `Decr` is
/// negated with arbitrary precision *first*, and the result then flows through
/// `add`'s `get_incr` range (`-2^63 .. 2^64-1`). So a `Decr` whose negation
/// lands outside that range (e.g. `2^64-1`, whose negation is `-(2^64-1)`)
/// raises `badarg`, exactly as OTP does.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn decr_arg(t: &Term) -> Result<i64, Exception> {
    // Fast path: a small-integer decrement negates within i64 (small ints are
    // i61-bounded, so `-n` never overflows), skipping the per-call `BigInt`.
    if let ReprView::Int(n) = t.view() {
        return Ok(-n);
    }
    let neg = -int_bigint(t)?;
    if let Some(s) = num_traits::ToPrimitive::to_i64(&neg) {
        return Ok(s);
    }
    num_traits::ToPrimitive::to_u64(&neg)
        .map(|u| u as i64)
        .ok_or_else(Exception::badarg_no_interner)
}

/// Render a stored 64-bit pattern back into a `Term` per the array's sign mode.
///
/// OTP `bld_atomic` (`erl_bif_atomics.c:125`): signed -> the value as a signed
/// integer; unsigned -> the value as an unsigned integer (a positive bignum
/// when the high bit is set, i.e. `> i64::MAX`).
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn bld_value(mode: AtomicsMode, bits: i64) -> Term {
    match mode {
        AtomicsMode::Signed => Term::int(bits),
        AtomicsMode::Unsigned => Term::bigint_or_int(num_bigint::BigInt::from(bits as u64)),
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
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "erts_internal", name = "atomics_new", arity = 2, cost = 2)]
pub fn bif_erts_internal_atomics_new(arity: Term, opts: Term) -> Result<Term, Exception> {
    let size = match arity.view() {
        ReprView::Int(n) if n > 0 => n as usize,
        _ => return Err(Exception::badarg_no_interner()),
    };
    // EncodedOpts is an integer bitmask. Bit 0 = signed (default).
    // Any other bits are unknown opts -> badarg per OTP behaviour.
    let opt_bits = match opts.view() {
        ReprView::Int(n) => n,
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
    Ok(Term::resource(resource))
}

// ---------------------------------------------------------------------------
// atomics:get/2, put/3, add/3, add_get/3, exchange/3, compare_exchange/4,
// info/1 -- NIFs in OTP; DREAM registers them as native BIFs under `atomics:`
// ---------------------------------------------------------------------------

/// `atomics:get(Ref, Ix) -> integer()`.
///
/// OTP source: `atomics.erl` NIF `get/2`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "atomics", name = "get", arity = 2, cost = 1)]
pub fn bif_atomics_get(ref_term: Term, index: Term) -> Result<Term, Exception> {
    with_atomics(&ref_term, |a| {
        let idx = atomics_cell_index(&index, a.cells.len())?;
        Ok(bld_value(a.mode, a.cells[idx].load(Ordering::SeqCst)))
    })
}

/// `atomics:put(Ref, Ix, Value) -> ok`.
///
/// OTP source: `atomics.erl` NIF `put/3`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "atomics", name = "put", arity = 3, cost = 1)]
pub fn bif_atomics_put(ref_term: Term, index: Term, value: Term) -> Result<Term, Exception> {
    with_atomics(&ref_term, |a| {
        let idx = atomics_cell_index(&index, a.cells.len())?;
        let v = value_arg(a.mode, &value)?;
        a.cells[idx].store(v, Ordering::SeqCst);
        Ok(ok())
    })
}

/// `atomics:add(Ref, Ix, Incr) -> ok`.
///
/// OTP source: `atomics.erl` NIF `add/3`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "atomics", name = "add", arity = 3, cost = 1)]
pub fn bif_atomics_add(ref_term: Term, index: Term, incr: Term) -> Result<Term, Exception> {
    with_atomics(&ref_term, |a| {
        let idx = atomics_cell_index(&index, a.cells.len())?;
        let delta = incr_arg(&incr)?;
        a.cells[idx].fetch_add(delta, Ordering::SeqCst);
        Ok(ok())
    })
}

/// `atomics:add_get(Ref, Ix, Incr) -> integer()`.
///
/// Atomically adds `Incr` and returns the new value.
/// OTP source: `atomics.erl` NIF `add_get/3`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "atomics", name = "add_get", arity = 3, cost = 1)]
pub fn bif_atomics_add_get(ref_term: Term, index: Term, incr: Term) -> Result<Term, Exception> {
    with_atomics(&ref_term, |a| {
        let idx = atomics_cell_index(&index, a.cells.len())?;
        let delta = incr_arg(&incr)?;
        let prev = a.cells[idx].fetch_add(delta, Ordering::SeqCst);
        Ok(bld_value(a.mode, prev.wrapping_add(delta)))
    })
}

/// `atomics:exchange(Ref, Ix, Desired) -> integer()`.
///
/// Atomically sets to `Desired` and returns the previous value.
/// OTP source: `atomics.erl` NIF `exchange/3`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "atomics", name = "exchange", arity = 3, cost = 1)]
pub fn bif_atomics_exchange(ref_term: Term, index: Term, desired: Term) -> Result<Term, Exception> {
    with_atomics(&ref_term, |a| {
        let idx = atomics_cell_index(&index, a.cells.len())?;
        let new_val = value_arg(a.mode, &desired)?;
        let old = a.cells[idx].swap(new_val, Ordering::SeqCst);
        Ok(bld_value(a.mode, old))
    })
}

/// `atomics:compare_exchange(Ref, Ix, Expected, Desired) -> ok | integer()`.
///
/// CAS: if current == Expected, set to Desired and return `ok`. Otherwise
/// return the actual current value.
/// OTP source: `atomics.erl` NIF `compare_exchange/4`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "atomics", name = "compare_exchange", arity = 4, cost = 1)]
pub fn bif_atomics_compare_exchange(
    ref_term: Term,
    index: Term,
    expected: Term,
    desired: Term,
) -> Result<Term, Exception> {
    with_atomics(&ref_term, |a| {
        let idx = atomics_cell_index(&index, a.cells.len())?;
        let exp = value_arg(a.mode, &expected)?;
        let new_val = value_arg(a.mode, &desired)?;
        match a.cells[idx].compare_exchange(exp, new_val, Ordering::SeqCst, Ordering::SeqCst) {
            Ok(_) => Ok(ok()),
            Err(actual) => Ok(bld_value(a.mode, actual)),
        }
    })
}

/// `atomics:info(Ref) -> #{size, max, min, memory}`.
///
/// OTP source: `atomics.erl` NIF `info/1`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "atomics", name = "info", arity = 1, cost = 1)]
pub fn bif_atomics_info(ref_term: Term) -> Result<Term, Exception> {
    with_atomics(&ref_term, |a| {
        let size = a.cells.len() as i64;
        // OTP `atomics_info_1` (erl_bif_atomics.c:245): signed -> [SINT64_MIN,
        // SINT64_MAX]; unsigned -> [0, UINT64_MAX]. For unsigned, `max` is
        // `2^64-1`, a positive bignum -- not `i64::MAX`.
        let (min_val, max_val): (Term, Term) = match a.mode {
            AtomicsMode::Signed => (Term::int(i64::MIN), Term::int(i64::MAX)),
            AtomicsMode::Unsigned => (
                Term::int(0),
                Term::bigint_or_int(num_bigint::BigInt::from(u64::MAX)),
            ),
        };
        // Memory: approximate allocation (Vec<AtomicI64> = 8 bytes each).
        let memory = size * 8;
        let pairs = vec![
            (atom_named("size"), Term::int(size)),
            (atom_named("max"), max_val),
            (atom_named("min"), min_val),
            (atom_named("memory"), Term::int(memory)),
        ];
        Ok(Term::map_from_pairs(pairs))
    })
}

// ---------------------------------------------------------------------------
// atomics:new/2
// ---------------------------------------------------------------------------

/// `atomics:new(Arity, Opts) -> atomics_ref()`.
///
/// Native bypass for the preloaded `atomics.erl` `new/2` function, which OTP
/// implements as a thin Erlang wrapper that calls `erts_internal:atomics_new/2`.
/// Since DREAM bypasses the `atomics` module entirely (all `atomics:*` BIFs are
/// registered natively here), `atomics:new/2` must be registered directly.
///
/// `Opts` is a list of `{signed, boolean()}` tuples. Default is signed (`true`).
/// Unknown option tuples raise `badarg`.
///
/// OTP source: `erts/preloaded/src/atomics.erl` `new/2` + `encode_opts/2`;
/// `erts/emulator/beam/erl_bif_atomics.c` `erts_internal_atomics_new_2`
/// (OTP_SIGNED = 1 bsl 0, default = OPT_SIGNED).
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "atomics", name = "new", arity = 2, cost = 2)]
pub fn bif_atomics_new(arity: Term, opts: Term) -> Result<Term, Exception> {
    let size = match arity.view() {
        ReprView::Int(n) if n > 0 => n as usize,
        _ => return Err(Exception::badarg_no_interner()),
    };
    // Decode [{signed, true|false}] into a bitmask. Default is signed (bit 0 set).
    // OTP atomics.erl: `?OPT_DEFAULT = ?OPT_SIGNED = (1 bsl 0)`.
    let mut opt_bits: i64 = 1; // default: signed
    let mut cur = &opts;
    loop {
        match cur.view() {
            ReprView::Nil => break,
            ReprView::Cons(pair_h, pair_t) => {
                let (head, tail) = (pair_h, pair_t);
                // Each head must be `{signed, true|false}`.
                match head.view() {
                    ReprView::Tuple(elems) if elems.len() == 2 => {
                        let key = &elems[0];
                        let val = &elems[1];
                        let is_signed_key = matches!(key.view(), ReprView::Atom(a) if a.atom().as_str() == "signed");
                        if !is_signed_key {
                            return Err(Exception::badarg_no_interner());
                        }
                        match val.view() {
                            ReprView::Atom(a) if a.atom().as_str() == "true" => {
                                opt_bits |= 1;
                            }
                            ReprView::Atom(a) if a.atom().as_str() == "false" => {
                                opt_bits &= !1;
                            }
                            _ => return Err(Exception::badarg_no_interner()),
                        }
                    }
                    _ => return Err(Exception::badarg_no_interner()),
                }
                cur = tail;
            }
            _ => return Err(Exception::badarg_no_interner()),
        }
    }
    let mode = if opt_bits & 1 != 0 {
        AtomicsMode::Signed
    } else {
        AtomicsMode::Unsigned
    };
    let resource = AtomicsResource::new(size, mode).into_resource_ref();
    Ok(Term::resource(resource))
}

// ---------------------------------------------------------------------------
// atomics:sub/3  +  atomics:sub_get/3
// ---------------------------------------------------------------------------

/// `atomics:sub(Ref, Ix, Decr) -> ok`.
///
/// Atomically subtract `Decr` from the atomic at index `Ix`. Equivalent to
/// `atomics:add(Ref, Ix, -Decr)`.
///
/// In OTP `atomics:sub/3` is a pure Erlang wrapper around `atomics:add/3`;
/// there is no C BIF. DREAM registers it natively because the `atomics` module
/// is bypassed (all `atomics:*` calls route here, never to the preloaded .beam).
///
/// OTP source: `erts/preloaded/src/atomics.erl` `sub/3` ->
/// `?MODULE:add(Ref, Ix, -Decr)`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "atomics", name = "sub", arity = 3, cost = 1)]
pub fn bif_atomics_sub(ref_term: Term, index: Term, decr: Term) -> Result<Term, Exception> {
    with_atomics(&ref_term, |a| {
        let idx = atomics_cell_index(&index, a.cells.len())?;
        let delta = decr_arg(&decr)?;
        a.cells[idx].fetch_add(delta, Ordering::SeqCst);
        Ok(ok())
    })
}

/// `atomics:sub_get(Ref, Ix, Decr) -> integer()`.
///
/// Atomically subtract `Decr` from the atomic at index `Ix` and return the
/// new value. Equivalent to `atomics:add_get(Ref, Ix, -Decr)`.
///
/// In OTP `atomics:sub_get/3` is a pure Erlang wrapper around `atomics:add_get/3`;
/// there is no C BIF. DREAM registers it natively because the `atomics` module
/// is bypassed.
///
/// OTP source: `erts/preloaded/src/atomics.erl` `sub_get/3` ->
/// `?MODULE:add_get(Ref, Ix, -Decr)`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "atomics", name = "sub_get", arity = 3, cost = 1)]
pub fn bif_atomics_sub_get(ref_term: Term, index: Term, decr: Term) -> Result<Term, Exception> {
    with_atomics(&ref_term, |a| {
        let idx = atomics_cell_index(&index, a.cells.len())?;
        let delta = decr_arg(&decr)?;
        let prev = a.cells[idx].fetch_add(delta, Ordering::SeqCst);
        Ok(bld_value(a.mode, prev.wrapping_add(delta)))
    })
}

// ---------------------------------------------------------------------------
// erts_internal:binary_to_integer/2
// ---------------------------------------------------------------------------

/// `erts_internal:binary_to_integer(Binary, Base) -> integer() | big | badarg`.
///
/// Called from `erlang.erl` `binary_to_integer/2` (and /1 via `Base = 10`).
/// The OTP BEAM wrapper owns the big-integer fallback and public exception.
///
/// OTP source: `erts/emulator/beam/big.c::chars_to_integer`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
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
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn extract_base(base: &Term) -> Result<u32, Exception> {
    match base.view() {
        ReprView::Int(b) if (2..=36).contains(&b) => Ok(b as u32),
        _ => Err(Exception::badarg_no_interner()),
    }
}

/// OTP 29 `big.c::digits_per_small_lookup` for this target word size.
#[cfg(all(feature = "term-heap-kernel-migration", target_pointer_width = "64"))]
const BINARY_DIGITS_PER_SMALL: [u8; 35] = [
    59, 37, 29, 25, 22, 21, 19, 18, 17, 17, 16, 15, 15, 15, 14, 14, 14, 13, 13, 13, 13, 13, 12, 12,
    12, 12, 12, 12, 12, 11, 11, 11, 11, 11, 11,
];

#[cfg(all(feature = "term-heap-kernel-migration", target_pointer_width = "32"))]
const BINARY_DIGITS_PER_SMALL: [u8; 35] = [
    27, 17, 13, 11, 10, 9, 9, 8, 8, 7, 7, 7, 7, 6, 6, 6, 6, 6, 6, 6, 6, 5, 5, 5, 5, 5, 5, 5, 5, 5,
    5, 5, 5, 5, 5,
];

#[cfg(feature = "term-heap-kernel-migration")]
const BINARY_INTEGER_WINDOW: usize = 512;

#[cfg(feature = "term-heap-kernel-migration")]
struct BinaryToIntegerSeed {
    base: u32,
    len: usize,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl YieldingBifSeed for BinaryToIntegerSeed {
    fn root_seed_count(&self) -> usize {
        1
    }

    fn root_seed(&self, index: usize) -> Option<YieldingRootSeed> {
        (index == 0).then_some(YieldingRootSeed::Argument(0))
    }

    fn bind(
        self: Box<Self>,
        roots: &[YieldingRootId],
        map_snapshots: &[YieldingMapSnapshotId],
    ) -> Result<Box<dyn YieldingBifContinuation>, YieldingResumeFailure> {
        let [source] = roots else {
            return Err(YieldingResumeFailure::InvalidRoot);
        };
        if !map_snapshots.is_empty() {
            return Err(YieldingResumeFailure::InvalidRoot);
        }
        Ok(Box::new(BinaryToIntegerContinuation {
            source: *source,
            base: self.base,
            len: self.len,
            cursor: 0,
            negative: false,
            phase: BinaryIntegerPhase::Sign,
            magnitude: 0,
            pending: None,
        }))
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Clone, Copy)]
enum BinaryIntegerPhase {
    Sign,
    LeadingZeros,
    Digits,
}

#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Clone, Copy)]
enum BinaryIntegerTerminal {
    Atom(&'static str),
    Integer(i64),
}

#[cfg(feature = "term-heap-kernel-migration")]
struct BinaryToIntegerContinuation {
    source: YieldingRootId,
    base: u32,
    len: usize,
    cursor: usize,
    negative: bool,
    phase: BinaryIntegerPhase,
    magnitude: i64,
    pending: Option<BinaryIntegerTerminal>,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl BinaryToIntegerContinuation {
    fn publish(
        &self,
        context: &mut YieldingResumeContext<'_>,
        reductions: u32,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        let terminal = self
            .pending
            .ok_or(YieldingResumeFailure::BackendInvariant)?;
        let plan = dreamvm_term::PreparedTermBuildPlan::build(0, move |builder, roots| {
            debug_assert!(roots.is_empty());
            let result = match terminal {
                BinaryIntegerTerminal::Atom(name) => builder.atom(Atom::known(name))?,
                BinaryIntegerTerminal::Integer(value) => builder.signed_integer(value)?,
            };
            builder.select_result(result)
        });
        let plan = match plan {
            Ok(plan) => plan,
            Err(
                dreamvm_term::RegionSetTermBuildRejection::Allocation
                | dreamvm_term::RegionSetTermBuildRejection::Capacity,
            ) => return Ok(YieldingBifStep::Yielded { reductions }),
            Err(_) => return Err(YieldingResumeFailure::Build),
        };
        match context.return_prepared_term_plan(plan) {
            Ok(()) => Ok(YieldingBifStep::Complete { reductions }),
            Err(
                YieldingResumeFailure::Allocation
                | YieldingResumeFailure::Build
                | YieldingResumeFailure::RootInventory,
            ) => Ok(YieldingBifStep::Yielded { reductions }),
            Err(error) => Err(error),
        }
    }

    fn finish(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
        terminal: BinaryIntegerTerminal,
        reductions: u32,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        self.pending = Some(terminal);
        self.publish(context, reductions)
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
impl YieldingBifContinuation for BinaryToIntegerContinuation {
    fn resume(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        if self.pending.is_some() {
            return self.publish(context, 0);
        }
        let take = (self.len - self.cursor).min(BINARY_INTEGER_WINDOW);
        let mut bytes = [0u8; BINARY_INTEGER_WINDOW];
        match context.copy_binary_window(self.source, self.cursor, &mut bytes[..take]) {
            Ok(true) => {}
            Ok(false) => return Err(YieldingResumeFailure::BackendInvariant),
            Err(YieldingResumeFailure::Allocation | YieldingResumeFailure::RootInventory) => {
                return Ok(YieldingBifStep::Yielded { reductions: 0 });
            }
            Err(error) => return Err(error),
        }
        for (index, byte) in bytes[..take].iter().copied().enumerate() {
            let position = self.cursor + index;
            let reductions = (index + 1).div_ceil(64) as u32;
            if matches!(self.phase, BinaryIntegerPhase::Sign) {
                self.phase = BinaryIntegerPhase::LeadingZeros;
                if byte == b'-' || byte == b'+' {
                    self.negative = byte == b'-';
                    if position + 1 == self.len {
                        return self.finish(
                            context,
                            BinaryIntegerTerminal::Atom("badarg"),
                            reductions,
                        );
                    }
                    continue;
                }
            }
            if matches!(self.phase, BinaryIntegerPhase::LeadingZeros) {
                if byte == b'0' {
                    continue;
                }
                // big.c checks the significant length before the first
                // nonzero byte's digit, including when that byte is invalid.
                if self.len - position
                    > usize::from(BINARY_DIGITS_PER_SMALL[(self.base - 2) as usize])
                {
                    return self.finish(context, BinaryIntegerTerminal::Atom("big"), reductions);
                }
                self.phase = BinaryIntegerPhase::Digits;
            }
            let digit = match byte {
                b'0'..=b'9' => u32::from(byte - b'0'),
                b'A'..=b'Z' => u32::from(byte - b'A') + 10,
                b'a'..=b'z' => u32::from(byte - b'a') + 10,
                _ => {
                    return self.finish(context, BinaryIntegerTerminal::Atom("badarg"), reductions);
                }
            };
            if digit >= self.base {
                return self.finish(context, BinaryIntegerTerminal::Atom("badarg"), reductions);
            }
            self.magnitude = self
                .magnitude
                .checked_mul(i64::from(self.base))
                .and_then(|value| value.checked_add(i64::from(digit)))
                .ok_or(YieldingResumeFailure::BackendInvariant)?;
        }
        self.cursor += take;
        let reductions = take.div_ceil(64) as u32;
        if self.cursor < self.len {
            return Ok(YieldingBifStep::Yielded { reductions });
        }
        let value = if matches!(self.phase, BinaryIntegerPhase::Digits) {
            if self.negative {
                -self.magnitude
            } else {
                self.magnitude
            }
        } else {
            0
        };
        self.finish(context, BinaryIntegerTerminal::Integer(value), reductions)
    }
}

/// Return OTP's internal small-integer parser protocol without owning bytes.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(
    module = "erts_internal",
    name = "binary_to_integer",
    arity = 2,
    cost = 1,
    charge_owner = "continuation"
)]
pub fn bif_erts_internal_binary_to_integer_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    let base = match args.with_term_ref(1, |value| value.as_small()) {
        Ok(Some(base)) if (2..=36).contains(&base) => base as u32,
        Ok(_) => {
            return call
                .return_atom(args, Atom::known("badarg"))
                .unwrap_or_else(|failure| selected_scalar_install_failure(call, failure));
        }
        Err(failure) => {
            return call
                .raise(crate::arith::selected_access_exception(failure))
                .expect("binary integer base access terminal");
        }
    };
    let bit_len = match args.with_term_ref(0, |value| value.bitstring_bit_len()) {
        Ok(Ok(Some(bit_len))) if bit_len % 8 == 0 => bit_len,
        Ok(Ok(_)) => {
            return call
                .return_atom(args, Atom::known("badarg"))
                .unwrap_or_else(|failure| selected_scalar_install_failure(call, failure));
        }
        Ok(Err(failure)) => {
            return call
                .raise(crate::arith::selected_projection_exception(failure))
                .expect("binary integer source projection terminal");
        }
        Err(failure) => {
            return call
                .raise(crate::arith::selected_access_exception(failure))
                .expect("binary integer source access terminal");
        }
    };
    let Ok(len) = usize::try_from(bit_len / 8) else {
        return call
            .raise(ExceptionSpec::SystemLimit)
            .expect("binary integer length terminal");
    };
    if len == 0 {
        return call
            .return_atom(args, Atom::known("badarg"))
            .unwrap_or_else(|failure| selected_scalar_install_failure(call, failure));
    }
    NativeOutcome::YieldingBifStart(YieldingBifStart::new(BinaryToIntegerSeed { base, len }))
}

// ---------------------------------------------------------------------------
// erts_internal:term_to_string/1,2
// ---------------------------------------------------------------------------

/// `erts_internal:term_to_string(Term) -> string()`.
///
/// Internal pretty-print: renders a term as a charlist (list of Unicode
/// codepoints). Used by OTP's `init:things_to_string/1` and crash-dump
/// paths, both of which use `++` (list concatenation) on the result.
///
/// OTP C implementation uses `buf_to_intlist` which converts bytes to a list
/// of integers -- i.e. returns a charlist, NOT a binary.
///
/// OTP source: `erts/emulator/beam/bif.c:4146` (`erts_internal_term_to_string_2`);
/// called by `erts/preloaded/src/init.erl:666` as `" (" ++ term_to_string(X,
/// 32768) ++ ")"`.
#[dreamvm_bif_macro::bif(module = "erts_internal", name = "term_to_string", arity = 1, cost = 2)]
pub fn bif_erts_internal_term_to_string_1(term: Term) -> Result<Term, Exception> {
    let s = format!("{term}");
    Ok(str_to_charlist(&s))
}

/// `erts_internal:term_to_string(Term, Limit) -> string()`.
///
/// Two-argument form; `Limit` is a positive integer (> 1) capping the output
/// length in characters, or `undefined` for no limit.  When the rendered
/// string exceeds `Limit` characters, it is truncated to `Limit` chars and
/// `"..."` is appended (matching OTP's `%.*T` precision behaviour in
/// `erts_dsprintf`).
///
/// OTP source: `erts/emulator/beam/bif.c:4146`
/// (`erts_internal_term_to_string_2`).  OTP validates:
///   - integer and `2 < val < INT_MAX` -> use as limit
///   - atom `undefined` -> no limit (INT_MAX)
///   - anything else -> badarg
///
/// OTP's limit is a depth-printer precision (`%.*T`), not a strict char
/// count; DREAM approximates this with a simple char-count cap which is
/// close enough for all callers (`init.erl` uses 32768 as a "don't crash"
/// guard, not a pixel-precise truncation point).
#[dreamvm_bif_macro::bif(module = "erts_internal", name = "term_to_string", arity = 2, cost = 2)]
pub fn bif_erts_internal_term_to_string_2(term: Term, limit: Term) -> Result<Term, Exception> {
    // Decode the limit: integer > 1, or the atom `undefined`.
    let max_chars: Option<usize> = match limit.view() {
        ReprView::Int(n) if n > 1 && n < i64::MAX => Some(n as usize),
        ReprView::Atom(a) if a.atom().as_str() == "undefined" => None,
        _ => return Err(Exception::badarg_no_interner()),
    };

    let s = format!("{term}");
    let truncated = match max_chars {
        None => s,
        Some(max) => {
            // Count Unicode chars (not bytes) to match OTP char-level semantics.
            let char_count = s.chars().count();
            if char_count <= max {
                s
            } else {
                // Take at most `max` chars and append the truncation marker.
                let head: String = s.chars().take(max).collect();
                head + "..."
            }
        }
    };
    Ok(str_to_charlist(&truncated))
}

/// Convert a Rust `&str` to an Erlang charlist (proper list of integer codepoints).
///
/// This matches OTP's `buf_to_intlist` in `bif.c`, which is what all the
/// `*_to_string` C BIFs ultimately call to produce their return value.
fn str_to_charlist(s: &str) -> Term {
    let mut list = Term::nil();
    for cp in s.chars().rev() {
        list = Term::cons(Term::int(cp as i64), list);
    }
    list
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
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "erts_internal", name = "cmp_term", arity = 2, cost = 1)]
pub fn bif_erts_internal_cmp_term(a: Term, b: Term) -> Result<Term, Exception> {
    use std::cmp::Ordering as CmpOrd;
    let result = match a.cmp(&b) {
        CmpOrd::Less => -1i64,
        CmpOrd::Equal => 0,
        CmpOrd::Greater => 1,
    };
    Ok(Term::int(result))
}

/// Compare resident terms and return -1, 0, or 1.
///
/// The yielding comparison retains both arguments across bounded semantic work.
/// Map order follows the comparison operators. Pinned OTP's exact-mode
/// flat-map shortcut can instead depend on atom intern order.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(
    module = "erts_internal",
    name = "cmp_term",
    arity = 2,
    cost = 0,
    charge_owner = "continuation"
)]
pub fn bif_erts_internal_cmp_term_selected<'call>(
    _call: &mut NativeCall<'call>,
    _args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    dreamvm_bif_traits::NativeOutcome::YieldingBifStart(crate::cmp::start_exact_order())
}

// ---------------------------------------------------------------------------
// erts_internal:term_type/1
// ---------------------------------------------------------------------------

/// `erts_internal:term_type(Term) -> atom()`.
///
/// Returns an atom naming the internal representation type of `Term`.  Used by
/// `erts_debug:size/1` to walk term internals and distinguish flat maps from
/// hashmap trie nodes; also used internally by `erts_debug:term_type/1`.
///
/// OTP source: `erts/emulator/beam/erl_map.c` `erts_internal_term_type_1`.
///
/// **Return value by input (pinned against OTP 29.0.5):**
///
/// | BEAM type       | Atom returned       |
/// |-----------------|---------------------|
/// | atom            | `atom`              |
/// | small integer   | `fixnum`            |
/// | float           | `hfloat`            |
/// | nil (`[]`)      | `nil`               |
/// | non-empty list  | `list`              |
/// | tuple           | `tuple`             |
/// | small map       | `flatmap`           |
/// | large map       | `hashmap`           |
/// | binary          | `sub_binary`        |
/// | pid             | `pid`               |
/// | reference       | `reference`         |
/// | bignum          | `bignum`            |
/// | fun (local)     | `fun`               |
/// | fun (external)  | `export`            |
///
/// OTP does not raise `badarg` for non-map inputs. This is a general type query,
/// so every supported BEAM term returns a type atom.
#[dreamvm_bif_macro::bif(module = "erts_internal", name = "term_type", arity = 1, cost = 1)]
pub fn bif_erts_internal_term_type(term: Term) -> Result<Term, Exception> {
    let type_atom = match term.view() {
        ReprView::Atom(_) => "atom",
        ReprView::Int(_) => "fixnum",
        ReprView::Float(_) => "hfloat",
        ReprView::Nil => "nil",
        ReprView::Cons(_, _) => "list",
        ReprView::Tuple(_) => "tuple",
        ReprView::Map(_) => "flatmap",
        ReprView::HamtMap(_) => "hashmap",
        // All binary variants (heap binary, refc binary, sub-binary) look the
        // same in DREAM's term model.  OTP distinguishes heap_binary / refc_binary
        // / sub_binary by the box header; DREAM always reports `sub_binary` (the
        // most common internal form in OTP as well, and the only form that has
        // any callers).
        ReprView::Binary(_) => "sub_binary",
        // A sub-byte bitstring is a bitstring shape; DREAM reports it as
        // `sub_binary` like every other binary form (OTP's box-header
        // distinctions -- heap_bits / sub_bits -- are not modelled). No
        // The canonical representation currently has no sub-byte BitBinary,
        // so this arm is unreachable for valid terms.
        ReprView::BitBinary(_) => "sub_binary",
        ReprView::Pid(_) => "pid",
        ReprView::Resource(_) => "reference",
        // BigInt is DREAM's arbitrary-precision integer (OTP calls it `bignum`).
        ReprView::BigInt(_) => "bignum",
        // OTP distinguishes local funs (`fun`) from external (export/`fun M:F/A`)
        // funs. DREAM stores both in `ReprView::Fun`; the `FunClosure::kind` field
        // carries the `FunKind::Local` / `FunKind::External` discriminant.
        ReprView::Fun(closure) => match closure.kind {
            dreamvm_term::FunKind::Local => "fun",
            dreamvm_term::FunKind::External => "export",
        },
        ReprView::Port(_) => "port",
        ReprView::Ref(_) => "reference",
        // Native record (OTP 29 typed records): OTP's `erts_internal:term_type/1`
        // (`erl_map.c` `erts_internal_term_type_1`) has no classification for the
        // RECORD subtag in the pinned build -- it is an internal debug BIF never
        // applied to records. Return an honest `badarg` rather than fabricate a
        // type atom OTP does not define.
        ReprView::NativeRecord(_) => return Err(Exception::badarg_no_interner()),
        // Internal sentinels: not valid BEAM terms, should never reach here.
        ReprView::NonValue | ReprView::MatchContext(_) => {
            // Sentinel: guard against impossible states rather than silently
            // returning a wrong type name.
            return Err(Exception::badarg_no_interner());
        }
    };
    Ok(atom_named(type_atom))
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
    match map.view() {
        ReprView::Map(pairs) => {
            // Keys are already in sorted order (Vec<(Term,Term)> sorted invariant).
            let keys: Vec<Term> = pairs.iter().map(|(k, _)| k.clone()).collect();
            Ok(Term::tuple(keys))
        }
        ReprView::HamtMap(hamt) => {
            // OTP calls `erts_internal:map_to_tuple_keys` only on flatmap nodes;
            // hashmap inputs go through `erts_internal:map_hashmap_children/1`
            // to walk the trie. DREAM has no HAMT trie nodes, so we materialise
            // the sorted-key tuple the same way the small-map arm does. A caller
            // that does not depend on the flatmap-vs-hashmap trie distinction gets
            // a correct result. DREAM's HAMT is opaque to Erlang code, so a
            // caller cannot walk its internal trie as it can on C BEAM.
            // OTP source: `erts/emulator/beam/erl_map.c` `map_to_tuple_keys_1`.
            let mut keys: Vec<Term> = hamt.iter().map(|(k, _)| k.clone()).collect();
            keys.sort();
            Ok(Term::tuple(keys))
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

    let bytes = match beam_binary.view() {
        ReprView::Binary(b) => b,
        _ => return Err(Exception::badarg_no_interner()),
    };

    // Chunk name: binary (e.g. <<"Abst">>) or atom. Must be exactly 4 bytes.
    let chunk_id: erly_beam_format::ChunkId = {
        let name_bytes: &[u8] = match chunk_name.view() {
            ReprView::Binary(b) => b,
            ReprView::Atom(a) => a.atom().as_str().as_bytes(),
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
        Some(raw) => Ok(Term::binary(raw.data.to_vec())),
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

    let bytes = match beam_binary.view() {
        ReprView::Binary(b) => b,
        _ => return Err(Exception::badarg_no_interner()),
    };

    match ParsedBeam::parse(bytes) {
        Ok(beam) => Ok(Term::binary(beam.module_md5().to_vec())),
        Err(_) => Ok(atom_undefined()),
    }
}

// ---------------------------------------------------------------------------
// erts_internal:erase_persistent_terms/0
// ---------------------------------------------------------------------------

/// `erts_internal:erase_persistent_terms() -> ok`.
///
/// Clears the persistent-term table. Called from `erl_init.erl` during VM
/// init to ensure a clean slate.
///
/// **Dispatch architecture (two paths):**
///
/// - **Scheduler path (proc_ctx present):** `dispatch_erts_internal_bif` in
///   `dreamvm-interp` intercepts the `call_ext` before the BIF table is
///   consulted. It calls `PersistentTermTable::erase_all()` directly via
///   `ProcessBifCtx::persistent_term_table`. This is the authoritative path
///   for all scheduler-driven calls including the boot sequence.
///
/// - **Off-slot path (proc_ctx absent):** `try_intercept_runtime_bif` in
///   `dreamvm-interp` requires `proc_ctx` to be present and returns `None`
///   when it is not, falling through to the BIF table. This function is then
///   called. With no `ProcessBifCtx` there is no `PersistentTermTable`
///   reachable, so returning `ok` (no-op) is the correct answer: nothing
///   can have been stored without a scheduler context.
///
/// **Registration:** kept for `erlang:is_builtin/3` BEAM compat -- OTP
/// returns `true` for `erlang:is_builtin(erts_internal, erase_persistent_terms, 0)`.
///
/// OTP source: `erts/preloaded/src/erl_init.erl:53`;
/// `erts/emulator/beam/erl_bif_persistent.c` `erase_persistent_terms_0`.
///
/// ## Dispatch note: interp intercept takes priority
///
/// When called from a BEAM process with an active scheduler context, the
/// interpreter fires `dispatch_erts_internal_bif("erase_persistent_terms", 0,
/// ...)` BEFORE consulting the BIF table.  That intercept clears the per-VM
/// `PersistentTermTable` via `ProcessBifCtx`.  This BIF table entry is the
/// off-slot fallback: when there is no `ProcessBifCtx` (e.g. direct
/// `BifTable::dispatch` in unit tests), no table is reachable and returning
/// `ok` is the correct no-op.  The two bodies complement each other across
/// distinct dispatch paths.  See `dispatch_erts_internal_bif` in
/// `dreamvm-interp` for the primary implementation.
// #[interp_override_ok]
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(
    module = "erts_internal",
    name = "erase_persistent_terms",
    arity = 0,
    cost = 1
)]
pub fn bif_erts_internal_erase_persistent_terms_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    // Off-slot fallback only: no PersistentTermTable is reachable without a
    // ProcessBifCtx, so there is nothing to clear. Return ok. The scheduler
    // path is handled by dispatch_erts_internal_bif in dreamvm-interp.
    match call.return_atom(args, Atom::known("ok")) {
        Ok(outcome) => outcome,
        Err(rejection) => selected_scalar_install_failure(call, rejection),
    }
}

// ---------------------------------------------------------------------------
// erts_internal:processes_next/1
// ---------------------------------------------------------------------------

// NOTE: `erts_internal:processes_next/1` is implemented in `crate::process`
// as a process-aware BIF (`wants_process = true`) so it can reach the
// `ProcessTable` via the standard `ProcessBifTable` dispatch path.  It is
// registered in `PROCESS_BIF_REGISTRY` under the key
// `("erts_internal", "processes_next", 1)`.
//
// The process-aware implementation collects a pid snapshot and returns it in
// one batch.
//
// OTP source: `erts/preloaded/src/erts_internal.erl:1176` (NIF stub spec);
// `erts/preloaded/src/erlang.erl:5651` (`erlang:processes_next/1` wrapper);
// `erts/emulator/beam/erl_bif_info.c` `processes_next_1`.

// ---------------------------------------------------------------------------
// erts_internal:dynamic_node_name/0,1
// ---------------------------------------------------------------------------

/// `erts_internal:dynamic_node_name() -> boolean()`.
///
/// Returns `true` when the VM is in dynamic node naming mode (enabled by a
/// prior `dynamic_node_name(true)` call). Returns `false` for a static node
/// (the default) or after `dynamic_node_name(false)` has been called.
///
/// In OTP this reads a persistent-term key `{erts_internal, dynamic_node_name}`
/// set by the Erlang-land `dynamic_node_name/1`. DREAM stores the same state in
/// its per-VM registries, separately from ordinary node liveness.
///
/// OTP source: `erts/preloaded/src/erts_internal.erl:1131`.
/// Note: `erlang.erl:3725` (`is_alive/0`) calls this when
/// `node() =:= nonode@nohost`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(
    module = "erts_internal",
    name = "dynamic_node_name",
    arity = 0,
    cost = 1
)]
pub fn bif_erts_internal_dynamic_node_name_0() -> Result<Term, Exception> {
    if crate::lifecycle::dynamic_node_name() {
        Ok(atom_true())
    } else {
        Ok(atom_false())
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(
    module = "erts_internal",
    name = "dynamic_node_name",
    arity = 0,
    cost = 1
)]
pub fn bif_erts_internal_dynamic_node_name_0_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    let name = if crate::lifecycle::dynamic_node_name() {
        "true"
    } else {
        "false"
    };
    match call.return_atom(args, Atom::known(name)) {
        Ok(outcome) => outcome,
        Err(rejection) => selected_scalar_install_failure(call, rejection),
    }
}

/// `erts_internal:dynamic_node_name(Enable :: boolean()) -> ok`.
///
/// Enable or disable dynamic node naming mode for this VM.
///
/// - `dynamic_node_name(true)`: enter dynamic naming mode; stores a flag that
///   makes `dynamic_node_name/0` return `true` and `erlang:is_alive/0` return
///   `true` even while `node() =:= nonode@nohost`.  Called by `net_kernel`
///   when starting a short-lived or peer node that will receive its name
///   dynamically via a later `erlang:setnode/2` call.
///
/// - `dynamic_node_name(false)`: exit dynamic naming mode; clears the flag.
///   Called by `net_kernel:terminate/2` and after a failed `set_dynamic_name`.
///
/// In OTP this writes / erases the persistent-term key
/// `{erts_internal, dynamic_node_name}`. DREAM mirrors that flag per VM and
/// also marks the node alive while dynamic mode is enabled.
///
/// Raises `function_clause` for a non-boolean argument: OTP exposes this BIF
/// as an Erlang function with only `dynamic_node_name(true)` and
/// `dynamic_node_name(false)` clauses, so any other argument misses every
/// clause and fails with `error:function_clause` (not `badarg`).
///
/// OTP source: `erts/preloaded/src/erts_internal.erl:1142-1148`.
/// Called by: `net_kernel.erl:2604` (enable), `net_kernel.erl:1043,1382`
/// (disable).
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(
    module = "erts_internal",
    name = "dynamic_node_name",
    arity = 1,
    cost = 1
)]
pub fn bif_erts_internal_dynamic_node_name_1(enable: Term) -> Result<Term, Exception> {
    let flag = match enable.view() {
        ReprView::Atom(a) => match a.atom().as_str() {
            "true" => true,
            "false" => false,
            _ => return Err(Exception::function_clause_no_interner()),
        },
        _ => return Err(Exception::function_clause_no_interner()),
    };
    let vm = crate::vm_registries::current_or_fallback();
    vm.dynamic_node_name
        .store(flag, std::sync::atomic::Ordering::Relaxed);
    vm.is_alive
        .store(flag, std::sync::atomic::Ordering::Relaxed);
    Ok(ok())
}

#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(
    module = "erts_internal",
    name = "dynamic_node_name",
    arity = 1,
    cost = 1
)]
pub fn bif_erts_internal_dynamic_node_name_1_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    let enable = match args.with_term_ref(0, |value| {
        match value.as_atom().as_ref().map(Atom::as_str) {
            Some("true") => Some(true),
            Some("false") => Some(false),
            _ => None,
        }
    }) {
        Ok(Some(enable)) => enable,
        Ok(None) => {
            return call
                .raise(ExceptionSpec::FunctionClause)
                .expect("a rejected dynamic name argument leaves a terminal");
        }
        Err(_) => {
            return call
                .raise(ExceptionSpec::RustPanic)
                .expect("a rejected dynamic name projection leaves a terminal");
        }
    };
    let outcome = match call.return_atom(args, Atom::known("ok")) {
        Ok(outcome) => outcome,
        Err(rejection) => return selected_scalar_install_failure(call, rejection),
    };
    let vm = crate::vm_registries::current_or_fallback();
    vm.dynamic_node_name.store(enable, Ordering::Relaxed);
    vm.is_alive.store(enable, Ordering::Relaxed);
    outcome
}

// ---------------------------------------------------------------------------
// erts_internal:no_aux_work_threads/0
// ---------------------------------------------------------------------------

/// `erts_internal:no_aux_work_threads() -> non_neg_integer()`.
///
/// Returns the number of auxiliary work threads. Used by `erlang.erl`'s
/// `memory/0` implementation to allocate the right number of response slots.
/// DREAM does not expose a separate aux-work thread pool through this surface.
/// It returns the compatibility count `1`.
///
/// OTP source: `erts/preloaded/src/erlang.erl:13220`;
/// `erts/emulator/beam/global.h` `erts_no_aux_work_threads`.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(
    module = "erts_internal",
    name = "no_aux_work_threads",
    arity = 0,
    cost = 1
)]
pub fn bif_erts_internal_no_aux_work_threads_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    match call.return_small(args, 1) {
        Ok(outcome) => outcome,
        Err(rejection) => selected_scalar_install_failure(call, rejection),
    }
}

// ---------------------------------------------------------------------------
// erts_internal:get_dflags/0
// ---------------------------------------------------------------------------

/// `erts_internal:get_dflags() -> {erts_dflags, ...}`.
///
/// Returns the distribution capability flags tuple consumed by `dist_util.erl`
/// when negotiating connections. Shape:
///
/// `{erts_dflags, Default, Mandatory, Addable, Rejectable, StrictOrder}`
///
/// The bit values mirror `DFLAG_DIST_DEFAULT`, `DFLAG_DIST_MANDATORY`,
/// `DFLAG_DIST_ADDABLE`, `DFLAG_DIST_REJECTABLE`, `DFLAG_DIST_STRICT_ORDER`
/// from `erts/emulator/beam/dist.h`, which are identical to the default flag
/// set advertised by `erly-erldist::DFlags::default()`.
///
/// These constants are defined here (rather than imported from `erly-erldist`)
/// because `dreamvm-bif-erlang` does not depend on `erly-erldist` and the
/// values are stable ABI from the OTP dist.h definitions.
///
/// OTP source: `erts/emulator/beam/dist.c::erts_internal_get_dflags_0`;
/// `erts/emulator/beam/dist.h` for the `DFLAG_DIST_*` composites;
/// `erts/preloaded/src/dist_util.erl:179` (the record definition and usage).
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "erts_internal", name = "get_dflags", arity = 0, cost = 1)]
pub fn bif_erts_internal_get_dflags_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    // Computed from dist.h OTP 29.0.5:
    //
    // DFLAG_DIST_MANDATORY_25 = (EXTENDED_REFERENCES | FUN_TAGS |
    //   EXTENDED_PIDS_PORTS | UTF8_ATOMS | NEW_FUN_TAGS | BIG_CREATION |
    //   NEW_FLOATS | MAP_TAG | EXPORT_PTR_TAG | BIT_BINARIES | HANDSHAKE_23)
    //   = 0x04 | 0x10 | 0x100 | 0x10000 | 0x80 | 0x40000 | 0x800 | 0x20000
    //     | 0x200 | 0x400 | 0x0100_0000 = 0x0171_F94
    //
    // DFLAG_DIST_MANDATORY_26 = (V4_NC | UNLINK_ID)
    //   = 0x4_0000_0000 | 0x0200_0000 = 0x4_0200_0000
    //
    // DFLAG_DIST_MANDATORY = MANDATORY_25 | MANDATORY_26 = 0x4_0371_F94
    //   (decimal: 17_230_663_572)
    //
    // DFLAG_DIST_HOPEFULLY = (DIST_MONITOR | DIST_MONITOR_NAME | SPAWN |
    //   ALTACT_SIG | ALIAS | NATIVE_RECORDS)
    //   = 0x08 | 0x20 | 0x1_0000_0000 | 0x20_0000_0000 | 0x8_0000_0000
    //     | 0x40_0000_0000 = 0x69_0000_0028
    //
    // DFLAG_DIST_DEFAULT = MANDATORY | HOPEFULLY | UNICODE_IO |
    //   DIST_HDR_ATOM_CACHE | SMALL_ATOM_TAGS | SEND_SENDER |
    //   BIG_SEQTRACE_LABELS | EXIT_PAYLOAD | FRAGMENTS | SPAWN | ALIAS |
    //   MANDATORY_25_DIGEST
    //   = 0x6D07_DF7F_BC (decimal: 468_283_523_004)
    //
    // DFLAG_DIST_ADDABLE = DFLAG_DIST_DEFAULT (same value)
    //
    // DFLAG_DIST_REJECTABLE = (DIST_HDR_ATOM_CACHE | HIDDEN_ATOM_CACHE |
    //   FRAGMENTS | ATOM_CACHE)
    //   = 0x2000 | 0x40 | 0x0080_0000 | 0x02 = 0x0082_2042
    //   (decimal: 8_396_866)
    //
    // DFLAG_DIST_STRICT_ORDER = DIST_HDR_ATOM_CACHE = 0x2000
    //   (decimal: 8_192)

    // These match DREAM's advertised dist flags (erly-erldist DFlags::default()).
    const DFLT: i64 = 468_283_523_004; // DFLAG_DIST_DEFAULT
    const MANDATORY: i64 = 17_230_663_572; // DFLAG_DIST_MANDATORY
    const ADDABLE: i64 = 468_283_523_004; // DFLAG_DIST_ADDABLE = DEFAULT
    const REJECTABLE: i64 = 8_396_866; // DFLAG_DIST_REJECTABLE
    const STRICT: i64 = 8_192; // DFLAG_DIST_STRICT_ORDER

    match call.return_built(args, &[], |builder| {
        let tag = builder.atom(Atom::known("erts_dflags"))?;
        let default = builder.small(DFLT)?;
        let mandatory = builder.small(MANDATORY)?;
        let addable = builder.small(ADDABLE)?;
        let rejectable = builder.small(REJECTABLE)?;
        let strict = builder.small(STRICT)?;
        let result = builder.tuple(&[tag, default, mandatory, addable, rejectable, strict])?;
        builder.select(result)
    }) {
        Ok(outcome) => outcome,
        Err(rejection) => selected_scalar_install_failure(call, rejection),
    }
}

// ---------------------------------------------------------------------------
// erts_internal:get_creation/0
// ---------------------------------------------------------------------------

/// `erts_internal:get_creation() -> pos_integer() | undefined`.
///
/// Returns the node's creation number (a counter incremented each time a
/// new connection is created; prevents stale pids from old incarnations of
/// this node from being accepted as live).
///
/// Returns the EPMD-assigned `pos_integer()` creation after
/// `DreamNode::listen()` completes. Returns the atom `undefined` on a
/// non-distributed node (creation == 0), exactly matching OTP's behaviour.
///
/// OTP source: `erts/emulator/beam/dist.c::erts_internal_get_creation_0`:
///   `cr = erts_this_dist_entry->creation; if (cr == 0) ret = am_undefined;`
/// Called by `dist_util.erl:697`; only reaches the distributed path in
/// practice, at which point the real creation is always >= 1.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "erts_internal", name = "get_creation", arity = 0, cost = 1)]
pub fn bif_erts_internal_get_creation_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    let creation = crate::lifecycle::node_creation_value();
    // OTP: `erts_this_dist_entry->creation == 0` -> `am_undefined` (dist.c:5574).
    let result = if creation == 0 {
        call.return_atom(args, Atom::known("undefined"))
    } else {
        call.return_small(args, i64::from(creation))
    };
    match result {
        Ok(outcome) => outcome,
        Err(rejection) => selected_scalar_install_failure(call, rejection),
    }
}

// ---------------------------------------------------------------------------
// erts_internal:is_system_process/1
// ---------------------------------------------------------------------------
//
// This is a `wants_process = true` BIF in `crate::process`, where it can read
// `ProcessFlags::system_process` on the target process.
// Registered in `PROCESS_BIF_REGISTRY` under `("erts_internal", "is_system_process", 1)`.
//
// OTP source: `erts/preloaded/src/erts_internal.erl:558` (NIF stub);
// `erts/emulator/beam/erl_bif_info.c::erts_internal_is_system_process_1`.

// ---------------------------------------------------------------------------
// Trace session management (OTP 27+, kernel:trace)
// ---------------------------------------------------------------------------
//
// `TraceSessionHandle` and the session allocator live in `crate::trace`
// so that the session-scoped `erts_internal:trace/4` and
// `erts_internal:trace_pattern/4` BIFs can downcast the handle and route
// to the correct per-session `TraceRegistry` inside `SessionMap`.
//
// OTP source: `erts/preloaded/src/erts_internal.erl` (NIF stubs).

/// `erts_internal:trace_session_create(Name, Tracer, Opts) -> session()`.
///
/// Allocates a new entry in the VM's per-session `SessionMap` and returns the
/// strong `{Resource, {Name, WeakId}}` session handle.
///
/// OTP source: `erts/preloaded/src/erts_internal.erl` NIF stub.
/// `kernel/src/trace.erl:1431` -> `erts_internal:trace_session_create(...)`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(
    module = "erts_internal",
    name = "trace_session_create",
    arity = 3,
    cost = 1,
    wants_process = true
)]
pub fn bif_erts_internal_trace_session_create(
    _caller: &dreamvm_term::Pid,
    name: Term,
    tracer: Term,
    _opts: Term,
    table: &mut dreamvm_process::ResidentOps<'_>,
) -> Result<Term, Exception> {
    // The session-level tracer. DREAM routes events to a tracer *process*; a
    // pid binds the session to that process. A tracer-module `{Module, State}`
    // tuple or a port (OTP's other tracer forms) is not wired here, so we leave
    // the session tracer `None` -- events then fall through to the API caller,
    // preserving the prior behaviour for those forms.
    let tracer_pid = match tracer.view() {
        ReprView::Pid(p) => Some(crate::trace::live_local_pid(table, p)?),
        _ => None,
    };
    // The session name (an atom in OTP) is preserved so `trace:session_info/1`
    // can report the session as `{Name, Index}`.
    let session_name = match name.view() {
        ReprView::Atom(a) => Some(a.atom().as_str().to_string()),
        _ => None,
    };
    Ok(crate::trace::trace_session_allocate(
        tracer_pid,
        session_name,
    ))
}

/// `erts_internal:trace_session_destroy(Session) -> true | false`.
///
/// Removes the per-session registry entry for `Session`. Returns `true` when
/// an active session was removed and `false` when that strong handle has
/// already been destroyed. Malformed handles raise `badarg`.
///
/// OTP source: `kernel/src/trace.erl:1452` -> `erts_internal:trace_session_destroy(S)`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(
    module = "erts_internal",
    name = "trace_session_destroy",
    arity = 1,
    cost = 1
)]
pub fn bif_erts_internal_trace_session_destroy(session: Term) -> Result<Term, Exception> {
    if crate::trace::trace_session_destroy(&session)? {
        Ok(atom_true())
    } else {
        Ok(atom_false())
    }
}

// `erts_internal:trace/4` and `erts_internal:trace_pattern/4`, the
// session-scoped OTP 27+ forms, are implemented in `crate::trace`.
// See `crate::trace::bif_erts_internal_trace_4` and
// `crate::trace::bif_erts_internal_trace_pattern_4_impl`.

/// `erts_internal:trace_info(Session, PidPortFuncEvent, Item) -> {Item, Value}`.
///
/// Per-session (OTP 27+) read-back.  Routes to the per-session registry
/// identified by the `TraceSessionHandle` resource carried in `session`.
/// The `session` item is the `trace:session_info/1` enumeration probe --
/// "which sessions trace this target?" -- and is handled by
/// `crate::trace::trace_info_session_list` (returns `{session, [{Name,Index} |
/// ...]}`).
/// OTP source: `kernel/src/trace.erl:1253`,
///   `erts/emulator/beam/erl_bif_trace.c:erts_internal_trace_info_3`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(
    module = "erts_internal",
    name = "trace_info",
    arity = 3,
    cost = 2,
    wants_process = true
)]
pub fn bif_erts_internal_trace_info_3(
    _caller: &dreamvm_term::Pid,
    session: Term,
    target: Term,
    item: Term,
    table: &mut dreamvm_process::ResidentOps<'_>,
) -> Result<Term, Exception> {
    // Special case: `erts_internal:trace_info(any, PidPortFuncEvent, session)`
    // is the `trace:session_info/1` enumeration probe -- "which sessions trace
    // this target?". Returns `{session, [{Name, Index} | ...]}`.
    if matches!(session.view(), ReprView::Atom(a) if a.atom().as_str() == "any")
        && matches!(item.view(), ReprView::Atom(a) if a.atom().as_str() == "session")
    {
        return Ok(crate::trace::trace_info_session_list(&target));
    }

    let session_id = crate::trace::live_session_id_from_term(&session)?;

    crate::trace::trace_info_body(Some(table), &target, &item, session_id)
}

// ---------------------------------------------------------------------------
// erts_internal:system_monitor/1,3
// ---------------------------------------------------------------------------

/// `erts_internal:system_monitor(Session) -> undefined | {MonitorPid, Options}`.
///
/// `legacy` selects the default session. A custom session handle must still be
/// live; invalid and destroyed handles raise `badarg`.
///
/// Reads from the current VM's legacy monitor store. Custom-session storage is
/// tracked separately in the backlog.
///
/// OTP source: `erlang.erl::system_monitor/0` -> `erts_internal:system_monitor(legacy)`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "erts_internal", name = "system_monitor", arity = 1, cost = 1)]
pub fn bif_erts_internal_system_monitor_1(session: Term) -> Result<Term, Exception> {
    let session_id = validate_monitor_session(&session)?;
    crate::trace::read_system_monitor_session(session_id)
}

/// `erts_internal:system_monitor(Session, MonitorPid, Options) -> PrevSettings`.
///
/// Set system monitor options. Called by `erlang:system_monitor/2` and
/// `kernel:trace.erl`.
///
/// Writes to the current VM's legacy monitor store. Custom-session storage is
/// tracked separately in the backlog.
///
/// This is the seam `erlang:system_monitor/1,2` funnel through in OTP, so it
/// shares their body ([`crate::trace::apply_system_monitor`]) rather than
/// carrying a second, looser copy of the rules: previously this entry point
/// stored its `Options` without validating them at all, so an option list the
/// `erlang:` arity rejected was accepted here.
///
/// OTP source: `erlang.erl::system_monitor/2` -> `erts_internal:system_monitor(legacy, Pid, Opts)`,
/// whose C body is `erl_bif_trace.c` `system_monitor/4`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(
    module = "erts_internal",
    name = "system_monitor",
    arity = 3,
    cost = 1,
    wants_process = true
)]
pub fn bif_erts_internal_system_monitor_3(
    _caller: &dreamvm_term::Pid,
    session: Term,
    pid: Term,
    opts: Term,
    table: &mut dreamvm_process::ResidentOps<'_>,
) -> Result<Term, Exception> {
    let session_id = validate_monitor_session(&session)?;
    if session_id == dreamvm_trace::registry::SESSION_DEFAULT {
        crate::trace::apply_system_monitor(&pid, &opts, table)
    } else {
        crate::trace::apply_session_system_monitor(session_id, &pid, &opts)
    }
}

fn validate_monitor_session(session: &Term) -> Result<u64, Exception> {
    if matches!(session.view(), ReprView::Atom(a) if a.atom().as_str() == "legacy") {
        Ok(dreamvm_trace::registry::SESSION_DEFAULT)
    } else {
        crate::trace::live_session_id_from_term(session)
    }
}

// ---------------------------------------------------------------------------
// erl_debugger breakpoint machinery (OTP 28+)  -- see [`crate::debugger`]
// ---------------------------------------------------------------------------
//
// `erts_internal:breakpoint/4` is PURE ERLANG in OTP (the compiler-inserted
// hit-handler that creates a ResumeRef + closure, calls notify_breakpoint_hit,
// and blocks in `receive ResumeRef`). DREAM cannot run that body -- it does not
// execute `erts_internal.beam` bytecode (`code:ensure_loaded(erts_internal) ->
// {error, nofile}`) and has no native-closure substrate to synthesise the
// `Resume` fun. So the hit / suspend / resume is driven natively at the
// interpreter's call choke-point (`dispatch_resolved_mfa` in `dreamvm-interp`):
// when a debugger is attached, a call to `erts_internal:breakpoint/4` delivers
// the `{debugger_event, Session, {breakpoint, Pid, MFA, Line, Resume}}` event
// and PARKS the hitting process (a `DispatchStep::Wait`) until the debugger
// fires `Resume()` (a marker closure whose application wakes the parked
// process). The `#[bif]` below is the fallback for the no-debugger case: it
// returns `ok` without suspending, matching OTP's `-spec breakpoint/4 -> ok`.
//
// `erts_internal:notify_breakpoint_hit/3` is the NIF that routes the same event
// to the debugger; it lives as an interpreter intercept in
// `dispatch/runtime_erts_internal.rs` (it needs the process table to deliver
// the message). `is_builtin/3` reports it `true` via the canonical OTP
// `bif.tab` set (`canonical_bifs.rs`), independent of the BIF registry.
//
// The public `erl_debugger:*` attach + install surface lives in
// `crate::erl_debugger`; the shared registry in `crate::debugger`.

/// `erts_internal:breakpoint(Module, Function, Arity, Line) -> ok`.
///
/// The no-debugger fallback. When a debugger IS attached, the interpreter's
/// `dispatch_resolved_mfa` intercepts this call before the BIF table (delivers
/// the debugger event + parks the caller); this body is reached only when no
/// debugger is registered, where OTP's pure-Erlang body also returns `ok`
/// without suspending (`notify_breakpoint_hit` -> `noproc` -> the `_` clause).
///
/// OTP source: `erts/preloaded/src/erts_internal.erl` `breakpoint/4`.
#[dreamvm_bif_macro::bif(module = "erts_internal", name = "breakpoint", arity = 4, cost = 1)]
pub fn bif_erts_internal_breakpoint(
    _module: Term,
    _function: Term,
    _arity: Term,
    _line: Term,
) -> Result<Term, Exception> {
    Ok(ok())
}

// NOTE: erts_internal:mc_iterator/1 + mc_refill/1 are MAP-comprehension
// iterators (OTP 26+, used by code generated from `[ ... || K := V <- Map ]`).
// They are implemented in dreamvm-bif-maps (where map_next/3 lives) so they
// can delegate to map_next directly. They accept map and map-iterator inputs,
// not binary match contexts.

// ---------------------------------------------------------------------------
// erts_internal:prepare_loading/2
// ---------------------------------------------------------------------------

/// `erts_internal:prepare_loading(Module, Code) -> PreparedCode | {error, Reason}`.
///
/// The BIF that `erlang:prepare_loading/2` calls after optional
/// decompression (see `erts/preloaded/src/erlang.erl:prepare_loading_1/2`).
/// Validates that the .beam bytes are structurally loadable for `Module`,
/// and returns an opaque `PreparedCode` handle on success.
///
/// DREAM representation: a REFERENCE naming a validated image in the
/// [`prepared_code`](crate::prepared_code) registry -- OTP's own contract
/// (`-opaque prepared_code() :: reference()`, `erlang.erl:394`), which OTP's
/// `erlang.erl` guards on (`load_module/2`'s `Prep when
/// erlang:is_reference(Prep)`).
///
/// Shares one implementation with `erlang:prepare_loading/2` so the two entry
/// points cannot drift.
///
/// Returns `{error, badfile}` (no raise) on parse failure.  OTP returns
/// `{error, {Module, Reason}}` with a more detailed reason atom; `badfile`
/// is sufficient for all boot-path consumers, which only branch on
/// success/failure.
///
/// OTP source: `erts/preloaded/src/erts_internal.erl:1086` (NIF stub);
/// `erts/preloaded/src/erlang.erl:5449` (`prepare_loading_1/2` calls
/// `erts_internal:prepare_loading/2`); `erts/emulator/beam/erl_bif_code.c`
/// (`prepare_loading_2`).
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(
    module = "erts_internal",
    name = "prepare_loading",
    arity = 2,
    cost = 10,
    wants_env = true
)]
pub fn bif_erts_internal_prepare_loading(
    env: &mut dyn EnvOps,
    module: Term,
    code: Term,
) -> Result<Term, Exception> {
    crate::stdlib::prepare_loading_impl(env, &module, &code)
}

// ---------------------------------------------------------------------------
// erts_internal:check_process_code/3
// ---------------------------------------------------------------------------

/// `erts_internal:check_process_code(Pid, Module, OptionList) -> boolean() | aborted`.
///
/// Returns `true` if `Pid` has any stack frame in `Module` that belongs to
/// "old code" (a previous version of the module that was reloaded and not yet
/// purged), `false` otherwise.
///
/// The scheduler-aware answer (does `Pid` hold a live frame in the old instance of
/// `Module`?) is computed by the interpreter-layer intercept
/// `try_intercept_check_process_code` over the two-version code model and
/// `scan_process_code`, because the scan needs the target's
/// layer-7 `call_stack` -- unreachable from a pure `#[bif]` body, which has no
/// process handle. The intercept fires for `erlang:check_process_code/{2,3}`
/// (the surface `release_handler` and user code call) before this BIF is
/// reached.
///
/// This BIF body is the fallback for a direct `erts_internal:check_process_code`
/// call that bypasses the intercept (no process handle in hand): it returns
/// `false` (the no-reference answer). It is NOT the relup path. OTP source:
/// `erts/preloaded/src/erts_internal.erl:311` (`check_process_code/3`);
/// `erts/emulator/beam/beam_bif_load.c::erts_check_process_code`.
#[dreamvm_bif_macro::bif(
    module = "erts_internal",
    name = "check_process_code",
    arity = 3,
    cost = 1
)]
pub fn bif_erts_internal_check_process_code(
    _pid: Term,
    _module: Term,
    _options: Term,
) -> Result<Term, Exception> {
    // Fallback only (no process handle here). The real per-process old-frame
    // scan runs in the interpreter intercept; see the doc comment.
    Ok(atom_false())
}

/// `erts_internal:check_process_code/1(Module)` -- the self-check form
/// used by `erlang.erl::check_process_code/2` after a same-pid optimisation.
///
/// Fallback only (no process handle here). The real self-scan runs in the
/// `try_intercept_check_process_code` interpreter intercept, which serves
/// the `Pid == self()` case in-hand via `scan_process_code`. This
/// body returns `false` (the no-reference answer) for a direct call that
/// bypasses the intercept.
///
/// OTP source: `erts/preloaded/src/erts_internal.erl::check_process_code/1`.
#[dreamvm_bif_macro::bif(
    module = "erts_internal",
    name = "check_process_code",
    arity = 1,
    cost = 1
)]
pub fn bif_erts_internal_check_process_code_self(_module: Term) -> Result<Term, Exception> {
    Ok(atom_false())
}

// ---------------------------------------------------------------------------
// erts_internal:gather_alloc_histograms/1  +  erts_internal:gather_carrier_info/1
// ---------------------------------------------------------------------------
//
// Both BIFs are called by `instrument.erl` to collect allocator and carrier
// histogram data from each scheduler/aux-work thread.  The C implementations
// dispatch work items to aux-work threads that each reply with a message
// carrying histogram data; the return value is the *message count* that the
// caller should expect to receive.
//
// DREAM has no allocator histogram infrastructure (all allocation goes through
// the Rust allocator without per-type tracking).  Returning 0 (zero messages
// expected) is the well-shaped noop: `instrument:allocations/1` and
// `instrument:carriers/1` both branch on `MsgCount =:= 0` to return
// `{error, not_enabled}`, so callers get a clean, typed response rather than
// hanging in a receive waiting for messages that never arrive.
//
// OTP source:
//   `erts/emulator/beam/erl_bif_info.c` `erts_internal_gather_alloc_histograms_1`
//   and `erts_internal_gather_carrier_info_1` -> `gather_histograms_helper`;
//   `erts/preloaded/src/erts_internal.erl:828,839` (NIF stub specs);
//   `lib/runtime_tools/src/instrument.erl:188,353` (callers).

/// `erts_internal:gather_alloc_histograms(ArgTuple) -> MsgCount`.
///
/// Returns the number of histogram-reply messages the calling process should
/// receive.  DREAM returns 0 (no allocator histogram infrastructure), which
/// causes `instrument:allocations/1` to return `{error, not_enabled}`.
///
/// The argument is a 6-element tuple
/// `{AllocatorType, SchedId, HistWidth, HistStart, Flags, Ref}` as built by
/// `instrument.erl:dispatch_gather/5`.  DREAM ignores all fields.
///
/// OTP source: `erts/preloaded/src/erts_internal.erl:820`;
/// `erts/emulator/beam/erl_bif_info.c:5715`.
#[dreamvm_bif_macro::bif(
    module = "erts_internal",
    name = "gather_alloc_histograms",
    arity = 1,
    cost = 1
)]
pub fn bif_erts_internal_gather_alloc_histograms(_arg: Term) -> Result<Term, Exception> {
    // 0 = no messages; instrument:allocations/1 returns {error, not_enabled}.
    Ok(Term::int(0))
}

/// `erts_internal:gather_carrier_info(ArgTuple) -> MsgCount`.
///
/// Returns the number of carrier-info-reply messages the calling process
/// should receive.  DREAM returns 0 (no carrier tracking), which causes
/// `instrument:carriers/1` to return `{error, not_enabled}`.
///
/// OTP source: `erts/preloaded/src/erts_internal.erl:831`;
/// `erts/emulator/beam/erl_bif_info.c:5721`.
#[dreamvm_bif_macro::bif(
    module = "erts_internal",
    name = "gather_carrier_info",
    arity = 1,
    cost = 1
)]
pub fn bif_erts_internal_gather_carrier_info(_arg: Term) -> Result<Term, Exception> {
    // 0 = no messages; instrument:carriers/1 returns {error, not_enabled}.
    Ok(Term::int(0))
}

// ---------------------------------------------------------------------------
// erts_internal:new_connection/1
// ---------------------------------------------------------------------------

/// `erts_internal:new_connection(Node) -> {ConnId, DHandle}`.
///
/// Allocates a new connection identifier for the given remote node, returning
/// an opaque `{ConnId, DHandle}` tuple that `net_kernel` stores in its
/// `sys_dist` ETS table and passes back to `abort_pending_connection/2` if
/// the handshake fails.
///
/// OTP C implementation: allocates or reuses a `DistEntry` for the node,
/// assigns the next connection counter, and builds a `dhandle` (which encodes
/// both the entry pointer and the `conn_id` integer). Raises BADARG for the
/// local node (same atom as `node()`).
///
/// DREAM does not implement the `DistEntry` pending/connected/exiting state
/// machine on this path. This compatibility stub
/// returns `{1, dist_handle_placeholder}` for any remote node and raises
/// `badarg` for the local node (matching OTP's BADARG for the local-node path),
/// which is sufficient for `net_kernel` to store a `conn_id` and call
/// `abort_pending_connection/2` without crashing.
///
/// `net_kernel` uses the result as an opaque key; it does not inspect the
/// DHandle further until the distribution handshake starts. DREAM's runtime
/// distribution driver does not route through this placeholder.
///
/// OTP source: `erts/emulator/beam/dist.c::erts_internal_new_connection_1`;
/// `erts/preloaded/src/erts_internal.erl:728` (spec).
#[dreamvm_bif_macro::bif(module = "erts_internal", name = "new_connection", arity = 1, cost = 1)]
pub fn bif_erts_internal_new_connection(node: Term) -> Result<Term, Exception> {
    // Must be an atom (a node name).
    let ReprView::Atom(a) = node.view() else {
        return Err(Exception::badarg_no_interner());
    };

    // Raise badarg for the local node, matching the C implementation which
    // calls BIF_ERROR(BADARG) when `dep == erts_this_dist_entry`.
    // Compare against the current node name; default "nonode@nohost" counts as local.
    let local_name: String = crate::lifecycle::live_node_atom()
        .map(|la| la.as_str().to_owned())
        .unwrap_or_else(|| "nonode@nohost".to_owned());
    if a.atom().as_str() == local_name {
        return Err(Exception::badarg_no_interner());
    }

    // Stub: connection id 1, placeholder DHandle atom.
    // Full impl: allocate/reuse a DistEntry, bump its connection_id counter,
    // and build an erts_build_dhandle() equivalent.
    let conn_id = Term::int(1);
    let dhandle = atom_named("dist_handle_placeholder");
    Ok(Term::tuple(vec![conn_id, dhandle]))
}

// ---------------------------------------------------------------------------
// erts_internal:abort_pending_connection/2
// ---------------------------------------------------------------------------

/// `erts_internal:abort_pending_connection(Node, ConnId) -> boolean()`.
///
/// Cancels a pending connection setup initiated by
/// `new_connection/1`.  Called by `net_kernel` when a handshake fails,
/// an auto-connect is suppressed, or the connection is superseded.
///
/// OTP C implementation: transitions the `DistEntry` for `Node` from
/// `ERTS_DE_STATE_PENDING` back to `ERTS_DE_STATE_IDLE`, cleans up any
/// pending output buffers and blocked processes, and returns `true` if the
/// entry was pending (abort succeeded) or `false` if it was already connected
/// (the window where the connection raced to `up` while the abort arrived).
///
/// DREAM does not keep pending `DistEntry` state on this path, so this stub
/// returns `true` unconditionally. The OTP spec is
/// `boolean()`, not `ok`, and `net_kernel.erl:1885` has a strict two-clause
/// `case` that matches only `false` and `true` -- returning `ok` would raise
/// `{case_clause, ok}` and crash `net_kernel`.
///
/// `true` means "abort succeeded; connection was still pending".  This is the
/// correct semantic for a stub node: there is no real dist state machine, so
/// no connection can have raced to the `up` state.  Callers that receive `true`
/// proceed to clean up the pending entry and notify waiters, which is safe.
/// Callers that discard the return value are unaffected.
///
/// OTP source: `erts/emulator/beam/dist.c::erts_internal_abort_pending_connection_2`;
/// `erts/preloaded/src/erts_internal.erl:734` (spec);
/// `lib/kernel/src/net_kernel.erl:1885` (the strict `case` caller).
#[dreamvm_bif_macro::bif(
    module = "erts_internal",
    name = "abort_pending_connection",
    arity = 2,
    cost = 1
)]
pub fn bif_erts_internal_abort_pending_connection(
    _node: Term,
    _conn_id: Term,
) -> Result<Term, Exception> {
    // Return true: no dist state machine means no race to `up`; abort always
    // succeeds (the connection was unconditionally pending from DREAM's view).
    Ok(atom_true())
}

// ---------------------------------------------------------------------------
// erts_internal ETS observability
// ---------------------------------------------------------------------------
//
// Five BIFs used by `erts_internal:ets_info_binary/1` (an OTP-internal binary-
// tracking facility) and `erts_debug` to iterate over raw ETS tables.
//
// In DREAM:
//   - Binary tracking is not implemented; `ets_lookup_binary_info` and
//     `ets_info_binary` return `[]`.
//   - `ets_super_user` sets a per-process access-bypass flag in C BEAM;
//     DREAM has no per-process ETS access flags, so this is a no-op
//     returning `ok`.
//   - `ets_raw_first` / `ets_raw_next` bypass lock ordering in C BEAM. DREAM
//     delegates them to `ets:first` / `ets:next` (implemented in
//     `dreamvm-interp::dispatch_erts_internal_bif` where `EtsRegistry`
//     is reachable).

/// `erts_internal:ets_lookup_binary_info(Tab, Key) -> BinInfo`.
///
/// Returns per-object binary-reference info for the object stored under
/// `Key` in table `Tab`.  In OTP this calls `db_get_binary_info` on the
/// table implementation, which returns a list of
/// `{BinaryRef, RefCount, VirtualHeapSize}` tuples for every sub-binary
/// held by the object.
///
/// DREAM does not track binary references inside ETS objects; return `[]`
/// (empty list), which is the well-shaped stub: callers like
/// `erts_internal:ets_info_binary/1` accumulate the results with
/// `++ Acc` and a consistent `[]` produces a correct empty accumulation.
///
/// OTP source: `erts/emulator/beam/erl_db.c:4648`
///   (`erts_internal_ets_lookup_binary_info_2`);
///   `erts/preloaded/src/erts_internal.erl:920` (spec).
#[dreamvm_bif_macro::bif(
    module = "erts_internal",
    name = "ets_lookup_binary_info",
    arity = 2,
    cost = 1
)]
pub fn bif_erts_internal_ets_lookup_binary_info(_tab: Term, _key: Term) -> Result<Term, Exception> {
    // No binary tracking in DREAM: return [] unconditionally.
    Ok(Term::nil())
}

/// `erts_internal:ets_super_user(Bool) -> ok`.
///
/// In OTP this sets the `F_ETS_SUPER_USER` flag on the calling process,
/// bypassing owner / access checks on subsequent ETS BIF calls.  Used by
/// `erts_internal:ets_info_binary/1` (OTP-internal) to iterate tables
/// regardless of ownership.
///
/// DREAM has no per-process ETS access flags (all access checks are
/// owner / public / protected comparisons handled inside `EtsRegistry`).
/// DREAM accepts the flag and returns `ok`, but does not grant additional ETS
/// access. Raw iteration still uses DREAM's ordinary table access rules.
///
/// OTP source: `erts/emulator/beam/erl_db.c:4713`
///   (`erts_internal_ets_super_user_1`);
///   `erts/preloaded/src/erts_internal.erl:928` (spec: `Bool -> 'ok'`).
#[dreamvm_bif_macro::bif(module = "erts_internal", name = "ets_super_user", arity = 1, cost = 1)]
pub fn bif_erts_internal_ets_super_user(flag: Term) -> Result<Term, Exception> {
    // Validate: must be true | false atom.
    match flag.view() {
        ReprView::Atom(a) if a.atom().as_str() == "true" || a.atom().as_str() == "false" => {}
        _ => return Err(Exception::badarg_no_interner()),
    }
    Ok(ok())
}

/// `erts_internal:ets_info_binary(Tab) -> BinInfo`.
///
/// Returns a list of binary-reference info for all objects in `Tab`.
/// OTP implements this in pure Erlang on top of `ets_super_user/1`,
/// `ets_raw_first/1`, `ets_raw_next/2`, and `ets_lookup_binary_info/2`.
/// The Erlang body in `erts_internal.erl` never calls this entry point
/// as a BIF -- the pure Erlang `ets_info_binary/1` function body
/// recursively walks the table itself.
///
/// The registered compatibility stub returns `[]` because DREAM does not
/// track ETS binary references.
///
/// OTP source: `erts/preloaded/src/erts_internal.erl:947` (pure Erlang);
/// no C implementation (not a NIF in this form).
#[dreamvm_bif_macro::bif(
    module = "erts_internal",
    name = "ets_info_binary",
    arity = 1,
    cost = 1
)]
pub fn bif_erts_internal_ets_info_binary(_tab: Term) -> Result<Term, Exception> {
    Ok(Term::nil())
}

// ---------------------------------------------------------------------------
// erts_internal:create_dist_channel/3
// ---------------------------------------------------------------------------

/// `erts_internal:create_dist_channel(Node, DistCtrlr, {Flags, Creation}) -> Result`.
///
/// Called by `erlang:setnode/3` (the Erlang-land entry point for
/// `erlang:setnode/3`) during distribution channel setup.  The full
/// implementation allocates a `DistEntry` for the remote node, verifies
/// mandatory dist flags, and transitions the entry to the connected state,
/// returning either `{ok, dist_handle()}` (connection up) or
/// `{message, Ref}` (caller must wait for a completion message).
///
/// ## Compatibility stub
///
/// DREAM's runtime distribution driver does not use this entry to create a
/// channel. This body provides the return shape expected by callers that do
/// invoke the internal OTP path; it does not install a distribution channel or
/// transition connection state.
///
/// Returns `{ok, dist_channel_placeholder}` unconditionally.  The
/// `setnode/3` caller pattern-matches on `{ok, DHandle}` and treats
/// `DHandle` as an opaque handle; the placeholder satisfies the shape
/// requirement without implementing real channel semantics.
///
/// Raises `badarg` when:
/// - `Node` is not an atom.
/// - `DistCtrlr` is not a pid or port.
/// - The third argument is not a 2-tuple.
///
/// OTP source: `erts/emulator/beam/dist.c:5126`
///   (`erts_internal_create_dist_channel_3`);
///   `erts/preloaded/src/erts_internal.erl:867` (spec);
///   `erts/preloaded/src/erlang.erl:6078` (`setnode/3` caller).
#[dreamvm_bif_macro::bif(
    module = "erts_internal",
    name = "create_dist_channel",
    arity = 3,
    cost = 2
)]
pub fn bif_erts_internal_create_dist_channel(
    node: Term,
    dist_ctrlr: Term,
    opts: Term,
) -> Result<Term, Exception> {
    // Node must be an atom.
    if !matches!(node.view(), ReprView::Atom(_)) {
        return Err(Exception::badarg_no_interner());
    }

    // DistCtrlr must be a pid or port.
    if !matches!(dist_ctrlr.view(), ReprView::Pid(_) | ReprView::Port(_)) {
        return Err(Exception::badarg_no_interner());
    }

    // Third argument must be a 2-tuple {Flags, Creation}.
    if !matches!(opts.view(), ReprView::Tuple(v) if v.len() == 2) {
        return Err(Exception::badarg_no_interner());
    }

    // Compatibility shape only: no DistEntry is allocated or transitioned.
    let placeholder = atom_named("dist_channel_placeholder");
    Ok(Term::tuple(vec![atom_named("ok"), placeholder]))
}

// NOTE: `erts_internal:ets_raw_first/1` and `erts_internal:ets_raw_next/2`
// are implemented in `dreamvm-interp::dispatch_erts_internal_bif` (the
// interp-layer dispatcher) because they need access to `EtsRegistry`, which
// is threaded through `ProcessBifCtx`.  Plain `#[bif]` functions in this
// module cannot reach the registry.
//
// OTP source:
//   `erts/emulator/beam/erl_db.c:4672` (`erts_internal_ets_raw_first_1`);
//   `erts/emulator/beam/erl_db.c:4692` (`erts_internal_ets_raw_next_2`);
//   `erts/preloaded/src/erts_internal.erl:934,940` (NIF stub specs).

// ---------------------------------------------------------------------------
// erts_internal:wait_release_literal_area_switch/1
// ---------------------------------------------------------------------------

/// `erts_internal:wait_release_literal_area_switch(WaitMsg) -> ok`.
///
/// In OTP this is a pure-Erlang function (not a NIF) that blocks in a
/// `receive WaitMsg -> ok end` loop, waiting for a literal-area release
/// confirmation before calling `erts_literal_area_collector:release_area_switch/0`.
/// It is the continuation trap target used during code purge when the literal
/// area collector needs to wait for all schedulers to yield.
///
/// DREAM has no literal-area tracking (code reloads replace
/// the active module atomically without a concurrent-purge window).  Returning
/// `ok` immediately is correct: callers (`code_server`, `erts_code_purger`)
/// only wait on this when they have already confirmed that no process holds a
/// reference into the literal area being released, which is always true in
/// DREAM's single-pass loader.
///
/// OTP source: `erts/preloaded/src/erts_internal.erl:375`
/// (`wait_release_literal_area_switch/1`); triggered by
/// `erts/emulator/beam/erl_bif_code.c` `release_literal_area_switch_helper`.
#[dreamvm_bif_macro::bif(
    module = "erts_internal",
    name = "wait_release_literal_area_switch",
    arity = 1,
    cost = 1
)]
pub fn bif_erts_internal_wait_release_literal_area_switch(
    _wait_msg: Term,
) -> Result<Term, Exception> {
    // No literal area tracking; code reloads are atomic in DREAM.
    Ok(ok())
}

// ---------------------------------------------------------------------------
// erts_internal:get_internal_state/1
// ---------------------------------------------------------------------------

/// `erts_internal:get_internal_state(Key) -> term()`.
///
/// Internal-state query used by debug tooling and OTP test suites.  In OTP
/// this is `erts_debug:get_internal_state/1` (registered in `bif.tab` under
/// `erts_debug`); DREAM exposes a subset of the keyed responses under
/// `erts_internal` to satisfy callers that reach the entrypoint via
/// `erts_internal.erl` without depending on `erts_debug`.
///
/// Keys handled:
///
/// - `dist_buf_busy_limit` -> the configured distribution buffer busy limit
///   in bytes (OTP default 1 MB = 1_048_576).  Read by
///   `erlang:system_info(dist_buf_busy_limit)` and internal diagnostics.
///
/// - `node_and_dist_references` -> `{[], []}`.  Returns node and dist
///   reference lists; DREAM returns empty because this query does not expose
///   the runtime distribution driver's connections. Used by
///   `node_container_SUITE` (OTP emulator test suite).
///
/// - `monitor_size_limits` -> `{1, 1000000}`.  Returns `{Min, Max}` for the
///   internal monitor table size limits.  Used by the dist monitor subsystem.
///   DREAM uses the same OTP defaults.
///
/// - Any other key -> `undefined`.
///
/// OTP source: `erts/emulator/beam/erl_bif_info.c:4339`
///   (`erts_debug_get_internal_state_1`); `erts/emulator/beam/bif.tab:448`
///   (`bif erts_debug:get_internal_state/1`).
#[dreamvm_bif_macro::bif(
    module = "erts_internal",
    name = "get_internal_state",
    arity = 1,
    cost = 1
)]
pub fn bif_erts_internal_get_internal_state(key: Term) -> Result<Term, Exception> {
    // OTP default: ERTS_DE_BUSY_LIMIT = 1024*1024 bytes.
    // Source: erts/emulator/beam/dist.h line 213.
    const DEFAULT_DIST_BUF_BUSY_LIMIT: i64 = 1_048_576;

    let key_str = match key.view() {
        ReprView::Atom(a) => a.atom().as_str().to_owned(),
        _ => return Ok(atom_undefined()),
    };

    let result = match key_str.as_str() {
        "dist_buf_busy_limit" => Term::int(DEFAULT_DIST_BUF_BUSY_LIMIT),
        "node_and_dist_references" => {
            // {NodeRefs, DistRefs} -- both empty in DREAM (no dist connections).
            Term::tuple(vec![Term::nil(), Term::nil()])
        }
        "monitor_size_limits" => {
            // {Min, Max} -- OTP defaults for internal monitor table limits.
            // OTP source: `erts/emulator/beam/erl_monitor_link.h` (no fixed
            // constant; callers use this for informational display only).
            // Values {1, 1_000_000} match the OTP internal defaults.
            Term::tuple(vec![Term::int(1), Term::int(1_000_000)])
        }
        _ => atom_undefined(),
    };
    Ok(result)
}

// ---------------------------------------------------------------------------
// erts_internal:set_internal_state/2
// ---------------------------------------------------------------------------

/// `erts_internal:set_internal_state(Key, Value) -> OldValue`.
///
/// Internal-state write used by debug tooling.  In OTP this is
/// `erts_debug:set_internal_state/2`.  DREAM exposes it under `erts_internal`
/// to satisfy callers that route through `erts_internal.erl`.
///
/// Debug tooling (test suites, diagnostic scripts) should not affect DREAM
/// production behaviour.  This is a noop that always returns `undefined` as the
/// "previous value" -- a valid response for any key this stub does not track.
///
/// OTP source: `erts/emulator/beam/erl_bif_info.c:5032`
///   (`erts_debug_set_internal_state_2`); `erts/emulator/beam/bif.tab:449`
///   (`bif erts_debug:set_internal_state/2`).
#[dreamvm_bif_macro::bif(
    module = "erts_internal",
    name = "set_internal_state",
    arity = 2,
    cost = 1
)]
pub fn bif_erts_internal_set_internal_state(_key: Term, _value: Term) -> Result<Term, Exception> {
    // Noop: debug state writes have no effect on DREAM production behaviour.
    // Return undefined as the "previous value" -- correct for any key we don't
    // track (there is no previous state to return).
    Ok(atom_undefined())
}

// ---------------------------------------------------------------------------
// erts_internal:system_check/1
// ---------------------------------------------------------------------------

/// `erts_internal:system_check(Type) -> ok`.
///
/// Periodic VM health check called by `heart.erl` to verify that the BEAM
/// is responsive.  In OTP this dispatches a check request to each scheduler
/// and then traps into `gather_system_check_result/1` to collect the per-
/// scheduler acknowledgements before returning `ok`.
///
/// DREAM treats reaching this BIF as proof that the scheduler is responsive
/// (the calling process executed this instruction).  Return `ok` immediately
/// without dispatching any work items or waiting for scheduler acks.  The only
/// currently-defined `Type` value is `schedulers`; other values are also
/// accepted per the noop contract.
/// OTP source: `erts/emulator/beam/erl_bif_info.c:4945`
///   (`erts_internal_system_check_1`);
///   `erts/preloaded/src/erts_internal.erl:390` (NIF stub spec);
///   `lib/kernel/src/heart.erl:511` (caller -- calls `erts_internal:system_check(schedulers)`).
#[dreamvm_bif_macro::bif(module = "erts_internal", name = "system_check", arity = 1, cost = 1)]
pub fn bif_erts_internal_system_check(_type: Term) -> Result<Term, Exception> {
    // If this BIF executes, the scheduler is responsive. No scheduler work
    // items to dispatch; return ok immediately.
    Ok(ok())
}

// ---------------------------------------------------------------------------
// erts_internal:request_dirty_io_dispatcher/0
// ---------------------------------------------------------------------------

/// `erts_internal:request_dirty_io_dispatcher() -> ok`.
///
/// Requests a dirty I/O scheduler dispatcher for the calling process.  In
/// OTP with dirty schedulers enabled, this schedules the process to continue
/// execution on a dirty I/O thread; the calling process may then perform
/// blocking I/O without stalling the normal scheduler pool.
///
/// DREAM has no dirty schedulers. All processes remain on a normal scheduler.
/// This BIF is registered for compatibility
/// (callers inside OTP's dirty-scheduler plumbing check for its existence or
/// call it unconditionally on certain code paths); returning `ok` is the
/// correct noop that leaves the process on the normal scheduler.
///
/// OTP source: this BIF is not present in OTP 29.0.5 `erts_internal.erl`
/// (it does not exist upstream); DREAM registers it as a compat stub so that
/// any OTP-generated code that references it does not raise `undef`.
/// `erts_debug:dirty_io/2` (a separate BIF in `bif.tab`) is the OTP analog
/// used by dirty-scheduler test suites.
#[dreamvm_bif_macro::bif(
    module = "erts_internal",
    name = "request_dirty_io_dispatcher",
    arity = 0,
    cost = 1
)]
pub fn bif_erts_internal_request_dirty_io_dispatcher() -> Result<Term, Exception> {
    // DREAM has no dirty scheduler to transfer the process to.
    Ok(ok())
}

// `erts_internal:spawn_init/1` is ordinary OTP BEAM code. Its preloaded body
// destructures `{M,F,A}` and applies that MFA. Registering a native `ok`
// callback here suppresses the source's apply, including child exceptions and
// module autoload. Leave the complete producer to pinned `erts_internal.beam`.

// ---------------------------------------------------------------------------
// Scheduler wall-time group
// ---------------------------------------------------------------------------
//
// Four BIFs used by `erlang:statistics(io)` and
// `erlang:system_flag(scheduler_wall_time, _)`:
//
// - `gather_io_bytes/2` -- pure Erlang in OTP: drives a per-scheduler message
//   round-trip (started by C `statistics(io)` trap -> `erts_request_io_bytes`)
//   to accumulate per-scheduler byte counts.  DREAM reports live cumulative
//   console byte counters from `VmRegistries` (`io_input_bytes` /
//   `io_output_bytes`): monotonic, never reset.  Console I/O only -- file and
//   socket port bytes are not counted by this fallback.
//
// - `gather_sched_wall_time_result/1` -- pure Erlang: collects per-scheduler
//   wall-time messages and returns them as a list.  DREAM returns `[]`
//   (empty list): same shape as "disabled" / "no data yet".
//
// - `await_sched_wall_time_modifications/2` -- pure Erlang: waits for N
//   per-scheduler ack messages, then returns its second argument.  DREAM
//   returns `false`, the always-disabled fallback result.
//
// - `system_flag_scheduler_wall_time/1` -- pure Erlang: calls
//   `kernel_refc:scheduler_wall_time/1` to reference-count the enablement.
//   In OTP the underlying NIF `scheduler_wall_time/1` sets per-scheduler
//   accumulator mode. DREAM records wall-time in
//   `crate::scheduler_wall_time`; this entry toggles that state and returns the
//   previous value.
//
// OTP source:
//   `erts/preloaded/src/erts_internal.erl:159` (gather_io_bytes/2 body);
//   `erts/emulator/beam/erl_bif_info.c:4297` (statistics(io) -> trap);
//   `erts/preloaded/src/erts_internal.erl:745,759,768` (wall-time bodies).

/// `erts_internal:gather_io_bytes(Ref, No) -> {{input, In}, {output, Out}}`.
///
/// In OTP this collects per-scheduler byte-count acknowledgement messages sent
/// by `erts_request_io_bytes` in the C runtime, summing each scheduler's
/// `io.in` / `io.out` counters.  Called from `erlang:statistics(io)`.
///
/// DREAM reports the live cumulative console (standard_io / standard_error /
/// host stdin) byte counters held on [`VmRegistries`]: the OUTPUT total
/// advances at every raw host-fd write the `io:format` / `io:put_chars` path
/// performs, and the INPUT total advances at every host-stdin `read(2)` the
/// `prim_tty:read_nif` reader performs. Both are monotonic for the life of the
/// node (never reset).
///
/// NOTE: this BIF is OTP's `statistics(io)` *trap target*, but DREAM
/// short-circuits `erlang:statistics(io)` at the interpreter dispatch
/// (`dreamvm-interp::dispatch::runtime_statistics`) and never traps here on the
/// normal path. The authoritative node-wide total is assembled there by
/// summing two disjoint sources: these console counters and the current VM's
/// port/socket/distribution wire bytes (`IoAccounting`). This BIF can only see
/// the console portion, so a direct
/// `erts_internal:gather_io_bytes/2` call remains narrower than the
/// user-facing `statistics(io)` path.
///
/// File I/O and the modern `socket` NIF path remain excluded, matching OTP's
/// accounting boundaries.
///
/// The absolute value is VM-internal (boot console I/O differs from C BEAM)
/// and is NOT byte-matchable to C BEAM, exactly like the GC counters; a
/// differential comparison must use deltas around a known-size write/read.
///
/// OTP source: `erts/preloaded/src/erts_internal.erl:159`;
/// trap target of `erts/emulator/beam/erl_bif_info.c:4299`
/// (`erts_request_io_bytes` -> `BIF_TRAP2(gather_io_bytes_trap, ...)`).
#[dreamvm_bif_macro::bif(
    module = "erts_internal",
    name = "gather_io_bytes",
    arity = 2,
    cost = 1
)]
pub fn bif_erts_internal_gather_io_bytes(_ref: Term, _no: Term) -> Result<Term, Exception> {
    let (input, output) = crate::vm_registries::current_or_fallback().io_byte_totals();
    let input_tuple = Term::tuple(vec![atom_named("input"), Term::int(input as i64)]);
    let output_tuple = Term::tuple(vec![atom_named("output"), Term::int(output as i64)]);
    Ok(Term::tuple(vec![input_tuple, output_tuple]))
}

/// `erts_internal:gather_sched_wall_time_result(Ref) -> [{SchedId, Active, Total}]`.
///
/// Collects per-scheduler wall-time messages identified by `Ref` and returns
/// them as a list of `{SchedId, ActiveTime, TotalTime}` triples.
///
/// DREAM does not collect the per-scheduler reply messages used by this OTP
/// helper, so it returns `[]`.
/// Same shape as "wall-time not enabled" or "no data" -- callers guard against
/// `undefined` in the list but handle an empty list as "no schedulers reported".
///
/// OTP source: `erts/preloaded/src/erts_internal.erl:768`.
#[dreamvm_bif_macro::bif(
    module = "erts_internal",
    name = "gather_sched_wall_time_result",
    arity = 1,
    cost = 1
)]
pub fn bif_erts_internal_gather_sched_wall_time_result(_ref: Term) -> Result<Term, Exception> {
    Ok(Term::nil())
}

/// `erts_internal:await_sched_wall_time_modifications(Ref, Result) -> Result`.
///
/// Waits for one ack message per scheduler (sent by `scheduler_wall_time/1`
/// NIF when toggling per-scheduler accumulation), then returns `Result`.
///
/// DREAM does not send the per-scheduler acknowledgement messages consumed by
/// this OTP helper. The compatibility fallback returns `false` immediately.
///
/// OTP source: `erts/preloaded/src/erts_internal.erl:759`.
#[dreamvm_bif_macro::bif(
    module = "erts_internal",
    name = "await_sched_wall_time_modifications",
    arity = 2,
    cost = 1
)]
pub fn bif_erts_internal_await_sched_wall_time_modifications(
    _ref: Term,
    _result: Term,
) -> Result<Term, Exception> {
    // Always-disabled: return false (no wall-time was previously enabled).
    Ok(atom_false())
}

/// `erts_internal:system_flag_scheduler_wall_time(Enable) -> boolean()`.
///
/// Reference-counts scheduler wall-time enablement via `kernel_refc` and
/// returns the *previous* enable state.  The underlying NIF
/// `erts_internal:scheduler_wall_time/1` sets per-scheduler accumulator mode.
///
/// DREAM records per-scheduler wall time in `crate::scheduler_wall_time`, so
/// this drives the same enable flag as the
/// direct `erlang:system_flag(scheduler_wall_time, _)` C BIF and returns the
/// previous boolean. DREAM uses a simple VM-global enable rather than OTP's
/// per-process refcount (single-tenant: no adversarial second enabler), so the
/// `kernel_refc` round-trip collapses to "last writer wins."
///
/// `Enable` must be a boolean atom; anything else is `badarg` (matching the C
/// BIF's argument validation).
///
/// OTP source: `erts/preloaded/src/erts_internal.erl:745`
/// (`system_flag_scheduler_wall_time/1` calls `kernel_refc:scheduler_wall_time/1`);
/// `erts/emulator/beam/erl_bif_info.c:4166` (underlying C BIF).
#[dreamvm_bif_macro::bif(
    module = "erts_internal",
    name = "system_flag_scheduler_wall_time",
    arity = 1,
    cost = 1
)]
pub fn bif_erts_internal_system_flag_scheduler_wall_time(enable: Term) -> Result<Term, Exception> {
    let enable = match enable.view() {
        ReprView::Atom(a) => match a.atom().as_str() {
            "true" => true,
            "false" => false,
            _ => return Err(Exception::badarg_no_interner()),
        },
        _ => return Err(Exception::badarg_no_interner()),
    };
    let prev = crate::scheduler_wall_time::set_enabled(enable);
    Ok(if prev {
        atom_named("true")
    } else {
        atom_false()
    })
}

// ---------------------------------------------------------------------------
// Debug / internal diagnostics group
// ---------------------------------------------------------------------------
//
// Two BIFs from the internal debug surface:
//
// - `get_internal_state_blocked/1` -- pure Erlang: blocks all schedulers,
//   calls `erts_debug:get_internal_state({Arg, blocked})`, then unblocks.
//   Requires the multi-scheduling block primitive which DREAM does not
//   implement. DREAM returns `not_implemented` so callers can distinguish the
//   limitation from runtime data.
//
// - `crasher/6` -- pure Erlang: called by the dist spawn-failure path when
//   a spawned process on a remote node cannot start.  Logs a warning and
//   calls `erlang:exit(Reason)`.  DREAM raises the exit signal directly.
//
// OTP source:
//   `erts/preloaded/src/erts_internal.erl:985` (get_internal_state_blocked/1);
//   `erts/emulator/beam/erl_bif_info.c:4356` (C side that traps into it);
//   `erts/preloaded/src/erts_internal.erl:1073` (crasher/6 body).

/// `erts_internal:get_internal_state_blocked(Arg) -> term()`.
///
/// Blocks all schedulers, queries `erts_debug:get_internal_state({Arg, blocked})`,
/// then unblocks.  Used by OTP test suites to read globally-consistent
/// internal state while no other scheduler is running.
///
/// DREAM does not implement
/// `erlang:system_flag(multi_scheduling, block)`, so this BIF cannot provide a
/// semantically correct result.
///
/// Returns the atom `not_implemented` rather than fabricating globally
/// consistent state.
///
/// OTP source: `erts/preloaded/src/erts_internal.erl:983`;
/// `erts/emulator/beam/erl_bif_info.c:4356`
/// (C `statistics(scheduler_wall_time, ...)` traps into this via
/// `get_internal_state_blocked`).
#[dreamvm_bif_macro::bif(
    module = "erts_internal",
    name = "get_internal_state_blocked",
    arity = 1,
    cost = 1
)]
pub fn bif_erts_internal_get_internal_state_blocked(_arg: Term) -> Result<Term, Exception> {
    Ok(atom_named("not_implemented"))
}

// OTP's `erts_internal:crasher/6` is an ordinary preloaded BEAM function.
// Its two clauses log the failed remote spawn before exiting with Reason.
// Registering a native callback suppresses that warning and changes
// `is_builtin/3`, so the pinned BEAM body owns the whole operation.

// ---------------------------------------------------------------------------
// Code cleaner priority group
// ---------------------------------------------------------------------------
//
// `set_code_and_literal_cleaner_prio/1` -- pure Erlang: sends a `{change_prio,
// self(), Ref, Prio}` message to `erts_code_purger` and the literal area
// collector process, then waits for ack tuples.  Returns a keyword list
// `[{code_purger, OldPrio}, {literal_area_collector, OldPrio}]`.
//
// DREAM has no separate code purger or literal area collector processes.
// Returning `ok` would not match the expected list shape; callers that inspect
// the return value would see a wrong-shape term.
//
// DREAM returns `[]` (empty list). Callers
// (`erlang:system_flag(code_and_literal_cleaner_prio, Prio)`) only use the
// result to detect whether the flag is supported.  An empty list is accepted
// by callers that fold over the result list.
//
// OTP source: `erts/preloaded/src/erts_internal.erl:564`.

/// `erts_internal:set_code_and_literal_cleaner_prio(Prio) -> [{atom(), term()}]`.
///
/// Adjusts the process priority of the code purger and literal area collector.
/// Called by `erlang:system_flag(code_and_literal_cleaner_prio, Prio)`.
///
/// DREAM has no separate code purger or literal area collector processes
/// (code reloads are handled atomically by the code server without dedicated
/// background processes).  Returns `[]` as the old-priority keyword list.
/// OTP source: `erts/preloaded/src/erts_internal.erl:564`.
#[dreamvm_bif_macro::bif(
    module = "erts_internal",
    name = "set_code_and_literal_cleaner_prio",
    arity = 1,
    cost = 1
)]
pub fn bif_erts_internal_set_code_and_literal_cleaner_prio(_prio: Term) -> Result<Term, Exception> {
    // No code purger or literal area collector in DREAM; return empty list.
    Ok(Term::nil())
}

// ---------------------------------------------------------------------------
// Port lifecycle BIFs -- open_port/2, port_command/3, port_connect/2,
// port_close/1
// ---------------------------------------------------------------------------
//
// These four BIFs are the lower-level entry points that `erlang.erl`'s port
// wrappers call after OTP 25 rewrote all port BIFs to go through
// `erts_internal:*` NIFs.  In DREAM the real work happens at the interpreter
// layer via `try_intercept_port` in `dreamvm-interp`, which routes both the
// `erlang:*` and `erts_internal:*` module names to the same
// `dreamvm_port::ops` implementations.
//
// The `#[bif]` entries below are **off-slot stubs**: they ensure the BIF is
// registered in the inventory (so `erlang:is_builtin/3` returns `true` and
// `BifTable::resolve_bif` resolves the MFA), but their bodies are never
// executed in normal operation because `try_intercept_port` fires first.
// When called *without* a scheduler context (e.g. direct `BifTable::dispatch`
// in unit tests), these stubs return `badarg` -- the same conservative
// behaviour the interpreter sees when no port table is wired.
//
// OTP source:
//   `erts/preloaded/src/erts_internal.erl:183`   (open_port/2)
//   `erts/preloaded/src/erts_internal.erl:186`   (port_command/3)
//   `erts/preloaded/src/erts_internal.erl:195`   (port_connect/2)
//   `erts/preloaded/src/erts_internal.erl:202`   (port_close/1)
//   `erts/preloaded/src/erlang.erl:7986`         (erlang:open_port wrapper)
//   `erts/preloaded/src/erlang.erl:11949,12008`  (erlang:port_command wrappers)
//   `erts/preloaded/src/erlang.erl:12065`        (erlang:port_connect wrapper)
//   `erts/preloaded/src/erlang.erl:12109`        (erlang:port_close wrapper)

/// `erts_internal:open_port(PortName, PortSettings) -> port() | Ref | Error`.
///
/// The lower-level entry point backing `erlang:open_port/2`.  In OTP this is
/// a statically-linked NIF (`erl_bif_port.c`).  DREAM routes it to
/// `dreamvm_port::ops::open_port` via `try_intercept_port` in `dreamvm-interp`.
///
/// This off-slot stub returns `badarg` when there is no scheduler context
/// (no port table reachable).  That matches the interpreter's own fallback
/// when `ctx.port_table` is `None`.
///
/// OTP source: `erts/preloaded/src/erts_internal.erl:179` (spec + NIF stub);
/// `erts/preloaded/src/erlang.erl:7986` (calling wrapper).
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "erts_internal", name = "open_port", arity = 2, cost = 5)]
pub fn bif_erts_internal_open_port(
    _port_name: Term,
    _port_settings: Term,
) -> Result<Term, Exception> {
    // Off-slot stub: the real path is try_intercept_port in dreamvm-interp.
    // Without a scheduler context there is no port table to open a port into.
    Err(Exception::badarg_no_interner())
}

/// `erts_internal:port_command(Port, Data, OptionList) -> true | false | Ref | Error`.
///
/// The lower-level entry point backing `erlang:port_command/2,3`.  In OTP
/// this is a statically-linked NIF.  DREAM routes it to
/// `dreamvm_port::ops::port_command` via `try_intercept_port`.
///
/// `OptionList` may contain `force` or `nosuspend`; DREAM ignores the flags
/// (no back-pressure plumbing) but validates that the argument is a proper
/// list before delegating.
///
/// This off-slot stub returns `badarg` when there is no scheduler context.
///
/// OTP source: `erts/preloaded/src/erts_internal.erl:186` (NIF stub);
/// `erts/preloaded/src/erlang.erl:11949,12008` (calling wrappers).
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "erts_internal", name = "port_command", arity = 3, cost = 3)]
pub fn bif_erts_internal_port_command(
    _port: Term,
    _data: Term,
    _flags: Term,
) -> Result<Term, Exception> {
    // Off-slot stub: real path is try_intercept_port in dreamvm-interp.
    Err(Exception::badarg_no_interner())
}

/// `erts_internal:port_connect(Port, Pid) -> true | Ref | Error`.
///
/// The lower-level entry point backing `erlang:port_connect/2`.  Transfers
/// port ownership to `Pid`.  DREAM routes it to
/// `dreamvm_port::ops::port_connect` via `try_intercept_port`.
///
/// This off-slot stub returns `badarg` when there is no scheduler context.
///
/// OTP source: `erts/preloaded/src/erts_internal.erl:195` (NIF stub);
/// `erts/preloaded/src/erlang.erl:12065` (calling wrapper).
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "erts_internal", name = "port_connect", arity = 2, cost = 2)]
pub fn bif_erts_internal_port_connect(_port: Term, _pid: Term) -> Result<Term, Exception> {
    // Off-slot stub: real path is try_intercept_port in dreamvm-interp.
    Err(Exception::badarg_no_interner())
}

/// `erts_internal:port_close(Port) -> true | Ref | Error`.
///
/// The lower-level entry point backing `erlang:port_close/1`.  Closes the
/// port and delivers `{Port, closed}` to the owner.  DREAM routes it to
/// `dreamvm_port::ops::port_close` via `try_intercept_port`.
///
/// This off-slot stub returns `badarg` when there is no scheduler context.
///
/// OTP source: `erts/preloaded/src/erts_internal.erl:202` (NIF stub);
/// `erts/preloaded/src/erlang.erl:12109` (calling wrapper).
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "erts_internal", name = "port_close", arity = 1, cost = 2)]
pub fn bif_erts_internal_port_close(_port: Term) -> Result<Term, Exception> {
    // Off-slot stub: real path is try_intercept_port in dreamvm-interp.
    Err(Exception::badarg_no_interner())
}

// ---------------------------------------------------------------------------
// Port info BIFs -- port_info/1, port_info/2
// ---------------------------------------------------------------------------
//
// `erlang:port_info/1,2` also delegate through `erts_internal:port_info/1,2`.
// As with the lifecycle BIFs above, the real implementation is in
// `try_intercept_port` in `dreamvm-interp`.
//
// OTP source:
//   `erts/preloaded/src/erts_internal.erl:234`  (port_info/1 NIF stub)
//   `erts/preloaded/src/erts_internal.erl:271`  (port_info/2 NIF stub)
//   `erts/preloaded/src/erlang.erl:12261`       (erlang:port_info/1 wrapper)
//   `erts/preloaded/src/erlang.erl:12315`       (erlang:port_info/2 wrapper)

/// `erts_internal:port_info(Port) -> [{Item, Value}] | undefined | Ref | badarg`.
///
/// Returns the full info proplist for `Port`, or `undefined` if the port is
/// closed.  DREAM routes it to `dreamvm_port::ops::port_info_1` via
/// `try_intercept_port` in `dreamvm-interp`.
///
/// This off-slot stub returns `badarg` when there is no scheduler context.
///
/// OTP source: `erts/preloaded/src/erts_internal.erl:234` (NIF stub);
/// `erts/preloaded/src/erlang.erl:12261` (calling wrapper).
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "erts_internal", name = "port_info", arity = 1, cost = 2)]
pub fn bif_erts_internal_port_info_1(_port: Term) -> Result<Term, Exception> {
    // Off-slot stub: real path is try_intercept_port in dreamvm-interp.
    Err(Exception::badarg_no_interner())
}

/// `erts_internal:port_info(Port, Item) -> {Item, Value} | undefined | Ref | badarg`.
///
/// Returns the value of a specific info item for `Port`.  DREAM routes it to
/// `dreamvm_port::ops::port_info_2` via `try_intercept_port` in
/// `dreamvm-interp`.
///
/// This off-slot stub returns `badarg` when there is no scheduler context.
///
/// OTP source: `erts/preloaded/src/erts_internal.erl:271` (NIF stub);
/// `erts/preloaded/src/erlang.erl:12315` (calling wrapper).
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "erts_internal", name = "port_info", arity = 2, cost = 2)]
pub fn bif_erts_internal_port_info_2(_port: Term, _item: Term) -> Result<Term, Exception> {
    // Off-slot stub: real path is try_intercept_port in dreamvm-interp.
    Err(Exception::badarg_no_interner())
}

// ---------------------------------------------------------------------------
// Port driver BIFs -- port_control/3, port_call/3
// ---------------------------------------------------------------------------
//
// `port_control/3` and `port_call/3` invoke optional synchronous callbacks on
// a port driver. DREAM has no C linked-in driver ABI. The interpreter handles
// the in-VM IP trace driver's one control operation; this module owns the
// fallback used by ports without a callback.
//
// These BIFs are registered so that:
//   1. `erlang:is_builtin(erts_internal, port_control, 3)` returns `true`
//      (BEAM compat).
//   2. The `erlang:port_control/3` and `erlang:port_call/2,3` wrappers in
//      `erlang.erl` can call the BIF without hitting `undef`.
//
// The raw BIF result is the atom `badarg`, not a raised exception. The
// `erlang.erl` wrapper maps that sentinel to `badarg_with_info/error_with_info`
// for the caller. This distinction is observable to code that calls
// `erts_internal` directly.
//
// OTP source:
//   `erts/preloaded/src/erts_internal.erl:208`  (port_control/3 NIF stub)
//   `erts/preloaded/src/erts_internal.erl:216`  (port_call/3 NIF stub)
//   `erts/preloaded/src/erlang.erl:12150`       (erlang:port_control/3 wrapper)
//   `erts/preloaded/src/erlang.erl:12164,12215` (erlang:port_call/2,3 wrappers)

/// `erts_internal:port_control(Port, Operation, Data) -> iodata() | binary() | Ref | badarg`.
///
/// Requests a synchronous driver control operation.
///
/// The interpreter handles DREAM's IP trace driver. This fallback returns the
/// atom `badarg`, matching OTP for a driver that does not implement `control`.
///
/// The `erlang:port_control/3` wrapper maps `badarg` here back to a
/// `badarg_with_info` call for the caller.
///
/// OTP source: `erts/preloaded/src/erts_internal.erl:208` (NIF stub);
/// `erts/preloaded/src/erlang.erl:12150` (calling wrapper).
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "erts_internal", name = "port_control", arity = 3, cost = 1)]
pub fn bif_erts_internal_port_control(
    _port: Term,
    _operation: Term,
    _data: Term,
) -> Result<Term, Exception> {
    Ok(atom_named("badarg"))
}

/// `erts_internal:port_call(Port, Operation, Data) -> {ok, Result} | Ref | Error`.
///
/// Requests a synchronous driver call operation.
///
/// DREAM's supported ports have no call callback, so this returns the atom
/// `badarg`, matching OTP for a driver that does not implement `call`.
///
/// The `erlang:port_call/2,3` wrappers map `Error` from this BIF to
/// `error_with_info` for the caller.
///
/// OTP source: `erts/preloaded/src/erts_internal.erl:216` (NIF stub);
/// `erts/preloaded/src/erlang.erl:12164,12215` (calling wrappers).
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "erts_internal", name = "port_call", arity = 3, cost = 1)]
pub fn bif_erts_internal_port_call(
    _port: Term,
    _operation: Term,
    _data: Term,
) -> Result<Term, Exception> {
    Ok(atom_named("badarg"))
}

/// The supported port drivers have no call callback; return OTP's raw
/// `badarg` sentinel for the preloaded `erlang:port_call` wrapper.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "erts_internal", name = "port_call", arity = 3, cost = 1)]
pub fn bif_erts_internal_port_call_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    match call.return_atom(args, Atom::known("badarg")) {
        Ok(outcome) => outcome,
        Err(rejection) => selected_scalar_install_failure(call, rejection),
    }
}

// ---------------------------------------------------------------------------
// Unit tests
// ---------------------------------------------------------------------------

#[cfg(all(test, not(feature = "term-heap-kernel-migration")))]
mod tests {
    use super::*;
    use dreamvm_term::{ReprView, Term};

    fn process_context() -> (dreamvm_process::ProcessTable, dreamvm_term::Pid) {
        use std::sync::Arc;

        let atoms = Arc::new(dreamvm_atom_table::AtomTable::default());
        let mut table = dreamvm_process::ProcessTable::new(atoms);
        let key = table.spawn(dreamvm_process::SpawnOpts::default());
        let caller = table
            .resident_pid(&key)
            .expect("spawned caller belongs to this process table");
        (table, caller)
    }

    fn int(n: i64) -> Term {
        Term::int(n)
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
        if let ReprView::Map(pairs) = info.view() {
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

    // ---- atomics:new/2 native bypass ----

    fn list(items: Vec<Term>) -> Term {
        let mut cur = Term::nil();
        for item in items.into_iter().rev() {
            cur = Term::cons(item, cur);
        }
        cur
    }

    fn tuple(elems: Vec<Term>) -> Term {
        Term::tuple(elems)
    }

    fn atom_term(s: &str) -> Term {
        Term::atom(erly_symbols::Atom::from_utf8(s.as_bytes()).unwrap())
    }

    #[test]
    fn atomics_new_signed_opts_list() {
        // atomics:new(2, [{signed, true}]) -> resource, signed mode
        let opts = list(vec![tuple(vec![atom_term("signed"), atom_term("true")])]);
        let r = bif_atomics_new_inner(int(2), opts).unwrap();
        let info = bif_atomics_info_inner(r).unwrap();
        if let ReprView::Map(pairs) = info.view() {
            let lookup = |key: &str| {
                let k = atom_named(key);
                pairs
                    .iter()
                    .find(|(kk, _)| kk == &k)
                    .map(|(_, v)| v.clone())
            };
            assert_eq!(lookup("size"), Some(int(2)));
            assert_eq!(lookup("min"), Some(int(i64::MIN)), "signed min = i64::MIN");
        } else {
            panic!("atomics:info/1 must return a map");
        }
    }

    #[test]
    fn atomics_new_unsigned_opts_list() {
        // atomics:new(1, [{signed, false}]) -> resource, unsigned mode
        let opts = list(vec![tuple(vec![atom_term("signed"), atom_term("false")])]);
        let r = bif_atomics_new_inner(int(1), opts).unwrap();
        let info = bif_atomics_info_inner(r).unwrap();
        if let ReprView::Map(pairs) = info.view() {
            let lookup = |key: &str| {
                let k = atom_named(key);
                pairs
                    .iter()
                    .find(|(kk, _)| kk == &k)
                    .map(|(_, v)| v.clone())
            };
            assert_eq!(lookup("min"), Some(int(0)), "unsigned min = 0");
        } else {
            panic!("atomics:info/1 must return a map");
        }
    }

    #[test]
    fn atomics_new_empty_opts_is_signed_default() {
        // atomics:new(3, []) -> signed (default)
        let r = bif_atomics_new_inner(int(3), Term::nil()).unwrap();
        let info = bif_atomics_info_inner(r).unwrap();
        if let ReprView::Map(pairs) = info.view() {
            let lookup = |key: &str| {
                let k = atom_named(key);
                pairs
                    .iter()
                    .find(|(kk, _)| kk == &k)
                    .map(|(_, v)| v.clone())
            };
            // Signed default: min = i64::MIN
            assert_eq!(lookup("min"), Some(int(i64::MIN)));
            assert_eq!(lookup("size"), Some(int(3)));
        } else {
            panic!("expected map");
        }
    }

    #[test]
    fn atomics_new_unknown_option_key_is_badarg() {
        // {colour, red} is not a valid option.
        let opts = list(vec![tuple(vec![atom_term("colour"), atom_term("red")])]);
        assert!(bif_atomics_new_inner(int(1), opts).is_err());
    }

    #[test]
    fn atomics_new_non_list_opts_is_badarg() {
        assert!(bif_atomics_new_inner(int(1), atom_term("signed")).is_err());
        assert!(bif_atomics_new_inner(int(1), int(1)).is_err());
    }

    // ---- atomics:sub/3 ----

    #[test]
    fn atomics_sub_decrements_and_returns_ok() {
        // atomics:new(1, []) -> r; put(r,1,100); sub(r,1,30) -> ok; get(r,1) -> 70
        let r = bif_atomics_new_inner(int(1), Term::nil()).unwrap();
        bif_atomics_put_inner(r.clone(), int(1), int(100)).unwrap();
        let result = bif_atomics_sub_inner(r.clone(), int(1), int(30)).unwrap();
        assert_eq!(result, atom_named("ok"));
        let cur = bif_atomics_get_inner(r, int(1)).unwrap();
        assert_eq!(cur, int(70));
    }

    #[test]
    fn atomics_sub_out_of_bounds_is_badarg() {
        let r = bif_atomics_new_inner(int(1), Term::nil()).unwrap();
        assert!(bif_atomics_sub_inner(r.clone(), int(0), int(1)).is_err());
        assert!(bif_atomics_sub_inner(r, int(2), int(1)).is_err());
    }

    #[test]
    fn atomics_sub_wraps_at_i64_min() {
        // sub(r,1,1) from i64::MIN wraps to i64::MAX (two's-complement).
        let r = bif_atomics_new_inner(int(1), Term::nil()).unwrap();
        bif_atomics_put_inner(r.clone(), int(1), int(i64::MIN)).unwrap();
        bif_atomics_sub_inner(r.clone(), int(1), int(1)).unwrap();
        let cur = bif_atomics_get_inner(r, int(1)).unwrap();
        assert_eq!(cur, int(i64::MAX));
    }

    // ---- atomics:sub_get/3 ----

    #[test]
    fn atomics_sub_get_returns_new_value() {
        // put(r,1,50); sub_get(r,1,8) -> 42; get(r,1) -> 42
        let r = bif_atomics_new_inner(int(1), Term::nil()).unwrap();
        bif_atomics_put_inner(r.clone(), int(1), int(50)).unwrap();
        let new_val = bif_atomics_sub_get_inner(r.clone(), int(1), int(8)).unwrap();
        assert_eq!(new_val, int(42));
        let cur = bif_atomics_get_inner(r, int(1)).unwrap();
        assert_eq!(cur, int(42));
    }

    #[test]
    fn atomics_sub_get_out_of_bounds_is_badarg() {
        let r = bif_atomics_new_inner(int(1), Term::nil()).unwrap();
        assert!(bif_atomics_sub_get_inner(r.clone(), int(0), int(1)).is_err());
        assert!(bif_atomics_sub_get_inner(r, int(2), int(1)).is_err());
    }

    #[test]
    fn atomics_sub_get_wraps_at_i64_min() {
        // sub_get(r,1,1) from i64::MIN wraps to i64::MAX.
        let r = bif_atomics_new_inner(int(1), Term::nil()).unwrap();
        bif_atomics_put_inner(r.clone(), int(1), int(i64::MIN)).unwrap();
        let new_val = bif_atomics_sub_get_inner(r.clone(), int(1), int(1)).unwrap();
        assert_eq!(new_val, int(i64::MAX));
    }

    // ---- unsigned-atomics range + read semantics (OTP `erl_bif_atomics.c`) ----
    //
    // Differential basis (OTP 29.0.5, `mise exec -- escript`):
    //   U = atomics:new(1, [{signed,false}]),
    //   atomics:put(U,1,16#FFFFFFFFFFFFFFFF), atomics:get(U,1) => 18446744073709551615
    //   atomics:put(U,1,-1)  => badarg
    //   atomics:put(U,1,16#10000000000000000) => badarg
    //   atomics:exchange(U,1,-1) => badarg
    //   atomics:info(U) => max => 18446744073709551615, min => 0
    // and the increment path accepts the full `term_to_Sint64 || term_to_Uint64`
    // range (`-2^63 .. 2^64-1`):
    //   atomics:add(signed,16#FFFFFFFFFFFFFFFF) => ok  (incr is u64 bit pattern)

    /// `Term` holding `n` as a value (bignum when `n > i64::MAX`).
    fn u64_term(n: u64) -> Term {
        Term::bigint_or_int(num_bigint::BigInt::from(n))
    }

    fn is_signed_atomic(r: &Term) -> bool {
        // helper for asserting against info-derived expectations
        with_atomics(r, |a| Ok(a.mode == AtomicsMode::Signed)).unwrap()
    }

    #[test]
    fn unsigned_get_renders_high_bit_as_positive_bignum() {
        // signed=false; store 2^64-1, read back the unsigned value, not -1.
        let r = bif_atomics_new_inner(
            int(1),
            list(vec![tuple(vec![atom_term("signed"), atom_term("false")])]),
        )
        .unwrap();
        assert!(!is_signed_atomic(&r));
        bif_atomics_put_inner(r.clone(), int(1), u64_term(u64::MAX)).unwrap();
        let v = bif_atomics_get_inner(r, int(1)).unwrap();
        assert_eq!(v, u64_term(u64::MAX));
    }

    #[test]
    fn unsigned_add_wraps_modulo_2pow64_and_reads_unsigned() {
        let r = bif_atomics_new_inner(
            int(1),
            list(vec![tuple(vec![atom_term("signed"), atom_term("false")])]),
        )
        .unwrap();
        bif_atomics_put_inner(r.clone(), int(1), u64_term(u64::MAX - 1)).unwrap();
        let v = bif_atomics_add_get_inner(r.clone(), int(1), int(1)).unwrap();
        assert_eq!(v, u64_term(u64::MAX));
        // one more wraps to 0
        bif_atomics_add_inner(r.clone(), int(1), int(1)).unwrap();
        assert_eq!(bif_atomics_get_inner(r, int(1)).unwrap(), int(0));
    }

    #[test]
    fn unsigned_put_out_of_range_is_badarg() {
        let r = bif_atomics_new_inner(
            int(1),
            list(vec![tuple(vec![atom_term("signed"), atom_term("false")])]),
        )
        .unwrap();
        // -1 is below the unsigned range.
        assert!(bif_atomics_put_inner(r.clone(), int(1), int(-1)).is_err());
        // 2^64 is above the unsigned range.
        assert!(bif_atomics_put_inner(r.clone(), int(1), u64_term(u64::MAX) /* ok */).is_ok());
        let two_pow_64 = num_bigint::BigInt::from(1u8) << 64u32;
        assert!(bif_atomics_put_inner(r, int(1), Term::bigint_or_int(two_pow_64)).is_err());
    }

    #[test]
    fn unsigned_exchange_negative_is_badarg() {
        let r = bif_atomics_new_inner(
            int(1),
            list(vec![tuple(vec![atom_term("signed"), atom_term("false")])]),
        )
        .unwrap();
        assert!(bif_atomics_exchange_inner(r, int(1), int(-1)).is_err());
    }

    #[test]
    fn unsigned_compare_exchange_high_bit_expected() {
        let r = bif_atomics_new_inner(
            int(1),
            list(vec![tuple(vec![atom_term("signed"), atom_term("false")])]),
        )
        .unwrap();
        bif_atomics_put_inner(r.clone(), int(1), u64_term(u64::MAX)).unwrap();
        // matching exchange with the unsigned expected value -> ok
        let ok = bif_atomics_compare_exchange_inner(r.clone(), int(1), u64_term(u64::MAX), int(7))
            .unwrap();
        assert_eq!(ok, atom_named("ok"));
        // mismatch returns the *unsigned* actual value, not a negative i64
        bif_atomics_put_inner(r.clone(), int(1), u64_term(u64::MAX)).unwrap();
        let actual = bif_atomics_compare_exchange_inner(r, int(1), int(1), int(7)).unwrap();
        assert_eq!(actual, u64_term(u64::MAX));
    }

    #[test]
    fn unsigned_info_max_is_2pow64_minus_1() {
        let r = bif_atomics_new_inner(
            int(1),
            list(vec![tuple(vec![atom_term("signed"), atom_term("false")])]),
        )
        .unwrap();
        let info = bif_atomics_info_inner(r).unwrap();
        if let ReprView::Map(pairs) = info.view() {
            let lookup = |k: &str| {
                let key = atom_named(k);
                pairs
                    .iter()
                    .find(|(kk, _)| kk == &key)
                    .map(|(_, v)| v.clone())
            };
            assert_eq!(lookup("min"), Some(int(0)));
            assert_eq!(lookup("max"), Some(u64_term(u64::MAX)));
        } else {
            panic!("expected map");
        }
    }

    #[test]
    fn increment_accepts_full_u64_bit_pattern() {
        // OTP `get_incr` = term_to_Sint64 || term_to_Uint64: incr 2^64-1 is the
        // bit pattern for -1, so add(2^64-1) decrements by one.
        let r = bif_atomics_new_inner(int(1), Term::nil()).unwrap(); // signed default
        bif_atomics_put_inner(r.clone(), int(1), int(10)).unwrap();
        bif_atomics_add_inner(r.clone(), int(1), u64_term(u64::MAX)).unwrap();
        assert_eq!(bif_atomics_get_inner(r, int(1)).unwrap(), int(9));
    }

    #[test]
    fn signed_put_out_of_range_is_badarg() {
        let r = bif_atomics_new_inner(int(1), Term::nil()).unwrap(); // signed
        // 2^63 is above signed max.
        let two_pow_63 = num_bigint::BigInt::from(1u8) << 63u32;
        assert!(bif_atomics_put_inner(r.clone(), int(1), Term::bigint_or_int(two_pow_63)).is_err());
        // -(2^63)-1 is below signed min.
        let below_min = -(num_bigint::BigInt::from(1u8) << 63u32) - num_bigint::BigInt::from(1u8);
        assert!(bif_atomics_put_inner(r, int(1), Term::bigint_or_int(below_min)).is_err());
    }

    // ---- binary_to_integer ----

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    #[test]
    fn binary_to_integer_decimal() {
        let b = Term::binary(b"255".to_vec());
        let r = bif_erts_internal_binary_to_integer_inner(b, int(10)).unwrap();
        assert_eq!(r, int(255));
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    #[test]
    fn binary_to_integer_hex() {
        let b = Term::binary(b"FF".to_vec());
        let r = bif_erts_internal_binary_to_integer_inner(b, int(16)).unwrap();
        assert_eq!(r, int(255));
    }

    // ---- term_to_string ----
    //
    // term_to_string must return a charlist (list of integer codepoints), not a
    // binary. OTP's C implementation calls buf_to_intlist; callers like
    // init:things_to_string/1 use ++ (list concat) on the result.

    /// Build a charlist from a &str for test assertions.
    fn charlist(s: &str) -> Term {
        super::str_to_charlist(s)
    }

    #[test]
    fn term_to_string_integer_returns_charlist() {
        let r = bif_erts_internal_term_to_string_1_inner(int(42)).unwrap();
        assert_eq!(r, charlist("42"));
    }

    #[test]
    fn term_to_string_atom_returns_charlist() {
        let t = atom_named("hello");
        let r = bif_erts_internal_term_to_string_1_inner(t).unwrap();
        assert_eq!(r, charlist("hello"));
    }

    #[test]
    fn term_to_string_2_with_undefined_limit_returns_same_as_1() {
        let t = int(7);
        let r1 = bif_erts_internal_term_to_string_1_inner(t.clone()).unwrap();
        // `undefined` means no limit; should return the same result as /1.
        let r2 = bif_erts_internal_term_to_string_2_inner(t, atom_named("undefined")).unwrap();
        assert_eq!(r1, r2);
    }

    #[test]
    fn term_to_string_2_truncates_at_limit() {
        // A long atom rendered as a string longer than the limit.
        let long_term = atom_named("abcdefghijklmnopqrstuvwxyz");
        // "abcdefghijklmnopqrstuvwxyz" is 26 chars; limit = 5 gives "abcde..."
        let r = bif_erts_internal_term_to_string_2_inner(long_term, int(5)).unwrap();
        // Expected charlist: "abcde..."
        let expected = charlist("abcde...");
        assert_eq!(r, expected);
    }

    #[test]
    fn term_to_string_2_no_truncation_when_under_limit() {
        // Term renders as "hello" (5 chars); limit = 10 does not truncate.
        let t = atom_named("hello");
        let r = bif_erts_internal_term_to_string_2_inner(t, int(10)).unwrap();
        assert_eq!(r, charlist("hello"));
    }

    #[test]
    fn term_to_string_2_bad_limit_is_badarg() {
        // limit = 0 is not > 1 -> badarg.
        assert!(bif_erts_internal_term_to_string_2_inner(int(1), int(0)).is_err());
        // limit = nil is neither integer nor undefined atom -> badarg.
        assert!(bif_erts_internal_term_to_string_2_inner(int(1), nil()).is_err());
    }

    #[test]
    fn term_to_string_is_list_not_binary() {
        // `init:things_to_string/1` concatenates this result as a list.
        let r = bif_erts_internal_term_to_string_1_inner(int(1)).unwrap();
        assert!(
            matches!(r.view(), ReprView::Cons(_, _) | ReprView::Nil),
            "term_to_string must return a charlist, not a binary"
        );
    }

    // ---- cmp_term ----

    #[test]
    fn cmp_term_less_equal_greater() {
        let lt = bif_erts_internal_cmp_term_inner(int(1), int(2)).unwrap();
        let eq = bif_erts_internal_cmp_term_inner(int(3), int(3)).unwrap();
        let gt = bif_erts_internal_cmp_term_inner(int(5), int(4)).unwrap();
        if let (ReprView::Int(l), ReprView::Int(e), ReprView::Int(g)) =
            (lt.view(), eq.view(), gt.view())
        {
            assert!(l < 0);
            assert_eq!(e, 0);
            assert!(g > 0);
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

    /// OTP 29.0.5: `erts_internal:term_type(42) -> fixnum`, not `badarg`.
    #[test]
    fn term_type_integer_returns_fixnum_not_badarg() {
        let r = bif_erts_internal_term_type_inner(int(1)).unwrap();
        assert_eq!(r, atom_named("fixnum"));
    }

    // ---- map_to_tuple_keys ----

    #[test]
    fn map_to_tuple_keys_gives_sorted_tuple() {
        // Build map with keys a and b (unsorted input, map_from_pairs sorts).
        let map_term =
            Term::map_from_pairs(vec![(atom_named("b"), int(2)), (atom_named("a"), int(1))]);
        let r = bif_erts_internal_map_to_tuple_keys_inner(map_term).unwrap();
        if let ReprView::Tuple(elems) = r.view() {
            assert_eq!(elems.len(), 2);
            assert_eq!(elems[0], atom_named("a"));
            assert_eq!(elems[1], atom_named("b"));
        } else {
            panic!("expected tuple");
        }
    }

    // ---- dynamic_node_name ----

    /// Run `dynamic_node_name` tests against a fresh per-test `VmRegistries`
    /// so each test owns its own dynamic-name flag. The BIF
    /// read/write routes through `current_or_fallback` to this fresh Arc; the
    /// thread-local is per-thread, so parallel tests never share state.
    fn with_dyn_name_lock<F: FnOnce()>(f: F) {
        let vm = std::sync::Arc::new(crate::vm_registries::VmRegistries::new());
        crate::vm_registries::set_current_vm(vm);
        f();
        crate::vm_registries::clear_current_vm();
    }

    /// After `dynamic_node_name(true)`, the getter returns `true`.
    #[test]
    fn dynamic_node_name_set_true_reflected_by_getter() {
        with_dyn_name_lock(|| {
            // Restore state on exit.
            let was_alive = crate::lifecycle::is_alive_override();

            bif_erts_internal_dynamic_node_name_1_inner(atom_true()).unwrap();
            assert_eq!(
                bif_erts_internal_dynamic_node_name_0_inner().unwrap(),
                atom_true(),
                "dynamic_node_name/0 must return true after dynamic_node_name(true)"
            );

            // Restore.
            let vm = crate::vm_registries::current_or_fallback();
            vm.is_alive
                .store(was_alive, std::sync::atomic::Ordering::Relaxed);
        });
    }

    #[test]
    fn static_node_liveness_does_not_enable_dynamic_naming() {
        with_dyn_name_lock(|| {
            let vm = crate::vm_registries::current_or_fallback();
            crate::lifecycle::seed_node_alive(&vm, true);
            assert_eq!(
                bif_erts_internal_dynamic_node_name_0_inner().unwrap(),
                atom_false(),
                "a live statically named node is not dynamically named"
            );
        });
    }

    /// After `dynamic_node_name(false)`, the getter returns `false`.
    #[test]
    fn dynamic_node_name_set_false_reflected_by_getter() {
        with_dyn_name_lock(|| {
            let was_alive = crate::lifecycle::is_alive_override();

            // First enable, then disable.
            bif_erts_internal_dynamic_node_name_1_inner(atom_true()).unwrap();
            bif_erts_internal_dynamic_node_name_1_inner(atom_false()).unwrap();
            assert_eq!(
                bif_erts_internal_dynamic_node_name_0_inner().unwrap(),
                atom_false(),
                "dynamic_node_name/0 must return false after dynamic_node_name(false)"
            );

            // Restore.
            let vm = crate::vm_registries::current_or_fallback();
            vm.is_alive
                .store(was_alive, std::sync::atomic::Ordering::Relaxed);
        });
    }

    /// `dynamic_node_name/1` returns `ok` for both boolean values.
    #[test]
    fn dynamic_node_name_1_returns_ok() {
        with_dyn_name_lock(|| {
            let was_alive = crate::lifecycle::is_alive_override();

            let r_true = bif_erts_internal_dynamic_node_name_1_inner(atom_true()).unwrap();
            assert_eq!(
                r_true,
                atom_named("ok"),
                "dynamic_node_name(true) must return ok"
            );
            let r_false = bif_erts_internal_dynamic_node_name_1_inner(atom_false()).unwrap();
            assert_eq!(
                r_false,
                atom_named("ok"),
                "dynamic_node_name(false) must return ok"
            );

            let vm = crate::vm_registries::current_or_fallback();
            vm.is_alive
                .store(was_alive, std::sync::atomic::Ordering::Relaxed);
        });
    }

    /// `dynamic_node_name/1` raises `function_clause` for non-boolean
    /// arguments. OTP exposes the BIF as an Erlang function with only
    /// `true`/`false` clauses (`erts_internal.erl:1142-1148`), so any other
    /// argument misses every clause and fails with `error:function_clause`,
    /// not `error:badarg`.
    #[test]
    fn dynamic_node_name_1_rejects_non_boolean() {
        let function_clause =
            Term::atom(erly_symbols::Atom::from_utf8(b"function_clause").unwrap());
        for arg in [int(1), atom_named("maybe"), Term::nil()] {
            let err = bif_erts_internal_dynamic_node_name_1_inner(arg).unwrap_err();
            assert_eq!(err.class, dreamvm_error::Class::Error);
            assert_eq!(
                err.value, function_clause,
                "non-boolean dynamic_node_name/1 must raise function_clause"
            );
        }
    }

    // ---- is_system_process ----
    // `is_system_process/1` needs a ProcessTable, so its tests live in
    // `crate::process` beside `spawn_system_process/3`.

    // ---- trace session lifecycle ----

    /// `erts_internal:trace_session_create/3` returns the OTP `session()`
    /// strong handle `{StrongRef, {Name, Index}}` (`kernel/src/trace.erl`),
    /// not a bare resource. `dbg`, `recon`, and `trace:process|function` all
    /// pattern-match this 2-tuple shape.
    #[test]
    fn trace_session_create_returns_otp_strong_handle() {
        let (mut table, caller) = process_context();
        // Name `s` (atom), Index 0 for the first custom session in this VM.
        let name = Term::atom(erly_symbols::Atom::from_utf8(b"s").unwrap());
        let r = bif_erts_internal_trace_session_create_inner(
            &caller,
            name,
            nil(),
            nil(),
            &mut dreamvm_process::ResidentOps::bind(&mut table, None),
        )
        .unwrap();
        let ReprView::Tuple(elems) = r.view() else {
            panic!("session_create must return a 2-tuple, got {r:?}");
        };
        assert_eq!(elems.len(), 2, "session() is {{StrongRef, WeakRef}}");
        // Strong ref slot carries the DREAM session-id resource.
        assert!(
            matches!(elems[0].view(), ReprView::Resource(_)),
            "strong-ref slot is the session resource"
        );
        // Weak ref is `{Name, Index}` -- {s, <int>}.
        let ReprView::Tuple(weak) = elems[1].view() else {
            panic!("weak ref must be a 2-tuple, got {:?}", elems[1]);
        };
        assert_eq!(weak.len(), 2);
        assert!(matches!(weak[0].view(), ReprView::Atom(a) if a.atom().as_str() == "s"));
        assert!(matches!(weak[1].view(), ReprView::Int(_)));
        // The strong handle round-trips back to a session id.
        assert!(
            crate::trace::session_id_from_term(&r).is_some(),
            "session_id_from_term must resolve the strong handle"
        );
    }

    /// `session_destroy` returns `true` when given a real session handle.
    #[test]
    fn trace_session_destroy_returns_true_for_real_handle() {
        let (mut table, caller) = process_context();
        let handle = bif_erts_internal_trace_session_create_inner(
            &caller,
            atom_named("destroy_test"),
            atom_named("undefined"),
            nil(),
            &mut dreamvm_process::ResidentOps::bind(&mut table, None),
        )
        .unwrap();
        let r = bif_erts_internal_trace_session_destroy_inner(handle).unwrap();
        assert_eq!(r, atom_true(), "destroy a valid session must return true");
    }

    /// `session_destroy` rejects a malformed handle rather than treating it as
    /// an already-destroyed strong handle.
    #[test]
    fn trace_session_destroy_rejects_invalid_term() {
        assert!(bif_erts_internal_trace_session_destroy_inner(nil()).is_err());
    }

    #[test]
    fn trace_session_tracer_requires_a_live_pid_from_the_current_vm() {
        use dreamvm_process::{ExitReason, ProcessTable, SpawnOpts};
        use std::sync::Arc;

        let (mut table, caller) = process_context();
        let tracer_key = table.spawn(SpawnOpts::default());
        let tracer = table
            .resident_pid(&tracer_key)
            .expect("spawned tracer belongs to this process table");
        let handle = bif_erts_internal_trace_session_create_inner(
            &caller,
            atom_named("local_tracer"),
            Term::pid(tracer.clone()),
            nil(),
            &mut dreamvm_process::ResidentOps::bind(&mut table, None),
        )
        .expect("a live local tracer is valid");
        bif_erts_internal_trace_session_destroy_inner(handle).unwrap();

        assert!(
            bif_erts_internal_trace_session_create_inner(
                &caller,
                atom_named("external_tracer"),
                Term::pid(dreamvm_term::Pid::external(tracer.to_erly())),
                nil(),
                &mut dreamvm_process::ResidentOps::bind(&mut table, None),
            )
            .is_err(),
            "an exact-visible external pid must not acquire tracer authority"
        );

        let mut foreign_table =
            ProcessTable::new(Arc::new(dreamvm_atom_table::AtomTable::default()));
        let foreign_key = foreign_table.spawn(SpawnOpts::default());
        let foreign = foreign_table
            .resident_pid(&foreign_key)
            .expect("foreign tracer is resident in its own table");
        assert!(
            bif_erts_internal_trace_session_create_inner(
                &caller,
                atom_named("foreign_tracer"),
                Term::pid(foreign),
                nil(),
                &mut dreamvm_process::ResidentOps::bind(&mut table, None),
            )
            .is_err(),
            "an internal pid from another VM domain must be rejected"
        );

        table.exit_process(&tracer, ExitReason::Normal);
        assert!(
            bif_erts_internal_trace_session_create_inner(
                &caller,
                atom_named("dead_tracer"),
                Term::pid(tracer),
                nil(),
                &mut dreamvm_process::ResidentOps::bind(&mut table, None),
            )
            .is_err(),
            "a dead local pid must not become a session tracer"
        );
    }

    #[test]
    fn system_monitor_requires_a_live_pid_from_the_current_vm() {
        use dreamvm_process::{ExitReason, ProcessTable, SpawnOpts};
        use std::sync::Arc;

        let vm = Arc::new(crate::vm_registries::VmRegistries::new());
        crate::vm_registries::set_current_vm(vm);
        let atoms = Arc::new(dreamvm_atom_table::AtomTable::default());
        let mut table = ProcessTable::new(atoms);
        let key = table.spawn(SpawnOpts::default());
        let local = table.resident_pid(&key).expect("spawned pid is resident");
        let opts = Term::cons(atom_named("busy_port"), Term::nil());

        assert!(
            bif_erts_internal_system_monitor_3_inner(
                &local,
                atom_named("legacy"),
                Term::pid(local.clone()),
                opts.clone(),
                &mut dreamvm_process::ResidentOps::bind(&mut table, None),
            )
            .is_ok()
        );

        assert!(
            bif_erts_internal_system_monitor_3_inner(
                &local,
                atom_named("legacy"),
                Term::pid(dreamvm_term::Pid::external(local.to_erly())),
                opts.clone(),
                &mut dreamvm_process::ResidentOps::bind(&mut table, None),
            )
            .is_err(),
            "an exact-visible external pid must not acquire monitor authority"
        );

        let mut foreign_table =
            ProcessTable::new(Arc::new(dreamvm_atom_table::AtomTable::default()));
        let foreign_key = foreign_table.spawn(SpawnOpts::default());
        let foreign = foreign_table
            .resident_pid(&foreign_key)
            .expect("foreign pid is resident in its own table");
        assert!(
            bif_erts_internal_system_monitor_3_inner(
                &local,
                atom_named("legacy"),
                Term::pid(foreign),
                opts.clone(),
                &mut dreamvm_process::ResidentOps::bind(&mut table, None),
            )
            .is_err(),
            "an internal pid from another VM domain must be rejected"
        );

        table.exit_process(&local, ExitReason::Normal);
        assert!(
            bif_erts_internal_system_monitor_3_inner(
                &local,
                atom_named("legacy"),
                Term::pid(local.clone()),
                opts,
                &mut dreamvm_process::ResidentOps::bind(&mut table, None),
            )
            .is_err(),
            "a dead local pid must not remain eligible as the system monitor"
        );

        crate::trace::set_system_monitor(None, Term::nil());
        crate::vm_registries::clear_current_vm();
    }

    // trace/4 is implemented in crate::trace (wants_process = true);
    // it cannot be tested via _inner() without a ProcessTable. End-to-end coverage
    // lives in crate::trace::tests.

    // ---- trace_info/3 ----

    /// Smoke-test the `session` item special case via the macro-generated
    /// `_inner` helper.  This also prevents the dead_code lint on `_inner`
    /// (the macro always emits the function; `wants_process = true` BIFs need
    /// a call site to keep clippy happy).
    #[test]
    fn trace_info_3_session_item_returns_empty_list() {
        use std::sync::Arc;
        let atom_table = Arc::new(dreamvm_atom_table::AtomTable::default());
        let mut table = dreamvm_process::ProcessTable::new(atom_table);
        let caller = {
            let pid = table.spawn(dreamvm_process::SpawnOpts::default());
            table
                .resident_pid(&pid)
                .expect("spawned caller belongs to this process table")
        };
        let r = bif_erts_internal_trace_info_3_inner(
            &caller,
            atom_named("any"),
            nil(),
            atom_named("session"),
            &mut dreamvm_process::ResidentOps::bind(&mut table, None),
        )
        .unwrap();
        if let ReprView::Tuple(elems) = r.view() {
            assert_eq!(elems.len(), 2);
            assert_eq!(elems[0], atom_named("session"));
            assert_eq!(elems[1], Term::nil());
        } else {
            panic!("expected tuple, got {r:?}");
        }
    }

    // processes_next/1 tests live in `crate::process` because the
    // implementation requires a ProcessTable.

    // mc_iterator / mc_refill live in dreamvm-bif-maps -- see the note
    // above the test module.

    // ---- erts_internal:prepare_loading/2 ----

    /// prepare_loading with valid .beam bytes returns a REFERENCE handle.
    ///
    /// OTP's `prepared_code()` is a reference
    /// (`erlang.erl:394`), and OTP's own `erlang.erl` guards on it --
    /// `load_module/2` matches `Prep when erlang:is_reference(Prep)`
    /// (`erlang.erl:7513`). A tagged tuple fails this guard and makes
    /// `erlang:load_module/2` raise `case_clause`.
    #[test]
    fn prepare_loading_valid_beam_returns_a_reference_handle() {
        let mod_name = atom_named("factorial");
        let bytes = dreamvm_test_fixtures::fixture_bytes("factorial");
        let beam_term = Term::binary(bytes.to_vec());
        let r = crate::stdlib::with_test_reference_env(|env| {
            bif_erts_internal_prepare_loading_inner(env, mod_name, beam_term).unwrap()
        });
        assert!(
            r.is_reference(),
            "prepare_loading must return a reference (OTP's prepared_code()), got {r:?}"
        );

        // And the handle names the stashed image: `has_prepared_code_on_load/1`
        // reads it back (factorial has no on_load hook).
        let has_on_load = crate::stdlib::bif_has_prepared_code_on_load_inner(r).unwrap();
        assert_eq!(has_on_load, atom_named("false"));
    }

    /// prepare_loading with garbage bytes returns {error, badfile}.
    #[test]
    fn prepare_loading_garbage_returns_error_badfile() {
        let mod_name = atom_named("whatever");
        let junk = Term::binary(b"not a beam file at all".to_vec());
        let r = crate::stdlib::with_test_reference_env(|env| {
            bif_erts_internal_prepare_loading_inner(env, mod_name, junk).unwrap()
        });
        if let ReprView::Tuple(elems) = r.view() {
            assert_eq!(elems.len(), 2);
            assert_eq!(elems[0], atom_named("error"));
            assert_eq!(elems[1], atom_named("badfile"));
        } else {
            panic!(
                "prepare_loading with garbage must return {{error, badfile}}, got {:?}",
                r
            );
        }
    }

    /// prepare_loading with a non-atom module raises badarg.
    #[test]
    fn prepare_loading_non_atom_module_is_badarg() {
        let not_atom = int(42);
        let junk = Term::binary(b"irrelevant".to_vec());
        assert!(crate::stdlib::with_test_reference_env(|env| {
            bif_erts_internal_prepare_loading_inner(env, not_atom, junk).is_err()
        }));
    }

    /// prepare_loading with a non-binary code raises badarg.
    #[test]
    fn prepare_loading_non_binary_code_is_badarg() {
        let m = atom_named("foo");
        let not_binary = int(0);
        assert!(crate::stdlib::with_test_reference_env(|env| {
            bif_erts_internal_prepare_loading_inner(env, m, not_binary).is_err()
        }));
    }

    // ---- erts_internal:gather_alloc_histograms/1 + gather_carrier_info/1 ----

    /// gather_alloc_histograms returns 0: no histogram messages will be sent.
    /// instrument:allocations/1 treats 0 as {error, not_enabled}.
    #[test]
    fn gather_alloc_histograms_returns_zero() {
        // OTP arg is a 6-tuple; DREAM ignores it and returns 0.
        let dummy_arg = Term::tuple(vec![
            atom_named("sl_alloc"),
            int(0),
            int(18),
            int(128),
            int(0),
            nil(),
        ]);
        let r = bif_erts_internal_gather_alloc_histograms_inner(dummy_arg).unwrap();
        assert_eq!(
            r,
            int(0),
            "gather_alloc_histograms must return 0 (no messages)"
        );
    }

    /// gather_carrier_info returns 0: no carrier-info messages will be sent.
    /// instrument:carriers/1 treats 0 as {error, not_enabled}.
    #[test]
    fn gather_carrier_info_returns_zero() {
        let dummy_arg = Term::tuple(vec![
            atom_named("binary_alloc"),
            int(0),
            int(14),
            int(512),
            int(0),
            nil(),
        ]);
        let r = bif_erts_internal_gather_carrier_info_inner(dummy_arg).unwrap();
        assert_eq!(r, int(0), "gather_carrier_info must return 0 (no messages)");
    }

    /// Both gather BIFs accept any argument without panicking (including a
    /// non-tuple, since they ignore the arg entirely).
    #[test]
    fn gather_bifs_accept_any_arg() {
        assert_eq!(
            bif_erts_internal_gather_alloc_histograms_inner(int(42)).unwrap(),
            int(0)
        );
        assert_eq!(
            bif_erts_internal_gather_carrier_info_inner(atom_named("whatever")).unwrap(),
            int(0)
        );
    }

    // ---- erts_internal:check_process_code/3 ----

    /// check_process_code always returns false: DREAM has no old-code frames.
    #[test]
    fn check_process_code_returns_false() {
        // Use a dummy integer as Pid -- the BIF ignores all three args.
        let pid = int(0);
        let module = atom_named("some_module");
        let opts = nil();
        let r = bif_erts_internal_check_process_code_inner(pid, module, opts).unwrap();
        assert_eq!(r, atom_false(), "check_process_code must return false");
    }

    // ---- erts_internal:new_connection/1 + abort_pending_connection/2 ----

    /// new_connection with the local node raises badarg.
    ///
    /// OTP C raises BADARG when `dep == erts_this_dist_entry`.  The local node
    /// is whichever atom `node()` returns; in tests that is "nonode@nohost".
    #[test]
    fn new_connection_local_node_is_badarg() {
        // "nonode@nohost" is the default local node when no dist is started.
        let local = atom_named("nonode@nohost");
        assert!(
            bif_erts_internal_new_connection_inner(local).is_err(),
            "new_connection(node()) must raise badarg"
        );
    }

    /// new_connection with a remote node returns a 2-tuple.
    ///
    /// The compatibility stub returns `{1, dist_handle_placeholder}`.
    /// `net_kernel` treats
    /// the result as an opaque `ConnId` and does not inspect the DHandle further
    /// until the real handshake protocol fires.
    #[test]
    fn new_connection_remote_node_returns_tuple() {
        let remote = atom_named("other_node@host");
        let r = bif_erts_internal_new_connection_inner(remote).unwrap();
        if let ReprView::Tuple(elems) = r.view() {
            assert_eq!(elems.len(), 2, "new_connection must return a 2-tuple");
            assert!(
                matches!(elems[0].view(), ReprView::Int(1)),
                "placeholder conn_id must be 1"
            );
        } else {
            panic!("new_connection must return a tuple, got {:?}", r);
        }
    }

    /// new_connection with a non-atom raises badarg.
    #[test]
    fn new_connection_non_atom_is_badarg() {
        assert!(bif_erts_internal_new_connection_inner(int(42)).is_err());
    }

    /// abort_pending_connection returns `true` (the "abort succeeded" boolean).
    ///
    /// OTP spec: `boolean()`.  `net_kernel.erl:1885` has a strict two-clause
    /// `case` on the result matching only `false` and `true`; returning `ok`
    /// would crash net_kernel with `{case_clause, ok}`. The stub returns
    /// `true` (abort always succeeds -- no dist state machine means no race to
    /// the `up` state).
    ///
    /// OTP source: `erts/preloaded/src/erts_internal.erl:734` (spec);
    /// `lib/kernel/src/net_kernel.erl:1885` (the strict case caller).
    #[test]
    fn abort_pending_connection_returns_true() {
        let node = atom_named("other_node@host");
        let conn_id = int(1);
        let r = bif_erts_internal_abort_pending_connection_inner(node, conn_id).unwrap();
        assert_eq!(
            r,
            atom_named("true"),
            "abort_pending_connection must return true (boolean per OTP spec)"
        );
    }

    /// abort_pending_connection returns `true` for any node / conn_id pair.
    ///
    /// The stub ignores both arguments; correctness depends on the return type,
    /// not the arguments.
    #[test]
    fn abort_pending_connection_any_args_returns_true() {
        // Non-atom conn_id (tuple shaped like real OTP output from new_connection)
        let node = atom_named("far_node@rack42");
        let conn_id = Term::tuple(vec![int(7), atom_named("dist_handle_placeholder")]);
        let r = bif_erts_internal_abort_pending_connection_inner(node, conn_id).unwrap();
        assert_eq!(
            r,
            atom_named("true"),
            "abort_pending_connection must return true for any args"
        );
    }

    // ---- erts_internal ETS observability stubs ----

    /// ets_lookup_binary_info always returns [].
    ///
    /// DREAM does not track binary references inside ETS objects.  Callers
    /// accumulate the result with `++ Acc`; a consistent `[]` is safe.
    #[test]
    fn ets_lookup_binary_info_returns_nil() {
        // Any tab / key combination returns [] since we have no binary tracking.
        let tab = int(1);
        let key = atom_named("mykey");
        let r = bif_erts_internal_ets_lookup_binary_info_inner(tab, key).unwrap();
        assert_eq!(r, Term::nil(), "ets_lookup_binary_info must return []");
    }

    /// ets_super_user(true) returns ok.
    ///
    /// OTP C sets F_ETS_SUPER_USER on the calling process and returns ok.
    /// DREAM has no per-process ETS access flags; the call is a no-op.
    #[test]
    fn ets_super_user_true_returns_ok() {
        let r = bif_erts_internal_ets_super_user_inner(atom_named("true")).unwrap();
        assert_eq!(r, atom_named("ok"));
    }

    /// ets_super_user(false) returns ok.
    #[test]
    fn ets_super_user_false_returns_ok() {
        let r = bif_erts_internal_ets_super_user_inner(atom_named("false")).unwrap();
        assert_eq!(r, atom_named("ok"));
    }

    /// ets_super_user with a non-boolean atom raises badarg.
    ///
    /// OTP raises BADARG when the argument is neither the atom `true` nor `false`.
    #[test]
    fn ets_super_user_non_boolean_is_badarg() {
        assert!(
            bif_erts_internal_ets_super_user_inner(atom_named("maybe")).is_err(),
            "ets_super_user must reject non-boolean atoms"
        );
        assert!(
            bif_erts_internal_ets_super_user_inner(int(1)).is_err(),
            "ets_super_user must reject integers"
        );
    }

    /// ets_info_binary returns [] for any table argument.
    ///
    /// DREAM does not track ETS binary references.
    #[test]
    fn ets_info_binary_returns_nil() {
        let tab = atom_named("some_table");
        let r = bif_erts_internal_ets_info_binary_inner(tab).unwrap();
        assert_eq!(r, Term::nil(), "ets_info_binary must return []");
    }

    // NOTE: ets_raw_first/1 and ets_raw_next/2 are implemented in
    // `dreamvm-interp::dispatch_erts_internal_bif` (they need `EtsRegistry`).
    // End-to-end coverage lives in `dreamvm-interp` tests that run with a
    // full ETS setup.  Smoke tests here cannot use the `_inner()` helpers for
    // those two BIFs because they are not registered as plain `#[bif]` functions.

    // ---- erts_internal:create_dist_channel/3 ----

    /// create_dist_channel with valid arguments returns {ok, Placeholder}.
    ///
    /// The compatibility stub returns `{ok, dist_channel_placeholder}` for any
    /// well-formed call. It does not install a distribution channel.
    #[test]
    fn create_dist_channel_returns_ok_tuple() {
        // Synthesise a pid for the DistCtrlr argument.
        let node = atom_named("other_node@host");
        let ctrlr_pid = {
            let n: erly_symbols::Atom = "local@host".parse().unwrap();
            let erl_pid = erly_symbols::Pid::new(n, 1, 0, 1);
            Term::pid(dreamvm_term::Pid::external(erl_pid))
        };
        let opts = Term::tuple(vec![int(0), int(6)]);
        let r = bif_erts_internal_create_dist_channel_inner(node, ctrlr_pid, opts).unwrap();
        if let ReprView::Tuple(elems) = r.view() {
            assert_eq!(elems.len(), 2, "create_dist_channel must return a 2-tuple");
            assert_eq!(elems[0], atom_named("ok"), "first element must be ok");
            // The handle must be a non-empty/non-nil value (placeholder atom).
            assert!(
                !matches!(elems[1].view(), ReprView::Nil),
                "dist handle must not be nil"
            );
        } else {
            panic!("create_dist_channel must return a tuple, got {:?}", r);
        }
    }

    /// create_dist_channel with a non-atom node raises badarg.
    #[test]
    fn create_dist_channel_non_atom_node_is_badarg() {
        let ctrlr_pid = {
            let n: erly_symbols::Atom = "local@host".parse().unwrap();
            let erl_pid = erly_symbols::Pid::new(n, 1, 0, 1);
            Term::pid(dreamvm_term::Pid::external(erl_pid))
        };
        let opts = Term::tuple(vec![int(0), int(6)]);
        assert!(
            bif_erts_internal_create_dist_channel_inner(int(42), ctrlr_pid, opts).is_err(),
            "non-atom node must raise badarg"
        );
    }

    /// create_dist_channel with an integer DistCtrlr raises badarg.
    #[test]
    fn create_dist_channel_non_pid_port_ctrlr_is_badarg() {
        let node = atom_named("other_node@host");
        let opts = Term::tuple(vec![int(0), int(6)]);
        assert!(
            bif_erts_internal_create_dist_channel_inner(node, int(99), opts).is_err(),
            "non-pid/non-port DistCtrlr must raise badarg"
        );
    }

    /// create_dist_channel with a non-2-tuple opts raises badarg.
    #[test]
    fn create_dist_channel_bad_opts_is_badarg() {
        let node = atom_named("other_node@host");
        let ctrlr_pid = {
            let n: erly_symbols::Atom = "local@host".parse().unwrap();
            let erl_pid = erly_symbols::Pid::new(n, 1, 0, 1);
            Term::pid(dreamvm_term::Pid::external(erl_pid))
        };
        // 3-element tuple is not a valid 2-tuple opts.
        let bad_opts = Term::tuple(vec![int(0), int(6), int(1)]);
        assert!(
            bif_erts_internal_create_dist_channel_inner(node, ctrlr_pid, bad_opts).is_err(),
            "non-2-tuple opts must raise badarg"
        );
    }

    // ---- wait_release_literal_area_switch/1 ----

    /// wait_release_literal_area_switch always returns ok.
    ///
    /// DREAM has no literal area tracking; code reloads are atomic.
    #[test]
    fn wait_release_literal_area_switch_returns_ok() {
        let r = bif_erts_internal_wait_release_literal_area_switch_inner(nil()).unwrap();
        assert_eq!(
            r,
            atom_named("ok"),
            "wait_release_literal_area_switch must return ok"
        );
    }

    #[test]
    fn wait_release_literal_area_switch_any_arg_returns_ok() {
        // Shape-correct: any argument type is accepted (OTP spec is `term()`).
        assert_eq!(
            bif_erts_internal_wait_release_literal_area_switch_inner(int(42)).unwrap(),
            atom_named("ok")
        );
        assert_eq!(
            bif_erts_internal_wait_release_literal_area_switch_inner(atom_named("some_ref"))
                .unwrap(),
            atom_named("ok")
        );
    }

    // ---- get_internal_state/1 ----

    /// get_internal_state(dist_buf_busy_limit) returns the configured limit.
    ///
    /// OTP default is 1 MB (1_048_576 bytes). DREAM uses the same default.
    #[test]
    fn get_internal_state_dist_buf_busy_limit() {
        let key = atom_named("dist_buf_busy_limit");
        let r = bif_erts_internal_get_internal_state_inner(key).unwrap();
        assert!(
            matches!(r.view(), ReprView::Int(n) if n > 0),
            "dist_buf_busy_limit must be a positive integer"
        );
        assert_eq!(
            r,
            int(1_048_576),
            "dist_buf_busy_limit must be 1 MB by default"
        );
    }

    /// get_internal_state(node_and_dist_references) returns {[], []}.
    ///
    /// This compatibility query does not expose distribution-driver state, so
    /// both reference lists are empty.
    #[test]
    fn get_internal_state_node_and_dist_references() {
        let key = atom_named("node_and_dist_references");
        let r = bif_erts_internal_get_internal_state_inner(key).unwrap();
        if let ReprView::Tuple(elems) = r.view() {
            assert_eq!(elems.len(), 2, "node_and_dist_references must be a 2-tuple");
            assert_eq!(elems[0], Term::nil(), "node refs must be []");
            assert_eq!(elems[1], Term::nil(), "dist refs must be []");
        } else {
            panic!("node_and_dist_references must return a tuple, got {r:?}");
        }
    }

    /// get_internal_state(monitor_size_limits) returns {1, 1000000}.
    ///
    /// OTP internal defaults for monitor table size limits.
    #[test]
    fn get_internal_state_monitor_size_limits() {
        let key = atom_named("monitor_size_limits");
        let r = bif_erts_internal_get_internal_state_inner(key).unwrap();
        if let ReprView::Tuple(elems) = r.view() {
            assert_eq!(elems.len(), 2, "monitor_size_limits must be a 2-tuple");
            assert_eq!(elems[0], int(1), "min must be 1");
            assert_eq!(elems[1], int(1_000_000), "max must be 1_000_000");
        } else {
            panic!("monitor_size_limits must return a 2-tuple, got {r:?}");
        }
    }

    /// get_internal_state(unknown_key) returns undefined.
    #[test]
    fn get_internal_state_unknown_key_returns_undefined() {
        let key = atom_named("totally_unknown_key");
        let r = bif_erts_internal_get_internal_state_inner(key).unwrap();
        assert_eq!(
            r,
            atom_named("undefined"),
            "unknown key must return undefined"
        );
    }

    /// get_internal_state with a non-atom argument returns undefined.
    ///
    /// OTP keys are always atoms; non-atom input falls through to the default.
    #[test]
    fn get_internal_state_non_atom_key_returns_undefined() {
        let r = bif_erts_internal_get_internal_state_inner(int(99)).unwrap();
        assert_eq!(r, atom_named("undefined"));
    }

    // ---- set_internal_state/2 ----

    /// set_internal_state is a noop returning undefined.
    ///
    /// Debug tooling must not affect DREAM production behaviour.
    #[test]
    fn set_internal_state_noop_returns_undefined() {
        let key = atom_named("available_internal_state");
        let val = atom_named("true");
        let r = bif_erts_internal_set_internal_state_inner(key, val).unwrap();
        assert_eq!(
            r,
            atom_named("undefined"),
            "set_internal_state must return undefined"
        );
    }

    #[test]
    fn set_internal_state_accepts_any_types() {
        // Shape-correct: any key / value combination is accepted.
        assert_eq!(
            bif_erts_internal_set_internal_state_inner(int(1), int(2)).unwrap(),
            atom_named("undefined")
        );
        assert_eq!(
            bif_erts_internal_set_internal_state_inner(nil(), nil()).unwrap(),
            atom_named("undefined")
        );
    }

    // ---- system_check/1 ----

    /// system_check returns ok for the `schedulers` atom.
    ///
    /// The only OTP-defined argument is `schedulers` (used by heart.erl).
    #[test]
    fn system_check_schedulers_returns_ok() {
        let r = bif_erts_internal_system_check_inner(atom_named("schedulers")).unwrap();
        assert_eq!(
            r,
            atom_named("ok"),
            "system_check(schedulers) must return ok"
        );
    }

    #[test]
    fn system_check_any_arg_returns_ok() {
        // The no-op accepts any argument type.
        assert_eq!(
            bif_erts_internal_system_check_inner(atom_named("unknown_type")).unwrap(),
            atom_named("ok")
        );
        assert_eq!(
            bif_erts_internal_system_check_inner(int(0)).unwrap(),
            atom_named("ok")
        );
    }

    // ---- request_dirty_io_dispatcher/0 ----

    /// request_dirty_io_dispatcher returns ok.
    ///
    /// DREAM has no dirty schedulers; this compatibility stub leaves the
    /// process on its normal scheduler.
    #[test]
    fn request_dirty_io_dispatcher_returns_ok() {
        let r = bif_erts_internal_request_dirty_io_dispatcher_inner().unwrap();
        assert_eq!(
            r,
            atom_named("ok"),
            "request_dirty_io_dispatcher must return ok"
        );
    }

    // ---- gather_io_bytes/2 ----

    /// Extract `(In, Out)` from a `{{input,In},{output,Out}}` result, asserting
    /// the OTP shape (two `{atom, integer}` 2-tuples).
    fn gather_io_pair(r: &Term) -> (i64, i64) {
        let ReprView::Tuple(outer) = r.view() else {
            panic!("gather_io_bytes must return a 2-tuple, got {r:?}");
        };
        assert_eq!(outer.len(), 2, "outer must be a 2-tuple");
        let take = |t: &Term, tag: &str| -> i64 {
            let ReprView::Tuple(pair) = t.view() else {
                panic!("{tag} element must be a 2-tuple, got {t:?}");
            };
            assert_eq!(pair.len(), 2, "{tag} pair arity");
            assert_eq!(pair[0], atom_named(tag), "{tag} tag mismatch");
            match pair[1].view() {
                ReprView::Int(n) => n,
                other => panic!("{tag} count must be an integer, got {other:?}"),
            }
        };
        (take(&outer[0], "input"), take(&outer[1], "output"))
    }

    /// gather_io_bytes reports the live cumulative console byte counters held
    /// on `VmRegistries`.
    ///
    /// DELTA-based: snapshot, bump the VM input/output counters by known
    /// amounts (the same helpers the `io:format` / `prim_tty:read_nif` paths
    /// call), and assert the BIF's reported totals advanced by exactly those
    /// amounts while keeping the `{{input,Int},{output,Int}}` shape. The
    /// absolute values are VM-internal (not byte-matchable to C BEAM), so the
    /// test asserts the delta, never an absolute.
    #[test]
    fn gather_io_bytes_reports_live_counters() {
        // Install a private per-thread VM so the BIF read and the counter bumps
        // hit isolated state -- the process-wide fallback is shared across
        // parallel tests, which would make an exact-delta assertion flaky.
        let vm = std::sync::Arc::new(crate::vm_registries::VmRegistries::new());
        crate::vm_registries::set_current_vm(std::sync::Arc::clone(&vm));

        let (in_before, out_before) =
            gather_io_pair(&bif_erts_internal_gather_io_bytes_inner(nil(), int(1)).unwrap());

        vm.add_io_input(7);
        vm.add_io_output(11);

        let (in_after, out_after) =
            gather_io_pair(&bif_erts_internal_gather_io_bytes_inner(nil(), int(1)).unwrap());

        assert_eq!(in_after - in_before, 7, "input counter must advance by 7");
        assert_eq!(
            out_after - out_before,
            11,
            "output counter must advance by 11"
        );

        crate::vm_registries::clear_current_vm();
    }

    // ---- gather_sched_wall_time_result/1 ----

    /// gather_sched_wall_time_result returns [] -- no scheduler data available.
    ///
    /// DREAM does not send the per-scheduler reply messages this helper
    /// collects. Callers fold over the result list; [] is the "no data" answer.
    #[test]
    fn gather_sched_wall_time_result_returns_empty_list() {
        let r = bif_erts_internal_gather_sched_wall_time_result_inner(nil()).unwrap();
        assert_eq!(
            r,
            Term::nil(),
            "gather_sched_wall_time_result must return []"
        );
    }

    // ---- await_sched_wall_time_modifications/2 ----

    /// await_sched_wall_time_modifications returns false -- wall time was not enabled.
    ///
    /// DREAM does not send the acknowledgement messages this helper waits for.
    /// It returns `false` immediately.
    #[test]
    fn await_sched_wall_time_modifications_returns_false() {
        let r = bif_erts_internal_await_sched_wall_time_modifications_inner(nil(), atom_true())
            .unwrap();
        assert_eq!(
            r,
            atom_false(),
            "await_sched_wall_time_modifications must return false"
        );
    }

    // ---- system_flag_scheduler_wall_time/1 ----

    // Toggles the shared VM-fallback enable flag; serialise so the two
    // transitions in this test do not interleave with the scheduler_wall_time
    // module's own flag tests in the same binary -- via the ONE crate-shared
    // guard (a per-module guard would not serialise across modules).
    use crate::scheduler_wall_time::SWT_TEST_GUARD as ERTS_SWT_GUARD;

    /// system_flag_scheduler_wall_time returns the previous enable state and
    /// drives the accounting flag.
    #[test]
    fn system_flag_scheduler_wall_time_returns_prior_state() {
        let _g = ERTS_SWT_GUARD.lock().unwrap();
        // Disable first so the enabling transition's prior is deterministic.
        let _ = bif_erts_internal_system_flag_scheduler_wall_time_inner(atom_false()).unwrap();
        let r_enable =
            bif_erts_internal_system_flag_scheduler_wall_time_inner(atom_true()).unwrap();
        assert_eq!(
            r_enable,
            atom_false(),
            "enabling returns the prior (disabled) state"
        );
        let r_disable =
            bif_erts_internal_system_flag_scheduler_wall_time_inner(atom_false()).unwrap();
        assert_eq!(
            r_disable,
            atom_true(),
            "disabling returns the prior (enabled) state"
        );
    }

    /// A non-boolean argument is badarg (matches the C BIF's validation).
    #[test]
    fn system_flag_scheduler_wall_time_rejects_non_boolean() {
        let _g = ERTS_SWT_GUARD.lock().unwrap();
        assert!(
            bif_erts_internal_system_flag_scheduler_wall_time_inner(atom_named("maybe")).is_err(),
            "non-boolean atom must be badarg"
        );
        assert!(
            bif_erts_internal_system_flag_scheduler_wall_time_inner(Term::int(1)).is_err(),
            "integer must be badarg"
        );
        // Leave disabled for sibling tests.
        let _ = bif_erts_internal_system_flag_scheduler_wall_time_inner(atom_false());
    }

    // ---- get_internal_state_blocked/1 (honest-error) ----

    /// get_internal_state_blocked returns not_implemented.
    ///
    /// DREAM has no multi-scheduling block primitive.  Returns a distinct atom
    /// so callers (OTP test suites) can distinguish from real data.
    #[test]
    fn get_internal_state_blocked_returns_not_implemented() {
        let r = bif_erts_internal_get_internal_state_blocked_inner(atom_named("some_key")).unwrap();
        assert_eq!(
            r,
            atom_named("not_implemented"),
            "get_internal_state_blocked must return not_implemented"
        );
    }

    /// get_internal_state_blocked accepts any argument type without panicking.
    #[test]
    fn get_internal_state_blocked_accepts_any_arg() {
        assert_eq!(
            bif_erts_internal_get_internal_state_blocked_inner(int(42)).unwrap(),
            atom_named("not_implemented")
        );
        assert_eq!(
            bif_erts_internal_get_internal_state_blocked_inner(nil()).unwrap(),
            atom_named("not_implemented")
        );
    }

    // ---- set_code_and_literal_cleaner_prio/1 (stub) ----

    /// set_code_and_literal_cleaner_prio returns [] (empty keyword list).
    ///
    /// DREAM has no code purger or literal area collector processes.  Callers
    /// fold over the result list; [] is safe and produces zero iterations.
    #[test]
    fn set_code_and_literal_cleaner_prio_returns_nil() {
        let r = bif_erts_internal_set_code_and_literal_cleaner_prio_inner(atom_named("normal"))
            .unwrap();
        assert_eq!(
            r,
            Term::nil(),
            "set_code_and_literal_cleaner_prio must return []"
        );
    }

    /// set_code_and_literal_cleaner_prio accepts any priority value.
    #[test]
    fn set_code_and_literal_cleaner_prio_accepts_any_prio() {
        for prio in [
            atom_named("normal"),
            atom_named("high"),
            atom_named("low"),
            int(0),
        ] {
            assert_eq!(
                bif_erts_internal_set_code_and_literal_cleaner_prio_inner(prio).unwrap(),
                Term::nil()
            );
        }
    }

    // ---- port lifecycle BIF stubs (interp-layer-delegated) ----
    //
    // These BIFs delegate to try_intercept_port in dreamvm-interp when a
    // scheduler context is present.  Without one, the off-slot stubs return
    // badarg.  The tests below verify:
    //   1. The stubs are registered (BIF table resolves the MFA).
    //   2. Off-slot calls return badarg (not a panic or undef).
    //   3. The honest-error BIFs (port_control/3, port_call/3) return badarg.

    /// erts_internal:open_port/2 off-slot stub returns badarg.
    ///
    /// The real open-port operation requires a port table (scheduler context).
    /// Without one, any call should surface as badarg, not undef/panic.
    ///
    /// OTP source: `erts/preloaded/src/erts_internal.erl:183`.
    #[test]
    fn open_port_off_slot_stub_returns_badarg() {
        let port_name = Term::tuple(vec![
            atom_named("spawn_executable"),
            Term::binary(b"/bin/true".to_vec()),
        ]);
        let result = bif_erts_internal_open_port_inner(port_name, nil());
        assert!(
            result.is_err(),
            "erts_internal:open_port/2 off-slot must return badarg (no port table)"
        );
    }

    /// erts_internal:port_close/1 off-slot stub returns badarg.
    ///
    /// OTP source: `erts/preloaded/src/erts_internal.erl:202`.
    #[test]
    fn port_close_off_slot_stub_returns_badarg() {
        // Build a fake port term; without a port table it must still return badarg.
        let fake_erl_port = erly_symbols::Port::new(
            erly_symbols::Atom::from_utf8(b"nonode@nohost").unwrap(),
            1,
            0,
        );
        let port_term = Term::port(dreamvm_term::Port::external(fake_erl_port));
        let result = bif_erts_internal_port_close_inner(port_term);
        assert!(
            result.is_err(),
            "erts_internal:port_close/1 off-slot must return badarg"
        );
    }

    /// erts_internal:port_command/3 off-slot stub returns badarg.
    ///
    /// OTP source: `erts/preloaded/src/erts_internal.erl:186`.
    #[test]
    fn port_command_off_slot_stub_returns_badarg() {
        let fake_erl_port = erly_symbols::Port::new(
            erly_symbols::Atom::from_utf8(b"nonode@nohost").unwrap(),
            1,
            0,
        );
        let port_term = Term::port(dreamvm_term::Port::external(fake_erl_port));
        let result =
            bif_erts_internal_port_command_inner(port_term, Term::binary(b"hello".to_vec()), nil());
        assert!(
            result.is_err(),
            "erts_internal:port_command/3 off-slot must return badarg"
        );
    }

    /// erts_internal:port_info/2 off-slot stub returns badarg.
    ///
    /// OTP source: `erts/preloaded/src/erts_internal.erl:271`.
    #[test]
    fn port_info_2_off_slot_stub_returns_badarg() {
        let fake_erl_port = erly_symbols::Port::new(
            erly_symbols::Atom::from_utf8(b"nonode@nohost").unwrap(),
            1,
            0,
        );
        let port_term = Term::port(dreamvm_term::Port::external(fake_erl_port));
        let result = bif_erts_internal_port_info_2_inner(port_term, atom_named("id"));
        assert!(
            result.is_err(),
            "erts_internal:port_info/2 off-slot must return badarg"
        );
    }

    /// The raw control BIF returns OTP's `badarg` sentinel. The public wrapper
    /// turns it into an exception.
    ///
    /// OTP source: `erts/preloaded/src/erts_internal.erl:208`.
    #[test]
    fn port_control_returns_badarg_sentinel() {
        let fake_erl_port = erly_symbols::Port::new(
            erly_symbols::Atom::from_utf8(b"nonode@nohost").unwrap(),
            1,
            0,
        );
        let port_term = Term::port(dreamvm_term::Port::external(fake_erl_port));
        let result =
            bif_erts_internal_port_control_inner(port_term, int(0), Term::binary(Vec::new()));
        assert_eq!(result.unwrap(), atom_named("badarg"));
    }

    /// The raw call BIF returns OTP's `badarg` sentinel. The public wrappers
    /// turn it into an exception.
    ///
    /// OTP source: `erts/preloaded/src/erts_internal.erl:216`.
    #[test]
    fn port_call_returns_badarg_sentinel() {
        let fake_erl_port = erly_symbols::Port::new(
            erly_symbols::Atom::from_utf8(b"nonode@nohost").unwrap(),
            1,
            0,
        );
        let port_term = Term::port(dreamvm_term::Port::external(fake_erl_port));
        let result = bif_erts_internal_port_call_inner(port_term, int(0), nil());
        assert_eq!(result.unwrap(), atom_named("badarg"));
    }

    /// erts_internal:port_info/1 off-slot stub returns badarg.
    ///
    /// OTP source: `erts/preloaded/src/erts_internal.erl:234`.
    #[test]
    fn port_info_1_off_slot_stub_returns_badarg() {
        let fake_erl_port = erly_symbols::Port::new(
            erly_symbols::Atom::from_utf8(b"nonode@nohost").unwrap(),
            1,
            0,
        );
        let port_term = Term::port(dreamvm_term::Port::external(fake_erl_port));
        let result = bif_erts_internal_port_info_1_inner(port_term);
        assert!(
            result.is_err(),
            "erts_internal:port_info/1 off-slot must return badarg"
        );
    }

    // NOTE: the former `erts_internal:breakpoint/4` and
    // `notify_breakpoint_hit/3` BIF stubs were removed. `breakpoint/4` now runs
    // its real preloaded `erts_internal.beam` body (no BIF shadow), and
    // `notify_breakpoint_hit/3` is an interpreter intercept (it needs the
    // process table to deliver the debugger event). See `crate::debugger` +
    // `crate::erl_debugger`, and the intercept in
    // `dreamvm-interp/src/dispatch/runtime_erts_internal.rs`.

    /// erts_internal:port_connect/2 off-slot stub returns badarg.
    ///
    /// OTP source: `erts/preloaded/src/erts_internal.erl:195`.
    #[test]
    fn port_connect_off_slot_stub_returns_badarg() {
        let fake_erl_port = erly_symbols::Port::new(
            erly_symbols::Atom::from_utf8(b"nonode@nohost").unwrap(),
            1,
            0,
        );
        let port_term = Term::port(dreamvm_term::Port::external(fake_erl_port));
        let n: erly_symbols::Atom = "nonode@nohost".parse().unwrap();
        let pid_term = Term::pid(dreamvm_term::Pid::external(erly_symbols::Pid::new(
            n, 1, 0, 0,
        )));
        let result = bif_erts_internal_port_connect_inner(port_term, pid_term);
        assert!(
            result.is_err(),
            "erts_internal:port_connect/2 off-slot must return badarg"
        );
    }
}
