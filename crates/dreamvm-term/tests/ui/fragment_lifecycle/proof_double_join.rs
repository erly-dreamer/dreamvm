use dreamvm_term::{
    FragmentVmDomain, LocalFragmentManifest, ValidatedFragmentStorageProof,
};

fn join_twice(
    domain: &FragmentVmDomain,
    proof: ValidatedFragmentStorageProof,
    first: LocalFragmentManifest,
    second: LocalFragmentManifest,
) {
    let _first = domain.begin_local(proof, first);
    let _second = domain.begin_local(proof, second);
}

fn main() {}
