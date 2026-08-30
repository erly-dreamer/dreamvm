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
        .expect("test module activates")
}

pub fn activated_atom(owner: &ActivatedExecutionModule, locus: ModuleAtomIndex) -> AtomIndex {
    owner
        .atom(locus)
        .expect("portable atom locus belongs to the activated owner")
        .clone()
}

pub fn activated_function(owner: &ActivatedExecutionModule, name: &str, arity: u32) -> AtomIndex {
    let function = owner
        .module()
        .functions
        .iter()
        .find(|function| {
            function.arity == arity
                && owner
                    .module()
                    .atom(function.name)
                    .is_some_and(|atom| atom.as_str() == name)
        })
        .unwrap_or_else(|| panic!("test module contains {name}/{arity}"));
    activated_atom(owner, function.name)
}

pub fn activated_named_atom(owner: &ActivatedExecutionModule, name: &str) -> AtomIndex {
    let canonical = name.parse::<Atom>().expect("valid test atom");
    let locus = owner
        .module()
        .atom_image
        .locus_of(&canonical)
        .unwrap_or_else(|| panic!("test module contains atom {name}"));
    activated_atom(owner, locus)
}

pub fn portable_atom_image<const N: usize>(
    names: [&str; N],
) -> (PortableModuleAtomImage, [ModuleAtomIndex; N]) {
    let atoms = names.map(|name| name.parse::<Atom>().expect("valid test atom"));
    let image = PortableModuleAtomImage::deduplicated(atoms.iter().cloned())
        .expect("test module atom image");
    let loci = atoms.map(|atom| {
        image
            .locus_of(&atom)
            .expect("test atom belongs to its portable image")
    });
    (image, loci)
}

pub fn portable_atom_image_from_indices<const N: usize>(
    atoms: [&AtomIndex; N],
) -> (PortableModuleAtomImage, [ModuleAtomIndex; N]) {
    let image = PortableModuleAtomImage::deduplicated(atoms.iter().map(|atom| atom.atom().clone()))
        .expect("test module atom image");
    let loci = atoms.map(|atom| {
        image
            .locus_of(atom.atom())
            .expect("test atom belongs to its portable image")
    });
    (image, loci)
}
