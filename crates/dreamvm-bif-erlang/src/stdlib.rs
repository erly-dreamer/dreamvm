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
use std::sync::atomic::Ordering;
use std::sync::{Arc, OnceLock};

use dreamvm_bif_traits::EnvOps;
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_bif_traits::{
    BifArgAccessRejection, BifArgs, ExceptionSpec, LexicalNodeContainer, NativeCall,
    NativeCallInstallRejection, NativePinned, TermIntegerSignMagnitude, TermNumber, TermRef,
    TermRefListItem, TermRefListVisit, TermRefWalkControl, TermRefWalkEdge, TermRefWalkEvent,
    TermRefWalkVisit,
};
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_error::Class;
use dreamvm_error::{Exception, YieldingBifContinuation, YieldingBifStep};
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
        Ok(Ok(TermRefListVisit::Proper {
            elements: second_elements,
        })) if second_elements == elements => {}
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
// erlang:map_size/1
// ---------------------------------------------------------------------------

/// `erlang:map_size/1` -- return the number of key-value pairs in a map.
///
/// Raises `error:{badmap, Map}` on non-map arguments.
///
/// OTP source: `erl_map.c:146-153` (`map_size_1`): sets `fvalue = BIF_ARG_1`
/// then `BIF_ERROR(BIF_P, BADMAP)`.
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

/// `erlang:map_get/2` -- return the value associated with a key in a map.
///
/// Raises `error:{badkey, Key}` if the key is not present.
/// Raises `error:{badmap, Map}` if the second argument is not a map.
///
/// OTP source: `erl_map.c:250-263` (`maps_get_2`): on a non-map second arg
/// sets `fvalue = BIF_ARG_2` then `BIF_ERROR(BIF_P, BADMAP)`.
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
/// DREAM's process-owned registration uses a rootless typed effect to publish
/// `true`, advance the exact ordinary continuation or arm deferred tail return,
/// and then end the current scheduler slot.
///
/// OTP source: `erts/emulator/beam/emu/ops.tab` rewrites the external call
/// forms, while `trace_instrs.tab` defines the result and scheduling terminal.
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
// These bodies are unreached in practice: every selected holder route reaches
// the live process dictionary first. Thus `apply(erlang, get, [K])`, including
// calls typed into the shell through `erl_eval`, reaches process state rather
// than these stubs. A reached body signals a dispatch bug with a typed
// `RustPanic` terminal. It does not unwind through the scheduler thread.
// ---------------------------------------------------------------------------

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

/// Create an external `fun Module:Function/Arity` in the caller's destination.
///
/// OTP's `make_fun_3` accepts two atoms and a small arity in `0..=255`, then
/// creates an export stub even when that MFA is not currently loaded. The
/// selected builder retains the same external identity for call-time lookup.
///
/// OTP source: `erts/emulator/beam/bif.c::make_fun_3` and
/// `erts/emulator/beam/erl_vm.h::MAX_ARG`.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "erlang", name = "make_fun", arity = 3, cost = 1)]
pub fn bif_make_fun_3_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let parsed = (|| {
        let module = args
            .with_term_ref(0, |value| value.as_atom())
            .map_err(crate::arith::selected_access_exception)?
            .map_err(crate::arith::selected_projection_exception)?
            .ok_or(ExceptionSpec::Badarg)?;
        let function = args
            .with_term_ref(1, |value| value.as_atom())
            .map_err(crate::arith::selected_access_exception)?
            .map_err(crate::arith::selected_projection_exception)?
            .ok_or(ExceptionSpec::Badarg)?;
        let arity = args
            .with_term_ref(2, |value| value.as_small())
            .map_err(crate::arith::selected_access_exception)?
            .filter(|arity| (0..=255).contains(arity))
            .ok_or(ExceptionSpec::Badarg)? as u32;
        Ok::<_, ExceptionSpec>((module, function, arity))
    })();
    let (module, function, arity) = match parsed {
        Ok(value) => value,
        Err(error) => {
            return call
                .raise(error)
                .expect("rejected make_fun input leaves the exception terminal available");
        }
    };
    match call.return_built(args, &[], move |builder| {
        let fun = builder.external_fun(module, function, arity)?;
        builder.select(fun)
    }) {
        Ok(outcome) => outcome,
        Err(rejection) => call
            .raise(crate::arith::selected_install_exception(rejection))
            .expect("rejected make_fun return leaves the exception terminal available"),
    }
}

// ---------------------------------------------------------------------------
// erlang:fun_to_list/1
// ---------------------------------------------------------------------------

