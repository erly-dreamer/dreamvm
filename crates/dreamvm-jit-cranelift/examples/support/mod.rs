#![allow(dead_code)]

use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_code_server::{ActivatedExecutionModule, CodeServer};
use dreamvm_ir::{DreamModule, ModuleAtomIndex};
use dreamvm_term::{AtomIndex, VmIdentityDomain};

pub fn activate(module: DreamModule) -> Arc<ActivatedExecutionModule> {
    let atoms = Arc::new(AtomTable::default());
    let mut code_server = CodeServer::new(VmIdentityDomain::new(), atoms);
    code_server
        .activate_default_direct(Arc::new(module))
        .expect("example module activates")
}

pub fn activated_atom(owner: &ActivatedExecutionModule, locus: ModuleAtomIndex) -> AtomIndex {
    owner
        .atom(locus)
        .expect("portable atom locus belongs to the activated owner")
        .clone()
}
