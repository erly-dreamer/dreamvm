use std::sync::Arc;

use erly_symbols::{Atom, Mfa};

use super::*;
use crate::module::FunctionLookup;

// LabelOffsets is the dense-array replacement for the prior
// `HashMap<Label, usize>`. These pin the API surface every interpreter
// call site relies on (get/contains_key/iter/insert/from_iter) so the
// The dense representation must preserve the map-like API every dispatch
// site relies on.

#[test]
fn insert_then_get_returns_offset() {
    let mut t = LabelOffsets::new();
    t.insert(Label(3), 42);
    assert_eq!(t.get(&Label(3)), Some(&42));
}

#[test]
fn absent_label_is_none() {
    let mut t = LabelOffsets::new();
    t.insert(Label(5), 1);
    // Below, above, and inside-the-gap label numbers all resolve to None.
    assert_eq!(t.get(&Label(0)), None);
    assert_eq!(t.get(&Label(4)), None);
    assert_eq!(t.get(&Label(6)), None);
    assert!(!t.contains_key(&Label(4)));
    assert!(t.contains_key(&Label(5)));
}

#[test]
fn later_insert_overwrites_like_hashmap() {
    let mut t = LabelOffsets::new();
    t.insert(Label(2), 10);
    t.insert(Label(2), 20);
    assert_eq!(t.get(&Label(2)), Some(&20));
}

#[test]
fn offset_zero_is_a_real_offset_not_absent() {
    // A label that maps to instruction offset 0 must read back as present
    // (function entries at the head of the stream do exactly this).
    let mut t = LabelOffsets::new();
    t.insert(Label(1), 0);
    assert_eq!(t.get(&Label(1)), Some(&0));
    assert!(t.contains_key(&Label(1)));
}

#[test]
fn iter_yields_present_pairs_in_label_order() {
    let mut t = LabelOffsets::new();
    t.insert(Label(7), 70);
    t.insert(Label(2), 20);
    t.insert(Label(5), 50);
    let pairs: Vec<(Label, usize)> = t.iter().collect();
    assert_eq!(pairs, vec![(Label(2), 20), (Label(5), 50), (Label(7), 70)]);
}

#[test]
fn from_iter_matches_repeated_insert() {
    let built: LabelOffsets = [(Label(1), 0), (Label(4), 12), (Label(4), 99)]
        .into_iter()
        .collect();
    // Last write wins, mirroring HashMap::from_iter / insert semantics.
    assert_eq!(built.get(&Label(1)), Some(&0));
    assert_eq!(built.get(&Label(4)), Some(&99));
    assert_eq!(built.get(&Label(2)), None);
}

#[test]
fn borrowed_function_lookup_matches_owned_tuple_hash_and_equality() {
    use std::hash::{Hash, Hasher};

    use rustc_hash::FxHasher;

    let owned = ("f".parse::<Atom>().expect("valid atom"), 3);
    let lookup_name = "f".parse::<Atom>().expect("valid atom");
    let lookup = FunctionLookup {
        name: &lookup_name,
        arity: 3,
    };

    let mut owned_hash = FxHasher::default();
    owned.hash(&mut owned_hash);
    let mut borrowed_hash = FxHasher::default();
    lookup.hash(&mut borrowed_hash);
    assert_eq!(borrowed_hash.finish(), owned_hash.finish());
    assert!(hashbrown::Equivalent::equivalent(&lookup, &owned));

    let wrong_arity = FunctionLookup {
        name: &lookup_name,
        arity: 4,
    };
    assert!(!hashbrown::Equivalent::equivalent(&wrong_arity, &owned));
}

#[test]
fn portable_term_image_rejects_a_same_ordinal_foreign_locus() {
    let term = erly_etf::Term::SmallInteger(7);
    let left = PortableModuleTermImage::from_parts(
        dreamvm_loader::PortableModuleLiteralImage::new(vec![term.clone()]),
        Vec::new(),
    );
    let right = PortableModuleTermImage::from_parts(
        dreamvm_loader::PortableModuleLiteralImage::new(vec![term]),
        Vec::new(),
    );
    let left_locus = left.indices().next().expect("left image has one locus");
    let right_locus = right.indices().next().expect("right image has one locus");

    assert_eq!(left_locus.ordinal(), right_locus.ordinal());
    assert!(left.get(left_locus).is_some());
    assert!(right.get(right_locus).is_some());
    assert!(left.get(right_locus).is_none());
    assert!(right.get(left_locus).is_none());
}

