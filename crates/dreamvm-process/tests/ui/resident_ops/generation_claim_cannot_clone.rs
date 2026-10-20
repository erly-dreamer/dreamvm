use dreamvm_process::ResidentGenerationClaim;

fn duplicate(claim: ResidentGenerationClaim) {
    let _duplicate = claim.clone();
}

fn main() {}
