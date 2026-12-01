//! Term order, `=:=`, `==` and the map hashes agree on every term kind.
//!
//! Only terms that are `=:=` tie in exact term order, and they hash alike in the
//! large-map and ETS hashes. A loaded fun and its decoded copy are one fun;
//! decoded funs that differ in their 16-byte `uniq` or arity are distinct funs
//! that never tie. Maps compare by contents, whatever order their storage holds
//! the keys in, and remote references compare by their ids, whatever id count
//! the wire carried. Map operations place keys by order or hash and identify
//! them by `=:=`.

#![forbid(unsafe_code)]
#![allow(missing_docs, clippy::missing_errors_doc, clippy::missing_panics_doc)]

use core::cmp::Ordering;
use std::sync::Arc;

use dreamvm_core_heap::binary::alloc_binary_raw;
use dreamvm_core_heap::compare::{
    beam_cmp_in_heap, beam_eq_arith_in_heap, beam_eq_exact_in_heap, beam_eq_exact_in_source,
};
use dreamvm_core_heap::etf_wire::{
    EtfDecodeErr, EtfDecodeOpts, VmIdentity, decode_etf_v131_to_heap,
};
use dreamvm_core_heap::ets_full::hash_term_exact;
use dreamvm_core_heap::flatmap::{
    alloc_flatmap_keys, alloc_flatmap_pairs_with_atoms_raw, alloc_flatmap_with_descriptor_raw,
    flatmap_or_hamt_get_in_heap,
};
use dreamvm_core_heap::hamt::{
    alloc_empty_hamt_raw, alloc_hamt_from_pairs, dream_map_hash64, for_each_hamt_pair_raw,
    hamt_insert_with_custom_hash_raw, hamt_remove_raw, hamt_update_existing_raw, map_put_raw,
};
use dreamvm_core_heap::term_cmp::map_size;
use dreamvm_core_heap::{HeapErr, HeapMut, RegionOwner};
use dreamvm_core_word::{
    AtomTable, CLOSURE_FLAG_EXT_FUN, CLOSURE_FLAG_HAS_MOD_ID, CLOSURE_FLAG_WIRE_FUN, FunIdentity,
    FunIdentityTable, FunLambda, NodeIdentityTable, RawWord,
};

/// The generation every local fun here belongs to.
const MOD_ID: u32 = 9;
/// Its module's MD5: the `uniq` a decoded copy of its funs carries.
const MD5: [u8; 16] = [0xA5; 16];
const OLD_UNIQ: i32 = 5;

struct Vm {
    atoms: Arc<AtomTable>,
    nodes: Arc<NodeIdentityTable>,
    local_id: VmIdentity,
    module: u32,
}

impl Vm {
    fn new() -> Self {
        let atoms = Arc::new(AtomTable::with_bootstrap());
        let nodes = Arc::new(NodeIdentityTable::new());
        atoms.attach_node_table(Arc::clone(&nodes));
        let module = atoms.intern("term_identity_probe");
        let funs = Arc::new(FunIdentityTable::default());
        funs.record(
            MOD_ID,
            FunIdentity {
                module_atom: module,
                uniq: MD5,
                lambdas: vec![
                    FunLambda {
                        index: 0,
                        old_uniq: OLD_UNIQ,
                        arity: 0,
                    },
                    FunLambda {
                        index: 1,
                        old_uniq: OLD_UNIQ,
                        arity: 1,
                    },
                ]
                .into(),
            },
        );
        atoms.attach_fun_table(funs);
        let local_id = VmIdentity::new(&atoms, "nonode@nohost", 0);
        Self {
            atoms,
            nodes,
            local_id,
            module,
        }
    }

    fn tables(&self) -> Option<&AtomTable> {
        Some(&self.atoms)
    }

    /// Lambda `lambda` of the loaded generation, as `make_fun3` lays it out.
    fn local_fun(heap: &mut HeapMut<'_>, lambda: u32, env: &[RawWord]) -> RawWord {
        heap.alloc_closure(
            CLOSURE_FLAG_HAS_MOD_ID,
            (u64::from(lambda) << 32) | u64::from(MOD_ID),
            env,
        )
    }