/// `erlang:fun_to_list/1` converts a fun to its printed byte list.
///
/// The result has one integer per UTF-8 output byte, as in OTP's
/// `term2list_dsprintf` and `buf_to_intlist`. The display forms are:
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
/// Raises `error:badarg` on non-fun arguments. The selected path projects only
/// source-free fun metadata, then builds the byte list in one return terminal.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "erlang", name = "fun_to_list", arity = 1, cost = 1)]
pub fn bif_fun_to_list_1_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let metadata =
        match args.with_term_ref(0, |value| value.with_joined(|joined| joined.fun_metadata())) {
            Ok(Ok(Some(metadata))) => metadata,
            Ok(Ok(None)) => return selected_fun_to_list_exception(call, ExceptionSpec::Badarg),
            Ok(Err(rejection)) => {
                return selected_fun_to_list_exception(
                    call,
                    crate::arith::selected_projection_exception(rejection),
                );
            }
            Err(rejection) => {
                return selected_fun_to_list_exception(
                    call,
                    crate::arith::selected_access_exception(rejection),
                );
            }
        };
    let Some(bytes) = selected_fun_display_bytes(&metadata) else {
        return selected_fun_to_list_exception(call, ExceptionSpec::SystemLimit);
    };
    match call.return_built(args, &[], move |builder| {
        let mut list = builder.nil()?;
        for byte in bytes.into_iter().rev() {
            let value = builder.small(i64::from(byte))?;
            list = builder.cons(value, list)?;
        }
        builder.select(list)
    }) {
        Ok(outcome) => outcome,
        Err(rejection) => selected_fun_to_list_exception(
            call,
            crate::arith::selected_install_exception(rejection),
        ),
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_fun_to_list_exception<'call>(
    call: &mut NativeCall<'call>,
    exception: ExceptionSpec,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    call.raise(exception)
        .expect("a rejected fun_to_list return leaves the exception terminal available")
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_fun_display_bytes(metadata: &dreamvm_term::RegionSetFunMetadata) -> Option<Vec<u8>> {
    let module = metadata.module().atom().as_str();
    let capacity = match metadata.kind() {
        dreamvm_term::FunKind::Local => module.len().checked_add(64)?,
        dreamvm_term::FunKind::External => module
            .len()
            .checked_add(metadata.function().atom().as_str().len())?
            .checked_mul(4)?
            .checked_add(64)?,
    };
    let mut bytes = Vec::new();
    bytes.try_reserve_exact(capacity).ok()?;
    match metadata.kind() {
        dreamvm_term::FunKind::Local => {
            bytes.extend_from_slice(b"#Fun<");
            bytes.extend_from_slice(module.as_bytes());
            bytes.push(b'.');
            selected_fun_append_i32(&mut bytes, metadata.old_index());
            bytes.push(b'.');
            // OTP's ErlFunEntry.old_uniq is a signed int, although the
            // resident metadata retains its raw 32-bit value.
            selected_fun_append_i32(&mut bytes, metadata.old_uniq() as i32);
            bytes.push(b'>');
        }
        dreamvm_term::FunKind::External => {
            bytes.extend_from_slice(b"fun ");
            selected_fun_append_atom(&mut bytes, module);
            bytes.push(b':');
            selected_fun_append_atom(&mut bytes, metadata.function().atom().as_str());
            bytes.push(b'/');
            selected_fun_append_u32(&mut bytes, metadata.arity());
        }
    }
    Some(bytes)
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_fun_append_i32(bytes: &mut Vec<u8>, value: i32) {
    if value < 0 {
        bytes.push(b'-');
    }
    selected_fun_append_u32(bytes, value.unsigned_abs());
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_fun_append_u32(bytes: &mut Vec<u8>, mut value: u32) {
    let mut digits = [0_u8; 10];
    let mut start = digits.len();
    loop {
        start -= 1;
        digits[start] = b'0' + (value % 10) as u8;
        value /= 10;
        if value == 0 {
            break;
        }
    }
    bytes.extend_from_slice(&digits[start..]);
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_fun_append_atom(bytes: &mut Vec<u8>, atom: &str) {
    if atom.is_empty() {
        bytes.extend_from_slice(b"''");
        return;
    }
    let mut chars = atom.chars();
    let first = chars.next().expect("nonempty atom has a first character");
    let quote = !selected_fun_latin1_lower(first)
        || chars.any(|ch| {
            !ch.is_ascii_digit()
                && !selected_fun_latin1_lower(ch)
                && !selected_fun_latin1_upper(ch)
                && ch != '_'
        });
    if quote {
        bytes.push(b'\'');
    }
    for ch in atom.chars() {
        let escape = match ch {
            '\'' => Some(b'\''),
            '\\' => Some(b'\\'),
            '\n' => Some(b'n'),
            '\x0c' => Some(b'f'),
            '\t' => Some(b't'),
            '\r' => Some(b'r'),
            '\x08' => Some(b'b'),
            '\x0b' => Some(b'v'),
            _ => None,
        };
        if let Some(escaped) = escape {
            bytes.extend_from_slice(&[b'\\', escaped]);
        } else if (ch as u32) < 32 || (128..=159).contains(&(ch as u32)) {
            let codepoint = ch as u32;
            bytes.extend_from_slice(&[
                b'\\',
                b'0' + ((codepoint >> 6) & 7) as u8,
                b'0' + ((codepoint >> 3) & 7) as u8,
                b'0' + (codepoint & 7) as u8,
            ]);
        } else {
            let mut encoded = [0_u8; 4];
            bytes.extend_from_slice(ch.encode_utf8(&mut encoded).as_bytes());
        }
    }
    if quote {
        bytes.push(b'\'');
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_fun_latin1_lower(ch: char) -> bool {
    matches!(ch as u32, 0x61..=0x7a | 0xdf..=0xff) && ch != '\u{f7}'
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_fun_latin1_upper(ch: char) -> bool {
    matches!(ch as u32, 0x41..=0x5a | 0xc0..=0xde) && ch != '\u{d7}'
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

/// `erlang:monotonic_time/1` converts one monotonic clock sample to `Unit`.
///
/// OTP's `erl_time_sup.c::monotonic_time_1` admits the common symbolic units
/// directly and traps other positive integer frequencies to
/// `erlang:convert_time_unit/3`. Both paths floor the exact result.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "erlang", name = "monotonic_time", arity = 1, cost = 1)]
pub fn bif_monotonic_time_1_selected<'call>(
    _call: &mut NativeCall<'call>,
    _args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    dreamvm_bif_traits::NativeOutcome::YieldingBifStart(YieldingBifStart::new(ClockSeed {
        native_ticks: monotonic_time_ns(),
    }))
}

/// `erlang:monotonic_time/0` -- monotonic clock in native time units.
///
/// OTP doc (`erlang:monotonic_time/0`): "Returns the current Erlang monotonic
/// time in `native` time unit. This is a monotonically increasing time."
/// It is exactly `monotonic_time(native)`. DREAM's native unit is nanosecond
/// (1e9 Hz, matching OTP 28 on 64-bit), so `/0` returns the same value as the
/// `nanosecond`/`native` branch of [`bif_monotonic_time_1_selected`].
///
/// Elixir's `System.monotonic_time/0` dispatches here, and `:telemetry` uses
/// it for span timing on the LiveView path -- a latent `undef` without `/0`.
///
/// OTP source: `erts/emulator/beam/erl_time_sup.c` (`monotonic_time_0` in
/// `bif.c` dispatches to `erts_get_monotonic_time`).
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

#[cfg(feature = "term-heap-kernel-migration")]
struct ClockSeed {
    native_ticks: i64,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl YieldingBifSeed for ClockSeed {
    fn root_seed_count(&self) -> usize {
        1
    }

    fn root_seed(&self, index: usize) -> Option<YieldingRootSeed> {
        (index == 0).then_some(YieldingRootSeed::Argument(0))
    }

    fn bind(
        self: Box<Self>,
        roots: &[YieldingRootId],
        maps: &[dreamvm_error::YieldingMapSnapshotId],
    ) -> Result<Box<dyn YieldingBifContinuation>, YieldingResumeFailure> {
        let [unit] = roots else {
            return Err(YieldingResumeFailure::InvalidRoot);
        };
        if !maps.is_empty() {
            return Err(YieldingResumeFailure::InvalidRoot);
        }
        Ok(Box::new(ClockContinuation {
            unit: *unit,
            ticks: self.native_ticks,
            phase: ClockPhase::Init,
            small_hz: None,
            input_len: 0,
            cursor: 0,
            carry: 0,
            remainder: 0,
            result: Vec::new(),
        }))
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Clone, Copy)]
enum ClockPhase {
    Init,
    Multiply,
    Divide,
    RoundNegative,
    Trim,
    Return,
}

#[cfg(feature = "term-heap-kernel-migration")]
struct ClockContinuation {
    unit: YieldingRootId,
    ticks: i64,
    phase: ClockPhase,
    small_hz: Option<u64>,
    input_len: usize,
    cursor: usize,
    carry: u128,
    remainder: u128,
    result: Vec<u64>,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl ClockContinuation {
    const SLICE: usize = 64;

    fn yielded() -> YieldingBifStep {
        YieldingBifStep::Yielded { reductions: 1 }
    }

    fn initialize(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        let small_hz = if let Some(atom) = context.atom_identity(self.unit)? {
            match atom.as_str() {
                "native" | "perf_counter" | "nanosecond" | "nano_seconds" => {
                    Some(NATIVE_TIME_UNIT as u64)
                }
                "second" | "seconds" => Some(1),
                "millisecond" | "milli_seconds" => Some(1_000),
                "microsecond" | "micro_seconds" => Some(1_000_000),
                _ => {
                    context.raise_badarg()?;
                    return Ok(YieldingBifStep::Complete { reductions: 1 });
                }
            }
        } else {
            match context.integer_sign_magnitude(self.unit)? {
                dreamvm_term::RegionSetIntegerSignMagnitude::Nonnegative(hz) if hz > 0 => Some(hz),
                dreamvm_term::RegionSetIntegerSignMagnitude::PositiveOverflow => None,
                _ => {
                    context.raise_badarg()?;
                    return Ok(YieldingBifStep::Complete { reductions: 1 });
                }
            }
        };
        let input_len = if small_hz.is_some() {
            1
        } else {
            context
                .copy_integer_limb_window(self.unit, 0, &mut [])?
                .ok_or(YieldingResumeFailure::BackendInvariant)?
        };
        if input_len == 0 {
            return Err(YieldingResumeFailure::BackendInvariant);
        }
        let needed = input_len
            .checked_add(2)
            .ok_or(YieldingResumeFailure::Allocation)?;
        self.result
            .try_reserve_exact(needed)
            .map_err(|_| YieldingResumeFailure::Allocation)?;
        self.small_hz = small_hz;
        self.input_len = input_len;
        self.phase = ClockPhase::Multiply;
        Ok(Self::yielded())
    }

    fn multiply(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        let width = (self.input_len - self.cursor).min(Self::SLICE);
        let mut input = [0_u64; Self::SLICE];
        if let Some(hz) = self.small_hz {
            input[0] = hz;
        } else if context.copy_integer_limb_window(self.unit, self.cursor, &mut input[..width])?
            != Some(self.input_len)
        {
            return Err(YieldingResumeFailure::BackendInvariant);
        }
        let factor = u128::from(self.ticks.unsigned_abs());
        for limb in &input[..width] {
            let product = u128::from(*limb) * factor + self.carry;
            self.result.push(product as u64);
            self.carry = product >> 64;
        }
        self.cursor += width;
        if self.cursor == self.input_len {
            self.result.push(self.carry as u64);
            self.result.push(0);
            self.cursor = self.input_len + 1;
            self.carry = 0;
            self.phase = ClockPhase::Divide;
        }
        Ok(Self::yielded())
    }

    fn divide(&mut self) -> YieldingBifStep {
        for _ in 0..self.cursor.min(Self::SLICE) {
            self.cursor -= 1;
            let numerator = (self.remainder << 64) | u128::from(self.result[self.cursor]);
            self.result[self.cursor] = (numerator / NATIVE_TIME_UNIT as u128) as u64;
            self.remainder = numerator % NATIVE_TIME_UNIT as u128;
        }
        if self.cursor == 0 {
            self.phase = if self.ticks < 0 && self.remainder != 0 {
                ClockPhase::RoundNegative
            } else {
                ClockPhase::Trim
            };
        }
        Self::yielded()
    }

    fn round_negative(&mut self) -> YieldingBifStep {
        for _ in 0..Self::SLICE {
            let (rounded, overflow) = self.result[self.cursor].overflowing_add(1);
            self.result[self.cursor] = rounded;
            self.cursor += 1;
            if !overflow {
                self.phase = ClockPhase::Trim;
                break;
            }
        }
        Self::yielded()
    }

    fn trim(&mut self) -> YieldingBifStep {
        for _ in 0..Self::SLICE {
            if self.result.last() != Some(&0) {
                self.phase = ClockPhase::Return;
                break;
            }
            self.result.pop();
        }
        if self.result.is_empty() {
            self.phase = ClockPhase::Return;
        }
        Self::yielded()
    }

    fn resume_inner(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        match self.phase {
            ClockPhase::Init => self.initialize(context),
            ClockPhase::Multiply => self.multiply(context),
            ClockPhase::Divide => Ok(self.divide()),
            ClockPhase::RoundNegative => Ok(self.round_negative()),
            ClockPhase::Trim => Ok(self.trim()),
            ClockPhase::Return => {
                context.return_term(&[], |builder, roots| {
                    debug_assert!(roots.is_empty());
                    let value =
                        builder.integer_from_magnitude(self.ticks.is_negative(), &self.result)?;
                    builder.select_result(value)
                })?;
                Ok(YieldingBifStep::Complete { reductions: 1 })
            }
        }
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
impl YieldingBifContinuation for ClockContinuation {
    fn resume(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        match self.resume_inner(context) {
            Err(YieldingResumeFailure::Allocation)
            | Err(YieldingResumeFailure::Build)
            | Err(YieldingResumeFailure::RootInventory) => Ok(Self::yielded()),
            result => result,
        }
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
/// Uses OTP's exact positive frequency and floor conversion, including
/// bignum frequencies and results. Invalid units raise `badarg`.
///
/// OTP source: `erl_time_sup.c::system_time_1`.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "erlang", name = "system_time", arity = 1, cost = 1)]
pub fn bif_system_time_1_selected<'call>(
    _call: &mut NativeCall<'call>,
    _args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    dreamvm_bif_traits::NativeOutcome::YieldingBifStart(YieldingBifStart::new(ClockSeed {
        native_ticks: os_system_time_ns(),
    }))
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
/// computes that exact floor result from one native clock sample.
///
/// OTP source: `erts/emulator/beam/erl_time_sup.c::os_system_time_1`.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "os", name = "system_time", arity = 1, cost = 1)]
pub fn bif_os_system_time_1_selected<'call>(
    _call: &mut NativeCall<'call>,
    _args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    dreamvm_bif_traits::NativeOutcome::YieldingBifStart(YieldingBifStart::new(ClockSeed {
        native_ticks: os_system_time_ns(),
    }))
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
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "os", name = "perf_counter", arity = 0, cost = 1)]
pub fn bif_os_perf_counter_0_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_clock_integer(call, args, monotonic_time_ns())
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
/// OTP source: `erl_time_sup.c::time_offset_1`.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "erlang", name = "time_offset", arity = 1, cost = 1)]
pub fn bif_time_offset_1_selected<'call>(
    _call: &mut NativeCall<'call>,
    _args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    dreamvm_bif_traits::NativeOutcome::YieldingBifStart(YieldingBifStart::new(ClockSeed {
        native_ticks: time_epoch().offset_ns,
    }))
}

#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "erlang", name = "unique_integer", arity = 0, cost = 1)]
pub fn bif_unique_integer_0_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let value = crate::vm_registries::with_current_or_fallback(|vm| vm.next_unique_integer());
    let Some(value) = value else {
        return call
            .raise(ExceptionSpec::SystemLimit)
            .expect("an exhausted unique integer source leaves the exception terminal available");
    };
    call.return_built(args, &[], move |builder| {
        let integer = builder.signed_integer(value)?;
        builder.select(integer)
    })
    .unwrap_or_else(|rejection| {
        call.raise(crate::arith::selected_install_exception(rejection))
            .expect("a rejected unique integer leaves the exception terminal available")
    })
}

/// `erlang:unique_integer/1` accepts a proper list of `positive` and
/// `monotonic` modifiers. Repeats do not change the shared per-VM source.
/// OTP source: `erlang.erl` `unique_integer/1`.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "erlang", name = "unique_integer", arity = 1, cost = 1)]
pub fn bif_unique_integer_1_selected<'call>(
    _call: &mut NativeCall<'call>,
    _args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    dreamvm_bif_traits::NativeOutcome::YieldingBifStart(YieldingBifStart::new(UniqueIntegerSeed))
}

#[cfg(feature = "term-heap-kernel-migration")]
struct UniqueIntegerSeed;

#[cfg(feature = "term-heap-kernel-migration")]
impl YieldingBifSeed for UniqueIntegerSeed {
    fn root_seed_count(&self) -> usize {
        1
    }

    fn root_seed(&self, index: usize) -> Option<YieldingRootSeed> {
        (index == 0).then_some(YieldingRootSeed::Argument(0))
    }

    fn bind(
        self: Box<Self>,
        roots: &[YieldingRootId],
        maps: &[dreamvm_error::YieldingMapSnapshotId],
    ) -> Result<Box<dyn YieldingBifContinuation>, YieldingResumeFailure> {
        let [modifiers] = roots else {
            return Err(YieldingResumeFailure::InvalidRoot);
        };
        if !maps.is_empty() {
            return Err(YieldingResumeFailure::InvalidRoot);
        }
        Ok(Box::new(UniqueIntegerContinuation {
            modifiers: *modifiers,
            outcome: UniqueIntegerOutcome::Validating,
        }))
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
struct UniqueIntegerContinuation {
    modifiers: YieldingRootId,
    outcome: UniqueIntegerOutcome,
}

#[cfg(feature = "term-heap-kernel-migration")]
enum UniqueIntegerOutcome {
    Validating,
    Value(i64),
    Badarg,
    SystemLimit,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl YieldingBifContinuation for UniqueIntegerContinuation {
    fn resume(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        if matches!(self.outcome, UniqueIntegerOutcome::Validating) {
            for _ in 0..64 {
                match context.pop_list_root(self.modifiers)? {
                    YieldingListCell::Nil => {
                        context.release_root(self.modifiers)?;
                        self.outcome = crate::vm_registries::with_current_or_fallback(|vm| {
                            vm.next_unique_integer()
                        })
                        .map_or(
                            UniqueIntegerOutcome::SystemLimit,
                            UniqueIntegerOutcome::Value,
                        );
                        break;
                    }
                    YieldingListCell::Improper => {
                        self.outcome = UniqueIntegerOutcome::Badarg;
                        break;
                    }
                    YieldingListCell::Cons { head } => {
                        let valid = context
                            .atom_identity(head)?
                            .is_some_and(|atom| matches!(atom.as_str(), "positive" | "monotonic"));
                        context.release_root(head)?;
                        if !valid {
                            self.outcome = UniqueIntegerOutcome::Badarg;
                            break;
                        }
                    }
                }
            }
            if matches!(self.outcome, UniqueIntegerOutcome::Validating) {
                return Ok(YieldingBifStep::Yielded { reductions: 2 });
            }
        }
        let terminal = match self.outcome {
            UniqueIntegerOutcome::Value(value) => context.return_term(&[], |builder, _| {
                let integer = builder.signed_integer(value)?;
                builder.select_result(integer)
            }),
            UniqueIntegerOutcome::Badarg => context.raise_badarg(),
            UniqueIntegerOutcome::SystemLimit => context.raise_system_limit(),
            UniqueIntegerOutcome::Validating => {
                unreachable!("the scan returns before its terminal")
            }
        };
        match terminal {
            Ok(()) => Ok(YieldingBifStep::Complete { reductions: 1 }),
            Err(
                YieldingResumeFailure::Allocation
                | YieldingResumeFailure::Build
                | YieldingResumeFailure::RootInventory,
            ) => Ok(YieldingBifStep::Yielded { reductions: 1 }),
            Err(error) => Err(error),
        }
    }
}

/// Return `{Module, Name, Arity}` for a local or external fun.
///
/// `proc_lib:init_p/5` uses this value as the process dictionary's initial
/// call. A local fun whose generation is unloaded or withdrawn for purge
/// reports `[]` for its name. External funs report their stored target MFA.
///
/// OTP source: `erl_bif_info.c` `fun_info_mfa_1`.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(
    module = "erlang",
    name = "fun_info_mfa",
    arity = 1,
    cost = 1,
    wants_process = true
)]
pub fn bif_fun_info_mfa_1_selected<'call>(
    _caller: &dreamvm_term::Pid,
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    process: &mut ProcessBifContext<'_>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let parsed = (|| {
        let metadata = args
            .with_term_ref(0, |value| value.with_joined(|joined| joined.fun_metadata()))
            .map_err(crate::arith::selected_access_exception)?
            .map_err(crate::arith::selected_projection_exception)?
            .ok_or(ExceptionSpec::Badarg)?;
        let arity = args
            .with_term_ref(0, |value| value.callable_arity())
            .map_err(crate::arith::selected_access_exception)?
            .map_err(crate::arith::selected_projection_exception)?
            .ok_or(ExceptionSpec::Badarg)?;
        let function = match metadata.kind() {
            dreamvm_term::FunKind::External => Some(metadata.function().atom().clone()),
            dreamvm_term::FunKind::Local => process.local_fun_name(&metadata),
        };
        Ok::<_, ExceptionSpec>((metadata.module().atom().clone(), function, arity))
    })();
    let (module, function, arity) = match parsed {
        Ok(parsed) => parsed,
        Err(error) => return selected_fun_info_exception(call, error),
    };
    match call.return_built(args, &[], move |builder| {
        let module = builder.atom(module)?;
        let function = match function {
            Some(function) => builder.atom(function)?,
            None => builder.nil()?,
        };
        let arity = builder.small(i64::from(arity))?;
        let mfa = builder.tuple(&[module, function, arity])?;
        builder.select(mfa)
    }) {
        Ok(outcome) => outcome,
        Err(error) => {
            selected_fun_info_exception(call, crate::arith::selected_install_exception(error))
        }
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_fun_info_exception<'call>(
    call: &mut NativeCall<'call>,
    exception: ExceptionSpec,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    call.raise(exception)
        .expect("rejected fun metadata leaves the exception terminal available")
}

/// Return `{Item, Value}` for one fun property.
///
/// Local funs expose their loaded name, callable arity, captured environment,
/// fun-table indices, module digest, and the local init PID. Unloaded local
/// names are `[]`; external funs expose their target MFA and empty environment,
/// with `undefined` for local-only properties. An unknown item or a non-fun
/// raises `badarg`. `refc` is OTP's fixed local placeholder `1`.
///
/// Captured values remain in the resident root inventory while a bounded
/// continuation constructs the environment list. The pinned `erlang.beam`
/// wrapper owns `fun_info/1` and its property ordering.
///
/// OTP source: `erts/emulator/beam/erl_bif_info.c::fun_info_2`.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(
    module = "erlang",
    name = "fun_info",
    arity = 2,
    cost = 1,
    wants_process = true
)]
pub fn bif_fun_info_2_selected<'call>(
    _caller: &dreamvm_term::Pid,
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    process: &mut ProcessBifContext<'_>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let parsed = (|| {
        let metadata = args
            .with_term_ref(0, |value| value.with_joined(|joined| joined.fun_metadata()))
            .map_err(crate::arith::selected_access_exception)?
            .map_err(crate::arith::selected_projection_exception)?
            .ok_or(ExceptionSpec::Badarg)?;
        let item = args
            .with_term_ref(1, |value| value.as_atom())
            .map_err(crate::arith::selected_access_exception)?
            .map_err(crate::arith::selected_projection_exception)?
            .ok_or(ExceptionSpec::Badarg)?;
        let local = metadata.kind() == dreamvm_term::FunKind::Local;
        let undefined = SelectedFunInfoValue::Atom(erly_symbols::Atom::known("undefined"));
        let value = match item.as_str() {
            "type" => SelectedFunInfoValue::Atom(erly_symbols::Atom::known(if local {
                "local"
            } else {
                "external"
            })),
            "module" => SelectedFunInfoValue::Atom(metadata.module().atom().clone()),
            "name" => match if local {
                process.local_fun_name(&metadata)
            } else {
                Some(metadata.function().atom().clone())
            } {
                Some(name) => SelectedFunInfoValue::Atom(name),
                None => SelectedFunInfoValue::Nil,
            },
            "arity" => {
                let arity = args
                    .with_term_ref(0, |value| value.callable_arity())
                    .map_err(crate::arith::selected_access_exception)?
                    .map_err(crate::arith::selected_projection_exception)?
                    .ok_or(ExceptionSpec::Badarg)?;
                SelectedFunInfoValue::Small(i64::from(arity))
            }
            "env" => SelectedFunInfoValue::Environment(if local {
                metadata.environment_len()
            } else {
                0
            }),
            "index" if local => SelectedFunInfoValue::Small(i64::from(metadata.old_index())),
            "uniq" if local => SelectedFunInfoValue::Small(i64::from(metadata.old_uniq())),
            "new_index" if local => SelectedFunInfoValue::Small(i64::from(metadata.index())),
            "pid" if local => SelectedFunInfoValue::Pid(process.fun_info_init_pid()),
            "refc" if local => SelectedFunInfoValue::Small(1),
            "new_uniq" if local => match metadata.new_uniq().copied() {
                Some(digest) => SelectedFunInfoValue::Digest(digest),
                None => undefined,
            },
            "index" | "uniq" | "new_index" | "pid" | "refc" | "new_uniq" => undefined,
            _ => return Err(ExceptionSpec::Badarg),
        };
        Ok::<_, ExceptionSpec>((item, value))
    })();
    let (item, value) = match parsed {
        Ok(parsed) => parsed,
        Err(error) => return selected_fun_info_exception(call, error),
    };
    if let SelectedFunInfoValue::Environment(environment_len) = value
        && environment_len != 0
    {
        return dreamvm_bif_traits::NativeOutcome::YieldingBifStart(YieldingBifStart::new(
            SelectedFunInfoEnvironmentSeed { environment_len },
        ));
    }
    match call.return_built(args, &[], move |builder| {
        let item = builder.atom(item)?;
        let value = match value {
            SelectedFunInfoValue::Atom(atom) => builder.atom(atom)?,
            SelectedFunInfoValue::Small(value) => builder.small(value)?,
            SelectedFunInfoValue::Pid(pid) => builder.pid(pid)?,
            SelectedFunInfoValue::Digest(digest) => builder.binary(digest.to_vec())?,
            SelectedFunInfoValue::Nil | SelectedFunInfoValue::Environment(_) => builder.nil()?,
        };
        let result = builder.tuple(&[item, value])?;
        builder.select(result)
    }) {
        Ok(outcome) => outcome,
        Err(error) => {
            selected_fun_info_exception(call, crate::arith::selected_install_exception(error))
        }
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
enum SelectedFunInfoValue {
    Atom(erly_symbols::Atom),
    Small(i64),
    Pid(dreamvm_term::Pid),
    Digest([u8; 16]),
    Nil,
    Environment(usize),
}

#[cfg(feature = "term-heap-kernel-migration")]
struct SelectedFunInfoEnvironmentSeed {
    environment_len: usize,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl YieldingBifSeed for SelectedFunInfoEnvironmentSeed {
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
        maps: &[dreamvm_error::YieldingMapSnapshotId],
    ) -> Result<Box<dyn YieldingBifContinuation>, YieldingResumeFailure> {
        let [fun, list] = roots else {
            return Err(YieldingResumeFailure::InvalidRoot);
        };
        if !maps.is_empty() {
            return Err(YieldingResumeFailure::InvalidRoot);
        }
        Ok(Box::new(SelectedFunInfoEnvironmentContinuation {
            fun: *fun,
            list: *list,
            remaining: self.environment_len,
            child: None,
        }))
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
struct SelectedFunInfoEnvironmentContinuation {
    fun: YieldingRootId,
    list: YieldingRootId,
    remaining: usize,
    child: Option<YieldingRootId>,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl SelectedFunInfoEnvironmentContinuation {
    fn advance(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        let mut copied = 0;
        while self.remaining != 0 && copied < 32 {
            let child = match self.child {
                Some(child) => child,
                None => {
                    let child = context.retain_etf_fun_environment(self.fun, self.remaining - 1)?;
                    self.child = Some(child);
                    child
                }
            };
            context.replace_root(self.list, &[child, self.list], |builder, roots| {
                let head = builder.existing(
                    roots
                        .get(0)
                        .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                )?;
                let tail = builder.existing(
                    roots
                        .get(1)
                        .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                )?;
                let list = builder.cons(head, tail)?;
                builder.select_result(list)
            })?;
            context.release_root(child)?;
            self.child = None;
            self.remaining -= 1;
            copied += 1;
        }
        if self.remaining != 0 {
            return Ok(YieldingBifStep::Yielded { reductions: 1 });
        }
        context.return_term(&[self.list], |builder, roots| {
            let item = builder.atom(erly_symbols::Atom::known("env"))?;
            let list = builder.existing(
                roots
                    .get(0)
                    .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
            )?;
            let pair = builder.tuple(&[item, list])?;
            builder.select_result(pair)
        })?;
        Ok(YieldingBifStep::Complete { reductions: 1 })
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
impl YieldingBifContinuation for SelectedFunInfoEnvironmentContinuation {
    fn resume(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        match self.advance(context) {
            Err(
                YieldingResumeFailure::Allocation
                | YieldingResumeFailure::Build
                | YieldingResumeFailure::RootInventory,
            ) => Ok(YieldingBifStep::Yielded { reductions: 1 }),
            result => result,
        }
    }
}

/// `true` if `term` is the atom with the given name. Local helper for the
/// SSL option value checks use this helper without the process atom cache.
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

/// Remove the first exact occurrence of each right-list element.
///
/// Both operands must be proper lists. Surviving elements keep their source
/// order; integer and floating-point values compare distinctly. OTP's
/// `erl_bif_lists.c::subtract_set_build` similarly counts exact RHS keys.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(
    module = "erlang",
    name = "--",
    arity = 2,
    cost = 0,
    charge_owner = "continuation"
)]
pub fn bif_subtract_op_selected<'call>(
    _call: &mut NativeCall<'call>,
    _args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    dreamvm_bif_traits::NativeOutcome::YieldingBifStart(YieldingBifStart::new(SubtractSeed))
}

/// `erlang:subtract/2` is OTP's named alias for list subtraction.
///
/// Both spellings use the same retained-root continuation and exact equality.
/// OTP registers both entries in `erts/emulator/beam/bif.tab`.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(
    module = "erlang",
    name = "subtract",
    arity = 2,
    cost = 0,
    charge_owner = "continuation"
)]
pub fn bif_subtract_2_selected<'call>(
    _call: &mut NativeCall<'call>,
    _args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    dreamvm_bif_traits::NativeOutcome::YieldingBifStart(YieldingBifStart::new(SubtractSeed))
}

#[cfg(feature = "term-heap-kernel-migration")]
const SUBTRACT_WORK_PER_SLICE: usize = 128;
#[cfg(feature = "term-heap-kernel-migration")]
const SUBTRACT_BUILD_CHUNK: usize = 64;

#[cfg(feature = "term-heap-kernel-migration")]
struct SubtractSeed;

#[cfg(feature = "term-heap-kernel-migration")]
impl YieldingBifSeed for SubtractSeed {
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
        let [original, left_cursor, right_cursor, result] = roots else {
            return Err(YieldingResumeFailure::InvalidRoot);
        };
        if !map_snapshots.is_empty() {
            return Err(YieldingResumeFailure::InvalidRoot);
        }
        Ok(Box::new(SubtractContinuation {
            original: *original,
            left_cursor: *left_cursor,
            right_cursor: *right_cursor,
            result: *result,
            left: Vec::new(),
            right: Vec::new(),
            scratch: Vec::new(),
            groups: Vec::new(),
            phase: SubtractPhase::Left,
            pending: [0; SUBTRACT_BUILD_CHUNK],
            pending_len: 0,
            work_remainder: 0,
            reductions_pending: 0,
        }))
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Clone, Copy)]
enum SubtractPhase {
    Left,
    Right,
    Prepare,
    Sort {
        width: usize,
        start: usize,
        left: usize,
        right: usize,
    },
    Group {
        next: usize,
    },
    Filter {
        next: usize,
        low: usize,
        high: usize,
    },
    Build {
        next: usize,
    },
    Return {
        root: YieldingRootId,
    },
    Badarg,
}

#[cfg(feature = "term-heap-kernel-migration")]
struct SubtractGroup {
    key: YieldingRootId,
    remaining: usize,
}

#[cfg(feature = "term-heap-kernel-migration")]
struct SubtractContinuation {
    original: YieldingRootId,
    left_cursor: YieldingRootId,
    right_cursor: YieldingRootId,
    result: YieldingRootId,
    left: Vec<Option<YieldingRootId>>,
    right: Vec<YieldingRootId>,
    scratch: Vec<YieldingRootId>,
    groups: Vec<SubtractGroup>,
    phase: SubtractPhase,
    pending: [usize; SUBTRACT_BUILD_CHUNK],
    pending_len: usize,
    work_remainder: usize,
    reductions_pending: u32,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl SubtractContinuation {
    fn charge_work(&mut self) {
        self.work_remainder += 1;
        if self.work_remainder == 32 {
            self.work_remainder = 0;
            self.reductions_pending += 1;
        }
    }

    fn charged_step(&mut self, complete: bool) -> YieldingBifStep {
        let reductions = core::mem::take(&mut self.reductions_pending);
        if complete {
            YieldingBifStep::Complete { reductions }
        } else {
            YieldingBifStep::Yielded { reductions }
        }
    }

    fn compare(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
        left: YieldingRootId,
        right: YieldingRootId,
    ) -> Result<Option<core::cmp::Ordering>, YieldingResumeFailure> {
        use dreamvm_error::{
            YieldingSemanticPurpose, YieldingSemanticResult, YieldingSemanticStep,
        };
        match context.advance_semantic_pair(
            left,
            right,
            YieldingSemanticPurpose::TotalOrder,
            SUBTRACT_WORK_PER_SLICE as u32,
        )? {
            YieldingSemanticStep::Pending { reductions } => {
                self.reductions_pending += reductions;
                Ok(None)
            }
            YieldingSemanticStep::Ready {
                result: YieldingSemanticResult::Ordering(order),
                reductions,
            } => {
                self.reductions_pending += reductions;
                Ok(Some(order))
            }
            _ => Err(YieldingResumeFailure::BackendInvariant),
        }
    }

    fn filter_next(&mut self, next: usize) {
        self.phase = SubtractPhase::Filter {
            next: next + 1,
            low: 0,
            high: self.groups.len(),
        };
        self.charge_work();
    }

    fn flush(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<(), YieldingResumeFailure> {
        if self.pending_len == 0 {
            return Ok(());
        }
        let len = self.pending_len;
        let mut roots = [self.result; SUBTRACT_BUILD_CHUNK + 1];
        for (slot, index) in self.pending[..len].iter().enumerate() {
            roots[slot + 1] = self.left[*index].ok_or(YieldingResumeFailure::InvalidRoot)?;
        }
        context.replace_root(self.result, &roots[..len + 1], move |builder, cohort| {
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
        for index in &self.pending[..len] {
            context.release_root(
                self.left[*index]
                    .take()
                    .ok_or(YieldingResumeFailure::InvalidRoot)?,
            )?;
        }
        self.pending_len = 0;
        Ok(())
    }

    fn resume_inner(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        for _ in 0..SUBTRACT_WORK_PER_SLICE {
            match self.phase {
                SubtractPhase::Left => {
                    if matches!(
                        context.etf_term_class(self.left_cursor)?,
                        LexicalTermClass::ListCell
                    ) {
                        self.left
                            .try_reserve(1)
                            .map_err(|_| YieldingResumeFailure::Allocation)?;
                    }
                    match context.pop_list_root(self.left_cursor)? {
                        YieldingListCell::Cons { head } => {
                            self.left.push(Some(head));
                            self.charge_work();
                        }
                        YieldingListCell::Nil => self.phase = SubtractPhase::Right,
                        YieldingListCell::Improper => self.phase = SubtractPhase::Badarg,
                    }
                }
                SubtractPhase::Right => {
                    if matches!(
                        context.etf_term_class(self.right_cursor)?,
                        LexicalTermClass::ListCell
                    ) {
                        self.right
                            .try_reserve(1)
                            .map_err(|_| YieldingResumeFailure::Allocation)?;
                    }
                    match context.pop_list_root(self.right_cursor)? {
                        YieldingListCell::Cons { head } => {
                            self.right.push(head);
                            self.charge_work();
                        }
                        YieldingListCell::Nil => {
                            self.phase = if self.right.is_empty() || self.left.is_empty() {
                                SubtractPhase::Return {
                                    root: self.original,
                                }
                            } else {
                                SubtractPhase::Prepare
                            };
                        }
                        YieldingListCell::Improper => self.phase = SubtractPhase::Badarg,
                    }
                }
                SubtractPhase::Prepare => {
                    self.scratch
                        .try_reserve(self.right.len())
                        .map_err(|_| YieldingResumeFailure::Allocation)?;
                    self.groups
                        .try_reserve(self.right.len())
                        .map_err(|_| YieldingResumeFailure::Allocation)?;
                    self.phase = if self.right.len() == 1 {
                        SubtractPhase::Group { next: 0 }
                    } else {
                        SubtractPhase::Sort {
                            width: 1,
                            start: 0,
                            left: 0,
                            right: 1,
                        }
                    };
                }
                SubtractPhase::Sort {
                    width,
                    start,
                    left,
                    right,
                } => {
                    let middle = start.saturating_add(width).min(self.right.len());
                    let end = middle.saturating_add(width).min(self.right.len());
                    if left == middle && right == end {
                        if end == self.right.len() {
                            core::mem::swap(&mut self.right, &mut self.scratch);
                            self.scratch.clear();
                            let width = width.saturating_mul(2);
                            self.phase = if width >= self.right.len() {
                                SubtractPhase::Group { next: 0 }
                            } else {
                                SubtractPhase::Sort {
                                    width,
                                    start: 0,
                                    left: 0,
                                    right: width,
                                }
                            };
                        } else {
                            self.phase = SubtractPhase::Sort {
                                width,
                                start: end,
                                left: end,
                                right: end.saturating_add(width).min(self.right.len()),
                            };
                        }
                        continue;
                    }
                    let take_left = if left == middle {
                        false
                    } else if right == end {
                        true
                    } else {
                        let Some(order) =
                            self.compare(context, self.right[left], self.right[right])?
                        else {
                            return Ok(self.charged_step(false));
                        };
                        order != core::cmp::Ordering::Greater
                    };
                    let (left, right) = if take_left {
                        self.scratch.push(self.right[left]);
                        (left + 1, right)
                    } else {
                        self.scratch.push(self.right[right]);
                        (left, right + 1)
                    };
                    self.phase = SubtractPhase::Sort {
                        width,
                        start,
                        left,
                        right,
                    };
                    self.charge_work();
                }
                SubtractPhase::Group { next } => {
                    if next == self.right.len() {
                        self.phase = SubtractPhase::Filter {
                            next: 0,
                            low: 0,
                            high: self.groups.len(),
                        };
                        continue;
                    }
                    let key = self.right[next];
                    let duplicate = if let Some(group) = self.groups.last() {
                        let previous = group.key;
                        let Some(order) = self.compare(context, previous, key)? else {
                            return Ok(self.charged_step(false));
                        };
                        order == core::cmp::Ordering::Equal
                    } else {
                        false
                    };
                    if duplicate {
                        context.release_root(key)?;
                        let group = self
                            .groups
                            .last_mut()
                            .ok_or(YieldingResumeFailure::BackendInvariant)?;
                        group.remaining += 1;
                    } else {
                        self.groups.push(SubtractGroup { key, remaining: 1 });
                    }
                    self.phase = SubtractPhase::Group { next: next + 1 };
                    self.charge_work();
                }
                SubtractPhase::Filter { next, low, high } => {
                    if next == self.left.len() {
                        self.phase = SubtractPhase::Build {
                            next: self.left.len(),
                        };
                        continue;
                    }
                    if low == high {
                        self.filter_next(next);
                        continue;
                    }
                    let middle = low + (high - low) / 2;
                    let key = self.left[next].ok_or(YieldingResumeFailure::InvalidRoot)?;
                    let Some(order) = self.compare(context, key, self.groups[middle].key)? else {
                        return Ok(self.charged_step(false));
                    };
                    match order {
                        core::cmp::Ordering::Less => {
                            self.phase = SubtractPhase::Filter {
                                next,
                                low,
                                high: middle,
                            };
                        }
                        core::cmp::Ordering::Greater => {
                            self.phase = SubtractPhase::Filter {
                                next,
                                low: middle + 1,
                                high,
                            };
                        }
                        core::cmp::Ordering::Equal => {
                            if self.groups[middle].remaining != 0 {
                                context.release_root(key)?;
                                self.left[next] = None;
                                self.groups[middle].remaining -= 1;
                            }
                            self.filter_next(next);
                        }
                    }
                }
                SubtractPhase::Build { next } => {
                    if self.pending_len == SUBTRACT_BUILD_CHUNK || next == 0 {
                        self.flush(context)?;
                        if next == 0 {
                            self.phase = SubtractPhase::Return { root: self.result };
                        }
                        continue;
                    }
                    let next = next - 1;
                    if self.left[next].is_some() {
                        self.pending[self.pending_len] = next;
                        self.pending_len += 1;
                    }
                    self.phase = SubtractPhase::Build { next };
                    self.charge_work();
                }
                SubtractPhase::Return { root } => {
                    context.return_root(root)?;
                    return Ok(self.charged_step(true));
                }
                SubtractPhase::Badarg => {
                    context.raise_badarg()?;
                    return Ok(self.charged_step(true));
                }
            }
        }
        Ok(self.charged_step(false))
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
impl YieldingBifContinuation for SubtractContinuation {
    fn resume(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        match self.resume_inner(context) {
            Err(
                YieldingResumeFailure::Allocation
                | YieldingResumeFailure::Build
                | YieldingResumeFailure::RootInventory,
            ) => {
                let step = self.charged_step(false);
                Ok(match step {
                    YieldingBifStep::Yielded { reductions } => YieldingBifStep::Yielded {
                        reductions: reductions.max(1),
                    },
                    _ => unreachable!("an incomplete subtraction always yields"),
                })
            }
            result => result,
        }
    }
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
#[cfg(feature = "term-heap-kernel-migration")]
enum SelectedTupleToListRejection {
    Badarg,
    SystemLimit,
    Projection(RegionSetTermProjectionRejection),
    Install(NativeCallInstallRejection),
    Invariant,
}

#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "erlang", name = "tuple_to_list", arity = 1, cost = 1)]
pub fn bif_tuple_to_list_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let pins = args.with_term_ref(0, |tuple| {
        let Some(arity) = tuple
            .tuple_arity()
            .map_err(SelectedTupleToListRejection::Projection)?
        else {
            return Err(SelectedTupleToListRejection::Badarg);
        };
        let mut pins = Vec::new();
        pins.try_reserve_exact(arity)
            .map_err(|_| SelectedTupleToListRejection::SystemLimit)?;
        for index in 0..arity {
            match tuple.with_tuple_element(index, |child| call.pin(child)) {
                Ok(Some(Ok(pin))) => pins.push(pin),
                Ok(Some(Err(failure))) => {
                    return Err(SelectedTupleToListRejection::Install(failure));
                }
                Err(error) => return Err(SelectedTupleToListRejection::Projection(error)),
                Ok(None) => return Err(SelectedTupleToListRejection::Invariant),
            }
        }
        Ok(pins)
    });
    let pins = match pins {
        Ok(Ok(pins)) => pins,
        Ok(Err(SelectedTupleToListRejection::Badarg)) => {
            return selected_setelement_exception(call, ExceptionSpec::Badarg);
        }
        Ok(Err(SelectedTupleToListRejection::SystemLimit))
        | Ok(Err(SelectedTupleToListRejection::Projection(
            RegionSetTermProjectionRejection::Allocation,
        )))
        | Err(BifArgAccessRejection::Projection(RegionSetTermProjectionRejection::Allocation)) => {
            return selected_setelement_exception(call, ExceptionSpec::SystemLimit);
        }
        Ok(Err(SelectedTupleToListRejection::Install(failure))) => {
            return selected_setelement_install_failure(call, failure);
        }
        Ok(Err(SelectedTupleToListRejection::Projection(_)))
        | Ok(Err(SelectedTupleToListRejection::Invariant))
        | Err(_) => return selected_setelement_exception(call, ExceptionSpec::RustPanic),
    };
    let outcome = call.return_built_with_pins(args, &[], &pins, |builder| {
        let mut list = builder.nil()?;
        for index in (0..pins.len()).rev() {
            let head = builder.pinned(index)?;
            list = builder.cons(head, list)?;
        }
        builder.select(list)
    });
    match outcome {
        Ok(outcome) => outcome,
        Err(failure) => selected_setelement_install_failure(call, failure),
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
// to intern into / read back. Both selected list conversion rows use the
// lexical process capability; existing-only lookup never inserts a name.
// All atom conversion rows use the lexical process capability and the same
// canonical node atom table.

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
    selected_list_to_atom(call, args, process, false)
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_list_to_atom<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    process: &mut ProcessBifContext<'_>,
    existing_only: bool,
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
            let exception = if existing_only {
                ExceptionSpec::Badarg
            } else {
                ExceptionSpec::SystemLimit
            };
            return selected_list_to_atom_exception(call, exception);
        }
        TermRefListVisit::Stopped { .. } | TermRefListVisit::Cycle { .. } => {
            return selected_list_to_atom_exception(call, ExceptionSpec::RustPanic);
        }
    }

    let name = match name.as_str() {
        Ok(name) => name,
        Err(_) => return selected_list_to_atom_exception(call, ExceptionSpec::RustPanic),
    };
    let atom = if existing_only {
        match process.existing_atom_name(name) {
            Some(atom) => atom,
            None => return selected_list_to_atom_exception(call, ExceptionSpec::Badarg),
        }
    } else {
        match process.intern_atom_name(name) {
            Ok(atom) => atom,
            Err(SelectedAtomInternRejection::SystemLimit) => {
                return selected_list_to_atom_exception(call, ExceptionSpec::SystemLimit);
            }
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

/// Convert a resident character list to an atom already admitted by this VM.
///
/// Validation follows `list_to_atom/1`, but a missing canonical name raises
/// `badarg` without inserting it. OTP source: `bif.c::list_to_existing_atom_1`
/// and `utils.c::erts_unicode_list_to_buf`.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(
    module = "erlang",
    name = "list_to_existing_atom",
    arity = 1,
    cost = 1,
    wants_process = true
)]
pub fn bif_list_to_existing_atom_selected<'call>(
    _caller: &dreamvm_term::Pid,
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    process: &mut ProcessBifContext<'_>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_list_to_atom(call, args, process, true)
}

// ---------------------------------------------------------------------------
// erlang:integer_to_list/1
// ---------------------------------------------------------------------------

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_integer_text(
    args: BifArgs<'_>,
    radix_argument: Option<usize>,
) -> Result<String, ExceptionSpec> {
    let radix = if let Some(index) = radix_argument {
        match args.with_term_ref(index, |value| value.integer_sign_magnitude()) {
            Ok(Ok(TermIntegerSignMagnitude::Nonnegative(radix @ 2..=36))) => radix as u32,
            Ok(Ok(_)) => return Err(ExceptionSpec::Badarg),
            Ok(Err(rejection)) => {
                return Err(crate::arith::selected_projection_exception(rejection));
            }
            Err(rejection) => return Err(crate::arith::selected_access_exception(rejection)),
        }
    } else {
        10
    };
    let integer = match args.with_term_ref(0, |value| value.as_number()) {
        Ok(Ok(Some(TermNumber::Integer(integer)))) => integer,
        Ok(Ok(_)) => return Err(ExceptionSpec::Badarg),
        Ok(Err(rejection)) => return Err(crate::arith::selected_projection_exception(rejection)),
        Err(rejection) => return Err(crate::arith::selected_access_exception(rejection)),
    };
    Ok(integer.to_str_radix(radix).to_uppercase())
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_integer_text_exception<'call>(
    call: &mut NativeCall<'call>,
    exception: ExceptionSpec,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    call.raise(exception)
        .expect("rejected integer conversion leaves the exception terminal available")
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_integer_list<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    radix_argument: Option<usize>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let text = match selected_integer_text(args, radix_argument) {
        Ok(text) => text,
        Err(exception) => return selected_integer_text_exception(call, exception),
    };
    match call.return_built(args, &[], move |builder| {
        let mut list = builder.nil()?;
        for byte in text.bytes().rev() {
            let digit = builder.small(i64::from(byte))?;
            list = builder.cons(digit, list)?;
        }
        builder.select(list)
    }) {
        Ok(outcome) => outcome,
        Err(rejection) => selected_integer_text_exception(
            call,
            crate::arith::selected_install_exception(rejection),
        ),
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "erlang", name = "integer_to_list", arity = 1, cost = 1)]
pub fn bif_integer_to_list_1_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_integer_list(call, args, None)
}

#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "erlang", name = "integer_to_list", arity = 2, cost = 1)]
pub fn bif_integer_to_list_2_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_integer_list(call, args, Some(1))
}

// ---------------------------------------------------------------------------
// erlang:integer_to_binary/{1,2}
// ---------------------------------------------------------------------------

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_integer_binary<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    radix_argument: Option<usize>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let text = match selected_integer_text(args, radix_argument) {
        Ok(text) => text,
        Err(exception) => return selected_integer_text_exception(call, exception),
    };
    match call.return_binary(args, text.into_bytes()) {
        Ok(outcome) => outcome,
        Err(rejection) => selected_integer_text_exception(
            call,
            crate::arith::selected_install_exception(rejection),
        ),
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "erlang", name = "integer_to_binary", arity = 1, cost = 1)]
pub fn bif_integer_to_binary_1_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_integer_binary(call, args, None)
}

#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "erlang", name = "integer_to_binary", arity = 2, cost = 1)]
pub fn bif_integer_to_binary_2_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_integer_binary(call, args, Some(1))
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
#[cfg(feature = "term-heap-kernel-migration")]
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
#[cfg(feature = "term-heap-kernel-migration")]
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
#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Clone, Copy)]
enum SelectedFloatFormat {
    Legacy,
    Short,
    Fixed(i64),
    Scientific(i64),
}

#[cfg(feature = "term-heap-kernel-migration")]
struct SelectedFloatOptions {
    format: SelectedFloatFormat,
    compact: bool,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl Default for SelectedFloatOptions {
    fn default() -> Self {
        Self {
            format: SelectedFloatFormat::Legacy,
            compact: false,
        }
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_float_option(
    value: TermRef<'_>,
    options: &mut SelectedFloatOptions,
) -> Result<(), ExceptionSpec> {
    if let Some(atom) = value
        .as_atom()
        .map_err(crate::arith::selected_projection_exception)?
    {
        match atom.as_str() {
            "compact" => options.compact = true,
            "short" => options.format = SelectedFloatFormat::Short,
            _ => return Err(ExceptionSpec::Badarg),
        }
        return Ok(());
    }
    if value
        .tuple_arity()
        .map_err(crate::arith::selected_projection_exception)?
        != Some(2)
    {
        return Err(ExceptionSpec::Badarg);
    }
    let tag = value
        .with_tuple_element(0, |child| child.as_atom())
        .map_err(crate::arith::selected_projection_exception)?
        .ok_or(ExceptionSpec::RustPanic)?
        .map_err(crate::arith::selected_projection_exception)?
        .ok_or(ExceptionSpec::Badarg)?;
    // OTP's `is_small(tp[2])` rejects bignums even when their value fits i64.
    let precision = value
        .with_tuple_element(1, |child| child.as_small())
        .map_err(crate::arith::selected_projection_exception)?
        .ok_or(ExceptionSpec::RustPanic)?
        .ok_or(ExceptionSpec::Badarg)?;
    options.format = match tag.as_str() {
        "decimals" => SelectedFloatFormat::Fixed(precision),
        "scientific" => SelectedFloatFormat::Scientific(precision),
        _ => return Err(ExceptionSpec::Badarg),
    };
    Ok(())
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_float_options(args: BifArgs<'_>) -> Result<SelectedFloatOptions, ExceptionSpec> {
    let mut options = SelectedFloatOptions::default();
    let mut stopped_by = None;
    let visited = args
        .with_term_ref(1, |list| {
            list.visit_list(usize::MAX, |item| match item {
                TermRefListItem::Element(value) => {
                    if let Err(exception) = selected_float_option(value, &mut options) {
                        stopped_by = Some(exception);
                        false
                    } else {
                        true
                    }
                }
                TermRefListItem::ImproperTail(_) => true,
            })
        })
        .map_err(crate::arith::selected_access_exception)?
        .map_err(crate::arith::selected_projection_exception)?;
    if let Some(exception) = stopped_by {
        return if matches!(visited, TermRefListVisit::Stopped { .. }) {
            Err(exception)
        } else {
            Err(ExceptionSpec::RustPanic)
        };
    }
    match visited {
        TermRefListVisit::Proper { .. } => Ok(options),
        TermRefListVisit::Improper { .. } => Err(ExceptionSpec::Badarg),
        TermRefListVisit::Limit { .. } => Err(ExceptionSpec::SystemLimit),
        TermRefListVisit::Stopped { .. } | TermRefListVisit::Cycle { .. } => {
            Err(ExceptionSpec::RustPanic)
        }
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_float_with_options(
    f: f64,
    options: SelectedFloatOptions,
) -> Result<String, ExceptionSpec> {
    use dreamvm_term::format_float;

    // OTP's output buffer is 256 bytes (char fbuf[256]). The format call
    // raises badarg if the formatted string would be >= 256 chars. We mirror
    // this by checking the formatted result length after the fact.
    const OTP_BUF_SIZE: usize = 256;

    let s = match options.format {
        // OTP `bif.c:3372`: SYS_DEFAULT_FLOAT_DECIMALS == 20, and the
        // legacy path calls `sys_double_to_chars_ext`, which is %.20e.
        SelectedFloatFormat::Legacy => format_float_scientific(f, 20),
        SelectedFloatFormat::Short => format_float(f),
        SelectedFloatFormat::Fixed(n) => {
            // Negative decimals always raise badarg (sys_double_to_chars_fast
            // returns -1 for n < 0).
            if !(0..OTP_BUF_SIZE as i64).contains(&n) {
                return Err(ExceptionSpec::Badarg);
            }
            format_fixed_otp(f, n as usize, options.compact)
        }
        SelectedFloatFormat::Scientific(n) => {
            // Negative scientific precision: glibc treats as default (6).
            let effective_n = if n < 0 {
                6usize
            } else if n < OTP_BUF_SIZE as i64 {
                n as usize
            } else {
                return Err(ExceptionSpec::Badarg);
            };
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
        return Err(ExceptionSpec::Badarg);
    }

    Ok(s)
}

/// `erlang:float_to_binary/1` -- equivalent to `float_to_binary(F, [{scientific, 20}])`.
///
/// OTP source: `erts/emulator/beam/bif.c::float_to_binary_1`
/// (delegates to `do_float_to_binary` with `opts = NIL`).
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "erlang", name = "float_to_binary", arity = 1, cost = 1)]
pub fn bif_float_to_binary_1_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let text = match selected_float_scientific_20(args) {
        Ok(text) => text,
        Err(exception) => return selected_float_format_exception(call, exception),
    };
    match call.return_binary(args, text.into_bytes()) {
        Ok(outcome) => outcome,
        Err(rejection) => selected_float_format_exception(
            call,
            crate::arith::selected_install_exception(rejection),
        ),
    }
}

/// `erlang:float_to_binary/2` -- format a float per the option list.
///
/// OTP source: `erts/emulator/beam/bif.c::do_float_to_charbuf` and
/// `float_to_binary_2`. The lexical option walk validates the whole proper
/// list before result publication.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "erlang", name = "float_to_binary", arity = 2, cost = 1)]
pub fn bif_float_to_binary_2_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let text = match selected_float_with_options_args(args) {
        Ok(text) => text,
        Err(exception) => return selected_float_format_exception(call, exception),
    };
    match call.return_binary(args, text.into_bytes()) {
        Ok(outcome) => outcome,
        Err(rejection) => selected_float_format_exception(
            call,
            crate::arith::selected_install_exception(rejection),
        ),
    }
}

/// `erlang:float_to_list/1` -- equivalent to `float_to_list(F, [{scientific, 20}])`.
///
/// OTP source: `erts/emulator/beam/bif.c::float_to_list_1`.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "erlang", name = "float_to_list", arity = 1, cost = 1)]
pub fn bif_float_to_list_1_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let text = match selected_float_scientific_20(args) {
        Ok(text) => text,
        Err(exception) => return selected_float_format_exception(call, exception),
    };
    match call.return_built(args, &[], move |builder| {
        let mut list = builder.nil()?;
        for byte in text.bytes().rev() {
            let character = builder.small(i64::from(byte))?;
            list = builder.cons(character, list)?;
        }
        builder.select(list)
    }) {
        Ok(outcome) => outcome,
        Err(rejection) => selected_float_format_exception(
            call,
            crate::arith::selected_install_exception(rejection),
        ),
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_float_scientific_20(args: BifArgs<'_>) -> Result<String, ExceptionSpec> {
    Ok(format_float_scientific(selected_float_value(args)?, 20))
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_float_value(args: BifArgs<'_>) -> Result<f64, ExceptionSpec> {
    let float = args
        .with_term_ref(0, |value| value.as_number())
        .map_err(crate::arith::selected_access_exception)?
        .map_err(crate::arith::selected_projection_exception)?;
    let Some(TermNumber::Float(float)) = float else {
        return Err(ExceptionSpec::Badarg);
    };
    Ok(float)
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_float_with_options_args(args: BifArgs<'_>) -> Result<String, ExceptionSpec> {
    let float = selected_float_value(args)?;
    let options = selected_float_options(args)?;
    selected_float_with_options(float, options)
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_float_format_exception<'call>(
    call: &mut NativeCall<'call>,
    exception: ExceptionSpec,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    call.raise(exception)
        .expect("one float format call installs one terminal")
}

/// `erlang:float_to_list/2` -- format a float per the option list as a charlist.
///
/// OTP source: `erts/emulator/beam/bif.c::do_float_to_charbuf` and
/// `float_to_list_2`.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "erlang", name = "float_to_list", arity = 2, cost = 1)]
pub fn bif_float_to_list_2_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let text = match selected_float_with_options_args(args) {
        Ok(text) => text,
        Err(exception) => return selected_float_format_exception(call, exception),
    };
    match call.return_built(args, &[], move |builder| {
        let mut list = builder.nil()?;
        for byte in text.bytes().rev() {
            let character = builder.small(i64::from(byte))?;
            list = builder.cons(character, list)?;
        }
        builder.select(list)
    }) {
        Ok(outcome) => outcome,
        Err(rejection) => selected_float_format_exception(
            call,
            crate::arith::selected_install_exception(rejection),
        ),
    }
}

// ---------------------------------------------------------------------------
// erlang:list_to_float/1
// ---------------------------------------------------------------------------

/// Selected `erlang:list_to_float/1` validates the entire proper byte list
/// before parsing, including bytes after an embedded NUL. OTP's
/// `intlist_to_buf` rejects a non-byte head or improper tail before the shared
/// C-string parser sees the prefix. Source: `bif.c::list_to_float_1` and
/// `utils.c::intlist_to_buf` in the pinned OTP emulator.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "erlang", name = "list_to_float", arity = 1, cost = 1)]
pub fn bif_list_to_float_1_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let mut bytes = Vec::new();
    let mut stopped_by = None;
    let visited = args.with_term_ref(0, |list| {
        list.visit_list(usize::MAX, |item| match item {
            TermRefListItem::Element(value) => {
                let Some(byte) = value
                    .as_small()
                    .and_then(|number| u8::try_from(number).ok())
                else {
                    stopped_by = Some(ExceptionSpec::Badarg);
                    return false;
                };
                if bytes.try_reserve(1).is_err() {
                    stopped_by = Some(ExceptionSpec::SystemLimit);
                    return false;
                }
                bytes.push(byte);
                true
            }
            TermRefListItem::ImproperTail(_) => true,
        })
    });
    let visited = match visited {
        Ok(Ok(visited)) => visited,
        Ok(Err(rejection)) => {
            return call
                .raise(crate::arith::selected_projection_exception(rejection))
                .expect("one float call installs one terminal");
        }
        Err(rejection) => {
            return call
                .raise(crate::arith::selected_access_exception(rejection))
                .expect("one float call installs one terminal");
        }
    };
    if let Some(exception) = stopped_by {
        return call
            .raise(if matches!(visited, TermRefListVisit::Stopped { .. }) {
                exception
            } else {
                ExceptionSpec::RustPanic
            })
            .expect("one float call installs one terminal");
    }
    if !matches!(visited, TermRefListVisit::Proper { .. }) {
        let exception = if matches!(visited, TermRefListVisit::Improper { .. }) {
            ExceptionSpec::Badarg
        } else {
            ExceptionSpec::RustPanic
        };
        return call
            .raise(exception)
            .expect("one float call installs one terminal");
    }
    let value = match parse_selected_float_c_string(&bytes) {
        Ok(value) => value,
        Err(exception) => {
            return call
                .raise(exception)
                .expect("one float call installs one terminal");
        }
    };
    match call.return_built(args, &[], move |builder| {
        let value = builder.float(value)?;
        builder.select(value)
    }) {
        Ok(outcome) => outcome,
        Err(rejection) => call
            .raise(crate::arith::selected_install_exception(rejection))
            .expect("a rejected float build leaves the exception terminal available"),
    }
}

// ---------------------------------------------------------------------------
// erlang:binary_to_float/1
// ---------------------------------------------------------------------------

/// Parse the C string that OTP obtains after copying a byte list or bitstring.
/// Both BIFs append a NUL before calling `sys_chars_to_double`, so an embedded
/// NUL also ends the parsed prefix. The scanner accepts either comma or dot
/// as the radix character, then `strtod` tries both radix forms.
/// A comma needs one fallible private copy for Rust's locale-free float parser.
///
/// OTP source: `erts/emulator/beam/bif.c::binary_to_float_1` and
/// `erts/emulator/sys/unix/sys_float.c::sys_chars_to_double`.
#[cfg(feature = "term-heap-kernel-migration")]
fn parse_selected_float_c_string(bytes: &[u8]) -> Result<f64, ExceptionSpec> {
    let end = bytes
        .iter()
        .position(|byte| *byte == 0)
        .unwrap_or(bytes.len());
    let bytes = &bytes[..end];
    let mut i = 0;
    if i < bytes.len() && matches!(bytes[i], b'+' | b'-') {
        i += 1;
    }
    let int_start = i;
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        i += 1;
    }
    if i == int_start || i == bytes.len() || !matches!(bytes[i], b'.' | b',') {
        return Err(ExceptionSpec::Badarg);
    }
    let radix = i;
    i += 1;
    let frac_start = i;
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        i += 1;
    }
    if i == frac_start {
        return Err(ExceptionSpec::Badarg);
    }
    if i < bytes.len() && matches!(bytes[i], b'e' | b'E') {
        i += 1;
        if i < bytes.len() && matches!(bytes[i], b'+' | b'-') {
            i += 1;
        }
        let exp_start = i;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            i += 1;
        }
        if i == exp_start {
            return Err(ExceptionSpec::Badarg);
        }
    }
    if i != bytes.len() {
        return Err(ExceptionSpec::Badarg);
    }

    let mut comma_bytes = Vec::new();
    let normalized = if bytes[radix] == b',' {
        comma_bytes
            .try_reserve_exact(bytes.len())
            .map_err(|_| ExceptionSpec::SystemLimit)?;
        comma_bytes.extend_from_slice(bytes);
        comma_bytes[radix] = b'.';
        comma_bytes.as_slice()
    } else {
        bytes
    };
    let text = std::str::from_utf8(normalized).map_err(|_| ExceptionSpec::Badarg)?;
    let value: f64 = text.parse().map_err(|_| ExceptionSpec::Badarg)?;
    value
        .is_finite()
        .then_some(value)
        .ok_or(ExceptionSpec::Badarg)
}

/// Selected `erlang:binary_to_float/1` over a lexical whole-byte bitstring.
/// A partial bitstring or non-binary argument raises `badarg`. Parsing borrows
/// the resident bytes; only comma normalization allocates before the result
/// terminal is installed.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "erlang", name = "binary_to_float", arity = 1, cost = 1)]
pub fn bif_binary_to_float_1_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let value = match args.with_term_ref(0, |value| {
        value.with_binary_bytes(parse_selected_float_c_string)
    }) {
        Ok(Ok(Some(Ok(value)))) => value,
        Ok(Ok(Some(Err(exception)))) => {
            return call
                .raise(exception)
                .expect("one float call installs one terminal");
        }
        Ok(Ok(None)) => {
            return call
                .raise(ExceptionSpec::Badarg)
                .expect("one float call installs one terminal");
        }
        Ok(Err(rejection)) => {
            return call
                .raise(crate::arith::selected_projection_exception(rejection))
                .expect("one float call installs one terminal");
        }
        Err(rejection) => {
            return call
                .raise(crate::arith::selected_access_exception(rejection))
                .expect("one float call installs one terminal");
        }
    };
    match call.return_built(args, &[], move |builder| {
        let value = builder.float(value)?;
        builder.select(value)
    }) {
        Ok(outcome) => outcome,
        Err(rejection) => call
            .raise(crate::arith::selected_install_exception(rejection))
            .expect("a rejected float build leaves the exception terminal available"),
    }
}

// ---------------------------------------------------------------------------
// erlang:iolist_to_binary/1
// ---------------------------------------------------------------------------

/// `erlang:iolist_to_binary/1` -- flatten an iolist into a single binary.
///
/// An iolist is a (possibly deep) list whose elements may be:
///   - a byte integer in the range 0..=255,
///   - a whole-byte binary,
///   - a nested iolist (recursively valid).
///
/// A bare whole-byte bitstring is also accepted and returned unchanged.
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
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "erlang", name = "iolist_to_binary", arity = 1, cost = 1)]
pub fn bif_iolist_to_binary_1_selected<'call>(
    _call: &mut NativeCall<'call>,
    _args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    dreamvm_bif_traits::NativeOutcome::YieldingBifStart(start_iolist_to_binary_selected())
}

