//! `counters:` module BIFs.
//!
//! Phoenix LiveView's HEEx engine calls `counters:new/2`, `counters:get/2`,
//! and `counters:add/3` on every template-compile and diff pass
//! (`phoenix_live_view/engine.ex`). Without them no LiveView `render`
//! completes. This module implements the full public `counters` surface.
//!
//! ## OTP semantics
//!
//! `counters` is a fixed-size array of 64-bit signed counters:
//!
//! - Counters are 64-bit signed integers, initialised to zero.
//! - `add`/`sub`/`put` wrap around at overflow or underflow (two's-complement
//!   modulo 2^64).
//! - Indexes are one-based; a counter array of size N holds counters 1..N.
//! - `new(Size, Opts)` returns an opaque `counters_ref()`:
//!   `{atomics, reference()}` or `{write_concurrency, reference()}`.
//!   The valid `Opts` are `[atomics]` (default, also `[]`) or
//!   `[write_concurrency]`; any other option list raises `badarg`.
//!
//! ## DREAM representation
//!
//! OTP's two backends (`atomics` and `write_concurrency`) differ only in their
//! concurrency and read-consistency tradeoffs; the value semantics are
//! identical (a counters object is a counters object). DREAM backs both with a
//! single representation: a `CountersResource` holding a `Vec<AtomicI64>`,
//! stored as a `Repr::Resource` term.
//!
//! The opaque return value matches OTP's observable shape exactly:
//! `{atomics, Resource}` or `{write_concurrency, Resource}`. Erlang code that
//! pattern-matches the tag, passes the ref between processes, or stores it in
//! ETS sees the same two-tuple OTP produces. The inner `reference()` is a
//! DREAM `Repr::Resource` rather than a magic ref, an additive extension that
//! pure-BEAM code never inspects (the ref is opaque in OTP too).
//!
//! Atomics give correct behaviour under the future multi-scheduler (today DREAM
//! is single-scheduler, but `AtomicI64` costs nothing extra and keeps the
//! invariant consistent). No `unsafe` here; the crate is
//! `unsafe_code = "deny"` and opens that only for the two audited FFI modules
//! (`zlib_deflate_ffi` and `wcwidth_ffi`), neither of which is this one.

use std::any::Any;
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};

use dreamvm_error::Exception;
#[cfg(feature = "test-observability")]
use dreamvm_native_code::{NativeBoundaryEvent, record_native_boundary_event};
use dreamvm_term::{ErasedResource, ReprView, ResourceRef, Term};
use erly_symbols::Atom;

// ---------------------------------------------------------------------------
// CountersResource -- the backing array, stored as a Repr::Resource term.
// ---------------------------------------------------------------------------

/// A fixed-size array of 64-bit signed counters.
///
/// Implements [`ErasedResource`] directly (the same pattern as the crypto
/// streaming-hash resource) so `as_any` returns `self` for typed downcast from
/// a [`ResourceRef`] received as a BIF argument. There is no explicit-close
/// path: counters are plain memory, automatically reclaimed when the last term
/// reference is dropped (OTP: "automatically garbage collected when they are no
/// longer referenced").
struct CountersResource {
    /// Backend selected by `new/2`, retained to reject forged tag swaps.
    backend: Backend,
    /// One atomic per logical counter. `cells.len()` is the array size.
    cells: Vec<AtomicI64>,
}

impl CountersResource {
    /// Allocate a zero-initialised counters array of `size` cells.
    fn new(size: usize, backend: Backend) -> Arc<Self> {
        let mut cells = Vec::with_capacity(size);
        cells.resize_with(size, || AtomicI64::new(0));
        Arc::new(Self { backend, cells })
    }

    /// Produce a `ResourceRef` from this `Arc<CountersResource>`.
    fn into_resource_ref(self: Arc<Self>) -> ResourceRef {
        let erased: Arc<dyn ErasedResource> = self;
        ResourceRef::from_erased(erased, std::any::type_name::<CountersResource>())
    }
}

