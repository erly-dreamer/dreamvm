#![allow(dead_code)]

use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_code_server::{ActivatedExecutionModule, CodeServer};
use dreamvm_ir::{DreamModule, ModuleAtomIndex};
use dreamvm_term::VmIdentityRuntimeOwner;
use dreamvm_term::{AtomIndex, VmIdentityDomain};

pub fn activate(module: DreamModule) -> Arc<ActivatedExecutionModule> {
    let domain = VmIdentityDomain::new();
    let atoms = Arc::new(AtomTable::default());
    let mut code_server = CodeServer::new(domain.clone(), atoms);
    let owner = VmIdentityRuntimeOwner::new(domain);
    let (_term_owner, lease) = owner
        .claim_term_domain_owner()
        .expect("example VM claims its term domain");
    let module = Arc::new(module);
    let info = module.loaded_info();
    let mut claim = code_server
        .reserve_module_activation(module, info, None)
        .expect("example module activation reserves");
    claim
        .prepare_activation(&lease)
        .expect("example module activates in the selected term domain");
    code_server
        .complete_activated_direct(claim.into_prepared().expect("activation is prepared"))
        .expect("example module activation completes")
}

pub fn activated_atom(owner: &ActivatedExecutionModule, locus: ModuleAtomIndex) -> AtomIndex {
    owner
        .atom(locus)
        .expect("portable atom locus belongs to the activated owner")
        .clone()
}
