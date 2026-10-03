//! Scoped validation of authored atomic-loading entries.

use super::selected_atomic_load::AtomicLoadPart;
use super::{ResidentStatelessBifFailure, with_selected_resident_term};
use dreamvm_process::ProcessTermContext;
use dreamvm_term::{ExecutionWord, LexicalTermClass, OwnedTermRolePath, RegionSetTermRef};

type Failure = ResidentStatelessBifFailure;

pub(super) fn decode_part(
    context: &ProcessTermContext<'_>,
    word: ExecutionWord,
    path: OwnedTermRolePath,
    mut charge: impl FnMut(usize),
) -> Result<Option<AtomicLoadPart>, Failure> {
    charge(1);
    with_selected_resident_term(context, word, |item| {
        Ok(decode_part_ref(item, path, &mut charge))
    })
    .map_err(|_| Failure::ForeignOperand)?
}

fn decode_part_ref(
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
    let binary_len = item
        .with_tuple_element(2, |binary| {
            let class = binary.class().map_err(|_| Failure::ForeignOperand)?;
            let LexicalTermClass::Binary { bit_len } = class else {
                return Ok(None);
            };
            if bit_len % 8 != 0 {
                return Ok(None);
            }
            usize::try_from(bit_len / 8)
                .map(Some)
                .map_err(|_| Failure::HolderAllocation)
        })
        .map_err(|_| Failure::ForeignOperand)?
        .ok_or(Failure::ForeignOperand)??;
    let Some(binary_len) = binary_len else {
        return Ok(None);
    };
    charge(binary_len.saturating_add(1));
    let mut bytes = Vec::new();
    bytes
        .try_reserve_exact(binary_len)
        .map_err(|_| Failure::HolderAllocation)?;
    let filename = path.tuple_field(1).map_err(|_| Failure::HolderAllocation)?;
    Ok(Some(AtomicLoadPart::Binary {
        module,
        path,
        filename,
        binary_len,
        bytes,
    }))
}
