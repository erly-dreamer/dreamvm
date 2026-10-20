//! Unit tests for `shared_copy_words` on `RegionSetTermRef`.

use super::*;

fn build_and_measure<F>(build: F) -> (u64, u64)
where
    F: for<'a> FnOnce(&mut TermBuilder<'a>) -> Result<BuiltTerm<'a>, RegionSetTermBuildRejection>,
{
    let domain = Domain::new();
    let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let plan = PreparedTermBuildPlan::build(0, |builder, _| {
        let root = build(builder)?;
        builder.select_result(root)
    })
    .unwrap()
    .prepare_same_vm_process_term_build_with_transient_pins(
        |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
        0,
        0,
    )
    .unwrap();
    let base = RegionSetFragmentInstallVHeapBase::default();
    let root = owner
        .install_prepared_term_build(&domain.lease, Box::new([]), base, plan)
        .unwrap()
        .exported_root;
    let shared = owner
        .with_term_ref(&domain.lease, root, |term| term.shared_copy_words())
        .unwrap()
        .unwrap();
    let flat = owner
        .with_term_ref(&domain.lease, root, |term| term.flat_copy_words())
        .unwrap()
        .unwrap();
    (shared, flat)
}

#[test]
fn shared_copy_words_immediate_and_nil_occupy_zero_words() {
    let (shared, flat) = build_and_measure(|b| b.small(42));
    assert_eq!(shared, 0);
    assert_eq!(flat, 0);

    let (shared, flat) = build_and_measure(|b| b.nil());
    assert_eq!(shared, 0);
    assert_eq!(flat, 0);
}

#[test]
fn shared_copy_words_cons_and_shared_cons() {
    let (shared, flat) = build_and_measure(|b| {
        let one = b.small(1)?;
        let two = b.small(2)?;
        b.cons(one, two)
    });
    assert_eq!(shared, 2);
    assert_eq!(flat, 2);

    let (shared, flat) = build_and_measure(|b| {
        let one = b.small(1)?;
        let two = b.small(2)?;
        let c = b.cons(one, two)?;
        b.cons(c, c)
    });
    assert_eq!(shared, 4);
    assert_eq!(flat, 6);
}

#[test]
fn shared_copy_words_tuples_and_shared_tuples() {
    let (shared, flat) = build_and_measure(|b| {
        let one = b.small(1)?;
        let two = b.small(2)?;
        b.tuple(&[one, two])
    });
    assert_eq!(shared, 3);
    assert_eq!(flat, 3);

    let (shared, flat) = build_and_measure(|b| {
        let one = b.small(1)?;
        let two = b.small(2)?;
        let t = b.tuple(&[one, two])?;
        b.tuple(&[t, t])
    });
    assert_eq!(shared, 6);
    assert_eq!(flat, 9);
}

#[test]
fn shared_copy_words_flat_maps_share_key_tuple() {
    let (shared, flat) = build_and_measure(|b| {
        let k1 = b.small(1)?;
        let k2 = b.small(2)?;
        let v1 = b.small(10)?;
        let v2 = b.small(20)?;
        let v3 = b.small(30)?;
        let v4 = b.small(40)?;
        let m1 = b.canonical_map_from_destination_ordered_roots(&[(k1, v1), (k2, v2)])?;
        let m2 = b.canonical_map_from_destination_ordered_roots(&[(k1, v3), (k2, v4)])?;
        b.tuple(&[m1, m2])
    });
    // Tuple: 3 words.
    // M1: 3 + 2 (container) + 1 + 2 (keys) = 8 words.
    // M2: 3 + 2 (container) = 5 words (keys shared and deduplicated).
    // Total shared: 3 + 8 + 5 = 16 words.
    // Flat: 3 + 8 + 8 = 19 words.
    assert_eq!(shared, 16);
    assert_eq!(flat, 19);
}

#[test]
fn shared_copy_words_leased_binaries_share_bin_ref() {
    let (shared, flat) = build_and_measure(|b| {
        let bin = b.binary(crate::OwnedBinaryBytes::from_vec(vec![0x42; 128]))?;
        b.tuple(&[bin, bin])
    });
    // Tuple: 3 words.
    // First bin: 5 (sub-bits) + 3 (BinRef) = 8 words.
    // Second bin: identical locus, skipped = 0 words.
    // Total shared: 3 + 8 = 11 words.
    // Flat: 3 + 8 + 8 = 19 words.
    assert_eq!(shared, 11);
    assert_eq!(flat, 19);
}

