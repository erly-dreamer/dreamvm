//! `counters:` module BIFs (v0.5 B4).
//!
//! Phoenix LiveView's HEEx engine calls `counters:new/2`, `counters:get/2`,
//! and `counters:add/3` on every template-compile / diff pass
//! (`phoenix_live_view/engine.ex`). Without them no LiveView `render`
//! completes. This module implements the full public `counters` surface.
//!
//! ## OTP semantics
//!
//! `counters` is a fixed-size array of 64-bit signed counters
//! (`erts/preloaded/src/counters.erl`,
//! `erts/emulator/beam/erl_bif_counters.c`):
//!
//! - Counters are 64-bit signed integers, initialised to zero.
//! - `add`/`sub`/`put` wrap around at overflow / underflow (two's-complement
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
//! concurrency / read-consistency tradeoffs; the *value* semantics are
//! identical (a counters object is a counters object). DREAM backs both with a
//! single representation: a `CountersResource` holding a `Vec<AtomicI64>`,
//! stored as a `Repr::Resource` term.
//!
//! The opaque return value matches OTP's observable shape exactly:
//! `{atomics, Resource}` or `{write_concurrency, Resource}`. Erlang code that
//! pattern-matches the tag, passes the ref between processes, or stores it in
//! ETS sees the same two-tuple OTP produces. The inner `reference()` is a
//! DREAM `Repr::Resource` rather than a magic ref -- an additive extension that
//! pure-BEAM code never inspects (the ref is opaque in OTP too).
//!
//! Atomics give correct behaviour under the future multi-scheduler (today DREAM
//! is single-scheduler, but `AtomicI64` costs nothing extra and keeps the
//! invariant honest). No `unsafe`: the crate is `#![forbid(unsafe_code)]`.

use std::any::Any;
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};

use dreamvm_error::Exception;
use dreamvm_term::{ErasedResource, ReprView, ResourceRef, Term};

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
    /// One atomic per logical counter. `cells.len()` is the array size.
    cells: Vec<AtomicI64>,
}

impl CountersResource {
    /// Allocate a zero-initialised counters array of `size` cells.
    fn new(size: usize) -> Arc<Self> {
        let mut cells = Vec::with_capacity(size);
        cells.resize_with(size, || AtomicI64::new(0));
        Arc::new(Self { cells })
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

/// The two OTP counters backends. They share value semantics; the tag only
/// affects `info/1`'s map shape (atomics exposes `min`/`max`, the
/// write_concurrency backend does not).
#[derive(Clone, Copy, PartialEq, Eq)]
enum Backend {
    Atomics,
    WriteConcurrency,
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
    let backend = match elems[0].view() {
        ReprView::Atom(a) => match a.atom().as_str() {
            "atomics" => Backend::Atomics,
            "write_concurrency" => Backend::WriteConcurrency,
            _ => return Err(Exception::badarg_no_interner()),
        },
        _ => return Err(Exception::badarg_no_interner()),
    };
    let ReprView::Resource(res) = elems[1].view() else {
        return Err(Exception::badarg_no_interner());
    };
    if res.type_name() != std::any::type_name::<CountersResource>() {
        return Err(Exception::badarg_no_interner());
    }
    let any_ref: &dyn Any = res.as_erased_any();
    let res_ref = any_ref
        .downcast_ref::<CountersResource>()
        .ok_or_else(Exception::badarg_no_interner)?;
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

/// Extract an `i64` increment / value, `badarg` on non-integer.
///
/// OTP accepts the full 64-bit signed range (`term_to_Sint64` /
/// `term_to_Uint64`). After the narrow-Term flip (ADR 0013) an `i64` outside
/// the `i61` immediate range is stored as a boxed `BigInt`, so accept any
/// bignum that fits `i64`; a bignum genuinely outside i64 range is rejected as
/// `badarg` (the wrap arithmetic is defined on i64).
fn int_arg(t: &Term) -> Result<i64, Exception> {
    match t.view() {
        ReprView::Int(n) => Ok(n),
        ReprView::BigInt(n) => {
            num_traits::ToPrimitive::to_i64(n).ok_or_else(Exception::badarg_no_interner)
        }
        _ => Err(Exception::badarg_no_interner()),
    }
}

/// Intern a fixed result atom (`atomics`, `ok`, `size`, `memory`, ...).
///
/// Atoms are globally interned in `erly-symbols`, so a throwaway table yields
/// the same canonical id as the same name anywhere else.
fn atom(name: &str) -> Term {
    let tmp = dreamvm_atom_table::AtomTable::default();
    Term::atom_indexed(tmp.intern(name).expect("static atom intern"))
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
    let tag = match opts.view() {
        ReprView::Nil => "atomics",
        ReprView::Cons(cell_h, cell_t) => {
            let (head, tail) = (cell_h, cell_t);
            // Must be a single-element proper list.
            if !matches!(tail.view(), ReprView::Nil) {
                return Err(Exception::badarg_no_interner());
            }
            match head.view() {
                ReprView::Atom(a) => match a.atom().as_str() {
                    "atomics" => "atomics",
                    "write_concurrency" => "write_concurrency",
                    _ => return Err(Exception::badarg_no_interner()),
                },
                _ => return Err(Exception::badarg_no_interner()),
            }
        }
        _ => return Err(Exception::badarg_no_interner()),
    };

    let resource = CountersResource::new(n).into_resource_ref();
    Ok(Term::tuple(vec![atom(tag), Term::resource(resource)]))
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
        let val = c.cells[idx].load(Ordering::SeqCst);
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
    with_counters(&ref_term, |_backend, c| {
        let idx = cell_index(&index, c.cells.len())?;
        let delta = int_arg(&incr)?;
        // fetch_add wraps on overflow (two's-complement), matching OTP's
        // `incr + read` truncated to 64 bits.
        c.cells[idx].fetch_add(delta, Ordering::SeqCst);
        Ok(atom("ok"))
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
        let delta = int_arg(&decr)?;
        // `add(Ref, Ix, -Decr)`. `wrapping_neg` handles i64::MIN so the negation
        // itself never panics; `fetch_add` then wraps like OTP's add of -Decr.
        c.cells[idx].fetch_add(delta.wrapping_neg(), Ordering::SeqCst);
        Ok(atom("ok"))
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
        let val = int_arg(&value)?;
        c.cells[idx].store(val, Ordering::SeqCst);
        Ok(atom("ok"))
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
