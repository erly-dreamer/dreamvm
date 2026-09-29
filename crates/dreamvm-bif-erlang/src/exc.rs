//! Exception-raising BIFs: `error/1`, `error/2`, `throw/1`, `exit/1`.
//!
//! Each always returns `Err(Exception)`. The interpreter's dispatch loop
//! receives the `Exception` and initiates stack unwinding. `error/2` takes a
//! second `Args` argument that only shapes the stacktrace's top frame; the
//! reason visible to `try`/`catch` is the first argument, identical to
//! `error/1`.
//!
//! ## Exception classes
//!
//! OTP's three raising BIFs differ only in the exception class they set on
//! the process before unwinding:
//!   Sets `fvalue` and raises `EXC_THROWN` (class Throw).

#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_bif_traits::{
    BifArgAccessRejection, BifArgs, ExceptionSpec, NativeCall, NativeCallInstallRejection,
    NativeOutcome, NativePinned, TermRef, TermRefListItem, TermRefListVisit,
};
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_error::Class;
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_error::Exception;
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_term::Term;
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_term::{LexicalTermClass, RegionSetTermProjectionRejection};

// ---------------------------------------------------------------------------
// erlang:error/1
// ---------------------------------------------------------------------------

/// `erlang:error/1` -- raises `error:Reason`.
///
/// Always returns `Err`. The caller is the interpreter dispatch loop; it
/// receives the `Exception` and initiates unwinding.
///
/// OTP source: `bif.c` line 1426 (`error_1`). Sets `fvalue = BIF_ARG_1`
/// and raises `EXC_ERROR` (class Error, flags `EXF_SAVETRACE | EXF_LOG`).
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "erlang", name = "error", arity = 1, cost = 1)]
pub fn bif_error(reason: Term) -> Result<Term, Exception> {
    Err(Exception::error(reason))
}

// ---------------------------------------------------------------------------
// erlang:error/2
// ---------------------------------------------------------------------------

/// `erlang:error/2` -- raises `error:Reason`, like `error/1`, except that
/// `Args` is the argument list associated with the current function in the
/// stacktrace's top frame.
///
/// Always returns `Err`. The reason term visible to `try`/`catch` is exactly
/// `Reason`: OTP stores `{Reason, Args}` in `fvalue` under the `EXF_ARGLIST`
/// flag, but `build_stacktrace` immediately splits it back apart -- the
/// caught reason is `tp[1]` (`Reason`) and `tp[2]` (`Args`) is handed to
/// `save_stacktrace` as the top frame's argument list. So a `catch` observing
/// the reason sees `error:Reason`, identical to `error/1`.
///
/// `Args` is expected to be a list (the current function's arguments) or the
/// atom `none` (use the calling function's arity instead). Either way it only
/// shapes the stacktrace, not the reason.
///
/// `Exception::error_2` records `Args` as `top_frame_args` under the
/// `EXF_ARGLIST` flag; the interpreter's stacktrace builder substitutes it for
/// the function arity in the innermost frame, so `process_info(P,
/// current_stacktrace)` and a caught `__STACKTRACE__` show `{M, F, Args, Loc}`
/// rather than `{M, F, Arity, Loc}`, matching OTP.
///
/// OTP source: `bif.c` line 1438 (`error_2`). Sets
/// `fvalue = TUPLE2(Reason, Args)` and raises `EXC_ERROR_2`
/// (`EXC_ERROR | EXF_ARGLIST`, `error.h` line 122). The arglist split happens
/// in `beam_common.c:477-494` (`save_stacktrace`) and the substitution in
/// `beam_common.c:1247-1252` (`build_stacktrace`).
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "erlang", name = "error", arity = 2, cost = 1)]
pub fn bif_error_2(reason: Term, args: Term) -> Result<Term, Exception> {
    Err(Exception::error_2(reason, args))
}

// ---------------------------------------------------------------------------
// erlang:error/3
// ---------------------------------------------------------------------------

