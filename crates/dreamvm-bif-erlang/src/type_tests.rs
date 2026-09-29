//! Type-test guard BIFs: the `is_<type>/1` family (plus `is_function/2`).
//!
//! Unary type-test BIFs return the atom `true` or `false` and never raise.
//! The arity and range forms validate their control operands before returning
//! the same Boolean result.
//!
//! Selected bodies use borrow-only lexical term projections and return one
//! Boolean in the caller destination. Guard opcode classification shares the
//! same BEAM-visible term families.

#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_bif_traits::{
    BifArgAccessRejection, BifArgs, ExceptionSpec, NativeCall, NativeCallInstallRejection,
    NativeOutcome, TermRef,
};
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_term::{
    LexicalFunctionArityArgument, LexicalTermClass, RegionSetTermBuildRejection,
    RegionSetTermProjectionRejection,
};
#[cfg(feature = "term-heap-kernel-migration")]
use erly_symbols::Atom;

// ---------------------------------------------------------------------------
// Internal helper
// ---------------------------------------------------------------------------

/// Return the process-wide cached atom `true` or `false`.

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_class_test<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    predicate: fn(LexicalTermClass) -> bool,
) -> NativeOutcome<'call> {
    let matched = match args.with_term_ref(0, |value| value.class()) {
        Ok(Ok(class)) => predicate(class),
        Ok(Err(RegionSetTermProjectionRejection::Allocation))
        | Err(BifArgAccessRejection::Projection(RegionSetTermProjectionRejection::Allocation)) => {
            return selected_class_test_exception(call, ExceptionSpec::SystemLimit);
        }
        Ok(Err(_)) | Err(_) => {
            return selected_class_test_exception(call, ExceptionSpec::RustPanic);
        }
    };
    match call.return_bool(args, matched) {
        Ok(outcome) => outcome,
        Err(NativeCallInstallRejection::Allocation)
        | Err(NativeCallInstallRejection::Build(
            RegionSetTermBuildRejection::Allocation | RegionSetTermBuildRejection::Capacity,
        )) => selected_class_test_exception(call, ExceptionSpec::SystemLimit),
        Err(_) => selected_class_test_exception(call, ExceptionSpec::RustPanic),
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_class_test_exception<'call>(
    call: &mut NativeCall<'call>,
    exception: ExceptionSpec,
) -> NativeOutcome<'call> {
    call.raise(exception)
        .expect("a rejected type test leaves the exception terminal available")
}

// ---------------------------------------------------------------------------
// erlang:is_integer/1
// ---------------------------------------------------------------------------

/// `erlang:is_integer/1` -- returns `true` for `Int` and `BigInt` terms,
/// `false` otherwise.
///
/// Never raises. BEAM's `is_integer/1` covers both small integers (`Int`)
/// and bignums (`BigInt`).
///
/// OTP source: `erts/emulator/beam/erl_bif_op.c::is_integer_1`:
/// `if (is_integer(BIF_ARG_1)) BIF_RET(am_true);` where `is_integer` macro
/// covers both `is_small` and `is_big` (bignum header check).

/// Selected lexical `erlang:is_integer/1` implementation.
///
/// The lexical term class distinguishes both immediate and arbitrary-precision
/// integers without projecting or copying their numeric value. Every other
/// term class returns `false`; this type test never raises a user exception.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "erlang", name = "is_integer", arity = 1, cost = 1)]
pub fn bif_is_integer_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    let is_integer = match args.with_term_ref(0, |value| value.class()) {
        Ok(Ok(class)) => class == LexicalTermClass::Integer,
        Ok(Err(RegionSetTermProjectionRejection::Allocation)) => {
            return selected_is_integer_exception(call, ExceptionSpec::SystemLimit);
        }
        Ok(Err(
            RegionSetTermProjectionRejection::OwnerStorageMalformed
            | RegionSetTermProjectionRejection::TupleIndexOutOfBounds { .. }
            | RegionSetTermProjectionRejection::TraversalControlMismatch,
        )) => return selected_is_integer_exception(call, ExceptionSpec::RustPanic),
        Err(BifArgAccessRejection::Projection(RegionSetTermProjectionRejection::Allocation)) => {
            return selected_is_integer_exception(call, ExceptionSpec::SystemLimit);
        }
        Err(
            BifArgAccessRejection::OutOfRange { .. }
            | BifArgAccessRejection::Resident(_)
            | BifArgAccessRejection::Projection(_)
            | BifArgAccessRejection::BackendInvariant,
        ) => return selected_is_integer_exception(call, ExceptionSpec::RustPanic),
    };

    match call.return_bool(args, is_integer) {
        Ok(outcome) => outcome,
        Err(failure) => selected_is_integer_install_failure(call, failure),
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_is_integer_install_failure<'call>(
    call: &mut NativeCall<'call>,
    failure: NativeCallInstallRejection,
) -> NativeOutcome<'call> {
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
    selected_is_integer_exception(call, exception)
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_is_integer_exception<'call>(
    call: &mut NativeCall<'call>,
    exception: ExceptionSpec,
) -> NativeOutcome<'call> {
    call.raise(exception)
        .expect("a rejected is_integer terminal leaves the exception terminal available")
}

// ---------------------------------------------------------------------------
// erlang:is_atom/1
// ---------------------------------------------------------------------------

/// `erlang:is_atom/1` -- returns `true` for `Atom` terms, `false` otherwise.
///
/// Never raises. Discriminant-match only.
///
/// OTP source: `erts/emulator/beam/erl_bif_op.c::is_atom_1`.

