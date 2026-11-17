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
use std::sync::Arc;
#[cfg(test)]
use std::sync::OnceLock;

use dreamvm_bif_traits::{
    BifArgAccessRejection, BifArgs, ExceptionSpec, LexicalNodeContainer, NativeCall,
    NativeCallInstallRejection, NativePinned, RegionSetIntegerSignMagnitude, RegionSetListVisit,
    RegionSetTermWalkControl, RegionSetTermWalkEdge, RegionSetTermWalkVisit, TermNumber, TermRef,
    TermRefListItem, TermRefWalkEvent,
};

use dreamvm_error::Class;
use dreamvm_error::{YieldingBifContinuation, YieldingBifStep};

use dreamvm_error::{
    YieldingBifSeed, YieldingBifStart, YieldingListCell, YieldingResumeContext,
    YieldingResumeFailure, YieldingRootId, YieldingRootSeed,
};

use dreamvm_process::{ProcessBifContext, process_bif::SelectedAtomInternRejection};

use dreamvm_term::format_float_scientific;
use dreamvm_term::{
    LexicalTermClass, RegionSetTermBuildRejection, RegionSetTermProjectionRejection,
};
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

#[cfg(feature = "test-observability")]
thread_local! {
    static TEST_SELECTED_MAP_SIZE_INVOCATIONS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Take the selected `map_size/1` body invocation count on this test thread.
#[cfg(feature = "test-observability")]
#[doc(hidden)]
pub fn test_take_selected_map_size_invocations() -> usize {
    TEST_SELECTED_MAP_SIZE_INVOCATIONS.with(|invocations| invocations.replace(0))
}

/// Record one inline `erlang:map_size/1` invocation when test observability is enabled.
#[doc(hidden)]
#[inline]
pub fn note_selected_map_size_invocation() {
    #[cfg(feature = "test-observability")]
    TEST_SELECTED_MAP_SIZE_INVOCATIONS.with(|invocations| {
        invocations.set(invocations.get().saturating_add(1));
    });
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
/// owning value. The tail word is validated with the cons cell, but its
/// term class and value are unconstrained, matching OTP's acceptance of
/// improper lists.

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
/// owning value. The head word is validated with the cons cell, but its
/// term class and value are unconstrained. The returned tail is likewise not
/// required to be a list, matching OTP's acceptance of improper lists.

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

#[dreamvm_bif_macro::bif(
    module = "erlang",
    name = "length",
    arity = 1,
    cost = 0,
    charge_owner = "continuation"
)]
pub fn bif_length_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    if let Some(outcome) = try_fast_length_1(call, args) {
        return outcome;
    }
    dreamvm_bif_traits::NativeOutcome::YieldingBifStart(start_length())
}

/// OTP's cells-per-reduction rate for `length/1`
/// (`max_iter = ERTS_BIF_REDS_LEFT(p) * 16`).
const LENGTH_CELLS_PER_REDUCTION: i64 = 16;
/// Maximum cons cells scanned synchronously by `erlang:length/1` before
/// falling back to the yielding continuation.
const LENGTH_FAST_MAX_CELLS: usize = 1_024;
/// Maximum reductions consumed by [`LENGTH_FAST_MAX_CELLS`].
const LENGTH_FAST_MAX_REDUCTIONS: u32 =
    (LENGTH_FAST_MAX_CELLS / (LENGTH_CELLS_PER_REDUCTION as usize)) as u32;

fn try_fast_length_1<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> Option<dreamvm_bif_traits::NativeOutcome<'call>> {
    if call.reductions_remaining() <= LENGTH_FAST_MAX_REDUCTIONS {
        return None;
    }
    let Ok(Ok(RegionSetListVisit::Proper { elements })) =
        args.with_term_ref(0, |list| list.visit_list(LENGTH_FAST_MAX_CELLS, |_| true))
    else {
        return None;
    };
    let count = i64::try_from(elements).ok()?;
    let reductions = u32::try_from(elements / (LENGTH_CELLS_PER_REDUCTION as usize)).ok()?;
    let outcome = call.return_small(args, count).ok()?;
    if reductions > 0 {
        call.charge_extra_reductions(reductions);
    }
    Some(outcome)
}
/// Reductions one slice may consume. OTP sizes each activation from the
/// process's *remaining* budget; a continuation cannot see `fcalls`, so DREAM
/// uses the full slot budget, matching the other list-walking continuations.
const LENGTH_REDUCTIONS_PER_SLICE: i64 = 4_000;
/// Cons cells one slice may visit.
const LENGTH_CELLS_PER_SLICE: i64 = LENGTH_CELLS_PER_REDUCTION * LENGTH_REDUCTIONS_PER_SLICE;

/// Intern one of the fixed atoms in `length/1`'s synthesised error frame.
fn start_length() -> YieldingBifStart {
    // erl_bif_guard.c initializes the cursor/count/original-argument trap as
    // erlang:length/3. Inline opcode admissions retain their caller instead.
    YieldingBifStart::new(LengthSeed).with_trap_arity(3)
}

struct LengthSeed;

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

struct LengthContinuation {
    original: YieldingRootId,
    cursor: YieldingRootId,
    count: i64,
}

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
/// requested child under the tuple projection borrow, and returns small
/// integers and nil through the current owner's immediate terminal. Other
/// children retain an exact owner-qualified pin for destination publication.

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
enum SelectedDeleteElementRejection {
    SystemLimit,
    Install(NativeCallInstallRejection),
    Invariant,
}

/// Retain every field except the one-based selected index, then build one
/// destination tuple. OTP accepts only a small index within a nonempty tuple.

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
        match tuple.with_tuple(|view| {
            if view.arity() != arity {
                return Err(SelectedDeleteElementRejection::Invariant);
            }
            let mut pins = Vec::new();
            pins.try_reserve_exact(arity - 1)
                .map_err(|_| SelectedDeleteElementRejection::SystemLimit)?;
            for ordinal in 0..arity {
                if ordinal == index {
                    continue;
                }
                match view.with_element(ordinal, |child| call.pin(child)) {
                    Ok(Ok(pin)) => pins.push(pin),
                    Ok(Err(failure)) => {
                        return Err(SelectedDeleteElementRejection::Install(failure));
                    }
                    Err(RegionSetTermProjectionRejection::Allocation) => {
                        return Err(SelectedDeleteElementRejection::SystemLimit);
                    }
                    Err(_) => return Err(SelectedDeleteElementRejection::Invariant),
                }
            }
            Ok(pins)
        }) {
            Ok(Some(pins)) => pins,
            Ok(None) => Err(SelectedDeleteElementRejection::Invariant),
            Err(RegionSetTermProjectionRejection::Allocation) => {
                Err(SelectedDeleteElementRejection::SystemLimit)
            }
            Err(_) => Err(SelectedDeleteElementRejection::Invariant),
        }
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
        match tuple.with_tuple(|view| {
            if view.arity() != arity {
                return Err(SelectedAppendElementRejection::Invariant);
            }
            let mut pins = Vec::new();
            pins.try_reserve_exact(arity)
                .map_err(|_| SelectedAppendElementRejection::SystemLimit)?;
            for ordinal in 0..arity {
                match view.with_element(ordinal, |child| call.pin(child)) {
                    Ok(Ok(pin)) => pins.push(pin),
                    Ok(Err(failure)) => {
                        return Err(SelectedAppendElementRejection::Install(failure));
                    }
                    Err(RegionSetTermProjectionRejection::Allocation) => {
                        return Err(SelectedAppendElementRejection::SystemLimit);
                    }
                    Err(_) => return Err(SelectedAppendElementRejection::Invariant),
                }
            }
            Ok(pins)
        }) {
            Ok(Some(pins)) => pins,
            Ok(None) => Err(SelectedAppendElementRejection::Invariant),
            Err(RegionSetTermProjectionRejection::Allocation) => {
                Err(SelectedAppendElementRejection::SystemLimit)
            }
            Err(_) => Err(SelectedAppendElementRejection::Invariant),
        }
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
enum SelectedAppendElementRejection {
    Badarg,
    SystemLimit,
    Install(NativeCallInstallRejection),
    Invariant,
}

/// Copy a resident tuple's fields in order and append the second argument
/// under one destination-owned return transaction.

#[dreamvm_bif_macro::bif(module = "erlang", name = "append_element", arity = 2, cost = 1)]
pub fn bif_append_element_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let pins = args.with_term_ref(0, |tuple| {
        match tuple.with_tuple(|view| {
            let arity = view.arity();
            if arity >= ERTS_MAX_TUPLE_SIZE as usize {
                return Err(SelectedAppendElementRejection::Badarg);
            }
            let mut pins = Vec::new();
            pins.try_reserve_exact(arity)
                .map_err(|_| SelectedAppendElementRejection::SystemLimit)?;
            for index in 0..arity {
                match view.with_element(index, |child| call.pin(child)) {
                    Ok(Ok(pin)) => pins.push(pin),
                    Ok(Err(failure)) => {
                        return Err(SelectedAppendElementRejection::Install(failure));
                    }
                    Err(RegionSetTermProjectionRejection::Allocation) => {
                        return Err(SelectedAppendElementRejection::SystemLimit);
                    }
                    Err(_) => return Err(SelectedAppendElementRejection::Invariant),
                }
            }
            Ok(pins)
        }) {
            Ok(Some(pins)) => pins,
            Ok(None) => Err(SelectedAppendElementRejection::Badarg),
            Err(RegionSetTermProjectionRejection::Allocation) => {
                Err(SelectedAppendElementRejection::SystemLimit)
            }
            Err(_) => Err(SelectedAppendElementRejection::Invariant),
        }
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
enum SelectedSetelementRejection {
    SystemLimit,
    Install(NativeCallInstallRejection),
    Invariant,
}

/// Build a shallow tuple copy with one replacement under the selected caller
/// destination. The source fields and replacement retain separate lexical
/// roots until the result is installed.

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
        match tuple.with_tuple(|view| {
            if view.arity() != arity {
                return Err(SelectedSetelementRejection::Invariant);
            }
            let mut pins = Vec::new();
            pins.try_reserve_exact(arity - 1)
                .map_err(|_| SelectedSetelementRejection::SystemLimit)?;
            for ordinal in 0..arity {
                if ordinal == index {
                    continue;
                }
                match view.with_element(ordinal, |child| call.pin(child)) {
                    Ok(Ok(pin)) => pins.push(pin),
                    Ok(Err(failure)) => {
                        return Err(SelectedSetelementRejection::Install(failure));
                    }
                    Err(RegionSetTermProjectionRejection::Allocation) => {
                        return Err(SelectedSetelementRejection::SystemLimit);
                    }
                    Err(_) => return Err(SelectedSetelementRejection::Invariant),
                }
            }
            Ok(pins)
        }) {
            Ok(Some(pins)) => pins,
            Ok(None) => Err(SelectedSetelementRejection::Invariant),
            Err(RegionSetTermProjectionRejection::Allocation) => {
                Err(SelectedSetelementRejection::SystemLimit)
            }
            Err(_) => Err(SelectedSetelementRejection::Invariant),
        }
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
    if bad_pair || matches!(first, RegionSetListVisit::Improper { .. }) {
        return selected_make_tuple_exception(call, ExceptionSpec::Badarg);
    }
    let RegionSetListVisit::Proper { elements } = first else {
        return selected_make_tuple_exception(call, ExceptionSpec::RustPanic);
    };

    let mut pins: Vec<NativePinned<'call>> = Vec::new();
    // Replace each last source ordinal with its pin ordinal when reached.
    // The pin ordinal is at most the current source ordinal, so it cannot
    // match a later visit to the same position.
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
                            last[position] = Some(pins.len());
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
        Ok(Ok(RegionSetListVisit::Proper {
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
        for position in last {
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

#[dreamvm_bif_macro::bif(module = "erlang", name = "map_get", arity = 2, cost = 1)]
pub fn bif_map_get_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_map_query_badmap_fallback(call, args)
}

fn selected_map_query_badmap_fallback<'call>(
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

/// `maps:find/2` returns `{ok, Value}` for an exact key or `error` when absent.
///
/// A non-map second argument raises `error:{badmap, Map}`. Map inputs use the
/// interpreter's bounded resident lookup and tuple-result construction. This
/// registered lexical body handles the non-map terminal under the same call
/// coordinates, preserving the `maps:find/2` exception frame.
///
/// OTP source: `erts/emulator/beam/erl_map.c::maps_find_2`.
#[dreamvm_bif_macro::bif(module = "maps", name = "find", arity = 2, cost = 1)]
pub fn bif_maps_find_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_map_query_badmap_fallback(call, args)
}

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

#[dreamvm_bif_macro::bif(module = "erlang", name = "max", arity = 2, cost = 1)]
pub fn bif_max_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    crate::cmp::extremum(call, args, true)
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

#[dreamvm_bif_macro::bif(module = "erlang", name = "min", arity = 2, cost = 1)]
pub fn bif_min_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    crate::cmp::extremum(call, args, false)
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

fn selected_raise_frame_class(
    frame: TermRef<'_>,
    ordinal: usize,
) -> Result<LexicalTermClass, RegionSetTermProjectionRejection> {
    frame
        .with_tuple_element(ordinal, |value| value.class())?
        .ok_or(RegionSetTermProjectionRejection::OwnerStorageMalformed)?
}

fn selected_raise_location_valid(
    frame: TermRef<'_>,
    ordinal: usize,
) -> Result<bool, RegionSetTermProjectionRejection> {
    Ok(matches!(
        selected_raise_frame_class(frame, ordinal)?,
        LexicalTermClass::Nil | LexicalTermClass::ListCell
    ))
}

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
        RegionSetListVisit::Proper { elements } if valid => Some((elements, has_legacy_frames)),
        _ => None,
    })
}

/// Validate selected `raise/3` without cloning a process term or its trace.
///
/// OTP source: `erts/emulator/beam/bif.c::raise_3` (class and full stacktrace
/// syntax check, including proper list termination). The selected interpreter
/// consumes this decision at every call site before installing the existing
/// two-root re-raise exception product.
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
    /// The selected producer includes retained idle and pending node entries.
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
fn apply_node_type_atom(name: &str, sel: &mut NodeSelection) -> bool {
    match name {
        "visible" => sel.visible = true,
        "hidden" => sel.hidden = true,
        "connected" => {
            sel.visible = true;
            sel.hidden = true;
        }
        "this" => sel.this = true,
        "known" => sel.known = true,
        _ => return false,
    }
    true
}

#[dreamvm_bif_macro::bif(
    module = "erlang",
    name = "nodes",
    arity = 0,
    cost = 0,
    charge_owner = "continuation"
)]
/// List visible connected peers from the calling VM's node directory.
pub fn bif_nodes_0_selected<'call>(
    _call: &mut NativeCall<'call>,
    _args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    dreamvm_bif_traits::NativeOutcome::YieldingBifStart(YieldingBifStart::new(NodesSeed {
        has_type: false,
        info: None,
    }))
}

#[dreamvm_bif_macro::bif(
    module = "erlang",
    name = "nodes",
    arity = 1,
    cost = 0,
    charge_owner = "continuation"
)]
/// Select visible, hidden, local, or retained known node names.
///
/// Accepts `visible`, `hidden`, `connected`, `this`, `known`, or a proper
/// list of these atoms. List selections form a union. `known` includes names
/// retained by external identities and pending connections after disconnect.
/// Invalid type names and improper lists raise `badarg`.
pub fn bif_nodes_1_selected<'call>(
    _call: &mut NativeCall<'call>,
    _args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    dreamvm_bif_traits::NativeOutcome::YieldingBifStart(YieldingBifStart::new(NodesSeed {
        has_type: true,
        info: None,
    }))
}

