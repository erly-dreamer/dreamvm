use dreamvm_term::{ExecutionWord, execution_word_proof};

fn main() {
    let proof = execution_word_proof();
    let fragment = proof.fragment_nil();
    let _: ExecutionWord = fragment.into();
}
