//! `iolist()` flattening shared by the decode and PER BIFs.
//!
//! `decode_ber_tlv/1` and `encode_per_complete/1` both inspect their argument
//! the way OTP's NIF does, transparently flattening an arbitrarily-nested
//! `iolist()` into a contiguous byte buffer. `encode_ber_tlv/1` takes a
//! `{Tag, Value}` term, not an iolist, so it does not use this helper.
//!
//! `iolist()` grammar (per `erlang:iolist_to_binary/1`): a `binary()` is
//! iolist-flattenable; an `iolist()` is a (possibly improper) list whose
//! elements are each a `byte()` (`0..=255`), a `binary()`, or a nested
//! `iolist()`, and whose tail is `[]`, a `binary()`, or a further `iolist()`.
//! Anything outside this grammar (a non-byte integer, an atom, a float, a
//! tuple, etc.) cannot be flattened; OTP returns `badarg` in that case, which
//! the caller surfaces.

#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_bif_traits::{
    TermRef, TermRefListItem, TermRefListVisit, TermRefWalkControl, TermRefWalkEdge,
    TermRefWalkEvent, TermRefWalkVisit,
};
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_term::RegionSetTermProjectionRejection;
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_term::{ReprView, Term};

/// Flatten an `iolist()`/`binary()` term into a contiguous byte vector.
///
/// Returns `None` when the term is not iolist-flattenable, mirroring
/// `enif_inspect_iolist_as_binary` returning false (the NIF then yields
/// `badarg`).
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub(crate) fn flatten_iolist(term: &Term) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    match term.view() {
        ReprView::Binary(v) => {
            out.extend_from_slice(v);
            Some(out)
        }
        ReprView::Nil | ReprView::Cons(_, _) => {
            append_iolist(term, &mut out)?;
            Some(out)
        }
        _ => None,
    }
}

/// Why selected lexical iolist projection failed.
#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SelectedIolistFailure {
    /// The resident value is not an iolist.
    Invalid,
    /// The selected resident graph rejected a semantic projection.
    Projection(RegionSetTermProjectionRejection),
    /// Host scratch could not reserve the flattened bytes.
    Allocation,
}