#[test]
fn grouped_native_entry_module_is_canonical_complete_and_hidden() {
    let module = "native_group".parse::<Atom>().expect("valid module atom");
    let first = "first".parse::<Atom>().expect("valid function atom");
    let second = "second".parse::<Atom>().expect("valid function atom");
    let grouped = DreamModule::native_entry_module(
        &module,
        vec![
            Mfa::new(module.clone(), second.clone(), 0),
            Mfa::new(module.clone(), first.clone(), 2),
            Mfa::new(module.clone(), first.clone(), 1),
            Mfa::new(module.clone(), first.clone(), 2),
        ],
    )
    .expect("one canonical module accepts its native MFA set");

    assert!(grouped.is_native_process_entry());
    assert_eq!(grouped.module_name(), &module);
    assert!(grouped.metadata.exports.is_empty());
    assert_eq!(grouped.functions.len(), 3, "the exact duplicate collapses");
    assert_eq!(grouped.instructions.len(), 6);
    let expected = [(&first, 1, 0), (&first, 2, 2), (&second, 0, 4)];
    for (index, (function, arity, offset)) in expected.into_iter().enumerate() {
        let declared = &grouped.functions[index];
        assert_eq!(grouped.atom(declared.name), Some(function));
        assert_eq!(declared.arity, arity);
        assert_eq!(grouped.label_offsets.get(&declared.entry), Some(&offset));
        assert_eq!(grouped.resolve_function(function, arity), Some(offset));
        assert!(matches!(
            &grouped.instructions[offset..offset + 2],
            [
                Instruction::Label { .. },
                Instruction::CallExtOnly {
                    arity: call_arity,
                    dest: ExtFunc {
                        module: call_module,
                        function: call_function,
                        arity: target_arity,
                        bif_slot: None,
                    },
                },
            ] if *call_arity == arity
                && *target_arity == arity
                && grouped.atom(*call_module) == Some(&module)
                && grouped.atom(*call_function) == Some(function)
        ));
    }

    let foreign = "another_module".parse::<Atom>().expect("valid module atom");
    assert!(matches!(
        DreamModule::native_entry_module(
            &module,
            vec![Mfa::new(foreign.clone(), first, 0)],
        ),
        Err(IrError::NativeEntryModuleMismatch { expected, actual })
            if expected == module && actual == foreign
    ));
}

#[test]
fn function_resolution_is_canonical_not_arc_identity() {
    let module_atom: Atom = "m".parse().expect("valid atom");
    let function_in_image = "f".parse::<Atom>().expect("valid atom");
    let atom_image =
        PortableModuleAtomImage::new(vec![module_atom.clone(), function_in_image.clone()]).unwrap();
    let module = atom_image.locus_of(&module_atom).unwrap();
    let function_in_code = atom_image.locus_of(&function_in_image).unwrap();
    // Parse the name independently for every identity. Each Atom therefore
    // owns a distinct Arc allocation; resolution must use canonical
    // content, not Arc identity.
    let function_at_lookup = "f".parse::<Atom>().expect("valid atom");
    assert_eq!(function_in_image, function_at_lookup);

    let mut label_offsets = LabelOffsets::new();
    label_offsets.insert(Label(1), 3);
    let mut module = DreamModule::with_defaults(
        atom_image,
        module,
        vec![FunctionIr {
            name: function_in_code,
            arity: 2,
            entry: Label(1),
        }],
        vec![],
        label_offsets,
    );
    module.metadata.exports = vec![(function_in_code, 2)];

    assert_eq!(module.resolve_function(&function_at_lookup, 2), Some(3));
    assert_eq!(
        module.resolve_exported_function(&function_at_lookup, 2),
        Some(3)
    );
    assert_eq!(module.resolve_function(&function_at_lookup, 3), None);
    assert_eq!(
        module.resolve_exported_function(&function_at_lookup, 3),
        None
    );
}

