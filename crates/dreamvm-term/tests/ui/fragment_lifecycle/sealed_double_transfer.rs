use dreamvm_term::{FragmentAttachmentDestinationClaim, SealedUniqueFragment};

fn transfer_twice(
    fragment: SealedUniqueFragment,
    destination: FragmentAttachmentDestinationClaim,
) {
    let _first = fragment.into_transit(destination.clone());
    let _second = fragment.into_transit(destination);
}

fn main() {}
