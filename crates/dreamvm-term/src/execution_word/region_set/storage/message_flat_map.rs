//! Flat-map children of a message, staged as work for the single-pass copy.

use super::*;

/// Stage the children of one canonical flat map as new work. `None` leaves a
/// map this walk does not copy directly: a retained-lifecycle order, or the
/// empty map, which is a global shell with its own policy.
#[inline(never)]
pub(super) fn expand_flat_map(
    reader: &RegionSetTermReadLoan<'_>,
    word: ExecutionWord,
    allocator: &OriginAllocator,
    values: &mut BuildVec<PreparedTermBuildValue>,
    work: &mut BuildVec<(ExecutionWord, usize)>,
) -> Result<Option<TermBuildNode>, RegionSetTermBuildRejection> {
    let invalid = || RegionSetTermBuildRejection::InvalidBuiltTerm;
    let Some((pair_count, children)) = reader
        .with_term_ref(word, |term| match term.external_descriptor() {
            Ok(Some(ResidentDescriptorView::FlatMap(map)))
                if map.order == FlatMapPhysicalOrder::CanonicalAtBuild =>
            {
                Some((map.pair_count, map.children.slots.to_vec()))
            }
            _ => None,
        })
        .map_err(|_| invalid())?
    else {
        return Ok(None);
    };
    if pair_count == 0 || children.len() != pair_count * 2 {
        return Ok(None);
    }
    let mut staged = BuildVec::new_in(allocator.clone());
    staged
        .try_reserve_exact(children.len())
        .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
    values
        .try_reserve(children.len())
        .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
    work.try_reserve(children.len())
        .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
    for child in children {
        let destination = values.len();
        values.push(PreparedTermBuildValue::Inline(ExecutionWord::non_value()));
        work.push((child, destination));
        staged.push(destination);
    }
    let child_count = staged.len();
    Ok(Some(TermBuildNode::FlatMap {
        pair_count,
        children: finish_exact_build_box(staged, child_count)
            .map_err(|_| RegionSetTermBuildRejection::Allocation)?,
    }))
}