// ---------------------------------------------------------------------------
// erlang:iolist_to_iovec/1
// ---------------------------------------------------------------------------

/// `erlang:iolist_to_iovec/1` follows OTP's byte-aligned iodata
/// traversal and returns one binary segment for nonempty input.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "erlang", name = "iolist_to_iovec", arity = 1, cost = 1)]
pub fn bif_iolist_to_iovec_selected<'call>(
    _call: &mut NativeCall<'call>,
    _args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    dreamvm_bif_traits::NativeOutcome::YieldingBifStart(YieldingBifStart::new(ListToBinarySeed {
        top_form: IolistTopForm::Iodata,
        result_form: IolistResultForm::Iovec,
    }))
}

/// Count an iodata tree through the same rooted, yielding walk used for
/// binary conversion, without allocating a destination binary.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "erlang", name = "iolist_size", arity = 1, cost = 1)]
pub fn bif_iolist_size_selected<'call>(
    _call: &mut NativeCall<'call>,
    _args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    dreamvm_bif_traits::NativeOutcome::YieldingBifStart(YieldingBifStart::new(ListToBinarySeed {
        top_form: IolistTopForm::Iodata,
        result_form: IolistResultForm::Size,
    }))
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
/// OTP's `BIF_RET2(am_true, reds)` applies the extra charge with its
/// successful return. The selected continuation supplies the same capped
/// charge when the `true` terminal commits.
///
/// `N` must be a non-negative integer; values greater than `CONTEXT_REDS`
/// (2000) are capped to `CONTEXT_REDS` by OTP to prevent a single BIF call
/// from consuming more than one scheduler slot.
///
/// OTP source: `erts/emulator/beam/bif.c` `bump_reductions_1`.
/// Charge OTP's capped extra reductions only after the selected terminal
/// commits. OTP rejects bignums even when their numeric value is positive.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "erlang", name = "bump_reductions", arity = 1, cost = 1)]
pub fn bif_bump_reductions_1_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let reductions = match args.with_term_ref(0, |value| value.as_small()) {
        Ok(Some(value)) if value >= 0 => value.min(2000) as u32,
        Ok(_) => return selected_binary_part_exception(call, ExceptionSpec::Badarg),
        Err(_) => return selected_binary_part_exception(call, ExceptionSpec::RustPanic),
    };
    dreamvm_bif_traits::NativeOutcome::YieldingBifStart(YieldingBifStart::new(BumpReductionsSeed {
        reductions,
    }))
}