/// Selected lexical `erlang:is_atom/1` implementation.
///
/// The lexical term class distinguishes atoms without projecting or copying
/// their identity. Every other term class returns `false`; this type test never
/// raises a user exception.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "erlang", name = "is_atom", arity = 1, cost = 1)]
pub fn bif_is_atom_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    let is_atom = match args.with_term_ref(0, |value| value.class()) {
        Ok(Ok(class)) => class == LexicalTermClass::Atom,
        Ok(Err(RegionSetTermProjectionRejection::Allocation)) => {
            return selected_is_atom_exception(call, ExceptionSpec::SystemLimit);
        }
        Ok(Err(
            RegionSetTermProjectionRejection::OwnerStorageMalformed
            | RegionSetTermProjectionRejection::TupleIndexOutOfBounds { .. }
            | RegionSetTermProjectionRejection::TraversalControlMismatch,
        )) => return selected_is_atom_exception(call, ExceptionSpec::RustPanic),
        Err(BifArgAccessRejection::Projection(RegionSetTermProjectionRejection::Allocation)) => {
            return selected_is_atom_exception(call, ExceptionSpec::SystemLimit);
        }
        Err(
            BifArgAccessRejection::OutOfRange { .. }
            | BifArgAccessRejection::Resident(_)
            | BifArgAccessRejection::Projection(_)
            | BifArgAccessRejection::BackendInvariant,
        ) => return selected_is_atom_exception(call, ExceptionSpec::RustPanic),
    };

    match call.return_bool(args, is_atom) {
        Ok(outcome) => outcome,
        Err(failure) => selected_is_atom_install_failure(call, failure),
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_is_atom_install_failure<'call>(
    call: &mut NativeCall<'call>,
    failure: NativeCallInstallRejection,
) -> NativeOutcome<'call> {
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
    selected_is_atom_exception(call, exception)
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_is_atom_exception<'call>(
    call: &mut NativeCall<'call>,
    exception: ExceptionSpec,
) -> NativeOutcome<'call> {
    call.raise(exception)
        .expect("a rejected is_atom terminal leaves the exception terminal available")
}

// ---------------------------------------------------------------------------
// The rest of the is_<type>/1 family
//
// Same shape: delegate to `Term::is_*`; never raise. Backed by the same
// `Repr` discriminants the IR-level guard tests use, so a BIF call from
// outside a guard (e.g. queue.erl's `is_queue(Q) when is_list(R), is_list(F)`
// where the compiler emits a BIF call rather than a guard test) sees the
// same answer as a guard.
//
// OTP source for each: `erts/emulator/beam/erl_bif_op.c`:
//   is_list/1     `is_list_1`   is_tuple/1    `is_tuple_1`
//   is_binary/1   line 206   is_bitstring/1 line 215
//   is_pid/1      line 223   is_reference/1 line 237
//   is_port/1     line 251   is_function/1 line 265
//   is_function/2 line 279   is_map/1      line 293
//   is_number/1   line 307   is_float/1    line 321
//   is_boolean/1  line 335
// ---------------------------------------------------------------------------

/// `erlang:is_list/1` returns `true` for nil and every cons cell, including
/// improper lists, and `false` for every other term.
///
/// OTP source: `erts/emulator/beam/erl_bif_op.c::is_list_1`.

/// Selected lexical `erlang:is_list/1` implementation.
///
/// OTP's predicate is shallow: nil and any cons root are lists regardless of
/// whether the cons tail is proper. Every other term class returns `false`;
/// this type test never raises a user exception.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "erlang", name = "is_list", arity = 1, cost = 1)]
pub fn bif_is_list_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    let is_list = match args.with_term_ref(0, |value| value.class()) {
        Ok(Ok(LexicalTermClass::Nil | LexicalTermClass::ListCell)) => true,
        Ok(Ok(_)) => false,
        Ok(Err(RegionSetTermProjectionRejection::Allocation)) => {
            return selected_is_list_exception(call, ExceptionSpec::SystemLimit);
        }
        Ok(Err(
            RegionSetTermProjectionRejection::OwnerStorageMalformed
            | RegionSetTermProjectionRejection::TupleIndexOutOfBounds { .. }
            | RegionSetTermProjectionRejection::TraversalControlMismatch,
        )) => return selected_is_list_exception(call, ExceptionSpec::RustPanic),
        Err(BifArgAccessRejection::Projection(RegionSetTermProjectionRejection::Allocation)) => {
            return selected_is_list_exception(call, ExceptionSpec::SystemLimit);
        }
        Err(
            BifArgAccessRejection::OutOfRange { .. }
            | BifArgAccessRejection::Resident(_)
            | BifArgAccessRejection::Projection(_)
            | BifArgAccessRejection::BackendInvariant,
        ) => return selected_is_list_exception(call, ExceptionSpec::RustPanic),
    };

    match call.return_bool(args, is_list) {
        Ok(outcome) => outcome,
        Err(failure) => selected_is_list_install_failure(call, failure),
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_is_list_install_failure<'call>(
    call: &mut NativeCall<'call>,
    failure: NativeCallInstallRejection,
) -> NativeOutcome<'call> {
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
    selected_is_list_exception(call, exception)
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_is_list_exception<'call>(
    call: &mut NativeCall<'call>,
    exception: ExceptionSpec,
) -> NativeOutcome<'call> {
    call.raise(exception)
        .expect("a rejected is_list terminal leaves the exception terminal available")
}

/// `erlang:is_tuple/1` returns `true` for tuples of every arity and `false`
/// for every other term family, including OTP native records.
///
/// OTP source: `erts/emulator/beam/erl_bif_op.c::is_tuple_1`.

