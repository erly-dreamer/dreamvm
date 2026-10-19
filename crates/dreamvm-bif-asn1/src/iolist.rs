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

use dreamvm_bif_traits::{
    RegionSetListVisit, RegionSetTermWalkControl, RegionSetTermWalkEdge, RegionSetTermWalkVisit,
    TermRef, TermRefListItem, TermRefWalkEvent,
};

use dreamvm_term::RegionSetTermProjectionRejection;

/// Why selected lexical iolist projection failed.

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
pub(crate) fn flatten_iolist_ref(term: TermRef<'_>) -> Result<Vec<u8>, SelectedIolistFailure> {
    let mut out = Vec::new();
    let mut failure = None;
    let visit = term
        .walk_selected(|event| {
            if failure.is_some() {
                return RegionSetTermWalkControl::Stop;
            }
            let TermRefWalkEvent::Enter { edge, value } = event else {
                return RegionSetTermWalkControl::Skip;
            };
            match value.with_binary_bytes(|bytes| {
                if out.try_reserve(bytes.len()).is_err() {
                    Err(SelectedIolistFailure::Allocation)
                } else {
                    out.extend_from_slice(bytes);
                    Ok(())
                }
            }) {
                Ok(Some(Ok(()))) => RegionSetTermWalkControl::Skip,
                Ok(Some(Err(err))) => {
                    failure = Some(err);
                    RegionSetTermWalkControl::Stop
                }
                Ok(None) if value.is_nil() => RegionSetTermWalkControl::Skip,
                Ok(None) => {
                    if let Some(byte) = value.as_small() {
                        if !matches!(edge, RegionSetTermWalkEdge::ListHead) {
                            failure = Some(SelectedIolistFailure::Invalid);
                            return RegionSetTermWalkControl::Stop;
                        }
                        let Ok(byte) = u8::try_from(byte) else {
                            failure = Some(SelectedIolistFailure::Invalid);
                            return RegionSetTermWalkControl::Stop;
                        };
                        if out.try_reserve(1).is_err() {
                            failure = Some(SelectedIolistFailure::Allocation);
                            return RegionSetTermWalkControl::Stop;
                        }
                        out.push(byte);
                        return RegionSetTermWalkControl::Skip;
                    }
                    match value.with_cons(|_, _| ()) {
                        Ok(Some(())) => {
                            if matches!(
                                edge,
                                RegionSetTermWalkEdge::Root | RegionSetTermWalkEdge::ListHead
                            ) {
                                match prevalidate_iolist_spine(value) {
                                    Ok(()) => {}
                                    Err(error) => {
                                        failure = Some(error);
                                        return RegionSetTermWalkControl::Stop;
                                    }
                                }
                            }
                            RegionSetTermWalkControl::ListCell
                        }
                        Ok(None) => {
                            failure = Some(SelectedIolistFailure::Invalid);
                            RegionSetTermWalkControl::Stop
                        }
                        Err(rejection) => {
                            failure = Some(SelectedIolistFailure::Projection(rejection));
                            RegionSetTermWalkControl::Stop
                        }
                    }
                }
                Err(rejection) => {
                    failure = Some(SelectedIolistFailure::Projection(rejection));
                    RegionSetTermWalkControl::Stop
                }
            }
        })
        .map_err(SelectedIolistFailure::Projection)?;
    if let Some(failure) = failure {
        return Err(failure);
    }
    match visit {
        RegionSetTermWalkVisit::Complete { .. } => Ok(out),
        RegionSetTermWalkVisit::Stopped { .. } | RegionSetTermWalkVisit::Cycle { .. } => {
            Err(SelectedIolistFailure::Invalid)
        }
    }
}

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
        RegionSetListVisit::Proper { .. } | RegionSetListVisit::Improper { .. } => Ok(()),
        RegionSetListVisit::Stopped { .. } | RegionSetListVisit::Cycle { .. } => {
            Err(SelectedIolistFailure::Invalid)
        }
        RegionSetListVisit::Limit { .. } => Err(SelectedIolistFailure::Allocation),
    }
}