/// Flatten one selected lexical iolist without retaining a resident handle.
#[cfg(feature = "term-heap-kernel-migration")]
pub(crate) fn flatten_iolist_ref(term: TermRef<'_>) -> Result<Vec<u8>, SelectedIolistFailure> {
    let mut out = Vec::new();
    let mut failure = None;
    let visit = term
        .walk_selected(|event| {
            if failure.is_some() {
                return TermRefWalkControl::Stop;
            }
            let TermRefWalkEvent::Enter { edge, value } = event else {
                return TermRefWalkControl::Skip;
            };
            match value.as_binary_bytes() {
                Ok(Some(bytes)) => {
                    if out.try_reserve(bytes.len()).is_err() {
                        failure = Some(SelectedIolistFailure::Allocation);
                        return TermRefWalkControl::Stop;
                    }
                    out.extend_from_slice(&bytes);
                    TermRefWalkControl::Skip
                }
                Ok(None) if value.is_nil() => TermRefWalkControl::Skip,
                Ok(None) => {
                    if let Some(byte) = value.as_small() {
                        if !matches!(edge, TermRefWalkEdge::ListHead) {
                            failure = Some(SelectedIolistFailure::Invalid);
                            return TermRefWalkControl::Stop;
                        }
                        let Ok(byte) = u8::try_from(byte) else {
                            failure = Some(SelectedIolistFailure::Invalid);
                            return TermRefWalkControl::Stop;
                        };
                        if out.try_reserve(1).is_err() {
                            failure = Some(SelectedIolistFailure::Allocation);
                            return TermRefWalkControl::Stop;
                        }
                        out.push(byte);
                        return TermRefWalkControl::Skip;
                    }
                    match value.with_cons(|_, _| ()) {
                        Ok(Some(())) => {
                            if matches!(edge, TermRefWalkEdge::Root | TermRefWalkEdge::ListHead) {
                                match prevalidate_iolist_spine(value) {
                                    Ok(()) => {}
                                    Err(error) => {
                                        failure = Some(error);
                                        return TermRefWalkControl::Stop;
                                    }
                                }
                            }
                            TermRefWalkControl::ListCell
                        }
                        Ok(None) => {
                            failure = Some(SelectedIolistFailure::Invalid);
                            TermRefWalkControl::Stop
                        }
                        Err(rejection) => {
                            failure = Some(SelectedIolistFailure::Projection(rejection));
                            TermRefWalkControl::Stop
                        }
                    }
                }
                Err(rejection) => {
                    failure = Some(SelectedIolistFailure::Projection(rejection));
                    TermRefWalkControl::Stop
                }
            }
        })
        .map_err(SelectedIolistFailure::Projection)?;
    if let Some(failure) = failure {
        return Err(failure);
    }
    match visit {
        TermRefWalkVisit::Complete { .. } => Ok(out),
        TermRefWalkVisit::Stopped { .. } | TermRefWalkVisit::Cycle { .. } => {
            Err(SelectedIolistFailure::Invalid)
        }
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn prevalidate_iolist_spine(term: TermRef<'_>) -> Result<(), SelectedIolistFailure> {
    let mut tail_failure = None;
    let visit = term
        .visit_list(usize::MAX, |item| match item {
            TermRefListItem::Element(_) => true,
            TermRefListItem::ImproperTail(tail) => match tail.with_binary_bytes(|_| ()) {
                Ok(Some(())) => true,
                Ok(None) => {
                    tail_failure = Some(SelectedIolistFailure::Invalid);
                    false
                }
                Err(error) => {
                    tail_failure = Some(SelectedIolistFailure::Projection(error));
                    false
                }
            },
        })
        .map_err(SelectedIolistFailure::Projection)?;
    if let Some(failure) = tail_failure {
        return Err(failure);
    }
    match visit {
        TermRefListVisit::Proper { .. } | TermRefListVisit::Improper { .. } => Ok(()),
        TermRefListVisit::Stopped { .. } | TermRefListVisit::Cycle { .. } => {
            Err(SelectedIolistFailure::Invalid)
        }
        TermRefListVisit::Limit { .. } => Err(SelectedIolistFailure::Allocation),
    }
}

/// Walk an `iolist()` spine, appending element bytes. The list may be
/// improper: a non-`Nil` tail must itself be a `binary()` or further iolist.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn append_iolist(list: &Term, out: &mut Vec<u8>) -> Option<()> {
    let mut cursor = list;
    loop {
        match cursor.view() {
            ReprView::Nil => return Some(()),
            ReprView::Cons(cell_h, cell_t) => {
                let (head, tail) = (cell_h, cell_t);
                append_elem(head, out)?;
                cursor = tail;
            }
            // Improper tail: a binary terminates the list.
            ReprView::Binary(v) => {
                out.extend_from_slice(v);
                return Some(());
            }
            _ => return None,
        }
    }
}

/// Append a single `iolist()` element: a `byte()`, a `binary()`, or a nested
/// `iolist()`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn append_elem(elem: &Term, out: &mut Vec<u8>) -> Option<()> {
    match elem.view() {
        ReprView::Int(n) if (0..=255).contains(&n) => {
            out.push(n as u8);
            Some(())
        }
        ReprView::Binary(v) => {
            out.extend_from_slice(v);
            Some(())
        }
        ReprView::Nil | ReprView::Cons(_, _) => append_iolist(elem, out),
        _ => None,
    }
}

#[cfg(all(test, not(feature = "term-heap-kernel-migration")))]
mod tests {
    use super::*;

    #[test]
    fn bare_binary() {
        let t = Term::binary(vec![1, 2, 3]);
        assert_eq!(flatten_iolist(&t), Some(vec![1, 2, 3]));
    }

    #[test]
    fn nested_list_of_bytes_and_binaries() {
        // [1, 1, [1, 1], <<1,1,1,1>>]
        let inner = list(vec![Term::int(1), Term::int(1)]);
        let t = list(vec![
            Term::int(1),
            Term::int(1),
            inner,
            Term::binary(vec![1, 1, 1, 1]),
        ]);
        assert_eq!(flatten_iolist(&t), Some(vec![1, 1, 1, 1, 1, 1, 1, 1]));
    }

    #[test]
    fn improper_tail_binary_allowed() {
        // [1 | <<2>>] -> [1, 2]
        let t = Term::cons(Term::int(1), Term::binary(vec![2]));
        assert_eq!(flatten_iolist(&t), Some(vec![1, 2]));
    }

    #[test]
    fn out_of_range_int_rejected() {
        let t = list(vec![Term::int(1), Term::int(256)]);
        assert_eq!(flatten_iolist(&t), None);
    }

    #[test]
    fn improper_tail_int_rejected() {
        // [1 | 2] is not flattenable.
        let t = Term::cons(Term::int(1), Term::int(2));
        assert_eq!(flatten_iolist(&t), None);
    }

    #[test]
    fn non_iolist_rejected() {
        assert_eq!(flatten_iolist(&Term::int(5)), None);
    }

    fn list(items: Vec<Term>) -> Term {
        let mut t = Term::nil();
        for item in items.into_iter().rev() {
            t = Term::cons(item, t);
        }
        t
    }
}