#[cfg(feature = "term-heap-kernel-migration")]
struct BumpReductionsSeed {
    reductions: u32,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl YieldingBifSeed for BumpReductionsSeed {
    fn root_seed_count(&self) -> usize {
        0
    }

    fn root_seed(&self, _index: usize) -> Option<YieldingRootSeed> {
        None
    }

    fn bind(
        self: Box<Self>,
        roots: &[YieldingRootId],
        map_snapshots: &[dreamvm_error::YieldingMapSnapshotId],
    ) -> Result<Box<dyn YieldingBifContinuation>, YieldingResumeFailure> {
        if !roots.is_empty() || !map_snapshots.is_empty() {
            return Err(YieldingResumeFailure::InvalidRoot);
        }
        Ok(Box::new(BumpReductionsContinuation {
            reductions: self.reductions,
        }))
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
struct BumpReductionsContinuation {
    reductions: u32,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl YieldingBifContinuation for BumpReductionsContinuation {
    fn resume(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        match context.return_term(&[], |builder, _| {
            let value = builder.atom(erly_symbols::Atom::known("true"))?;
            builder.select_result(value)
        }) {
            Ok(()) => Ok(YieldingBifStep::Complete {
                reductions: self.reductions,
            }),
            Err(
                YieldingResumeFailure::Allocation
                | YieldingResumeFailure::Build
                | YieldingResumeFailure::RootInventory,
            ) => Ok(YieldingBifStep::Yielded { reductions: 0 }),
            Err(error) => Err(error),
        }
    }
}

/// `erlang:list_to_binary/1` -- same surface as `iolist_to_binary/1` per
/// OTP. The two BIFs share the `erts_iolist_to_buf` implementation
/// (`erts/emulator/beam/erl_iolist.c`); the only difference is
/// `list_to_binary` rejects a bare top-level binary (`is_list` guard at
/// the top frame), where `iolist_to_binary` accepts one. We mirror that
/// in the selected yielding traversal.
///
/// OTP source: `erts/emulator/beam/erl_iolist.c:910` (`list_to_binary_1`).
///
/// The selected traversal charges bounded work and yields across nested
/// iodata before installing the destination binary.
// OTP's binary:list_to_bin/1, erlang:list_to_binary/1, and the list arm of
// erlang:iolist_to_binary/1 enter list_to_bitstring_bif with Unit=8. Keep one
// selected traversal and one destination terminal for these registrations.
#[cfg(feature = "term-heap-kernel-migration")]
pub(crate) fn start_list_to_binary_selected() -> YieldingBifStart {
    YieldingBifStart::new(ListToBinarySeed {
        top_form: IolistTopForm::ListOnly,
        result_form: IolistResultForm::Binary,
    })
}

#[cfg(feature = "term-heap-kernel-migration")]
fn start_iolist_to_binary_selected() -> YieldingBifStart {
    YieldingBifStart::new(ListToBinarySeed {
        top_form: IolistTopForm::Iodata,
        result_form: IolistResultForm::Binary,
    })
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
struct ListToBinarySeed {
    top_form: IolistTopForm,
    result_form: IolistResultForm,
}

#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Clone, Copy, PartialEq, Eq)]
enum IolistTopForm {
    ListOnly,
    Iodata,
}

#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Clone, Copy, PartialEq, Eq)]
enum IolistResultForm {
    Binary,
    Bitstring,
    Iovec,
    Size,
}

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
            top_form: self.top_form,
            result_form: self.result_form,
            top_is_binary: false,
            phase: ListToBinaryPhase::Size,
            stack: Vec::new(),
            top_cursor: None,
            top_cells: 0,
            top_binary_tail: false,
            first_head: None,
            singleton_binary: None,
            size: 0,
            bit_size: 0,
            output: Vec::new(),
            output_bits: 0,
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
    // Length and cursor are bits for Bitstring, bytes for every other form.
    binary: Option<(u64, u64)>,
}

#[cfg(feature = "term-heap-kernel-migration")]
struct ListToBinaryContinuation {
    source: YieldingRootId,
    top_form: IolistTopForm,
    result_form: IolistResultForm,
    top_is_binary: bool,
    phase: ListToBinaryPhase,
    stack: Vec<IolistFrame>,
    top_cursor: Option<YieldingRootId>,
    top_cells: u8,
    top_binary_tail: bool,
    first_head: Option<YieldingRootId>,
    singleton_binary: Option<YieldingRootId>,
    // Whole bytes for Binary, Iovec, and Size.
    size: usize,
    // Exact bits for Bitstring.
    bit_size: u64,
    output: Vec<u8>,
    // Significant bits already appended to output for Bitstring.
    output_bits: u64,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl ListToBinaryContinuation {
    fn reductions(work: usize) -> u32 {
        u32::try_from(work.div_ceil(32)).expect("one iolist slice has bounded work")
    }

    fn append_bit_chunk(&mut self, value: u8, width: u8) -> Result<(), YieldingResumeFailure> {
        if !(1..=8).contains(&width) {
            return Err(YieldingResumeFailure::BackendInvariant);
        }
        let next = self
            .output_bits
            .checked_add(u64::from(width))
            .ok_or(YieldingResumeFailure::BackendInvariant)?;
        if next > self.bit_size {
            return Err(YieldingResumeFailure::BackendInvariant);
        }
        let occupied = (self.output_bits % 8) as u8;
        if occupied == 0 || occupied + width > 8 {
            self.output
                .try_reserve(1)
                .map_err(|_| YieldingResumeFailure::Allocation)?;
        }
        let aligned = value << (8 - width);
        if occupied == 0 {
            self.output.push(aligned);
        } else {
            let last = self
                .output
                .last_mut()
                .ok_or(YieldingResumeFailure::BackendInvariant)?;
            *last |= aligned >> occupied;
            if occupied + width > 8 {
                self.output.push(aligned << (8 - occupied));
            }
        }
        self.output_bits = next;
        Ok(())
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
            position: if self.top_is_binary {
                IolistPosition::Head
            } else {
                IolistPosition::Top
            },
            binary: None,
        });
        Ok(())
    }

    fn publish(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
        work: usize,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        if self.result_form == IolistResultForm::Size {
            let size = self.size;
            context.return_term(&[], |builder, _| {
                let value = builder.bigint(num_bigint::BigInt::from(size))?;
                builder.select_result(value)
            })?;
            return Ok(YieldingBifStep::Complete {
                reductions: Self::reductions(work.max(1)),
            });
        }
        // Keep the completed output until publication succeeds. In particular,
        // an allocation or destination refusal cannot consume the only copy.
        let mut bytes = Vec::new();
        bytes
            .try_reserve_exact(self.output.len())
            .map_err(|_| YieldingResumeFailure::Allocation)?;
        bytes.extend_from_slice(&self.output);
        if self.result_form == IolistResultForm::Bitstring {
            let payload = dreamvm_term::OwnedBitstringBytes::try_from_vec(bytes, self.bit_size)
                .map_err(|_| YieldingResumeFailure::BackendInvariant)?;
            let plan = dreamvm_term::PreparedTermBuildPlan::build(0, move |builder, roots| {
                debug_assert!(roots.is_empty());
                let bitstring = builder.bitstring(payload)?;
                builder.select_result(bitstring)
            })
            .map_err(|_| YieldingResumeFailure::Build)?;
            context.return_prepared_term_plan(plan)?;
            return Ok(YieldingBifStep::Complete {
                reductions: Self::reductions(work),
            });
        }
        let result_form = self.result_form;
        let plan = dreamvm_term::PreparedTermBuildPlan::build(0, move |builder, roots| {
            debug_assert!(roots.is_empty());
            match result_form {
                IolistResultForm::Binary => {
                    let binary = builder.binary(dreamvm_term::OwnedBinaryBytes::from_vec(bytes))?;
                    builder.select_result(binary)
                }
                IolistResultForm::Bitstring => {
                    unreachable!("bitstring publishes before byte output")
                }
                IolistResultForm::Iovec if bytes.is_empty() => {
                    let empty = builder.nil()?;
                    builder.select_result(empty)
                }
                IolistResultForm::Iovec => {
                    let binary = builder.binary(dreamvm_term::OwnedBinaryBytes::from_vec(bytes))?;
                    let empty = builder.nil()?;
                    let list = builder.cons(binary, empty)?;
                    builder.select_result(list)
                }
                IolistResultForm::Size => unreachable!("size publishes before binary output"),
            }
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
            if self.top_form == IolistTopForm::Iodata {
                if context.binary_len(self.source)?.is_some() {
                    if self.result_form == IolistResultForm::Binary {
                        // OTP returns an already whole-byte bitstring directly.
                        // Publication refusal leaves the retained source for retry.
                        context.return_root(self.source)?;
                        return Ok(YieldingBifStep::Complete {
                            reductions: Self::reductions(1),
                        });
                    }
                    self.top_is_binary = true;
                }
            }
            self.start_cursor(context)?;
        }
        loop {
            if self.stack.is_empty() {
                if self.result_form == IolistResultForm::Size {
                    if let Some(binary) = self.singleton_binary.take() {
                        context.release_root(binary)?;
                    }
                    return self.publish(context, work);
                }
                if matches!(
                    self.result_form,
                    IolistResultForm::Binary | IolistResultForm::Bitstring
                ) && self.phase == ListToBinaryPhase::Size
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
                if self.phase == ListToBinaryPhase::Copy
                    || (self.result_form == IolistResultForm::Bitstring && self.bit_size == 0)
                    || (self.result_form != IolistResultForm::Bitstring && self.size == 0)
                {
                    let complete = if self.result_form == IolistResultForm::Bitstring {
                        self.output_bits == self.bit_size
                            && self.output.len() as u64 == self.bit_size.div_ceil(8)
                    } else {
                        self.output.len() == self.size
                    };
                    if !complete {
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
                if self.result_form == IolistResultForm::Bitstring {
                    let width = (len - offset).min(8) as u8;
                    let Some(value) = context.etf_bitstring_chunk(frame.root, offset, width)?
                    else {
                        return Err(YieldingResumeFailure::Projection);
                    };
                    let value =
                        u8::try_from(value).map_err(|_| YieldingResumeFailure::BackendInvariant)?;
                    self.append_bit_chunk(value, width)?;
                    self.stack[index].binary = Some((len, offset + u64::from(width)));
                    work += 1;
                    continue;
                }
                let len =
                    usize::try_from(len).map_err(|_| YieldingResumeFailure::BackendInvariant)?;
                let offset =
                    usize::try_from(offset).map_err(|_| YieldingResumeFailure::BackendInvariant)?;
                let take = (len - offset).min(LIST_TO_BINARY_WORK_PER_SLICE - work);
                self.output
                    .try_reserve(take)
                    .map_err(|_| YieldingResumeFailure::Allocation)?;
                let before = self.output.len();
                let projected = context.with_binary_window(frame.root, offset, take, |bytes| {
                    self.output.extend_from_slice(bytes);
                });
                match projected {
                    Ok(Some(())) => {
                        self.stack[index].binary = Some((len as u64, (offset + take) as u64))
                    }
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
                if self.result_form == IolistResultForm::Bitstring {
                    if let Some(len) = context.etf_bitstring_len(frame.root)? {
                        if self.phase == ListToBinaryPhase::Size {
                            let Some(size) = self.bit_size.checked_add(len) else {
                                return Self::system_limit(context, work);
                            };
                            if !dreamvm_term::resident_binary_bit_extent_supported(size) {
                                return Self::system_limit(context, work);
                            }
                            self.bit_size = size;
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
                } else if let Some(len) = context.binary_len(frame.root)? {
                    if self.phase == ListToBinaryPhase::Size {
                        let Some(size) = self.size.checked_add(len) else {
                            return Self::system_limit(context, work);
                        };
                        if self.result_form != IolistResultForm::Size {
                            let Some(bits) = size.checked_mul(8) else {
                                return Self::system_limit(context, work);
                            };
                            let Ok(bits) = u64::try_from(bits) else {
                                return Self::system_limit(context, work);
                            };
                            if !dreamvm_term::resident_binary_bit_extent_supported(bits) {
                                return Self::system_limit(context, work);
                            }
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
                        self.stack[index].binary = Some((len as u64, 0));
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
                            if self.result_form == IolistResultForm::Bitstring {
                                let Some(size) = self.bit_size.checked_add(8) else {
                                    return Self::system_limit(context, work);
                                };
                                if !dreamvm_term::resident_binary_bit_extent_supported(size) {
                                    return Self::system_limit(context, work);
                                }
                                self.bit_size = size;
                            } else {
                                let Some(size) = self.size.checked_add(1) else {
                                    return Self::system_limit(context, work);
                                };
                                if self.result_form != IolistResultForm::Size {
                                    let Some(bits) = size.checked_mul(8) else {
                                        return Self::system_limit(context, work);
                                    };
                                    let Ok(bits) = u64::try_from(bits) else {
                                        return Self::system_limit(context, work);
                                    };
                                    if !dreamvm_term::resident_binary_bit_extent_supported(bits) {
                                        return Self::system_limit(context, work);
                                    }
                                }
                                self.size = size;
                            }
                        } else if self.result_form == IolistResultForm::Bitstring {
                            self.append_bit_chunk(byte as u8, 8)?;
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

// ---------------------------------------------------------------------------
// erlang:list_to_bitstring/1
// ---------------------------------------------------------------------------

/// Flatten a nested bit-level iolist into one bitstring.
///
/// OTP `erl_iolist.c::list_to_bitstring_1` calls the shared two-pass iolist
/// walker with unit one. The source must be a list; its heads can be byte
/// integers, bitstrings, or nested lists, and its improper tail can be a
/// bitstring. Partial bytes concatenate MSB-first. The selected continuation
/// retains exact list roots during the walk and keeps the completed output
/// across a refused return terminal.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(
    module = "erlang",
    name = "list_to_bitstring",
    arity = 1,
    cost = 0,
    charge_owner = "continuation"
)]
pub fn bif_list_to_bitstring_selected<'call>(
    _call: &mut NativeCall<'call>,
    _args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    dreamvm_bif_traits::NativeOutcome::YieldingBifStart(YieldingBifStart::new(ListToBinarySeed {
        top_form: IolistTopForm::ListOnly,
        result_form: IolistResultForm::Bitstring,
    }))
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
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(
    module = "erlang",
    name = "bitstring_to_list",
    arity = 1,
    cost = 0,
    charge_owner = "continuation"
)]
pub fn bif_bitstring_to_list_selected<'call>(
    _call: &mut NativeCall<'call>,
    _args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    dreamvm_bif_traits::NativeOutcome::YieldingBifStart(YieldingBifStart::new(BitstringToListSeed))
}

#[cfg(feature = "term-heap-kernel-migration")]
struct BitstringToListSeed;

#[cfg(feature = "term-heap-kernel-migration")]
impl YieldingBifSeed for BitstringToListSeed {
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
        let [source, acc] = roots else {
            return Err(YieldingResumeFailure::InvalidRoot);
        };
        if !map_snapshots.is_empty() {
            return Err(YieldingResumeFailure::InvalidRoot);
        }
        Ok(Box::new(BitstringToListContinuation {
            source: *source,
            acc: *acc,
            bit_len: None,
            remaining_bytes: 0,
            tail_installed: false,
        }))
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
const BITSTRING_TO_LIST_BYTES_PER_SLICE: usize = 4096;

#[cfg(feature = "term-heap-kernel-migration")]
struct BitstringToListContinuation {
    source: YieldingRootId,
    acc: YieldingRootId,
    bit_len: Option<u64>,
    remaining_bytes: u64,
    tail_installed: bool,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl BitstringToListContinuation {
    fn resume_inner(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        let bit_len = match self.bit_len {
            Some(bit_len) => bit_len,
            None => {
                let Some(bit_len) = context.etf_bitstring_len(self.source)? else {
                    context.raise_badarg()?;
                    return Ok(YieldingBifStep::Complete { reductions: 0 });
                };
                self.bit_len = Some(bit_len);
                self.remaining_bytes = bit_len / 8;
                bit_len
            }
        };

        // OTP builds the final sub-byte element before walking whole bytes
        // backward. The retained accumulator changes only after a complete
        // tail install; a refusal retries the same exact source range.
        let tail_bits = (bit_len % 8) as u8;
        if !self.tail_installed {
            if tail_bits != 0 {
                let Some(tail) = context.etf_bitstring_chunk(
                    self.source,
                    self.remaining_bytes
                        .checked_mul(8)
                        .ok_or(YieldingResumeFailure::BackendInvariant)?,
                    tail_bits,
                )?
                else {
                    return Err(YieldingResumeFailure::Projection);
                };
                let tail = u8::try_from(tail)
                    .map_err(|_| YieldingResumeFailure::BackendInvariant)?
                    << (8 - tail_bits);
                let mut bytes = Vec::new();
                bytes
                    .try_reserve_exact(1)
                    .map_err(|_| YieldingResumeFailure::Allocation)?;
                bytes.push(tail);
                let payload =
                    dreamvm_term::OwnedBitstringBytes::try_from_vec(bytes, u64::from(tail_bits))
                        .map_err(|_| YieldingResumeFailure::BackendInvariant)?;
                context.replace_root(self.acc, &[], move |builder, _| {
                    let tail = builder.bitstring(payload)?;
                    let nil = builder.nil()?;
                    let list = builder.cons(tail, nil)?;
                    builder.select_result(list)
                })?;
            }
            self.tail_installed = true;
        }

        if self.remaining_bytes == 0 {
            context.return_root(self.acc)?;
            return Ok(YieldingBifStep::Complete { reductions: 0 });
        }
        let take = usize::try_from(
            self.remaining_bytes
                .min(BITSTRING_TO_LIST_BYTES_PER_SLICE as u64),
        )
        .expect("one bitstring-to-list slice is bounded");
        let start = self.remaining_bytes - take as u64;
        let mut bytes = Vec::new();
        bytes
            .try_reserve_exact(take)
            .map_err(|_| YieldingResumeFailure::Allocation)?;
        for index in 0..take {
            let bit_offset = (start + index as u64)
                .checked_mul(8)
                .ok_or(YieldingResumeFailure::BackendInvariant)?;
            let Some(byte) = context.etf_bitstring_chunk(self.source, bit_offset, 8)? else {
                return Err(YieldingResumeFailure::Projection);
            };
            bytes.push(u8::try_from(byte).map_err(|_| YieldingResumeFailure::BackendInvariant)?);
        }
        let acc = self.acc;
        context.replace_root(acc, &[acc], move |builder, roots| {
            let retained = roots
                .get(0)
                .expect("the accumulator root is declared to replace_root");
            let mut list = builder.existing(retained)?;
            for byte in bytes.into_iter().rev() {
                let value = builder.small(i64::from(byte))?;
                list = builder.cons(value, list)?;
            }
            builder.select_result(list)
        })?;
        self.remaining_bytes = start;

        let reductions = BinaryToListContinuation::reductions_for(take);
        if start == 0 {
            context.return_root(self.acc)?;
            Ok(YieldingBifStep::Complete { reductions })
        } else {
            Ok(YieldingBifStep::Yielded { reductions })
        }
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
impl YieldingBifContinuation for BitstringToListContinuation {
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
/// The count mirrors OTP's yield counter for inverse callers that retain
/// the raw collector. The selected size BIF uses the rooted walk above.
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

// ---------------------------------------------------------------------------
// erlang:display/1
// ---------------------------------------------------------------------------

/// Write a term's ERTS diagnostic bytes followed by a newline to stdout.
///
/// Rendering uses the same term, atom, string, binary, and map rules as
/// `erts_internal:term_to_string/1`. Map association order follows this VM's
/// diagnostic traversal and can differ between VM instances. Native DREAM
/// resources use the additive `#Resource<type>` spelling.
///
/// Output runs on the host worker. Host write failures, an unavailable worker,
/// and contained worker panics preserve the best-effort `true` result. Result
/// publication can retry without repeating the write.
///
/// OTP source: `bif.c::display_1` calls `erts_printf("%.*T\n", INT_MAX, Term)`
/// without inspecting its result, then returns `true`.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(
    module = "erlang",
    name = "display",
    arity = 1,
    cost = 1,
    charge_owner = "continuation"
)]
pub fn bif_display_selected<'call>(
    _call: &mut NativeCall<'call>,
    _args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    dreamvm_bif_traits::NativeOutcome::YieldingBifStart(crate::term_printer::display(
        tokio::runtime::Handle::try_current().ok(),
    ))
}

/// Write a flat Unicode string or whole-byte bitstring to a standard device.
///
/// The device is validated before the string. `stdout` and `stderr` write
/// exact bytes; `stdin` uses `/dev/tty` on hosts with TIOCSTI. Lists must be
/// proper and contain only Unicode scalar integers. Nested iolists, invalid
/// scalars, and bitstrings with a partial final byte raise `badarg`.
/// Unaligned whole-byte bitstrings are accepted without UTF-8 conversion.
///
/// Success returns `true`. Interrupted and temporarily blocked output writes
/// are retried. Other host failures raise `badarg` with their POSIX cause in
/// EEP-54 metadata and the original BIF arguments in the top stack frame.
/// Terminal input failures also print OTP's diagnostic to stderr.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(
    module = "erlang",
    name = "display_string",
    arity = 2,
    cost = 0,
    charge_owner = "continuation"
)]
pub fn bif_display_string_2_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let device = match selected_binary_part_access(args.with_term_ref(0, |value| value.as_atom())) {
        Ok(Some(atom)) if atom.as_str() == "stdout" => DisplayStringDevice::Stdout,
        Ok(Some(atom)) if atom.as_str() == "stderr" => DisplayStringDevice::Stderr,
        Ok(Some(atom)) if atom.as_str() == "stdin" && crate::display_string_ffi::SUPPORTED => {
            DisplayStringDevice::Stdin
        }
        Ok(_) => {
            return call
                .raise(ExceptionSpec::Badarg)
                .expect("invalid display device terminal");
        }
        Err(error) => {
            return call
                .raise(error)
                .expect("display device projection terminal");
        }
    };
    let runtime = tokio::runtime::Handle::try_current().ok();
    dreamvm_bif_traits::NativeOutcome::YieldingBifStart(YieldingBifStart::new(DisplayStringSeed {
        device,
        runtime,
    }))
}

#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Clone, Copy)]
enum DisplayStringDevice {
    Stdout,
    Stderr,
    Stdin,
}

#[cfg(feature = "term-heap-kernel-migration")]
struct DisplayStringSeed {
    device: DisplayStringDevice,
    runtime: Option<tokio::runtime::Handle>,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl YieldingBifSeed for DisplayStringSeed {
    fn root_seed_count(&self) -> usize {
        4
    }

    fn root_seed(&self, index: usize) -> Option<YieldingRootSeed> {
        match index {
            0 => Some(YieldingRootSeed::Argument(0)),
            1 | 2 => Some(YieldingRootSeed::Argument(1)),
            3 => Some(YieldingRootSeed::Nil),
            _ => None,
        }
    }

    fn bind(
        self: Box<Self>,
        roots: &[YieldingRootId],
        maps: &[dreamvm_error::YieldingMapSnapshotId],
    ) -> Result<Box<dyn YieldingBifContinuation>, YieldingResumeFailure> {
        let [device_arg, string_arg, cursor, result] = roots else {
            return Err(YieldingResumeFailure::InvalidRoot);
        };
        if !maps.is_empty() {
            return Err(YieldingResumeFailure::InvalidRoot);
        }
        Ok(Box::new(DisplayStringContinuation {
            device: self.device,
            runtime: self.runtime,
            arguments: [*device_arg, *string_arg],
            cursor: *cursor,
            result: *result,
            opened: false,
            terminal: None,
            open_error: None,
            classified: false,
            binary_length: None,
            offset: 0,
            head: None,
            validated: false,
            result_prepared: false,
            bytes: Vec::new(),
        }))
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
struct DisplayStringContinuation {
    device: DisplayStringDevice,
    runtime: Option<tokio::runtime::Handle>,
    arguments: [YieldingRootId; 2],
    cursor: YieldingRootId,
    result: YieldingRootId,
    opened: bool,
    terminal: Option<std::fs::File>,
    open_error: Option<io::Error>,
    classified: bool,
    binary_length: Option<u64>,
    offset: u64,
    head: Option<YieldingRootId>,
    validated: bool,
    result_prepared: bool,
    bytes: Vec<u8>,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl DisplayStringContinuation {
    fn resume_inner(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
        work: &mut u32,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        // OTP opens the terminal before inspecting String, including malformed
        // values. Keep its descriptor through retries; cancellation closes it.
        if !self.opened {
            self.opened = true;
            if matches!(self.device, DisplayStringDevice::Stdin) {
                match std::fs::File::open("/dev/tty") {
                    Ok(file) => self.terminal = Some(file),
                    Err(error) => {
                        self.open_error = Some(error);
                        self.validated = true;
                    }
                }
            }
        }
        if !self.classified && !self.validated {
            self.binary_length = context.etf_bitstring_len(self.arguments[1])?;
            if self
                .binary_length
                .is_some_and(|length| !length.is_multiple_of(8))
            {
                context.raise_badarg()?;
                return Ok(YieldingBifStep::Complete { reductions: 1 });
            }
            self.classified = true;
        }
        while !self.validated && *work < 4096 {
            if let Some(length) = self.binary_length {
                if self.offset == length {
                    self.validated = true;
                    break;
                }
                let width =
                    u8::try_from((length - self.offset).min(64)).expect("bounded binary chunk");
                let byte_count = usize::from(width / 8);
                self.bytes
                    .try_reserve(byte_count)
                    .map_err(|_| YieldingResumeFailure::Allocation)?;
                let bits = context
                    .etf_bitstring_chunk(self.arguments[1], self.offset, width)?
                    .ok_or(YieldingResumeFailure::Projection)?;
                self.bytes
                    .extend_from_slice(&bits.to_be_bytes()[8 - byte_count..]);
                self.offset += u64::from(width);
                *work += u32::from(width / 8);
                continue;
            }
            // Reserve before cursor advancement. A retained head survives any
            // later prepublication refusal, so a character cannot be skipped.
            self.bytes
                .try_reserve(4)
                .map_err(|_| YieldingResumeFailure::Allocation)?;
            let head = match self.head {
                Some(head) => head,
                None => match context.pop_list_root(self.cursor)? {
                    YieldingListCell::Nil => {
                        self.validated = true;
                        break;
                    }
                    YieldingListCell::Improper => {
                        context.raise_badarg()?;
                        return Ok(YieldingBifStep::Complete {
                            reductions: (*work).max(1),
                        });
                    }
                    YieldingListCell::Cons { head } => {
                        self.head = Some(head);
                        head
                    }
                },
            };
            let scalar = context
                .small_integer(head)?
                .and_then(|value| u32::try_from(value).ok())
                .and_then(char::from_u32);
            let Some(scalar) = scalar else {
                context.raise_badarg()?;
                return Ok(YieldingBifStep::Complete {
                    reductions: (*work).max(1),
                });
            };
            context.release_root(head)?;
            self.head = None;
            let mut encoded = [0_u8; 4];
            self.bytes
                .extend_from_slice(scalar.encode_utf8(&mut encoded).as_bytes());
            *work += 8;
        }
        if !self.validated {
            return Ok(YieldingBifStep::Yielded {
                reductions: work.div_ceil(8).max(1),
            });
        }
        if !self.result_prepared {
            // Prepare true under the existing root inventory before any write
            // or diagnostic can become visible. Refusal leaves the request inert.
            context.replace_root(self.result, &[], |builder, _| {
                let result = builder.atom(erly_symbols::Atom::known("true"))?;
                builder.select_result(result)
            })?;
            self.result_prepared = true;
        }
        let Some(runtime) = self.runtime.as_ref().cloned() else {
            context.raise_error(&[], |builder, _| {
                let reason = builder.atom(erly_symbols::Atom::known("no_runtime"))?;
                builder.select_result(reason)
            })?;
            return Ok(YieldingBifStep::Complete {
                reductions: work.div_ceil(8).max(1),
            });
        };
        let output = DisplayStringOutput {
            device: self.device,
            terminal: self.terminal.take(),
            open_error: self.open_error.take(),
            bytes: std::mem::take(&mut self.bytes),
        };
        let future = Box::pin(async move {
            // The existing blocking-worker owner executes this request once.
            // Dropping an unpolled future writes nothing; cancelling a running
            // syscall may let it finish, but never republishes the request.
            let completion = match runtime.spawn_blocking(move || output.write()).await {
                Ok(Ok(())) => dreamvm_error::DisplayStringCompletion::Written,
                Ok(Err(error)) => dreamvm_error::DisplayStringCompletion::PosixFailure(
                    erly_symbols::Atom::from_utf8(
                        io_error_to_posix(&error).to_atom_str().as_bytes(),
                    )
                    .expect("POSIX error names are valid atoms"),
                ),
                Err(_) => dreamvm_error::DisplayStringCompletion::WorkerUnavailable,
            };
            dreamvm_error::TrapCompletion::Resume(Box::new(DisplayStringResumeRecipe {
                completion,
            }))
        });
        Ok(YieldingBifStep::DisplayStringTrap {
            future,
            prepared_true: self.result,
            reductions: work.div_ceil(8).max(1),
        })
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
impl YieldingBifContinuation for DisplayStringContinuation {
    fn resume(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        let mut work = 0_u32;
        match self.resume_inner(context, &mut work) {
            Err(
                YieldingResumeFailure::Allocation
                | YieldingResumeFailure::Build
                | YieldingResumeFailure::RootInventory,
            ) => Ok(YieldingBifStep::Yielded {
                reductions: work.div_ceil(8).max(1),
            }),
            other => other,
        }
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
struct DisplayStringOutput {
    device: DisplayStringDevice,
    terminal: Option<std::fs::File>,
    open_error: Option<io::Error>,
    bytes: Vec<u8>,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl DisplayStringOutput {
    fn write(self) -> io::Result<()> {
        if let Some(error) = self.open_error {
            let _ = write!(
                io::stderr(),
                "failed to open /dev/tty ({})\r\n",
                display_string_error_text(&error)
            );
            return Err(error);
        }
        match self.device {
            DisplayStringDevice::Stdout => write_display_string(io::stdout(), &self.bytes),
            DisplayStringDevice::Stderr => write_display_string(io::stderr(), &self.bytes),
            DisplayStringDevice::Stdin => {
                let terminal = self
                    .terminal
                    .expect("stdin was opened before string validation");
                let result = crate::display_string_ffi::inject(&terminal, &self.bytes);
                if let Err(error) = &result {
                    let _ = write!(
                        io::stderr(),
                        "failed to write to /proc/self/fd/0 ({})\r\n\
to solve this you may need to enable legacy tiocsti\r\n\
  sudo sysctl -w dev.tty.legacy_tiocsti=1\r\n",
                        display_string_error_text(error)
                    );
                }
                result
            }
        }
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn display_string_error_text(error: &io::Error) -> String {
    let mut text = error.to_string();
    if let Some(errno) = error.raw_os_error() {
        let suffix = format!(" (os error {errno})");
        if text.ends_with(&suffix) {
            text.truncate(text.len() - suffix.len());
        }
    }
    text
}

#[cfg(feature = "term-heap-kernel-migration")]
struct DisplayStringResumeRecipe {
    completion: dreamvm_error::DisplayStringCompletion,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl dreamvm_error::ResumeRecipe for DisplayStringResumeRecipe {
    fn resume(
        self: Box<Self>,
        context: &mut dreamvm_error::ResumeContext<'_>,
    ) -> Result<dreamvm_error::ResumeDisposition, dreamvm_error::ResumeFailure> {
        let completion = self.completion.clone();
        context.settle_display_string_or_retry(self, completion)
    }
}

/// Write the complete string and make buffered standard output observable.
///
/// OTP retries `EINTR` and `EAGAIN` in `display_string_2`. Rust exposes those
/// as `Interrupted` and `WouldBlock`. Flushing matters for short stdout
/// strings because a buffered success must not hide a later host write error.
pub(crate) fn write_display_string(
    mut output: impl Write,
    mut remaining: &[u8],
) -> Result<(), io::Error> {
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

}

// ---------------------------------------------------------------------------
// erlang:prepare_loading/2
// ---------------------------------------------------------------------------

/// Prepare one validated BEAM image behind a typed loader reference.
///
/// Pinned `erlang.beam` owns the public decompression wrapper. Its private
/// `erts_internal:prepare_loading/2` call reaches this lexical producer.
/// Invalid argument types raise `badarg`; rejected files and module-name
/// mismatches return `{error, badfile}`. The registry owns the validated bytes
/// until `finish_loading/1` consumes them or the final handle is dropped.
///
/// OTP source: `beam_bif_load.c::erts_internal_prepare_loading_2` and
/// `beam_load.c::erts_prepare_loading`.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(
    module = "erts_internal",
    name = "prepare_loading",
    arity = 2,
    cost = 10
)]
pub fn bif_prepare_loading_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let module = match args.with_term_ref(0, |value| value.as_atom()) {
        Ok(Ok(Some(module))) => module,
        Ok(Ok(None)) => return selected_prepared_code_exception(call, ExceptionSpec::Badarg),
        Ok(Err(error)) => {
            return selected_prepared_code_exception(
                call,
                crate::arith::selected_projection_exception(error),
            );
        }
        Err(error) => {
            return selected_prepared_code_exception(
                call,
                crate::arith::selected_access_exception(error),
            );
        }
    };
    let bytes = match args.with_term_ref(1, |value| value.copy_aligned_bitstring_bytes()) {
        Ok(Ok(Some(bytes))) => bytes,
        Ok(Ok(None)) => return selected_prepared_code_exception(call, ExceptionSpec::Badarg),
        Ok(Err(error)) => {
            return selected_prepared_code_exception(
                call,
                crate::arith::selected_projection_exception(error),
            );
        }
        Err(error) => {
            return selected_prepared_code_exception(
                call,
                crate::arith::selected_access_exception(error),
            );
        }
    };
    let parsed = match dreamvm_loader::parse_beam(&bytes) {
        Ok(parsed) if parsed.name == module => parsed,
        _ => {
            return match call.return_built(args, &[], |builder| {
                let error = builder.atom(erly_symbols::Atom::known("error"))?;
                let badfile = builder.atom(erly_symbols::Atom::known("badfile"))?;
                let result = builder.tuple(&[error, badfile])?;
                builder.select(result)
            }) {
                Ok(outcome) => outcome,
                Err(error) => selected_prepared_code_exception(
                    call,
                    crate::arith::selected_install_exception(error),
                ),
            };
        }
    };
    let on_load = parsed.loaded_info().on_load.is_some();
    drop(parsed);
    let vm = crate::vm_registries::current_or_fallback();
    let reference = vm.mint_magic_ref();
    let registry = &vm.prepared_code;
    let payload = match registry.prepare_selected(reference.clone(), module, bytes, on_load) {
        Ok(payload) => payload,
        Err(_) => return selected_prepared_code_exception(call, ExceptionSpec::SystemLimit),
    };
    match call.return_built(args, &[], move |builder| {
        let handle = builder.magic_reference(reference, payload)?;
        builder.select(handle)
    }) {
        Ok(outcome) => outcome,
        Err(error) => {
            selected_prepared_code_exception(call, crate::arith::selected_install_exception(error))
        }
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_prepared_code_exception<'call>(
    call: &mut NativeCall<'call>,
    exception: ExceptionSpec,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    call.raise(exception)
        .expect("prepared code leaves one exception terminal available")
}

/// Inspect the `on_load` marker of a live prepared-code magic reference.
///
/// An ordinary reference, another magic resource or a foreign VM capability
/// raises `badarg`. Consuming the image clears its on-load marker; the typed
/// handle then returns `false`, while a second finish raises `badarg`.
///
/// OTP source: `beam_bif_load.c::has_prepared_code_on_load_1`.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(
    module = "erlang",
    name = "has_prepared_code_on_load",
    arity = 1,
    cost = 5
)]
pub fn bif_has_prepared_code_on_load_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let registry = &crate::vm_registries::current_or_fallback().prepared_code;
    let on_load = match args.with_term_ref(0, |value| {
        value.with_magic_ref(|magic| {
            magic
                .with_downcast::<crate::prepared_code::SelectedPreparedCodeHandle, _>(|handle| {
                    magic
                        .identity_matches(handle.reference())
                        .then(|| handle.on_load_in(registry))
                        .flatten()
                })
                .flatten()
        })
    }) {
        Ok(Ok(Some(Some(on_load)))) => on_load,
        Ok(Ok(_)) => return selected_prepared_code_exception(call, ExceptionSpec::Badarg),
        Ok(Err(error)) => {
            return selected_prepared_code_exception(
                call,
                crate::arith::selected_projection_exception(error),
            );
        }
        Err(error) => {
            return selected_prepared_code_exception(
                call,
                crate::arith::selected_access_exception(error),
            );
        }
    };
    match call.return_atom(
        args,
        erly_symbols::Atom::known(if on_load { "true" } else { "false" }),
    ) {
        Ok(outcome) => outcome,
        Err(error) => {
            selected_prepared_code_exception(call, crate::arith::selected_install_exception(error))
        }
    }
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
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "os", name = "env", arity = 0, cost = 10)]
pub fn bif_os_env_0_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    // Release the environment lock before building the result. Each pair in
    // the snapshot remains stable if another process updates the store.
    let pairs = current_environment().snapshot();
    match call.return_built(args, &[], move |builder| {
        let mut list = builder.nil()?;
        for (key, value) in pairs.into_iter().rev() {
            let key = build_native_env_charlist(builder, key.as_os_str())?;
            let value = build_native_env_charlist(builder, value.as_os_str())?;
            let pair = builder.tuple(&[key, value])?;
            list = builder.cons(pair, list)?;
        }
        builder.select(list)
    }) {
        Ok(outcome) => outcome,
        Err(rejection) => {
            selected_os_result_exception(call, crate::arith::selected_install_exception(rejection))
        }
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn build_env_charlist_bytes<'build>(
    builder: &mut dreamvm_bif_traits::NativeBuild<'_, 'build>,
    bytes: &[u8],
) -> Result<dreamvm_bif_traits::NativeBuilt<'build>, dreamvm_term::RegionSetTermBuildRejection> {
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
fn build_native_env_charlist<'build>(
    builder: &mut dreamvm_bif_traits::NativeBuild<'_, 'build>,
    value: &std::ffi::OsStr,
) -> Result<dreamvm_bif_traits::NativeBuilt<'build>, dreamvm_term::RegionSetTermBuildRejection> {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        build_env_charlist_bytes(builder, value.as_bytes())
    }
    #[cfg(not(unix))]
    {
        build_env_charlist_bytes(builder, value.to_string_lossy().as_bytes())
    }
}

// ---------------------------------------------------------------------------
// os:getenv/{1,2}
// ---------------------------------------------------------------------------

/// `badarg` carrying OTP's `badopt` cause for an `os` BIF.
///
/// The cause selects a whole branch of `erl_kernel_errors:format_os_error/3`,
/// so it decides WHICH arguments get an explanation, not just the wording:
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

/// Decode one nested proper character list without constructing an owning term.
/// Names reject `=` while values permit it; both reject NUL and invalid
/// Unicode scalars, matching OTP's native environment conversion.
#[cfg(feature = "term-heap-kernel-migration")]
fn selected_env_string_arg(
    args: BifArgs<'_>,
    index: usize,
    reject_eq: bool,
) -> Result<String, ExceptionSpec> {
    let mut text = String::new();
    let mut rejected = None;
    let walk = args.with_term_ref(index, |root| {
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
                if character == '\0' || (reject_eq && character == '=') {
                    rejected = Some(ExceptionSpec::Badarg);
                    return TermRefWalkControl::Stop;
                }
                if text.try_reserve(character.len_utf8()).is_err() {
                    rejected = Some(ExceptionSpec::SystemLimit);
                    return TermRefWalkControl::Stop;
                }
                text.push(character);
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
            return Err(ExceptionSpec::SystemLimit);
        }
        Ok(Err(_)) | Err(_) => return Err(ExceptionSpec::RustPanic),
    };
    if let Some(exception) = rejected {
        return Err(exception);
    }
    if !matches!(visited, TermRefWalkVisit::Complete { .. }) {
        return Err(ExceptionSpec::Badarg);
    }
    Ok(text)
}

/// `os:getenv/1` -- look up an environment variable by name.
///
/// Returns the value as a charlist on hit, the atom `false` on miss. The OTP
/// body in `lib/kernel/src/os.erl:137` is `erlang:nif_error(undef)` -- it is
/// a NIF stub backed by `erts/emulator/beam/erl_bif_info.c::os_getenv_1`,
/// which DREAM provides natively here. Phase 3's kernel autoload sweep
/// drives this path during `init:get_argument` resolution and the
/// `:logger` startup, so without it kernel never marks `running`.
/// Selected `os:getenv/1` reads the VM environment.
/// OTP's native filename conversion accepts nested proper character lists,
/// including the empty list, and rejects binary names, NUL, and `=`.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "os", name = "getenv", arity = 1, cost = 1)]
pub fn bif_os_getenv_1_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let name = match selected_env_string_arg(args, 0, true) {
        Ok(name) => name,
        Err(exception) => return selected_os_getenv_exception(call, exception),
    };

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

// ---------------------------------------------------------------------------
// os:putenv/2 + os:unsetenv/1 -- mutate the VM-owned env table
// ---------------------------------------------------------------------------

/// `os:putenv/2` -- insert or overwrite `VarName` -> `Value` in the VM env
/// table. Returns `true`.
///
/// OTP source: `os_putenv_2` in `erts/emulator/beam/erl_bif_os.c` calls
/// `erts_osenv_put_term`, which converts the key (rejecting `=`) and value
/// (rejecting atoms), then writes the global `erts_osenv_t`; on conversion
/// failure it raises `badarg`, otherwise returns `am_true`.  DREAM writes the
/// VM-owned table instead of the C environ (see `bif_os_env_0` docs for why),
/// matching the same argument validation and return value.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "os", name = "putenv", arity = 2, cost = 10)]
pub fn bif_os_putenv_2_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let key = match selected_env_string_arg(args, 0, true) {
        Ok(key) => key,
        Err(exception) => return selected_os_getenv_exception(call, exception),
    };
    let value = match selected_env_string_arg(args, 1, false) {
        Ok(value) => value,
        Err(exception) => return selected_os_getenv_exception(call, exception),
    };
    match call.return_atom(args, erly_symbols::Atom::known("true")) {
        Ok(outcome) => {
            current_environment().put(key, value);
            outcome
        }
        Err(rejection) => selected_os_getenv_install_failure(call, rejection),
    }
}

/// `os:unsetenv/1` -- remove `VarName` from the VM env table. Returns `true`
/// even when the variable was not set.
///
/// OTP source: `os_unsetenv_1` in `erts/emulator/beam/erl_bif_os.c` calls
/// `erts_osenv_unset_term`; `erts_osenv_unset_native` returns success whether
/// or not a node was removed, so `os_unsetenv` raises `badarg` only on key
/// conversion failure and otherwise returns `am_true`.  DREAM matches: badarg
/// on a bad key (non-string, or a key containing `=`), `true` otherwise.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "os", name = "unsetenv", arity = 1, cost = 10)]
pub fn bif_os_unsetenv_1_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let key = match selected_env_string_arg(args, 0, true) {
        Ok(key) => key,
        Err(exception) => return selected_os_getenv_exception(call, exception),
    };
    match call.return_atom(args, erly_symbols::Atom::known("true")) {
        Ok(outcome) => {
            current_environment().unset(std::ffi::OsStr::new(&key));
            outcome
        }
        Err(rejection) => selected_os_getenv_install_failure(call, rejection),
    }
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

/// `os:set_signal(Signal, Handler)` configures this VM's signal delivery.
///
/// The handler is validated before the signal name, including OTP's `badopt`
/// error-info cause. A successful destination terminal is installed before
/// changing the VM-owned watcher or server-delivery setting. `handle` delivers
/// `{notify, Signal}` to `erl_signal_server`; `ignore` and `default` disable
/// that VM delivery without disturbing another embedded VM's subscribers.
///
/// OTP sources: `erl_bif_os.c::os_set_signal_2` and platform
/// `sys.c::erts_set_signal`. Windows rejects signal configuration, and Unix
/// accepts only signals available on its platform.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "os", name = "set_signal", arity = 2, cost = 5)]
pub fn bif_os_set_signal_2_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let handler = match args.with_term_ref(1, |term| term.as_atom()) {
        Ok(Ok(Some(handler))) if matches!(handler.as_str(), "ignore" | "default" | "handle") => {
            handler
        }
        Ok(Ok(_)) => return selected_os_getenv_exception(call, ExceptionSpec::BadOption),
        Ok(Err(error)) => {
            return selected_os_getenv_exception(
                call,
                crate::arith::selected_projection_exception(error),
            );
        }
        Err(error) => {
            return selected_os_getenv_exception(
                call,
                crate::arith::selected_access_exception(error),
            );
        }
    };
    let signal = match args.with_term_ref(0, |term| term.as_atom()) {
        Ok(Ok(Some(signal))) if selected_os_signal_supported(signal.as_str()) => signal,
        Ok(Ok(_)) => return selected_os_getenv_exception(call, ExceptionSpec::Badarg),
        Ok(Err(error)) => {
            return selected_os_getenv_exception(
                call,
                crate::arith::selected_projection_exception(error),
            );
        }
        Err(error) => {
            return selected_os_getenv_exception(
                call,
                crate::arith::selected_access_exception(error),
            );
        }
    };
    match call.return_atom(args, erly_symbols::Atom::known("ok")) {
        Ok(outcome) => {
            #[cfg(unix)]
            {
                let vm = crate::vm_registries::current_or_fallback();
                let inbox = Arc::clone(&vm.os_signal_inbox);
                let signal = signal.as_str();
                if handler.as_str() == "handle" {
                    inbox.set_server_delivery(signal, true);
                    vm.os_signal_watchers.arm(signal, inbox);
                } else {
                    inbox.set_server_delivery(signal, false);
                    if !inbox.has_native_subscribers(signal) {
                        vm.os_signal_watchers.disarm(signal);
                    }
                }
            }
            #[cfg(not(unix))]
            let _ = (signal, handler);
            outcome
        }
        Err(error) => selected_os_getenv_install_failure(call, error),
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_os_signal_supported(signal: &str) -> bool {
    #[cfg(unix)]
    {
        matches!(
            signal,
            "sighup"
                | "sigquit"
                | "sigabrt"
                | "sigalrm"
                | "sigterm"
                | "sigusr1"
                | "sigusr2"
                | "sigchld"
                | "sigstop"
                | "sigtstp"
                | "sigcont"
                | "sigwinch"
        ) || (signal == "siginfo"
            && cfg!(any(
                target_os = "macos",
                target_os = "ios",
                target_os = "freebsd",
                target_os = "openbsd",
                target_os = "netbsd",
                target_os = "dragonfly"
            )))
    }
    #[cfg(not(unix))]
    {
        let _ = signal;
        false
    }
}

/// Spawn a persistent tokio watcher task for the named OS signal (Unix only).
///
/// `sigstop` is not watchable (the kernel never delivers it to a handler);
/// `siginfo` is available on BSD-family targets. `sigstop` is accepted by
/// OTP but cannot produce a watcher.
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
            #[cfg(any(
                target_os = "macos",
                target_os = "ios",
                target_os = "freebsd",
                target_os = "openbsd",
                target_os = "netbsd",
                target_os = "dragonfly"
            ))]
            "siginfo" => SignalKind::from_raw(libc::SIGINFO),
            // SIGSTOP cannot be caught; the kernel never invokes a handler.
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
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "erlang", name = "split_binary", arity = 2, cost = 1)]
pub fn bif_split_binary_2_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    // binary.c::split_binary_2 classifies the bitstring before term_to_Uint.
    let bit_len = match selected_binary_part_access(
        args.with_term_ref(0, |subject| subject.bitstring_bit_len()),
    ) {
        Ok(Some(bit_len)) => bit_len,
        Ok(None) => return selected_binary_part_exception(call, ExceptionSpec::Badarg),
        Err(exception) => return selected_binary_part_exception(call, exception),
    };
    let pos = match selected_binary_part_access(
        args.with_term_ref(1, |position| position.integer_sign_magnitude()),
    ) {
        Ok(position) => position,
        Err(exception) => return selected_binary_part_exception(call, exception),
    };
    let Some(pos) = selected_binary_part_start(pos) else {
        return selected_binary_part_exception(call, ExceptionSpec::Badarg);
    };
    if pos > bit_len / 8 {
        return selected_binary_part_exception(call, ExceptionSpec::Badarg);
    }
    let Some(split_bits) = pos.checked_mul(8) else {
        return selected_binary_part_exception(call, ExceptionSpec::Badarg);
    };
    let terminal = args.with_term_ref(0, |subject| {
        let first = subject.prepare_bitstring_range(0, split_bits);
        let second = subject.prepare_bitstring_range(split_bits, bit_len - split_bits);
        match (first, second) {
            (Ok(Some(first)), Ok(Some(second))) => {
                match call.return_built(args, &[], move |builder| {
                    let first = builder.binary_part_range(first)?;
                    let second = builder.binary_part_range(second)?;
                    let pair = builder.tuple(&[first, second])?;
                    builder.select(pair)
                }) {
                    Ok(outcome) => outcome,
                    Err(failure) => selected_binary_part_install_failure(call, failure),
                }
            }
            (Ok(None), _) | (_, Ok(None)) => {
                selected_binary_part_exception(call, ExceptionSpec::Badarg)
            }
            (Err(failure), _) | (_, Err(failure)) => selected_binary_part_exception(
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
        Err(_) => selected_binary_part_exception(call, ExceptionSpec::RustPanic),
    }
}

// ---------------------------------------------------------------------------
// erlang:binary_to_atom/{1,2} / erlang:binary_to_existing_atom/{1,2}
// ---------------------------------------------------------------------------

// OTP `erl_unicode.c::binary_to_atom` maps a name past the scalar cap to
// system_limit on the create path and badarg on the existing-only path.
// A binary past the maximum UTF-8 byte extent cannot name an atom, even if
// its contents are malformed; OTP checks that extent before decoding.

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_binary_to_atom<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    process: &mut ProcessBifContext<'_>,
    encoding_argument: Option<usize>,
    existing_only: bool,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let latin1 = if let Some(index) = encoding_argument {
        match args.with_term_ref(index, |value| value.as_atom()) {
            Ok(Ok(Some(atom))) => match atom.as_str() {
                "utf8" | "unicode" => false,
                "latin1" => true,
                _ => return selected_atom_conversion_exception(call, ExceptionSpec::Badarg),
            },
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
        }
    } else {
        false
    };
    let length = match args.with_term_ref(0, |value| value.bitstring_bit_len()) {
        Ok(Ok(Some(bits))) if bits % 8 != 0 => {
            return selected_atom_conversion_exception(call, ExceptionSpec::Badarg);
        }
        Ok(Ok(Some(bits))) if bits / 8 <= SELECTED_ATOM_MAX_UTF8_BYTES as u64 => {
            (bits / 8) as usize
        }
        Ok(Ok(None)) => {
            return selected_atom_conversion_exception(call, ExceptionSpec::Badarg);
        }
        Ok(Ok(_)) => {
            return selected_atom_conversion_exception(
                call,
                if existing_only {
                    ExceptionSpec::Badarg
                } else {
                    ExceptionSpec::SystemLimit
                },
            );
        }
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
    let mut bytes = [0u8; SELECTED_ATOM_MAX_UTF8_BYTES];
    match args.with_term_ref(0, |value| {
        value.with_binary_window(0, length, |window| {
            bytes[..length].copy_from_slice(window)
        })
    }) {
        Ok(Ok(Some(()))) => {}
        Ok(Ok(None)) => return selected_atom_conversion_exception(call, ExceptionSpec::RustPanic),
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
    }
    let mut latin1_name = SelectedAtomName::new();
    let name = if latin1 {
        if length > SELECTED_ATOM_MAX_CHARS {
            return selected_atom_conversion_exception(
                call,
                if existing_only {
                    ExceptionSpec::Badarg
                } else {
                    ExceptionSpec::SystemLimit
                },
            );
        }
        for byte in &bytes[..length] {
            if !matches!(
                latin1_name.push_small(Some(i64::from(*byte))),
                SelectedAtomNamePush::Accepted
            ) {
                return selected_atom_conversion_exception(call, ExceptionSpec::RustPanic);
            }
        }
        match latin1_name.as_str() {
            Ok(name) => name,
            Err(_) => return selected_atom_conversion_exception(call, ExceptionSpec::RustPanic),
        }
    } else {
        let name = match std::str::from_utf8(&bytes[..length]) {
            Ok(name) => name,
            Err(_) => return selected_atom_conversion_exception(call, ExceptionSpec::Badarg),
        };
        if name.chars().count() > SELECTED_ATOM_MAX_CHARS {
            return selected_atom_conversion_exception(
                call,
                if existing_only {
                    ExceptionSpec::Badarg
                } else {
                    ExceptionSpec::SystemLimit
                },
            );
        }
        name
    };
    let atom = if existing_only {
        match process.existing_atom_name(name) {
            Some(atom) => atom,
            None => return selected_atom_conversion_exception(call, ExceptionSpec::Badarg),
        }
    } else {
        match process.intern_atom_name(name) {
            Ok(atom) => atom,
            Err(SelectedAtomInternRejection::SystemLimit) => {
                return selected_atom_conversion_exception(call, ExceptionSpec::SystemLimit);
            }
        }
    };
    match call.return_atom(args, atom) {
        Ok(outcome) => outcome,
        Err(failure) => selected_list_to_atom_install_failure(call, failure),
    }
}

/// Create an atom from a UTF-8 or Latin-1 resident binary after bounded
/// decoding. The process capability admits the canonical name only after
/// validation completes.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(
    module = "erlang",
    name = "binary_to_atom",
    arity = 2,
    cost = 1,
    wants_process = true
)]
pub fn bif_binary_to_atom_2_selected<'call>(
    _caller: &dreamvm_term::Pid,
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    process: &mut ProcessBifContext<'_>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_binary_to_atom(call, args, process, Some(1), false)
}

/// Create an atom from a UTF-8 resident binary.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(
    module = "erlang",
    name = "binary_to_atom",
    arity = 1,
    cost = 1,
    wants_process = true
)]
pub fn bif_binary_to_atom_1_selected<'call>(
    _caller: &dreamvm_term::Pid,
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    process: &mut ProcessBifContext<'_>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_binary_to_atom(call, args, process, None, false)
}

/// Resolve a UTF-8 or Latin-1 binary against the process's canonical atom
/// table without inserting a new name.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(
    module = "erlang",
    name = "binary_to_existing_atom",
    arity = 2,
    cost = 1,
    wants_process = true
)]
pub fn bif_binary_to_existing_atom_2_selected<'call>(
    _caller: &dreamvm_term::Pid,
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    process: &mut ProcessBifContext<'_>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_binary_to_atom(call, args, process, Some(1), true)
}

/// Resolve a UTF-8 binary against the process's canonical atom table without
/// inserting a new name.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(
    module = "erlang",
    name = "binary_to_existing_atom",
    arity = 1,
    cost = 1,
    wants_process = true
)]
pub fn bif_binary_to_existing_atom_1_selected<'call>(
    _caller: &dreamvm_term::Pid,
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    process: &mut ProcessBifContext<'_>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_binary_to_atom(call, args, process, None, true)
}