#[dreamvm_bif_macro::bif(
    module = "erlang",
    name = "nodes",
    arity = 2,
    cost = 0,
    charge_owner = "continuation"
)]
/// List selected nodes with requested connection IDs and node categories.
///
/// The options map accepts boolean `connection_id` and `node_type` keys.
/// Each result is `{Node, InfoMap}`. Connected entries report their current
/// connection ID and `visible` or `hidden` category. The local entry reports
/// `this`; retained disconnected entries report `known`. Their connection ID
/// is `undefined`. Invalid options raise `badarg`.
pub fn bif_nodes_2_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    use dreamvm_term::{
        LexicalBoundedMapField as Field, RegionSetBoundedMapProjection as Projection,
    };
    let pairs = match args.with_term_ref(1, |value| value.bounded_map_pairs(2, 0)) {
        Ok(Ok(Projection::Pairs(pairs))) => pairs,
        Ok(Ok(Projection::NotMap | Projection::Limit { .. })) => {
            return selected_node_1_exception(call, ExceptionSpec::Badarg);
        }
        Ok(Err(RegionSetTermProjectionRejection::Allocation)) => {
            return selected_node_1_exception(call, ExceptionSpec::SystemLimit);
        }
        _ => return selected_node_1_exception(call, ExceptionSpec::RustPanic),
    };
    let mut info = NodesInfo::default();
    for (key, value) in pairs {
        let (Field::Atom(key), Field::Atom(value)) = (key, value) else {
            return selected_node_1_exception(call, ExceptionSpec::Badarg);
        };
        let enabled = match value.as_str() {
            "true" => true,
            "false" => false,
            _ => return selected_node_1_exception(call, ExceptionSpec::Badarg),
        };
        match key.as_str() {
            "connection_id" => info.connection_id = enabled,
            "node_type" => info.node_type = enabled,
            _ => return selected_node_1_exception(call, ExceptionSpec::Badarg),
        }
    }
    dreamvm_bif_traits::NativeOutcome::YieldingBifStart(YieldingBifStart::new(NodesSeed {
        has_type: true,
        info: Some(info),
    }))
}

#[derive(Clone, Copy, Default)]
struct NodesInfo {
    connection_id: bool,
    node_type: bool,
}

struct NodesSeed {
    has_type: bool,
    info: Option<NodesInfo>,
}

impl YieldingBifSeed for NodesSeed {
    fn root_seed_count(&self) -> usize {
        if self.has_type { 2 } else { 1 }
    }
    fn root_seed(&self, index: usize) -> Option<YieldingRootSeed> {
        match (self.has_type, index) {
            (true, 0) => Some(YieldingRootSeed::Argument(0)),
            (true, 1) | (false, 0) => Some(YieldingRootSeed::Nil),
            _ => None,
        }
    }
    fn bind(
        self: Box<Self>,
        roots: &[YieldingRootId],
        snapshots: &[dreamvm_error::YieldingMapSnapshotId],
    ) -> Result<Box<dyn YieldingBifContinuation>, YieldingResumeFailure> {
        if roots.len() != self.root_seed_count() || !snapshots.is_empty() {
            return Err(YieldingResumeFailure::InvalidRoot);
        }
        Ok(Box::new(NodesContinuation {
            type_cursor: self.has_type.then_some(roots[0]),
            type_initialized: !self.has_type,
            selection: NodeSelection {
                visible: !self.has_type,
                ..NodeSelection::default()
            },
            result: *roots.last().ok_or(YieldingResumeFailure::InvalidRoot)?,
            info: self.info,
            snapshot: None,
            local_node: None,
            category: 0,
            cursor: 0,
        }))
    }
}

struct NodesContinuation {
    type_cursor: Option<YieldingRootId>,
    type_initialized: bool,
    selection: NodeSelection,
    result: YieldingRootId,
    info: Option<NodesInfo>,
    snapshot: Option<Vec<dreamvm_term::VmNodeEntrySnapshot>>,
    local_node: Option<erly_symbols::Atom>,
    category: u8,
    cursor: usize,
}

impl YieldingBifContinuation for NodesContinuation {
    fn resume(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        let mut work = 0_usize;
        if let Some(cursor) = self.type_cursor {
            if !self.type_initialized {
                self.type_initialized = true;
                if let Some(atom) = context.atom_identity(cursor)? {
                    if !apply_node_type_atom(atom.as_str(), &mut self.selection) {
                        context.raise_badarg()?;
                        return Ok(YieldingBifStep::Complete { reductions: 1 });
                    }
                    self.type_cursor = None;
                }
            }
            if self.type_cursor.is_some() {
                for _ in 0..64 {
                    work += 1;
                    match context.pop_list_root(cursor)? {
                        YieldingListCell::Cons { head } => {
                            let atom = context.atom_identity(head)?;
                            context.release_root(head)?;
                            if atom.as_ref().is_none_or(|atom| {
                                !apply_node_type_atom(atom.as_str(), &mut self.selection)
                            }) {
                                context.raise_badarg()?;
                                return Ok(YieldingBifStep::Complete {
                                    reductions: work.div_ceil(32) as u32,
                                });
                            }
                        }
                        YieldingListCell::Nil => {
                            self.type_cursor = None;
                            break;
                        }
                        YieldingListCell::Improper => {
                            context.raise_badarg()?;
                            return Ok(YieldingBifStep::Complete {
                                reductions: work.div_ceil(32) as u32,
                            });
                        }
                    }
                }
                if self.type_cursor.is_some() {
                    return Ok(YieldingBifStep::Yielded {
                        reductions: work.div_ceil(32) as u32,
                    });
                }
            }
        }
        let domain = context.etf_identity_domain()?;
        if self.snapshot.is_none() {
            match domain.snapshot_node_entries(|extent| work = work.saturating_add(extent)) {
                Ok(snapshot) => {
                    self.local_node = Some(domain.wire_identity().atom().clone());
                    self.snapshot = Some(snapshot);
                }
                Err(_) => {
                    context.raise_system_limit()?;
                    return Ok(YieldingBifStep::Complete {
                        reductions: u32::try_from(work.div_ceil(32)).unwrap_or(u32::MAX),
                    });
                }
            }
        }
        let snapshot = self.snapshot.as_ref().expect("nodes snapshot initialized");
        let mut entries: smallvec::SmallVec<[_; 16]> = smallvec::SmallVec::new();
        let mut category = self.category;
        let mut cursor = self.cursor;
        let mut scanned = 0;
        while entries.len() < 16 && scanned < 64 && category < 4 {
            if category == 0 {
                category = 1;
                if self.selection.this || self.selection.known {
                    entries.push((
                        self.local_node
                            .as_ref()
                            .expect("nodes local identity captured")
                            .clone(),
                        "this",
                        None,
                    ));
                }
                continue;
            }
            if cursor == snapshot.len() {
                category += 1;
                cursor = 0;
                continue;
            }
            let entry = &snapshot[cursor];
            cursor += 1;
            scanned += 1;
            let selected = match (category, entry.connected) {
                (1, Some(metadata))
                    if (self.selection.visible || self.selection.known)
                        && metadata.visibility == dreamvm_term::VmNodeVisibility::Visible =>
                {
                    Some(("visible", Some(metadata.connection_id)))
                }
                (2, Some(metadata))
                    if (self.selection.hidden || self.selection.known)
                        && metadata.visibility == dreamvm_term::VmNodeVisibility::Hidden =>
                {
                    Some(("hidden", Some(metadata.connection_id)))
                }
                (3, None)
                    if self.selection.known && Some(&entry.node) != self.local_node.as_ref() =>
                {
                    Some(("known", None))
                }
                _ => None,
            };
            if let Some((kind, cid)) = selected {
                entries.push((entry.node.clone(), kind, cid));
            }
        }
        work = work.saturating_add(scanned).saturating_add(entries.len());
        if !entries.is_empty() {
            let info = self.info;
            context.replace_root(self.result, &[self.result], move |builder, roots| {
                let mut result = builder.existing(
                    roots
                        .get(0)
                        .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                )?;
                for (node, kind, cid) in entries {
                    let mut head = builder.atom(node)?;
                    if let Some(info) = info {
                        let mut pairs: smallvec::SmallVec<[_; 2]> = smallvec::SmallVec::new();
                        if info.connection_id {
                            let value = match cid {
                                Some(cid) => builder.unsigned_integer(u64::from(cid))?,
                                None => builder.atom(erly_symbols::Atom::known("undefined"))?,
                            };
                            pairs.push((erly_symbols::Atom::known("connection_id"), value));
                        }
                        if info.node_type {
                            pairs.push((
                                erly_symbols::Atom::known("node_type"),
                                builder.atom(erly_symbols::Atom::known(kind))?,
                            ));
                        }
                        let map = builder.ordered_atom_map(&pairs)?;
                        head = builder.tuple(&[head, map])?;
                    }
                    result = builder.cons(head, result)?;
                }
                builder.select_result(result)
            })?;
        }
        self.category = category;
        self.cursor = cursor;
        let reductions = u32::try_from(work.div_ceil(32)).unwrap_or(u32::MAX);
        if category == 4 {
            context.return_root(self.result)?;
            Ok(YieldingBifStep::Complete { reductions })
        } else {
            Ok(YieldingBifStep::Yielded { reductions })
        }
    }
}

// erlang:monitor_node/{2,3} -- per-process node-down monitoring.
//
// Both arities are `wants_process = true` so they can deliver `{nodedown,
// Node}` directly into the caller's mailbox when the target node is not the
// local node. Implementations live in `crate::process`.
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// erlang:system_flag/2 -- VM-global system flags.
// ---------------------------------------------------------------------------

/// Set a VM flag and return its exact previous value.
///
/// Heap and traceback defaults affect subsequent processes. Scheduler count
/// and binding options retain the current documented reporting policy.
/// `max_heap_size` accepts an integer or an option map with a required `size`.
/// Invalid flag names raise `badarg` with the `badopt` error-info cause;
/// ordinary value validation identifies the second argument. OTP recognizes
/// `time_offset` only together with the `finalize` value.
/// The scheduler prepares the previous value before changing VM state.
///
/// OTP source: `erts/emulator/beam/bif.c::system_flag_2` and
/// `erl_gc.c::erts_max_heap_size`.

#[dreamvm_bif_macro::bif(
    module = "erlang",
    name = "system_flag",
    arity = 2,
    cost = 2,
    wants_process = true
)]
pub fn bif_system_flag_2_selected<'call>(
    _caller: &dreamvm_term::Pid,
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    process: &mut ProcessBifContext<'_>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let plan = match selected_system_flag_plan(args) {
        Ok(plan) => plan,
        Err(exception) => {
            return call
                .raise(exception)
                .expect("system flag validation keeps its exception terminal");
        }
    };
    let outcome = call
        .return_atom(args, erly_symbols::Atom::known("ok"))
        .unwrap_or_else(|_| {
            call.raise(ExceptionSpec::SystemLimit)
                .expect("system flag preparation keeps its exception terminal")
        });
    if matches!(&outcome, dreamvm_bif_traits::NativeOutcome::Return(_)) {
        process
            .select_system_flag(plan)
            .expect("one system flag effect per call");
    }
    outcome
}

fn selected_system_flag_projection<T>(
    value: Result<T, RegionSetTermProjectionRejection>,
) -> Result<T, ExceptionSpec> {
    value.map_err(|rejection| match rejection {
        RegionSetTermProjectionRejection::Allocation => ExceptionSpec::SystemLimit,
        _ => ExceptionSpec::RustPanic,
    })
}

fn selected_system_flag_plan(
    args: BifArgs<'_>,
) -> Result<dreamvm_process::process_bif::SelectedSystemFlag, ExceptionSpec> {
    use dreamvm_process::process_bif::SelectedSystemFlag as Flag;
    let name = args
        .with_term_ref(0, |value| value.as_atom())
        .map_err(|_| ExceptionSpec::RustPanic)?;
    let name = selected_system_flag_projection(name)?.ok_or(ExceptionSpec::BadOption)?;
    args.with_term_ref(1, |value| {
        let atom =
            || selected_system_flag_projection(value.as_atom())?.ok_or(ExceptionSpec::Badarg);
        let nonnegative = || match selected_system_flag_projection(value.integer_sign_magnitude())?
        {
            RegionSetIntegerSignMagnitude::Nonnegative(n) if n <= i64::MAX as u64 => Ok(n as usize),
            _ => Err(ExceptionSpec::Badarg),
        };
        let small = || match value.as_small() {
            Some(n) if (0..=(1_i64 << 59) - 1).contains(&n) => Ok(n as usize),
            _ => Err(ExceptionSpec::Badarg),
        };
        Ok(match name.as_str() {
            "fullsweep_after" => Flag::FullsweepAfter(small()?.min(u16::MAX as usize) as u32),
            "min_heap_size" => Flag::MinHeapSize(small()?),
            "min_bin_vheap_size" => Flag::MinBinVheapSize(small()?),
            "backtrace_depth" => {
                Flag::BacktraceDepth(small()?.min(dreamvm_error::MAX_BACKTRACE_SIZE))
            }
            "max_heap_size" => {
                let class = selected_system_flag_projection(value.class())?;
                let (size, kill, error_logger, include_shared_binaries) =
                    if let LexicalTermClass::Map { .. } = class {
                        let get = |key| {
                            selected_system_flag_projection(
                                value.atom_map_scalar(&erly_symbols::Atom::known(key), usize::MAX),
                            )
                        };
                        let size = match get("size")? {
                            Some((None, Some(n))) if n >= 0 => n as usize,
                            _ => return Err(ExceptionSpec::Badarg),
                        };
                        let flag = |key, default| match get(key)? {
                            None => Ok(default),
                            Some((Some(atom), None)) if atom.as_str() == "true" => Ok(true),
                            Some((Some(atom), None)) if atom.as_str() == "false" => Ok(false),
                            _ => Err(ExceptionSpec::Badarg),
                        };
                        (
                            size,
                            flag("kill", true)?,
                            flag("error_logger", true)?,
                            flag("include_shared_binaries", false)?,
                        )
                    } else {
                        (small()?, true, true, false)
                    };
                Flag::MaxHeapSize {
                    size,
                    kill,
                    error_logger,
                    include_shared_binaries,
                }
            }
            "multi_scheduling" => Flag::MultiScheduling(match atom()?.as_str() {
                "block" => erly_symbols::Atom::known("blocked"),
                "block_normal" => erly_symbols::Atom::known("blocked_normal"),
                "unblock" | "unblock_normal" => erly_symbols::Atom::known("enabled"),
                _ => return Err(ExceptionSpec::Badarg),
            }),
            "dirty_cpu_schedulers_online" => Flag::DirtyCpuSchedulersOnline(nonnegative()?),
            "outstanding_system_requests_limit" => {
                let n = nonnegative()?;
                if !(1..=((1 << 27) - 1)).contains(&n) {
                    return Err(ExceptionSpec::Badarg);
                }
                Flag::OutstandingSystemRequestsLimit(n)
            }
            "schedulers_online" => Flag::SchedulersOnline(nonnegative()?),
            // The exact owner validates cput_e2i grammar and physical entities
            // after detaching this argument and before prior-result admission.
            "cpu_topology" => Flag::CpuTopology { value_argument: 1 },
            // Support is probed by the exact scheduler owner before policy validation.
            "scheduler_bind_type" => {
                Flag::SchedulerBindType(selected_system_flag_projection(value.as_atom())?)
            }
            "microstate_accounting" => Flag::MicrostateAccounting(match atom()?.as_str() {
                "true" => Some(true),
                "false" => Some(false),
                "reset" => None,
                _ => return Err(ExceptionSpec::Badarg),
            }),
            // The interpreter enters the preloaded kernel_refc wrapper. A
            // reached native body cannot replace its reference ownership.
            "scheduler_wall_time" => return Err(ExceptionSpec::RustPanic),
            "sequential_tracer" => {
                let pid = selected_system_flag_projection(value.with_pid(Clone::clone))?;
                match pid {
                    Some(pid) => Flag::SequentialTracer(Some(pid)),
                    None if atom()?.as_str() == "false" => Flag::SequentialTracer(None),
                    _ => return Err(ExceptionSpec::Badarg),
                }
            }
            "reset_seq_trace" => Flag::ResetSeqTrace,
            "trace_control_word" => Flag::TraceControlWord(
                u32::try_from(nonnegative()?).map_err(|_| ExceptionSpec::Badarg)?,
            ),
            "time_offset" => match selected_system_flag_projection(value.as_atom())? {
                Some(atom) if atom.as_str() == "finalize" => Flag::TimeOffset,
                _ => return Err(ExceptionSpec::BadOption),
            },
            "error_logger" => return Err(ExceptionSpec::BadOption),
            _ => return Err(ExceptionSpec::BadOption),
        })
    })
    .map_err(|_| ExceptionSpec::RustPanic)?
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

#[dreamvm_bif_macro::bif(module = "erlang", name = "get", arity = 0, cost = 0)]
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

#[dreamvm_bif_macro::bif(module = "erlang", name = "get", arity = 1, cost = 0)]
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

#[dreamvm_bif_macro::bif(module = "erlang", name = "put", arity = 2, cost = 0)]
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

#[dreamvm_bif_macro::bif(module = "erlang", name = "erase", arity = 0, cost = 0)]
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

#[dreamvm_bif_macro::bif(module = "erlang", name = "erase", arity = 1, cost = 0)]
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

#[dreamvm_bif_macro::bif(module = "erlang", name = "get_keys", arity = 0, cost = 0)]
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

#[dreamvm_bif_macro::bif(module = "erlang", name = "get_keys", arity = 1, cost = 0)]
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

fn selected_fun_to_list_exception<'call>(
    call: &mut NativeCall<'call>,
    exception: ExceptionSpec,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    call.raise(exception)
        .expect("a rejected fun_to_list return leaves the exception terminal available")
}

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

