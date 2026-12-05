use super::*;
use crate::region::RegionOwner;
use dreamvm_core_word::{ATOM_EXIT_UPPER, AtomLimit, NodeIdentityTable, NodeSlot};

fn atom(atoms: &AtomTable, name: &str) -> RawWord {
    RawWord::atom(atoms.intern(name))
}

fn spec(heap: &mut HeapMut<'_>, head: RawWord, body: RawWord) -> RawWord {
    let body = heap.alloc_cons(body, RawWord::NIL);
    let clause = heap.alloc_tuple(&[head, RawWord::NIL, body]);
    heap.alloc_cons(clause, RawWord::NIL)
}

#[test]
fn sparse_variables_respect_atom_capacity() {
    let bootstrap = AtomTable::new();
    let atoms = AtomTable::with_limit(AtomLimit::from_exact_cap(bootstrap.len() as u32 + 1));
    let variable = RawWord::atom(atoms.try_intern("$25").unwrap());
    RegionOwner::with_capacity(64, 0)
        .with_heap_mut(|heap| {
            let source = spec(heap, variable, variable);
            assert!(matches!(
                CompiledMatchSpec::compile_from_heap(heap, &atoms, source),
                Err(HeapErr::SystemLimit)
            ));
            assert_eq!(atoms.lookup("$0"), None);
        })
        .unwrap();
}

#[test]
fn sparse_variables_reject_normalized_duplicate_map_keys() {
    let atoms = AtomTable::new();
    RegionOwner::with_capacity(128, 0)
        .with_heap_mut(|heap| {
            let map = crate::flatmap::alloc_flatmap_pairs_raw(
                heap,
                &[
                    (atom(&atoms, "$0"), RawWord::small(1)),
                    (atom(&atoms, "$4294967296"), RawWord::small(2)),
                ],
            )
            .unwrap();
            let body = heap.alloc_tuple2(atom(&atoms, "const"), map);
            let source = spec(heap, atom(&atoms, "$25"), body);

            assert!(matches!(
                CompiledMatchSpec::compile_from_heap(heap, &atoms, source),
                Err(HeapErr::BadArg)
            ));
            let host = LocalProcess {
                self_pid: RawWord::NIL,
                node: 0,
            };
            let result = test(
                heap,
                &atoms,
                &host,
                RawWord::small(0),
                source,
                atom(&atoms, "table"),
            )
            .unwrap();
            assert_eq!(
                tuple_elems(&*heap, result).unwrap()[0],
                atom(&atoms, "error")
            );
        })
        .unwrap();
}

#[test]
fn table_specs_identify_native_records_by_module_and_name() {
    let atoms = AtomTable::new();
    let module = atom(&atoms, "probe_mod");
    let name = atom(&atoms, "rec");
    let var = atom(&atoms, "$1");
    let host = LocalProcess {
        self_pid: RawWord::NIL,
        node: 0,
    };
    RegionOwner::with_capacity(128, 0)
        .with_heap_mut(|heap| {
            let top = heap.young_top;
            heap.young[top..top + 3].copy_from_slice(&[
                RawWord::native_rec_header(0, true),
                RawWord(
                    (u64::from(module.as_atom().unwrap()) << 32)
                        | u64::from(name.as_atom().unwrap()),
                ),
                RawWord::EMPTY_TUPLE,
            ]);
            heap.young_top += 3;
            let record = RawWord::direct(TAG_BOXED, SPACE_YOUNG, top);
            let row = DetachedRow::from_heap_mut(heap, record).unwrap();
            let tuple = heap.alloc_tuple(&[name]);
            let tuple = DetachedRow::from_heap_mut(heap, tuple).unwrap();
            for (query_mod, query_name, expected) in [
                (module, name, ATOM_TRUE),
                (name, name, ATOM_FALSE),
                (module, module, ATOM_FALSE),
            ] {
                let body =
                    heap.alloc_tuple(&[atom(&atoms, "is_record"), var, query_mod, query_name]);
                let source = spec(heap, var, body);
                let compiled = CompiledMatchSpec::compile_from_heap(heap, &atoms, source).unwrap();
                let mut state = ScanState::new();
                for (row, expected) in [(&row, expected), (&tuple, ATOM_FALSE)] {
                    assert_eq!(
                        compiled.eval_row_to_heap(row, &mut state, Some(&atoms), &host, heap),
                        Some(RawWord::atom(expected)),
                    );
                    assert_eq!(
                        compiled.eval_to_heap_interp_only(
                            row,
                            &mut state,
                            Some(&atoms),
                            &host,
                            heap
                        ),
                        Some(RawWord::atom(expected)),
                    );
                }
            }
        })
        .unwrap();
}