/// `erlang:atom_to_binary(Atom, Encoding) -> binary()`.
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

/// Parse a leading float from a list and return `{Float, Rest}`.
///
/// `Rest` is the original unconsumed tail, including an improper tail.
/// The prefix requires integer and fractional digits separated by `.` or
/// `,`, with an optional sign and exponent. An incomplete exponent remains
/// in `Rest`, starting at its `e` or `E` cell.
///
/// Empty lists and invalid prefixes return `{error, no_float}`. A nonlist
/// argument returns `{error, not_a_list}`. Neither error raises an exception.
///
/// ```text
/// string:list_to_float("3.14 rest") -> {3.14," rest"}
/// string:list_to_float("1.0e+")    -> {1.0,"e+"}
/// string:list_to_float("-1,5e2")   -> {-150.0,[]}
/// string:list_to_float("3")        -> {error,no_float}
/// ```
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(
    module = "string",
    name = "list_to_float",
    arity = 1,
    cost = 1,
    charge_owner = "continuation"
)]
pub fn bif_string_list_to_float_1_selected<'call>(
    _call: &mut NativeCall<'call>,
    _args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    dreamvm_bif_traits::NativeOutcome::YieldingBifStart(YieldingBifStart::new(
        SelectedStringListToFloatSeed,
    ))
}

