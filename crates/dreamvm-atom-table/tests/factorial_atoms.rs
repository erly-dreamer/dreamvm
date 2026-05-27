#![allow(missing_docs)]

use dreamvm_atom_table::AtomTable;

/// Interns all atoms from `factorial.beam` and verifies round-trip consistency.
///
/// This is the real-fixture test required by the scope doc DoD: intern N atoms
/// from a committed `.beam` fixture, verify each name round-trips via
/// `by_index`, and verify all indices are distinct.
#[test]
fn interns_atoms_from_factorial_beam() {
    let bytes = dreamvm_test_fixtures::fixture_bytes("factorial");
    let module = dreamvm_loader::parse_beam(bytes).expect("factorial.beam loads");
    let table = AtomTable::default();

    // Intern each atom from the module's atom table.
    let indices: Vec<_> = module
        .atoms
        .iter()
        .map(|a| table.intern(a.as_str()).expect("intern fits within cap"))
        .collect();

    // First atom (wire index 1, stored at 0) is the module name.
    assert_eq!(
        table
            .by_index(indices[0].clone())
            .map(|s| s.as_ref().to_string()),
        Some("factorial".to_string()),
        "first atom must be the module name"
    );

    // All indices are distinct (each atom name is unique in the fixture).
    let set: std::collections::HashSet<_> = indices.iter().map(|i| i.index()).collect();
    assert_eq!(
        set.len(),
        indices.len(),
        "all interned atoms must receive distinct indices"
    );

    // Verify each atom round-trips through by_index.
    for (atom, idx) in module.atoms.iter().zip(indices.iter()) {
        let retrieved = table.by_index(idx.clone()).unwrap_or_else(|| {
            panic!(
                "by_index must return Some for live index of {:?}",
                atom.as_str()
            )
        });
        assert_eq!(
            retrieved.as_ref(),
            atom.as_str(),
            "by_index must return the original atom name"
        );
    }

    // Atom count matches the fixture's atom table size.
    assert_eq!(
        table.len() as usize,
        module.atoms.len(),
        "interned atom count must match fixture atom table length"
    );
}