/// Selected lexical `erlang:is_tuple/1` implementation.
///
/// The lexical class identifies empty and nonempty tuples without projecting
/// or copying their fields. Native records are a distinct term family and,
/// like every other non-tuple class, return `false`.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "erlang", name = "is_tuple", arity = 1, cost = 1)]
pub fn bif_is_tuple_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    let is_tuple = match args.with_term_ref(0, |value| value.class()) {
        Ok(Ok(LexicalTermClass::Tuple { .. })) => true,
        Ok(Ok(_)) => false,
        Ok(Err(RegionSetTermProjectionRejection::Allocation)) => {
            return selected_is_tuple_exception(call, ExceptionSpec::SystemLimit);
        }
        Ok(Err(
            RegionSetTermProjectionRejection::OwnerStorageMalformed
            | RegionSetTermProjectionRejection::TupleIndexOutOfBounds { .. }
            | RegionSetTermProjectionRejection::TraversalControlMismatch,
        )) => return selected_is_tuple_exception(call, ExceptionSpec::RustPanic),
        Err(BifArgAccessRejection::Projection(RegionSetTermProjectionRejection::Allocation)) => {
            return selected_is_tuple_exception(call, ExceptionSpec::SystemLimit);
        }
        Err(
            BifArgAccessRejection::OutOfRange { .. }
            | BifArgAccessRejection::Resident(_)
            | BifArgAccessRejection::Projection(_)
            | BifArgAccessRejection::BackendInvariant,
        ) => return selected_is_tuple_exception(call, ExceptionSpec::RustPanic),
    };

    match call.return_bool(args, is_tuple) {
        Ok(outcome) => outcome,
        Err(failure) => selected_is_tuple_install_failure(call, failure),
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_is_tuple_install_failure<'call>(
    call: &mut NativeCall<'call>,
    failure: NativeCallInstallRejection,
) -> NativeOutcome<'call> {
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
    selected_is_tuple_exception(call, exception)
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_is_tuple_exception<'call>(
    call: &mut NativeCall<'call>,
    exception: ExceptionSpec,
) -> NativeOutcome<'call> {
    call.raise(exception)
        .expect("a rejected is_tuple terminal leaves the exception terminal available")
}

/// `erlang:is_binary/1` returns `true` for bitstrings whose bit length is a
/// whole number of bytes and `false` for every other term.
///
/// OTP source: `erts/emulator/beam/erl_bif_op.c::is_binary_1`.

/// Selected lexical `erlang:is_binary/1` implementation.
///
/// The lexical binary class carries the exact bit length. Byte-aligned values,
/// including empty binaries and byte-length subbinaries at nonbyte backing
/// offsets, return `true`; partial bitstrings and every nonbitstring return
/// `false`.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "erlang", name = "is_binary", arity = 1, cost = 1)]
pub fn bif_is_binary_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    let is_binary = match args.with_term_ref(0, |value| value.class()) {
        Ok(Ok(LexicalTermClass::Binary { bit_len })) => bit_len.is_multiple_of(8),
        Ok(Ok(_)) => false,
        Ok(Err(RegionSetTermProjectionRejection::Allocation)) => {
            return selected_is_binary_exception(call, ExceptionSpec::SystemLimit);
        }
        Ok(Err(
            RegionSetTermProjectionRejection::OwnerStorageMalformed
            | RegionSetTermProjectionRejection::TupleIndexOutOfBounds { .. }
            | RegionSetTermProjectionRejection::TraversalControlMismatch,
        )) => return selected_is_binary_exception(call, ExceptionSpec::RustPanic),
        Err(BifArgAccessRejection::Projection(RegionSetTermProjectionRejection::Allocation)) => {
            return selected_is_binary_exception(call, ExceptionSpec::SystemLimit);
        }
        Err(
            BifArgAccessRejection::OutOfRange { .. }
            | BifArgAccessRejection::Resident(_)
            | BifArgAccessRejection::Projection(_)
            | BifArgAccessRejection::BackendInvariant,
        ) => return selected_is_binary_exception(call, ExceptionSpec::RustPanic),
    };

    match call.return_bool(args, is_binary) {
        Ok(outcome) => outcome,
        Err(failure) => selected_is_binary_install_failure(call, failure),
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_is_binary_install_failure<'call>(
    call: &mut NativeCall<'call>,
    failure: NativeCallInstallRejection,
) -> NativeOutcome<'call> {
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
    selected_is_binary_exception(call, exception)
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_is_binary_exception<'call>(
    call: &mut NativeCall<'call>,
    exception: ExceptionSpec,
) -> NativeOutcome<'call> {
    call.raise(exception)
        .expect("a rejected is_binary terminal leaves the exception terminal available")
}

/// Selected lexical `erlang:is_pid/1` implementation.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "erlang", name = "is_pid", arity = 1, cost = 1)]
pub fn bif_is_pid_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    let is_pid = match args.with_term_ref(0, |value| value.with_pid(|_| ())) {
        Ok(Ok(value)) => value.is_some(),
        Ok(Err(_)) | Err(_) => {
            return call
                .raise(ExceptionSpec::RustPanic)
                .expect("an invalid lexical type test leaves the exception terminal available");
        }
    };
    call.return_bool(args, is_pid).unwrap_or_else(|_| {
        call.raise(ExceptionSpec::SystemLimit)
            .expect("a failed boolean build leaves the exception terminal available")
    })
}

/// OTP's reference predicate accepts ordinary and magic references. DREAM's
/// resource shell has the same BEAM-visible reference classification.
///
/// OTP source: `erts/emulator/beam/erl_bif_op.c::is_reference_1`.

/// Classify a selected lexical reference without materializing an owning term.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "erlang", name = "is_reference", arity = 1, cost = 1)]
pub fn bif_is_reference_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    let is_reference = match args.with_term_ref(0, |value| value.class()) {
        Ok(Ok(LexicalTermClass::Reference | LexicalTermClass::Resource)) => true,
        Ok(Ok(_)) => false,
        Ok(Err(RegionSetTermProjectionRejection::Allocation)) => {
            return selected_is_reference_exception(call, ExceptionSpec::SystemLimit);
        }
        Ok(Err(
            RegionSetTermProjectionRejection::OwnerStorageMalformed
            | RegionSetTermProjectionRejection::TupleIndexOutOfBounds { .. }
            | RegionSetTermProjectionRejection::TraversalControlMismatch,
        )) => return selected_is_reference_exception(call, ExceptionSpec::RustPanic),
        Err(BifArgAccessRejection::Projection(RegionSetTermProjectionRejection::Allocation)) => {
            return selected_is_reference_exception(call, ExceptionSpec::SystemLimit);
        }
        Err(
            BifArgAccessRejection::OutOfRange { .. }
            | BifArgAccessRejection::Resident(_)
            | BifArgAccessRejection::Projection(_)
            | BifArgAccessRejection::BackendInvariant,
        ) => return selected_is_reference_exception(call, ExceptionSpec::RustPanic),
    };

    match call.return_bool(args, is_reference) {
        Ok(outcome) => outcome,
        Err(failure) => {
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
            selected_is_reference_exception(call, exception)
        }
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_is_reference_exception<'call>(
    call: &mut NativeCall<'call>,
    exception: ExceptionSpec,
) -> NativeOutcome<'call> {
    call.raise(exception)
        .expect("a rejected is_reference terminal leaves the exception terminal available")
}

