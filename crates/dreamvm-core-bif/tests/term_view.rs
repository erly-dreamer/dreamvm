//! `TermView`, `AtomMapSchema` and the checked builders, over terms in every heap space.
#![forbid(unsafe_code)]
#![allow(missing_docs)]

use std::collections::BTreeSet;

use dreamvm_core_bif::{
    AtomMapSchema, BIF_RAW, BifErr, BifVal, CoreBifEnv, RegionOwnerBifExt, TermView, term_ops,
};
use dreamvm_core_heap::bigint::{BigInt, from_i128, from_sign_and_limbs};
use dreamvm_core_heap::binary::{BinBytes, alloc_sub_bin_raw};
use dreamvm_core_heap::ets::EtsRegistry;
use dreamvm_core_heap::hamt::splitmix64;
use dreamvm_core_heap::persistent_term::CorePersistentTermTable;
use dreamvm_core_heap::{IsolateMemoryQuota, IsolateQuotaAccount, RegionOwner, with_isolate_quota};
use dreamvm_core_word::{
    AtomLimit, AtomTable, BOOTSTRAP_ATOMS, RawWord, SPACE_LITERAL, SPACE_OLD, TAG_OVERFLOW,
};
use erly_symbols::Atom;

struct Vm {
    atoms: AtomTable,
    ets: EtsRegistry,
    terms: CorePersistentTermTable,
}

impl Vm {
    fn new() -> Self {
        Self {
            atoms: AtomTable::with_bootstrap(),
            ets: EtsRegistry::new(),
            terms: CorePersistentTermTable::new(),
        }
    }

    fn call<R>(
        &self,
        owner: &mut RegionOwner,
        f: impl for<'call> FnOnce(&mut CoreBifEnv<'_, 'call, '_>) -> R,
    ) -> R {
        owner
            .with_bif_ctx(|ctx| {
                let mut env =
                    CoreBifEnv::with_defaults(ctx, RawWord::pid(1, 0), &self.atoms, &self.ets);
                env.meta.persistent_terms = Some(&self.terms);
                f(&mut env)
            })
            .unwrap()
            .0
    }

    /// Runs `check` on the term `build` makes, in each of the four heap spaces.
    fn in_each_space(
        &self,
        build: impl for<'call> Fn(&mut CoreBifEnv<'_, 'call, '_>) -> BifVal<'call>,
        check: impl for<'call> Fn(&mut CoreBifEnv<'_, 'call, '_>, BifVal<'call>),
    ) {
        let mut owner = RegionOwner::with_capacity(32_768, 4096);
        let mut root = self.call(&mut owner, |env| {
            let val = build(env);
            assert!(!env.ctx.has_overflow());
            check(env, val);
            val.raw(dreamvm_core_bif::BIF_RAW)
        });
        for _ in 0..3 {
            owner.collect_minor(core::slice::from_mut(&mut root), None);
        }
        assert_eq!(root.ptr_space(), SPACE_OLD);
        let key = RawWord::small(1);
        self.call(&mut owner, |env| {
            check(env, BifVal::from_raw_unchecked_call(BIF_RAW, root));
            self.terms
                .put(&mut env.ctx.heap, &self.atoms, key, root)
                .unwrap();
        });
        self.call(&mut owner, |env| {
            let literal = self.terms.get(&mut env.ctx.heap, &self.atoms, key).unwrap();
            assert_eq!(literal.ptr_space(), SPACE_LITERAL);
            check(env, BifVal::from_raw_unchecked_call(BIF_RAW, literal));
        });
        self.call(&mut RegionOwner::with_capacity(1, 0), |env| {
            env.ctx.heap.young_top = 1;
            let val = build(env);
            assert_eq!(val.raw(dreamvm_core_bif::BIF_RAW).tag(), TAG_OVERFLOW);
            check(env, val);
        });
    }
}

const fn small<'call>(v: i64) -> BifVal<'call> {
    BifVal::small(BIF_RAW, v)
}

fn ints<'call>(vals: impl Iterator<Item = BifVal<'call>>) -> Vec<i64> {
    vals.map(|v| v.as_small().unwrap()).collect()
}

