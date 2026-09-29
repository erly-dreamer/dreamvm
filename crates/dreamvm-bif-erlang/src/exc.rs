//! Exception-raising BIFs: `error/1,2,3`, `throw/1`, and `exit/1`.
//!
//! Selected calls retain the original resident reason and unwind from the
//! caller's frame. `error/2,3` may also replace that frame's arity with the
//! supplied argument list.

#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_bif_traits::{
    BifArgAccessRejection, BifArgs, ExceptionSpec, NativeCall, NativeCallInstallRejection,
    NativeOutcome, NativePinned, TermRef, TermRefListItem, TermRefListVisit,
};
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_error::Class;
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_term::{LexicalTermClass, RegionSetTermProjectionRejection};

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_raise_value<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    class: Class,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    call.raise_user(args, class, 0, None, None, false)
        .expect("one original reason installs a caller-frame exception")
}

/// Raise the original reason and retain `Args` only when OTP would display
/// it in the caller's top stacktrace frame.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "erlang", name = "error", arity = 2, cost = 1)]
pub fn bif_error_2_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let display_args = match args.with_term_ref(1, |value| value.class()) {
        Ok(Ok(class)) => matches!(class, LexicalTermClass::ListCell | LexicalTermClass::Nil),
        Ok(Err(RegionSetTermProjectionRejection::Allocation))
        | Err(BifArgAccessRejection::Projection(RegionSetTermProjectionRejection::Allocation)) => {
            return selected_raise_read_failure(call, true);
        }
        _ => return selected_raise_read_failure(call, false),
    };
    call.raise_user(args, Class::Error, 0, display_args.then_some(1), None, true)
        .expect("original reason and optional Args install a caller-frame exception")
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_error_info_row(row: TermRef<'_>) -> Result<bool, RegionSetTermProjectionRejection> {
    if row.tuple_arity()? != Some(2) {
        return Ok(false);
    }
    let tag = row
        .with_tuple_element(0, |value| value.as_atom())?
        .transpose()?
        .flatten();
    if !tag.is_some_and(|tag| tag.as_str() == "error_info") {
        return Ok(false);
    }
    let value = row
        .with_tuple_element(1, |value| value.class())?
        .transpose()?;
    Ok(matches!(value, Some(LexicalTermClass::Map { .. })))
}

/// OTP accepts only a proper list of valid `{error_info, Map}` rows. A later
/// invalid row clears an earlier candidate; the final valid map wins.
#[cfg(feature = "term-heap-kernel-migration")]
fn selected_error_info_index(
    options: TermRef<'_>,
) -> Result<Option<usize>, RegionSetTermProjectionRejection> {
    let mut last = None;
    let mut next = 0;
    let mut row_failure = None;
    let visit = options.visit_list(usize::MAX, |item| match item {
        TermRefListItem::Element(row) => match selected_error_info_row(row) {
            Ok(true) => {
                last = Some(next);
                next += 1;
                true
            }
            Ok(false) => false,
            Err(failure) => {
                row_failure = Some(failure);
                false
            }
        },
        TermRefListItem::ImproperTail(_) => false,
    })?;
    if let Some(failure) = row_failure {
        return Err(failure);
    }
    Ok(matches!(visit, TermRefListVisit::Proper { .. })
        .then_some(last)
        .flatten())
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_raise_read_failure<'call>(
    call: &mut NativeCall<'call>,
    allocation: bool,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    call.raise(if allocation {
        ExceptionSpec::SystemLimit
    } else {
        ExceptionSpec::RustPanic
    })
    .expect("a failed lexical read admits one terminal")
}