#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "erlang", name = "is_port", arity = 1, cost = 1)]
pub fn bif_is_port_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    selected_class_test(call, args, |class| class == LexicalTermClass::Port)
}

#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "erlang", name = "is_function", arity = 1, cost = 1)]
pub fn bif_is_function_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    selected_class_test(call, args, |class| class == LexicalTermClass::Function)
}

/// `erlang:is_function/2` -- arity-restricted form. Returns `true` only when
/// `term` is a function AND its user-visible arity equals `arity`.
///
/// `arity` must be a non-negative integer; otherwise `badarg`. OTP does NOT
/// cap the value at the fun-arity ceiling (255): any non-negative small
/// integer or *positive* bignum is accepted -- it simply cannot match
/// (`is_function(F, 256)` and `is_function(F, <bignum>)` both return
/// `false`, not `badarg`). Only a negative small integer or a negative
/// bignum raises `badarg`.
///
/// OTP source: `erts/emulator/beam/erl_bif_op.c::erl_is_function`:
/// `is_small(arg2)` with `signed_val < 0` -> badarg; a positive bignum is
/// "OK, but can't possibly match" (`arity = -1`); everything else (incl.
/// negative bignum) -> badarg.

/// Selected lexical `erlang:is_function/2` implementation.
///
/// OTP validates the arity operand before inspecting the candidate function.
/// A nonnegative integer outside the callable range is valid but can never
/// match, while a negative integer or noninteger raises `badarg`.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "erlang", name = "is_function", arity = 2, cost = 1)]
pub fn bif_is_function_2_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    let requested = match args.with_term_ref(1, |arity| arity.function_arity_argument()) {
        Ok(Ok(requested)) => requested,
        Ok(Err(rejection)) => {
            return selected_is_function_2_exception(
                call,
                selected_is_function_2_projection_exception(rejection),
            );
        }
        Err(rejection) => {
            return selected_is_function_2_exception(
                call,
                selected_is_function_2_access_exception(rejection),
            );
        }
    };

    let matched = match requested {
        LexicalFunctionArityArgument::Invalid => {
            return selected_is_function_2_exception(call, ExceptionSpec::Badarg);
        }
        LexicalFunctionArityArgument::NeverMatches => false,
        LexicalFunctionArityArgument::Exact(requested) => {
            match args.with_term_ref(0, |term| term.callable_arity()) {
                Ok(Ok(callable)) => callable == Some(requested),
                Ok(Err(rejection)) => {
                    return selected_is_function_2_exception(
                        call,
                        selected_is_function_2_projection_exception(rejection),
                    );
                }
                Err(rejection) => {
                    return selected_is_function_2_exception(
                        call,
                        selected_is_function_2_access_exception(rejection),
                    );
                }
            }
        }
    };

    match call.return_bool(args, matched) {
        Ok(outcome) => outcome,
        Err(failure) => selected_is_function_2_install_failure(call, failure),
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_is_function_2_projection_exception(
    rejection: RegionSetTermProjectionRejection,
) -> ExceptionSpec {
    match rejection {
        RegionSetTermProjectionRejection::Allocation => ExceptionSpec::SystemLimit,
        RegionSetTermProjectionRejection::OwnerStorageMalformed
        | RegionSetTermProjectionRejection::TupleIndexOutOfBounds { .. }
        | RegionSetTermProjectionRejection::TraversalControlMismatch => ExceptionSpec::RustPanic,
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_is_function_2_access_exception(rejection: BifArgAccessRejection) -> ExceptionSpec {
    match rejection {
        BifArgAccessRejection::Projection(RegionSetTermProjectionRejection::Allocation) => {
            ExceptionSpec::SystemLimit
        }
        BifArgAccessRejection::OutOfRange { .. }
        | BifArgAccessRejection::Resident(_)
        | BifArgAccessRejection::Projection(_)
        | BifArgAccessRejection::BackendInvariant => ExceptionSpec::RustPanic,
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_is_function_2_install_failure<'call>(
    call: &mut NativeCall<'call>,
    failure: NativeCallInstallRejection,
) -> NativeOutcome<'call> {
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
    selected_is_function_2_exception(call, exception)
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_is_function_2_exception<'call>(
    call: &mut NativeCall<'call>,
    exception: ExceptionSpec,
) -> NativeOutcome<'call> {
    call.raise(exception)
        .expect("a rejected is_function/2 terminal leaves the exception terminal available")
}

/// `erlang:is_map/1` returns `true` for every map representation and `false`
/// for every other term.
///
/// OTP source: `erts/emulator/beam/erl_bif_op.c::is_map_1`.

/// Classify a selected lexical map without projecting or copying its pairs.
/// The value-producing BIF and the interpreter's `IsMap` guard test use the
/// same map class; this predicate never raises a user exception.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "erlang", name = "is_map", arity = 1, cost = 1)]
pub fn bif_is_map_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    let is_map = match args.with_term_ref(0, |value| value.class()) {
        Ok(Ok(LexicalTermClass::Map { .. })) => true,
        Ok(Ok(_)) => false,
        Ok(Err(RegionSetTermProjectionRejection::Allocation)) => {
            return selected_is_map_exception(call, ExceptionSpec::SystemLimit);
        }
        Ok(Err(
            RegionSetTermProjectionRejection::OwnerStorageMalformed
            | RegionSetTermProjectionRejection::TupleIndexOutOfBounds { .. }
            | RegionSetTermProjectionRejection::TraversalControlMismatch,
        )) => return selected_is_map_exception(call, ExceptionSpec::RustPanic),
        Err(BifArgAccessRejection::Projection(RegionSetTermProjectionRejection::Allocation)) => {
            return selected_is_map_exception(call, ExceptionSpec::SystemLimit);
        }
        Err(
            BifArgAccessRejection::OutOfRange { .. }
            | BifArgAccessRejection::Resident(_)
            | BifArgAccessRejection::Projection(_)
            | BifArgAccessRejection::BackendInvariant,
        ) => return selected_is_map_exception(call, ExceptionSpec::RustPanic),
    };

    match call.return_bool(args, is_map) {
        Ok(outcome) => outcome,
        Err(failure) => {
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
            selected_is_map_exception(call, exception)
        }
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_is_map_exception<'call>(
    call: &mut NativeCall<'call>,
    exception: ExceptionSpec,
) -> NativeOutcome<'call> {
    call.raise(exception)
        .expect("a rejected is_map terminal leaves the exception terminal available")
}

/// `erlang:is_number/1` returns `true` for integers and floats and `false`
/// for every other term.
///
/// OTP source: `erts/emulator/beam/erl_bif_op.c::is_number_1`.

/// Selected lexical `erlang:is_number/1` implementation.
///
/// The lexical class distinguishes both immediate and arbitrary-precision
/// integers from finite floats without projecting or copying their values.
/// Every other term class returns `false`; this type test never raises a user
/// exception.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "erlang", name = "is_number", arity = 1, cost = 1)]
pub fn bif_is_number_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    let is_number = match args.with_term_ref(0, |value| value.class()) {
        Ok(Ok(LexicalTermClass::Integer | LexicalTermClass::Float)) => true,
        Ok(Ok(_)) => false,
        Ok(Err(RegionSetTermProjectionRejection::Allocation)) => {
            return selected_is_number_exception(call, ExceptionSpec::SystemLimit);
        }
        Ok(Err(
            RegionSetTermProjectionRejection::OwnerStorageMalformed
            | RegionSetTermProjectionRejection::TupleIndexOutOfBounds { .. }
            | RegionSetTermProjectionRejection::TraversalControlMismatch,
        )) => return selected_is_number_exception(call, ExceptionSpec::RustPanic),
        Err(BifArgAccessRejection::Projection(RegionSetTermProjectionRejection::Allocation)) => {
            return selected_is_number_exception(call, ExceptionSpec::SystemLimit);
        }
        Err(
            BifArgAccessRejection::OutOfRange { .. }
            | BifArgAccessRejection::Resident(_)
            | BifArgAccessRejection::Projection(_)
            | BifArgAccessRejection::BackendInvariant,
        ) => return selected_is_number_exception(call, ExceptionSpec::RustPanic),
    };

    match call.return_bool(args, is_number) {
        Ok(outcome) => outcome,
        Err(failure) => selected_is_number_install_failure(call, failure),
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_is_number_install_failure<'call>(
    call: &mut NativeCall<'call>,
    failure: NativeCallInstallRejection,
) -> NativeOutcome<'call> {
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
    selected_is_number_exception(call, exception)
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_is_number_exception<'call>(
    call: &mut NativeCall<'call>,
    exception: ExceptionSpec,
) -> NativeOutcome<'call> {
    call.raise(exception)
        .expect("a rejected is_number terminal leaves the exception terminal available")
}