#[test]
fn atoms_resolve_without_holding_the_table_lock() {
    let vm = Vm::new();
    let long = "é".repeat(200);
    vm.call(&mut RegionOwner::with_capacity(16, 0), |env| {
        let custom = env.intern_atom_val("custom").unwrap();
        let TermView::Atom(atom) = env.view(custom) else {
            panic!("atom");
        };
        assert!(atom.is_str("custom") && !atom.is_str("custom2"));
        assert_eq!(atom.to_atom(), Some(Atom::known("custom")));
        assert_eq!(atom.as_static_str(), None);
        assert_eq!(atom.as_bool(), None);
        // Interning writes to the table, which would deadlock under its read lock.
        let made = atom.with_copied_str(|name| vm.atoms.intern(&format!("{name}_made")));
        assert_eq!(vm.atoms.lookup("custom_made"), made);

        let long_val = env.intern_atom_val(&long).unwrap();
        let TermView::Atom(atom) = env.view(long_val) else {
            panic!("atom");
        };
        assert_eq!(atom.with_copied_str(str::to_owned), Some(long.clone()));
        assert_eq!(atom.resolve(), Some(long.clone()));

        let truth = env.intern_atom_val("true").unwrap();
        let TermView::Atom(atom) = env.view(truth) else {
            panic!("atom");
        };
        assert_eq!(
            (atom.as_bool(), atom.as_static_str()),
            (Some(true), Some("true"))
        );
        assert_eq!(env.intern_atom_val(&"a".repeat(256)), Err(BifErr::BadArg));
    });
}

fn check_int<'call>(env: &CoreBifEnv<'_, 'call, '_>, val: BifVal<'call>, want: &BigInt) {
    let TermView::Int(int) = env.view(val) else {
        panic!("integer");
    };
    assert_eq!(&int.to_bigint(), want);
    assert_eq!(int.to_i64(), i64::try_from(want).ok());
    assert_eq!(int.to_i128(), i128::try_from(want).ok());
    assert_eq!(int.is_negative(), want < &BigInt::from(0));
    assert_eq!(int.limbs().len(), int.limb_count());
    let mut text = String::new();
    int.write_decimal(&mut text);
    assert_eq!(text, want.to_string());
}

#[test]
fn integers_read_at_every_size() {
    let vm = Vm::new();
    vm.call(&mut RegionOwner::with_capacity(64, 0), |env| {
        for v in [0, 1, -1, i64::MAX >> 3] {
            check_int(env, small(v), &BigInt::from(v));
        }
        let three_limbs = from_sign_and_limbs(&mut env.ctx.heap, true, &[1, 2, 3]);
        let limb = BigInt::from(1u128 << 64);
        let want = BigInt::from(-1) - BigInt::from(2) * &limb - BigInt::from(3) * &limb * &limb;
        check_int(
            env,
            BifVal::from_raw_unchecked_call(BIF_RAW, three_limbs),
            &want,
        );
    });
    for v in [
        i128::MAX,
        i128::MIN,
        i128::from(i64::MIN),
        i128::from(i64::MIN) - 1,
        i128::from(u64::MAX),
    ] {
        vm.in_each_space(
            |env| BifVal::from_raw_unchecked_call(BIF_RAW, from_i128(&mut env.ctx.heap, v)),
            |env, val| check_int(env, val, &BigInt::from(v)),
        );
    }
}