fn selected_fun_append_i32(bytes: &mut Vec<u8>, value: i32) {
    if value < 0 {
        bytes.push(b'-');
    }
    selected_fun_append_u32(bytes, value.unsigned_abs());
}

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
    if !quote {
        bytes.extend_from_slice(atom.as_bytes());
        return;
    }
    bytes.push(b'\'');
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

fn selected_fun_latin1_lower(ch: char) -> bool {
    matches!(ch as u32, 0x61..=0x7a | 0xdf..=0xff) && ch != '\u{f7}'
}

fn selected_fun_latin1_upper(ch: char) -> bool {
    matches!(ch as u32, 0x41..=0x5a | 0xc0..=0xde) && ch != '\u{d7}'
}

// ---------------------------------------------------------------------------
// erlang:monotonic_time/1 + the time epoch backing it
// ---------------------------------------------------------------------------

/// Observe the current VM's original paired clock. Missing scheduler scope or
/// a rejected host observation is a runtime invariant failure, never a second
/// global epoch or a fabricated clock value.
pub(crate) fn vm_clock_observation() -> Result<dreamvm_timer::ClockObservation, ExceptionSpec> {
    dreamvm_timer::current_vm_clock_observation()
        .map_err(|_| ExceptionSpec::RustPanic)?
        .ok_or(ExceptionSpec::RustPanic)
}

fn vm_clock_offset() -> Result<i64, ExceptionSpec> {
    dreamvm_timer::current_vm_clock_offset().ok_or(ExceptionSpec::RustPanic)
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

fn selected_clock_sample<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    ticks: Result<i64, ExceptionSpec>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    match ticks {
        Ok(ticks) => selected_clock_integer(call, args, ticks),
        Err(exception) => call
            .raise(exception)
            .expect("a rejected clock observation leaves the exception terminal available"),
    }
}

fn selected_clock_seed<'call>(
    call: &mut NativeCall<'call>,
    ticks: Result<i64, ExceptionSpec>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    match ticks {
        Ok(native_ticks) => {
            dreamvm_bif_traits::NativeOutcome::YieldingBifStart(YieldingBifStart::new(ClockSeed {
                native_ticks,
            }))
        }
        Err(exception) => call
            .raise(exception)
            .expect("a rejected clock observation leaves the exception terminal available"),
    }
}

/// `erlang:monotonic_time/1` converts one monotonic clock sample to `Unit`.
///
/// OTP's `erl_time_sup.c::monotonic_time_1` admits the common symbolic units
/// directly and traps other positive integer frequencies to
/// `erlang:convert_time_unit/3`. Both paths floor the exact result.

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

struct ClockSeed {
    native_ticks: i64,
}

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

#[derive(Clone, Copy)]
enum ClockPhase {
    Init,
    Multiply,
    Divide,
    RoundNegative,
    Trim,
    Return,
}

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
/// The real OS wall clock in nanoseconds, used by [`os_system_time_ns`].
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
        return vm_clock_observation()
            .expect("an enabled VM override has its original paired clock")
            .system_ns;
    }
    real_os_system_time_ns()
}

/// `erlang:system_time/0` returns the VM's paired system time in nanoseconds.
///
/// OTP source: `erl_time_sup.c` `system_time_0` -- returns `mtime + offset` in
/// native units from the same corrected monotonic owner and published offset.

#[dreamvm_bif_macro::bif(module = "erlang", name = "system_time", arity = 0, cost = 1)]
pub fn bif_system_time_0_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_clock_sample(
        call,
        args,
        vm_clock_observation().map(|clock| clock.system_ns),
    )
}

/// `erlang:system_time/1` converts one paired VM system-time observation.
///
/// Uses OTP's exact positive frequency and floor conversion, including
/// bignum frequencies and results. Invalid units raise `badarg`.
///
/// OTP source: `erl_time_sup.c::system_time_1`.

#[dreamvm_bif_macro::bif(module = "erlang", name = "system_time", arity = 1, cost = 1)]
pub fn bif_system_time_1_selected<'call>(
    call: &mut NativeCall<'call>,
    _args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_clock_seed(call, vm_clock_observation().map(|clock| clock.system_ns))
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

fn selected_posix_seconds(value: RegionSetIntegerSignMagnitude) -> Option<i64> {
    match value {
        RegionSetIntegerSignMagnitude::Nonnegative(magnitude) => i64::try_from(magnitude).ok(),
        RegionSetIntegerSignMagnitude::Negative(magnitude) => {
            i64::try_from(-i128::from(magnitude)).ok()
        }
        RegionSetIntegerSignMagnitude::PositiveOverflow
        | RegionSetIntegerSignMagnitude::NegativeOverflow
        | RegionSetIntegerSignMagnitude::Float
        | RegionSetIntegerSignMagnitude::NotInteger => None,
    }
}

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

#[cfg(test)]
mod selected_posix_time_tests {
    use super::*;

    #[test]
    fn signed_range_and_extreme_calendar_match_pinned_otp() {
        assert_eq!(
            selected_posix_seconds(RegionSetIntegerSignMagnitude::Negative(1_u64 << 63)),
            Some(i64::MIN)
        );
        assert_eq!(
            selected_posix_seconds(RegionSetIntegerSignMagnitude::Nonnegative(1_u64 << 63)),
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

fn selected_calendar_exception<'call>(
    call: &mut NativeCall<'call>,
    exception: ExceptionSpec,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    call.raise(exception)
        .expect("rejected calendar conversion leaves the exception terminal available")
}

/// Preserve the earlier chrono conversion on hosts without `localtime_r`.
#[cfg(not(unix))]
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

#[dreamvm_bif_macro::bif(module = "os", name = "perf_counter", arity = 0, cost = 1)]
pub fn bif_os_perf_counter_0_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_clock_integer(call, args, monotonic_time_ns())
}

/// `erlang:time_offset/0` returns the VM's currently published system-to-
/// monotonic offset in nanoseconds. It shares its owner with timer deadlines
/// and `erlang:system_time`, including the existing virtual test override.
///
/// OTP source: `erl_time_sup.c` `time_offset_0` / `get_time_offset`.

#[dreamvm_bif_macro::bif(module = "erlang", name = "time_offset", arity = 0, cost = 1)]
pub fn bif_time_offset_0_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_clock_sample(call, args, vm_clock_offset())
}

/// `erlang:time_offset/1` -- time offset in the given unit.
///
/// `error:badarg` on an unrecognised unit. The native-unit offset (see
/// `time_offset/0`) converted to the requested unit with OTP's flooring
/// division.
///
/// OTP source: `erl_time_sup.c::time_offset_1`.

#[dreamvm_bif_macro::bif(module = "erlang", name = "time_offset", arity = 1, cost = 1)]
pub fn bif_time_offset_1_selected<'call>(
    call: &mut NativeCall<'call>,
    _args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_clock_seed(call, vm_clock_offset())
}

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

#[dreamvm_bif_macro::bif(module = "erlang", name = "unique_integer", arity = 1, cost = 1)]
pub fn bif_unique_integer_1_selected<'call>(
    _call: &mut NativeCall<'call>,
    _args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    dreamvm_bif_traits::NativeOutcome::YieldingBifStart(YieldingBifStart::new(UniqueIntegerSeed))
}

struct UniqueIntegerSeed;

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

struct UniqueIntegerContinuation {
    modifiers: YieldingRootId,
    outcome: UniqueIntegerOutcome,
}

enum UniqueIntegerOutcome {
    Validating,
    Value(i64),
    Badarg,
    SystemLimit,
}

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
        // OTP fun_arity reads the eight-bit fun header, not the export MFA.
        let arity = if metadata.kind() == dreamvm_term::FunKind::External {
            arity & 0xff
        } else {
            arity
        };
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
                // Preserve the full export identity while observing OTP's header arity.
                let arity = if local { arity } else { arity & 0xff };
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
                None => SelectedFunInfoValue::Atom(erly_symbols::Atom::known("undefined")),
            },
            "index" | "uniq" | "new_index" | "pid" | "refc" | "new_uniq" => {
                SelectedFunInfoValue::Atom(erly_symbols::Atom::known("undefined"))
            }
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

enum SelectedFunInfoValue {
    Atom(erly_symbols::Atom),
    Small(i64),
    Pid(dreamvm_term::Pid),
    Digest([u8; 16]),
    Nil,
    Environment(usize),
}

struct SelectedFunInfoEnvironmentSeed {
    environment_len: usize,
}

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

struct SelectedFunInfoEnvironmentContinuation {
    fun: YieldingRootId,
    list: YieldingRootId,
    remaining: usize,
    child: Option<YieldingRootId>,
}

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

// ---------------------------------------------------------------------------
// erlang:++/2 and erlang:--/2 (list concat / subtract)
// ---------------------------------------------------------------------------

/// Selected `erlang:'++'/2` entry. Empty-left append returns the original
/// right argument. A singleton proper left spine with a nil right argument
/// returns the original left argument; other appends use a continuation that
/// owns its source roots and copies bounded chunks into the destination heap.

#[dreamvm_bif_macro::bif(
    module = "erlang",
    name = "++",
    arity = 2,
    cost = 0,
    charge_owner = "continuation"
)]
pub fn bif_append_op_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_append(call, args)
}

fn selected_append<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    if let Some(argument) = append_identity_argument(args) {
        return match call.return_argument(args, argument) {
            Ok(outcome) => outcome,
            Err(rejection) => {
                let exception = crate::arith::selected_install_exception(rejection);
                call.raise(exception)
                    .expect("a rejected append return leaves the exception terminal available")
            }
        };
    }

    dreamvm_bif_traits::NativeOutcome::YieldingBifStart(YieldingBifStart::new(AppendSeed))
}

/// Concatenate the left list with the right term, as with `erlang:'++'/2`.
/// Invalid left operands retain the named `erlang:append/2` error frame.
#[dreamvm_bif_macro::bif(
    module = "erlang",
    name = "append",
    arity = 2,
    cost = 0,
    charge_owner = "continuation"
)]
pub fn bif_append_2_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_append(call, args)
}

pub(crate) fn append_identity_argument(args: BifArgs<'_>) -> Option<usize> {
    args.with_term_ref_pair(0, 1, |left, right| {
        if left.is_nil() {
            Some(1)
        } else if right.is_nil()
            && matches!(left.with_cons(|_head, tail| tail.is_nil()), Ok(Some(true)))
        {
            Some(0)
        } else {
            None
        }
    })
    .ok()
    .flatten()
}

const APPEND_ROOT_CHUNK: usize = 64;

const APPEND_CELLS_PER_SLICE: usize = 4_096;

struct AppendSeed;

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

#[derive(Clone, Copy)]
enum AppendPhase {
    Left,
    Reverse,
}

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

const SUBTRACT_WORK_PER_SLICE: usize = 128;

const SUBTRACT_BUILD_CHUNK: usize = 64;

struct SubtractSeed;

impl YieldingBifSeed for SubtractSeed {
    fn root_seed_count(&self) -> usize {
        5
    }

    fn root_seed(&self, index: usize) -> Option<YieldingRootSeed> {
        [
            YieldingRootSeed::Argument(0),
            YieldingRootSeed::Argument(0),
            YieldingRootSeed::Argument(1),
            YieldingRootSeed::Nil,
            YieldingRootSeed::Argument(0),
        ]
        .get(index)
        .copied()
    }

    fn bind(
        self: Box<Self>,
        roots: &[YieldingRootId],
        map_snapshots: &[dreamvm_error::YieldingMapSnapshotId],
    ) -> Result<Box<dyn YieldingBifContinuation>, YieldingResumeFailure> {
        let [original, left_cursor, right_cursor, result, suffix] = roots else {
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
            suffix: *suffix,
            left: Vec::new(),
            right: Vec::new(),
            scratch: Vec::new(),
            groups: Vec::new(),
            phase: SubtractPhase::Start,
            pending: [0; SUBTRACT_BUILD_CHUNK],
            pending_len: 0,
            phase_work: 0,
            allowance: None,
            reductions_pending: 0,
            remaining: 0,
            pending_right: None,
        }))
    }
}

#[derive(Clone, Copy)]
enum SubtractPhase {
    Start,
    Left,
    SmallLeft {
        next: usize,
    },
    SmallRight {
        next: usize,
        candidate: usize,
    },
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

struct SubtractGroup {
    key: YieldingRootId,
    remaining: usize,
}

struct SubtractContinuation {
    original: YieldingRootId,
    left_cursor: YieldingRootId,
    right_cursor: YieldingRootId,
    result: YieldingRootId,
    suffix: YieldingRootId,
    left: Vec<Option<YieldingRootId>>,
    right: Vec<YieldingRootId>,
    scratch: Vec<YieldingRootId>,
    groups: Vec<SubtractGroup>,
    phase: SubtractPhase,
    pending: [usize; SUBTRACT_BUILD_CHUNK],
    pending_len: usize,
    // One logical OTP invocation survives private work slices and slot refills.
    allowance: Option<u32>,
    phase_work: u64,
    remaining: usize,
    pending_right: Option<YieldingRootId>,
    reductions_pending: u32,
}

impl SubtractContinuation {
    // erl_bif_lists.c settles each phase separately, discarding its fraction.
    fn settle(&mut self, divisor: u64) {
        let allowance = self.allowance.expect("a logical invocation is active");
        let debit = (self.phase_work / divisor).min(u64::from(allowance)) as u32;
        self.reductions_pending += debit;
        self.allowance = Some(allowance - debit);
        self.phase_work = 0;
    }

    fn budget_exhausted(&mut self, divisor: u64) -> bool {
        if self.phase_work < u64::from(self.allowance.expect("active invocation")) * divisor {
            return false;
        }
        self.settle(divisor);
        self.allowance = None;
        true
    }

