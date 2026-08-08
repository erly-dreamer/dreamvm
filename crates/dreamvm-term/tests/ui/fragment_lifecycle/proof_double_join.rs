use dreamvm_term::{
    FragmentVmDomain, TupleConsFragmentManifest, ValidatedFragmentStorageProof,
};

fn join_twice(
    domain: &FragmentVmDomain,
    proof: ValidatedFragmentStorageProof,
    first: TupleConsFragmentManifest,
    second: TupleConsFragmentManifest,
) {
    let _first = domain.begin_tuple_cons(proof, first);
    let _second = domain.begin_tuple_cons(proof, second);
}

fn main() {}