#[test]
fn binaries_read_in_place() {
    let vm = Vm::new();
    let data: Vec<u8> = (0..150).collect();
    for len in [5, 64, 150] {
        vm.in_each_space(
            |env| env.alloc_binary(&data[..len]).unwrap(),
            |env, val| {
                let TermView::Bytes(bytes) = env.view(val) else {
                    panic!("binary");
                };
                assert_eq!((bytes.len(), bytes.is_empty()), (len, false));
                assert!(bytes.iter().eq(data[..len].iter().copied()));
                assert_eq!(bytes.as_slice(), &data[..len]);
                assert_eq!(bytes.is_zero_copy(), bytes.borrowed().is_some());
                // Literals keep every binary on the heap.
                let literal = val.raw(dreamvm_core_bif::BIF_RAW).is_direct_ptr()
                    && val.raw(dreamvm_core_bif::BIF_RAW).ptr_space() == SPACE_LITERAL;
                assert!(literal || bytes.is_zero_copy() == (len > 64));
                assert_eq!(bytes.into_vec(), &data[..len]);
            },
        );
    }
    vm.call(&mut RegionOwner::with_capacity(64, 0), |env| {
        let bin = env.alloc_binary(&data).unwrap();
        let part = env.alloc_sub_binary(bin, 10, 100).unwrap();
        let shifted = alloc_sub_bin_raw(
            &mut env.ctx.heap,
            0,
            4,
            bin.raw(dreamvm_core_bif::BIF_RAW),
            1,
            2,
        )
        .unwrap();
        let bits = alloc_sub_bin_raw(
            &mut env.ctx.heap,
            3,
            0,
            bin.raw(dreamvm_core_bif::BIF_RAW),
            0,
            1,
        )
        .unwrap();
        for (offset, len) in [(150, 1), (0, 151), (usize::MAX, 1), (1, usize::MAX)] {
            assert_eq!(env.alloc_sub_binary(bin, offset, len), Err(BifErr::BadArg));
        }
        assert_eq!(env.alloc_sub_binary(small(1), 0, 0), Err(BifErr::BadArg));
        let TermView::Bytes(part) = env.view(part) else {
            panic!("binary");
        };
        assert_eq!(part.borrowed(), Some(&data[10..110]));
        let TermView::Bytes(shifted) = env.view(BifVal::from_raw_unchecked_call(BIF_RAW, shifted))
        else {
            panic!("binary");
        };
        assert!(!shifted.is_zero_copy());
        assert_eq!((shifted.get(0), shifted.get(2)), (Some(0x10), None));
        assert_eq!(shifted.as_str(), Ok("\u{10} "));
        assert!(matches!(
            env.view(BifVal::from_raw_unchecked_call(BIF_RAW, bits)),
            TermView::Bitstring(_)
        ));
    });
}

#[test]
fn tuples_and_lists_read_in_every_space() {
    let vm = Vm::new();
    vm.in_each_space(
        |env| {
            let list = env.alloc_list_val(&[small(1), small(2), small(3)]).unwrap();
            let improper = env.ctx.cons(small(1), small(2));
            let float = env.alloc_float(1.5).unwrap();
            env.alloc_tuple_val(&[list, improper, float, BifVal::nil()])
                .unwrap()
        },
        |env, val| {
            let TermView::Tuple(tuple) = env.view(val) else {
                panic!("tuple");
            };
            assert_eq!((tuple.len(), tuple.iter().len()), (4, 4));
            assert!(tuple.get(4).is_none());
            let list = |idx: usize| match env.view(tuple.get(idx).unwrap()) {
                TermView::List(list) => list,
                _ => panic!("list"),
            };
            assert_eq!(ints(list(0).iter()), [1, 2, 3]);
            assert_eq!(ints(list(0).to_vec().unwrap().into_iter()), [1, 2, 3]);
            assert!(list(1).to_vec().is_none());
            let mut improper = list(1).iter();
            assert_eq!(ints(improper.by_ref()), [1]);
            assert_eq!(improper.tail().as_small(), Some(2));
            assert!(list(3).is_empty() && list(3).uncons().is_none());
            assert!(matches!(
                env.view(tuple.get(2).unwrap()),
                TermView::Float(1.5)
            ));
        },
    );
    vm.call(&mut RegionOwner::with_capacity(16, 0), |env| {
        let empty = env.alloc_tuple_val(&[]).unwrap();
        assert!(matches!(env.view(empty), TermView::Tuple(t) if t.is_empty()));
        assert!(matches!(
            env.view(BifVal::pid(BIF_RAW, 1, 0)),
            TermView::Pid(_)
        ));
        let resource = BifVal::from_raw_unchecked_call(BIF_RAW, env.alloc_resource(5u8));
        assert!(matches!(env.view(resource), TermView::Resource(_)));
        for bad in [f64::NAN, f64::INFINITY] {
            assert_eq!(env.alloc_float(bad), Err(BifErr::BadArg));
        }
    });
}

/// A term holding a spilled element must spill too, whichever builder makes it.
#[test]
fn raw_tuple_builder_never_stores_an_overflow_reference_in_young() {
    let vm = Vm::new();
    vm.call(&mut RegionOwner::with_capacity(8, 0), |env| {
        let spilled = env.alloc_bytes(&[1; 64]).unwrap();
        assert_eq!(spilled.tag(), TAG_OVERFLOW);
        let tuple = env.alloc_tuple(&[spilled]).unwrap();
        assert_eq!(tuple.tag(), TAG_OVERFLOW);
        assert_eq!(
            term_ops::alloc_tuple_in_heap(&mut env.ctx.heap, &[]),
            RawWord::EMPTY_TUPLE
        );
    });
}