#[test]
fn shared_copy_words_excludes_literal_origins() {
    let domain = Domain::new();
    let mut sender = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let literal = EtfTerm::Tuple(vec![EtfTerm::SmallInteger(7), EtfTerm::SmallInteger(9)]);
    let cohort = domain
        .lease
        .activate_module_literal_image(
            &[ModuleLiteralInput::etf(&literal)],
            module_literal_activation_identity(),
            |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
        )
        .unwrap();
    let base = RegionSetFragmentInstallVHeapBase::default();
    let root = sender
        .install_prepared_same_vm_module_literal_batch(
            &domain.lease,
            Box::new([]),
            prepare_module_literal_batch(&cohort, &[0], &domain.lease),
            base,
        )
        .unwrap()
        .exported_roots[0];

    let shared = sender
        .with_term_ref(&domain.lease, root, |term| term.shared_copy_words())
        .unwrap()
        .unwrap();
    assert_eq!(shared, 0);

    let plan = PreparedTermBuildPlan::build(1, |b, roots| {
        let lit = b.existing(roots.get(0).unwrap())?;
        let num = b.small(42)?;
        let tuple = b.tuple(&[lit, num])?;
        b.select_result(tuple)
    })
    .unwrap()
    .prepare_same_vm_process_term_build_with_transient_pins(
        |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
        0,
        1,
    )
    .unwrap();
    let envelope_root = sender
        .install_prepared_term_build(&domain.lease, Box::new([root]), base, plan)
        .unwrap()
        .exported_root;

    let shared_env = sender
        .with_term_ref(&domain.lease, envelope_root, |term| {
            term.shared_copy_words()
        })
        .unwrap()
        .unwrap();
    let flat_env = sender
        .with_term_ref(&domain.lease, envelope_root, |term| term.flat_copy_words())
        .unwrap()
        .unwrap();
    // Envelope tuple is 3 words. Literal within it is excluded from shared copy words.
    assert_eq!(shared_env, 3);
    // Flat size includes the literal tuple (3 + 3 = 6 words).
    assert_eq!(flat_env, 6);
}

#[test]
fn heap_word_observation_excludes_nested_module_literals() {
    let domain = Domain::new();
    let mut sender = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let literal = EtfTerm::Tuple(vec![
        EtfTerm::SmallInteger(1),
        EtfTerm::Tuple(vec![EtfTerm::SmallInteger(2), EtfTerm::SmallInteger(3)]),
        EtfTerm::List {
            elements: vec![EtfTerm::SmallInteger(4), EtfTerm::SmallInteger(5)],
            tail: Box::new(EtfTerm::Nil),
        },
    ]);
    let cohort = domain
        .lease
        .activate_module_literal_image(
            &[ModuleLiteralInput::etf(&literal)],
            module_literal_activation_identity(),
            |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
        )
        .unwrap();
    let base = RegionSetFragmentInstallVHeapBase::default();
    let root = sender
        .install_prepared_same_vm_module_literal_batch(
            &domain.lease,
            Box::new([]),
            prepare_module_literal_batch(&cohort, &[0], &domain.lease),
            base,
        )
        .unwrap()
        .exported_roots[0];

    assert_eq!(sender.heap_word_observation().young_words, 0);

    let plan = PreparedTermBuildPlan::build(1, |b, roots| {
        let lit = b.existing(roots.get(0).unwrap())?;
        let num = b.small(42)?;
        let tuple = b.tuple(&[lit, num])?;
        b.select_result(tuple)
    })
    .unwrap()
    .prepare_same_vm_process_term_build_with_transient_pins(
        |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
        0,
        1,
    )
    .unwrap();
    let _envelope_root = sender
        .install_prepared_term_build(&domain.lease, Box::new([root]), base, plan)
        .unwrap()
        .exported_root;

    assert_eq!(sender.heap_word_observation().young_words, 3);
}