/// Raise `error:Reason` with OTP's last valid EEP-54 map on the caller frame.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "erlang", name = "error", arity = 3, cost = 1)]
pub fn bif_error_3_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let display_args = match args.with_term_ref(1, |value| value.class()) {
        Ok(Ok(class)) => matches!(class, LexicalTermClass::ListCell | LexicalTermClass::Nil),
        Ok(Err(failure)) if matches!(failure, RegionSetTermProjectionRejection::Allocation) => {
            return selected_raise_read_failure(call, true);
        }
        Err(BifArgAccessRejection::Projection(RegionSetTermProjectionRejection::Allocation)) => {
            return selected_raise_read_failure(call, true);
        }
        _ => return selected_raise_read_failure(call, false),
    };
    let candidate = match args.with_term_ref(2, selected_error_info_index) {
        Ok(Ok(candidate)) => candidate,
        Ok(Err(RegionSetTermProjectionRejection::Allocation))
        | Err(BifArgAccessRejection::Projection(RegionSetTermProjectionRejection::Allocation)) => {
            return selected_raise_read_failure(call, true);
        }
        _ => return selected_raise_read_failure(call, false),
    };
    let error_info_pin = if let Some(candidate) = candidate {
        // The first pass validated the entire proper list. The second pass
        // borrows just its selected map while `NativeCall` pins that source.
        let mut next = 0;
        let mut captured: Option<
            Result<
                Option<Result<NativePinned<'call>, NativeCallInstallRejection>>,
                RegionSetTermProjectionRejection,
            >,
        > = None;
        let scan = args.with_term_ref(2, |options| {
            options.visit_list(usize::MAX, |item| match item {
                TermRefListItem::Element(row) if next == candidate => {
                    captured = Some(row.with_tuple_element(1, |value| call.pin(value)));
                    false
                }
                TermRefListItem::Element(_) => {
                    next += 1;
                    true
                }
                TermRefListItem::ImproperTail(_) => false,
            })
        });
        match (scan, captured) {
            (Ok(Ok(TermRefListVisit::Stopped { .. })), Some(Ok(Some(Ok(pin))))) => Some(pin),
            (Ok(Err(RegionSetTermProjectionRejection::Allocation)), _)
            | (
                Err(BifArgAccessRejection::Projection(
                    RegionSetTermProjectionRejection::Allocation,
                )),
                _,
            )
            | (_, Some(Err(RegionSetTermProjectionRejection::Allocation)))
            | (_, Some(Ok(Some(Err(NativeCallInstallRejection::Allocation))))) => {
                return selected_raise_read_failure(call, true);
            }
            _ => return selected_raise_read_failure(call, false),
        }
    } else {
        None
    };
    call.raise_user(
        args,
        Class::Error,
        0,
        display_args.then_some(1),
        error_info_pin,
        true,
    )
    .expect("original reason, Args, and optional EEP-54 map install once")
}

/// Raise the original resident reason with the live BEAM caller as top frame.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "erlang", name = "error", arity = 1, cost = 1)]
pub fn bif_error_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_raise_value(call, args, Class::Error)
}

/// Raise the original resident throw value without a synthetic BIF frame.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "erlang", name = "throw", arity = 1, cost = 1)]
pub fn bif_throw_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_raise_value(call, args, Class::Throw)
}

/// Raise the original resident exit reason without a synthetic BIF frame.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "erlang", name = "exit", arity = 1, cost = 1)]
pub fn bif_exit_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_raise_value(call, args, Class::Exit)
}

/// Keep OTP's genuine `erlang:nif_error/1` frame and original reason.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "erlang", name = "nif_error", arity = 1, cost = 1)]
pub fn bif_nif_error_1_selected<'call>(
    call: &mut NativeCall<'call>,
    _args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    call.raise(ExceptionSpec::NifError)
        .expect("one original reason installs a genuine BIF exception")
}

/// Keep OTP's genuine `erlang:nif_error/2` frame with both arguments.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "erlang", name = "nif_error", arity = 2, cost = 1)]
pub fn bif_nif_error_2_selected<'call>(
    call: &mut NativeCall<'call>,
    _args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    call.raise(ExceptionSpec::NifError)
        .expect("original reason and Args install a genuine BIF exception")
}