    fn exhausted_step(&mut self) -> YieldingBifStep {
        YieldingBifStep::BudgetExhausted {
            reductions: core::mem::take(&mut self.reductions_pending),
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

    fn filter_next(&mut self, next: usize) {
        self.phase = SubtractPhase::Filter {
            next: next + 1,
            low: 0,
            high: self.groups.len(),
        };
        self.phase_work += 1;
    }

    fn advance_suffix(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<(), YieldingResumeFailure> {
        let YieldingListCell::Cons { head } = context.pop_list_root(self.suffix)? else {
            return Err(YieldingResumeFailure::BackendInvariant);
        };
        context.release_root(head)
    }

    fn finish_filter(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
        next: usize,
        divisor: u64,
    ) -> Result<(), YieldingResumeFailure> {
        self.settle(divisor);
        // The original LHS has already been validated. Reuse its exact suffix.
        context.release_root(self.result)?;
        self.result = self.suffix;
        self.phase = SubtractPhase::Build { next };
        Ok(())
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
        if self.allowance.is_none() {
            // The authored call already owns the light-BIF entry debit.
            self.allowance = Some(context.reductions_remaining()?);
        }
        for _ in 0..SUBTRACT_WORK_PER_SLICE {
            match self.phase {
                SubtractPhase::Start => {
                    let left = context.etf_term_class(self.left_cursor)?;
                    let right = context.etf_term_class(self.right_cursor)?;
                    self.phase =
                        if matches!(left, LexicalTermClass::ListCell | LexicalTermClass::Nil)
                            && matches!(right, LexicalTermClass::ListCell | LexicalTermClass::Nil)
                        {
                            SubtractPhase::Left
                        } else {
                            SubtractPhase::Badarg
                        };
                }
                SubtractPhase::Left => {
                    let class = context.etf_term_class(self.left_cursor)?;
                    if !matches!(class, LexicalTermClass::ListCell | LexicalTermClass::Nil) {
                        // Length errors precede BUMP_REDS for this invocation.
                        self.phase_work = 0;
                        self.phase = SubtractPhase::Badarg;
                        continue;
                    }
                    if matches!(class, LexicalTermClass::Nil) {
                        self.settle(32);
                        self.remaining = self.left.len();
                        self.phase = if (1..=16).contains(&self.left.len())
                            && matches!(
                                context.etf_term_class(self.right_cursor)?,
                                LexicalTermClass::ListCell
                            ) {
                            SubtractPhase::SmallLeft { next: 0 }
                        } else {
                            SubtractPhase::Right
                        };
                        continue;
                    }
                    if self.budget_exhausted(32) {
                        return Ok(self.exhausted_step());
                    }
                    self.left
                        .try_reserve(1)
                        .map_err(|_| YieldingResumeFailure::Allocation)?;
                    let YieldingListCell::Cons { head } =
                        context.pop_list_root(self.left_cursor)?
                    else {
                        return Err(YieldingResumeFailure::BackendInvariant);
                    };
                    self.left.push(Some(head));
                    self.phase_work += 1;
                }
                SubtractPhase::Right => {
                    let class = context.etf_term_class(self.right_cursor)?;
                    if !matches!(class, LexicalTermClass::ListCell | LexicalTermClass::Nil) {
                        self.phase_work = 0;
                        self.phase = SubtractPhase::Badarg;
                        continue;
                    }
                    if matches!(class, LexicalTermClass::Nil) {
                        self.settle(32);
                        self.remaining = self.right.len();
                        self.phase = if self.right.is_empty() || self.left.is_empty() {
                            SubtractPhase::Return {
                                root: self.original,
                            }
                        } else if self.right.len() <= 16 {
                            SubtractPhase::SmallRight {
                                next: 0,
                                candidate: self.right.len(),
                            }
                        } else {
                            SubtractPhase::Prepare
                        };
                        continue;
                    }
                    if self.budget_exhausted(32) {
                        return Ok(self.exhausted_step());
                    }
                    self.right
                        .try_reserve(1)
                        .map_err(|_| YieldingResumeFailure::Allocation)?;
                    let YieldingListCell::Cons { head } =
                        context.pop_list_root(self.right_cursor)?
                    else {
                        return Err(YieldingResumeFailure::BackendInvariant);
                    };
                    self.right.push(head);
                    self.phase_work += 1;
                }
                SubtractPhase::SmallLeft { next } => {
                    if self.pending_right.is_none() {
                        let class = context.etf_term_class(self.right_cursor)?;
                        if !matches!(class, LexicalTermClass::ListCell) {
                            self.settle(16);
                            self.phase = if matches!(class, LexicalTermClass::Nil) {
                                SubtractPhase::Build {
                                    next: self.left.len(),
                                }
                            } else {
                                SubtractPhase::Badarg
                            };
                            continue;
                        }
                        if self.budget_exhausted(16) {
                            return Ok(self.exhausted_step());
                        }
                        let YieldingListCell::Cons { head } =
                            context.pop_list_root(self.right_cursor)?
                        else {
                            return Err(YieldingResumeFailure::BackendInvariant);
                        };
                        // Publish the popped head before any fallible comparison.
                        self.pending_right = Some(head);
                    }
                    let right = self
                        .pending_right
                        .ok_or(YieldingResumeFailure::InvalidRoot)?;
                    let mut found = false;
                    if next < self.left.len()
                        && let Some(left) = self.left[next]
                    {
                        found = context.roots_total_cmp(left, right)? == core::cmp::Ordering::Equal;
                        if found {
                            context.release_root(left)?;
                            self.left[next] = None;
                            self.remaining -= 1;
                        }
                    }
                    if found || next == self.left.len() {
                        context.release_root(right)?;
                        self.pending_right = None;
                        self.phase_work += self.remaining.max(1) as u64;
                        self.phase = SubtractPhase::SmallLeft { next: 0 };
                    } else {
                        self.phase = SubtractPhase::SmallLeft { next: next + 1 };
                    }
                }
                SubtractPhase::SmallRight { next, candidate } => {
                    if next == self.left.len() {
                        self.settle(16);
                        self.phase = SubtractPhase::Build { next };
                        continue;
                    }
                    if candidate == self.right.len() && self.budget_exhausted(16) {
                        return Ok(self.exhausted_step());
                    }
                    let key = self.left[next].ok_or(YieldingResumeFailure::InvalidRoot)?;
                    let found = candidate > 0
                        && context.roots_total_cmp(key, self.right[candidate - 1])?
                            == core::cmp::Ordering::Equal;
                    if found || candidate == 0 {
                        self.advance_suffix(context)?;
                        if found {
                            context.release_root(key)?;
                            self.left[next] = None;
                            let removed = self.right.swap_remove(candidate - 1);
                            context.release_root(removed)?;
                            if self.right.is_empty() {
                                self.finish_filter(context, next + 1, 16)?;
                                continue;
                            }
                        }
                        self.phase_work += self.right.len() as u64;
                        self.phase = SubtractPhase::SmallRight {
                            next: next + 1,
                            candidate: self.right.len(),
                        };
                    } else {
                        self.phase = SubtractPhase::SmallRight {
                            next,
                            candidate: candidate - 1,
                        };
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
                        let order = context.roots_total_cmp(self.right[left], self.right[right])?;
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
                }
                SubtractPhase::Group { next } => {
                    if next == self.right.len() {
                        self.settle(16);
                        self.phase = SubtractPhase::Filter {
                            next: 0,
                            low: 0,
                            high: self.groups.len(),
                        };
                        continue;
                    }
                    if self.budget_exhausted(16) {
                        return Ok(self.exhausted_step());
                    }
                    let key = self.right[next];
                    let duplicate = if let Some(group) = self.groups.last() {
                        let previous = group.key;
                        let order = context.roots_total_cmp(previous, key)?;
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
                    self.phase_work += 1;
                }
                SubtractPhase::Filter { next, low, high } => {
                    if next == self.left.len() {
                        self.settle(8);
                        self.phase = SubtractPhase::Build {
                            next: self.left.len(),
                        };
                        continue;
                    }
                    if low == 0 && high == self.groups.len() && self.budget_exhausted(8) {
                        return Ok(self.exhausted_step());
                    }
                    if low == high {
                        self.advance_suffix(context)?;
                        self.filter_next(next);
                        continue;
                    }
                    let middle = low + (high - low) / 2;
                    let key = self.left[next].ok_or(YieldingResumeFailure::InvalidRoot)?;
                    let order = context.roots_total_cmp(key, self.groups[middle].key)?;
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
                            self.advance_suffix(context)?;
                            if self.groups[middle].remaining != 0 {
                                context.release_root(key)?;
                                self.left[next] = None;
                                self.groups[middle].remaining -= 1;
                                self.remaining -= 1;
                                if self.remaining == 0 {
                                    self.finish_filter(context, next + 1, 8)?;
                                    continue;
                                }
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
            ) => Ok(self.charged_step(false)),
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
enum SelectedTupleToListRejection {
    Badarg,
    SystemLimit,
    Projection(RegionSetTermProjectionRejection),
    Install(NativeCallInstallRejection),
}

#[dreamvm_bif_macro::bif(module = "erlang", name = "tuple_to_list", arity = 1, cost = 1)]
pub fn bif_tuple_to_list_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let pins = args.with_term_ref(0, |tuple| {
        match tuple.with_tuple(|view| {
            let arity = view.arity();
            let mut pins = Vec::new();
            pins.try_reserve_exact(arity)
                .map_err(|_| SelectedTupleToListRejection::SystemLimit)?;
            for index in 0..arity {
                match view.with_element(index, |child| call.pin(child)) {
                    Ok(Ok(pin)) => pins.push(pin),
                    Ok(Err(failure)) => {
                        return Err(SelectedTupleToListRejection::Install(failure));
                    }
                    Err(error) => {
                        return Err(SelectedTupleToListRejection::Projection(error));
                    }
                }
            }
            Ok(pins)
        }) {
            Ok(Some(pins)) => pins,
            Ok(None) => Err(SelectedTupleToListRejection::Badarg),
            Err(error) => Err(SelectedTupleToListRejection::Projection(error)),
        }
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
        Ok(Err(SelectedTupleToListRejection::Projection(_))) | Err(_) => {
            return selected_setelement_exception(call, ExceptionSpec::RustPanic);
        }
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
        RegionSetListVisit::Proper { elements } if elements == pins.len() => {}
        RegionSetListVisit::Improper { .. } | RegionSetListVisit::Limit { .. } => {
            return selected_list_to_tuple_exception(call, ExceptionSpec::Badarg);
        }
        RegionSetListVisit::Proper { .. }
        | RegionSetListVisit::Stopped { .. }
        | RegionSetListVisit::Cycle { .. } => {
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

const SELECTED_ATOM_MAX_CHARS: usize = 255;

const SELECTED_ATOM_MAX_UTF8_BYTES: usize = SELECTED_ATOM_MAX_CHARS * 4;

enum SelectedAtomNamePush {
    Accepted,
    Invalid,
    Invariant,
}

struct SelectedAtomName {
    bytes: [u8; SELECTED_ATOM_MAX_UTF8_BYTES],
    len: usize,
}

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
        return if matches!(list_visit, RegionSetListVisit::Stopped { .. }) {
            selected_list_to_atom_exception(call, exception)
        } else {
            selected_list_to_atom_exception(call, ExceptionSpec::RustPanic)
        };
    }
    match list_visit {
        RegionSetListVisit::Proper { .. } => {}
        RegionSetListVisit::Improper { .. } => {
            return selected_list_to_atom_exception(call, ExceptionSpec::Badarg);
        }
        RegionSetListVisit::Limit { .. } => {
            let exception = if existing_only {
                ExceptionSpec::Badarg
            } else {
                ExceptionSpec::SystemLimit
            };
            return selected_list_to_atom_exception(call, exception);
        }
        RegionSetListVisit::Stopped { .. } | RegionSetListVisit::Cycle { .. } => {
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

fn selected_integer_text(
    args: BifArgs<'_>,
    radix_argument: Option<usize>,
) -> Result<String, ExceptionSpec> {
    let radix = if let Some(index) = radix_argument {
        match args.with_term_ref(index, |value| value.integer_sign_magnitude()) {
            Ok(Ok(RegionSetIntegerSignMagnitude::Nonnegative(radix @ 2..=36))) => radix as u32,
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
    let mut text = integer.to_str_radix(radix);
    text.make_ascii_uppercase();
    Ok(text)
}

fn selected_integer_text_exception<'call>(
    call: &mut NativeCall<'call>,
    exception: ExceptionSpec,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    call.raise(exception)
        .expect("rejected integer conversion leaves the exception terminal available")
}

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

#[dreamvm_bif_macro::bif(module = "erlang", name = "integer_to_list", arity = 1, cost = 1)]
pub fn bif_integer_to_list_1_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_integer_list(call, args, None)
}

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

#[dreamvm_bif_macro::bif(module = "erlang", name = "integer_to_binary", arity = 1, cost = 1)]
pub fn bif_integer_to_binary_1_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_integer_binary(call, args, None)
}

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
    use std::fmt::Write as _;
    let mut out = String::new();
    out.reserve(24 + decimals);
    if neg {
        out.push('-');
    }
    let _ = write!(out, "{int_part}");
    if decimals > 0 {
        let _ = write!(out, ".{frac_part:0width$}", width = decimals);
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

#[derive(Clone, Copy)]
enum SelectedFloatFormat {
    Legacy,
    Short,
    Fixed(i64),
    Scientific(i64),
}

struct SelectedFloatOptions {
    format: SelectedFloatFormat,
    compact: bool,
}

impl Default for SelectedFloatOptions {
    fn default() -> Self {
        Self {
            format: SelectedFloatFormat::Legacy,
            compact: false,
        }
    }
}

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
    let Some(fields) = value
        .with_tuple(|tuple| {
            if tuple.arity() != 2 {
                return Err(ExceptionSpec::Badarg);
            }
            let tag = tuple
                .with_element(0, |child| child.as_atom())
                .map_err(crate::arith::selected_projection_exception)?
                .map_err(crate::arith::selected_projection_exception)?
                .ok_or(ExceptionSpec::Badarg)?;
            // OTP's `is_small(tp[2])` rejects bignums even when their value fits i64.
            let precision = tuple
                .with_element(1, |child| child.as_small())
                .map_err(crate::arith::selected_projection_exception)?
                .ok_or(ExceptionSpec::Badarg)?;
            Ok((tag, precision))
        })
        .map_err(crate::arith::selected_projection_exception)?
    else {
        return Err(ExceptionSpec::Badarg);
    };
    let (tag, precision) = fields?;
    options.format = match tag.as_str() {
        "decimals" => SelectedFloatFormat::Fixed(precision),
        "scientific" => SelectedFloatFormat::Scientific(precision),
        _ => return Err(ExceptionSpec::Badarg),
    };
    Ok(())
}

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
        return if matches!(visited, RegionSetListVisit::Stopped { .. }) {
            Err(exception)
        } else {
            Err(ExceptionSpec::RustPanic)
        };
    }
    match visited {
        RegionSetListVisit::Proper { .. } => Ok(options),
        RegionSetListVisit::Improper { .. } => Err(ExceptionSpec::Badarg),
        RegionSetListVisit::Limit { .. } => Err(ExceptionSpec::SystemLimit),
        RegionSetListVisit::Stopped { .. } | RegionSetListVisit::Cycle { .. } => {
            Err(ExceptionSpec::RustPanic)
        }
    }
}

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

fn selected_float_scientific_20(args: BifArgs<'_>) -> Result<String, ExceptionSpec> {
    Ok(format_float_scientific(selected_float_value(args)?, 20))
}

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

fn selected_float_with_options_args(args: BifArgs<'_>) -> Result<String, ExceptionSpec> {
    let float = selected_float_value(args)?;
    let options = selected_float_options(args)?;
    selected_float_with_options(float, options)
}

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
            .raise(if matches!(visited, RegionSetListVisit::Stopped { .. }) {
                exception
            } else {
                ExceptionSpec::RustPanic
            })
            .expect("one float call installs one terminal");
    }
    if !matches!(visited, RegionSetListVisit::Proper { .. }) {
        let exception = if matches!(visited, RegionSetListVisit::Improper { .. }) {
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
/// A single-element list containing one whole-byte binary returns that
/// original binary, preserving its identity and referenced backing size.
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
pub fn bif_iolist_to_binary_1_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    if let Some(outcome) =
        try_selected_iolist_fast_path(call, args, IolistTopForm::Iodata, IolistResultForm::Binary)
    {
        return outcome;
    }
    dreamvm_bif_traits::NativeOutcome::YieldingBifStart(start_iolist_to_binary_selected())
}

// ---------------------------------------------------------------------------
// erlang:iolist_to_iovec/1
// ---------------------------------------------------------------------------

/// `erlang:iolist_to_iovec/1` follows OTP's byte-aligned iodata
/// traversal and returns one binary segment for nonempty input.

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

#[dreamvm_bif_macro::bif(module = "erlang", name = "iolist_size", arity = 1, cost = 1)]
pub fn bif_iolist_size_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    if let Some(outcome) =
        try_selected_iolist_fast_path(call, args, IolistTopForm::Iodata, IolistResultForm::Size)
    {
        return outcome;
    }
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

struct BumpReductionsSeed {
    reductions: u32,
}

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

struct BumpReductionsContinuation {
    reductions: u32,
}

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
pub(crate) fn start_list_to_binary_selected() -> YieldingBifStart {
    YieldingBifStart::new(ListToBinarySeed {
        top_form: IolistTopForm::ListOnly,
        result_form: IolistResultForm::Binary,
    })
}

fn start_iolist_to_binary_selected() -> YieldingBifStart {
    YieldingBifStart::new(ListToBinarySeed {
        top_form: IolistTopForm::Iodata,
        result_form: IolistResultForm::Binary,
    })
}

const BOUNDED_IOLIST_MAX_NODES: usize = 64;
const BOUNDED_IOLIST_MAX_BYTES: usize = 16_384;

fn try_selected_iolist_fast_path<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    top_form: IolistTopForm,
    result_form: IolistResultForm,
) -> Option<dreamvm_bif_traits::NativeOutcome<'call>> {
    if !matches!(
        result_form,
        IolistResultForm::Binary | IolistResultForm::Size
    ) {
        return None;
    }
    let top_class = args.with_term_ref(0, |root| root.class()).ok()?.ok()?;
    match top_class {
        LexicalTermClass::Binary { bit_len }
            if top_form == IolistTopForm::Iodata && bit_len.is_multiple_of(8) =>
        {
            match result_form {
                IolistResultForm::Binary => Some(
                    call.return_argument(args, 0)
                        .expect("iolist_to_binary passthrough terminal available"),
                ),
                IolistResultForm::Size => {
                    let small = i64::try_from(bit_len / 8).ok()?;
                    call.return_small(args, small).ok()
                }
                _ => None,
            }
        }
        LexicalTermClass::Nil => match result_form {
            IolistResultForm::Binary => call.return_binary(args, Vec::new()).ok(),
            IolistResultForm::Size => call.return_small(args, 0).ok(),
            _ => None,
        },
        LexicalTermClass::ListCell => {
            // OTP erl_iolist.c::list_to_bitstring_bif returns [Binary]'s
            // original aligned head before sizing or copying its payload.
            if result_form == IolistResultForm::Binary {
                let single = args.with_term_ref(0, |root| {
                    root.with_cons(|head, tail| {
                        if matches!(tail.class(), Ok(LexicalTermClass::Nil))
                            && matches!(head.class(), Ok(LexicalTermClass::Binary { bit_len })
                                if bit_len.is_multiple_of(8))
                        {
                            Some(call.return_term(head))
                        } else {
                            None
                        }
                    })
                });
                match single {
                    Ok(Ok(Some(Some(Ok(outcome))))) => return Some(outcome),
                    Ok(Ok(Some(None))) => {}
                    _ => return None,
                }
            }
            let mut nodes = 0_usize;
            let mut visits = 0_usize;
            let mut bytes_len = 0_usize;
            let mut output = (result_form == IolistResultForm::Binary).then(Vec::new);
            let mut fallback = false;
            let walk_result = args.with_term_ref(0, |root| {
                root.walk_selected(|event| match event {
                    TermRefWalkEvent::Leave { .. } => RegionSetTermWalkControl::Skip,
                    TermRefWalkEvent::Enter { edge, value } => {
                        nodes += 1;
                        if nodes > BOUNDED_IOLIST_MAX_NODES {
                            fallback = true;
                            return RegionSetTermWalkControl::Stop;
                        }
                        match value.class() {
                            Ok(LexicalTermClass::Nil) => {
                                if !matches!(edge, RegionSetTermWalkEdge::ListHead) {
                                    visits += 1;
                                }
                                RegionSetTermWalkControl::Skip
                            }
                            Ok(LexicalTermClass::ListCell) => {
                                visits += 1;
                                RegionSetTermWalkControl::ListCell
                            }
                            Ok(LexicalTermClass::Integer)
                                if matches!(edge, RegionSetTermWalkEdge::ListHead) =>
                            {
                                let Some(byte) = value
                                    .as_small()
                                    .and_then(|number| u8::try_from(number).ok())
                                else {
                                    fallback = true;
                                    return RegionSetTermWalkControl::Stop;
                                };
                                if bytes_len + 1 > BOUNDED_IOLIST_MAX_BYTES {
                                    fallback = true;
                                    return RegionSetTermWalkControl::Stop;
                                }
                                bytes_len += 1;
                                if let Some(buffer) = output.as_mut() {
                                    if buffer.try_reserve(1).is_err() {
                                        fallback = true;
                                        return RegionSetTermWalkControl::Stop;
                                    }
                                    buffer.push(byte);
                                }
                                RegionSetTermWalkControl::Skip
                            }
                            Ok(LexicalTermClass::Binary { bit_len })
                                if bit_len.is_multiple_of(8) =>
                            {
                                if !matches!(edge, RegionSetTermWalkEdge::ListHead) {
                                    visits += 1;
                                }
                                let Ok(len) = usize::try_from(bit_len / 8) else {
                                    fallback = true;
                                    return RegionSetTermWalkControl::Stop;
                                };
                                if bytes_len
                                    .checked_add(len)
                                    .is_none_or(|total| total > BOUNDED_IOLIST_MAX_BYTES)
                                {
                                    fallback = true;
                                    return RegionSetTermWalkControl::Stop;
                                }
                                bytes_len += len;
                                if let Some(buffer) = output.as_mut() {
                                    let copied = value.with_binary_bytes(|source| {
                                        if buffer.try_reserve(source.len()).is_err() {
                                            return Err(());
                                        }
                                        buffer.extend_from_slice(source);
                                        Ok(())
                                    });
                                    if !matches!(copied, Ok(Some(Ok(())))) {
                                        fallback = true;
                                        return RegionSetTermWalkControl::Stop;
                                    }
                                }
                                RegionSetTermWalkControl::Skip
                            }
                            _ => {
                                fallback = true;
                                RegionSetTermWalkControl::Stop
                            }
                        }
                    }
                })
            });
            if fallback || !matches!(walk_result, Ok(Ok(RegionSetTermWalkVisit::Complete { .. }))) {
                return None;
            }
            let outcome = match result_form {
                IolistResultForm::Binary => call
                    .return_binary(args, output.expect("iolist binary output buffer"))
                    .ok()?,
                IolistResultForm::Size => call
                    .return_small(args, i64::try_from(bytes_len).ok()?)
                    .ok()?,
                _ => return None,
            };
            let extra = u32::try_from(visits.saturating_sub(1) / 8).unwrap_or(0);
            if extra > 0 {
                call.charge_extra_reductions(extra);
            }
            Some(outcome)
        }
        _ => None,
    }
}

pub(crate) fn selected_list_to_binary_body<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    if let Some(outcome) = try_selected_iolist_fast_path(
        call,
        args,
        IolistTopForm::ListOnly,
        IolistResultForm::Binary,
    ) {
        return outcome;
    }
    dreamvm_bif_traits::NativeOutcome::YieldingBifStart(start_list_to_binary_selected())
}

#[dreamvm_bif_macro::bif(module = "erlang", name = "list_to_binary", arity = 1, cost = 1)]
pub fn bif_list_to_binary_1_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_list_to_binary_body(call, args)
}

struct ListToBinarySeed {
    top_form: IolistTopForm,
    result_form: IolistResultForm,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum IolistTopForm {
    ListOnly,
    Iodata,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum IolistResultForm {
    Binary,
    Bitstring,
    Iovec,
    Size,
}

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
            pending_size_visits: 0,
            pending_counts: 0,
            bit_size: 0,
            output: Vec::new(),
            output_bits: 0,
        }))
    }
}

const LIST_TO_BINARY_WORK_PER_SLICE: usize = 32_000;

#[derive(Clone, Copy, PartialEq, Eq)]
enum ListToBinaryPhase {
    Size,
    Copy,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum IolistPosition {
    Top,
    Head,
    Tail,
}

#[derive(Clone, Copy)]
struct IolistFrame {
    root: YieldingRootId,
    position: IolistPosition,
    // Length and cursor are bits for Bitstring, bytes for every other form.
    binary: Option<(u64, u64)>,
    // A refused size terminal cannot debit the same final tail twice.
    size_tail_debited: bool,
}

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
    // OTP size yield visits retained until a charged step commits.
    pending_size_visits: u64,
    /// OTP's yield counts since the last reduction was billed: one per list
    /// cell per pass, and one per 32 bytes copied.
    pending_counts: u64,
    // Exact bits for Bitstring.
    bit_size: u64,
    output: Vec<u8>,
    // Significant bits already appended to output for Bitstring.
    output_bits: u64,
}

impl ListToBinaryContinuation {
    /// OTP spends `ERTS_IOLIST_SIZE_YIELDS_COUNT_PER_RED` (8) counts per
    /// reduction in both its size and its copy pass.
    const COUNTS_PER_REDUCTION: u64 = 8;

    fn count_cell(&mut self) {
        self.count_cells(1);
    }

    fn count_cells(&mut self, cells: usize) {
        self.pending_counts = self
            .pending_counts
            .saturating_add(u64::try_from(cells).unwrap_or(u64::MAX));
    }

    fn count_bytes(&mut self, bytes: usize) {
        // OTP's copy loop spends one count per 32 bytes.
        self.pending_counts = self
            .pending_counts
            .saturating_add(u64::try_from(bytes / 32).unwrap_or(u64::MAX));
    }

    fn billed_reductions(&mut self) -> u32 {
        let reductions = self.pending_counts / Self::COUNTS_PER_REDUCTION;
        self.pending_counts %= Self::COUNTS_PER_REDUCTION;
        u32::try_from(reductions).unwrap_or(u32::MAX)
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

    fn charged_reductions(&mut self, work: usize) -> u32 {
        let _ = work;
        if self.result_form != IolistResultForm::Size {
            return self.billed_reductions();
        }
        let visits = std::mem::take(&mut self.pending_size_visits);
        u32::try_from(visits.max(1).div_ceil(8)).expect("checked size visit debit")
    }

    fn next_size_visit(&self) -> Option<u64> {
        self.next_size_visits(1)
    }

    fn next_size_visits(&self, count: usize) -> Option<u64> {
        u64::try_from(count)
            .ok()
            .and_then(|count| self.pending_size_visits.checked_add(count))
            .filter(|visits| visits.div_ceil(8) <= u64::from(u32::MAX))
    }

    fn badarg(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
        work: usize,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        context.raise_badarg()?;
        Ok(YieldingBifStep::Complete {
            reductions: self.charged_reductions(work),
        })
    }

    fn system_limit(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
        work: usize,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        context.raise_system_limit()?;
        Ok(YieldingBifStep::Complete {
            reductions: self.charged_reductions(work),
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
            size_tail_debited: false,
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
                let value = builder.unsigned_integer(size as u64)?;
                builder.select_result(value)
            })?;
            return Ok(YieldingBifStep::Complete {
                reductions: self.charged_reductions(work.max(1)),
            });
        }
        let bytes = std::mem::take(&mut self.output);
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
                reductions: self.charged_reductions(work),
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
            reductions: self.charged_reductions(work),
        })
    }
}

impl ListToBinaryContinuation {
    fn resume_inner(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        let mut work = 0usize;
        if self.top_cursor.is_none() {
            if self.top_form == IolistTopForm::Iodata && context.binary_len(self.source)?.is_some()
            {
                if self.result_form == IolistResultForm::Binary {
                    // OTP returns an already whole-byte bitstring directly.
                    // Publication refusal leaves the retained source for retry.
                    context.return_root(self.source)?;
                    return Ok(YieldingBifStep::Complete {
                        reductions: self.charged_reductions(1),
                    });
                }
                self.top_is_binary = true;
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
                    && let Some(binary) = self.singleton_binary
                {
                    // OTP returns the exact head for [Binary], preserving
                    // the subbinary's backing and sharing identity.
                    context.return_root(binary)?;
                    return Ok(YieldingBifStep::Complete {
                        reductions: self.charged_reductions(work),
                    });
                }
                if self.phase == ListToBinaryPhase::Size
                    && let Some(binary) = self.singleton_binary
                {
                    context.release_root(binary)?;
                    self.singleton_binary = None;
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
                    reductions: self.charged_reductions(work),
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
                self.count_bytes(take);
                continue;
            }

            if frame.position != IolistPosition::Top {
                if self.result_form == IolistResultForm::Bitstring {
                    if let Some(len) = context.etf_bitstring_len(frame.root)? {
                        if self.phase == ListToBinaryPhase::Size {
                            let Some(size) = self.bit_size.checked_add(len) else {
                                return self.system_limit(context, work);
                            };
                            if !dreamvm_term::resident_binary_bit_extent_supported(size) {
                                return self.system_limit(context, work);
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
                    if self.result_form == IolistResultForm::Size
                        && !frame.size_tail_debited
                        && (frame.position != IolistPosition::Head
                            || (self.top_is_binary && Some(frame.root) == self.top_cursor))
                    {
                        let Some(visits) = self.next_size_visit() else {
                            return self.system_limit(context, work);
                        };
                        self.pending_size_visits = visits;
                        self.stack[index].size_tail_debited = true;
                    }
                    if self.phase == ListToBinaryPhase::Size {
                        let Some(size) = self.size.checked_add(len) else {
                            return self.system_limit(context, work);
                        };
                        if self.result_form != IolistResultForm::Size {
                            let Some(bits) = size.checked_mul(8) else {
                                return self.system_limit(context, work);
                            };
                            let Ok(bits) = u64::try_from(bits) else {
                                return self.system_limit(context, work);
                            };
                            if !dreamvm_term::resident_binary_bit_extent_supported(bits) {
                                return self.system_limit(context, work);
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
                if frame.position == IolistPosition::Head
                    && let Some(byte) = context.small_integer(frame.root)?
                {
                    if !(0..=255).contains(&byte) {
                        return self.badarg(context, work);
                    }
                    if self.phase == ListToBinaryPhase::Size {
                        if self.result_form == IolistResultForm::Bitstring {
                            let Some(size) = self.bit_size.checked_add(8) else {
                                return self.system_limit(context, work);
                            };
                            if !dreamvm_term::resident_binary_bit_extent_supported(size) {
                                return self.system_limit(context, work);
                            }
                            self.bit_size = size;
                        } else {
                            let Some(size) = self.size.checked_add(1) else {
                                return self.system_limit(context, work);
                            };
                            if self.result_form != IolistResultForm::Size {
                                let Some(bits) = size.checked_mul(8) else {
                                    return self.system_limit(context, work);
                                };
                                let Ok(bits) = u64::try_from(bits) else {
                                    return self.system_limit(context, work);
                                };
                                if !dreamvm_term::resident_binary_bit_extent_supported(bits) {
                                    return self.system_limit(context, work);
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

            // Reserve the child frame before the destructive list pop. The
            // destination's pop is itself method-atomic on every refusal.
            self.stack
                .try_reserve(1)
                .map_err(|_| YieldingResumeFailure::Allocation)?;
            if frame.position != IolistPosition::Head
                && self.result_form != IolistResultForm::Bitstring
            {
                let mut staged = [0_u8; 4_096];
                let mut drain_cap =
                    ((LIST_TO_BINARY_WORK_PER_SLICE - work).div_ceil(4)).min(staged.len());
                if self.result_form == IolistResultForm::Size && !frame.size_tail_debited {
                    let remaining_visits =
                        (u64::from(u32::MAX) * 8).saturating_sub(self.pending_size_visits);
                    drain_cap =
                        drain_cap.min(usize::try_from(remaining_visits).unwrap_or(usize::MAX));
                }
                if drain_cap > 0 {
                    let drained =
                        context.drain_byte_list_prefix(frame.root, &mut staged[..drain_cap])?;
                    if drained > 0 {
                        if self.first_head == Some(frame.root) {
                            self.first_head = None;
                        }
                        self.stack[index].position = IolistPosition::Tail;
                        if self.result_form == IolistResultForm::Size && !frame.size_tail_debited {
                            let Some(visits) = self.next_size_visits(drained) else {
                                return self.system_limit(context, work);
                            };
                            self.pending_size_visits = visits;
                        }
                        if self.phase == ListToBinaryPhase::Size {
                            if Some(frame.root) == self.top_cursor {
                                self.top_cells = self
                                    .top_cells
                                    .saturating_add(u8::try_from(drained.min(2)).unwrap_or(2));
                            }
                            let Some(size) = self.size.checked_add(drained) else {
                                return self.system_limit(context, work);
                            };
                            if self.result_form != IolistResultForm::Size {
                                let Some(bits) = size.checked_mul(8) else {
                                    return self.system_limit(context, work);
                                };
                                let Ok(bits) = u64::try_from(bits) else {
                                    return self.system_limit(context, work);
                                };
                                if !dreamvm_term::resident_binary_bit_extent_supported(bits) {
                                    return self.system_limit(context, work);
                                }
                            }
                            self.size = size;
                            if self.result_form != IolistResultForm::Size {
                                self.count_cells(drained);
                            }
                        } else {
                            self.output
                                .try_reserve(drained)
                                .map_err(|_| YieldingResumeFailure::Allocation)?;
                            self.output.extend_from_slice(&staged[..drained]);
                            self.count_bytes(drained);
                            self.count_cells(drained);
                        }
                        work += drained * 4;
                        continue;
                    }
                }
            }
            if self.first_head == Some(frame.root) {
                self.first_head = None;
            }
            let next_visit =
                if self.result_form == IolistResultForm::Size && !frame.size_tail_debited {
                    let Some(visits) = self.next_size_visit() else {
                        return self.system_limit(context, work);
                    };
                    Some(visits)
                } else {
                    None
                };
            let cell = context.pop_list_root(frame.root)?;
            if (frame.position != IolistPosition::Head
                || matches!(cell, YieldingListCell::Cons { .. }))
                && let Some(visits) = next_visit
            {
                self.pending_size_visits = visits;
                self.stack[index].size_tail_debited =
                    !matches!(cell, YieldingListCell::Cons { .. });
            }
            match cell {
                YieldingListCell::Nil => {
                    context.release_root(frame.root)?;
                    self.stack.pop();
                }
                YieldingListCell::Improper => return self.badarg(context, work),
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
                        size_tail_debited: false,
                    });
                }
            }
            work += 4;
            self.count_cell();
        }
    }
}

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

struct BitstringToListSeed;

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

const BITSTRING_TO_LIST_BYTES_PER_SLICE: usize = 4096;

struct BitstringToListContinuation {
    source: YieldingRootId,
    acc: YieldingRootId,
    bit_len: Option<u64>,
    remaining_bytes: u64,
    tail_installed: bool,
}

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
        if let Ok(window_start) = usize::try_from(start) {
            let acc = self.acc;
            if context.replace_root_from_binary_window(
                self.source,
                window_start,
                take,
                acc,
                &[acc],
                |bytes, builder, roots| {
                    let retained = roots.get(0).expect(
                        "the accumulator root is declared to replace_root_from_binary_window",
                    );
                    let mut list = builder.existing(retained)?;
                    for &byte in bytes.iter().rev() {
                        let value = builder.small(i64::from(byte))?;
                        list = builder.cons(value, list)?;
                    }
                    builder.select_result(list)
                },
            )? {
                self.remaining_bytes = start;
                let reductions = BinaryToListContinuation::reductions_for(take);
                if start == 0 {
                    context.return_root(self.acc)?;
                    return Ok(YieldingBifStep::Complete { reductions });
                }
                return Ok(YieldingBifStep::Yielded { reductions });
            }
        }
        // A declined window is projected in small-integer-friendly chunks.
        let mut bytes = Vec::new();
        bytes
            .try_reserve_exact(take)
            .map_err(|_| YieldingResumeFailure::Allocation)?;
        // Seven unsigned bytes fit the resident small-integer projection path.
        let mut byte_offset = 0_usize;
        while byte_offset < take {
            let byte_count = (take - byte_offset).min(7);
            let bit_offset = start
                .checked_add(
                    u64::try_from(byte_offset)
                        .map_err(|_| YieldingResumeFailure::BackendInvariant)?,
                )
                .and_then(|offset| offset.checked_mul(8))
                .ok_or(YieldingResumeFailure::BackendInvariant)?;
            let width = u8::try_from(byte_count * 8)
                .map_err(|_| YieldingResumeFailure::BackendInvariant)?;
            let Some(bits) = context.etf_bitstring_chunk(self.source, bit_offset, width)? else {
                return Err(YieldingResumeFailure::Projection);
            };
            let encoded = bits.to_be_bytes();
            bytes.extend_from_slice(&encoded[8 - byte_count..]);
            byte_offset += byte_count;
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

fn start_binary_to_list() -> YieldingBifStart {
    YieldingBifStart::new(BinaryToListSeed {
        floor: 0,
        remaining: None,
    })
}

fn start_binary_to_list_range(floor: usize, stop: usize) -> YieldingBifStart {
    YieldingBifStart::new(BinaryToListSeed {
        floor,
        remaining: Some(stop),
    })
}

struct BinaryToListSeed {
    floor: usize,
    remaining: Option<usize>,
}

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

struct BinaryToListContinuation {
    binary: YieldingRootId,
    acc: YieldingRootId,
    floor: usize,
    remaining: Option<usize>,
}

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

#[cfg(test)]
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
            RegionSetIntegerSignMagnitude::Nonnegative(start),
            RegionSetIntegerSignMagnitude::Nonnegative(stop),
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
/// without inspecting its result, then returns `true`. Printing and the host
/// write add no public reductions beyond the ordinary call entry.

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

#[derive(Clone, Copy)]
enum DisplayStringDevice {
    Stdout,
    Stderr,
    Stdin,
}

struct DisplayStringSeed {
    device: DisplayStringDevice,
    runtime: Option<tokio::runtime::Handle>,
}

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
                let total_bytes = usize::try_from(length / 8).expect("binary length fits usize");
                let byte_offset = usize::try_from(self.offset / 8).expect("offset fits usize");
                let remaining = total_bytes - byte_offset;
                let take = remaining.min((4096u32.saturating_sub(*work) as usize).max(1));
                self.bytes
                    .try_reserve(take)
                    .map_err(|_| YieldingResumeFailure::Allocation)?;
                let visited =
                    context.with_binary_window(self.arguments[1], byte_offset, take, |window| {
                        self.bytes.extend_from_slice(window);
                    })?;
                if visited.is_some() {
                    self.offset += (take as u64) * 8;
                    *work += take as u32;
                } else {
                    let width =
                        u8::try_from((length - self.offset).min(64)).expect("bounded binary chunk");
                    let byte_count = usize::from(width / 8);
                    let bits = context
                        .etf_bitstring_chunk(self.arguments[1], self.offset, width)?
                        .ok_or(YieldingResumeFailure::Projection)?;
                    self.bytes
                        .extend_from_slice(&bits.to_be_bytes()[8 - byte_count..]);
                    self.offset += u64::from(width);
                    *work += u32::from(width / 8);
                }
                if self.offset == length {
                    self.validated = true;
                    break;
                }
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

struct DisplayStringOutput {
    device: DisplayStringDevice,
    terminal: Option<std::fs::File>,
    open_error: Option<io::Error>,
    bytes: Vec<u8>,
}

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

struct DisplayStringResumeRecipe {
    completion: dreamvm_error::DisplayStringCompletion,
}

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
    let bytes =
        match dreamvm_alloc::with_current_category(dreamvm_alloc::AllocationCategory::Code, || {
            args.with_term_ref(1, |value| value.copy_aligned_bitstring_bytes())
        }) {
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
    let parsed =
        match dreamvm_alloc::with_current_category(dreamvm_alloc::AllocationCategory::Code, || {
            dreamvm_loader::parse_beam(&bytes)
        }) {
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
pub fn bif_os_env_0_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    // Release the environment lock before building the result. Each pair in
    // the snapshot remains stable if another process updates the store.
    let pairs = crate::vm_registries::with_current_or_fallback(|vm| vm.environment.snapshot());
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

/// Decode one nested proper character list without constructing an owning term.
/// Names reject `=` while values permit it; both reject NUL and invalid
/// Unicode scalars, matching OTP's native environment conversion.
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
                return RegionSetTermWalkControl::Skip;
            };
            if value.is_nil() {
                return RegionSetTermWalkControl::Skip;
            }
            if let Some(codepoint) = value.as_small() {
                if !matches!(edge, RegionSetTermWalkEdge::ListHead) {
                    rejected = Some(ExceptionSpec::Badarg);
                    return RegionSetTermWalkControl::Stop;
                }
                let character = u32::try_from(codepoint).ok().and_then(char::from_u32);
                let Some(character) = character else {
                    rejected = Some(ExceptionSpec::Badarg);
                    return RegionSetTermWalkControl::Stop;
                };
                if character == '\0' || (reject_eq && character == '=') {
                    rejected = Some(ExceptionSpec::Badarg);
                    return RegionSetTermWalkControl::Stop;
                }
                if text.try_reserve(character.len_utf8()).is_err() {
                    rejected = Some(ExceptionSpec::SystemLimit);
                    return RegionSetTermWalkControl::Stop;
                }
                text.push(character);
                return RegionSetTermWalkControl::Skip;
            }
            match value.class() {
                Ok(LexicalTermClass::ListCell) => RegionSetTermWalkControl::ListCell,
                Ok(_) => {
                    rejected = Some(ExceptionSpec::Badarg);
                    RegionSetTermWalkControl::Stop
                }
                Err(RegionSetTermProjectionRejection::Allocation) => {
                    rejected = Some(ExceptionSpec::SystemLimit);
                    RegionSetTermWalkControl::Stop
                }
                Err(_) => {
                    rejected = Some(ExceptionSpec::RustPanic);
                    RegionSetTermWalkControl::Stop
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
    if !matches!(visited, RegionSetTermWalkVisit::Complete { .. }) {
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

#[dreamvm_bif_macro::bif(module = "os", name = "getenv", arity = 1, cost = 1)]
pub fn bif_os_getenv_1_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let name = match selected_env_string_arg(args, 0, true) {
        Ok(name) => name,
        Err(exception) => return selected_os_getenv_exception(call, exception),
    };

    let Some(value) = crate::vm_registries::with_current_or_fallback(|vm| {
        vm.environment.get(std::ffi::OsStr::new(&name))
    }) else {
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
            crate::vm_registries::with_current_or_fallback(|vm| vm.environment.put(key, value));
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
            crate::vm_registries::with_current_or_fallback(|vm| {
                vm.environment.unset(std::ffi::OsStr::new(&key));
            });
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

/// `os:timestamp/0` returns wall-clock time as `{MegaSecs, Secs, MicroSecs}`.
///
/// OTP registers this emulator BIF in `bif.tab`. Its `erl_bif_os.c`
/// `os_timestamp_0` body reads the clock and allocates the tuple without a
/// fixed reduction bump. The original call entry and allocation or GC work
/// retain their own accounting.
#[dreamvm_bif_macro::bif(module = "os", name = "timestamp", arity = 0, cost = 0)]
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
                vm.os_signal_watchers.set_handler(
                    &vm.os_signal_inbox,
                    signal.as_str(),
                    handler.as_str(),
                );
            }
            #[cfg(not(unix))]
            let _ = (signal, handler);
            outcome
        }
        Err(error) => selected_os_getenv_install_failure(call, error),
    }
}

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
fn watchable_signal(name: &str) -> Option<(i32, tokio::signal::unix::SignalKind)> {
    use signal_hook::consts::signal as sig;
    use tokio::signal::unix::SignalKind;
    let raw = match name {
        "sighup" => sig::SIGHUP,
        "sigquit" => sig::SIGQUIT,
        "sigabrt" => sig::SIGABRT,
        "sigalrm" => sig::SIGALRM,
        "sigterm" => sig::SIGTERM,
        "sigusr1" => sig::SIGUSR1,
        "sigusr2" => sig::SIGUSR2,
        "sigchld" => sig::SIGCHLD,
        "sigtstp" => sig::SIGTSTP,
        "sigcont" => sig::SIGCONT,
        "sigwinch" => sig::SIGWINCH,
        #[cfg(any(
            target_os = "macos",
            target_os = "ios",
            target_os = "freebsd",
            target_os = "openbsd",
            target_os = "netbsd",
            target_os = "dragonfly"
        ))]
        "siginfo" => sig::SIGINFO,
        _ => return None,
    };
    Some((raw, SignalKind::from_raw(raw)))
}

#[cfg(unix)]
struct HostSignalDefaultSlot {
    armed_vms: usize,
    emulate_default: Arc<std::sync::atomic::AtomicBool>,
    registered: bool,
}

#[cfg(unix)]
fn host_signal_default_slots()
-> &'static std::sync::Mutex<std::collections::HashMap<i32, HostSignalDefaultSlot>> {
    static SLOTS: std::sync::OnceLock<
        std::sync::Mutex<std::collections::HashMap<i32, HostSignalDefaultSlot>>,
    > = std::sync::OnceLock::new();
    SLOTS.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()))
}

#[cfg(unix)]
pub(crate) struct OsSignalWatchers {
    // Tokio's signal registry broadcasts each recorded event to every listener
    // registered for that signal (`tokio/src/signal/registry.rs`). Keeping one
    // stream per VM therefore gives host-level source, VM-level ownership.
    tasks: std::sync::Mutex<std::collections::HashMap<String, tokio::task::JoinHandle<()>>>,
    armed: std::sync::Mutex<std::collections::HashSet<String>>,
}

#[cfg(unix)]
impl OsSignalWatchers {
    pub(crate) fn new() -> Self {
        Self {
            tasks: std::sync::Mutex::new(std::collections::HashMap::new()),
            armed: std::sync::Mutex::new(std::collections::HashSet::new()),
        }
    }

    /// Apply `os:set_signal(Signal, Handler)` to this VM.
    ///
    /// `handle` forwards the signal to `erl_signal_server`. `ignore` arms the
    /// same watcher with server delivery off, so the process owns the signal
    /// and drops it instead of letting the default action kill or stop the VM
    /// (OTP installs `SIG_IGN`). `default` stops forwarding and restores the
    /// signal's OS default action when all VMs have disarmed it.
    fn set_handler(
        &self,
        inbox: &Arc<dreamvm_resources::os_signal_inbox::OsSignalInbox>,
        signal_name: &str,
        handler: &str,
    ) {
        inbox.set_server_delivery(signal_name, handler == "handle");
        match handler {
            "handle" | "ignore" => self.arm(signal_name, Arc::clone(inbox)),
            "default" if !inbox.has_native_subscribers(signal_name) => {
                self.restore_default(signal_name);
            }
            _ => {}
        }
    }

    fn restore_default(&self, sig_name: &str) {
        if let Some(task) = self
            .tasks
            .lock()
            .expect("VM signal watcher map poisoned")
            .remove(sig_name)
        {
            task.abort();
        }
        let was_armed = self
            .armed
            .lock()
            .expect("VM signal watcher armed set poisoned")
            .remove(sig_name);
        if was_armed && let Some((raw_sig, _)) = watchable_signal(sig_name) {
            let mut slots = host_signal_default_slots()
                .lock()
                .expect("host signal default slots poisoned");
            if let Some(slot) = slots.get_mut(&raw_sig) {
                slot.armed_vms = slot.armed_vms.saturating_sub(1);
                if slot.armed_vms == 0 {
                    if !slot.registered {
                        let _ = signal_hook::flag::register_conditional_default(
                            raw_sig,
                            Arc::clone(&slot.emulate_default),
                        );
                        slot.registered = true;
                    }
                    slot.emulate_default
                        .store(true, std::sync::atomic::Ordering::SeqCst);
                }
            }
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
        let armed = self
            .armed
            .get_mut()
            .expect("VM signal watcher armed set poisoned");
        if !armed.is_empty() {
            let mut slots = host_signal_default_slots()
                .lock()
                .expect("host signal default slots poisoned");
            for sig_name in armed.drain() {
                if let Some((raw_sig, _)) = watchable_signal(&sig_name)
                    && let Some(slot) = slots.get_mut(&raw_sig)
                {
                    slot.armed_vms = slot.armed_vms.saturating_sub(1);
                }
            }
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
        use tokio::signal::unix::signal;

        // `os:set_signal/2` can run through a synchronous embedded driver as
        // well as through the scheduler wrapper. Guard the primitive that calls
        // `signal` and `spawn` so neither entry path can panic without a runtime.
        if tokio::runtime::Handle::try_current().is_err() {
            return;
        }

        let Some((raw_sig, kind)) = watchable_signal(sig_name) else {
            return;
        };

        let mut tasks = self.tasks.lock().expect("VM signal watcher map poisoned");
        if tasks.get(sig_name).is_some_and(|task| !task.is_finished()) {
            return;
        }
        let Ok(mut signal_stream) = signal(kind) else {
            return;
        };
        {
            let mut armed = self
                .armed
                .lock()
                .expect("VM signal watcher armed set poisoned");
            if armed.insert(sig_name.to_owned()) {
                let mut slots = host_signal_default_slots()
                    .lock()
                    .expect("host signal default slots poisoned");
                let slot = slots
                    .entry(raw_sig)
                    .or_insert_with(|| HostSignalDefaultSlot {
                        armed_vms: 0,
                        emulate_default: Arc::new(std::sync::atomic::AtomicBool::new(false)),
                        registered: false,
                    });
                slot.armed_vms += 1;
                slot.emulate_default
                    .store(false, std::sync::atomic::Ordering::SeqCst);
            }
        }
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

    fn raise(signal: &str) {
        let status = std::process::Command::new("kill")
            .args([signal, &std::process::id().to_string()])
            .status()
            .expect("run kill");
        assert!(status.success());
    }

    fn raise_sigwinch() {
        raise("-WINCH");
    }

    /// Signal tests share one process, so they take turns.
    fn serialized() -> std::sync::MutexGuard<'static, ()> {
        static SERIAL: OnceLock<std::sync::Mutex<()>> = OnceLock::new();
        SERIAL
            .get_or_init(|| std::sync::Mutex::new(()))
            .lock()
            .expect("signal test lock")
    }

    fn drive(runtime: &tokio::runtime::Runtime) {
        runtime.block_on(async { tokio::time::sleep(Duration::from_millis(50)).await });
    }

    #[test]
    fn dropping_one_vm_runtime_leaves_the_other_signal_stream_live() {
        let _serial = serialized();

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
        assert!(inbox_a.has_pending());
        inbox_a.claim_front(None).unwrap().unwrap().commit();
        assert!(inbox_b.has_pending());
        inbox_b.claim_front(None).unwrap().unwrap().commit();

        drop(watchers_a);
        drop(runtime_a);
        raise_sigwinch();
        drive(&runtime_b);
        assert!(inbox_b.has_pending());
        inbox_b.claim_front(None).unwrap().unwrap().commit();
    }

    /// SIGUSR2 terminates the process unless something handles it, so merely
    /// surviving `kill -USR2` proves `ignore` took ownership of the signal.
    #[test]
    fn ignore_takes_ownership_of_the_signal_instead_of_leaving_its_default_action() {
        let _serial = serialized();

        let runtime = runtime();
        let watchers = OsSignalWatchers::new();
        let inbox = Arc::new(dreamvm_resources::os_signal_inbox::OsSignalInbox::new(
            dreamvm_term::VmIdentityDomain::new(),
        ));
        {
            let _entered = runtime.enter();
            watchers.set_handler(&inbox, "sigusr2", "ignore");
        }

        raise("-USR2");
        drive(&runtime);

        assert!(!inbox.has_native_subscribers("sigusr2"));
        assert!(inbox.has_pending(), "the watcher observed and queued it");
        let claim = inbox.claim_front(None).unwrap().unwrap();
        assert!(claim.current().is_none(), "ignored: nobody receives it");
        claim.commit();
    }

    #[test]
    fn set_signal_default_restores_process_termination() {
        use std::io::{BufRead, Write};
        use std::os::unix::process::ExitStatusExt;

        if std::env::var("DREAMVM_TEST_SIGNAL_CHILD").as_deref() == Ok("default_usr1") {
            let runtime = runtime();
            let watchers = OsSignalWatchers::new();
            let inbox = Arc::new(dreamvm_resources::os_signal_inbox::OsSignalInbox::new(
                dreamvm_term::VmIdentityDomain::new(),
            ));
            {
                let _entered = runtime.enter();
                watchers.set_handler(&inbox, "sigusr1", "handle");
            }
            watchers.set_handler(&inbox, "sigusr1", "default");

            std::io::stdout()
                .write_all(b"READY\n")
                .expect("write READY");
            std::io::stdout().flush().expect("flush READY");

            std::thread::sleep(Duration::from_secs(10));
            panic!("child1 survived SIGUSR1 after restoring default action");
        }

        if std::env::var("DREAMVM_TEST_SIGNAL_CHILD").as_deref() == Ok("rearm_usr1") {
            let runtime = runtime();
            let watchers = OsSignalWatchers::new();
            let inbox = Arc::new(dreamvm_resources::os_signal_inbox::OsSignalInbox::new(
                dreamvm_term::VmIdentityDomain::new(),
            ));
            {
                let _entered = runtime.enter();
                watchers.set_handler(&inbox, "sigusr1", "handle");
            }
            watchers.set_handler(&inbox, "sigusr1", "default");
            {
                let _entered = runtime.enter();
                watchers.set_handler(&inbox, "sigusr1", "handle");
            }

            std::io::stdout()
                .write_all(b"READY\n")
                .expect("write READY");
            std::io::stdout().flush().expect("flush READY");

            let start = std::time::Instant::now();
            while start.elapsed() < Duration::from_secs(5) {
                drive(&runtime);
                if inbox.has_pending() {
                    return;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            panic!("timed out waiting for rearmed sigusr1");
        }

        let _serial = serialized();

        let mut child1 = std::process::Command::new(std::env::current_exe().expect("current exe"))
            .arg("--exact")
            .arg("stdlib::os_signal_watcher_tests::set_signal_default_restores_process_termination")
            .arg("--nocapture")
            .env("DREAMVM_TEST_SIGNAL_CHILD", "default_usr1")
            .stdout(std::process::Stdio::piped())
            .spawn()
            .expect("spawn child1");

        let stdout1 = child1.stdout.take().expect("child1 stdout");
        let mut reader1 = std::io::BufReader::new(stdout1);
        assert!(
            (&mut reader1)
                .lines()
                .any(|line| line.expect("read line1").trim() == "READY"),
            "child1 did not report READY"
        );

        let _ = std::process::Command::new("kill")
            .args(["-USR1", &child1.id().to_string()])
            .status();

        let status1 = child1.wait().expect("wait child1");
        assert_eq!(status1.signal(), Some(signal_hook::consts::signal::SIGUSR1));

        let mut child2 = std::process::Command::new(std::env::current_exe().expect("current exe"))
            .arg("--exact")
            .arg("stdlib::os_signal_watcher_tests::set_signal_default_restores_process_termination")
            .arg("--nocapture")
            .env("DREAMVM_TEST_SIGNAL_CHILD", "rearm_usr1")
            .stdout(std::process::Stdio::piped())
            .spawn()
            .expect("spawn child2");

        let stdout2 = child2.stdout.take().expect("child2 stdout");
        let mut reader2 = std::io::BufReader::new(stdout2);
        assert!(
            (&mut reader2)
                .lines()
                .any(|line| line.expect("read line2").trim() == "READY"),
            "child2 did not report READY"
        );

        let _ = std::process::Command::new("kill")
            .args(["-USR1", &child2.id().to_string()])
            .status();

        let status2 = child2.wait().expect("wait child2");
        assert!(
            status2.success(),
            "expected rearmed child2 to exit 0, got {status2:?}"
        );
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

#[dreamvm_bif_macro::bif(module = "erlang", name = "binary_part", arity = 3, cost = 1)]
pub fn bif_binary_part_3_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_binary_part_3_body(call, args)
}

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

#[dreamvm_bif_macro::bif(module = "erlang", name = "binary_part", arity = 2, cost = 1)]
pub fn bif_binary_part_2_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_binary_part_2_body(call, args)
}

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

fn selected_binary_part_tuple_integer(
    args: BifArgs<'_>,
    index: usize,
) -> Result<RegionSetIntegerSignMagnitude, ExceptionSpec> {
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

fn selected_binary_part_range(
    subject_bit_len: u64,
    mut byte_start: u64,
    length: RegionSetIntegerSignMagnitude,
) -> Option<(u64, u64)> {
    let (byte_len, negative) = match length {
        RegionSetIntegerSignMagnitude::Nonnegative(value) if value <= i64::MAX as u64 => {
            (value, false)
        }
        RegionSetIntegerSignMagnitude::Negative(value) if value <= i64::MAX as u64 => (value, true),
        RegionSetIntegerSignMagnitude::Nonnegative(_)
        | RegionSetIntegerSignMagnitude::Negative(_)
        | RegionSetIntegerSignMagnitude::PositiveOverflow
        | RegionSetIntegerSignMagnitude::NegativeOverflow
        | RegionSetIntegerSignMagnitude::Float
        | RegionSetIntegerSignMagnitude::NotInteger => return None,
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

fn selected_binary_part_start(start: RegionSetIntegerSignMagnitude) -> Option<u64> {
    match start {
        RegionSetIntegerSignMagnitude::Nonnegative(value) => Some(value),
        RegionSetIntegerSignMagnitude::Negative(_)
        | RegionSetIntegerSignMagnitude::PositiveOverflow
        | RegionSetIntegerSignMagnitude::NegativeOverflow
        | RegionSetIntegerSignMagnitude::Float
        | RegionSetIntegerSignMagnitude::NotInteger => None,
    }
}

fn selected_binary_part_return<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    byte_start: u64,
    byte_len: u64,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let terminal = args.with_term_ref(0, |subject| {
        match subject.prepare_binary_part_range(byte_start, byte_len) {
            Ok(Some(range)) => match call.return_built(args, &[0], move |builder| {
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
                match call.return_built(args, &[0], move |builder| {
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

fn selected_binary_to_atom<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    process: &mut ProcessBifContext<'_>,
    existing_only: bool,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let latin1 = match args.with_term_ref(1, |value| value.as_atom()) {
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
    let atom = match args.with_term_ref(0, |value| {
        value.with_binary_window(0, length, |bytes| {
            let mut latin1_name = SelectedAtomName::new();
            let name = if latin1 {
                if length > SELECTED_ATOM_MAX_CHARS {
                    return Err(if existing_only {
                        ExceptionSpec::Badarg
                    } else {
                        ExceptionSpec::SystemLimit
                    });
                }
                for byte in bytes {
                    if !matches!(
                        latin1_name.push_small(Some(i64::from(*byte))),
                        SelectedAtomNamePush::Accepted
                    ) {
                        return Err(ExceptionSpec::RustPanic);
                    }
                }
                match latin1_name.as_str() {
                    Ok(name) => name,
                    Err(_) => return Err(ExceptionSpec::RustPanic),
                }
            } else {
                let name = match std::str::from_utf8(bytes) {
                    Ok(name) => name,
                    Err(_) => return Err(ExceptionSpec::Badarg),
                };
                if name.chars().count() > SELECTED_ATOM_MAX_CHARS {
                    return Err(if existing_only {
                        ExceptionSpec::Badarg
                    } else {
                        ExceptionSpec::SystemLimit
                    });
                }
                name
            };
            if existing_only {
                process
                    .existing_atom_name(name)
                    .ok_or(ExceptionSpec::Badarg)
            } else {
                process
                    .intern_atom_name(name)
                    .map_err(|SelectedAtomInternRejection::SystemLimit| ExceptionSpec::SystemLimit)
            }
        })
    }) {
        Ok(Ok(Some(Ok(atom)))) => atom,
        Ok(Ok(Some(Err(exception)))) => {
            return selected_atom_conversion_exception(call, exception);
        }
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
    };
    match call.return_atom(args, atom) {
        Ok(outcome) => outcome,
        Err(failure) => selected_list_to_atom_install_failure(call, failure),
    }
}

/// Create an atom from a UTF-8 or Latin-1 resident binary after bounded
/// decoding. The process capability admits the canonical name only after
/// validation completes.

#[dreamvm_bif_macro::bif(
    module = "erlang",
    name = "binary_to_atom",
    arity = 2,
    cost = 0,
    wants_process = true
)]
pub fn bif_binary_to_atom_2_selected<'call>(
    _caller: &dreamvm_term::Pid,
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    process: &mut ProcessBifContext<'_>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_binary_to_atom(call, args, process, false)
}

/// Resolve a UTF-8 or Latin-1 binary against the process's canonical atom
/// table without inserting a new name.

#[dreamvm_bif_macro::bif(
    module = "erlang",
    name = "binary_to_existing_atom",
    arity = 2,
    cost = 0,
    wants_process = true
)]
pub fn bif_binary_to_existing_atom_2_selected<'call>(
    _caller: &dreamvm_term::Pid,
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    process: &mut ProcessBifContext<'_>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_binary_to_atom(call, args, process, true)
}

/// `erlang:atom_to_binary(Atom, Encoding) -> binary()`.
/// Selected `erlang:atom_to_binary/2` preserves OTP's atom-first validation
/// and supports `utf8`, `unicode`, and `latin1`. The canonical atom's name is
/// copied into a source-free byte buffer before destination installation.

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
const OTP_DIGITS_PER_SMALL: [u8; 35] = [
    59, 37, 29, 25, 22, 21, 19, 18, 17, 17, 16, 15, 15, 15, 14, 14, 14, 13, 13, 13, 13, 13, 12, 12,
    12, 12, 12, 12, 12, 11, 11, 11, 11, 11, 11,
];

struct SelectedInternalListToIntegerSeed;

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

#[derive(Clone, Copy)]
enum InternalIntegerPhase {
    Initial,
    LeadingZeros,
    Digits,
}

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

struct SelectedStringListToFloatSeed;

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

#[derive(Clone, Copy)]
enum StringFloatPhase {
    Sign,
    Integer,
    Fraction,
    ExponentSign,
    ExponentFirstDigit,
    ExponentDigits,
}

#[derive(Clone, Copy)]
enum StringFloatResult {
    Error(&'static str),
    Number(f64, YieldingRootId),
}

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

#[dreamvm_bif_macro::bif(module = "erlang", name = "dt_get_tag", arity = 0, cost = 1)]
pub fn bif_dt_get_tag_0_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_dt_undefined(call, args)
}

#[dreamvm_bif_macro::bif(module = "erlang", name = "dt_get_tag_data", arity = 0, cost = 1)]
pub fn bif_dt_get_tag_data_0_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_dt_undefined(call, args)
}

#[dreamvm_bif_macro::bif(module = "erlang", name = "dt_put_tag", arity = 1, cost = 1)]
pub fn bif_dt_put_tag_1_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_dt_undefined(call, args)
}

/// Selected lexical `erlang:dt_restore_tag/1` implementation.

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

#[dreamvm_bif_macro::bif(module = "erlang", name = "dt_append_vm_tag_data", arity = 1, cost = 1)]
pub fn bif_dt_append_vm_tag_data_1_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_dt_return_argument(call, args)
}

fn selected_dt_exception<'call>(
    call: &mut NativeCall<'call>,
    exception: ExceptionSpec,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    call.raise(exception)
        .expect("a rejected tracing-tag result leaves the exception terminal available")
}

// ---------------------------------------------------------------------------
// Native coverage capability and mode queries
// ---------------------------------------------------------------------------

fn selected_coverage_raise<'call>(
    call: &mut NativeCall<'call>,
    exception: ExceptionSpec,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    call.raise(exception)
        .expect("coverage rejection leaves its exception terminal available")
}

fn selected_coverage_atom<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    atom: erly_symbols::Atom,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    match call.return_atom(args, atom) {
        Ok(outcome) => outcome,
        Err(error) => {
            selected_coverage_raise(call, crate::arith::selected_install_exception(error))
        }
    }
}

fn selected_coverage_argument_atom(
    args: BifArgs<'_>,
    index: usize,
) -> Result<erly_symbols::Atom, ExceptionSpec> {
    match args.with_term_ref(index, |value| value.as_atom()) {
        Ok(Ok(Some(atom))) => Ok(atom),
        Ok(Ok(None)) => Err(ExceptionSpec::Badarg),
        Ok(Err(error)) => Err(crate::arith::selected_projection_exception(error)),
        Err(error) => Err(crate::arith::selected_access_exception(error)),
    }
}

/// Report whether native coverage instrumentation is available.
///
/// DREAM returns `true`.
/// OTP source: `erl_bif_coverage.c::code_coverage_support_0`.

#[dreamvm_bif_macro::bif(module = "code", name = "coverage_support", arity = 0, cost = 1)]
pub fn bif_code_coverage_support_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_coverage_atom(call, args, erly_symbols::Atom::known("true"))
}

/// Return current VM-wide coverage mode.
///
/// OTP source: `erl_bif_coverage.c::code_get_coverage_mode_0`.

#[dreamvm_bif_macro::bif(module = "code", name = "get_coverage_mode", arity = 0, cost = 1)]
pub fn bif_code_get_coverage_mode_0_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let mode = crate::vm_registries::with_current_or_fallback(|vm| vm.coverage_mode());
    selected_coverage_atom(call, args, erly_symbols::Atom::known(mode.as_str()))
}

/// Return coverage mode for a currently loaded module.
///
/// A non-atom or unloaded module raises `badarg`.
/// OTP source: `erl_bif_coverage.c::code_get_coverage_mode_1`.

#[dreamvm_bif_macro::bif(
    module = "code",
    name = "get_coverage_mode",
    arity = 1,
    cost = 1,
    wants_process = true
)]
pub fn bif_code_get_coverage_mode_1_selected<'call>(
    _caller: &dreamvm_term::Pid,
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    process: &mut ProcessBifContext<'_>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let module = match selected_coverage_argument_atom(args, 0) {
        Ok(module) => module,
        Err(error) => return selected_coverage_raise(call, error),
    };
    match process.coverage_module_mode(&module) {
        Ok(mode) => selected_coverage_atom(call, args, erly_symbols::Atom::known(mode.as_str())),
        Err(error) => selected_coverage_raise(call, error),
    }
}

/// Return coverage data for a loaded module at the specified level.
///
/// Level is `function | line | cover_id_line`.
/// OTP source: `erl_bif_coverage.c::code_get_coverage_2`.

#[dreamvm_bif_macro::bif(
    module = "code",
    name = "get_coverage",
    arity = 2,
    cost = 1,
    wants_process = true
)]
pub fn bif_code_get_coverage_selected<'call>(
    _caller: &dreamvm_term::Pid,
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    process: &mut ProcessBifContext<'_>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let level_atom = match selected_coverage_argument_atom(args, 0) {
        Ok(level) => level,
        Err(error) => return selected_coverage_raise(call, error),
    };
    let level = match dreamvm_term::CoverageLevel::parse(level_atom.as_str()) {
        Some(level) => level,
        None => return selected_coverage_raise(call, ExceptionSpec::Badarg),
    };
    let module = match selected_coverage_argument_atom(args, 1) {
        Ok(module) => module,
        Err(error) => return selected_coverage_raise(call, error),
    };
    let entries = match process.coverage_module_get(&module, level) {
        Ok(entries) => entries,
        Err(error) => return selected_coverage_raise(call, error),
    };
    match call.return_built(args, &[], move |builder| {
        let mut list = builder.nil()?;
        for (key, val) in entries.into_iter().rev() {
            let key_term = match key {
                dreamvm_term::CoverageKey::Function(name, arity) => {
                    let n = builder.atom(name)?;
                    let a = builder.small(i64::from(arity))?;
                    builder.tuple(&[n, a])?
                }
                dreamvm_term::CoverageKey::Line(line) => {
                    builder.unsigned_integer(u64::from(line))?
                }
                dreamvm_term::CoverageKey::CoverId(cover_id) => {
                    builder.unsigned_integer(u64::from(cover_id))?
                }
            };
            let val_term = match val {
                dreamvm_term::CoverageValue::Bool(b) => {
                    builder.atom(erly_symbols::Atom::known(if b { "true" } else { "false" }))?
                }
                dreamvm_term::CoverageValue::Count(count) => builder.unsigned_integer(count)?,
            };
            let entry = builder.tuple(&[key_term, val_term])?;
            list = builder.cons(entry, list)?;
        }
        builder.select(list)
    }) {
        Ok(outcome) => outcome,
        Err(rejection) => {
            selected_coverage_raise(call, crate::arith::selected_install_exception(rejection))
        }
    }
}

/// Reset coverage counters for a loaded module.
///
/// OTP source: `erl_bif_coverage.c::code_reset_coverage_1`.

#[dreamvm_bif_macro::bif(
    module = "code",
    name = "reset_coverage",
    arity = 1,
    cost = 1,
    wants_process = true
)]
pub fn bif_code_reset_coverage_selected<'call>(
    _caller: &dreamvm_term::Pid,
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    process: &mut ProcessBifContext<'_>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let module = match selected_coverage_argument_atom(args, 0) {
        Ok(module) => module,
        Err(error) => return selected_coverage_raise(call, error),
    };
    match process.coverage_module_reset(&module) {
        Ok(()) => selected_coverage_atom(call, args, erly_symbols::Atom::known("ok")),
        Err(error) => selected_coverage_raise(call, error),
    }
}

