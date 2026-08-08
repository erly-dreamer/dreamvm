use dreamvm_term::{FragmentStorageWord, execution_word_proof};

fn main() {
    let proof = execution_word_proof();
    let execution = proof.nil();
    let _: FragmentStorageWord = execution.into();
}
