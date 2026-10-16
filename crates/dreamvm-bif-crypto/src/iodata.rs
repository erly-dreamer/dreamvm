//! The iodata grammar shared by the selected cipher, MAC, and public-key BIFs.
//!
//! List cells recurse, nil is skipped, a byte (0..=255) is accepted only as a
//! list head, a binary is accepted at any edge, and anything else is
//! `badarg`. The walk is stackless over the resident owner.

use dreamvm_bif_traits::{
    RegionSetTermWalkControl, RegionSetTermWalkEdge, RegionSetTermWalkVisit, TermRef,
    TermRefWalkEvent,
};
use dreamvm_term::{LexicalTermClass, RegionSetTermProjectionRejection};

/// How a BIF family spells the three ways flattening can fail.
pub(crate) trait IodataFailure {
    /// The term is not iodata.
    fn badarg() -> Self;
    /// The output buffer could not grow.
    fn allocation() -> Self;
    /// The resident owner refused a projection.
    fn projection(rejection: RegionSetTermProjectionRejection) -> Self;
}

/// Flatten one iodata term into owned bytes.
pub(crate) fn copy_iodata<F: IodataFailure>(root: TermRef<'_>) -> Result<Vec<u8>, F> {
    let mut bytes = Vec::new();
    let mut failure = None;
    let visit = root.walk_selected(|event| {
        let TermRefWalkEvent::Enter { edge, value } = event else {
            return RegionSetTermWalkControl::Skip;
        };
        let class = match value.class() {
            Ok(class) => class,
            Err(error) => {
                failure = Some(F::projection(error));
                return RegionSetTermWalkControl::Stop;
            }
        };
        match class {
            LexicalTermClass::ListCell => RegionSetTermWalkControl::ListCell,
            LexicalTermClass::Nil => RegionSetTermWalkControl::Skip,
            LexicalTermClass::Integer if edge == RegionSetTermWalkEdge::ListHead => {
                match value.as_small() {
                    Some(byte @ 0..=255) => {
                        if bytes.try_reserve(1).is_err() {
                            failure = Some(F::allocation());
                            return RegionSetTermWalkControl::Stop;
                        }
                        bytes.push(byte as u8);
                    }
                    _ => {
                        failure = Some(F::badarg());
                        return RegionSetTermWalkControl::Stop;
                    }
                }
                RegionSetTermWalkControl::Skip
            }
            LexicalTermClass::Binary { .. } => {
                match value.with_binary_bytes(|chunk| {
                    bytes
                        .try_reserve(chunk.len())
                        .map_err(|_| F::allocation())?;
                    bytes.extend_from_slice(chunk);
                    Ok(())
                }) {
                    Ok(Some(Ok(()))) => {}
                    Ok(Some(Err(error))) => failure = Some(error),
                    Ok(None) => failure = Some(F::badarg()),
                    Err(error) => failure = Some(F::projection(error)),
                }
                if failure.is_some() {
                    RegionSetTermWalkControl::Stop
                } else {
                    RegionSetTermWalkControl::Skip
                }
            }
            _ => {
                failure = Some(F::badarg());
                RegionSetTermWalkControl::Stop
            }
        }
    });
    if let Some(failure) = failure {
        return Err(failure);
    }
    match visit {
        Ok(RegionSetTermWalkVisit::Complete { .. }) => Ok(bytes),
        Ok(_) => Err(F::badarg()),
        Err(error) => Err(F::projection(error)),
    }
}
