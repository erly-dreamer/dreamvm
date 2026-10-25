//! Map children of a message, staged as work for the single-pass copy.

use super::*;

/// Stage every key and value of a resident or literal-area map as new work.
/// The checked term visitor owns map order and private HAMT traversal, so this
/// copy path never interprets a private map link as an execution word.
#[inline(never)]
pub(super) fn expand_flat_map(
    reader: &RegionSetTermReadLoan<'_>,
    word: ExecutionWord,
    allocator: &OriginAllocator,
    values: &mut BuildVec<PreparedTermBuildValue>,
    work: &mut BuildVec<(ExecutionWord, usize, bool)>,
    reuse_literal: bool,
) -> Result<Option<TermBuildNode>, RegionSetTermBuildRejection> {
    let invalid = || RegionSetTermBuildRejection::InvalidBuiltTerm;
    let mut children = BuildVec::new_in(allocator.clone());
    let mut visit_error = None;
    let pair_count = reader
        .with_term_ref(word, |term| {
            term.visit_map_entries(|key, value| {
                let pair = (|| {
                    let key = super::direct_copy::push_message_copy_child(
                        key.execution_word(),
                        reuse_literal,
                        values,
                        work,
                    )?;
                    let value = super::direct_copy::push_message_copy_child(
                        value.execution_word(),
                        reuse_literal,
                        values,
                        work,
                    )?;
                    children
                        .try_reserve(2)
                        .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
                    children.extend([key, value]);
                    Ok::<_, RegionSetTermBuildRejection>(())
                })();
                match pair {
                    Ok(()) => true,
                    Err(error) => {
                        visit_error = Some(error);
                        false
                    }
                }
            })
        })
        .map_err(|_| invalid())?
        .map_err(|_| invalid())?;
    if let Some(error) = visit_error {
        return Err(error);
    }
    let Some(pair_count) = pair_count else {
        return Ok(None);
    };
    if pair_count == 0 {
        return Ok(None);
    }
    let expected_children = pair_count
        .checked_mul(2)
        .ok_or(RegionSetTermBuildRejection::Capacity)?;
    if children.len() != expected_children {
        return Err(invalid());
    }
    Ok(Some(TermBuildNode::FlatMap {
        pair_count,
        children: finish_exact_build_box(children, expected_children)
            .map_err(|_| RegionSetTermBuildRejection::Allocation)?,
    }))
}