#[test]
fn table_specs_resolve_remote_nodes_and_reject_unknown_slots() {
    struct NodeHost {
        local: u32,
        remote: u32,
    }

    impl Host for NodeHost {
        fn self_pid(&self) -> RawWord {
            RawWord::NIL
        }

        fn node(&self) -> u32 {
            self.local
        }

        fn remote_node(&self, slot: u32) -> Option<u32> {
            (slot == 1 << 17).then_some(self.remote)
        }
    }

    let atoms = AtomTable::new();
    let nodes = Arc::new(NodeIdentityTable::new());
    let slot = nodes.intern("remote_node", 1);
    let remote = atom(&atoms, "remote_node");
    atoms.attach_node_table(nodes);
    let host = NodeHost {
        local: atoms.intern("local_node"),
        remote: atoms.intern("wide_slot_node"),
    };
    RegionOwner::with_capacity(128, 0)
        .with_heap_mut(|heap| {
            let var = atom(&atoms, "$1");
            let body = heap.alloc_tuple2(atom(&atoms, "node"), var);
            let source = spec(heap, var, body);
            let compiled = CompiledMatchSpec::compile_from_heap(heap, &atoms, source).unwrap();
            let mut state = ScanState::new();
            for (slot, ids, expected) in [
                (slot, &[1, 2, 3][..], remote),
                (NodeSlot(1 << 17), &[1, 2, 3, 4], RawWord::atom(host.remote)),
                (
                    NodeSlot(slot.0 + 1),
                    &[1, 2, 3, 4],
                    RawWord::atom(ATOM_EXIT_UPPER),
                ),
            ] {
                let reference =
                    dreamvm_core_word::erly_bridge::external_ref_words(slot, ids).unwrap();
                let top = heap.young_top;
                let words = reference.as_words();
                heap.young[top..top + words.len()].copy_from_slice(words);
                heap.young_top += words.len();
                let reference = RawWord::direct(TAG_BOXED, SPACE_YOUNG, top);
                let row = DetachedRow::from_heap_mut(heap, reference).unwrap();
                assert_eq!(
                    compiled.eval_row_to_heap(&row, &mut state, Some(&atoms), &host, heap),
                    Some(expected),
                );
            }
        })
        .unwrap();
}

#[test]
fn structured_tuple_projection_resolves_compound_constant() {
    let atoms = AtomTable::new();
    let host = LocalProcess {
        self_pid: RawWord::NIL,
        node: 0,
    };
    RegionOwner::with_capacity(128, 0)
        .with_heap_mut(|heap| {
            let five = RawWord::small(5);
            let subject = heap.alloc_tuple(&[five]);
            let row = DetachedRow::from_heap_mut(heap, subject).unwrap();
            let tail = heap.alloc_cons(RawWord::small(2), RawWord::NIL);
            let list = heap.alloc_cons(RawWord::small(1), tail);
            let expected = heap.alloc_tuple2(five, list);

            let var = atom(&atoms, "$1");
            let head = heap.alloc_tuple(&[var]);
            let constant = heap.alloc_tuple2(atom(&atoms, "const"), list);
            let pair = heap.alloc_tuple2(var, constant);
            let body = heap.alloc_tuple(&[pair]);
            let source = spec(heap, head, body);
            let compiled = CompiledMatchSpec::compile_from_heap(heap, &atoms, source).unwrap();
            assert!(compiled.program.clauses[0].fast.is_some());

            let mut state = ScanState::new();
            let interpreted = compiled
                .eval_to_heap_interp_only(&row, &mut state, Some(&atoms), &host, heap)
                .unwrap();
            assert!(crate::compare::beam_eq_exact_in_heap(
                heap,
                None,
                interpreted,
                expected
            ));
            let structured = compiled
                .eval_row_to_heap(&row, &mut state, Some(&atoms), &host, heap)
                .unwrap();
            assert!(
                crate::compare::beam_eq_exact_in_heap(heap, None, structured, interpreted),
                "structured tuple projection differs from the interpreter"
            );
        })
        .unwrap();
}