#[test]
fn maps_of_both_shapes_read_in_every_space() {
    let vm = Vm::new();
    for n in [0i64, 5, 32, 33, 400] {
        vm.in_each_space(
            |env| {
                let name = env.intern_atom_val("name").unwrap();
                let float = env.alloc_float(1.0).unwrap();
                let mut pairs: Vec<_> = (0..n).map(|i| (small(i), small(i))).collect();
                // The last value for a key wins, and 1.0 is not 1.
                pairs.extend([(name, small(-1)), (name, small(-2)), (float, small(-3))]);
                env.alloc_map_from_pairs_val(&pairs).unwrap()
            },
            |env, val| {
                let one = env.alloc_float(1.0).unwrap();
                let TermView::Map(map) = env.view(val) else {
                    panic!("map");
                };
                assert_eq!(map.len() as i64, n + 2);
                assert_eq!(map.get_atom("name").unwrap().as_small(), Some(-2));
                assert!(map.get_atom("never_interned").is_none());
                assert_eq!(map.get(one).unwrap().as_small(), Some(-3));
                assert_eq!(map.get(small(1)).is_some(), n > 1);
                let mut seen = BTreeSet::new();
                map.try_for_each(|_, v| {
                    assert!(seen.insert(v.as_small().unwrap()));
                    Ok::<(), BifErr>(())
                })
                .unwrap();
                assert!(seen.into_iter().eq((-3..-1).chain(0..n)));
                let mut calls = 0;
                let stopped = map.try_for_each(|_, _| {
                    calls += 1;
                    Err(BifErr::BadKey)
                });
                assert_eq!((stopped, calls), (Err(BifErr::BadKey), 1));
            },
        );
    }
    assert_eq!(vm.atoms.lookup("never_interned"), None);
}

fn point_schema(env: &mut CoreBifEnv<'_, '_, '_>) -> AtomMapSchema {
    // Intern in another order than declared, so slots differ from declaration order.
    for name in ["y", "label", "x"] {
        env.intern_atom(name).unwrap();
    }
    env.pin_atom_map_schema(&[Atom::known("x"), Atom::known("y"), Atom::known("label")])
        .unwrap()
}

#[test]
fn a_schema_works_in_the_call_that_pins_it_and_in_every_space() {
    let vm = Vm::new();
    let schema = vm.call(&mut RegionOwner::with_capacity(64, 0), |env| {
        let schema = point_schema(env);
        let vals = [small(1), small(2), small(3)];
        let map = env
            .alloc_map_with_schema_input_order(&schema, &vals)
            .unwrap();
        let got = env.match_map_descriptor(map, &schema).unwrap().unwrap();
        for (idx, want) in vals.iter().enumerate() {
            assert_eq!(got.get(schema.slot(idx).unwrap()), Some(*want));
        }
        assert_eq!(schema.slot(3), None);
        let again = point_schema(env);
        assert!(env.match_map_descriptor(map, &again).unwrap().is_some());
        schema
    });

    vm.in_each_space(
        |env| {
            let vals = [small(1), small(2), small(3)];
            env.alloc_map_with_schema_input_order(&schema, &vals)
                .unwrap()
        },
        |env, val| {
            let TermView::Map(map) = env.view(val) else {
                panic!("map");
            };
            assert_eq!(map.get_atom("y").unwrap().as_small(), Some(2));
            let shares_keys = map.values_for_descriptor(&schema).is_some();
            // `persistent_term` stores its own copy of the keys.
            let literal = val.raw(dreamvm_core_bif::BIF_RAW).is_direct_ptr()
                && val.raw(dreamvm_core_bif::BIF_RAW).ptr_space() == SPACE_LITERAL;
            assert_eq!(shares_keys, !literal);
            let mut out = [None; 3];
            assert_eq!(env.extract_schema_values(val, &schema, &mut out), Ok(true));
            assert_eq!(ints(out.into_iter().flatten()), [1, 2, 3]);
        },
    );

    // Slot order round-trips through the other builder.
    vm.call(&mut RegionOwner::with_capacity(64, 0), |env| {
        let map = env
            .alloc_map_with_schema_input_order(&schema, &[small(1), small(2), small(3)])
            .unwrap();
        let vals: Vec<_> = {
            let got = env.match_map_descriptor(map, &schema).unwrap().unwrap();
            got.iter().collect()
        };
        let copy = env.alloc_map_with_schema(&schema, &vals).unwrap();
        let mut out = [None; 3];
        assert_eq!(env.extract_schema_values(copy, &schema, &mut out), Ok(true));
        assert_eq!(ints(out.into_iter().flatten()), [1, 2, 3]);
    });
}