#[cfg(feature = "term-heap-kernel-migration")]
struct SelectedStringListToFloatSeed;

#[cfg(feature = "term-heap-kernel-migration")]
impl YieldingBifSeed for SelectedStringListToFloatSeed {
    fn root_seed_count(&self) -> usize {
        1
    }

    fn root_seed(&self, index: usize) -> Option<YieldingRootSeed> {
        (index == 0).then_some(YieldingRootSeed::Argument(0))
    }

    fn bind(
        self: Box<Self>,
        roots: &[YieldingRootId],
        maps: &[dreamvm_error::YieldingMapSnapshotId],
    ) -> Result<Box<dyn YieldingBifContinuation>, YieldingResumeFailure> {
        let [cursor] = roots else {
            return Err(YieldingResumeFailure::InvalidRoot);
        };
        if !maps.is_empty() {
            return Err(YieldingResumeFailure::InvalidRoot);
        }
        Ok(Box::new(SelectedStringListToFloat {
            cursor: *cursor,
            initial: true,
            phase: StringFloatPhase::Sign,
            prefix: Vec::new(),
            before: None,
            head: None,
            saved_e: None,
            result: None,
        }))
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Clone, Copy)]
enum StringFloatPhase {
    Sign,
    Integer,
    Fraction,
    ExponentSign,
    ExponentFirstDigit,
    ExponentDigits,
}

