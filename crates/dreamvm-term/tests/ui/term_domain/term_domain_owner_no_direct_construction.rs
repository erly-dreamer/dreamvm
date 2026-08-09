use dreamvm_term::{TermDomainOwner, VmIdentityDomain};

fn main() {
    let _ = TermDomainOwner::new(VmIdentityDomain::new());
}