/// Set VM-wide coverage mode and return previous mode atom.
///
/// Accepted atoms are `none`, `function`, `function_counters`, `line`, and
/// `line_counters`. Other inputs raise `badarg`.
/// OTP source: `erl_bif_coverage.c::code_set_coverage_mode_1`.

#[dreamvm_bif_macro::bif(module = "code", name = "set_coverage_mode", arity = 1, cost = 1)]
pub fn bif_code_set_coverage_mode_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let mode_atom = match selected_coverage_argument_atom(args, 0) {
        Ok(mode) => mode,
        Err(error) => return selected_coverage_raise(call, error),
    };
    let mode = match dreamvm_term::CoverageMode::parse(mode_atom.as_str()) {
        Some(mode) => mode,
        None => return selected_coverage_raise(call, ExceptionSpec::Badarg),
    };
    let old = crate::vm_registries::with_current_or_fallback(|vm| vm.set_coverage_mode(mode));
    selected_coverage_atom(call, args, erly_symbols::Atom::known(old.as_str()))
}

#[cfg(test)]
mod length_fast_tests {
    use super::*;
    use dreamvm_bif_traits::{
        NativeCallBackend, NativeCallBackendRejection, NativeCallBrand, NativeOutcome,
        RegionTermRefPairVisitor, RegionTermRefVisitor, TermScope, TermScopeBackend,
    };
    use dreamvm_term::{
        ExecutionWord, PreparedTermBuildPlan, RegionSetFragmentInstallVHeapBase, RegionSetOwner,
        RegionSetPinnedTerm, SchedulerTermLease, TermBuildRootMap, VmIdentityDomain,
        VmIdentityRuntimeOwner,
    };
    use std::sync::atomic::{AtomicU32, Ordering};

