//! Comparison BIFs: `==/2`, `=:=/2`, `</2`, `>/2`, `=</2`, `>=/2`, `/=/2`, `=/=/2`.
//!
//! BEAM has two equality operators with different type coercion rules:
//!
//! - `=:=` (exact equality): same type AND same value; `1 =:= 1.0` is `false`.
//! - `==` (structural equality): numeric coercion; `1 == 1.0` is `true`.
//!
//! Equality and ordering decide inside the calling immutable borrow without
//! comparison continuations or traversal reduction charges.

use std::cmp::Ordering;

use dreamvm_bif_traits::{BifArgs, NativeCall, NativeCallInstallRejection, TermRef};

// Equality completes under the argument pair's immutable owner borrow.
fn equality<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    compare: for<'a> fn(
        TermRef<'a>,
        TermRef<'a>,
    ) -> Result<bool, dreamvm_term::RegionSetTermProjectionRejection>,
    negate: bool,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let equal = match args.with_term_ref_pair(0, 1, compare) {
        Ok(Ok(equal)) => equal,
        Ok(Err(dreamvm_term::RegionSetTermProjectionRejection::Allocation)) => {
            return call
                .raise(dreamvm_bif_traits::ExceptionSpec::SystemLimit)
                .expect("equality stack refusal leaves the exception terminal available");
        }
        _ => {
            return call
                .raise(dreamvm_bif_traits::ExceptionSpec::RustPanic)
                .expect("invalid equality operands leave the exception terminal available");
        }
    };
    call.return_bool(args, equal != negate)
        .unwrap_or_else(|failure| install_failure(call, failure))
}

#[dreamvm_bif_macro::bif(module = "erlang", name = "==", arity = 2, cost = 1)]
pub fn bif_eq_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    equality(
        call,
        args,
        |left, right| left.equivalent_equal(right),
        false,
    )
}

#[dreamvm_bif_macro::bif(module = "erlang", name = "=:=", arity = 2, cost = 1)]
pub fn bif_exact_eq_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    equality(call, args, |left, right| left.exact_equal(right), false)
}

#[dreamvm_bif_macro::bif(module = "erlang", name = "/=", arity = 2, cost = 1)]
pub fn bif_ne_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    equality(call, args, |left, right| left.equivalent_equal(right), true)
}

#[dreamvm_bif_macro::bif(module = "erlang", name = "=/=", arity = 2, cost = 1)]
pub fn bif_exact_ne_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    equality(call, args, |left, right| left.exact_equal(right), true)
}

/// Decide one order before publishing any call terminal.
fn order<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    exact: bool,
) -> Result<Ordering, dreamvm_bif_traits::NativeOutcome<'call>> {
    match args.with_term_ref_pair(0, 1, |left, right| {
        if exact {
            left.total_cmp(right)
        } else {
            left.arithmetic_cmp(right)
        }
    }) {
        Ok(Ok(order)) => Ok(order),
        Ok(Err(dreamvm_term::RegionSetTermProjectionRejection::Allocation)) => Err(call
            .raise(dreamvm_bif_traits::ExceptionSpec::SystemLimit)
            .expect("ordering scratch refusal preserves the exception terminal")),
        _ => Err(call
            .raise(dreamvm_bif_traits::ExceptionSpec::RustPanic)
            .expect("invalid ordering operands preserve the exception terminal")),
    }
}

fn predicate<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    test: fn(Ordering) -> bool,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let order = match order(call, args, false) {
        Ok(order) => order,
        Err(outcome) => return outcome,
    };
    call.return_bool(args, test(order))
        .unwrap_or_else(|failure| install_failure(call, failure))
}

pub(crate) fn extremum<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    maximum: bool,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let order = match order(call, args, false) {
        Ok(order) => order,
        Err(outcome) => return outcome,
    };
    // OTP max_2/min_2 keep the first argument on arithmetic ties.
    let second = if maximum {
        order == Ordering::Less
    } else {
        order == Ordering::Greater
    };
    call.return_argument(args, usize::from(second))
        .unwrap_or_else(|failure| install_failure(call, failure))
}

pub(crate) fn total_order<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let order = match order(call, args, true) {
        Ok(order) => order,
        Err(outcome) => return outcome,
    };
    let value = match order {
        Ordering::Less => -1,
        Ordering::Equal => 0,
        Ordering::Greater => 1,
    };
    call.return_small(args, value)
        .unwrap_or_else(|failure| install_failure(call, failure))
}

#[dreamvm_bif_macro::bif(module = "erlang", name = "<", arity = 2, cost = 1)]
pub fn bif_lt_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    predicate(call, args, |order| order == Ordering::Less)
}

#[dreamvm_bif_macro::bif(module = "erlang", name = ">", arity = 2, cost = 1)]
pub fn bif_gt_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    predicate(call, args, |order| order == Ordering::Greater)
}

#[dreamvm_bif_macro::bif(module = "erlang", name = "=<", arity = 2, cost = 1)]
pub fn bif_lte_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    predicate(call, args, |order| order != Ordering::Greater)
}

#[dreamvm_bif_macro::bif(module = "erlang", name = ">=", arity = 2, cost = 1)]
pub fn bif_gte_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    predicate(call, args, |order| order != Ordering::Less)
}

fn install_failure<'call>(
    call: &mut NativeCall<'call>,
    failure: NativeCallInstallRejection,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    use dreamvm_bif_traits::ExceptionSpec;
    use dreamvm_term::RegionSetTermBuildRejection;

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
    call.raise(exception)
        .expect("comparison result refusal preserves the exception terminal")
}