    /// A decoded `NEW_FUN_EXT` of this module, as the decoder keeps a fun no loaded
    /// generation resolves: `[(arity << 32) | old_index, old_uniq, uniq, creator | env]`.
    fn wire_fun(
        &self,
        heap: &mut HeapMut<'_>,
        index: u32,
        arity: u8,
        uniq: [u8; 16],
        env: &[RawWord],
    ) -> RawWord {
        let uniq = alloc_binary_raw(heap, &uniq);
        let mut words = vec![
            RawWord::small((i64::from(arity) << 32) | i64::from(index)),
            RawWord::small(i64::from(OLD_UNIQ)),
            uniq,
            RawWord::local_pid(0, 1, 0),
        ];
        words.extend_from_slice(env);
        heap.alloc_closure(
            CLOSURE_FLAG_WIRE_FUN,
            (u64::from(index) << 32) | u64::from(self.module),
            &words,
        )
    }

    /// A reference of node `a@b` decoded from `NEWER_REFERENCE_EXT` with `ids`.
    fn remote_ref(&self, heap: &mut HeapMut<'_>, ids: &[u32]) -> RawWord {
        let mut bytes = vec![131, 90, 0, ids.len() as u8, 119, 3];
        bytes.extend_from_slice(b"a@b");
        bytes.extend_from_slice(&1u32.to_be_bytes());
        for id in ids {
            bytes.extend_from_slice(&id.to_be_bytes());
        }
        self.decode(heap, &bytes).unwrap()
    }

    fn decode(&self, heap: &mut HeapMut<'_>, bytes: &[u8]) -> Result<RawWord, EtfDecodeErr> {
        decode_etf_v131_to_heap(
            bytes,
            heap,
            &self.atoms,
            &self.nodes,
            &self.local_id,
            None,
            EtfDecodeOpts::default(),
        )
        .map(|decoded| decoded.root)
    }

    fn large_map(&self, heap: &mut HeapMut<'_>, pairs: &[(RawWord, RawWord)]) -> RawWord {
        let mut map = alloc_empty_hamt_raw(heap);
        for i in 1..=40 {
            map = map_put_raw(
                heap,
                self.tables(),
                map,
                RawWord::small(i),
                RawWord::small(i),
            )
            .unwrap();
        }
        for &(k, v) in pairs {
            map = map_put_raw(heap, self.tables(), map, k, v).unwrap();
        }
        map
    }
}

/// A two-key flatmap that stores its keys in exactly the order given.
fn flatmap_in_order(heap: &mut HeapMut<'_>, pairs: &[(RawWord, RawWord)]) -> RawWord {
    let keys: Vec<RawWord> = pairs.iter().map(|&(k, _)| k).collect();
    let vals: Vec<RawWord> = pairs.iter().map(|&(_, v)| v).collect();
    let keys = alloc_flatmap_keys(heap, &keys);
    alloc_flatmap_with_descriptor_raw(heap, 0, keys, &vals).unwrap()
}

fn atom(vm: &Vm, name: &str) -> RawWord {
    RawWord::atom(vm.atoms.intern(name))
}

