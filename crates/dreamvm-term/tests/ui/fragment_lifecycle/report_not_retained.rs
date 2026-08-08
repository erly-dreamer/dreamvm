use dreamvm_term::{SealedUniqueFragment, UniqueAttachmentCandidate};

fn inspect(sealed: &SealedUniqueFragment, candidate: &UniqueAttachmentCandidate) {
    let _ = sealed.structural_report();
    let _ = candidate.structural_report();
}

fn main() {}