impl ErasedResource for CountersResource {
    fn is_closed(&self) -> bool {
        // Counters have no closed state; they live until GC reclaims the term.
        false
    }

    fn force_close(&self) {
        // No-op: counters hold no scarce resource to release eagerly.
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

// ---------------------------------------------------------------------------
// Argument extraction
// ---------------------------------------------------------------------------

/// The two OTP counters backends. They share value semantics, but retain
/// distinct opaque resource identities and `info/1` map shapes.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Backend {
    Atomics,
    WriteConcurrency,
}

impl Backend {
    fn tag(self) -> &'static str {
        match self {
            Self::Atomics => "atomics",
            Self::WriteConcurrency => "write_concurrency",
        }
    }
}

/// Borrow the backing `CountersResource` for a counters-ref term and apply `f`.
///
/// This is the single downcast site. It validates the opaque ref shape, then
/// hands the backend tag and `&CountersResource` to `f`. The resource stays
/// alive for the duration of the call because `ref_term` (and the `Arc` inside
/// its `Repr::Resource`) outlives the borrow.
fn with_counters<F, R>(ref_term: &Term, f: F) -> Result<R, Exception>
where
    F: FnOnce(Backend, &CountersResource) -> Result<R, Exception>,
{
    let ReprView::Tuple(elems) = ref_term.view() else {
        return Err(Exception::badarg_no_interner());
    };
    if elems.len() != 2 {
        return Err(Exception::badarg_no_interner());
    }
    #[cfg(feature = "test-observability")]
    record_native_boundary_event(NativeBoundaryEvent::TupleValidation);
    let backend = match elems[0].view() {
        ReprView::Atom(a) => match a.atom().as_str() {
            "atomics" => Backend::Atomics,
            "write_concurrency" => Backend::WriteConcurrency,
            _ => return Err(Exception::badarg_no_interner()),
        },
        _ => return Err(Exception::badarg_no_interner()),
    };
    #[cfg(feature = "test-observability")]
    record_native_boundary_event(NativeBoundaryEvent::BackendValidation);
    let ReprView::Resource(res) = elems[1].view() else {
        return Err(Exception::badarg_no_interner());
    };
    #[cfg(feature = "test-observability")]
    record_native_boundary_event(NativeBoundaryEvent::ResourceTermValidation);
    if res.type_name() != std::any::type_name::<CountersResource>() {
        return Err(Exception::badarg_no_interner());
    }
    #[cfg(feature = "test-observability")]
    record_native_boundary_event(NativeBoundaryEvent::ResourceTypeValidation);
    let any_ref: &dyn Any = res.as_erased_any();
    let res_ref = any_ref
        .downcast_ref::<CountersResource>()
        .ok_or_else(Exception::badarg_no_interner)?;
    #[cfg(feature = "test-observability")]
    record_native_boundary_event(NativeBoundaryEvent::ResourceDowncast);
    if res_ref.backend != backend {
        return Err(Exception::badarg_no_interner());
    }
    f(backend, res_ref)
}