fn with_heap<R>(f: impl FnOnce(&mut HeapMut<'_>) -> R) -> R {
    let mut owner = RegionOwner::with_capacity(1 << 16, 0);
    let (r, overflow) = owner.with_heap_mut(f).unwrap();
    assert!(overflow.is_none(), "the probe heap holds every term");
    r
}

#[test]
fn term_order_ties_exactly_on_exact_equality_and_equal_terms_hash_alike() {
    let vm = Vm::new();
    with_heap(|heap| {
        let tables = vm.tables();
        let (one, two) = (RawWord::small(1), RawWord::small(2));
        let (a, b) = (atom(&vm, "a"), atom(&vm, "b"));
        let f0 = Vm::local_fun(heap, 0, &[]);
        let f0_wire = vm.wire_fun(heap, 0, 0, MD5, &[]);
        let w1 = vm.wire_fun(heap, 0, 0, [1; 16], &[]);
        let w2 = vm.wire_fun(heap, 0, 0, [2; 16], &[]);
        let arity = vm.wire_fun(heap, 0, 1, MD5, &[]);
        let f1_a = Vm::local_fun(heap, 1, &[a]);
        let f1_a_wire = vm.wire_fun(heap, 1, 1, MD5, &[a]);
        let f1_b = Vm::local_fun(heap, 1, &[b]);
        let export = heap.alloc_closure(
            CLOSURE_FLAG_EXT_FUN,
            (u64::from(vm.atoms.intern("lists")) << 32) | u64::from(vm.atoms.intern("map")),
            &[RawWord::small(2)],
        );
        let ref_short = vm.remote_ref(heap, &[17]);
        let ref_padded = vm.remote_ref(heap, &[17, 0, 0, 0, 0]);
        let ref_other = vm.remote_ref(heap, &[18]);
        let float_one = heap.alloc_float(1.0);
        // `X` and `Y` hold the same pairs with their keys stored in opposite orders,
        // `X2` names the loaded fun by its decoded copy, and `Z` swaps the values.
        let x = flatmap_in_order(heap, &[(f0, one), (w1, two)]);
        let y = flatmap_in_order(heap, &[(w1, two), (f0, one)]);
        let x2 =
            alloc_flatmap_pairs_with_atoms_raw(heap, tables, &[(w1, two), (f0_wire, one)]).unwrap();
        let z = flatmap_in_order(heap, &[(f0, two), (w1, one)]);
        let large_a = vm.large_map(heap, &[(f0, one), (w1, two)]);
        let large_b = vm.large_map(heap, &[(w1, two), (f0, one)]);
        let large_wire = vm.large_map(heap, &[(f0_wire, one), (w1, two)]);
        let int_key = alloc_flatmap_pairs_with_atoms_raw(heap, tables, &[(one, a)]).unwrap();
        let float_key =
            alloc_flatmap_pairs_with_atoms_raw(heap, tables, &[(float_one, a)]).unwrap();

        let terms = [
            ("f0", f0),
            ("f0_wire", f0_wire),
            ("w1", w1),
            ("w2", w2),
            ("arity", arity),
            ("f1_a", f1_a),
            ("f1_a_wire", f1_a_wire),
            ("f1_b", f1_b),
            ("export", export),
            ("ref_short", ref_short),
            ("ref_padded", ref_padded),
            ("ref_other", ref_other),
            ("one", one),
            ("float_one", float_one),
            ("x", x),
            ("y", y),
            ("x2", x2),
            ("z", z),
            ("large_a", large_a),
            ("large_b", large_b),
            ("large_wire", large_wire),
            ("int_key", int_key),
            ("float_key", float_key),
        ];
        let classes: &[&[&str]] = &[
            &["f0", "f0_wire"],
            &["f1_a", "f1_a_wire"],
            &["ref_short", "ref_padded"],
            &["x", "y", "x2"],
            &["large_a", "large_b", "large_wire"],
        ];
        let same_class =
            |p: &str, q: &str| p == q || classes.iter().any(|c| c.contains(&p) && c.contains(&q));
        let funs = tables.and_then(AtomTable::fun_table);

        for &(pn, p) in &terms {
            for &(qn, q) in &terms {
                let eq = beam_eq_exact_in_heap(heap, tables, p, q);
                let ord = beam_cmp_in_heap(heap, tables, p, q, true);
                assert_eq!(eq, same_class(pn, qn), "{pn} =:= {qn}");
                assert_eq!(
                    ord == Ordering::Equal,
                    eq,
                    "{pn} vs {qn}: order ties on =:="
                );
                assert_eq!(
                    ord,
                    beam_cmp_in_heap(heap, tables, q, p, true).reverse(),
                    "{pn} vs {qn}: antisymmetric"
                );
                assert_eq!(
                    beam_eq_exact_in_source(&*heap, tables, p, q),
                    eq,
                    "{pn} vs {qn}"
                );
                let numbers = [pn, qn] == ["one", "float_one"] || [pn, qn] == ["float_one", "one"];
                assert_eq!(
                    beam_eq_arith_in_heap(heap, tables, p, q),
                    eq || numbers,
                    "{pn} == {qn}: only numbers differ between == and =:="
                );
                if eq {
                    assert_eq!(
                        dream_map_hash64(&*heap, p, funs),
                        dream_map_hash64(&*heap, q, funs),
                        "{pn} and {qn} share a large-map hash"
                    );
                    assert_eq!(
                        hash_term_exact(&*heap, p, funs),
                        hash_term_exact(&*heap, q, funs),
                        "{pn} and {qn} share an ETS hash"
                    );
                }
            }
        }
        for &(pn, p) in &terms {
            for &(qn, q) in &terms {
                for &(rn, r) in &terms {
                    let pq = beam_cmp_in_heap(heap, tables, p, q, true);
                    let qr = beam_cmp_in_heap(heap, tables, q, r, true);
                    if pq != Ordering::Greater && qr != Ordering::Greater {
                        assert_ne!(
                            beam_cmp_in_heap(heap, tables, p, r, true),
                            Ordering::Greater,
                            "{pn} =< {qn} =< {rn} is transitive"
                        );
                    }
                }
            }
        }
        // Decoded funs that differ only in `uniq` do not collide in the map hash.
        assert_ne!(
            dream_map_hash64(&*heap, w1, funs),
            dream_map_hash64(&*heap, w2, funs)
        );
    });
}

#[test]
fn a_loaded_fun_is_distinct_from_decoded_funs_of_other_code() {
    let vm = Vm::new();
    with_heap(|heap| {
        let tables = vm.tables();
        // The loaded fun and two decoded funs that agree on module, index, `old_uniq`
        // and free variables, but carry other `uniq`s, are three distinct funs.
        let f = Vm::local_fun(heap, 0, &[]);
        let w1 = vm.wire_fun(heap, 0, 0, [1; 16], &[]);
        let w2 = vm.wire_fun(heap, 0, 0, [2; 16], &[]);
        for (p, q) in [(f, w1), (f, w2), (w1, w2)] {
            assert!(!beam_eq_exact_in_heap(heap, tables, p, q));
        }
        let map = vm.large_map(heap, &[(w1, RawWord::small(1)), (w2, RawWord::small(2))]);
        assert_eq!(map_size(&*heap, map), Some(42));
        assert_eq!(
            flatmap_or_hamt_get_in_heap(heap, tables, map, f),
            Err(HeapErr::BadKey)
        );
        let removed = hamt_remove_raw(heap, tables, map, f).unwrap();
        assert!(removed.is_none(), "no key is =:= to the loaded fun");
    });
}

#[test]
fn large_maps_with_reordered_keys_are_one_key_of_an_outer_map() {
    let vm = Vm::new();
    with_heap(|heap| {
        let tables = vm.tables();
        let (one, two) = (RawWord::small(1), RawWord::small(2));
        let f0 = Vm::local_fun(heap, 0, &[]);
        let w1 = vm.wire_fun(heap, 0, 0, [1; 16], &[]);
        let a = vm.large_map(heap, &[(f0, one), (w1, two)]);
        let b = vm.large_map(heap, &[(w1, two), (f0, one)]);
        let hit = atom(&vm, "hit");
        let outer = alloc_flatmap_pairs_with_atoms_raw(heap, tables, &[(a, hit)]).unwrap();
        assert_eq!(flatmap_or_hamt_get_in_heap(heap, tables, outer, b), Ok(hit));
        let changed = atom(&vm, "changed");
        let updated = map_put_raw(heap, tables, outer, b, changed).unwrap();
        assert_eq!(map_size(&*heap, updated), Some(1));
        assert_eq!(
            flatmap_or_hamt_get_in_heap(heap, tables, updated, a),
            Ok(changed)
        );

        let large_outer = vm.large_map(heap, &[(a, hit)]);
        let replaced = hamt_update_existing_raw(heap, tables, large_outer, b, changed)
            .unwrap()
            .expect("the =:= key is present");
        assert_eq!(map_size(&*heap, replaced), Some(41));
        assert_eq!(
            flatmap_or_hamt_get_in_heap(heap, tables, replaced, a),
            Ok(changed)
        );
        let removed = hamt_remove_raw(heap, tables, large_outer, b)
            .unwrap()
            .expect("the =:= key is removed");
        assert_eq!(map_size(&*heap, removed), Some(40));
    });
}

#[test]
fn padded_remote_references_are_one_large_map_key() {
    let vm = Vm::new();
    with_heap(|heap| {
        let tables = vm.tables();
        let short = vm.remote_ref(heap, &[17]);
        let mid = vm.remote_ref(heap, &[17, 0, 0]);
        let padded = vm.remote_ref(heap, &[17, 0, 0, 0, 0]);
        let map = vm.large_map(
            heap,
            &[
                (short, RawWord::small(1)),
                (mid, RawWord::small(2)),
                (padded, RawWord::small(3)),
            ],
        );
        assert_eq!(map_size(&*heap, map), Some(41));
        assert_eq!(
            flatmap_or_hamt_get_in_heap(heap, tables, map, short),
            Ok(RawWord::small(3))
        );
        let pairs: Vec<_> = (1..=40)
            .map(|i| (RawWord::small(i), RawWord::small(i)))
            .chain([(short, RawWord::small(1)), (padded, RawWord::small(3))])
            .collect();
        let mut sorted = pairs.clone();
        sorted.sort_by(|(p, _), (q, _)| beam_cmp_in_heap(heap, tables, *p, *q, true));
        assert!(
            sorted
                .windows(2)
                .any(|w| beam_eq_exact_in_heap(heap, tables, w[0].0, w[1].0)),
            "sorting brings the two layouts together"
        );
    });
}

#[test]
fn replacing_a_colliding_key_keeps_its_collision_node_sorted() {
    let vm = Vm::new();
    with_heap(|heap| {
        let tables = vm.tables();
        let (one, two, three) = (RawWord::small(1), RawWord::small(2), RawWord::small(3));
        let f0 = Vm::local_fun(heap, 0, &[]);
        let w1 = vm.wire_fun(heap, 0, 0, [1; 16], &[]);
        let w2 = vm.wire_fun(heap, 0, 0, [2; 16], &[]);
        // `X =:= Y` with their keys stored in opposite orders; `Z` swaps two values.
        let x = flatmap_in_order(heap, &[(f0, one), (w1, two), (w2, three)]);
        let y = flatmap_in_order(heap, &[(w2, three), (w1, two), (f0, one)]);
        let z = flatmap_in_order(heap, &[(f0, two), (w1, one), (w2, three)]);
        const HASH: u64 = 0x5EED_5EED_5EED_5EED;
        let mut map = alloc_empty_hamt_raw(heap);
        for i in 1..=40 {
            map = map_put_raw(heap, tables, map, RawWord::small(i), RawWord::small(i)).unwrap();
        }
        let (old, new, zv) = (atom(&vm, "old"), atom(&vm, "new"), atom(&vm, "z"));
        map = hamt_insert_with_custom_hash_raw(heap, tables, map, x, old, HASH).unwrap();
        map = hamt_insert_with_custom_hash_raw(heap, tables, map, z, zv, HASH).unwrap();
        map = hamt_insert_with_custom_hash_raw(heap, tables, map, y, new, HASH).unwrap();
        assert_eq!(map_size(&*heap, map), Some(42));
        let mut colliding = Vec::new();
        for_each_hamt_pair_raw(&*heap, map, |k, v| {
            if k.as_small().is_none() {
                colliding.push((k, v));
            }
        })
        .unwrap();
        assert_eq!(colliding.len(), 2);
        assert_eq!(
            beam_cmp_in_heap(heap, tables, colliding[0].0, colliding[1].0, true),
            Ordering::Less,
            "the collision node stays in term order"
        );
        let x_value = colliding
            .iter()
            .find(|(k, _)| beam_eq_exact_in_heap(heap, tables, *k, x))
            .map(|&(_, v)| v);
        assert_eq!(x_value, Some(new));
    });
}

#[test]
fn bulk_built_large_maps_keep_distinct_funs_and_find_them_by_either_form() {
    let vm = Vm::new();
    with_heap(|heap| {
        let tables = vm.tables();
        let f0 = Vm::local_fun(heap, 0, &[]);
        let f0_wire = vm.wire_fun(heap, 0, 0, MD5, &[]);
        let mut pairs: Vec<_> = (1..=30)
            .map(|i| (RawWord::small(i), RawWord::small(i)))
            .collect();
        for u in 1..=3u8 {
            pairs.push((
                vm.wire_fun(heap, 0, 0, [u; 16], &[]),
                RawWord::small(100 + i64::from(u)),
            ));
        }
        pairs.push((f0, RawWord::small(7)));
        let map = alloc_hamt_from_pairs(heap, tables, &pairs);
        assert_eq!(map_size(&*heap, map), Some(34));
        assert_eq!(
            flatmap_or_hamt_get_in_heap(heap, tables, map, f0_wire),
            Ok(RawWord::small(7))
        );
    });
}

#[test]
fn decoding_a_large_map_rejects_a_key_repeated_in_another_storage_order() {
    let vm = Vm::new();
    // Two inner maps with the same pairs in opposite orders on the wire are one key,
    // so a 33-pair `MAP_EXT` holding both repeats a key.
    let enc_atom = |name: &str| {
        let mut out = vec![119, name.len() as u8];
        out.extend_from_slice(name.as_bytes());
        out
    };
    let wire_fun_bytes = |uniq: [u8; 16]| {
        let mut body = vec![0u8];
        body.extend_from_slice(&uniq);
        body.extend_from_slice(&0u32.to_be_bytes());
        body.extend_from_slice(&0u32.to_be_bytes());
        body.extend(enc_atom("term_identity_probe"));
        body.extend([97, 0, 98]);
        body.extend_from_slice(&(OLD_UNIQ as u32).to_be_bytes());
        body.extend([88]);
        body.extend(enc_atom("nonode@nohost"));
        body.extend_from_slice(&[0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0]);
        let mut out = vec![112];
        out.extend_from_slice(&(body.len() as u32 + 4).to_be_bytes());
        out.extend(body);
        out
    };
    let inner = |pairs: &[(Vec<u8>, u8)]| {
        let mut out = vec![116, 0, 0, 0, pairs.len() as u8];
        for (k, v) in pairs {
            out.extend_from_slice(k);
            out.extend([97, *v]);
        }
        out
    };
    let (fa, fb) = (wire_fun_bytes([1; 16]), wire_fun_bytes([2; 16]));
    let x = inner(&[(fa.clone(), 1), (fb.clone(), 2)]);
    let y = inner(&[(fb, 2), (fa, 1)]);
    let mut map = vec![131, 116, 0, 0, 0, 33];
    map.extend(&y);
    map.extend([97, 1]);
    for i in 1..=31u8 {
        map.extend([97, i, 97, i]);
    }
    map.extend(&x);
    map.extend([97, 2]);
    with_heap(|heap| assert_eq!(vm.decode(heap, &map), Err(EtfDecodeErr::BadArg)));
}

#[test]
fn loaded_funs_of_merged_lambda_rows_are_one_fun() {
    // The loader merges lambda rows that share index and arity, as ERTS upserts
    // them into one fun entry: both positions of the lambda table describe it.
    let vm = Vm::new();
    const MERGED: u32 = 10;
    let row = FunLambda {
        index: 0,
        old_uniq: OLD_UNIQ,
        arity: 0,
    };
    vm.atoms.fun_table().unwrap().record(
        MERGED,
        FunIdentity {
            module_atom: vm.module,
            uniq: [0x77; 16],
            lambdas: vec![row, row].into(),
        },
    );
    with_heap(|heap| {
        let tables = vm.tables();
        let funs = tables.and_then(AtomTable::fun_table);
        let [first, second] = [0u64, 1].map(|position| {
            heap.alloc_closure(
                CLOSURE_FLAG_HAS_MOD_ID,
                (position << 32) | u64::from(MERGED),
                &[],
            )
        });
        assert!(beam_eq_exact_in_heap(heap, tables, first, second));
        assert_eq!(
            beam_cmp_in_heap(heap, tables, first, second, true),
            Ordering::Equal
        );
        assert_eq!(
            dream_map_hash64(&*heap, first, funs),
            dream_map_hash64(&*heap, second, funs)
        );
        let map = vm.large_map(heap, &[(first, RawWord::small(1))]);
        let map = map_put_raw(heap, tables, map, second, RawWord::small(2)).unwrap();
        assert_eq!(map_size(&*heap, map), Some(41));
        // Loaded funs of another entry stay distinct without reading the table.
        let other = Vm::local_fun(heap, 0, &[]);
        assert!(!beam_eq_exact_in_heap(heap, tables, first, other));
    });
}

#[test]
fn unsorted_all_atoms_flatmap_preserves_equality_and_order_transitivity() {
    use dreamvm_core_heap::compare::beam_eq_arith_in_heap;
    use dreamvm_core_word::FLATMAP_FLAG_ALL_ATOMS;

    let vm = Vm::new();
    let k1 = RawWord::atom(vm.atoms.intern("alpha_key"));
    let k2 = RawWord::atom(vm.atoms.intern("beta_key"));
    let k3 = RawWord::atom(vm.atoms.intern("gamma_key"));
    let (v1, v2, v3) = (RawWord::small(1), RawWord::small(2), RawWord::small(3));

    with_heap(|heap| {
        let tables = vm.tables();
        // Canonically sorted all-atom flatmap (`ALL_ATOMS | SORTED_CANON`).
        let sorted =
            alloc_flatmap_pairs_with_atoms_raw(heap, tables, &[(k1, v1), (k2, v2), (k3, v3)])
                .unwrap();
        // Manually constructed unsorted all-atom flatmap carrying ONLY `FLATMAP_FLAG_ALL_ATOMS`
        // (without `FLATMAP_FLAG_SORTED_CANON`), e.g. from uncanonical presentation order.
        let unsorted_kt = alloc_flatmap_keys(heap, &[k3, k1, k2]);
        let unsorted = alloc_flatmap_with_descriptor_raw(
            heap,
            FLATMAP_FLAG_ALL_ATOMS,
            unsorted_kt,
            &[v3, v1, v2],
        )
        .unwrap();
        // A different-valued canonical map to verify `=<`/`>=` transitivity.
        let greater = alloc_flatmap_pairs_with_atoms_raw(
            heap,
            tables,
            &[(k1, v1), (k2, v2), (k3, RawWord::small(4))],
        )
        .unwrap();

        for tbl in [tables, None] {
            assert!(beam_eq_exact_in_heap(heap, tbl, sorted, unsorted));
            assert!(beam_eq_exact_in_heap(heap, tbl, unsorted, sorted));
            assert!(beam_eq_arith_in_heap(heap, tbl, sorted, unsorted));
            assert!(beam_eq_arith_in_heap(heap, tbl, unsorted, sorted));
            assert_eq!(
                beam_cmp_in_heap(heap, tbl, sorted, unsorted, false),
                Ordering::Equal
            );
            assert_eq!(
                beam_cmp_in_heap(heap, tbl, unsorted, sorted, false),
                Ordering::Equal
            );
            assert_eq!(
                beam_cmp_in_heap(heap, tbl, sorted, greater, false),
                Ordering::Less
            );
            assert_eq!(
                beam_cmp_in_heap(heap, tbl, unsorted, greater, false),
                Ordering::Less
            );
            assert_eq!(
                beam_cmp_in_heap(heap, tbl, greater, unsorted, false),
                Ordering::Greater
            );
        }
    });
}

#[test]
fn non_atom_flatmap_exact_eq_positional_and_reordered() {
    use dreamvm_core_heap::binary::alloc_binary_raw;

    let vm = Vm::new();
    with_heap(|heap| {
        let tables = vm.tables();
        let b1 = alloc_binary_raw(heap, b"key_one");
        let b2 = alloc_binary_raw(heap, b"key_two");
        let b1_copy = alloc_binary_raw(heap, b"key_one");
        let b2_copy = alloc_binary_raw(heap, b"key_two");

        // Same positional order with distinct heap pointers (`b1 != b1_copy`).
        let m1 = alloc_flatmap_pairs_with_atoms_raw(
            heap,
            tables,
            &[(b1, RawWord::small(10)), (b2, RawWord::small(20))],
        )
        .unwrap();
        let m2 = alloc_flatmap_pairs_with_atoms_raw(
            heap,
            tables,
            &[(b1_copy, RawWord::small(10)), (b2_copy, RawWord::small(20))],
        )
        .unwrap();
        assert!(beam_eq_exact_in_heap(heap, tables, m1, m2));

        // Reversed positional order still compares `=:=` via fallback.
        let rev_kt = alloc_flatmap_keys(heap, &[b2_copy, b1_copy]);
        let m_rev = alloc_flatmap_with_descriptor_raw(
            heap,
            0,
            rev_kt,
            &[RawWord::small(20), RawWord::small(10)],
        )
        .unwrap();
        assert!(beam_eq_exact_in_heap(heap, tables, m1, m_rev));
        assert!(beam_eq_exact_in_heap(heap, tables, m_rev, m1));
    });
}