#[test]
fn table_specs_compare_local_and_wire_funs_by_identity() {
    use dreamvm_core_word::{
        CLOSURE_FLAG_HAS_MOD_ID, CLOSURE_FLAG_WIRE_FUN, FunIdentity, FunIdentityTable, FunLambda,
    };

    let atoms = AtomTable::new();
    let module = atoms.intern("probe_mod");
    let funs = Arc::new(FunIdentityTable::default());
    funs.record(
        42,
        FunIdentity {
            module_atom: module,
            uniq: [0; 16],
            lambdas: vec![FunLambda {
                index: 7,
                old_uniq: 11,
                arity: 1,
            }]
            .into(),
        },
    );
    atoms.attach_fun_table(funs);
    let host = LocalProcess {
        self_pid: RawWord::NIL,
        node: 0,
    };
    let yes = RawWord::atom(ATOM_TRUE);
    RegionOwner::with_capacity(256, 0)
        .with_heap_mut(|heap| {
            let local = heap.alloc_closure(CLOSURE_FLAG_HAS_MOD_ID, 42, &[]);
            let uniq = crate::binary::alloc_binary_raw(heap, &[0; 16]);
            let wire = heap.alloc_closure(
                CLOSURE_FLAG_WIRE_FUN,
                (7 << 32) | u64::from(module),
                &[
                    RawWord::small(1 << 32),
                    RawWord::small(11),
                    uniq,
                    RawWord::local_pid(0, 1, 0),
                ],
            );
            let row = heap.alloc_tuple2(local, wire);
            let row = DetachedRow::from_heap_mut(heap, row).unwrap();
            let x = atom(&atoms, "$1");
            let y = atom(&atoms, "$2");
            let equal = heap.alloc_tuple(&[atom(&atoms, "=:="), x, y]);
            let distinct = heap.alloc_tuple2(x, y);
            let repeat = heap.alloc_tuple2(x, x);
            let guard = heap.alloc_cons(equal, RawWord::NIL);
            let body = heap.alloc_cons(yes, RawWord::NIL);
            let comparison = heap.alloc_tuple(&[distinct, guard, body]);
            let comparison = heap.alloc_cons(comparison, RawWord::NIL);
            let pattern = spec(heap, repeat, yes);
            let literal_key =
                crate::flatmap::alloc_flatmap_pairs_raw(heap, &[(local, yes)]).unwrap();
            let map = crate::flatmap::alloc_flatmap_pairs_raw(heap, &[(wire, yes)]).unwrap();
            let map_row = DetachedRow::from_heap_mut(heap, map).unwrap();
            let lookup = heap.alloc_tuple(&[atom(&atoms, "map_get"), local, x]);
            let lookup = spec(heap, x, lookup);
            let map_pattern = spec(heap, literal_key, yes);
            let literal = heap.alloc_tuple2(x, local);
            let literal = spec(heap, literal, yes);
            for (source, row) in [
                (comparison, &row),
                (pattern, &row),
                (literal, &row),
                (lookup, &map_row),
                (map_pattern, &map_row),
            ] {
                let compiled = CompiledMatchSpec::compile_from_heap(heap, &atoms, source).unwrap();
                let mut state = ScanState::new();
                assert!(compiled.matches_true_interp_only(row, &mut state, Some(&atoms), &host));
                assert!(compiled.matches_true_row(row, &mut state, Some(&atoms), &host));
            }
        })
        .unwrap();
}

#[test]
fn jit_publication_reports_the_installed_accelerator() {
    struct TrueProjection;
    impl CompiledMatchSpecAccel for TrueProjection {
        fn eval_row(
            &self,
            _root: RawWord,
            _row_words: &[RawWord],
            _out_slots: &mut [RawWord; MS_JIT_MAX_SLOTS],
        ) -> u64 {
            MS_JIT_MATCH_TRUE
        }
    }

    register_match_spec_jit_compiler(|spec| {
        // A spec with slots and no clauses can only come from this test.
        if spec.program.clauses.is_empty() && spec.program.slots == 1 {
            spec.set_accel(Arc::new(TrueProjection));
        }
        None
    });
    assert!(
        CompiledMatchSpec::from_program(Program::without_constants(Vec::new(), 1))
            .ensure_jit_compiled()
    );
}