#[test]
fn extraction_requires_exactly_the_schema_keys() {
    let vm = Vm::new();
    vm.call(&mut RegionOwner::with_capacity(4096, 0), |env| {
        let schema = point_schema(env);
        let key = |name: &str| BifVal::atom(BIF_RAW, vm.atoms.intern(name));
        let pairs = [
            (key("label"), small(3)),
            (key("x"), small(1)),
            (key("y"), small(2)),
            (key("z"), small(4)),
        ];
        let mut out = [None; 3];

        let same_keys = env.alloc_map_from_pairs_val(&pairs[..3]).unwrap();
        assert!(
            env.match_map_descriptor(same_keys, &schema)
                .unwrap()
                .is_none()
        );
        assert_eq!(
            env.extract_schema_values(same_keys, &schema, &mut out),
            Ok(true)
        );
        assert_eq!(ints(out.into_iter().flatten()), [1, 2, 3]);

        let extra = env.alloc_map_from_pairs_val(&pairs).unwrap();
        let other = env.alloc_map_from_pairs_val(&pairs[1..]).unwrap();
        let many: Vec<_> = (0..40).map(|i| (small(i), small(i))).chain(pairs).collect();
        let large = env.alloc_map_from_pairs_val(&many).unwrap();
        for map in [extra, other, large] {
            out = [Some(small(9)); 3];
            assert_eq!(env.extract_schema_values(map, &schema, &mut out), Ok(false));
            assert_eq!(out, [None; 3]);
        }

        out = [Some(small(9)); 3];
        assert_eq!(
            env.extract_schema_values(small(1), &schema, &mut out),
            Err(BifErr::BadMap)
        );
        assert_eq!(out, [None; 3]);
        assert_eq!(env.bad_culprit, RawWord::small(1));
        assert_eq!(
            env.extract_schema_values(same_keys, &schema, &mut [None; 2]),
            Err(BifErr::BadArg)
        );
        assert_eq!(
            env.alloc_map_with_schema(&schema, &[small(1)]),
            Err(BifErr::BadArg)
        );
    });
}

#[test]
fn schemas_refuse_bad_keys_and_other_vms() {
    let (a, b) = (Vm::new(), Vm::new());
    let mut owner = RegionOwner::with_capacity(64, 0);
    let schema = a.call(&mut owner, |env| {
        let x = Atom::known("x");
        assert_eq!(env.pin_atom_map_schema(&[]).err(), Some(BifErr::BadArg));
        assert_eq!(
            env.pin_atom_map_schema(&[x.clone(), x]).err(),
            Some(BifErr::BadArg)
        );
        let many: Vec<_> = (0..33).map(|i| Atom::known(&format!("k{i}"))).collect();
        assert_eq!(
            env.pin_atom_map_schema(&many).err(),
            Some(BifErr::SystemLimit)
        );
        assert_eq!(a.atoms.lookup("k0"), None);
        let terms = env.meta.persistent_terms.take();
        assert_eq!(
            env.pin_atom_map_schema(&many[..1]).err(),
            Some(BifErr::BadArg)
        );
        env.meta.persistent_terms = terms;
        point_schema(env)
    });
    b.call(&mut RegionOwner::with_capacity(64, 0), |env| {
        let own = point_schema(env);
        let vals = [small(1), small(2), small(3)];
        let map = env.alloc_map_with_schema(&own, &vals).unwrap();
        let TermView::Map(view) = env.view(map) else {
            panic!("map");
        };
        assert!(view.values_for_descriptor(&own).is_some());
        assert!(view.values_for_descriptor(&schema).is_none());
        assert_eq!(
            env.match_map_descriptor(map, &schema).err(),
            Some(BifErr::BadArg)
        );
        assert_eq!(
            env.extract_schema_values(map, &schema, &mut [None; 3]),
            Err(BifErr::BadArg)
        );
        assert_eq!(
            env.alloc_map_with_schema(&schema, &vals),
            Err(BifErr::BadArg)
        );
    });
}

