//! Scoped validation of authored atomic-loading entries.

use super::selected_atomic_load::{AtomicLoadInputs, AtomicLoadInvalid, AtomicLoadPart};
use super::{ResidentStatelessBifFailure, with_selected_resident_term};
use dreamvm_process::ProcessTermContext;
use dreamvm_term::{
    ExecutionWord, LexicalTermClass, OwnedTermRolePath, RegionSetListItem, RegionSetTermRef,
};

type Failure = ResidentStatelessBifFailure;

pub(super) fn decode(
    context: &ProcessTermContext<'_>,
    word: ExecutionWord,
    mut charge: impl FnMut(usize),
) -> Result<AtomicLoadInputs, Failure> {
    charge(1);
    with_selected_resident_term(context, word, |list| Ok(decode_list(list, &mut charge)))
        .map_err(|_| Failure::ForeignOperand)?
}

fn decode_list(
    list: RegionSetTermRef<'_>,
    charge: &mut impl FnMut(usize),
) -> Result<AtomicLoadInputs, Failure> {
    let mut inputs = AtomicLoadInputs {
        parts: Vec::new(),
        invalid: None,
    };
    let mut tail = Some(OwnedTermRolePath::root());
    let mut depth = 0usize;
    let mut failure = None;
    list.visit_list(usize::MAX, |item| {
        // Each path extension copies its existing spine coordinates.
        charge(depth.saturating_add(1).saturating_mul(4));
        let path = tail
            .take()
            .expect("one list position retains its exact tail path");
        let RegionSetListItem::Element(item) = item else {
            inputs.invalid = Some(AtomicLoadInvalid::Partition { tail: path });
            return false;
        };
        let prepared = (|| {
            let head = path.cons_head().map_err(|_| Failure::HolderAllocation)?;
            let next = path.cons_tail().map_err(|_| Failure::HolderAllocation)?;
            let part = decode_part(item, head, charge)?;
            Ok::<_, Failure>((part, next))
        })();
        match prepared {
            Ok((Some(part), next)) => {
                if inputs.parts.try_reserve(1).is_err() {
                    failure = Some(Failure::HolderAllocation);
                    return false;
                }
                inputs.parts.push(part);
                tail = Some(next);
                depth = depth.saturating_add(1);
                true
            }
            Ok((None, _)) => {
                inputs.invalid = Some(AtomicLoadInvalid::Element);
                false
            }
            Err(error) => {
                failure = Some(error);
                false
            }
        }
    })
    .map_err(|_| Failure::ForeignOperand)?;
    if let Some(error) = failure {
        return Err(error);
    }
    Ok(inputs)
}

fn decode_part(
    item: RegionSetTermRef<'_>,
    path: OwnedTermRolePath,
    charge: &mut impl FnMut(usize),
) -> Result<Option<AtomicLoadPart>, Failure> {
    if let Some(module) = item.as_atom().map_err(|_| Failure::ForeignOperand)? {
        return Ok(Some(AtomicLoadPart::Module { module, path }));
    }
    if item.tuple_arity().map_err(|_| Failure::ForeignOperand)? != Some(3) {
        return Ok(None);
    }
    let module = item
        .with_tuple_element(0, |module| module.as_atom())
        .map_err(|_| Failure::ForeignOperand)?
        .ok_or(Failure::ForeignOperand)?
        .map_err(|_| Failure::ForeignOperand)?;
    let Some(module) = module else {
        return Ok(None);
    };
    // OTP partition_load checks is_list, not character contents or properness.
    let filename_class = item
        .with_tuple_element(1, |filename| filename.class())
        .map_err(|_| Failure::ForeignOperand)?
        .ok_or(Failure::ForeignOperand)?
        .map_err(|_| Failure::ForeignOperand)?;
    if !matches!(
        filename_class,
        LexicalTermClass::Nil | LexicalTermClass::ListCell
    ) {
        return Ok(None);
    }
    let bytes = item
        .with_tuple_element(2, |binary| {
            let class = binary.class().map_err(|_| Failure::ForeignOperand)?;
            let LexicalTermClass::Binary { bit_len } = class else {
                return Ok(None);
            };
            if bit_len % 8 != 0 {
                return Ok(None);
            }
            let len = usize::try_from(bit_len / 8).map_err(|_| Failure::HolderAllocation)?;
            charge(len.saturating_add(1).saturating_mul(128));
            binary
                .with_binary_bytes(|bytes| {
                    let mut copied = Vec::new();
                    copied
                        .try_reserve_exact(bytes.len())
                        .map_err(|_| Failure::HolderAllocation)?;
                    copied.extend_from_slice(bytes);
                    Ok::<_, Failure>(copied)
                })
                .map_err(|_| Failure::ForeignOperand)?
                .transpose()
        })
        .map_err(|_| Failure::ForeignOperand)?
        .ok_or(Failure::ForeignOperand)??;
    let Some(bytes) = bytes else {
        return Ok(None);
    };
    let filename = path.tuple_field(1).map_err(|_| Failure::HolderAllocation)?;
    Ok(Some(AtomicLoadPart::Binary {
        module,
        path,
        filename,
        bytes,
    }))
}