    fn test_intern_atom(
        atom: erly_symbols::Atom,
    ) -> Result<dreamvm_term::AtomIndex, core::convert::Infallible> {
        static NEXT_ID: AtomicU32 = AtomicU32::new(1);
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        Ok(dreamvm_term::AtomIndex::pack(atom, id, 0))
    }

    struct ResidentListArg {
        _runtime: VmIdentityRuntimeOwner,
        owner: RegionSetOwner,
        lease: SchedulerTermLease,
        word: ExecutionWord,
    }

    impl ResidentListArg {
        fn build(
            build: impl FnOnce(
                &mut dreamvm_term::TermBuilder<'_>,
            ) -> Result<(), RegionSetTermBuildRejection>,
        ) -> Self {
            let runtime = VmIdentityRuntimeOwner::new(VmIdentityDomain::new());
            let (_domain, lease) = runtime.claim_term_domain_owner().unwrap();
            let mut owner = RegionSetOwner::new_empty(&lease).unwrap();
            let plan = PreparedTermBuildPlan::build(0, |builder, _| build(builder))
                .unwrap()
                .prepare_same_vm_process_term_build(
                    test_intern_atom,
                    TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([])).unwrap(),
                )
                .unwrap();
            let word = owner
                .install_prepared_term_build(
                    &lease,
                    Box::new([]),
                    RegionSetFragmentInstallVHeapBase::default(),
                    plan,
                )
                .unwrap()
                .exported_root;
            Self {
                _runtime: runtime,
                owner,
                lease,
                word,
            }
        }
    }

    impl TermScopeBackend for ResidentListArg {
        fn argument_count(&self) -> usize {
            1
        }

        fn with_argument(
            &self,
            index: usize,
            visitor: &mut dyn RegionTermRefVisitor,
        ) -> Result<(), BifArgAccessRejection> {
            if index != 0 {
                return Err(BifArgAccessRejection::OutOfRange { index, len: 1 });
            }
            self.owner
                .with_term_ref(&self.lease, self.word, |value| visitor.visit(value))
                .map_err(BifArgAccessRejection::Resident)
        }

        fn with_argument_pair(
            &self,
            _left: usize,
            _right: usize,
            _visitor: &mut dyn RegionTermRefPairVisitor,
        ) -> Result<(), BifArgAccessRejection> {
            Err(BifArgAccessRejection::BackendInvariant)
        }

        fn argument_structural_len(&self, index: usize) -> Result<u32, BifArgAccessRejection> {
            if index == 0 {
                Ok(1)
            } else {
                Err(BifArgAccessRejection::OutOfRange { index, len: 1 })
            }
        }
    }

    struct LengthCallBackend {
        reductions_remaining: u32,
        small: Option<i64>,
    }

    impl NativeCallBackend for LengthCallBackend {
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

        fn install_return_small(&mut self, value: i64) -> bool {
            self.small = Some(value);
            true
        }

        fn install_return_build(
            &mut self,
            _arguments: &[usize],
            _pins: Vec<usize>,
            _plan: PreparedTermBuildPlan,
        ) -> Result<(), NativeCallBackendRejection> {
            Err(NativeCallBackendRejection::Invariant)
        }

        fn install_exception(
            &mut self,
            _exception: ExceptionSpec,
            _value: Option<RegionSetPinnedTerm>,
        ) -> bool {
            false
        }

        fn reductions_remaining(&self) -> u32 {
            self.reductions_remaining
        }
    }

    enum LengthOutcome {
        Small { value: i64, extra_reds: u32 },
        Yielding,
    }

    fn run_length(arg: &ResidentListArg, reductions_remaining: u32) -> LengthOutcome {
        let brand = NativeCallBrand::new();
        let scope = TermScope::from_backend(&brand, arg);
        let args = BifArgs::from_scope(scope);
        let mut backend = LengthCallBackend {
            reductions_remaining,
            small: None,
        };
        let mut call = NativeCall::from_backend(&brand, &mut backend);
        let outcome = bif_length_selected_inner(&mut call, args);
        let extra_reds = call.take_extra_reductions();
        match outcome {
            NativeOutcome::Return(_) => LengthOutcome::Small {
                value: backend.small.expect("fast length installs small"),
                extra_reds,
            },
            NativeOutcome::YieldingBifStart(_) => {
                assert_eq!(extra_reds, 0, "fallback must not charge extra reductions");
                assert_eq!(backend.small, None);
                LengthOutcome::Yielding
            }
            _ => panic!("unexpected length outcome"),
        }
    }

    fn build_proper_list(
        builder: &mut dreamvm_term::TermBuilder<'_>,
        len: usize,
    ) -> Result<(), RegionSetTermBuildRejection> {
        let mut list = builder.nil()?;
        for i in (0..len).rev() {
            let elem = builder.small(i as i64)?;
            list = builder.cons(elem, list)?;
        }
        builder.select_result(list)
    }

    #[test]
    fn fast_length_handles_proper_lists_up_to_bound_with_exact_reductions() {
        for (len, expected_reds) in [(0, 0), (1, 0), (15, 0), (16, 1), (17, 1), (1_024, 64)] {
            let arg = ResidentListArg::build(|b| build_proper_list(b, len));
            match run_length(&arg, 4_000) {
                LengthOutcome::Small { value, extra_reds } => {
                    assert_eq!(value, len as i64);
                    assert_eq!(extra_reds, expected_reds);
                }
                LengthOutcome::Yielding => panic!("expected synchronous fast path for len={len}"),
            }
        }
    }

    #[test]
    fn fast_length_falls_back_on_low_budget_long_list_and_improper_tail() {
        let short = ResidentListArg::build(|b| build_proper_list(b, 8));
        assert!(matches!(run_length(&short, 64), LengthOutcome::Yielding));

        let long = ResidentListArg::build(|b| build_proper_list(b, 1_025));
        assert!(matches!(run_length(&long, 4_000), LengthOutcome::Yielding));

        let improper = ResidentListArg::build(|builder| {
            let head = builder.small(1)?;
            let tail = builder.small(2)?;
            let cell = builder.cons(head, tail)?;
            builder.select_result(cell)
        });
        assert!(matches!(
            run_length(&improper, 4_000),
            LengthOutcome::Yielding
        ));
    }
}