#[test]
fn builders_report_an_exhausted_quota() {
    let vm = Vm::new();
    let quota = IsolateQuotaAccount::new(IsolateMemoryQuota {
        max_total_bytes: 2048,
        ..IsolateMemoryQuota::unlimited()
    });
    vm.call(&mut RegionOwner::with_capacity(4, 0), |env| {
        let elems = vec![small(0); 1000];
        let pairs: Vec<_> = (0..1000).map(|i| (small(i), small(i))).collect();
        with_isolate_quota(Some(&quota), || {
            let full = Err(BifErr::SystemLimit);
            assert_eq!(env.alloc_tuple_val(&elems), full);
            assert_eq!(env.alloc_list_val(&elems), full);
            assert_eq!(env.alloc_map_from_pairs_val(&pairs), full);
            assert_eq!(env.alloc_binary(&[0; 8000]), full);
            assert!(env.alloc_tuple_val(&elems[..3]).is_ok());
        });
    });
}

fn quota_of(max_total_bytes: usize) -> std::sync::Arc<IsolateQuotaAccount> {
    IsolateQuotaAccount::new(IsolateMemoryQuota {
        max_total_bytes,
        ..IsolateMemoryQuota::unlimited()
    })
}

/// A two-word term that spills still needs a whole overflow buffer.
#[test]
fn a_small_spill_is_charged_for_its_buffer() {
    let vm = Vm::new();
    vm.call(&mut RegionOwner::with_capacity(1, 0), |env| {
        let tight = quota_of(16);
        with_isolate_quota(Some(&tight), || {
            let full = Err(BifErr::SystemLimit);
            assert_eq!(env.alloc_tuple_val(&[small(1)]), full);
            assert_eq!(env.alloc_list_val(&[small(1)]), full);
            assert_eq!(env.alloc_float(1.0), full);
            assert_eq!(env.alloc_binary(b"12345678"), full);
            assert_eq!(env.alloc_map_from_pairs_val(&[(small(1), small(1))]), full);
        });
        assert!(!env.ctx.has_overflow());
        assert_eq!(tight.total_live_bytes(), 0);
    });
}

/// Small integers in pairs whose hashes agree on their low 60 bits, so that each pair sits
/// twelve levels down in a large map.
fn deep_keys(pairs: usize) -> Vec<RawWord> {
    let unshift = |y: u64, s: u32| y ^ (y >> s) ^ (y >> (2 * s));
    let inverse = |m: u64| {
        (0..6).fold(m, |i, _| {
            i.wrapping_mul(2u64.wrapping_sub(m.wrapping_mul(i)))
        })
    };
    let unhash = |h: u64| {
        let x = unshift(h, 31).wrapping_mul(inverse(0x94D0_49BB_1331_11EB));
        unshift(x, 27).wrapping_mul(inverse(0xBF58_476D_1CE4_E5B9))
    };
    let mut keys = Vec::new();
    for low in 1u64.. {
        let same_path: Vec<_> = (0..16)
            .map(|high| low | (high << 60))
            .map(|hash| (hash, RawWord(unshift(unhash(hash), 30))))
            .filter(|(_, key)| key.as_small().is_some())
            .take(2)
            .collect();
        if let [(hash, a), (_, b)] = same_path[..] {
            assert_eq!(splitmix64(a.0), hash);
            keys.extend([a, b]);
        }
        if keys.len() == 2 * pairs {
            break;
        }
    }
    keys
}

#[test]
fn a_large_map_is_admitted_by_the_nodes_its_hashes_need() {
    let vm = Vm::new();
    let pairs: Vec<_> = deep_keys(20)
        .into_iter()
        .map(|key| (key.as_small().unwrap(), 0))
        .collect();
    for (limit, fits) in [(2048, false), (4096, false), (16_384, true)] {
        vm.call(&mut RegionOwner::with_capacity(4, 0), |env| {
            let pairs: Vec<_> = pairs.iter().map(|&(k, v)| (small(k), small(v))).collect();
            let quota = quota_of(limit);
            with_isolate_quota(Some(&quota), || {
                let built = env.alloc_map_from_pairs_val(&pairs);
                assert_eq!(built.is_ok(), fits, "{limit}");
                assert!(quota.total_live_bytes() <= limit);
                assert_eq!(quota.last_refusal_kind().is_some(), !fits);
                // Forty entries for two keys make a small map, which fits.
                let repeats: Vec<_> = (0..40).map(|i| (small(i % 2), small(i))).collect();
                let map = env.alloc_map_from_pairs_val(&repeats).unwrap();
                assert_eq!(env.map_len(map.raw(dreamvm_core_bif::BIF_RAW)), Some(2));
            });
        });
    }
}