/// `erlang:error/3` -- raises `error:Reason` with `Args` shaping the
/// stacktrace's top frame and `Options` carrying EEP-54 metadata.
///
/// Identical semantics to [`bif_error_2`] from the perspective of a
/// `try`/`catch`: the caught reason is `Reason`, the top stacktrace frame
/// shows `Args`. When `Options` is a proper list containing
/// `{error_info, #{...}}`, the map is extracted and stored on the exception
/// so `build_stacktrace` can prepend `{error_info, Map}` to the top frame's
/// Extra proplist, per EEP-54 (OTP 24+).
///
/// If `Options` is empty, an improper list, or contains no valid
/// `{error_info, Map}` entry where the value is a map, the behaviour falls
/// back to `error/2` (no error_info in the stacktrace). This matches OTP's
/// `bif.c:1475-1491` which invalidates `error_info` and falls through to
/// `EXC_ERROR_2` when the option list is improper or the value is not a map.
///
/// OTP source: `bif.c:1452-1492` (`error_3`). With a valid `{error_info, Map}`
/// sets `fvalue = TUPLE3(Reason, Args, Map)` and raises `EXC_ERROR_3`
/// (`EXC_ERROR | EXF_ARGLIST | EXF_HAS_EXT_INFO`, `error.h:126`).
/// `save_stacktrace` (`beam_common.c:1030-1051`) repackages the map into
/// `c_p->ftrace = {StackBig, Args, [{error_info, Map}]}`.
/// `build_stacktrace` (`beam_common.c:1253,1285`) feeds the proplist as the
/// `loc` argument for the top frame only, producing
/// `{M, F, Args, [{error_info, Map}]}`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "erlang", name = "error", arity = 3, cost = 1)]
pub fn bif_error_3(reason: Term, call_args: Term, options: Term) -> Result<Term, Exception> {
    // Walk the options list looking for `{error_info, Map}`.
    // OTP: bif.c:1457-1478 iterates the list; for each element that is a
    // 2-tuple with tag `error_info` and a map value, it captures the map and
    // advances.  An improper list or a non-map value invalidates the capture.
    let error_info = extract_error_info(&options);
    match error_info {
        Some(map) => Err(Exception::error_3(reason, call_args, map)),
        None => Err(Exception::error_2(reason, call_args)),
    }
}

/// Walk `options` (expected to be `[{error_info, Map}]`) and return the map
/// term if a valid `{error_info, #{...}}` entry is found in a proper list.
///
/// Returns `None` when `options` is the empty list, an improper list, or
/// contains no `{error_info, Map}` entry with a map-typed value.
///
/// OTP reference: `bif.c:1457-1478` (`error_3`).
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn extract_error_info(options: &Term) -> Option<Term> {
    use dreamvm_term::ReprView;
    let mut cursor = options;
    let mut result: Option<Term> = None;

    loop {
        match cursor.view() {
            ReprView::Nil => break,
            ReprView::Cons(pair_h, pair_t) => {
                let head = &pair_h;
                // Each element must be a 2-tuple `{error_info, Map}`.
                if let ReprView::Tuple(elems) = head.view()
                    && elems.len() == 2
                    && let ReprView::Atom(tag) = elems[0].view()
                    && tag.atom().as_str() == "error_info"
                    && elems[1].is_map()
                {
                    result = Some(elems[1].clone());
                }
                cursor = pair_t;
            }
            // Improper list: invalidate any candidate found so far, per OTP.
            _ => {
                result = None;
                break;
            }
        }
    }

    result
}

// ---------------------------------------------------------------------------
// erlang:throw/1
// ---------------------------------------------------------------------------

/// `erlang:throw/1` -- raises `throw:Value`.
///
/// Always returns `Err`. If the throw escapes all catch frames, the
/// interpreter promotes it to `error:{nocatch, Value}` per
/// `beam_common.c:512-515`.
///
/// OTP source: `bif.c` line 4122 (`throw_1`). Sets `fvalue = BIF_ARG_1`
/// and raises `EXC_THROWN` (class Throw, flags `EXF_SAVETRACE | EXF_THROWN`).
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "erlang", name = "throw", arity = 1, cost = 1)]
pub fn bif_throw(value: Term) -> Result<Term, Exception> {
    Err(Exception::throw(value))
}

// ---------------------------------------------------------------------------
// erlang:exit/1
// ---------------------------------------------------------------------------

/// `erlang:exit/1` -- raises `exit:Reason`.
///
/// Always returns `Err`. This is the in-process exit; it does not send exit
/// signals to linked processes (that is the scheduler's concern at v0.2+).
///
/// OTP source: `bif.c` line 1526 (`exit_1`). Sets `fvalue = BIF_ARG_1`
/// and raises `EXC_EXIT` (class Exit, flags `EXF_SAVETRACE`; no `EXF_LOG`).
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "erlang", name = "exit", arity = 1, cost = 1)]
pub fn bif_exit(reason: Term) -> Result<Term, Exception> {
    Err(Exception::exit(reason))
}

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

#[cfg(all(test, not(feature = "term-heap-kernel-migration")))]
mod tests {
    use super::*;
    use dreamvm_term::{SortedMap, Term};

    // -----------------------------------------------------------------------
    // extract_error_info
    // -----------------------------------------------------------------------

    /// Empty list -> no error_info.
    #[test]
    fn extract_error_info_empty_list_returns_none() {
        assert_eq!(extract_error_info(&Term::nil()), None);
    }

