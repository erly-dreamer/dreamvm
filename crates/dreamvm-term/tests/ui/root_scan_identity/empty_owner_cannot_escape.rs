use dreamvm_term::{
    RegionSetOwner, VmIdentityDomain, VmIdentityRuntimeOwner, execution_word_proof,
};

fn main() {
    let runtime_owner = VmIdentityRuntimeOwner::new(VmIdentityDomain::new());
    let (_term_owner, lease) = runtime_owner.claim_term_domain_owner().unwrap();
    let proof = execution_word_proof();
    let escaped = proof
        .with_empty_region_set_owner(
            &lease,
            |owner: &mut RegionSetOwner| -> &'static mut RegionSetOwner { owner },
        )
        .unwrap();
    drop(escaped);
}