/// Selected lexical `erlang:is_float/1` implementation.
///
/// OTP's `is_float_1` tests the term's float class and never raises for a
/// valid argument. The selected projection borrows that class from the
/// current process heap without copying the term.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "erlang", name = "is_float", arity = 1, cost = 1)]
pub fn bif_is_float_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    let is_float = match args.with_term_ref(0, |value| value.class()) {
        Ok(Ok(class)) => class == LexicalTermClass::Float,
        Ok(Err(RegionSetTermProjectionRejection::Allocation)) => {
            return selected_is_float_exception(call, ExceptionSpec::SystemLimit);
        }
        Ok(Err(
            RegionSetTermProjectionRejection::OwnerStorageMalformed
            | RegionSetTermProjectionRejection::TupleIndexOutOfBounds { .. }
            | RegionSetTermProjectionRejection::TraversalControlMismatch,
        )) => return selected_is_float_exception(call, ExceptionSpec::RustPanic),
        Err(BifArgAccessRejection::Projection(RegionSetTermProjectionRejection::Allocation)) => {
            return selected_is_float_exception(call, ExceptionSpec::SystemLimit);
        }
        Err(
            BifArgAccessRejection::OutOfRange { .. }
            | BifArgAccessRejection::Resident(_)
            | BifArgAccessRejection::Projection(_)
            | BifArgAccessRejection::BackendInvariant,
        ) => return selected_is_float_exception(call, ExceptionSpec::RustPanic),
    };

    match call.return_bool(args, is_float) {
        Ok(outcome) => outcome,
        Err(failure) => selected_is_float_install_failure(call, failure),
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_is_float_install_failure<'call>(
    call: &mut NativeCall<'call>,
    failure: NativeCallInstallRejection,
) -> NativeOutcome<'call> {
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
    selected_is_float_exception(call, exception)
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_is_float_exception<'call>(
    call: &mut NativeCall<'call>,
    exception: ExceptionSpec,
) -> NativeOutcome<'call> {
    call.raise(exception)
        .expect("a rejected is_float terminal leaves the exception terminal available")
}

/// `erlang:is_boolean/1` -- `true` iff `term` is the atom `true` or `false`.
///
/// OTP source: `erts/emulator/beam/erl_bif_op.c::is_boolean_1`. Exact
/// boolean-atom identity check; never raises.