#[test]
fn dense_select_val_lookup_accepts_only_a_scalar_small() {
    let module_atom: Atom = "select_index".parse().expect("valid atom");
    let atom_image = PortableModuleAtomImage::new(vec![module_atom.clone()]).unwrap();
    let module_name = atom_image.locus_of(&module_atom).unwrap();
    let mut cases = (-2_i64..14)
        .enumerate()
        .map(|(ordinal, value)| {
            (
                ModuleValue::Small(value),
                Label(u32::try_from(ordinal + 1).unwrap()),
            )
        })
        .collect::<Vec<_>>();
    cases.push((ModuleValue::Small(3), Label(99)));
    let module = DreamModule::with_defaults(
        atom_image,
        module_name,
        vec![],
        vec![Instruction::SelectVal {
            src: Operand::Register(Register::X(0)),
            fail: Label(100),
            cases,
        }],
        LabelOffsets::new(),
    );

    assert_eq!(module.select_val_index_lookup(0, -2), Some(Some(Label(1))));
    assert_eq!(module.select_val_index_lookup(0, 3), Some(Some(Label(6))));
    assert_eq!(module.select_val_index_lookup(0, 14), Some(None));
    assert_eq!(module.select_val_index_lookup(1, 3), None);
}

/// The relocatable decoder accepts any `i64` Small, so a case range spanning
/// every `i64` must decline the dense index (span 2^64) rather than wrap to an
/// empty table.
#[test]
fn dense_select_val_index_declines_a_full_i64_span() {
    let module_atom: Atom = "select_index_span".parse().expect("valid atom");
    let atom_image = PortableModuleAtomImage::new(vec![module_atom.clone()]).unwrap();
    let module_name = atom_image.locus_of(&module_atom).unwrap();
    let mut cases = vec![(ModuleValue::Small(i64::MIN), Label(2))];
    cases.extend((0_i64..14).map(|value| (ModuleValue::Small(value), Label(1))));
    cases.push((ModuleValue::Small(i64::MAX), Label(3)));
    assert!(cases.len() >= DreamModule::SELECT_VAL_INDEX_MIN_CASES);
    let module = DreamModule::with_defaults(
        atom_image,
        module_name,
        vec![],
        vec![Instruction::SelectVal {
            src: Operand::Register(Register::X(0)),
            fail: Label(100),
            cases,
        }],
        LabelOffsets::new(),
    );

    assert_eq!(module.select_val_index_lookup(0, i64::MIN), None);
}

fn cache_test_module(name: &str, index: u32) -> Arc<DreamModule> {
    let _ = index;
    let atom: Atom = name.parse().expect("valid atom");
    let atom_image = PortableModuleAtomImage::new(vec![atom.clone()]).unwrap();
    let name = atom_image.locus_of(&atom).unwrap();
    Arc::new(DreamModule::with_defaults(
        atom_image,
        name,
        vec![],
        vec![Instruction::Label { n: 1 }],
        LabelOffsets::new(),
    ))
}

#[test]
fn export_call_cache_validates_epoch_and_module_table() {
    let caller = cache_test_module("caller", 1);

    caller.export_call_cache_put(0, 7, 11, 42);

    assert_eq!(
        caller.export_call_cache_get(0, 7, 11),
        Some(42),
        "matching epoch and module table should hit"
    );
    assert!(
        caller.export_call_cache_get(0, 8, 11).is_none(),
        "code epoch mismatch must miss"
    );
    assert!(
        caller.export_call_cache_get(0, 7, 12).is_none(),
        "module-table snapshot mismatch must miss"
    );
}

#[test]
fn export_call_cache_misses_before_first_write() {
    let caller = cache_test_module("caller", 1);
    // An untouched slot carries module_table_id 0, which never matches a
    // live table's Arc pointer, so it reads as a clean miss for any real
    // dispatch keys.
    assert!(
        caller.export_call_cache_get(0, 7, 11).is_none(),
        "never-written slot must miss"
    );
    // An offset past the instruction table is a miss, not a panic.
    assert!(
        caller.export_call_cache_get(999_999, 7, 11).is_none(),
        "out-of-range offset must miss"
    );
}

