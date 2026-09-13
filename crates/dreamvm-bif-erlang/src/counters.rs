//! `counters:` module BIFs.
//!
//! Phoenix LiveView's HEEx engine calls `counters:new/2`, `counters:get/2`,
//! and `counters:add/3` on every template-compile and diff pass
//! (`phoenix_live_view/engine.ex`). Without them no LiveView `render`
//! completes. This module implements the six local `counters` BIF operations.
//!
//! ## OTP semantics
//!
//! `counters` is a fixed-size array of 64-bit signed counters:
//!
//! - Counters are 64-bit signed integers, initialised to zero.
//! - `add` and `sub` wrap around at overflow or underflow (two's-complement
//!   modulo 2^64). `put` accepts only signed 64-bit values and stores the
//!   supplied value exactly.
//! - Indexes are one-based; a counter array of size N holds counters 1..N.
//! - `new(Size, Opts)` returns an opaque `counters_ref()`:
//!   `{atomics, reference()}` or `{write_concurrency, reference()}`.
//!   The valid `Opts` are `[atomics]` (default, also `[]`) or
//!   `[write_concurrency]`. Any other option shape raises `badarg` with
//!   `error_info` cause `badopt`. Options are validated before `Size`.
//! - A nonpositive or noninteger valid-option size raises `badarg`. A positive
//!   size beyond the supported allocation domain raises `system_limit`.
//!
//! ## DREAM representation
//!
//! OTP's two backends (`atomics` and `write_concurrency`) differ only in their
//! concurrency and read-consistency tradeoffs; the value semantics are
//! identical (a counters object is a counters object). DREAM backs both with a
//! single resource payload, `CountersResource`, holding a `Vec<AtomicI64>`.
//! The default heap stores it in `Repr::Resource`; the selected RegionSet heap
//! stores the same resource identity in its B5 resident-resource descriptor.
//!
//! The opaque return value follows OTP's local tag and reference-like contract:
//! `{atomics, Resource}` or `{write_concurrency, Resource}`. Erlang code can
//! pattern-match the tag and pass the ref between local processes. The inner
//! resource is opaque, so its physical descriptor is not part of the public
//! contract. Unlike OTP's reference, neither DREAM Resource representation can
//! yet be encoded by `term_to_binary/1`; that compatibility gap remains
//! explicit.
//!
//! Atomic cells prevent lost updates when the opaque counter reference is
//! shared by processes running on different physical schedulers or by host
//! threads. No `unsafe` here; the crate is
//! `unsafe_code = "deny"` and opens that only for the two audited FFI modules
//! (`zlib_deflate_ffi` and `wcwidth_ffi`), neither of which is this one.

use std::any::Any;
use std::collections::TryReserveError;
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};

#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_bif_traits::{
    BifArgAccessRejection, BifArgs, ExceptionSpec, NativeCall, NativeCallInstallRejection,
    NativeOutcome, TermIntegerSignMagnitude, TermRef,
};
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_error::Exception;
#[cfg(all(
    feature = "test-observability",
    not(feature = "term-heap-kernel-migration")
))]
use dreamvm_native_code::{NativeBoundaryEvent, record_native_boundary_event};
use dreamvm_term::{ErasedResource, ResourceRef};
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_term::{ReprView, Term};
use erly_symbols::Atom;

#[cfg(feature = "test-observability")]
thread_local! {
    static SELECTED_COUNTERS_TEST_OBSERVATION: std::cell::RefCell<([u64; 6], [u64; 6], u64, u64)> =
        const { std::cell::RefCell::new(([0; 6], [0; 6], 0, 0)) };
}

#[cfg(all(feature = "term-heap-kernel-migration", feature = "test-observability"))]
fn selected_test_row(function: &str, arity: u32) -> Option<usize> {
    match (function, arity) {
        ("new", 2) => Some(0),
        ("get", 2) => Some(1),
        ("add", 3) => Some(2),
        ("sub", 3) => Some(3),
        ("put", 3) => Some(4),
        ("info", 1) => Some(5),
        _ => None,
    }
}

#[cfg(all(feature = "term-heap-kernel-migration", feature = "test-observability"))]
pub(crate) fn record_selected_counters_cost(module: &str, function: &str, arity: u32) {
    if module != "counters" {
        return;
    }
    if let Some(row) = selected_test_row(function, arity) {
        SELECTED_COUNTERS_TEST_OBSERVATION.with(|observation| {
            observation.borrow_mut().0[row] += 1;
        });
    }
}

#[cfg(all(feature = "term-heap-kernel-migration", feature = "test-observability"))]
fn record_selected_counters_body(row: usize) {
    SELECTED_COUNTERS_TEST_OBSERVATION.with(|observation| {
        observation.borrow_mut().1[row] += 1;
    });
}

#[cfg(all(feature = "term-heap-kernel-migration", feature = "test-observability"))]
fn record_selected_counters_construction() {
    SELECTED_COUNTERS_TEST_OBSERVATION.with(|observation| {
        observation.borrow_mut().2 += 1;
    });
}

#[cfg(feature = "test-observability")]
fn record_selected_counters_retirement() {
    SELECTED_COUNTERS_TEST_OBSERVATION.with(|observation| {
        observation.borrow_mut().3 += 1;
    });
}

