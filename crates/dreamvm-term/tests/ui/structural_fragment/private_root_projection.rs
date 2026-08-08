use dreamvm_term::{FragmentRootShape, SegmentId, WordOffset, execution_word_proof};

fn main() {
    let proof = execution_word_proof();
    let root = proof.fragment_root_location(
        FragmentRootShape::Boxed,
        SegmentId::new(1).unwrap(),
        WordOffset::new(0).unwrap(),
    );
    let _ = root.segment();
    let _ = root.offset();
    let _ = root.shape();
}