#[test]
fn a_sub_binary_shares_storage_and_checks_its_range_first() {
    let vm = Vm::new();
    let data: Vec<u8> = (0..200).collect();
    vm.call(&mut RegionOwner::with_capacity(64, 0), |env| {
        let bin = env.alloc_binary(&data).unwrap();
        let start = |env: &CoreBifEnv<'_, '_, '_>, raw| {
            let bytes = BinBytes::in_heap(&env.ctx.heap, raw).unwrap();
            bytes.borrowed().unwrap().as_ptr() as usize
        };
        let part = env.alloc_sub_binary(bin, 7, 5).unwrap();
        assert_eq!(
            start(env, part.raw(dreamvm_core_bif::BIF_RAW)),
            start(env, bin.raw(dreamvm_core_bif::BIF_RAW)) + 7
        );
        // A part of a part, and a whole-byte part of a binary that starts mid-byte.
        let nested = env.alloc_sub_binary(part, 1, 4).unwrap();
        assert_eq!(
            start(env, nested.raw(dreamvm_core_bif::BIF_RAW)),
            start(env, bin.raw(dreamvm_core_bif::BIF_RAW)) + 8
        );
        let shifted = alloc_sub_bin_raw(
            &mut env.ctx.heap,
            0,
            4,
            bin.raw(dreamvm_core_bif::BIF_RAW),
            0,
            100,
        )
        .unwrap();
        let shifted = BifVal::from_raw_unchecked_call(BIF_RAW, shifted);
        let part = env.alloc_sub_binary(shifted, 16, 2).unwrap();
        let bytes = BinBytes::in_heap(&env.ctx.heap, part.raw(dreamvm_core_bif::BIF_RAW)).unwrap();
        assert_eq!(bytes.read().unwrap().as_slice(), [0x01, 0x11]);

        env.ctx.heap.young_top = env.ctx.heap.young.len();
        with_isolate_quota(Some(&quota_of(8)), || {
            let bad = Err(BifErr::BadArg);
            assert_eq!(env.alloc_sub_binary(bin, 199, 2), bad);
            assert_eq!(env.alloc_sub_binary(bin, usize::MAX, 1), bad);
            assert_eq!(env.alloc_sub_binary(small(1), 0, 0), bad);
            assert_eq!(env.alloc_sub_binary(bin, 0, 1), Err(BifErr::SystemLimit));
        });
    });
}

#[test]
fn intern_atom_val_tells_a_long_name_from_a_full_table() {
    let mut vm = Vm::new();
    let cap = BOOTSTRAP_ATOMS.len() as u32 + 4;
    vm.atoms = AtomTable::with_limit(AtomLimit::from_exact_cap(cap));
    vm.call(&mut RegionOwner::with_capacity(8, 0), |env| {
        let long = "é".repeat(term_ops::MAX_ATOM_CHARS);
        assert!(env.intern_atom_val(&long).is_ok());
        let too_long = Err(BifErr::BadArg);
        assert_eq!(env.intern_atom_val(&(long.clone() + "e")), too_long);
        let refused = (0..).find_map(|n| env.intern_atom_val(&format!("filler_{n}")).err());
        assert_eq!(refused, Some(BifErr::SystemLimit));
        assert!(env.intern_atom_val(&long).is_ok());
        assert_eq!(env.intern_atom_val(&(long + "e")), too_long);
    });
}

#[test]
fn turn_read_sees_terms_this_call_spilled_or_pinned() {
    let vm = Vm::new();
    vm.call(&mut RegionOwner::with_capacity(1, 0), |env| {
        let schema = point_schema(env);
        let vals = [small(1), small(2), small(3)];
        let map = env.alloc_map_with_schema(&schema, &vals).unwrap();
        assert_eq!(map.raw(dreamvm_core_bif::BIF_RAW).tag(), TAG_OVERFLOW);
        let read = env.turn_read();
        let object = read.object_slice(
            map.raw(dreamvm_core_bif::BIF_RAW),
            dreamvm_core_word::TAG_BOXED,
        );
        let keys = object.unwrap()[1];
        assert_eq!(keys.ptr_space(), SPACE_LITERAL);
        assert_eq!(read.tuple_arity(read.brand(keys)), Some(3));
    });
}

// ===========================================================================
// MapView::get_binary and get_str
// ===========================================================================

