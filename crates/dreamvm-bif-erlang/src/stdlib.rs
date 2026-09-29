//! General-purpose `erlang:` BIFs needed by OTP stdlib modules.
//!
//! Covers list operations, map accessors, logical guards, exception raise,
//! and process-dictionary stubs. These are all used by gen_server, gen,
//! proc_lib, supervisor, gen_statem, and application.beam files.
//!
//! ## Process dictionary registrations
//!
//! All seven pdict BIFs (`erlang:get/{0,1}`, `put/2`, `erase/{0,1}`,
//! `get_keys/{0,1}`) appear in `BIF_REGISTRY` as registration stubs; the
//! interpreter serves the real calls against the live process. Default uses
//! `Term`-signature rows and its direct process intercepts. Selected uses
//! lexical `NativeCall`/`BifArgs` rows whose registered `BifRef`s route through
//! the resident holder. A reached body is a fail-closed dispatch invariant:
//! default raises `error:dream_pdict_misroute`, while selected installs its
//! typed `RustPanic` exception terminal. Full rationale lives on the pdict
//! section comment above `bif_get_0`.

use std::io::{self, Write};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};

use dreamvm_bif_traits::EnvOps;
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_bif_traits::{
    BifArgAccessRejection, BifArgs, ExceptionSpec, LexicalNodeContainer, NativeCall,
    NativeCallInstallRejection, NativePinned, TermIntegerSignMagnitude, TermRef, TermRefListItem,
    TermRefListVisit, TermRefWalkControl, TermRefWalkEdge, TermRefWalkEvent, TermRefWalkVisit,
};
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_error::{Class, ResumeContext, ResumeDisposition, ResumeFailure, ResumeRecipe};
use dreamvm_error::{
    Exception, NativeOutcome, YieldingBifContinuation, YieldingBifStep,
    extra_reductions::charge_extra_reductions,
};
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_error::{
    YieldingBifSeed, YieldingBifStart, YieldingListCell, YieldingResumeContext,
    YieldingResumeFailure, YieldingRootId, YieldingRootSeed,
};
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_process::{ProcessBifContext, process_bif::SelectedAtomInternRejection};
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_term::{
    LexicalTermClass, RegionSetTermBuildRejection, RegionSetTermProjectionRejection,
};
use dreamvm_term::{ReprOwned, ReprView, Term, format_float_scientific};
use erly_file_host_core::posix::io_error_to_posix;

/// OTP's `ERTS_MAX_TUPLE_SIZE` -- the largest arity any tuple may have.
///
/// OTP source: `erts/emulator/beam/erl_term.h:322-323`:
/// `MAX_ARITYVAL = ((1 << 24) - 1)` and `ERTS_MAX_TUPLE_SIZE = MAX_ARITYVAL`.
/// Every tuple-building BIF (`make_tuple/{2,3}`, `append_element/2`,
/// `insert_element/3`, `list_to_tuple/1`) checks the requested arity against
/// this bound and raises `badarg` when it is exceeded, rather than attempting
/// an enormous allocation. DREAM mirrors that cap.
const ERTS_MAX_TUPLE_SIZE: i64 = (1 << 24) - 1;

#[cfg(all(feature = "term-heap-kernel-migration", feature = "test-observability"))]
thread_local! {
    static TEST_SELECTED_MAP_SIZE_INVOCATIONS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Take the selected `map_size/1` body invocation count on this test thread.
#[cfg(all(feature = "term-heap-kernel-migration", feature = "test-observability"))]
#[doc(hidden)]
pub fn test_take_selected_map_size_invocations() -> usize {
    TEST_SELECTED_MAP_SIZE_INVOCATIONS.with(|invocations| invocations.replace(0))
}

#[cfg(test)]
struct TestReferenceProcess {
    domain: dreamvm_term::VmIdentityDomain,
}

#[cfg(test)]
impl dreamvm_bif_traits::BifProcess for TestReferenceProcess {
    type Ctx<'a> = ();

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn set_exception(&mut self, _exc: Exception) {}

    fn charge_reductions(&mut self, _cost: u32) {}

    fn apply_fun(
        &mut self,
        _fun_term: &Term,
        _args: &[Term],
        _ctx: Option<&mut Self::Ctx<'_>>,
    ) -> Result<Term, Exception> {
        Err(Exception::badarg_no_interner())
    }

    fn make_ref(&mut self, _ctx: &mut Self::Ctx<'_>) -> dreamvm_term::Ref {
        let words = dreamvm_term::ref_counter_words(dreamvm_term::next_ref_counter());
        self.domain
            .mint_ref(words)
            .expect("test reference id is valid")
    }

    fn make_magic_ref(&mut self, _ctx: &mut Self::Ctx<'_>) -> dreamvm_term::Ref {
        let words = dreamvm_term::magic_ref_counter_words(dreamvm_term::next_ref_counter());
        self.domain
            .mint_magic_ref(words)
            .expect("test magic-reference id is valid")
    }
}

#[cfg(test)]
pub(crate) fn with_test_reference_env<R>(f: impl FnOnce(&mut dyn EnvOps) -> R) -> R {
    let domain = dreamvm_term::VmIdentityDomain::new();
    let caller = domain.mint_pid(1, 0).expect("test caller pid is valid");
    let mut process = TestReferenceProcess { domain };
    let mut ctx = ();
    let mut env = dreamvm_bif_traits::Env::new_bif(&mut process, &mut ctx, caller);
    f(&mut env)
}

// ---------------------------------------------------------------------------
// Atom helpers
// ---------------------------------------------------------------------------

#[inline]
fn atom_undefined() -> Term {
    static UNDEF: OnceLock<erly_symbols::Atom> = OnceLock::new();
    let a = UNDEF
        .get_or_init(|| {
            erly_symbols::Atom::from_utf8(b"undefined").expect("undefined is valid atom")
        })
        .clone();
    Term::atom(a)
}

#[inline]
fn atom_true() -> Term {
    static TRUE: OnceLock<erly_symbols::Atom> = OnceLock::new();
    let a = TRUE
        .get_or_init(|| erly_symbols::Atom::from_utf8(b"true").expect("true is valid atom"))
        .clone();
    Term::atom(a)
}

#[inline]
fn atom_false() -> Term {
    static FALSE: OnceLock<erly_symbols::Atom> = OnceLock::new();
    let a = FALSE
        .get_or_init(|| erly_symbols::Atom::from_utf8(b"false").expect("false is valid atom"))
        .clone();
    Term::atom(a)
}

#[inline]
fn atom_ok() -> Term {
    static OK: OnceLock<erly_symbols::Atom> = OnceLock::new();
    let a = OK
        .get_or_init(|| erly_symbols::Atom::from_utf8(b"ok").expect("ok is valid atom"))
        .clone();
    Term::atom(a)
}

#[inline]
fn bool_term(b: bool) -> Term {
    if b { atom_true() } else { atom_false() }
}

// ---------------------------------------------------------------------------
// erlang:hd/1
// ---------------------------------------------------------------------------

/// `erlang:hd/1` -- return the head element of a list.
///
/// Raises `error:badarg` if the argument is not a non-empty list (cons cell).
///
/// OTP source: `erts/emulator/beam/bif.c` `hd_1`: reject when
/// `is_not_list(BIF_ARG_1)`, otherwise return `CAR(list_val(BIF_ARG_1))`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "erlang", name = "hd", arity = 1, cost = 1)]
pub fn bif_hd(list: Term) -> Result<Term, Exception> {
    match list.view() {
        ReprView::Cons(cell_h, _cell_t) => Ok(cell_h.clone()),
        _ => Err(Exception::badarg_no_interner()),
    }
}

/// Selected lexical `erlang:hd/1` implementation.
///
/// The cons projection lends the exact head under the argument owner, and the
/// destination-owned return terminal roots that child without adapting an
/// owning [`Term`]. The tail word is validated with the cons cell, but its
/// term class and value are unconstrained, matching OTP's acceptance of
/// improper lists.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "erlang", name = "hd", arity = 1, cost = 1)]
pub fn bif_hd_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let terminal = args.with_term_ref(0, |list| {
        list.with_cons(|head, _tail| call.return_term(head))
    });
    match terminal {
        Ok(Ok(Some(Ok(outcome)))) => outcome,
        Ok(Ok(Some(Err(failure)))) => selected_hd_install_failure(call, failure),
        Ok(Ok(None)) => selected_hd_exception(call, ExceptionSpec::Badarg),
        Ok(Err(RegionSetTermProjectionRejection::Allocation)) => {
            selected_hd_exception(call, ExceptionSpec::SystemLimit)
        }
        Ok(Err(
            RegionSetTermProjectionRejection::OwnerStorageMalformed
            | RegionSetTermProjectionRejection::TraversalControlMismatch
            | RegionSetTermProjectionRejection::TupleIndexOutOfBounds { .. },
        )) => selected_hd_exception(call, ExceptionSpec::RustPanic),
        Err(BifArgAccessRejection::Projection(RegionSetTermProjectionRejection::Allocation)) => {
            selected_hd_exception(call, ExceptionSpec::SystemLimit)
        }
        Err(
            BifArgAccessRejection::OutOfRange { .. }
            | BifArgAccessRejection::Resident(_)
            | BifArgAccessRejection::Projection(_)
            | BifArgAccessRejection::BackendInvariant,
        ) => selected_hd_exception(call, ExceptionSpec::RustPanic),
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_hd_install_failure<'call>(
    call: &mut NativeCall<'call>,
    failure: NativeCallInstallRejection,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let exception = match failure {
        NativeCallInstallRejection::Allocation
        | NativeCallInstallRejection::Build(
            RegionSetTermBuildRejection::Allocation | RegionSetTermBuildRejection::Capacity,
        ) => ExceptionSpec::SystemLimit,
        NativeCallInstallRejection::ForeignCall
        | NativeCallInstallRejection::ArgumentOutOfRange
        | NativeCallInstallRejection::TerminalAlreadyInstalled
        | NativeCallInstallRejection::BackendInvariant
        | NativeCallInstallRejection::Build(_) => ExceptionSpec::RustPanic,
    };
    selected_hd_exception(call, exception)
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_hd_exception<'call>(
    call: &mut NativeCall<'call>,
    exception: ExceptionSpec,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    call.raise(exception)
        .expect("a rejected hd terminal leaves the exception terminal available")
}

// ---------------------------------------------------------------------------
// erlang:tl/1
// ---------------------------------------------------------------------------

/// `erlang:tl/1` -- return the tail of a list.
///
/// Raises `error:badarg` if the argument is not a cons cell.
///
/// OTP source: `erts/emulator/beam/bif.c` `tl_1`: reject when
/// `is_not_list(BIF_ARG_1)`, otherwise return `CDR(list_val(BIF_ARG_1))`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "erlang", name = "tl", arity = 1, cost = 1)]
pub fn bif_tl(list: Term) -> Result<Term, Exception> {
    match list.view() {
        ReprView::Cons(_cell_h, cell_t) => Ok(cell_t.clone()),
        _ => Err(Exception::badarg_no_interner()),
    }
}

/// Selected lexical `erlang:tl/1` implementation.
///
/// The cons projection lends the exact tail under the argument owner, and the
/// destination-owned return terminal roots that child without adapting an
/// owning [`Term`]. The head word is validated with the cons cell, but its
/// term class and value are unconstrained. The returned tail is likewise not
/// required to be a list, matching OTP's acceptance of improper lists.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "erlang", name = "tl", arity = 1, cost = 1)]
pub fn bif_tl_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let terminal = args.with_term_ref(0, |list| {
        list.with_cons(|_head, tail| call.return_term(tail))
    });
    match terminal {
        Ok(Ok(Some(Ok(outcome)))) => outcome,
        Ok(Ok(Some(Err(failure)))) => selected_tl_install_failure(call, failure),
        Ok(Ok(None)) => selected_tl_exception(call, ExceptionSpec::Badarg),
        Ok(Err(RegionSetTermProjectionRejection::Allocation)) => {
            selected_tl_exception(call, ExceptionSpec::SystemLimit)
        }
        Ok(Err(
            RegionSetTermProjectionRejection::OwnerStorageMalformed
            | RegionSetTermProjectionRejection::TraversalControlMismatch
            | RegionSetTermProjectionRejection::TupleIndexOutOfBounds { .. },
        )) => selected_tl_exception(call, ExceptionSpec::RustPanic),
        Err(BifArgAccessRejection::Projection(RegionSetTermProjectionRejection::Allocation)) => {
            selected_tl_exception(call, ExceptionSpec::SystemLimit)
        }
        Err(
            BifArgAccessRejection::OutOfRange { .. }
            | BifArgAccessRejection::Resident(_)
            | BifArgAccessRejection::Projection(_)
            | BifArgAccessRejection::BackendInvariant,
        ) => selected_tl_exception(call, ExceptionSpec::RustPanic),
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_tl_install_failure<'call>(
    call: &mut NativeCall<'call>,
    failure: NativeCallInstallRejection,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let exception = match failure {
        NativeCallInstallRejection::Allocation
        | NativeCallInstallRejection::Build(
            RegionSetTermBuildRejection::Allocation | RegionSetTermBuildRejection::Capacity,
        ) => ExceptionSpec::SystemLimit,
        NativeCallInstallRejection::ForeignCall
        | NativeCallInstallRejection::ArgumentOutOfRange
        | NativeCallInstallRejection::TerminalAlreadyInstalled
        | NativeCallInstallRejection::BackendInvariant
        | NativeCallInstallRejection::Build(_) => ExceptionSpec::RustPanic,
    };
    selected_tl_exception(call, exception)
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_tl_exception<'call>(
    call: &mut NativeCall<'call>,
    exception: ExceptionSpec,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    call.raise(exception)
        .expect("a rejected tl terminal leaves the exception terminal available")
}

// ---------------------------------------------------------------------------
// erlang:length/1
// ---------------------------------------------------------------------------

/// `erlang:length/1` -- return the length of a proper list.
///
/// Raises `error:badarg` on improper lists or non-list arguments.
///
/// OTP source: `erl_bif_guard.c` `length_1` / `erlang_length_trap` /
/// `erts_trapping_length_1`, plus the `i_length_setup` + `i_length` pair in
/// `emu/bif_instrs.tab`. `length/1` is the one guard BIF that is not
/// constant-time, so OTP slices it: each activation walks at most
/// `ERTS_BIF_REDS_LEFT(p) * 16` cons cells, then reschedules with the
/// unvisited remainder. It charges `(cells walked) / 16` on completion --
/// ~1 reduction per 16 elements.
///
/// The three values OTP keeps live across a slice (`reg[live+0]` the
/// remainder, `reg[live+1]` the count, `reg[live+2]` the original list, "only
/// used if an error is generated") are exactly this continuation's state. A
/// long list therefore no longer occupies a scheduler thread for an unbounded
/// stretch: it yields at slice boundaries and other processes run in between.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(
    module = "erlang",
    name = "length",
    arity = 1,
    cost = 0,
    charge_owner = "continuation"
)]
pub fn bif_length(list: Term) -> Result<NativeOutcome, Exception> {
    Ok(start_length(list))
}

/// Selected lexical `erlang:length/1` admission.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(
    module = "erlang",
    name = "length",
    arity = 1,
    cost = 0,
    charge_owner = "continuation"
)]
pub fn bif_length_selected<'call>(
    _call: &mut NativeCall<'call>,
    _args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    dreamvm_bif_traits::NativeOutcome::YieldingBifStart(start_length())
}

/// OTP's cells-per-reduction rate for `length/1`
/// (`max_iter = ERTS_BIF_REDS_LEFT(p) * 16`).
const LENGTH_CELLS_PER_REDUCTION: i64 = 16;
/// Reductions one slice may consume. OTP sizes each activation from the
/// process's *remaining* budget; a continuation cannot see `fcalls`, so DREAM
/// uses the full slot budget, matching the other list-walking continuations.
const LENGTH_REDUCTIONS_PER_SLICE: i64 = 4_000;
/// Cons cells one slice may visit.
const LENGTH_CELLS_PER_SLICE: i64 = LENGTH_CELLS_PER_REDUCTION * LENGTH_REDUCTIONS_PER_SLICE;

/// Intern one of the fixed atoms in `length/1`'s synthesised error frame.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn length_frame_atom(name: &str) -> Term {
    Term::atom(erly_symbols::Atom::from_utf8(name.as_bytes()).expect("valid atom"))
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn start_length(list: Term) -> NativeOutcome {
    let mut continuation = Box::new(LengthContinuation {
        original: list.clone(),
        cursor: list,
        count: 0,
    });
    match continuation.resume() {
        YieldingBifStep::Yielded { reductions } => {
            charge_extra_reductions(reductions);
            NativeOutcome::Yielding(continuation)
        }
        YieldingBifStep::Complete { result, reductions } => {
            charge_extra_reductions(reductions);
            match result {
                Ok(value) => NativeOutcome::Return(value),
                Err(exception) => NativeOutcome::Except(exception),
            }
        }
    }
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
struct LengthContinuation {
    /// The BIF's original argument (OTP's `reg[live+2]`). Retained only so an
    /// improper-list fault can name it in the top stack frame; the walk never
    /// reads it.
    original: Term,
    /// The unvisited remainder of the cons spine (OTP's `reg[live+0]`).
    cursor: Term,
    /// Cells visited so far (OTP's `reg[live+1]`).
    count: i64,
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
impl LengthContinuation {
    /// Reductions this slice owes, given the running total already charged.
    ///
    /// Charging `count / 16` cumulatively (rather than rounding each slice up)
    /// keeps the total for a list of length N at exactly `N / 16` however many
    /// slices it took -- the same figure the pre-slicing dispatch charged in
    /// one lump.
    fn reductions_since(&self, already_charged: i64) -> u32 {
        (self.count / LENGTH_CELLS_PER_REDUCTION - already_charged)
            .try_into()
            .expect("one length slice is bounded to LENGTH_REDUCTIONS_PER_SLICE")
    }

    /// `error:badarg` carrying OTP's `{erlang, length, [OriginalList]}` top
    /// frame.
    ///
    /// The interpreter stamps that frame for a BIF that faults synchronously,
    /// but it has no argument list once a continuation faults slices later, so
    /// the continuation supplies the frame itself. `inject_erlang_bif_fault`
    /// leaves an exception that already carries one untouched, so a fault in
    /// the first slice reaches exactly the same shape by either route.
    fn improper_list_badarg(&self) -> Exception {
        Exception::badarg_no_interner()
            .with_synthetic_top_frame(
                length_frame_atom("erlang"),
                length_frame_atom("length"),
                Term::cons(self.original.clone(), Term::nil()),
            )
            .with_top_frame_error_info(Term::map_from_pairs(vec![(
                length_frame_atom("module"),
                length_frame_atom("erl_erts_errors"),
            )]))
    }
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
impl YieldingBifContinuation for LengthContinuation {
    fn resume(&mut self) -> YieldingBifStep {
        // OTP's `while (is_list(list) && max_iter != 0) { list = CDR(...); }`
        // followed by the three-way classification of what the walk stopped on.
        // Classifying AFTER the loop is what makes a list of exactly one
        // slice's length complete in that slice rather than yielding once more
        // to discover its `[]`.
        let already_charged = self.count / LENGTH_CELLS_PER_REDUCTION;
        let mut max_iter = LENGTH_CELLS_PER_SLICE;
        while max_iter > 0 {
            let current = std::mem::replace(&mut self.cursor, Term::nil());
            match current.into_repr_owned() {
                ReprOwned::Cons(_cell_h, cell_t) => {
                    self.cursor = cell_t;
                    self.count += 1;
                    max_iter -= 1;
                }
                other => {
                    self.cursor = Term::from_repr_owned(other);
                    break;
                }
            }
        }
        let reductions = self.reductions_since(already_charged);
        match self.cursor.view() {
            // Still a list: the iteration budget ran out, not the input.
            ReprView::Cons(_, _) => YieldingBifStep::Yielded { reductions },
            ReprView::Nil => YieldingBifStep::Complete {
                result: Ok(Term::from(self.count)),
                reductions,
            },
            _ => YieldingBifStep::Complete {
                result: Err(self.improper_list_badarg()),
                reductions,
            },
        }
    }

    fn term_roots_mut(&mut self) -> Box<dyn Iterator<Item = &mut Term> + '_> {
        Box::new([&mut self.original, &mut self.cursor].into_iter())
    }

    fn term_root_count(&self) -> usize {
        2
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn start_length() -> YieldingBifStart {
    YieldingBifStart::new(LengthSeed)
}

#[cfg(feature = "term-heap-kernel-migration")]
struct LengthSeed;

#[cfg(feature = "term-heap-kernel-migration")]
impl YieldingBifSeed for LengthSeed {
    fn root_seed_count(&self) -> usize {
        2
    }

    fn root_seed(&self, index: usize) -> Option<YieldingRootSeed> {
        [YieldingRootSeed::Argument(0), YieldingRootSeed::Argument(0)]
            .get(index)
            .copied()
    }

    fn bind(
        self: Box<Self>,
        roots: &[YieldingRootId],
        map_snapshots: &[dreamvm_error::YieldingMapSnapshotId],
    ) -> Result<Box<dyn YieldingBifContinuation>, YieldingResumeFailure> {
        let [original, cursor] = roots else {
            return Err(YieldingResumeFailure::InvalidRoot);
        };
        if !map_snapshots.is_empty() {
            return Err(YieldingResumeFailure::InvalidRoot);
        }
        Ok(Box::new(LengthContinuation {
            original: *original,
            cursor: *cursor,
            count: 0,
        }))
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
struct LengthContinuation {
    original: YieldingRootId,
    cursor: YieldingRootId,
    count: i64,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl LengthContinuation {
    fn reductions_since(&self, already_charged: i64) -> u32 {
        (self.count / LENGTH_CELLS_PER_REDUCTION - already_charged)
            .try_into()
            .expect("one length slice is bounded")
    }

    fn complete(
        &self,
        context: &mut YieldingResumeContext<'_>,
        reductions: u32,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        context.return_term(&[], |builder, roots| {
            debug_assert!(roots.is_empty());
            let length = builder.signed_integer(self.count)?;
            builder.select_result(length)
        })?;
        Ok(YieldingBifStep::Complete { reductions })
    }

    fn improper(
        &self,
        context: &mut YieldingResumeContext<'_>,
        reductions: u32,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        context.raise_length_badarg(self.original)?;
        Ok(YieldingBifStep::Complete { reductions })
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
impl YieldingBifContinuation for LengthContinuation {
    fn resume(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        let already_charged = self.count / LENGTH_CELLS_PER_REDUCTION;
        let mut visited = 0_i64;
        while visited < LENGTH_CELLS_PER_SLICE {
            match context.pop_list_root(self.cursor)? {
                YieldingListCell::Cons { head } => {
                    context.release_root(head)?;
                    self.count += 1;
                    visited += 1;
                }
                YieldingListCell::Nil => {
                    let reductions = self.reductions_since(already_charged);
                    return self.complete(context, reductions);
                }
                YieldingListCell::Improper => {
                    let reductions = self.reductions_since(already_charged);
                    return self.improper(context, reductions);
                }
            }
        }

        let reductions = self.reductions_since(already_charged);
        let probe = context.retain_root(self.cursor)?;
        match context.pop_list_root(probe)? {
            YieldingListCell::Cons { head } => {
                context.release_root(head)?;
                context.release_root(probe)?;
                Ok(YieldingBifStep::Yielded { reductions })
            }
            YieldingListCell::Nil => {
                context.release_root(probe)?;
                self.complete(context, reductions)
            }
            YieldingListCell::Improper => {
                context.release_root(probe)?;
                self.improper(context, reductions)
            }
        }
    }
}

// ---------------------------------------------------------------------------
// erlang:element/2
// ---------------------------------------------------------------------------

/// `erlang:element/2` -- return the N-th element of a tuple (1-indexed).
///
/// Raises `error:badarg` if N is out of range or the second arg is not a tuple.
///
/// OTP source: `bif.c` `element_2`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "erlang", name = "element", arity = 2, cost = 1)]
pub fn bif_element(index: Term, tuple: Term) -> Result<Term, Exception> {
    let n = match index.view() {
        ReprView::Int(n) => n,
        _ => return Err(Exception::badarg_no_interner()),
    };
    if n < 1 {
        return Err(Exception::badarg_no_interner());
    }
    match tuple.view() {
        ReprView::Tuple(elems) => {
            let idx = (n - 1) as usize;
            elems
                .get(idx)
                .cloned()
                .ok_or_else(Exception::badarg_no_interner)
        }
        _ => Err(Exception::badarg_no_interner()),
    }
}

/// Selected lexical `erlang:element/2` implementation.
///
/// OTP validates the one-based index as a positive small integer before it
/// inspects the tuple. The selected provider preserves that order, lends the
/// requested child under the tuple projection borrow, and hands its exact
/// owner-qualified pin to the destination-owned return terminal.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "erlang", name = "element", arity = 2, cost = 1)]
pub fn bif_element_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let index = match args.with_term_ref(0, |index| index.as_small()) {
        Ok(Some(index)) if index >= 1 => match usize::try_from(index - 1) {
            Ok(index) => index,
            Err(_) => return selected_element_exception(call, ExceptionSpec::Badarg),
        },
        Ok(Some(_) | None) => return selected_element_exception(call, ExceptionSpec::Badarg),
        Err(BifArgAccessRejection::Projection(RegionSetTermProjectionRejection::Allocation)) => {
            return selected_element_exception(call, ExceptionSpec::SystemLimit);
        }
        Err(
            BifArgAccessRejection::OutOfRange { .. }
            | BifArgAccessRejection::Resident(_)
            | BifArgAccessRejection::Projection(_)
            | BifArgAccessRejection::BackendInvariant,
        ) => return selected_element_exception(call, ExceptionSpec::RustPanic),
    };

    let terminal = args.with_term_ref(1, |tuple| {
        tuple.with_tuple_element(index, |child| call.return_term(child))
    });
    match terminal {
        Ok(Ok(Some(Ok(outcome)))) => outcome,
        Ok(Ok(Some(Err(failure)))) => selected_element_install_failure(call, failure),
        Ok(Ok(None)) | Ok(Err(RegionSetTermProjectionRejection::TupleIndexOutOfBounds { .. })) => {
            selected_element_exception(call, ExceptionSpec::Badarg)
        }
        Ok(Err(RegionSetTermProjectionRejection::Allocation)) => {
            selected_element_exception(call, ExceptionSpec::SystemLimit)
        }
        Ok(Err(
            RegionSetTermProjectionRejection::OwnerStorageMalformed
            | RegionSetTermProjectionRejection::TraversalControlMismatch,
        )) => selected_element_exception(call, ExceptionSpec::RustPanic),
        Err(BifArgAccessRejection::Projection(RegionSetTermProjectionRejection::Allocation)) => {
            selected_element_exception(call, ExceptionSpec::SystemLimit)
        }
        Err(
            BifArgAccessRejection::OutOfRange { .. }
            | BifArgAccessRejection::Resident(_)
            | BifArgAccessRejection::Projection(_)
            | BifArgAccessRejection::BackendInvariant,
        ) => selected_element_exception(call, ExceptionSpec::RustPanic),
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_element_install_failure<'call>(
    call: &mut NativeCall<'call>,
    failure: NativeCallInstallRejection,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let exception = match failure {
        NativeCallInstallRejection::Allocation
        | NativeCallInstallRejection::Build(
            RegionSetTermBuildRejection::Allocation | RegionSetTermBuildRejection::Capacity,
        ) => ExceptionSpec::SystemLimit,
        NativeCallInstallRejection::ForeignCall
        | NativeCallInstallRejection::ArgumentOutOfRange
        | NativeCallInstallRejection::TerminalAlreadyInstalled
        | NativeCallInstallRejection::BackendInvariant
        | NativeCallInstallRejection::Build(_) => ExceptionSpec::RustPanic,
    };
    selected_element_exception(call, exception)
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_element_exception<'call>(
    call: &mut NativeCall<'call>,
    exception: ExceptionSpec,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    call.raise(exception)
        .expect("a rejected element terminal leaves the exception terminal available")
}

// ---------------------------------------------------------------------------
// erlang:tuple_size/1
// ---------------------------------------------------------------------------

/// `erlang:tuple_size/1` -- return the number of elements in a tuple.
///
/// Raises `error:badarg` on non-tuple arguments.
///
/// OTP source: `erts/emulator/beam/bif.c` `tuple_size_1`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "erlang", name = "tuple_size", arity = 1, cost = 1)]
pub fn bif_tuple_size(tuple: Term) -> Result<Term, Exception> {
    match tuple.view() {
        ReprView::Tuple(elems) => Ok(Term::from(elems.len() as i64)),
        _ => Err(Exception::badarg_no_interner()),
    }
}

/// Selected lexical `erlang:tuple_size/1` implementation.
///
/// The tuple projection reads only the resident tuple header and returns its
/// arity through the rootless small-integer terminal. Non-tuples retain the
/// ordinary `badarg` behavior of the fixed `Bif1` instruction.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "erlang", name = "tuple_size", arity = 1, cost = 1)]
pub fn bif_tuple_size_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let terminal = args.with_term_ref(0, |tuple| match tuple.tuple_arity() {
        Ok(Some(arity)) => match i64::try_from(arity) {
            Ok(arity) => call.return_small(args, arity),
            Err(_) => call.raise(ExceptionSpec::RustPanic),
        },
        Ok(None) => call.raise(ExceptionSpec::Badarg),
        Err(RegionSetTermProjectionRejection::Allocation) => call.raise(ExceptionSpec::SystemLimit),
        Err(
            RegionSetTermProjectionRejection::OwnerStorageMalformed
            | RegionSetTermProjectionRejection::TupleIndexOutOfBounds { .. }
            | RegionSetTermProjectionRejection::TraversalControlMismatch,
        ) => call.raise(ExceptionSpec::RustPanic),
    });
    match terminal {
        Ok(Ok(outcome)) => outcome,
        Ok(Err(failure)) => selected_tuple_size_install_failure(call, failure),
        Err(BifArgAccessRejection::Projection(RegionSetTermProjectionRejection::Allocation)) => {
            selected_tuple_size_exception(call, ExceptionSpec::SystemLimit)
        }
        Err(
            BifArgAccessRejection::OutOfRange { .. }
            | BifArgAccessRejection::Resident(_)
            | BifArgAccessRejection::Projection(_)
            | BifArgAccessRejection::BackendInvariant,
        ) => selected_tuple_size_exception(call, ExceptionSpec::RustPanic),
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_tuple_size_install_failure<'call>(
    call: &mut NativeCall<'call>,
    failure: NativeCallInstallRejection,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let exception = match failure {
        NativeCallInstallRejection::Allocation
        | NativeCallInstallRejection::Build(
            RegionSetTermBuildRejection::Allocation | RegionSetTermBuildRejection::Capacity,
        ) => ExceptionSpec::SystemLimit,
        NativeCallInstallRejection::ForeignCall
        | NativeCallInstallRejection::ArgumentOutOfRange
        | NativeCallInstallRejection::TerminalAlreadyInstalled
        | NativeCallInstallRejection::BackendInvariant
        | NativeCallInstallRejection::Build(_) => ExceptionSpec::RustPanic,
    };
    selected_tuple_size_exception(call, exception)
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_tuple_size_exception<'call>(
    call: &mut NativeCall<'call>,
    exception: ExceptionSpec,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    call.raise(exception)
        .expect("a rejected tuple_size terminal leaves the exception terminal available")
}

// ---------------------------------------------------------------------------
// erlang:delete_element/2
// ---------------------------------------------------------------------------

/// `erlang:delete_element/2` -- return a new tuple with the Nth element removed.
///
/// `N` is 1-indexed.  Raises `error:badarg` if:
///   - `N` is not a positive integer,
///   - `N` > `tuple_size(Tuple)`, or
///   - the second argument is not a tuple.
///
/// OTP source: `bif.c` `delete_element_2` (line 3134).
/// Deleting the only element returns the empty tuple `{}`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "erlang", name = "delete_element", arity = 2, cost = 1)]
pub fn bif_delete_element(index: Term, tuple: Term) -> Result<Term, Exception> {
    let n = match index.view() {
        ReprView::Int(n) => n,
        _ => return Err(Exception::badarg_no_interner()),
    };
    match tuple.view() {
        ReprView::Tuple(elems) => {
            let arity = elems.len() as i64;
            if n < 1 || n > arity {
                return Err(Exception::badarg_no_interner());
            }
            let idx = (n - 1) as usize;
            let mut new_elems = elems.to_vec();
            new_elems.remove(idx);
            Ok(Term::tuple(new_elems))
        }
        _ => Err(Exception::badarg_no_interner()),
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
enum SelectedDeleteElementRejection {
    SystemLimit,
    Install(NativeCallInstallRejection),
    Invariant,
}

/// Retain every field except the one-based selected index, then build one
/// destination tuple. OTP accepts only a small index within a nonempty tuple.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "erlang", name = "delete_element", arity = 2, cost = 1)]
pub fn bif_delete_element_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let arity = match args.with_term_ref(1, |tuple| tuple.tuple_arity()) {
        Ok(Ok(Some(arity))) => arity,
        Ok(Ok(None)) => return selected_delete_element_exception(call, ExceptionSpec::Badarg),
        Ok(Err(RegionSetTermProjectionRejection::Allocation))
        | Err(BifArgAccessRejection::Projection(RegionSetTermProjectionRejection::Allocation)) => {
            return selected_delete_element_exception(call, ExceptionSpec::SystemLimit);
        }
        Ok(Err(_)) | Err(_) => {
            return selected_delete_element_exception(call, ExceptionSpec::RustPanic);
        }
    };
    let index = match args.with_term_ref(0, |index| index.as_small()) {
        Ok(Some(index)) if index >= 1 => match usize::try_from(index - 1) {
            Ok(index) => index,
            Err(_) => return selected_delete_element_exception(call, ExceptionSpec::Badarg),
        },
        Ok(Some(_) | None) => {
            return selected_delete_element_exception(call, ExceptionSpec::Badarg);
        }
        Err(BifArgAccessRejection::Projection(RegionSetTermProjectionRejection::Allocation)) => {
            return selected_delete_element_exception(call, ExceptionSpec::SystemLimit);
        }
        Err(_) => return selected_delete_element_exception(call, ExceptionSpec::RustPanic),
    };
    if index >= arity {
        return selected_delete_element_exception(call, ExceptionSpec::Badarg);
    }

    let pins = args.with_term_ref(1, |tuple| {
        let mut pins = Vec::new();
        pins.try_reserve_exact(arity - 1)
            .map_err(|_| SelectedDeleteElementRejection::SystemLimit)?;
        for ordinal in 0..arity {
            if ordinal == index {
                continue;
            }
            match tuple.with_tuple_element(ordinal, |child| call.pin(child)) {
                Ok(Some(Ok(pin))) => pins.push(pin),
                Ok(Some(Err(failure))) => {
                    return Err(SelectedDeleteElementRejection::Install(failure));
                }
                Err(RegionSetTermProjectionRejection::Allocation) => {
                    return Err(SelectedDeleteElementRejection::SystemLimit);
                }
                Ok(None) | Err(_) => return Err(SelectedDeleteElementRejection::Invariant),
            }
        }
        Ok(pins)
    });
    let pins = match pins {
        Ok(Ok(pins)) => pins,
        Ok(Err(SelectedDeleteElementRejection::SystemLimit))
        | Err(BifArgAccessRejection::Projection(RegionSetTermProjectionRejection::Allocation)) => {
            return selected_delete_element_exception(call, ExceptionSpec::SystemLimit);
        }
        Ok(Err(SelectedDeleteElementRejection::Install(failure))) => {
            return selected_delete_element_install_failure(call, failure);
        }
        Ok(Err(SelectedDeleteElementRejection::Invariant)) | Err(_) => {
            return selected_delete_element_exception(call, ExceptionSpec::RustPanic);
        }
    };

    let outcome = call.return_built_with_pins(args, &[], &pins, |builder| {
        let mut fields = Vec::new();
        fields
            .try_reserve_exact(pins.len())
            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
        for ordinal in 0..pins.len() {
            fields.push(builder.pinned(ordinal)?);
        }
        let tuple = builder.tuple(&fields)?;
        builder.select(tuple)
    });
    match outcome {
        Ok(outcome) => outcome,
        Err(failure) => selected_delete_element_install_failure(call, failure),
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_delete_element_install_failure<'call>(
    call: &mut NativeCall<'call>,
    failure: NativeCallInstallRejection,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let exception = match failure {
        NativeCallInstallRejection::Allocation
        | NativeCallInstallRejection::Build(
            RegionSetTermBuildRejection::Allocation | RegionSetTermBuildRejection::Capacity,
        ) => ExceptionSpec::SystemLimit,
        NativeCallInstallRejection::ForeignCall
        | NativeCallInstallRejection::ArgumentOutOfRange
        | NativeCallInstallRejection::TerminalAlreadyInstalled
        | NativeCallInstallRejection::BackendInvariant
        | NativeCallInstallRejection::Build(_) => ExceptionSpec::RustPanic,
    };
    selected_delete_element_exception(call, exception)
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_delete_element_exception<'call>(
    call: &mut NativeCall<'call>,
    exception: ExceptionSpec,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    call.raise(exception)
        .expect("a rejected delete_element terminal leaves the exception terminal available")
}

// ---------------------------------------------------------------------------
// erlang:insert_element/3
// ---------------------------------------------------------------------------

/// `erlang:insert_element/3` -- return a new tuple with `Term` inserted before
/// position `N` (1-indexed).
///
/// Valid range for `N` is `1..=tuple_size(Tuple)+1`; inserting at
/// `size+1` appends.  Raises `error:badarg` if:
///   - `N` is not a positive integer,
///   - `N` > `tuple_size(Tuple)+1`, or
///   - the second argument is not a tuple.
///
/// OTP source: `bif.c` `insert_element_3` (line 3100).
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "erlang", name = "insert_element", arity = 3, cost = 1)]
pub fn bif_insert_element(index: Term, tuple: Term, term: Term) -> Result<Term, Exception> {
    let n = match index.view() {
        ReprView::Int(n) => n,
        _ => return Err(Exception::badarg_no_interner()),
    };
    match tuple.view() {
        ReprView::Tuple(elems) => {
            let arity = elems.len() as i64;
            if n < 1 || n > arity + 1 {
                return Err(Exception::badarg_no_interner());
            }
            // OTP `insert_element_3` rejects a result exceeding ERTS_MAX_TUPLE_SIZE
            // (`bif.c:3087`: `if (arity + 1 > ERTS_MAX_TUPLE_SIZE)`).
            if arity + 1 > ERTS_MAX_TUPLE_SIZE {
                return Err(Exception::badarg_no_interner());
            }
            let idx = (n - 1) as usize;
            let mut new_elems = elems.to_vec();
            new_elems.insert(idx, term);
            Ok(Term::tuple(new_elems))
        }
        _ => Err(Exception::badarg_no_interner()),
    }
}

/// Insert one resident value between tuple fields under the caller's selected
/// destination owner. OTP accepts a small one-based position through arity + 1.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "erlang", name = "insert_element", arity = 3, cost = 1)]
pub fn bif_insert_element_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let arity = match args.with_term_ref(1, |tuple| tuple.tuple_arity()) {
        Ok(Ok(Some(arity))) if arity < ERTS_MAX_TUPLE_SIZE as usize => arity,
        Ok(Ok(Some(_) | None)) => {
            return selected_insert_element_exception(call, ExceptionSpec::Badarg);
        }
        Ok(Err(RegionSetTermProjectionRejection::Allocation))
        | Err(BifArgAccessRejection::Projection(RegionSetTermProjectionRejection::Allocation)) => {
            return selected_insert_element_exception(call, ExceptionSpec::SystemLimit);
        }
        Ok(Err(_)) | Err(_) => {
            return selected_insert_element_exception(call, ExceptionSpec::RustPanic);
        }
    };
    let index = match args.with_term_ref(0, |index| index.as_small()) {
        Ok(Some(index)) if index >= 1 => match usize::try_from(index - 1) {
            Ok(index) if index <= arity => index,
            _ => return selected_insert_element_exception(call, ExceptionSpec::Badarg),
        },
        Ok(Some(_) | None) => {
            return selected_insert_element_exception(call, ExceptionSpec::Badarg);
        }
        Err(BifArgAccessRejection::Projection(RegionSetTermProjectionRejection::Allocation)) => {
            return selected_insert_element_exception(call, ExceptionSpec::SystemLimit);
        }
        Err(_) => return selected_insert_element_exception(call, ExceptionSpec::RustPanic),
    };

    let pins = args.with_term_ref(1, |tuple| {
        let mut pins = Vec::new();
        pins.try_reserve_exact(arity)
            .map_err(|_| SelectedAppendElementRejection::SystemLimit)?;
        for ordinal in 0..arity {
            match tuple.with_tuple_element(ordinal, |child| call.pin(child)) {
                Ok(Some(Ok(pin))) => pins.push(pin),
                Ok(Some(Err(failure))) => {
                    return Err(SelectedAppendElementRejection::Install(failure));
                }
                Err(RegionSetTermProjectionRejection::Allocation) => {
                    return Err(SelectedAppendElementRejection::SystemLimit);
                }
                Ok(None) | Err(_) => return Err(SelectedAppendElementRejection::Invariant),
            }
        }
        Ok(pins)
    });
    let pins = match pins {
        Ok(Ok(pins)) => pins,
        Ok(Err(SelectedAppendElementRejection::SystemLimit))
        | Err(BifArgAccessRejection::Projection(RegionSetTermProjectionRejection::Allocation)) => {
            return selected_insert_element_exception(call, ExceptionSpec::SystemLimit);
        }
        Ok(Err(SelectedAppendElementRejection::Install(failure))) => {
            return selected_append_element_install_failure(call, failure);
        }
        Ok(Err(
            SelectedAppendElementRejection::Badarg | SelectedAppendElementRejection::Invariant,
        ))
        | Err(_) => return selected_insert_element_exception(call, ExceptionSpec::RustPanic),
    };

    let outcome = call.return_built_with_pins(args, &[2], &pins, |builder| {
        let inserted = builder.argument(0)?;
        let mut fields = Vec::new();
        fields
            .try_reserve_exact(arity + 1)
            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
        for ordinal in 0..=arity {
            if ordinal == index {
                fields.push(inserted);
            }
            if ordinal < arity {
                fields.push(builder.pinned(ordinal)?);
            }
        }
        let tuple = builder.tuple(&fields)?;
        builder.select(tuple)
    });
    match outcome {
        Ok(outcome) => outcome,
        Err(failure) => selected_append_element_install_failure(call, failure),
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_insert_element_exception<'call>(
    call: &mut NativeCall<'call>,
    exception: ExceptionSpec,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    call.raise(exception)
        .expect("a rejected insert_element terminal leaves the exception terminal available")
}

// ---------------------------------------------------------------------------
// erlang:append_element/2
// ---------------------------------------------------------------------------

/// `erlang:append_element/2` -- return a new tuple with `Term` appended as the
/// last element.
///
/// `append_element({a, b}, c)` returns `{a, b, c}`; `append_element({}, x)`
/// returns `{x}`. Raises `error:badarg` if the first argument is not a tuple.
/// There is no constraint on the appended term.
///
/// OTP source: `erts/emulator/beam/bif.c` `append_element_2` (line 3073):
/// `if (is_not_tuple(BIF_ARG_1)) BIF_ERROR(BIF_P, BADARG);` then copies the
/// tuple's elements and writes `BIF_ARG_2` as the final element.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "erlang", name = "append_element", arity = 2, cost = 1)]
pub fn bif_append_element(tuple: Term, term: Term) -> Result<Term, Exception> {
    match tuple.view() {
        ReprView::Tuple(elems) => {
            // OTP `append_element_2` rejects a result exceeding ERTS_MAX_TUPLE_SIZE
            // (`bif.c:3087`: `if (arity + 1 > ERTS_MAX_TUPLE_SIZE)`, shared with
            // insert_element_3).
            if elems.len() as i64 + 1 > ERTS_MAX_TUPLE_SIZE {
                return Err(Exception::badarg_no_interner());
            }
            let mut new_elems = elems.to_vec();
            new_elems.push(term);
            Ok(Term::tuple(new_elems))
        }
        _ => Err(Exception::badarg_no_interner()),
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
enum SelectedAppendElementRejection {
    Badarg,
    SystemLimit,
    Install(NativeCallInstallRejection),
    Invariant,
}

/// Copy a resident tuple's fields in order and append the second argument
/// under one destination-owned return transaction.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "erlang", name = "append_element", arity = 2, cost = 1)]
pub fn bif_append_element_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let pins = args.with_term_ref(0, |tuple| {
        let arity = match tuple.tuple_arity() {
            Ok(Some(arity)) if arity < ERTS_MAX_TUPLE_SIZE as usize => arity,
            Ok(Some(_) | None) => return Err(SelectedAppendElementRejection::Badarg),
            Err(RegionSetTermProjectionRejection::Allocation) => {
                return Err(SelectedAppendElementRejection::SystemLimit);
            }
            Err(_) => return Err(SelectedAppendElementRejection::Invariant),
        };
        let mut pins = Vec::new();
        pins.try_reserve_exact(arity)
            .map_err(|_| SelectedAppendElementRejection::SystemLimit)?;
        for index in 0..arity {
            match tuple.with_tuple_element(index, |child| call.pin(child)) {
                Ok(Some(Ok(pin))) => pins.push(pin),
                Ok(Some(Err(failure))) => {
                    return Err(SelectedAppendElementRejection::Install(failure));
                }
                Err(RegionSetTermProjectionRejection::Allocation) => {
                    return Err(SelectedAppendElementRejection::SystemLimit);
                }
                Ok(None) | Err(_) => return Err(SelectedAppendElementRejection::Invariant),
            }
        }
        Ok(pins)
    });
    let pins = match pins {
        Ok(Ok(pins)) => pins,
        Ok(Err(SelectedAppendElementRejection::Badarg)) => {
            return selected_append_element_exception(call, ExceptionSpec::Badarg);
        }
        Ok(Err(SelectedAppendElementRejection::SystemLimit))
        | Err(BifArgAccessRejection::Projection(RegionSetTermProjectionRejection::Allocation)) => {
            return selected_append_element_exception(call, ExceptionSpec::SystemLimit);
        }
        Ok(Err(SelectedAppendElementRejection::Install(failure))) => {
            return selected_append_element_install_failure(call, failure);
        }
        Ok(Err(SelectedAppendElementRejection::Invariant)) | Err(_) => {
            return selected_append_element_exception(call, ExceptionSpec::RustPanic);
        }
    };

    let outcome = call.return_built_with_pins(args, &[1], &pins, |builder| {
        let mut fields = Vec::new();
        fields
            .try_reserve_exact(pins.len() + 1)
            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
        for ordinal in 0..pins.len() {
            fields.push(builder.pinned(ordinal)?);
        }
        fields.push(builder.argument(0)?);
        let tuple = builder.tuple(&fields)?;
        builder.select(tuple)
    });
    match outcome {
        Ok(outcome) => outcome,
        Err(failure) => selected_append_element_install_failure(call, failure),
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_append_element_install_failure<'call>(
    call: &mut NativeCall<'call>,
    failure: NativeCallInstallRejection,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let exception = match failure {
        NativeCallInstallRejection::Allocation
        | NativeCallInstallRejection::Build(
            RegionSetTermBuildRejection::Allocation | RegionSetTermBuildRejection::Capacity,
        ) => ExceptionSpec::SystemLimit,
        NativeCallInstallRejection::ForeignCall
        | NativeCallInstallRejection::ArgumentOutOfRange
        | NativeCallInstallRejection::TerminalAlreadyInstalled
        | NativeCallInstallRejection::BackendInvariant
        | NativeCallInstallRejection::Build(_) => ExceptionSpec::RustPanic,
    };
    selected_append_element_exception(call, exception)
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_append_element_exception<'call>(
    call: &mut NativeCall<'call>,
    exception: ExceptionSpec,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    call.raise(exception)
        .expect("a rejected append_element terminal leaves the exception terminal available")
}

// ---------------------------------------------------------------------------
// erlang:setelement/3
// ---------------------------------------------------------------------------

/// `erlang:setelement/3` -- return a copy of `Tuple1` with element `Index`
/// replaced by `Value` (1-indexed).
///
/// Raises `error:badarg` if:
///   - `Index` is not a positive integer,
///   - `Index` > `tuple_size(Tuple1)`, or
///   - `Tuple1` is not a tuple.
///
/// OTP source: `erts/emulator/beam/bif.c::setelement_3` validates a small
/// index and tuple before making a shallow copy with one replaced field.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "erlang", name = "setelement", arity = 3, cost = 1)]
pub fn bif_setelement(index: Term, tuple: Term, value: Term) -> Result<Term, Exception> {
    let n = match index.view() {
        ReprView::Int(n) => n,
        _ => return Err(Exception::badarg_no_interner()),
    };
    match tuple.view() {
        ReprView::Tuple(elems) => {
            let arity = elems.len() as i64;
            if n < 1 || n > arity {
                return Err(Exception::badarg_no_interner());
            }
            let idx = (n - 1) as usize;
            let mut new_elems = elems.to_vec();
            new_elems[idx] = value;
            Ok(Term::tuple(new_elems))
        }
        _ => Err(Exception::badarg_no_interner()),
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
enum SelectedSetelementRejection {
    SystemLimit,
    Install(NativeCallInstallRejection),
    Invariant,
}

/// Build a shallow tuple copy with one replacement under the selected caller
/// destination. The source fields and replacement retain separate lexical
/// roots until the result is installed.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "erlang", name = "setelement", arity = 3, cost = 1)]
pub fn bif_setelement_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let index = match args.with_term_ref(0, |index| index.as_small()) {
        Ok(Some(index)) if index >= 1 => match usize::try_from(index - 1) {
            Ok(index) => index,
            Err(_) => return selected_setelement_exception(call, ExceptionSpec::Badarg),
        },
        Ok(Some(_) | None) => return selected_setelement_exception(call, ExceptionSpec::Badarg),
        Err(BifArgAccessRejection::Projection(RegionSetTermProjectionRejection::Allocation)) => {
            return selected_setelement_exception(call, ExceptionSpec::SystemLimit);
        }
        Err(_) => return selected_setelement_exception(call, ExceptionSpec::RustPanic),
    };
    let arity = match args.with_term_ref(1, |tuple| tuple.tuple_arity()) {
        Ok(Ok(Some(arity))) if index < arity => arity,
        Ok(Ok(Some(_) | None)) => {
            return selected_setelement_exception(call, ExceptionSpec::Badarg);
        }
        Ok(Err(RegionSetTermProjectionRejection::Allocation))
        | Err(BifArgAccessRejection::Projection(RegionSetTermProjectionRejection::Allocation)) => {
            return selected_setelement_exception(call, ExceptionSpec::SystemLimit);
        }
        Ok(Err(_)) | Err(_) => {
            return selected_setelement_exception(call, ExceptionSpec::RustPanic);
        }
    };

    let pins = args.with_term_ref(1, |tuple| {
        let mut pins = Vec::new();
        pins.try_reserve_exact(arity - 1)
            .map_err(|_| SelectedSetelementRejection::SystemLimit)?;
        for ordinal in 0..arity {
            if ordinal == index {
                continue;
            }
            match tuple.with_tuple_element(ordinal, |child| call.pin(child)) {
                Ok(Some(Ok(pin))) => pins.push(pin),
                Ok(Some(Err(failure))) => {
                    return Err(SelectedSetelementRejection::Install(failure));
                }
                Err(RegionSetTermProjectionRejection::Allocation) => {
                    return Err(SelectedSetelementRejection::SystemLimit);
                }
                Ok(None) | Err(_) => return Err(SelectedSetelementRejection::Invariant),
            }
        }
        Ok(pins)
    });
    let pins = match pins {
        Ok(Ok(pins)) => pins,
        Ok(Err(SelectedSetelementRejection::SystemLimit))
        | Err(BifArgAccessRejection::Projection(RegionSetTermProjectionRejection::Allocation)) => {
            return selected_setelement_exception(call, ExceptionSpec::SystemLimit);
        }
        Ok(Err(SelectedSetelementRejection::Install(failure))) => {
            return selected_setelement_install_failure(call, failure);
        }
        Ok(Err(SelectedSetelementRejection::Invariant)) | Err(_) => {
            return selected_setelement_exception(call, ExceptionSpec::RustPanic);
        }
    };

    let outcome = call.return_built_with_pins(args, &[2], &pins, |builder| {
        let replacement = builder.argument(0)?;
        let mut fields = Vec::new();
        fields
            .try_reserve_exact(arity)
            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
        let mut source_ordinal = 0;
        for ordinal in 0..arity {
            if ordinal == index {
                fields.push(replacement);
            } else {
                fields.push(builder.pinned(source_ordinal)?);
                source_ordinal += 1;
            }
        }
        let tuple = builder.tuple(&fields)?;
        builder.select(tuple)
    });
    match outcome {
        Ok(outcome) => outcome,
        Err(failure) => selected_setelement_install_failure(call, failure),
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_setelement_install_failure<'call>(
    call: &mut NativeCall<'call>,
    failure: NativeCallInstallRejection,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let exception = match failure {
        NativeCallInstallRejection::Allocation
        | NativeCallInstallRejection::Build(
            RegionSetTermBuildRejection::Allocation | RegionSetTermBuildRejection::Capacity,
        ) => ExceptionSpec::SystemLimit,
        NativeCallInstallRejection::ForeignCall
        | NativeCallInstallRejection::ArgumentOutOfRange
        | NativeCallInstallRejection::TerminalAlreadyInstalled
        | NativeCallInstallRejection::BackendInvariant
        | NativeCallInstallRejection::Build(_) => ExceptionSpec::RustPanic,
    };
    selected_setelement_exception(call, exception)
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_setelement_exception<'call>(
    call: &mut NativeCall<'call>,
    exception: ExceptionSpec,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    call.raise(exception)
        .expect("a rejected setelement terminal leaves the exception terminal available")
}

// ---------------------------------------------------------------------------
// erlang:make_tuple/2, erlang:make_tuple/3
// ---------------------------------------------------------------------------

/// `erlang:make_tuple/2` -- create a new tuple of `Arity` elements all set to
/// `InitialValue`.
///
/// Raises `error:badarg` if `Arity` is not a non-negative integer.
///
/// OTP source: `erts/preloaded/src/erlang.erl:7637-7641` (spec; BIF body in C).
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "erlang", name = "make_tuple", arity = 2, cost = 1)]
pub fn bif_make_tuple2(arity: Term, initial_value: Term) -> Result<Term, Exception> {
    let n = match arity.view() {
        ReprView::Int(n) => n,
        _ => return Err(Exception::badarg_no_interner()),
    };
    // OTP `make_tuple_2` (`bif.c:3002`): `n < 0 || n > ERTS_MAX_TUPLE_SIZE` -> badarg.
    if !(0..=ERTS_MAX_TUPLE_SIZE).contains(&n) {
        return Err(Exception::badarg_no_interner());
    }
    Ok(Term::tuple(vec![initial_value; n as usize]))
}

/// Build `make_tuple/2` from the resident initial value in one destination
/// transaction. OTP accepts only a small, nonnegative arity through its
/// `make_tuple_2` BIF, even when a bignum has the same numeric value.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "erlang", name = "make_tuple", arity = 2, cost = 1)]
pub fn bif_make_tuple2_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let arity = match args.with_term_ref(0, |arity| arity.as_small()) {
        Ok(Some(arity)) if (0..=ERTS_MAX_TUPLE_SIZE).contains(&arity) => arity as usize,
        Ok(Some(_) | None) => return selected_make_tuple_exception(call, ExceptionSpec::Badarg),
        Err(BifArgAccessRejection::Projection(RegionSetTermProjectionRejection::Allocation)) => {
            return selected_make_tuple_exception(call, ExceptionSpec::SystemLimit);
        }
        Err(
            BifArgAccessRejection::OutOfRange { .. }
            | BifArgAccessRejection::Resident(_)
            | BifArgAccessRejection::Projection(_)
            | BifArgAccessRejection::BackendInvariant,
        ) => return selected_make_tuple_exception(call, ExceptionSpec::RustPanic),
    };

    let result = call.return_built(args, &[1], move |builder| {
        let initial = builder.argument(0)?;
        let mut fields = Vec::new();
        fields
            .try_reserve_exact(arity)
            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
        fields.resize(arity, initial);
        let tuple = builder.tuple(&fields)?;
        builder.select(tuple)
    });
    match result {
        Ok(outcome) => outcome,
        Err(failure) => selected_make_tuple_install_failure(call, failure),
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_make_tuple_install_failure<'call>(
    call: &mut NativeCall<'call>,
    failure: NativeCallInstallRejection,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let exception = match failure {
        NativeCallInstallRejection::Allocation
        | NativeCallInstallRejection::Build(
            RegionSetTermBuildRejection::Allocation | RegionSetTermBuildRejection::Capacity,
        ) => ExceptionSpec::SystemLimit,
        NativeCallInstallRejection::ForeignCall
        | NativeCallInstallRejection::ArgumentOutOfRange
        | NativeCallInstallRejection::TerminalAlreadyInstalled
        | NativeCallInstallRejection::BackendInvariant
        | NativeCallInstallRejection::Build(_) => ExceptionSpec::RustPanic,
    };
    selected_make_tuple_exception(call, exception)
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_make_tuple_exception<'call>(
    call: &mut NativeCall<'call>,
    exception: ExceptionSpec,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    call.raise(exception)
        .expect("a rejected make_tuple terminal leaves the exception terminal available")
}

/// `erlang:make_tuple/3` -- create a tuple of `Arity` elements defaulted to
/// `DefaultValue`, then overwrite positions from `InitList`.
///
/// `InitList` is a list of `{Pos, Value}` pairs (1-indexed positions).
/// If a position appears more than once, the last entry wins.
/// Raises `error:badarg` if `Arity` < 0, any position is out of range,
/// or `InitList` is not a proper list of `{pos_integer(), term()}` pairs.
///
/// OTP source: `erts/preloaded/src/erlang.erl:7661-7665` (spec; BIF body in C).
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "erlang", name = "make_tuple", arity = 3, cost = 1)]
pub fn bif_make_tuple3(
    arity: Term,
    default_value: Term,
    init_list: Term,
) -> Result<Term, Exception> {
    let n = match arity.view() {
        ReprView::Int(n) => n,
        _ => return Err(Exception::badarg_no_interner()),
    };
    // OTP `make_tuple_3` (`bif.c:3025`): `n < 0 || n > ERTS_MAX_TUPLE_SIZE` -> badarg.
    if !(0..=ERTS_MAX_TUPLE_SIZE).contains(&n) {
        return Err(Exception::badarg_no_interner());
    }
    let mut elems: Vec<Term> = vec![default_value; n as usize];
    // Walk the init list and apply position overrides.
    let mut cur = init_list;
    loop {
        match cur.into_repr_owned() {
            ReprOwned::Nil => break,
            ReprOwned::Cons(cell_h, cell_t) => {
                let (head, tail) = (cell_h, cell_t);
                // Each element must be a {Pos, Value} 2-tuple.
                match head.view() {
                    ReprView::Tuple(pair) if pair.len() == 2 => {
                        let pos = match pair[0].view() {
                            ReprView::Int(p) => p,
                            _ => return Err(Exception::badarg_no_interner()),
                        };
                        if pos < 1 || pos > n {
                            return Err(Exception::badarg_no_interner());
                        }
                        elems[(pos - 1) as usize] = pair[1].clone();
                    }
                    _ => return Err(Exception::badarg_no_interner()),
                }
                cur = tail;
            }
            _ => return Err(Exception::badarg_no_interner()),
        }
    }
    Ok(Term::tuple(elems))
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_make_tuple_pair_position(
    pair: TermRef<'_>,
    arity: usize,
) -> Result<Option<usize>, RegionSetTermProjectionRejection> {
    if pair.tuple_arity()? != Some(2) {
        return Ok(None);
    }
    let Some(Some(position)) = pair.with_tuple_element(0, |value| value.as_small())? else {
        return Ok(None);
    };
    if position < 1 || position > arity as i64 {
        return Ok(None);
    }
    Ok(Some((position - 1) as usize))
}

/// Build only the last value named for each tuple field. OTP's make_tuple_3
/// walks the full proper list and overwrites duplicate positions in order.
/// Two lexical passes keep pin storage bounded by the result arity even when
/// a valid InitList repeats one position arbitrarily many times.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "erlang", name = "make_tuple", arity = 3, cost = 1)]
pub fn bif_make_tuple3_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let arity = match args.with_term_ref(0, |value| value.as_small()) {
        Ok(Some(arity)) if (0..=ERTS_MAX_TUPLE_SIZE).contains(&arity) => arity as usize,
        Ok(Some(_) | None) => return selected_make_tuple_exception(call, ExceptionSpec::Badarg),
        Err(BifArgAccessRejection::Projection(RegionSetTermProjectionRejection::Allocation)) => {
            return selected_make_tuple_exception(call, ExceptionSpec::SystemLimit);
        }
        Err(_) => return selected_make_tuple_exception(call, ExceptionSpec::RustPanic),
    };
    let mut last = Vec::new();
    if last.try_reserve_exact(arity).is_err() {
        return selected_make_tuple_exception(call, ExceptionSpec::SystemLimit);
    }
    last.resize(arity, None);
    let mut ordinal = 0usize;
    let mut bad_pair = false;
    let mut pair_projection = None;
    let first = args.with_term_ref(2, |list| {
        list.visit_list(usize::MAX, |item| match item {
            TermRefListItem::Element(pair) => {
                match selected_make_tuple_pair_position(pair, arity) {
                    Ok(Some(position)) => last[position] = Some(ordinal),
                    Ok(None) => {
                        bad_pair = true;
                        return false;
                    }
                    Err(error) => {
                        pair_projection = Some(error);
                        return false;
                    }
                }
                ordinal += 1;
                true
            }
            TermRefListItem::ImproperTail(_) => {
                bad_pair = true;
                false
            }
        })
    });
    if let Some(error) = pair_projection {
        return selected_make_tuple_exception(
            call,
            if error == RegionSetTermProjectionRejection::Allocation {
                ExceptionSpec::SystemLimit
            } else {
                ExceptionSpec::RustPanic
            },
        );
    }
    let first = match first {
        Ok(Ok(visit)) => visit,
        Ok(Err(RegionSetTermProjectionRejection::Allocation))
        | Err(BifArgAccessRejection::Projection(RegionSetTermProjectionRejection::Allocation)) => {
            return selected_make_tuple_exception(call, ExceptionSpec::SystemLimit);
        }
        Ok(Err(_)) | Err(_) => {
            return selected_make_tuple_exception(call, ExceptionSpec::RustPanic);
        }
    };
    if bad_pair || matches!(first, TermRefListVisit::Improper { .. }) {
        return selected_make_tuple_exception(call, ExceptionSpec::Badarg);
    }
    let TermRefListVisit::Proper { elements } = first else {
        return selected_make_tuple_exception(call, ExceptionSpec::RustPanic);
    };

    let mut pins: Vec<NativePinned<'call>> = Vec::new();
    let mut positions = Vec::new();
    if positions.try_reserve_exact(arity).is_err() {
        return selected_make_tuple_exception(call, ExceptionSpec::SystemLimit);
    }
    positions.resize(arity, None);
    let mut ordinal = 0usize;
    let mut pin_failure = None;
    let second = args.with_term_ref(2, |list| {
        list.visit_list(elements, |item| match item {
            TermRefListItem::Element(pair) => {
                let position = match selected_make_tuple_pair_position(pair, arity) {
                    Ok(Some(position)) => position,
                    Err(RegionSetTermProjectionRejection::Allocation) => {
                        pin_failure = Some(NativeCallInstallRejection::Allocation);
                        return false;
                    }
                    Ok(None) | Err(_) => {
                        pin_failure = Some(NativeCallInstallRejection::BackendInvariant);
                        return false;
                    }
                };
                if last[position] == Some(ordinal) {
                    if pins.try_reserve(1).is_err() {
                        pin_failure = Some(NativeCallInstallRejection::Allocation);
                        return false;
                    }
                    match pair.with_tuple_element(1, |value| call.pin(value)) {
                        Ok(Some(Ok(pin))) => {
                            positions[position] = Some(pins.len());
                            pins.push(pin);
                        }
                        Ok(Some(Err(error))) => pin_failure = Some(error),
                        Err(RegionSetTermProjectionRejection::Allocation) => {
                            pin_failure = Some(NativeCallInstallRejection::Allocation)
                        }
                        Ok(None) | Err(_) => {
                            pin_failure = Some(NativeCallInstallRejection::BackendInvariant)
                        }
                    }
                    if pin_failure.is_some() {
                        return false;
                    }
                }
                ordinal += 1;
                true
            }
            TermRefListItem::ImproperTail(_) => false,
        })
    });
    if let Some(failure) = pin_failure {
        return selected_make_tuple_install_failure(call, failure);
    }
    match second {
        Ok(Ok(TermRefListVisit::Proper { elements: second_elements }))
            if second_elements == elements => {}
        Ok(Err(RegionSetTermProjectionRejection::Allocation))
        | Err(BifArgAccessRejection::Projection(RegionSetTermProjectionRejection::Allocation)) => {
            return selected_make_tuple_exception(call, ExceptionSpec::SystemLimit);
        }
        _ => return selected_make_tuple_exception(call, ExceptionSpec::RustPanic),
    }
    let result = call.return_built_with_pins(args, &[1], &pins, |builder| {
        let default = builder.argument(0)?;
        let mut fields = Vec::new();
        fields
            .try_reserve_exact(arity)
            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
        for position in positions {
            fields.push(match position {
                Some(ordinal) => builder.pinned(ordinal)?,
                None => default,
            });
        }
        let tuple = builder.tuple(&fields)?;
        builder.select(tuple)
    });
    match result {
        Ok(outcome) => outcome,
        Err(failure) => selected_make_tuple_install_failure(call, failure),
    }
}

// ---------------------------------------------------------------------------
// erlang:external_size/1, erlang:external_size/2
// ---------------------------------------------------------------------------

/// `erlang:external_size/1` -- return the byte size of the external term
/// encoding of `Term` (same as `byte_size(term_to_binary(Term))`).
///
/// OTP example: `erlang:external_size({ok, "abc"})` -> 13;
/// `byte_size(term_to_binary({ok, "abc"}))` -> 13.
///
/// OTP source: `erts/preloaded/src/erlang.erl:2680-2684` (spec; BIF in C).
#[dreamvm_bif_macro::bif(module = "erlang", name = "external_size", arity = 1, cost = 1)]
pub fn bif_external_size_1(term: Term) -> Result<Term, Exception> {
    let size = dreamvm_etf::external_size_opts(&term, dreamvm_etf::MinorVersion::default())
        .map_err(|_| Exception::badarg_no_interner())?;
    Ok(Term::from(size as i64))
}

/// `erlang:external_size/2` -- return the byte size of the external term
/// encoding of `Term` with options.  Options are the same as
/// `term_to_binary/2`: `[{minor_version, V}]`, `[compressed]`,
/// `[{compressed, L}]`.
///
/// The `minor_version` option DOES affect the size (e.g. a float encodes as
/// the 31-byte `FLOAT_EXT` under `{minor_version, 0}` but the 8-byte
/// `NEW_FLOAT_EXT` under the default).  The compression options
/// (`compressed` / `{compressed, L}`) are accepted and validated but do NOT
/// affect the result: OTP's `external_size/2` returns the *uncompressed*
/// external size even when a compression option is given.
///
/// OTP source: `erts/emulator/beam/external.c::external_size_2` -- it parses
/// the `level` out of the option list (via `parse_t2b_opts`) for validation
/// only, then calls `erts_encode_ext_size_2(term, flags, &size)`, which sizes
/// the *uncompressed* encoding. The `level` is never applied to `size`.
/// Verified empirically (29.0.5): for a highly compressible 1000-element list,
/// `external_size(T, [{compressed,6}])` returns the same value as
/// `external_size(T)`, while `byte_size(term_to_binary(T, [{compressed,6}]))`
/// is far smaller.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(
    module = "erlang",
    name = "external_size",
    arity = 2,
    cost = 1,
    wants_process = true
)]
pub fn bif_external_size_2_process(
    _caller: &dreamvm_term::Pid,
    term: Term,
    opts: Term,
    table: &mut dreamvm_process::ResidentOps<'_>,
) -> Result<Term, Exception> {
    // Reuse `term_to_binary/2`'s canonical option parser so the accepted
    // surface (compressed, {compressed,L}, {minor_version,V}, deterministic,
    // local, and the deterministic/local mutual-exclusion) stays in lockstep.
    let parsed = crate::term_to_binary::parse_t2b_option_list(&opts)?;
    // OTP sizes the UNCOMPRESSED encoding regardless of the accepted
    // compression option. `minor_version` is preserved -- it changes size.
    // The sizing pass must not publish a magic-reference recovery entry.
    let size = if parsed.local {
        dreamvm_etf::external_size_local_in_domain(
            &term,
            parsed.minor_version,
            table.identity_domain(),
        )
    } else {
        dreamvm_etf::external_size_opts(&term, parsed.minor_version)
    }
    .map_err(|_| Exception::badarg_no_interner())?;
    Ok(Term::from(size as i64))
}

// ---------------------------------------------------------------------------
// erlang:map_size/1
// ---------------------------------------------------------------------------

/// `erlang:map_size/1` -- return the number of key-value pairs in a map.
///
/// Raises `error:{badmap, Map}` on non-map arguments.
///
/// OTP source: `erl_map.c:146-153` (`map_size_1`): sets `fvalue = BIF_ARG_1`
/// then `BIF_ERROR(BIF_P, BADMAP)`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "erlang", name = "map_size", arity = 1, cost = 1)]
pub fn bif_map_size(map: Term) -> Result<Term, Exception> {
    match map.view() {
        ReprView::Map(sm) => Ok(Term::from(sm.len() as i64)),
        ReprView::HamtMap(h) => Ok(Term::from(h.len() as i64)),
        _ => Err(Exception::badmap_no_interner(map)),
    }
}

/// Selected lexical `erlang:map_size/1` implementation.
///
/// The resident classifier exposes the exact map pair count without walking
/// either flat-map or HAMT storage. A non-map remains pinned only long enough
/// for the destination-owned `badmap` terminal to commit.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "erlang", name = "map_size", arity = 1, cost = 1)]
pub fn bif_map_size_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    #[cfg(feature = "test-observability")]
    TEST_SELECTED_MAP_SIZE_INVOCATIONS.with(|invocations| {
        invocations.set(invocations.get().saturating_add(1));
    });
    let terminal = args.with_term_ref(0, |map| match map.class() {
        Ok(LexicalTermClass::Map { pairs }) => match i64::try_from(pairs) {
            Ok(pairs) => call.return_small(args, pairs),
            Err(_) => call.raise(ExceptionSpec::RustPanic),
        },
        Ok(_) => call.raise_badmap(map),
        Err(RegionSetTermProjectionRejection::Allocation) => call.raise(ExceptionSpec::SystemLimit),
        Err(
            RegionSetTermProjectionRejection::OwnerStorageMalformed
            | RegionSetTermProjectionRejection::TupleIndexOutOfBounds { .. }
            | RegionSetTermProjectionRejection::TraversalControlMismatch,
        ) => call.raise(ExceptionSpec::RustPanic),
    });
    match terminal {
        Ok(Ok(outcome)) => outcome,
        Ok(Err(failure)) => selected_map_size_install_failure(call, failure),
        Err(BifArgAccessRejection::Projection(RegionSetTermProjectionRejection::Allocation)) => {
            selected_map_size_exception(call, ExceptionSpec::SystemLimit)
        }
        Err(
            BifArgAccessRejection::OutOfRange { .. }
            | BifArgAccessRejection::Resident(_)
            | BifArgAccessRejection::Projection(_)
            | BifArgAccessRejection::BackendInvariant,
        ) => selected_map_size_exception(call, ExceptionSpec::RustPanic),
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_map_size_install_failure<'call>(
    call: &mut NativeCall<'call>,
    failure: NativeCallInstallRejection,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let exception = match failure {
        NativeCallInstallRejection::Allocation
        | NativeCallInstallRejection::Build(
            RegionSetTermBuildRejection::Allocation | RegionSetTermBuildRejection::Capacity,
        ) => ExceptionSpec::SystemLimit,
        NativeCallInstallRejection::ForeignCall
        | NativeCallInstallRejection::ArgumentOutOfRange
        | NativeCallInstallRejection::TerminalAlreadyInstalled
        | NativeCallInstallRejection::BackendInvariant
        | NativeCallInstallRejection::Build(_) => ExceptionSpec::RustPanic,
    };
    selected_map_size_exception(call, exception)
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_map_size_exception<'call>(
    call: &mut NativeCall<'call>,
    exception: ExceptionSpec,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    call.raise(exception)
        .expect("a rejected map_size terminal leaves the exception terminal available")
}

// ---------------------------------------------------------------------------
// erlang:map_get/2
// ---------------------------------------------------------------------------

/// Flat-map lookup with the ordinary binary-search fast path and OTP's
/// bounded exact-equality scan when lifecycle changed a retained identity
/// key's visible ordering.
fn flat_map_get<'a>(entries: &'a [(Term, Term)], key: &Term) -> Option<&'a Term> {
    if let Ok(index) = entries.binary_search_by(|(candidate, _)| candidate.cmp(key))
        && &entries[index].0 == key
    {
        return Some(&entries[index].1);
    }
    entries
        .iter()
        .find_map(|(candidate, value)| (candidate == key).then_some(value))
}

/// `erlang:map_get/2` -- return the value associated with a key in a map.
///
/// Raises `error:{badkey, Key}` if the key is not present.
/// Raises `error:{badmap, Map}` if the second argument is not a map.
///
/// OTP source: `erl_map.c:250-263` (`maps_get_2`): on a non-map second arg
/// sets `fvalue = BIF_ARG_2` then `BIF_ERROR(BIF_P, BADMAP)`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "erlang", name = "map_get", arity = 2, cost = 1)]
pub fn bif_map_get(key: Term, map: Term) -> Result<Term, Exception> {
    match map.view() {
        ReprView::Map(sm) => flat_map_get(sm.as_slice(), &key)
            .cloned()
            .ok_or_else(|| Exception::badkey_no_interner(key)),
        ReprView::HamtMap(hamt) => match hamt.get(&key) {
            Some(v) => Ok(v.clone()),
            None => Err(Exception::badkey_no_interner(key)),
        },
        _ => Err(Exception::badmap_no_interner(map)),
    }
}

/// Selected lexical `erlang:map_get/2` fallback.
///
/// A map argument is intercepted before stateless dispatch and resolved by the
/// resident map-query authority. The registered body owns only OTP's non-map
/// `badmap` fallback; reaching it with a map is a dispatch invariant failure.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "erlang", name = "map_get", arity = 2, cost = 1)]
pub fn bif_map_get_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let terminal = args.with_term_ref(1, |map| match map.class() {
        Ok(LexicalTermClass::Map { .. }) => call.raise(ExceptionSpec::RustPanic),
        Ok(_) => call.raise_badmap(map),
        Err(RegionSetTermProjectionRejection::Allocation) => call.raise(ExceptionSpec::SystemLimit),
        Err(
            RegionSetTermProjectionRejection::OwnerStorageMalformed
            | RegionSetTermProjectionRejection::TupleIndexOutOfBounds { .. }
            | RegionSetTermProjectionRejection::TraversalControlMismatch,
        ) => call.raise(ExceptionSpec::RustPanic),
    });
    match terminal {
        Ok(Ok(outcome)) => outcome,
        Ok(Err(failure)) => selected_map_get_install_failure(call, failure),
        Err(BifArgAccessRejection::Projection(RegionSetTermProjectionRejection::Allocation)) => {
            selected_map_get_exception(call, ExceptionSpec::SystemLimit)
        }
        Err(
            BifArgAccessRejection::OutOfRange { .. }
            | BifArgAccessRejection::Resident(_)
            | BifArgAccessRejection::Projection(_)
            | BifArgAccessRejection::BackendInvariant,
        ) => selected_map_get_exception(call, ExceptionSpec::RustPanic),
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_map_get_install_failure<'call>(
    call: &mut NativeCall<'call>,
    failure: NativeCallInstallRejection,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let exception = match failure {
        NativeCallInstallRejection::Allocation
        | NativeCallInstallRejection::Build(
            RegionSetTermBuildRejection::Allocation | RegionSetTermBuildRejection::Capacity,
        ) => ExceptionSpec::SystemLimit,
        NativeCallInstallRejection::ForeignCall
        | NativeCallInstallRejection::ArgumentOutOfRange
        | NativeCallInstallRejection::TerminalAlreadyInstalled
        | NativeCallInstallRejection::BackendInvariant
        | NativeCallInstallRejection::Build(_) => ExceptionSpec::RustPanic,
    };
    selected_map_get_exception(call, exception)
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_map_get_exception<'call>(
    call: &mut NativeCall<'call>,
    exception: ExceptionSpec,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    call.raise(exception)
        .expect("a rejected map_get terminal leaves the exception terminal available")
}

// ---------------------------------------------------------------------------
// erlang:is_map_key/2
// ---------------------------------------------------------------------------

/// `erlang:is_map_key/2` -- return `true` if key exists in map, `false` otherwise.
///
/// Raises `error:{badmap, Map}` if the second argument is not a map.
///
/// OTP source: `erl_map.c:1185-1190` (`maps_is_key_2`): on a non-map second
/// arg sets `fvalue = BIF_ARG_2` then `BIF_ERROR(BIF_P, BADMAP)`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "erlang", name = "is_map_key", arity = 2, cost = 1)]
pub fn bif_is_map_key(key: Term, map: Term) -> Result<Term, Exception> {
    match map.view() {
        ReprView::Map(sm) => {
            let found = flat_map_get(sm.as_slice(), &key).is_some();
            Ok(bool_term(found))
        }
        ReprView::HamtMap(hamt) => Ok(bool_term(hamt.contains_key(&key))),
        _ => Err(Exception::badmap_no_interner(map)),
    }
}

/// Selected lexical `erlang:is_map_key/2` fallback.
///
/// A map argument is intercepted before stateless dispatch and resolved by the
/// resident map-query authority. The registered body owns only OTP's non-map
/// `badmap` fallback; reaching it with a map is a dispatch invariant failure.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "erlang", name = "is_map_key", arity = 2, cost = 1)]
pub fn bif_is_map_key_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let terminal = args.with_term_ref(1, |map| match map.class() {
        Ok(LexicalTermClass::Map { .. }) => call.raise(ExceptionSpec::RustPanic),
        Ok(_) => call.raise_badmap(map),
        Err(RegionSetTermProjectionRejection::Allocation) => call.raise(ExceptionSpec::SystemLimit),
        Err(
            RegionSetTermProjectionRejection::OwnerStorageMalformed
            | RegionSetTermProjectionRejection::TupleIndexOutOfBounds { .. }
            | RegionSetTermProjectionRejection::TraversalControlMismatch,
        ) => call.raise(ExceptionSpec::RustPanic),
    });
    match terminal {
        Ok(Ok(outcome)) => outcome,
        Ok(Err(failure)) => selected_is_map_key_install_failure(call, failure),
        Err(BifArgAccessRejection::Projection(RegionSetTermProjectionRejection::Allocation)) => {
            selected_is_map_key_exception(call, ExceptionSpec::SystemLimit)
        }
        Err(
            BifArgAccessRejection::OutOfRange { .. }
            | BifArgAccessRejection::Resident(_)
            | BifArgAccessRejection::Projection(_)
            | BifArgAccessRejection::BackendInvariant,
        ) => selected_is_map_key_exception(call, ExceptionSpec::RustPanic),
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_is_map_key_install_failure<'call>(
    call: &mut NativeCall<'call>,
    failure: NativeCallInstallRejection,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let exception = match failure {
        NativeCallInstallRejection::Allocation
        | NativeCallInstallRejection::Build(
            RegionSetTermBuildRejection::Allocation | RegionSetTermBuildRejection::Capacity,
        ) => ExceptionSpec::SystemLimit,
        NativeCallInstallRejection::ForeignCall
        | NativeCallInstallRejection::ArgumentOutOfRange
        | NativeCallInstallRejection::TerminalAlreadyInstalled
        | NativeCallInstallRejection::BackendInvariant
        | NativeCallInstallRejection::Build(_) => ExceptionSpec::RustPanic,
    };
    selected_is_map_key_exception(call, exception)
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_is_map_key_exception<'call>(
    call: &mut NativeCall<'call>,
    exception: ExceptionSpec,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    call.raise(exception)
        .expect("a rejected is_map_key terminal leaves the exception terminal available")
}

// ---------------------------------------------------------------------------
// erlang:max/2
// ---------------------------------------------------------------------------

/// `erlang:max/2` -- return the larger of two terms.
///
/// Always succeeds; uses the same arithmetic comparison as `<` (`exact == 0`),
/// so `max(1, 1.0)` returns `1` -- numerically-equal numbers compare equal and
/// OTP returns the FIRST argument. OTP source: `erl_bif_guard.c` `max_2`:
/// `CMP_LT(A, B) ? B : A`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "erlang", name = "max", arity = 2, cost = 1)]
pub fn bif_max(a: Term, b: Term) -> Result<Term, Exception> {
    if a.cmp_arith(&b) == std::cmp::Ordering::Less {
        Ok(b)
    } else {
        Ok(a)
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(
    module = "erlang",
    name = "max",
    arity = 2,
    cost = 0,
    charge_owner = "continuation"
)]
pub fn bif_max_selected<'call>(
    _call: &mut NativeCall<'call>,
    _args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    dreamvm_bif_traits::NativeOutcome::YieldingBifStart(crate::cmp::start_maximum())
}

// ---------------------------------------------------------------------------
// erlang:min/2
// ---------------------------------------------------------------------------

/// `erlang:min/2` -- return the smaller of two terms.
///
/// Always succeeds; uses the same arithmetic comparison as `<` (`exact == 0`),
/// so `min(1, 1.0)` returns `1` -- numerically-equal numbers compare equal and
/// OTP returns the FIRST argument. OTP source: `erl_bif_guard.c` `min_2`:
/// `CMP_GT(A, B) ? B : A`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "erlang", name = "min", arity = 2, cost = 1)]
pub fn bif_min(a: Term, b: Term) -> Result<Term, Exception> {
    if a.cmp_arith(&b) == std::cmp::Ordering::Greater {
        Ok(b)
    } else {
        Ok(a)
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(
    module = "erlang",
    name = "min",
    arity = 2,
    cost = 0,
    charge_owner = "continuation"
)]
pub fn bif_min_selected<'call>(
    _call: &mut NativeCall<'call>,
    _args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    dreamvm_bif_traits::NativeOutcome::YieldingBifStart(crate::cmp::start_minimum())
}

// ---------------------------------------------------------------------------
// erlang:and/2
// ---------------------------------------------------------------------------

/// `erlang:and/2` - boolean AND.
///
/// Raises `error:badarg` if either argument is not a boolean atom.
///
/// OTP source: `erts/emulator/beam/erl_bif_op.c::and_2`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "erlang", name = "and", arity = 2, cost = 1)]
pub fn bif_and(a: Term, b: Term) -> Result<Term, Exception> {
    let av = bool_val(&a)?;
    let bv = bool_val(&b)?;
    Ok(bool_term(av && bv))
}

/// Selected lexical `erlang:and/2` implementation.
///
/// Both operands are projected before their canonical `true` or `false`
/// spelling is checked. This is strict Boolean AND rather than short-circuit
/// `andalso`: a non-Boolean right operand raises `badarg` even when the left
/// operand is `false`.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "erlang", name = "and", arity = 2, cost = 1)]
pub fn bif_and_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let conjunction = match args
        .with_term_ref_pair(0, 1, |left, right| (left.as_atom(), right.as_atom()))
    {
        Ok((Ok(Some(left)), Ok(Some(right)))) => match (left.as_str(), right.as_str()) {
            ("true", "true") => true,
            ("true" | "false", "true" | "false") => false,
            _ => return selected_and_exception(call, ExceptionSpec::Badarg),
        },
        Ok((Ok(_), Ok(_))) => return selected_and_exception(call, ExceptionSpec::Badarg),
        Ok(
            (Err(RegionSetTermProjectionRejection::Allocation), _)
            | (_, Err(RegionSetTermProjectionRejection::Allocation)),
        ) => {
            return selected_and_exception(call, ExceptionSpec::SystemLimit);
        }
        Ok(
            (
                Err(
                    RegionSetTermProjectionRejection::OwnerStorageMalformed
                    | RegionSetTermProjectionRejection::TupleIndexOutOfBounds { .. }
                    | RegionSetTermProjectionRejection::TraversalControlMismatch,
                ),
                _,
            )
            | (
                _,
                Err(
                    RegionSetTermProjectionRejection::OwnerStorageMalformed
                    | RegionSetTermProjectionRejection::TupleIndexOutOfBounds { .. }
                    | RegionSetTermProjectionRejection::TraversalControlMismatch,
                ),
            ),
        ) => return selected_and_exception(call, ExceptionSpec::RustPanic),
        Err(BifArgAccessRejection::Projection(RegionSetTermProjectionRejection::Allocation)) => {
            return selected_and_exception(call, ExceptionSpec::SystemLimit);
        }
        Err(
            BifArgAccessRejection::OutOfRange { .. }
            | BifArgAccessRejection::Resident(_)
            | BifArgAccessRejection::Projection(_)
            | BifArgAccessRejection::BackendInvariant,
        ) => return selected_and_exception(call, ExceptionSpec::RustPanic),
    };

    match call.return_bool(args, conjunction) {
        Ok(outcome) => outcome,
        Err(failure) => selected_and_install_failure(call, failure),
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_and_install_failure<'call>(
    call: &mut NativeCall<'call>,
    failure: NativeCallInstallRejection,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let exception = match failure {
        NativeCallInstallRejection::Allocation
        | NativeCallInstallRejection::Build(
            RegionSetTermBuildRejection::Allocation | RegionSetTermBuildRejection::Capacity,
        ) => ExceptionSpec::SystemLimit,
        NativeCallInstallRejection::ForeignCall
        | NativeCallInstallRejection::ArgumentOutOfRange
        | NativeCallInstallRejection::TerminalAlreadyInstalled
        | NativeCallInstallRejection::BackendInvariant
        | NativeCallInstallRejection::Build(_) => ExceptionSpec::RustPanic,
    };
    selected_and_exception(call, exception)
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_and_exception<'call>(
    call: &mut NativeCall<'call>,
    exception: ExceptionSpec,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    call.raise(exception)
        .expect("a rejected and terminal leaves the exception terminal available")
}

// ---------------------------------------------------------------------------
// erlang:or/2
// ---------------------------------------------------------------------------

/// `erlang:or/2`: boolean OR.
///
/// Raises `error:badarg` if either argument is not a boolean atom.
///
/// OTP source: `erts/emulator/beam/erl_bif_op.c::or_2`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "erlang", name = "or", arity = 2, cost = 1)]
pub fn bif_or(a: Term, b: Term) -> Result<Term, Exception> {
    let av = bool_val(&a)?;
    let bv = bool_val(&b)?;
    Ok(bool_term(av || bv))
}

/// Selected lexical `erlang:or/2` implementation.
///
/// Both operands are projected before their canonical `true` or `false`
/// spelling is checked. This is strict Boolean OR rather than short-circuit
/// `orelse`: a non-Boolean right operand raises `badarg` even when the left
/// operand is `true`.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "erlang", name = "or", arity = 2, cost = 1)]
pub fn bif_or_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let disjunction = match args
        .with_term_ref_pair(0, 1, |left, right| (left.as_atom(), right.as_atom()))
    {
        Ok((Ok(Some(left)), Ok(Some(right)))) => match (left.as_str(), right.as_str()) {
            ("true", "true" | "false") | ("false", "true") => true,
            ("false", "false") => false,
            _ => return selected_or_exception(call, ExceptionSpec::Badarg),
        },
        Ok((Ok(_), Ok(_))) => return selected_or_exception(call, ExceptionSpec::Badarg),
        Ok(
            (Err(RegionSetTermProjectionRejection::Allocation), _)
            | (_, Err(RegionSetTermProjectionRejection::Allocation)),
        ) => {
            return selected_or_exception(call, ExceptionSpec::SystemLimit);
        }
        Ok(
            (
                Err(
                    RegionSetTermProjectionRejection::OwnerStorageMalformed
                    | RegionSetTermProjectionRejection::TupleIndexOutOfBounds { .. }
                    | RegionSetTermProjectionRejection::TraversalControlMismatch,
                ),
                _,
            )
            | (
                _,
                Err(
                    RegionSetTermProjectionRejection::OwnerStorageMalformed
                    | RegionSetTermProjectionRejection::TupleIndexOutOfBounds { .. }
                    | RegionSetTermProjectionRejection::TraversalControlMismatch,
                ),
            ),
        ) => return selected_or_exception(call, ExceptionSpec::RustPanic),
        Err(BifArgAccessRejection::Projection(RegionSetTermProjectionRejection::Allocation)) => {
            return selected_or_exception(call, ExceptionSpec::SystemLimit);
        }
        Err(
            BifArgAccessRejection::OutOfRange { .. }
            | BifArgAccessRejection::Resident(_)
            | BifArgAccessRejection::Projection(_)
            | BifArgAccessRejection::BackendInvariant,
        ) => return selected_or_exception(call, ExceptionSpec::RustPanic),
    };

    match call.return_bool(args, disjunction) {
        Ok(outcome) => outcome,
        Err(failure) => selected_or_install_failure(call, failure),
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_or_install_failure<'call>(
    call: &mut NativeCall<'call>,
    failure: NativeCallInstallRejection,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let exception = match failure {
        NativeCallInstallRejection::Allocation
        | NativeCallInstallRejection::Build(
            RegionSetTermBuildRejection::Allocation | RegionSetTermBuildRejection::Capacity,
        ) => ExceptionSpec::SystemLimit,
        NativeCallInstallRejection::ForeignCall
        | NativeCallInstallRejection::ArgumentOutOfRange
        | NativeCallInstallRejection::TerminalAlreadyInstalled
        | NativeCallInstallRejection::BackendInvariant
        | NativeCallInstallRejection::Build(_) => ExceptionSpec::RustPanic,
    };
    selected_or_exception(call, exception)
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_or_exception<'call>(
    call: &mut NativeCall<'call>,
    exception: ExceptionSpec,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    call.raise(exception)
        .expect("a rejected or terminal leaves the exception terminal available")
}

// ---------------------------------------------------------------------------
// erlang:not/1
// ---------------------------------------------------------------------------

/// `erlang:not/1` - boolean NOT.
///
/// Raises `error:badarg` if the argument is not a boolean atom.
///
/// OTP source: `erts/emulator/beam/erl_bif_op.c::not_1`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "erlang", name = "not", arity = 1, cost = 1)]
pub fn bif_not(a: Term) -> Result<Term, Exception> {
    let av = bool_val(&a)?;
    Ok(bool_term(!av))
}

/// Selected lexical `erlang:not/1` implementation.
///
/// Only the canonical atoms `true` and `false` are booleans. Their inverse is
/// installed through the destination-owned immediate boolean terminal; every
/// other atom and term class raises `badarg`.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "erlang", name = "not", arity = 1, cost = 1)]
pub fn bif_not_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let inverted = match args.with_term_ref(0, |boolean| boolean.as_atom()) {
        Ok(Ok(Some(atom))) if atom.as_str() == "true" => false,
        Ok(Ok(Some(atom))) if atom.as_str() == "false" => true,
        Ok(Ok(Some(_) | None)) => {
            return selected_not_exception(call, ExceptionSpec::Badarg);
        }
        Ok(Err(RegionSetTermProjectionRejection::Allocation)) => {
            return selected_not_exception(call, ExceptionSpec::SystemLimit);
        }
        Ok(Err(
            RegionSetTermProjectionRejection::OwnerStorageMalformed
            | RegionSetTermProjectionRejection::TupleIndexOutOfBounds { .. }
            | RegionSetTermProjectionRejection::TraversalControlMismatch,
        )) => return selected_not_exception(call, ExceptionSpec::RustPanic),
        Err(BifArgAccessRejection::Projection(RegionSetTermProjectionRejection::Allocation)) => {
            return selected_not_exception(call, ExceptionSpec::SystemLimit);
        }
        Err(
            BifArgAccessRejection::OutOfRange { .. }
            | BifArgAccessRejection::Resident(_)
            | BifArgAccessRejection::Projection(_)
            | BifArgAccessRejection::BackendInvariant,
        ) => return selected_not_exception(call, ExceptionSpec::RustPanic),
    };

    match call.return_bool(args, inverted) {
        Ok(outcome) => outcome,
        Err(failure) => selected_not_install_failure(call, failure),
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_not_install_failure<'call>(
    call: &mut NativeCall<'call>,
    failure: NativeCallInstallRejection,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let exception = match failure {
        NativeCallInstallRejection::Allocation
        | NativeCallInstallRejection::Build(
            RegionSetTermBuildRejection::Allocation | RegionSetTermBuildRejection::Capacity,
        ) => ExceptionSpec::SystemLimit,
        NativeCallInstallRejection::ForeignCall
        | NativeCallInstallRejection::ArgumentOutOfRange
        | NativeCallInstallRejection::TerminalAlreadyInstalled
        | NativeCallInstallRejection::BackendInvariant
        | NativeCallInstallRejection::Build(_) => ExceptionSpec::RustPanic,
    };
    selected_not_exception(call, exception)
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_not_exception<'call>(
    call: &mut NativeCall<'call>,
    exception: ExceptionSpec,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    call.raise(exception)
        .expect("a rejected not terminal leaves the exception terminal available")
}

// ---------------------------------------------------------------------------
// erlang:xor/2
// ---------------------------------------------------------------------------

/// `erlang:xor/2` -- boolean XOR.
///
/// Raises `error:badarg` if either argument is not a boolean atom.
///
/// OTP source: `erts/emulator/beam/erl_bif_op.c::xor_2`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "erlang", name = "xor", arity = 2, cost = 1)]
pub fn bif_xor(a: Term, b: Term) -> Result<Term, Exception> {
    let av = bool_val(&a)?;
    let bv = bool_val(&b)?;
    Ok(bool_term(av ^ bv))
}

/// Selected strict Boolean XOR over two lexical atom projections.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "erlang", name = "xor", arity = 2, cost = 1)]
pub fn bif_xor_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let (left, right) =
        match args.with_term_ref_pair(0, 1, |left, right| (left.as_atom(), right.as_atom())) {
            Ok(pair) => pair,
            Err(rejection) => {
                return call
                    .raise(crate::arith::selected_access_exception(rejection))
                    .expect("xor projection leaves the exception terminal available");
            }
        };
    let (left, right) = match (left, right) {
        (Ok(Some(left)), Ok(Some(right))) => (left, right),
        (Err(rejection), _) | (_, Err(rejection)) => {
            return call
                .raise(crate::arith::selected_projection_exception(rejection))
                .expect("xor projection leaves the exception terminal available");
        }
        _ => {
            return call
                .raise(ExceptionSpec::Badarg)
                .expect("xor operands leave the exception terminal available");
        }
    };
    let value = match (left.as_str(), right.as_str()) {
        ("true", "true") | ("false", "false") => false,
        ("true", "false") | ("false", "true") => true,
        _ => {
            return call
                .raise(ExceptionSpec::Badarg)
                .expect("xor operands leave the exception terminal available");
        }
    };
    match call.return_bool(args, value) {
        Ok(outcome) => outcome,
        Err(rejection) => call
            .raise(crate::arith::selected_install_exception(rejection))
            .expect("xor result refusal leaves the exception terminal available"),
    }
}

/// Extract a boolean from a `Term`, raising `badarg` on non-booleans.
#[inline]
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn bool_val(t: &Term) -> Result<bool, Exception> {
    match t.view() {
        ReprView::Atom(idx) => match idx.atom().as_str() {
            "true" => Ok(true),
            "false" => Ok(false),
            _ => Err(Exception::badarg_no_interner()),
        },
        _ => Err(Exception::badarg_no_interner()),
    }
}

/// Validate the structure of a `raise/3` stacktrace argument.
///
/// OTP's `raise_3` (`bif.c:1565-1614`) walks the stacktrace and rejects
/// anything that is not a proper list of 2/3/4-tuples of the accepted shapes:
///
/// - `{Fun, Args}` -- element 1 must be a fun.
/// - `{Fun, Args, Location}` -- element 1 a fun; `Location` a list or `[]`.
/// - `{M, F, A}` -- elements 1 and 2 must be atoms.
/// - `{M, F, A, Location}` -- elements 1 and 2 atoms; `Location` a list or `[]`.
///
/// The list must terminate in `[]` (proper list). Returns `false` on any
/// violation, which the caller maps to `badarg`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn stacktrace_is_valid(stacktrace: &Term) -> bool {
    fn is_location(t: &Term) -> bool {
        matches!(t.view(), ReprView::Nil | ReprView::Cons(_, _))
    }

    let mut cur = stacktrace.clone();
    loop {
        match cur.into_repr_owned() {
            ReprOwned::Nil => return true,
            ReprOwned::Cons(cell_h, cell_t) => {
                let (head, tail) = (cell_h, cell_t);
                let ReprView::Tuple(elems) = head.view() else {
                    return false;
                };
                let ok = match elems.len() {
                    // {Fun, Args}
                    2 => matches!(elems[0].view(), ReprView::Fun(_)),
                    // {Fun, Args, Location} | {M, F, A}
                    3 => {
                        if matches!(elems[0].view(), ReprView::Fun(_)) {
                            is_location(&elems[2])
                        } else {
                            matches!(elems[0].view(), ReprView::Atom(_))
                                && matches!(elems[1].view(), ReprView::Atom(_))
                        }
                    }
                    // {M, F, A, Location}
                    4 => {
                        matches!(elems[0].view(), ReprView::Atom(_))
                            && matches!(elems[1].view(), ReprView::Atom(_))
                            && is_location(&elems[3])
                    }
                    _ => false,
                };
                if !ok {
                    return false;
                }
                cur = tail;
            }
            // Improper list tail -- not a valid stacktrace.
            _ => return false,
        }
    }
}

/// `erlang:raise/3` -- re-raise an exception with an explicit stacktrace.
///
/// Public API: `erlang:raise(Class, Reason, Stacktrace)`. Re-raises the
/// exception with the given class and reason.
///
/// Returns `error:badarg` if Class is not one of `error`, `exit`, or `throw`,
/// or if the stacktrace argument is structurally invalid (per OTP's
/// validation). Per OTP, `erlang:raise/3` itself never returns normally -- it
/// always either raises the given exception or raises `badarg`.
///
/// The validated stacktrace argument is preserved *verbatim* on the
/// re-raised exception (`Exception::provided_stacktrace`). OTP's `raise_3`
/// stores the supplied trace as `c_p->ftrace` unchanged when it fits within
/// `erts_backtrace_depth` (`bif.c:1634`), so a later `try ... catch C:R:S`
/// (or `build_stacktrace`) returns exactly the term the caller passed --
/// the behaviour wrappers rely on when catching and re-raising with a
/// doctored trace. The interpreter caps it at `backtrace_depth` at raise
/// time (matching OTP's truncation), so this BIF carries the full supplied
/// term and the depth cap is applied centrally.
///
/// OTP source: `erts/emulator/beam/bif.c:1543-1614` (`raise_3`).
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "erlang", name = "raise", arity = 3, cost = 1)]
pub fn bif_raise_3(class: Term, reason: Term, stacktrace: Term) -> Result<Term, Exception> {
    let mut exc = match class.view() {
        ReprView::Atom(idx) => match idx.atom().as_str() {
            "error" => Exception::error(reason),
            "exit" => Exception::exit(reason),
            "throw" => Exception::throw(reason),
            _ => return Err(Exception::badarg_no_interner()),
        },
        _ => return Err(Exception::badarg_no_interner()),
    };
    if !stacktrace_is_valid(&stacktrace) {
        return Err(Exception::badarg_no_interner());
    }
    exc.provided_stacktrace = Some(Box::new(stacktrace));
    Err(exc)
}

/// Lexical decision for one selected `erlang:raise/3` call.
///
/// OTP's C BIF returns the atom `badarg` for an invalid class or stacktrace;
/// valid arguments raise with the caller's exact reason and provided trace.
/// A storage fault is an internal invariant failure, not an OTP badarg.
#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Clone, Copy, Debug)]
#[doc(hidden)]
pub enum SelectedRaise3Decision {
    Raise {
        class: Class,
        frame_count: usize,
        has_legacy_frames: bool,
    },
    ReturnBadarg,
    StorageFault,
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_raise_frame_class(
    frame: TermRef<'_>,
    ordinal: usize,
) -> Result<LexicalTermClass, RegionSetTermProjectionRejection> {
    frame
        .with_tuple_element(ordinal, |value| value.class())?
        .ok_or(RegionSetTermProjectionRejection::OwnerStorageMalformed)?
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_raise_location_valid(
    frame: TermRef<'_>,
    ordinal: usize,
) -> Result<bool, RegionSetTermProjectionRejection> {
    Ok(matches!(
        selected_raise_frame_class(frame, ordinal)?,
        LexicalTermClass::Nil | LexicalTermClass::ListCell
    ))
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_raise_frame_valid(
    frame: TermRef<'_>,
) -> Result<Option<bool>, RegionSetTermProjectionRejection> {
    let Some(arity) = frame.tuple_arity()? else {
        return Ok(None);
    };
    match arity {
        2 => Ok(matches!(
            selected_raise_frame_class(frame, 0)?,
            LexicalTermClass::Function
        )
        .then_some(true)),
        3 => {
            let first = selected_raise_frame_class(frame, 0)?;
            if matches!(first, LexicalTermClass::Function) {
                Ok(selected_raise_location_valid(frame, 2)?.then_some(false))
            } else {
                Ok((matches!(first, LexicalTermClass::Atom)
                    && matches!(
                        selected_raise_frame_class(frame, 1)?,
                        LexicalTermClass::Atom
                    ))
                .then_some(true))
            }
        }
        4 => Ok((matches!(
            selected_raise_frame_class(frame, 0)?,
            LexicalTermClass::Atom
        ) && matches!(
            selected_raise_frame_class(frame, 1)?,
            LexicalTermClass::Atom
        ) && selected_raise_location_valid(frame, 3)?)
        .then_some(false)),
        _ => Ok(None),
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_raise_stacktrace_syntax(
    trace: TermRef<'_>,
) -> Result<Option<(usize, bool)>, RegionSetTermProjectionRejection> {
    let mut valid = true;
    let mut has_legacy_frames = false;
    let mut storage_fault = None;
    let visited = trace.visit_list(usize::MAX, |item| match item {
        TermRefListItem::ImproperTail(_) => {
            valid = false;
            false
        }
        TermRefListItem::Element(frame) => match selected_raise_frame_valid(frame) {
            Ok(Some(legacy)) => {
                has_legacy_frames |= legacy;
                true
            }
            Ok(None) => {
                valid = false;
                false
            }
            Err(failure) => {
                storage_fault = Some(failure);
                false
            }
        },
    })?;
    if let Some(failure) = storage_fault {
        return Err(failure);
    }
    Ok(match visited {
        TermRefListVisit::Proper { elements } if valid => Some((elements, has_legacy_frames)),
        _ => None,
    })
}

/// Validate selected `raise/3` without cloning a process term or its trace.
///
/// OTP source: `erts/emulator/beam/bif.c::raise_3` (class and full stacktrace
/// syntax check, including proper list termination). The selected interpreter
/// consumes this decision at every call site before installing the existing
/// two-root re-raise exception product.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
pub fn selected_raise_3_decision(args: BifArgs<'_>) -> SelectedRaise3Decision {
    let class = match args.with_term_ref(0, |value| value.as_atom()) {
        Ok(Ok(Some(class))) => match class.as_str() {
            "error" => Class::Error,
            "exit" => Class::Exit,
            "throw" => Class::Throw,
            _ => return SelectedRaise3Decision::ReturnBadarg,
        },
        Ok(Ok(None)) => return SelectedRaise3Decision::ReturnBadarg,
        _ => return SelectedRaise3Decision::StorageFault,
    };
    match args.with_term_ref(2, selected_raise_stacktrace_syntax) {
        Ok(Ok(Some((frame_count, has_legacy_frames)))) => SelectedRaise3Decision::Raise {
            class,
            frame_count,
            has_legacy_frames,
        },
        Ok(Ok(None)) => SelectedRaise3Decision::ReturnBadarg,
        _ => SelectedRaise3Decision::StorageFault,
    }
}

/// Inventory row for the selected `raise/3` interpreter terminal.
///
/// The interpreter preempts this row after using `selected_raise_3_decision`.
/// Reaching the body means the exact reason/trace roots lost their owner.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "erlang", name = "raise", arity = 3, cost = 1)]
pub fn bif_raise_3_selected<'call>(
    call: &mut NativeCall<'call>,
    _args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    call.raise(ExceptionSpec::RustPanic)
        .expect("an unconsumed raise/3 row retains its exception terminal")
}

// ---------------------------------------------------------------------------
// erlang:node/1
// ---------------------------------------------------------------------------

/// `erlang:node/1` - return the node atom for an OTP node container.
///
/// Reads the per-term node atom directly: `Repr::Pid` /  `Repr::Port` /
/// `Repr::Ref` all carry their origin-node authority. DREAM resources are
/// internal magic references, so they report the VM's current local node.
/// Returns the live node name for an internal identity or resource, and the
/// retained peer node for an incoming wire-decoded identity.
///
/// Raises `badarg` for any other input shape (matches OTP).
///
/// OTP source: `erts/emulator/beam/dist.c` `node_1`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(
    module = "erlang",
    name = "node",
    arity = 1,
    cost = 1,
    wants_process = true
)]
pub fn bif_node_1(
    _caller: &dreamvm_term::Pid,
    term: Term,
    table: &mut dreamvm_process::ResidentOps<'_>,
) -> Result<Term, Exception> {
    let node = match term.view() {
        ReprView::Pid(p) => p.node_atom(),
        ReprView::Port(p) => p.node_atom(),
        ReprView::Ref(r) => r.node_atom(),
        // OTP resources are magic references and therefore node containers.
        // DREAM resources intentionally expose no identity owner, so their
        // node is the current VM's live local node.
        ReprView::Resource(_) => table.local_node().clone(),
        _ => return Err(Exception::badarg_no_interner()),
    };
    // Internal wrappers project their owning identity domain's current node.
    // External wrappers retain their imported node incarnation.
    Ok(Term::atom(node))
}

/// Selected lexical `erlang:node/1` implementation.
///
/// Identity-bearing node containers carry either the current node of their
/// internal VM domain or the retained node of their external incarnation.
/// DREAM-native resources are internal OTP references without exposed
/// identity authority, so their node comes from the current process's VM.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(
    module = "erlang",
    name = "node",
    arity = 1,
    cost = 1,
    wants_process = true
)]
pub fn bif_node_1_selected<'call>(
    _caller: &dreamvm_term::Pid,
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    process: &mut ProcessBifContext<'_>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let node = match args.with_term_ref(0, |value| value.node_container_node()) {
        Ok(Ok(Some(LexicalNodeContainer::IdentityNode(node)))) => node,
        Ok(Ok(Some(LexicalNodeContainer::LocalResource))) => process.local_node(),
        Ok(Ok(None)) => return selected_node_1_exception(call, ExceptionSpec::Badarg),
        Ok(Err(RegionSetTermProjectionRejection::Allocation)) => {
            return selected_node_1_exception(call, ExceptionSpec::SystemLimit);
        }
        Ok(Err(
            RegionSetTermProjectionRejection::OwnerStorageMalformed
            | RegionSetTermProjectionRejection::TupleIndexOutOfBounds { .. }
            | RegionSetTermProjectionRejection::TraversalControlMismatch,
        ))
        | Err(
            BifArgAccessRejection::OutOfRange { .. }
            | BifArgAccessRejection::Resident(_)
            | BifArgAccessRejection::Projection(_)
            | BifArgAccessRejection::BackendInvariant,
        ) => return selected_node_1_exception(call, ExceptionSpec::RustPanic),
    };
    match call.return_atom(args, node) {
        Ok(outcome) => outcome,
        Err(failure) => selected_node_1_install_failure(call, failure),
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_node_1_install_failure<'call>(
    call: &mut NativeCall<'call>,
    failure: NativeCallInstallRejection,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let exception = match failure {
        NativeCallInstallRejection::Allocation
        | NativeCallInstallRejection::Build(
            RegionSetTermBuildRejection::Allocation | RegionSetTermBuildRejection::Capacity,
        ) => ExceptionSpec::SystemLimit,
        NativeCallInstallRejection::ForeignCall
        | NativeCallInstallRejection::ArgumentOutOfRange
        | NativeCallInstallRejection::TerminalAlreadyInstalled
        | NativeCallInstallRejection::BackendInvariant
        | NativeCallInstallRejection::Build(_) => ExceptionSpec::RustPanic,
    };
    selected_node_1_exception(call, exception)
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_node_1_exception<'call>(
    call: &mut NativeCall<'call>,
    exception: ExceptionSpec,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    call.raise(exception)
        .expect("a rejected node/1 terminal leaves the exception terminal available")
}

// erlang:node/0 lives in `process.rs` as a process-BIF so it can consult
// the live node identity carried by the per-scheduler ProcessState's
// PidGenerator. The previous plain-BIF returned the hardcoded
// `nonode@nohost` sentinel even on a distributed daemon, which broke
// pg.erl's `Node =:= node()` guard and every `{Mod, node()}` registered-
// name shape that Phoenix.PubSub uses for cross-node delivery.

// ---------------------------------------------------------------------------
// erlang:nodes/{0,1,2} -- list of connected nodes.
// ---------------------------------------------------------------------------

/// `erlang:nodes/0` -- visible connected nodes.
///
/// Equivalent to `nodes(visible)`. Returns the currently-connected peers
/// that negotiated `DFLAG_PUBLISHED`. When no distribution is active,
/// returns `[]`.
///
/// OTP source: `erts/emulator/beam/dist.c` `nodes_0` -> `nodes(am_visible)`.
#[dreamvm_bif_macro::bif(module = "erlang", name = "nodes", arity = 0, cost = 1)]
pub fn bif_nodes_0() -> Result<Term, Exception> {
    collect_nodes_list(&NodeSelection {
        visible: true,
        hidden: false,
        this: false,
        known: false,
    })
}

/// `erlang:nodes/1` -- connected nodes of the given type(s).
///
/// Accepts `visible | connected | hidden | this | known` or a list of
/// those atoms.
///
/// - `visible` -- non-hidden connected peers (negotiated `DFLAG_PUBLISHED`).
/// - `hidden` -- hidden connected peers (did NOT negotiate `DFLAG_PUBLISHED`).
/// - `connected` -- all connected peers: union of `visible` and `hidden`.
/// - `this` -- the local node itself.
/// - `known` -- all connected peers plus the local node (connected + this).
///
/// OTP semantics per `dist.c::nodes`:
/// `nodes(connected) = nodes([visible, hidden])`,
/// `nodes() = nodes(visible)`,
/// `nodes(known) = nodes([visible, hidden, this]) ++ formerly-connected`.
/// Note: DREAM does not track formerly-connected nodes (not-connected dist
/// entries); `nodes(known)` returns `connected + this`.
///
/// List form: union of the per-atom results (deduplicated). Raises `badarg`
/// for any non-recognised atom in the list or for non-atom / non-list inputs.
///
/// OTP source: `erts/emulator/beam/dist.c` `nodes_1`.
#[dreamvm_bif_macro::bif(module = "erlang", name = "nodes", arity = 1, cost = 1)]
pub fn bif_nodes_1(arg: Term) -> Result<Term, Exception> {
    let sel = parse_node_type_arg(&arg)?;
    collect_nodes_list(&sel)
}

/// Parse a `nodes/1` or `nodes/2` `Type` argument into a `NodeSelection`.
///
/// Accepts a single atom or a list of atoms. Raises `badarg` for any
/// unrecognised atom or for non-atom / non-proper-list inputs.
fn parse_node_type_arg(arg: &Term) -> Result<NodeSelection, Exception> {
    let mut sel = NodeSelection::default();
    match arg.view() {
        ReprView::Atom(a) => apply_node_type_atom(a.atom().as_str(), &mut sel)?,
        ReprView::Nil => {}
        ReprView::Cons(_, _) => {
            let mut cur = arg;
            loop {
                match cur.view() {
                    ReprView::Nil => break,
                    ReprView::Cons(pair_h, pair_t) => {
                        let head_atom = match pair_h.view() {
                            ReprView::Atom(a) => a.atom().as_str(),
                            _ => return Err(Exception::badarg_no_interner()),
                        };
                        apply_node_type_atom(head_atom, &mut sel)?;
                        cur = pair_t;
                    }
                    _ => return Err(Exception::badarg_no_interner()),
                }
            }
        }
        _ => return Err(Exception::badarg_no_interner()),
    }
    Ok(sel)
}

/// Which categories of nodes to include in the result.
///
/// OTP `dist.c::nodes` uses a set of `int` flags: `visible`, `hidden`,
/// `this`, `not_connected` (for `known`). DREAM mirrors that with a struct.
#[derive(Default)]
struct NodeSelection {
    visible: bool,
    hidden: bool,
    this: bool,
    /// `known` = all categories (OTP: visible + hidden + this + not_connected).
    /// DREAM approximates: visible + hidden + this (no not-connected tracking).
    known: bool,
}

/// Merge a single atom into a `NodeSelection`. Raises `badarg` for unknowns.
///
/// OTP `dist.c::nodes` (lines 6285-6292):
/// - `am_visible`   -> `visible = 1`
/// - `am_hidden`    -> `hidden = 1`
/// - `am_known`     -> `visible = hidden = not_connected = this = 1`
/// - `am_this`      -> `this = 1`
/// - `am_connected` -> `visible = hidden = 1`
fn apply_node_type_atom(name: &str, sel: &mut NodeSelection) -> Result<(), Exception> {
    match name {
        "visible" => sel.visible = true,
        "hidden" => sel.hidden = true,
        "connected" => {
            sel.visible = true;
            sel.hidden = true;
        }
        "this" => sel.this = true,
        "known" => sel.known = true,
        _ => return Err(Exception::badarg_no_interner()),
    }
    Ok(())
}

/// Build the `nodes/1` result list for the given selection.
///
/// Uses the node pool snapshot from `dreamvm_bif_erlang::lifecycle` which the
/// daemon pushes after each `DreamNode::poll_all`. For `this` / `known`,
/// appends the local node atom (read from `IS_ALIVE_OVERRIDE` + the live node
/// atom seed; falls back to `nonode@nohost`).
///
/// Deduplication is not performed (matching OTP, which deduplicates only within
/// each category by the dist-entry uniqueness invariant, not across categories).
fn collect_nodes_list(sel: &NodeSelection) -> Result<Term, Exception> {
    use crate::lifecycle;

    let mut names: Vec<String> = Vec::new();

    // `known` expands to all categories: visible + hidden + this.
    let effective_visible = sel.visible || sel.known;
    let effective_hidden = sel.hidden || sel.known;
    let effective_this = sel.this || sel.known;

    if effective_visible {
        names.extend(lifecycle::read_visible_peers_bif());
    }
    if effective_hidden {
        names.extend(lifecycle::read_hidden_peers_bif());
    }
    if effective_this {
        // Use the live node atom when one has been seeded (distributed node);
        // fall back to `nonode@nohost` (non-distributed).
        // OTP `dist.c::nodes` always adds `erts_this_dist_entry->sysname` for
        // `this`/`known`.
        let local_atom = lifecycle::local_node_term();
        // Avoid adding a duplicate if `local_atom` somehow already appears in
        // the peer list (should never happen -- a node is not its own peer, but
        // `known` in OTP can surface `nonode@nohost` from the not-connected
        // dist-entry table on a non-distributed node). OTP returns it; we do
        // too.
        let local_name = match local_atom.view() {
            ReprView::Atom(a) => Some(a.atom().as_str().to_owned()),
            _ => None,
        };
        if let Some(n) = local_name {
            names.push(n);
        }
    }

    // Build a proper Erlang list from the collected names (in the order OTP
    // would enumerate: visible first, then hidden, then this -- matching
    // dist.c's loop order: `this`, `visible`, `hidden`, `not_connected`).
    // We prepend in reverse to produce the right order with a single pass.
    let result = names.iter().rev().fold(Term::nil(), |acc, name| {
        let atom_term = match erly_symbols::Atom::from_utf8(name.as_bytes()) {
            Ok(a) => Term::atom(a),
            // Node names are always valid atom bytes (they came from DREAM's
            // own atom table); any failure would be a bug. Substitute a
            // placeholder rather than panic.
            Err(_) => return acc,
        };
        Term::cons(atom_term, acc)
    });
    Ok(result)
}

/// `erlang:nodes/2` -- connected nodes with per-node info.
///
/// `nodes(Type, InfoOpts)` returns `[{Node, InfoMap}]` where `InfoOpts` is a
/// map with optional boolean keys `connection_id` and `node_type`. Each
/// requested key contributes one entry to the per-node info map (omitted
/// keys are not present).
///
/// For peer nodes:
/// - `connection_id => 0` -- DREAM does not yet track per-connection IDs;
///   OTP returns a `Uint32` counter from the dist entry. Returns `0` as a
///   placeholder (not `undefined`, which is reserved for the self-entry).
/// - `node_type => visible | hidden` -- per OTP, the type matches how the
///   peer is enumerated.
///
/// For the local node (when `this` or `known` selects it):
/// - `connection_id => undefined` -- OTP encodes self's cid as `~((Uint32) 0)`
///   and translates to `undefined` (`dist.c::nodes_2` lines 6357-6361).
/// - `node_type => this` -- OTP always assigns `this` to the self-entry.
///
/// `InfoOpts` validity is enforced per OTP: must be a map; keys must be
/// `connection_id` / `node_type` (any other key is badarg); values must
/// be booleans. The map may be empty (`#{}`) -- the BIF still returns
/// the `{Node, #{}}` shape but with no info keys.
///
/// OTP source: `erts/emulator/beam/dist.c::nodes_2` / `nodes()`.
#[dreamvm_bif_macro::bif(module = "erlang", name = "nodes", arity = 2, cost = 1)]
pub fn bif_nodes_2(arg: Term, opts: Term) -> Result<Term, Exception> {
    // Enforce InfoOpts is a map (the OTP-faithful badarg shape).
    let pairs_owned: Option<std::borrow::Cow<'_, [(Term, Term)]>> = match opts.view() {
        ReprView::Map(sm) => Some(std::borrow::Cow::Borrowed(sm.as_slice())),
        ReprView::HamtMap(hamt) => {
            let mut v: Vec<(Term, Term)> =
                hamt.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
            v.sort_by(|(ak, _), (bk, _)| ak.cmp(bk));
            Some(std::borrow::Cow::Owned(v))
        }
        _ => None,
    };
    let pairs = match pairs_owned {
        Some(p) => p,
        None => return Err(Exception::badarg_no_interner()),
    };

    // Walk InfoOpts. OTP only accepts `connection_id` and `node_type`;
    // any other key, any non-boolean value, or duplicate keys all
    // trip the `no_opts != map_size(options)` check at dist.c:6323.
    let mut want_connection_id = false;
    let mut want_node_type = false;
    let mut consumed = 0;
    for (k, v) in pairs.iter() {
        let key_name = match k.view() {
            ReprView::Atom(a) => a.atom().as_str(),
            _ => return Err(Exception::badarg_no_interner()),
        };
        let value_bool = match v.view() {
            ReprView::Atom(a) => match a.atom().as_str() {
                "true" => true,
                "false" => false,
                _ => return Err(Exception::badarg_no_interner()),
            },
            _ => return Err(Exception::badarg_no_interner()),
        };
        match key_name {
            "connection_id" => {
                want_connection_id = value_bool;
                consumed += 1;
            }
            "node_type" => {
                want_node_type = value_bool;
                consumed += 1;
            }
            _ => return Err(Exception::badarg_no_interner()),
        }
    }
    if consumed != pairs.len() {
        // Duplicate keys in the map would be folded by the map constructor,
        // but check defensively so a malformed-but-not-rejected map can't
        // sneak through.
        return Err(Exception::badarg_no_interner());
    }

    // Parse type argument.
    let sel = parse_node_type_arg(&arg)?;

    // Build the result list. OTP iterates: this first, then visible, then
    // hidden, then not-connected (for known). Each entry is `{Node, InfoMap}`.
    use crate::lifecycle;
    let mut entries: Vec<Term> = Vec::new();

    let effective_visible = sel.visible || sel.known;
    let effective_hidden = sel.hidden || sel.known;
    let effective_this = sel.this || sel.known;

    // `this` entry first (matches OTP dist.c loop order).
    if effective_this {
        let local_term = lifecycle::local_node_term();
        let mut info_pairs: Vec<(Term, Term)> = Vec::with_capacity(2);
        if want_connection_id {
            // OTP: self entry's cid is ~((Uint32) 0) -> `undefined`.
            info_pairs.push((atom_named("connection_id"), atom_undefined()));
        }
        if want_node_type {
            info_pairs.push((atom_named("node_type"), atom_named("this")));
        }
        let info_map = Term::map_from_pairs(info_pairs);
        entries.push(Term::tuple(vec![local_term, info_map]));
    }

    // Visible peers.
    if effective_visible {
        for (name, cid) in lifecycle::read_visible_peers_with_ids_bif() {
            let node_term = match erly_symbols::Atom::from_utf8(name.as_bytes()) {
                Ok(a) => Term::atom(a),
                Err(_) => continue,
            };
            let mut info_pairs: Vec<(Term, Term)> = Vec::with_capacity(2);
            if want_connection_id {
                // Real connection_id from the physical connection counter.
                // OTP returns a Uint32; DREAM uses u64 internally but clamps
                // to i64 for Term::Int (fits; connection counts never reach 2^63).
                info_pairs.push((atom_named("connection_id"), Term::int(cid as i64)));
            }
            if want_node_type {
                info_pairs.push((atom_named("node_type"), atom_named("visible")));
            }
            let info_map = Term::map_from_pairs(info_pairs);
            entries.push(Term::tuple(vec![node_term, info_map]));
        }
    }

    // Hidden peers.
    if effective_hidden {
        for (name, cid) in lifecycle::read_hidden_peers_with_ids_bif() {
            let node_term = match erly_symbols::Atom::from_utf8(name.as_bytes()) {
                Ok(a) => Term::atom(a),
                Err(_) => continue,
            };
            let mut info_pairs: Vec<(Term, Term)> = Vec::with_capacity(2);
            if want_connection_id {
                info_pairs.push((atom_named("connection_id"), Term::int(cid as i64)));
            }
            if want_node_type {
                info_pairs.push((atom_named("node_type"), atom_named("hidden")));
            }
            let info_map = Term::map_from_pairs(info_pairs);
            entries.push(Term::tuple(vec![node_term, info_map]));
        }
    }

    // Build the proper list from the entries vec.
    let result = entries
        .into_iter()
        .rev()
        .fold(Term::nil(), |acc, entry| Term::cons(entry, acc));
    Ok(result)
}

// ---------------------------------------------------------------------------
// erlang:monitor_node/{2,3} -- per-process node-down monitoring.
//
// Both arities are `wants_process = true` so they can deliver `{nodedown,
// Node}` directly into the caller's mailbox when the target node is not the
// local node. Implementations live in `crate::process`.
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// erlang:system_flag/2 -- VM-global system flags.
// ---------------------------------------------------------------------------

/// `erlang:system_flag/2` -- set a VM-wide system flag.
///
/// Full OTP BIF (`bif.c` `system_flag_2`). Flags implemented:
///
/// - `fullsweep_after` -- VM-wide default major-GC trigger (after N minor
///   GCs). Stored in `SpawnDefaults`; applied to processes spawned after
///   the change. Returns the previous integer value.
///   OTP: clamps to `u16::MAX` internally (`Uint16 nval`).
///
/// - `min_heap_size` -- VM-wide default minimum heap size in term slots.
///   Stored in `SpawnDefaults`; affects subsequently spawned processes.
///   Returns the previous integer value.
///
/// - `min_bin_vheap_size` -- VM-wide default binary virtual heap minimum.
///   Rounded through OTP's heap-size table, stored in `SpawnDefaults`, and
///   applied to subsequently spawned processes. Returns the previous rounded
///   integer value.
///
/// - `backtrace_depth` -- maximum stacktrace frames in exception stacktraces.
///   Stored in `SpawnDefaults`. Capped at 128 (OTP's `MAX_BACKTRACE_SIZE`).
///   Returns the previous integer value.
///
/// - `multi_scheduling` -- block / unblock multi-scheduler operation.
///   Suspension is not implemented. `block` and `block_normal` return
///   `blocked`; `unblock` and `unblock_normal` return `enabled`. This preserves
///   the accepted compatibility return shape but does not stop sibling
///   schedulers.
///
/// - `dirty_cpu_schedulers_online` -- set the VM's dirty-CPU compatibility
///   online count. Accepts positive integers no greater than either the fixed
///   dirty-CPU count or the current normal online count, returns the prior
///   value, and updates `system_info(dirty_cpu_schedulers_online)`. DREAM has
///   no separate dirty-CPU execution pool; this is compatibility state only.
///
/// - `schedulers_online` -- runtime-adjustable online scheduler count.
///   Values from one through the VM's configured scheduler count are accepted;
///   values outside that range raise `badarg`. Returns the prior online count.
///   OTP: `bif.c::system_flag_2` `am_schedulers_online` ->
///   `erts_set_schedulers_online`.
///
/// - `cpu_topology` -- set the CPU topology used by the scheduler bind logic.
///   Deprecated in OTP 17, removed in OTP 18, but still present in some
///   Erlang code that probes the VM. DREAM has no scheduler binding; any
///   term is accepted and the prior value is returned.
///   OTP: `bif.c::system_flag_2` `cpu_topology` -> `erts_set_cpu_topology`.
///   The value is stored per VM for honest read-back; DREAM does not currently
///   use it to bind scheduler threads.
///
/// - `microstate_accounting` -- enable/disable/reset per-thread microstate
///   accounting (`msacc`). Accepted values: `true`, `false`, `reset`. Returns
///   the prior enabled boolean and toggles the real per-VM counters (see
///   `crate::msacc`): enabling/`reset` clear the accumulators, the scheduler
///   slot loop accumulates while enabled, and `statistics(microstate_
///   accounting)` gathers the per-scheduler list.
///   OTP: `bif.c::system_flag_2` `am_microstate_accounting` (conditional on
///   `ERTS_ENABLE_MSACC`).
///
/// - `system_logger` -- stores the VM's system-level log destination and
///   returns the prior value.
///
/// The retired `error_logger` key is not an OTP system flag. Calls with that
/// key raise `badarg` with the `badopt` cause; the `error_logger` option inside
/// `max_heap_size` remains a separate supported key.
///
/// All other flags raise `badarg`, matching OTP's runtime behaviour for
/// unknown flags.
///
/// OTP source: `erts/emulator/beam/bif.c::system_flag_2`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(
    module = "erlang",
    name = "system_flag",
    arity = 2,
    cost = 2,
    wants_process = true
)]
pub fn bif_system_flag_2(
    _caller: &dreamvm_term::Pid,
    flag: Term,
    value: Term,
    table: &mut dreamvm_process::ResidentOps<'_>,
) -> Result<Term, Exception> {
    match flag.view() {
        ReprView::Atom(a) => {
            let name = a.atom().as_str();
            match name {
                // ----------------------------------------------------------
                // Spawn-defaults flags: stored in SpawnDefaults, affecting
                // all processes spawned after the change.
                // ----------------------------------------------------------
                "fullsweep_after" => {
                    // Value must be a non-negative integer.
                    // OTP clamps to u16::MAX: `Uint16 nval = (n > (Sint)((Uint16)-1))
                    //   ? ((Uint16)-1) : ((Uint16)n)`.
                    let n = term_to_non_neg_integer(&value)?;
                    let clamped = n.min(u16::MAX as i64) as u32;
                    let prev = table.set_default_fullsweep_after(clamped);
                    Ok(Term::from(prev as i64))
                }

                "min_heap_size" => {
                    let n = term_to_non_neg_integer(&value)?;
                    let prev = table.set_default_min_heap_size(n as usize);
                    Ok(Term::from(prev as i64))
                }

                "min_bin_vheap_size" => {
                    let n = term_to_non_neg_integer(&value)?;
                    let prev = table.set_default_min_bin_vheap_size(n as usize);
                    Ok(Term::from(prev as i64))
                }

                "backtrace_depth" => {
                    // OTP: `MAX_BACKTRACE_SIZE` is 128 (`error.h`).
                    const MAX_BACKTRACE_SIZE: usize = 128;
                    let n = term_to_non_neg_integer(&value)?;
                    let capped = (n as usize).min(MAX_BACKTRACE_SIZE);
                    let prev = table.set_default_backtrace_depth(capped);
                    Ok(Term::from(prev as i64))
                }

                // ----------------------------------------------------------
                // max_heap_size -- VM-wide default max heap size for new spawns.
                //
                // OTP: `bif.c::system_flag_2` `am_max_heap_size` ->
                // `erts_max_heap_size` (erl_gc.c:3793) parses an integer or the
                // `#{size, kill, error_logger, include_shared_binaries}` map,
                // then validates `size < H_MIN_SIZE && size != 0 -> badarg`.
                // Stores the new default in `H_MAX_SIZE` / `H_MAX_FLAGS`
                // (DREAM: SpawnDefaults, applied to subsequently spawned
                // processes) and returns the PRIOR value as the 4-key map via
                // `erts_max_heap_size_map` (erl_gc.c:3776).
                //
                // Verified live vs OTP 29.0.5: default prior
                // `#{error_logger => true, include_shared_binaries => false,
                //    kill => true, size => 0}`; `size` below the current
                // min_heap_size floor (and nonzero) -> badarg; a map with no
                // `size` key -> badarg.
                // ----------------------------------------------------------
                "max_heap_size" => {
                    let (new_size, new_kill, new_log, new_incl) = parse_max_heap_size(&value)?;
                    // H_MIN_SIZE floor: the current VM-wide min_heap_size default.
                    let h_min = table.default_min_heap_size();
                    if new_size != 0 && new_size < h_min {
                        return Err(Exception::badarg_no_interner());
                    }
                    let (prev_size, prev_kill, prev_log, prev_incl) =
                        table.set_default_max_heap(new_size, new_kill, new_log, new_incl);
                    Ok(build_max_heap_size_prior_map(
                        prev_size, prev_kill, prev_log, prev_incl,
                    ))
                }

                // ----------------------------------------------------------
                // Multi-scheduling suspension remains unsupported.
                // ----------------------------------------------------------
                "multi_scheduling" => {
                    // Accepted values: block | unblock | block_normal | unblock_normal.
                    // Compatibility return shape only: block* returns `blocked`
                    // / `blocked_normal`; unblock* returns `enabled`. DREAM does
                    // not suspend sibling schedulers here.
                    // Invalid value -> badarg.
                    match value.view() {
                        ReprView::Atom(a) => match a.atom().as_str() {
                            "block" => Ok(atom_named("blocked")),
                            "block_normal" => Ok(atom_named("blocked_normal")),
                            "unblock" | "unblock_normal" => Ok(atom_named("enabled")),
                            _ => Err(Exception::badarg_no_interner()),
                        },
                        _ => Err(Exception::badarg_no_interner()),
                    }
                }

                "dirty_cpu_schedulers_online" => {
                    // OTP's dirty-only `erts_set_schedulers_online` accepts
                    // 1..=min(dirty_cpu_schedulers, schedulers_online), swaps
                    // the online cell, and returns its prior value. DREAM has
                    // no separate dirty worker pool, so this per-VM cell is
                    // observable compatibility state and does not park or
                    // activate worker threads.
                    let n = term_to_non_neg_integer(&value)?;
                    let prior = crate::vm_registries::with_current_or_fallback(|vm| {
                        use std::sync::atomic::Ordering;
                        let dirty_total = vm.dirty_cpu_schedulers.load(Ordering::Relaxed).max(1);
                        let normal_online = vm.online_schedulers.load(Ordering::Relaxed).max(1);
                        let max_online = dirty_total.min(normal_online) as i64;
                        if n < 1 || n > max_online {
                            return None;
                        }
                        Some(
                            vm.dirty_cpu_schedulers_online
                                .swap(n as usize, Ordering::AcqRel)
                                as i64,
                        )
                    });
                    match prior {
                        Some(p) => Ok(Term::from(p)),
                        None => Err(Exception::badarg_no_interner()),
                    }
                }

                // ----------------------------------------------------------
                // outstanding_system_requests_limit -- max in-flight system
                // requests (used by `erts_internal:request_system_task` back-
                // pressure). Runtime-adjustable knob.
                //
                // OTP: `bif.c::system_flag_2`
                // `am_outstanding_system_requests_limit` ->
                // `erts_set_outstanding_system_requests_limit`
                // (beam_bif_load.c:114): rejects `val < 1 || val >
                // ERTS_MAX_PROCESSES` (returns 0 -> badarg), else stores it and
                // returns the PRIOR limit as a small integer.
                // ERTS_MAX_PROCESSES = (1 << 27) - 1 = 134_217_727 (erl_ptab.h);
                // the default limit is 64.
                //
                // Verified live vs OTP 29.0.5: default prior = 64; 0 / -1 /
                // 134_217_728 -> badarg; 134_217_727 accepted.
                //
                // Self-contained store: no read side exists yet
                // (system_info(outstanding_system_requests_limit) is a separate
                // unimplemented key -- SEAM for a future read lane).
                // ----------------------------------------------------------
                "outstanding_system_requests_limit" => {
                    const ERTS_MAX_PROCESSES: i64 = (1 << 27) - 1;
                    let n = term_to_non_neg_integer(&value)?;
                    if !(1..=ERTS_MAX_PROCESSES).contains(&n) {
                        return Err(Exception::badarg_no_interner());
                    }
                    let prev = crate::vm_registries::with_current_or_fallback(|vm| {
                        vm.system_flags
                            .swap_outstanding_system_requests_limit(n as usize)
                    });
                    Ok(Term::from(prev as i64))
                }

                // ----------------------------------------------------------
                // schedulers_online -- runtime-adjustable online scheduler count.
                //
                // OTP: `bif.c::system_flag_2` `am_schedulers_online` calls
                // `erts_set_schedulers_online`, which validates the request,
                // suspends/resumes the delta of scheduler threads, and returns the
                // PREVIOUS online count as a small integer.
                //
                // Validation (verified live vs the mise-pinned OTP 29.0.5 at
                // `+S 4`): `erts_set_schedulers_online` (erl_process.c:8241-8246)
                // returns ERTS_SCHDLR_SSPND_EINVAL (-> badarg) for `N < 1` and
                // for `N > erts_no_schedulers`. A non-integer / negative value is
                // likewise badarg. `system_flag(schedulers_online, K)` returns
                // the prior online count; `system_info(schedulers_online)` then
                // reflects `K`; `system_info(schedulers)` (the total) is
                // UNCHANGED. Probe at `+S 4`: set 2 -> prior 4, online now 2;
                // set 1 -> prior 2, online now 1; 0 / -1 / 5 / foo -> badarg.
                //
                // DREAM validates against the fixed total, stores the new online
                // count, and returns the prior value. Under pinned residency it
                // cannot suspend a complete owner, so every physical scheduler
                // continues its ordinary drive loop. The count is reporting and
                // configuration state until owner-granted transfer exists.
                // `system_info(schedulers_online)` reads the live atomic, including
                // later in this same reduction slot.
                //
                // OTP also adjusts `dirty_cpu_schedulers_online`
                // proportionally (`dirty_no = dirty_online*onln_pct/100`, with
                // a floor of one). DREAM applies that transition to its
                // compatibility readback cell without changing worker
                // execution topology.
                //
                // OTP reference: erts/emulator/beam/bif.c::system_flag_2
                // (am_schedulers_online, ERTS_SCHDLR_SSPND_DONE path);
                // erl_process.c::erts_set_schedulers_online (8241-8246 EINVAL,
                // 8296-8301 prior-count return).
                // ----------------------------------------------------------
                "schedulers_online" => {
                    // badarg on non-integer / negative before touching state.
                    let n = term_to_non_neg_integer(&value)?;
                    // Validate against the fixed total and swap the online cell
                    // in a single borrow so validation and the store never race
                    // a concurrent reader across the two atomics. Returns the
                    // prior online count, or `None` when out of range (badarg).
                    let prior = crate::vm_registries::with_current_or_fallback(|vm| {
                        use std::sync::atomic::Ordering;
                        let total = vm.total_schedulers.load(Ordering::Relaxed).max(1) as i64;
                        if n < 1 || n > total {
                            return None;
                        }
                        let prior = vm.online_schedulers.swap(n as usize, Ordering::AcqRel);
                        if prior != n as usize {
                            let dirty_total =
                                vm.dirty_cpu_schedulers.load(Ordering::Relaxed).max(1);
                            let dirty_online = vm
                                .dirty_cpu_schedulers_online
                                .load(Ordering::Relaxed)
                                .max(1);
                            let total_pct = dirty_total * 100 / total as usize;
                            let online_pct = n as usize * total_pct / prior.max(1);
                            let adjusted = (dirty_online * online_pct / 100)
                                .max(1)
                                .min(dirty_total)
                                .min(n as usize);
                            vm.dirty_cpu_schedulers_online
                                .store(adjusted, Ordering::Release);
                        }
                        Some(prior as i64)
                    });
                    match prior {
                        Some(p) => Ok(Term::from(p)),
                        None => Err(Exception::badarg_no_interner()),
                    }
                }

                // ----------------------------------------------------------
                // cpu_topology -- CPU topology for scheduler binding.
                //
                // OTP: deprecated since OTP 17, scheduled for removal in
                // OTP 18 (the warning in bif.c is still present). Calls
                // `erts_set_cpu_topology`; valid values are lists or
                // `undefined`. DREAM has no scheduler binding; accept any
                // term and return the prior value.
                //
                // OTP reference: erts/emulator/beam/bif.c::system_flag_2,
                // "cpu_topology" branch (~line 5254).
                // ----------------------------------------------------------
                "cpu_topology" => {
                    // STUB: stored for honest read-back; DREAM has no CPU binding.
                    Ok(crate::vm_registries::with_current_or_fallback(|vm| {
                        vm.system_flags.swap_cpu_topology(&value)
                    }))
                }

                // ----------------------------------------------------------
                // scheduler_bind_type -- store the CPU-bind order, return the
                // PRIOR order; the read side is
                // `erlang:system_info(scheduler_bind_type)`.
                //
                // OTP: `bif.c::system_flag_2` "scheduler_bind_type" ->
                // `erts_bind_schedulers` (erl_cpu_topology.c:714). On a machine
                // with CPU-binding support + a detected topology (this box and
                // DREAM's Linux differential target), OTP accepts every valid
                // bind-type atom, stores it, and returns the previous bind order.
                //
                // The bind order is a stored configuration value with no
                // observable CPU-placement effect at N=1: OTP's own
                // `system_info(scheduler_bindings)` reads `{unbound}` at N=1
                // regardless of the bind type (verified live vs OTP 29.0.5). So
                // DREAM has no OS-affinity binding. The stored configuration
                // reproduces the N=1 observable (store / return-prior /
                // read-back), while N>1 placement remains unsupported.
                //
                // `default_bind` is NOT topology-derived: OTP `#define`s
                // `ERTS_CPU_BIND_DEFAULT_BIND` as a compile-time alias of
                // `ERTS_CPU_BIND_THREAD_NO_NODE_PROCESSOR_SPREAD`
                // (erl_cpu_topology.c:82). The canonical cell in `dreamvm-process`
                // normalises `default_bind` to `thread_no_node_processor_spread`
                // on store, matching OTP's read-back and next-call prior exactly.
                //
                // A non-atom value or an unrecognised bind-type atom is `badarg`
                // (OTP's final `else` in `erts_bind_schedulers`).
                // ----------------------------------------------------------
                "scheduler_bind_type" => match value.view() {
                    ReprView::Atom(a) => {
                        match dreamvm_process::set_scheduler_bind_type(a.atom().as_str()) {
                            Some(prior) => Ok(atom_named(prior)),
                            None => Err(Exception::badarg_no_interner()),
                        }
                    }
                    _ => Err(Exception::badarg_no_interner()),
                },

                // ----------------------------------------------------------
                // microstate_accounting -- per-scheduler msacc counters.
                //
                // OTP: conditional on `ERTS_ENABLE_MSACC`; values are
                // `true`, `false`, or `reset`. Returns the previous enabled
                // state as a boolean. Enabling and `reset` both clear the
                // accumulated counters (`erl_msacc.c::erts_msacc_set_status` /
                // `reset_msacc`).
                //
                // DREAM accounts per-scheduler thread-state time at the slot
                // boundary (see `crate::msacc`); the flag + counters live on
                // the per-VM `VmRegistries`. The scheduler slot loop reads the
                // flag (one `Relaxed` load) and only accumulates when enabled,
                // so the disabled default is zero-cost (OTP's contract).
                //
                // OTP reference: erts/emulator/beam/bif.c::system_flag_2
                // (`am_microstate_accounting` branch, inside
                // `#ifdef ERTS_ENABLE_MSACC`).
                // ----------------------------------------------------------
                "microstate_accounting" => {
                    // Valid values: true | false | reset. `reset` -> None
                    // (leave the enable flag, clear the counters).
                    let new_state = match value.view() {
                        ReprView::Atom(a) => match a.atom().as_str() {
                            "true" => Some(true),
                            "false" => Some(false),
                            "reset" => None,
                            _ => return Err(Exception::badarg_no_interner()),
                        },
                        _ => return Err(Exception::badarg_no_interner()),
                    };
                    let prev = crate::msacc::set_enabled(new_state);
                    Ok(bool_term(prev))
                }

                // ----------------------------------------------------------
                // scheduler_wall_time -- per-scheduler busy-time vs wall-time.
                //
                // OTP: `system_flag(scheduler_wall_time, Boolean)` enables /
                // disables per-scheduler wall-time accounting and returns the
                // previous boolean. In OTP this routes through pure Erlang
                // (`erlang.erl` -> `erts_internal:system_flag_scheduler_wall_time/1`
                // -> `kernel_refc:scheduler_wall_time/1`) which refcounts the
                // enablement per enabling-process; the underlying per-scheduler
                // records live in `erl_process.c`.
                //
                // DREAM accounts per-scheduler busy microseconds at the slot
                // boundary (see `crate::scheduler_wall_time`); the flag +
                // accumulators live on the per-VM `VmRegistries`. The scheduler
                // slot loop reads the flag (one `Relaxed` load) and only
                // accumulates when enabled, so the disabled default is zero-cost.
                // DREAM uses a simple VM-global enable (last writer wins) rather
                // than OTP's per-process refcount: single-tenant, no adversarial
                // second enabler to refcount against (the same simplification as
                // `microstate_accounting`).
                //
                // Read back via `erlang:statistics(scheduler_wall_time)`.
                //
                // OTP reference: erts/preloaded/src/erlang.erl::system_flag/2
                // (`scheduler_wall_time` clause); erts_internal.erl::
                // system_flag_scheduler_wall_time/1; erl_process.c (records).
                // ----------------------------------------------------------
                "scheduler_wall_time" => {
                    // Value must be a boolean atom; anything else is badarg.
                    let enable = match value.view() {
                        ReprView::Atom(a) => match a.atom().as_str() {
                            "true" => true,
                            "false" => false,
                            _ => return Err(Exception::badarg_no_interner()),
                        },
                        _ => return Err(Exception::badarg_no_interner()),
                    };
                    let prev = crate::scheduler_wall_time::set_enabled(enable);
                    Ok(bool_term(prev))
                }

                // ----------------------------------------------------------
                // sequential_tracer -- the node-global seq_trace system tracer.
                //
                // `seq_trace:set_system_tracer/1` calls
                // `erlang:system_flag(sequential_tracer, Tracer)`. `Tracer` is a
                // pid (the tracer process) or `false` to clear it. Returns the
                // prior tracer pid, or `false` when none was set.
                //
                // OTP source: `bif.c::system_flag_2` `am_sequential_tracer` ->
                // `erts_set_system_seq_tracer` (`erl_trace.c:449`).
                // ----------------------------------------------------------
                "sequential_tracer" => {
                    // Accept a pid (set) or `false` (clear). Tracer modules and
                    // ports are v0.6-OUT here (single-tenant; the pid tracer is
                    // what `seq_trace:set_system_tracer/1` installs in practice).
                    let new_tracer = match value.view() {
                        ReprView::Pid(p)
                            if p.local_parts(table.identity_domain()).is_some()
                                && table.is_alive_observed(p) =>
                        {
                            Some(p.clone())
                        }
                        ReprView::Atom(a) if a.atom().as_str() == "false" => None,
                        _ => return Err(Exception::badarg_no_interner()),
                    };
                    let prev = crate::seq_trace::set_system_seq_tracer(new_tracer);
                    Ok(match prev {
                        Some(pid) => Term::pid(pid),
                        None => atom_false(),
                    })
                }

                // ----------------------------------------------------------
                // reset_seq_trace -- clear every process's seq_trace token.
                //
                // `seq_trace:reset_trace/0` calls
                // `erlang:system_flag(reset_seq_trace, true)`. OTP walks the
                // whole process table, sets each `seq_trace_token = NIL`, zeros
                // the serial clock/lastcnt, and drops the tokens queued on
                // in-flight messages, then returns `true`. The flag value is
                // ignored (OTP does not type-check arg 2 on this arm).
                //
                // OTP source: `bif.c::system_flag_2` `am_reset_seq_trace`.
                // ----------------------------------------------------------
                "reset_seq_trace" => {
                    table.clear_all_seq_trace_tokens();
                    Ok(atom_true())
                }

                // ----------------------------------------------------------
                // trace_control_word -- the VM-global 32-bit word behind the
                // match-spec `set_tcw` / `get_tcw` PAM opcodes.
                //
                // OTP: `bif.c::system_flag_2` `am_trace_control_word` ->
                // `db_set_trace_control_word` (erl_db_util.c:1091): parses the
                // value as a Uint that must fit in 32 bits (`val != (Uint32)val`
                // -> badarg), stores it with an atomic xchg, and returns the
                // PRIOR 32-bit word as an integer. The store is the VM-global
                // cell in `dreamvm-process`; the read side
                // (`erlang:system_info(trace_control_word)` + the match-spec
                // `get_tcw` opcode) reads the SAME cell via
                // `dreamvm_process::trace_control_word()`. That read side is
                // owned by the interp match-spec lane (SEAM).
                //
                // Verified live vs OTP 29.0.5: fresh prior = 0; after set(5),
                // system_info(trace_control_word) = 5; 2^32 and negatives ->
                // badarg; 2^32-1 accepted.
                // ----------------------------------------------------------
                "trace_control_word" => {
                    let n = term_to_non_neg_integer(&value)?;
                    if n > u32::MAX as i64 {
                        return Err(Exception::badarg_no_interner());
                    }
                    let prev = dreamvm_process::set_trace_control_word(n as u32);
                    Ok(Term::from(prev as i64))
                }

                // ----------------------------------------------------------
                // time_offset -- `system_flag(time_offset, finalize)` finalizes
                // the Erlang monotonic time offset (single-time-warp mode).
                //
                // OTP: `bif.c::system_flag_2` `am_time_offset` +
                // `ERTS_IS_ATOM_STR("finalize", ...)` -> `erts_finalize_time_offset`
                // (erl_time_sup.c:1358). The result is mode-dependent:
                //   no_time_warp     -> final
                //   single_time_warp -> preliminary (first finalize) | final
                //   multi_time_warp  -> volatile (offset is always live; nothing
                //                        to finalize)
                // DREAM runs in `multi_time_warp` mode (see
                // system_info(time_warp_mode)), so finalize reports `volatile`
                // with no finalization substrate required. Verified live vs OTP
                // 29.0.5 (multi_time_warp) = volatile.
                //
                // Only the `finalize` value is defined; any other value falls
                // through to badarg (OTP's `else if` requires the atom
                // `finalize`, otherwise the unknown-flag badarg fires).
                // ----------------------------------------------------------
                "time_offset" => match value.view() {
                    ReprView::Atom(a) if a.atom().as_str() == "finalize" => {
                        Ok(atom_named("volatile"))
                    }
                    _ => Err(Exception::badarg_no_interner()),
                },

                // ----------------------------------------------------------
                // system_logger -- where the EMULATOR sends the log events it
                // generates itself (uncaught-error crash reports, GC warnings).
                //
                // `kernel`'s `logger_proxy` owns this flag: it claims the role
                // in `init/1`, releases it to `undefined` while in drop mode or
                // after an overload kill, and hands it back to `whereis(logger)`
                // on an ordinary terminate. `erlang:system_info(system_logger)`
                // reads it back, which is how `logger_proxy_SUITE` proves the
                // proxy restarted.
                //
                // Exactly three value shapes are accepted -- the atom `logger`,
                // the atom `undefined`, or a LOCAL pid. Anything else is
                // `badarg`, including a remote pid: the emulator's system
                // message dispatcher can only enqueue into a local mailbox.
                //
                // OTP: `bif.c::system_flag_2` `system_logger` ->
                // `erl_trace.c::erts_set_system_logger`, which returns
                // `THE_NON_VALUE` (-> `badarg`) for anything outside that set.
                // ----------------------------------------------------------
                "system_logger" => {
                    match value.view() {
                        ReprView::Atom(a)
                            if matches!(a.atom().as_str(), "logger" | "undefined") => {}
                        ReprView::Pid(p) if p.local_parts(table.identity_domain()).is_some() => {}
                        _ => return Err(Exception::badarg_no_interner()),
                    }
                    Ok(crate::vm_registries::with_current_or_fallback(|vm| {
                        vm.system_flags.swap_system_logger(&value)
                    }))
                }

                // OTP 29 has no `error_logger` system flag. Reject the old
                // DREAM read-back extension with OTP's bad-option cause.
                "error_logger" => Err(os_badopt()),

                _ => Err(Exception::badarg_no_interner()),
            }
        }
        _ => Err(Exception::badarg_no_interner()),
    }
}

/// Parse the `erlang:system_flag(max_heap_size, V)` value: either a
/// non-negative small integer or a `#{size, kill, error_logger,
/// include_shared_binaries}` map. Returns
/// `(size, kill, error_logger, include_shared_binaries)`.
///
/// Mirrors OTP `erl_gc.c::erts_max_heap_size` (erl_gc.c:3793): the integer form
/// resets the flags to the VM defaults (`H_MAX_FLAGS`: kill + error_logger on,
/// include-shared-binaries off); the map form requires a non-negative
/// small-integer `size` key and validates each optional flag as exactly
/// `true` / `false`. Any deviation is `badarg`. Unknown map keys are ignored
/// (OTP probes only the four known keys via `erts_maps_get`).
fn parse_max_heap_size(value: &Term) -> Result<(usize, bool, bool, bool), Exception> {
    match value.view() {
        ReprView::Int(n) if n >= 0 => Ok((n as usize, true, true, false)),
        ReprView::Map(_) | ReprView::HamtMap(_) => {
            // `size` is mandatory and must be a non-negative small integer.
            let size = match max_heap_map_get(value, "size") {
                Some(s) => match s.view() {
                    ReprView::Int(n) if n >= 0 => n as usize,
                    _ => return Err(Exception::badarg_no_interner()),
                },
                None => return Err(Exception::badarg_no_interner()),
            };
            let kill = max_heap_flag(value, "kill", true)?;
            let log = max_heap_flag(value, "error_logger", true)?;
            let incl = max_heap_flag(value, "include_shared_binaries", false)?;
            Ok((size, kill, log, incl))
        }
        _ => Err(Exception::badarg_no_interner()),
    }
}

/// Look up a key (by atom name) in a `max_heap_size` map term, across both the
/// flat-map and HAMT representations. Returns `None` when the key is absent.
fn max_heap_map_get(map: &Term, key: &str) -> Option<Term> {
    match map.view() {
        ReprView::Map(sm) => {
            for (k, v) in sm.iter() {
                if is_atom_named_val(k, key) {
                    return Some(v.clone());
                }
            }
            None
        }
        ReprView::HamtMap(h) => {
            for (k, v) in h.iter() {
                if is_atom_named_val(k, key) {
                    return Some(v.clone());
                }
            }
            None
        }
        _ => None,
    }
}

/// Read a boolean flag key from a `max_heap_size` map: absent -> `default`,
/// `true`/`false` -> the boolean, anything else -> `badarg` (OTP
/// `erts_max_heap_size` rejects a non-boolean flag value).
fn max_heap_flag(map: &Term, key: &str, default: bool) -> Result<bool, Exception> {
    match max_heap_map_get(map, key) {
        None => Ok(default),
        Some(v) if is_atom_named_val(&v, "true") => Ok(true),
        Some(v) if is_atom_named_val(&v, "false") => Ok(false),
        Some(_) => Err(Exception::badarg_no_interner()),
    }
}

/// Build the prior-value map returned by `system_flag(max_heap_size, _)`:
/// the 4-key `#{size, kill, error_logger, include_shared_binaries}` shape OTP
/// produces via `erts_max_heap_size_map` (erl_gc.c:3776). Map term equality is
/// representation-independent, so key order is irrelevant.
fn build_max_heap_size_prior_map(size: usize, kill: bool, log: bool, incl: bool) -> Term {
    Term::map_from_pairs(vec![
        (atom_named("size"), Term::from(size as i64)),
        (atom_named("kill"), bool_term(kill)),
        (atom_named("error_logger"), bool_term(log)),
        (atom_named("include_shared_binaries"), bool_term(incl)),
    ])
}

/// Extract a non-negative integer from a `Term`.
///
/// Returns the value as `i64` on success, or `badarg` if the term is not a
/// non-negative integer.
fn term_to_non_neg_integer(t: &Term) -> Result<i64, Exception> {
    match t.view() {
        ReprView::Int(n) if n >= 0 => Ok(n),
        ReprView::BigInt(b) => {
            use num_traits::ToPrimitive;
            match b.to_i64() {
                Some(n) if n >= 0 => Ok(n),
                _ => Err(Exception::badarg_no_interner()),
            }
        }
        _ => Err(Exception::badarg_no_interner()),
    }
}

/// `erlang:yield/0` - end the caller's current scheduler slot.
///
/// OTP's loader rewrites each external `yield/0` call form to `i_yield`. That
/// instruction publishes `true`, saves the next continuation, and returns to
/// the scheduler. The caller is placed last among runnable processes at its
/// priority; OTP does not promise that another process actually runs.
///
/// DREAM's default term path recognizes this exact MFA after dispatch, sets the
/// interpreter's reduction budget to zero, and yields at the next boundary.
/// The selected path uses the process-owned registration below: its rootless
/// typed effect publishes `true`, advances the exact ordinary continuation or
/// arms deferred tail return, and then ends the current scheduler slot.
///
/// OTP source: `erts/emulator/beam/emu/ops.tab` rewrites the external call
/// forms, while `trace_instrs.tab` defines the result and scheduling terminal.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "erlang", name = "yield", arity = 0, cost = 1)]
pub fn bif_yield_0() -> Result<Term, Exception> {
    Ok(atom_true())
}

/// Selected lexical `erlang:yield/0` implementation.
///
/// The body installs the fixed result before selecting its rootless scheduling
/// effect. Direct ProcessBIF settlement consumes both once, so returning to the
/// process resumes after this call rather than invoking it again.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(
    module = "erlang",
    name = "yield",
    arity = 0,
    cost = 1,
    wants_process = true
)]
pub fn bif_yield_0_selected<'call>(
    _caller: &dreamvm_term::Pid,
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    process: &mut ProcessBifContext<'_>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let outcome = match call.return_atom(args, erly_symbols::Atom::known("true")) {
        Ok(outcome) => outcome,
        Err(
            NativeCallInstallRejection::Allocation
            | NativeCallInstallRejection::Build(RegionSetTermBuildRejection::Allocation),
        ) => {
            return call
                .raise(ExceptionSpec::SystemLimit)
                .expect("a rejected true build leaves the exception terminal available");
        }
        Err(_) => {
            return call
                .raise(ExceptionSpec::RustPanic)
                .expect("an invalid yield terminal leaves the exception terminal available");
        }
    };
    process
        .select_yield()
        .expect("one selected process BIF installs at most one effect");
    outcome
}

// ---------------------------------------------------------------------------
// erlang:make_ref/0 -- create a unique reference.
// ---------------------------------------------------------------------------

/// `erlang:make_ref/0` -- create a globally unique reference.
///
/// Returns a `Ref` with the node atom (live name or `nonode@nohost`),
/// creation=0, and a monotonically increasing 64-bit counter mapped across
/// OTP's three ID words.
///
/// The counter is the single node-wide ref source in `dreamvm-term`
/// ([`dreamvm_term::next_ref_counter`]) shared with process monitor refs and
/// timer refs, so a `make_ref/0` call tag can never be byte-identical to a
/// live monitor or timer ref. The three-word ref format (`{id0, id1, id2}`)
/// is required by OTP's `NEWER_REFERENCE_EXT` wire format (REF_MAX_IDS = 5
/// since OTP 24). OTP limits the first word to 18 bits, keeps counter bits
/// 18..31 in word one, and puts the high 32 bits in word two.
///
/// The returned wrapper retains the current VM's identity domain. Its node and
/// creation project from that domain at observation or wire-encoding time.
///
/// OTP source: `bif.c` `make_ref_0` / `erts_make_ref_inplace`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(
    module = "erlang",
    name = "make_ref",
    arity = 0,
    cost = 1,
    wants_env = true
)]
pub fn bif_make_ref_0(env: &mut dyn EnvOps) -> Result<Term, Exception> {
    Ok(Term::reference(env.make_ref()))
}

/// Selected `erlang:make_ref/0` mints from the process owner's canonical VM
/// identity domain and installs the reference in the caller's destination.
/// A rejected destination build leaves the minted value unobservable; the
/// shared counter may skip that value without violating reference uniqueness.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(
    module = "erlang",
    name = "make_ref",
    arity = 0,
    cost = 1,
    wants_process = true
)]
pub fn bif_make_ref_0_selected<'call>(
    _caller: &dreamvm_term::Pid,
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    process: &mut ProcessBifContext<'_>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let reference = process.mint_reference();
    match call.return_built(args, &[], move |builder| {
        let reference = builder.reference(reference)?;
        builder.select(reference)
    }) {
        Ok(outcome) => outcome,
        Err(rejection) => call
            .raise(crate::arith::selected_install_exception(rejection))
            .expect("a rejected reference build leaves the exception terminal available"),
    }
}

// ---------------------------------------------------------------------------
// Process-dictionary BIFs (interpreter process authority)
//
// All seven pdict BIFs from OTP's bif.tab, erlang:get/{0,1}, put/2,
// erase/{0,1}, get_keys/{0,1}, are registered here even though their bodies
// cannot run: a stateless `#[bif]` body has no process handle, and the pdict
// lives on the interpreted process. Default `Term`-signature registrations
// serve lookup before the direct process intercepts. Selected lexical
// `NativeCall`/`BifArgs` registrations let `BifTable::is_pdict_bif` classify
// fixed Bif0/Bif1/Bif2 opcodes and provide the same exact registered row for
// external and dynamic direct-MFA calls.
// All selected forms retain operands and destination in the resident
// stateless holder, then the scheduler builds the result before the
// process-owned dictionary mutation and same-IP replay.
//
// The registrations exist for three reasons:
//
// 1. **`erlang:is_builtin/3` + `erlang:function_exported/3` BEAM compat.**
//    OTP returns `true` for all seven MFAs; both BIFs consult
//    `BIF_REGISTRY`, so every entry must exist (verified against the
//    pinned OTP 29.0.5).
// 2. **IR lowering.** The OTP compiler emits a `bif` opcode for
//    `erlang:get/1`; resolving it to a `BifRef` requires an entry or
//    lowering fails with `IrError::UnknownBif`.
// 3. **`BifTable::is_pdict_bif` completeness.** Selected opcode and call
//    dispatch is built from these registrations. A `gc_bif` carrying one is
//    rejected because OTP classifies no process-dictionary row as `gcbif`.
//
// These bodies are unreached in practice: every default process intercept
// and every selected holder route reaches the live process dictionary first.
// Thus `apply(erlang, get, [K])`, including calls typed into the shell through
// `erl_eval`, reaches process state rather than these stubs. If a body is
// reached, it is a dispatch bug. The default body raises the loud, greppable,
// catchable `error:dream_pdict_misroute`. The selected body installs the
// typed `RustPanic` exception terminal because its lexical terminal vocabulary
// intentionally has no arbitrary reason atom. Neither body panics: a panic in
// a registry shim could take down the scheduler thread instead of remaining a
// process exception. That was a live crash before the stubs became
// fail-closed: `put(foo, bar).` in the dreamvm erl REPL produced a crashdump.
// ---------------------------------------------------------------------------

/// The typed error a pdict BIF body raises when a dispatch path misroutes
/// a pdict call into the BIF table (see the section comment above). The
/// reason atom is deliberately DREAM-specific: any error here is a VM
/// dispatch bug, not a user error, and `dream_pdict_misroute` points the
/// reader at this comment instead of masquerading as `undef` or `badarg`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn pdict_misroute(mfa: &str) -> Exception {
    static MISROUTE: OnceLock<erly_symbols::Atom> = OnceLock::new();
    tracing::error!(
        mfa,
        "pdict BIF body reached through the BIF table; dreamvm-interp process \
         authority serves every compiled-code call site, so a dispatch \
         path (most likely a dynamic-apply site) skipped it; raising \
         error:dream_pdict_misroute"
    );
    let a = MISROUTE
        .get_or_init(|| {
            erly_symbols::Atom::from_utf8(b"dream_pdict_misroute")
                .expect("dream_pdict_misroute is a valid atom")
        })
        .clone();
    Exception::error(Term::atom(a))
}

/// Install the selected fail-closed terminal for an impossible pdict body.
#[cfg(feature = "term-heap-kernel-migration")]
fn selected_pdict_misroute<'call>(
    call: &mut NativeCall<'call>,
    mfa: &'static str,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    tracing::error!(
        mfa,
        "selected pdict BIF body reached through the stateless table; the \
         dreamvm-interp resident holder must own every selected process \
         dictionary call; installing the RustPanic invariant terminal"
    );
    call.raise(ExceptionSpec::RustPanic)
        .expect("an unconsumed selected pdict call accepts its invariant terminal")
}

/// `erlang:get/0` -- the whole process dictionary as `[{Key, Val}]`.
/// Served by `dreamvm-interp` process authority; registered for BEAM-compat
/// bookkeeping only (see the section comment). OTP source:
/// `erts/emulator/beam/erl_process_dict.c` `get_0`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "erlang", name = "get", arity = 0, cost = 1)]
pub fn bif_get_0() -> Result<Term, Exception> {
    Err(pdict_misroute("erlang:get/0"))
}

/// Selected lexical registration for `erlang:get/0`.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "erlang", name = "get", arity = 0, cost = 1)]
pub fn bif_get_0_selected<'call>(
    call: &mut NativeCall<'call>,
    _args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_pdict_misroute(call, "erlang:get/0")
}

/// `erlang:get/1` -- fetch a value from the process dictionary.
/// Served by `dreamvm-interp` process authority; registered for the `Bif1`
/// IR-lowering `BifRef` and BEAM-compat bookkeeping (see the section comment).
/// OTP source: `erts/emulator/beam/erl_process_dict.c` `get_1`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "erlang", name = "get", arity = 1, cost = 1)]
pub fn bif_get_1(_key: Term) -> Result<Term, Exception> {
    Err(pdict_misroute("erlang:get/1"))
}

/// Selected lexical registration for `erlang:get/1`.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "erlang", name = "get", arity = 1, cost = 1)]
pub fn bif_get_1_selected<'call>(
    call: &mut NativeCall<'call>,
    _args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_pdict_misroute(call, "erlang:get/1")
}

/// `erlang:put/2` -- store a key-value pair in the process dictionary.
/// Served by `dreamvm-interp` process authority; registered for BEAM-compat
/// bookkeeping only (see the section comment). OTP source:
/// `erts/emulator/beam/erl_process_dict.c` `put_2`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "erlang", name = "put", arity = 2, cost = 1)]
pub fn bif_put_2(_key: Term, _val: Term) -> Result<Term, Exception> {
    Err(pdict_misroute("erlang:put/2"))
}

/// Selected lexical registration for `erlang:put/2`.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "erlang", name = "put", arity = 2, cost = 1)]
pub fn bif_put_2_selected<'call>(
    call: &mut NativeCall<'call>,
    _args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_pdict_misroute(call, "erlang:put/2")
}

/// `erlang:erase/0` -- clear the process dictionary, returning the prior
/// `[{Key, Val}]`. Served by `dreamvm-interp` process authority and registered
/// for BEAM-compat bookkeeping only (see the section comment). OTP source:
/// `erts/emulator/beam/erl_process_dict.c` `erase_0`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "erlang", name = "erase", arity = 0, cost = 1)]
pub fn bif_erase_0() -> Result<Term, Exception> {
    Err(pdict_misroute("erlang:erase/0"))
}

/// Selected lexical registration for `erlang:erase/0`.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "erlang", name = "erase", arity = 0, cost = 1)]
pub fn bif_erase_0_selected<'call>(
    call: &mut NativeCall<'call>,
    _args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_pdict_misroute(call, "erlang:erase/0")
}

/// `erlang:erase/1` -- remove a key from the process dictionary, returning
/// its value (or `undefined`). Served by `dreamvm-interp` process authority
/// and registered for BEAM-compat bookkeeping only (see the section comment).
/// OTP source: `erts/emulator/beam/erl_process_dict.c` `erase_1`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "erlang", name = "erase", arity = 1, cost = 1)]
pub fn bif_erase_1(_key: Term) -> Result<Term, Exception> {
    Err(pdict_misroute("erlang:erase/1"))
}

/// Selected lexical registration for `erlang:erase/1`.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "erlang", name = "erase", arity = 1, cost = 1)]
pub fn bif_erase_1_selected<'call>(
    call: &mut NativeCall<'call>,
    _args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_pdict_misroute(call, "erlang:erase/1")
}

/// `erlang:get_keys/0` -- all keys in the process dictionary.
/// Served by `dreamvm-interp` process authority; registered for BEAM-compat
/// bookkeeping only (see the section comment). OTP source:
/// `erts/emulator/beam/erl_process_dict.c` `get_keys_0`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "erlang", name = "get_keys", arity = 0, cost = 1)]
pub fn bif_get_keys_0() -> Result<Term, Exception> {
    Err(pdict_misroute("erlang:get_keys/0"))
}

/// Selected lexical registration for `erlang:get_keys/0`.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "erlang", name = "get_keys", arity = 0, cost = 1)]
pub fn bif_get_keys_0_selected<'call>(
    call: &mut NativeCall<'call>,
    _args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_pdict_misroute(call, "erlang:get_keys/0")
}

/// `erlang:get_keys/1` -- all keys whose value `==` the argument.
/// Served by `dreamvm-interp` process authority; registered for BEAM-compat
/// bookkeeping only (see the section comment). OTP source:
/// `erts/emulator/beam/erl_process_dict.c` `get_keys_1`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "erlang", name = "get_keys", arity = 1, cost = 1)]
pub fn bif_get_keys_1(_value: Term) -> Result<Term, Exception> {
    Err(pdict_misroute("erlang:get_keys/1"))
}

/// Selected lexical registration for `erlang:get_keys/1`.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "erlang", name = "get_keys", arity = 1, cost = 1)]
pub fn bif_get_keys_1_selected<'call>(
    call: &mut NativeCall<'call>,
    _args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_pdict_misroute(call, "erlang:get_keys/1")
}

// ---------------------------------------------------------------------------
// erlang:make_fun/3
// ---------------------------------------------------------------------------

/// `erlang:make_fun/3` -- create an external fun from `(Module, Function, Arity)`.
///
/// Produces a `Repr::Fun` term representing `fun Module:Function/Arity`.
/// This fun can be called with `call_fun`/`call_fun2`. The dispatch loop
/// handles it via cross-module dispatch when the fun_label sentinel value
/// (`u32::MAX`) is set.
///
/// OTP source: `bif.c` `make_fun_3` / `erts_make_export_sub_binary`.
///
/// OTP semantics: `erlang:make_fun(M, F, A)` where `M` and `F` are atoms
/// and `A` is a non-negative integer returns a fun term equivalent to writing
/// `fun M:F/A` in Erlang source code.
#[dreamvm_bif_macro::bif(module = "erlang", name = "make_fun", arity = 3, cost = 1)]
pub fn bif_make_fun_3(module: Term, function: Term, arity: Term) -> Result<Term, Exception> {
    let mod_idx = match module.view() {
        ReprView::Atom(idx) => idx.clone(),
        _ => return Err(Exception::badarg_no_interner()),
    };
    let fun_idx = match function.view() {
        ReprView::Atom(idx) => idx.clone(),
        _ => return Err(Exception::badarg_no_interner()),
    };
    let arity_u32 = match arity.view() {
        ReprView::Int(n) if (0..=255).contains(&n) => n as u32,
        _ => return Err(Exception::badarg_no_interner()),
    };
    // Use u32::MAX as a sentinel label value meaning "external fun: dispatch
    // via module_table at call time". The interpreter's CallFun/CallFun2 arms
    // check for this sentinel and perform cross-module dispatch.
    Ok(Term::fun(dreamvm_term::FunClosure {
        module: mod_idx,
        function: fun_idx,
        arity: arity_u32,
        fun_label: u32::MAX,
        env: Vec::new(),
        index: 0,
        old_index: 0,
        old_uniq: 0,
        // External funs have no module MD5 checksum; new_uniq is undefined.
        new_uniq: None,
        // `erlang:make_fun/3` produces an external `fun M:F/A` reference
        // (OTP `bif.c` `make_fun_3` builds an export fun). It dispatches by
        // MFA, carries no env, and has no creator pid.
        kind: dreamvm_term::FunKind::External,
        creator: None,
    }))
}

// ---------------------------------------------------------------------------
// erlang:fun_to_list/1
// ---------------------------------------------------------------------------

/// `erlang:fun_to_list/1` -- convert a fun to its string representation.
///
/// Returns a charlist (list of integer codepoints) matching the shell's fun
/// display format:
///
/// - Local fun:    `"#Fun<Module.OldIndex.OldUniq>"`  e.g. `"#Fun<lists.0.178820233>"`
/// - External fun: `"fun Module:Function/Arity"`       e.g. `"fun erlang:length/1"`,
///   with the module and function atoms quoted when they need it
///   (`"fun 'a-esc':'b-esc'/1"`). The local form does NOT quote its module.
///
/// OTP source: `erts/emulator/beam/bif.c` `fun_to_list_1` (delegates to
/// `term2list_dsprintf`), which calls `erl_printf_term.c`'s fun display arm:
///   - Local:    `"#Fun<" ++ Module ++ "." ++ old_index ++ "." ++ old_uniq ++ ">"`
///   - External: `"fun " ++ Module ++ ":" ++ Function ++ "/" ++ Arity`
///
/// Raises `error:badarg` on non-fun arguments.
#[dreamvm_bif_macro::bif(module = "erlang", name = "fun_to_list", arity = 1, cost = 1)]
pub fn bif_fun_to_list_1(fun_term: Term) -> Result<Term, Exception> {
    use dreamvm_term::FunKind;
    let closure = match fun_term.view() {
        ReprView::Fun(c) => c,
        _ => return Err(Exception::badarg_no_interner()),
    };
    let s = match closure.kind {
        FunKind::Local => {
            format!(
                "#Fun<{}.{}.{}>",
                closure.module.atom().as_str(),
                closure.old_index,
                closure.old_uniq,
            )
        }
        FunKind::External => {
            // Quoted where a plain atom would be ambiguous: OTP prints this
            // arm through `print_atom_name`, the same routine `~p` uses, so
            // `fun 'a-esc':'b-esc'/1` keeps its quotes. The LOCAL arm above is
            // deliberately NOT quoted -- OTP emits the raw atom bytes there
            // (`PRINT_BUF(erts_atom_get_name(ap))`), and the asymmetry is
            // intentional in `erl_printf_term.c`.
            format!(
                "fun {}:{}/{}",
                dreamvm_term::atom_display_string(closure.module.atom().as_str()),
                dreamvm_term::atom_display_string(closure.function.atom().as_str()),
                closure.arity,
            )
        }
    };
    Ok(string_to_charlist(&s))
}

// ---------------------------------------------------------------------------
// erlang:monotonic_time/1 + the time epoch backing it
// ---------------------------------------------------------------------------

/// VM time epoch: the reference point that anchors monotonic time and the
/// monotonic-to-system time offset, captured once on first use (VM start).
///
/// OTP's monotonic clock starts at an arbitrary epoch (`ERTS_MONOTONIC_BEGIN`)
/// and the time offset is fixed at boot as `offset = system_time - monotonic`
/// (`erl_time_sup.c` `init_time_sup`: `offset = stime - ERTS_MONOTONIC_BEGIN`),
/// so the invariant `system_time == monotonic_time + time_offset` holds for the
/// life of a no-time-warp node. DREAM mirrors that single-offset model.
///
/// The monotonic anchor lives in `dreamvm-timer` ([`dreamvm_timer::now_ns`]),
/// backed by a [`std::time::Instant`] -- truly monotonic, never moving backward
/// across an NTP step or wall-clock adjustment (POSIX `CLOCK_MONOTONIC`). It is
/// the *same* epoch the timer wheel's `now_ms` reads, so `erlang:monotonic_time`
/// and an `{abs, true}` timer deadline share one clock (OTP's single
/// `erts_get_monotonic_time` source). The pre-share implementation derived
/// monotonic time from `SystemTime::now()`, which an NTP step can move backward,
/// making elapsed-time math (LiveView intervals, `gen_server` timeouts,
/// `proc_lib:stop/3`) compute negative durations; anchoring on `Instant` removes
/// that hazard.
///
/// `offset_ns` is `system_time - monotonic_time` captured at first read. Since
/// the shared monotonic clock reads ~0 at its epoch, `offset_ns` is the fixed
/// boot offset, so `monotonic_time_ns() + offset_ns ~= os_system_time_ns()`
/// thereafter.
struct TimeEpoch {
    offset_ns: i64,
}

fn time_epoch() -> &'static TimeEpoch {
    static EPOCH: OnceLock<TimeEpoch> = OnceLock::new();
    EPOCH.get_or_init(|| {
        // Capture the wall clock and the *shared* monotonic clock at the same
        // point, so the offset is `system_time - monotonic` at this instant.
        // The monotonic anchor lives in `dreamvm-timer` (`now_ns`), shared with
        // the timer wheel's `now_ms`, so `erlang:monotonic_time` and an
        // `{abs, true}` timer deadline read one epoch (OTP's single
        // `erts_get_monotonic_time` source). Order is immaterial: any skew
        // between the two reads is sub-microsecond and folds into the fixed
        // offset, exactly as OTP's boot capture does.
        // Capture from the REAL clocks so the offset is a stable wall-vs-monotonic
        // anchor even if a test VM has already frozen time: the virtual-aware
        // wall reader reports `virtual monotonic + this offset`, so this offset
        // must never itself be virtual.
        let mono_ns = dreamvm_timer::real_now_ns();
        let offset_ns = real_os_system_time_ns() - mono_ns;
        TimeEpoch { offset_ns }
    })
}

/// The fixed `system_time - monotonic` offset in nanoseconds (OTP's
/// single-time-warp offset). Shared with the wall-clock BIFs in
/// `time_calendar` so a virtual clock's system time stays coherent.
pub(crate) fn time_offset_ns() -> i64 {
    time_epoch().offset_ns
}

/// Current monotonic time in nanoseconds: nanoseconds elapsed since the VM
/// time epoch. Strictly non-decreasing across calls because it is backed by
/// [`std::time::Instant`].
fn monotonic_time_ns() -> i64 {
    // The shared node-wide monotonic clock (anchored on `dreamvm-timer`'s single
    // epoch, the same one `now_ms` reads), so a deadline a program computes from
    // `erlang:monotonic_time` and an `{abs, true}` timer's expiry sweep agree.
    dreamvm_timer::now_ns()
}

/// Install one exact clock integer, including values outside the immediate
/// range, without constructing a detached VM term.
#[cfg(feature = "term-heap-kernel-migration")]
fn selected_clock_integer<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    value: i64,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    match call.return_built(args, &[], move |builder| {
        let value = builder.signed_integer(value)?;
        builder.select(value)
    }) {
        Ok(outcome) => outcome,
        Err(rejection) => call
            .raise(crate::arith::selected_install_exception(rejection))
            .expect("a rejected clock result leaves the exception terminal available"),
    }
}

/// `erlang:monotonic_time/1` -- monotonic clock in the given time unit.
///
/// Returns the current value of the monotonic clock as an integer in the
/// specified time unit. Accepts: `second`, `millisecond`, `microsecond`,
/// `nanosecond`, `native` (treated as nanosecond).
///
/// Backed by [`std::time::Instant`] so it can never move backward, which OTP
/// guarantees for monotonic time (`erts/emulator/beam/erl_time_sup.c`; the
/// time-warp documentation: "Erlang monotonic time ... is a monotonically
/// increasing time"). Used by `proc_lib:stop/3` to compute elapsed time
/// against a stop timeout, and by `gen_server`/LiveView interval timers.
///
/// OTP source: `erts/emulator/beam/erl_time_sup.c` (`monotonic_time_1` in
/// `bif.c` dispatches to `erts_get_monotonic_time`).
#[dreamvm_bif_macro::bif(module = "erlang", name = "monotonic_time", arity = 1, cost = 1)]
pub fn bif_monotonic_time_1(unit: Term) -> Result<Term, Exception> {
    let now_ns = monotonic_time_ns();
    // OTP time_unit type: atom unit or pos_integer() (Hz divisor).
    // OTP source: `erts/emulator/beam/erl_time_sup.c` `erts_time_unit_from_bif_arg`.
    // When unit is a pos_integer N, the result is `floor(now_ns * N / 1e9)`.
    let result = match unit.view() {
        ReprView::Atom(idx) => match idx.atom().as_str() {
            "second" | "seconds" => now_ns / 1_000_000_000,
            "millisecond" | "milli_seconds" => now_ns / 1_000_000,
            "microsecond" | "micro_seconds" => now_ns / 1_000,
            "nanosecond" | "nano_seconds" | "native" | "perf_counter" => now_ns,
            _ => return Err(Exception::badarg_no_interner()),
        },
        // pos_integer(): N units per second -> result = floor(now_ns * N / 1_000_000_000)
        // Use 128-bit arithmetic to avoid overflow on large N values.
        ReprView::Int(n) if n > 0 => {
            let ticks = (now_ns as i128) * (n as i128) / 1_000_000_000_i128;
            ticks as i64
        }
        _ => return Err(Exception::badarg_no_interner()),
    };
    Ok(Term::int(result))
}

/// `erlang:monotonic_time/0` -- monotonic clock in native time units.
///
/// OTP doc (`erlang:monotonic_time/0`): "Returns the current Erlang monotonic
/// time in `native` time unit. This is a monotonically increasing time."
/// It is exactly `monotonic_time(native)`. DREAM's native unit is nanosecond
/// (1e9 Hz, matching OTP 28 on 64-bit), so `/0` returns the same value as the
/// `nanosecond`/`native` branch of [`bif_monotonic_time_1`].
///
/// Elixir's `System.monotonic_time/0` dispatches here, and `:telemetry` uses
/// it for span timing on the LiveView path -- a latent `undef` without `/0`.
///
/// OTP source: `erts/emulator/beam/erl_time_sup.c` (`monotonic_time_0` in
/// `bif.c` dispatches to `erts_get_monotonic_time`).
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "erlang", name = "monotonic_time", arity = 0, cost = 1)]
pub fn bif_monotonic_time_0() -> Result<Term, Exception> {
    Ok(Term::int(monotonic_time_ns()))
}

#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "erlang", name = "monotonic_time", arity = 0, cost = 1)]
pub fn bif_monotonic_time_0_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_clock_integer(call, args, monotonic_time_ns())
}

// ---------------------------------------------------------------------------
// Time BIFs: system_time, time_offset, convert_time_unit, unique_integer
// ---------------------------------------------------------------------------
//
// Phoenix LiveView's mount path calls System.unique_integer([:positive]) ->
// erlang:unique_integer/1 and System.system_time(:second) ->
// erlang:system_time/1 (elixir system.ex). These were absent at v0.4 (only
// monotonic_time/1 existed); the LiveView cannot mount without them.
//
// DREAM's "native" time unit is nanosecond (1_000_000_000 Hz), matching OTP 28
// on a 64-bit host (`ERTS_MONOTONIC_TIME_UNIT`; verified live:
// `erlang:convert_time_unit(1, second, native) = 1000000000`). `perf_counter`
// resolves to the same unit (`erts_internal:perf_counter_unit() = 1000000000`).
const NATIVE_TIME_UNIT: i64 = 1_000_000_000;

/// Resolve a time-unit term to its frequency in Hz, per OTP's
/// `convert_time_unit/3` unit table (`erlang.erl`):
///
/// - `native` / `perf_counter` -> `NATIVE_TIME_UNIT` (1e9 on 64-bit OTP 28).
/// - `second` / `seconds` -> 1.
/// - `millisecond` / `milli_seconds` -> 1000.
/// - `microsecond` / `micro_seconds` -> 1_000_000.
/// - `nanosecond` / `nano_seconds` -> 1_000_000_000.
/// - a positive integer -> that integer (custom Hz).
///
/// Returns `None` (caller maps to `badarg`) for any other atom, a
/// non-positive integer, or a non-integer / non-atom term -- matching OTP's
/// `try ... catch _:_ -> error(badarg)` (the `case` clauses fail to match and
/// the `_ when Unit > 0` guard rejects non-positive integers).
fn time_unit_hz(unit: &Term) -> Option<i64> {
    match unit.view() {
        ReprView::Atom(idx) => match idx.atom().as_str() {
            "native" | "perf_counter" => Some(NATIVE_TIME_UNIT),
            "second" | "seconds" => Some(1),
            "millisecond" | "milli_seconds" => Some(1_000),
            "microsecond" | "micro_seconds" => Some(1_000_000),
            "nanosecond" | "nano_seconds" => Some(1_000_000_000),
            _ => None,
        },
        ReprView::Int(n) if n > 0 => Some(n),
        _ => None,
    }
}

/// Convert `time` from `from_hz` to `to_hz` using OTP's flooring division.
///
/// OTP source: `erlang.erl` `convert_time_unit/3`:
/// ```erlang
/// case Time < 0 of
///     true  -> TU*Time - (FU - 1);
///     false -> TU*Time
/// end div FU
/// ```
/// where Erlang `div` truncates toward zero. The `-(FU-1)` adjustment on
/// negatives turns that truncation into floor (verified live:
/// `convert_time_unit(-1500, millisecond, second) = -2`,
/// `convert_time_unit(1500, millisecond, second) = 1`). Rust's `/` on i64
/// truncates toward zero, so this is a line-for-line translation -- NOT
/// `div_euclid`, which would floor a second time and corrupt the negative case.
///
/// The `TU*Time` product is computed in `i128`: for `system_time`, `Time` is
/// nanosecond-magnitude (~1.8e18) and `TU` (e.g. 1000 for milliseconds) would
/// overflow `i64` in the intermediate even though the *result* fits. OTP avoids
/// this with bignums; `i128` is the cheap equivalent that yields the exact same
/// value for every result that fits `i64` (which all realistic time values do).
/// The final value is clamped into `i64` -- only reachable with absurd custom
/// Hz that Phoenix never produces, where OTP would return a bignum (an
/// acceptable additive difference at that extreme).
fn convert_time(time: i64, from_hz: i64, to_hz: i64) -> i64 {
    let product = (to_hz as i128) * (time as i128);
    let numerator = if time < 0 {
        product - (from_hz as i128 - 1)
    } else {
        product
    };
    let result = numerator / (from_hz as i128);
    result.clamp(i64::MIN as i128, i64::MAX as i128) as i64
}

/// Bignum-exact form of [`convert_time`] for `erlang:convert_time_unit/3`.
///
/// `convert_time_unit/3` accepts an arbitrary integer `Time` (possibly a
/// bignum) and OTP returns the exact integer result, bignum-promoting when it
/// overflows a machine word (`erlang:convert_time_unit(9000000000000000000,
/// second, nanosecond) = 9000000000000000000000000000`). The i64 [`convert_time`]
/// used by the internal time BIFs (`system_time`, `time_offset`, ...) cannot
/// hit that range because those only ever downscale native nanoseconds, but
/// `convert_time_unit/3` is a general arithmetic BIF and must not silently
/// clamp -- a clamped i64 would be a wrong, smaller integer (a silent
/// BEAM-compat divergence). This computes the OTP formula in `num_bigint`:
///
/// ```erlang
/// case Time < 0 of true -> TU*Time - (FU - 1); false -> TU*Time end div FU
/// ```
///
/// where Erlang `div` truncates toward zero (matching `num_bigint::BigInt`'s
/// `/`), and the `-(FU-1)` adjustment on negatives turns that truncation into
/// floor. The result is narrowed back to a small-int when it fits via
/// [`Term::bigint_or_int`].
fn convert_time_big(
    time: &num_bigint::BigInt,
    from_hz: &num_bigint::BigInt,
    to_hz: &num_bigint::BigInt,
) -> num_bigint::BigInt {
    use num_bigint::BigInt;
    let product = to_hz * time;
    let numerator = if time.sign() == num_bigint::Sign::Minus {
        product - (from_hz - BigInt::from(1))
    } else {
        product
    };
    numerator / from_hz
}

/// Resolve a time-unit term for `erlang:convert_time_unit/3` without narrowing
/// a custom positive frequency to `i64`.
///
/// [`time_unit_hz`] has the right machine-sized result for the internal time
/// BIFs (`system_time/1`, `monotonic_time/1`, and related calls), which scale
/// the native clock. `convert_time_unit/3` is instead a general arithmetic BIF
/// whose unit domain includes arbitrary positive integers.
///
/// OTP 29.0.5 accepts the custom unit through
/// `_ when FromUnit > 0 -> FromUnit` in
/// `erts/preloaded/src/erlang.erl::convert_time_unit/3`; `time_unit()` names
/// `pos_integer()`, which includes bignums. Resolving that input through the
/// `i64`-only table incorrectly changed a valid conversion into `badarg`.
fn time_unit_hz_big(unit: &Term) -> Option<num_bigint::BigInt> {
    match unit.view() {
        ReprView::BigInt(n) if n.sign() == num_bigint::Sign::Plus => Some(n.clone()),
        _ => time_unit_hz(unit).map(num_bigint::BigInt::from),
    }
}

/// Extract an integer `Time` argument as a `num_bigint::BigInt`, accepting both
/// the immediate small-int and the boxed-bignum representations. Used by
/// `convert_time_unit/3`, which (unlike the internal time BIFs) must accept and
/// return arbitrary-precision integers to match OTP exactly.
fn time_bigint_arg(t: &Term) -> Result<num_bigint::BigInt, Exception> {
    match t.view() {
        ReprView::Int(n) => Ok(num_bigint::BigInt::from(n)),
        ReprView::BigInt(n) => Ok(n.clone()),
        _ => Err(Exception::badarg_no_interner()),
    }
}

/// Current OS wall-clock time in nanoseconds since the Unix epoch.
///
/// `system_time` must return real OS time (OTP: `erts_os_system_time()`); a
/// BIF body in ordinary crate code may call `std::time::SystemTime` (the
/// no-wall-clock rule applies to workflow scripts, not VM crate code).
/// The real OS wall clock in nanoseconds. Used both for the fixed time offset
/// and as the production path of [`os_system_time_ns`].
fn real_os_system_time_ns() -> i64 {
    use std::time::{SystemTime, UNIX_EPOCH};
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as i64)
        .unwrap_or(0)
}

/// Wall-clock nanoseconds, virtualised on a test VM. Under a frozen/advanced
/// virtual clock this is `virtual monotonic + time_offset` (the OTP identity
/// `system_time == monotonic_time + time_offset`), so it never reads the OS
/// wall clock; on a production VM it is exactly `real_os_system_time_ns()`.
fn os_system_time_ns() -> i64 {
    if dreamvm_timer::virtual_clock_enabled() {
        return dreamvm_timer::now_ns().saturating_add(time_offset_ns());
    }
    real_os_system_time_ns()
}

/// `erlang:system_time/0` -- OS system time in native units (nanoseconds).
///
/// OTP source: `erl_time_sup.c` `system_time_0` -- returns `mtime + offset` in
/// native units. DREAM reports OS wall-clock nanoseconds directly (native unit
/// == nanosecond), which is the value `system_time/0` denotes.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "erlang", name = "system_time", arity = 0, cost = 1)]
pub fn bif_system_time_0() -> Result<Term, Exception> {
    Ok(Term::int(os_system_time_ns()))
}

#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "erlang", name = "system_time", arity = 0, cost = 1)]
pub fn bif_system_time_0_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_clock_integer(call, args, os_system_time_ns())
}

/// `erlang:system_time/1` -- OS system time in the given unit.
///
/// `error:badarg` on an unrecognised unit (mirrors OTP's `time_unit_conversion`
/// badarg path). Phoenix calls `System.system_time(:second)` ->
/// `erlang:system_time(second)` on the LiveView mount path.
///
/// OTP source: `erl_time_sup.c` `system_time_1`.
#[dreamvm_bif_macro::bif(module = "erlang", name = "system_time", arity = 1, cost = 1)]
pub fn bif_system_time_1(unit: Term) -> Result<Term, Exception> {
    let hz = time_unit_hz(&unit).ok_or_else(Exception::badarg_no_interner)?;
    let ns = os_system_time_ns();
    Ok(Term::int(convert_time(ns, NATIVE_TIME_UNIT, hz)))
}

/// `os:system_time/0` -- OS wall-clock time in native units (nanoseconds).
///
/// OTP `os.erl:224` defines this as a NIF stub (`erlang:nif_error(undef)`);
/// the real body lives in the emulator. Functionally identical to
/// `erlang:system_time/0` -- in a no-time-warp node (DREAM's mode) both
/// return the OS wall-clock; the difference matters only under
/// `multi_time_warp` mode where `erlang:system_time` tracks the Erlang
/// abstraction and `os:system_time` always tracks the real OS clock.
///
/// Surfaced by Phase 3: `logger:macro_log/4` timestamps every log call via
/// `os:system_time(microsecond)` to stamp the metadata `time` field. Without
/// this BIF the very first logger event during `kernel:start/2` raises
/// undef.
///
/// OTP source: `erts/emulator/beam/erl_bif_info.c::os_system_time_0`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "os", name = "system_time", arity = 0, cost = 1)]
pub fn bif_os_system_time_0() -> Result<Term, Exception> {
    Ok(Term::int(os_system_time_ns()))
}

#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "os", name = "system_time", arity = 0, cost = 1)]
pub fn bif_os_system_time_0_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_clock_integer(call, args, os_system_time_ns())
}

/// `os:system_time/1` -- OS wall-clock time in the given unit.
///
/// `os.erl:242` is a NIF stub; the real body is the emulator's. OTP's doc
/// (`os.erl:228`) defines this as
/// `erlang:convert_time_unit(os:system_time(), native, Unit)`. DREAM
/// computes the same value directly to avoid the double conversion.
///
/// OTP source: `erts/emulator/beam/erl_bif_info.c::os_system_time_1`.
#[dreamvm_bif_macro::bif(module = "os", name = "system_time", arity = 1, cost = 1)]
pub fn bif_os_system_time_1(unit: Term) -> Result<Term, Exception> {
    let hz = time_unit_hz(&unit).ok_or_else(Exception::badarg_no_interner)?;
    let ns = os_system_time_ns();
    Ok(Term::int(convert_time(ns, NATIVE_TIME_UNIT, hz)))
}

/// `erlang:posixtime_to_universaltime/1` -- convert POSIX seconds to
/// `{{Y,M,D},{H,Mi,S}}` UTC calendar tuple.
///
/// OTP exposes this as a NIF stub (`erts/preloaded/src/erlang.erl:5089`,
/// `posixtime_to_universaltime(_P1) -> erlang:nif_error(undefined).`); the
/// real body lives in the C emulator. Required by
/// `prim_file:from_posix_seconds/2` (and thence every `file:read_file_info`
/// path), and by OTP's `calendar:system_time_to_universal_time/2` -- which
/// `logger_olp` and the Phoenix.LiveView heartbeat path both invoke when
/// stamping log events and presence timestamps.
///
/// Algorithm: Howard Hinnant's days-from-civil inversion -- the
/// industry-standard branch-free O(1) Gregorian date math used by
/// `<chrono>` and SQLite's date funcs. Verified against OTP:
/// `erlang:posixtime_to_universaltime(0) = {{1970,1,1},{0,0,0}}`,
/// `erlang:posixtime_to_universaltime(1700000000) = {{2023,11,14},{22,13,20}}`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(
    module = "erlang",
    name = "posixtime_to_universaltime",
    arity = 1,
    cost = 1
)]
pub fn bif_erlang_posixtime_to_universaltime_1(seconds: Term) -> Result<Term, Exception> {
    let secs = match seconds.view() {
        ReprView::Int(n) => n,
        _ => return Err(Exception::badarg_no_interner()),
    };
    // Split into days-since-epoch and seconds-within-day, with proper
    // flooring for negative values (pre-1970 timestamps). Rust's `/` and
    // `%` truncate toward zero; `div_euclid` / `rem_euclid` floor.
    let days = secs.div_euclid(86_400);
    let sod = secs.rem_euclid(86_400);
    let (y, m, d) = days_to_civil(days);
    let h = sod / 3_600;
    let mi = (sod % 3_600) / 60;
    let s = sod % 60;
    let date = Term::tuple(vec![Term::int(y), Term::int(m as i64), Term::int(d as i64)]);
    let time = Term::tuple(vec![Term::int(h), Term::int(mi), Term::int(s)]);
    Ok(Term::tuple(vec![date, time]))
}

/// Selected `erlang:posixtime_to_universaltime/1` accepts an exact signed
/// 64-bit integer, including bignums in that range, and builds the calendar
/// tuple directly in the destination region.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(
    module = "erlang",
    name = "posixtime_to_universaltime",
    arity = 1,
    cost = 1
)]
pub fn bif_erlang_posixtime_to_universaltime_1_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let value = match args.with_term_ref(0, |seconds| seconds.integer_sign_magnitude()) {
        Ok(Ok(value)) => value,
        Ok(Err(rejection)) => {
            return selected_calendar_exception(
                call,
                crate::arith::selected_projection_exception(rejection),
            );
        }
        Err(rejection) => {
            return selected_calendar_exception(
                call,
                crate::arith::selected_access_exception(rejection),
            );
        }
    };
    let Some(seconds) = selected_posix_seconds(value) else {
        return selected_calendar_exception(call, ExceptionSpec::Badarg);
    };
    crate::time_calendar::selected_datetime_result(call, args, selected_posix_utc_fields(seconds))
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_posix_seconds(value: TermIntegerSignMagnitude) -> Option<i64> {
    match value {
        TermIntegerSignMagnitude::Nonnegative(magnitude) => i64::try_from(magnitude).ok(),
        TermIntegerSignMagnitude::Negative(magnitude) => i64::try_from(-i128::from(magnitude)).ok(),
        TermIntegerSignMagnitude::PositiveOverflow
        | TermIntegerSignMagnitude::NegativeOverflow
        | TermIntegerSignMagnitude::Float
        | TermIntegerSignMagnitude::NotInteger => None,
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_posix_utc_fields(seconds: i64) -> [i64; 6] {
    let days = seconds.div_euclid(86_400);
    let within_day = seconds.rem_euclid(86_400);
    let (year, month, day) = if seconds >= 0 {
        let (year, month, day) = days_to_civil_pub(days);
        (year, i64::from(month), i64::from(day))
    } else {
        otp_negative_days_to_civil(days)
    };
    [
        year,
        month,
        day,
        within_day / 3_600,
        (within_day % 3_600) / 60,
        within_day % 60,
    ]
}

/// OTP's `seconds_to_univ` uses truncating signed divisions when the year is
/// negative. The proleptic civil-date helper differs by one day at the signed
/// 64-bit minimum, so preserve the emulator arithmetic for negative seconds.
#[cfg(feature = "term-heap-kernel-migration")]
fn otp_negative_days_to_civil(days: i64) -> (i64, i64, i64) {
    let days = days + 719_468;
    let mut year = (10_000 * days + 14_780) / 3_652_425;
    let preceding_days = |year: i64| 365 * year + year / 4 - year / 100 + year / 400;
    let mut day_of_year = days - preceding_days(year);
    if day_of_year < 0 {
        year -= 1;
        day_of_year = days - preceding_days(year);
    }
    let month_index = (100 * day_of_year + 52) / 3_060;
    (
        year + (month_index + 2) / 12,
        (month_index + 2) % 12 + 1,
        day_of_year - (month_index * 306 + 5) / 10 + 1,
    )
}

#[cfg(all(test, feature = "term-heap-kernel-migration"))]
mod selected_posix_time_tests {
    use super::*;

    #[test]
    fn signed_range_and_extreme_calendar_match_pinned_otp() {
        assert_eq!(
            selected_posix_seconds(TermIntegerSignMagnitude::Negative(1_u64 << 63)),
            Some(i64::MIN)
        );
        assert_eq!(
            selected_posix_seconds(TermIntegerSignMagnitude::Nonnegative(1_u64 << 63)),
            None
        );
        assert_eq!(
            selected_posix_utc_fields(i64::MIN),
            [-292_277_022_657, 1, 26, 8, 29, 52]
        );
        assert_eq!(
            selected_posix_utc_fields(i64::MAX),
            [292_277_026_596, 12, 4, 15, 30, 7]
        );
    }
}

// erlang:ref_to_list/1 lives in `process.rs` as a process-BIF so it
// can compare the ref's node atom against the live local node atom
// (post-v0.5, local-minted refs carry the configured node name, not
// the `nonode@nohost` sentinel; the OTP-shape format requires the
// `0` slot for local refs regardless).

// erlang:pid_to_list/1 and erlang:port_to_list/1 live in `process.rs`
// alongside ref_to_list/1 for the same reason: locally-minted terms
// carry the live node atom; the OTP shape demands a `0` slot for
// any term whose node equals the local node.

/// `erlang:universaltime_to_localtime/1` -- convert a UTC calendar tuple
/// `{{Y,M,D},{H,Mi,S}}` to local time per the host's timezone.
///
/// Raises `badarg` on a structurally invalid `{{Y,M,D},{H,Mi,S}}` tuple
/// or on out-of-range field values. The selected Unix implementation uses
/// `localtime_r` after the same Gregorian validation and year bound as OTP.
///
/// OTP source: `erts/emulator/beam/bif.c` `universaltime_to_localtime_1`
/// and `erl_time_sup.c` `univ_to_local`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(
    module = "erlang",
    name = "universaltime_to_localtime",
    arity = 1,
    cost = 1
)]
pub fn bif_erlang_universaltime_to_localtime_1(dt: Term) -> Result<Term, Exception> {
    use chrono::{DateTime, Datelike, Local, TimeZone, Timelike, Utc};
    // Delegate structure validation + field extraction to time_calendar.
    let (y, mo, d, h, mi, s) = crate::time_calendar::extract_datetime_pub(&dt)
        .ok_or_else(Exception::badarg_no_interner)?;
    // OTP `erl_time_sup.c` `univ_to_local`: IN_RANGE(BASEYEAR=1902, year,
    // INT_MAX-1). The 1902 floor is the earliest year OTP's localtime
    // conversion guarantees on all platforms; years below it raise badarg,
    // mirroring the bound `localtime_to_universaltime` already applies.
    if !(1902..=i64::from(i32::MAX - 1)).contains(&y) {
        return Err(Exception::badarg_no_interner());
    }
    // Build a UTC DateTime, then convert to Local.
    let utc_result = Utc.with_ymd_and_hms(y as i32, mo, d, h, mi, s);
    let utc_dt: DateTime<Utc> = match utc_result {
        chrono::LocalResult::Single(dt) => dt,
        chrono::LocalResult::Ambiguous(dt, _) => dt,
        chrono::LocalResult::None => return Ok(dt), // non-existent; pass through
    };
    let local_dt = utc_dt.with_timezone(&Local);
    Ok(Term::tuple(vec![
        Term::tuple(vec![
            Term::int(local_dt.year() as i64),
            Term::int(local_dt.month() as i64),
            Term::int(local_dt.day() as i64),
        ]),
        Term::tuple(vec![
            Term::int(local_dt.hour() as i64),
            Term::int(local_dt.minute() as i64),
            Term::int(local_dt.second() as i64),
        ]),
    ]))
}

/// Convert a borrowed UTC calendar tuple through the host timezone and build
/// the local calendar in the destination region. No owning term leaves the
/// argument cohort.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(
    module = "erlang",
    name = "universaltime_to_localtime",
    arity = 1,
    cost = 1
)]
pub fn bif_erlang_universaltime_to_localtime_1_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let fields = match args.with_term_ref(0, crate::time_calendar::selected_datetime_fields) {
        Ok(Ok(Some(fields))) => fields,
        Ok(Ok(None)) => return selected_calendar_exception(call, ExceptionSpec::Badarg),
        Ok(Err(rejection)) => {
            return selected_calendar_exception(
                call,
                crate::arith::selected_projection_exception(rejection),
            );
        }
        Err(rejection) => {
            return selected_calendar_exception(
                call,
                crate::arith::selected_access_exception(rejection),
            );
        }
    };
    if !(1902..=i64::from(i32::MAX - 1)).contains(&fields.0) {
        return selected_calendar_exception(call, ExceptionSpec::Badarg);
    }
    #[cfg(unix)]
    let local = crate::time_calendar_ffi::utc_to_local_fields(fields);
    #[cfg(not(unix))]
    let local = selected_utc_to_local_fields_nonunix(fields);
    let Some(local) = local else {
        return selected_calendar_exception(call, ExceptionSpec::Badarg);
    };
    crate::time_calendar::selected_datetime_result(call, args, local)
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_calendar_exception<'call>(
    call: &mut NativeCall<'call>,
    exception: ExceptionSpec,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    call.raise(exception)
        .expect("rejected calendar conversion leaves the exception terminal available")
}

/// Preserve the earlier chrono conversion on hosts without `localtime_r`.
#[cfg(all(feature = "term-heap-kernel-migration", not(unix)))]
fn selected_utc_to_local_fields_nonunix(
    fields: (i64, u32, u32, u32, u32, u32),
) -> Option<[i64; 6]> {
    use chrono::{Datelike, Local, TimeZone, Timelike, Utc};

    let (year, month, day, hour, minute, second) = fields;
    if !(1902..=i64::from(i32::MAX - 1)).contains(&year) {
        return None;
    }
    let utc = match Utc.with_ymd_and_hms(year as i32, month, day, hour, minute, second) {
        chrono::LocalResult::Single(value) | chrono::LocalResult::Ambiguous(value, _) => value,
        chrono::LocalResult::None => {
            return Some([
                year,
                i64::from(month),
                i64::from(day),
                i64::from(hour),
                i64::from(minute),
                i64::from(second),
            ]);
        }
    };
    let local = utc.with_timezone(&Local);
    Some([
        i64::from(local.year()),
        i64::from(local.month()),
        i64::from(local.day()),
        i64::from(local.hour()),
        i64::from(local.minute()),
        i64::from(local.second()),
    ])
}

/// Convert days-since-1970-01-01 to (year, month, day) on the proleptic
/// Gregorian calendar.
///
/// Howard Hinnant's algorithm
/// (<http://howardhinnant.github.io/date_algorithms.html>): branch-free O(1)
/// math, defined for all i64 days values. The constant `719468` shifts the
/// epoch from 1970-03-01 (March is the natural year-start that aligns leap-
/// year math) to the Unix epoch 1970-01-01.
/// `pub(crate)` alias so `time_calendar` can use the same algorithm for the
/// `posix_to_utc_tuple` helper (inverse of `civil_to_days`).
pub(crate) fn days_to_civil_pub(z: i64) -> (i64, u32, u32) {
    days_to_civil(z)
}

fn days_to_civil(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 {
        z / 146_097
    } else {
        (z - 146_096) / 146_097
    };
    let doe = (z - era * 146_097) as u64; // [0, 146097)
    let yoe = (doe
        .wrapping_sub(doe / 1460)
        .wrapping_add(doe / 36_524)
        .wrapping_sub(doe / 146_096))
        / 365; // [0, 399]
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100); // [0, 365]
    let mp = (5 * doy + 2) / 153; // [0, 11]
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32; // [1, 31]
    let m = if mp < 10 { mp + 3 } else { mp - 9 }; // [1, 12]
    let y = y + if m <= 2 { 1 } else { 0 };
    (y, m as u32, d)
}

/// `os:perf_counter/0` -- OS high-resolution performance counter, native units.
///
/// `os.erl` declares this as a NIF stub. The emulator backs it with whatever
/// high-resolution clock the OS provides (`CLOCK_MONOTONIC_RAW` on Linux,
/// `mach_absolute_time` on macOS, `QueryPerformanceCounter` on Windows); the
/// value is monotonically increasing within a node and may step independently
/// of `monotonic_time` (different clock source). DREAM uses the monotonic
/// clock here -- same source as `erlang:monotonic_time/0` -- because DREAM's
/// native unit is nanoseconds (1 GHz, matching OTP 28 on 64-bit) and we have
/// no separate perf-counter source.
///
/// OTP source: `erts/emulator/sys/unix/erl_unix_sys_ddll.c` /
/// `erts/emulator/beam/erl_bif_info.c::os_perf_counter_0`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "os", name = "perf_counter", arity = 0, cost = 1)]
pub fn bif_os_perf_counter_0() -> Result<Term, Exception> {
    Ok(Term::int(monotonic_time_ns()))
}

#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "os", name = "perf_counter", arity = 0, cost = 1)]
pub fn bif_os_perf_counter_0_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_clock_integer(call, args, monotonic_time_ns())
}

/// `os:perf_counter/1` -- OS performance counter in the given unit.
///
/// Same semantics as `/0` but converted into `Unit` per OTP's
/// `time_unit_conversion`. OTP's `os.erl` documents the equivalence
/// `os:perf_counter(Unit) == erlang:convert_time_unit(os:perf_counter(),
/// perf_counter, Unit)`.
#[dreamvm_bif_macro::bif(module = "os", name = "perf_counter", arity = 1, cost = 1)]
pub fn bif_os_perf_counter_1(unit: Term) -> Result<Term, Exception> {
    let hz = time_unit_hz(&unit).ok_or_else(Exception::badarg_no_interner)?;
    let ns = monotonic_time_ns();
    Ok(Term::int(convert_time(ns, NATIVE_TIME_UNIT, hz)))
}

/// `erlang:time_offset/0` -- offset between monotonic and system time, native units.
///
/// Returns the fixed offset captured at the VM time epoch, in native units
/// (nanoseconds). DREAM runs as a no-time-warp node: the offset is constant
/// for the life of the VM and satisfies `system_time == monotonic_time +
/// time_offset` (OTP `erl_time_sup.c`: `erl_stime = erl_mtime + time_offset`).
/// Because DREAM's monotonic clock starts near 0 at the epoch, this offset is
/// the wall-clock time at that epoch -- a large positive value (POSIX
/// nanoseconds), matching OTP's contract rather than the prior placeholder 0.
///
/// DREAM only implements no-time-warp mode: the offset is fixed for the life
/// of the VM. OTP's `multi_time_warp` mode (where the offset changes and
/// `erlang:monitor(time_offset, clock_service)` delivers a `CHANGE` message)
/// is not wired -- a `monitor(time_offset, ...)` would never fire a change
/// notification here. No real consumer needs it at v0.5.
///
/// OTP source: `erl_time_sup.c` `time_offset_0` / `get_time_offset`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "erlang", name = "time_offset", arity = 0, cost = 1)]
pub fn bif_time_offset_0() -> Result<Term, Exception> {
    Ok(Term::int(time_epoch().offset_ns))
}

#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "erlang", name = "time_offset", arity = 0, cost = 1)]
pub fn bif_time_offset_0_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_clock_integer(call, args, time_epoch().offset_ns)
}

/// `erlang:time_offset/1` -- time offset in the given unit.
///
/// `error:badarg` on an unrecognised unit. The native-unit offset (see
/// `time_offset/0`) converted to the requested unit with OTP's flooring
/// division.
///
/// OTP source: `erl_time_sup.c` `time_offset_1`.
#[dreamvm_bif_macro::bif(module = "erlang", name = "time_offset", arity = 1, cost = 1)]
pub fn bif_time_offset_1(unit: Term) -> Result<Term, Exception> {
    let hz = time_unit_hz(&unit).ok_or_else(Exception::badarg_no_interner)?;
    let offset = time_epoch().offset_ns;
    Ok(Term::int(convert_time(offset, NATIVE_TIME_UNIT, hz)))
}

/// `erlang:convert_time_unit/3` -- convert `Time` from `FromUnit` to `ToUnit`.
///
/// Uses OTP's exact flooring-division algorithm in `num_bigint` (see
/// [`convert_time_big`]). `Time` may be any integer and a custom unit may be any
/// positive integer, including a bignum. The result promotes to a bignum when
/// it overflows a machine word, exactly as OTP does, rather than silently
/// clamping to i64.
///
/// `error:badarg` if either unit is unrecognised, a non-positive integer, or
/// `Time` is not an integer.
///
/// OTP source: `erts/preloaded/src/erlang.erl` `convert_time_unit/3`.
#[dreamvm_bif_macro::bif(module = "erlang", name = "convert_time_unit", arity = 3, cost = 1)]
pub fn bif_convert_time_unit_3(
    time: Term,
    from_unit: Term,
    to_unit: Term,
) -> Result<Term, Exception> {
    let t = time_bigint_arg(&time)?;
    let from_hz = time_unit_hz_big(&from_unit).ok_or_else(Exception::badarg_no_interner)?;
    let to_hz = time_unit_hz_big(&to_unit).ok_or_else(Exception::badarg_no_interner)?;
    Ok(Term::bigint_or_int(convert_time_big(&t, &from_hz, &to_hz)))
}

/// Process-global, strictly-increasing source for `unique_integer`.
///
/// A single `AtomicI64` starting at 1, incremented by `fetch_add(1)` per call.
/// One shared counter satisfies every modifier set simultaneously:
///
/// - **uniqueness** (`[]`, all sets): each value is emitted exactly once
///   globally, so it is unique within any modifier set (OTP explicitly allows
///   the sets to *overlap*, so sharing one counter is conformant).
/// - **positivity** (`[positive]`): values start at 1 and increase, so they
///   are strictly positive only until the `u64` counter crosses `i64::MAX`
///   (~9.2e18 calls), at which point `as i64` wraps to negative and the
///   `[positive]` guarantee is violated. The bound is `i64::MAX`, not `u64`
///   overflow -- the `as i64` cast is the limiting factor. Reaching it is
///   unreachable in any real run (~9.2e18 calls); OTP would have migrated to
///   bignums long before, a non-observable difference at these magnitudes.
/// - **monotonicity** (`[monotonic]`): `fetch_add` returns strictly increasing
///   values, so later calls return larger integers (OTP: "always larger than
///   previously returned integers") -- subject to the same `i64::MAX` bound.
static UNIQUE_INTEGER_COUNTER: AtomicU64 = AtomicU64::new(1);

/// Pull the next unique integer from the global counter.
fn next_unique_integer() -> i64 {
    UNIQUE_INTEGER_COUNTER.fetch_add(1, Ordering::SeqCst) as i64
}

/// `erlang:unique_integer/0` -- a unique integer (no guarantees beyond uniqueness).
///
/// OTP source: `erlang.erl` `unique_integer/0`. DREAM returns a strictly
/// increasing positive value (a superset of the `[]` contract -- still unique).
#[dreamvm_bif_macro::bif(module = "erlang", name = "unique_integer", arity = 0, cost = 1)]
pub fn bif_unique_integer_0() -> Result<Term, Exception> {
    Ok(Term::int(next_unique_integer()))
}

/// `erlang:unique_integer/1` -- a unique integer with the requested properties.
///
/// `ModifierList` is a proper list of `positive` / `monotonic` atoms; repeats
/// are ignored. DREAM's single shared counter already satisfies all three
/// property sets (see [`UNIQUE_INTEGER_COUNTER`]), so the modifiers are
/// validated but do not change the value source.
///
/// `error:badarg` if `ModifierList` is not a proper list or contains a
/// non-`positive`/`monotonic` element. Phoenix calls
/// `System.unique_integer([:positive])` -> `erlang:unique_integer([positive])`
/// on the LiveView mount path.
///
/// OTP source: `erlang.erl` `unique_integer/1` (badarg on improper list or
/// bad modifier).
#[dreamvm_bif_macro::bif(module = "erlang", name = "unique_integer", arity = 1, cost = 1)]
pub fn bif_unique_integer_1(modifiers: Term) -> Result<Term, Exception> {
    // Validate the modifier list: proper list of `positive` | `monotonic`.
    let mut cur = modifiers;
    loop {
        match cur.into_repr_owned() {
            ReprOwned::Nil => break,
            ReprOwned::Cons(cell_h, cell_t) => {
                let (head, tail) = (cell_h, cell_t);
                match head.view() {
                    ReprView::Atom(a) if matches!(a.atom().as_str(), "positive" | "monotonic") => {}
                    _ => return Err(Exception::badarg_no_interner()),
                }
                cur = tail;
            }
            _ => return Err(Exception::badarg_no_interner()),
        }
    }
    Ok(Term::int(next_unique_integer()))
}

/// Used by `proc_lib:init_p/5` to record the initial call in the process
/// dictionary (`$initial_call`).
///
/// OTP source: `erl_bif_info.c` `fun_info_mfa_1`.
#[dreamvm_bif_macro::bif(module = "erlang", name = "fun_info_mfa", arity = 1, cost = 1)]
pub fn bif_fun_info_mfa_1(fun_term: Term) -> Result<Term, Exception> {
    match fun_term.view() {
        ReprView::Fun(closure) => {
            let m = Term::atom_indexed(closure.module.clone());
            let f = Term::atom_indexed(closure.function.clone());
            let a = Term::int(i64::from(closure.callable_arity()));
            Ok(Term::tuple(vec![m, f, a]))
        }
        _ => Err(Exception::badarg_no_interner()),
    }
}

/// Build a `Term` for a FIXED, compiler-known result atom (e.g. `undefined`,
/// `local`, `external`) without an injected interner.
///
/// Atoms are globally interned in `erly-symbols`, so a name resolved through a
/// throwaway `AtomTable` carries the same canonical `AtomId` as the same name
/// resolved anywhere else. `AtomIndex` equality (`crates/dreamvm-term/src/
/// atom_index.rs:121-128`) compares canonical atoms, NOT the per-table packed
/// index bits, so a `Term` produced here compares equal to one produced by the
/// node atom table for the same name. This is the right idiom for a BIF whose
/// result is a constant atom the program already knows about.
///
/// **Not for user-supplied atom creation.** `list_to_atom`/`binary_to_atom`
/// and their `*_existing_atom` counterparts must instead feed/observe the
/// node-global atom table (DREAM's `erts_atom_table` analogue) so the
/// observed-set is complete and `*_existing_atom` can raise `badarg` for an
/// absent atom; they are handled in the interp runtime intercept
/// (`dreamvm-interp::dispatch::runtime_atom`), NOT here. The throwaway table
/// this helper mints into is dropped on return -- fine for a fixed result atom
/// the runtime already references elsewhere, wrong for recording membership.
fn atom_term(name: &str) -> Term {
    let tmp = dreamvm_atom_table::AtomTable::default();
    Term::atom_indexed(tmp.intern(name).expect("static atom intern"))
}

/// `erlang:fun_info/2` -- introspect a single property of a fun.
///
/// Returns `{Item, Info}` for the requested `Item`. Matches OTP's
/// `erl_bif_info.c` `fun_info_2`:
///   - `type`      -> `local` | `external` (from `FunKind`).
///   - `module`    -> the defining/target module atom.
///   - `name`      -> the function-name atom (the compiler-generated
///                    `-fun-N-` name for local funs; the target function for
///                    external `fun M:F/A`).
///   - `arity`     -> the callable arity (excludes captured free vars).
///   - `env`       -> the captured free-variable list (`[]` for external funs).
///   - `index`     -> `old_index` (small integer); `undefined` for external.
///   - `uniq`      -> `old_uniq` (small integer); `undefined` for external.
///   - `new_index` -> the chunk `fun_index`; `undefined` for external.
///   - `pid`       -> the creating process pid; `undefined` for external.
///   - `refc`      -> a constant `1` for local funs; `undefined` for external
///                    (OTP returns a fixed placeholder, not the live refcount).
///
/// `new_uniq` is the only key DREAM cannot answer faithfully: OTP returns the
/// 16-byte MD5 of the compiled fun body (`ErlFunEntry.uniq`), which DREAM does
/// not compute (it is not needed for Display or ordering). Requesting it
/// raises `badarg` rather than fabricating a binary.
///
/// OTP source: `erts/emulator/beam/erl_bif_info.c` `fun_info_2` (line ~3912).
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(
    module = "erlang",
    name = "fun_info",
    arity = 2,
    cost = 1,
    wants_process = true
)]
pub fn bif_fun_info_2(
    _caller: &dreamvm_term::Pid,
    fun_term: Term,
    item: Term,
    table: &mut dreamvm_process::ResidentOps<'_>,
) -> Result<Term, Exception> {
    let closure = match fun_term.view() {
        ReprView::Fun(c) => c,
        _ => return Err(Exception::badarg_no_interner()),
    };
    let key = match item.view() {
        ReprView::Atom(idx) => idx.atom().as_str().to_owned(),
        _ => return Err(Exception::badarg_no_interner()),
    };

    match fun_info_value(closure, key.as_str(), table) {
        Some(val) => Ok(Term::tuple(vec![item, val])),
        None => Err(Exception::badarg_no_interner()),
    }
}

/// Compute the `fun_info/2` value Term for a single `Item`, or `None` if the
/// item is not a recognised fun_info key (the caller raises `badarg`).
///
/// Keys that have no answer for the given fun type return `Some(undefined)` --
/// e.g. `index`/`uniq`/`pid`/`new_uniq` on an external `fun M:F/A` -- mirroring
/// OTP's `fun_info_2`, which always returns a `{Item, undefined}` 2-tuple for
/// those rather than raising. (Only an unknown *item atom* raises `badarg`.)
///
/// Shared by `fun_info/2` and `fun_info/1`; the `/1` form folds over the OTP
/// key list and drops the `undefined`-valued entries.
///
/// OTP source: `erts/emulator/beam/erl_bif_info.c` `fun_info_2`.
fn fun_info_value(
    closure: &dreamvm_term::FunClosure,
    key: &str,
    table: &dreamvm_process::ResidentOps<'_>,
) -> Option<Term> {
    use dreamvm_term::FunKind;

    let is_local = matches!(closure.kind, FunKind::Local);
    let undefined = || atom_term("undefined");

    let val = match key {
        "type" => atom_term(if is_local { "local" } else { "external" }),
        "module" => Term::atom_indexed(closure.module.clone()),
        "name" => Term::atom_indexed(closure.function.clone()),
        "arity" => Term::int(i64::from(closure.callable_arity())),
        "env" => {
            // Build a proper list from the env vector (external funs have none).
            let mut list = Term::nil();
            for v in closure.env.iter().rev() {
                list = Term::cons(v.clone(), list);
            }
            list
        }
        "index" => {
            if is_local {
                Term::int(i64::from(closure.old_index))
            } else {
                undefined()
            }
        }
        "uniq" => {
            if is_local {
                Term::int(i64::from(closure.old_uniq))
            } else {
                undefined()
            }
        }
        "new_index" => {
            if is_local {
                Term::int(i64::from(closure.index))
            } else {
                undefined()
            }
        }
        "pid" => {
            if is_local {
                // OTP `erl_bif_info.c` line 3943-3946:
                //   case am_pid:
                //     val = is_local_fun(funp) ? erts_init_process_id : am_undefined;
                // `erts_init_process_id` is the PID of the OTP `init` process,
                // always <0.0.0> (nonode@nohost, id=0, serial=0, creation=0).
                // DREAM returns the same constant regardless of which process
                // created the fun; the actual `creator` field is for ETF
                // encoding (NEW_FUN_EXT) only, not for fun_info/2.
                Term::pid(
                    table
                        .identity_domain()
                        .mint_pid(0, 0)
                        .expect("the init pid fields are valid"),
                )
            } else {
                undefined()
            }
        }
        // OTP `fun_info_2` case `am_refc`: a local fun reports a constant
        // refcount of 1 (`make_small(1)`); external funs report `undefined`.
        // The value is a fixed placeholder in OTP -- it does not expose the
        // live `ErlFunEntry` refcount -- so DREAM returns the same constant.
        "refc" => {
            if is_local {
                Term::int(1)
            } else {
                undefined()
            }
        }
        // `new_uniq` is the 16-byte module MD5 checksum (OTP `ErlFunEntry.uniq`,
        // set from `stp->beam.checksum` at load time). DREAM populates it in
        // `op_make_fun3` from `DreamModule::metadata.md5`. For external funs or
        // funs constructed without a loaded module the field is `None`; OTP
        // returns `undefined` for external funs, so we do the same.
        "new_uniq" => match (is_local, &closure.new_uniq) {
            (true, Some(md5)) => Term::binary(md5.to_vec()),
            _ => undefined(),
        },
        _ => return None,
    };
    Some(val)
}

/// `erlang:fun_info/1` -- retrieve the full property list of a fun.
///
/// In OTP this is a pure-Erlang wrapper (`erts/preloaded/src/erlang.erl`):
///
/// ```erlang
/// fun_info(Fun) when is_function(Fun) ->
///     Keys = [type,env,arity,name,uniq,index,new_uniq,new_index,module,pid],
///     fun_info_1(Keys, Fun, []);   %% prepend each {K,V}, drop undefined
/// ```
///
/// It folds the fixed key list, calls `fun_info/2` for each, DROPS any entry
/// whose value is `undefined`, and PREPENDS the surviving `{Key, Value}` pairs
/// onto the accumulator. The prepend reverses the iteration order, so the
/// observable proplist is `[pid, module, new_index, new_uniq, index, uniq,
/// name, arity, env, type]` for a local fun and `[module, name, arity, env,
/// type]` for an external `fun M:F/A` (the local-only keys drop out as
/// `undefined`). Verified differentially against OTP 29.0.5.
///
/// `refc` is deliberately NOT in OTP's `/1` key list, so it never appears here
/// even though `fun_info/2` answers it.
///
/// OTP source: `erts/preloaded/src/erlang.erl::fun_info/1` + `fun_info_1/3`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(
    module = "erlang",
    name = "fun_info",
    arity = 1,
    cost = 1,
    wants_process = true
)]
pub fn bif_fun_info_1(
    _caller: &dreamvm_term::Pid,
    fun_term: Term,
    table: &mut dreamvm_process::ResidentOps<'_>,
) -> Result<Term, Exception> {
    let closure = match fun_term.view() {
        ReprView::Fun(c) => c,
        _ => return Err(Exception::badarg_no_interner()),
    };

    // OTP's iteration order. The fold prepends, so the final list is the
    // reverse of this, with `undefined`-valued entries dropped.
    const KEYS: [&str; 10] = [
        "type",
        "env",
        "arity",
        "name",
        "uniq",
        "index",
        "new_uniq",
        "new_index",
        "module",
        "pid",
    ];

    let mut acc = Term::nil();
    for key in KEYS {
        let val = fun_info_value(closure, key, table)
            .expect("fun_info/1 iterates only known keys, fun_info_value must answer");
        if is_atom_named_val(&val, "undefined") {
            continue;
        }
        let pair = Term::tuple(vec![atom_term(key), val]);
        acc = Term::cons(pair, acc);
    }
    Ok(acc)
}

/// `true` if `term` is the atom with the given name. Local helper for the
/// `fun_info/1` `undefined`-drop test (the BIF crate has several `is_atom_named`
/// variants; this one is a self-contained value check that does not depend on
/// the `process.rs` cache).
fn is_atom_named_val(term: &Term, name: &str) -> bool {
    matches!(term.view(), ReprView::Atom(idx) if idx.atom().as_str() == name)
}

// ---------------------------------------------------------------------------
// erlang:++/2 and erlang:--/2 (list concat / subtract)
// ---------------------------------------------------------------------------

/// `erlang:++/2` -- list concatenation operator.
///
/// OTP: `erts/emulator/beam/bif.c` `lists_append_2`. Equivalent to
/// `lists:append/2`. Raises `badarg` if the first argument is not a proper
/// list.
///
/// Used by stdlib modules (e.g. `supervisor`) which emit `call_ext` to
/// `erlang:++/2` rather than the `bif2` shape.
///
/// K3 Gap B: OTP's append walks the left operand and charges
/// `BUMP_REDS(p, count / ELEMENTS_PER_RED)` with `ELEMENTS_PER_RED = 32`
/// (`erl_bif_lists.c:62,75`), trapping when it would overrun a slot. The cost
/// DSL `len(arg1) / 32` reproduces that growth over `arg1` (the copied LHS);
/// `arg2` is shared by reference and not walked. Proportional-without-trap per
/// Gap C.
pub fn append_lists(list1: Term, list2: Term) -> Result<Term, Exception> {
    append_lists_metered_owned(list1, list2)
        .map(|(term, _raw_cost)| term)
        .map_err(|(exc, _raw_cost)| exc)
}

fn append_raw_cost(len: u32) -> u32 {
    len / 32
}

fn append_initial_non_list_raw_cost(term: &Term) -> Option<u32> {
    let len = match term.view() {
        ReprView::Nil | ReprView::Cons(_, _) => return None,
        ReprView::Binary(bytes) => bytes.len().min(u32::MAX as usize) as u32,
        ReprView::Tuple(elems) => elems.len().min(u32::MAX as usize) as u32,
        ReprView::Map(map) => map.len().min(u32::MAX as usize) as u32,
        ReprView::HamtMap(map) => map.len().min(u32::MAX as usize) as u32,
        _ => 1,
    };
    Some(append_raw_cost(len))
}

fn append_validate_nil_rhs(list1: &Term) -> Result<u32, (Exception, u32)> {
    let mut copied_len = 0u32;
    let mut cur = list1;
    loop {
        match cur.view() {
            ReprView::Nil => return Ok(append_raw_cost(copied_len)),
            ReprView::Cons(_, pair_t) => {
                copied_len = copied_len.saturating_add(1);
                cur = pair_t;
            }
            _ => return Err((Exception::badarg_no_interner(), append_raw_cost(copied_len))),
        }
    }
}

pub(crate) fn append_lists_metered_owned(
    list1: Term,
    list2: Term,
) -> Result<(Term, u32), (Exception, u32)> {
    if let Some(raw_cost) = append_initial_non_list_raw_cost(&list1) {
        return Err((Exception::badarg_no_interner(), raw_cost));
    }

    if matches!(list2.view(), ReprView::Nil) {
        let raw_cost = append_validate_nil_rhs(&list1)?;
        return Ok((list1, raw_cost));
    }

    append_lists_metered(&list1, list2)
}

pub(crate) enum AppendBorrowedResult {
    KeepLeft,
    Value(Term),
}

pub(crate) fn append_lists_metered_borrowed(
    list1: &Term,
    list2: &Term,
) -> Result<(AppendBorrowedResult, u32), (Exception, u32)> {
    if let Some(raw_cost) = append_initial_non_list_raw_cost(list1) {
        return Err((Exception::badarg_no_interner(), raw_cost));
    }

    if matches!(list2.view(), ReprView::Nil) {
        let raw_cost = append_validate_nil_rhs(list1)?;
        return Ok((AppendBorrowedResult::KeepLeft, raw_cost));
    }

    append_lists_metered(list1, list2.clone())
        .map(|(term, raw_cost)| (AppendBorrowedResult::Value(term), raw_cost))
}

pub(crate) fn append_lists_metered(
    list1: &Term,
    list2: Term,
) -> Result<(Term, u32), (Exception, u32)> {
    const INLINE_PREFIX: usize = 4;

    if let Some(raw_cost) = append_initial_non_list_raw_cost(list1) {
        return Err((Exception::badarg_no_interner(), raw_cost));
    }

    let mut inline: [Option<Term>; INLINE_PREFIX] = std::array::from_fn(|_| None);
    let mut inline_len = 0usize;
    let mut spill: Vec<Term> = Vec::new();
    let mut copied_len = 0u32;
    let mut cur = list1;
    loop {
        match cur.view() {
            ReprView::Nil => break,
            ReprView::Cons(pair_h, pair_t) => {
                copied_len = copied_len.saturating_add(1);
                if inline_len < INLINE_PREFIX {
                    inline[inline_len] = Some(pair_h.clone());
                    inline_len += 1;
                } else {
                    spill.push(pair_h.clone());
                }
                cur = pair_t;
            }
            _ => return Err((Exception::badarg_no_interner(), append_raw_cost(copied_len))),
        }
    }
    let mut acc = list2;
    for elem in spill.into_iter().rev() {
        acc = Term::cons(elem, acc);
    }
    for elem in inline[..inline_len].iter_mut().rev() {
        let elem = elem.take().expect("inline append prefix slot is filled");
        acc = Term::cons(elem, acc);
    }
    Ok((acc, append_raw_cost(copied_len)))
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "erlang", name = "++", arity = 2, cost = "len(arg1) / 32")]
pub fn bif_append_op(list1: Term, list2: Term) -> Result<Term, Exception> {
    append_lists(list1, list2)
}

/// Selected `erlang:'++'/2` entry. The continuation owns its source roots and
/// copies only bounded chunks into the destination process heap.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(
    module = "erlang",
    name = "++",
    arity = 2,
    cost = 0,
    charge_owner = "continuation"
)]
pub fn bif_append_op_selected<'call>(
    _call: &mut NativeCall<'call>,
    _args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    dreamvm_bif_traits::NativeOutcome::YieldingBifStart(YieldingBifStart::new(AppendSeed))
}

#[cfg(feature = "term-heap-kernel-migration")]
const APPEND_ROOT_CHUNK: usize = 64;
#[cfg(feature = "term-heap-kernel-migration")]
const APPEND_CELLS_PER_SLICE: usize = 4_096;

#[cfg(feature = "term-heap-kernel-migration")]
struct AppendSeed;

#[cfg(feature = "term-heap-kernel-migration")]
impl YieldingBifSeed for AppendSeed {
    fn root_seed_count(&self) -> usize {
        4
    }

    fn root_seed(&self, index: usize) -> Option<YieldingRootSeed> {
        [
            YieldingRootSeed::Argument(0),
            YieldingRootSeed::Argument(0),
            YieldingRootSeed::Argument(1),
            YieldingRootSeed::Nil,
        ]
        .get(index)
        .copied()
    }

    fn bind(
        self: Box<Self>,
        roots: &[YieldingRootId],
        map_snapshots: &[dreamvm_error::YieldingMapSnapshotId],
    ) -> Result<Box<dyn YieldingBifContinuation>, YieldingResumeFailure> {
        let [left, cursor, right, reversed] = roots else {
            return Err(YieldingResumeFailure::InvalidRoot);
        };
        if !map_snapshots.is_empty() {
            return Err(YieldingResumeFailure::InvalidRoot);
        }
        Ok(Box::new(AppendContinuation {
            left: *left,
            cursor: *cursor,
            right: *right,
            reversed: *reversed,
            phase: AppendPhase::Left,
            right_nil: None,
            pending: [None; APPEND_ROOT_CHUNK],
            pending_len: 0,
            left_count: 0,
            charged: 0,
        }))
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Clone, Copy)]
enum AppendPhase {
    Left,
    Reverse,
}

#[cfg(feature = "term-heap-kernel-migration")]
struct AppendContinuation {
    left: YieldingRootId,
    cursor: YieldingRootId,
    right: YieldingRootId,
    reversed: YieldingRootId,
    phase: AppendPhase,
    right_nil: Option<bool>,
    pending: [Option<YieldingRootId>; APPEND_ROOT_CHUNK],
    pending_len: usize,
    left_count: u64,
    charged: u64,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl AppendContinuation {
    fn flush(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
        target: YieldingRootId,
    ) -> Result<(), YieldingResumeFailure> {
        if self.pending_len == 0 {
            return Ok(());
        }
        let len = self.pending_len;
        let mut roots = [target; APPEND_ROOT_CHUNK + 1];
        for (index, root) in self.pending[..len].iter().enumerate() {
            roots[index + 1] = root.ok_or(YieldingResumeFailure::InvalidRoot)?;
        }
        context.replace_root(target, &roots[..len + 1], move |builder, cohort| {
            let tail = cohort
                .get(0)
                .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?;
            let mut result = builder.existing(tail)?;
            for index in 1..=len {
                let head = cohort
                    .get(index)
                    .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?;
                let head = builder.existing(head)?;
                result = builder.cons(head, result)?;
            }
            builder.select_result(result)
        })?;
        for root in &mut self.pending[..len] {
            context.release_root(root.take().ok_or(YieldingResumeFailure::InvalidRoot)?)?;
        }
        self.pending_len = 0;
        Ok(())
    }

    fn retain_head(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
        head: YieldingRootId,
        target: YieldingRootId,
    ) -> Result<(), YieldingResumeFailure> {
        self.pending[self.pending_len] = Some(head);
        self.pending_len += 1;
        if self.pending_len == APPEND_ROOT_CHUNK {
            self.flush(context, target)?;
        }
        Ok(())
    }

    fn reductions(&self) -> u64 {
        // OTP's nil-RHS validation uses 32 cells per reduction. The copy
        // branch chooses 60 or 40 based on heap free words; the selected
        // yielding destination has no such query yet, so 60 is provisional.
        self.left_count / if self.right_nil == Some(true) { 32 } else { 60 }
    }

    fn charged_step(&mut self, completed: bool) -> YieldingBifStep {
        let total = self.reductions();
        let delta = u32::try_from(total - self.charged).expect("one append slice is bounded");
        self.charged = total;
        if completed {
            YieldingBifStep::Complete { reductions: delta }
        } else {
            YieldingBifStep::Yielded { reductions: delta }
        }
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
impl YieldingBifContinuation for AppendContinuation {
    fn resume(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        if self.right_nil.is_none() {
            self.right_nil = Some(matches!(
                context.etf_term_class(self.right)?,
                LexicalTermClass::Nil
            ));
        }
        let mut visited = 0;
        while visited < APPEND_CELLS_PER_SLICE {
            match self.phase {
                AppendPhase::Left => {
                    if self.pending_len == APPEND_ROOT_CHUNK {
                        self.flush(context, self.reversed)?;
                    }
                    match context.pop_list_root(self.cursor)? {
                        YieldingListCell::Cons { head } => {
                            self.left_count = self
                                .left_count
                                .checked_add(1)
                                .ok_or(YieldingResumeFailure::Build)?;
                            if self.right_nil == Some(true) {
                                context.release_root(head)?;
                            } else {
                                self.retain_head(context, head, self.reversed)?;
                            }
                            visited += 1;
                        }
                        YieldingListCell::Nil => {
                            if self.right_nil == Some(true) {
                                context.return_root(self.left)?;
                                return Ok(self.charged_step(true));
                            }
                            self.flush(context, self.reversed)?;
                            if self.left_count == 0 {
                                context.return_root(self.right)?;
                                return Ok(self.charged_step(true));
                            }
                            self.phase = AppendPhase::Reverse;
                        }
                        YieldingListCell::Improper => {
                            context.raise_badarg()?;
                            return Ok(self.charged_step(true));
                        }
                    }
                }
                AppendPhase::Reverse => {
                    if self.pending_len == APPEND_ROOT_CHUNK {
                        self.flush(context, self.right)?;
                    }
                    match context.pop_list_root(self.reversed)? {
                        YieldingListCell::Cons { head } => {
                            self.retain_head(context, head, self.right)?;
                            visited += 1;
                        }
                        YieldingListCell::Nil => {
                            self.flush(context, self.right)?;
                            context.return_root(self.right)?;
                            return Ok(self.charged_step(true));
                        }
                        YieldingListCell::Improper => {
                            return Err(YieldingResumeFailure::BackendInvariant);
                        }
                    }
                }
            }
        }
        Ok(self.charged_step(false))
    }
}

/// `erlang:--/2` -- list subtraction operator.
///
/// OTP: `erts/emulator/beam/bif.c` `subtract_2`. Removes the first
/// occurrence in `list1` of each element of `list2`, in order. Raises
/// `badarg` if either argument is not a proper list.
///
/// Cost is size-proportional (K3 Gap B): the C `subtract` charges
/// `ELEMENTS_PER_RED = 32` per reduction over the left-hand list and traps
/// when out of budget (`erl_bif_lists.c:574-595`). `len(arg1)` is the LHS
/// length, the dominant cost (matching `lists:subtract/2` and the `++` n/32).
#[dreamvm_bif_macro::bif(module = "erlang", name = "--", arity = 2, cost = "len(arg1) / 32")]
pub fn bif_subtract_op(list1: Term, list2: Term) -> Result<Term, Exception> {
    // Collect both into Vecs.
    let mut left: Vec<Term> = Vec::new();
    let mut cur = list1.clone();
    loop {
        match cur.into_repr_owned() {
            ReprOwned::Nil => break,
            ReprOwned::Cons(pair_h, pair_t) => {
                let (h, t) = (pair_h, pair_t);
                left.push(h);
                cur = t;
            }
            _ => return Err(Exception::badarg_no_interner()),
        }
    }
    let mut right: Vec<Term> = Vec::new();
    let mut cur = list2.clone();
    loop {
        match cur.into_repr_owned() {
            ReprOwned::Nil => break,
            ReprOwned::Cons(pair_h, pair_t) => {
                let (h, t) = (pair_h, pair_t);
                right.push(h);
                cur = t;
            }
            _ => return Err(Exception::badarg_no_interner()),
        }
    }
    // For each element of right, remove the first occurrence in left.
    // OTP `erl_bif_lists.c` `subtract_2` matches elements with `EQ`
    // (the naive path) / `CMP_TERM` (the set path) -- both are exact
    // `=:=` semantics, so an integer never matches a numerically-equal
    // float (`[1.0] -- [1]` keeps the `1.0`). Use strict `==` on Term
    // (which maps to `=:=`), NOT the loose `cmp_equiv_eq` (`==`).
    //
    // Two paths, as OTP has: a scan for small inputs and a set above a
    // threshold. The scan alone is O(|right| x |left|) *plus* an O(|left|)
    // shift per hit, which is what made `lists_SUITE:subtract` take 224s
    // against C BEAM's 1.9s -- 262k-element operands measured ~40-90x slower
    // before this. `Hash for Term` is documented consistent with `Eq`
    // (`=:=`), so a count map decides membership with the same semantics the
    // scan does.
    const SET_THRESHOLD: usize = 16;
    if right.len() > SET_THRESHOLD {
        // Counting is equivalent to "remove the first occurrence of each
        // right element": an element of `left` is dropped exactly while
        // budget for its value remains, and `left` is walked in order.
        let mut budget: std::collections::HashMap<Term, usize> =
            std::collections::HashMap::with_capacity(right.len());
        for r in right {
            *budget.entry(r).or_insert(0) += 1;
        }
        let mut kept = Vec::with_capacity(left.len());
        for elem in left {
            match budget.get_mut(&elem) {
                Some(remaining) if *remaining > 0 => *remaining -= 1,
                _ => kept.push(elem),
            }
        }
        left = kept;
    } else {
        for r in right {
            if let Some(pos) = left.iter().position(|l| *l == r) {
                left.remove(pos);
            }
        }
    }
    // Rebuild a proper list from the remaining elements.
    let mut acc = Term::nil();
    for elem in left.into_iter().rev() {
        acc = Term::cons(elem, acc);
    }
    Ok(acc)
}

// ---------------------------------------------------------------------------
// erlang:tuple_to_list/1
// ---------------------------------------------------------------------------

/// `erlang:tuple_to_list/1` -- convert a tuple to a proper list of its elements.
///
/// Returns the elements of the tuple as a proper list in order.
/// Raises `error:badarg` if the argument is not a tuple.
///
/// OTP source: `erts/emulator/beam/bif.c` `tuple_to_list_1`.
/// The OTP implementation walks the tuple backwards building a list via CONS
/// to avoid a reverse pass; DREAM does the same by iterating in reverse.
#[dreamvm_bif_macro::bif(module = "erlang", name = "tuple_to_list", arity = 1, cost = 1)]
pub fn bif_tuple_to_list(tuple: Term) -> Result<Term, Exception> {
    match tuple.view() {
        ReprView::Tuple(elems) => {
            // Build the list tail-first (same order as OTP's backwards CONS loop).
            let mut list = Term::nil();
            for elem in elems.iter().rev() {
                list = Term::cons(elem.clone(), list);
            }
            Ok(list)
        }
        _ => Err(Exception::badarg_no_interner()),
    }
}

// ---------------------------------------------------------------------------
// erlang:list_to_tuple/1
// ---------------------------------------------------------------------------

/// `erlang:list_to_tuple/1` -- convert a proper list to a tuple.
///
/// Returns a tuple whose elements are the elements of the list in order.
/// Raises `error:badarg` if the argument is not a proper list (i.e. is an
/// improper list or not a list at all).
///
/// OTP source: `erts/emulator/beam/bif.c` `list_to_tuple_1`.
/// OTP calls `erts_list_length` which returns -1 for improper lists; DREAM
/// mirrors this by returning `badarg` on any non-Nil/Cons tail.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "erlang", name = "list_to_tuple", arity = 1, cost = 1)]
pub fn bif_list_to_tuple(list: Term) -> Result<Term, Exception> {
    let mut elems: Vec<Term> = Vec::new();
    let mut cur = list;
    loop {
        match cur.into_repr_owned() {
            ReprOwned::Nil => return Ok(Term::tuple(elems)),
            ReprOwned::Cons(cell_h, cell_t) => {
                // OTP `list_to_tuple_1` (`bif.c:3787`) rejects a list whose length
                // exceeds ERTS_MAX_TUPLE_SIZE before allocating the tuple.
                if elems.len() as i64 >= ERTS_MAX_TUPLE_SIZE {
                    return Err(Exception::badarg_no_interner());
                }
                elems.push(cell_h);
                cur = cell_t;
            }
            // Improper list tail or non-list type: badarg.
            _ => return Err(Exception::badarg_no_interner()),
        }
    }
}

/// Selected lexical `erlang:list_to_tuple/1` implementation.
///
/// One bounded list walk retains every element as a transaction-local pin in
/// list order. The destination tuple is then staged and published through one
/// resident return-build transaction. As in OTP 29.0.5, improper and non-list
/// inputs raise `badarg`, and arities above `ERTS_MAX_TUPLE_SIZE` are rejected
/// before tuple construction.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "erlang", name = "list_to_tuple", arity = 1, cost = 1)]
pub fn bif_list_to_tuple_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let mut pins: Vec<NativePinned<'call>> = Vec::new();
    let mut stopped_by = None;
    let visit = args.with_term_ref(0, |list| {
        list.visit_list(ERTS_MAX_TUPLE_SIZE as usize, |item| match item {
            TermRefListItem::Element(element) => {
                if pins.try_reserve(1).is_err() {
                    stopped_by = Some(NativeCallInstallRejection::Allocation);
                    return false;
                }
                match call.pin(element) {
                    Ok(pin) => {
                        pins.push(pin);
                        true
                    }
                    Err(failure) => {
                        stopped_by = Some(failure);
                        false
                    }
                }
            }
            TermRefListItem::ImproperTail(_) => true,
        })
    });

    let list_visit = match visit {
        Ok(Ok(visit)) => visit,
        Ok(Err(RegionSetTermProjectionRejection::Allocation))
        | Err(BifArgAccessRejection::Projection(RegionSetTermProjectionRejection::Allocation)) => {
            return selected_list_to_tuple_exception(call, ExceptionSpec::SystemLimit);
        }
        Ok(Err(_)) | Err(_) => {
            return selected_list_to_tuple_exception(call, ExceptionSpec::RustPanic);
        }
    };
    if let Some(failure) = stopped_by {
        return selected_list_to_tuple_install_failure(call, failure);
    }
    match list_visit {
        TermRefListVisit::Proper { elements } if elements == pins.len() => {}
        TermRefListVisit::Improper { .. } | TermRefListVisit::Limit { .. } => {
            return selected_list_to_tuple_exception(call, ExceptionSpec::Badarg);
        }
        TermRefListVisit::Proper { .. }
        | TermRefListVisit::Stopped { .. }
        | TermRefListVisit::Cycle { .. } => {
            return selected_list_to_tuple_exception(call, ExceptionSpec::RustPanic);
        }
    }

    let outcome = call.return_built_with_pins(args, &[], &pins, |builder| {
        let mut fields = Vec::new();
        fields
            .try_reserve_exact(pins.len())
            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
        for ordinal in 0..pins.len() {
            fields.push(builder.pinned(ordinal)?);
        }
        let tuple = builder.tuple(&fields)?;
        builder.select(tuple)
    });
    match outcome {
        Ok(outcome) => outcome,
        Err(failure) => selected_list_to_tuple_install_failure(call, failure),
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_list_to_tuple_install_failure<'call>(
    call: &mut NativeCall<'call>,
    failure: NativeCallInstallRejection,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let exception = match failure {
        NativeCallInstallRejection::Allocation
        | NativeCallInstallRejection::Build(RegionSetTermBuildRejection::Allocation) => {
            ExceptionSpec::SystemLimit
        }
        NativeCallInstallRejection::ForeignCall
        | NativeCallInstallRejection::ArgumentOutOfRange
        | NativeCallInstallRejection::TerminalAlreadyInstalled
        | NativeCallInstallRejection::BackendInvariant
        | NativeCallInstallRejection::Build(_) => ExceptionSpec::RustPanic,
    };
    selected_list_to_tuple_exception(call, exception)
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_list_to_tuple_exception<'call>(
    call: &mut NativeCall<'call>,
    exception: ExceptionSpec,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    call.raise(exception)
        .expect("a rejected list conversion leaves the exception terminal available")
}

// ---------------------------------------------------------------------------
// erlang:size/1
// ---------------------------------------------------------------------------

/// `erlang:size/1` -- return the size of a tuple or binary.
///
/// For a tuple, returns its arity (element count).
/// For a bitstring, returns the number of complete bytes (`floor(bit_count / 8)`).
/// Raises `error:badarg` for any other type.
///
/// Note: for sub-byte bitstrings, `size/1` uses **floor** division (OTP's
/// `BYTE_SIZE` = `x >> 3`), while `byte_size/1` uses **ceiling** division
/// (OTP's `NBYTES` = `(x+7) >> 3`). This is the legacy combined BIF
/// superseded by `tuple_size/1` and `byte_size/1` but still required by OTP
/// stdlib code.
///
/// OTP probed on 29.0.5: `size(<<5:3>>) = 0`, `size(<<0:9>>) = 1`,
/// `byte_size(<<5:3>>) = 1`, `byte_size(<<0:9>>) = 2`.
///
/// OTP source: `erts/emulator/beam/erl_bif_guard.c` `size_1`
/// (`BYTE_SIZE(bitstring_size(BIF_ARG_1))` where `BYTE_SIZE(x) = x >> 3`).
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "erlang", name = "size", arity = 1, cost = 1)]
pub fn bif_size(term: Term) -> Result<Term, Exception> {
    match term.view() {
        ReprView::Tuple(elems) => Ok(Term::from(elems.len() as i64)),
        ReprView::Binary(bytes) => Ok(Term::from(bytes.len() as i64)),
        // Sub-byte bitstring: floor(bit_len / 8). OTP's BYTE_SIZE macro.
        // OTP source: erl_bif_guard.c size_1 (BYTE_SIZE = x >> 3).
        ReprView::BitBinary(bb) => Ok(Term::from((bb.bit_len() / 8) as i64)),
        _ => Err(Exception::badarg_no_interner()),
    }
}

/// Selected lexical `erlang:size/1` returns tuple arity or whole bytes in a
/// bitstring. OTP floors a partial final byte for this legacy combined BIF.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "erlang", name = "size", arity = 1, cost = 1)]
pub fn bif_size_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let size = match args.with_term_ref(0, |term| {
        if let Some(arity) = term.tuple_arity()? {
            return Ok(Some(arity as i64));
        }
        // A u64 bit extent divided by eight always fits i64.
        Ok(term.bitstring_bit_len()?.map(|bits| (bits / 8) as i64))
    }) {
        Ok(Ok(Some(size))) => size,
        Ok(Ok(None)) => return selected_size_exception(call, ExceptionSpec::Badarg),
        Ok(Err(rejection)) => {
            return selected_size_exception(
                call,
                crate::arith::selected_projection_exception(rejection),
            );
        }
        Err(rejection) => {
            return selected_size_exception(
                call,
                crate::arith::selected_access_exception(rejection),
            );
        }
    };
    match call.return_built(args, &[], move |builder| {
        let value = builder.signed_integer(size)?;
        builder.select(value)
    }) {
        Ok(outcome) => outcome,
        Err(rejection) => {
            selected_size_exception(call, crate::arith::selected_install_exception(rejection))
        }
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_size_exception<'call>(
    call: &mut NativeCall<'call>,
    exception: ExceptionSpec,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    call.raise(exception)
        .expect("rejected size result leaves the exception terminal available")
}

// ---------------------------------------------------------------------------
// erlang:byte_size/1
// ---------------------------------------------------------------------------

/// `erlang:byte_size/1` -- return the number of bytes needed to hold a bitstring.
///
/// Accepts any bitstring (byte-aligned binary or sub-byte bitstring).
/// Returns `ceil(bit_count / 8)` -- rounds UP, never raises for a bitstring.
/// Raises `error:badarg` if the argument is not a bitstring.
///
/// OTP source: `erts/emulator/beam/erl_bif_guard.c` `byte_size_1`
/// (`NBYTES(bitstring_size(...))` where `NBYTES(x) = (x+7) >> 3`).
/// Probed on OTP 29.0.5: `byte_size(<<5:3>>) = 1`, `byte_size(<<0:9>>) = 2`,
/// `byte_size(<<255:8>>) = 1`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "erlang", name = "byte_size", arity = 1, cost = 1)]
pub fn bif_byte_size(binary: Term) -> Result<Term, Exception> {
    match binary.view() {
        ReprView::Binary(bytes) => Ok(Term::from(bytes.len() as i64)),
        // Sub-byte bitstring: ceil(bit_len / 8). OTP's NBYTES macro.
        // OTP source: erl_bif_guard.c byte_size_1 + erl_bits.h NBYTES.
        ReprView::BitBinary(bb) => Ok(Term::from(bb.bit_len().div_ceil(8) as i64)),
        // A match context here represents a sub-binary slice produced by binary
        // pattern matching (e.g. the `T` in `<<$\n, T/binary>>`). OTP's
        // byte_size_1 accepts any bitstring (including a context-backed slice)
        // and returns NBYTES(size). DREAM mirrors this.
        //
        // OTP source: erts/emulator/beam/erl_bif_guard.c byte_size_1 +
        // erts/emulator/beam/erl_bits.h NBYTES macro.
        ReprView::MatchContext(ctx) => {
            let bits = ctx.bits_remaining();
            Ok(Term::from(bits.div_ceil(8) as i64))
        }
        _ => Err(Exception::badarg_no_interner()),
    }
}

/// Selected lexical `erlang:byte_size/1` implementation.
///
/// The resident classifier exposes the exact bit extent without copying the
/// payload or retaining storage authority. OTP's `NBYTES` law rounds a partial
/// final byte upward, so byte-aligned binaries and non-byte-aligned bitstrings
/// share this bounded scalar path.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "erlang", name = "byte_size", arity = 1, cost = 1)]
pub fn bif_byte_size_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let terminal = args.with_term_ref(0, |binary| match binary.bitstring_bit_len() {
        Ok(Some(bit_len)) => match i64::try_from(bit_len.div_ceil(8)) {
            Ok(bytes) => call.return_small(args, bytes),
            Err(_) => call.raise(ExceptionSpec::RustPanic),
        },
        Ok(None) => call.raise(ExceptionSpec::Badarg),
        Err(RegionSetTermProjectionRejection::Allocation) => call.raise(ExceptionSpec::SystemLimit),
        Err(
            RegionSetTermProjectionRejection::OwnerStorageMalformed
            | RegionSetTermProjectionRejection::TupleIndexOutOfBounds { .. }
            | RegionSetTermProjectionRejection::TraversalControlMismatch,
        ) => call.raise(ExceptionSpec::RustPanic),
    });
    match terminal {
        Ok(Ok(outcome)) => outcome,
        Ok(Err(failure)) => selected_byte_size_install_failure(call, failure),
        Err(BifArgAccessRejection::Projection(RegionSetTermProjectionRejection::Allocation)) => {
            selected_byte_size_exception(call, ExceptionSpec::SystemLimit)
        }
        Err(
            BifArgAccessRejection::OutOfRange { .. }
            | BifArgAccessRejection::Resident(_)
            | BifArgAccessRejection::Projection(_)
            | BifArgAccessRejection::BackendInvariant,
        ) => selected_byte_size_exception(call, ExceptionSpec::RustPanic),
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_byte_size_install_failure<'call>(
    call: &mut NativeCall<'call>,
    failure: NativeCallInstallRejection,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let exception = match failure {
        NativeCallInstallRejection::Allocation
        | NativeCallInstallRejection::Build(
            RegionSetTermBuildRejection::Allocation | RegionSetTermBuildRejection::Capacity,
        ) => ExceptionSpec::SystemLimit,
        NativeCallInstallRejection::ForeignCall
        | NativeCallInstallRejection::ArgumentOutOfRange
        | NativeCallInstallRejection::TerminalAlreadyInstalled
        | NativeCallInstallRejection::BackendInvariant
        | NativeCallInstallRejection::Build(_) => ExceptionSpec::RustPanic,
    };
    selected_byte_size_exception(call, exception)
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_byte_size_exception<'call>(
    call: &mut NativeCall<'call>,
    exception: ExceptionSpec,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    call.raise(exception)
        .expect("a rejected byte_size terminal leaves the exception terminal available")
}

// ---------------------------------------------------------------------------
// erlang:bit_size/1
// ---------------------------------------------------------------------------

/// `erlang:bit_size/1` -- return the exact number of bits in a bitstring.
///
/// Accepts any bitstring (byte-aligned binary or sub-byte bitstring) and a
/// legal live match context. Returns the raw bit count, or the context's
/// remaining bit count; never raises for either accepted representation.
/// Raises `error:badarg` for every other representation.
///
/// OTP source: `erts/emulator/beam/erl_bif_guard.c` `bit_size_1`
/// (`bitstring_size(BIF_ARG_1)` returns bits directly).
/// Probed on OTP 29.0.5: `bit_size(<<5:3>>) = 3`, `bit_size(<<0:9>>) = 9`,
/// `bit_size(<<255:8>>) = 8`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "erlang", name = "bit_size", arity = 1, cost = 1)]
pub fn bif_bit_size(binary: Term) -> Result<Term, Exception> {
    match binary.view() {
        ReprView::Binary(bytes) => Ok(Term::from((bytes.len() as i64) * 8)),
        // Sub-byte bitstring: the stored bit_len is the exact count.
        // OTP source: erts/emulator/beam/erl_bif_guard.c bit_size_1.
        ReprView::BitBinary(bb) => Ok(Term::from(bb.bit_len() as i64)),
        // Match context: remaining bits (same reasoning as byte_size above).
        // OTP source: erts/emulator/beam/erl_bif_guard.c bit_size_1.
        ReprView::MatchContext(ctx) => Ok(Term::from(ctx.bits_remaining() as i64)),
        _ => Err(Exception::badarg_no_interner()),
    }
}

/// Selected lexical `erlang:bit_size/1` implementation.
///
/// The resident projection validates binaries, bitstrings, and live match
/// contexts without copying their payload. Every admitted backing source is
/// capped below the small-integer limit, so an out-of-range bit count is an
/// internal invariant failure rather than a user-visible size policy.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "erlang", name = "bit_size", arity = 1, cost = 1)]
pub fn bif_bit_size_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let terminal = args.with_term_ref(0, |binary| match binary.bitstring_bit_len() {
        Ok(Some(bit_len)) => match i64::try_from(bit_len) {
            Ok(bits) => call.return_small(args, bits),
            Err(_) => call.raise(ExceptionSpec::RustPanic),
        },
        Ok(None) => call.raise(ExceptionSpec::Badarg),
        Err(RegionSetTermProjectionRejection::Allocation) => call.raise(ExceptionSpec::SystemLimit),
        Err(
            RegionSetTermProjectionRejection::OwnerStorageMalformed
            | RegionSetTermProjectionRejection::TupleIndexOutOfBounds { .. }
            | RegionSetTermProjectionRejection::TraversalControlMismatch,
        ) => call.raise(ExceptionSpec::RustPanic),
    });
    match terminal {
        Ok(Ok(outcome)) => outcome,
        Ok(Err(failure)) => selected_bit_size_install_failure(call, failure),
        Err(BifArgAccessRejection::Projection(RegionSetTermProjectionRejection::Allocation)) => {
            selected_bit_size_exception(call, ExceptionSpec::SystemLimit)
        }
        Err(
            BifArgAccessRejection::OutOfRange { .. }
            | BifArgAccessRejection::Resident(_)
            | BifArgAccessRejection::Projection(_)
            | BifArgAccessRejection::BackendInvariant,
        ) => selected_bit_size_exception(call, ExceptionSpec::RustPanic),
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_bit_size_install_failure<'call>(
    call: &mut NativeCall<'call>,
    failure: NativeCallInstallRejection,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let exception = match failure {
        NativeCallInstallRejection::Allocation
        | NativeCallInstallRejection::Build(
            RegionSetTermBuildRejection::Allocation | RegionSetTermBuildRejection::Capacity,
        ) => ExceptionSpec::SystemLimit,
        NativeCallInstallRejection::ForeignCall
        | NativeCallInstallRejection::ArgumentOutOfRange
        | NativeCallInstallRejection::TerminalAlreadyInstalled
        | NativeCallInstallRejection::BackendInvariant
        | NativeCallInstallRejection::Build(_) => ExceptionSpec::RustPanic,
    };
    selected_bit_size_exception(call, exception)
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_bit_size_exception<'call>(
    call: &mut NativeCall<'call>,
    exception: ExceptionSpec,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    call.raise(exception)
        .expect("a rejected bit_size terminal leaves the exception terminal available")
}

// ---------------------------------------------------------------------------
// erlang:atom_to_list/1
// ---------------------------------------------------------------------------

/// `erlang:atom_to_list/1` -- convert an atom to a charlist (list of codepoints).
///
/// Returns the Unicode codepoints of the atom's name as a proper list of
/// small integers. An empty atom produces `[]`. Raises `error:badarg` on any
/// non-atom argument.
///
/// OTP source: `erts/emulator/beam/bif.c:3176` (`atom_to_list_1`): reads the
/// UTF-8 atom name via `erts_atom_get_name` and converts via
/// `erts_utf8_to_list`, producing one integer per Unicode codepoint.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "erlang", name = "atom_to_list", arity = 1, cost = 1)]
pub fn bif_atom_to_list(atom: Term) -> Result<Term, Exception> {
    let name = match atom.view() {
        ReprView::Atom(idx) => idx.atom().as_str().to_owned(),
        _ => return Err(Exception::badarg_no_interner()),
    };
    // Build the list tail-first (same order as OTP's backwards CONS loop).
    let mut list = Term::nil();
    for cp in name.chars().rev() {
        let codepoint = Term::int(cp as i64);
        list = Term::cons(codepoint, list);
    }
    Ok(list)
}

/// Selected `erlang:atom_to_list/1` projects canonical atom identity under
/// the lexical argument loan and constructs Unicode codepoints in the caller's
/// destination. OTP's `bif.c::atom_to_list_1` uses the same UTF-8 decoding.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "erlang", name = "atom_to_list", arity = 1, cost = 1)]
pub fn bif_atom_to_list_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let atom = match args.with_term_ref(0, |value| value.as_atom()) {
        Ok(Ok(Some(atom))) => atom,
        Ok(Ok(None)) => return selected_atom_conversion_exception(call, ExceptionSpec::Badarg),
        Ok(Err(rejection)) => {
            return selected_atom_conversion_exception(
                call,
                crate::arith::selected_projection_exception(rejection),
            );
        }
        Err(rejection) => {
            return selected_atom_conversion_exception(
                call,
                crate::arith::selected_access_exception(rejection),
            );
        }
    };
    match call.return_built(args, &[], move |builder| {
        let mut list = builder.nil()?;
        for character in atom.as_str().chars().rev() {
            let codepoint = builder.small(i64::from(u32::from(character)))?;
            list = builder.cons(codepoint, list)?;
        }
        builder.select(list)
    }) {
        Ok(outcome) => outcome,
        Err(rejection) => selected_atom_conversion_exception(
            call,
            crate::arith::selected_install_exception(rejection),
        ),
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_atom_conversion_exception<'call>(
    call: &mut NativeCall<'call>,
    exception: ExceptionSpec,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    call.raise(exception)
        .expect("a rejected atom conversion leaves the exception terminal available")
}

// ---------------------------------------------------------------------------
// erlang:list_to_atom/1 + erlang:list_to_existing_atom/1
// ---------------------------------------------------------------------------
//
// These need the node-global atom table (DREAM's `erts_atom_table` analogue)
// to intern into / read back. Default dispatch reaches that table through the
// interpreter runtime-atom intercept. Selected `list_to_atom/1` instead uses
// the lexical process table and its closed canonical-atom capability; no raw
// table or packed atom index crosses into this crate. The remaining default
// and existing-atom registrations stay as misroute stubs for lowering and
// builtin-query compatibility. Reaching one is a dispatch bug, so it raises
// `error:dream_atom_misroute`, loud and greppable, rather than minting through
// a throwaway table.

/// The typed error an atom-conversion BIF stub raises when a dispatch path
/// misroutes the call into the BIF table instead of the interp intercept that
/// reaches the node atom table. Mirrors `pdict_misroute`: any error here is a
/// VM dispatch bug, not a user error, so the reason atom is DREAM-specific.
fn atom_misroute(mfa: &str) -> Exception {
    static MISROUTE: OnceLock<erly_symbols::Atom> = OnceLock::new();
    tracing::error!(
        mfa,
        "atom-conversion BIF body reached through the BIF table -- the \
         dreamvm-interp `dispatch::runtime_atom` intercept serves every \
         compiled-code call site (op_bif1/op_bif2, CallExt, call_fun, and the \
         dynamic-apply sites), so a dispatch path skipped it; raising \
         error:dream_atom_misroute"
    );
    let a = MISROUTE
        .get_or_init(|| {
            erly_symbols::Atom::from_utf8(b"dream_atom_misroute")
                .expect("dream_atom_misroute is a valid atom")
        })
        .clone();
    Exception::error(Term::atom(a))
}

/// `erlang:list_to_atom/1` -- misroute stub; served by
/// `dreamvm-interp::dispatch::runtime_atom`. See the section comment.
// #[interp_override_ok]
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "erlang", name = "list_to_atom", arity = 1, cost = 1)]
pub fn bif_list_to_atom(_list: Term) -> Result<Term, Exception> {
    Err(atom_misroute("erlang:list_to_atom/1"))
}

#[cfg(feature = "term-heap-kernel-migration")]
const SELECTED_ATOM_MAX_CHARS: usize = 255;

#[cfg(feature = "term-heap-kernel-migration")]
const SELECTED_ATOM_MAX_UTF8_BYTES: usize = SELECTED_ATOM_MAX_CHARS * 4;

#[cfg(feature = "term-heap-kernel-migration")]
enum SelectedAtomNamePush {
    Accepted,
    Invalid,
    Invariant,
}

#[cfg(feature = "term-heap-kernel-migration")]
struct SelectedAtomName {
    bytes: [u8; SELECTED_ATOM_MAX_UTF8_BYTES],
    len: usize,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl SelectedAtomName {
    fn new() -> Self {
        Self {
            bytes: [0; SELECTED_ATOM_MAX_UTF8_BYTES],
            len: 0,
        }
    }

    fn push_small(&mut self, value: Option<i64>) -> SelectedAtomNamePush {
        let Some(value) = value.and_then(|value| u32::try_from(value).ok()) else {
            return SelectedAtomNamePush::Invalid;
        };
        let Some(character) = char::from_u32(value) else {
            return SelectedAtomNamePush::Invalid;
        };
        let mut encoded = [0; 4];
        let encoded = character.encode_utf8(&mut encoded).as_bytes();
        let Some(end) = self.len.checked_add(encoded.len()) else {
            return SelectedAtomNamePush::Invariant;
        };
        let Some(destination) = self.bytes.get_mut(self.len..end) else {
            return SelectedAtomNamePush::Invariant;
        };
        destination.copy_from_slice(encoded);
        self.len = end;
        SelectedAtomNamePush::Accepted
    }

    fn as_str(&self) -> Result<&str, std::str::Utf8Error> {
        std::str::from_utf8(&self.bytes[..self.len])
    }
}

/// Selected lexical `erlang:list_to_atom/1` implementation.
///
/// OTP 29 `erts/emulator/beam/bif.c::list_to_atom_1` delegates to
/// `erts/emulator/beam/utils.c::erts_unicode_list_to_buf`, which accepts at
/// most 255 Unicode scalar values. It checks the list shape and limit before
/// inspecting the next cons head, so an improper tail after 255 elements is
/// `badarg`, while any 256th cons is `system_limit`. The complete name is
/// validated before this body invokes the process-scoped canonical atom-table
/// capability.
#[cfg(feature = "term-heap-kernel-migration")]
// #[interp_override_ok]
#[dreamvm_bif_macro::bif(
    module = "erlang",
    name = "list_to_atom",
    arity = 1,
    cost = 1,
    wants_process = true
)]
pub fn bif_list_to_atom_selected<'call>(
    _caller: &dreamvm_term::Pid,
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    process: &mut ProcessBifContext<'_>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let mut name = SelectedAtomName::new();
    let mut stopped_by = None;
    let visit = args.with_term_ref(0, |list| {
        list.visit_list(SELECTED_ATOM_MAX_CHARS, |item| match item {
            TermRefListItem::Element(element) => match name.push_small(element.as_small()) {
                SelectedAtomNamePush::Accepted => true,
                SelectedAtomNamePush::Invalid => {
                    stopped_by = Some(ExceptionSpec::Badarg);
                    false
                }
                SelectedAtomNamePush::Invariant => {
                    stopped_by = Some(ExceptionSpec::RustPanic);
                    false
                }
            },
            TermRefListItem::ImproperTail(_) => true,
        })
    });
    let list_visit = match visit {
        Ok(Ok(visit)) => visit,
        Ok(Err(RegionSetTermProjectionRejection::Allocation))
        | Err(BifArgAccessRejection::Projection(RegionSetTermProjectionRejection::Allocation)) => {
            return selected_list_to_atom_exception(call, ExceptionSpec::SystemLimit);
        }
        Ok(Err(_)) | Err(_) => {
            return selected_list_to_atom_exception(call, ExceptionSpec::RustPanic);
        }
    };
    if let Some(exception) = stopped_by {
        return if matches!(list_visit, TermRefListVisit::Stopped { .. }) {
            selected_list_to_atom_exception(call, exception)
        } else {
            selected_list_to_atom_exception(call, ExceptionSpec::RustPanic)
        };
    }
    match list_visit {
        TermRefListVisit::Proper { .. } => {}
        TermRefListVisit::Improper { .. } => {
            return selected_list_to_atom_exception(call, ExceptionSpec::Badarg);
        }
        TermRefListVisit::Limit { .. } => {
            return selected_list_to_atom_exception(call, ExceptionSpec::SystemLimit);
        }
        TermRefListVisit::Stopped { .. } | TermRefListVisit::Cycle { .. } => {
            return selected_list_to_atom_exception(call, ExceptionSpec::RustPanic);
        }
    }

    let name = match name.as_str() {
        Ok(name) => name,
        Err(_) => return selected_list_to_atom_exception(call, ExceptionSpec::RustPanic),
    };
    let atom = match process.intern_atom_name(name) {
        Ok(atom) => atom,
        Err(SelectedAtomInternRejection::SystemLimit) => {
            return selected_list_to_atom_exception(call, ExceptionSpec::SystemLimit);
        }
    };
    match call.return_atom(args, atom) {
        Ok(outcome) => outcome,
        Err(failure) => selected_list_to_atom_install_failure(call, failure),
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_list_to_atom_install_failure<'call>(
    call: &mut NativeCall<'call>,
    failure: NativeCallInstallRejection,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let exception = match failure {
        NativeCallInstallRejection::Allocation
        | NativeCallInstallRejection::Build(
            RegionSetTermBuildRejection::Allocation | RegionSetTermBuildRejection::Capacity,
        ) => ExceptionSpec::SystemLimit,
        NativeCallInstallRejection::ForeignCall
        | NativeCallInstallRejection::ArgumentOutOfRange
        | NativeCallInstallRejection::TerminalAlreadyInstalled
        | NativeCallInstallRejection::BackendInvariant
        | NativeCallInstallRejection::Build(_) => ExceptionSpec::RustPanic,
    };
    selected_list_to_atom_exception(call, exception)
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_list_to_atom_exception<'call>(
    call: &mut NativeCall<'call>,
    exception: ExceptionSpec,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    call.raise(exception)
        .expect("a rejected list_to_atom terminal leaves the exception terminal available")
}

/// Misroute stub for `erlang:list_to_existing_atom/1`.
///
/// Default dispatch serves this BIF through
/// `dreamvm-interp::dispatch::runtime_atom`. The selected compatibility route
/// is not active yet and must not reach this body. See the section comment.
// #[interp_override_ok]
#[dreamvm_bif_macro::bif(module = "erlang", name = "list_to_existing_atom", arity = 1, cost = 1)]
pub fn bif_list_to_existing_atom(_list: Term) -> Result<Term, Exception> {
    Err(atom_misroute("erlang:list_to_existing_atom/1"))
}

// ---------------------------------------------------------------------------
// erlang:integer_to_list/1
// ---------------------------------------------------------------------------

/// `erlang:integer_to_list/1` -- convert an integer to its decimal charlist.
///
/// Returns the decimal representation as a proper list of character codepoints.
/// Negative integers include the `-` sign as the first codepoint (0x2D).
/// Bignum integers (`Repr::BigInt`) are formatted via `num_bigint`'s `Display`.
///
/// OTP source: `erts/emulator/beam/bif.c:3303` (`integer_to_list_1`) /
/// `bif.c:3256` (`integer_to_list`): routes to `Sint_to_buf` for smalls and
/// `erts_big_to_list` for bignums, both in base 10.
#[dreamvm_bif_macro::bif(module = "erlang", name = "integer_to_list", arity = 1, cost = 1)]
pub fn bif_integer_to_list(integer: Term) -> Result<Term, Exception> {
    let s = match integer.view() {
        ReprView::Int(n) => n.to_string(),
        ReprView::BigInt(n) => n.to_string(),
        _ => return Err(Exception::badarg_no_interner()),
    };
    let mut list = Term::nil();
    for ch in s.chars().rev() {
        let codepoint = Term::int(ch as i64);
        list = Term::cons(codepoint, list);
    }
    Ok(list)
}

/// `erlang:integer_to_list/2` -- convert an integer to its charlist
/// representation in the given base (2..=36). Digits >9 use uppercase A..Z;
/// negative integers carry a leading `-`; zero renders as "0". Mirrors OTP's
/// `Sint_to_buf` / `erts_big_to_string` radix path.
///
/// This is the BIF OTP's `io_lib_format:unprefixed_integer/6` calls for the
/// `~b`/`~B` controls with an explicit base (e.g. `io_lib:format("~2.16.0b",
/// [130])`). Without it, those controls raised `badarg` because `io_lib.beam`
/// ran against a missing `erlang:integer_to_list/2`.
///
/// OTP source: `erts/emulator/beam/bif.tab` (`bif erlang:integer_to_list/2`) /
/// `bif.c` (`integer_to_list_2` -> `integer_to_string`); base outside 2..=36 or
/// a non-integer argument raises `badarg`.
#[dreamvm_bif_macro::bif(module = "erlang", name = "integer_to_list", arity = 2, cost = 1)]
pub fn bif_integer_to_list_2(integer: Term, base: Term) -> Result<Term, Exception> {
    let b = match base.view() {
        ReprView::Int(n) if (2..=36).contains(&n) => n as u32,
        _ => return Err(Exception::badarg_no_interner()),
    };
    let s = match integer.view() {
        ReprView::Int(n) => {
            if b == 10 {
                n.to_string()
            } else {
                let (sign, abs) = if n < 0 {
                    ("-", n.unsigned_abs())
                } else {
                    ("", n as u64)
                };
                let mut body = String::new();
                let mut v = abs;
                if v == 0 {
                    body.push('0');
                } else {
                    while v > 0 {
                        let d = (v % b as u64) as u32;
                        let ch = if d < 10 {
                            (b'0' + d as u8) as char
                        } else {
                            (b'A' + (d - 10) as u8) as char
                        };
                        body.insert(0, ch);
                        v /= b as u64;
                    }
                }
                format!("{sign}{body}")
            }
        }
        ReprView::BigInt(n) => {
            if b == 10 {
                n.to_string()
            } else {
                n.to_str_radix(b).to_uppercase()
            }
        }
        _ => return Err(Exception::badarg_no_interner()),
    };
    let mut list = Term::nil();
    for ch in s.chars().rev() {
        list = Term::cons(Term::int(ch as i64), list);
    }
    Ok(list)
}

// ---------------------------------------------------------------------------
// erlang:integer_to_binary/{1,2}
// ---------------------------------------------------------------------------

/// `erlang:integer_to_binary/1` -- convert an integer to its decimal
/// representation as a binary.
///
/// Negative integers include a leading `-` byte. Equivalent to
/// `list_to_binary(integer_to_list(N))` but without the intermediate list.
#[dreamvm_bif_macro::bif(module = "erlang", name = "integer_to_binary", arity = 1, cost = 1)]
pub fn bif_integer_to_binary_1(integer: Term) -> Result<Term, Exception> {
    let s = match integer.view() {
        ReprView::Int(n) => n.to_string(),
        ReprView::BigInt(n) => n.to_string(),
        _ => return Err(Exception::badarg_no_interner()),
    };
    Ok(Term::binary(s.into_bytes()))
}

/// `erlang:integer_to_binary/2` -- convert an integer to a binary in the given
/// base (2..=36). Digits >9 use uppercase A..Z, matching OTP's
/// `Sint_to_buf` / `erts_big_to_string` for the radix variant.
#[dreamvm_bif_macro::bif(module = "erlang", name = "integer_to_binary", arity = 2, cost = 1)]
pub fn bif_integer_to_binary_2(integer: Term, base: Term) -> Result<Term, Exception> {
    let b = match base.view() {
        ReprView::Int(n) if (2..=36).contains(&n) => n as u32,
        _ => return Err(Exception::badarg_no_interner()),
    };
    let s = match integer.view() {
        ReprView::Int(n) => {
            if b == 10 {
                n.to_string()
            } else {
                let (sign, abs) = if n < 0 {
                    ("-", n.unsigned_abs())
                } else {
                    ("", n as u64)
                };
                let mut body = String::new();
                let mut v = abs;
                if v == 0 {
                    body.push('0');
                } else {
                    while v > 0 {
                        let d = (v % b as u64) as u32;
                        let ch = if d < 10 {
                            (b'0' + d as u8) as char
                        } else {
                            (b'A' + (d - 10) as u8) as char
                        };
                        body.insert(0, ch);
                        v /= b as u64;
                    }
                }
                format!("{sign}{body}")
            }
        }
        ReprView::BigInt(n) => {
            if b == 10 {
                n.to_string()
            } else {
                n.to_str_radix(b).to_uppercase()
            }
        }
        _ => return Err(Exception::badarg_no_interner()),
    };
    Ok(Term::binary(s.into_bytes()))
}

// ---------------------------------------------------------------------------
// erlang:float_to_binary/{1,2} + erlang:float_to_list/{1,2}
// ---------------------------------------------------------------------------

/// The `f64` fixed-notation render with OTP's round-half-away-from-zero, a
/// direct port of `sys_double_to_chars_fast`'s integer-scaling core (`decimals`
/// fractional digits, no trailing-zero trimming -- that is layered on top by
/// [`format_fixed_otp`]).
///
/// Mirrors the C exactly: split `af = |f|` into `floor(af)` and a fractional
/// part scaled by `10^decimals` and rounded with C `round()` (half away from
/// zero), carrying a fractional overflow into the integer part. The sign is
/// taken from `signbit(f)` and applied last, so a negative value that rounds to
/// zero still renders `-0` / `-0.0`, matching OTP.
///
/// For `|f| > 2^53` or `decimals >= 19` (OTP's `MAX_FLOAT` / `MAX_DECIMALS`
/// guards) the f64 carries no fractional precision to round; OTP defers to
/// `snprintf("%.*f")` there, so we defer to Rust's `format!` (the same
/// half-to-even glibc behaviour) to stay byte-identical on that path.
fn format_fixed_round_away(f: f64, decimals: usize) -> String {
    // OTP: MAX_FLOAT = 1 << 53, MAX_DECIMALS = 19 (length of pow10v).
    const MAX_FLOAT: f64 = (1u64 << 53) as f64;
    const MAX_DECIMALS: usize = 19;

    let af = f.abs();
    if af > MAX_FLOAT || decimals >= MAX_DECIMALS {
        return format!("{f:.decimals$}");
    }

    let neg = f.is_sign_negative();
    let pow10 = 10f64.powi(decimals as i32);

    let int_f = af.floor();
    let frac_f = ((af - int_f) * pow10).round();
    let mut int_part = int_f as u64;
    let mut frac_part = frac_f as u64;
    if frac_f >= pow10 {
        // Rounding overflowed the fractional field; carry into the integer.
        int_part += 1;
        frac_part = 0;
    }

    // Build the fractional digits, zero-padded to `decimals` width (the C loop
    // emits a digit per iteration, so a short frac_part is left-padded with
    // '0's up to `decimals`).
    let mut out = String::new();
    if neg {
        out.push('-');
    }
    out.push_str(&int_part.to_string());
    if decimals > 0 {
        out.push('.');
        let frac_str = frac_part.to_string();
        for _ in 0..decimals.saturating_sub(frac_str.len()) {
            out.push('0');
        }
        out.push_str(&frac_str);
    }
    out
}

/// Render an `f64` as OTP's `sys_double_to_chars_fast(f, ..., decimals, compact)`
/// would: a fixed-notation `[-]int.frac` form with `decimals` fractional
/// digits, optionally trimming trailing zeroes when `compact` is set.
///
/// `compact` trims trailing `'0'` chars after the decimal point until a
/// non-zero digit is hit, then leaves the trailing `.0` if everything
/// would otherwise be trimmed (matches `find_first_trailing_zero` in
/// `erl_sys_common_misc.c`).
///
/// ## Rounding mode
///
/// OTP rounds half **away from zero**, NOT half-to-even -- it operates on the
/// absolute value `af = |f|` with C's `round()` / `lround()`
/// (`sys_double_to_chars_fast` in `erl_sys_common_misc.c`), e.g.
/// `float_to_binary(2.5, [{decimals,0}])` is `"3"`, `(0.25, [{decimals,1}])`
/// is `"0.3"`, `(-2.5, [{decimals,0}])` is `"-3"`. Rust's `format!("{:.N}")`
/// rounds half-to-even, so it must NOT be used for the small-value path; we
/// port OTP's integer-scaling algorithm verbatim instead, using Rust's
/// `f64::round` (also half-away-from-zero) on the scaled fractional part.
///
/// OTP falls back to `snprintf("%.*f")` (glibc, half-to-even) only for values
/// above `2^53` or `decimals >= 19`, where the f64 has no fractional precision
/// to round; `format!` matches that path, so it is retained there.
fn format_fixed_otp(f: f64, decimals: usize, compact: bool) -> String {
    let mut s = format_fixed_round_away(f, decimals);
    if compact && decimals > 0 {
        // Find the last non-zero after the decimal point. If the
        // fractional part is all zeroes, OTP leaves a single trailing
        // zero ("`*p++ = '0'`" effectively: keep `.0`).
        let dot = s
            .rfind('.')
            .expect("decimals > 0 forces Rust to emit a '.'");
        let mut keep_to = s.len();
        for (i, ch) in s[dot + 1..].char_indices().rev() {
            if ch != '0' {
                keep_to = dot + 1 + i + 1;
                break;
            }
            keep_to = dot + 1 + i; // candidate
        }
        if keep_to == dot + 1 {
            // All fractional digits were zero; keep a single "0" after
            // the dot per OTP's `find_first_trailing_zero` post-fixup.
            keep_to = dot + 2;
        }
        s.truncate(keep_to);
    }
    s
}

/// Parse and validate the `float_to_binary/2` / `float_to_list/2` options
/// list, returning the formatted string. Errors with `badarg` on any
/// malformed option, unknown tag, or non-list tail.
///
/// Recognised forms (OTP `bif.c::do_float_to_charbuf`):
/// - `[]` -- legacy, equivalent to `[{scientific, 20}]`.
/// - `[short]` -- Ryu shortest-roundtrip, layout per OTP `to_chars.h`.
/// - `[{decimals, N}]` with optional `compact` -- fixed-notation
///   with `N` fractional digits.
/// - `[{scientific, N}]` -- scientific notation with `N` digits.
///
/// ## OTP 256-byte buffer limit
///
/// OTP's `do_float_to_charbuf` uses a fixed 256-byte stack buffer and lets
/// the underlying C `erts_snprintf` drive formatting. When the formatted
/// output would be >= 256 bytes, `snprintf` returns a value >= buffer_size and
/// the function returns -1, which the caller converts to a badarg exception.
/// This cap is observable behaviour: `float_to_list(1.0, [{decimals, 253}])`
/// succeeds (255 output chars) while `{decimals, 254}` raises badarg (256
/// chars); similarly `{scientific, 249}` succeeds and `{scientific, 250}`
/// raises badarg. We enforce the same cap here by checking the formatted
/// string length after the fact.
///
/// ## Negative `N` for `{scientific, N}`
///
/// OTP stores the user-supplied N as a C `int` and passes it directly to
/// `erts_snprintf(..., "%.*e", N, value)`. glibc's `printf` treats a negative
/// precision as "use default" (6), so `{scientific, -1}` and any other
/// negative N produce 6-digit scientific output identical to `{scientific, 6}`.
/// Verified against OTP 29.0.5:
///   `float_to_list(1.0, [{scientific, -1}])` -> `"1.000000e+00"` (len=12).
///
/// `{decimals, N}` with N < 0 is a different path (`sys_double_to_chars_fast`)
/// which returns -1 for negative input, so it always raises badarg.
fn format_float_with_opts(f: f64, opts: &Term) -> Result<String, Exception> {
    use dreamvm_term::format_float;

    // OTP's output buffer is 256 bytes (char fbuf[256]). The format call
    // raises badarg if the formatted string would be >= 256 chars. We mirror
    // this by checking the formatted result length after the fact.
    const OTP_BUF_SIZE: usize = 256;

    #[derive(Clone, Copy)]
    enum Fmt {
        Legacy,
        Short,
        /// Fixed-notation with the given number of fractional digits. N < 0
        /// is always badarg (OTP's `sys_double_to_chars_fast` rejects it).
        Fixed(i64),
        /// Scientific notation. N < 0: glibc treats as default precision (6).
        Scientific(i64),
    }
    let mut fmt = Fmt::Legacy;
    let mut compact = false;

    let mut cur = opts;
    loop {
        match cur.view() {
            ReprView::Nil => break,
            ReprView::Cons(pair_h, pair_t) => {
                let head = &pair_h;
                match head.view() {
                    ReprView::Atom(a) => match a.atom().as_str() {
                        "compact" => compact = true,
                        "short" => fmt = Fmt::Short,
                        _ => return Err(Exception::badarg_no_interner()),
                    },
                    ReprView::Tuple(elems) if elems.len() == 2 => {
                        let tag = match elems[0].view() {
                            ReprView::Atom(a) => a.atom().as_str(),
                            _ => return Err(Exception::badarg_no_interner()),
                        };
                        // Accept any Erlang integer N (positive or negative).
                        let n = match elems[1].view() {
                            ReprView::Int(n) => n,
                            _ => return Err(Exception::badarg_no_interner()),
                        };
                        match tag {
                            "decimals" => fmt = Fmt::Fixed(n),
                            "scientific" => fmt = Fmt::Scientific(n),
                            _ => return Err(Exception::badarg_no_interner()),
                        }
                    }
                    _ => return Err(Exception::badarg_no_interner()),
                }
                cur = pair_t;
            }
            _ => return Err(Exception::badarg_no_interner()),
        }
    }

    let s = match fmt {
        // OTP `bif.c:3372`: SYS_DEFAULT_FLOAT_DECIMALS == 20, and the
        // legacy path calls `sys_double_to_chars_ext`, which is %.20e.
        Fmt::Legacy => return Ok(format_float_scientific(f, 20)),
        Fmt::Short => return Ok(format_float(f)),
        Fmt::Fixed(n) => {
            // Negative decimals always raise badarg (sys_double_to_chars_fast
            // returns -1 for n < 0).
            if n < 0 {
                return Err(Exception::badarg_no_interner());
            }
            format_fixed_otp(f, n as usize, compact)
        }
        Fmt::Scientific(n) => {
            // Negative scientific precision: glibc treats as default (6).
            let effective_n = if n < 0 { 6usize } else { n as usize };
            format_float_scientific(f, effective_n)
        }
    };

    // OTP's 256-byte buffer check: raise badarg if the output would not fit.
    // The buffer stores the string plus a NUL terminator, so the maximum
    // output length is 255 chars. OTP's snprintf returns the *written count*
    // (not counting NUL), and the check is `written >= buffer_size` (256),
    // which trips when written == 255 + 1 NUL == 256 chars total... actually
    // OTP returns -1 when `snprintf` returns >= buffer_size (i.e. >= 256),
    // meaning the *content* length >= 255 is OK, content length == 256 fails.
    // But the output we compute here does not include the NUL, so we check
    // `>= OTP_BUF_SIZE` (>= 256) on the content-only length.
    //
    // Empirically (OTP 29.0.5):
    //   {decimals, 253} -> ok (output len = 255)  -- fits in 256-byte buf
    //   {decimals, 254} -> badarg (output len = 256) -- overflow
    //   {scientific, 249} -> ok (output len = 255 for 2-digit exp)
    //   {scientific, 250} -> badarg (output len = 256)
    if s.len() >= OTP_BUF_SIZE {
        return Err(Exception::badarg_no_interner());
    }

    Ok(s)
}

/// `erlang:float_to_binary/1` -- equivalent to `float_to_binary(F, [{scientific, 20}])`.
///
/// OTP source: `erts/emulator/beam/bif.c::float_to_binary_1`
/// (delegates to `do_float_to_binary` with `opts = NIL`).
#[dreamvm_bif_macro::bif(module = "erlang", name = "float_to_binary", arity = 1, cost = 1)]
pub fn bif_float_to_binary_1(float: Term) -> Result<Term, Exception> {
    let f = match float.view() {
        ReprView::Float(v) => v,
        _ => return Err(Exception::badarg_no_interner()),
    };
    let s = format_float_with_opts(f, &Term::nil())?;
    Ok(Term::binary(s.into_bytes()))
}

/// `erlang:float_to_binary/2` -- format a float per the option list.
///
/// OTP source: `erts/emulator/beam/bif.c::float_to_binary_2`.
#[dreamvm_bif_macro::bif(module = "erlang", name = "float_to_binary", arity = 2, cost = 1)]
pub fn bif_float_to_binary_2(float: Term, opts: Term) -> Result<Term, Exception> {
    let f = match float.view() {
        ReprView::Float(v) => v,
        _ => return Err(Exception::badarg_no_interner()),
    };
    let s = format_float_with_opts(f, &opts)?;
    Ok(Term::binary(s.into_bytes()))
}

/// `erlang:float_to_list/1` -- equivalent to `float_to_list(F, [{scientific, 20}])`.
///
/// OTP source: `erts/emulator/beam/bif.c::float_to_list_1`.
#[dreamvm_bif_macro::bif(module = "erlang", name = "float_to_list", arity = 1, cost = 1)]
pub fn bif_float_to_list_1(float: Term) -> Result<Term, Exception> {
    let f = match float.view() {
        ReprView::Float(v) => v,
        _ => return Err(Exception::badarg_no_interner()),
    };
    let s = format_float_with_opts(f, &Term::nil())?;
    Ok(string_to_charlist(&s))
}

/// `erlang:float_to_list/2` -- format a float per the option list as a charlist.
///
/// OTP source: `erts/emulator/beam/bif.c::float_to_list_2`.
#[dreamvm_bif_macro::bif(module = "erlang", name = "float_to_list", arity = 2, cost = 1)]
pub fn bif_float_to_list_2(float: Term, opts: Term) -> Result<Term, Exception> {
    let f = match float.view() {
        ReprView::Float(v) => v,
        _ => return Err(Exception::badarg_no_interner()),
    };
    let s = format_float_with_opts(f, &opts)?;
    Ok(string_to_charlist(&s))
}

// ---------------------------------------------------------------------------
// erlang:list_to_float/1
// ---------------------------------------------------------------------------

/// `erlang:list_to_float/1` -- parse a charlist as a float.
///
/// OTP requires an explicit decimal point: `list_to_float("3")` is `badarg`,
/// `list_to_float("3.0")` is `3.0`. An optional exponent suffix (`e+0`,
/// `E-12`, ...) is accepted. The lexer in `bif.c::list_to_float_1` is the
/// state machine `SIGN -> INT -> FRAC -> EXP_SIGN -> EXP0 -> EXP1 -> END`.
///
/// We collect the charlist into a Rust `String` (mirroring `list_to_atom`'s
/// walk), validate the OTP-required shape, then defer to `f64::from_str`
/// for the numeric conversion.
///
/// Raises `badarg` on:
///   - non-list / improper list input,
///   - a list element that is not a small integer codepoint,
///   - input that does not match the OTP float grammar (no decimal point,
///     empty integer part, empty fractional part, malformed exponent),
///   - a numeric value that does not round-trip to a finite f64.
///
/// OTP source: `erts/emulator/beam/bif.c::list_to_float_1`.
#[dreamvm_bif_macro::bif(module = "erlang", name = "list_to_float", arity = 1, cost = 1)]
pub fn bif_list_to_float_1(list: Term) -> Result<Term, Exception> {
    // Step 1: charlist -> String (ASCII only -- the OTP grammar tolerates
    // no other codepoints).
    let mut buf = String::new();
    let mut cur = list;
    loop {
        match cur.into_repr_owned() {
            ReprOwned::Nil => break,
            ReprOwned::Cons(cell_h, cell_t) => {
                let (head, tail) = (cell_h, cell_t);
                let cp = match head.view() {
                    ReprView::Int(n) => n,
                    _ => return Err(Exception::badarg_no_interner()),
                };
                let ch = u8::try_from(cp).map_err(|_| Exception::badarg_no_interner())? as char;
                if !ch.is_ascii() {
                    return Err(Exception::badarg_no_interner());
                }
                buf.push(ch);
                cur = tail;
            }
            _ => return Err(Exception::badarg_no_interner()),
        }
    }

    // Step 2: OTP grammar validation. The minimal form is `<sign>?<int>.<int>(<exp>)?`
    // -- an explicit decimal point is mandatory. Walk through the bytes
    // once to enforce shape before handing off to `f64::from_str`.
    let bytes = buf.as_bytes();
    let mut i = 0;
    // Optional sign.
    if i < bytes.len() && (bytes[i] == b'+' || bytes[i] == b'-') {
        i += 1;
    }
    // Integer part: at least one digit.
    let int_start = i;
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        i += 1;
    }
    if i == int_start {
        return Err(Exception::badarg_no_interner());
    }
    // Mandatory decimal point.
    if i >= bytes.len() || bytes[i] != b'.' {
        return Err(Exception::badarg_no_interner());
    }
    i += 1;
    // Fractional part: at least one digit.
    let frac_start = i;
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        i += 1;
    }
    if i == frac_start {
        return Err(Exception::badarg_no_interner());
    }
    // Optional exponent.
    if i < bytes.len() && (bytes[i] == b'e' || bytes[i] == b'E') {
        i += 1;
        if i < bytes.len() && (bytes[i] == b'+' || bytes[i] == b'-') {
            i += 1;
        }
        let exp_start = i;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            i += 1;
        }
        if i == exp_start {
            return Err(Exception::badarg_no_interner());
        }
    }
    // No trailing garbage.
    if i != bytes.len() {
        return Err(Exception::badarg_no_interner());
    }

    // Step 3: parse. Rust's `f64::from_str` accepts the validated grammar.
    let f: f64 = buf.parse().map_err(|_| Exception::badarg_no_interner())?;
    if !f.is_finite() {
        return Err(Exception::badarg_no_interner());
    }
    Ok(Term::from(f))
}

// ---------------------------------------------------------------------------
// erlang:binary_to_float/1
// ---------------------------------------------------------------------------

/// `erlang:binary_to_float/1` -- parse a binary as a float.
///
/// The binary must contain a valid Erlang float representation: an optional
/// sign, at least one digit, a mandatory decimal point, at least one
/// fractional digit, and an optional exponent. An integer-without-decimal
/// like `<<"3">>` is `badarg`. The result is a finite `Repr::Float(f64)`;
/// `Inf` and `NaN` are rejected.
///
/// Raises `error:badarg` on:
///   - a non-binary argument,
///   - input that does not match the OTP float grammar,
///   - a value that does not round-trip to a finite f64.
///
/// OTP source: `erts/emulator/beam/bif.c::binary_to_float_1` -- copies the
/// binary to a NUL-terminated buffer and calls `do_charbuf_to_float`, which
/// runs `sys_chars_to_double` (`erts/emulator/sys/unix/sys_float.c:73`).
/// `sys_chars_to_double` requires the same grammar validated below.
#[dreamvm_bif_macro::bif(module = "erlang", name = "binary_to_float", arity = 1, cost = 1)]
pub fn bif_binary_to_float(binary: Term) -> Result<Term, Exception> {
    let bytes = match binary.view() {
        ReprView::Binary(b) => b,
        _ => return Err(Exception::badarg_no_interner()),
    };

    // OTP grammar (sys_chars_to_double): [+-]? digit+ . digit+ ([eE][+-]? digit+)?
    let mut i = 0;
    if i < bytes.len() && (bytes[i] == b'+' || bytes[i] == b'-') {
        i += 1;
    }
    let int_start = i;
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        i += 1;
    }
    if i == int_start {
        return Err(Exception::badarg_no_interner());
    }
    if i >= bytes.len() || bytes[i] != b'.' {
        return Err(Exception::badarg_no_interner());
    }
    i += 1;
    let frac_start = i;
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        i += 1;
    }
    if i == frac_start {
        return Err(Exception::badarg_no_interner());
    }
    if i < bytes.len() && (bytes[i] == b'e' || bytes[i] == b'E') {
        i += 1;
        if i < bytes.len() && (bytes[i] == b'+' || bytes[i] == b'-') {
            i += 1;
        }
        let exp_start = i;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            i += 1;
        }
        if i == exp_start {
            return Err(Exception::badarg_no_interner());
        }
    }
    if i != bytes.len() {
        return Err(Exception::badarg_no_interner());
    }

    let s = std::str::from_utf8(bytes).map_err(|_| Exception::badarg_no_interner())?;
    let f: f64 = s.parse().map_err(|_| Exception::badarg_no_interner())?;
    if !f.is_finite() {
        return Err(Exception::badarg_no_interner());
    }
    Ok(Term::from(f))
}

// ---------------------------------------------------------------------------
// erlang:binary_to_integer/{1,2}
// ---------------------------------------------------------------------------

/// `erlang:binary_to_integer/1` -- parse a binary as a decimal integer.
///
/// Equivalent to `binary_to_integer(B, 10)`. Routes through the same
/// `binary_to_integer_chars` helper as the /2 form.
///
/// OTP source: `erts/preloaded/src/erlang.erl::binary_to_integer/1`
/// (calls `erts_internal:binary_to_integer(Binary, 10)`).
#[dreamvm_bif_macro::bif(module = "erlang", name = "binary_to_integer", arity = 1, cost = 1)]
pub fn bif_binary_to_integer_1(binary: Term) -> Result<Term, Exception> {
    binary_to_integer_chars(&binary, 10)
}

/// `erlang:binary_to_integer/2` -- parse a binary as an integer in the
/// given base (2..=36).
///
/// OTP source: `erts/preloaded/src/erlang.erl::binary_to_integer/2`
/// -> `erts/emulator/beam/big.c::erts_internal_binary_to_integer_2`.
#[dreamvm_bif_macro::bif(module = "erlang", name = "binary_to_integer", arity = 2, cost = 1)]
pub fn bif_binary_to_integer_2(binary: Term, base: Term) -> Result<Term, Exception> {
    let b = match base.view() {
        ReprView::Int(n) if (2..=36).contains(&n) => n as u32,
        _ => return Err(Exception::badarg_no_interner()),
    };
    binary_to_integer_chars(&binary, b)
}

/// Shared binary adapter for `binary_to_integer/{1,2}`.
///
/// Any non-digit byte, empty input, or non-binary input maps to `badarg`.
/// Text that would exceed OTP's maximum bignum size maps to `system_limit`.
pub(crate) fn binary_to_integer_chars(binary: &Term, base: u32) -> Result<Term, Exception> {
    let bytes = match binary.view() {
        ReprView::Binary(b) => b,
        _ => return Err(Exception::badarg_no_interner()),
    };
    parse_integer_bytes(bytes, base)
}

// OTP's 64-bit bignum header stores at most 65,535 machine-word digits. The
// 32-bit header has one extra arity bit, keeping the maximum magnitude close
// to four million bits on both architectures.
const OTP_MAX_BIGNUM_BITS: u64 = match usize::BITS {
    64 => ((1u64 << 16) - 1) * 64,
    32 => ((1u64 << 17) - 1) * 32,
    width => ((1u64 << 16) - 1) * width as u64,
};

// `erlang.erl::big_binary_to_int/2` rejects these significant-text sizes
// before validating individual digits. The exact early checks bound the work
// required before the bignum bit ceiling can be applied.
const OTP_MAX_INTEGER_TEXT_BYTES: usize = 4_194_304;
const OTP_MAX_BASE_10_INTEGER_TEXT_BYTES: usize = 1_262_611;

/// Parse one complete textual integer using OTP's value and resource limits.
fn parse_integer_bytes(bytes: &[u8], base: u32) -> Result<Term, Exception> {
    use num_bigint::BigInt;

    if bytes.is_empty() {
        return Err(Exception::badarg_no_interner());
    }

    let (sign, body) = match bytes[0] {
        b'+' => (1i64, &bytes[1..]),
        b'-' => (-1i64, &bytes[1..]),
        _ => (1i64, bytes),
    };
    if body.is_empty() {
        return Err(Exception::badarg_no_interner());
    }

    // OTP trims leading zeroes before its size checks. An arbitrarily long
    // zero representation therefore remains the integer zero.
    let significant = body
        .iter()
        .position(|byte| *byte != b'0')
        .map_or(&[][..], |first| &body[first..]);
    if significant.len() > OTP_MAX_INTEGER_TEXT_BYTES
        || (base >= 10 && significant.len() > OTP_MAX_BASE_10_INTEGER_TEXT_BYTES)
    {
        return Err(Exception::system_limit_no_interner());
    }

    // Validate the complete input before constructing the magnitude. OTP's
    // segmentizer likewise reports a later invalid digit before combining
    // otherwise oversized-but-not-early-rejected segments.
    for &byte in body {
        integer_digit(byte, base).ok_or_else(Exception::badarg_no_interner)?;
    }

    if significant.is_empty() {
        return Ok(Term::int(0));
    }
    if integer_text_definitely_exceeds_bignum(significant, base) {
        return Err(Exception::system_limit_no_interner());
    }

    // Retain the allocation-free common path. Once it overflows, parse the
    // validated text with num-bigint's radix-chunk implementation rather than
    // growing a bignum once per source digit.
    let mut small = Some(0i64);
    for &c in body {
        let d = integer_digit(c, base).expect("digits were validated above");
        let Some(value) = small else {
            break;
        };
        small = value
            .checked_mul(base as i64)
            .and_then(|m| m.checked_add(d as i64));
    }

    // The fast path keeps the magnitude in `small`; the sign is applied
    // last. Negation of `i64::MIN` overflows i64, so promote on the way
    // out -- this matches OTP's range handling
    // (`Sint`-fit integers become smalls, the rest become bignums via
    // `big_norm`).
    let term = if let Some(v) = small {
        if sign < 0 {
            match v.checked_neg() {
                Some(n) => Term::int(n),
                None => {
                    let big = -BigInt::from(v);
                    Term::bigint_or_int(big)
                }
            }
        } else {
            Term::int(v)
        }
    } else {
        let mut n = BigInt::parse_bytes(body, base).expect("digits were validated above");
        if n.bits() > OTP_MAX_BIGNUM_BITS {
            return Err(Exception::system_limit_no_interner());
        }
        if sign < 0 {
            n = -n;
        }
        Term::bigint_or_int(n)
    };
    Ok(term)
}

fn integer_text_definitely_exceeds_bignum(significant: &[u8], base: u32) -> bool {
    let first = integer_digit(significant[0], base).expect("digits were validated above");
    if base.is_power_of_two() {
        let bits_per_digit = u64::from(base.trailing_zeros());
        let first_bits = u64::from(u32::BITS - first.leading_zeros());
        let trailing_bits = (significant.len() as u64 - 1).saturating_mul(bits_per_digit);
        return trailing_bits.saturating_add(first_bits) > OTP_MAX_BIGNUM_BITS;
    }

    // Every value with this text width is at least
    // `first * base^(digits - 1)`. A half-bit margin makes this a conservative
    // rejection test despite floating-point rounding; the exact BigInt bit
    // check below owns the narrow boundary that remains.
    let lower_bound_bits =
        f64::from(first).log2() + (significant.len() as f64 - 1.0) * f64::from(base).log2();
    lower_bound_bits > OTP_MAX_BIGNUM_BITS as f64 + 0.5
}

fn integer_digit(byte: u8, base: u32) -> Option<u32> {
    let digit = match byte {
        b'0'..=b'9' => (byte - b'0') as u32,
        b'a'..=b'z' => (byte - b'a') as u32 + 10,
        b'A'..=b'Z' => (byte - b'A') as u32 + 10,
        _ => return None,
    };
    (digit < base).then_some(digit)
}

// ---------------------------------------------------------------------------
// erlang:list_to_integer/{1,2}
// ---------------------------------------------------------------------------

/// Walk a charlist, collecting ASCII characters into a `String`.
///
/// Raises `badarg` on a non-list, improper list, non-small-integer element,
/// or a codepoint that does not fit in a byte.
fn charlist_to_string(list: &Term) -> Result<String, Exception> {
    let mut buf = String::new();
    let mut cur = list.clone();
    loop {
        match cur.into_repr_owned() {
            ReprOwned::Nil => break,
            ReprOwned::Cons(cell_h, cell_t) => {
                let (head, tail) = (cell_h, cell_t);
                let cp = match head.view() {
                    ReprView::Int(n) => n,
                    _ => return Err(Exception::badarg_no_interner()),
                };
                let b = u8::try_from(cp).map_err(|_| Exception::badarg_no_interner())?;
                buf.push(b as char);
                cur = tail;
            }
            _ => return Err(Exception::badarg_no_interner()),
        }
    }
    Ok(buf)
}

/// `erlang:list_to_integer/1` -- parse a charlist as a decimal integer.
///
/// The string must consist of an optional leading `+` or `-` followed by one
/// or more decimal digits. Whitespace and any other non-digit character is
/// `badarg`. An empty list is `badarg`. Large values that overflow `i64` are
/// promoted to `Repr::BigInt`; values beyond OTP's bignum ceiling raise
/// `system_limit`.
///
/// OTP source: `erts/preloaded/src/erlang.erl::list_to_integer/1` delegates
/// to `erts_internal:list_to_integer/2` (`erts/emulator/beam/big.c:3129`,
/// `erts_internal_list_to_integer_2`) with `Base = 10`.
///
/// ## Examples
///
/// ```erlang
/// list_to_integer("123")  % => 123
/// list_to_integer("-42")  % => -42
/// list_to_integer("+7")   % => 7
/// ```
#[dreamvm_bif_macro::bif(module = "erlang", name = "list_to_integer", arity = 1, cost = 1)]
pub fn bif_list_to_integer_1(list: Term) -> Result<Term, Exception> {
    let buf = charlist_to_string(&list)?;
    parse_integer_string(&buf, 10)
}

/// `erlang:list_to_integer/2` -- parse a charlist as an integer in the given
/// base (`Base` in `2..=36`).
///
/// Same sign rules and bigint promotion as the `/1` form. The valid digit set
/// is `0-9`, `a-z`, `A-Z` up to `Base - 1`; any other character is `badarg`.
///
/// OTP source: `erts/preloaded/src/erlang.erl::list_to_integer/2` delegates
/// to `erts_internal:list_to_integer/2` (`erts/emulator/beam/big.c:3129`).
///
/// ## Examples
///
/// ```erlang
/// list_to_integer("3FF", 16)         % => 1023
/// list_to_integer("-3ff", 16)        % => -1023
/// list_to_integer("Base36IsFun", 36) % => 41313437507787071
/// ```
#[dreamvm_bif_macro::bif(module = "erlang", name = "list_to_integer", arity = 2, cost = 1)]
pub fn bif_list_to_integer_2(list: Term, base: Term) -> Result<Term, Exception> {
    let b = match base.view() {
        ReprView::Int(n) if (2..=36).contains(&n) => n as u32,
        _ => return Err(Exception::badarg_no_interner()),
    };
    let buf = charlist_to_string(&list)?;
    parse_integer_string(&buf, b)
}

/// Shared list adapter for `list_to_integer/{1,2}`.
fn parse_integer_string(buf: &str, base: u32) -> Result<Term, Exception> {
    parse_integer_bytes(buf.as_bytes(), base)
}

// ---------------------------------------------------------------------------
// erlang:iolist_to_binary/1
// ---------------------------------------------------------------------------

/// `erlang:iolist_to_binary/1` -- flatten an iolist into a single binary.
///
/// An iolist is a (possibly deep) proper list whose elements may be:
///   - a byte integer in the range 0..=255,
///   - a binary (`Repr::Binary`),
///   - a nested iolist (recursively valid).
///
/// A bare binary (not wrapped in a list) is also accepted per OTP: if the
/// top-level argument is already a `Repr::Binary`, it is returned directly.
///
/// Raises `error:badarg` on:
///   - a non-iolist / non-binary argument at the top level,
///   - an integer element outside 0..=255,
///   - an improper list tail (non-Nil tail other than a binary for the
///     "iolist or binary" shape; OTP accepts `[...|Binary]` tails),
///   - any other non-list, non-binary, non-integer element.
///
/// OTP source: `erts/emulator/beam/erl_iolist.c:916` (`iolist_to_binary_1`):
/// passes through a bare bitstring if byte-aligned, otherwise delegates to
/// `list_to_bitstring_bif` (which walks the iolist recursively via
/// `erts_iolist_to_buf`).
#[dreamvm_bif_macro::bif(module = "erlang", name = "iolist_to_binary", arity = 1, cost = 1)]
pub fn bif_iolist_to_binary(iolist: Term) -> Result<Term, Exception> {
    let mut buf: Vec<u8> = Vec::new();
    let mut cells = 0;
    let walked = collect_iolist_counted(&iolist, &mut buf, &mut cells);
    // OTP's `L_return` bumps reductions on the type-error exit too: the walk
    // that discovered the bad element still happened.
    charge_iolist_walk(cells);
    walked?;
    Ok(Term::binary(buf))
}

// ---------------------------------------------------------------------------
// erlang:iolist_to_iovec/1
// ---------------------------------------------------------------------------

/// `erlang:iolist_to_iovec/1` -- flatten an iolist into a list of binaries
/// (iovec / scatter-gather vector).
///
/// An iovec is a flat proper list of binaries, all of which when
/// concatenated equal `iolist_to_binary(IoListOrBinary)`.  The function
/// accepts the same input shapes as `iolist_to_binary/1` (byte integers,
/// binaries, nested iolists, bare binary at top level).
///
/// The canonical use case is `gen_tcp` / `ssl` scatter-gather send: rather
/// than materialising one large binary the caller passes the iovec directly
/// to the OS writev(2) path.  DREAM's implementation is simple: flatten via
/// `collect_iolist`, then emit a one-element list holding the single binary.
/// That is semantically correct (the spec allows any partition into
/// non-empty binaries; a single chunk is the degenerate but valid case) and
/// interoperates with all OTP consumers since they all accept `[binary()]`.
///
/// A future micro-optimisation could walk the iolist and materialise one
/// element per top-level binary without the intermediate `Vec<u8>`, but the
/// semantics are identical and no v0.6 workload profiles this path.
///
/// OTP source: `erts/preloaded/src/erlang.erl` + `lib/stdlib/src/erl_iovec.erl`.
/// OTP's implementation uses `erlang:nif_error(undef)` as a stub and the NIF
/// walks the iolist building a driver-level iovec.
///
/// Raises `error:badarg` on invalid iolist elements (matches `iolist_to_binary`).
#[dreamvm_bif_macro::bif(module = "erlang", name = "iolist_to_iovec", arity = 1, cost = 1)]
pub fn bif_iolist_to_iovec(iolist: Term) -> Result<Term, Exception> {
    let mut buf: Vec<u8> = Vec::new();
    collect_iolist(&iolist, &mut buf)?;
    if buf.is_empty() {
        return Ok(Term::nil());
    }
    let bin = Term::binary(buf);
    Ok(Term::cons(bin, Term::nil()))
}

// ---------------------------------------------------------------------------
// erlang:bump_reductions/1
// ---------------------------------------------------------------------------

/// `erlang:bump_reductions/1` -- explicit reduction charge.
///
/// `bump_reductions(N)` charges `N` additional reductions to the calling
/// process.  Returns `true`.  If the charge exhausts the process's
/// remaining reduction budget, a yield point is triggered at the next
/// scheduler check (the interpreter's reduction-limit check in the dispatch
/// loop).
///
/// In OTP's BEAM `BIF_RET2(am_true, reds)` sets the per-BIF extra-reduction
/// count; the interpreter deducts it from `c_p->fcalls` before the normal
/// BIF cost.  DREAM returns `true` from the BIF body; the actual preemption
/// mechanism is the interpreter's existing reduction budget check, which
/// will yield the process at the next boundary after the budget is
/// exhausted.  The net behaviour is correct: a tight `bump_reductions`
/// loop yields proportionally.
///
/// `N` must be a non-negative integer; values greater than `CONTEXT_REDS`
/// (2000) are capped to `CONTEXT_REDS` by OTP to prevent a single BIF call
/// from consuming more than one scheduler slot.
///
/// OTP source: `erts/emulator/beam/bif.c` `bump_reductions_1`.
#[dreamvm_bif_macro::bif(module = "erlang", name = "bump_reductions", arity = 1, cost = 1)]
pub fn bif_bump_reductions_1(reductions: Term) -> Result<Term, Exception> {
    match reductions.view() {
        ReprView::Int(n) if n >= 0 => Ok(atom_true()),
        _ => Err(Exception::badarg_no_interner()),
    }
}

/// `erlang:list_to_binary/1` -- same surface as `iolist_to_binary/1` per
/// OTP. The two BIFs share the `erts_iolist_to_buf` implementation
/// (`erts/emulator/beam/erl_iolist.c`); the only difference is
/// `list_to_binary` rejects a bare top-level binary (`is_list` guard at
/// the top frame), where `iolist_to_binary` accepts one. We mirror that
/// here.
///
/// OTP source: `erts/emulator/beam/erl_iolist.c:910` (`list_to_binary_1`).
///
/// K3 Gap B: the shared iolist size/copy walk charges reductions proportional
/// to the number of iolist elements traversed -- `reds = (yc - 1) /
/// ERTS_IOLIST_SIZE_YIELDS_COUNT_PER_RED + 1` with the per-red constant `8`
/// (`erl_iolist.c:76,251`), yielding when the budget is exhausted. The cost
/// DSL `len(arg1) / 8` reproduces that growth over the top-level list cells
/// (a faithful proxy; nested iolists are deeper but the top-level cell count
/// is the dominant, cheaply-computed term, and exact divisors are latitude per
/// the reduction-cost-model fidelity decision). Proportional-without-trap per
/// Gap C.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(
    module = "erlang",
    name = "list_to_binary",
    arity = 1,
    cost = "len(arg1) / 8"
)]
pub fn bif_list_to_binary(list: Term) -> Result<Term, Exception> {
    match list.view() {
        ReprView::Nil | ReprView::Cons(_, _) => {
            let mut buf: Vec<u8> = Vec::new();
            collect_iolist(&list, &mut buf)?;
            Ok(Term::binary(buf))
        }
        _ => Err(Exception::badarg_no_interner()),
    }
}

// OTP's binary:list_to_bin/1 and erlang:list_to_binary/1 both enter
// list_to_bitstring_bif with Unit=8 (erl_iolist.c:903-913). Keep one selected
// traversal and one destination terminal for the two lexical registrations.
#[cfg(feature = "term-heap-kernel-migration")]
pub(crate) fn start_list_to_binary_selected() -> YieldingBifStart {
    YieldingBifStart::new(ListToBinarySeed)
}

#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "erlang", name = "list_to_binary", arity = 1, cost = 1)]
pub fn bif_list_to_binary_1_selected<'call>(
    _call: &mut NativeCall<'call>,
    _args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    dreamvm_bif_traits::NativeOutcome::YieldingBifStart(start_list_to_binary_selected())
}

#[cfg(feature = "term-heap-kernel-migration")]
struct ListToBinarySeed;

#[cfg(feature = "term-heap-kernel-migration")]
impl YieldingBifSeed for ListToBinarySeed {
    fn root_seed_count(&self) -> usize {
        1
    }

    fn root_seed(&self, index: usize) -> Option<YieldingRootSeed> {
        (index == 0).then_some(YieldingRootSeed::Argument(0))
    }

    fn bind(
        self: Box<Self>,
        roots: &[YieldingRootId],
        map_snapshots: &[dreamvm_error::YieldingMapSnapshotId],
    ) -> Result<Box<dyn YieldingBifContinuation>, YieldingResumeFailure> {
        let [source] = roots else {
            return Err(YieldingResumeFailure::InvalidRoot);
        };
        if !map_snapshots.is_empty() {
            return Err(YieldingResumeFailure::InvalidRoot);
        }
        Ok(Box::new(ListToBinaryContinuation {
            source: *source,
            phase: ListToBinaryPhase::Size,
            stack: Vec::new(),
            top_cursor: None,
            top_cells: 0,
            top_binary_tail: false,
            first_head: None,
            singleton_binary: None,
            size: 0,
            output: Vec::new(),
        }))
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
const LIST_TO_BINARY_WORK_PER_SLICE: usize = 32_000;

#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Clone, Copy, PartialEq, Eq)]
enum ListToBinaryPhase {
    Size,
    Copy,
}

#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Clone, Copy, PartialEq, Eq)]
enum IolistPosition {
    Top,
    Head,
    Tail,
}

#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Clone, Copy)]
struct IolistFrame {
    root: YieldingRootId,
    position: IolistPosition,
    binary: Option<(usize, usize)>,
}

#[cfg(feature = "term-heap-kernel-migration")]
struct ListToBinaryContinuation {
    source: YieldingRootId,
    phase: ListToBinaryPhase,
    stack: Vec<IolistFrame>,
    top_cursor: Option<YieldingRootId>,
    top_cells: u8,
    top_binary_tail: bool,
    first_head: Option<YieldingRootId>,
    singleton_binary: Option<YieldingRootId>,
    size: usize,
    output: Vec<u8>,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl ListToBinaryContinuation {
    fn reductions(work: usize) -> u32 {
        u32::try_from(work.div_ceil(32)).expect("one iolist slice has bounded work")
    }

    fn badarg(
        context: &mut YieldingResumeContext<'_>,
        work: usize,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        context.raise_badarg()?;
        Ok(YieldingBifStep::Complete {
            reductions: Self::reductions(work),
        })
    }

    fn system_limit(
        context: &mut YieldingResumeContext<'_>,
        work: usize,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        context.raise_system_limit()?;
        Ok(YieldingBifStep::Complete {
            reductions: Self::reductions(work),
        })
    }

    fn start_cursor(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<(), YieldingResumeFailure> {
        self.stack
            .try_reserve(1)
            .map_err(|_| YieldingResumeFailure::Allocation)?;
        let root = context.retain_root(self.source)?;
        self.top_cursor = Some(root);
        self.stack.push(IolistFrame {
            root,
            position: IolistPosition::Top,
            binary: None,
        });
        Ok(())
    }

    fn publish(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
        work: usize,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        // Keep the completed output until publication succeeds. In particular,
        // an allocation or destination refusal cannot consume the only copy.
        let mut bytes = Vec::new();
        bytes
            .try_reserve_exact(self.output.len())
            .map_err(|_| YieldingResumeFailure::Allocation)?;
        bytes.extend_from_slice(&self.output);
        let plan = dreamvm_term::PreparedTermBuildPlan::build(0, move |builder, roots| {
            debug_assert!(roots.is_empty());
            let binary = builder.binary(dreamvm_term::OwnedBinaryBytes::from_vec(bytes))?;
            builder.select_result(binary)
        })
        .map_err(|_| YieldingResumeFailure::Build)?;
        // This terminal restores the context to Active on refusal.
        context.return_prepared_term_plan(plan)?;
        Ok(YieldingBifStep::Complete {
            reductions: Self::reductions(work),
        })
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
impl ListToBinaryContinuation {
    fn resume_inner(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        let mut work = 0usize;
        if self.top_cursor.is_none() {
            self.start_cursor(context)?;
        }
        loop {
            if self.stack.is_empty() {
                if self.phase == ListToBinaryPhase::Size
                    && self.top_cells == 1
                    && !self.top_binary_tail
                {
                    if let Some(binary) = self.singleton_binary {
                        // OTP returns the exact head for [Binary], preserving
                        // the subbinary's backing and sharing identity.
                        context.return_root(binary)?;
                        return Ok(YieldingBifStep::Complete {
                            reductions: Self::reductions(work),
                        });
                    }
                }
                if self.phase == ListToBinaryPhase::Size {
                    if let Some(binary) = self.singleton_binary {
                        context.release_root(binary)?;
                        self.singleton_binary = None;
                    }
                }
                if self.phase == ListToBinaryPhase::Copy || self.size == 0 {
                    if self.output.len() != self.size {
                        return Err(YieldingResumeFailure::BackendInvariant);
                    }
                    return self.publish(context, work);
                }
                self.start_cursor(context)?;
                self.phase = ListToBinaryPhase::Copy;
            }
            if work >= LIST_TO_BINARY_WORK_PER_SLICE {
                return Ok(YieldingBifStep::Yielded {
                    reductions: Self::reductions(work),
                });
            }

            let index = self.stack.len() - 1;
            let frame = self.stack[index];
            if let Some((len, offset)) = frame.binary {
                if offset == len {
                    context.release_root(frame.root)?;
                    self.stack.pop();
                    work += 4;
                    continue;
                }
                let take = (len - offset).min(LIST_TO_BINARY_WORK_PER_SLICE - work);
                self.output
                    .try_reserve(take)
                    .map_err(|_| YieldingResumeFailure::Allocation)?;
                let before = self.output.len();
                let projected = context.with_binary_window(frame.root, offset, take, |bytes| {
                    self.output.extend_from_slice(bytes);
                });
                match projected {
                    Ok(Some(())) => self.stack[index].binary = Some((len, offset + take)),
                    Ok(None) => {
                        self.output.truncate(before);
                        return Err(YieldingResumeFailure::Projection);
                    }
                    Err(error) => {
                        self.output.truncate(before);
                        return Err(error);
                    }
                }
                work += take;
                continue;
            }

            if frame.position != IolistPosition::Top {
                if let Some(len) = context.binary_len(frame.root)? {
                    if self.phase == ListToBinaryPhase::Size {
                        let Some(size) = self.size.checked_add(len) else {
                            return Self::system_limit(context, work);
                        };
                        let Some(bits) = size.checked_mul(8) else {
                            return Self::system_limit(context, work);
                        };
                        let Ok(bits) = u64::try_from(bits) else {
                            return Self::system_limit(context, work);
                        };
                        if !dreamvm_term::resident_binary_bit_extent_supported(bits) {
                            return Self::system_limit(context, work);
                        }
                        self.size = size;
                        if frame.position == IolistPosition::Tail
                            && Some(frame.root) == self.top_cursor
                        {
                            self.top_binary_tail = true;
                        }
                        if self.first_head == Some(frame.root) {
                            self.singleton_binary = Some(frame.root);
                            self.first_head = None;
                        } else {
                            context.release_root(frame.root)?;
                        }
                        self.stack.pop();
                    } else {
                        self.stack[index].binary = Some((len, 0));
                    }
                    work += 4;
                    continue;
                }
                if frame.position == IolistPosition::Head {
                    if let Some(byte) = context.small_integer(frame.root)? {
                        if !(0..=255).contains(&byte) {
                            return Self::badarg(context, work);
                        }
                        if self.phase == ListToBinaryPhase::Size {
                            let Some(size) = self.size.checked_add(1) else {
                                return Self::system_limit(context, work);
                            };
                            let Some(bits) = size.checked_mul(8) else {
                                return Self::system_limit(context, work);
                            };
                            let Ok(bits) = u64::try_from(bits) else {
                                return Self::system_limit(context, work);
                            };
                            if !dreamvm_term::resident_binary_bit_extent_supported(bits) {
                                return Self::system_limit(context, work);
                            }
                            self.size = size;
                        } else {
                            self.output
                                .try_reserve(1)
                                .map_err(|_| YieldingResumeFailure::Allocation)?;
                            self.output.push(byte as u8);
                        }
                        if self.first_head == Some(frame.root) {
                            self.first_head = None;
                        }
                        context.release_root(frame.root)?;
                        self.stack.pop();
                        work += 4;
                        continue;
                    }
                }
            }

            // Reserve the child frame before the destructive list pop. The
            // destination's pop is itself method-atomic on every refusal.
            self.stack
                .try_reserve(1)
                .map_err(|_| YieldingResumeFailure::Allocation)?;
            if self.first_head == Some(frame.root) {
                self.first_head = None;
            }
            match context.pop_list_root(frame.root)? {
                YieldingListCell::Nil => {
                    context.release_root(frame.root)?;
                    self.stack.pop();
                }
                YieldingListCell::Improper => return Self::badarg(context, work),
                YieldingListCell::Cons { head } => {
                    if self.phase == ListToBinaryPhase::Size && Some(frame.root) == self.top_cursor
                    {
                        if self.top_cells == 0 {
                            self.first_head = Some(head);
                        }
                        self.top_cells = self.top_cells.saturating_add(1);
                    }
                    self.stack[index].position = IolistPosition::Tail;
                    self.stack.push(IolistFrame {
                        root: head,
                        position: IolistPosition::Head,
                        binary: None,
                    });
                }
            }
            work += 4;
        }
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
impl YieldingBifContinuation for ListToBinaryContinuation {
    fn resume(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        match self.resume_inner(context) {
            Err(YieldingResumeFailure::Allocation)
            | Err(YieldingResumeFailure::Build)
            | Err(YieldingResumeFailure::RootInventory) => {
                Ok(YieldingBifStep::Yielded { reductions: 0 })
            }
            result => result,
        }
    }
}

/// `erlang:iolist_size/1` -- return the byte count of an iolist or binary.
///
/// Walks the same structure as `iolist_to_binary` but counts bytes
/// instead of accumulating them. Bare binaries are accepted at top
/// level (matching OTP, which short-circuits in `iolist_size_1` for
/// bitstring inputs).
///
/// OTP source: `erts/emulator/beam/erl_iolist.c:1029` (`iolist_size_1`):
/// validates structure via `erts_iolist_size`, returns a small or
/// bignum byte count.
#[dreamvm_bif_macro::bif(module = "erlang", name = "iolist_size", arity = 1, cost = 1)]
pub fn bif_iolist_size(iolist: Term) -> Result<Term, Exception> {
    let mut total: u64 = 0;
    let mut cells = 0;
    let walked = count_iolist_counted(&iolist, &mut total, &mut cells);
    charge_iolist_walk(cells);
    walked?;
    // OTP promotes to bignum when the size exceeds the small-int
    // range. Practically a u64 byte count is always within i64
    // range (max iolist size is RAM-bounded), but go through
    // `bigint_or_int` for defensive correctness: an `as i64` cast
    // would silently wrap to negative for `total > i64::MAX`.
    if total <= i64::MAX as u64 {
        Ok(Term::int(total as i64))
    } else {
        Ok(Term::bigint_or_int(num_bigint::BigInt::from(total)))
    }
}

// ---------------------------------------------------------------------------
// erlang:list_to_bitstring/1
// ---------------------------------------------------------------------------

/// A growable MSB-first bit buffer.
///
/// Bits are packed most-significant-first into `bytes`, matching BEAM's
/// bitstring storage layout (`erl_bits.h`). `tail_bits` counts how many bits
/// of the final `bytes` element are significant (0 means byte-aligned). This
/// is the accumulator behind `list_to_bitstring/1`: it appends whole bytes,
/// byte-aligned binaries, and sub-byte bitstrings, preserving bit order so a
/// `[<<1:4>>, <<2:4>>]` flattens to the single byte `<<18>>` exactly as OTP's
/// `erts_iolist_to_buf` does.
struct BitAccumulator {
    /// MSB-first packed bits; the last byte holds `tail_bits` significant bits.
    bytes: Vec<u8>,
    /// Significant bits in the final byte (`0` when byte-aligned, else `1..=7`).
    tail_bits: u8,
}

impl BitAccumulator {
    fn new() -> Self {
        BitAccumulator {
            bytes: Vec::new(),
            tail_bits: 0,
        }
    }

    /// Append a single bit (`0` or `1`) MSB-first.
    #[inline]
    fn push_bit(&mut self, bit: u8) {
        if self.tail_bits == 0 {
            // Byte-aligned: start a fresh byte with the bit in the MSB.
            self.bytes.push(bit << 7);
            self.tail_bits = 1;
        } else {
            let last = self.bytes.last_mut().expect("tail_bits>0 implies a byte");
            *last |= bit << (7 - self.tail_bits);
            self.tail_bits += 1;
            if self.tail_bits == 8 {
                self.tail_bits = 0;
            }
        }
    }

    /// Append a whole byte (8 bits). Fast path when byte-aligned.
    #[inline]
    fn push_byte(&mut self, b: u8) {
        if self.tail_bits == 0 {
            self.bytes.push(b);
        } else {
            // Straddle the current partial byte: high bits complete it, the
            // remaining low bits spill into a new byte at the same tail offset.
            let used = self.tail_bits;
            let last = self.bytes.last_mut().expect("tail_bits>0 implies a byte");
            *last |= b >> used;
            self.bytes.push(b << (8 - used));
            // tail_bits is unchanged: we added exactly 8 bits.
        }
    }

    /// Append the first `nbits` MSB-first bits of `b` (`nbits` in `1..=8`).
    #[inline]
    fn push_partial(&mut self, b: u8, nbits: u8) {
        for i in 0..nbits {
            self.push_bit((b >> (7 - i)) & 1);
        }
    }

    /// Append every bit of a byte-aligned binary.
    #[inline]
    fn push_bytes(&mut self, src: &[u8]) {
        if self.tail_bits == 0 {
            self.bytes.extend_from_slice(src);
        } else {
            for &b in src {
                self.push_byte(b);
            }
        }
    }

    /// Finalise into a bitstring `Term` (byte-aligned binaries demote to
    /// `Repr::Binary` via [`Term::bitstring`]).
    fn into_term(self) -> Term {
        let bit_len = if self.tail_bits == 0 {
            (self.bytes.len() as u64) * 8
        } else {
            ((self.bytes.len() as u64) - 1) * 8 + self.tail_bits as u64
        };
        Term::bitstring(std::sync::Arc::from(self.bytes), 0, bit_len)
    }
}

/// Recursive bitstring accumulator for `list_to_bitstring/1`.
///
/// Mirrors [`collect_iolist`] but accumulates *bits* (so sub-byte bitstring
/// elements and a sub-byte bitstring tail are preserved) and rejects a bare
/// binary at the top level the way OTP's `list_to_bitstring_1` does (it
/// requires a list). Elements may be a byte integer (`0..=255`), a bitstring
/// (byte-aligned binary or sub-byte), a nested list, or -- only as the final
/// improper tail -- a bitstring.
///
/// OTP source: `erts/emulator/beam/erl_iolist.c` `erts_iolist_to_buf`
/// (bit-granular variant) driving `list_to_bitstring_1` (`bif.c`).
fn collect_bitstring(term: &Term, acc: &mut BitAccumulator) -> Result<(), Exception> {
    let mut cur = term.clone();
    loop {
        match cur.view() {
            ReprView::Nil => return Ok(()),
            // A bitstring tail (improper list ending in a bitstring) is allowed.
            ReprView::Binary(bytes) => {
                acc.push_bytes(bytes);
                return Ok(());
            }
            ReprView::BitBinary(bb) => {
                let (canon, tail) = bb.to_canonical_bytes();
                push_bitbinary(acc, &canon, tail);
                return Ok(());
            }
            ReprView::Cons(head, tail) => {
                match head.view() {
                    ReprView::Int(n) if (0..=255).contains(&n) => acc.push_byte(n as u8),
                    ReprView::Binary(bytes) => acc.push_bytes(bytes),
                    ReprView::BitBinary(bb) => {
                        let (canon, t) = bb.to_canonical_bytes();
                        push_bitbinary(acc, &canon, t);
                    }
                    ReprView::Cons(_, _) | ReprView::Nil => collect_bitstring(head, acc)?,
                    _ => return Err(Exception::badarg_no_interner()),
                }
                cur = tail.clone();
            }
            _ => return Err(Exception::badarg_no_interner()),
        }
    }
}

/// Append a canonical (offset-0) bitstring buffer of `tail_bits` trailing bits.
fn push_bitbinary(acc: &mut BitAccumulator, canon: &[u8], tail_bits: u8) {
    if tail_bits == 0 {
        acc.push_bytes(canon);
    } else {
        // All but the last byte are whole bytes; the final byte holds
        // `tail_bits` significant bits in its most-significant positions.
        acc.push_bytes(&canon[..canon.len() - 1]);
        acc.push_partial(canon[canon.len() - 1], tail_bits);
    }
}

/// `erlang:list_to_bitstring/1` -- flatten a bitstring list into one bitstring.
///
/// Like `list_to_binary/1` but the elements (and the improper tail) may be
/// sub-byte bitstrings, and the result may itself be a sub-byte bitstring. A
/// byte integer contributes 8 bits; a bitstring contributes its exact bits;
/// the result is concatenated MSB-first. The argument must be a (possibly
/// improper, bitstring-tailed) list -- a bare bitstring at the top level is
/// `badarg` (OTP requires `is_list`).
///
/// Raises `error:badarg` on an integer outside `0..=255`, a non-bitstring /
/// non-integer / non-list element, or an improper tail that is not a bitstring.
///
/// OTP source: `erts/emulator/beam/bif.c` `list_to_bitstring_1`
/// (`erl_iolist.c` `erts_iolist_to_buf` with the bit-granular sink). Probed on
/// OTP 29.0.5: `list_to_bitstring([1,<<2:4>>,<<3:4>>])` -> `<<1,35>>`;
/// `list_to_bitstring([<<1:4>>,<<2:4>>])` -> `<<18>>`;
/// `list_to_bitstring([1|<<3:4>>])` -> `<<1,3:4>>`;
/// `list_to_bitstring(<<1,2>>)` -> `badarg`.
#[dreamvm_bif_macro::bif(module = "erlang", name = "list_to_bitstring", arity = 1, cost = 1)]
pub fn bif_list_to_bitstring(list: Term) -> Result<Term, Exception> {
    match list.view() {
        ReprView::Nil | ReprView::Cons(_, _) => {
            let mut acc = BitAccumulator::new();
            collect_bitstring(&list, &mut acc)?;
            Ok(acc.into_term())
        }
        // A bare bitstring (or any non-list) is badarg: OTP's list_to_bitstring_1
        // guards on `is_list(BIF_ARG_1)`.
        _ => Err(Exception::badarg_no_interner()),
    }
}

// ---------------------------------------------------------------------------
// erlang:bitstring_to_list/1
// ---------------------------------------------------------------------------

/// `erlang:bitstring_to_list/1` -- convert a bitstring to a list of bytes,
/// with a trailing sub-byte bitstring element when the input is not
/// byte-aligned.
///
/// For a byte-aligned binary the result is a plain list of byte integers
/// (identical to `binary_to_list/1`). For a sub-byte bitstring the whole bytes
/// become leading integers and the final `bit_size rem 8` bits become a
/// trailing bitstring element, e.g. `bitstring_to_list(<<1,2,3:4>>)` ->
/// `[1, 2, <<3:4>>]`.
///
/// Raises `error:badarg` on any non-bitstring argument.
///
/// OTP source: `erts/emulator/beam/binary.c` `bitstring_to_list_1`: walks the
/// whole bytes building integer conses, then appends a sub-bitstring tail
/// element when `bit_offset + bit_size` is not byte-aligned. Probed on OTP
/// 29.0.5: `bitstring_to_list(<<1,2,3:4>>)` -> `[1,2,<<3:4>>]`;
/// `bitstring_to_list(<<5:4>>)` -> `[<<5:4>>]`;
/// `bitstring_to_list(<<0:9>>)` -> `[0,<<0:1>>]`.
#[dreamvm_bif_macro::bif(module = "erlang", name = "bitstring_to_list", arity = 1, cost = 1)]
pub fn bif_bitstring_to_list(bitstring: Term) -> Result<Term, Exception> {
    match bitstring.view() {
        ReprView::Binary(bytes) => {
            let mut acc = Term::nil();
            for &b in bytes.iter().rev() {
                acc = Term::cons(Term::int(b as i64), acc);
            }
            Ok(acc)
        }
        ReprView::BitBinary(bb) => {
            let (canon, tail_bits) = bb.to_canonical_bytes();
            // The final canonical byte holds the `tail_bits` sub-byte tail; the
            // bytes before it are the whole-byte integer prefix.
            let full_len = canon.len() - 1;
            // Build the trailing sub-bitstring element: the high `tail_bits` of
            // the last canonical byte, packed at offset 0.
            let tail_term = Term::bitstring(
                std::sync::Arc::from(vec![canon[full_len]]),
                0,
                tail_bits as u64,
            );
            let mut acc = Term::cons(tail_term, Term::nil());
            for &b in canon[..full_len].iter().rev() {
                acc = Term::cons(Term::int(b as i64), acc);
            }
            Ok(acc)
        }
        _ => Err(Exception::badarg_no_interner()),
    }
}

/// `erlang:binary_to_list/1` -- convert a binary to a list of its bytes.
///
/// OTP source: `erts/emulator/beam/binary.c:202-252,306-346`. The continuation
/// consumes bytes from the end so its retained partial list is the tail for the
/// next earlier chunk. Each activation receives `(reds_left + 1) * 256` bytes,
/// charges `ceil(bytes / 256)`, and traps with the partial result plus remaining
/// source. With `CONTEXT_REDS = 4000`, a full activation therefore processes
/// 1,024,256 bytes and charges 4,001 reductions.
///
/// DREAM mirrors that boundary with a process-owned continuation. The source
/// binary and partial list are its two exact GC roots; the remaining byte count
/// is scalar state. Invalid input and non-byte-aligned match contexts fail
/// before any continuation is installed, matching OTP's up-front bitstring
/// validation.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(
    module = "erlang",
    name = "binary_to_list",
    arity = 1,
    cost = 0,
    charge_owner = "continuation"
)]
pub fn bif_binary_to_list(binary: Term) -> Result<NativeOutcome, Exception> {
    let binary = match binary.view() {
        ReprView::Binary(_) => binary,
        // Sub-binary / match-context: convert remaining bytes to list.
        // Same alignment requirement as byte_size: non-byte-aligned = badarg.
        // `get_tail` produces a canonical binary for a whole-byte remainder.
        ReprView::MatchContext(ctx) => {
            let bits = ctx.bits_remaining();
            if bits % 8 != 0 {
                return Err(Exception::badarg_no_interner());
            }
            let mut cloned = (*ctx).clone();
            cloned
                .get_tail()
                .expect("byte-aligned context tail always succeeds")
        }
        _ => return Err(Exception::badarg_no_interner()),
    };

    let remaining = match binary.view() {
        ReprView::Binary(bytes) => bytes.len(),
        _ => return Err(Exception::badarg_no_interner()),
    };
    if remaining == 0 {
        return Ok(NativeOutcome::Return(Term::nil()));
    }

    Ok(start_binary_to_list(binary, remaining))
}

/// Selected lexical `erlang:binary_to_list/1` admission.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(
    module = "erlang",
    name = "binary_to_list",
    arity = 1,
    cost = 0,
    charge_owner = "continuation"
)]
pub fn bif_binary_to_list_selected<'call>(
    _call: &mut NativeCall<'call>,
    _args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    dreamvm_bif_traits::NativeOutcome::YieldingBifStart(start_binary_to_list())
}

const BINARY_TO_LIST_BYTES_PER_REDUCTION: usize = 256;
const BINARY_TO_LIST_REDUCTIONS_PER_SLICE: usize = 4_000;
const BINARY_TO_LIST_BYTES_PER_SLICE: usize =
    (BINARY_TO_LIST_REDUCTIONS_PER_SLICE + 1) * BINARY_TO_LIST_BYTES_PER_REDUCTION;

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn start_binary_to_list(binary: Term, remaining: usize) -> NativeOutcome {
    let mut continuation = Box::new(BinaryToListContinuation {
        binary,
        acc: Term::nil(),
        remaining,
    });
    match continuation.resume() {
        YieldingBifStep::Yielded { reductions } => {
            charge_extra_reductions(reductions);
            NativeOutcome::Yielding(continuation)
        }
        YieldingBifStep::Complete { result, reductions } => {
            charge_extra_reductions(reductions);
            match result {
                Ok(value) => NativeOutcome::Return(value),
                Err(exception) => NativeOutcome::Except(exception),
            }
        }
    }
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
struct BinaryToListContinuation {
    binary: Term,
    acc: Term,
    remaining: usize,
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
impl BinaryToListContinuation {
    fn reductions_for(bytes: usize) -> u32 {
        bytes
            .div_ceil(BINARY_TO_LIST_BYTES_PER_REDUCTION)
            .try_into()
            .expect("one binary_to_list slice is bounded to 4,001 reductions")
    }
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
impl YieldingBifContinuation for BinaryToListContinuation {
    fn resume(&mut self) -> YieldingBifStep {
        let chunk_size = self.remaining.min(BINARY_TO_LIST_BYTES_PER_SLICE);
        let chunk_start = self.remaining - chunk_size;
        let mut acc = std::mem::replace(&mut self.acc, Term::nil());
        match self.binary.view() {
            ReprView::Binary(bytes) => {
                for &byte in bytes[chunk_start..self.remaining].iter().rev() {
                    acc = Term::cons(Term::int(byte as i64), acc);
                }
            }
            _ => {
                return YieldingBifStep::Complete {
                    result: Err(Exception::badarg_no_interner()),
                    reductions: 0,
                };
            }
        }
        self.acc = acc;
        self.remaining = chunk_start;

        let reductions = Self::reductions_for(chunk_size);
        if self.remaining == 0 {
            YieldingBifStep::Complete {
                result: Ok(std::mem::replace(&mut self.acc, Term::nil())),
                reductions,
            }
        } else {
            YieldingBifStep::Yielded { reductions }
        }
    }

    fn term_roots_mut(&mut self) -> Box<dyn Iterator<Item = &mut Term> + '_> {
        Box::new([&mut self.binary, &mut self.acc].into_iter())
    }

    fn term_root_count(&self) -> usize {
        2
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn start_binary_to_list() -> YieldingBifStart {
    YieldingBifStart::new(BinaryToListSeed {
        floor: 0,
        remaining: None,
    })
}

#[cfg(feature = "term-heap-kernel-migration")]
fn start_binary_to_list_range(floor: usize, stop: usize) -> YieldingBifStart {
    YieldingBifStart::new(BinaryToListSeed {
        floor,
        remaining: Some(stop),
    })
}

#[cfg(feature = "term-heap-kernel-migration")]
struct BinaryToListSeed {
    floor: usize,
    remaining: Option<usize>,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl YieldingBifSeed for BinaryToListSeed {
    fn root_seed_count(&self) -> usize {
        2
    }

    fn root_seed(&self, index: usize) -> Option<YieldingRootSeed> {
        [YieldingRootSeed::Argument(0), YieldingRootSeed::Nil]
            .get(index)
            .copied()
    }

    fn bind(
        self: Box<Self>,
        roots: &[YieldingRootId],
        map_snapshots: &[dreamvm_error::YieldingMapSnapshotId],
    ) -> Result<Box<dyn YieldingBifContinuation>, YieldingResumeFailure> {
        let [binary, acc] = roots else {
            return Err(YieldingResumeFailure::InvalidRoot);
        };
        if !map_snapshots.is_empty() {
            return Err(YieldingResumeFailure::InvalidRoot);
        }
        Ok(Box::new(BinaryToListContinuation {
            binary: *binary,
            acc: *acc,
            floor: self.floor,
            remaining: self.remaining,
        }))
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
struct BinaryToListContinuation {
    binary: YieldingRootId,
    acc: YieldingRootId,
    floor: usize,
    remaining: Option<usize>,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl BinaryToListContinuation {
    fn reductions_for(bytes: usize) -> u32 {
        bytes
            .div_ceil(BINARY_TO_LIST_BYTES_PER_REDUCTION)
            .try_into()
            .expect("one binary_to_list slice is bounded")
    }

    fn badarg(
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        context.raise_badarg()?;
        Ok(YieldingBifStep::Complete { reductions: 0 })
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
impl YieldingBifContinuation for BinaryToListContinuation {
    fn resume(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        let remaining = match self.remaining {
            Some(remaining) => remaining,
            None => {
                let Some(remaining) = context.binary_len(self.binary)? else {
                    return Self::badarg(context);
                };
                self.remaining = Some(remaining);
                remaining
            }
        };
        if remaining == self.floor {
            context.return_root(self.acc)?;
            return Ok(YieldingBifStep::Complete { reductions: 0 });
        }

        let chunk_size = remaining
            .checked_sub(self.floor)
            .ok_or(YieldingResumeFailure::BackendInvariant)?
            .min(BINARY_TO_LIST_BYTES_PER_SLICE);
        let chunk_start = remaining - chunk_size;
        let acc = self.acc;
        let installed = context.replace_root_from_binary_window(
            self.binary,
            chunk_start,
            chunk_size,
            acc,
            &[acc],
            |bytes, builder, roots| {
                let retained = roots
                    .get(0)
                    .expect("the accumulator root is declared to replace_root_from_binary_window");
                let mut tail = builder.existing(retained)?;
                for &byte in bytes.iter().rev() {
                    let byte = builder.small(i64::from(byte))?;
                    tail = builder.cons(byte, tail)?;
                }
                builder.select_result(tail)
            },
        )?;
        if !installed {
            return Err(YieldingResumeFailure::Projection);
        }
        self.remaining = Some(chunk_start);

        let reductions = Self::reductions_for(chunk_size);
        if chunk_start == self.floor {
            context.return_root(self.acc)?;
            Ok(YieldingBifStep::Complete { reductions })
        } else {
            Ok(YieldingBifStep::Yielded { reductions })
        }
    }
}

#[cfg(all(test, feature = "term-heap-kernel-migration"))]
mod selected_binary_to_list_tests {
    use core::num::NonZeroU64;

    use super::{BINARY_TO_LIST_BYTES_PER_SLICE, BinaryToListContinuation};
    use dreamvm_error::{
        YieldingBifContinuation, YieldingBifStep, YieldingBinaryWindowPairVisitor,
        YieldingBinaryWindowVisitor, YieldingBuildTarget, YieldingEquality, YieldingListCell,
        YieldingMapSnapshotId, YieldingMapSnapshotStep, YieldingResumeContext,
        YieldingResumeDestination, YieldingResumeFailure, YieldingResumeTerminal, YieldingRootId,
    };

    fn root(slot: usize) -> YieldingRootId {
        YieldingRootId::from_resident_parts(NonZeroU64::MIN, slot, NonZeroU64::MIN)
    }

    struct Destination {
        binary: Vec<u8>,
        windows: Vec<(usize, usize)>,
        visits: usize,
        installed: usize,
        install_attempts: usize,
        reject_install: bool,
        window_available: bool,
        returned: bool,
    }

    impl Destination {
        fn new(binary: Vec<u8>) -> Self {
            Self {
                binary,
                windows: Vec::new(),
                visits: 0,
                installed: 0,
                install_attempts: 0,
                reject_install: false,
                window_available: true,
                returned: false,
            }
        }

        fn continuation(&self) -> BinaryToListContinuation {
            BinaryToListContinuation {
                binary: root(0),
                acc: root(1),
                floor: 0,
                remaining: None,
            }
        }
    }

    impl YieldingResumeDestination for Destination {
        fn pop_list_root(
            &mut self,
            _source: YieldingRootId,
        ) -> Result<YieldingListCell, YieldingResumeFailure> {
            unreachable!()
        }

        fn tuple_arity(
            &mut self,
            _tuple: YieldingRootId,
        ) -> Result<Option<usize>, YieldingResumeFailure> {
            unreachable!()
        }

        fn retain_tuple_element(
            &mut self,
            _tuple: YieldingRootId,
            _index: usize,
        ) -> Result<YieldingRootId, YieldingResumeFailure> {
            unreachable!()
        }

        fn retain_root(
            &mut self,
            _source: YieldingRootId,
        ) -> Result<YieldingRootId, YieldingResumeFailure> {
            unreachable!()
        }

        fn release_root(&mut self, _root: YieldingRootId) -> Result<(), YieldingResumeFailure> {
            unreachable!()
        }

        fn roots_equal(
            &mut self,
            _left: YieldingRootId,
            _right: YieldingRootId,
            _relation: YieldingEquality,
        ) -> Result<bool, YieldingResumeFailure> {
            unreachable!()
        }

        fn root_hash(&mut self, _root: YieldingRootId) -> Result<u64, YieldingResumeFailure> {
            unreachable!()
        }

        fn binary_len(
            &mut self,
            binary: YieldingRootId,
        ) -> Result<Option<usize>, YieldingResumeFailure> {
            if binary != root(0) {
                return Err(YieldingResumeFailure::InvalidRoot);
            }
            Ok(Some(self.binary.len()))
        }

        fn copy_binary_window(
            &mut self,
            _root: YieldingRootId,
            _start: usize,
            _destination: &mut [u8],
        ) -> Result<bool, YieldingResumeFailure> {
            panic!("selected binary_to_list must lend its source window")
        }

        fn visit_binary_window(
            &mut self,
            binary: YieldingRootId,
            start: usize,
            len: usize,
            visitor: &mut dyn YieldingBinaryWindowVisitor,
        ) -> Result<bool, YieldingResumeFailure> {
            if binary != root(0) {
                return Err(YieldingResumeFailure::InvalidRoot);
            }
            if !self.window_available {
                return Ok(false);
            }
            let end = start
                .checked_add(len)
                .ok_or(YieldingResumeFailure::Projection)?;
            if end > self.binary.len() {
                return Ok(false);
            }
            self.windows.push((start, len));
            self.visits += 1;
            visitor.visit(&self.binary[start..end]);
            Ok(true)
        }

        fn visit_binary_window_pair(
            &mut self,
            _left: YieldingRootId,
            _left_start: usize,
            _right: YieldingRootId,
            _right_start: usize,
            _len: usize,
            _visitor: &mut dyn YieldingBinaryWindowPairVisitor,
        ) -> Result<bool, YieldingResumeFailure> {
            unreachable!()
        }

        fn small_integer(
            &mut self,
            _root: YieldingRootId,
        ) -> Result<Option<i64>, YieldingResumeFailure> {
            unreachable!()
        }

        fn install_map_snapshot_step(
            &mut self,
            _snapshot: YieldingMapSnapshotId,
            _accumulator: YieldingRootId,
        ) -> Result<YieldingMapSnapshotStep, YieldingResumeFailure> {
            unreachable!()
        }

        fn install_term_plan(
            &mut self,
            _plan: dreamvm_term::PreparedTermBuildPlan,
            roots: &[YieldingRootId],
            target: YieldingBuildTarget,
        ) -> Result<(), YieldingResumeFailure> {
            assert_eq!(roots, &[root(1)]);
            assert_eq!(target, YieldingBuildTarget::Retained(root(1)));
            self.install_attempts += 1;
            if self.reject_install {
                return Err(YieldingResumeFailure::RootInventory);
            }
            self.installed += 1;
            Ok(())
        }

        fn install_return_root(
            &mut self,
            returned: YieldingRootId,
        ) -> Result<(), YieldingResumeFailure> {
            assert_eq!(returned, root(1));
            assert!(!self.returned);
            self.returned = true;
            Ok(())
        }

        fn install_badarg(&mut self) -> Result<(), YieldingResumeFailure> {
            unreachable!()
        }

        fn install_length_badarg(
            &mut self,
            _original: YieldingRootId,
        ) -> Result<(), YieldingResumeFailure> {
            unreachable!()
        }
    }

    fn resume(
        continuation: &mut BinaryToListContinuation,
        destination: &mut Destination,
    ) -> Result<(YieldingBifStep, YieldingResumeTerminal), YieldingResumeFailure> {
        let mut context = YieldingResumeContext::new(destination);
        let step = continuation.resume(&mut context)?;
        Ok((step, context.into_terminal()))
    }

    fn assert_complete(step: YieldingBifStep, reductions: u32) {
        assert!(matches!(
            step,
            YieldingBifStep::Complete {
                reductions: observed,
            } if observed == reductions
        ));
    }

    fn assert_yielded(step: YieldingBifStep, reductions: u32) {
        assert!(matches!(
            step,
            YieldingBifStep::Yielded {
                reductions: observed,
            } if observed == reductions
        ));
    }

    #[test]
    fn selected_binary_to_list_preserves_empty_and_one_byte_shapes() {
        let mut empty = Destination::new(Vec::new());
        let mut continuation = empty.continuation();
        let (step, terminal) = resume(&mut continuation, &mut empty).unwrap();
        assert_complete(step, 0);
        assert_eq!(terminal, YieldingResumeTerminal::Returned);
        assert!(empty.returned);
        assert_eq!(empty.install_attempts, 0);

        let mut one = Destination::new(vec![0x2a]);
        let mut continuation = one.continuation();
        let (step, terminal) = resume(&mut continuation, &mut one).unwrap();
        assert_complete(step, 1);
        assert_eq!(terminal, YieldingResumeTerminal::Returned);
        assert_eq!(one.windows, [(0, 1)]);
        assert_eq!(one.installed, 1);
        assert!(one.returned);
        assert_eq!(continuation.remaining, Some(0));
    }

    #[test]
    fn selected_binary_to_list_keeps_exact_slice_and_slice_plus_one_charges() {
        let mut exact = Destination::new(vec![0x5a; BINARY_TO_LIST_BYTES_PER_SLICE]);
        let mut continuation = exact.continuation();
        let (step, terminal) = resume(&mut continuation, &mut exact).unwrap();
        assert_complete(step, 4_001);
        assert_eq!(terminal, YieldingResumeTerminal::Returned);
        assert_eq!(exact.windows, [(0, BINARY_TO_LIST_BYTES_PER_SLICE)]);
        assert_eq!(exact.installed, 1);

        let mut over = Destination::new(vec![0xa5; BINARY_TO_LIST_BYTES_PER_SLICE + 1]);
        let mut continuation = over.continuation();
        let (step, terminal) = resume(&mut continuation, &mut over).unwrap();
        assert_yielded(step, 4_001);
        assert_eq!(terminal, YieldingResumeTerminal::Active);
        assert_eq!(continuation.remaining, Some(1));
        assert_eq!(over.windows, [(1, BINARY_TO_LIST_BYTES_PER_SLICE)]);

        let (step, terminal) = resume(&mut continuation, &mut over).unwrap();
        assert_complete(step, 1);
        assert_eq!(terminal, YieldingResumeTerminal::Returned);
        assert_eq!(over.windows, [(1, BINARY_TO_LIST_BYTES_PER_SLICE), (0, 1)]);
        assert_eq!(over.installed, 2);
    }

    #[test]
    fn selected_binary_to_list_retries_projection_and_install_atomically() {
        let mut destination = Destination::new(vec![1, 2, 3]);
        destination.window_available = false;
        let mut continuation = destination.continuation();
        assert!(matches!(
            resume(&mut continuation, &mut destination),
            Err(YieldingResumeFailure::Projection)
        ));
        assert_eq!(continuation.remaining, Some(3));
        assert_eq!(destination.visits, 0);
        assert_eq!(destination.install_attempts, 0);

        destination.window_available = true;
        destination.reject_install = true;
        assert!(matches!(
            resume(&mut continuation, &mut destination),
            Err(YieldingResumeFailure::RootInventory)
        ));
        assert_eq!(continuation.remaining, Some(3));
        assert_eq!(destination.install_attempts, 1);
        assert_eq!(destination.installed, 0);

        destination.reject_install = false;
        let (step, terminal) = resume(&mut continuation, &mut destination).unwrap();
        assert_complete(step, 1);
        assert_eq!(terminal, YieldingResumeTerminal::Returned);
        assert_eq!(continuation.remaining, Some(0));
        assert_eq!(destination.windows, [(0, 3), (0, 3)]);
        assert_eq!(destination.installed, 1);
    }

    #[test]
    fn selected_binary_to_list_range_stops_at_its_first_included_byte() {
        let mut destination = Destination::new(b"abcdefgh".to_vec());
        let mut continuation = BinaryToListContinuation {
            binary: root(0),
            acc: root(1),
            floor: 2,
            remaining: Some(6),
        };
        destination.reject_install = true;
        assert!(matches!(
            resume(&mut continuation, &mut destination),
            Err(YieldingResumeFailure::RootInventory)
        ));
        assert_eq!(continuation.remaining, Some(6));
        destination.reject_install = false;
        let (step, terminal) = resume(&mut continuation, &mut destination).unwrap();
        assert_complete(step, 1);
        assert_eq!(terminal, YieldingResumeTerminal::Returned);
        assert_eq!(destination.windows, [(2, 4), (2, 4)]);
        assert_eq!(continuation.remaining, Some(2));
        assert_eq!(destination.installed, 1);
    }
}

/// `erlang:binary_to_list/3` -- extract a sub-range of bytes as a list.
///
/// `binary_to_list(Bin, Start, Stop)` returns the bytes at 1-based positions
/// `Start..=Stop` (inclusive) as a list of integers.  Start and Stop are
/// 1-based; Stop is inclusive; Start must be >= 1; Stop must be <= byte_size(Bin);
/// Start must be <= Stop.
///
/// OTP source: `erts/emulator/beam/binary.c` `binary_to_list_3`:
/// validates `1 <= Start <= Stop <= byte_size(Bin)` before converting the
/// inclusive range. Unlike `binary:bin_to_list/3`, this BIF rejects an empty
/// range even when `Start == Stop + 1`.
///
/// Badarg cases (matching OTP `binary.c:binary_to_list_3` line 377):
/// - Non-binary first argument.
/// - Non-integer or zero/negative Start or Stop.
/// - Start < 1 or Start > byte_size(Bin).
/// - Stop < 1 or Stop > byte_size(Bin).
/// - Stop < Start.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "erlang", name = "binary_to_list", arity = 3, cost = 1)]
pub fn bif_binary_to_list_3(binary: Term, start: Term, stop: Term) -> Result<Term, Exception> {
    // The payload is only read, and only within `[Start, Stop]`. Copying it
    // first meant a 100 MB subject was duplicated to answer a one-byte
    // request -- and duplicated again on the way to a `badarg` that the range
    // check below was always going to raise.
    let bytes: &[u8] = match binary.view() {
        ReprView::Binary(b) => b,
        _ => return Err(Exception::badarg_no_interner()),
    };

    let start_1based = match start.view() {
        ReprView::Int(n) if n >= 1 => n as usize,
        _ => return Err(Exception::badarg_no_interner()),
    };
    let stop_1based = match stop.view() {
        ReprView::Int(n) if n >= 1 => n as usize,
        _ => return Err(Exception::badarg_no_interner()),
    };

    // OTP `binary.c:binary_to_list_3` line 377:
    //   `if (start < 1 || start > size || stop < 1 || stop > size || stop < start)`
    // We already ensured start >= 1 and stop >= 1 above; check the rest.
    if start_1based > bytes.len() || stop_1based > bytes.len() || stop_1based < start_1based {
        return Err(Exception::badarg_no_interner());
    }

    // Convert 1-based inclusive range to 0-based slice.
    let slice = &bytes[(start_1based - 1)..stop_1based];
    let mut acc = Term::nil();
    for &b in slice.iter().rev() {
        acc = Term::cons(Term::int(b as i64), acc);
    }
    Ok(acc)
}

/// Selected `erlang:binary_to_list/3` uses the `/1` retained-root chunk
/// builder with a validated one-based inclusive range.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(
    module = "erlang",
    name = "binary_to_list",
    arity = 3,
    cost = 0,
    charge_owner = "continuation"
)]
pub fn bif_binary_to_list_3_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let range = (|| {
        // OTP checks the bitstring family, converts both unsigned indices,
        // then rejects a partial-byte tail and an out-of-range interval.
        let bit_len = selected_binary_part_access(
            args.with_term_ref(0, |binary| binary.bitstring_bit_len()),
        )?
        .ok_or(ExceptionSpec::Badarg)?;
        let start = selected_binary_part_access(
            args.with_term_ref(1, |value| value.integer_sign_magnitude()),
        )?;
        let stop = selected_binary_part_access(
            args.with_term_ref(2, |value| value.integer_sign_magnitude()),
        )?;
        let (
            TermIntegerSignMagnitude::Nonnegative(start),
            TermIntegerSignMagnitude::Nonnegative(stop),
        ) = (start, stop)
        else {
            return Err(ExceptionSpec::Badarg);
        };
        if !bit_len.is_multiple_of(8) {
            return Err(ExceptionSpec::Badarg);
        }
        let size = bit_len / 8;
        if start == 0 || start > stop || stop > size {
            return Err(ExceptionSpec::Badarg);
        }
        let floor = usize::try_from(start - 1).map_err(|_| ExceptionSpec::SystemLimit)?;
        let stop = usize::try_from(stop).map_err(|_| ExceptionSpec::SystemLimit)?;
        Ok::<_, ExceptionSpec>((floor, stop))
    })();
    match range {
        Ok((floor, stop)) => dreamvm_bif_traits::NativeOutcome::YieldingBifStart(
            start_binary_to_list_range(floor, stop),
        ),
        Err(error) => call
            .raise(error)
            .expect("invalid binary_to_list range leaves the exception terminal available"),
    }
}

/// Iolist accumulator.
///
/// A list whose elements may be bytes (0..=255), binaries, or nested
/// iolists; the tail may be a binary (the `iodata` extension) or must be Nil
/// for a strict iolist.
pub(crate) fn collect_iolist(term: &Term, buf: &mut Vec<u8>) -> Result<(), Exception> {
    let mut cells = 0;
    collect_iolist_counted(term, buf, &mut cells)
}

/// [`collect_iolist`], additionally reporting the cons cells it visited.
///
/// The count is what OTP's yield counter counts, so it is the input to
/// [`charge_iolist_walk`]. Callers that do not charge use the plain wrapper.
///
/// OTP's `erts_iolist_to_buf` (`erl_iolist.c`) walks this structure with an
/// explicit `ESTACK`, pushing the tail and continuing into a nested head.
/// This mirrors that exactly. The earlier shape walked the spine iteratively
/// but recursed on nested heads, justified as "typical iolist depth is
/// shallow" -- which is a claim about the callers, not about the input. A
/// deeply nested iolist put its nesting on the scheduler thread's stack, and
/// overflowing that aborts the OS process rather than raising anything a BEAM
/// program can catch. OTP imposes no depth limit here, so neither can this.
pub(crate) fn collect_iolist_counted(
    term: &Term,
    buf: &mut Vec<u8>,
    cells: &mut u64,
) -> Result<(), Exception> {
    let mut pending: Vec<&Term> = Vec::new();
    let mut cur = term;
    loop {
        match cur.view() {
            ReprView::Cons(cell_h, cell_t) => {
                *cells += 1;
                match cell_h.view() {
                    ReprView::Int(n) if (0..=255).contains(&n) => buf.push(n as u8),
                    ReprView::Binary(bytes) => buf.extend_from_slice(bytes),
                    ReprView::Cons(_, _) | ReprView::Nil => {
                        pending.push(cell_t);
                        cur = cell_h;
                        continue;
                    }
                    _ => return Err(Exception::badarg_no_interner()),
                }
                cur = cell_t;
            }
            // A terminal: `[]` ends this level, a binary is the `iodata`
            // tail extension. OTP charges one yield-count tick here too.
            ReprView::Nil | ReprView::Binary(_) => {
                if let ReprView::Binary(bytes) = cur.view() {
                    buf.extend_from_slice(bytes);
                }
                *cells += 1;
                match pending.pop() {
                    Some(next) => cur = next,
                    None => return Ok(()),
                }
            }
            _ => return Err(Exception::badarg_no_interner()),
        }
    }
}

/// Charge OTP's iolist-walk reductions for `cells` visited cons cells.
///
/// `erts_iolist_size` decrements one yield count per cons cell and converts
/// the total with `(yc - 1) / ERTS_IOLIST_SIZE_YIELDS_COUNT_PER_RED + 1`
/// (`erl_iolist.c`), so eight cells per reduction with a one-reduction floor.
/// `iolist_to_binary/1` reaches the same machinery through
/// `list_to_bitstring_bif(..., 8)`, which is also where `list_to_binary/1`'s
/// `len(arg1) / 8` descriptor comes from.
///
/// The count comes from the body rather than from a `len(argN)` descriptor
/// because the descriptor cannot see either shape that matters: it counts
/// only the top-level spine of a nested iolist, and it counts a binary
/// argument's *bytes* where OTP visits one element and charges one reduction.
fn charge_iolist_walk(cells: u64) {
    let reds = cells.saturating_sub(1) / 8 + 1;
    charge_extra_reductions(u32::try_from(reds).unwrap_or(u32::MAX));
}

/// Iolist byte counter (mirror of [`collect_iolist_counted`] for size), also
/// reporting the cons cells it visited.
///
/// Validates the same structure but accumulates a byte count rather than
/// copying. Same explicit-stack discipline and same reason as
/// [`collect_iolist_counted`]. Used by `erlang:iolist_size/1`.
fn count_iolist_counted(term: &Term, total: &mut u64, cells: &mut u64) -> Result<(), Exception> {
    let mut pending: Vec<&Term> = Vec::new();
    let mut cur = term;
    loop {
        match cur.view() {
            ReprView::Cons(cell_h, cell_t) => {
                *cells += 1;
                match cell_h.view() {
                    ReprView::Int(n) if (0..=255).contains(&n) => *total += 1,
                    ReprView::Binary(bytes) => *total += bytes.len() as u64,
                    ReprView::Cons(_, _) | ReprView::Nil => {
                        pending.push(cell_t);
                        cur = cell_h;
                        continue;
                    }
                    _ => return Err(Exception::badarg_no_interner()),
                }
                cur = cell_t;
            }
            ReprView::Nil | ReprView::Binary(_) => {
                if let ReprView::Binary(bytes) = cur.view() {
                    *total += bytes.len() as u64;
                }
                *cells += 1;
                match pending.pop() {
                    Some(next) => cur = next,
                    None => return Ok(()),
                }
            }
            _ => return Err(Exception::badarg_no_interner()),
        }
    }
}

// ---------------------------------------------------------------------------
// erlang:display/1
// ---------------------------------------------------------------------------

/// `erlang:display/1` -- write a term's print representation to stdout.
///
/// Writes the term followed by a newline and returns `true`. Uses DREAM's
/// existing `Display` impl for `Term`, which mirrors OTP's `erl_printf_term.c`
/// output format: atoms unquoted, integers decimal, lists in `[H|T]` notation
/// (or `"string"` when all elements are printable ASCII), tuples as `{...}`,
/// maps as `#{...}`.
///
/// Host output is best-effort. OTP does not inspect the result of
/// `erts_printf`, so a failed stdout write does not change the `true` result.
///
/// OTP source: `erts/emulator/beam/bif.c:4134` (`display_1`):
/// `erts_printf("%.*T\n", INT_MAX, BIF_ARG_1); BIF_RET(am_true);`
#[dreamvm_bif_macro::bif(module = "erlang", name = "display", arity = 1, cost = 1)]
pub fn bif_display(term: Term) -> Result<Term, Exception> {
    let _ = writeln!(io::stdout(), "{term}");
    Ok(atom_true())
}

/// `erlang:display_string/2` -- write a string to a standard I/O device.
///
/// OTP source: `erts/emulator/beam/bif.c` `display_string_2`. The `Device`
/// argument is `stdout` or `stderr`. Successful writes return `true`.
/// Interrupted and temporarily blocked writes are retried. Other host write
/// failures raise `badarg` with the POSIX reason in EEP-54 `error_info`.
/// This BIF is called by `logger_simple_h` and `logger:internal_log` during
/// kernel boot; without it the `logger_simple_h` handler crashes on the first
/// log event, cascading to `logger_sup` exit and a failing kernel start.
///
/// OTP signature: `erlang:display_string(Device :: atom(), IoList :: iolist()) -> true`.
#[dreamvm_bif_macro::bif(module = "erlang", name = "display_string", arity = 2, cost = 1)]
pub fn bif_display_string_2(device: Term, string: Term) -> Result<Term, Exception> {
    let text = term_to_display_string(&string);
    // Route to stderr if Device is the atom `stderr`; everything else (including
    // `stdout`) goes to stdout to match OTP's default terminal output path.
    let is_stderr = matches!(device.view(), ReprView::Atom(a) if a.atom().as_str() == "stderr");
    let result = if is_stderr {
        write_display_string(io::stderr(), text.as_bytes())
    } else {
        write_display_string(io::stdout(), text.as_bytes())
    };
    result.map_err(|error| display_string_write_exception(&error))?;
    Ok(atom_true())
}

/// Write the complete string and make buffered standard output observable.
///
/// OTP retries `EINTR` and `EAGAIN` in `display_string_2`. Rust exposes those
/// as `Interrupted` and `WouldBlock`. Flushing matters for short stdout
/// strings because a buffered success must not hide a later host write error.
fn write_display_string(mut output: impl Write, mut remaining: &[u8]) -> Result<(), io::Error> {
    while !remaining.is_empty() {
        match output.write(remaining) {
            Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
            Ok(written) => remaining = &remaining[written..],
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::Interrupted | io::ErrorKind::WouldBlock
                ) => {}
            Err(error) => return Err(error),
        }
    }
    loop {
        match output.flush() {
            Ok(()) => return Ok(()),
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::Interrupted | io::ErrorKind::WouldBlock
                ) => {}
            Err(error) => return Err(error),
        }
    }
}

/// Build OTP's `badarg` plus `#{module => erl_erts_errors, cause => Posix}`.
fn display_string_write_exception(error: &io::Error) -> Exception {
    let posix = io_error_to_posix(error);
    let atom = |name: &str| {
        Term::atom(erly_symbols::Atom::from_utf8(name.as_bytes()).expect("valid POSIX atom"))
    };
    Exception::badarg_no_interner().with_top_frame_error_info(Term::map_from_pairs(vec![
        (atom("module"), atom("erl_erts_errors")),
        (atom("cause"), atom(posix.to_atom_str())),
    ]))
}

#[cfg(test)]
mod display_write_tests {
    use super::*;

    #[derive(Default)]
    struct TransientWriter {
        bytes: Vec<u8>,
        write_attempts: usize,
        flush_attempts: usize,
    }

    impl Write for TransientWriter {
        fn write(&mut self, input: &[u8]) -> io::Result<usize> {
            self.write_attempts += 1;
            match self.write_attempts {
                1 => Err(io::ErrorKind::Interrupted.into()),
                2 => Err(io::ErrorKind::WouldBlock.into()),
                _ => {
                    let written = input.len().min(1);
                    self.bytes.extend_from_slice(&input[..written]);
                    Ok(written)
                }
            }
        }

        fn flush(&mut self) -> io::Result<()> {
            self.flush_attempts += 1;
            match self.flush_attempts {
                1 => Err(io::ErrorKind::Interrupted.into()),
                2 => Err(io::ErrorKind::WouldBlock.into()),
                _ => Ok(()),
            }
        }
    }

    #[test]
    fn display_string_retries_transient_partial_writes_and_flushes() {
        let mut writer = TransientWriter::default();
        write_display_string(&mut writer, b"write").expect("transient errors are retried");
        assert_eq!(writer.bytes, b"write");
        assert_eq!(writer.write_attempts, 7);
        assert_eq!(writer.flush_attempts, 3);
    }

    #[test]
    fn display_string_broken_pipe_carries_otp_error_info() {
        let exception = display_string_write_exception(&io::ErrorKind::BrokenPipe.into());
        let atom = |name: &str| {
            Term::atom(erly_symbols::Atom::from_utf8(name.as_bytes()).expect("valid test atom"))
        };
        let expected = Term::map_from_pairs(vec![
            (atom("module"), atom("erl_erts_errors")),
            (atom("cause"), atom("epipe")),
        ]);
        assert_eq!(
            exception,
            Exception::badarg_no_interner().with_top_frame_error_info(expected)
        );
    }
}

/// Render a term as a display string for `erlang:display_string/2`.
/// Handles the common cases: binary (UTF-8), list of chars.
/// Falls back to the term's `Display` impl for everything else.
fn term_to_display_string(t: &Term) -> String {
    match t.view() {
        ReprView::Binary(bytes) => String::from_utf8_lossy(bytes).into_owned(),
        ReprView::Cons(_, _) | ReprView::Nil => {
            // Collect a character list or binary list into a string.
            // This handles the common `io_lib:format`-style iolist output.
            let mut buf = String::new();
            let mut cur = t;
            loop {
                match cur.view() {
                    ReprView::Cons(cell_h, cell_t) => {
                        match cell_h.view() {
                            ReprView::Int(n) if (0..=0x10FFFF).contains(&n) => {
                                if let Some(c) = char::from_u32(n as u32) {
                                    buf.push(c);
                                }
                            }
                            ReprView::Binary(bytes) => {
                                buf.push_str(&String::from_utf8_lossy(bytes));
                            }
                            _ => {
                                // Nested iolist element: recurse.
                                buf.push_str(&term_to_display_string(cell_h));
                            }
                        }
                        cur = cell_t;
                    }
                    ReprView::Nil => break,
                    _ => {
                        buf.push_str(&format!("{cur}"));
                        break;
                    }
                }
            }
            buf
        }
        _ => format!("{t}"),
    }
}

// ---------------------------------------------------------------------------
// erlang:nif_error/1 and erlang:nif_error/2
// ---------------------------------------------------------------------------

/// `erlang:nif_error/1` -- raise `error:Reason`.
///
/// Every preloaded NIF stub has a body that calls `nif_error/1` or
/// `nif_error/2` as a sentinel: if the NIF library is not loaded at call
/// time, this BIF fires and raises `error:Reason`. The caller never sees a
/// return value. Dialyzer treats the return type as any term (its name
/// distinguishes it from `error/1`).
///
/// OTP source: `erts/emulator/beam/bif.c:1502` (`nif_error_1`):
/// `BIF_P->fvalue = BIF_ARG_1; BIF_ERROR(BIF_P, EXC_ERROR);` preserves the
/// reason but keeps the `nif_error` BIF frame, unlike `erlang:error/1`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "erlang", name = "nif_error", arity = 1, cost = 1)]
pub fn bif_nif_error_1(reason: Term) -> Result<Term, Exception> {
    Err(Exception::error(reason))
}

/// `erlang:nif_error/2` -- raise `error:Reason` with `Args` shaping the
/// top stacktrace frame.
///
/// OTP source: `erts/emulator/beam/bif.c:1515` (`nif_error_2`):
/// `BIF_P->fvalue = TUPLE2(hp, BIF_ARG_1, BIF_ARG_2); BIF_ERROR(BIF_P, EXC_ERROR_2);`
/// OTP raises with `EXF_ARGLIST`, retaining the genuine `nif_error` BIF
/// frame with both evaluated arguments. The selected callback installs that
/// frame; this inverse-only callback keeps the older exception shape until
/// the owning-Term path is deleted.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "erlang", name = "nif_error", arity = 2, cost = 1)]
pub fn bif_nif_error_2(reason: Term, args: Term) -> Result<Term, Exception> {
    Err(Exception::error_2(reason, args))
}

// ---------------------------------------------------------------------------
// erlang:load_nif/2
// ---------------------------------------------------------------------------

/// `erlang:load_nif/2` -- stub returning `ok`.
///
/// Signature: `erlang:load_nif(Path :: string(), LoadInfo :: term()) ->
///     ok | {error, {Reason :: load_nif_error_reason(), Text :: string()}}`.
///
/// In OTP, this dynamically loads a shared library and swaps the calling
/// module's NIF-stub function entries to native implementations. DREAM does
/// not load shared libraries at runtime; every NIF surface DREAM ships is a
/// native BIF (`prim_file:*`, `prim_socket:*`, `crypto:*`, ...). Native BIFs
/// win at dispatch regardless of what `load_nif` returns -- the `on_load`
/// hook calling this BIF is a presence-check, not a hand-off.
///
/// Returning `ok` unconditionally has two effects:
///
/// 1. Modules whose NIFs DREAM provides (`prim_file`, etc.) see "loaded";
///    subsequent calls hit the native BIF surface, identical behaviour.
/// 2. Modules whose NIFs DREAM does NOT provide (`prim_tty` line-editing)
///    see "loaded" too; subsequent calls fall through to the NIF stub body
///    (`nif_error(undef)`), which raises identically to the OTP "load
///    failed" branch -- the failure point shifts from `on_load` to the
///    first real call. For `prim_tty` under `nouser` mode (the test setup)
///    no real call ever lands. For other NIF-bearing modules consumed by
///    production code, this is acceptable v0.5 behaviour because the
///    fallback is still `nif_error`, not silent corruption.
///
/// Pre-fix: `prim_tty:load/0` raised `error:undef` (no `load_nif/2`
/// registered), which `standard_error_sup` interpreted as `init` failure and
/// cascaded `gen_server:terminate` 6+ times per daemon boot. Post-fix: the
/// `on_load` hook returns `ok` and the supervisor settles silently.
///
/// OTP source: `erts/emulator/beam/erl_nif.c::load_nif_2` is the real
/// loader; signature matched against `erts/preloaded/src/erlang.erl`
/// (`-spec load_nif/2` in the preloaded surface).
///
/// ## Dispatch note: selected interpreter authority
///
/// When called from a BEAM process (the normal boot path), the interpreter
/// fires `dispatch_erlang_runtime_bif("load_nif", 2, ...)` BEFORE consulting
/// the BIF table.  That intercept returns `{error, {load, not_supported}}` --
/// the accurate BEAM-compat signal for a VM with no NIF runtime.  This BIF
/// table entry only executes when there is no interpreter process context
/// (e.g. direct `BifTable::dispatch` calls in unit tests).  In that off-slot
/// path, returning `ok` is the inverse-only no-op (no `standard_error`
/// cascade, no real NIF to load). Selected composition removes that BIF row:
/// the interpreter's code-object-aware intercept owns every live call.
// #[interp_override_ok]
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "erlang", name = "load_nif", arity = 2, cost = 1)]
pub fn bif_load_nif_2(_path: Term, _load_info: Term) -> Result<Term, Exception> {
    static OK: OnceLock<erly_symbols::Atom> = OnceLock::new();
    let ok = OK
        .get_or_init(|| erly_symbols::Atom::from_utf8(b"ok").expect("ok is valid atom"))
        .clone();
    Ok(Term::atom(ok))
}

// ---------------------------------------------------------------------------
// erlang:prepare_loading/2
// ---------------------------------------------------------------------------

/// `erlang:prepare_loading/2` -- parse + validate a BEAM binary and return an
/// opaque prepared-code handle.
///
/// Signature: `erlang:prepare_loading(Module :: atom(), Beam :: binary()) ->
///     PreparedCode | {error, Reason}`.
///
/// OTP returns an opaque handle that IS A REFERENCE
/// (`-opaque prepared_code() :: reference()`, `erlang.erl:394`) naming a loader
/// state the emulator holds off-heap. DREAM matches that: the handle is a freshly
/// minted reference and the validated image lives in
/// the current VM's [`crate::prepared_code::PreparedCodeRegistry`] until
/// `finish_loading/1` consumes it.
///
/// **This must stay a reference.** OTP's own `erlang.erl` guards on it --
/// `load_module/2` matches `Prep when erlang:is_reference(Prep)`
/// (`erlang.erl:7513`) -- so a non-reference handle makes real OTP bytecode
/// `case_clause` on a call C BEAM answers. (DREAM previously returned a
/// `{'$dream_prepared_code', Module, Beam}` tuple and `erlang:load_module/2`
/// was broken for exactly that reason.)
///
/// Returns `{error, badfile}` on parse failure (no raise). OTP returns
/// `{error, {Module, Reason}}` where `Reason` is a detailed atom; badfile
/// is sufficient for the boot-path consumers, which only branch on
/// success/failure.
///
/// OTP source: `erts/emulator/beam/erl_bif_code.c:prepare_loading_2` (also
/// mirrored in `erts/emulator/beam/beam_load.c`): calls `erts_alloc_loader_state`,
/// validates the BEAM binary, then returns the loader state as an opaque term.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(
    module = "erlang",
    name = "prepare_loading",
    arity = 2,
    cost = 10,
    wants_env = true
)]
pub fn bif_prepare_loading(
    env: &mut dyn EnvOps,
    module: Term,
    beam_binary: Term,
) -> Result<Term, Exception> {
    prepare_loading_impl(env, &module, &beam_binary)
}

/// The shared body of `erlang:prepare_loading/2` and
/// `erts_internal:prepare_loading/2` (OTP's `erlang.erl` delegates the former to
/// the latter; DREAM registers both natively, so they share one implementation
/// rather than two copies that could drift).
pub(crate) fn prepare_loading_impl(
    env: &mut dyn EnvOps,
    module: &Term,
    beam_binary: &Term,
) -> Result<Term, Exception> {
    // Validate: first arg must be atom, second must be binary.
    let ReprView::Atom(module_idx) = module.view() else {
        return Err(Exception::badarg_no_interner());
    };
    let module_atom = module_idx.atom().clone();
    let bytes = match beam_binary.view() {
        ReprView::Binary(b) => b.to_vec(),
        _ => return Err(Exception::badarg_no_interner()),
    };

    // Attempt to parse -- this validates the BEAM header, chunk structure,
    // and bytecode. A failure here is `{error, badfile}`, not a raise.
    if dreamvm_loader::parse_beam(&bytes).is_err() {
        let error = Term::atom(erly_symbols::Atom::from_utf8(b"error").expect("atom"));
        let badfile = Term::atom(erly_symbols::Atom::from_utf8(b"badfile").expect("atom"));
        return Ok(Term::tuple(vec![error, badfile]));
    }

    // Mint the handle (the same 3-word local ref `erlang:make_ref/0` builds) and
    // stash the validated image under it.
    let handle = env.make_ref();
    crate::vm_registries::current_or_fallback()
        .prepared_code
        .stash(handle.clone(), module_atom, bytes);
    Ok(Term::reference(handle))
}

// ---------------------------------------------------------------------------
// erlang:has_prepared_code_on_load/1
// ---------------------------------------------------------------------------

/// `erlang:has_prepared_code_on_load/1` -- return `true` if the prepared-code
/// handle's module declares an `on_load` function, else `false`.
///
/// Raises `error:badarg` on a handle that is not a live prepared-code reference.
///
/// Detection: walk the decoded function bodies and return `true` if any
/// function carries an `on_load` instruction. The `Attr` chunk is NOT used
/// -- `erlc` does not emit the on_load attribute in a way the chunk parser
/// surfaces; the instruction is the authoritative signal. This mirrors the
/// loader projection used by the code server, without introducing an upward
/// dependency from this layer-6 crate.
///
/// OTP source: `erts/emulator/beam/erl_bif_code.c:has_prepared_code_on_load_1`
/// (also `beam_load.c`): inspects the loader state's `on_load` slot. DREAM
/// re-parses from the binary rather than holding loader state.
#[dreamvm_bif_macro::bif(
    module = "erlang",
    name = "has_prepared_code_on_load",
    arity = 1,
    cost = 5
)]
pub fn bif_has_prepared_code_on_load(handle: Term) -> Result<Term, Exception> {
    let bytes = extract_prepared_beam(&handle)?;
    // parse_beam already succeeded when prepare_loading built the handle, so
    // failure here is a logic error; treat as badarg.
    let repr = dreamvm_loader::parse_beam(&bytes).map_err(|_| Exception::badarg_no_interner())?;
    let has_on_load = repr.loaded_info().on_load.is_some();
    Ok(bool_term(has_on_load))
}

// ---------------------------------------------------------------------------
// Shared helpers for the code-loading pipeline BIFs
// ---------------------------------------------------------------------------

/// Read the BEAM bytes behind a prepared-code REFERENCE handle without consuming
/// it (`finish_loading/1` is what consumes). `Err(badarg)` if the term is not a
/// reference, or names no live prepared-code entry.
fn extract_prepared_beam(handle: &Term) -> Result<Vec<u8>, Exception> {
    let ReprView::Ref(r) = handle.view() else {
        return Err(Exception::badarg_no_interner());
    };
    crate::vm_registries::current_or_fallback()
        .prepared_code
        .peek(r)
        .map(|(_module, beam)| beam)
        .ok_or_else(Exception::badarg_no_interner)
}

// ---------------------------------------------------------------------------
// erlang:pre_loaded/0
// ---------------------------------------------------------------------------

/// `erlang:pre_loaded/0` -- list of modules pre-loaded by the VM at startup.
///
/// OTP returns the modules baked into the emulator (`erlang`, `init`,
/// `erl_prim_loader`, `prim_*`, `zlib`, etc.). Callers like
/// `code_server.erl:96-99` mark each module as `preloaded`/`sticky` in the
/// moddb ETS table. Other callers (sticky-dir resolution, `code:is_loaded/1`
/// fallback) also consult the list.
///
/// DREAM treats the small set of "intercepted always-present" modules as
/// The full OTP 29.0.5 preloaded-module set -- all modules baked into the
/// ERTS emulator image that are present before any `.beam` file is read from
/// disk.
///
/// DREAM does not implement all 22 as native Rust dispatchers; several
/// (e.g. `prim_file`, `prim_inet`) are loaded from `.beam` files on the code
/// path at boot. The list here is the identity contract: `erlang:pre_loaded/0`
/// must report the same set as OTP so callers that probe
/// `lists:member(M, erlang:pre_loaded())` (e.g. `code:add_path` validation,
/// `init` boot loops) get the right answer.
///
/// Verified against OTP 29.0.5: `lists:sort(erlang:pre_loaded())` yields
/// exactly these 22 atoms.
///
/// OTP source: `erts/emulator/beam/erl_init.c::pre_loaded_modules`,
/// `erts/preloaded/src/erlang.erl::pre_loaded/0`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "erlang", name = "pre_loaded", arity = 0, cost = 1)]
pub fn bif_erlang_pre_loaded_0() -> Result<Term, Exception> {
    // Alphabetical order matches `lists:sort/1` output (verified OTP 29.0.5).
    const PRELOADED: &[&str] = &[
        "atomics",
        "counters",
        "erl_init",
        "erl_prim_loader",
        "erl_tracer",
        "erlang",
        "erts_code_purger",
        "erts_dirty_process_signal_handler",
        "erts_internal",
        "erts_literal_area_collector",
        "erts_trace_cleaner",
        "init",
        "persistent_term",
        "prim_buffer",
        "prim_eval",
        "prim_file",
        "prim_inet",
        "prim_net",
        "prim_socket",
        "prim_zip",
        "socket_registry",
        "zlib",
    ];
    // Cons-prepend in reverse to yield the slice order in the resulting list.
    let mut acc = Term::nil();
    for name in PRELOADED.iter().rev() {
        let atom =
            erly_symbols::Atom::from_utf8(name.as_bytes()).expect("preloaded atom name is valid");
        acc = Term::cons(Term::atom(atom), acc);
    }
    Ok(acc)
}

/// The pinned OTP image returns its preload table in reverse build order.
/// `erts_preloaded` in `erl_init.c` conses each `sys_preloaded()` entry, and
/// the installed OTP 29.0.5 oracle fixes the resulting order below.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "erlang", name = "pre_loaded", arity = 0, cost = 1)]
pub fn bif_erlang_pre_loaded_0_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    const PRELOADED: &[&str] = &[
        "persistent_term",
        "counters",
        "atomics",
        "erts_dirty_process_signal_handler",
        "erts_trace_cleaner",
        "erts_literal_area_collector",
        "erl_tracer",
        "erts_internal",
        "erlang",
        "erl_prim_loader",
        "prim_zip",
        "prim_net",
        "prim_socket",
        "socket_registry",
        "zlib",
        "prim_file",
        "prim_inet",
        "prim_eval",
        "prim_buffer",
        "init",
        "erl_init",
        "erts_code_purger",
    ];
    match call.return_built(args, &[], |builder| {
        let mut list = builder.nil()?;
        for name in PRELOADED.iter().rev() {
            let atom = erly_symbols::Atom::from_utf8(name.as_bytes())
                .expect("pinned preloaded module name is a valid atom");
            let head = builder.atom(atom)?;
            list = builder.cons(head, list)?;
        }
        builder.select(list)
    }) {
        Ok(outcome) => outcome,
        Err(rejection) => call
            .raise(crate::arith::selected_install_exception(rejection))
            .expect("a rejected preload build leaves the exception terminal available"),
    }
}

// ---------------------------------------------------------------------------
// os:env/0  (the NIF primitive; os:getenv/0 is a pure-Erlang wrapper over it)
// ---------------------------------------------------------------------------

fn current_environment() -> std::sync::Arc<dreamvm_resources::env_store::EnvStore> {
    std::sync::Arc::clone(&crate::vm_registries::current_or_fallback().environment)
}

/// `os:env/0` -- return all VM environment variables as a proper list of
/// `{KeyCharlist, ValueCharlist}` 2-tuples.
///
/// This is the NIF primitive that `os:getenv/0` (pure Erlang in `os.erl`)
/// calls:
///
/// ```erlang
/// getenv() ->
///     [lists:flatten([Key, $=, Value]) || {Key, Value} <- os:env()].
/// ```
///
/// OTP source: `lib/kernel/src/os.erl:123` (`env() -> erlang:nif_error(undef)`);
/// the NIF is in `erts/emulator/beam/erl_bif_os.c` (`os_env_0`).
///
/// Return shape: `[{nonempty_string(), string()}]` where each element is a
/// 2-tuple of charlists (key and value respectively).  Values that contain
/// `=` characters are kept intact in the value charlist -- the `=` splitting
/// in the `"KEY=VALUE"` form is done by the pure-Erlang `getenv/0` wrapper,
/// not here.
///
/// The `os:*` environment BIFs use the current VM's typed
/// [`dreamvm_resources::env_store::EnvStore`]. VM construction seeds that
/// table, and child processes spawned by `os:cmd` or ports inherit a snapshot.
/// Neither reads nor writes go through the host C `environ` after construction.
#[dreamvm_bif_macro::bif(module = "os", name = "env", arity = 0, cost = 10)]
pub fn bif_os_env_0() -> Result<Term, Exception> {
    let mut list = Term::nil();
    // Collect from the VM env table in reverse so the final list preserves
    // the table's key-sorted iteration order.
    let pairs = current_environment().snapshot();
    for (key, val) in pairs.into_iter().rev() {
        let key_cl = native_string_to_charlist(&key);
        let val_cl = native_string_to_charlist(&val);
        let pair = Term::tuple(vec![key_cl, val_cl]);
        list = Term::cons(pair, list);
    }
    Ok(list)
}

// ---------------------------------------------------------------------------
// os:getenv/{1,2}
// ---------------------------------------------------------------------------

/// Decode an environment-variable name or value operand into the host string
/// the env table is keyed by.
///
/// Accepts a proper, arbitrarily NESTED list of Unicode codepoints and nothing
/// else. `reject_eq` additionally rejects `=`, which distinguishes a NAME from
/// a VALUE.
///
/// The accepted shape is `erts_native_filename_need` /
/// `erts_native_filename_put` (`erts/emulator/beam/erl_unicode.c`), reached
/// through `convert_value_to_native` and `convert_key_to_native` in
/// `erts/emulator/sys/common/erl_osenv.c`. Three consequences are easy to get
/// wrong, and all three are pinned by differential:
///
/// * **A binary is NOT accepted**, at either the top level or nested inside the
///   list. `os:getenv(<<"PATH">>)` and `os:putenv("k", <<"v">>)` are `badarg`
///   on OTP 29.0.5. An earlier note here claimed the emulator took binaries
///   because "release config layers pass binary names"; replaying the calls
///   `os_SUITE:error_info` covers on both engines disproved it.
/// * **A NUL codepoint is `badarg`** wherever it appears -- it would truncate
///   the C string. `erl_kernel_errors` renders this as `zero_in_list`.
/// * **An empty list is fine.** `convert_key_to_native` looks like it rejects
///   one (`if(result == NULL || length == 0)`), but `length` there is the
///   `Sint *` out-parameter, not `*length`, so the test never fires and
///   `os:getenv("")` answers `false` rather than raising. See
///   `upstream-footguns.md`.
fn term_to_env_charlist(term: &Term, reject_eq: bool) -> Result<String, Exception> {
    let mut buf = String::new();
    // Nested lists flatten; `rest` holds the tails suspended by a descent.
    let mut rest: Vec<Term> = Vec::new();
    let mut cur = term.clone();
    loop {
        match cur.into_repr_owned() {
            ReprOwned::Nil => match rest.pop() {
                Some(tail) => cur = tail,
                None => return Ok(buf),
            },
            ReprOwned::Cons(head, tail) => match head.view() {
                ReprView::Int(n) => {
                    let cp = u32::try_from(n).map_err(|_| Exception::badarg_no_interner())?;
                    let ch = char::from_u32(cp).ok_or_else(Exception::badarg_no_interner)?;
                    if ch == '\0' || (reject_eq && ch == '=') {
                        return Err(Exception::badarg_no_interner());
                    }
                    buf.push(ch);
                    cur = tail;
                }
                ReprView::Nil | ReprView::Cons(_, _) => {
                    rest.push(tail);
                    cur = head;
                }
                _ => return Err(Exception::badarg_no_interner()),
            },
            _ => return Err(Exception::badarg_no_interner()),
        }
    }
}

/// Decode a `VarName` operand for `os:getenv/1,2`.
fn term_to_env_name(name: &Term) -> Result<String, Exception> {
    term_to_env_charlist(name, true)
}

/// `badarg` carrying OTP's `badopt` cause for an `os` BIF.
///
/// The cause selects a whole branch of `erl_kernel_errors:format_os_error/3`,
/// so it decides WHICH arguments get an explanation, not just the wording:
/// `os:cmd/2` renders `*** argument 2: not a map` under `badopt` and
/// `*** argument 1: not a list of characters` without it, and
/// `os:set_signal/2` renders `*** argument 2: invalid signal handling option`
/// under `badopt` and `*** argument 1: invalid signal name` without it. The two
/// branches are mutually exclusive, so a missing cause does not merely lose a
/// line -- it attributes the fault to the wrong argument.
fn os_badopt() -> Exception {
    let atom =
        |s: &str| Term::atom(erly_symbols::Atom::from_utf8(s.as_bytes()).expect("valid atom"));
    Exception::badarg_no_interner().with_top_frame_error_info(Term::map_from_pairs(vec![
        (atom("cause"), atom("badopt")),
        (atom("module"), atom("erl_kernel_errors")),
    ]))
}

/// Whether `handler` is one of `os:set_signal/2`'s three handling options.
///
/// OTP checks the OPTION before the signal name (`os_set_signal_2` reads
/// `BIF_ARG_2` into `type` first and jumps to the `badopt` error path), which
/// is why an all-wrong call explains argument 2 rather than argument 1.
fn is_signal_handling_option(handler: &Term) -> bool {
    matches!(
        handler.view(),
        ReprView::Atom(idx) if matches!(idx.atom().as_str(), "ignore" | "default" | "handle")
    )
}

/// Build a charlist (proper list of small integers, one per Unicode
/// codepoint) from a Rust string. The same construction OTP uses for
/// `os:getenv` results in `os_drv.c`.
pub(crate) fn string_to_charlist(s: &str) -> Term {
    let mut list = Term::nil();
    for ch in s.chars().rev() {
        let codepoint = Term::int(ch as i64);
        list = Term::cons(codepoint, list);
    }
    list
}

/// Convert one native environment string to the charlist shape used by OTP.
///
/// On Unix, OTP decodes a valid UTF-8 native string as Unicode. If the bytes
/// are not valid UTF-8 it falls back to one list integer per byte. Keeping that
/// fallback matters for `os:env/0`: the VM imports every entry from `environ`,
/// including entries that Rust cannot represent as `String`.
fn native_string_to_charlist(s: &std::ffi::OsStr) -> Term {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;

        let bytes = s.as_bytes();
        match std::str::from_utf8(bytes) {
            Ok(text) => string_to_charlist(text),
            Err(_) => {
                let mut list = Term::nil();
                for byte in bytes.iter().rev() {
                    list = Term::cons(Term::int(i64::from(*byte)), list);
                }
                list
            }
        }
    }

    #[cfg(not(unix))]
    string_to_charlist(&s.to_string_lossy())
}

/// `os:getenv/1` -- look up an environment variable by name.
///
/// Returns the value as a charlist on hit, the atom `false` on miss. The OTP
/// body in `lib/kernel/src/os.erl:137` is `erlang:nif_error(undef)` -- it is
/// a NIF stub backed by `erts/emulator/beam/erl_bif_info.c::os_getenv_1`,
/// which DREAM provides natively here. Phase 3's kernel autoload sweep
/// drives this path during `init:get_argument` resolution and the
/// `:logger` startup, so without it kernel never marks `running`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "os", name = "getenv", arity = 1, cost = 1)]
pub fn bif_os_getenv_1(var_name: Term) -> Result<Term, Exception> {
    let name = term_to_env_name(&var_name)?;
    match current_environment().get(std::ffi::OsStr::new(&name)) {
        Some(val) => Ok(native_string_to_charlist(&val)),
        None => Ok(atom_false()),
    }
}

/// Selected `os:getenv/1` reads the same VM environment as the legacy BIF.
/// OTP's native filename conversion accepts nested proper character lists,
/// including the empty list, and rejects binary names, NUL, and `=`.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "os", name = "getenv", arity = 1, cost = 1)]
pub fn bif_os_getenv_1_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let mut name = String::new();
    let mut rejected = None;
    let walk = args.with_term_ref(0, |root| {
        root.walk_selected(|event| {
            let TermRefWalkEvent::Enter { edge, value } = event else {
                return TermRefWalkControl::Skip;
            };
            if value.is_nil() {
                return TermRefWalkControl::Skip;
            }
            if let Some(codepoint) = value.as_small() {
                if !matches!(edge, TermRefWalkEdge::ListHead) {
                    rejected = Some(ExceptionSpec::Badarg);
                    return TermRefWalkControl::Stop;
                }
                let character = u32::try_from(codepoint).ok().and_then(char::from_u32);
                let Some(character) = character else {
                    rejected = Some(ExceptionSpec::Badarg);
                    return TermRefWalkControl::Stop;
                };
                if matches!(character, '\0' | '=') {
                    rejected = Some(ExceptionSpec::Badarg);
                    return TermRefWalkControl::Stop;
                }
                if name.try_reserve(character.len_utf8()).is_err() {
                    rejected = Some(ExceptionSpec::SystemLimit);
                    return TermRefWalkControl::Stop;
                }
                name.push(character);
                return TermRefWalkControl::Skip;
            }
            match value.class() {
                Ok(LexicalTermClass::ListCell) => TermRefWalkControl::ListCell,
                Ok(_) => {
                    rejected = Some(ExceptionSpec::Badarg);
                    TermRefWalkControl::Stop
                }
                Err(RegionSetTermProjectionRejection::Allocation) => {
                    rejected = Some(ExceptionSpec::SystemLimit);
                    TermRefWalkControl::Stop
                }
                Err(_) => {
                    rejected = Some(ExceptionSpec::RustPanic);
                    TermRefWalkControl::Stop
                }
            }
        })
    });
    let visited = match walk {
        Ok(Ok(visited)) => visited,
        Ok(Err(RegionSetTermProjectionRejection::Allocation))
        | Err(BifArgAccessRejection::Projection(RegionSetTermProjectionRejection::Allocation)) => {
            return selected_os_getenv_exception(call, ExceptionSpec::SystemLimit);
        }
        Ok(Err(_)) | Err(_) => {
            return selected_os_getenv_exception(call, ExceptionSpec::RustPanic);
        }
    };
    if let Some(exception) = rejected {
        return selected_os_getenv_exception(call, exception);
    }
    if !matches!(visited, TermRefWalkVisit::Complete { .. }) {
        return selected_os_getenv_exception(call, ExceptionSpec::Badarg);
    }

    let Some(value) = current_environment().get(std::ffi::OsStr::new(&name)) else {
        return match call.return_atom(args, erly_symbols::Atom::known("false")) {
            Ok(outcome) => outcome,
            Err(failure) => selected_os_getenv_install_failure(call, failure),
        };
    };
    let result = call.return_built(args, &[], move |builder| {
        let mut list = builder.nil()?;
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStrExt;
            let bytes = value.as_os_str().as_bytes();
            if let Ok(text) = std::str::from_utf8(bytes) {
                for character in text.chars().rev() {
                    let character = builder.small(i64::from(u32::from(character)))?;
                    list = builder.cons(character, list)?;
                }
            } else {
                for byte in bytes.iter().rev() {
                    let byte = builder.small(i64::from(*byte))?;
                    list = builder.cons(byte, list)?;
                }
            }
        }
        #[cfg(not(unix))]
        for character in value.to_string_lossy().chars().rev() {
            let character = builder.small(i64::from(u32::from(character)))?;
            list = builder.cons(character, list)?;
        }
        builder.select(list)
    });
    match result {
        Ok(outcome) => outcome,
        Err(failure) => selected_os_getenv_install_failure(call, failure),
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_os_getenv_install_failure<'call>(
    call: &mut NativeCall<'call>,
    failure: NativeCallInstallRejection,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let exception = match failure {
        NativeCallInstallRejection::Allocation
        | NativeCallInstallRejection::Build(
            RegionSetTermBuildRejection::Allocation | RegionSetTermBuildRejection::Capacity,
        ) => ExceptionSpec::SystemLimit,
        NativeCallInstallRejection::ForeignCall
        | NativeCallInstallRejection::ArgumentOutOfRange
        | NativeCallInstallRejection::TerminalAlreadyInstalled
        | NativeCallInstallRejection::BackendInvariant
        | NativeCallInstallRejection::Build(_) => ExceptionSpec::RustPanic,
    };
    selected_os_getenv_exception(call, exception)
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_os_getenv_exception<'call>(
    call: &mut NativeCall<'call>,
    exception: ExceptionSpec,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    call.raise(exception)
        .expect("a rejected getenv terminal leaves the exception terminal available")
}

/// The old `os:getenv/2` BIF overrides OTP's pure Erlang wrapper. Selected
/// dispatch leaves that wrapper in charge, so its `os:getenv/1` call and
/// `badarg_with_info` error remapping remain visible to BEAM callers.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "os", name = "getenv", arity = 2, cost = 1)]
pub fn bif_os_getenv_2(var_name: Term, default: Term) -> Result<Term, Exception> {
    let name = term_to_env_name(&var_name)?;
    match current_environment().get(std::ffi::OsStr::new(&name)) {
        Some(val) => Ok(native_string_to_charlist(&val)),
        None => Ok(default),
    }
}

// ---------------------------------------------------------------------------
// os:putenv/2 + os:unsetenv/1 -- mutate the VM-owned env table
// ---------------------------------------------------------------------------

/// Decode an env *value* for `os:putenv/2`.
///
/// Same accepted shape as a name (see [`term_to_env_charlist`]) except that `=`
/// is allowed: `convert_key_to_native` scans for `=` after running the value
/// conversion, so only the KEY carries that restriction.
fn term_to_env_value(value: &Term) -> Result<String, Exception> {
    term_to_env_charlist(value, false)
}

/// Decode an env *key* for `os:putenv/2` and `os:unsetenv/1`.
fn term_to_env_key(key: &Term) -> Result<String, Exception> {
    term_to_env_charlist(key, true)
}

/// `os:putenv/2` -- insert or overwrite `VarName` -> `Value` in the VM env
/// table. Returns `true`.
///
/// OTP source: `os_putenv_2` in `erts/emulator/beam/erl_bif_os.c` calls
/// `erts_osenv_put_term`, which converts the key (rejecting `=`) and value
/// (rejecting atoms), then writes the global `erts_osenv_t`; on conversion
/// failure it raises `badarg`, otherwise returns `am_true`.  DREAM writes the
/// VM-owned table instead of the C environ (see `bif_os_env_0` docs for why),
/// matching the same argument validation and return value.
#[dreamvm_bif_macro::bif(module = "os", name = "putenv", arity = 2, cost = 10)]
pub fn bif_os_putenv_2(var_name: Term, value: Term) -> Result<Term, Exception> {
    let key = term_to_env_key(&var_name)?;
    let val = term_to_env_value(&value)?;
    current_environment().put(key, val);
    Ok(atom_true())
}

/// `os:unsetenv/1` -- remove `VarName` from the VM env table. Returns `true`
/// even when the variable was not set.
///
/// OTP source: `os_unsetenv_1` in `erts/emulator/beam/erl_bif_os.c` calls
/// `erts_osenv_unset_term`; `erts_osenv_unset_native` returns success whether
/// or not a node was removed, so `os_unsetenv` raises `badarg` only on key
/// conversion failure and otherwise returns `am_true`.  DREAM matches: badarg
/// on a bad key (non-string, or a key containing `=`), `true` otherwise.
#[dreamvm_bif_macro::bif(module = "os", name = "unsetenv", arity = 1, cost = 10)]
pub fn bif_os_unsetenv_1(var_name: Term) -> Result<Term, Exception> {
    let key = term_to_env_key(&var_name)?;
    current_environment().unset(std::ffi::OsStr::new(&key));
    Ok(atom_true())
}

// ---------------------------------------------------------------------------
// os:cmd/{1,2} -- execute a shell command and capture its output
// ---------------------------------------------------------------------------

/// Decode a command argument into the string the shell is asked to run.
///
/// OTP's `os_command()` is `atom() | io_lib:chars()`, and `io_lib:chars()` is
/// a **deep** list, so flattening is part of the contract rather than a
/// courtesy the caller owes. `shell_test_lib:tmux/1` in the OTP test suites
/// relies on exactly that, calling `os:cmd(["tmux ", Args])`.
///
/// The accepted shapes, taken from `validate/1` in `lib/kernel/src/os.erl` and
/// confirmed against the pinned OTP 29.0.5:
///
/// * an atom (`validate1/1` runs `atom_to_list/1` and re-enters the list walk);
/// * a proper, arbitrarily nested list of positive integer codepoints, with
///   `[]` allowed anywhere as an empty segment;
/// * optional *trailing* zero codepoints, which OTP strips with
///   `string:trim(List, trailing, [0])`.
///
/// Everything else is `function_clause` inside `validate/1`'s
/// `try ... catch error:_ -> throw(badarg)`, so it surfaces as `badarg`:
/// a **binary** at any position (`io_lib:chars()` has no binary alternative,
/// so `os:cmd(<<"echo hi">>)` is `badarg` on OTP, not a convenience), an
/// improper tail, a negative integer, a float, a tuple, a pid, and a zero
/// followed by a non-zero.
///
/// One OTP quirk is reproduced deliberately, because it is observable:
/// `validate2([List|Rest]) -> validate2(List) orelse validate2(Rest)`
/// short-circuits, so as soon as a *nested* segment ends in the trailing-zero
/// state the rest of the list is never validated at all. That is why
/// `os:cmd(["echo a", [0], "b"])` runs (the `"b"` is skipped, and the command
/// keeps an interior NUL) while the flat `os:cmd("echo a\0b")` is `badarg`.
/// The unvalidated remainder is still flattened, which is how a binary can
/// reach the shell through that one path.
///
/// OTP source: `lib/kernel/src/os.erl` `validate/1`, `validate2/1`,
/// `validate3/1`, and `mk_cmd/3`'s `unicode:characters_to_binary(Cmd)`.
fn term_to_cmd_string(cmd: &Term) -> Result<String, Exception> {
    match cmd.view() {
        // `validate1(Atom) -> validate1(atom_to_list(Atom))`: an atom takes
        // the same walk, so an atom whose name ends in NULs is trimmed and one
        // with a NUL in the middle is `badarg`.
        ReprView::Atom(a) => {
            let name = a.atom().as_str();
            match name.find('\0') {
                None => Ok(name.to_owned()),
                Some(first_nul) if name[first_nul..].bytes().all(|b| b == 0) => {
                    Ok(name[..first_nul].to_owned())
                }
                Some(_) => Err(Exception::badarg_no_interner()),
            }
        }
        ReprView::Nil | ReprView::Cons(_, _) => {
            let trailing_zeros = validate_cmd_list(cmd)?;
            let mut out = String::new();
            flatten_cmd_chardata(cmd, &mut out)?;
            if trailing_zeros {
                out.truncate(out.trim_end_matches('\0').len());
            }
            Ok(out)
        }
        // Binaries land here too: `validate1/1` has no binary clause.
        _ => Err(Exception::badarg_no_interner()),
    }
}

/// OTP's `validate2/1`: scan a command list for the codepoints it accepts.
///
/// Returns `true` when the scan ended in the trailing-zero state (the caller
/// then strips trailing NULs, as `string:trim(List, trailing, [0])` does) and
/// `false` when it reached the end of the list without meeting a zero.
fn validate_cmd_list(list: &Term) -> Result<bool, Exception> {
    // The `Rest` halves of `validate2([List|Rest])`. OTP joins the two halves
    // with `orelse`, so these are dropped *unexamined* the moment a nested
    // segment reports `true`.
    let mut pending: Vec<&Term> = Vec::new();
    let mut cur: &Term = list;
    loop {
        match cur.view() {
            // `validate2([]) -> false`: resume the enclosing `orelse`.
            ReprView::Nil => match pending.pop() {
                Some(rest) => cur = rest,
                None => return Ok(false),
            },
            ReprView::Cons(head, tail) => match head.view() {
                // `validate2([0|Rest]) -> validate3(Rest)`. A validate3 that
                // completes makes every enclosing `orelse` true at once, so
                // every pending `Rest` is discarded without being validated.
                ReprView::Int(0) => {
                    validate_cmd_trailing_zeros(tail)?;
                    return Ok(true);
                }
                ReprView::Int(n) if n > 0 => cur = tail,
                ReprView::Nil | ReprView::Cons(_, _) => {
                    pending.push(tail);
                    cur = head;
                }
                // No `validate2/1` clause matches: `function_clause`, which
                // `validate/1` converts to `badarg`.
                _ => return Err(Exception::badarg_no_interner()),
            },
            // An improper tail is `validate2(NotAList)`: also no clause.
            _ => return Err(Exception::badarg_no_interner()),
        }
    }
}

/// OTP's `validate3/1`: once a zero has been seen, everything left must be
/// zeros (or lists of zeros).
///
/// `validate3([List|Rest])` evaluates *both* halves rather than joining them
/// with `orelse`, so unlike [`validate_cmd_list`] nothing is ever skipped and a
/// plain work stack suffices.
fn validate_cmd_trailing_zeros(rest: &Term) -> Result<(), Exception> {
    let mut work: Vec<&Term> = vec![rest];
    while let Some(cur) = work.pop() {
        match cur.view() {
            ReprView::Nil => {}
            ReprView::Cons(head, tail) => {
                work.push(tail);
                match head.view() {
                    ReprView::Int(0) => {}
                    ReprView::Nil | ReprView::Cons(_, _) => work.push(head),
                    _ => return Err(Exception::badarg_no_interner()),
                }
            }
            _ => return Err(Exception::badarg_no_interner()),
        }
    }
    Ok(())
}

/// Flatten a validated command into the byte sequence OTP hands the shell.
///
/// This is `mk_cmd/3`'s `unicode:characters_to_binary(Cmd)` (with the
/// `string:trim/3` that may precede it): it accepts full chardata -- nested
/// lists, integer codepoints, and UTF-8 binaries -- because validation, not
/// flattening, is what rejects a binary. A binary only ever reaches here
/// through the `orelse` short-circuit described on [`term_to_cmd_string`].
///
/// OTP's `characters_to_binary/1` *returns* an error tuple for a surrogate or
/// an out-of-range codepoint rather than raising, and the resulting
/// `port_command/2` call then raises `error:badarg`. DREAM raises the same
/// class and reason here; only the `error_info` cause differs, since DREAM has
/// no port to blame.
fn flatten_cmd_chardata(term: &Term, out: &mut String) -> Result<(), Exception> {
    let mut work: Vec<&Term> = vec![term];
    while let Some(cur) = work.pop() {
        match cur.view() {
            ReprView::Nil => {}
            // Tail first, so the head pops next and the order is preserved.
            ReprView::Cons(head, tail) => {
                work.push(tail);
                work.push(head);
            }
            ReprView::Int(n) => {
                let ch = u32::try_from(n)
                    .ok()
                    .and_then(char::from_u32)
                    .ok_or_else(Exception::badarg_no_interner)?;
                out.push(ch);
            }
            ReprView::Binary(bytes) => {
                let text =
                    std::str::from_utf8(bytes).map_err(|_| Exception::badarg_no_interner())?;
                out.push_str(text);
            }
            _ => return Err(Exception::badarg_no_interner()),
        }
    }
    Ok(())
}

/// Options decoded from the `os:cmd/2` map argument.
struct CmdOpts {
    max_size: Option<usize>,    // None = infinity
    exception_on_failure: bool, // OTP 28+: throw on non-zero exit
}

/// Parse the `Options` map for `os:cmd/2`.
///
/// OTP's `os_command_opts()` (`os.erl:73`) has exactly two keys:
/// `max_size => non_neg_integer() | infinity` and
/// `exception_on_failure => boolean()`. Both are read through `get_option/3`,
/// which matches *any* map and returns the per-key default when the key is
/// absent:
///
/// ```erlang
/// get_option(Opt, Options, Default) ->
///     case Options of
///         #{Opt := Value} -> Value;
///         #{} -> Default;
///         _ -> throw(badopt)
///     end.
/// ```
///
/// The consequences DREAM must mirror:
///
/// * an *unknown* key is silently ignored (the map still matches `#{}`), not
///   rejected -- DREAM previously raised `badarg`;
/// * there is **no** `return => binary` option -- the result is always a
///   list. DREAM previously honoured a fabricated `return => binary` and
///   returned a binary, an invented divergence;
/// * only a non-map `Options` raises `badarg` (the `_ -> throw(badopt)` arm).
///
/// OTP source: `lib/kernel/src/os.erl::get_option/3` + `do_cmd/2`.
fn parse_cmd_opts(opts_term: &Term) -> Result<CmdOpts, Exception> {
    // os:cmd/2 opts is a map (OTP type os_command_opts/0).
    // Collect into an owned vec so we can iterate uniformly regardless of
    // whether the map is a SortedMap or a HamtMap.
    let pairs: Vec<(Term, Term)> = match opts_term.view() {
        ReprView::Map(sm) => sm.iter().map(|(k, v)| (k.clone(), v.clone())).collect(),
        ReprView::HamtMap(hamt) => hamt.iter().map(|(k, v)| (k.clone(), v.clone())).collect(),
        // Only a non-map Options raises badarg (OTP's `_ -> throw(badopt)`),
        // and it carries the `badopt` cause -- see [`os_badopt`].
        _ => return Err(os_badopt()),
    };

    let mut max_size: Option<usize> = None; // default: infinity
    let mut exception_on_failure = false; // default: false

    for (k, v) in &pairs {
        let key = match k.view() {
            ReprView::Atom(a) => a.atom().as_str().to_owned(),
            // A non-atom key cannot be one of the recognised options, so it is
            // ignored just like any other unknown key (OTP never inspects it).
            _ => continue,
        };
        match key.as_str() {
            "max_size" => match v.view() {
                ReprView::Atom(a) if a.atom().as_str() == "infinity" => {
                    max_size = None;
                }
                ReprView::Int(n) if n >= 0 => {
                    max_size = Some(n as usize);
                }
                // OTP feeds the raw value to get_data/7 with no parse-time
                // validation; an out-of-domain value would surface there. We
                // raise badarg rather than carry a malformed cap.
                _ => return Err(Exception::badarg_no_interner()),
            },
            "exception_on_failure" => match v.view() {
                ReprView::Atom(a) if a.atom().as_str() == "true" => exception_on_failure = true,
                ReprView::Atom(a) if a.atom().as_str() == "false" => exception_on_failure = false,
                _ => return Err(Exception::badarg_no_interner()),
            },
            // Any other key is silently ignored, matching OTP's get_option/3
            // (the map still matches `#{}` so the default is used).
            _ => {}
        }
    }

    Ok(CmdOpts {
        max_size,
        exception_on_failure,
    })
}

/// Select the shell `os:cmd` runs the command under.
///
/// OTP deliberately hard-codes an *absolute* `/bin/sh` rather than searching
/// `$PATH` -- `os.erl::internal_init_cmd_shell/1` documents the reason: a stale
/// NFS handle earlier on the path could otherwise shadow the real shell. It
/// falls back to `/system/bin/sh` (Android) and finally to the literal
/// `/bin/sh` if neither exists. DREAM mirrors that selection so `os:cmd` runs
/// the same interpreter OTP would, not whatever `sh` happens to be first on
/// `$PATH` (which on some hosts is a different binary, e.g. `/usr/sbin/sh`).
///
/// OTP source: `lib/kernel/src/os.erl::internal_init_cmd_shell/1`.
fn os_cmd_shell() -> &'static str {
    if std::path::Path::new("/bin/sh").is_file() {
        "/bin/sh"
    } else if std::path::Path::new("/system/bin/sh").is_file() {
        "/system/bin/sh"
    } else {
        "/bin/sh"
    }
}

/// Wrap a raw command the way OTP's `mk_cmd/3` does on unix.
///
/// OTP feeds the shell `("(", Cmd, "\n) </dev/null; echo ...")`. The two
/// structural pieces that are observable through the return value are:
///
/// * the trailing `\n` after `Cmd`, so a command ending in a `#` comment with
///   no newline does not swallow the closing paren; and
/// * `</dev/null`, which closes the child's stdin so commands that block on
///   stdin (`cat`, `more`) terminate instead of hanging on an inherited tty.
///
/// A side effect OTP shares: an *empty* or comment-only command becomes an
/// empty subshell `(\n)`, which the shell reports as a syntax error -- that
/// diagnostic is the command's output, not an empty string. DREAM previously
/// returned `[]` here, diverging from C BEAM.
///
/// DREAM keeps the `-c` invocation rather than OTP's `-s unix:cmd` stdin feed,
/// which is only how the script reaches the shell. The end-of-transmission
/// framing remains part of the observable contract: it lets `os:cmd` finish
/// while a background process still owns the pipe.
///
/// With `exception_on_failure`, the command's status appears between two
/// markers. This is the status of the subshell, which takes precedence over the
/// wrapper shell's wait status.
///
/// OTP source: `lib/kernel/src/os.erl::mk_cmd/3` (unix branch).
fn wrap_cmd(cmd_str: &str, exception_on_failure: bool) -> String {
    // OTP writes the command to the shell's *stdin*, which can carry a NUL
    // byte; `Command::arg` cannot, because argv is NUL-terminated. A NUL only
    // survives validation through the `orelse` short-circuit described on
    // [`term_to_cmd_string`], and `/bin/sh` discards it rather than truncating
    // there: pinned OTP 29.0.5 answers `os:cmd(["echo a", [0], "b"])` with
    // `"ab\n"`, exactly as for `os:cmd("echo ab")`. Dropping the byte here
    // reproduces that instead of failing the whole call on an argv limitation.
    let cmd_str: String = cmd_str.chars().filter(|ch| *ch != '\0').collect();
    let echo_status = if exception_on_failure { "$?\x04" } else { "" };
    format!("({cmd_str}\n) </dev/null; echo \"\x04{echo_status}\"")
}

/// The byte used by OTP's Unix `os:cmd` framing.
const OS_CMD_EOT: u8 = 0x04;

/// Pipe-read chunk used for command output and an immediately available status
/// remainder. This bounds each host read, not the BEAM-visible result.
const OS_CMD_READ_CHUNK: usize = 4096;

/// Plain data returned by the blocking command worker.
enum CmdRun {
    Ran {
        bytes: Vec<u8>,
        exit_status: Vec<u8>,
    },
    Badarg,
    Cancelled,
}

/// Why the merged output read stopped.
#[derive(Debug, Eq, PartialEq)]
enum CmdReadEnd {
    Marker(Vec<u8>),
    Cap,
    EndOfStream,
    BadStatus,
    Cancelled,
    Failed,
}

/// Classify one pipe chunk using OTP's strict marker-before-cap precedence.
fn consume_cmd_chunk(bytes: &[u8], collected: &mut Vec<u8>, cap: usize) -> Option<CmdReadEnd> {
    if let Some(marker) = bytes.iter().position(|byte| *byte == OS_CMD_EOT)
        && collected.len().saturating_add(marker) < cap
    {
        collected.extend_from_slice(&bytes[..marker]);
        return Some(CmdReadEnd::Marker(bytes[marker + 1..].to_vec()));
    }

    if collected.len().saturating_add(bytes.len()) < cap {
        collected.extend_from_slice(bytes);
        return None;
    }

    let remaining = cap.saturating_sub(collected.len()).min(bytes.len());
    collected.extend_from_slice(&bytes[..remaining]);
    Some(CmdReadEnd::Cap)
}

/// Append status-remainder bytes and report whether the closing marker arrived.
fn consume_cmd_status_chunk(bytes: &[u8], trailer: &mut Vec<u8>) -> bool {
    trailer.extend_from_slice(bytes);
    bytes.contains(&OS_CMD_EOT)
}

/// Read one chunk while letting cancellation interrupt an otherwise quiet pipe.
#[cfg(unix)]
fn read_cmd_chunk(
    merged: &mut std::io::PipeReader,
    chunk: &mut [u8],
    cancel: &dreamvm_resources::cancel::CancelToken,
) -> Result<Option<usize>, CmdReadEnd> {
    use rustix::event::{PollFd, PollFlags, Timespec, poll};
    use std::io::Read as _;

    const CANCEL_POLL: Timespec = Timespec {
        tv_sec: 0,
        tv_nsec: 20_000_000,
    };

    loop {
        if cancel.is_cancelled() {
            return Err(CmdReadEnd::Cancelled);
        }
        let ready = {
            let mut fds = [PollFd::new(
                &*merged,
                PollFlags::IN | PollFlags::HUP | PollFlags::ERR,
            )];
            match poll(&mut fds, Some(&CANCEL_POLL)) {
                Ok(0) => false,
                Ok(_) => true,
                Err(rustix::io::Errno::INTR) => false,
                Err(_) => return Err(CmdReadEnd::Failed),
            }
        };
        if !ready {
            continue;
        }
        if cancel.is_cancelled() {
            return Err(CmdReadEnd::Cancelled);
        }
        return match merged.read(chunk) {
            Ok(0) => Ok(None),
            Ok(count) => Ok(Some(count)),
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::Interrupted | std::io::ErrorKind::WouldBlock
                ) =>
            {
                continue;
            }
            Err(_) => Err(CmdReadEnd::Failed),
        };
    }
}

/// Read bytes already queued after a marker without waiting for pipe closure.
///
/// The status framing is one short shell write, but a fixed-size Rust read can
/// split that write immediately after the first marker. A zero-time poll lets
/// the reader recover the queued remainder without making a command-produced
/// marker wait for a quiet or inherited background pipe writer.
#[cfg(unix)]
fn read_available_cmd_chunk(
    merged: &mut std::io::PipeReader,
    chunk: &mut [u8],
    cancel: &dreamvm_resources::cancel::CancelToken,
) -> Result<Option<usize>, CmdReadEnd> {
    use rustix::event::{PollFd, PollFlags, Timespec, poll};
    use std::io::Read as _;

    if cancel.is_cancelled() {
        return Err(CmdReadEnd::Cancelled);
    }
    let mut fds = [PollFd::new(
        &*merged,
        PollFlags::IN | PollFlags::HUP | PollFlags::ERR,
    )];
    match poll(
        &mut fds,
        Some(&Timespec {
            tv_sec: 0,
            tv_nsec: 0,
        }),
    ) {
        Ok(0) => Ok(None),
        Ok(_) => match merged.read(chunk) {
            Ok(0) => Ok(None),
            Ok(count) => Ok(Some(count)),
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::Interrupted | std::io::ErrorKind::WouldBlock
                ) =>
            {
                Ok(None)
            }
            Err(_) => Err(CmdReadEnd::Failed),
        },
        Err(rustix::io::Errno::INTR) => Ok(None),
        Err(_) => Err(CmdReadEnd::Failed),
    }
}

#[cfg(not(unix))]
fn read_available_cmd_chunk(
    _merged: &mut std::io::PipeReader,
    _chunk: &mut [u8],
    cancel: &dreamvm_resources::cancel::CancelToken,
) -> Result<Option<usize>, CmdReadEnd> {
    if cancel.is_cancelled() {
        Err(CmdReadEnd::Cancelled)
    } else {
        Ok(None)
    }
}

/// Finish a status trailer if the pipe already holds its split remainder.
fn complete_cmd_status(
    merged: &mut std::io::PipeReader,
    first: &[u8],
    max_size: Option<usize>,
    cancel: &dreamvm_resources::cancel::CancelToken,
) -> Result<Vec<u8>, CmdReadEnd> {
    // OTP applies Max again with byte_size(Remain) as Size. Once a finite
    // remainder reaches Max, no marker can satisfy Size + Pos < Max and the
    // fallback binary:part has an empty or negative length. The public result
    // is therefore already badarg, and no more bytes need to be retained.
    if max_size.is_some_and(|max| first.len() >= max) {
        return Err(CmdReadEnd::BadStatus);
    }

    let mut trailer = first.to_vec();
    if trailer.contains(&OS_CMD_EOT) {
        return Ok(trailer);
    }

    let mut chunk = [0_u8; OS_CMD_READ_CHUNK];
    loop {
        let read_len = max_size
            .map(|max| max - trailer.len())
            .unwrap_or(chunk.len())
            .min(chunk.len());
        match read_available_cmd_chunk(merged, &mut chunk[..read_len], cancel)? {
            Some(count) => {
                let closed = consume_cmd_status_chunk(&chunk[..count], &mut trailer);
                if max_size.is_some_and(|max| trailer.len() >= max) {
                    return Err(CmdReadEnd::BadStatus);
                }
                if closed {
                    return Ok(trailer);
                }
            }
            None => return Ok(trailer),
        }
    }
}

/// Portable fallback for hosts without descriptor polling.
#[cfg(not(unix))]
fn read_cmd_chunk(
    merged: &mut std::io::PipeReader,
    chunk: &mut [u8],
    cancel: &dreamvm_resources::cancel::CancelToken,
) -> Result<Option<usize>, CmdReadEnd> {
    use std::io::Read as _;

    if cancel.is_cancelled() {
        return Err(CmdReadEnd::Cancelled);
    }
    loop {
        match merged.read(chunk) {
            Ok(0) => return Ok(None),
            Ok(count) => return Ok(Some(count)),
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
            Err(_) => return Err(CmdReadEnd::Failed),
        }
    }
}

/// Read merged output until OTP's marker, byte cap, stream end, or cancellation.
fn read_cmd_output(
    merged: &mut std::io::PipeReader,
    max_size: Option<usize>,
    exception_on_failure: bool,
    cancel: &dreamvm_resources::cancel::CancelToken,
) -> (Vec<u8>, CmdReadEnd) {
    let mut collected = Vec::new();
    let mut chunk = [0_u8; OS_CMD_READ_CHUNK];
    let cap = max_size.unwrap_or(usize::MAX);
    loop {
        match read_cmd_chunk(merged, &mut chunk, cancel) {
            Ok(Some(count)) => {
                if let Some(end) = consume_cmd_chunk(&chunk[..count], &mut collected, cap) {
                    let end = match end {
                        CmdReadEnd::Marker(first) if exception_on_failure => {
                            match complete_cmd_status(merged, &first, max_size, cancel) {
                                Ok(status) => CmdReadEnd::Marker(status),
                                Err(end) => end,
                            }
                        }
                        end => end,
                    };
                    return (collected, end);
                }
            }
            Ok(None) => return (collected, CmdReadEnd::EndOfStream),
            Err(end) => return (collected, end),
        }
    }
}

/// Apply OTP's second `eot/4` pass to the status remainder.
fn framed_cmd_status(mut trailer: Vec<u8>, max_size: Option<usize>) -> Option<Vec<u8>> {
    let marker = trailer.iter().position(|byte| *byte == OS_CMD_EOT);
    let take = if let Some(marker) = marker
        && max_size.is_none_or(|max| trailer.len().saturating_add(marker) < max)
    {
        marker
    } else if max_size.is_none_or(|max| trailer.len().saturating_mul(2) < max) {
        return Some(b"0".to_vec());
    } else {
        max_size?.checked_sub(trailer.len())?
    };
    trailer.truncate(take);
    Some(trailer)
}

/// Reap detached command shells without retaining a blocking-pool worker.
fn command_reaper() -> Option<&'static std::sync::mpsc::Sender<std::process::Child>> {
    static REAPER: OnceLock<Option<std::sync::mpsc::Sender<std::process::Child>>> = OnceLock::new();
    REAPER
        .get_or_init(|| {
            let (sender, receiver) = std::sync::mpsc::channel();
            let thread = std::thread::Builder::new()
                .name("dreamvm-os-cmd-reaper".to_owned())
                .spawn(move || {
                    let mut children: Vec<std::process::Child> = Vec::new();
                    loop {
                        match receiver.recv_timeout(std::time::Duration::from_millis(20)) {
                            Ok(child) => children.push(child),
                            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
                        }
                        while let Ok(child) = receiver.try_recv() {
                            children.push(child);
                        }
                        children.retain_mut(|child| match child.try_wait() {
                            Ok(None) => true,
                            Ok(Some(_)) | Err(_) => false,
                        });
                    }
                    for mut child in children {
                        let _ = child.wait();
                    }
                });
            match thread {
                Ok(_) => Some(sender),
                Err(error) => {
                    tracing::warn!(
                        target: "dreamvm_bif_erlang::os_cmd",
                        ?error,
                        "could not start the os:cmd child reaper"
                    );
                    None
                }
            }
        })
        .as_ref()
}

/// Transfer a live shell to the shared nonblocking reaper.
fn reap_cmd_later(child: std::process::Child) {
    transfer_cmd_child(child, command_reaper(), spawn_fallback_cmd_reaper);
}

/// Transfer a child to the shared reaper, with an injectable failure path.
fn transfer_cmd_child(
    mut child: std::process::Child,
    reaper: Option<&std::sync::mpsc::Sender<std::process::Child>>,
    fallback: impl FnOnce(std::process::Child),
) {
    if let Some(reaper) = reaper {
        match reaper.send(child) {
            Ok(()) => return,
            Err(error) => child = error.0,
        }
    }
    fallback(child);
}

/// Start a detached waiter without retaining the caller's blocking worker.
fn spawn_cmd_waiter(
    mut child: std::process::Child,
) -> std::io::Result<std::thread::JoinHandle<()>> {
    std::thread::Builder::new()
        .name("dreamvm-os-cmd-reaper-fallback".to_owned())
        .spawn(move || {
            let _ = child.wait();
        })
}

/// Fall back to a dedicated waiter when the shared reaper is unavailable.
fn spawn_fallback_cmd_reaper(child: std::process::Child) {
    let child_id = child.id();
    if let Err(error) = spawn_cmd_waiter(child) {
        // Thread creation failure must not make the trap worker wait for the
        // command. Dropping Child leaves the OS process running; on Unix it can
        // remain unreaped until the VM exits, so report the degraded cleanup.
        tracing::warn!(
            target: "dreamvm_bif_erlang::os_cmd",
            ?error,
            child_id,
            "could not start a fallback os:cmd child reaper"
        );
    }
}

#[cfg(test)]
mod os_cmd_tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn status_trailer_can_cross_read_chunks() {
        use std::io::Write as _;

        let mut output = Vec::new();
        let end = consume_cmd_chunk(b"abc\x04", &mut output, usize::MAX)
            .expect("the first marker ends command output");
        assert_eq!(output, b"abc");
        assert_eq!(end, CmdReadEnd::Marker(Vec::new()));

        let (mut reader, mut writer) = std::io::pipe().expect("create split-status pipe");
        writer
            .write_all(b"7\x04\n")
            .expect("queue trailer after first marker chunk");
        drop(writer);
        let CmdReadEnd::Marker(first) = end else {
            unreachable!("the first chunk ended at the marker")
        };
        let trailer = complete_cmd_status(
            &mut reader,
            &first,
            None,
            &dreamvm_resources::cancel::CancelToken::never(),
        )
        .expect("consume the queued split trailer");
        assert_eq!(trailer, b"7\x04\n");
        assert_eq!(framed_cmd_status(trailer, None), Some(b"7".to_vec()));
    }

    #[cfg(unix)]
    #[test]
    fn finite_status_trailer_stops_at_the_output_bound() {
        use std::io::Write as _;

        let (mut reader, mut writer) = std::io::pipe().expect("create unterminated-status pipe");
        writer
            .write_all(&[b'7'; 64])
            .expect("queue an unterminated status trailer");
        let end = complete_cmd_status(
            &mut reader,
            &[],
            Some(32),
            &dreamvm_resources::cancel::CancelToken::never(),
        )
        .expect_err("the finite output bound makes the status invalid");
        assert_eq!(end, CmdReadEnd::BadStatus);
    }

    #[cfg(unix)]
    #[test]
    fn infinite_status_trailer_has_no_artificial_byte_cap() {
        use std::io::Write as _;

        let (mut reader, mut writer) = std::io::pipe().expect("create unbounded-status pipe");
        writer
            .write_all(&[b'7'; 64])
            .expect("queue an unterminated status trailer");
        let status = complete_cmd_status(
            &mut reader,
            &[],
            None,
            &dreamvm_resources::cancel::CancelToken::never(),
        )
        .expect("retain all currently available unbounded status bytes");
        assert_eq!(status, vec![b'7'; 64]);
    }

    #[test]
    fn status_remainder_reuses_the_output_cap() {
        let trailer = b"123\x04\n".to_vec();
        for cap in 0..=5 {
            assert_eq!(
                framed_cmd_status(trailer.clone(), Some(cap))
                    .and_then(|bytes| parse_cmd_exit_status(&bytes)),
                None,
                "cap {cap} must reproduce OTP's public badarg"
            );
        }
        assert_eq!(
            framed_cmd_status(trailer.clone(), Some(6))
                .and_then(|bytes| parse_cmd_exit_status(&bytes)),
            Some(num_bigint::BigInt::from(1_u8))
        );
        assert_eq!(
            framed_cmd_status(trailer.clone(), Some(7))
                .and_then(|bytes| parse_cmd_exit_status(&bytes)),
            Some(num_bigint::BigInt::from(12_u8))
        );
        assert_eq!(
            framed_cmd_status(trailer.clone(), Some(8))
                .and_then(|bytes| parse_cmd_exit_status(&bytes)),
            Some(num_bigint::BigInt::from(123_u8))
        );
        assert_eq!(
            framed_cmd_status(trailer.clone(), Some(9))
                .and_then(|bytes| parse_cmd_exit_status(&bytes)),
            Some(num_bigint::BigInt::from(123_u8))
        );
        assert_eq!(
            framed_cmd_status(trailer, None).and_then(|bytes| parse_cmd_exit_status(&bytes)),
            Some(num_bigint::BigInt::from(123_u8))
        );
        assert_eq!(
            framed_cmd_status(b"123".to_vec(), Some(7))
                .and_then(|bytes| parse_cmd_exit_status(&bytes)),
            Some(num_bigint::BigInt::from(0_u8))
        );
    }

    #[test]
    fn status_remainder_preserves_an_arbitrary_precision_decimal() {
        let digits = b"999999999999999999999999999999";
        let mut trailer = digits.to_vec();
        trailer.extend_from_slice(b"\x04\n");
        let bytes = framed_cmd_status(trailer, Some(100)).expect("extract framed decimal");
        assert_eq!(bytes, digits);
        assert_eq!(
            parse_cmd_exit_status(&bytes),
            Some(
                "999999999999999999999999999999"
                    .parse::<num_bigint::BigInt>()
                    .expect("valid arbitrary-precision decimal")
            )
        );
    }

    #[test]
    fn framed_status_accepts_only_binary_to_integer_syntax() {
        let parse = |bytes: &[u8]| parse_cmd_exit_status(bytes).map(|status| status.to_string());
        assert_eq!(parse(b"7"), Some("7".to_owned()));
        assert_eq!(parse(b"+5"), Some("5".to_owned()));
        assert_eq!(parse(b"-5"), Some("-5".to_owned()));
        assert_eq!(parse(b"007"), Some("7".to_owned()));
        for rejected in [
            &b""[..],
            b"+",
            b"-",
            b"1_0",
            b" 5",
            b"5 ",
            b"0x10",
            b"1.0",
            b"\xc2\xb2",
        ] {
            assert_eq!(
                parse(rejected),
                None,
                "{rejected:?} is badarg for binary_to_integer/1"
            );
        }
    }

    #[test]
    fn cap_wins_when_marker_is_exactly_at_the_bound() {
        let mut output = Vec::new();
        let end = consume_cmd_chunk(b"abc\x047\x04", &mut output, 3)
            .expect("the cap ends command output");
        assert_eq!(output, b"abc");
        assert_eq!(end, CmdReadEnd::Cap);
    }

    #[cfg(unix)]
    #[test]
    fn disconnected_shared_reaper_uses_the_injected_fallback() {
        let child = std::process::Command::new(os_cmd_shell())
            .args(["-c", "exit 0"])
            .spawn()
            .expect("spawn short-lived child");
        let (sender, receiver) = std::sync::mpsc::channel();
        drop(receiver);
        let (fallback_sender, fallback_receiver) = std::sync::mpsc::channel();

        transfer_cmd_child(child, Some(&sender), move |child| {
            fallback_sender.send(child).expect("capture fallback child");
        });

        let mut child = fallback_receiver
            .recv_timeout(std::time::Duration::from_secs(1))
            .expect("disconnected reaper must return child ownership");
        child.wait().expect("reap injected fallback child");
    }

    #[cfg(unix)]
    #[test]
    fn fallback_reaper_does_not_wait_on_the_calling_thread() {
        let child = std::process::Command::new(os_cmd_shell())
            .args(["-c", "sleep 1"])
            .spawn()
            .expect("spawn quiet child");
        let started = std::time::Instant::now();
        let waiter = spawn_cmd_waiter(child).expect("spawn fallback waiter");
        assert!(
            started.elapsed() < std::time::Duration::from_millis(500),
            "fallback setup retained the calling worker until child exit"
        );
        waiter.join().expect("fallback waiter remains healthy");
    }
}

/// Run the shell command on a blocking worker and return plain Rust data.
fn run_cmd_blocking(
    script: &str,
    environment: &[(std::ffi::OsString, std::ffi::OsString)],
    max_size: Option<usize>,
    exception_on_failure: bool,
    cancel: &dreamvm_resources::cancel::CancelToken,
) -> CmdRun {
    // The child inherits the VM-owned environment snapshot captured on the
    // scheduler thread before this worker begins.
    let mut command = std::process::Command::new(os_cmd_shell());
    command
        .arg("-c")
        .arg(script)
        .stdin(std::process::Stdio::null())
        .env_clear();
    for (key, value) in environment {
        command.env(key, value);
    }

    // Both standard streams write into one pipe, matching OTP's
    // `stderr_to_stdout` ordering and giving the framed reader one stop point.
    let Ok((mut merged, writer)) = std::io::pipe() else {
        return CmdRun::Badarg;
    };
    let Ok(stderr_writer) = writer.try_clone() else {
        return CmdRun::Badarg;
    };
    command
        .stdout(std::process::Stdio::from(writer))
        .stderr(std::process::Stdio::from(stderr_writer));
    let Ok(mut child) = command.spawn() else {
        return CmdRun::Badarg;
    };
    drop(command);

    let (bytes, end) = read_cmd_output(&mut merged, max_size, exception_on_failure, cancel);
    drop(merged);
    let exit_status = match end {
        CmdReadEnd::Marker(trailer) => {
            reap_cmd_later(child);
            if exception_on_failure {
                let Some(exit_status) = framed_cmd_status(trailer, max_size) else {
                    return CmdRun::Badarg;
                };
                exit_status
            } else {
                b"0".to_vec()
            }
        }
        CmdReadEnd::Cap => {
            reap_cmd_later(child);
            if exception_on_failure {
                let Some(exit_status) = framed_cmd_status(Vec::new(), max_size) else {
                    return CmdRun::Badarg;
                };
                exit_status
            } else {
                b"0".to_vec()
            }
        }
        CmdReadEnd::BadStatus => {
            reap_cmd_later(child);
            return CmdRun::Badarg;
        }
        CmdReadEnd::Cancelled => {
            reap_cmd_later(child);
            return CmdRun::Cancelled;
        }
        CmdReadEnd::Failed => {
            reap_cmd_later(child);
            b"0".to_vec()
        }
        CmdReadEnd::EndOfStream => child
            .wait()
            .ok()
            .map_or(0, exit_status_code)
            .to_string()
            .into_bytes(),
    };
    CmdRun::Ran { bytes, exit_status }
}

fn exit_status_code(status: std::process::ExitStatus) -> i64 {
    status.code().map_or_else(
        || {
            #[cfg(unix)]
            {
                use std::os::unix::process::ExitStatusExt;
                status.signal().map_or(0, |signal| i64::from(128 + signal))
            }
            #[cfg(not(unix))]
            {
                0
            }
        },
        i64::from,
    )
}

/// Parse OTP's framed decimal without narrowing the Erlang integer domain.
///
/// OTP decodes the frame with `binary_to_integer/1`: an optional sign followed
/// by ASCII digits only. `num-bigint` also tolerates `_` separators, so the
/// syntax is checked here before delegating the arbitrary-precision parse.
fn parse_cmd_exit_status(bytes: &[u8]) -> Option<num_bigint::BigInt> {
    let digits = bytes
        .strip_prefix(b"+")
        .or_else(|| bytes.strip_prefix(b"-"))
        .unwrap_or(bytes);
    if digits.is_empty() || !digits.iter().all(u8::is_ascii_digit) {
        return None;
    }
    num_bigint::BigInt::parse_bytes(bytes, 10)
}

/// Build the command result while the resuming process's term region is active.
fn build_cmd_result(run: CmdRun, exception_on_failure: bool) -> Result<Term, Exception> {
    let CmdRun::Ran { bytes, exit_status } = run else {
        return Err(Exception::badarg_no_interner());
    };

    let exit_status = if exception_on_failure {
        Some(parse_cmd_exit_status(&exit_status).ok_or_else(Exception::badarg_no_interner)?)
    } else {
        None
    };

    let chars: Vec<char> = match std::str::from_utf8(&bytes) {
        Ok(text) => text.chars().collect(),
        Err(_) => bytes.iter().map(|byte| *byte as char).collect(),
    };
    let mut result = Term::nil();
    for character in chars.iter().rev() {
        result = Term::cons(Term::int(*character as i64), result);
    }

    if let Some(exit_status) = exit_status
        && exit_status != num_bigint::BigInt::from(0_u8)
    {
        return Err(Exception::error(Term::tuple(vec![
            Term::atom(
                erly_symbols::Atom::from_utf8(b"command_failed")
                    .expect("command_failed atom is valid ASCII"),
            ),
            result,
            Term::bigint_or_int(exit_status),
        ])));
    }
    Ok(result)
}

/// A worker that ends without publishing a result is the same host-level
/// failure as a shell that could not be spawned: `badarg`, never a silent `[]`.
fn cmd_worker_died() -> Result<Term, Exception> {
    Err(Exception::badarg_no_interner())
}

#[cfg(feature = "term-heap-kernel-migration")]
struct CmdResumeRecipe {
    run: CmdRun,
    exception_on_failure: bool,
}

#[cfg(feature = "term-heap-kernel-migration")]
fn build_cmd_charlist<'build>(
    builder: &mut dreamvm_term::TermBuilder<'build>,
    bytes: &[u8],
) -> Result<dreamvm_term::BuiltTerm<'build>, dreamvm_term::RegionSetTermBuildRejection> {
    let mut result = builder.nil()?;
    if let Ok(text) = std::str::from_utf8(bytes) {
        for character in text.chars().rev() {
            let character = builder.small(i64::from(u32::from(character)))?;
            result = builder.cons(character, result)?;
        }
    } else {
        for byte in bytes.iter().rev() {
            let byte = builder.small(i64::from(*byte))?;
            result = builder.cons(byte, result)?;
        }
    }
    Ok(result)
}

#[cfg(feature = "term-heap-kernel-migration")]
fn raise_cmd_badarg(context: &mut ResumeContext<'_>) -> Result<ResumeDisposition, ResumeFailure> {
    context.raise_term(Class::Error, |builder, roots| {
        debug_assert!(roots.is_empty());
        let badarg = builder.atom(erly_symbols::Atom::known("badarg"))?;
        builder.select_result(badarg)
    })
}

#[cfg(feature = "term-heap-kernel-migration")]
impl ResumeRecipe for CmdResumeRecipe {
    fn resume(
        self: Box<Self>,
        context: &mut ResumeContext<'_>,
    ) -> Result<ResumeDisposition, ResumeFailure> {
        let CmdRun::Ran { bytes, exit_status } = self.run else {
            return raise_cmd_badarg(context);
        };
        let exit_status = if self.exception_on_failure {
            let Some(status) = parse_cmd_exit_status(&exit_status) else {
                return raise_cmd_badarg(context);
            };
            Some(status)
        } else {
            None
        };

        if let Some(exit_status) = exit_status
            && exit_status != num_bigint::BigInt::from(0_u8)
        {
            return context.raise_term(Class::Error, move |builder, roots| {
                debug_assert!(roots.is_empty());
                let tag = builder.atom(erly_symbols::Atom::known("command_failed"))?;
                let output = build_cmd_charlist(builder, &bytes)?;
                let status = builder.bigint(exit_status)?;
                let reason = builder.tuple(&[tag, output, status])?;
                builder.select_result(reason)
            });
        }

        context.return_term(move |builder, roots| {
            debug_assert!(roots.is_empty());
            let output = build_cmd_charlist(builder, &bytes)?;
            builder.select_result(output)
        })
    }
}

/// Run the shell command without blocking its BEAM scheduler.
///
/// OTP source: `lib/kernel/src/os.erl` `do_cmd/2` + `mk_cmd/3`. On Unix,
/// OTP runs `/bin/sh -s unix:cmd` with the wrapped command piped to stdin;
/// DREAM runs the same `/bin/sh` with the OTP command wrapping via `-c`, which
/// keeps stdout and stderr on one pipe, and stops reading at the marker or
/// byte cap. The blocking child and pipe read run behind a cancellable
/// [`NativeOutcome::Trap`]. Argument and option validation remain on the caller
/// before this handoff.
fn run_cmd(cmd_str: &str, opts: &CmdOpts) -> Result<NativeOutcome, Exception> {
    let script = wrap_cmd(cmd_str, opts.exception_on_failure);
    let environment = current_environment().snapshot();
    let max_size = opts.max_size;
    let exception_on_failure = opts.exception_on_failure;
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    {
        dreamvm_resources::native_trap::trap_blocking_with(
            move |cancel| {
                run_cmd_blocking(
                    &script,
                    &environment,
                    max_size,
                    exception_on_failure,
                    &cancel,
                )
            },
            move |run| build_cmd_result(run, exception_on_failure),
            cmd_worker_died,
        )
    }
    #[cfg(feature = "term-heap-kernel-migration")]
    {
        dreamvm_resources::native_trap::trap_blocking_resume_with(
            move |cancel| {
                run_cmd_blocking(
                    &script,
                    &environment,
                    max_size,
                    exception_on_failure,
                    &cancel,
                )
            },
            move |run| build_cmd_result(run, exception_on_failure),
            move |run| {
                Box::new(CmdResumeRecipe {
                    run,
                    exception_on_failure,
                })
            },
            move || {
                Box::new(CmdResumeRecipe {
                    run: CmdRun::Badarg,
                    exception_on_failure,
                })
            },
        )
    }
}

/// `os:cmd/1` -- execute `Cmd` in a shell, return output as a charlist.
///
/// `Cmd` is an atom or `io_lib:chars()`, which is a *deep* list: nested
/// segments such as `["tmux ", "-V"]` are flattened, and `[]` may appear
/// anywhere. A binary is **not** a command (`io_lib:chars()` has no binary
/// alternative), so `os:cmd(<<"echo hi">>)` raises `badarg`. Trailing zero
/// codepoints are stripped; a zero followed by a non-zero is `badarg`.
/// Stdout and stderr
/// are merged. The return value is always a charlist (proper list of Unicode
/// codepoints), matching OTP's `do_cmd/2` output.
///
/// The caller traps while the command runs. Other processes on its scheduler
/// keep running, and killing the caller closes the output pipe promptly without
/// killing the command. A shared reaper collects the shell after its natural
/// exit without retaining a blocking-pool worker.
///
/// OTP source: `lib/kernel/src/os.erl:521-529` (`cmd/1` + `do_cmd/2`);
/// `erts/emulator/beam/erl_process.c` provides the underlying port
/// infrastructure. DREAM implements the same surface via `std::process::Command`.
#[dreamvm_bif_macro::bif(module = "os", name = "cmd", arity = 1, cost = 10)]
pub fn bif_os_cmd_1(cmd: Term) -> Result<NativeOutcome, Exception> {
    let cmd_str = term_to_cmd_string(&cmd)?;
    let opts = CmdOpts {
        max_size: None,
        exception_on_failure: false,
    };
    run_cmd(&cmd_str, &opts)
}

/// `os:cmd/2` -- execute `Cmd` with an options map. The return value is always
/// a charlist, matching OTP (there is no `return => binary` option).
///
/// Accepted options (OTP `os_command_opts/0`):
/// - `max_size => infinity | non_neg_integer()` -- cap output length in bytes.
/// - `exception_on_failure => boolean()` (OTP 28+) -- when `true`, a non-zero
///   exit raises `error({command_failed, Result, ExitStatus})`.
///   OTP applies `max_size` again while decoding this status frame, so a bound
///   too small for the frame raises `badarg` before `command_failed`. The
///   decoded status is an arbitrary-precision Erlang integer. With
///   `max_size => infinity`, neither output nor status remainder has a byte
///   ceiling; callers running untrusted commands should select a finite bound.
///
/// Unknown keys are ignored (OTP's `get_option/3` matches any map); only a
/// non-map `Options` raises `badarg`.
///
/// OTP source: `lib/kernel/src/os.erl:582-597` (`cmd/2`); OTP 20.2.3+.
#[dreamvm_bif_macro::bif(module = "os", name = "cmd", arity = 2, cost = 10)]
pub fn bif_os_cmd_2(cmd: Term, opts_term: Term) -> Result<NativeOutcome, Exception> {
    // Options FIRST: `do_cmd/2` reads `get_option/3` twice before it reaches
    // `validate(Cmd)`, so a call wrong in both arguments is a `badopt` about
    // argument 2, never a charlist complaint about argument 1.
    let opts = parse_cmd_opts(&opts_term)?;
    let cmd_str = term_to_cmd_string(&cmd)?;
    run_cmd(&cmd_str, &opts)
}

// ---------------------------------------------------------------------------
// os:type/0 -- OS family + name tuple
// ---------------------------------------------------------------------------

/// `os:type/0` -- return `{Osfamily, Osname}` identifying the host OS.
///
/// On Unix systems, `Osfamily` is the atom `unix` and `Osname` is the OS name
/// atom (e.g. `linux`, `darwin`, `freebsd`). On Windows, the result is
/// `{win32, nt}`.
///
/// DREAM runs on Linux and macOS today; the Windows arm is included for
/// completeness.
///
/// OTP source: `lib/kernel/src/os.erl:383-384` (`type/0`): this delegates to
/// `erlang:system_info(os_type)` which is a NIF backed by
/// `erts/emulator/beam/erl_bif_info.c::os_type_1` using compile-time
/// platform macros. DREAM uses `std::env::consts::OS` for the same detection.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "os", name = "type", arity = 0, cost = 1)]
pub fn bif_os_type_0() -> Result<Term, Exception> {
    let (family, name): (&str, &str) = match std::env::consts::OS {
        "linux" => ("unix", "linux"),
        "macos" => ("unix", "darwin"),
        "freebsd" => ("unix", "freebsd"),
        "openbsd" => ("unix", "openbsd"),
        "netbsd" => ("unix", "netbsd"),
        "solaris" => ("unix", "sunos"),
        "windows" => ("win32", "nt"),
        other => ("unix", other), // best-effort for unknown Unix variants
    };
    let family_atom = Term::atom(
        erly_symbols::Atom::from_utf8(family.as_bytes()).expect("os family atom is valid ASCII"),
    );
    let name_atom = Term::atom(
        erly_symbols::Atom::from_utf8(name.as_bytes()).expect("os name atom is valid ASCII"),
    );
    Ok(Term::tuple(vec![family_atom, name_atom]))
}

/// Selected `os:type/0` builds the host classification in the caller's
/// destination. OTP's `os.erl` body delegates to `system_info(os_type)`; the
/// selected runtime serves this existing BIF row directly until that general
/// system-info query is a selected lexical provider.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "os", name = "type", arity = 0, cost = 1)]
pub fn bif_os_type_0_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let (family, name) = match std::env::consts::OS {
        "linux" => ("unix", "linux"),
        "macos" => ("unix", "darwin"),
        "freebsd" => ("unix", "freebsd"),
        "openbsd" => ("unix", "openbsd"),
        "netbsd" => ("unix", "netbsd"),
        "solaris" => ("unix", "sunos"),
        "windows" => ("win32", "nt"),
        other => ("unix", other),
    };
    let family =
        erly_symbols::Atom::from_utf8(family.as_bytes()).expect("OS family name is a valid atom");
    let name =
        erly_symbols::Atom::from_utf8(name.as_bytes()).expect("host OS name is a valid atom");
    match call.return_built(args, &[], move |builder| {
        let family = builder.atom(family)?;
        let name = builder.atom(name)?;
        let tuple = builder.tuple(&[family, name])?;
        builder.select(tuple)
    }) {
        Ok(outcome) => outcome,
        Err(rejection) => {
            selected_os_result_exception(call, crate::arith::selected_install_exception(rejection))
        }
    }
}

// ---------------------------------------------------------------------------
// os:version/0 -- host OS kernel version {Major, Minor, Release}
// ---------------------------------------------------------------------------

/// `os:version/0` -- the host OS version as `{Major, Minor, Release}`.
///
/// OTP defines `os:version/0` as `erlang:system_info(os_version)`
/// (`lib/kernel/src/os.erl::version/0`), which on unix parses the three
/// leading numbers of `uname`'s release string. DREAM intercepts the whole
/// `os` module natively, so this BIF returns the same triple the
/// `system_info(os_version)` key does, sharing [`crate::os_info`].
///
/// OTP source: `lib/kernel/src/os.erl::version/0`;
/// `erts/emulator/sys/unix/sys.c::os_version`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "os", name = "version", arity = 0, cost = 1)]
pub fn bif_os_version_0() -> Result<Term, Exception> {
    let (major, minor, release) = crate::os_info::os_version_triple();
    Ok(Term::tuple(vec![
        Term::int(major),
        Term::int(minor),
        Term::int(release),
    ]))
}

/// Selected `os:version/0` uses the same host version source as the previous
/// callback and installs the triple in the caller's destination.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "os", name = "version", arity = 0, cost = 1)]
pub fn bif_os_version_0_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let (major, minor, release) = crate::os_info::os_version_triple();
    match call.return_built(args, &[], move |builder| {
        let major = builder.small(major)?;
        let minor = builder.small(minor)?;
        let release = builder.small(release)?;
        let tuple = builder.tuple(&[major, minor, release])?;
        builder.select(tuple)
    }) {
        Ok(outcome) => outcome,
        Err(rejection) => {
            selected_os_result_exception(call, crate::arith::selected_install_exception(rejection))
        }
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_os_result_exception<'call>(
    call: &mut NativeCall<'call>,
    exception: ExceptionSpec,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    call.raise(exception)
        .expect("a rejected OS result leaves the exception terminal available")
}

// ---------------------------------------------------------------------------
// os:timestamp/0 -- wall-clock {MegaSecs, Secs, MicroSecs}
// ---------------------------------------------------------------------------

/// `os:timestamp/0` -- current wall-clock as `{MegaSecs, Secs, MicroSecs}`.
///
/// `os:timestamp/0` is defined in OTP as a NIF stub
/// (`lib/kernel/src/os.erl:284`: `timestamp() -> erlang:nif_error(undef).`)
/// backed by the same POSIX `clock_gettime` path as `erlang:timestamp/0`.
/// OTP docs: "equivalent to `erlang:timestamp/0`; the return value is the
/// same type and has the same resolution."
///
/// DREAM has no NIF runtime; calling `os.beam`'s stub would crash with
/// `error:undef`. This native BIF intercepts the call and returns the same
/// `{MegaSecs, Secs, MicroSecs}` triple `erlang:timestamp/0` produces.
///
/// OTP source: `lib/kernel/src/os.erl:281-284` (spec + NIF stub).
/// Same shape: `erlang:timestamp/0` in `erts/preloaded/src/erlang.erl`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "os", name = "timestamp", arity = 0, cost = 2)]
pub fn bif_os_timestamp_0() -> Result<Term, Exception> {
    let us = crate::time_calendar::os_system_time_us();
    let (mega, secs, micros) = crate::time_calendar::us_to_triple(us);
    Ok(Term::tuple(vec![
        Term::int(mega),
        Term::int(secs),
        Term::int(micros),
    ]))
}

/// Selected `os:timestamp/0` reads the same VM clock and builds OTP's
/// `{MegaSecs, Secs, MicroSecs}` value in the caller's destination.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "os", name = "timestamp", arity = 0, cost = 2)]
pub fn bif_os_timestamp_0_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let us = crate::time_calendar::os_system_time_us();
    let (mega, secs, micros) = crate::time_calendar::us_to_triple(us);
    match call.return_built(args, &[], move |builder| {
        let mega = builder.small(mega)?;
        let secs = builder.small(secs)?;
        let micros = builder.small(micros)?;
        let tuple = builder.tuple(&[mega, secs, micros])?;
        builder.select(tuple)
    }) {
        Ok(outcome) => outcome,
        Err(rejection) => {
            selected_os_result_exception(call, crate::arith::selected_install_exception(rejection))
        }
    }
}

// ---------------------------------------------------------------------------
// os:getpid/0 -- OS process identifier as a charlist
// ---------------------------------------------------------------------------

/// `os:getpid/0` -- return the OS PID of the Erlang emulator process as a
/// charlist (e.g. `"12345"`).
///
/// OTP returns a string (charlist), not an integer. This matches OTP's
/// `getpid/0` spec: `Value :: string()`.
///
/// OTP source: `lib/kernel/src/os.erl:153-155` (`getpid/0`): NIF stub backed
/// by `erts/emulator/beam/erl_bif_info.c::os_getpid_0`, which calls
/// `getpid(2)` on Unix or `GetCurrentProcessId()` on Windows and formats the
/// result as a decimal string.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "os", name = "getpid", arity = 0, cost = 1)]
pub fn bif_os_getpid_0() -> Result<Term, Exception> {
    let pid = std::process::id();
    let pid_str = pid.to_string();
    Ok(string_to_charlist(&pid_str))
}

/// Selected `os:getpid/0` builds the decimal process ID as a charlist. Each
/// digit comes from the fixed-width OS PID, so no detached term or host string
/// is needed.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "os", name = "getpid", arity = 0, cost = 1)]
pub fn bif_os_getpid_0_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let pid = std::process::id();
    match call.return_built(args, &[], move |builder| {
        let mut digits = pid;
        let mut list = builder.nil()?;
        loop {
            let digit = builder.small(i64::from(b'0') + i64::from(digits % 10))?;
            list = builder.cons(digit, list)?;
            digits /= 10;
            if digits == 0 {
                break;
            }
        }
        builder.select(list)
    }) {
        Ok(outcome) => outcome,
        Err(rejection) => {
            selected_os_result_exception(call, crate::arith::selected_install_exception(rejection))
        }
    }
}

// ---------------------------------------------------------------------------
// os:set_signal/2 -- register an OS signal handler
// ---------------------------------------------------------------------------

/// `os:set_signal(Signal, Handler)` -- configure how the VM handles an OS signal.
///
/// `Signal` is one of:
/// `sighup | sigquit | sigabrt | sigalrm | sigterm | sigusr1 | sigusr2 |
///  sigchld | sigstop | sigtstp | sigcont | sigwinch | siginfo`.
///
/// `Handler` is one of:
/// - `ignore`  -- suppress delivery (no message sent).
/// - `default` -- restore the OS default handler.
/// - `handle`  -- wire a watcher task that delivers `{notify, Signal}` to
///               the `erl_signal_server` named process via [`dreamvm_resources::os_signal_inbox`].
///
/// Returns `ok` on success; raises `badarg` if `Signal` or `Handler` is not a
/// recognised atom.
///
/// # BEAM-compat
///
/// OTP's BIF (`erts/emulator/beam/erl_bif_os.c::os_set_signal_2`) calls
/// `erts_set_signal(signal, type)` (`erts/emulator/sys/unix/sys.c`), which
/// for `handle` installs `generic_signal_handler`. When the OS signal fires,
/// `signal_notify_requested` sends `{notify, SignalAtom}` to the
/// `erl_signal_server` process. DREAM replicates that message shape via
/// a persistent tokio watcher task feeding [`dreamvm_resources::os_signal_inbox`].
///
/// `prim_tty_sighandler:init/1` calls `os:set_signal(sigcont, handle)` and
/// `os:set_signal(sigwinch, handle)` to receive resize / continue notifications.
///
/// OTP source: `erts/emulator/beam/erl_bif_os.c::os_set_signal_2`;
/// `erts/emulator/sys/unix/sys.c::erts_set_signal` + `signal_notify_requested`.
///
/// # Signal watcher lifetime
///
/// For `handle`, the VM owns one watcher task for the signal. Tokio's Unix
/// signal registry broadcasts a process occurrence to every registered stream,
/// so independent VMs each receive the event in their own inbox.
#[cfg(unix)]
#[dreamvm_bif_macro::bif(module = "os", name = "set_signal", arity = 2, cost = 5)]
pub fn bif_os_set_signal_2(signal: Term, handler: Term) -> Result<Term, Exception> {
    // The handling option is checked FIRST, and its failure carries `badopt`.
    // See [`is_signal_handling_option`] and [`os_badopt`].
    if !is_signal_handling_option(&handler) {
        return Err(os_badopt());
    }
    // Validate and extract the signal name atom.
    let sig_name = match signal.view() {
        ReprView::Atom(idx) => {
            let name = idx.atom().as_str();
            // OTP validates against a fixed list; DREAM does the same.
            // OTP source: `erts/emulator/sys/unix/sys.c::signalterm_to_signum`.
            match name {
                "sighup" | "sigquit" | "sigabrt" | "sigalrm" | "sigterm" | "sigusr1"
                | "sigusr2" | "sigchld" | "sigstop" | "sigtstp" | "sigcont" | "sigwinch"
                | "siginfo" => name.to_string(),
                _ => return Err(Exception::badarg_no_interner()),
            }
        }
        _ => return Err(Exception::badarg_no_interner()),
    };

    // Validate the handler atom.
    let handler_name = match handler.view() {
        ReprView::Atom(idx) => {
            let name = idx.atom().as_str();
            match name {
                "ignore" | "default" | "handle" => name.to_string(),
                _ => return Err(Exception::badarg_no_interner()),
            }
        }
        _ => return Err(Exception::badarg_no_interner()),
    };

    let vm = crate::vm_registries::current_or_fallback();
    let inbox = Arc::clone(&vm.os_signal_inbox);
    if handler_name == "handle" {
        inbox.set_server_delivery(&sig_name, true);
        vm.os_signal_watchers.arm(&sig_name, inbox);
    } else {
        inbox.set_server_delivery(&sig_name, false);
        if !inbox.has_native_subscribers(&sig_name) {
            vm.os_signal_watchers.disarm(&sig_name);
        }
    }
    // OTP changes the process disposition here. Multiple in-process VMs cannot
    // do that independently, so DREAM changes this VM's watcher and
    // BEAM delivery mode without disturbing another VM. The process watcher may
    // remain installed while another VM or native subscriber still needs it.

    Ok(atom_ok())
}

/// Spawn a persistent tokio watcher task for the named OS signal (Unix only).
///
/// `sigstop` is not watchable (the kernel never delivers it to a handler);
/// `siginfo` is Linux-only (not available on all Unix targets). Both are
/// accepted by the BIF but silently produce no watcher.
///
/// Arm the OS-signal watcher for `sig_name` from the scheduler
/// (`Env::trap_signal`): the same producer machinery `os:set_signal(Sig, handle)`
/// uses, exposed for the scheduler to call when a native process subscribes to a
/// signal (the interpreter layer owns no tokio runtime; the scheduler does).
///
/// The passed VM owns the destination and watcher registry captured before the
/// task leaves scheduler context. Another VM arms an independent Tokio stream.
#[cfg(unix)]
pub fn arm_signal_watcher(sig_name: &str, vm: Arc<crate::vm_registries::VmRegistries>) {
    vm.os_signal_watchers
        .arm(sig_name, Arc::clone(&vm.os_signal_inbox));
}

/// Non-Unix stub: no OS-signal watchers, matching `os:set_signal`'s own
/// non-Unix behaviour.
#[cfg(not(unix))]
pub fn arm_signal_watcher(_sig_name: &str, _vm: Arc<crate::vm_registries::VmRegistries>) {}

#[cfg(unix)]
pub(crate) struct OsSignalWatchers {
    // Tokio's signal registry broadcasts each recorded event to every listener
    // registered for that signal (`tokio/src/signal/registry.rs`). Keeping one
    // stream per VM therefore gives host-level source, VM-level ownership.
    tasks: std::sync::Mutex<std::collections::HashMap<String, tokio::task::JoinHandle<()>>>,
}

#[cfg(unix)]
impl OsSignalWatchers {
    pub(crate) fn new() -> Self {
        Self {
            tasks: std::sync::Mutex::new(std::collections::HashMap::new()),
        }
    }

    fn disarm(&self, signal_name: &str) {
        if let Some(task) = self
            .tasks
            .lock()
            .expect("VM signal watcher map poisoned")
            .remove(signal_name)
        {
            task.abort();
        }
    }
}

#[cfg(unix)]
impl Drop for OsSignalWatchers {
    fn drop(&mut self) {
        for (_, task) in self
            .tasks
            .get_mut()
            .expect("VM signal watcher map poisoned")
            .drain()
        {
            task.abort();
        }
    }
}

#[cfg(not(unix))]
pub(crate) struct OsSignalWatchers;

#[cfg(not(unix))]
impl OsSignalWatchers {
    pub(crate) fn new() -> Self {
        Self
    }
}

#[cfg(unix)]
impl OsSignalWatchers {
    fn arm(&self, sig_name: &str, inbox: Arc<dreamvm_resources::os_signal_inbox::OsSignalInbox>) {
        use tokio::signal::unix::{SignalKind, signal};

        // `os:set_signal/2` can run through a synchronous embedded driver as
        // well as through the scheduler wrapper. Guard the primitive that calls
        // `signal` and `spawn` so neither entry path can panic without a runtime.
        if tokio::runtime::Handle::try_current().is_err() {
            return;
        }

        // Signal number constants from POSIX (matches libc values on Linux/macOS).
        // OTP source: `erts/emulator/sys/unix/sys.c::signalterm_to_signum`.
        // tokio exposes named constructors for: alarm (SIGALRM), child (SIGCHLD),
        // hangup (SIGHUP), quit (SIGQUIT), terminate (SIGTERM), user_defined1
        // (SIGUSR1), user_defined2 (SIGUSR2), window_change (SIGWINCH).
        // The remaining signals use from_raw with standard POSIX numbers.
        #[cfg(any(target_os = "linux", target_os = "android"))]
        const SIGABRT_NUM: i32 = 6;
        #[cfg(any(target_os = "macos", target_os = "ios", target_os = "freebsd"))]
        const SIGABRT_NUM: i32 = 6;
        #[cfg(any(target_os = "linux", target_os = "android"))]
        const SIGCONT_NUM: i32 = 18;
        #[cfg(any(target_os = "macos", target_os = "ios", target_os = "freebsd"))]
        const SIGCONT_NUM: i32 = 19;
        #[cfg(any(target_os = "linux", target_os = "android"))]
        const SIGTSTP_NUM: i32 = 20;
        #[cfg(any(target_os = "macos", target_os = "ios", target_os = "freebsd"))]
        const SIGTSTP_NUM: i32 = 18;
        // Fallback: use Linux values for all other Unix targets.
        #[cfg(not(any(
            target_os = "linux",
            target_os = "android",
            target_os = "macos",
            target_os = "ios",
            target_os = "freebsd"
        )))]
        const SIGABRT_NUM: i32 = 6;
        #[cfg(not(any(
            target_os = "linux",
            target_os = "android",
            target_os = "macos",
            target_os = "ios",
            target_os = "freebsd"
        )))]
        const SIGCONT_NUM: i32 = 18;
        #[cfg(not(any(
            target_os = "linux",
            target_os = "android",
            target_os = "macos",
            target_os = "ios",
            target_os = "freebsd"
        )))]
        const SIGTSTP_NUM: i32 = 20;

        let kind = match sig_name {
            "sighup" => SignalKind::hangup(),
            "sigterm" => SignalKind::terminate(),
            "sigusr1" => SignalKind::user_defined1(),
            "sigusr2" => SignalKind::user_defined2(),
            "sigwinch" => SignalKind::window_change(),
            "sigcont" => SignalKind::from_raw(SIGCONT_NUM),
            "sigchld" => SignalKind::child(),
            "sigquit" => SignalKind::quit(),
            "sigabrt" => SignalKind::from_raw(SIGABRT_NUM),
            "sigalrm" => SignalKind::alarm(),
            "sigtstp" => SignalKind::from_raw(SIGTSTP_NUM),
            // sigstop cannot be caught (kernel never delivers to a handler).
            // siginfo is SIGINFO (BSD) / not universally available; OTP accepts but
            // may be a no-op on Linux too.
            _ => return,
        };

        let mut tasks = self.tasks.lock().expect("VM signal watcher map poisoned");
        if tasks.get(sig_name).is_some_and(|task| !task.is_finished()) {
            return;
        }
        let Ok(mut signal_stream) = signal(kind) else {
            return;
        };
        let signal_name = sig_name.to_owned();
        let task_name = signal_name.clone();
        let task = tokio::spawn(async move {
            while signal_stream.recv().await.is_some() {
                inbox.push(&signal_name);
            }
        });
        tasks.insert(task_name, task);
    }
}

#[cfg(all(test, unix))]
mod os_signal_watcher_tests {
    use super::*;
    use std::time::Duration;

    fn runtime() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("signal test runtime")
    }

    fn arm(
        runtime: &tokio::runtime::Runtime,
        watchers: &OsSignalWatchers,
        inbox: Arc<dreamvm_resources::os_signal_inbox::OsSignalInbox>,
    ) {
        let _entered = runtime.enter();
        watchers.arm("sigwinch", inbox);
    }

    fn raise_sigwinch() {
        let status = std::process::Command::new("kill")
            .args(["-WINCH", &std::process::id().to_string()])
            .status()
            .expect("run kill -WINCH");
        assert!(status.success());
    }

    fn drive(runtime: &tokio::runtime::Runtime) {
        runtime.block_on(async { tokio::time::sleep(Duration::from_millis(50)).await });
    }

    #[test]
    fn dropping_one_vm_runtime_leaves_the_other_signal_stream_live() {
        static SERIAL: OnceLock<std::sync::Mutex<()>> = OnceLock::new();
        let _serial = SERIAL
            .get_or_init(|| std::sync::Mutex::new(()))
            .lock()
            .expect("signal test lock");

        let runtime_a = runtime();
        let runtime_b = runtime();
        let watchers_a = OsSignalWatchers::new();
        let watchers_b = OsSignalWatchers::new();
        let inbox_a = Arc::new(dreamvm_resources::os_signal_inbox::OsSignalInbox::new(
            dreamvm_term::VmIdentityDomain::new(),
        ));
        let inbox_b = Arc::new(dreamvm_resources::os_signal_inbox::OsSignalInbox::new(
            dreamvm_term::VmIdentityDomain::new(),
        ));
        arm(&runtime_a, &watchers_a, Arc::clone(&inbox_a));
        arm(&runtime_b, &watchers_b, Arc::clone(&inbox_b));

        raise_sigwinch();
        drive(&runtime_a);
        drive(&runtime_b);
        assert!(!inbox_a.drain().is_empty());
        assert!(!inbox_b.drain().is_empty());

        drop(watchers_a);
        drop(runtime_a);
        raise_sigwinch();
        drive(&runtime_b);
        assert!(!inbox_b.drain().is_empty());
    }
}

// Non-Unix stub: os:set_signal/2 returns ok without wiring an OS handler.
// This covers Windows targets where Unix signals do not exist; OTP's Windows
// `erts_set_signal` is also a no-op for most signals.
#[cfg(not(unix))]
#[dreamvm_bif_macro::bif(module = "os", name = "set_signal", arity = 2, cost = 5)]
pub fn bif_os_set_signal_2(signal: Term, handler: Term) -> Result<Term, Exception> {
    let valid_signal = matches!(
        signal.view(),
        ReprView::Atom(idx)
            if matches!(
                idx.atom().as_str(),
                "sighup" | "sigquit" | "sigabrt" | "sigalrm" | "sigterm"
                | "sigusr1" | "sigusr2" | "sigchld" | "sigstop" | "sigtstp"
                | "sigcont" | "sigwinch" | "siginfo"
            )
    );
    if !is_signal_handling_option(&handler) {
        return Err(os_badopt());
    }
    if !valid_signal {
        return Err(Exception::badarg_no_interner());
    }
    Ok(atom_ok())
}

// ---------------------------------------------------------------------------
// erlang:binary_part/{2,3} -- extract a substring of a binary
// ---------------------------------------------------------------------------

/// `erlang:binary_part(Subject, Start, Length)` -- extract `Length` bytes from
/// `Subject` starting at byte offset `Start`.
///
/// A negative `Length` extracts bytes ending AT `Start` (i.e. from
/// `Start + Length` to `Start`). On out-of-range, raises `error:badarg`.
///
/// Results through 64 bytes receive independent storage. Larger results retain
/// the source binary's backing allocation, matching OTP's
/// `erts_build_sub_bitstring` ownership boundary. The distinction is observable
/// through `binary:referenced_byte_size/1`.
///
/// OTP source: `erts/preloaded/src/erlang.erl` `binary_part/3` (NIF stub),
/// `erts/emulator/beam/erl_bif_guard.c::binary_part_3`, and
/// `erts/emulator/beam/erl_bif_binary.c::erts_binary_part`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "erlang", name = "binary_part", arity = 3, cost = 1)]
pub fn bif_binary_part_3(subject: Term, start: Term, length: Term) -> Result<Term, Exception> {
    let byte_len = subject
        .as_binary()
        .map(|bytes| bytes.len())
        .ok_or_else(Exception::badarg_no_interner)?;
    let start_i = match start.view() {
        ReprView::Int(n) => n,
        _ => return Err(Exception::badarg_no_interner()),
    };
    let length_i = match length.view() {
        ReprView::Int(n) => n,
        _ => return Err(Exception::badarg_no_interner()),
    };
    let len = i64::try_from(byte_len).map_err(|_| Exception::badarg_no_interner())?;
    if start_i < 0 || start_i > len {
        return Err(Exception::badarg_no_interner());
    }
    let (begin, end) = if length_i >= 0 {
        let end = start_i
            .checked_add(length_i)
            .ok_or_else(Exception::badarg_no_interner)?;
        if end > len {
            return Err(Exception::badarg_no_interner());
        }
        (start_i, end)
    } else {
        let begin = start_i
            .checked_add(length_i)
            .ok_or_else(Exception::badarg_no_interner)?;
        if begin < 0 {
            return Err(Exception::badarg_no_interner());
        }
        (begin, start_i)
    };
    subject
        .binary_subrange(begin as usize, (end - begin) as usize)
        .ok_or_else(Exception::badarg_no_interner)
}

/// `erlang:binary_part(Subject, {Start, Length})` -- the `{Start, Length}`
/// tuple form. Delegates to the 3-arg path.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "erlang", name = "binary_part", arity = 2, cost = 1)]
pub fn bif_binary_part_2(subject: Term, pos_len: Term) -> Result<Term, Exception> {
    let (start, length) = match pos_len.view() {
        ReprView::Tuple(elems) if elems.len() == 2 => (elems[0].clone(), elems[1].clone()),
        _ => return Err(Exception::badarg_no_interner()),
    };
    bif_binary_part_3_inner(subject, start, length)
}

/// Selected lexical `erlang:binary_part/3` implementation.
///
/// Scalar validation follows `erts_binary_part`: classify the bitstring
/// subject, convert the unsigned start and signed length, normalize a negative
/// length, reject arithmetic overflow, reject a partial-byte subject, and
/// finally check the byte range. Only then does the call prepare the opaque
/// source recipe consumed by the destination build.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "erlang", name = "binary_part", arity = 3, cost = 1)]
pub fn bif_binary_part_3_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_binary_part_3_body(call, args)
}

#[cfg(feature = "term-heap-kernel-migration")]
pub(crate) fn selected_binary_part_3_body<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let subject_bit_len = match selected_binary_part_access(
        args.with_term_ref(0, |subject| subject.bitstring_bit_len()),
    ) {
        Ok(Some(bit_len)) => bit_len,
        Ok(None) => return selected_binary_part_exception(call, ExceptionSpec::Badarg),
        Err(exception) => return selected_binary_part_exception(call, exception),
    };
    let start = match selected_binary_part_access(
        args.with_term_ref(1, |start| start.integer_sign_magnitude()),
    ) {
        Ok(start) => start,
        Err(exception) => return selected_binary_part_exception(call, exception),
    };
    let Some(start) = selected_binary_part_start(start) else {
        return selected_binary_part_exception(call, ExceptionSpec::Badarg);
    };
    let length = match selected_binary_part_access(
        args.with_term_ref(2, |length| length.integer_sign_magnitude()),
    ) {
        Ok(length) => length,
        Err(exception) => return selected_binary_part_exception(call, exception),
    };
    let Some((byte_start, byte_len)) = selected_binary_part_range(subject_bit_len, start, length)
    else {
        return selected_binary_part_exception(call, ExceptionSpec::Badarg);
    };
    selected_binary_part_return(call, args, byte_start, byte_len)
}

/// Selected lexical `erlang:binary_part/2` implementation.
///
/// OTP validates the two-tuple wrapper before entering the common subject and
/// scalar path. Tuple elements remain lexical loans and only their scalar
/// integer classifications leave the callbacks.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "erlang", name = "binary_part", arity = 2, cost = 1)]
pub fn bif_binary_part_2_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_binary_part_2_body(call, args)
}

#[cfg(feature = "term-heap-kernel-migration")]
pub(crate) fn selected_binary_part_2_body<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let tuple_arity =
        match selected_binary_part_access(args.with_term_ref(1, |pos_len| pos_len.tuple_arity())) {
            Ok(tuple_arity) => tuple_arity,
            Err(exception) => return selected_binary_part_exception(call, exception),
        };
    if tuple_arity != Some(2) {
        return selected_binary_part_exception(call, ExceptionSpec::Badarg);
    }

    let subject_bit_len = match selected_binary_part_access(
        args.with_term_ref(0, |subject| subject.bitstring_bit_len()),
    ) {
        Ok(Some(bit_len)) => bit_len,
        Ok(None) => return selected_binary_part_exception(call, ExceptionSpec::Badarg),
        Err(exception) => return selected_binary_part_exception(call, exception),
    };
    let start = match selected_binary_part_tuple_integer(args, 0) {
        Ok(start) => start,
        Err(exception) => return selected_binary_part_exception(call, exception),
    };
    let Some(start) = selected_binary_part_start(start) else {
        return selected_binary_part_exception(call, ExceptionSpec::Badarg);
    };
    let length = match selected_binary_part_tuple_integer(args, 1) {
        Ok(length) => length,
        Err(exception) => return selected_binary_part_exception(call, exception),
    };
    let Some((byte_start, byte_len)) = selected_binary_part_range(subject_bit_len, start, length)
    else {
        return selected_binary_part_exception(call, ExceptionSpec::Badarg);
    };
    selected_binary_part_return(call, args, byte_start, byte_len)
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_binary_part_access<T>(
    result: Result<Result<T, RegionSetTermProjectionRejection>, BifArgAccessRejection>,
) -> Result<T, ExceptionSpec> {
    match result {
        Ok(Ok(value)) => Ok(value),
        Ok(Err(failure)) => Err(selected_binary_part_projection_failure(failure)),
        Err(BifArgAccessRejection::Projection(failure)) => {
            Err(selected_binary_part_projection_failure(failure))
        }
        Err(
            BifArgAccessRejection::OutOfRange { .. }
            | BifArgAccessRejection::Resident(_)
            | BifArgAccessRejection::BackendInvariant,
        ) => Err(ExceptionSpec::RustPanic),
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_binary_part_tuple_integer(
    args: BifArgs<'_>,
    index: usize,
) -> Result<TermIntegerSignMagnitude, ExceptionSpec> {
    match args.with_term_ref(1, |pos_len| {
        pos_len.with_tuple_element(index, |value| value.integer_sign_magnitude())
    }) {
        Ok(Ok(Some(Ok(value)))) => Ok(value),
        Ok(Ok(Some(Err(failure)))) | Ok(Err(failure)) => {
            Err(selected_binary_part_projection_failure(failure))
        }
        Ok(Ok(None)) => Err(ExceptionSpec::RustPanic),
        Err(BifArgAccessRejection::Projection(failure)) => {
            Err(selected_binary_part_projection_failure(failure))
        }
        Err(
            BifArgAccessRejection::OutOfRange { .. }
            | BifArgAccessRejection::Resident(_)
            | BifArgAccessRejection::BackendInvariant,
        ) => Err(ExceptionSpec::RustPanic),
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_binary_part_projection_failure(
    failure: RegionSetTermProjectionRejection,
) -> ExceptionSpec {
    match failure {
        RegionSetTermProjectionRejection::Allocation => ExceptionSpec::SystemLimit,
        RegionSetTermProjectionRejection::OwnerStorageMalformed
        | RegionSetTermProjectionRejection::TraversalControlMismatch
        | RegionSetTermProjectionRejection::TupleIndexOutOfBounds { .. } => {
            ExceptionSpec::RustPanic
        }
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_binary_part_range(
    subject_bit_len: u64,
    mut byte_start: u64,
    length: TermIntegerSignMagnitude,
) -> Option<(u64, u64)> {
    let (byte_len, negative) = match length {
        TermIntegerSignMagnitude::Nonnegative(value) if value <= i64::MAX as u64 => (value, false),
        TermIntegerSignMagnitude::Negative(value) if value <= i64::MAX as u64 => (value, true),
        TermIntegerSignMagnitude::Nonnegative(_)
        | TermIntegerSignMagnitude::Negative(_)
        | TermIntegerSignMagnitude::PositiveOverflow
        | TermIntegerSignMagnitude::NegativeOverflow
        | TermIntegerSignMagnitude::Float
        | TermIntegerSignMagnitude::NotInteger => return None,
    };
    if negative {
        if byte_len > byte_start {
            return None;
        }
        byte_start -= byte_len;
    }
    let byte_end = byte_start.checked_add(byte_len)?;
    if !subject_bit_len.is_multiple_of(8) {
        return None;
    }
    if byte_end > subject_bit_len / 8 {
        return None;
    }
    Some((byte_start, byte_len))
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_binary_part_start(start: TermIntegerSignMagnitude) -> Option<u64> {
    match start {
        TermIntegerSignMagnitude::Nonnegative(value) => Some(value),
        TermIntegerSignMagnitude::Negative(_)
        | TermIntegerSignMagnitude::PositiveOverflow
        | TermIntegerSignMagnitude::NegativeOverflow
        | TermIntegerSignMagnitude::Float
        | TermIntegerSignMagnitude::NotInteger => None,
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_binary_part_return<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    byte_start: u64,
    byte_len: u64,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let terminal = args.with_term_ref(0, |subject| {
        match subject.prepare_binary_part_range(byte_start, byte_len) {
            Ok(Some(range)) => match call.return_built(args, &[], move |builder| {
                let binary = builder.binary_part_range(range)?;
                builder.select(binary)
            }) {
                Ok(outcome) => outcome,
                Err(failure) => selected_binary_part_install_failure(call, failure),
            },
            Ok(None) => selected_binary_part_exception(call, ExceptionSpec::Badarg),
            Err(failure) => selected_binary_part_exception(
                call,
                selected_binary_part_projection_failure(failure),
            ),
        }
    });
    match terminal {
        Ok(outcome) => outcome,
        Err(BifArgAccessRejection::Projection(failure)) => {
            selected_binary_part_exception(call, selected_binary_part_projection_failure(failure))
        }
        Err(
            BifArgAccessRejection::OutOfRange { .. }
            | BifArgAccessRejection::Resident(_)
            | BifArgAccessRejection::BackendInvariant,
        ) => selected_binary_part_exception(call, ExceptionSpec::RustPanic),
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_binary_part_install_failure<'call>(
    call: &mut NativeCall<'call>,
    failure: NativeCallInstallRejection,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let exception = match failure {
        NativeCallInstallRejection::Allocation
        | NativeCallInstallRejection::Build(
            RegionSetTermBuildRejection::Allocation | RegionSetTermBuildRejection::Capacity,
        ) => ExceptionSpec::SystemLimit,
        NativeCallInstallRejection::ForeignCall
        | NativeCallInstallRejection::ArgumentOutOfRange
        | NativeCallInstallRejection::TerminalAlreadyInstalled
        | NativeCallInstallRejection::BackendInvariant
        | NativeCallInstallRejection::Build(_) => ExceptionSpec::RustPanic,
    };
    selected_binary_part_exception(call, exception)
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_binary_part_exception<'call>(
    call: &mut NativeCall<'call>,
    exception: ExceptionSpec,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    call.raise(exception)
        .expect("a rejected binary_part terminal leaves the exception terminal available")
}

// ---------------------------------------------------------------------------
// erlang:split_binary/2 -- split a binary at a byte position
// ---------------------------------------------------------------------------

/// `erlang:split_binary(Bitstring, Pos)` -- split a bitstring at byte offset
/// `Pos`. The first result contains `Pos` whole bytes; the second contains all
/// remaining bits and may therefore have a partial final byte.
///
/// `Pos` must be in `0..=bit_size(Bitstring) div 8`. Unlike `binary_part/3`,
/// OTP intentionally accepts partial-byte bitstrings here. Both results apply
/// OTP's 512-bit small-copy threshold independently.
///
/// OTP source: `erts/preloaded/src/erlang.erl::split_binary/2` (NIF stub);
/// `erts/emulator/beam/binary.c::split_binary_2`.
#[dreamvm_bif_macro::bif(module = "erlang", name = "split_binary", arity = 2, cost = 1)]
pub fn bif_split_binary_2(bin: Term, pos: Term) -> Result<Term, Exception> {
    // OTP checks the subject before converting the position
    // (`is_bitstring(ARG1) && term_to_Uint(ARG2, ...)`).
    let bit_len = bin
        .bit_size()
        .and_then(|bits| usize::try_from(bits).ok())
        .ok_or_else(Exception::badarg_no_interner)?;
    let pos_i = match pos.view() {
        ReprView::Int(n) if n >= 0 => {
            usize::try_from(n).map_err(|_| Exception::badarg_no_interner())?
        }
        ReprView::BigInt(n) => {
            use num_traits::ToPrimitive;
            n.to_usize().ok_or_else(Exception::badarg_no_interner)?
        }
        _ => return Err(Exception::badarg_no_interner()),
    };
    if pos_i > bit_len / 8 {
        return Err(Exception::badarg_no_interner());
    }
    let split_bits = pos_i
        .checked_mul(8)
        .ok_or_else(Exception::badarg_no_interner)?;
    let first = bin
        .bitstring_subrange(0, split_bits)
        .ok_or_else(Exception::badarg_no_interner)?;
    let second = bin
        .bitstring_subrange(split_bits, bit_len - split_bits)
        .ok_or_else(Exception::badarg_no_interner)?;
    Ok(Term::tuple(vec![first, second]))
}

// ---------------------------------------------------------------------------
// erlang:binary_to_atom/{1,2} / erlang:binary_to_existing_atom/{1,2}
// ---------------------------------------------------------------------------

// `binary_to_atom/{1,2}` and `binary_to_existing_atom/{1,2}` -- misroute stubs;
// served by the interp intercept (`dreamvm-interp::dispatch::runtime_atom`),
// which reaches the node atom table. Same rationale as `list_to_atom` above
// (the BEAM compiler emits a `bif1`/`bif2` opcode; the IR lowerer needs the
// registration to resolve the `BifRef` at load time; `is_builtin/3` parity).
// The `*_existing_atom` variants raise `error:badarg` for an absent atom via
// `AtomTable::existing` / `existing_latin1` (OTP `erts_atom_get`); the create
// variants map over-length to `system_limit` (OTP `ATOM_MAX_CHARS_ERROR`).

// #[interp_override_ok]
#[dreamvm_bif_macro::bif(module = "erlang", name = "binary_to_atom", arity = 2, cost = 1)]
pub fn bif_binary_to_atom_2(_binary: Term, _encoding: Term) -> Result<Term, Exception> {
    Err(atom_misroute("erlang:binary_to_atom/2"))
}

// #[interp_override_ok]
#[dreamvm_bif_macro::bif(module = "erlang", name = "binary_to_atom", arity = 1, cost = 1)]
pub fn bif_binary_to_atom_1(_binary: Term) -> Result<Term, Exception> {
    Err(atom_misroute("erlang:binary_to_atom/1"))
}

// #[interp_override_ok]
#[dreamvm_bif_macro::bif(
    module = "erlang",
    name = "binary_to_existing_atom",
    arity = 2,
    cost = 1
)]
pub fn bif_binary_to_existing_atom_2(_binary: Term, _encoding: Term) -> Result<Term, Exception> {
    Err(atom_misroute("erlang:binary_to_existing_atom/2"))
}

// #[interp_override_ok]
#[dreamvm_bif_macro::bif(
    module = "erlang",
    name = "binary_to_existing_atom",
    arity = 1,
    cost = 1
)]
pub fn bif_binary_to_existing_atom_1(_binary: Term) -> Result<Term, Exception> {
    Err(atom_misroute("erlang:binary_to_existing_atom/1"))
}

/// `erlang:atom_to_binary(Atom, Encoding) -> binary()`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "erlang", name = "atom_to_binary", arity = 2, cost = 1)]
pub fn bif_atom_to_binary_2(atom: Term, encoding: Term) -> Result<Term, Exception> {
    let name = match atom.view() {
        ReprView::Atom(idx) => idx.atom().as_str().to_owned(),
        _ => return Err(Exception::badarg_no_interner()),
    };
    match encoding.view() {
        ReprView::Atom(a) => match a.atom().as_str() {
            "utf8" | "unicode" => Ok(Term::binary(name.into_bytes())),
            "latin1" => {
                // Latin-1: each codepoint must fit in a single byte.
                let mut out = Vec::new();
                for ch in name.chars() {
                    if (ch as u32) > 0xFF {
                        return Err(Exception::badarg_no_interner());
                    }
                    out.push(ch as u8);
                }
                Ok(Term::binary(out))
            }
            _ => Err(Exception::badarg_no_interner()),
        },
        _ => Err(Exception::badarg_no_interner()),
    }
}

/// Selected `erlang:atom_to_binary/2` preserves OTP's atom-first validation
/// and supports `utf8`, `unicode`, and `latin1`. The canonical atom's name is
/// copied into a source-free byte buffer before destination installation.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "erlang", name = "atom_to_binary", arity = 2, cost = 1)]
pub fn bif_atom_to_binary_2_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let atom = match args.with_term_ref(0, |value| value.as_atom()) {
        Ok(Ok(Some(atom))) => atom,
        Ok(Ok(None)) => return selected_atom_conversion_exception(call, ExceptionSpec::Badarg),
        Ok(Err(rejection)) => {
            return selected_atom_conversion_exception(
                call,
                crate::arith::selected_projection_exception(rejection),
            );
        }
        Err(rejection) => {
            return selected_atom_conversion_exception(
                call,
                crate::arith::selected_access_exception(rejection),
            );
        }
    };
    let encoding = match args.with_term_ref(1, |value| value.as_atom()) {
        Ok(Ok(Some(encoding))) => encoding,
        Ok(Ok(None)) => return selected_atom_conversion_exception(call, ExceptionSpec::Badarg),
        Ok(Err(rejection)) => {
            return selected_atom_conversion_exception(
                call,
                crate::arith::selected_projection_exception(rejection),
            );
        }
        Err(rejection) => {
            return selected_atom_conversion_exception(
                call,
                crate::arith::selected_access_exception(rejection),
            );
        }
    };
    let name = atom.as_str();
    let mut bytes = Vec::new();
    match encoding.as_str() {
        "utf8" | "unicode" => {
            if bytes.try_reserve_exact(name.len()).is_err() {
                return selected_atom_conversion_exception(call, ExceptionSpec::SystemLimit);
            }
            bytes.extend_from_slice(name.as_bytes());
        }
        "latin1" => {
            if name.chars().any(|character| u32::from(character) > 0xff) {
                return selected_atom_conversion_exception(call, ExceptionSpec::Badarg);
            }
            if bytes.try_reserve_exact(name.len()).is_err() {
                return selected_atom_conversion_exception(call, ExceptionSpec::SystemLimit);
            }
            bytes.extend(name.chars().map(|character| character as u8));
        }
        _ => return selected_atom_conversion_exception(call, ExceptionSpec::Badarg),
    }
    match call.return_binary(args, bytes) {
        Ok(outcome) => outcome,
        Err(rejection) => selected_atom_conversion_exception(
            call,
            crate::arith::selected_install_exception(rejection),
        ),
    }
}

/// `erlang:atom_to_binary(Atom) -> binary()` -- defaults to `utf8`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "erlang", name = "atom_to_binary", arity = 1, cost = 1)]
pub fn bif_atom_to_binary_1(atom: Term) -> Result<Term, Exception> {
    let utf8 = Term::atom(erly_symbols::Atom::from_utf8(b"utf8").expect("utf8 atom"));
    bif_atom_to_binary_2_inner(atom, utf8)
}

// ---------------------------------------------------------------------------
// erts_internal:list_to_integer/2 -- helper for string:list_to_integer/1
// ---------------------------------------------------------------------------

/// `erts_internal:list_to_integer/2` -- parse a leading integer prefix from a
/// charlist with an explicit base, returning the parsed integer plus the
/// unconsumed tail.
///
/// Helper BIF behind `string:list_to_integer/1` / `string:to_integer/1`.
/// OTP source: `erts/preloaded/src/erts_internal.erl:1119` (the NIF stub);
/// the real body lives at `erts/emulator/beam/bif.c` `erts_internal_list_to_integer_2`.
///
/// Return shape:
///
/// - `{Integer, Rest}` -- one or more leading digits parsed; `Rest` is the
///   list tail after the integer prefix (possibly empty).
/// - `'big'` -- the parse would overflow a small integer. Returned exactly as
///   OTP does, even though DREAM could produce the value directly: the caller
///   (`string:list_to_integer/1`) answers `big` by re-parsing through
///   `binary_to_integer`, and THAT is where `system_limit` is enforced. Short-
///   circuiting it removed the limit from `string:to_integer/1` alone.
/// - `'no_integer'` -- empty input or first character not a valid digit.
/// - `'not_a_list'` -- input is not a list.
/// - `'badarg'` -- `Base` is not an integer in `2..=36`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(
    module = "erts_internal",
    name = "list_to_integer",
    arity = 2,
    cost = 1
)]
pub fn bif_erts_internal_list_to_integer(list: Term, base: Term) -> Result<Term, Exception> {
    let base_int = match base.view() {
        ReprView::Int(b) if (2..=36).contains(&b) => b as u32,
        _ => return Ok(atom_named("badarg")),
    };

    // Validate that `list` is a proper / improper list (or nil). A non-list
    // input returns the atom `not_a_list`.
    match list.view() {
        ReprView::Nil => return Ok(atom_named("no_integer")),
        ReprView::Cons(_, _) => {}
        _ => return Ok(atom_named("not_a_list")),
    }

    // Walk the list head-by-head, extracting digits per `base_int`.
    let mut digits: Vec<u32> = Vec::new();
    let mut sign: i64 = 1;
    let mut cur = list.clone();
    let mut saw_sign = false;
    let rest: Term;

    loop {
        match cur.into_repr_owned() {
            ReprOwned::Nil => {
                rest = Term::nil();
                break;
            }
            ReprOwned::Cons(cell_h, cell_t) => {
                let (head, tail) = (cell_h, cell_t);
                let cp = match head.view() {
                    ReprView::Int(n) => n,
                    _ => return Ok(atom_named("badarg")),
                };
                // Leading sign (consumed once before any digit).
                if digits.is_empty() && !saw_sign && (cp == b'+' as i64 || cp == b'-' as i64) {
                    if cp == b'-' as i64 {
                        sign = -1;
                    }
                    saw_sign = true;
                    cur = tail;
                    continue;
                }
                let Some(d) = digit_value(cp, base_int) else {
                    rest = Term::cons(head, tail);
                    break;
                };
                digits.push(d);
                cur = tail;
            }
            _ => return Ok(atom_named("badarg")),
        }
    }

    if digits.is_empty() {
        return Ok(atom_named("no_integer"));
    }

    // Build the integer on the i64 path, and hand back the atom `big` the
    // moment it would not fit.
    //
    // DREAM has arbitrary-precision integers, so it CAN produce the value
    // directly -- and used to, on the reasoning that `big` was therefore
    // unnecessary. That silently removed a limit. OTP's
    // `string:list_to_integer/1` responds to `big` by re-parsing through
    // `binary_to_integer`, which is where `system_limit` comes from
    // (`lib/stdlib/src/string.erl`), so answering with the value instead
    // skipped the check: `string:to_integer(lists:duplicate(3_000_000, $9))`
    // returned a three-million-digit integer where OTP returns
    // `{error, system_limit}`. `erlang:list_to_integer/1,2` were unaffected --
    // they carry the limit themselves -- which is why only the `string` entry
    // point diverged.
    //
    // The lesson is narrower than "always be bug-for-bug": an `erts_internal`
    // helper is half of a contract whose other half is OTP's own Erlang code,
    // and optimising one side away takes the other side's behaviour with it.
    let mut acc: i64 = 0;
    for &d in &digits {
        let Some(next) = acc
            .checked_mul(base_int as i64)
            .and_then(|m| m.checked_add(d as i64))
        else {
            return Ok(atom_named("big"));
        };
        acc = next;
    }

    let int_term = Term::int(if sign < 0 { -acc } else { acc });
    Ok(Term::tuple(vec![int_term, rest]))
}

/// Selected lexical provider for OTP's internal small-integer parser.
///
/// The real `erlang:list_to_integer/2` wrapper consumes this protocol and
/// owns `error_info` as well as the big-integer fallback. The helper returns
/// atoms as values on parse failure; it does not raise `badarg` itself.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(
    module = "erts_internal",
    name = "list_to_integer",
    arity = 2,
    cost = 1,
    charge_owner = "continuation"
)]
pub fn bif_erts_internal_list_to_integer_selected<'call>(
    _call: &mut NativeCall<'call>,
    _args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    dreamvm_bif_traits::NativeOutcome::YieldingBifStart(YieldingBifStart::new(
        SelectedInternalListToIntegerSeed,
    ))
}

/// OTP 29 `big.c::digits_per_small_lookup` on its 64-bit word build.
#[cfg(feature = "term-heap-kernel-migration")]
const OTP_DIGITS_PER_SMALL: [u8; 35] = [
    59, 37, 29, 25, 22, 21, 19, 18, 17, 17, 16, 15, 15, 15, 14, 14, 14, 13, 13, 13, 13, 13, 12, 12,
    12, 12, 12, 12, 12, 11, 11, 11, 11, 11, 11,
];

#[cfg(feature = "term-heap-kernel-migration")]
struct SelectedInternalListToIntegerSeed;

#[cfg(feature = "term-heap-kernel-migration")]
impl YieldingBifSeed for SelectedInternalListToIntegerSeed {
    fn root_seed_count(&self) -> usize {
        2
    }

    fn root_seed(&self, index: usize) -> Option<YieldingRootSeed> {
        [YieldingRootSeed::Argument(0), YieldingRootSeed::Argument(1)]
            .get(index)
            .copied()
    }

    fn bind(
        self: Box<Self>,
        roots: &[YieldingRootId],
        map_snapshots: &[dreamvm_error::YieldingMapSnapshotId],
    ) -> Result<Box<dyn YieldingBifContinuation>, YieldingResumeFailure> {
        let [cursor, base_root] = roots else {
            return Err(YieldingResumeFailure::InvalidRoot);
        };
        if !map_snapshots.is_empty() {
            return Err(YieldingResumeFailure::InvalidRoot);
        }
        Ok(Box::new(SelectedInternalListToInteger {
            cursor: *cursor,
            base_root: *base_root,
            base: None,
            phase: InternalIntegerPhase::Initial,
            negative: false,
            saw_zero: false,
            digits: 0,
            magnitude: 0,
        }))
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Clone, Copy)]
enum InternalIntegerPhase {
    Initial,
    LeadingZeros,
    Digits,
}

#[cfg(feature = "term-heap-kernel-migration")]
struct SelectedInternalListToInteger {
    cursor: YieldingRootId,
    base_root: YieldingRootId,
    base: Option<u32>,
    phase: InternalIntegerPhase,
    negative: bool,
    saw_zero: bool,
    digits: u8,
    magnitude: u64,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl SelectedInternalListToInteger {
    fn atom(
        context: &mut YieldingResumeContext<'_>,
        name: &'static str,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        context.return_term(&[], move |builder, roots| {
            debug_assert!(roots.is_empty());
            let atom = builder.atom(erly_symbols::Atom::known(name))?;
            builder.select_result(atom)
        })?;
        Ok(YieldingBifStep::Complete { reductions: 0 })
    }

    fn integer_with_rest(
        context: &mut YieldingResumeContext<'_>,
        integer: i64,
        rest: YieldingRootId,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        context.return_term(&[rest], move |builder, roots| {
            let integer = builder.signed_integer(integer)?;
            let rest = builder.existing(
                roots
                    .get(0)
                    .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
            )?;
            let pair = builder.tuple(&[integer, rest])?;
            builder.select_result(pair)
        })?;
        Ok(YieldingBifStep::Complete { reductions: 0 })
    }

    fn signed_integer(&self) -> Result<i64, YieldingResumeFailure> {
        let magnitude =
            i64::try_from(self.magnitude).map_err(|_| YieldingResumeFailure::BackendInvariant)?;
        Ok(if self.negative { -magnitude } else { magnitude })
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
impl YieldingBifContinuation for SelectedInternalListToInteger {
    fn resume(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        if matches!(self.phase, InternalIntegerPhase::Initial) {
            match context.etf_term_class(self.cursor)? {
                LexicalTermClass::Nil => return Self::atom(context, "no_integer"),
                LexicalTermClass::ListCell => {}
                _ => return Self::atom(context, "not_a_list"),
            }
            let Some(base) = context.small_integer(self.base_root)? else {
                return Self::atom(context, "badarg");
            };
            if !(2..=36).contains(&base) {
                return Self::atom(context, "badarg");
            }
            self.base = Some(base as u32);

            // Peek at the first head without consuming a non-sign character.
            let probe = context.retain_root(self.cursor)?;
            let first = context.pop_list_root(probe)?;
            let YieldingListCell::Cons { head } = first else {
                return Err(YieldingResumeFailure::BackendInvariant);
            };
            let first = context.small_integer(head)?;
            context.release_root(head)?;
            context.release_root(probe)?;
            if matches!(first, Some(43 | 45)) {
                self.negative = first == Some(45);
                let YieldingListCell::Cons { head } = context.pop_list_root(self.cursor)? else {
                    return Err(YieldingResumeFailure::BackendInvariant);
                };
                context.release_root(head)?;
            }
            self.phase = InternalIntegerPhase::LeadingZeros;
        }

        let base = self.base.ok_or(YieldingResumeFailure::BackendInvariant)?;
        let threshold = OTP_DIGITS_PER_SMALL[(base - 2) as usize];
        loop {
            // `big.c` returns the unconsumed cons as Rest on a non-digit.
            // Retain it before the cursor advances so no owning list adapter
            // or reconstruction can change its identity or improper tail.
            match context.etf_term_class(self.cursor)? {
                LexicalTermClass::ListCell => {}
                _ if matches!(self.phase, InternalIntegerPhase::LeadingZeros) => {
                    return if self.saw_zero {
                        Self::integer_with_rest(context, 0, self.cursor)
                    } else {
                        Self::atom(context, "no_integer")
                    };
                }
                _ => {
                    if self.digits == 0 {
                        return Self::atom(context, "no_integer");
                    }
                    return Self::integer_with_rest(context, self.signed_integer()?, self.cursor);
                }
            }
            let before = context.retain_root(self.cursor)?;
            let YieldingListCell::Cons { head } = context.pop_list_root(self.cursor)? else {
                return Err(YieldingResumeFailure::BackendInvariant);
            };
            let character = context.small_integer(head)?;
            context.release_root(head)?;
            match self.phase {
                InternalIntegerPhase::LeadingZeros if character == Some(i64::from(b'0')) => {
                    self.saw_zero = true;
                    context.release_root(before)?;
                }
                InternalIntegerPhase::LeadingZeros | InternalIntegerPhase::Digits => {
                    let digit = character.and_then(|value| digit_value(value, base));
                    let Some(digit) = digit else {
                        return if matches!(self.phase, InternalIntegerPhase::LeadingZeros) {
                            if self.saw_zero {
                                Self::integer_with_rest(context, 0, before)
                            } else {
                                Self::atom(context, "no_integer")
                            }
                        } else {
                            Self::integer_with_rest(context, self.signed_integer()?, before)
                        };
                    };
                    context.release_root(before)?;
                    self.phase = InternalIntegerPhase::Digits;
                    self.magnitude = self
                        .magnitude
                        .checked_mul(u64::from(base))
                        .and_then(|value| value.checked_add(u64::from(digit)))
                        .ok_or(YieldingResumeFailure::BackendInvariant)?;
                    self.digits += 1;
                    if self.digits > threshold {
                        return Self::atom(context, "big");
                    }
                }
                InternalIntegerPhase::Initial => {
                    return Err(YieldingResumeFailure::BackendInvariant);
                }
            }
        }
    }
}

fn digit_value(cp: i64, base: u32) -> Option<u32> {
    let c = u8::try_from(cp).ok()?;
    let d = match c {
        b'0'..=b'9' => (c - b'0') as u32,
        b'a'..=b'z' => (c - b'a') as u32 + 10,
        b'A'..=b'Z' => (c - b'A') as u32 + 10,
        _ => return None,
    };
    (d < base).then_some(d)
}

fn atom_named(s: &str) -> Term {
    Term::atom(erly_symbols::Atom::from_utf8(s.as_bytes()).expect("static atom"))
}

// ---------------------------------------------------------------------------
// string:list_to_float/1 -- strtod-style prefix parse
// ---------------------------------------------------------------------------

/// `string:list_to_float/1` -- parse a leading float prefix from a charlist.
///
/// Returns `{Float, Rest}` where `Rest` is the unconsumed tail, or
/// `{error, no_float}` / `{error, not_a_list}` on failure.
///
/// This is the BIF behind `string:to_float/1`. Unlike `erlang:list_to_float/1`
/// it accepts trailing garbage and uses strtod-style prefix parsing:
///   - Leading `+` or `-` sign is accepted.
///   - Integer part (one or more digits) is required.
///   - Decimal point (`.`) is required.
///   - Fractional part (one or more digits) is required.
///   - Optional exponent (`e` or `E`), sign, digits. If an `e`/`E` is seen
///     but is not followed by an optional sign and at least one digit, the
///     `e`/`E` (and any consumed sign) is rolled back -- the float ends before
///     it and the `e`/`E` stays in the `Rest` list.
///
/// Error returns:
///   - `{error, not_a_list}` -- argument is not a list at all.
///   - `{error, no_float}` -- nil, improper tail, leading whitespace, or
///     first non-sign/digit character, missing fractional digits, etc.
///
/// OTP source: `erts/emulator/beam/bif.c::string_list_to_float_1`.
/// OTP probe (OTP 29.0.5):
///
/// ```text
/// string:list_to_float("3.14 rest")  -> {3.14," rest"}
/// string:list_to_float("abc")        -> {error,no_float}
/// string:list_to_float("")           -> {error,no_float}
/// string:list_to_float("-1.5e2 t")   -> {-150.0," t"}
/// string:list_to_float("+0.0")       -> {0.0,[]}
/// string:list_to_float("3 is int")   -> {error,no_float}
/// string:list_to_float(".5")         -> {error,no_float}
/// string:list_to_float("1.0e foo")   -> {1.0,"e foo"}  (e rolled back)
/// string:list_to_float("3.e1")       -> {error,no_float}
/// string:list_to_float(42)           -> {error,not_a_list}
/// ```
#[dreamvm_bif_macro::bif(module = "string", name = "list_to_float", arity = 1, cost = 1)]
pub fn bif_string_list_to_float_1(list: Term) -> Result<Term, Exception> {
    // Non-list argument -> {error, not_a_list}.
    match list.view() {
        ReprView::Nil => {
            return Ok(Term::tuple(vec![
                atom_named("error"),
                atom_named("no_float"),
            ]));
        }
        ReprView::Cons(_, _) => {}
        _ => {
            return Ok(Term::tuple(vec![
                atom_named("error"),
                atom_named("not_a_list"),
            ]));
        }
    }

    // Walk the charlist collecting bytes for the float prefix.
    // States mirror the OTP C state machine (bif.c::string_list_to_float_1):
    //   SIGN -> INT -> FRAC -> EXP_SIGN -> EXP0 -> EXP1 -> END
    //
    // `+` is accepted as a sign but must NOT be pushed to buf (OTP: goto skip).
    // The numeric value is the same; OTP just doesn't include `+` in the buffer.
    #[derive(PartialEq, Eq, Clone, Copy)]
    enum State {
        Sign,
        Int,
        Frac,
        ExpSign,
        Exp0,
        Exp1,
        End,
    }

    // Roll back to the saved SAVE_E position. `saved_e` holds (buf_len, rest_tail)
    // recorded just before pushing the `e`/`E` character.
    fn rollback_exp(buf: &mut Vec<u8>, rest: &mut Term, saved_e: &mut Option<(usize, Term)>) {
        if let Some((saved_len, saved_tail)) = saved_e.take() {
            buf.truncate(saved_len);
            *rest = saved_tail;
        }
    }

    let mut buf: Vec<u8> = Vec::new();
    let mut state = State::Sign;
    // SAVE_E / LOAD_E rollback: saved when we see `e`/`E` in FRAC state.
    let mut saved_e: Option<(usize, Term)> = None;
    let mut cur = list.clone();
    let mut rest: Term = Term::nil();

    'outer: loop {
        // The cell we are looking at, kept for `SAVE_E` (see the `e`/`E` arm).
        let here = cur.clone();
        let (head_cp, tail) = match cur.into_repr_owned() {
            ReprOwned::Nil => {
                // End of list: roll back ambiguous exponent if needed.
                if matches!(state, State::ExpSign | State::Exp0) {
                    rollback_exp(&mut buf, &mut rest, &mut saved_e);
                    state = State::Frac;
                }
                break 'outer;
            }
            ReprOwned::Cons(cell_h, cell_t) => {
                let (head, tail) = (cell_h, cell_t);
                let cp = match head.view() {
                    ReprView::Int(n) => n,
                    _ => {
                        if matches!(state, State::ExpSign | State::Exp0) {
                            rollback_exp(&mut buf, &mut rest, &mut saved_e);
                        }
                        break 'outer;
                    }
                };
                (cp, tail)
            }
            _ => {
                // Improper list tail.
                if matches!(state, State::ExpSign | State::Exp0) {
                    rollback_exp(&mut buf, &mut rest, &mut saved_e);
                }
                break 'outer;
            }
        };

        let c = match u8::try_from(head_cp) {
            Ok(b) => b,
            Err(_) => {
                if matches!(state, State::ExpSign | State::Exp0) {
                    rollback_exp(&mut buf, &mut rest, &mut saved_e);
                }
                break 'outer;
            }
        };

        match (state, c) {
            (State::Sign, b'+') => {
                // `+` consumed but not pushed (OTP: goto skip skips the push).
                state = State::Int;
                rest = tail.clone();
                cur = tail;
                continue 'outer;
            }
            (State::Sign, b'-') => {
                state = State::Int;
                buf.push(c);
            }
            (State::Sign, b'0'..=b'9') => {
                state = State::Int;
                buf.push(c);
            }
            (State::Int, b'0'..=b'9') => {
                buf.push(c);
            }
            // `.` OR `,`: OTP's `IS_DOT` macro is
            // `(x == '.' || x == ',')` (bif.c), and `sys_chars_to_double`
            // accepts either radix character, retrying `strtod` with the other
            // one when the first does not consume the whole buffer. The comma
            // is normalised to `.` here because Rust's `f64::from_str` only
            // accepts a point -- the accepted INPUT is what has to match OTP,
            // not the intermediate buffer.
            (State::Int, b'.' | b',') => {
                state = State::Frac;
                buf.push(b'.');
            }
            (State::Frac, b'0'..=b'9') => {
                buf.push(c);
            }
            (State::Frac, b'e' | b'E') => {
                // OTP's `SAVE_E` records `list` -- the cell whose CAR is the
                // `e` -- so a later `LOAD_E` leaves the `e` itself in the
                // unconsumed tail. Saving `tail` instead swallowed it:
                // `string:to_float("7.9e")` answered `{7.9, ""}` where OTP
                // answers `{7.9, "e"}`, and `"7.9ee"` lost one of its two.
                saved_e = Some((buf.len(), here.clone()));
                state = State::ExpSign;
                buf.push(c);
            }
            (State::ExpSign, b'+' | b'-') => {
                state = State::Exp0;
                buf.push(c);
            }
            (State::ExpSign | State::Exp0, b'0'..=b'9') => {
                state = State::Exp1;
                buf.push(c);
            }
            (State::Exp1, b'0'..=b'9') => {
                buf.push(c);
            }
            _ => {
                // Stop; roll back ambiguous exponent if needed.
                if matches!(state, State::ExpSign | State::Exp0) {
                    rollback_exp(&mut buf, &mut rest, &mut saved_e);
                }
                state = State::End;
                break 'outer;
            }
        }

        rest = tail.clone();
        cur = tail;
    }

    // A well-formed float needs INT + '.' + at least one FRAC digit.
    // The dot and at least one digit after it must be in buf.
    let frac_ok = buf
        .iter()
        .position(|&b| b == b'.')
        .is_some_and(|dot| dot + 1 < buf.len() && buf[dot + 1].is_ascii_digit());

    let reached_valid_end = matches!(state, State::Frac | State::End | State::Exp1);

    if !reached_valid_end || !frac_ok {
        return Ok(Term::tuple(vec![
            atom_named("error"),
            atom_named("no_float"),
        ]));
    }

    // buf contains only ASCII bytes; from_utf8 cannot fail here.
    let s = match std::str::from_utf8(&buf) {
        Ok(s) => s,
        Err(_) => {
            return Ok(Term::tuple(vec![
                atom_named("error"),
                atom_named("no_float"),
            ]));
        }
    };
    let f: f64 = match s.parse() {
        Ok(v) => v,
        Err(_) => {
            return Ok(Term::tuple(vec![
                atom_named("error"),
                atom_named("no_float"),
            ]));
        }
    };

    if !f.is_finite() {
        return Ok(Term::tuple(vec![
            atom_named("error"),
            atom_named("no_float"),
        ]));
    }

    Ok(Term::tuple(vec![Term::from(f), rest]))
}

// ---------------------------------------------------------------------------
// erlang:dt_* -- dynamic-tracing tag BIFs (Phase 5)
// ---------------------------------------------------------------------------
//
// Erlang dtrace surface: `erlang:dt_get_tag/0`, `dt_get_tag_data/0`,
// `dt_put_tag/1`, `dt_restore_tag/1`, `dt_spread_tag/1`,
// `dt_prepend_vm_tag_data/1`, `dt_append_vm_tag_data/1`. All are NIF
// stubs in OTP. DREAM has no dtrace probes, so getters return `undefined` and
// the propagation pair retains OTP's no-probe validation and `true` token.
// Surfaced by Phoenix's boot path where `gen_server:init_it/6` calls
// `dt_spread_tag` during process spawn for trace propagation.
//
// OTP source: `erts/emulator/beam/bif.c`. Without VM probes, spread still
// validates a boolean and returns `true`; restore accepts only that `true`
// token and also returns `true`.

#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "erlang", name = "dt_get_tag", arity = 0, cost = 1)]
pub fn bif_dt_get_tag_0() -> Result<Term, Exception> {
    Ok(atom_undefined())
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "erlang", name = "dt_get_tag_data", arity = 0, cost = 1)]
pub fn bif_dt_get_tag_data_0() -> Result<Term, Exception> {
    Ok(atom_undefined())
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "erlang", name = "dt_put_tag", arity = 1, cost = 1)]
pub fn bif_dt_put_tag_1(_iodata: Term) -> Result<Term, Exception> {
    Ok(atom_undefined())
}

/// With VM probes disabled, OTP ignores the tag value and returns
/// `undefined`. DREAM has no VM probe substrate, so all selected tag getters
/// and the setter share this exact fixed result.
#[cfg(feature = "term-heap-kernel-migration")]
fn selected_dt_undefined<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    match call.return_atom(args, erly_symbols::Atom::known("undefined")) {
        Ok(outcome) => outcome,
        Err(rejection) => {
            selected_dt_exception(call, crate::arith::selected_install_exception(rejection))
        }
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "erlang", name = "dt_get_tag", arity = 0, cost = 1)]
pub fn bif_dt_get_tag_0_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_dt_undefined(call, args)
}

#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "erlang", name = "dt_get_tag_data", arity = 0, cost = 1)]
pub fn bif_dt_get_tag_data_0_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_dt_undefined(call, args)
}

#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "erlang", name = "dt_put_tag", arity = 1, cost = 1)]
pub fn bif_dt_put_tag_1_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_dt_undefined(call, args)
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "erlang", name = "dt_restore_tag", arity = 1, cost = 1)]
pub fn bif_dt_restore_tag_1(tag: Term) -> Result<Term, Exception> {
    match tag.view() {
        ReprView::Atom(atom) if atom.atom().as_str() == "true" => Ok(atom_true()),
        _ => Err(Exception::badarg_no_interner()),
    }
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "erlang", name = "dt_spread_tag", arity = 1, cost = 1)]
pub fn bif_dt_spread_tag_1(boolean: Term) -> Result<Term, Exception> {
    bool_val(&boolean)?;
    Ok(atom_true())
}

/// Selected lexical `erlang:dt_restore_tag/1` implementation.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "erlang", name = "dt_restore_tag", arity = 1, cost = 1)]
pub fn bif_dt_restore_tag_1_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let is_true = match args.with_term_ref(0, |tag| tag.as_atom()) {
        Ok(Ok(Some(atom))) => atom.as_str() == "true",
        Ok(Ok(None)) => false,
        Ok(Err(_)) | Err(_) => {
            return call
                .raise(ExceptionSpec::RustPanic)
                .expect("a rejected tracing-tag projection leaves the terminal available");
        }
    };
    if !is_true {
        return call
            .raise(ExceptionSpec::Badarg)
            .expect("an invalid tracing tag leaves the exception terminal available");
    }
    call.return_bool(args, true).unwrap_or_else(|_| {
        call.raise(ExceptionSpec::SystemLimit)
            .expect("a rejected tracing-tag return leaves the exception terminal available")
    })
}

/// Selected lexical `erlang:dt_spread_tag/1` implementation.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "erlang", name = "dt_spread_tag", arity = 1, cost = 1)]
pub fn bif_dt_spread_tag_1_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let is_boolean = match args.with_term_ref(0, |boolean| boolean.as_atom()) {
        Ok(Ok(Some(atom))) => matches!(atom.as_str(), "true" | "false"),
        Ok(Ok(None)) => false,
        Ok(Err(_)) | Err(_) => {
            return call
                .raise(ExceptionSpec::RustPanic)
                .expect("a rejected tracing-tag projection leaves the terminal available");
        }
    };
    if !is_boolean {
        return call
            .raise(ExceptionSpec::Badarg)
            .expect("a non-boolean tracing request leaves the exception terminal available");
    }
    call.return_bool(args, true).unwrap_or_else(|_| {
        call.raise(ExceptionSpec::SystemLimit)
            .expect("a rejected tracing-tag return leaves the exception terminal available")
    })
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(
    module = "erlang",
    name = "dt_prepend_vm_tag_data",
    arity = 1,
    cost = 1
)]
pub fn bif_dt_prepend_vm_tag_data_1(iodata: Term) -> Result<Term, Exception> {
    Ok(iodata)
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "erlang", name = "dt_append_vm_tag_data", arity = 1, cost = 1)]
pub fn bif_dt_append_vm_tag_data_1(iodata: Term) -> Result<Term, Exception> {
    Ok(iodata)
}

/// The no-probe branch of OTP returns the original argument unchanged for
/// both tag-data insertion helpers, including improper lists and non-iodata.
#[cfg(feature = "term-heap-kernel-migration")]
fn selected_dt_return_argument<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    match call.return_argument(args, 0) {
        Ok(outcome) => outcome,
        Err(rejection) => {
            selected_dt_exception(call, crate::arith::selected_install_exception(rejection))
        }
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(
    module = "erlang",
    name = "dt_prepend_vm_tag_data",
    arity = 1,
    cost = 1
)]
pub fn bif_dt_prepend_vm_tag_data_1_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_dt_return_argument(call, args)
}

#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "erlang", name = "dt_append_vm_tag_data", arity = 1, cost = 1)]
pub fn bif_dt_append_vm_tag_data_1_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_dt_return_argument(call, args)
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_dt_exception<'call>(
    call: &mut NativeCall<'call>,
    exception: ExceptionSpec,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    call.raise(exception)
        .expect("a rejected tracing-tag result leaves the exception terminal available")
}

// ---------------------------------------------------------------------------
// OTP 27+ native coverage BIFs -- code:* stubs
//
// These are registered in the BIF table so that IR lowering resolves the MFAs
// when BEAM bytecode compiled against OTP 27+ emits `bif0`/`gc_bif` opcodes
// for them (they appear in `bif.tab` as real C BIFs in ERTS).  The
// `dispatch_code_bif` intercept in `dreamvm-interp` handles the common
// `call_ext` path; these stubs cover the `bif0` fast path.
//
// DREAM has no native coverage substrate, so it presents the behaviour of an
// OTP runtime that cannot instrument for coverage.  That is NOT "return a happy
// value for everything": OTP raises `badarg` for every coverage query against a
// module carrying no coverage mode, which for DREAM is every module.  These
// bodies mirror the authoritative `dispatch_code_bif` intercept (the real
// `call_ext` runtime path, which additionally has code-server context to
// distinguish a loaded module from an unloaded one).  Without a scheduler
// context these stubs cannot check module-loadedness, so `get_coverage_mode/1`
// returns `none` for any atom here; the interp intercept applies the full
// loaded-vs-unloaded gate.
//
// OTP source: `erts/emulator/beam/erl_bif_coverage.c` (OTP 27+); on a
// non-BEAMASM build every non-support BIF falls straight through to
// `BIF_ERROR(BADARG)`.  `lib/kernel/src/code.erl:2220-2361` (specs).
// ---------------------------------------------------------------------------

/// `code:coverage_support/0` -> `false`.
///
/// CRITICAL: must return `false` so that `cover.erl:has_native_coverage/0`
/// routes to the existing form-patch code path instead of assuming a native
/// coverage substrate that DREAM does not provide.
///
/// In OTP's C BEAM this returns `true` on BEAMASM builds and `false` on
/// non-BEAMASM builds.  DREAM has no BEAMASM substrate, so it always returns
/// `false`.
///
/// OTP source: `erts/emulator/beam/erl_bif_coverage.c:40-47`.
#[dreamvm_bif_macro::bif(module = "code", name = "coverage_support", arity = 0, cost = 1)]
pub fn bif_code_coverage_support_0() -> Result<Term, Exception> {
    Ok(Term::atom(
        erly_symbols::Atom::from_utf8(b"false").expect("false atom"),
    ))
}

/// `code:get_coverage_mode/0` -> `none`.
///
/// Returns the current global coverage mode.  DREAM has no coverage substrate,
/// so the mode is always `none`.
///
/// OTP source: `erts/emulator/beam/erl_bif_coverage.c:100-120`.
#[dreamvm_bif_macro::bif(module = "code", name = "get_coverage_mode", arity = 0, cost = 1)]
pub fn bif_code_get_coverage_mode_0() -> Result<Term, Exception> {
    Ok(Term::atom(
        erly_symbols::Atom::from_utf8(b"none").expect("none atom"),
    ))
}

/// `code:get_coverage_mode/1` -> `none` for an atom, `badarg` for a non-atom.
///
/// OTP badargs a non-atom argument and an unloaded module; a loaded module
/// yields its coverage mode (always `none` in DREAM).  Without a scheduler
/// context this stub cannot check loadedness, so it returns `none` for any
/// atom; the `dispatch_code_bif` interp intercept applies the loaded-vs-
/// unloaded gate on the real runtime path.
///
/// OTP source: `erts/emulator/beam/erl_bif_coverage.c:123-159`.
#[dreamvm_bif_macro::bif(module = "code", name = "get_coverage_mode", arity = 1, cost = 1)]
pub fn bif_code_get_coverage_mode_1(module: Term) -> Result<Term, Exception> {
    match module.view() {
        ReprView::Atom(_) => Ok(Term::atom(
            erly_symbols::Atom::from_utf8(b"none").expect("none atom"),
        )),
        _ => Err(Exception::badarg_no_interner()),
    }
}

/// `code:get_coverage/2` -> `badarg`.
///
/// OTP returns coverage data only for a module loaded WITH coverage
/// instrumentation; a NONE-mode (or absent) module badargs.  DREAM never
/// instruments, so every input badargs.
///
/// OTP source: `erts/emulator/beam/erl_bif_coverage.c:407-441`; spec
/// `lib/kernel/src/code.erl:2220-2232`.
#[dreamvm_bif_macro::bif(module = "code", name = "get_coverage", arity = 2, cost = 1)]
pub fn bif_code_get_coverage_2(_level: Term, _module: Term) -> Result<Term, Exception> {
    Err(Exception::badarg_no_interner())
}

/// `code:reset_coverage/1` -> `badarg`.
///
/// OTP resets only a module whose coverage mode != NONE; the NONE-mode (or
/// absent) case hits `default: BIF_ERROR(BADARG)`.  DREAM never instruments, so
/// every input badargs.
///
/// OTP source: `erts/emulator/beam/erl_bif_coverage.c:443-484`; spec
/// `lib/kernel/src/code.erl:2347-2350`.
#[dreamvm_bif_macro::bif(module = "code", name = "reset_coverage", arity = 1, cost = 1)]
pub fn bif_code_reset_coverage_1(_module: Term) -> Result<Term, Exception> {
    Err(Exception::badarg_no_interner())
}

/// `code:set_coverage_mode/1` -> previous mode (`none`) for a valid mode atom,
/// `badarg` for anything else.
///
/// OTP badargs every argument outside {none, function, function_counters, line,
/// line_counters}.  DREAM accepts the valid modes but the mode has no effect
/// (no instrumentation), so the previous mode is always `none`.
///
/// OTP source: `erts/emulator/beam/erl_bif_coverage.c:50-96`; spec
/// `lib/kernel/src/code.erl:2318-2322`.
#[dreamvm_bif_macro::bif(module = "code", name = "set_coverage_mode", arity = 1, cost = 1)]
pub fn bif_code_set_coverage_mode_1(mode: Term) -> Result<Term, Exception> {
    let valid = matches!(
        mode.view(),
        ReprView::Atom(a) if matches!(
            a.atom().as_str(),
            "none" | "function" | "function_counters" | "line" | "line_counters"
        )
    );
    if valid {
        Ok(Term::atom(
            erly_symbols::Atom::from_utf8(b"none").expect("none atom"),
        ))
    } else {
        Err(Exception::badarg_no_interner())
    }
}

#[cfg(test)]
mod phase4_iter_tests {
    use super::*;

    fn atom(s: &str) -> Term {
        Term::atom(erly_symbols::Atom::from_utf8(s.as_bytes()).unwrap())
    }

    fn bif_external_size_2_inner(term: Term, opts: Term) -> Result<Term, Exception> {
        let mut table = dreamvm_process::ProcessTable::new(std::sync::Arc::new(
            dreamvm_atom_table::AtomTable::default(),
        ));
        let caller = table.spawn(dreamvm_process::SpawnOpts::default());
        bif_external_size_2_process_inner(
            &caller,
            term,
            opts,
            &mut dreamvm_process::ResidentOps::bind(&mut table, None),
        )
    }
    /// Call `erlang:system_flag/2` from a unit test. The BIF became
    /// `wants_process = true` for the `reset_seq_trace` arm (which walks the
    /// process table); the other flags ignore the table. Spin up a throwaway
    /// caller pid + table so the existing pure-flag tests keep their
    /// two-argument call shape.
    fn sysflag(flag: Term, value: Term) -> Result<Term, Exception> {
        sysflag_on(
            std::sync::Arc::new(dreamvm_process::SpawnDefaultsStore::new()),
            flag,
            value,
        )
    }

    fn sysflag_on(
        spawn_defaults: std::sync::Arc<dreamvm_process::SpawnDefaultsStore>,
        flag: Term,
        value: Term,
    ) -> Result<Term, Exception> {
        use std::sync::Arc;
        let atom_table = Arc::new(dreamvm_atom_table::AtomTable::default());
        let mut table =
            dreamvm_process::ProcessTable::new_with_spawn_defaults(atom_table, spawn_defaults);
        let pid = table.spawn(dreamvm_process::SpawnOpts::default());
        let caller = table
            .resident_pid(&pid)
            .expect("spawned pid belongs to this process table");
        bif_system_flag_2_inner(
            &caller,
            flag,
            value,
            &mut dreamvm_process::ResidentOps::bind(&mut table, None),
        )
    }

    fn sysflag_on_vm(
        vm: std::sync::Arc<crate::vm_registries::VmRegistries>,
        flag: Term,
        value: Term,
    ) -> Result<Term, Exception> {
        struct ClearVm;
        impl Drop for ClearVm {
            fn drop(&mut self) {
                crate::vm_registries::clear_current_vm();
            }
        }

        let atom_table = std::sync::Arc::new(dreamvm_atom_table::AtomTable::default());
        let mut table = dreamvm_process::ProcessTable::new_with_spawn_defaults(
            atom_table,
            std::sync::Arc::clone(&vm.spawn_defaults),
        );
        let pid = table.spawn(dreamvm_process::SpawnOpts::default());
        let caller = table
            .resident_pid(&pid)
            .expect("spawned pid belongs to this process table");
        crate::vm_registries::set_current_vm(vm);
        let _clear = ClearVm;
        bif_system_flag_2_inner(
            &caller,
            flag,
            value,
            &mut dreamvm_process::ResidentOps::bind(&mut table, None),
        )
    }
    fn bin(s: &str) -> Term {
        Term::binary(s.as_bytes().to_vec())
    }
    fn list_of_ints(items: &[i64]) -> Term {
        items
            .iter()
            .rev()
            .fold(Term::nil(), |acc, &n| Term::cons(Term::int(n), acc))
    }

    // ---- binary_part/{2,3} ----

    #[test]
    fn binary_part_3_extracts_positive_length() {
        let r = bif_binary_part_3_inner(bin("hello world"), Term::int(6), Term::int(5)).unwrap();
        assert_eq!(r, bin("world"));
    }

    #[test]
    fn binary_part_3_extracts_negative_length() {
        // Start=11, Length=-5 -> bytes [6..11] = "world"
        let r = bif_binary_part_3_inner(bin("hello world"), Term::int(11), Term::int(-5)).unwrap();
        assert_eq!(r, bin("world"));
    }

    #[test]
    fn binary_part_3_out_of_range_raises_badarg() {
        let r = bif_binary_part_3_inner(bin("hi"), Term::int(0), Term::int(10));
        assert!(r.is_err());
    }

    #[test]
    fn binary_part_2_tuple_form() {
        let pos_len = Term::tuple(vec![Term::int(0), Term::int(3)]);
        let r = bif_binary_part_2_inner(bin("abcdef"), pos_len).unwrap();
        assert_eq!(r, bin("abc"));
    }

    #[test]
    fn binary_part_applies_otp_small_copy_threshold() {
        let parent = Term::binary(vec![0xA5; 1024]);
        let small = bif_binary_part_3_inner(parent.clone(), Term::int(100), Term::int(64)).unwrap();
        let large = bif_binary_part_3_inner(parent, Term::int(100), Term::int(65)).unwrap();

        assert_eq!(small.as_binary(), Some(&[0xA5; 64][..]));
        assert_eq!(large.as_binary(), Some(&[0xA5; 65][..]));
        assert_eq!(small.binary_referenced_byte_size(), Some(64));
        assert_eq!(large.binary_referenced_byte_size(), Some(1024));
    }

    #[test]
    fn binary_part_keeps_rejecting_partial_bitstrings() {
        let partial = Term::bitstring(std::sync::Arc::from([0xA0].as_slice()), 0, 3);
        assert!(
            bif_binary_part_3_inner(partial, Term::int(0), Term::int(0)).is_err(),
            "binary_part accepts only whole-byte binaries"
        );
    }

    // ---- atom_to_binary ----
    //
    // `binary_to_atom`/`binary_to_existing_atom` moved to the interp runtime
    // intercept (`dreamvm-interp`, `dispatch::runtime_atom`) so they observe
    // the node-global atom table; their tests live with that dispatch.

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    #[test]
    fn atom_to_binary_2_utf8_roundtrips() {
        let r = bif_atom_to_binary_2_inner(atom("hello"), atom("utf8")).unwrap();
        assert_eq!(r, bin("hello"));
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    #[test]
    fn atom_to_binary_2_latin1_outside_range_raises_badarg() {
        // Codepoint 0x100 doesn't fit in latin1.
        let big_atom = atom("\u{0100}");
        let r = bif_atom_to_binary_2_inner(big_atom, atom("latin1"));
        assert!(r.is_err());
    }

    // ---- erts_internal:list_to_integer/2 ----

    #[test]
    fn list_to_integer_2_parses_decimal() {
        let r = bif_erts_internal_list_to_integer_inner(
            list_of_ints(&[b'1' as i64, b'2' as i64, b'3' as i64]),
            Term::int(10),
        )
        .unwrap();
        // {123, []}
        match r.view() {
            ReprView::Tuple(elems) if elems.len() == 2 => {
                assert!(matches!(elems[0].view(), ReprView::Int(123)));
                assert!(matches!(elems[1].view(), ReprView::Nil));
            }
            _ => panic!("expected {{123, []}}, got {:?}", r),
        }
    }

    #[test]
    fn list_to_integer_2_negative_sign() {
        let r = bif_erts_internal_list_to_integer_inner(
            list_of_ints(&[b'-' as i64, b'4' as i64, b'2' as i64]),
            Term::int(10),
        )
        .unwrap();
        match r.view() {
            ReprView::Tuple(elems) if elems.len() == 2 => {
                assert!(matches!(elems[0].view(), ReprView::Int(-42)));
            }
            _ => panic!(),
        }
    }

    #[test]
    fn list_to_integer_2_with_trailing_garbage() {
        let r = bif_erts_internal_list_to_integer_inner(
            list_of_ints(&[b'1' as i64, b'2' as i64, b'a' as i64, b'b' as i64]),
            Term::int(10),
        )
        .unwrap();
        // Result is {12, "ab"} where Rest is the remaining list.
        match r.view() {
            ReprView::Tuple(elems) if elems.len() == 2 => {
                assert!(matches!(elems[0].view(), ReprView::Int(12)));
                // Tail is non-empty list starting with 'a'
                assert!(matches!(elems[1].view(), ReprView::Cons(_, _)));
            }
            _ => panic!(),
        }
    }

    #[test]
    fn list_to_integer_2_empty_returns_no_integer() {
        let r = bif_erts_internal_list_to_integer_inner(Term::nil(), Term::int(10)).unwrap();
        assert_eq!(r, atom("no_integer"));
    }

    #[test]
    fn list_to_integer_2_non_list_returns_not_a_list() {
        let r = bif_erts_internal_list_to_integer_inner(Term::int(42), Term::int(10)).unwrap();
        assert_eq!(r, atom("not_a_list"));
    }

    #[test]
    fn list_to_integer_2_bad_base_returns_badarg() {
        let r =
            bif_erts_internal_list_to_integer_inner(list_of_ints(&[b'1' as i64]), Term::int(99))
                .unwrap();
        assert_eq!(r, atom("badarg"));
    }

    #[test]
    fn list_to_integer_2_hex_base_16() {
        let r = bif_erts_internal_list_to_integer_inner(
            list_of_ints(&[b'F' as i64, b'F' as i64]),
            Term::int(16),
        )
        .unwrap();
        match r.view() {
            ReprView::Tuple(elems) => {
                assert!(matches!(elems[0].view(), ReprView::Int(255)));
            }
            _ => panic!(),
        }
    }

    // ---- iolist_size / list_to_binary / binary_to_list (bif-gap-sweep batch) ----

    #[test]
    fn iolist_size_counts_flat_bytes() {
        let r = bif_iolist_size_inner(list_of_ints(&[1, 2, 3])).unwrap();
        assert_eq!(r, Term::int(3));
    }

    #[test]
    fn iolist_size_counts_binary_and_nested() {
        // ["hello", [<<" world">>, [<<"!">>]]]  -> 12 bytes
        let inner = Term::cons(bin("!"), Term::nil());
        let mid = Term::cons(bin(" world"), Term::cons(inner, Term::nil()));
        let outer = Term::cons(bin("hello"), Term::cons(mid, Term::nil()));
        let r = bif_iolist_size_inner(outer).unwrap();
        assert_eq!(r, Term::int(12));
    }

    #[test]
    fn iolist_size_bare_binary_accepted() {
        let r = bif_iolist_size_inner(bin("hello")).unwrap();
        assert_eq!(r, Term::int(5));
    }

    #[test]
    fn iolist_size_bad_byte_raises_badarg() {
        let r = bif_iolist_size_inner(list_of_ints(&[256]));
        assert!(r.is_err());
    }

    #[test]
    fn list_to_binary_flat_bytes() {
        let r = bif_list_to_binary_inner(list_of_ints(&[b'a' as i64, b'b' as i64, b'c' as i64]))
            .unwrap();
        assert_eq!(r, bin("abc"));
    }

    #[test]
    fn list_to_binary_rejects_bare_binary_top_level() {
        // OTP: list_to_binary requires a list at the top frame.
        // is_list(<<"abc">>) is false.
        let r = bif_list_to_binary_inner(bin("abc"));
        assert!(r.is_err());
    }

    #[test]
    fn list_to_binary_accepts_nested_iolist() {
        // [<<"he">>, [<<"ll">>, "o"]]
        let s = list_of_ints(&[b'o' as i64]);
        let mid = Term::cons(bin("ll"), Term::cons(s, Term::nil()));
        let outer = Term::cons(bin("he"), Term::cons(mid, Term::nil()));
        let r = bif_list_to_binary_inner(outer).unwrap();
        assert_eq!(r, bin("hello"));
    }

    #[test]
    fn binary_to_list_basic() {
        let NativeOutcome::Return(r) = bif_binary_to_list_inner(bin("abc")).unwrap() else {
            panic!("small binary_to_list must return synchronously");
        };
        let expected = list_of_ints(&[97, 98, 99]);
        assert_eq!(r, expected);
    }

    #[test]
    fn binary_to_list_empty() {
        let NativeOutcome::Return(r) = bif_binary_to_list_inner(bin("")).unwrap() else {
            panic!("empty binary_to_list must return synchronously");
        };
        assert_eq!(r, Term::nil());
    }

    #[test]
    fn binary_to_list_rejects_non_binary() {
        let r = bif_binary_to_list_inner(Term::int(42));
        assert!(r.is_err());
    }

    // ---- binary_to_list/3 (1-based range) ----

    /// `erlang:binary_to_list(<<"abc">>, 1, 3)` -> `[97, 98, 99]`.
    ///
    /// OTP `bif.c:binary_to_list_3`: full range returns all bytes.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    #[test]
    fn binary_to_list_3_full_range() {
        let r = bif_binary_to_list_3_inner(bin("abc"), Term::int(1), Term::int(3)).unwrap();
        assert_eq!(r, list_of_ints(&[97, 98, 99]));
    }

    /// `erlang:binary_to_list(<<"abc">>, 2, 2)` -> `[98]`.
    ///
    /// OTP: single-byte slice at 1-based position 2.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    #[test]
    fn binary_to_list_3_single_byte() {
        let r = bif_binary_to_list_3_inner(bin("abc"), Term::int(2), Term::int(2)).unwrap();
        assert_eq!(r, list_of_ints(&[98]));
    }

    /// `erlang:binary_to_list(<<"abcde">>, 2, 4)` -> `[98, 99, 100]`.
    ///
    /// OTP: mid-range slice.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    #[test]
    fn binary_to_list_3_mid_range() {
        let r = bif_binary_to_list_3_inner(bin("abcde"), Term::int(2), Term::int(4)).unwrap();
        assert_eq!(r, list_of_ints(&[98, 99, 100]));
    }

    /// `erlang:binary_to_list(<<"ab">>, 2, 1)` -- Stop < Start is badarg.
    ///
    /// OTP `binary.c:binary_to_list_3` line 377: `stop < start` -> `BADARG`.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    #[test]
    fn binary_to_list_3_start_gt_stop_badarg() {
        let r = bif_binary_to_list_3_inner(bin("ab"), Term::int(2), Term::int(1));
        assert!(r.is_err());
    }

    /// `erlang:binary_to_list(<<"abc">>, 3, 2)` -- Stop < Start is badarg.
    ///
    /// OTP: any `stop < start` is badarg, including this adjacent case.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    #[test]
    fn binary_to_list_3_stop_just_below_start_is_badarg() {
        let r = bif_binary_to_list_3_inner(bin("abc"), Term::int(3), Term::int(2));
        assert!(r.is_err());
    }

    /// `erlang:binary_to_list(<<"abc">>, 1, 5)` -- Stop > byte_size is badarg.
    ///
    /// OTP `bif.c:binary_to_list_3`: `stop > byte_size(Bin)` -> `BADARG`.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    #[test]
    fn binary_to_list_3_stop_out_of_range_badarg() {
        let r = bif_binary_to_list_3_inner(bin("abc"), Term::int(1), Term::int(5));
        assert!(r.is_err());
    }

    /// Non-binary first arg is badarg.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    #[test]
    fn binary_to_list_3_non_binary_badarg() {
        let r = bif_binary_to_list_3_inner(Term::int(42), Term::int(1), Term::int(1));
        assert!(r.is_err());
    }

    /// Start = 0 is badarg (must be >= 1).
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    #[test]
    fn binary_to_list_3_zero_start_badarg() {
        let r = bif_binary_to_list_3_inner(bin("abc"), Term::int(0), Term::int(1));
        assert!(r.is_err());
    }

    #[test]
    fn iolist_size_stack_safe_on_long_flat_list() {
        let bytes: Vec<i64> = (0..10_000).map(|i| (i % 256) as i64).collect();
        let list = list_of_ints(&bytes);
        let r = bif_iolist_size_inner(list).unwrap();
        assert_eq!(r, Term::int(10_000));
    }

    #[test]
    fn list_to_binary_stack_safe_on_long_flat_list() {
        let bytes: Vec<i64> = (0..10_000).map(|_| 65i64).collect();
        let list = list_of_ints(&bytes);
        let r = bif_list_to_binary_inner(list).unwrap();
        match r.into_repr_owned() {
            ReprOwned::Binary(b) => {
                assert_eq!(b.len(), 10_000);
                assert!(b.iter().all(|&c| c == b'A'));
            }
            other => panic!("expected Binary, got {other:?}"),
        }
    }

    // ---- nodes/2 InfoMap ----

    fn list_of(items: &[Term]) -> Term {
        items
            .iter()
            .rev()
            .cloned()
            .fold(Term::nil(), |acc, t| Term::cons(t, acc))
    }
    fn map_of(pairs: &[(Term, Term)]) -> Term {
        Term::map_from_pairs(pairs.to_vec())
    }

    #[test]
    fn nodes_2_visible_with_keys_returns_empty_list() {
        // Requires the pool lock because the test asserts that the visible list
        // is empty -- a concurrent test seeding the pool would cause a false failure.
        with_pool(vec![], vec![], || {
            let opts = map_of(&[(atom("connection_id"), atom("true"))]);
            let r = bif_nodes_2_inner(atom("visible"), opts).unwrap();
            assert!(matches!(r.view(), ReprView::Nil));
        });
    }

    #[test]
    fn nodes_2_this_with_both_keys_populates_self_entry() {
        let opts = map_of(&[
            (atom("connection_id"), atom("true")),
            (atom("node_type"), atom("true")),
        ]);
        let r = bif_nodes_2_inner(atom("this"), opts).unwrap();
        let r_dbg = format!("{r:?}");
        let cell = match r.into_repr_owned() {
            ReprOwned::Cons(c_h, c_t) => (c_h, c_t),
            _ => panic!("expected non-empty list, got {r_dbg}"),
        };
        let (head, tail) = cell;
        assert!(matches!(tail.view(), ReprView::Nil));
        let tup = match head.into_repr_owned() {
            ReprOwned::Tuple(t) => t,
            _ => panic!("expected tuple entry"),
        };
        assert_eq!(tup.len(), 2);
        assert_eq!(tup[0], atom("nonode@nohost"));
        let info = match tup[1].view() {
            ReprView::Map(pairs) => pairs.clone(),
            _ => panic!("expected info map"),
        };
        let lookup = |key: &str| {
            info.iter()
                .find(|(k, _)| matches!(k.view(), ReprView::Atom(a) if a.atom().as_str() == key))
                .map(|(_, v)| v.clone())
        };
        assert_eq!(lookup("connection_id"), Some(atom("undefined")));
        assert_eq!(lookup("node_type"), Some(atom("this")));
    }

    #[test]
    fn nodes_2_this_with_node_type_only_omits_connection_id() {
        let opts = map_of(&[(atom("node_type"), atom("true"))]);
        let r = bif_nodes_2_inner(atom("this"), opts).unwrap();
        let cell = match r.into_repr_owned() {
            ReprOwned::Cons(c_h, c_t) => (c_h, c_t),
            _ => panic!(),
        };
        let tup = match cell.0.into_repr_owned() {
            ReprOwned::Tuple(t) => t,
            _ => panic!(),
        };
        let info = match tup[1].view() {
            ReprView::Map(pairs) => pairs.clone(),
            _ => panic!(),
        };
        assert_eq!(info.len(), 1);
        assert_eq!(info[0].0, atom("node_type"));
    }

    #[test]
    fn nodes_2_this_with_false_keys_yields_empty_info_map() {
        let opts = map_of(&[
            (atom("connection_id"), atom("false")),
            (atom("node_type"), atom("false")),
        ]);
        let r = bif_nodes_2_inner(atom("this"), opts).unwrap();
        let cell = match r.into_repr_owned() {
            ReprOwned::Cons(c_h, c_t) => (c_h, c_t),
            _ => panic!(),
        };
        let tup = match cell.0.into_repr_owned() {
            ReprOwned::Tuple(t) => t,
            _ => panic!(),
        };
        match tup[1].view() {
            ReprView::Map(pairs) => assert!(pairs.is_empty()),
            _ => panic!(),
        }
    }

    #[test]
    fn nodes_2_rejects_unknown_key() {
        let opts = map_of(&[(atom("nodedown_reason"), atom("true"))]);
        let r = bif_nodes_2_inner(atom("this"), opts);
        assert!(r.is_err());
    }

    #[test]
    fn nodes_2_rejects_non_boolean_value() {
        let opts = map_of(&[(atom("connection_id"), Term::int(1))]);
        let r = bif_nodes_2_inner(atom("this"), opts);
        assert!(r.is_err());
    }

    #[test]
    fn nodes_2_rejects_non_map_opts() {
        let r = bif_nodes_2_inner(atom("this"), Term::nil());
        assert!(r.is_err());
    }

    // ---- nodes/0 and nodes/1 with pool store ----
    //
    // The node pool now lives on a per-VM `VmRegistries`. Each test installs a
    // fresh VM via `set_current_vm` so the pool reads/writes route through
    // `current_or_fallback` to a test-private `Arc<VmRegistries>`; parallel
    // test threads see distinct Arcs, so no serialisation is needed.

    fn with_pool<F: FnOnce()>(visible: Vec<String>, hidden: Vec<String>, f: F) {
        let vm = std::sync::Arc::new(crate::vm_registries::VmRegistries::new());
        crate::vm_registries::set_current_vm(std::sync::Arc::clone(&vm));
        // Convert to (name, connection_id, creation) tuples; use sequential
        // connection IDs and stable nonzero creations for tests.
        let vis: Vec<(String, u64, u32)> = visible
            .into_iter()
            .enumerate()
            .map(|(i, n)| (n, (i + 1) as u64, 11))
            .collect();
        let hid: Vec<(String, u64, u32)> = hidden
            .into_iter()
            .enumerate()
            .map(|(i, n)| (n, (i + 1001) as u64, 12))
            .collect();
        crate::lifecycle::update_node_pool(vis, hid);
        f();
        crate::vm_registries::clear_current_vm();
    }

    #[test]
    fn nodes_0_returns_visible_peers_from_pool() {
        with_pool(vec!["visnode@host".to_owned()], vec![], || {
            let r = bif_nodes_0_inner().unwrap();
            let names = collect_atom_list(&r);
            assert!(names.contains(&"visnode@host".to_string()));
        });
    }

    #[test]
    fn nodes_1_hidden_returns_hidden_peers_from_pool() {
        with_pool(vec![], vec!["hidnode@host".to_owned()], || {
            let r = bif_nodes_1_inner(atom("hidden")).unwrap();
            let names = collect_atom_list(&r);
            assert!(names.contains(&"hidnode@host".to_string()));
        });
    }

    #[test]
    fn nodes_1_connected_returns_both_visible_and_hidden() {
        with_pool(
            vec!["cv_connected@h".to_owned()],
            vec!["ch_connected@h".to_owned()],
            || {
                let r = bif_nodes_1_inner(atom("connected")).unwrap();
                let names = collect_atom_list(&r);
                assert!(names.contains(&"cv_connected@h".to_string()));
                assert!(names.contains(&"ch_connected@h".to_string()));
            },
        );
    }

    #[test]
    fn nodes_1_visible_excludes_hidden_peers() {
        with_pool(
            vec!["vis_excl@h".to_owned()],
            vec!["hid_excl@h".to_owned()],
            || {
                let r = bif_nodes_1_inner(atom("visible")).unwrap();
                let names = collect_atom_list(&r);
                assert!(names.contains(&"vis_excl@h".to_string()));
                assert!(!names.contains(&"hid_excl@h".to_string()));
            },
        );
    }

    #[test]
    fn nodes_1_this_returns_local_node() {
        // No pool modification needed: `this` only touches the live-node atom.
        let r = bif_nodes_1_inner(atom("this")).unwrap();
        let names = collect_atom_list(&r);
        // In tests LIVE_NODE_ATOM is not set; local node is nonode@nohost.
        assert!(names.contains(&"nonode@nohost".to_string()));
    }

    #[test]
    fn nodes_1_known_includes_peers_and_local_node() {
        with_pool(
            vec!["kvis_known@h".to_owned()],
            vec!["khid_known@h".to_owned()],
            || {
                let r = bif_nodes_1_inner(atom("known")).unwrap();
                let names = collect_atom_list(&r);
                assert!(names.contains(&"kvis_known@h".to_string()));
                assert!(names.contains(&"khid_known@h".to_string()));
                assert!(names.contains(&"nonode@nohost".to_string()));
            },
        );
    }

    #[test]
    fn nodes_1_rejects_all_atom() {
        // OTP does NOT support `all` as a nodes/1 argument.
        let r = bif_nodes_1_inner(atom("all"));
        assert!(r.is_err());
    }

    #[test]
    fn nodes_1_list_form_union_of_types() {
        with_pool(vec!["lv_list@h".to_owned()], vec![], || {
            // [visible, this] should return the peer + local node.
            let type_list = Term::cons(atom("visible"), Term::cons(atom("this"), Term::nil()));
            let r = bif_nodes_1_inner(type_list).unwrap();
            let names = collect_atom_list(&r);
            assert!(names.contains(&"lv_list@h".to_string()));
            assert!(names.contains(&"nonode@nohost".to_string()));
        });
    }

    #[test]
    fn nodes_2_connected_with_node_type_shows_visible_and_hidden() {
        with_pool(
            vec!["cv_n2@h".to_owned()],
            vec!["ch_n2@h".to_owned()],
            || {
                let opts = map_of(&[(atom("node_type"), atom("true"))]);
                let r = bif_nodes_2_inner(atom("connected"), opts).unwrap();
                // Collect node_type values: should include visible and hidden.
                let mut node_types: Vec<String> = Vec::new();
                let mut cur = r;
                loop {
                    match cur.into_repr_owned() {
                        ReprOwned::Nil => break,
                        ReprOwned::Cons(cell_h, cell_t) => {
                            let (head, tail) = (cell_h, cell_t);
                            if let ReprOwned::Tuple(t) = head.into_repr_owned()
                                && let ReprView::Map(m) = t[1].view()
                            {
                                for (k, v) in m.iter() {
                                    if let (ReprView::Atom(ka), ReprView::Atom(va)) =
                                        (k.view(), v.view())
                                        && ka.atom().as_str() == "node_type"
                                    {
                                        node_types.push(va.atom().as_str().to_owned());
                                    }
                                }
                            }
                            cur = tail;
                        }
                        _ => break,
                    }
                }
                assert!(node_types.contains(&"visible".to_string()));
                assert!(node_types.contains(&"hidden".to_string()));
            },
        );
    }

    #[test]
    fn nodes_2_visible_with_connection_id_returns_real_id() {
        // Verify that real connection IDs (non-zero) flow from the pool into
        // the nodes/2 return value (regression guard for the old placeholder 0).
        with_pool(vec!["cid_peer@host".to_owned()], vec![], || {
            let opts = map_of(&[(atom("connection_id"), atom("true"))]);
            let r = bif_nodes_2_inner(atom("visible"), opts).unwrap();
            let mut cur = r;
            let mut found_cid: Option<i64> = None;
            loop {
                match cur.into_repr_owned() {
                    ReprOwned::Nil => break,
                    ReprOwned::Cons(cell_h, cell_t) => {
                        let (head, tail) = (cell_h, cell_t);
                        if let ReprOwned::Tuple(t) = head.into_repr_owned()
                            && let ReprView::Map(m) = t[1].view()
                        {
                            for (k, v) in m.iter() {
                                if let (ReprView::Atom(ka), ReprView::Int(cid)) =
                                    (k.view(), v.view())
                                    && ka.atom().as_str() == "connection_id"
                                {
                                    found_cid = Some(cid);
                                }
                            }
                        }
                        cur = tail;
                    }
                    _ => break,
                }
            }
            let cid = found_cid.expect("connection_id should be present in info map");
            assert!(
                cid > 0,
                "connection_id must be non-zero for a real peer; got {cid}"
            );
        });
    }

    /// Collect an Erlang proper list of atoms into a Vec<String>.
    fn collect_atom_list(list: &Term) -> Vec<String> {
        let mut names = Vec::new();
        let mut cur = list.clone();
        loop {
            match cur.into_repr_owned() {
                ReprOwned::Nil => break,
                ReprOwned::Cons(cell_h, cell_t) => {
                    let (head, tail) = (cell_h, cell_t);
                    if let ReprView::Atom(a) = head.view() {
                        names.push(a.atom().as_str().to_owned());
                    }
                    cur = tail;
                }
                _ => break,
            }
        }
        names
    }

    // ---- float_to_binary/{1,2} + float_to_list/{1,2} ----

    fn flt(v: f64) -> Term {
        Term::from(v)
    }
    fn bin_str(t: &Term) -> String {
        match t.view() {
            ReprView::Binary(b) => String::from_utf8(b.to_vec()).unwrap(),
            _ => panic!("not a binary: {t:?}"),
        }
    }
    fn charlist_to_string(t: &Term) -> String {
        let mut s = String::new();
        let mut cur = t.clone();
        loop {
            match cur.into_repr_owned() {
                ReprOwned::Nil => break,
                ReprOwned::Cons(cell_h, cell_t) => {
                    let (h, tl) = (cell_h, cell_t);
                    match h.view() {
                        ReprView::Int(n) => s.push(n as u8 as char),
                        _ => panic!(),
                    }
                    cur = tl;
                }
                _ => panic!(),
            }
        }
        s
    }

    #[test]
    fn float_to_binary_1_legacy_matches_otp_scientific_20() {
        let r = bif_float_to_binary_1_inner(flt(1.0)).unwrap();
        assert_eq!(bin_str(&r), "1.00000000000000000000e+00");
    }

    #[test]
    fn float_to_binary_2_short_matches_otp_shortest() {
        let opts = list_of(&[atom("short")]);
        let r = bif_float_to_binary_2_inner(flt(0.1), opts).unwrap();
        assert_eq!(bin_str(&r), "0.1");
    }

    #[test]
    fn float_to_binary_2_decimals_emits_fixed() {
        let opts = list_of(&[Term::tuple(vec![atom("decimals"), Term::int(4)])]);
        let r = bif_float_to_binary_2_inner(flt(7.12), opts).unwrap();
        assert_eq!(bin_str(&r), "7.1200");
    }

    #[test]
    fn float_to_binary_2_decimals_compact_trims_zeros() {
        let opts = list_of(&[
            Term::tuple(vec![atom("decimals"), Term::int(4)]),
            atom("compact"),
        ]);
        let r = bif_float_to_binary_2_inner(flt(7.12), opts).unwrap();
        assert_eq!(bin_str(&r), "7.12");
    }

    #[test]
    fn float_to_binary_2_compact_keeps_dot_zero_for_integer_valued() {
        let opts = list_of(&[
            Term::tuple(vec![atom("decimals"), Term::int(3)]),
            atom("compact"),
        ]);
        let r = bif_float_to_binary_2_inner(flt(5.0), opts).unwrap();
        assert_eq!(bin_str(&r), "5.0");
    }

    /// `float_to_binary(F, [{decimals, N}])` rounds half **away from zero**,
    /// not half-to-even -- OTP's `sys_double_to_chars_fast` scales the
    /// fractional part and applies C `round()` / `lround()` on the absolute
    /// value. Rust's `format!("{:.N}")` rounds half-to-even, which diverged on
    /// every exact-half case (`2.5 -> "2"` instead of `"3"`). Each expected
    /// value below is the OTP 29.0.5 result.
    #[test]
    fn float_to_binary_2_decimals_rounds_half_away_from_zero() {
        let cases: &[(f64, i64, &str)] = &[
            (0.5, 0, "1"),
            (1.5, 0, "2"),
            (2.5, 0, "3"),
            (3.5, 0, "4"),
            (10.5, 0, "11"),
            (-0.5, 0, "-1"),
            (-2.5, 0, "-3"),
            (0.25, 1, "0.3"),
            (0.35, 1, "0.4"),
            (0.15, 1, "0.2"),
            (0.125, 2, "0.13"),
            (0.045, 2, "0.05"),
            // Negative value that rounds to zero keeps the sign (signbit path).
            (-0.4, 0, "-0"),
            (-0.04, 1, "-0.0"),
            // Fractional rounding overflow carries into the integer part.
            // (9.95 is stored as 9.9499...; it does NOT carry -- the carry
            // path is exercised by 0.999 and 99.95 which round exactly up.)
            (0.999, 2, "1.00"),
            (99.95, 1, "100.0"),
        ];
        for &(f, d, expected) in cases {
            let opts = list_of(&[Term::tuple(vec![atom("decimals"), Term::int(d)])]);
            let r = bif_float_to_binary_2_inner(flt(f), opts).unwrap();
            assert_eq!(
                bin_str(&r),
                expected,
                "float_to_binary({f}, [{{decimals, {d}}}])"
            );
        }
    }

    #[test]
    fn float_to_binary_2_scientific_3_matches_otp() {
        let opts = list_of(&[Term::tuple(vec![atom("scientific"), Term::int(3)])]);
        let r = bif_float_to_binary_2_inner(flt(7.12), opts).unwrap();
        assert_eq!(bin_str(&r), "7.120e+00");
    }

    #[test]
    fn float_to_binary_2_negative_scientific() {
        let opts = list_of(&[Term::tuple(vec![atom("scientific"), Term::int(2)])]);
        let r = bif_float_to_binary_2_inner(flt(-1.5e-5), opts).unwrap();
        assert_eq!(bin_str(&r), "-1.50e-05");
    }

    #[test]
    fn float_to_binary_2_rejects_non_float() {
        let opts = list_of(&[atom("short")]);
        let r = bif_float_to_binary_2_inner(Term::int(1), opts);
        assert!(r.is_err());
    }

    #[test]
    fn float_to_binary_2_rejects_unknown_option() {
        let opts = list_of(&[atom("hex")]);
        let r = bif_float_to_binary_2_inner(flt(1.0), opts);
        assert!(r.is_err());
    }

    #[test]
    fn float_to_list_1_returns_charlist() {
        let r = bif_float_to_list_1_inner(flt(1.0)).unwrap();
        assert_eq!(charlist_to_string(&r), "1.00000000000000000000e+00");
    }

    #[test]
    fn float_to_list_2_short_charlist() {
        let opts = list_of(&[atom("short")]);
        let r = bif_float_to_list_2_inner(flt(123.456), opts).unwrap();
        assert_eq!(charlist_to_string(&r), "123.456");
    }

    #[test]
    fn float_to_list_2_short_round_half_to_even_tie() {
        // 0x42be97328014bd50 is exactly 33634736149693.3125 -- a shortest-repr
        // tie. OTP 29.0.5 `float_to_list(F, [short])` rounds the last digit to
        // even, yielding "33634736149693.312"; Rust's shortest `{:e}` rounds
        // half-away to "...313". The BIF must surface OTP's even form (the
        // `format_float` tie correction must reach the public surface).
        let f = f64::from_bits(0x42be_9732_8014_bd50);
        let opts = list_of(&[atom("short")]);
        let r = bif_float_to_list_2_inner(flt(f), opts).unwrap();
        assert_eq!(charlist_to_string(&r), "33634736149693.312");
        // And via float_to_binary/2 [short].
        let opts = list_of(&[atom("short")]);
        let rb = bif_float_to_binary_2_inner(flt(f), opts).unwrap();
        assert_eq!(bin_str(&rb), "33634736149693.312");
    }

    /// OTP accepts `{scientific, -1}` (and any other negative N): glibc's
    /// `printf("%.*e", -1, x)` treats a negative precision as the default (6),
    /// so the output is identical to `{scientific, 6}`. Verified OTP 29.0.5:
    /// `float_to_list(1.0, [{scientific, -1}])` -> `"1.000000e+00"` (len=12).
    /// DREAM was incorrectly raising badarg for negative scientific precision.
    #[test]
    fn float_to_list_2_scientific_neg1_is_default_precision() {
        let opts = list_of(&[Term::tuple(vec![atom("scientific"), Term::int(-1)])]);
        let r = bif_float_to_list_2_inner(flt(1.0), opts).unwrap();
        assert_eq!(charlist_to_string(&r), "1.000000e+00");
    }

    #[test]
    fn float_to_binary_2_scientific_neg1_is_default_precision() {
        let opts = list_of(&[Term::tuple(vec![atom("scientific"), Term::int(-1)])]);
        let r = bif_float_to_binary_2_inner(flt(1.0), opts).unwrap();
        assert_eq!(bin_str(&r), "1.000000e+00");
    }

    #[test]
    fn float_to_list_2_scientific_neg10_is_default_precision() {
        // Any negative value acts as default-precision (6) in OTP via glibc printf.
        // Use 2.71 (Euler's number approx) -- not close enough to any named constant.
        let opts = list_of(&[Term::tuple(vec![atom("scientific"), Term::int(-10)])]);
        let r = bif_float_to_list_2_inner(flt(2.71), opts).unwrap();
        assert_eq!(charlist_to_string(&r), "2.710000e+00");
    }

    /// OTP raises badarg for `{decimals, N}` where N >= 254 because the 256-byte
    /// fixed output buffer in `do_float_to_charbuf` overflows. Verified OTP 29.0.5:
    /// `float_to_list(1.0, [{decimals, 253}])` -> ok (255 chars);
    /// `float_to_list(1.0, [{decimals, 254}])` -> badarg.
    #[test]
    fn float_to_list_2_decimals_253_is_ok() {
        let opts = list_of(&[Term::tuple(vec![atom("decimals"), Term::int(253)])]);
        let r = bif_float_to_list_2_inner(flt(1.0), opts).unwrap();
        let s = charlist_to_string(&r);
        // "1." followed by 253 zeros = 255 chars.
        assert_eq!(s.len(), 255);
        assert!(s.starts_with("1.000"));
    }

    #[test]
    fn float_to_list_2_decimals_254_is_badarg() {
        let opts = list_of(&[Term::tuple(vec![atom("decimals"), Term::int(254)])]);
        let r = bif_float_to_list_2_inner(flt(1.0), opts);
        assert!(
            r.is_err(),
            "decimals=254 must raise badarg (OTP 256-byte buffer limit)"
        );
    }

    #[test]
    fn float_to_binary_2_decimals_254_is_badarg() {
        let opts = list_of(&[Term::tuple(vec![atom("decimals"), Term::int(254)])]);
        let r = bif_float_to_binary_2_inner(flt(1.0), opts);
        assert!(
            r.is_err(),
            "decimals=254 must raise badarg (OTP 256-byte buffer limit)"
        );
    }

    /// OTP raises badarg for `{scientific, N}` where N >= 250. Verified OTP 29.0.5:
    /// `float_to_list(1.0, [{scientific, 249}])` -> ok (255 chars);
    /// `float_to_list(1.0, [{scientific, 250}])` -> badarg.
    #[test]
    fn float_to_list_2_scientific_249_is_ok() {
        let opts = list_of(&[Term::tuple(vec![atom("scientific"), Term::int(249)])]);
        let r = bif_float_to_list_2_inner(flt(1.0), opts).unwrap();
        let s = charlist_to_string(&r);
        // "1." + 249 zeros + "e+00" = 255 chars.
        assert_eq!(s.len(), 255);
    }

    #[test]
    fn float_to_list_2_scientific_250_is_badarg() {
        let opts = list_of(&[Term::tuple(vec![atom("scientific"), Term::int(250)])]);
        let r = bif_float_to_list_2_inner(flt(1.0), opts);
        assert!(
            r.is_err(),
            "scientific=250 must raise badarg (OTP 256-byte buffer limit)"
        );
    }

    #[test]
    fn float_to_binary_2_scientific_250_is_badarg() {
        let opts = list_of(&[Term::tuple(vec![atom("scientific"), Term::int(250)])]);
        let r = bif_float_to_binary_2_inner(flt(1.0), opts);
        assert!(
            r.is_err(),
            "scientific=250 must raise badarg (OTP 256-byte buffer limit)"
        );
    }

    // ---- list_to_float/1 ----

    fn charlist(s: &str) -> Term {
        let mut t = Term::nil();
        for ch in s.chars().rev() {
            t = Term::cons(Term::int(ch as i64), t);
        }
        t
    }

    #[test]
    fn list_to_float_1_decimal() {
        let r = bif_list_to_float_1_inner(charlist("2.71")).unwrap();
        match r.into_repr_owned() {
            ReprOwned::Float(v) => assert!((v - 2.71).abs() < f64::EPSILON),
            _ => panic!(),
        }
    }

    #[test]
    fn list_to_float_1_scientific_round_trips() {
        let r = bif_list_to_float_1_inner(charlist("2.2017764e+0")).unwrap();
        match r.into_repr_owned() {
            ReprOwned::Float(v) => assert!((v - 2.2017764).abs() < 1e-9),
            _ => panic!(),
        }
    }

    #[test]
    fn list_to_float_1_negative_with_exponent() {
        let r = bif_list_to_float_1_inner(charlist("-1.5e-5")).unwrap();
        match r.into_repr_owned() {
            ReprOwned::Float(v) => assert!((v - (-1.5e-5)).abs() < 1e-20),
            _ => panic!(),
        }
    }

    #[test]
    fn list_to_float_1_rejects_no_decimal() {
        let r = bif_list_to_float_1_inner(charlist("3"));
        assert!(r.is_err());
    }

    #[test]
    fn list_to_float_1_rejects_no_fraction() {
        let r = bif_list_to_float_1_inner(charlist("3."));
        assert!(r.is_err());
    }

    #[test]
    fn list_to_float_1_rejects_empty() {
        let r = bif_list_to_float_1_inner(Term::nil());
        assert!(r.is_err());
    }

    #[test]
    fn list_to_float_1_rejects_non_ascii() {
        let r = bif_list_to_float_1_inner(charlist("\u{0100}"));
        assert!(r.is_err());
    }

    #[test]
    fn float_to_list_then_list_to_float_round_trips_short() {
        let opts = list_of(&[atom("short")]);
        let formatted = bif_float_to_list_2_inner(flt(123456.789), opts).unwrap();
        let r = bif_list_to_float_1_inner(formatted).unwrap();
        match r.into_repr_owned() {
            ReprOwned::Float(v) => assert!((v - 123456.789).abs() < 1e-9),
            _ => panic!(),
        }
    }

    // ---- binary_to_integer/{1,2} ----

    #[test]
    fn binary_to_integer_1_decimal() {
        let r = bif_binary_to_integer_1_inner(bin("123")).unwrap();
        assert!(matches!(r.view(), ReprView::Int(123)));
    }

    #[test]
    fn binary_to_integer_1_negative() {
        let r = bif_binary_to_integer_1_inner(bin("-99")).unwrap();
        assert!(matches!(r.view(), ReprView::Int(-99)));
    }

    #[test]
    fn binary_to_integer_1_positive_sign() {
        let r = bif_binary_to_integer_1_inner(bin("+42")).unwrap();
        assert!(matches!(r.view(), ReprView::Int(42)));
    }

    #[test]
    fn binary_to_integer_1_empty_is_badarg() {
        let r = bif_binary_to_integer_1_inner(bin(""));
        assert!(r.is_err());
    }

    #[test]
    fn binary_to_integer_1_just_sign_is_badarg() {
        let r = bif_binary_to_integer_1_inner(bin("-"));
        assert!(r.is_err());
    }

    #[test]
    fn binary_to_integer_1_non_digit_is_badarg() {
        let r = bif_binary_to_integer_1_inner(bin("12a"));
        assert!(r.is_err());
    }

    #[test]
    fn binary_to_integer_1_non_binary_is_badarg() {
        let r = bif_binary_to_integer_1_inner(Term::int(42));
        assert!(r.is_err());
    }

    #[test]
    fn binary_to_integer_2_base_16_uppercase() {
        let r = bif_binary_to_integer_2_inner(bin("3FF"), Term::int(16)).unwrap();
        assert!(matches!(r.view(), ReprView::Int(1023)));
    }

    #[test]
    fn binary_to_integer_2_base_16_lowercase() {
        let r = bif_binary_to_integer_2_inner(bin("3ff"), Term::int(16)).unwrap();
        assert!(matches!(r.view(), ReprView::Int(1023)));
    }

    #[test]
    fn binary_to_integer_2_base_2() {
        let r = bif_binary_to_integer_2_inner(bin("101"), Term::int(2)).unwrap();
        assert!(matches!(r.view(), ReprView::Int(5)));
    }

    #[test]
    fn binary_to_integer_2_invalid_digit_for_base_is_badarg() {
        let r = bif_binary_to_integer_2_inner(bin("12"), Term::int(2));
        assert!(r.is_err());
    }

    #[test]
    fn binary_to_integer_2_bad_base_is_badarg() {
        let r = bif_binary_to_integer_2_inner(bin("10"), Term::int(99));
        assert!(r.is_err());
    }

    #[test]
    fn binary_to_integer_1_overflows_to_bigint() {
        let r = bif_binary_to_integer_1_inner(bin("1180591620717411303424")).unwrap();
        match r.into_repr_owned() {
            ReprOwned::BigInt(_) => {}
            other => panic!("expected BigInt, got {other:?}"),
        }
    }

    #[test]
    fn binary_to_integer_1_i64_min_round_trip() {
        let r = bif_binary_to_integer_1_inner(bin("-9223372036854775808")).unwrap();
        match r.into_repr_owned() {
            ReprOwned::Int(n) => assert_eq!(n, i64::MIN),
            ReprOwned::BigInt(b) => {
                use num_traits::cast::ToPrimitive;
                assert_eq!(b.to_i64(), Some(i64::MIN));
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    // ref_to_list / pid_to_list / port_to_list moved to process.rs and
    // are now process-BIFs reading the local node atom from
    // ProcessTable. Their tests live alongside in process.rs.

    // -----------------------------------------------------------------------
    // OTP 27+ code:* coverage BIF stubs
    //
    // These tests pin the return values of the six coverage stubs at the
    // BIF-body level (without a scheduler or interpreter).  The critical
    // invariant is `coverage_support/0 -> false`; the remaining tests ensure
    // the other stubs match a no-native-coverage OTP runtime -- `get_coverage`
    // and `reset_coverage` badarg, `set_coverage_mode` badargs an invalid mode.
    // The full loaded-vs-unloaded fidelity is exercised through the real
    // interp intercept in `dispatch_code_bif_coverage_bifs_match_non_native_otp`
    // (dreamvm-interp), which has code-server context this layer lacks.
    // -----------------------------------------------------------------------

    /// `code:coverage_support/0` MUST return the atom `false`.
    ///
    /// This is the gate that routes `cover.erl:has_native_coverage/0` to the
    /// existing form-patch path.  A regression here -- returning `true` -- would
    /// cause `cover.erl` to assume a native substrate that DREAM does not have,
    /// breaking the entire coverage tool.
    ///
    /// OTP source: `erts/emulator/beam/erl_bif_coverage.c:40-47`.
    #[test]
    fn coverage_support_0_returns_false_atom() {
        let result = bif_code_coverage_support_0_inner().unwrap();
        match result.view() {
            ReprView::Atom(a) => assert_eq!(
                a.atom().as_str(),
                "false",
                "code:coverage_support/0 must return the atom `false` to route \
                 cover.erl to its form-patch fallback path"
            ),
            other => panic!("code:coverage_support/0 must return atom `false`, got {other:?}"),
        }
    }

    /// `code:get_coverage_mode/0` returns the atom `none`.
    ///
    /// OTP source: `erts/emulator/beam/erl_bif_coverage.c:100-120`.
    #[test]
    fn get_coverage_mode_0_returns_none() {
        let result = bif_code_get_coverage_mode_0_inner().unwrap();
        match result.view() {
            ReprView::Atom(a) => assert_eq!(a.atom().as_str(), "none"),
            other => panic!("expected atom `none`, got {other:?}"),
        }
    }

    /// `code:get_coverage_mode/1` returns `none` for an atom, `badarg` for a
    /// non-atom (OTP's `is_not_atom` guard).
    ///
    /// OTP source: `erts/emulator/beam/erl_bif_coverage.c:123-159`.
    #[test]
    fn get_coverage_mode_1_none_for_atom_badarg_for_non_atom() {
        let result = bif_code_get_coverage_mode_1_inner(atom("kernel")).unwrap();
        match result.view() {
            ReprView::Atom(a) => assert_eq!(a.atom().as_str(), "none"),
            other => panic!("expected atom `none`, got {other:?}"),
        }
        assert!(
            bif_code_get_coverage_mode_1_inner(Term::from(123_i64)).is_err(),
            "code:get_coverage_mode/1 on a non-atom must raise badarg (OTP)"
        );
    }

    /// `code:get_coverage/2` raises `badarg`.
    ///
    /// OTP returns data only for a module loaded with coverage instrumentation;
    /// a NONE-mode (or absent) module badargs -- and DREAM never instruments.
    ///
    /// OTP source: `erts/emulator/beam/erl_bif_coverage.c:407-441`.
    #[test]
    fn get_coverage_2_badargs() {
        let result = bif_code_get_coverage_2_inner(atom("function"), atom("kernel"));
        assert!(
            result.is_err(),
            "code:get_coverage/2 must raise badarg (no instrumented module can \
             exist in DREAM), got {result:?}"
        );
    }

    /// `code:reset_coverage/1` raises `badarg`.
    ///
    /// OTP resets only a module whose coverage mode != NONE; the NONE-mode (or
    /// absent) case badargs -- and DREAM never instruments.
    ///
    /// OTP source: `erts/emulator/beam/erl_bif_coverage.c:443-484`.
    #[test]
    fn reset_coverage_1_badargs() {
        let result = bif_code_reset_coverage_1_inner(atom("kernel"));
        assert!(
            result.is_err(),
            "code:reset_coverage/1 must raise badarg (no instrumented module can \
             exist in DREAM), got {result:?}"
        );
    }

    /// `code:set_coverage_mode/1` returns `none` (previous mode) for a valid
    /// mode atom and `badarg` for anything else.
    ///
    /// OTP source: `erts/emulator/beam/erl_bif_coverage.c:50-96`; spec
    /// `lib/kernel/src/code.erl:2318-2322`.
    #[test]
    fn set_coverage_mode_1_none_for_valid_mode_badarg_otherwise() {
        for mode in [
            "none",
            "function",
            "function_counters",
            "line",
            "line_counters",
        ] {
            let result = bif_code_set_coverage_mode_1_inner(atom(mode)).unwrap();
            match result.view() {
                ReprView::Atom(a) => assert_eq!(a.atom().as_str(), "none"),
                other => {
                    panic!("set_coverage_mode({mode}) previous-mode must be `none`, got {other:?}")
                }
            }
        }
        assert!(
            bif_code_set_coverage_mode_1_inner(atom("garbage_xyz")).is_err(),
            "code:set_coverage_mode/1 on an invalid mode must raise badarg (OTP)"
        );
        assert!(
            bif_code_set_coverage_mode_1_inner(Term::from(123_i64)).is_err(),
            "code:set_coverage_mode/1 on a non-atom must raise badarg (OTP)"
        );
    }

    // ---- erlang:system_flag/2 ----
    //
    // These tests exercise the BIF layer in isolation (no scheduler running).
    // They verify that each flag:
    //   (a) returns the prior value on set, and
    //   (b) accepts valid values and rejects invalid ones with badarg.
    //
    // GC-default flags write through an explicit per-VM store. Tests retain a
    // handle across calls so return-prior semantics are exercised without
    // sharing state with sibling tests.
    //
    // OTP source: erts/emulator/beam/bif.c::system_flag_2.

    // -- fullsweep_after --

    #[test]
    fn system_flag_fullsweep_after_returns_prior_and_clamps() {
        let store = std::sync::Arc::new(dreamvm_process::SpawnDefaultsStore::new());
        let original = store.get().fullsweep_after;

        // Set a known value; prior must equal the original.
        let a1 = atom("fullsweep_after");
        let prior = sysflag_on(std::sync::Arc::clone(&store), a1.clone(), Term::int(42)).unwrap();
        assert_eq!(
            prior,
            Term::int(original as i64),
            "prior != original before first set"
        );

        // A second set must return the value we just wrote.
        let prior2 = sysflag_on(std::sync::Arc::clone(&store), a1.clone(), Term::int(100)).unwrap();
        assert_eq!(prior2, Term::int(42), "prior != 42 on second set");

        // Values beyond u16::MAX are clamped to u16::MAX (65535).
        let prior3 = sysflag_on(
            std::sync::Arc::clone(&store),
            a1.clone(),
            Term::int(999_999),
        )
        .unwrap();
        assert_eq!(prior3, Term::int(100), "prior != 100 on third set");
        let after_clamp = store.get().fullsweep_after;
        assert_eq!(
            after_clamp,
            u16::MAX as u32,
            "large value was not clamped to u16::MAX"
        );
    }

    #[test]
    fn system_flag_fullsweep_after_rejects_negative() {
        let r = sysflag(atom("fullsweep_after"), Term::int(-1));
        assert!(r.is_err(), "negative fullsweep_after must be badarg");
    }

    // -- min_heap_size --

    #[test]
    fn system_flag_min_heap_size_returns_prior() {
        let store = std::sync::Arc::new(dreamvm_process::SpawnDefaultsStore::new());
        let original = store.get().min_heap_size;
        let a = atom("min_heap_size");

        let prior = sysflag_on(std::sync::Arc::clone(&store), a.clone(), Term::int(512)).unwrap();
        assert_eq!(
            prior,
            Term::int(original as i64),
            "prior must equal original"
        );

        let prior2 = sysflag_on(store, a.clone(), Term::int(1024)).unwrap();
        assert_eq!(prior2, Term::int(512), "prior must be 512 after first set");
    }

    #[test]
    fn system_flag_min_heap_size_rejects_negative() {
        let r = sysflag(atom("min_heap_size"), Term::int(-1));
        assert!(r.is_err(), "negative min_heap_size must be badarg");
    }

    #[test]
    fn system_flag_and_subsequent_spawn_are_isolated_per_vm() {
        let a = std::sync::Arc::new(dreamvm_process::SpawnDefaultsStore::new());
        let b = std::sync::Arc::new(dreamvm_process::SpawnDefaultsStore::new());
        let default_min = dreamvm_process::SpawnDefaults::default().min_heap_size;

        let prior = sysflag_on(
            std::sync::Arc::clone(&a),
            atom("min_heap_size"),
            Term::int(777),
        )
        .unwrap();
        assert_eq!(prior, Term::int(default_min as i64));
        assert_eq!(a.get().min_heap_size, 777);
        assert_eq!(b.get().min_heap_size, default_min);

        let atoms_a = std::sync::Arc::new(dreamvm_atom_table::AtomTable::default());
        let atoms_b = std::sync::Arc::new(dreamvm_atom_table::AtomTable::default());
        let mut table_a = dreamvm_process::ProcessTable::new_with_spawn_defaults(atoms_a, a);
        let mut table_b = dreamvm_process::ProcessTable::new_with_spawn_defaults(atoms_b, b);
        let pid_a = table_a.spawn(dreamvm_process::SpawnOpts::default());
        let pid_b = table_b.spawn(dreamvm_process::SpawnOpts::default());

        assert_eq!(table_a.get(&pid_a).unwrap().flags.min_heap_size, 777);
        assert_eq!(
            table_b.get(&pid_b).unwrap().flags.min_heap_size,
            default_min
        );
    }

    // -- min_bin_vheap_size --

    #[test]
    fn system_flag_min_bin_vheap_size_returns_prior() {
        let store = std::sync::Arc::new(dreamvm_process::SpawnDefaultsStore::new());
        let original = store.get().min_bin_vheap_size;
        let a = atom("min_bin_vheap_size");

        let prior = sysflag_on(std::sync::Arc::clone(&store), a.clone(), Term::int(256)).unwrap();
        assert_eq!(
            prior,
            Term::int(original as i64),
            "prior must equal original"
        );
        assert_eq!(store.get().min_bin_vheap_size, 376);

        let prior2 =
            sysflag_on(std::sync::Arc::clone(&store), a.clone(), Term::int(50_000)).unwrap();
        assert_eq!(
            prior2,
            Term::int(376),
            "the prior is the heap-table ceiling after the first set",
        );
        assert_eq!(store.get().min_bin_vheap_size, 75_113);
    }

    #[test]
    fn system_flag_min_bin_vheap_size_rejects_negative() {
        let r = sysflag(atom("min_bin_vheap_size"), Term::int(-1));
        assert!(r.is_err(), "negative min_bin_vheap_size must be badarg");
    }

    // -- backtrace_depth --

    #[test]
    fn system_flag_backtrace_depth_returns_prior_and_caps_at_128() {
        let store = std::sync::Arc::new(dreamvm_process::SpawnDefaultsStore::new());
        let original = store.get().backtrace_depth;
        let a = atom("backtrace_depth");

        let prior = sysflag_on(std::sync::Arc::clone(&store), a.clone(), Term::int(16)).unwrap();
        assert_eq!(
            prior,
            Term::int(original as i64),
            "prior must equal original (8)"
        );

        // Values above 128 (MAX_BACKTRACE_SIZE) must be capped.
        let prior2 = sysflag_on(std::sync::Arc::clone(&store), a.clone(), Term::int(200)).unwrap();
        assert_eq!(prior2, Term::int(16), "prior must be 16");
        let after_cap = store.get().backtrace_depth;
        assert_eq!(after_cap, 128, "depth above 128 must be capped at 128");
    }

    #[test]
    fn system_flag_backtrace_depth_rejects_negative() {
        let r = sysflag(atom("backtrace_depth"), Term::int(-1));
        assert!(r.is_err(), "negative backtrace_depth must be badarg");
    }

    // -- max_heap_size --
    //
    // Differential contract captured live from OTP 29.0.5
    // (`erlang:system_flag(max_heap_size, V)`):
    //   default prior = #{error_logger => true, include_shared_binaries =>
    //                     false, kill => true, size => 0}
    //   integer form stores size + resets flags to kill=true,error_logger=true;
    //   map form stores size + each present flag; `size` below the current
    //   min_heap_size floor (nonzero) -> badarg; a map with no size -> badarg.

    /// Build the OTP 4-key prior map for comparison.
    fn mhs_map(size: i64, kill: bool, log: bool, incl: bool) -> Term {
        let b = |v: bool| if v { atom("true") } else { atom("false") };
        Term::map_from_pairs(vec![
            (atom("size"), Term::int(size)),
            (atom("kill"), b(kill)),
            (atom("error_logger"), b(log)),
            (atom("include_shared_binaries"), b(incl)),
        ])
    }

    #[test]
    fn system_flag_max_heap_size_stores_and_returns_prior_map() {
        let store = std::sync::Arc::new(dreamvm_process::SpawnDefaultsStore::new());
        // Integer + map forms exercised sequentially in one test: they write the
        // same store fields, so keeping them in one test makes the state
        // transition easy to read.
        // Normalise to the OTP VM default so the first prior is deterministic
        // regardless of ordering effects from other tests on the shared global.
        store.with_mut(|d| {
            d.max_heap_size = 0;
            d.max_heap_size_kill = true;
            d.max_heap_size_error_logger = true;
            d.max_heap_size_include_shared_binaries = false;
        });
        let a = atom("max_heap_size");

        // Integer form: prior is the VM default map (size 0, kill+log on, incl
        // off), byte-matching OTP 29.0.5's default prior value.
        let prior =
            sysflag_on(std::sync::Arc::clone(&store), a.clone(), Term::int(10_000)).unwrap();
        assert_eq!(
            prior,
            mhs_map(0, true, true, false),
            "default prior map must match OTP 29"
        );

        // The stored size is reflected on the next set (integer form resets
        // kill/error_logger to true).
        let prior2 = sysflag_on(std::sync::Arc::clone(&store), a.clone(), Term::int(0)).unwrap();
        assert_eq!(
            prior2,
            mhs_map(10_000, true, true, false),
            "prior must reflect the stored size 10000"
        );

        // Map form with kill=false, error_logger=true stores size + flags.
        let map_val = Term::map_from_pairs(vec![
            (atom("size"), Term::int(20_000)),
            (atom("kill"), atom("false")),
            (atom("error_logger"), atom("true")),
        ]);
        let _ = sysflag_on(std::sync::Arc::clone(&store), a.clone(), map_val).unwrap();
        let prior3 = sysflag_on(store, a.clone(), Term::int(0)).unwrap();
        assert_eq!(
            prior3,
            mhs_map(20_000, false, true, false),
            "map form must store size + kill/error_logger flags"
        );
    }

    #[test]
    fn system_flag_max_heap_size_rejects_below_min_heap_floor() {
        // size = 5 is nonzero and below the default min_heap_size (233) -> badarg,
        // matching OTP's `size < H_MIN_SIZE && size != 0` check.
        let r = sysflag(atom("max_heap_size"), Term::int(5));
        assert!(
            r.is_err(),
            "max_heap_size below min_heap floor must be badarg"
        );
    }

    #[test]
    fn system_flag_max_heap_size_rejects_negative_and_missing_size() {
        assert!(
            sysflag(atom("max_heap_size"), Term::int(-1)).is_err(),
            "negative max_heap_size must be badarg"
        );
        // Map without the mandatory `size` key -> badarg.
        let no_size = Term::map_from_pairs(vec![(atom("kill"), atom("true"))]);
        assert!(
            sysflag(atom("max_heap_size"), no_size).is_err(),
            "max_heap_size map without size must be badarg"
        );
        // A flag value that is neither true nor false -> badarg.
        let bad_flag = Term::map_from_pairs(vec![
            (atom("size"), Term::int(1000)),
            (atom("kill"), atom("maybe")),
        ]);
        assert!(
            sysflag(atom("max_heap_size"), bad_flag).is_err(),
            "non-boolean flag value must be badarg"
        );
    }

    // -- outstanding_system_requests_limit --
    //
    // Live OTP 29.0.5: default prior = 64; range 1..=134_217_727
    // (ERTS_MAX_PROCESSES); 0 / -1 / 134_217_728 -> badarg.

    #[test]
    fn system_flag_outstanding_system_requests_limit() {
        let a = atom("outstanding_system_requests_limit");

        // Bounds: 0 / -1 / ERTS_MAX_PROCESSES+1 -> badarg; the max is accepted.
        assert!(
            sysflag(a.clone(), Term::int(0)).is_err(),
            "0 must be badarg"
        );
        assert!(
            sysflag(a.clone(), Term::int(-1)).is_err(),
            "-1 must be badarg"
        );
        assert!(
            sysflag(a.clone(), Term::int(134_217_728)).is_err(),
            "ERTS_MAX_PROCESSES+1 must be badarg"
        );
        assert!(
            sysflag(a.clone(), Term::int(134_217_727)).is_ok(),
            "ERTS_MAX_PROCESSES must be accepted"
        );

        // Store/prior: set 100, then a second set returns the stored 100.
        let prior = sysflag(a.clone(), Term::int(100)).unwrap();
        match prior.view() {
            ReprView::Int(n) => assert!(n >= 1, "prior must be a positive integer"),
            _ => panic!("prior must be an integer, got {:?}", prior),
        }
        let prior2 = sysflag(a.clone(), Term::int(64)).unwrap();
        assert_eq!(prior2, Term::int(100), "prior must reflect stored 100");

        // Restore the default.
        let _ = sysflag(a, Term::int(64));
    }

    #[test]
    fn stored_system_flags_are_isolated_per_vm() {
        let vm_a = std::sync::Arc::new(crate::vm_registries::VmRegistries::new());
        let vm_b = std::sync::Arc::new(crate::vm_registries::VmRegistries::new());

        assert!(
            sysflag_on_vm(
                std::sync::Arc::clone(&vm_a),
                atom("error_logger"),
                atom("false"),
            )
            .is_err(),
            "pinned OTP rejects the removed error_logger system flag"
        );

        let prior_limit_a = sysflag_on_vm(
            std::sync::Arc::clone(&vm_a),
            atom("outstanding_system_requests_limit"),
            Term::int(100),
        )
        .unwrap();
        let prior_limit_b = sysflag_on_vm(
            std::sync::Arc::clone(&vm_b),
            atom("outstanding_system_requests_limit"),
            Term::int(200),
        )
        .unwrap();
        assert_eq!(prior_limit_a, Term::int(64));
        assert_eq!(prior_limit_b, Term::int(64));

        // A fresh VM boots with the kernel `logger` process as its system
        // logger, and `undefined` is the value `logger_proxy` writes when it
        // gives the role up -- so the swap reports `logger` first, then
        // whatever the previous swap stored.
        let prior_system_logger = sysflag_on_vm(
            std::sync::Arc::clone(&vm_a),
            atom("system_logger"),
            atom("undefined"),
        )
        .unwrap();
        assert_eq!(prior_system_logger, atom("logger"));
        // Only `logger`, `undefined`, and a local pid are accepted; the
        // A `{file, _}` destination is invalid for the system logger.
        assert!(
            sysflag_on_vm(
                std::sync::Arc::clone(&vm_a),
                atom("system_logger"),
                Term::tuple(vec![atom("file"), bin("system.log")]),
            )
            .is_err(),
            "system_logger rejects everything outside logger | undefined | local pid"
        );

        let prior_topology_a = sysflag_on_vm(
            vm_a,
            atom("cpu_topology"),
            Term::cons(atom("node_a"), Term::nil()),
        )
        .unwrap();
        let prior_topology_b = sysflag_on_vm(
            vm_b,
            atom("cpu_topology"),
            Term::cons(atom("node_b"), Term::nil()),
        )
        .unwrap();
        assert_eq!(prior_topology_a, atom("undefined"));
        assert_eq!(prior_topology_b, atom("undefined"));
    }

    // -- trace_control_word --
    //
    // Live OTP 29.0.5: fresh prior = 0; stores + reflected via
    // system_info(trace_control_word); 2^32 and negatives -> badarg;
    // 2^32-1 accepted.

    #[test]
    fn system_flag_trace_control_word_stores_returns_prior_and_bounds() {
        // Store/prior + bounds in one test: both share the process-global TCW
        // cell, so serialising here avoids races.
        let a = atom("trace_control_word");

        // Set 5; the store is reachable via dreamvm_process::trace_control_word()
        // (the read side the interp match-spec lane consumes).
        let _prior = sysflag(a.clone(), Term::int(5)).unwrap();
        assert_eq!(
            dreamvm_process::trace_control_word(),
            5,
            "read side must see the stored TCW"
        );
        // Next set returns the stored 5 as prior and stores the new value.
        let prior2 = sysflag(a.clone(), Term::int(0)).unwrap();
        assert_eq!(prior2, Term::int(5), "prior must reflect stored 5");
        assert_eq!(dreamvm_process::trace_control_word(), 0);

        // Bounds: 2^32-1 accepted; 2^32 and negatives -> badarg.
        assert!(
            sysflag(a.clone(), Term::int(4_294_967_295)).is_ok(),
            "2^32-1 must be accepted"
        );
        assert!(
            sysflag(a.clone(), Term::int(4_294_967_296)).is_err(),
            "2^32 must be badarg"
        );
        assert!(
            sysflag(a.clone(), Term::int(-1)).is_err(),
            "-1 must be badarg"
        );
        // Restore to 0.
        let _ = sysflag(a, Term::int(0));
    }

    // -- time_offset finalize --
    //
    // DREAM runs in multi_time_warp mode -> finalize reports `volatile`
    // (live OTP 29.0.5 in multi_time_warp = volatile).

    #[test]
    fn system_flag_time_offset_finalize_returns_volatile() {
        let r = sysflag(atom("time_offset"), atom("finalize")).unwrap();
        assert_eq!(
            r,
            atom("volatile"),
            "multi_time_warp finalize must be volatile"
        );
    }

    #[test]
    fn system_flag_time_offset_non_finalize_is_badarg() {
        assert!(
            sysflag(atom("time_offset"), atom("garbage")).is_err(),
            "time_offset with a non-finalize value must be badarg"
        );
    }

    // -- scheduler_bind_type --
    //
    // Live OTP 29.0.5 at +S1 (the fallback test configuration, with no
    // OS-affinity binding): every valid bind-type atom is accepted, stored, and
    // the PRIOR order is returned; `system_info(scheduler_bind_type)` reflects
    // the stored value; `default_bind` reads back as
    // `thread_no_node_processor_spread` (OTP's compile-time alias); a non-atom
    // value or an unrecognised atom is badarg. `scheduler_bindings` reads
    // `{unbound}` regardless at N=1, so no real affinity placement is observable.

    // `scheduler_bind_type` is a process-global cell shared with the interp
    // read side (not yet per-VM); serialise this test under `cargo test`.
    static SCHED_BIND_TYPE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[test]
    fn system_flag_scheduler_bind_type_stores_returns_prior_and_normalises_default_bind() {
        // Shares the process-global bind-type cell with the interp read side;
        // hold the dedicated lock so parallel shared-global tests do not
        // interleave, and restore `unbound` on the way out.
        let _guard = SCHED_BIND_TYPE_LOCK.lock().unwrap();
        let a = atom("scheduler_bind_type");

        // Ensure a known baseline: prior is whatever a preceding test left; set
        // to unbound and start from there.
        let _ = sysflag(a.clone(), atom("unbound")).unwrap();
        assert_eq!(
            dreamvm_process::scheduler_bind_type_atom_name(),
            "unbound",
            "read side must see the baseline unbound"
        );

        // Set `spread`; prior is the baseline `unbound`, read reflects `spread`.
        let prior = sysflag(a.clone(), atom("spread")).unwrap();
        assert_eq!(prior, atom("unbound"), "prior must be the baseline unbound");
        assert_eq!(
            dreamvm_process::scheduler_bind_type_atom_name(),
            "spread",
            "read side must see the stored spread"
        );

        // Set `no_spread`; prior must reflect the stored `spread`.
        let prior2 = sysflag(a.clone(), atom("no_spread")).unwrap();
        assert_eq!(prior2, atom("spread"), "prior must reflect stored spread");

        // `default_bind` is accepted and normalised to
        // `thread_no_node_processor_spread` (OTP's compile-time alias): the
        // read-back and the NEXT call's prior both surface the concrete order,
        // never `default_bind`.
        let prior3 = sysflag(a.clone(), atom("default_bind")).unwrap();
        assert_eq!(
            prior3,
            atom("no_spread"),
            "prior must reflect stored no_spread"
        );
        assert_eq!(
            dreamvm_process::scheduler_bind_type_atom_name(),
            "thread_no_node_processor_spread",
            "default_bind must read back as thread_no_node_processor_spread"
        );
        let prior4 = sysflag(a.clone(), atom("unbound")).unwrap();
        assert_eq!(
            prior4,
            atom("thread_no_node_processor_spread"),
            "prior after default_bind must be the normalised concrete order"
        );

        // Every documented concrete type round-trips through store + read.
        for v in [
            "unbound",
            "no_spread",
            "thread_spread",
            "processor_spread",
            "spread",
            "no_node_thread_spread",
            "no_node_processor_spread",
            "thread_no_node_processor_spread",
        ] {
            let _ = sysflag(a.clone(), atom(v)).unwrap();
            assert_eq!(
                dreamvm_process::scheduler_bind_type_atom_name(),
                v,
                "read side must reflect the stored {v}"
            );
        }

        // An unrecognised atom and a non-atom value are both badarg, and the
        // stored value is left unchanged.
        let before = dreamvm_process::scheduler_bind_type_atom_name();
        assert!(
            sysflag(a.clone(), atom("bogus")).is_err(),
            "unrecognised bind-type atom must be badarg"
        );
        assert!(
            sysflag(a.clone(), Term::int(5)).is_err(),
            "non-atom value must be badarg"
        );
        assert_eq!(
            dreamvm_process::scheduler_bind_type_atom_name(),
            before,
            "a badarg call must not mutate the stored bind type"
        );

        // Restore the default for any later test in this binary.
        let _ = sysflag(a, atom("unbound"));
    }

    // -- schedulers_online --

    #[test]
    fn system_flag_schedulers_online_returns_prior_of_one() {
        // The fallback registry has total=1 and online=1. Setting 1 returns the
        // previous stored value.
        let prior = sysflag(atom("schedulers_online"), Term::int(1)).unwrap();
        match prior.view() {
            ReprView::Int(n) => assert!(n >= 1, "prior must be a positive integer"),
            _ => panic!("prior must be an integer, got {:?}", prior),
        }
    }

    #[test]
    fn system_flag_schedulers_online_rejects_zero() {
        let r = sysflag(atom("schedulers_online"), Term::int(0));
        assert!(r.is_err(), "schedulers_online=0 must be badarg");
    }

    #[test]
    fn system_flag_schedulers_online_rejects_negative() {
        let r = sysflag(atom("schedulers_online"), Term::int(-1));
        assert!(r.is_err(), "schedulers_online=-1 must be badarg");
    }

    #[test]
    fn system_flag_schedulers_online_rejects_atom() {
        let r = sysflag(atom("schedulers_online"), atom("bad"));
        assert!(r.is_err(), "schedulers_online=atom must be badarg");
    }

    #[test]
    fn system_flag_schedulers_online_rejects_above_scheduler_count() {
        // OTP's erts_set_schedulers_online (erl_process.c:8245) returns
        // ERTS_SCHDLR_SSPND_EINVAL -> badarg when N > erts_no_schedulers.
        // The fallback registry has a fixed total of one, so any N > 1 must
        // raise badarg rather than being silently accepted.
        let r = sysflag(atom("schedulers_online"), Term::int(2));
        assert!(
            r.is_err(),
            "schedulers_online must not exceed the fallback total"
        );
        let r = sysflag(atom("schedulers_online"), Term::int(64));
        assert!(
            r.is_err(),
            "schedulers_online=64 must exceed the fallback total"
        );
    }

    #[test]
    fn system_flag_schedulers_online_multi_scheduler_store_and_prior() {
        // The N>1 online-count adjustment (#180/#144). Install a slot-scoped
        // VmRegistries with total=4, online=4 (OTP boots online==total) so the
        // BIF validates against the real total and swaps the online cell.
        // `CURRENT_VM` is thread-local and libtest runs each test on its own
        // thread, so this never contaminates tests that fall through to the
        // total=1 fallback registries.
        use std::sync::Arc;
        use std::sync::atomic::Ordering;

        let int_of = |t: Term| match t.view() {
            ReprView::Int(n) => n,
            other => panic!("expected integer, got {other:?}"),
        };

        let vm = Arc::new(crate::vm_registries::VmRegistries::new());
        vm.total_schedulers.store(4, Ordering::Relaxed);
        vm.online_schedulers.store(4, Ordering::Relaxed);
        vm.dirty_cpu_schedulers.store(4, Ordering::Relaxed);
        vm.dirty_cpu_schedulers_online.store(4, Ordering::Relaxed);
        crate::vm_registries::set_current_vm(Arc::clone(&vm));

        // Live OTP 29.0.5 @ +S 4: set 2 -> prior 4; set 1 -> prior 2.
        let prior = sysflag(atom("schedulers_online"), Term::int(2)).unwrap();
        assert_eq!(int_of(prior), 4, "set 2 must return prior 4");
        assert_eq!(
            vm.online_schedulers.load(Ordering::Relaxed),
            2,
            "online cell must now read 2"
        );
        assert_eq!(
            vm.dirty_cpu_schedulers_online.load(Ordering::Relaxed),
            2,
            "dirty compatibility count follows the normal reduction"
        );

        let prior = sysflag(atom("schedulers_online"), Term::int(1)).unwrap();
        assert_eq!(int_of(prior), 2, "set 1 must return prior 2");
        assert_eq!(vm.dirty_cpu_schedulers_online.load(Ordering::Relaxed), 1);

        // Raise back up to the full total: valid (1..=total), prior was 1.
        let prior = sysflag(atom("schedulers_online"), Term::int(4)).unwrap();
        assert_eq!(int_of(prior), 1, "set 4 must return prior 1");
        assert_eq!(vm.online_schedulers.load(Ordering::Relaxed), 4);
        assert_eq!(vm.dirty_cpu_schedulers_online.load(Ordering::Relaxed), 4);

        // Out of range against the real total -> badarg (no mutation).
        assert!(
            sysflag(atom("schedulers_online"), Term::int(5)).is_err(),
            "N > total(4) must be badarg"
        );
        assert!(
            sysflag(atom("schedulers_online"), Term::int(0)).is_err(),
            "0 must be badarg"
        );
        assert!(
            sysflag(atom("schedulers_online"), Term::int(-1)).is_err(),
            "-1 must be badarg"
        );
        assert!(
            sysflag(atom("schedulers_online"), atom("bad")).is_err(),
            "non-integer must be badarg"
        );
        // A rejected request left the online cell untouched.
        assert_eq!(
            vm.online_schedulers.load(Ordering::Relaxed),
            4,
            "badarg must not mutate the online cell"
        );

        crate::vm_registries::clear_current_vm();
    }

    #[test]
    fn system_flag_dirty_cpu_schedulers_online_validates_swaps_and_isolates() {
        use std::sync::Arc;
        use std::sync::atomic::Ordering;

        let int_of = |t: Term| match t.view() {
            ReprView::Int(n) => n,
            other => panic!("expected integer, got {other:?}"),
        };
        let vm = Arc::new(crate::vm_registries::VmRegistries::new());
        vm.total_schedulers.store(4, Ordering::Relaxed);
        vm.online_schedulers.store(3, Ordering::Relaxed);
        vm.dirty_cpu_schedulers.store(4, Ordering::Relaxed);
        vm.dirty_cpu_schedulers_online.store(3, Ordering::Relaxed);

        let prior = sysflag_on_vm(
            Arc::clone(&vm),
            atom("dirty_cpu_schedulers_online"),
            Term::int(2),
        )
        .unwrap();
        assert_eq!(int_of(prior), 3);
        assert_eq!(vm.dirty_cpu_schedulers_online.load(Ordering::Relaxed), 2);

        // The direct dirty setter is bounded by both the fixed dirty total and
        // the current normal online count. Rejections do not mutate state.
        for invalid in [Term::int(0), Term::int(-1), Term::int(4), atom("bad")] {
            assert!(
                sysflag_on_vm(
                    Arc::clone(&vm),
                    atom("dirty_cpu_schedulers_online"),
                    invalid,
                )
                .is_err()
            );
            assert_eq!(vm.dirty_cpu_schedulers_online.load(Ordering::Relaxed), 2);
        }

        let other = Arc::new(crate::vm_registries::VmRegistries::new());
        assert_eq!(
            other.dirty_cpu_schedulers_online.load(Ordering::Relaxed),
            1,
            "an independent VM keeps its own initial compatibility count"
        );
    }

    // -- cpu_topology --

    #[test]
    fn system_flag_cpu_topology_accepts_any_term_and_returns_prior() {
        // First call: prior is `undefined` (the initial default).
        let prior = sysflag(atom("cpu_topology"), atom("undefined")).unwrap();
        // We can't know the exact prior if tests run in any order, but it must
        // be an atom (either `undefined` or whatever a prior test left).
        assert!(
            matches!(prior.view(), ReprView::Atom(_)),
            "cpu_topology prior must be an atom, got {:?}",
            prior,
        );

        // Setting a list value must work too (OTP accepts cpu-topology lists).
        let prior2 = sysflag(atom("cpu_topology"), Term::nil()).unwrap();
        // Prior must be whatever we just set.
        drop(prior2); // just verify it doesn't panic / error

        // Restore to `undefined`.
        let _ = sysflag(atom("cpu_topology"), atom("undefined"));
    }

    // -- microstate_accounting --

    #[test]
    fn system_flag_microstate_accounting_returns_bool_prior() {
        // Disable (or no-op if already false) and read prior.
        let prior = sysflag(atom("microstate_accounting"), atom("false")).unwrap();
        assert!(
            matches!(prior.view(), ReprView::Atom(_)),
            "microstate_accounting prior must be a boolean atom, got {:?}",
            prior,
        );

        // Enable: prior must be false (we just set it to false above).
        let prior2 = sysflag(atom("microstate_accounting"), atom("true")).unwrap();
        assert_eq!(prior2, atom("false"), "prior must be false after disable");

        // `reset` keeps current state (true) and returns prior (true).
        let prior3 = sysflag(atom("microstate_accounting"), atom("reset")).unwrap();
        assert_eq!(
            prior3,
            atom("true"),
            "reset must return prior enabled state"
        );

        // Restore to false.
        let _ = sysflag(atom("microstate_accounting"), atom("false"));
    }

    #[test]
    fn system_flag_microstate_accounting_rejects_invalid_value() {
        let r = sysflag(atom("microstate_accounting"), atom("maybe"));
        assert!(
            r.is_err(),
            "invalid microstate_accounting value must be badarg"
        );
    }

    #[test]
    fn system_flag_microstate_accounting_rejects_integer() {
        let r = sysflag(atom("microstate_accounting"), Term::int(1));
        assert!(
            r.is_err(),
            "integer microstate_accounting value must be badarg"
        );
    }

    // -- scheduler_wall_time --

    // Both scheduler_wall_time stdlib tests toggle the shared VM-fallback
    // enable flag, so they serialise on the ONE crate-shared guard (NOT a local
    // one -- a per-module guard races the scheduler_wall_time/erts_internal flag
    // tests that touch the same global).
    use crate::scheduler_wall_time::SWT_TEST_GUARD as SWT_GUARD;

    #[test]
    fn system_flag_scheduler_wall_time_returns_prior_bool() {
        let _g = SWT_GUARD.lock().unwrap();
        // Disable first; prior is some boolean atom.
        let prior = sysflag(atom("scheduler_wall_time"), atom("false")).unwrap();
        assert!(
            matches!(prior.view(), ReprView::Atom(_)),
            "scheduler_wall_time prior must be a boolean atom, got {prior:?}"
        );

        // Enable: prior must be false (just set to false above).
        let prior2 = sysflag(atom("scheduler_wall_time"), atom("true")).unwrap();
        assert_eq!(prior2, atom("false"), "prior must be false after disable");

        // Disable again: prior must be true (we just enabled).
        let prior3 = sysflag(atom("scheduler_wall_time"), atom("false")).unwrap();
        assert_eq!(prior3, atom("true"), "prior must be true after enable");
    }

    #[test]
    fn system_flag_scheduler_wall_time_rejects_non_boolean() {
        let _g = SWT_GUARD.lock().unwrap();
        assert!(
            sysflag(atom("scheduler_wall_time"), atom("maybe")).is_err(),
            "non-boolean atom value must be badarg"
        );
        assert!(
            sysflag(atom("scheduler_wall_time"), Term::int(1)).is_err(),
            "integer value must be badarg"
        );
        // Leave the flag disabled for sibling tests.
        let _ = sysflag(atom("scheduler_wall_time"), atom("false"));
    }

    // -- unknown flag --

    #[test]
    fn system_flag_unknown_flag_is_badarg() {
        let r = sysflag(atom("no_such_flag_xyz"), Term::int(0));
        assert!(r.is_err(), "unknown system_flag must be badarg");
    }

    #[test]
    fn system_flag_integer_flag_is_badarg() {
        // Flag must be an atom; an integer flag raises badarg.
        let r = sysflag(Term::int(42), Term::int(0));
        assert!(r.is_err(), "integer flag must be badarg");
    }

    #[test]
    fn sequential_tracer_requires_a_live_pid_from_the_current_vm() {
        use dreamvm_process::{ExitReason, ProcessTable, SpawnOpts};
        use std::sync::Arc;

        let vm = Arc::new(crate::vm_registries::VmRegistries::new());
        crate::vm_registries::set_current_vm(vm);
        let mut table = ProcessTable::new(Arc::new(dreamvm_atom_table::AtomTable::default()));
        let caller_key = table.spawn(SpawnOpts::default());
        let caller = table.resident_pid(&caller_key).expect("caller is resident");
        let tracer_key = table.spawn(SpawnOpts::default());
        let tracer = table.resident_pid(&tracer_key).expect("tracer is resident");

        assert!(
            bif_system_flag_2_inner(
                &caller,
                atom("sequential_tracer"),
                Term::pid(tracer.clone()),
                &mut dreamvm_process::ResidentOps::bind(&mut table, None),
            )
            .is_ok()
        );
        assert!(
            bif_system_flag_2_inner(
                &caller,
                atom("sequential_tracer"),
                Term::pid(dreamvm_term::Pid::external(tracer.to_erly())),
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
            bif_system_flag_2_inner(
                &caller,
                atom("sequential_tracer"),
                Term::pid(foreign),
                &mut dreamvm_process::ResidentOps::bind(&mut table, None),
            )
            .is_err(),
            "an internal pid from another VM domain must be rejected"
        );

        table.exit_process(&tracer, ExitReason::Normal);
        assert!(
            bif_system_flag_2_inner(
                &caller,
                atom("sequential_tracer"),
                Term::pid(tracer),
                &mut dreamvm_process::ResidentOps::bind(&mut table, None),
            )
            .is_err(),
            "a dead local pid must not remain eligible as the sequential tracer"
        );

        let _ = bif_system_flag_2_inner(
            &caller,
            atom("sequential_tracer"),
            atom("false"),
            &mut dreamvm_process::ResidentOps::bind(&mut table, None),
        );
        crate::vm_registries::clear_current_vm();
    }

    /// `erlang:system_flag(reset_seq_trace, true)` (what
    /// `seq_trace:reset_trace/0` calls) clears every process's seq_trace token
    /// and returns `true`. OTP `bif.c::system_flag_2` `am_reset_seq_trace`.
    #[test]
    fn system_flag_reset_seq_trace_clears_tokens_and_returns_true() {
        use std::sync::Arc;
        let atom_table = Arc::new(dreamvm_atom_table::AtomTable::default());
        let mut table = dreamvm_process::ProcessTable::new(atom_table);
        let pid = table.spawn(dreamvm_process::SpawnOpts::default());

        // Install a token on the process directly.
        table.get_mut(&pid).unwrap().flags.seq_trace_token =
            Some(dreamvm_process::SeqTraceToken::default());

        // reset_seq_trace -> true, token cleared. The flag VALUE is ignored by
        // OTP on this arm, so any value works.
        let caller = table
            .resident_pid(&pid)
            .expect("spawned pid belongs to this process table");
        let ret = bif_system_flag_2_inner(
            &caller,
            atom("reset_seq_trace"),
            atom("true"),
            &mut dreamvm_process::ResidentOps::bind(&mut table, None),
        )
        .unwrap();
        assert_eq!(ret, atom("true"), "reset_seq_trace returns true");
        assert!(
            table.get(&pid).unwrap().flags.seq_trace_token.is_none(),
            "every process's seq_trace token must be cleared"
        );
    }

    // ---- erlang:delete_element/2 ----

    fn tuple(elems: Vec<Term>) -> Term {
        Term::tuple(elems)
    }

    #[test]
    fn delete_element_removes_middle_element() {
        // delete_element(2, {a, b, c}) -> {a, c}
        let atom_a = Term::atom(erly_symbols::Atom::from_utf8(b"a").unwrap());
        let atom_b = Term::atom(erly_symbols::Atom::from_utf8(b"b").unwrap());
        let atom_c = Term::atom(erly_symbols::Atom::from_utf8(b"c").unwrap());
        let t = tuple(vec![atom_a.clone(), atom_b, atom_c.clone()]);
        let r = bif_delete_element_inner(Term::int(2), t).unwrap();
        assert_eq!(r, tuple(vec![atom_a, atom_c]));
    }

    #[test]
    fn delete_element_removes_first() {
        // delete_element(1, {a, b}) -> {b}
        let atom_a = Term::atom(erly_symbols::Atom::from_utf8(b"a").unwrap());
        let atom_b = Term::atom(erly_symbols::Atom::from_utf8(b"b").unwrap());
        let t = tuple(vec![atom_a, atom_b.clone()]);
        let r = bif_delete_element_inner(Term::int(1), t).unwrap();
        assert_eq!(r, tuple(vec![atom_b]));
    }

    #[test]
    fn delete_element_removes_last() {
        // delete_element(2, {a, b}) -> {a}
        let atom_a = Term::atom(erly_symbols::Atom::from_utf8(b"a").unwrap());
        let atom_b = Term::atom(erly_symbols::Atom::from_utf8(b"b").unwrap());
        let t = tuple(vec![atom_a.clone(), atom_b]);
        let r = bif_delete_element_inner(Term::int(2), t).unwrap();
        assert_eq!(r, tuple(vec![atom_a]));
    }

    #[test]
    fn delete_element_single_element_yields_empty_tuple() {
        // delete_element(1, {x}) -> {}
        let atom_x = Term::atom(erly_symbols::Atom::from_utf8(b"x").unwrap());
        let t = tuple(vec![atom_x]);
        let r = bif_delete_element_inner(Term::int(1), t).unwrap();
        assert_eq!(r, tuple(vec![]));
    }

    #[test]
    fn delete_element_index_zero_is_badarg() {
        let t = tuple(vec![Term::int(1)]);
        assert!(bif_delete_element_inner(Term::int(0), t).is_err());
    }

    #[test]
    fn delete_element_index_out_of_range_is_badarg() {
        let t = tuple(vec![Term::int(1), Term::int(2)]);
        assert!(bif_delete_element_inner(Term::int(3), t).is_err());
    }

    #[test]
    fn delete_element_non_integer_index_is_badarg() {
        let t = tuple(vec![Term::int(1)]);
        let a = Term::atom(erly_symbols::Atom::from_utf8(b"wat").unwrap());
        assert!(bif_delete_element_inner(a, t).is_err());
    }

    #[test]
    fn delete_element_non_tuple_second_arg_is_badarg() {
        assert!(bif_delete_element_inner(Term::int(1), Term::int(99)).is_err());
    }

    // ---- erlang:insert_element/3 ----

    #[test]
    fn insert_element_inserts_at_front() {
        // insert_element(1, {b, c}, a) -> {a, b, c}
        let atom_a = Term::atom(erly_symbols::Atom::from_utf8(b"a").unwrap());
        let atom_b = Term::atom(erly_symbols::Atom::from_utf8(b"b").unwrap());
        let atom_c = Term::atom(erly_symbols::Atom::from_utf8(b"c").unwrap());
        let t = tuple(vec![atom_b.clone(), atom_c.clone()]);
        let r = bif_insert_element_inner(Term::int(1), t, atom_a.clone()).unwrap();
        assert_eq!(r, tuple(vec![atom_a, atom_b, atom_c]));
    }

    #[test]
    fn insert_element_inserts_in_middle() {
        // insert_element(2, {a, c}, b) -> {a, b, c}
        let atom_a = Term::atom(erly_symbols::Atom::from_utf8(b"a").unwrap());
        let atom_b = Term::atom(erly_symbols::Atom::from_utf8(b"b").unwrap());
        let atom_c = Term::atom(erly_symbols::Atom::from_utf8(b"c").unwrap());
        let t = tuple(vec![atom_a.clone(), atom_c.clone()]);
        let r = bif_insert_element_inner(Term::int(2), t, atom_b.clone()).unwrap();
        assert_eq!(r, tuple(vec![atom_a, atom_b, atom_c]));
    }

    #[test]
    fn insert_element_appends_at_size_plus_one() {
        // insert_element(3, {a, b}, c) -> {a, b, c}
        let atom_a = Term::atom(erly_symbols::Atom::from_utf8(b"a").unwrap());
        let atom_b = Term::atom(erly_symbols::Atom::from_utf8(b"b").unwrap());
        let atom_c = Term::atom(erly_symbols::Atom::from_utf8(b"c").unwrap());
        let t = tuple(vec![atom_a.clone(), atom_b.clone()]);
        let r = bif_insert_element_inner(Term::int(3), t, atom_c.clone()).unwrap();
        assert_eq!(r, tuple(vec![atom_a, atom_b, atom_c]));
    }

    #[test]
    fn insert_element_into_empty_tuple() {
        // insert_element(1, {}, x) -> {x}
        let atom_x = Term::atom(erly_symbols::Atom::from_utf8(b"x").unwrap());
        let t = tuple(vec![]);
        let r = bif_insert_element_inner(Term::int(1), t, atom_x.clone()).unwrap();
        assert_eq!(r, tuple(vec![atom_x]));
    }

    #[test]
    fn insert_element_index_zero_is_badarg() {
        let t = tuple(vec![Term::int(1)]);
        assert!(bif_insert_element_inner(Term::int(0), t, Term::int(99)).is_err());
    }

    #[test]
    fn insert_element_index_beyond_size_plus_one_is_badarg() {
        // Size is 2; index 4 is out of range.
        let t = tuple(vec![Term::int(1), Term::int(2)]);
        assert!(bif_insert_element_inner(Term::int(4), t, Term::int(99)).is_err());
    }

    #[test]
    fn insert_element_non_integer_index_is_badarg() {
        let t = tuple(vec![Term::int(1)]);
        let a = Term::atom(erly_symbols::Atom::from_utf8(b"oops").unwrap());
        assert!(bif_insert_element_inner(a, t, Term::int(0)).is_err());
    }

    #[test]
    fn insert_element_non_tuple_second_arg_is_badarg() {
        assert!(bif_insert_element_inner(Term::int(1), Term::int(42), Term::int(0)).is_err());
    }

    // ---- erlang:append_element/2 ----

    #[test]
    fn append_element_appends_to_pair() {
        // append_element({a, b}, c) -> {a, b, c}
        let atom_a = Term::atom(erly_symbols::Atom::from_utf8(b"a").unwrap());
        let atom_b = Term::atom(erly_symbols::Atom::from_utf8(b"b").unwrap());
        let atom_c = Term::atom(erly_symbols::Atom::from_utf8(b"c").unwrap());
        let t = tuple(vec![atom_a.clone(), atom_b.clone()]);
        let r = bif_append_element_inner(t, atom_c.clone()).unwrap();
        assert_eq!(r, tuple(vec![atom_a, atom_b, atom_c]));
    }

    #[test]
    fn append_element_onto_empty_tuple() {
        // append_element({}, x) -> {x}
        let atom_x = Term::atom(erly_symbols::Atom::from_utf8(b"x").unwrap());
        let t = tuple(vec![]);
        let r = bif_append_element_inner(t, atom_x.clone()).unwrap();
        assert_eq!(r, tuple(vec![atom_x]));
    }

    #[test]
    fn append_element_non_tuple_first_arg_is_badarg() {
        // append_element(notatuple, x) -> badarg
        let atom_x = Term::atom(erly_symbols::Atom::from_utf8(b"x").unwrap());
        let notatuple = Term::atom(erly_symbols::Atom::from_utf8(b"notatuple").unwrap());
        assert!(bif_append_element_inner(notatuple, atom_x).is_err());
    }

    // ---- binary_to_float/1 ----

    #[test]
    fn binary_to_float_basic_decimal() {
        // 3.25 -- avoids clippy::approx_constant (3.14 ~= PI).
        let r = bif_binary_to_float_inner(bin("3.25")).unwrap();
        match r.into_repr_owned() {
            ReprOwned::Float(f) => assert!((f - 3.25f64).abs() < 1e-10),
            other => panic!("expected Float, got {other:?}"),
        }
    }

    #[test]
    fn binary_to_float_negative() {
        let r = bif_binary_to_float_inner(bin("-2.5")).unwrap();
        match r.into_repr_owned() {
            ReprOwned::Float(f) => assert!((f - (-2.5f64)).abs() < 1e-10),
            other => panic!("expected Float, got {other:?}"),
        }
    }

    #[test]
    fn binary_to_float_with_exponent() {
        let r = bif_binary_to_float_inner(bin("1.0e2")).unwrap();
        match r.into_repr_owned() {
            ReprOwned::Float(f) => assert!((f - 100.0f64).abs() < 1e-10),
            other => panic!("expected Float, got {other:?}"),
        }
    }

    #[test]
    fn binary_to_float_negative_exponent() {
        let r = bif_binary_to_float_inner(bin("1.5E-3")).unwrap();
        match r.into_repr_owned() {
            ReprOwned::Float(f) => assert!((f - 0.0015f64).abs() < 1e-12),
            other => panic!("expected Float, got {other:?}"),
        }
    }

    #[test]
    fn binary_to_float_integer_without_decimal_is_badarg() {
        // OTP: binary_to_float(<<"3">>) raises badarg -- no decimal point.
        assert!(bif_binary_to_float_inner(bin("3")).is_err());
    }

    #[test]
    fn binary_to_float_non_binary_is_badarg() {
        assert!(bif_binary_to_float_inner(Term::int(3)).is_err());
    }

    #[test]
    fn binary_to_float_empty_is_badarg() {
        assert!(bif_binary_to_float_inner(bin("")).is_err());
    }

    #[test]
    fn binary_to_float_trailing_garbage_is_badarg() {
        assert!(bif_binary_to_float_inner(bin("3.25xyz")).is_err());
    }

    #[test]
    fn binary_to_float_missing_frac_digits_is_badarg() {
        // "3." has no fractional digits -- badarg per OTP grammar.
        assert!(bif_binary_to_float_inner(bin("3.")).is_err());
    }

    // ---- list_to_integer/1 ----

    #[test]
    fn list_to_integer_1_basic_positive() {
        let r = bif_list_to_integer_1_inner(list_of_ints(&[b'1' as i64, b'2' as i64, b'3' as i64]))
            .unwrap();
        assert_eq!(r, Term::int(123));
    }

    #[test]
    fn list_to_integer_1_negative() {
        let r = bif_list_to_integer_1_inner(list_of_ints(&[b'-' as i64, b'4' as i64, b'2' as i64]))
            .unwrap();
        assert_eq!(r, Term::int(-42));
    }

    #[test]
    fn list_to_integer_1_explicit_plus() {
        let r = bif_list_to_integer_1_inner(list_of_ints(&[b'+' as i64, b'7' as i64])).unwrap();
        assert_eq!(r, Term::int(7));
    }

    #[test]
    fn list_to_integer_1_zero() {
        let r = bif_list_to_integer_1_inner(list_of_ints(&[b'0' as i64])).unwrap();
        assert_eq!(r, Term::int(0));
    }

    #[test]
    fn list_to_integer_1_enforces_otp_bignum_limit_after_leading_zeroes() {
        let oversized = "9".repeat(OTP_MAX_BASE_10_INTEGER_TEXT_BYTES + 1);
        let error = parse_integer_string(&oversized, 10).expect_err("must exceed OTP bignum limit");
        assert!(
            matches!(
                error.value.view(),
                ReprView::Atom(atom) if atom.atom().as_str() == "system_limit"
            ),
            "expected system_limit, got {error:?}"
        );

        let zeroes = "0".repeat(OTP_MAX_BASE_10_INTEGER_TEXT_BYTES + 1);
        assert_eq!(
            parse_integer_string(&zeroes, 10).expect("leading zeroes are trimmed"),
            Term::int(0)
        );
    }

    #[test]
    fn text_integer_bit_limit_matches_otp_word_sized_bignum_header() {
        let mut at_limit = vec![b'0'; OTP_MAX_BIGNUM_BITS as usize];
        at_limit[0] = b'1';
        assert!(!integer_text_definitely_exceeds_bignum(&at_limit, 2));

        at_limit.push(b'0');
        assert!(integer_text_definitely_exceeds_bignum(&at_limit, 2));
    }

    #[test]
    fn list_to_integer_1_empty_is_badarg() {
        assert!(bif_list_to_integer_1_inner(Term::nil()).is_err());
    }

    #[test]
    fn list_to_integer_1_non_digit_is_badarg() {
        // "12a" -- 'a' is not a decimal digit.
        let r = bif_list_to_integer_1_inner(list_of_ints(&[b'1' as i64, b'2' as i64, b'a' as i64]));
        assert!(r.is_err());
    }

    #[test]
    fn list_to_integer_1_non_list_is_badarg() {
        assert!(bif_list_to_integer_1_inner(Term::int(99)).is_err());
    }

    #[test]
    fn list_to_integer_1_sign_only_is_badarg() {
        // "-" alone has no digits.
        assert!(bif_list_to_integer_1_inner(list_of_ints(&[b'-' as i64])).is_err());
    }

    // ---- list_to_integer/2 ----

    #[test]
    fn list_to_integer_2_hex_uppercase() {
        // "3FF" base 16 => 1023
        let r = bif_list_to_integer_2_inner(
            list_of_ints(&[b'3' as i64, b'F' as i64, b'F' as i64]),
            Term::int(16),
        )
        .unwrap();
        assert_eq!(r, Term::int(1023));
    }

    #[test]
    fn list_to_integer_2_hex_lowercase() {
        // "3ff" base 16 => 1023
        let r = bif_list_to_integer_2_inner(
            list_of_ints(&[b'3' as i64, b'f' as i64, b'f' as i64]),
            Term::int(16),
        )
        .unwrap();
        assert_eq!(r, Term::int(1023));
    }

    #[test]
    fn list_to_integer_2_negative_hex() {
        // "-3FF" base 16 => -1023
        let r = bif_list_to_integer_2_inner(
            list_of_ints(&[b'-' as i64, b'3' as i64, b'F' as i64, b'F' as i64]),
            Term::int(16),
        )
        .unwrap();
        assert_eq!(r, Term::int(-1023));
    }

    #[test]
    fn list_to_integer_2_binary() {
        // "1010" base 2 => 10
        let r = bif_list_to_integer_2_inner(
            list_of_ints(&[b'1' as i64, b'0' as i64, b'1' as i64, b'0' as i64]),
            Term::int(2),
        )
        .unwrap();
        assert_eq!(r, Term::int(10));
    }

    #[test]
    fn list_to_integer_2_base_invalid_digit_is_badarg() {
        // "102" base 2 -- '2' is not valid in base 2. OTP badarg example.
        let r = bif_list_to_integer_2_inner(
            list_of_ints(&[b'1' as i64, b'0' as i64, b'2' as i64]),
            Term::int(2),
        );
        assert!(r.is_err());
    }

    #[test]
    fn list_to_integer_2_invalid_base_is_badarg() {
        // Base 1 is out of range.
        let r = bif_list_to_integer_2_inner(list_of_ints(&[b'1' as i64]), Term::int(1));
        assert!(r.is_err());
    }

    #[test]
    fn list_to_integer_2_base_37_is_badarg() {
        let r = bif_list_to_integer_2_inner(list_of_ints(&[b'1' as i64]), Term::int(37));
        assert!(r.is_err());
    }

    #[test]
    fn list_to_integer_2_base36_is_fun() {
        // "Base36IsFun" base 36 => 41313437507787071 per OTP docs.
        let digits: Vec<i64> = "Base36IsFun".bytes().map(|b| b as i64).collect();
        let r = bif_list_to_integer_2_inner(list_of_ints(&digits), Term::int(36)).unwrap();
        assert_eq!(r, Term::int(41313437507787071i64));
    }

    // ---- os:timestamp/0 ----

    #[test]
    fn os_timestamp_0_returns_three_int_tuple() {
        // os:timestamp/0 must return the same {MegaSecs, Secs, MicroSecs}
        // 3-tuple shape as erlang:timestamp/0.
        // OTP source: lib/kernel/src/os.erl:281-284 (NIF stub spec).
        let t = bif_os_timestamp_0_inner().expect("os:timestamp/0 must not fail");
        let ReprView::Tuple(elems) = t.view() else {
            panic!("os:timestamp/0 must return a tuple, got {:?}", t);
        };
        assert_eq!(elems.len(), 3, "os:timestamp/0 must be a 3-tuple");
        for e in elems.iter() {
            assert!(
                matches!(e.view(), ReprView::Int(_)),
                "each element of os:timestamp/0 must be an integer, got {:?}",
                e
            );
        }
    }

    #[test]
    fn os_timestamp_0_megasecs_positive() {
        // We are well past year 2000; MegaSecs >= 1.
        let t = bif_os_timestamp_0_inner().expect("os:timestamp/0 ok");
        let ReprView::Tuple(elems) = t.view() else {
            panic!()
        };
        let ReprView::Int(mega) = elems[0].view() else {
            panic!("MegaSecs not Int")
        };
        assert!(mega >= 1, "os:timestamp/0 MegaSecs must be >= 1 post-2000");
    }

    // -----------------------------------------------------------------------
    // external_size/2 -- the compression option is accepted but does NOT
    // affect the result. OTP's `external.c::external_size_2` parses the
    // compression `level` for validation only and then sizes the UNCOMPRESSED
    // encoding via `erts_encode_ext_size_2`; `level` is never applied to the
    // returned size. Verified empirically against OTP 29.0.5: for a highly
    // compressible term, `external_size(T, [{compressed,9}])` equals
    // `external_size(T)`, while `byte_size(term_to_binary(T, [{compressed,9}]))`
    // is far smaller.
    // -----------------------------------------------------------------------

    /// Build an options term [{compressed, Level}].
    fn compressed_opts(level: i64) -> Term {
        let opt = Term::tuple(vec![atom("compressed"), Term::int(level)]);
        Term::cons(opt, Term::nil())
    }

    /// Build a large, highly-redundant binary for which zlib compression
    /// actually reduces the size.  1024 zero bytes compress to ~15 bytes.
    fn large_redundant_binary() -> Term {
        Term::binary(vec![0u8; 1024])
    }

    #[test]
    fn external_size_compressed_ignored_equals_uncompressed() {
        // OTP: external_size(T, [{compressed,9}]) == external_size(T).
        // The compression option is validated but never shrinks the size.
        let t = large_redundant_binary();
        let uncompressed = bif_external_size_1_inner(t.clone()).expect("external_size/1 ok");
        let compressed =
            bif_external_size_2_inner(t, compressed_opts(9)).expect("external_size/2 ok");
        assert_eq!(
            uncompressed, compressed,
            "external_size/2 must IGNORE compression and equal external_size/1"
        );
    }

    #[test]
    fn external_size_compressed_far_smaller_than_term_to_binary() {
        // The whole point of the divergence: external_size/2 with compression
        // does NOT equal byte_size(term_to_binary(T, [{compressed,9}])).
        use crate::term_to_binary::{T2bOptions, encode_term};
        let t = large_redundant_binary();
        let opts = T2bOptions {
            compression: Some(9),
            ..Default::default()
        };
        let t2b_len = encode_term(&t, &opts, None).expect("encode_term ok").len() as i64;

        let result = bif_external_size_2_inner(t, compressed_opts(9)).expect("external_size/2 ok");
        let ReprView::Int(got) = result.view() else {
            panic!("external_size/2 not Int")
        };
        assert!(
            got > t2b_len,
            "external_size/2 returns the uncompressed size ({got}), which for a \
             compressible term is larger than the compressed term_to_binary length ({t2b_len})"
        );
    }

    #[test]
    fn external_size_compressed_level_zero_equals_uncompressed() {
        // Level 0 also equals external_size/1 (uncompressed); consistent with
        // every other compression level under OTP's size-ignores-compression rule.
        let t = large_redundant_binary();
        let uncompressed = bif_external_size_1_inner(t.clone()).expect("external_size/1 ok");
        let level_zero =
            bif_external_size_2_inner(t, compressed_opts(0)).expect("external_size/2 ok");
        assert_eq!(
            uncompressed, level_zero,
            "external_size/2 with compressed=0 must equal external_size/1"
        );
    }

    #[test]
    fn external_size_local_counts_the_local_wrapper_and_ignores_compression() {
        let term = atom("ok");
        let local = Term::cons(atom("local"), Term::nil());
        let local_compressed =
            Term::cons(atom("local"), Term::cons(atom("compressed"), Term::nil()));
        let portable = bif_external_size_1_inner(term.clone()).unwrap();
        let local_size = bif_external_size_2_inner(term.clone(), local).unwrap();
        let local_compressed_size = bif_external_size_2_inner(term, local_compressed).unwrap();

        let ReprView::Int(portable) = portable.view() else {
            panic!("external_size/1 returns an integer");
        };
        let ReprView::Int(local_size) = local_size.view() else {
            panic!("external_size/2 returns an integer");
        };
        assert_eq!(local_size, portable + 5, "LOCAL_EXT adds tag plus hash");
        assert_eq!(local_compressed_size, Term::from(local_size));
    }

    // ---- os:set_signal/2 ----
    //
    // Unit tests for the BIF body (the _inner path). Tests exercise argument
    // validation and the return value; they do not exercise OS-level wiring
    // (the tokio watcher task requires a live tokio runtime and is integration-
    // tested via the dream_erl_smoke acceptance test).

    fn is_ok_atom(t: &Term) -> bool {
        matches!(t.view(), ReprView::Atom(idx) if idx.atom().as_str() == "ok")
    }

    #[tokio::test]
    async fn os_set_signal_returns_ok_for_sigwinch_handle() {
        // The principal caller is `prim_tty_sighandler:init/1`. Requires a
        // tokio runtime because the `handle` path spawns a watcher task.
        let result = bif_os_set_signal_2_inner(atom("sigwinch"), atom("handle"))
            .expect("os:set_signal(sigwinch, handle) must not raise");
        assert!(
            is_ok_atom(&result),
            "os:set_signal(sigwinch, handle) must return ok, got {:?}",
            result
        );
    }

    #[tokio::test]
    async fn os_set_signal_returns_ok_for_sigcont_handle() {
        // `prim_tty_sighandler:init/1` also registers sigcont.
        let result = bif_os_set_signal_2_inner(atom("sigcont"), atom("handle"))
            .expect("os:set_signal(sigcont, handle) must not raise");
        assert!(is_ok_atom(&result), "expected ok, got {:?}", result);
    }

    #[test]
    fn os_set_signal_returns_ok_for_ignore() {
        let result = bif_os_set_signal_2_inner(atom("sigterm"), atom("ignore"))
            .expect("os:set_signal(sigterm, ignore) must not raise");
        assert!(is_ok_atom(&result), "expected ok, got {:?}", result);
    }

    #[test]
    fn os_set_signal_returns_ok_for_default() {
        let result = bif_os_set_signal_2_inner(atom("sighup"), atom("default"))
            .expect("os:set_signal(sighup, default) must not raise");
        assert!(is_ok_atom(&result), "expected ok, got {:?}", result);
    }

    #[test]
    fn os_set_signal_rejects_unknown_signal() {
        // OTP raises badarg for any atom not in the recognised signal list.
        let err = bif_os_set_signal_2_inner(atom("sigfoo"), atom("handle"));
        assert!(
            err.is_err(),
            "os:set_signal(sigfoo, handle) must raise, got {:?}",
            err
        );
    }

    #[test]
    fn os_set_signal_rejects_unknown_handler() {
        let err = bif_os_set_signal_2_inner(atom("sigwinch"), atom("forward"));
        assert!(
            err.is_err(),
            "os:set_signal(sigwinch, forward) must raise, got {:?}",
            err
        );
    }

    #[test]
    fn os_set_signal_rejects_non_atom_signal() {
        let err = bif_os_set_signal_2_inner(Term::int(9), atom("handle"));
        assert!(
            err.is_err(),
            "os:set_signal(9, handle) with integer signal must raise"
        );
    }

    #[test]
    fn os_set_signal_registered_in_bif_table() {
        use crate::dispatch::BifTable;
        // Verify the BIF is reachable through the standard registry so the
        // interpreter's call_ext intercept can resolve it.
        let table = BifTable::new();
        assert!(
            table.lookup("os", "set_signal", 2).is_some(),
            "os:set_signal/2 must be registered in the BIF dispatch table"
        );
    }

    // ---- pdict registration stubs ----

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    #[test]
    fn pdict_bif_bodies_raise_typed_misroute_error_not_panic() {
        // The pdict bodies are registration stubs; the interp intercept
        // serves the real calls. A dispatch path that misroutes a pdict
        // call into the BIF table must get a catchable typed error.
        // BifTable::dispatch runs the shim
        // WITHOUT catch_unwind, so a panicking body kills the scheduler
        // thread and the VM. `put(foo, bar).` in the dreamvm erl REPL was
        // exactly that crash before these bodies stopped panicking.
        let k = atom("k");
        let v = atom("v");
        let results = [
            bif_get_0_inner(),
            bif_get_1_inner(k.clone()),
            bif_put_2_inner(k.clone(), v.clone()),
            bif_erase_0_inner(),
            bif_erase_1_inner(k),
            bif_get_keys_0_inner(),
            bif_get_keys_1_inner(v),
        ];
        for (i, r) in results.iter().enumerate() {
            let exc = r.as_ref().expect_err("pdict stub body must raise");
            assert_eq!(
                exc.class,
                dreamvm_error::Class::Error,
                "pdict stub #{i} must raise class error"
            );
            match exc.value.view() {
                ReprView::Atom(a) => assert_eq!(
                    a.atom().as_str(),
                    "dream_pdict_misroute",
                    "pdict stub #{i} must raise error:dream_pdict_misroute"
                ),
                other => panic!("pdict stub #{i} reason must be an atom, got {other:?}"),
            }
        }
    }

    // ---- string:list_to_float/1 ----
    // OTP source: erts/emulator/beam/bif.c::string_list_to_float_1.
    // OTP probe (OTP 29.0.5):
    //   string:list_to_float("3.14 rest") -> {3.14," rest"}
    //   string:list_to_float("abc")       -> {error,no_float}
    //   string:list_to_float("")           -> {error,no_float}
    //   string:list_to_float("3.14")       -> {3.14,[]}
    //   string:list_to_float("-1.5e2 tail") -> {-150.0," tail"}
    //   string:list_to_float("+0.0")        -> {0.0,[]}
    //   string:list_to_float("3 is int")    -> {error,no_float}
    //   string:list_to_float(".5")          -> {error,no_float}
    //   string:list_to_float("1.2e10")      -> {1.2e10,[]}
    //   string:list_to_float(42)            -> {error,not_a_list}
    //   string:list_to_float("3.e1")        -> {error,no_float}
    //   string:list_to_float("-3.14 foo")   -> {-3.14," foo"}
    //   string:list_to_float("1.0e foo")    -> {1.0,"e foo"}

    #[test]
    fn string_list_to_float_basic_with_rest() {
        // Use 1.25 (not close to any named math constant).
        let input = list_of_ints(&"1.25 rest".chars().map(|c| c as i64).collect::<Vec<_>>());
        let r = bif_string_list_to_float_1_inner(input).unwrap();
        match r.view() {
            ReprView::Tuple(elems) if elems.len() == 2 => {
                assert!(matches!(elems[0].view(), ReprView::Float(f) if (f - 1.25).abs() < 1e-10));
                // rest is " rest"
                assert!(matches!(elems[1].view(), ReprView::Cons(_, _)));
            }
            _ => panic!("expected {{1.25, rest}}, got {:?}", r),
        }
    }

    #[test]
    fn string_list_to_float_no_float_on_alpha() {
        let input = list_of_ints(&"abc".chars().map(|c| c as i64).collect::<Vec<_>>());
        let r = bif_string_list_to_float_1_inner(input).unwrap();
        assert_eq!(r, Term::tuple(vec![atom("error"), atom("no_float")]));
    }

    #[test]
    fn string_list_to_float_empty_list_no_float() {
        let r = bif_string_list_to_float_1_inner(Term::nil()).unwrap();
        assert_eq!(r, Term::tuple(vec![atom("error"), atom("no_float")]));
    }

    #[test]
    fn string_list_to_float_exact_match_empty_rest() {
        // Use 1.25 (not close to any named math constant).
        let input = list_of_ints(&"1.25".chars().map(|c| c as i64).collect::<Vec<_>>());
        let r = bif_string_list_to_float_1_inner(input).unwrap();
        match r.view() {
            ReprView::Tuple(elems) if elems.len() == 2 => {
                assert!(matches!(elems[0].view(), ReprView::Float(f) if (f - 1.25).abs() < 1e-10));
                assert!(matches!(elems[1].view(), ReprView::Nil));
            }
            _ => panic!("expected {{1.25,[]}}, got {:?}", r),
        }
    }

    #[test]
    fn string_list_to_float_negative_exponent() {
        let input = list_of_ints(&"-1.5e2 tail".chars().map(|c| c as i64).collect::<Vec<_>>());
        let r = bif_string_list_to_float_1_inner(input).unwrap();
        match r.view() {
            ReprView::Tuple(elems) if elems.len() == 2 => {
                assert!(
                    matches!(elems[0].view(), ReprView::Float(f) if (f - (-150.0)).abs() < 1e-10)
                );
                assert!(matches!(elems[1].view(), ReprView::Cons(_, _)));
            }
            _ => panic!("expected {{-150.0, \" tail\"}}, got {:?}", r),
        }
    }

    #[test]
    fn string_list_to_float_positive_sign() {
        let input = list_of_ints(&"+0.0".chars().map(|c| c as i64).collect::<Vec<_>>());
        let r = bif_string_list_to_float_1_inner(input).unwrap();
        match r.view() {
            ReprView::Tuple(elems) if elems.len() == 2 => {
                assert!(matches!(elems[0].view(), ReprView::Float(f) if f.abs() < 1e-15));
                assert!(matches!(elems[1].view(), ReprView::Nil));
            }
            _ => panic!("expected {{0.0,[]}}, got {:?}", r),
        }
    }

    #[test]
    fn string_list_to_float_integer_only_is_no_float() {
        let input = list_of_ints(&"3 is int".chars().map(|c| c as i64).collect::<Vec<_>>());
        let r = bif_string_list_to_float_1_inner(input).unwrap();
        assert_eq!(r, Term::tuple(vec![atom("error"), atom("no_float")]));
    }

    #[test]
    fn string_list_to_float_leading_dot_is_no_float() {
        let input = list_of_ints(&".5".chars().map(|c| c as i64).collect::<Vec<_>>());
        let r = bif_string_list_to_float_1_inner(input).unwrap();
        assert_eq!(r, Term::tuple(vec![atom("error"), atom("no_float")]));
    }

    #[test]
    fn string_list_to_float_exponent_form() {
        let input = list_of_ints(&"1.2e10".chars().map(|c| c as i64).collect::<Vec<_>>());
        let r = bif_string_list_to_float_1_inner(input).unwrap();
        match r.view() {
            ReprView::Tuple(elems) if elems.len() == 2 => {
                assert!(matches!(elems[0].view(), ReprView::Float(f) if (f - 1.2e10).abs() < 1e5));
                assert!(matches!(elems[1].view(), ReprView::Nil));
            }
            _ => panic!("expected {{1.2e10,[]}}, got {:?}", r),
        }
    }

    #[test]
    fn string_list_to_float_non_list_returns_not_a_list() {
        let r = bif_string_list_to_float_1_inner(Term::int(42)).unwrap();
        assert_eq!(r, Term::tuple(vec![atom("error"), atom("not_a_list")]));
    }

    /// `string:list_to_float(S)` as `(Float, Rest)`; panics unless it matched.
    fn to_float_parts(input: &str) -> (f64, String) {
        let term = list_of_ints(&input.chars().map(|c| c as i64).collect::<Vec<_>>());
        let r = bif_string_list_to_float_1_inner(term).unwrap();
        let ReprView::Tuple(elems) = r.view() else {
            panic!("expected a 2-tuple for {input:?}, got {r:?}");
        };
        assert_eq!(
            elems.len(),
            2,
            "expected a 2-tuple for {input:?}, got {r:?}"
        );
        let ReprView::Float(f) = elems[0].view() else {
            panic!("expected a float for {input:?}, got {r:?}");
        };
        let mut rest = String::new();
        let mut cur = elems[1].clone();
        while let ReprOwned::Cons(head, tail) = cur.into_repr_owned() {
            match head.view() {
                ReprView::Int(n) => {
                    rest.push(char::from_u32(n as u32).expect("charlist codepoint"));
                }
                other => panic!("rest element is not an integer: {other:?}"),
            }
            cur = tail;
        }
        (f, rest)
    }

    /// The rolled-back `e` must stay in the REST, not be swallowed.
    ///
    /// OTP's `SAVE_E` records the cell whose CAR is the `e`, so `LOAD_E`
    /// restores the position of the `e` itself. Saving the tail after it
    /// instead still produced a plausible `{Float, Cons}` shape, which is why
    /// the previous assertion (rest is a cons) could not see the defect.
    ///
    /// OTP 29.0.5: `string:to_float("7.9e")` -> `{7.9, "e"}`,
    /// `string:to_float("7.9ee")` -> `{7.9, "ee"}`,
    /// `string:to_float("1.0e foo")` -> `{1.0, "e foo"}`.
    #[test]
    fn string_list_to_float_rolled_back_exponent_stays_in_the_rest() {
        assert_eq!(to_float_parts("1.0e foo"), (1.0, "e foo".to_owned()));
        assert_eq!(to_float_parts("7.9e"), (7.9, "e".to_owned()));
        assert_eq!(to_float_parts("7.9ee"), (7.9, "ee".to_owned()));
        assert_eq!(to_float_parts("7.9e+"), (7.9, "e+".to_owned()));
        assert_eq!(to_float_parts("7.9e-"), (7.9, "e-".to_owned()));
    }

    /// The helper answers `big` rather than producing the value, because that
    /// atom is half of a contract whose other half lives in OTP's Erlang.
    ///
    /// `string:list_to_integer/1` responds to `big` by re-parsing through
    /// `binary_to_integer`, and that is where `system_limit` is enforced. When
    /// DREAM returned the arbitrary-precision value instead -- which it can --
    /// the limit disappeared from `string:to_integer/1` alone, while
    /// `erlang:list_to_integer/1,2` kept theirs.
    ///
    /// OTP 29.0.5: `string:to_integer(lists:duplicate(3_000_000, $9))` is
    /// `{error, system_limit}`.
    #[test]
    fn erts_internal_list_to_integer_answers_big_instead_of_a_bignum() {
        let charlist =
            |text: &str| list_of_ints(&text.chars().map(|c| c as i64).collect::<Vec<_>>());
        let base10 = Term::int(10);

        // Fits a small integer: the value and the unconsumed tail.
        let r =
            bif_erts_internal_list_to_integer_inner(charlist("42rest"), base10.clone()).unwrap();
        let ReprView::Tuple(elems) = r.view() else {
            panic!("expected {{Int, Rest}}, got {r:?}");
        };
        assert!(matches!(elems[0].view(), ReprView::Int(42)));

        // Past the small range: the atom, NOT the bignum.
        let big = "123456789012345678901234567890";
        let r = bif_erts_internal_list_to_integer_inner(charlist(big), base10).unwrap();
        assert!(
            matches!(r.view(), ReprView::Atom(a) if a.atom().as_str() == "big"),
            "expected the atom `big` so string.erl reaches binary_to_integer, got {r:?}"
        );
    }

    /// A comma is a decimal separator, exactly like a point.
    ///
    /// OTP's `IS_DOT` macro is `(x == '.' || x == ',')`
    /// (`erts/emulator/beam/bif.c`), and `sys_chars_to_double` retries `strtod`
    /// with the other radix character when the first does not consume the whole
    /// buffer. DREAM rejected every comma form as `{error, no_float}`.
    #[test]
    fn string_list_to_float_accepts_a_comma_decimal_separator() {
        assert_eq!(to_float_parts("1,2"), (1.2, String::new()));
        assert_eq!(to_float_parts("+1,2e2"), (120.0, String::new()));
        assert_eq!(to_float_parts("-1,2e+2"), (-120.0, String::new()));
        assert_eq!(to_float_parts("-1,53e-1+2"), (-0.153, "+2".to_owned()));
        assert_eq!(to_float_parts("-1,53foo"), (-1.53, "foo".to_owned()));
    }

    #[test]
    fn string_list_to_float_dot_then_e_is_no_float() {
        // OTP: "3.e1" -> {error,no_float}  (frac part must have >= 1 digit)
        let input = list_of_ints(&"3.e1".chars().map(|c| c as i64).collect::<Vec<_>>());
        let r = bif_string_list_to_float_1_inner(input).unwrap();
        assert_eq!(r, Term::tuple(vec![atom("error"), atom("no_float")]));
    }

    // erlang:'++'/2 helper preserves concat semantics.

    #[test]
    fn append_lists_short_left_preserves_order() {
        let r = append_lists(
            list_of(&[Term::int(1), Term::int(2)]),
            list_of(&[Term::int(3)]),
        )
        .unwrap();
        assert_eq!(r, list_of(&[Term::int(1), Term::int(2), Term::int(3)]));
    }

    #[test]
    fn append_lists_spill_left_preserves_order() {
        let r = append_lists(
            list_of(&[
                Term::int(1),
                Term::int(2),
                Term::int(3),
                Term::int(4),
                Term::int(5),
            ]),
            list_of(&[Term::int(6)]),
        )
        .unwrap();
        assert_eq!(
            r,
            list_of(&[
                Term::int(1),
                Term::int(2),
                Term::int(3),
                Term::int(4),
                Term::int(5),
                Term::int(6),
            ])
        );
    }

    #[test]
    fn append_lists_improper_left_is_badarg() {
        let improper = Term::cons(Term::int(1), Term::int(2));
        assert!(append_lists(improper, Term::nil()).is_err());
    }

    #[test]
    fn append_lists_metered_reports_len_cost_on_success() {
        let left = (0..33)
            .rev()
            .fold(Term::nil(), |acc, n| Term::cons(Term::int(n), acc));
        let (result, raw_cost) = append_lists_metered(&left, Term::nil()).unwrap();
        assert_eq!(raw_cost, 1);
        assert_eq!(
            result,
            (0..33)
                .rev()
                .fold(Term::nil(), |acc, n| Term::cons(Term::int(n), acc))
        );
    }

    #[test]
    fn append_lists_metered_owned_returns_left_for_nil_rhs() {
        let left = list_of(&[Term::int(1), Term::int(2), Term::int(3)]);
        let (result, raw_cost) = append_lists_metered_owned(left.clone(), Term::nil()).unwrap();
        assert_eq!(raw_cost, 0);
        assert_eq!(result, left);
    }

    #[test]
    fn append_lists_metered_owned_charges_nil_rhs_walk_cost() {
        let left = (0..33)
            .rev()
            .fold(Term::nil(), |acc, n| Term::cons(Term::int(n), acc));
        let (result, raw_cost) = append_lists_metered_owned(left.clone(), Term::nil()).unwrap();
        assert_eq!(raw_cost, 1);
        assert_eq!(result, left);
    }

    #[test]
    fn append_lists_metered_borrowed_keeps_left_for_nil_rhs() {
        let left = list_of(&[Term::int(1), Term::int(2), Term::int(3)]);
        let (result, raw_cost) = append_lists_metered_borrowed(&left, &Term::nil()).unwrap();
        assert_eq!(raw_cost, 0);
        assert!(matches!(result, AppendBorrowedResult::KeepLeft));
    }

    #[test]
    fn append_lists_metered_borrowed_charges_nil_rhs_walk_cost() {
        let left = (0..33)
            .rev()
            .fold(Term::nil(), |acc, n| Term::cons(Term::int(n), acc));
        let (result, raw_cost) = append_lists_metered_borrowed(&left, &Term::nil()).unwrap();
        assert_eq!(raw_cost, 1);
        assert!(matches!(result, AppendBorrowedResult::KeepLeft));
    }

    #[test]
    fn append_lists_metered_reports_walked_prefix_cost_on_improper_list() {
        let left = (0..33)
            .rev()
            .fold(Term::int(99), |acc, n| Term::cons(Term::int(n), acc));
        let Err((_exc, raw_cost)) = append_lists_metered(&left, Term::nil()) else {
            panic!("improper append left operand must fail");
        };
        assert_eq!(raw_cost, 1);
    }

    #[test]
    fn append_lists_metered_owned_reports_walked_prefix_cost_on_nil_rhs_improper_list() {
        let left = (0..33)
            .rev()
            .fold(Term::int(99), |acc, n| Term::cons(Term::int(n), acc));
        let Err((_exc, raw_cost)) = append_lists_metered_owned(left, Term::nil()) else {
            panic!("improper append left operand must fail");
        };
        assert_eq!(raw_cost, 1);
    }

    #[test]
    fn append_lists_metered_borrowed_reports_walked_prefix_cost_on_nil_rhs_improper_list() {
        let left = (0..33)
            .rev()
            .fold(Term::int(99), |acc, n| Term::cons(Term::int(n), acc));
        let Err((_exc, raw_cost)) = append_lists_metered_borrowed(&left, &Term::nil()) else {
            panic!("improper append left operand must fail");
        };
        assert_eq!(raw_cost, 1);
    }

    #[test]
    fn append_lists_metered_preserves_non_list_len_cost() {
        let left = Term::binary(vec![0; 64]);
        let Err((_exc, raw_cost)) = append_lists_metered(&left, Term::nil()) else {
            panic!("binary append left operand must fail");
        };
        assert_eq!(raw_cost, 2);
    }

    // ---- erlang:'--'/2 element equality is `=:=`, not `==` ----
    //
    // OTP `erl_bif_lists.c` `subtract_2`: the naive path uses `EQ(...)`
    // (`=:=`) and the set path uses `CMP_TERM` (term order). Both treat
    // an integer and a numerically-equal float as DISTINCT, so
    // `[1.0] -- [1]` does NOT remove the element. DREAM previously used
    // the loose `==` (`cmp_equiv_eq`) here, which wrongly matched
    // `1.0` against `1`.

    #[test]
    fn subtract_float_not_equal_to_int() {
        // OTP 29.0.5: `[1.0] -- [1]` -> `[1.0]` (1.0 =/= 1 under =:=).
        let r =
            bif_subtract_op_inner(list_of(&[Term::float(1.0)]), list_of(&[Term::int(1)])).unwrap();
        assert_eq!(r, list_of(&[Term::float(1.0)]));
    }

    #[test]
    fn subtract_int_not_equal_to_float() {
        // OTP 29.0.5: `[1,1.0,1] -- [1.0]` -> `[1,1]` (only the 1.0 is
        // removed; the integer 1s do not match the float 1.0).
        let r = bif_subtract_op_inner(
            list_of(&[Term::int(1), Term::float(1.0), Term::int(1)]),
            list_of(&[Term::float(1.0)]),
        )
        .unwrap();
        assert_eq!(r, list_of(&[Term::int(1), Term::int(1)]));
    }

    #[test]
    fn subtract_exact_int_match_still_works() {
        // OTP 29.0.5: `[1,2,1] -- [1]` -> `[2,1]` (first occurrence removed).
        let r = bif_subtract_op_inner(
            list_of(&[Term::int(1), Term::int(2), Term::int(1)]),
            list_of(&[Term::int(1)]),
        )
        .unwrap();
        assert_eq!(r, list_of(&[Term::int(2), Term::int(1)]));
    }

    #[test]
    fn subtract_improper_list1_is_badarg() {
        // OTP 29.0.5: `[1|2] -- [1]` -> badarg (improper first list).
        let improper = Term::cons(Term::int(1), Term::int(2));
        assert!(bif_subtract_op_inner(improper, list_of(&[Term::int(1)])).is_err());
    }

    #[test]
    fn subtract_improper_list2_is_badarg() {
        // OTP 29.0.5: `[1,2] -- [2|3]` -> badarg (improper second list).
        let improper = Term::cons(Term::int(2), Term::int(3));
        assert!(bif_subtract_op_inner(list_of(&[Term::int(1), Term::int(2)]), improper).is_err());
    }

    // ---- erlang:universaltime_to_localtime/1 year lower bound ----
    //
    // OTP `erl_time_sup.c` `univ_to_local`: IN_RANGE(BASEYEAR=1902, year,
    // INT_MAX-1). Years below 1902 raise badarg -- the same bound
    // `localtime_to_universaltime` already enforces.

    /// Build `{{Y,Mo,D},{H,Mi,S}}`.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn datetime(y: i64, mo: i64, d: i64, h: i64, mi: i64, s: i64) -> Term {
        Term::tuple(vec![
            Term::tuple(vec![Term::int(y), Term::int(mo), Term::int(d)]),
            Term::tuple(vec![Term::int(h), Term::int(mi), Term::int(s)]),
        ])
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    #[test]
    fn universaltime_to_localtime_below_1902_is_badarg() {
        // OTP 29.0.5: universaltime_to_localtime({{1901,12,31},{23,59,59}})
        // -> badarg.
        let dt = datetime(1901, 12, 31, 23, 59, 59);
        assert!(super::bif_erlang_universaltime_to_localtime_1_inner(dt).is_err());
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    #[test]
    fn universaltime_to_localtime_year_1900_is_badarg() {
        // OTP 29.0.5: universaltime_to_localtime({{1900,1,1},{0,0,0}}) -> badarg.
        let dt = datetime(1900, 1, 1, 0, 0, 0);
        assert!(super::bif_erlang_universaltime_to_localtime_1_inner(dt).is_err());
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    #[test]
    fn universaltime_to_localtime_1902_is_accepted() {
        // OTP 29.0.5: the year-1902 floor is inclusive -- {{1902,1,1},{0,0,0}}
        // converts successfully (returns a {{Y,Mo,D},{H,Mi,S}} tuple).
        let dt = datetime(1902, 1, 1, 0, 0, 0);
        let r = super::bif_erlang_universaltime_to_localtime_1_inner(dt).unwrap();
        assert!(matches!(r.view(), ReprView::Tuple(t) if t.len() == 2));
    }
}

// ---------------------------------------------------------------------------
// Unit tests for bit_size/1, byte_size/1, and size/1 on BitBinary.
// ---------------------------------------------------------------------------
#[cfg(test)]
mod bitstring_size_bif_tests {
    use std::sync::Arc;

    use dreamvm_term::Term;

    // Construct a partial-byte value directly to isolate the BIF behavior.
    fn sub_byte(data: &[u8], bit_offset: u64, bit_len: u64) -> Term {
        Term::bitstring(Arc::from(data), bit_offset, bit_len)
    }

    // ---------------------------------------------------------------------------
    // bit_size/1
    // ---------------------------------------------------------------------------

    #[test]
    fn bit_size_sub_byte_3() {
        // bit_size(<<5:3>>) = 3.
        // OTP 29.0.5 probed: bit_size(<<5:3>>) = 3.
        let t = sub_byte(&[0xA0], 0, 3);
        assert_eq!(super::bif_bit_size_inner(t).unwrap(), Term::int(3));
    }

    #[test]
    fn bit_size_sub_byte_9() {
        // bit_size(<<0:9>>) = 9.
        // OTP 29.0.5 probed: bit_size(<<0:9>>) = 9.
        let t = sub_byte(&[0x00, 0x00], 0, 9);
        assert_eq!(super::bif_bit_size_inner(t).unwrap(), Term::int(9));
    }

    #[test]
    fn bit_size_byte_aligned_unchanged() {
        // bit_size(<<"ab">>) = 16. Byte-aligned Binary path unchanged.
        let t = Term::binary(vec![b'a', b'b']);
        assert_eq!(super::bif_bit_size_inner(t).unwrap(), Term::int(16));
    }

    #[test]
    fn bit_size_non_bitstring_raises_badarg() {
        let r = super::bif_bit_size_inner(Term::int(42));
        assert!(r.is_err());
    }

    // ---------------------------------------------------------------------------
    // byte_size/1
    // ---------------------------------------------------------------------------

    #[test]
    fn byte_size_sub_byte_3_ceiling() {
        // byte_size(<<5:3>>) = 1 (ceil(3/8) = 1).
        // OTP 29.0.5 probed: byte_size(<<5:3>>) = 1.
        let t = sub_byte(&[0xA0], 0, 3);
        assert_eq!(super::bif_byte_size_inner(t).unwrap(), Term::int(1));
    }

    #[test]
    fn byte_size_sub_byte_9_ceiling() {
        // byte_size(<<0:9>>) = 2 (ceil(9/8) = 2).
        // OTP 29.0.5 probed: byte_size(<<0:9>>) = 2.
        let t = sub_byte(&[0x00, 0x00], 0, 9);
        assert_eq!(super::bif_byte_size_inner(t).unwrap(), Term::int(2));
    }

    #[test]
    fn byte_size_byte_aligned_unchanged() {
        // byte_size(<<"ab">>) = 2. Byte-aligned Binary path unchanged.
        let t = Term::binary(vec![b'a', b'b']);
        assert_eq!(super::bif_byte_size_inner(t).unwrap(), Term::int(2));
    }

    #[test]
    fn byte_size_non_bitstring_raises_badarg() {
        let r = super::bif_byte_size_inner(Term::int(42));
        assert!(r.is_err());
    }

    // ---------------------------------------------------------------------------
    // size/1 -- legacy BIF, floor division for sub-byte
    // ---------------------------------------------------------------------------

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    #[test]
    fn size_sub_byte_3_floor() {
        // size(<<5:3>>) = 0 (floor(3/8) = 0).
        // OTP 29.0.5 probed: size(<<5:3>>) = 0.
        let t = sub_byte(&[0xA0], 0, 3);
        assert_eq!(super::bif_size_inner(t).unwrap(), Term::int(0));
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    #[test]
    fn size_sub_byte_9_floor() {
        // size(<<0:9>>) = 1 (floor(9/8) = 1).
        // OTP 29.0.5 probed: size(<<0:9>>) = 1.
        let t = sub_byte(&[0x00, 0x00], 0, 9);
        assert_eq!(super::bif_size_inner(t).unwrap(), Term::int(1));
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    #[test]
    fn size_byte_aligned_unchanged() {
        // size(<<"ab">>) = 2. Byte-aligned Binary path unchanged.
        let t = Term::binary(vec![b'a', b'b']);
        assert_eq!(super::bif_size_inner(t).unwrap(), Term::int(2));
    }

    // ---------------------------------------------------------------------------
    // split_binary/2 on a sub-byte bitstring.
    //
    // OTP's split_binary/2 accepts any bitstring: `Pos` is a byte offset, valid
    // when `Pos <= bit_size div 8` (floor), and the SECOND half carries the
    // remaining (possibly sub-byte) bits.
    // OTP source: `erts/emulator/beam/binary.c::split_binary_2` (line 488).
    // ---------------------------------------------------------------------------

    use dreamvm_term::ReprView;

    fn tuple_parts(t: Term) -> (Term, Term) {
        match t.view() {
            ReprView::Tuple(v) if v.len() == 2 => (v[0].clone(), v[1].clone()),
            other => panic!("expected a 2-tuple, got {other:?}"),
        }
    }

    #[test]
    fn split_sub_byte_at_zero_returns_empty_and_tail() {
        // OTP 29.0.5 probed: split_binary(<<5:4>>, 0) = {<<>>, <<5:4>>}.
        // <<5:4>>: nibble 0b0101 stored MSB-first = 0x50.
        let s = sub_byte(&[0x50], 0, 4);
        let (first, second) =
            tuple_parts(super::bif_split_binary_2_inner(s, Term::int(0)).unwrap());
        // First half is the empty byte-aligned binary.
        assert_eq!(first, Term::binary(vec![]));
        // Second half is the 4-bit value, unchanged.
        assert_eq!(second, sub_byte(&[0x50], 0, 4));
    }

    #[test]
    fn split_sub_byte_past_whole_bytes_is_badarg() {
        // OTP 29.0.5 probed: split_binary(<<5:4>>, 1) = badarg
        // (bit_size 4, floor(4/8) = 0, so Pos=1 is out of range).
        let s = sub_byte(&[0x50], 0, 4);
        assert!(super::bif_split_binary_2_inner(s, Term::int(1)).is_err());
    }

    #[test]
    fn split_full_byte_plus_nibble_at_one() {
        // OTP 29.0.5 probed: split_binary(<<255,3:4>>, 1) = {<<255>>, <<3:4>>}.
        // <<255,3:4>>: 12 bits = 0xFF then nibble 0b0011 MSB-first = 0x30.
        let s = sub_byte(&[0xFF, 0x30], 0, 12);
        let (first, second) =
            tuple_parts(super::bif_split_binary_2_inner(s, Term::int(1)).unwrap());
        // First half: one whole byte, byte-aligned -> Repr::Binary.
        assert_eq!(first, Term::binary(vec![0xFF]));
        // Second half: the 4-bit tail <<3:4>>.
        assert_eq!(second, sub_byte(&[0x30], 0, 4));
    }

    #[test]
    fn split_full_byte_plus_nibble_past_range_is_badarg() {
        // OTP 29.0.5 probed: split_binary(<<255,3:4>>, 2) = badarg
        // (bit_size 12, floor(12/8) = 1, so Pos=2 is out of range).
        let s = sub_byte(&[0xFF, 0x30], 0, 12);
        assert!(super::bif_split_binary_2_inner(s, Term::int(2)).is_err());
    }

    #[test]
    fn split_partial_applies_the_copy_boundary_to_each_half_independently() {
        let parent = Term::binary(vec![0xA5; 1024]);

        for (tail_bits, expected_refsize) in [(511, 63), (512, 64), (513, 1024)] {
            let source = parent
                .bitstring_subrange(5, 8 + tail_bits)
                .expect("valid retained partial source");
            let (first, second) =
                tuple_parts(super::bif_split_binary_2_inner(source, Term::int(1)).unwrap());
            assert_eq!(first.bit_size(), Some(8));
            assert_eq!(first.bitstring_referenced_byte_size(), Some(1));
            assert_eq!(second.bit_size(), Some(tail_bits as u64));
            assert_eq!(
                second.bitstring_referenced_byte_size(),
                Some(expected_refsize)
            );
        }

        let source = parent
            .bitstring_subrange(5, 1041)
            .expect("valid retained partial source");
        let (small_first, large_second) =
            tuple_parts(super::bif_split_binary_2_inner(source.clone(), Term::int(64)).unwrap());
        assert_eq!(small_first.bit_size(), Some(512));
        assert_eq!(small_first.bitstring_referenced_byte_size(), Some(64));
        assert_eq!(large_second.bit_size(), Some(529));
        assert_eq!(large_second.bitstring_referenced_byte_size(), Some(1024));

        let (large_first, large_second) =
            tuple_parts(super::bif_split_binary_2_inner(source, Term::int(65)).unwrap());
        assert_eq!(large_first.bit_size(), Some(520));
        assert_eq!(large_first.bitstring_referenced_byte_size(), Some(1024));
        assert_eq!(large_second.bit_size(), Some(521));
        assert_eq!(large_second.bitstring_referenced_byte_size(), Some(1024));
    }

    #[test]
    fn split_small_exact_binary_halves_release_the_source_allocation() {
        let backing: Arc<[u8]> = Arc::from([1, 2, 3]);
        let source = Term::try_bitstring(Arc::clone(&backing), 0, 24).expect("valid binary source");
        assert_eq!(Arc::strong_count(&backing), 2);

        let (first, second) =
            tuple_parts(super::bif_split_binary_2_inner(source, Term::int(1)).unwrap());
        assert_eq!(first.as_binary(), Some(&[1][..]));
        assert_eq!(second.as_binary(), Some(&[2, 3][..]));
        assert_eq!(
            Arc::strong_count(&backing),
            1,
            "both small extracted halves must own independent storage"
        );
    }

    #[test]
    fn split_nested_unaligned_partial_survives_original_source_drop() {
        let root: Arc<[u8]> = Arc::from(vec![0xA5; 1024]);
        let weak_root = Arc::downgrade(&root);
        let repacked =
            Term::try_bitstring(Arc::clone(&root), 5, 1600).expect("valid unaligned binary");
        let nested = repacked
            .bitstring_subrange(3, 1041)
            .expect("valid nested partial source");
        drop(repacked);
        drop(root);

        let (first, second) =
            tuple_parts(super::bif_split_binary_2_inner(nested, Term::int(65)).unwrap());
        assert_eq!(first.bitstring_referenced_byte_size(), Some(1024));
        assert_eq!(second.bitstring_referenced_byte_size(), Some(1024));
        assert_eq!(first.as_binary().map(<[u8]>::len), Some(65));
        assert_eq!(second.bit_size(), Some(521));
        assert!(weak_root.upgrade().is_some());

        drop(first);
        drop(second);
        assert!(
            weak_root.upgrade().is_none(),
            "split results must be the last owners of the original root"
        );
    }

    #[test]
    fn split_partial_rejects_malformed_and_out_of_range_positions() {
        let partial = sub_byte(&[0xFF, 0x30], 0, 12);
        assert!(super::bif_split_binary_2_inner(partial.clone(), Term::int(-1)).is_err());
        assert!(
            super::bif_split_binary_2_inner(partial.clone(), Term::atom("bad".parse().unwrap()))
                .is_err()
        );
        assert!(super::bif_split_binary_2_inner(partial, Term::int(2)).is_err());
        assert!(
            super::bif_split_binary_2_inner(
                Term::atom("not_a_bitstring".parse().unwrap()),
                Term::int(0)
            )
            .is_err()
        );
    }
}
