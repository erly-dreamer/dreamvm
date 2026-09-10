//! Selected public `NodeDest` representation and resolver evidence.

#![cfg(all(feature = "beam", feature = "term-heap-kernel-migration"))]

use std::collections::HashSet;

use dreamvm_host_runtime::NodeDest;
use dreamvm_nif::SelectedSemanticTermDocument;
use erly_symbols::Atom;

#[test]
fn atom_names_are_source_free_value_keys() {
    let name = Atom::known("selected_registry_name");
    let document = SelectedSemanticTermDocument::from(name.clone());
    let global = NodeDest::global(document.clone());
    let via = NodeDest::via(Atom::known("selected_registry"), document);

    assert_eq!(global, NodeDest::global(name.clone()));
    assert_eq!(via, NodeDest::via(Atom::known("selected_registry"), name));
    assert_eq!(HashSet::from([global.clone()]).get(&global), Some(&global));
    assert!(global.as_global().is_some());
    assert_eq!(
        via.as_via().map(|(module, _)| module.as_str()),
        Some("selected_registry")
    );
}