#[test]
fn map_view_get_binary_flatmap() {
    let vm = Vm::new();
    vm.in_each_space(
        |env| {
            let k = env.alloc_binary(b"name").unwrap();
            let v = BifVal::small(BIF_RAW, 42);
            env.alloc_map_from_pairs_val(&[(k, v)]).unwrap()
        },
        |env, map_val| {
            let TermView::Map(mv) = env.view(map_val) else {
                panic!("expected map");
            };
            assert_eq!(mv.get_binary(b"name").map(|v| v.as_small()), Some(Some(42)));
            assert!(mv.get_binary(b"nope").is_none());
            assert_eq!(mv.get_str("name").map(|v| v.as_small()), Some(Some(42)));
        },
    );
}

#[test]
fn map_view_get_binary_hamt() {
    let vm = Vm::new();
    let mut owner = RegionOwner::with_capacity(65_536, 4096);
    vm.call(&mut owner, |env| {
        let mut pairs = Vec::new();
        for i in 0..40u32 {
            let key = env.alloc_binary(format!("k{i}").as_bytes()).unwrap();
            pairs.push((key, BifVal::small(BIF_RAW, i as i64)));
        }
        let map = env.alloc_map_from_pairs_val(&pairs).unwrap();
        let TermView::Map(mv) = env.view(map) else {
            panic!("expected map");
        };
        for i in 0..40u32 {
            let found = mv.get_binary(format!("k{i}").as_bytes());
            assert!(
                found.is_some_and(|v| v.as_small() == Some(i as i64)),
                "k{i} not found"
            );
        }
        assert!(mv.get_binary(b"missing").is_none());
    });
}

#[test]
fn map_view_get_binary_overflow() {
    let vm = Vm::new();
    vm.call(&mut RegionOwner::with_capacity(1, 0), |env| {
        env.ctx.heap.young_top = 1;
        let k = env.alloc_binary(b"x").unwrap();
        assert_eq!(k.raw(dreamvm_core_bif::BIF_RAW).tag(), TAG_OVERFLOW);
        let v = BifVal::small(BIF_RAW, 7);
        let map = env.alloc_map_from_pairs_val(&[(k, v)]).unwrap();
        assert_eq!(map.raw(dreamvm_core_bif::BIF_RAW).tag(), TAG_OVERFLOW);
        let TermView::Map(mv) = env.view(map) else {
            panic!("expected map");
        };
        assert_eq!(mv.get_binary(b"x").map(|v| v.as_small()), Some(Some(7)));
    });
}

#[test]
fn map_view_get_binary_shifted_sub_bin() {
    let vm = Vm::new();
    vm.call(&mut RegionOwner::with_capacity(4096, 256), |env| {
        let root = env.alloc_binary(&[0xFF, 0x0F, 0xF0]).unwrap();
        let sub_raw = alloc_sub_bin_raw(
            &mut env.ctx.heap,
            0,
            4,
            root.raw(dreamvm_core_bif::BIF_RAW),
            0,
            2,
        )
        .unwrap();
        let sub = BifVal::from_raw_unchecked_call(BIF_RAW, sub_raw);
        let v = BifVal::small(BIF_RAW, 99);
        let map = env.alloc_map_from_pairs_val(&[(sub, v)]).unwrap();
        let TermView::Map(mv) = env.view(map) else {
            panic!("expected map");
        };
        let expected = [0xFFu8 << 4, (0x0Fu8 << 4) | (0xF0u8 >> 4)];
        assert_eq!(
            mv.get_binary(&expected).map(|v| v.as_small()),
            Some(Some(99))
        );
    });
}

#[test]
fn map_view_get_binary_non_byte_bitstring_key() {
    let vm = Vm::new();
    vm.call(&mut RegionOwner::with_capacity(4096, 256), |env| {
        let root = env.alloc_binary(b"abc").unwrap();
        let sub_raw = alloc_sub_bin_raw(
            &mut env.ctx.heap,
            4,
            0,
            root.raw(dreamvm_core_bif::BIF_RAW),
            0,
            2,
        )
        .unwrap();
        let sub = BifVal::from_raw_unchecked_call(BIF_RAW, sub_raw);
        let v = BifVal::small(BIF_RAW, 1);
        let map = env.alloc_map_from_pairs_val(&[(sub, v)]).unwrap();
        let TermView::Map(mv) = env.view(map) else {
            panic!("expected map");
        };
        assert!(mv.get_binary(b"ab").is_none());
    });
}