/// Take selected counters cost, body, resource-construction, and retirement
/// counts.
#[cfg(feature = "test-observability")]
#[doc(hidden)]
pub fn test_take_selected_counters_observation() -> ([u64; 6], [u64; 6], u64, u64) {
    SELECTED_COUNTERS_TEST_OBSERVATION.with(|observation| {
        std::mem::replace(&mut *observation.borrow_mut(), ([0; 6], [0; 6], 0, 0))
    })
}

/// Exercise exact fixed-`ok` admission against every selected counters mutator.
#[cfg(all(feature = "term-heap-kernel-migration", feature = "test-observability"))]
#[doc(hidden)]
pub fn test_selected_fixed_ok_mutation_admission() {
    selected_test_support::fixed_ok_admission_precedes_every_selected_counter_mutation();
}

// ---------------------------------------------------------------------------
// CountersResource: the backing array stored through DREAM Resource authority.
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

#[cfg(feature = "test-observability")]
impl Drop for CountersResource {
    fn drop(&mut self) {
        record_selected_counters_retirement();
    }
}

impl CountersResource {
    /// Allocate a zero-initialised counters array of `size` cells.
    fn try_new(size: usize, backend: Backend) -> Result<Arc<Self>, TryReserveError> {
        let mut cells = Vec::new();
        cells.try_reserve_exact(size)?;
        cells.resize_with(size, || AtomicI64::new(0));
        Ok(Arc::new(Self { backend, cells }))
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

    fn from_name(name: &str) -> Option<Self> {
        match name {
            "atomics" => Some(Self::Atomics),
            "write_concurrency" => Some(Self::WriteConcurrency),
            _ => None,
        }
    }

    fn ordering(self) -> Ordering {
        match self {
            Self::Atomics => Ordering::SeqCst,
            Self::WriteConcurrency => Ordering::Relaxed,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum IntegerSignMagnitude {
    Nonnegative(u64),
    Negative(u64),
    PositiveOverflow,
    NegativeOverflow,
    Float,
    NotInteger,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ArgumentRejection {
    Badarg,
    #[cfg(feature = "term-heap-kernel-migration")]
    Badarith,
    #[cfg(feature = "term-heap-kernel-migration")]
    BadOption,
    SystemLimit,
    #[cfg(feature = "term-heap-kernel-migration")]
    Invariant,
}

fn size_arg(value: IntegerSignMagnitude) -> Result<usize, ArgumentRejection> {
    match value {
        IntegerSignMagnitude::Nonnegative(0)
        | IntegerSignMagnitude::Negative(_)
        | IntegerSignMagnitude::NegativeOverflow
        | IntegerSignMagnitude::Float
        | IntegerSignMagnitude::NotInteger => Err(ArgumentRejection::Badarg),
        IntegerSignMagnitude::Nonnegative(value) => {
            usize::try_from(value).map_err(|_| ArgumentRejection::SystemLimit)
        }
        IntegerSignMagnitude::PositiveOverflow => Err(ArgumentRejection::SystemLimit),
    }
}

fn cell_index_arg(value: IntegerSignMagnitude, len: usize) -> Result<usize, ArgumentRejection> {
    let IntegerSignMagnitude::Nonnegative(value) = value else {
        return Err(ArgumentRejection::Badarg);
    };
    let value = usize::try_from(value).map_err(|_| ArgumentRejection::Badarg)?;
    let index = value.checked_sub(1).ok_or(ArgumentRejection::Badarg)?;
    (index < len)
        .then_some(index)
        .ok_or(ArgumentRejection::Badarg)
}

fn increment_arg(value: IntegerSignMagnitude) -> Result<i64, ArgumentRejection> {
    match value {
        IntegerSignMagnitude::Nonnegative(value) => Ok(value as i64),
        IntegerSignMagnitude::Negative(value) if value <= (1_u64 << 63) => {
            Ok(value.wrapping_neg() as i64)
        }
        IntegerSignMagnitude::Negative(_)
        | IntegerSignMagnitude::PositiveOverflow
        | IntegerSignMagnitude::NegativeOverflow
        | IntegerSignMagnitude::Float
        | IntegerSignMagnitude::NotInteger => Err(ArgumentRejection::Badarg),
    }
}

fn decrement_arg(value: IntegerSignMagnitude) -> Result<i64, ArgumentRejection> {
    match value {
        IntegerSignMagnitude::Nonnegative(value) if value <= (1_u64 << 63) => {
            Ok(value.wrapping_neg() as i64)
        }
        IntegerSignMagnitude::Negative(value) => Ok(value as i64),
        IntegerSignMagnitude::Nonnegative(_)
        | IntegerSignMagnitude::PositiveOverflow
        | IntegerSignMagnitude::NegativeOverflow
        | IntegerSignMagnitude::Float
        | IntegerSignMagnitude::NotInteger => Err(ArgumentRejection::Badarg),
    }
}

fn put_arg(value: IntegerSignMagnitude) -> Result<i64, ArgumentRejection> {
    match value {
        IntegerSignMagnitude::Nonnegative(value) if value <= i64::MAX as u64 => Ok(value as i64),
        IntegerSignMagnitude::Negative(value) if value <= (1_u64 << 63) => {
            Ok(value.wrapping_neg() as i64)
        }
        IntegerSignMagnitude::Nonnegative(_)
        | IntegerSignMagnitude::Negative(_)
        | IntegerSignMagnitude::PositiveOverflow
        | IntegerSignMagnitude::NegativeOverflow
        | IntegerSignMagnitude::Float
        | IntegerSignMagnitude::NotInteger => Err(ArgumentRejection::Badarg),
    }
}

/// Borrow the backing `CountersResource` for a counters-ref term and apply `f`.
///
/// This is the single downcast site. It validates the opaque ref shape, then
/// hands the backend tag and `&CountersResource` to `f`. The resource stays
/// alive for the duration of the call because `ref_term` retains the enclosing
/// Resource descriptor for the lexical borrow.
#[cfg(not(feature = "term-heap-kernel-migration"))]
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
        ReprView::Atom(a) => {
            Backend::from_name(a.atom().as_str()).ok_or_else(Exception::badarg_no_interner)?
        }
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
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn cell_index(index: &Term, len: usize) -> Result<usize, Exception> {
    cell_index_arg(default_integer(index), len).map_err(|_| Exception::badarg_no_interner())
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn default_integer(term: &Term) -> IntegerSignMagnitude {
    match term.view() {
        ReprView::Int(value) if value.is_negative() => {
            IntegerSignMagnitude::Negative(value.unsigned_abs())
        }
        ReprView::Int(value) => IntegerSignMagnitude::Nonnegative(value as u64),
        ReprView::BigInt(value) => match value.sign() {
            num_bigint::Sign::NoSign => IntegerSignMagnitude::Nonnegative(0),
            num_bigint::Sign::Plus => num_traits::ToPrimitive::to_u64(value).map_or(
                IntegerSignMagnitude::PositiveOverflow,
                IntegerSignMagnitude::Nonnegative,
            ),
            num_bigint::Sign::Minus => num_traits::ToPrimitive::to_u64(&(-value)).map_or(
                IntegerSignMagnitude::NegativeOverflow,
                IntegerSignMagnitude::Negative,
            ),
        },
        ReprView::Float(_) => IntegerSignMagnitude::Float,
        _ => IntegerSignMagnitude::NotInteger,
    }
}

/// Decode a *value* argument for `put/3`, returning the raw 64-bit pattern.
///
/// Counters are always signed: OTP `erts_internal_counters_put_3`
/// (`erl_bif_counters.c:222`) uses `term_to_Sint64`, so the value must fit
/// `-2^63 .. 2^63-1` or it is `badarg`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn value_arg(t: &Term) -> Result<i64, Exception> {
    put_arg(default_integer(t)).map_err(|_| Exception::badarg_no_interner())
}

/// Decode an *increment* argument for `add/3` / `sub/3`, returning the raw
/// 64-bit pattern to add.
///
/// OTP `get_incr` (`erl_bif_counters.c:162`) is `term_to_Sint64 ||
/// term_to_Uint64`: the increment may be any signed *or* unsigned 64-bit value
/// (`-2^63 .. 2^64-1`), applied as a two's-complement 64-bit add. So
/// `add(_, _, 2^64-1)` adds the bit pattern `-1`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn incr_arg(t: &Term) -> Result<i64, Exception> {
    increment_arg(default_integer(t)).map_err(|_| Exception::badarg_no_interner())
}

/// Decode a *decrement* argument for `sub/3`, returning the bit pattern of
/// `-Decr`.
///
/// OTP `counters:sub/3` computes `Incr = -Decr` with arbitrary precision, then
/// applies the `add` path's `get_incr` range (`-2^63 .. 2^64-1`). A `Decr` whose
/// negation falls outside that range is `badarg`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn decr_arg(t: &Term) -> Result<i64, Exception> {
    match default_integer(t) {
        IntegerSignMagnitude::NotInteger => Err(Exception::badarith_no_interner()),
        value => decrement_arg(value).map_err(|_| Exception::badarg_no_interner()),
    }
}

/// The `ok` result atom, from the process-wide cached-atom set.
///
/// `counters:add/3`, `sub/3`, and `put/3` all return `ok`, so on a
/// `counters:add` storm this is the hot path. Earlier implementations performed
/// a registry lookup or built a boxed atom for every return. The cached
/// immediate is a word copy with no lookup, allocation, or reference-count
/// update. See `dreamvm_term::cached_atom`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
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
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn atom(name: &str) -> Term {
    Term::atom(Atom::from_utf8(name.as_bytes()).expect("static atom"))
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn bad_option_exception() -> Exception {
    Exception::badarg_no_interner().with_top_frame_error_info(Term::map_from_pairs(vec![
        (atom("cause"), atom("badopt")),
        (atom("module"), atom("erl_erts_errors")),
    ]))
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn default_options(opts: &Term) -> Result<Backend, Exception> {
    match opts.view() {
        ReprView::Nil => Ok(Backend::Atomics),
        ReprView::Cons(head, tail) if matches!(tail.view(), ReprView::Nil) => match head.view() {
            ReprView::Atom(atom) => {
                Backend::from_name(atom.atom().as_str()).ok_or_else(bad_option_exception)
            }
            _ => Err(bad_option_exception()),
        },
        _ => Err(bad_option_exception()),
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_projection_rejection(
    rejection: dreamvm_term::RegionSetTermProjectionRejection,
) -> ArgumentRejection {
    match rejection {
        dreamvm_term::RegionSetTermProjectionRejection::Allocation => {
            ArgumentRejection::SystemLimit
        }
        _ => ArgumentRejection::Invariant,
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_access_rejection(rejection: BifArgAccessRejection) -> ArgumentRejection {
    match rejection {
        BifArgAccessRejection::Projection(rejection) => selected_projection_rejection(rejection),
        BifArgAccessRejection::OutOfRange { .. }
        | BifArgAccessRejection::Resident(_)
        | BifArgAccessRejection::BackendInvariant => ArgumentRejection::Invariant,
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_integer(
    args: BifArgs<'_>,
    index: usize,
) -> Result<IntegerSignMagnitude, ArgumentRejection> {
    let value = args
        .with_term_ref(index, |value| value.integer_sign_magnitude())
        .map_err(selected_access_rejection)?
        .map_err(selected_projection_rejection)?;
    Ok(match value {
        TermIntegerSignMagnitude::Nonnegative(value) => IntegerSignMagnitude::Nonnegative(value),
        TermIntegerSignMagnitude::Negative(value) => IntegerSignMagnitude::Negative(value),
        TermIntegerSignMagnitude::PositiveOverflow => IntegerSignMagnitude::PositiveOverflow,
        TermIntegerSignMagnitude::NegativeOverflow => IntegerSignMagnitude::NegativeOverflow,
        TermIntegerSignMagnitude::Float => IntegerSignMagnitude::Float,
        TermIntegerSignMagnitude::NotInteger => IntegerSignMagnitude::NotInteger,
    })
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_backend(term: TermRef<'_>) -> Result<Backend, ArgumentRejection> {
    let atom = term
        .as_atom()
        .map_err(selected_projection_rejection)?
        .ok_or(ArgumentRejection::Badarg)?;
    Backend::from_name(atom.as_str()).ok_or(ArgumentRejection::Badarg)
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_options(args: BifArgs<'_>) -> Result<Backend, ArgumentRejection> {
    args.with_term_ref(1, |options| {
        if options.is_nil() {
            return Ok(Backend::Atomics);
        }
        options
            .with_cons(|head, tail| {
                if !tail.is_nil() {
                    return Err(ArgumentRejection::BadOption);
                }
                selected_backend(head).map_err(|rejection| match rejection {
                    ArgumentRejection::Badarg => ArgumentRejection::BadOption,
                    rejection => rejection,
                })
            })
            .map_err(selected_projection_rejection)?
            .ok_or(ArgumentRejection::BadOption)?
    })
    .map_err(selected_access_rejection)?
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_resource<R>(
    term: TermRef<'_>,
    backend: Backend,
    read: impl for<'resource> FnOnce(&'resource CountersResource) -> Result<R, ArgumentRejection>,
) -> Result<R, ArgumentRejection> {
    term.with_resource(|resource| {
        if resource.type_name() != std::any::type_name::<CountersResource>() {
            return Err(ArgumentRejection::Badarg);
        }
        resource
            .with_downcast::<CountersResource, _>(|resource| {
                if resource.backend != backend {
                    return Err(ArgumentRejection::Badarg);
                }
                read(resource)
            })
            .unwrap_or(Err(ArgumentRejection::Badarg))
    })
    .map_err(selected_projection_rejection)?
    .ok_or(ArgumentRejection::Badarg)?
}

#[cfg(feature = "term-heap-kernel-migration")]
fn with_selected_counters<R>(
    args: BifArgs<'_>,
    read: impl for<'resource> FnOnce(
        Backend,
        &'resource CountersResource,
    ) -> Result<R, ArgumentRejection>,
) -> Result<R, ArgumentRejection> {
    args.with_term_ref(0, |reference| {
        if reference
            .tuple_arity()
            .map_err(selected_projection_rejection)?
            != Some(2)
        {
            return Err(ArgumentRejection::Badarg);
        }
        let backend = reference
            .with_tuple_element(0, selected_backend)
            .map_err(selected_projection_rejection)?
            .ok_or(ArgumentRejection::Badarg)??;
        reference
            .with_tuple_element(1, |resource| {
                selected_resource(resource, backend, |resource| read(backend, resource))
            })
            .map_err(selected_projection_rejection)?
            .ok_or(ArgumentRejection::Badarg)?
    })
    .map_err(selected_access_rejection)?
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_exception<'call>(
    call: &mut NativeCall<'call>,
    rejection: ArgumentRejection,
) -> NativeOutcome<'call> {
    let exception = match rejection {
        ArgumentRejection::Badarg => ExceptionSpec::Badarg,
        ArgumentRejection::Badarith => ExceptionSpec::Badarith,
        ArgumentRejection::BadOption => ExceptionSpec::BadOption,
        ArgumentRejection::SystemLimit => ExceptionSpec::SystemLimit,
        ArgumentRejection::Invariant => ExceptionSpec::RustPanic,
    };
    call.raise(exception)
        .expect("counters validation leaves the exception terminal available")
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_install_failure<'call>(
    call: &mut NativeCall<'call>,
    rejection: NativeCallInstallRejection,
) -> NativeOutcome<'call> {
    let exception = match rejection {
        NativeCallInstallRejection::Allocation
        | NativeCallInstallRejection::Build(
            dreamvm_term::RegionSetTermBuildRejection::Allocation,
        ) => ExceptionSpec::SystemLimit,
        NativeCallInstallRejection::ForeignCall
        | NativeCallInstallRejection::ArgumentOutOfRange
        | NativeCallInstallRejection::TerminalAlreadyInstalled
        | NativeCallInstallRejection::BackendInvariant
        | NativeCallInstallRejection::Build(_) => ExceptionSpec::RustPanic,
    };
    call.raise(exception)
        .expect("a rejected counters terminal leaves one exception terminal available")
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
/// Options are validated first. An unrecognized or malformed option shape
/// raises `error:badarg` with `#{cause => badopt, module => erl_erts_errors}`
/// in the top-frame `error_info`. With valid options, a nonpositive or
/// noninteger `Size` raises `error:badarg`; a positive size outside the
/// supported allocation domain, or a failed allocation, raises
/// `error:system_limit`.
///
/// OTP source: `erts/preloaded/src/counters.erl` `new/2`;
/// `erts/emulator/beam/erl_bif_counters.c` `erts_internal_counters_new_1`
/// (`cnt == 0 -> BADARG`).
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "counters", name = "new", arity = 2, cost = 1)]
pub fn bif_counters_new(size: Term, opts: Term) -> Result<Term, Exception> {
    // OTP's Erlang wrapper selects the backend clause before entering the
    // native size check, so malformed options win over an invalid size.
    let backend = default_options(&opts)?;
    let n = size_arg(default_integer(&size)).map_err(|rejection| match rejection {
        ArgumentRejection::SystemLimit => Exception::system_limit_no_interner(),
        ArgumentRejection::Badarg => Exception::badarg_no_interner(),
    })?;

    let resource = CountersResource::try_new(n, backend)
        .map_err(|_| Exception::system_limit_no_interner())?
        .into_resource_ref();
    Ok(Term::tuple(vec![
        atom(backend.tag()),
        Term::resource(resource),
    ]))
}

/// Selected lexical `counters:new/2` implementation.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "counters", name = "new", arity = 2, cost = 1)]
pub fn bif_counters_new_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    #[cfg(feature = "test-observability")]
    record_selected_counters_body(0);
    let backend = match selected_options(args) {
        Ok(backend) => backend,
        Err(rejection) => return selected_exception(call, rejection),
    };
    let size = match selected_integer(args, 0).and_then(size_arg) {
        Ok(size) => size,
        Err(rejection) => return selected_exception(call, rejection),
    };
    let resource = match CountersResource::try_new(size, backend) {
        Ok(resource) => resource.into_resource_ref(),
        Err(_) => return selected_exception(call, ArgumentRejection::SystemLimit),
    };
    #[cfg(feature = "test-observability")]
    record_selected_counters_construction();
    match call.return_built(args, &[], move |builder| {
        let tag = builder.atom(Atom::known(backend.tag()))?;
        let resource = builder.resource(resource)?;
        let reference = builder.tuple(&[tag, resource])?;
        builder.select(reference)
    }) {
        Ok(outcome) => outcome,
        Err(rejection) => selected_install_failure(call, rejection),
    }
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
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "counters", name = "get", arity = 2, cost = 1)]
pub fn bif_counters_get(ref_term: Term, index: Term) -> Result<Term, Exception> {
    with_counters(&ref_term, |backend, c| {
        let idx = cell_index(&index, c.cells.len())?;
        // OTP's atomics backend uses the ordered atomics read while the
        // write_concurrency backend uses its no-barrier read. The retained
        // backend selects SeqCst or Relaxed accordingly.
        let val = c.cells[idx].load(backend.ordering());
        Ok(Term::int(val))
    })
}

/// Selected lexical `counters:get/2` implementation.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "counters", name = "get", arity = 2, cost = 1)]
pub fn bif_counters_get_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    #[cfg(feature = "test-observability")]
    record_selected_counters_body(1);
    let index = match selected_integer(args, 1) {
        Ok(index) => index,
        Err(rejection) => return selected_exception(call, rejection),
    };
    let value = match with_selected_counters(args, |backend, counters| {
        let index = cell_index_arg(index, counters.cells.len())?;
        Ok(counters.cells[index].load(backend.ordering()))
    }) {
        Ok(value) => value,
        Err(rejection) => return selected_exception(call, rejection),
    };
    match call.return_built(args, &[], move |builder| {
        let value = builder.signed_integer(value)?;
        builder.select(value)
    }) {
        Ok(outcome) => outcome,
        Err(rejection) => selected_install_failure(call, rejection),
    }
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
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "counters", name = "add", arity = 3, cost = 1)]
pub fn bif_counters_add(ref_term: Term, index: Term, incr: Term) -> Result<Term, Exception> {
    counters_add_checked(&ref_term, &index, &incr)
}

/// Selected lexical `counters:add/3` implementation.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "counters", name = "add", arity = 3, cost = 1)]
pub fn bif_counters_add_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    #[cfg(feature = "test-observability")]
    record_selected_counters_body(2);
    let index = match selected_integer(args, 1) {
        Ok(index) => index,
        Err(rejection) => return selected_exception(call, rejection),
    };
    let delta = match selected_integer(args, 2).and_then(increment_arg) {
        Ok(delta) => delta,
        Err(rejection) => return selected_exception(call, rejection),
    };
    match with_selected_counters(args, |backend, counters| {
        let index = cell_index_arg(index, counters.cells.len())?;
        let outcome = call
            .return_prepared_atom(args, Atom::known("ok"))
            .map_err(|_| ArgumentRejection::Invariant)?;
        counters.cells[index].fetch_add(delta, backend.ordering());
        Ok(outcome)
    }) {
        Ok(outcome) => outcome,
        Err(rejection) => selected_exception(call, rejection),
    }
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
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub fn counters_add_checked(ref_term: &Term, index: &Term, incr: &Term) -> Result<Term, Exception> {
    with_counters(ref_term, |backend, c| {
        let idx = cell_index(index, c.cells.len())?;
        #[cfg(feature = "test-observability")]
        record_native_boundary_event(NativeBoundaryEvent::IndexValidation);
        let delta = incr_arg(incr)?;
        #[cfg(feature = "test-observability")]
        record_native_boundary_event(NativeBoundaryEvent::IncrementValidation);
        // fetch_add wraps on overflow (two's-complement), matching OTP's
        // `incr + read` truncated to 64 bits.
        //
        // The atomics backend uses SeqCst. OTP's write_concurrency `add` uses
        // relaxed `erts_atomic64_read_nob` plus `erts_atomic64_set_nob`
        // because each scheduler owns a private cache-line cell. No other
        // writer touches it, so a non-atomic read-then-write is safe there.
        // DREAM shares one cell across schedulers (one `AtomicI64` per
        // counter), so it must keep an atomic `fetch_add` to avoid lost
        // updates. Its Relaxed ordering matches OTP's `_nob`:
        // the RMW is still indivisible (no lost updates on any ordering) and
        // the differential suite's join barrier (all workers reply, THEN the
        // parent reads) establishes the happens-before the final `get` needs.
        // The per-scheduler sharding OTP uses is the deferred contention lever
        // (see the module perf note); on x86 this instruction is `LOCK XADD`
        // regardless of ordering, so the win here is on weakly-ordered ISAs.
        c.cells[idx].fetch_add(delta, backend.ordering());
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
/// `error:badarith` if `Decr` is nonnumeric. A floating-point or out-of-domain
/// numeric decrement, malformed `Ref`, or out-of-range `Ix` raises `badarg`.
///
/// OTP source: `counters.erl` `sub/3` -- `Incr = -Decr` then `add`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "counters", name = "sub", arity = 3, cost = 1)]
pub fn bif_counters_sub(ref_term: Term, index: Term, decr: Term) -> Result<Term, Exception> {
    // The Erlang wrapper evaluates unary minus before the native resource and
    // index checks. A nonnumeric decrement therefore raises badarith even
    // when the remaining arguments are malformed.
    let delta = decr_arg(&decr)?;
    with_counters(&ref_term, |backend, c| {
        let idx = cell_index(&index, c.cells.len())?;
        // Backend-qualified atomic fetch_add: see the `add` note.
        c.cells[idx].fetch_add(delta, backend.ordering());
        Ok(ok())
    })
}

/// Selected lexical `counters:sub/3` implementation.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "counters", name = "sub", arity = 3, cost = 1)]
pub fn bif_counters_sub_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    #[cfg(feature = "test-observability")]
    record_selected_counters_body(3);
    let decrement = match selected_integer(args, 2) {
        Ok(IntegerSignMagnitude::NotInteger) => {
            return selected_exception(call, ArgumentRejection::Badarith);
        }
        Ok(value) => value,
        Err(rejection) => return selected_exception(call, rejection),
    };
    let delta = match decrement_arg(decrement) {
        Ok(delta) => delta,
        Err(rejection) => return selected_exception(call, rejection),
    };
    let index = match selected_integer(args, 1) {
        Ok(index) => index,
        Err(rejection) => return selected_exception(call, rejection),
    };
    match with_selected_counters(args, |backend, counters| {
        let index = cell_index_arg(index, counters.cells.len())?;
        let outcome = call
            .return_prepared_atom(args, Atom::known("ok"))
            .map_err(|_| ArgumentRejection::Invariant)?;
        counters.cells[index].fetch_add(delta, backend.ordering());
        Ok(outcome)
    }) {
        Ok(outcome) => outcome,
        Err(rejection) => selected_exception(call, rejection),
    }
}

// ---------------------------------------------------------------------------
// counters:put/3
// ---------------------------------------------------------------------------

/// `counters:put(Ref, Ix, Value) -> ok`.
///
/// Writes `Value` to the counter at one-based index `Ix`.
///
/// `error:badarg` if `Ref` is not a counters ref, `Ix` is out of range, or
/// `Value` is not an integer in the signed 64-bit range.
///
/// OTP source: `counters.erl` `put/3`; `erl_bif_counters.c`
/// `erts_internal_counters_put_3`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "counters", name = "put", arity = 3, cost = 1)]
pub fn bif_counters_put(ref_term: Term, index: Term, value: Term) -> Result<Term, Exception> {
    with_counters(&ref_term, |backend, c| {
        let idx = cell_index(&index, c.cells.len())?;
        let val = value_arg(&value)?;
        // OTP uses an ordered atomics store for the atomics backend and
        // `erts_atomic64_set_nob` for write_concurrency after signed-i64
        // validation. `backend.ordering()` selects the matching order.
        c.cells[idx].store(val, backend.ordering());
        Ok(ok())
    })
}

/// Selected lexical `counters:put/3` implementation.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "counters", name = "put", arity = 3, cost = 1)]
pub fn bif_counters_put_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    #[cfg(feature = "test-observability")]
    record_selected_counters_body(4);
    let index = match selected_integer(args, 1) {
        Ok(index) => index,
        Err(rejection) => return selected_exception(call, rejection),
    };
    let value = match selected_integer(args, 2).and_then(put_arg) {
        Ok(value) => value,
        Err(rejection) => return selected_exception(call, rejection),
    };
    match with_selected_counters(args, |backend, counters| {
        let index = cell_index_arg(index, counters.cells.len())?;
        let outcome = call
            .return_prepared_atom(args, Atom::known("ok"))
            .map_err(|_| ArgumentRejection::Invariant)?;
        counters.cells[index].store(value, backend.ordering());
        Ok(outcome)
    }) {
        Ok(outcome) => outcome,
        Err(rejection) => selected_exception(call, rejection),
    }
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
#[cfg(not(feature = "term-heap-kernel-migration"))]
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

/// Selected lexical `counters:info/1` implementation.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "counters", name = "info", arity = 1, cost = 1)]
pub fn bif_counters_info_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    #[cfg(feature = "test-observability")]
    record_selected_counters_body(5);
    let (backend, size, memory) = match with_selected_counters(args, |backend, counters| {
        let size =
            i64::try_from(counters.cells.len()).map_err(|_| ArgumentRejection::SystemLimit)?;
        let memory = counters
            .cells
            .len()
            .checked_mul(std::mem::size_of::<AtomicI64>())
            .and_then(|bytes| i64::try_from(bytes).ok())
            .ok_or(ArgumentRejection::SystemLimit)?;
        Ok((backend, size, memory))
    }) {
        Ok(info) => info,
        Err(rejection) => return selected_exception(call, rejection),
    };
    match call.return_built(args, &[], move |builder| {
        let memory_value = builder.signed_integer(memory)?;
        let size_value = builder.signed_integer(size)?;
        let map = match backend {
            Backend::Atomics => {
                let max = builder.signed_integer(i64::MAX)?;
                let min = builder.signed_integer(i64::MIN)?;
                builder.ordered_atom_map(&[
                    (Atom::known("max"), max),
                    (Atom::known("memory"), memory_value),
                    (Atom::known("min"), min),
                    (Atom::known("size"), size_value),
                ])?
            }
            Backend::WriteConcurrency => builder.ordered_atom_map(&[
                (Atom::known("memory"), memory_value),
                (Atom::known("size"), size_value),
            ])?,
        };
        builder.select(map)
    }) {
        Ok(outcome) => outcome,
        Err(rejection) => selected_install_failure(call, rejection),
    }
}

#[cfg(all(test, not(feature = "term-heap-kernel-migration")))]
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

    fn reason_atom(exception: &Exception) -> Option<&str> {
        match exception.value.view() {
            ReprView::Atom(atom) => Some(atom.atom().as_str()),
            _ => None,
        }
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
    fn new_validates_options_before_size_and_retains_badopt_cause() {
        let bogus = atom("bogus");
        for size in [bogus.clone(), int(0)] {
            let error = bif_counters_new_inner(size, bogus.clone()).unwrap_err();
            assert_eq!(reason_atom(&error), Some("badarg"));
            assert_eq!(
                error.top_frame_error_info.as_deref(),
                Some(&Term::map_from_pairs(vec![
                    (atom("cause"), atom("badopt")),
                    (atom("module"), atom("erl_erts_errors")),
                ]))
            );
        }
        let valid_options = Term::cons(atom("atomics"), Term::nil());
        let error = bif_counters_new_inner(bogus, valid_options).unwrap_err();
        assert_eq!(reason_atom(&error), Some("badarg"));
        assert!(error.top_frame_error_info.is_none());
    }

    #[test]
    fn sub_negates_before_ref_and_index_and_distinguishes_float() {
        let bogus = atom("bogus");
        let error = bif_counters_sub_inner(bogus.clone(), int(0), atom("decr")).unwrap_err();
        assert_eq!(reason_atom(&error), Some("badarith"));

        let counter = new_counter(1);
        let error = bif_counters_sub_inner(counter, int(1), Term::float(1.5)).unwrap_err();
        assert_eq!(reason_atom(&error), Some("badarg"));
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

#[cfg(all(feature = "term-heap-kernel-migration", feature = "test-observability"))]
mod selected_test_support {
    use super::*;
    use dreamvm_bif_traits::{
        BifArgAccessRejection, NativeCallBackend, NativeCallBackendRejection, NativeCallBrand,
        RegionTermRefPairVisitor, RegionTermRefVisitor, TermScope, TermScopeBackend,
    };
    use dreamvm_term::{
        ExecutionWord, PreparedTermBuildPlan, RegionSetFragmentInstallVHeapBase, RegionSetOwner,
        RegionSetPinnedTerm, SchedulerTermLease, TermBuildRootMap, VmIdentityDomain,
        VmIdentityRuntimeOwner, atom_registry, execution_word_proof,
    };

    struct ResidentArgs {
        owner: RegionSetOwner,
        lease: SchedulerTermLease,
        words: Box<[ExecutionWord]>,
    }

    impl TermScopeBackend for ResidentArgs {
        fn argument_count(&self) -> usize {
            self.words.len()
        }

        fn with_argument(
            &self,
            index: usize,
            visitor: &mut dyn RegionTermRefVisitor,
        ) -> Result<(), BifArgAccessRejection> {
            let word = *self
                .words
                .get(index)
                .ok_or(BifArgAccessRejection::OutOfRange {
                    index,
                    len: self.words.len(),
                })?;
            self.owner
                .with_term_ref(&self.lease, word, |value| visitor.visit(value))
                .map_err(BifArgAccessRejection::Resident)
        }

        fn with_argument_pair(
            &self,
            left: usize,
            right: usize,
            visitor: &mut dyn RegionTermRefPairVisitor,
        ) -> Result<(), BifArgAccessRejection> {
            let left_word = *self
                .words
                .get(left)
                .ok_or(BifArgAccessRejection::OutOfRange {
                    index: left,
                    len: self.words.len(),
                })?;
            let right_word = *self
                .words
                .get(right)
                .ok_or(BifArgAccessRejection::OutOfRange {
                    index: right,
                    len: self.words.len(),
                })?;
            self.owner
                .with_term_ref(&self.lease, left_word, |left_value| {
                    self.owner
                        .with_term_ref(&self.lease, right_word, |right_value| {
                            visitor.visit(left_value, right_value)
                        })
                        .expect("the paired right argument remains resident")
                })
                .map_err(BifArgAccessRejection::Resident)
        }

        fn argument_structural_len(&self, index: usize) -> Result<u32, BifArgAccessRejection> {
            let word = *self
                .words
                .get(index)
                .ok_or(BifArgAccessRejection::OutOfRange {
                    index,
                    len: self.words.len(),
                })?;
            self.owner
                .with_term_ref(&self.lease, word, |value| {
                    value.bounded_structural_len(dreamvm_error::BIF_COST_LIST_CELL_LIMIT)
                })
                .map_err(BifArgAccessRejection::Resident)?
                .map_err(|_| BifArgAccessRejection::BackendInvariant)
        }
    }

    #[derive(Clone, Copy)]
    enum PreparedOk {
        Exact,
        Missing,
        Wrong,
        Denied,
    }

    struct RecordingTerminal {
        prepared: PreparedOk,
        returned: bool,
        exception: Option<ExceptionSpec>,
    }

    impl NativeCallBackend for RecordingTerminal {
        fn retain_pin(
            &mut self,
            _value: RegionSetPinnedTerm,
        ) -> Result<usize, NativeCallBackendRejection> {
            Err(NativeCallBackendRejection::Invariant)
        }

        fn install_return_argument(&mut self, _index: usize) -> bool {
            false
        }

        fn install_return_term(&mut self, _value: RegionSetPinnedTerm) -> bool {
            false
        }

        fn install_prepared_return_atom(&mut self, value: Atom) -> bool {
            let accepted = match self.prepared {
                PreparedOk::Exact => value == Atom::known("ok"),
                PreparedOk::Missing | PreparedOk::Denied => false,
                PreparedOk::Wrong => value == Atom::known("error"),
            };
            self.returned = accepted;
            accepted
        }

        fn install_return_build(
            &mut self,
            _arguments: &[usize],
            _pins: &[usize],
            _plan: PreparedTermBuildPlan,
        ) -> Result<(), NativeCallBackendRejection> {
            Err(NativeCallBackendRejection::Invariant)
        }

        fn install_exception(
            &mut self,
            exception: ExceptionSpec,
            _value: Option<RegionSetPinnedTerm>,
        ) -> bool {
            self.exception = Some(exception);
            true
        }
    }

    fn resident_mutation_args(value: i64) -> (ResidentArgs, Arc<CountersResource>) {
        let runtime = VmIdentityRuntimeOwner::new(VmIdentityDomain::new());
        let (_domain, lease) = runtime.claim_term_domain_owner().unwrap();
        let mut owner = RegionSetOwner::new_empty(&lease).unwrap();
        let counters = CountersResource::try_new(1, Backend::Atomics).unwrap();
        let resource = Arc::clone(&counters).into_resource_ref();
        let plan = PreparedTermBuildPlan::build(0, move |builder, roots| {
            assert!(roots.is_empty());
            let tag = builder.atom(Atom::known("atomics"))?;
            let resource = builder.resource(resource)?;
            let reference = builder.tuple(&[tag, resource])?;
            builder.select_result(reference)
        })
        .unwrap()
        .prepare_same_vm_process_term_build(
            |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
            TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([])).unwrap(),
        )
        .unwrap();
        let reference = owner
            .install_prepared_term_build(
                &lease,
                Box::new([]),
                RegionSetFragmentInstallVHeapBase::default(),
                plan,
            )
            .unwrap()
            .exported_root;
        let proof = execution_word_proof();
        let words = Box::new([
            reference,
            proof.small(1).unwrap(),
            proof.small(value).unwrap(),
        ]);
        (
            ResidentArgs {
                owner,
                lease,
                words,
            },
            counters,
        )
    }

    pub(super) fn fixed_ok_admission_precedes_every_selected_counter_mutation() {
        let bodies: [(
            for<'call> fn(&mut NativeCall<'call>, BifArgs<'call>) -> NativeOutcome<'call>,
            i64,
        ); 3] = [
            (bif_counters_add_selected_inner, 7),
            (bif_counters_sub_selected_inner, -7),
            (bif_counters_put_selected_inner, 7),
        ];

        for (body, expected) in bodies {
            for prepared in [
                PreparedOk::Missing,
                PreparedOk::Wrong,
                PreparedOk::Denied,
                PreparedOk::Exact,
            ] {
                let (resident, counters) = resident_mutation_args(7);
                let brand = NativeCallBrand::new();
                let scope = TermScope::from_backend(&brand, &resident);
                let args = BifArgs::from_scope(scope);
                let mut terminal = RecordingTerminal {
                    prepared,
                    returned: false,
                    exception: None,
                };
                let mut call = NativeCall::from_backend(&brand, &mut terminal);
                let _ = body(&mut call, args);

                if matches!(prepared, PreparedOk::Exact) {
                    assert!(terminal.returned);
                    assert!(terminal.exception.is_none());
                    assert_eq!(counters.cells[0].load(Ordering::SeqCst), expected);
                } else {
                    assert!(!terminal.returned);
                    assert_eq!(terminal.exception, Some(ExceptionSpec::RustPanic));
                    assert_eq!(counters.cells[0].load(Ordering::SeqCst), 0);
                }
            }
        }
    }
}
