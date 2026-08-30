#![allow(dead_code)]

use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_code_server::{ActivatedExecutionModule, CodeServer};
use dreamvm_ir::{DreamModule, ModuleAtomIndex, PortableModuleAtomImage};
use dreamvm_term::{AtomIndex, VmIdentityDomain};
use erly_symbols::Atom;

pub fn activate(module: DreamModule) -> Arc<ActivatedExecutionModule> {
    let atoms = Arc::new(AtomTable::default());
    let mut code_server = CodeServer::new(VmIdentityDomain::new(), atoms);
    code_server
        .activate_default_direct(Arc::new(module))
        .expect("benchmark module activates")
}

pub fn activated_atom(owner: &ActivatedExecutionModule, locus: ModuleAtomIndex) -> AtomIndex {
    owner
        .atom(locus)
        .expect("portable atom locus belongs to the activated owner")
        .clone()
}

pub fn activated_named_atom(owner: &ActivatedExecutionModule, name: &str) -> AtomIndex {
    let canonical = name.parse::<Atom>().expect("valid benchmark atom");
    let locus = owner
        .module()
        .atom_image
        .locus_of(&canonical)
        .unwrap_or_else(|| panic!("benchmark module contains atom {name}"));
    activated_atom(owner, locus)
}

pub fn portable_atom_image<const N: usize>(
    names: [&str; N],
) -> (PortableModuleAtomImage, [ModuleAtomIndex; N]) {
    let atoms = names.map(|name| name.parse::<Atom>().expect("valid benchmark atom"));
    let image = PortableModuleAtomImage::deduplicated(atoms.iter().cloned())
        .expect("benchmark module atom image");
    let loci = atoms.map(|atom| {
        image
            .locus_of(&atom)
            .expect("benchmark atom belongs to its portable image")
    });
    (image, loci)
}