#[test]
fn export_call_cache_seqlock_reads_are_never_torn() {
    // Every stored triple ties entry_ip to its (epoch, module_table_id) via
    // `stamp`. A torn seqlock read -- fresh keys validated against a stale
    // offset -- would surface as a hit whose entry_ip disagrees with the
    // keys the reader queried. Hammer one shared slot with racing writers
    // cycling distinct triples and readers asserting that invariant.
    use std::sync::atomic::{AtomicBool, Ordering};

    fn stamp(epoch: u64, table_id: usize) -> usize {
        (epoch as usize)
            .wrapping_mul(0x9E37_79B9_7F4A_7C15)
            .wrapping_add(table_id.wrapping_mul(0xD1B5_4A32_D192_ED03))
    }

    let caller = cache_test_module("caller", 1);
    let stop = Arc::new(AtomicBool::new(false));
    // A handful of (epoch, module_table_id) pairs; module_table_id is
    // nonzero so it can never collide with an untouched slot.
    let keys: [(u64, usize); 4] = [(1, 101), (2, 202), (3, 303), (4, 404)];

    std::thread::scope(|scope| {
        for w in 0..4 {
            let caller = Arc::clone(&caller);
            let stop = Arc::clone(&stop);
            scope.spawn(move || {
                let mut i = w;
                while !stop.load(Ordering::Relaxed) {
                    let (e, m) = keys[i % keys.len()];
                    caller.export_call_cache_put(0, e, m, stamp(e, m));
                    i = i.wrapping_add(1);
                }
            });
        }
        // Readers run to completion while the writers contend, then we stop
        // the writers so the scope can join them.
        let readers: Vec<_> = (0..4)
            .map(|r| {
                let caller = Arc::clone(&caller);
                scope.spawn(move || {
                    for n in 0..200_000usize {
                        let (e, m) = keys[(n + r) % keys.len()];
                        if let Some(entry_ip) = caller.export_call_cache_get(0, e, m) {
                            assert_eq!(
                                entry_ip,
                                stamp(e, m),
                                "torn read: entry_ip does not match its validation keys"
                            );
                        }
                    }
                })
            })
            .collect();
        for reader in readers {
            reader.join().expect("reader thread panicked (torn read)");
        }
        stop.store(true, Ordering::Relaxed);
    });
}

mod instruction_size {
    use super::*;

    /// Every loaded module is a `Vec<Instruction>`, walked on the hot dispatch
    /// path, so `size_of::<Instruction>()` is the per-opcode cache footprint:
    /// the enum is the max over its ~130 variants, so one fat COLD variant taxes the
    /// density of the whole stream. Boxing the cold `MakeFun3` payload keeps
    /// its atom loci and environment vector from setting that width. The next tier is the hot
    /// `ExtFunc`-bearing `CallExt`/`CallExtOnly` (an external call target;
    /// boxing those would add an indirection on the HOT call path -- left
    /// inline). This guard fails if a new or grown variant re-inflates the
    /// enum: box the cold giant rather than taxing every instruction.
    #[test]
    fn instruction_stays_dense() {
        assert_eq!(
            std::mem::size_of::<MakeFun3Args>(),
            88,
            "MakeFun3 must retain old_index without widening the instruction"
        );
        let size = std::mem::size_of::<Instruction>();
        assert_eq!(
            size, 72,
            "size_of::<Instruction>() = {size}, expected 72: box the cold giant \
             (cf. MakeFun3) rather than widening every instruction"
        );
    }

    #[cfg(target_pointer_width = "64")]
    #[test]
    fn local_fun_declarations_add_only_the_bounded_cold_header_delta() {
        assert_eq!(
            std::mem::size_of::<LocalFunDeclarations>(),
            48,
            "installed declarations retain only ordered rows and the canonical projection"
        );
        assert_eq!(
            std::mem::size_of::<ModuleMetadata>(),
            152,
            "portable metadata indices replace detached term owners without retaining validation storage"
        );
        assert_eq!(
            std::mem::size_of::<DreamModule>(),
            704,
            "the module retains one branded source image, one appended portable-root vector, \
             and the native process-entry origin flag"
        );
    }
}