/// Selected lexical `erlang:is_boolean/1` implementation.
///
/// Atom classification alone is insufficient because every ordinary atom is
/// a non-Boolean value. The identity projection admits only the canonical
/// atoms `true` and `false`; every other atom and term class returns `false`.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "erlang", name = "is_boolean", arity = 1, cost = 1)]
pub fn bif_is_boolean_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    let is_boolean = match args.with_term_ref(0, |value| value.as_atom()) {
        Ok(Ok(Some(atom))) => matches!(atom.as_str(), "true" | "false"),
        Ok(Ok(None)) => false,
        Ok(Err(RegionSetTermProjectionRejection::Allocation)) => {
            return selected_is_boolean_exception(call, ExceptionSpec::SystemLimit);
        }
        Ok(Err(
            RegionSetTermProjectionRejection::OwnerStorageMalformed
            | RegionSetTermProjectionRejection::TupleIndexOutOfBounds { .. }
            | RegionSetTermProjectionRejection::TraversalControlMismatch,
        )) => return selected_is_boolean_exception(call, ExceptionSpec::RustPanic),
        Err(BifArgAccessRejection::Projection(RegionSetTermProjectionRejection::Allocation)) => {
            return selected_is_boolean_exception(call, ExceptionSpec::SystemLimit);
        }
        Err(
            BifArgAccessRejection::OutOfRange { .. }
            | BifArgAccessRejection::Resident(_)
            | BifArgAccessRejection::Projection(_)
            | BifArgAccessRejection::BackendInvariant,
        ) => return selected_is_boolean_exception(call, ExceptionSpec::RustPanic),
    };

    match call.return_bool(args, is_boolean) {
        Ok(outcome) => outcome,
        Err(failure) => selected_is_boolean_install_failure(call, failure),
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_is_boolean_install_failure<'call>(
    call: &mut NativeCall<'call>,
    failure: NativeCallInstallRejection,
) -> NativeOutcome<'call> {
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
    selected_is_boolean_exception(call, exception)
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_is_boolean_exception<'call>(
    call: &mut NativeCall<'call>,
    exception: ExceptionSpec,
) -> NativeOutcome<'call> {
    call.raise(exception)
        .expect("a rejected is_boolean terminal leaves the exception terminal available")
}

/// `erlang:is_bitstring/1` -- `true` for any bitstring (byte-aligned binary or
/// sub-byte bitstring). This is the superset of `is_binary/1`.
///
/// `is_binary/1` returns `true` only for whole-byte values (`Repr::Binary`);
/// `is_bitstring/1` returns `true` for both `Repr::Binary` and
/// `Repr::BitBinary` (sub-byte). Under the canonical-repr invariant a
/// `Repr::BitBinary` is always genuinely sub-byte (a byte-aligned view is
/// demoted to `Repr::Binary` by `Term::bitstring`), so these two BIFs diverge
/// exactly on sub-byte values -- which is the correct OTP behaviour.
///
/// OTP source: `erts/emulator/beam/erl_bif_op.c` `is_bitstring_1` (line 209).
/// Probed on OTP 29.0.5: `is_bitstring(<<5:3>>) = true`, `is_binary(<<5:3>>) = false`.

#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "erlang", name = "is_bitstring", arity = 1, cost = 1)]
pub fn bif_is_bitstring_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    selected_class_test(call, args, |class| {
        matches!(class, LexicalTermClass::Binary { .. })
    })
}

// ---------------------------------------------------------------------------
// erlang:is_integer/3  (OTP 29.0+)
// ---------------------------------------------------------------------------

/// `erlang:is_integer(Term, LB, UB) -> boolean()`
///
/// Returns `true` when `Term` is an integer in the closed interval `[LB, UB]`;
/// `false` if `Term` is not an integer or is out of range.
///
/// Raises `error:badarg` if `LB` or `UB` is not an integer.
///
/// OTP source: `erts/emulator/beam/erl_bif_guard.c::is_integer_3` (OTP 29.0).
/// OTP spec: `is_integer(Term, LB, UB) -> boolean() when LB, UB :: integer()`.