    /// Improper list (non-nil tail) -> None, even if a good entry was seen.
    ///
    /// OTP: `bif.c:1475-1477` -- when `is_not_nil(list)` after the loop,
    /// `error_info` is invalidated.
    #[test]
    fn extract_error_info_improper_list_returns_none() {
        let map = Term::map_from_sorted_map(SortedMap::new(vec![]));
        let ei_atom = Term::atom(erly_symbols::Atom::from_utf8(b"error_info").unwrap());
        let good_entry = Term::tuple(vec![ei_atom, map]);
        // [{error_info, #{}} | not_a_list]  -- improper tail
        let improper = Term::cons(good_entry, Term::int(99));
        assert_eq!(extract_error_info(&improper), None);
    }

    /// A non-map value for error_info is not captured.
    ///
    /// OTP: `bif.c:1469-1471` -- `if (is_not_map(error_info)) { break; }`.
    #[test]
    fn extract_error_info_non_map_value_returns_none() {
        let ei_atom = Term::atom(erly_symbols::Atom::from_utf8(b"error_info").unwrap());
        let not_a_map = Term::int(42);
        let entry = Term::tuple(vec![ei_atom, not_a_map]);
        let list = Term::cons(entry, Term::nil());
        assert_eq!(extract_error_info(&list), None);
    }

    /// A well-formed `[{error_info, #{}}]` list -> returns the map.
    ///
    /// OTP: `bif.c:1480` -- `if (is_value(error_info))` branches to EXC_ERROR_3.
    #[test]
    fn extract_error_info_valid_entry_returns_map() {
        let map = Term::map_from_sorted_map(SortedMap::new(vec![]));
        let ei_atom = Term::atom(erly_symbols::Atom::from_utf8(b"error_info").unwrap());
        let entry = Term::tuple(vec![ei_atom, map.clone()]);
        let list = Term::cons(entry, Term::nil());
        assert_eq!(extract_error_info(&list), Some(map));
    }

    // -----------------------------------------------------------------------
    // bif_error_3 dispatch
    // -----------------------------------------------------------------------

    /// No options (empty list) -> falls back to error/2 (no error_info field).
    #[test]
    fn error_3_no_options_behaves_as_error_2() {
        let reason = Term::atom(erly_symbols::Atom::from_utf8(b"badarg").unwrap());
        let args = Term::nil();
        let exc = bif_error_3_inner(reason, args, Term::nil()).unwrap_err();
        assert!(
            exc.top_frame_error_info.is_none(),
            "no error_info should be set for empty options"
        );
        assert!(exc.flags.bits() & dreamvm_error::ExceptionFlags::FLAG_HAS_EXT_INFO == 0);
    }

    /// Valid `[{error_info, Map}]` -> EXC_ERROR_3 path: error_info captured,
    /// EXF_ARGLIST + EXF_HAS_EXT_INFO set.
    #[test]
    fn error_3_with_error_info_map_captured_in_exception() {
        let reason = Term::atom(erly_symbols::Atom::from_utf8(b"badarg").unwrap());
        let args = Term::nil();
        let map = Term::map_from_sorted_map(SortedMap::new(vec![]));
        let ei_atom = Term::atom(erly_symbols::Atom::from_utf8(b"error_info").unwrap());
        let entry = Term::tuple(vec![ei_atom, map.clone()]);
        let options = Term::cons(entry, Term::nil());

        let exc = bif_error_3_inner(reason, args, options).unwrap_err();
        assert_eq!(
            exc.top_frame_error_info.as_deref(),
            Some(&map),
            "error_info map must be captured on the exception"
        );
        assert!(exc.flags.is_arglist(), "EXF_ARGLIST must be set");
        assert!(
            exc.flags.bits() & dreamvm_error::ExceptionFlags::FLAG_HAS_EXT_INFO != 0,
            "EXF_HAS_EXT_INFO must be set"
        );
    }

    /// Improper options list -> falls back to error/2 semantics.
    #[test]
    fn error_3_improper_options_behaves_as_error_2() {
        let reason = Term::atom(erly_symbols::Atom::from_utf8(b"badarg").unwrap());
        let args = Term::nil();
        // Not even a list: a bare atom as options.
        let bad_options = Term::atom(erly_symbols::Atom::from_utf8(b"anything").unwrap());
        let exc = bif_error_3_inner(reason, args, bad_options).unwrap_err();
        assert!(exc.top_frame_error_info.is_none());
        assert!(exc.flags.bits() & dreamvm_error::ExceptionFlags::FLAG_HAS_EXT_INFO == 0);
    }
}
