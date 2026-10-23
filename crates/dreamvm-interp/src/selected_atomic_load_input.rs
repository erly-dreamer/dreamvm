//! Scoped validation of authored atomic-loading entries.

use super::selected_atomic_load::AtomicLoadPart;
use super::{ResidentStatelessBifFailure, with_selected_resident_term};
use dreamvm_process::ProcessTermContext;
use dreamvm_term::{ExecutionWord, LexicalTermClass, RegionSetTermRef};

type Failure = ResidentStatelessBifFailure;

pub(super) fn decode_part(
    context: &ProcessTermContext<'_>,
    word: ExecutionWord,
    mut charge: impl FnMut(usize),
) -> Result<Option<AtomicLoadPart>, Failure> {
    charge(1);
    with_selected_resident_term(context, word, |item| Ok(decode_part_ref(item, &mut charge)))
        .map_err(|_| Failure::ForeignOperand)?
}

fn decode_part_ref(
    item: RegionSetTermRef<'_>,
    charge: &mut impl FnMut(usize),
) -> Result<Option<AtomicLoadPart>, Failure> {
    if let Some(module) = item.as_atom().map_err(|_| Failure::ForeignOperand)? {
        return Ok(Some(AtomicLoadPart::Module { module }));
    }
    let decoded = item
        .with_tuple(|tuple| {
            if tuple.arity() != 3 {
                return Ok(None);
            }
            let module = tuple
                .with_element(0, |module| module.as_atom())
                .map_err(|_| Failure::ForeignOperand)?
                .map_err(|_| Failure::ForeignOperand)?;
            let Some(module) = module else {
                return Ok(None);
            };
            // OTP partition_load checks is_list, not character contents or properness.
            let filename_class = tuple
                .with_element(1, |filename| filename.class())
                .map_err(|_| Failure::ForeignOperand)?
                .map_err(|_| Failure::ForeignOperand)?;
            if !matches!(
                filename_class,
                LexicalTermClass::Nil | LexicalTermClass::ListCell
            ) {
                return Ok(None);
            }
            let binary_len = tuple
                .with_element(2, |binary| {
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
                .map_err(|error| error)?;
            Ok(binary_len.map(|binary_len| (module, binary_len)))
        })
        .map_err(|_| Failure::ForeignOperand)?;
    let Some(decoded) = decoded else {
        return Ok(None);
    };
    let Some((module, binary_len)) = decoded.map_err(|error| error)? else {
        return Ok(None);
    };
    charge(binary_len.saturating_add(1));
    let mut bytes = Vec::new();
    bytes
        .try_reserve_exact(binary_len)
        .map_err(|_| Failure::HolderAllocation)?;
    Ok(Some(AtomicLoadPart::Binary {
        module,
        binary_len,
        bytes,
    }))
}