#[test]
fn native_lowering_bounds_depth_and_leaves_rust_evaluation_available() {
    let atoms = AtomTable::new();
    let host = LocalProcess {
        self_pid: RawWord::NIL,
        node: 0,
    };
    let wildcard = atom(&atoms, "_");
    let yes = RawWord::atom(ATOM_TRUE);
    RegionOwner::with_capacity(1024, 0)
        .with_heap_mut(|heap| {
            let mut subject = yes;
            let mut head = wildcard;
            let mut body = atom(&atoms, "$_");
            let not = atom(&atoms, "not");
            let element = atom(&atoms, "element");
            let mut guard = yes;
            for _ in 0..MS_JIT_MAX_DEPTH {
                subject = heap.alloc_tuple(&[subject]);
                head = heap.alloc_tuple(&[head]);
                body = heap.alloc_tuple(&[element, RawWord::small(1), body]);
                guard = heap.alloc_tuple2(not, guard);
            }
            let row = DetachedRow::from_heap_mut(heap, subject).unwrap();
            let mut state = ScanState::new();

            let deep_head = spec(heap, head, yes);
            let compiled = CompiledMatchSpec::compile_from_heap(heap, &atoms, deep_head).unwrap();
            assert!(compiled.export_jit_ir().is_none());
            assert!(compiled.matches_true_row(&row, &mut state, Some(&atoms), &host));

            let guards = heap.alloc_cons(guard, RawWord::NIL);
            let body = heap.alloc_cons(body, RawWord::NIL);
            let clause = heap.alloc_tuple(&[wildcard, guards, body]);
            let source = heap.alloc_cons(clause, RawWord::NIL);
            let compiled = CompiledMatchSpec::compile_from_heap(heap, &atoms, source).unwrap();
            let ir = compiled.export_jit_ir().unwrap();
            assert!(matches!(
                ir.clauses[0].guards[..],
                [MsIrGuard::FallbackInterp]
            ));
            assert!(matches!(ir.clauses[0].body, MsIrBody::FallbackInterp));
            assert!(compiled.matches_true_row(&row, &mut state, Some(&atoms), &host));
        })
        .unwrap();
}

#[test]
fn match_object_patterns_deeper_than_the_spec_bound_are_refused() {
    let atoms = AtomTable::new();
    let leaf = atom(&atoms, "x");
    RegionOwner::with_capacity(1 << 16, 0)
        .with_heap_mut(|heap| {
            let mut pattern = leaf;
            for level in 1..=lint::MAX_DEPTH + 1 {
                pattern = heap.alloc_tuple(&[pattern]);
                if level == 32 {
                    assert!(
                        CompiledMatchSpec::compile_match_object_from_heap(heap, &atoms, pattern)
                            .is_ok()
                    );
                }
            }
            // One level past the bound is refused before the recursive compile runs.
            assert!(matches!(
                CompiledMatchSpec::compile_match_object_from_heap(heap, &atoms, pattern),
                Err(HeapErr::SystemLimit)
            ));
        })
        .unwrap();
}

#[test]
fn trace_test_matches_an_improper_argument_list_by_its_prefix_and_orders_flags() {
    // OTP 29.1.2: `erlang:match_spec_test([a|b],
    //   [{[a], [], [{exception_trace}, {return_trace}]}], trace)`
    // returns `{ok, true, [return_trace, exception_trace], []}`.
    let atoms = AtomTable::new();
    let host = LocalProcess {
        self_pid: RawWord::NIL,
        node: 0,
    };
    RegionOwner::with_capacity(256, 0)
        .with_heap_mut(|heap| {
            let a = atom(&atoms, "a");
            let against = heap.alloc_cons(a, atom(&atoms, "b"));
            let head = heap.alloc_cons(a, RawWord::NIL);
            let exception = heap.alloc_tuple(&[atom(&atoms, "exception_trace")]);
            let ret = heap.alloc_tuple(&[atom(&atoms, "return_trace")]);
            let body = heap.alloc_cons(ret, RawWord::NIL);
            let body = heap.alloc_cons(exception, body);
            let clause = heap.alloc_tuple(&[head, RawWord::NIL, body]);
            let source = heap.alloc_cons(clause, RawWord::NIL);
            let result = test(heap, &atoms, &host, against, source, atom(&atoms, "trace")).unwrap();
            let fields = tuple_elems(&*heap, result).unwrap();
            assert_eq!(fields[0], atom(&atoms, "ok"));
            assert_eq!(fields[1], RawWord::atom(dreamvm_core_word::ATOM_TRUE));
            assert_eq!(
                list_items(&*heap, fields[2]),
                (
                    vec![
                        atom(&atoms, "return_trace"),
                        atom(&atoms, "exception_trace")
                    ],
                    RawWord::NIL
                )
            );
            assert_eq!(fields[3], RawWord::NIL);
        })
        .unwrap();
}