/// Selected lexical `erlang:is_integer/3` implementation.
///
/// OTP validates the lower and upper bounds in that order before inspecting
/// the candidate value. Exact integer comparisons borrow the rooted operands
/// directly, so arbitrary-precision integers are never copied into an owned
/// compatibility representation.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "erlang", name = "is_integer", arity = 3, cost = 2)]
pub fn bif_is_integer_3_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    let bounds_are_integers = match args.with_term_ref_pair(
        1,
        2,
        |lower, upper| -> Result<bool, RegionSetTermProjectionRejection> {
            if lower.class()? != LexicalTermClass::Integer {
                return Ok(false);
            }
            Ok(upper.class()? == LexicalTermClass::Integer)
        },
    ) {
        Ok(Ok(bounds_are_integers)) => bounds_are_integers,
        Ok(Err(rejection)) => {
            return selected_is_integer_3_exception(
                call,
                selected_is_integer_3_projection_exception(rejection),
            );
        }
        Err(rejection) => {
            return selected_is_integer_3_exception(
                call,
                selected_is_integer_3_access_exception(rejection),
            );
        }
    };
    if !bounds_are_integers {
        return selected_is_integer_3_exception(call, ExceptionSpec::Badarg);
    }

    let term_is_integer = match args.with_term_ref(0, |term| term.class()) {
        Ok(Ok(class)) => class == LexicalTermClass::Integer,
        Ok(Err(rejection)) => {
            return selected_is_integer_3_exception(
                call,
                selected_is_integer_3_projection_exception(rejection),
            );
        }
        Err(rejection) => {
            return selected_is_integer_3_exception(
                call,
                selected_is_integer_3_access_exception(rejection),
            );
        }
    };
    if !term_is_integer {
        return selected_is_integer_3_return_bool(call, args, false);
    }

    let lower_order = match args.with_term_ref_pair(1, 0, |lower, term| lower.total_cmp(term)) {
        Ok(Ok(order)) => order,
        Ok(Err(rejection)) => {
            return selected_is_integer_3_exception(
                call,
                selected_is_integer_3_projection_exception(rejection),
            );
        }
        Err(rejection) => {
            return selected_is_integer_3_exception(
                call,
                selected_is_integer_3_access_exception(rejection),
            );
        }
    };
    if !matches!(
        lower_order,
        std::cmp::Ordering::Less | std::cmp::Ordering::Equal
    ) {
        return selected_is_integer_3_return_bool(call, args, false);
    }

    let upper_order = match args.with_term_ref_pair(0, 2, |term, upper| term.total_cmp(upper)) {
        Ok(Ok(order)) => order,
        Ok(Err(rejection)) => {
            return selected_is_integer_3_exception(
                call,
                selected_is_integer_3_projection_exception(rejection),
            );
        }
        Err(rejection) => {
            return selected_is_integer_3_exception(
                call,
                selected_is_integer_3_access_exception(rejection),
            );
        }
    };
    selected_is_integer_3_return_bool(
        call,
        args,
        matches!(
            upper_order,
            std::cmp::Ordering::Less | std::cmp::Ordering::Equal
        ),
    )
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_is_integer_3_projection_exception(
    rejection: RegionSetTermProjectionRejection,
) -> ExceptionSpec {
    match rejection {
        RegionSetTermProjectionRejection::Allocation => ExceptionSpec::SystemLimit,
        RegionSetTermProjectionRejection::OwnerStorageMalformed
        | RegionSetTermProjectionRejection::TupleIndexOutOfBounds { .. }
        | RegionSetTermProjectionRejection::TraversalControlMismatch => ExceptionSpec::RustPanic,
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_is_integer_3_access_exception(rejection: BifArgAccessRejection) -> ExceptionSpec {
    match rejection {
        BifArgAccessRejection::Projection(RegionSetTermProjectionRejection::Allocation) => {
            ExceptionSpec::SystemLimit
        }
        BifArgAccessRejection::OutOfRange { .. }
        | BifArgAccessRejection::Resident(_)
        | BifArgAccessRejection::Projection(_)
        | BifArgAccessRejection::BackendInvariant => ExceptionSpec::RustPanic,
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_is_integer_3_return_bool<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    value: bool,
) -> NativeOutcome<'call> {
    match call.return_bool(args, value) {
        Ok(outcome) => outcome,
        Err(failure) => selected_is_integer_3_install_failure(call, failure),
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_is_integer_3_install_failure<'call>(
    call: &mut NativeCall<'call>,
    failure: NativeCallInstallRejection,
) -> NativeOutcome<'call> {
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
    selected_is_integer_3_exception(call, exception)
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_is_integer_3_exception<'call>(
    call: &mut NativeCall<'call>,
    exception: ExceptionSpec,
) -> NativeOutcome<'call> {
    call.raise(exception)
        .expect("a rejected is_integer/3 terminal leaves the exception terminal available")
}

/// Compare two integer `Term` values for the is_integer/3 range check.
///
/// Both `a` and `b` are guaranteed to be integers (Int or BigInt) by the
/// caller. The Repr::BigInt path uses `num_bigint::BigInt` ordering.

// ---------------------------------------------------------------------------
// erlang:is_record/1  (OTP 29.0+)
// ---------------------------------------------------------------------------

/// OTP's signed-small bounds on a 64-bit emulator.
///
/// DREAM's immediate integer representation is wider, so BIFs whose contract
/// tests OTP's `is_small` predicate must apply these numeric bounds rather
/// than relying on [`dreamvm_term::ReprView::Int`] alone.
const OTP_SMALL_MIN: i64 = -(1_i64 << 59);
const OTP_SMALL_MAX: i64 = (1_i64 << 59) - 1;

/// `erlang:is_record(Term) -> boolean()`
///
/// Returns `true` if `Term` is a native record (OTP 29 records concept);
/// `false` otherwise.
///
/// Native records are a distinct runtime family; ordinary tuple records do
/// not satisfy this unary predicate.
///
/// OTP source: `erts/emulator/beam/erl_bif_op.c::is_record_1`.
/// OTP spec: `is_record(Term) -> boolean() when Term :: term()`.

#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "erlang", name = "is_record", arity = 1, cost = 1)]
pub fn bif_is_record_1_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    selected_class_test(call, args, |class| {
        matches!(class, LexicalTermClass::NativeRecord { .. })
    })
}

// ---------------------------------------------------------------------------
// erlang:is_record/2
// ---------------------------------------------------------------------------

/// `erlang:is_record(Term, Tag) -> boolean()`
///
/// Raises `error:badarg` if `Tag` is not an atom. Returns `true` when `Term`
/// is a tuple of arity >= 1 whose first element is exactly `Tag` (the "weak"
/// tuple-record test: the record size cannot be verified), or a native record
/// whose definition name is `Tag`; `false` otherwise.
///
/// The compiler usually expands `is_record/2` to primitive tuple tests; the
/// value-producing BIF form survives where that is impossible (dynamic record
/// names). OTP 29's `erl_eval` uses that form, which makes this registration
/// load-bearing for the interactive shell.
///
/// OTP source: `erts/emulator/beam/erl_bif_op.c::is_record_2`.
/// Verified against OTP 29.0.5 via `apply(erlang, is_record, [...])`:
///   {foo,1,2}/foo -> true; {foo}/foo -> true; {bar,1}/foo -> false;
///   {}/foo -> false; foo/foo -> false; Tag=42 -> badarg.

/// Selected lexical `erlang:is_record/2` implementation.
///
/// OTP validates the tag atom before inspecting the subject. Tuple records
/// use the weak arity-at-least-one leading-tag test; native records match only
/// their canonical definition name.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "erlang", name = "is_record", arity = 2, cost = 1)]
pub fn bif_is_record_2_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    let tag = match selected_is_record_tag(args) {
        Ok(tag) => tag,
        Err(exception) => return selected_is_record_exception(call, exception),
    };
    let matched = match selected_is_record_access(args.with_term_ref(0, |term| {
        if term.tuple_arity()?.is_some() {
            return selected_tuple_record_matches(term, &tag, None);
        }
        Ok(term
            .native_record_identity()?
            .is_some_and(|(_, name)| name == tag))
    })) {
        Ok(matched) => matched,
        Err(exception) => return selected_is_record_exception(call, exception),
    };
    selected_is_record_return(call, args, matched)
}

