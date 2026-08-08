use dreamvm_term::{StructuralFragmentSealReport, ValidatedFragmentStorageProof};

fn reconstruct(report: StructuralFragmentSealReport) {
    let _proof = ValidatedFragmentStorageProof {
        _segments: Vec::new(),
        _roots: Vec::new().into_boxed_slice(),
        report,
    };
}

fn main() {}