#[cfg(test)]
mod selected_iolist_size_tests {
    use core::num::NonZeroU64;

    use super::{
        IolistResultForm, IolistTopForm, LIST_TO_BINARY_WORK_PER_SLICE, ListToBinaryContinuation,
        ListToBinaryPhase,
    };
    use dreamvm_error::{
        YieldingBifContinuation, YieldingBifStep, YieldingBinaryWindowPairVisitor,
        YieldingBinaryWindowVisitor, YieldingBuildTarget, YieldingEquality, YieldingListCell,
        YieldingMapSnapshotId, YieldingMapSnapshotStep, YieldingResumeContext,
        YieldingResumeDestination, YieldingResumeFailure, YieldingResumeTerminal, YieldingRootId,
    };

    fn root(slot: usize) -> YieldingRootId {
        YieldingRootId::from_resident_parts(NonZeroU64::MIN, slot, NonZeroU64::MIN)
    }

    struct ByteListSizeDestination {
        byte_len: usize,
        offset: usize,
        retained: bool,
        released: bool,
        returned: bool,
        system_limited: bool,
        drain_calls: usize,
        pop_calls: usize,
    }

    impl YieldingResumeDestination for ByteListSizeDestination {
        fn drain_byte_list_prefix(
            &mut self,
            candidate: YieldingRootId,
            buf: &mut [u8],
        ) -> Result<usize, YieldingResumeFailure> {
            assert_eq!(candidate, root(1));
            self.drain_calls += 1;
            let remaining = self.byte_len - self.offset;
            let take = remaining.min(buf.len());
            for (i, slot) in buf[..take].iter_mut().enumerate() {
                *slot = ((self.offset + i) % 256) as u8;
            }
            self.offset += take;
            Ok(take)
        }

