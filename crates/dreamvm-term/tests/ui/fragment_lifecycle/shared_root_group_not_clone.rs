use dreamvm_term::SharedFragmentRootGroup;

fn duplicate(
    group: SharedFragmentRootGroup,
) -> (SharedFragmentRootGroup, SharedFragmentRootGroup) {
    let duplicate = group.clone();
    (group, duplicate)
}

fn main() {}