#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Clone, Copy)]
enum StringFloatResult {
    Error(&'static str),
    Number(f64, YieldingRootId),
}

#[cfg(feature = "term-heap-kernel-migration")]
struct SelectedStringListToFloat {
    cursor: YieldingRootId,
    initial: bool,
    phase: StringFloatPhase,
    prefix: Vec<u8>,
    before: Option<YieldingRootId>,
    head: Option<YieldingRootId>,
    saved_e: Option<(usize, YieldingRootId)>,
    result: Option<StringFloatResult>,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl SelectedStringListToFloat {
    fn finish(&mut self, mut rest: YieldingRootId) {
        // OTP bif.c SAVE_E retains the cons whose head is the exponent marker.
        // Rolling back never rebuilds its suffix or copies its children.
        if matches!(
            self.phase,
            StringFloatPhase::ExponentSign | StringFloatPhase::ExponentFirstDigit
        ) && let Some((length, exponent)) = self.saved_e
        {
            self.prefix.truncate(length);
            rest = exponent;
        }
        self.result = Some(match parse_selected_float_c_string(&self.prefix) {
            Ok(value) => StringFloatResult::Number(value, rest),
            Err(_) => StringFloatResult::Error("no_float"),
        });
    }

    fn advance(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        if self.initial {
            self.result = match context.etf_term_class(self.cursor)? {
                LexicalTermClass::Nil => Some(StringFloatResult::Error("no_float")),
                LexicalTermClass::ListCell => None,
                _ => Some(StringFloatResult::Error("not_a_list")),
            };
            self.initial = false;
        }
        while self.result.is_none() {
            if self.before.is_none() {
                if context.etf_term_class(self.cursor)? != LexicalTermClass::ListCell {
                    self.finish(self.cursor);
                    break;
                }
                self.before = Some(context.retain_root(self.cursor)?);
            }
            if self.head.is_none() {
                let YieldingListCell::Cons { head } = context.pop_list_root(self.cursor)? else {
                    return Err(YieldingResumeFailure::BackendInvariant);
                };
                self.head = Some(head);
            }
            let head = self.head.ok_or(YieldingResumeFailure::BackendInvariant)?;
            let before = self.before.ok_or(YieldingResumeFailure::BackendInvariant)?;
            let character = context
                .small_integer(head)?
                .and_then(|value| u8::try_from(value).ok());
            use StringFloatPhase as Phase;
            let next = match (self.phase, character) {
                (Phase::Sign, Some(b'+')) => Some((Phase::Integer, None)),
                (Phase::Sign, Some(b'-')) => Some((Phase::Integer, Some(b'-'))),
                (Phase::Sign, Some(digit @ b'0'..=b'9')) => Some((Phase::Integer, Some(digit))),
                (Phase::Integer, Some(digit @ b'0'..=b'9')) => Some((Phase::Integer, Some(digit))),
                (Phase::Integer, Some(b'.' | b',')) => Some((Phase::Fraction, Some(b'.'))),
                (Phase::Fraction, Some(digit @ b'0'..=b'9')) => {
                    Some((Phase::Fraction, Some(digit)))
                }
                (Phase::Fraction, Some(marker @ (b'e' | b'E'))) => {
                    Some((Phase::ExponentSign, Some(marker)))
                }
                (Phase::ExponentSign, Some(sign @ (b'+' | b'-'))) => {
                    Some((Phase::ExponentFirstDigit, Some(sign)))
                }
                (
                    Phase::ExponentSign | Phase::ExponentFirstDigit | Phase::ExponentDigits,
                    Some(digit @ b'0'..=b'9'),
                ) => Some((Phase::ExponentDigits, Some(digit))),
                _ => None,
            };
            let Some((phase, byte)) = next else {
                self.finish(before);
                break;
            };
            if let Some(byte) = byte {
                // A failed reserve retains the already popped head and its
                // exact original cons; retry cannot skip or append it twice.
                self.prefix
                    .try_reserve(1)
                    .map_err(|_| YieldingResumeFailure::Allocation)?;
                if matches!(phase, Phase::ExponentSign) {
                    self.saved_e = Some((self.prefix.len(), before));
                    self.before = None;
                }
                self.prefix.push(byte);
            }
            self.phase = phase;
            context.release_root(head)?;
            self.head = None;
            if let Some(before) = self.before.take() {
                context.release_root(before)?;
            }
            if matches!(phase, Phase::ExponentDigits)
                && let Some((_, exponent)) = self.saved_e.take()
            {
                context.release_root(exponent)?;
            }
        }
        match self.result.ok_or(YieldingResumeFailure::BackendInvariant)? {
            StringFloatResult::Error(reason) => {
                context.return_term(&[], move |builder, _roots| {
                    let error = builder.atom(erly_symbols::Atom::known("error"))?;
                    let reason = builder.atom(erly_symbols::Atom::known(reason))?;
                    let result = builder.tuple(&[error, reason])?;
                    builder.select_result(result)
                })?
            }
            StringFloatResult::Number(value, rest) => {
                context.return_term(&[rest], move |builder, roots| {
                    let value = builder.float(value)?;
                    let rest = builder.existing(
                        roots
                            .get(0)
                            .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                    )?;
                    let result = builder.tuple(&[value, rest])?;
                    builder.select_result(result)
                })?
            }
        }
        Ok(YieldingBifStep::Complete { reductions: 0 })
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
impl YieldingBifContinuation for SelectedStringListToFloat {
    fn resume(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        match self.advance(context) {
            Err(
                YieldingResumeFailure::Allocation
                | YieldingResumeFailure::Build
                | YieldingResumeFailure::RootInventory,
            ) => Ok(YieldingBifStep::Yielded { reductions: 0 }),
            result => result,
        }
    }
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

    // ---- list_to_binary / binary_to_list ----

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
        let domain = dreamvm_term::VmIdentityDomain::new();
        let vm = std::sync::Arc::new(
            crate::vm_registries::VmRegistries::with_spawn_defaults_environment_and_identity(
                std::sync::Arc::new(dreamvm_process::SpawnDefaultsStore::new()),
                std::sync::Arc::new(dreamvm_resources::env_store::EnvStore::from_host()),
                domain.clone(),
            ),
        );
        crate::vm_registries::set_current_vm(vm);
        let mut connections = Vec::new();
        for (names, visibility, creation) in [
            (visible, dreamvm_term::VmNodeVisibility::Visible, 11),
            (hidden, dreamvm_term::VmNodeVisibility::Hidden, 12),
        ] {
            for name in names {
                connections.push(
                    domain
                        .prepare_node_entry(name.parse().unwrap())
                        .unwrap()
                        .commit_pending()
                        .publish_connection(creation, visibility)
                        .unwrap(),
                );
            }
        }
        f();
        drop(connections);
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
        // Real controller IDs use OTP's 24-bit mask, which admits zero.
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
                (0..=0x00ff_ffff).contains(&cid),
                "connection_id must fit the OTP mask; got {cid}"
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

    // ---- erlang:universaltime_to_localtime/1 year lower bound ----
    //
    // OTP `erl_time_sup.c` `univ_to_local`: IN_RANGE(BASEYEAR=1902, year,
    // INT_MAX-1). Years below 1902 raise badarg -- the same bound
    // `localtime_to_universaltime` already enforces.
}
