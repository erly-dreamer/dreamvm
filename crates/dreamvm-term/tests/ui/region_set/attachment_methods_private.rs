use dreamvm_term::{
    AttachedUnique, ExecutionWord, RegionSetOwner, RootId, SchedulerTermLease,
    UniqueAttachmentCandidate,
};

fn inspect(
    owner: &mut RegionSetOwner,
    lease: &SchedulerTermLease,
    candidate: UniqueAttachmentCandidate,
    attached: &AttachedUnique,
    root: &RootId,
    word: ExecutionWord,
) {
    let _ = owner.attach_unique(lease, candidate);
    let _ = owner.root_id(attached, 0);
    let _ = owner.project_root_word(attached, root);
    let _ = owner.project_attached(attached, word);
}

fn main() {}