        fn pop_list_root(
            &mut self,
            candidate: YieldingRootId,
        ) -> Result<YieldingListCell, YieldingResumeFailure> {
            assert_eq!(candidate, root(1));
            self.pop_calls += 1;
            assert_eq!(self.offset, self.byte_len);
            Ok(YieldingListCell::Nil)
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
            source: YieldingRootId,
        ) -> Result<YieldingRootId, YieldingResumeFailure> {
            assert_eq!(source, root(0));
            assert!(!self.retained);
            self.retained = true;
            Ok(root(1))
        }

        fn release_root(&mut self, candidate: YieldingRootId) -> Result<(), YieldingResumeFailure> {
            assert_eq!(candidate, root(1));
            self.released = true;
            Ok(())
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
            candidate: YieldingRootId,
        ) -> Result<Option<usize>, YieldingResumeFailure> {
            assert!(candidate == root(0) || candidate == root(1));
            Ok(None)
        }

        fn copy_binary_window(
            &mut self,
            _root: YieldingRootId,
            _start: usize,
            _destination: &mut [u8],
        ) -> Result<bool, YieldingResumeFailure> {
            unreachable!()
        }

        fn visit_binary_window(
            &mut self,
            _root: YieldingRootId,
            _start: usize,
            _len: usize,
            _visitor: &mut dyn YieldingBinaryWindowVisitor,
        ) -> Result<bool, YieldingResumeFailure> {
            unreachable!()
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
            unreachable!("bulk drain must bypass per-element small_integer calls")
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
            local_roots: &[YieldingRootId],
            target: YieldingBuildTarget,
        ) -> Result<(), YieldingResumeFailure> {
            assert!(local_roots.is_empty());
            assert_eq!(target, YieldingBuildTarget::Return);
            self.returned = true;
            Ok(())
        }

        fn install_return_root(
            &mut self,
            _root: YieldingRootId,
        ) -> Result<(), YieldingResumeFailure> {
            unreachable!()
        }

        fn install_badarg(&mut self) -> Result<(), YieldingResumeFailure> {
            unreachable!()
        }

        fn install_system_limit(&mut self) -> Result<(), YieldingResumeFailure> {
            self.system_limited = true;
            Ok(())
        }

        fn install_length_badarg(
            &mut self,
            _original: YieldingRootId,
        ) -> Result<(), YieldingResumeFailure> {
            unreachable!()
        }
    }

    fn new_iolist_size_continuation(pending_size_visits: u64) -> ListToBinaryContinuation {
        ListToBinaryContinuation {
            source: root(0),
            top_form: IolistTopForm::Iodata,
            result_form: IolistResultForm::Size,
            top_is_binary: false,
            phase: ListToBinaryPhase::Size,
            stack: Vec::new(),
            top_cursor: None,
            top_cells: 0,
            top_binary_tail: false,
            first_head: None,
            singleton_binary: None,
            size: 0,
            pending_size_visits,
            pending_counts: 0,
            bit_size: 0,
            output: Vec::new(),
            output_bits: 0,
        }
    }

    #[test]
    fn iolist_size_drains_multi_slice_byte_list_with_exact_count_and_reductions() {
        let slice_bytes = LIST_TO_BINARY_WORK_PER_SLICE / 4; // 8_000 bytes per slice
        let total_bytes = slice_bytes + 2_000;
        let mut destination = ByteListSizeDestination {
            byte_len: total_bytes,
            offset: 0,
            retained: false,
            released: false,
            returned: false,
            system_limited: false,
            drain_calls: 0,
            pop_calls: 0,
        };
        let mut continuation = new_iolist_size_continuation(0);

        let mut context = YieldingResumeContext::new(&mut destination);
        let step = continuation.resume(&mut context).unwrap();
        assert!(matches!(
            step,
            YieldingBifStep::Yielded { reductions } if reductions == 1_000
        ));
        assert_eq!(context.into_terminal(), YieldingResumeTerminal::Active);
        assert_eq!(destination.offset, slice_bytes);
        assert_eq!(continuation.size, slice_bytes);

        let mut context = YieldingResumeContext::new(&mut destination);
        let step = continuation.resume(&mut context).unwrap();
        assert!(matches!(
            step,
            YieldingBifStep::Complete { reductions } if reductions == 2_001_u32.div_ceil(8)
        ));
        assert_eq!(context.into_terminal(), YieldingResumeTerminal::Returned);
        assert_eq!(continuation.size, total_bytes);
        assert!(destination.returned);
        assert!(destination.released);
        assert_eq!(destination.drain_calls, 4);
        assert_eq!(destination.pop_calls, 1);
    }

    #[test]
    fn iolist_size_bulk_drain_preserves_visit_system_limit_bound() {
        let max_visits = u64::from(u32::MAX) * 8;
        let mut destination = ByteListSizeDestination {
            byte_len: 10,
            offset: 0,
            retained: false,
            released: false,
            returned: false,
            system_limited: false,
            drain_calls: 0,
            pop_calls: 0,
        };
        let mut continuation = new_iolist_size_continuation(max_visits - 4);
        let mut context = YieldingResumeContext::new(&mut destination);
        let step = continuation.resume(&mut context).unwrap();
        assert!(matches!(step, YieldingBifStep::Complete { .. }));
        assert_eq!(context.into_terminal(), YieldingResumeTerminal::Raised);
        assert!(destination.system_limited);
        assert_eq!(destination.offset, 4);
    }
}