/// Extract a 1-based index, returning the 0-based offset into `cells`.
///
/// `error:badarg` if `index` is not an integer in `1..=len`.
/// OTP: `get_ref_cnt` does `--ix >= p->arity` -> badarg.
fn cell_index(index: &Term, len: usize) -> Result<usize, Exception> {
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
fn int_bigint(t: &Term) -> Result<num_bigint::BigInt, Exception> {
    match t.view() {
        ReprView::Int(n) => Ok(num_bigint::BigInt::from(n)),
        ReprView::BigInt(n) => Ok(n.clone()),
        _ => Err(Exception::badarg_no_interner()),
    }
}

/// Decode a *value* argument for `put/3`, returning the raw 64-bit pattern.
///
/// Counters are always signed: OTP `erts_internal_counters_put_3`
/// (`erl_bif_counters.c:222`) uses `term_to_Sint64`, so the value must fit
/// `-2^63 .. 2^63-1` or it is `badarg`.
fn value_arg(t: &Term) -> Result<i64, Exception> {
    // Fast path: a small integer already IS its i64 value, so decode it without
    // allocating a `BigInt`. Small ints are i61-bounded, well inside Sint64.
    if let ReprView::Int(n) = t.view() {
        return Ok(n);
    }
    num_traits::ToPrimitive::to_i64(&int_bigint(t)?).ok_or_else(Exception::badarg_no_interner)
}

/// Decode an *increment* argument for `add/3` / `sub/3`, returning the raw
/// 64-bit pattern to add.
///
/// OTP `get_incr` (`erl_bif_counters.c:162`) is `term_to_Sint64 ||
/// term_to_Uint64`: the increment may be any signed *or* unsigned 64-bit value
/// (`-2^63 .. 2^64-1`), applied as a two's-complement 64-bit add. So
/// `add(_, _, 2^64-1)` adds the bit pattern `-1`.
fn incr_arg(t: &Term) -> Result<i64, Exception> {
    // Fast path: a small-integer increment is already a valid `Sint64`. This is
    // the counters:add hot path (increment 1), so skip the per-call `BigInt`.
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

/// Decode a *decrement* argument for `sub/3`, returning the bit pattern of
/// `-Decr`.
///
/// OTP `counters:sub/3` computes `Incr = -Decr` with arbitrary precision, then
/// applies the `add` path's `get_incr` range (`-2^63 .. 2^64-1`). A `Decr` whose
/// negation falls outside that range is `badarg`.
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

/// The `ok` result atom, from the process-wide cached-atom set.
///
/// `counters:add/3`, `sub/3`, and `put/3` all return `ok`, so on a
/// `counters:add` storm this is the hot path. Earlier implementations performed
/// a registry lookup or built a boxed atom for every return. The cached
/// immediate is a word copy with no lookup, allocation, or reference-count
/// update. See `dreamvm_term::cached_atom`.
fn ok() -> Term {
    // Shared across schedulers as a canonical immediate registry index.
    Term::cached_ok()
}

/// A cold fixed atom: the `new/2` backend tag or a `info/1` map key. These are
/// off the hot path (once per counter-array construction / info query), so this
/// builds the atom directly rather than caching a `OnceLock` per name.
///
/// `Term::atom` interns the static name in the process-wide canonical registry.
/// Equality, hashing, and display therefore match atoms constructed through a
/// VM atom table.
fn atom(name: &str) -> Term {
    Term::atom(Atom::from_utf8(name.as_bytes()).expect("static atom"))
}

// ---------------------------------------------------------------------------
// counters:new/2
// ---------------------------------------------------------------------------

/// `counters:new(Size, Opts) -> counters_ref()`.
///
/// Allocates `Size` zero-initialised 64-bit counters. `Opts` must be `[atomics]`
/// (default), `[]` (treated as `[atomics]`), or `[write_concurrency]`. Returns
/// the OTP-shaped opaque ref `{Tag, Resource}` where `Tag` echoes the chosen
/// backend (`atomics` for `[]` / `[atomics]`).
///
/// `error:badarg` if `Size` is not a positive integer or `Opts` is not one of
/// the accepted lists.
///
/// OTP source: `erts/preloaded/src/counters.erl` `new/2`;
/// `erts/emulator/beam/erl_bif_counters.c` `erts_internal_counters_new_1`
/// (`cnt == 0 -> BADARG`).
#[dreamvm_bif_macro::bif(module = "counters", name = "new", arity = 2, cost = 1)]
pub fn bif_counters_new(size: Term, opts: Term) -> Result<Term, Exception> {
    let n = match size.view() {
        ReprView::Int(n) if n > 0 => n as usize,
        _ => return Err(Exception::badarg_no_interner()),
    };

    // Walk the options list. Accepted shapes (per counters.erl new/2):
    //   []                  -> atomics (default)
    //   [atomics]           -> atomics
    //   [write_concurrency] -> write_concurrency
    // Anything else -> badarg.
    let backend = match opts.view() {
        ReprView::Nil => Backend::Atomics,
        ReprView::Cons(cell_h, cell_t) => {
            let (head, tail) = (cell_h, cell_t);
            // Must be a single-element proper list.
            if !matches!(tail.view(), ReprView::Nil) {
                return Err(Exception::badarg_no_interner());
            }
            match head.view() {
                ReprView::Atom(a) => match a.atom().as_str() {
                    "atomics" => Backend::Atomics,
                    "write_concurrency" => Backend::WriteConcurrency,
                    _ => return Err(Exception::badarg_no_interner()),
                },
                _ => return Err(Exception::badarg_no_interner()),
            }
        }
        _ => return Err(Exception::badarg_no_interner()),
    };

    let resource = CountersResource::new(n, backend).into_resource_ref();
    Ok(Term::tuple(vec![
        atom(backend.tag()),
        Term::resource(resource),
    ]))
}

// ---------------------------------------------------------------------------
// counters:get/2
// ---------------------------------------------------------------------------

/// `counters:get(Ref, Ix) -> integer()`.
///
/// Reads the counter at one-based index `Ix`.
///
/// `error:badarg` if `Ref` is not a counters ref or `Ix` is out of range.
///
/// OTP source: `counters.erl` `get/2`; `erl_bif_counters.c`
/// `erts_internal_counters_get_2`.
#[dreamvm_bif_macro::bif(module = "counters", name = "get", arity = 2, cost = 1)]
pub fn bif_counters_get(ref_term: Term, index: Term) -> Result<Term, Exception> {
    with_counters(&ref_term, |_backend, c| {
        let idx = cell_index(&index, c.cells.len())?;
        // Relaxed: OTP reads counters with `erts_atomic64_read_nob` (no barrier),
        // so `counters` is documented "not fully ordered" and a `get` may observe
        // a stale-but-eventually-consistent total. See the `add` note.
        let val = c.cells[idx].load(Ordering::Relaxed);
        Ok(Term::int(val))
    })
}

// ---------------------------------------------------------------------------
// counters:add/3
// ---------------------------------------------------------------------------

/// `counters:add(Ref, Ix, Incr) -> ok`.
///
/// Adds `Incr` to the counter at one-based index `Ix`, wrapping on overflow
/// (two's-complement, modulo 2^64).
///
/// `error:badarg` if `Ref` is not a counters ref, `Ix` is out of range, or
/// `Incr` is not an integer.
///
/// OTP source: `counters.erl` `add/3`; `erl_bif_counters.c`
/// `erts_internal_counters_add_3` (`sum = incr + read; set(sum)`; 64-bit wrap).
#[dreamvm_bif_macro::bif(module = "counters", name = "add", arity = 3, cost = 1)]
pub fn bif_counters_add(ref_term: Term, index: Term, incr: Term) -> Result<Term, Exception> {
    counters_add_checked(&ref_term, &index, &incr)
}

/// Apply the checked `counters:add/3` semantics to borrowed terms.
///
/// This is the shared semantic seam for native code that has already selected
/// the exact `counters:add/3` definition. It deliberately accepts opaque
/// [`Term`] references rather than exposing the counters resource layout. The
/// helper performs the same ref, backend, resource, index, and increment
/// validation as ordinary BIF dispatch, applies the atomic wrapping update,
/// and returns the canonical `ok` term.
///
/// # Errors
///
/// Returns `error:badarg` when `ref_term` is not a valid counters ref, `index`
/// is outside its one-based range, or `incr` is not in the signed-or-unsigned
/// 64-bit increment domain accepted by OTP.
#[doc(hidden)]
pub fn counters_add_checked(ref_term: &Term, index: &Term, incr: &Term) -> Result<Term, Exception> {
    with_counters(ref_term, |_backend, c| {
        let idx = cell_index(index, c.cells.len())?;
        #[cfg(feature = "test-observability")]
        record_native_boundary_event(NativeBoundaryEvent::IndexValidation);
        let delta = incr_arg(incr)?;
        #[cfg(feature = "test-observability")]
        record_native_boundary_event(NativeBoundaryEvent::IncrementValidation);
        // fetch_add wraps on overflow (two's-complement), matching OTP's
        // `incr + read` truncated to 64 bits.
        //
        // Relaxed ordering: OTP's write_concurrency `add` is a plain
        // `erts_atomic64_read_nob` + `erts_atomic64_set_nob` (no barrier)
        // because each scheduler owns a PRIVATE cache-line cell -- no other
        // writer touches it, so a non-atomic read-then-write is safe there.
        // DREAM shares ONE cell across schedulers (single `AtomicI64` per
        // counter), so it MUST keep an atomic `fetch_add` to avoid lost
        // updates, but the ordering can be `Relaxed` to match OTP's `_nob`:
        // the RMW is still indivisible (no lost updates on any ordering) and
        // the differential suite's join barrier (all workers reply, THEN the
        // parent reads) establishes the happens-before the final `get` needs.
        // The per-scheduler sharding OTP uses is the deferred contention lever
        // (see the module perf note); on x86 this instruction is `LOCK XADD`
        // regardless of ordering, so the win here is on weakly-ordered ISAs.
        c.cells[idx].fetch_add(delta, Ordering::Relaxed);
        #[cfg(feature = "test-observability")]
        record_native_boundary_event(NativeBoundaryEvent::AtomicUpdate);
        let result = ok();
        #[cfg(feature = "test-observability")]
        record_native_boundary_event(NativeBoundaryEvent::BifOkResult);
        Ok(result)
    })
}

// ---------------------------------------------------------------------------
// counters:sub/3
// ---------------------------------------------------------------------------

/// `counters:sub(Ref, Ix, Decr) -> ok`.
///
/// Subtracts `Decr` from the counter at one-based index `Ix`, wrapping on
/// underflow. OTP implements this as `add(Ref, Ix, -Decr)`.
///
/// `error:badarg` if `Ref` is not a counters ref, `Ix` is out of range, or
/// `Decr` is not an integer.
///
/// OTP source: `counters.erl` `sub/3` -- `Incr = -Decr` then `add`.
#[dreamvm_bif_macro::bif(module = "counters", name = "sub", arity = 3, cost = 1)]
pub fn bif_counters_sub(ref_term: Term, index: Term, decr: Term) -> Result<Term, Exception> {
    with_counters(&ref_term, |_backend, c| {
        let idx = cell_index(&index, c.cells.len())?;
        // `add(Ref, Ix, -Decr)`: negate at arbitrary precision then range-check
        // as an increment, matching `counters:sub/3`'s Erlang wrapper.
        let delta = decr_arg(&decr)?;
        // Relaxed atomic fetch_add: see the `add` note (OTP `_nob`).
        c.cells[idx].fetch_add(delta, Ordering::Relaxed);
        Ok(ok())
    })
}

// ---------------------------------------------------------------------------
// counters:put/3
// ---------------------------------------------------------------------------

/// `counters:put(Ref, Ix, Value) -> ok`.
///
/// Writes `Value` to the counter at one-based index `Ix`.
///
/// `error:badarg` if `Ref` is not a counters ref, `Ix` is out of range, or
/// `Value` is not an integer.
///
/// OTP source: `counters.erl` `put/3`; `erl_bif_counters.c`
/// `erts_internal_counters_put_3`.
#[dreamvm_bif_macro::bif(module = "counters", name = "put", arity = 3, cost = 1)]
pub fn bif_counters_put(ref_term: Term, index: Term, value: Term) -> Result<Term, Exception> {
    with_counters(&ref_term, |_backend, c| {
        let idx = cell_index(&index, c.cells.len())?;
        let val = value_arg(&value)?;
        // Relaxed store: OTP writes the base cell with `erts_atomic64_set_nob`
        // (no barrier). See the `add` note. DREAM's single-cell design means
        // `put` and a concurrent `add` on the same cell race the same way OTP's
        // documented "not fully ordered" contract already allows.
        c.cells[idx].store(val, Ordering::Relaxed);
        Ok(ok())
    })
}

// ---------------------------------------------------------------------------
// counters:info/1
// ---------------------------------------------------------------------------

/// `counters:info(Ref) -> Info` where `Info` is a map keyed by backend.
///
/// The map shape differs by backend, because OTP routes `info/1` to two
/// different implementations (`counters.erl info/1`):
///
/// - `{atomics, _}` -> `atomics:info/1`: `#{max, memory, min, size}`. For a
///   signed atomics array (`counters` always passes `{signed, true}`), `max` is
///   `2^63 - 1` and `min` is `-2^63`.
/// - `{write_concurrency, _}` -> `erts_internal:counters_info/1`:
///   `#{memory, size}`.
///
/// `size`, `min`, and `max` match OTP exactly. `memory` is representation-
/// dependent (OTP docs: "approximate memory consumption"); DREAM reports the
/// backing `Vec<AtomicI64>` byte size, the meaningful deterministic figure for
/// DREAM's representation. Tests assert the structural keys + `size`/`min`/`max`
/// and only that `memory` is a non-negative integer.
///
/// `error:badarg` if `Ref` is not a counters ref.
///
/// OTP source: `counters.erl` `info/1`; `atomics.erl info/1` /
/// `erl_bif_atomics.c`; `erl_bif_counters.c` `erts_internal_counters_info_1`.
#[dreamvm_bif_macro::bif(module = "counters", name = "info", arity = 1, cost = 1)]
pub fn bif_counters_info(ref_term: Term) -> Result<Term, Exception> {
    with_counters(&ref_term, |backend, c| {
        let size = c.cells.len() as i64;
        let memory = size * (std::mem::size_of::<AtomicI64>() as i64);
        let pairs = match backend {
            Backend::Atomics => vec![
                (atom("max"), Term::int(i64::MAX)),
                (atom("memory"), Term::int(memory)),
                (atom("min"), Term::int(i64::MIN)),
                (atom("size"), Term::int(size)),
            ],
            Backend::WriteConcurrency => vec![
                (atom("memory"), Term::int(memory)),
                (atom("size"), Term::int(size)),
            ],
        };
        Ok(Term::map_from_pairs(pairs))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use dreamvm_term::{ReprView, Term};

    fn int(n: i64) -> Term {
        Term::int(n)
    }

    fn u64_term(n: u64) -> Term {
        Term::bigint_or_int(num_bigint::BigInt::from(n))
    }

    /// `counters:new(Size, [])` -> the default atomics-backed ref.
    fn new_counter(size: i64) -> Term {
        bif_counters_new_inner(int(size), Term::nil()).unwrap()
    }

    fn get(r: &Term, ix: i64) -> Term {
        bif_counters_get_inner(r.clone(), int(ix)).unwrap()
    }

    // Differential basis (OTP 29.0.5, `mise exec -- escript`):
    //   C=counters:new(1,[]),
    //   counters:put(C,1,16#7FFFFFFFFFFFFFFF), counters:add(C,1,1),
    //   counters:get(C,1) => -9223372036854775808   (signed 64-bit wrap)
    //   counters:put(C,1,16#8000000000000000) => badarg  (above signed max)
    //   counters:add(C,1,16#8000000000000000) => ok      (incr is u64 bits)
    //   counters:add(C,1,16#FFFFFFFFFFFFFFFF) from 0 => -1
    //   counters:add(C,1,16#10000000000000000) => badarg (above u64)

    #[test]
    fn add_wraps_at_signed_max() {
        let c = new_counter(1);
        bif_counters_put_inner(c.clone(), int(1), int(i64::MAX)).unwrap();
        bif_counters_add_inner(c.clone(), int(1), int(1)).unwrap();
        assert_eq!(get(&c, 1), int(i64::MIN));
    }

    #[test]
    fn add_accepts_full_u64_bit_pattern() {
        // incr 2^64-1 == bit pattern -1, so 10 + (2^64-1) == 9.
        let c = new_counter(1);
        bif_counters_put_inner(c.clone(), int(1), int(10)).unwrap();
        bif_counters_add_inner(c.clone(), int(1), u64_term(u64::MAX)).unwrap();
        assert_eq!(get(&c, 1), int(9));
        // incr 2^63 == bit pattern i64::MIN: ok in OTP, was badarg in DREAM.
        bif_counters_put_inner(c.clone(), int(1), int(0)).unwrap();
        let two_pow_63 = num_bigint::BigInt::from(1u8) << 63u32;
        bif_counters_add_inner(c.clone(), int(1), Term::bigint_or_int(two_pow_63)).unwrap();
        assert_eq!(get(&c, 1), int(i64::MIN));
    }

    #[test]
    fn add_increment_above_u64_is_badarg() {
        let c = new_counter(1);
        let two_pow_64 = num_bigint::BigInt::from(1u8) << 64u32;
        assert!(bif_counters_add_inner(c, int(1), Term::bigint_or_int(two_pow_64)).is_err());
    }

    #[test]
    fn put_out_of_signed_range_is_badarg() {
        let c = new_counter(1);
        // 2^63 is above signed max.
        let two_pow_63 = num_bigint::BigInt::from(1u8) << 63u32;
        assert!(
            bif_counters_put_inner(c.clone(), int(1), Term::bigint_or_int(two_pow_63)).is_err()
        );
        // -(2^63)-1 is below signed min.
        let below = -(num_bigint::BigInt::from(1u8) << 63u32) - num_bigint::BigInt::from(1u8);
        assert!(bif_counters_put_inner(c, int(1), Term::bigint_or_int(below)).is_err());
    }

    #[test]
    fn sub_decrement_negation_out_of_range_is_badarg() {
        // counters:sub(C,1,2^64-1) -> -Decr = -(2^64-1) < -2^63 -> badarg.
        let c = new_counter(1);
        assert!(bif_counters_sub_inner(c, int(1), u64_term(u64::MAX)).is_err());
    }

    #[test]
    fn sub_negative_decr_adds() {
        // counters:sub(C,1,-2^63) -> -Decr = 2^63 -> add bit pattern i64::MIN.
        let c = new_counter(1);
        bif_counters_put_inner(c.clone(), int(1), int(0)).unwrap();
        let neg_two_pow_63 = -(num_bigint::BigInt::from(1u8) << 63u32);
        bif_counters_sub_inner(c.clone(), int(1), Term::bigint_or_int(neg_two_pow_63)).unwrap();
        assert_eq!(get(&c, 1), int(i64::MIN));
    }

    #[test]
    fn out_of_bounds_index_is_badarg() {
        let c = new_counter(2);
        assert!(bif_counters_get_inner(c.clone(), int(0)).is_err());
        assert!(bif_counters_get_inner(c.clone(), int(3)).is_err());
        assert!(bif_counters_add_inner(c, int(0), int(1)).is_err());
    }

    #[test]
    fn info_atomics_backend_has_min_max() {
        let c = new_counter(3);
        let info = bif_counters_info_inner(c).unwrap();
        let ReprView::Map(pairs) = info.view() else {
            panic!("expected map");
        };
        let lookup = |k: &str| {
            let key = atom(k);
            pairs
                .iter()
                .find(|(kk, _)| kk == &key)
                .map(|(_, v)| v.clone())
        };
        assert_eq!(lookup("size"), Some(int(3)));
        assert_eq!(lookup("min"), Some(int(i64::MIN)));
        assert_eq!(lookup("max"), Some(int(i64::MAX)));
    }

    #[test]
    fn info_write_concurrency_backend_has_no_min_max() {
        let opts = Term::cons(atom("write_concurrency"), Term::nil());
        let c = bif_counters_new_inner(int(2), opts).unwrap();
        let info = bif_counters_info_inner(c).unwrap();
        let ReprView::Map(pairs) = info.view() else {
            panic!("expected map");
        };
        let lookup = |k: &str| {
            let key = atom(k);
            pairs
                .iter()
                .find(|(kk, _)| kk == &key)
                .map(|(_, v)| v.clone())
        };
        assert_eq!(lookup("size"), Some(int(2)));
        assert_eq!(lookup("min"), None);
        assert_eq!(lookup("max"), None);
    }
}
