use dreamvm_term::UniqueAttachmentCandidate;

fn retire_twice(candidate: UniqueAttachmentCandidate) {
    candidate.retire();
    candidate.retire();
}

fn main() {}
