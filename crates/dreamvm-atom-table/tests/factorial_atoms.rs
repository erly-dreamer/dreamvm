#![allow(missing_docs)]

use dreamvm_atom_table::AtomTable;

/// Interns every atom from a real BEAM file and checks both lookup directions.
#[test]
fn interns_atoms_from_factorial_beam() {
    let bytes = dreamvm_test_fixtures::fixture_bytes("factorial");
    let module = dreamvm_loader::parse_beam(bytes).expect("factorial.beam loads");
    let table = AtomTable::default();

    let indices: Vec<_> = module
        .atoms
        .iter()
        .map(|a| table.intern(a.as_str()).expect("intern fits within cap"))
        .collect();

    assert_eq!(
        table
            .by_index(indices[0].clone())
            .map(|s| s.as_ref().to_string()),
        Some("factorial".to_string()),
        "first atom must be the module name"
    );

    let set: std::collections::HashSet<_> = indices.iter().map(|i| i.index()).collect();
    assert_eq!(
        set.len(),
        indices.len(),
        "all interned atoms must receive distinct indices"
    );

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

    assert_eq!(
        table.len() as usize,
        module.atoms.len(),
        "interned atom count must match fixture atom table length"
    );
}
