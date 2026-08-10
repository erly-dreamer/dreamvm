use dreamvm_term::{FragmentAttachmentDestinationClaim, SharedImmutableFragment};

fn transfer(
    fragment: SharedImmutableFragment,
    destination: FragmentAttachmentDestinationClaim,
) {
    let _ = fragment.into_transit(destination);
}

fn main() {}
