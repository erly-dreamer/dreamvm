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
    values: &mut super::direct_copy::MessageValuesScratch,
    work: &mut super::direct_copy::MessageWorkScratch,
    reuse_literal: bool,
) -> Result<Option<TermBuildNode>, RegionSetTermBuildRejection> {
    let invalid = || RegionSetTermBuildRejection::InvalidBuiltTerm;
    let LexicalTermClass::Map { pairs: pair_count } = reader
        .with_term_ref(word, |term| term.class())
        .map_err(|_| invalid())?
        .map_err(|_| invalid())?
    else {
        return Ok(None);
    };
    let expected_children = pair_count
        .checked_mul(2)
        .ok_or(RegionSetTermBuildRejection::Capacity)?;
    let large = pair_count > PERSISTENT_FLAT_MAP_LIMIT;
    let mut children = BuildVec::new_in(allocator.clone());
    children
        .try_reserve_exact(expected_children)
        .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
    let mut entries = Vec::new();
    if large {
        entries
            .try_reserve_exact(pair_count)
            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
    }
    let mut visit_error = None;
    let observed_pair_count = reader
        .with_term_ref(word, |term| {
            term.visit_map_entries(|key, value| {
                let pair = (|| {
                    if large {
                        entries
                            .try_reserve(1)
                            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
                        entries.push(DirectHamtBuildEntry {
                            hash: MapKeyHash64::from_raw(key.exact_hash().map_err(|_| invalid())?),
                            key: ExecutionWord::nil(),
                            value: ExecutionWord::nil(),
                        });
                    }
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
    if observed_pair_count != Some(pair_count) || children.len() != expected_children {
        return Err(invalid());
    }
    let children = finish_exact_build_box(children, expected_children)
        .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
    Ok(Some(if pair_count > PERSISTENT_FLAT_MAP_LIMIT {
        if entries.len() != pair_count {
            return Err(invalid());
        }
        let route =
            prepare_direct_hamt_route(&entries).map_err(map_term_build_relocation_rejection)?;
        TermBuildNode::HamtMap { children, route }
    } else {
        TermBuildNode::FlatMap {
            pair_count,
            children,
        }
    }))
}