// ---------------------------------------------------------------------------
// erlang:is_record/3
// ---------------------------------------------------------------------------

/// `erlang:is_record(Term, TagOrModule, SizeOrName) -> boolean()`
///
/// Raises `error:badarg` if `TagOrModule` is not an atom. The third argument
/// selects the test:
///
/// - small integer `Size`: tuple-record test -- `true` iff `Term` is a tuple
///   of exactly `Size` elements whose first element is `TagOrModule`. A
///   negative `Size` returns `false` (no tuple has negative arity), not
///   `badarg`.
/// - atom `Name`: native-record test (OTP 29) -- `true` iff `Term` is a native
///   record whose defining module is `TagOrModule` and whose definition name
///   is `Name`.
/// - anything else (float, bignum, ...): `badarg`.
///
/// OTP source: `erts/emulator/beam/erl_bif_op.c::is_record_3`.
/// Verified against OTP 29.0.5 via `apply(erlang, is_record, [...])`:
///   {foo,1,2}/foo/3 -> true; {foo,1,2}/foo/2 -> false; {foo}/foo/1 -> true;
///   {foo,1}/foo/some_atom -> false; {foo,1}/foo/-1 -> false;
///   {foo,1}/foo/1.0 -> badarg; {foo,1}/foo/<bignum> -> badarg;
///   Tag=42 (with valid size) -> badarg.

#[cfg(feature = "term-heap-kernel-migration")]
enum SelectedRecordThirdArgument {
    NativeName(Atom),
    TupleArity(i64),
    Invalid,
}

/// Selected lexical `erlang:is_record/3` implementation.
///
/// OTP validates the tag first, then classifies the third argument, and only
/// then inspects the subject. Atom selectors match native module and name;
/// signed OTP-small selectors match tuple arity and leading tag.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "erlang", name = "is_record", arity = 3, cost = 1)]
pub fn bif_is_record_3_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    let tag = match selected_is_record_tag(args) {
        Ok(tag) => tag,
        Err(exception) => return selected_is_record_exception(call, exception),
    };
    let selector = match selected_is_record_access(args.with_term_ref(2, |selector| {
        if let Some(name) = selector.as_atom()? {
            return Ok(SelectedRecordThirdArgument::NativeName(name));
        }
        Ok(match selector.as_small() {
            Some(arity) if (OTP_SMALL_MIN..=OTP_SMALL_MAX).contains(&arity) => {
                SelectedRecordThirdArgument::TupleArity(arity)
            }
            _ => SelectedRecordThirdArgument::Invalid,
        })
    })) {
        Ok(SelectedRecordThirdArgument::Invalid) => {
            return selected_is_record_exception(call, ExceptionSpec::Badarg);
        }
        Ok(selector) => selector,
        Err(exception) => return selected_is_record_exception(call, exception),
    };
    let matched = match selected_is_record_access(args.with_term_ref(0, |term| {
        match &selector {
            SelectedRecordThirdArgument::NativeName(name) => Ok(term
                .native_record_identity()?
                .is_some_and(|(module, record_name)| module == tag && record_name == *name)),
            SelectedRecordThirdArgument::TupleArity(arity) => {
                let Ok(arity) = usize::try_from(*arity) else {
                    return Ok(false);
                };
                selected_tuple_record_matches(term, &tag, Some(arity))
            }
            SelectedRecordThirdArgument::Invalid => unreachable!("invalid selector returned early"),
        }
    })) {
        Ok(matched) => matched,
        Err(exception) => return selected_is_record_exception(call, exception),
    };
    selected_is_record_return(call, args, matched)
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_is_record_tag(args: BifArgs<'_>) -> Result<Atom, ExceptionSpec> {
    selected_is_record_access(args.with_term_ref(1, |tag| tag.as_atom()))?
        .ok_or(ExceptionSpec::Badarg)
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_tuple_record_matches(
    term: TermRef<'_>,
    tag: &Atom,
    exact_arity: Option<usize>,
) -> Result<bool, RegionSetTermProjectionRejection> {
    let Some(arity) = term.tuple_arity()? else {
        return Ok(false);
    };
    if arity == 0 || exact_arity.is_some_and(|exact| exact != arity) {
        return Ok(false);
    }
    let Some(leading_tag) = term.with_tuple_element(0, |element| element.as_atom())? else {
        return Ok(false);
    };
    Ok(leading_tag?.as_ref() == Some(tag))
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_is_record_access<T>(
    result: Result<Result<T, RegionSetTermProjectionRejection>, BifArgAccessRejection>,
) -> Result<T, ExceptionSpec> {
    match result {
        Ok(Ok(value)) => Ok(value),
        Ok(Err(RegionSetTermProjectionRejection::Allocation))
        | Err(BifArgAccessRejection::Projection(RegionSetTermProjectionRejection::Allocation)) => {
            Err(ExceptionSpec::SystemLimit)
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
        ) => Err(ExceptionSpec::RustPanic),
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_is_record_return<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    matched: bool,
) -> NativeOutcome<'call> {
    match call.return_bool(args, matched) {
        Ok(outcome) => outcome,
        Err(failure) => selected_is_record_install_failure(call, failure),
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_is_record_install_failure<'call>(
    call: &mut NativeCall<'call>,
    failure: NativeCallInstallRejection,
) -> NativeOutcome<'call> {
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
    selected_is_record_exception(call, exception)
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_is_record_exception<'call>(
    call: &mut NativeCall<'call>,
    exception: ExceptionSpec,
) -> NativeOutcome<'call> {
    call.raise(exception)
        .expect("a rejected is_record terminal leaves the exception terminal available")
}
