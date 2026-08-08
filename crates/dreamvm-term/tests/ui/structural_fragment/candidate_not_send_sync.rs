use dreamvm_term::{FragmentStorageSealCandidate, execution_word_proof};

fn assert_send_sync<T: Send + Sync>() {}

fn main() {
    let proof = execution_word_proof();
    let _candidate = proof.fragment_storage_seal_candidate(Vec::new(), Vec::new());
    assert_send_sync::<FragmentStorageSealCandidate>();
}
