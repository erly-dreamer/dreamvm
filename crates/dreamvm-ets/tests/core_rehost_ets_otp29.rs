//! Integration and OTP 29 differential tests for re-hosted `dreamvm-ets::core_rehost`.

#![forbid(unsafe_code)]

use std::collections::BTreeSet;
use std::io::Write;
use std::process::{Command, Stdio};
use std::sync::{Arc, RwLock, RwLockReadGuard};
use std::thread;

use dreamvm_core_bif::{BifCtx, BifErr, BifVal, CoreBifEntry, CoreBifEnv, RegionOwnerBifExt};
use dreamvm_core_heap::bigint::{from_i128, to_i128_in_heap};
use dreamvm_core_heap::ets::EtsRegistry as CoreHeapStubRegistry;
use dreamvm_core_heap::origin_alloc::{AllocCategory, Ets};
use dreamvm_core_heap::region::{HeapMut, RegionOwner};
use dreamvm_core_word::{
    ATOM_FALSE, ATOM_TRUE, ATOM_UNDEFINED, AtomTable, EMPTY_TUPLE_RAW, HDR_BIG_INT, HDR_FLOAT,
    HDR_LOCAL_REF, HDR_SUBTAG_MASK, RawWord, TAG_BOXED, TAG_CONS, TAG_TUPLE,
};
use dreamvm_ets::core_rehost::{
    AccessMode, CORE_ETS_BIF_TABLE, CORE_ETS_COMPAT_BIF_TABLE, CoreEtsBifEnv, CoreEtsBifFn,
    CoreEtsOwnerTransfer, CoreEtsRegistry, TableType, bind_core_ets_registry,
    with_active_core_ets_registry,
};
use dreamvm_test_toolchain::OtpInstallation;

static TEST_MEM_RWLOCK: RwLock<()> = RwLock::new(());

fn lookup_direct_bif(name: &str, arity: u8) -> CoreEtsBifFn {
    CORE_ETS_BIF_TABLE
        .iter()
        .find(|e| e.module == "ets" && e.name == name && e.arity == arity)
        .unwrap_or_else(|| panic!("missing direct ets BIF {name}/{arity}"))
        .func
}

fn lookup_compat_bif(name: &str, arity: u8) -> &'static CoreBifEntry {
    CORE_ETS_COMPAT_BIF_TABLE
        .iter()
        .find(|e| e.module == "ets" && e.name == name && e.arity == arity)
        .unwrap_or_else(|| panic!("missing compat ets BIF {name}/{arity}"))
}

fn pid(id: u32) -> RawWord {
    RawWord::local_pid(0, 0, id)
}

fn atom(atoms: &AtomTable, name: &str) -> RawWord {
    RawWord::atom(atoms.intern(name))
}

fn list(heap: &mut HeapMut<'_>, items: &[RawWord]) -> RawWord {
    let mut acc = RawWord::nil();
    for &item in items.iter().rev() {
        acc = heap.alloc_cons(item, acc);
    }
    acc
}

fn collect_list(heap: &HeapMut<'_>, mut cur: RawWord) -> Vec<RawWord> {
    let mut out = Vec::new();
    while !cur.is_nil() {
        let pair = heap
            .object_tail(cur, TAG_CONS)
            .unwrap_or_else(|| panic!("expected cons cell, got {cur:?}"));
        out.push(pair[0]);
        cur = pair[1];
    }
    out
}

fn tuple_elems<'a>(heap: &'a HeapMut<'a>, w: RawWord) -> Vec<RawWord> {
    if w.0 == EMPTY_TUPLE_RAW {
        return Vec::new();
    }
    let tail = heap.object_tail(w, TAG_TUPLE).expect("tuple");
    let arity = RawWord::header_payload(tail[0].0);
    tail[1..=arity].to_vec()
}

fn is_ets_ref(heap: &HeapMut<'_>, w: RawWord) -> bool {
    heap.object_tail(w, TAG_BOXED)
        .is_some_and(|t| (t[0].0 & HDR_SUBTAG_MASK) == HDR_LOCAL_REF)
}

fn format_atom_like_otp(s: &str) -> String {
    let mut chars = s.chars();
    let simple = chars.next().is_some_and(|c| c.is_ascii_lowercase())
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '@');
    if simple {
        s.to_owned()
    } else {
        format!("'{s}'")
    }
}

fn decode_term(heap: &HeapMut<'_>, atoms: &AtomTable, w: RawWord) -> String {
    if w.is_nil() {
        return "[]".to_owned();
    }
    if let Some(s) = w.as_small() {
        return s.to_string();
    }
    if let Some(id) = w.as_atom() {
        return atoms
            .resolve(id)
            .map(|s| format_atom_like_otp(&s))
            .unwrap_or_else(|| format!("#atom({id})"));
    }
    if let Some((s, g, id)) = w.as_pid() {
        return format!("#Pid<{s}.{id}.{g}>");
    }
    if w.0 == EMPTY_TUPLE_RAW {
        return "{}".to_owned();
    }
    if w.tag() == TAG_CONS {
        let items = collect_list(heap, w);
        let parts: Vec<String> = items
            .into_iter()
            .map(|el| decode_term(heap, atoms, el))
            .collect();
        return format!("[{}]", parts.join(","));
    }
    if let Some(tail) = heap.object_tail(w, TAG_TUPLE) {
        let arity = RawWord::header_payload(tail[0].0);
        let parts: Vec<String> = tail[1..=arity]
            .iter()
            .map(|&el| decode_term(heap, atoms, el))
            .collect();
        return format!("{{{}}}", parts.join(","));
    }
    if let Some(tail) = heap.object_tail(w, TAG_BOXED) {
        let sub = tail[0].0 & HDR_SUBTAG_MASK;
        if sub == HDR_FLOAT {
            let f = f64::from_bits(tail[1].0);
            return format!("{f:?}");
        }
        if sub == HDR_BIG_INT
            && let Some(v) = to_i128_in_heap(heap, w)
        {
            return v.to_string();
        }
        if sub == HDR_LOCAL_REF {
            return "#Ref".to_owned();
        }
    }
    format!("#Raw({:#x})", w.0)
}

struct TestVm {
    atoms: Arc<AtomTable>,
    ets: Arc<CoreEtsRegistry>,
    region: RegionOwner,
    dead_pids: BTreeSet<u64>,
    transfers: Vec<CoreEtsOwnerTransfer>,
    _mem_read_guard: Option<RwLockReadGuard<'static, ()>>,
}

impl TestVm {
    fn new() -> Self {
        let guard = TEST_MEM_RWLOCK
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        Self::new_with_guard(Some(guard))
    }

    fn new_unlocked() -> Self {
        Self::new_with_guard(None)
    }

    fn new_with_guard(guard: Option<RwLockReadGuard<'static, ()>>) -> Self {
        let atoms = Arc::new(AtomTable::with_bootstrap());
        let ets = Arc::new(CoreEtsRegistry::with_atoms(Arc::clone(&atoms)));
        Self {
            atoms,
            ets,
            region: RegionOwner::with_capacity(65_536, 4_096),
            dead_pids: BTreeSet::new(),
            transfers: Vec::new(),
            _mem_read_guard: guard,
        }
    }

    fn call(
        &mut self,
        caller: RawWord,
        name: &str,
        arity: u8,
        build_args: impl FnOnce(&mut HeapMut<'_>, &AtomTable) -> Vec<RawWord>,
    ) -> Result<RawWord, BifErr> {
        let func = lookup_direct_bif(name, arity);
        let atoms = &self.atoms;
        let ets = &self.ets;
        let dead = &self.dead_pids;
        let transfers = &mut self.transfers;
        let (res, overflow) = self
            .region
            .with_bif_ctx(|ctx: &mut BifCtx<'_>| {
                let raw_args = build_args(&mut ctx.heap, atoms);
                let val_args: Vec<BifVal<'_>> = raw_args
                    .into_iter()
                    .map(BifVal::from_raw_unchecked_call)
                    .collect();
                let alive_oracle = |p: RawWord| !dead.contains(&p.0);
                let mut transfer_cb = |tr: CoreEtsOwnerTransfer| {
                    transfers.push(tr);
                };
                let mut env = CoreEtsBifEnv {
                    ctx,
                    self_pid: caller,
                    atoms,
                    ets,
                    is_process_alive: Some(&alive_oracle),
                    on_transfer: Some(&mut transfer_cb),
                    bad_culprit: RawWord::nil(),
                };
                func(&mut env, &val_args).into_result().map(BifVal::raw)
            })
            .expect("bif ctx");
        assert!(overflow.is_none(), "unexpected heap overflow in test");
        res
    }

    fn inspect<R>(&mut self, f: impl FnOnce(&mut HeapMut<'_>, &AtomTable) -> R) -> R {
        let atoms = &self.atoms;
        let (res, _) = self
            .region
            .with_bif_ctx(|ctx| f(&mut ctx.heap, atoms))
            .expect("bif ctx");
        res
    }

    fn decode(&mut self, w: RawWord) -> String {
        self.inspect(|heap, atoms| decode_term(heap, atoms, w))
    }
}

#[test]
fn access_modes_enforce_public_protected_private() {
    let mut vm = TestVm::new();
    let owner = pid(10);
    let other = pid(20);

    let t_pub = vm
        .call(owner, "new", 2, |h, a| {
            let opts = list(h, &[atom(a, "public")]);
            vec![atom(a, "pub_tab"), opts]
        })
        .unwrap();
    let t_prot = vm
        .call(owner, "new", 2, |h, a| {
            let opts = list(h, &[atom(a, "protected")]);
            vec![atom(a, "prot_tab"), opts]
        })
        .unwrap();
    let t_priv = vm
        .call(owner, "new", 2, |h, a| {
            let opts = list(h, &[atom(a, "private")]);
            vec![atom(a, "priv_tab"), opts]
        })
        .unwrap();

    for t in [t_pub, t_prot, t_priv] {
        vm.call(owner, "insert", 2, |h, _| {
            let row = h.alloc_tuple2(RawWord::small(1), RawWord::small(100));
            vec![t, row]
        })
        .unwrap();
    }

    // Public: non-owner can read & write, but give_away and setopts remain owner-only.
    let got_pub = vm
        .call(other, "lookup", 2, |_, _| vec![t_pub, RawWord::small(1)])
        .unwrap();
    assert_eq!(vm.decode(got_pub), "[{1,100}]");
    vm.call(other, "insert", 2, |h, _| {
        let row = h.alloc_tuple2(RawWord::small(2), RawWord::small(200));
        vec![t_pub, row]
    })
    .unwrap();
    assert_eq!(
        vm.call(other, "give_away", 3, |_, _| vec![
            t_pub,
            other,
            RawWord::small(9)
        ]),
        Err(BifErr::BadArg)
    );
    assert_eq!(
        vm.call(other, "setopts", 2, |h, a| {
            let opt = h.alloc_tuple2(atom(a, "heir"), atom(a, "none"));
            let opts = list(h, &[opt]);
            vec![t_pub, opts]
        }),
        Err(BifErr::BadArg)
    );

    // Protected: non-owner can read, safe_fixtable, info; cannot write/delete/rename.
    let got_prot = vm
        .call(other, "lookup_element", 3, |_, _| {
            vec![t_prot, RawWord::small(1), RawWord::small(2)]
        })
        .unwrap();
    assert_eq!(got_prot.as_small(), Some(100));
    assert_eq!(
        vm.call(other, "safe_fixtable", 2, |_, _| vec![
            t_prot,
            RawWord::atom(ATOM_TRUE)
        ]),
        Ok(RawWord::atom(ATOM_TRUE))
    );
    assert_eq!(
        vm.call(other, "safe_fixtable", 2, |_, _| vec![
            t_prot,
            RawWord::atom(ATOM_FALSE)
        ]),
        Ok(RawWord::atom(ATOM_TRUE))
    );
    assert_eq!(
        vm.call(other, "insert", 2, |h, _| {
            let row = h.alloc_tuple2(RawWord::small(2), RawWord::small(200));
            vec![t_prot, row]
        }),
        Err(BifErr::BadArg)
    );
    assert_eq!(
        vm.call(other, "delete", 2, |_, _| vec![t_prot, RawWord::small(1)]),
        Err(BifErr::BadArg)
    );
    assert_eq!(
        vm.call(other, "delete", 1, |_, _| vec![t_prot]),
        Err(BifErr::BadArg)
    );
    assert_eq!(
        vm.call(other, "rename", 2, |_, a| vec![
            t_prot,
            atom(a, "renamed_fail")
        ]),
        Err(BifErr::BadArg)
    );

    // Private: non-owner denied read, lookup, member, first, tab2list, safe_fixtable, write;
    // ets:info/1,2 still succeeds for any process.
    assert_eq!(
        vm.call(other, "lookup", 2, |_, _| vec![t_priv, RawWord::small(1)]),
        Err(BifErr::BadArg)
    );
    assert_eq!(
        vm.call(other, "member", 2, |_, _| vec![t_priv, RawWord::small(1)]),
        Err(BifErr::BadArg)
    );
    assert_eq!(
        vm.call(other, "first", 1, |_, _| vec![t_priv]),
        Err(BifErr::BadArg)
    );
    assert_eq!(
        vm.call(other, "tab2list", 1, |_, _| vec![t_priv]),
        Err(BifErr::BadArg)
    );
    assert_eq!(
        vm.call(other, "safe_fixtable", 2, |_, _| vec![
            t_priv,
            RawWord::atom(ATOM_TRUE)
        ]),
        Err(BifErr::BadArg)
    );
    assert_eq!(
        vm.call(other, "info", 2, |_, a| vec![t_priv, atom(a, "protection")]),
        Ok(atom(&vm.atoms, "private"))
    );

    // Public allows non-owner rename/delete_1.
    let renamed = vm
        .call(other, "rename", 2, |_, a| {
            vec![t_pub, atom(a, "pub_renamed")]
        })
        .unwrap();
    assert!(vm.inspect(|h, _| is_ets_ref(h, renamed)));
    assert_eq!(
        vm.call(other, "delete", 1, |_, _| vec![t_pub]),
        Ok(RawWord::atom(ATOM_TRUE))
    );
    assert_eq!(
        vm.call(owner, "info", 1, |_, _| vec![t_pub]),
        Ok(RawWord::atom(ATOM_UNDEFINED))
    );
}

#[test]
fn heir_transfer_give_away_and_origin_alloc_zero_on_destroy() {
    let _mem_guard = TEST_MEM_RWLOCK
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let baseline = Ets::live_bytes();

    let mut vm = TestVm::new_unlocked();
    let p1 = pid(101);
    let p2 = pid(102);
    let p3 = pid(103);

    // Anonymous table with {heir, p2, {gift, 42}}.
    let anon_t = vm
        .call(p1, "new", 2, |h, a| {
            let heir_data = h.alloc_tuple2(atom(a, "gift"), RawWord::small(42));
            let heir_opt = h.alloc_tuple(&[atom(a, "heir"), p2, heir_data]);
            let opts = list(h, &[atom(a, "protected"), heir_opt]);
            vec![atom(a, "anon_heir"), opts]
        })
        .unwrap();

    // Named table with {heir, p3, hello}.
    let named_t = vm
        .call(p1, "new", 2, |h, a| {
            let heir_opt = h.alloc_tuple(&[atom(a, "heir"), p3, atom(a, "hello")]);
            let opts = list(h, &[atom(a, "named_table"), atom(a, "public"), heir_opt]);
            vec![atom(a, "named_heir"), opts]
        })
        .unwrap();

    for i in 0..32_i64 {
        vm.call(p1, "insert", 2, |h, _| {
            let row = h.alloc_tuple2(RawWord::small(i), RawWord::small(i * 10));
            vec![anon_t, row]
        })
        .unwrap();
        vm.call(p1, "insert", 2, |h, _| {
            let row = h.alloc_tuple2(RawWord::small(i), RawWord::small(i * 20));
            vec![named_t, row]
        })
        .unwrap();
    }

    assert!(
        Ets::live_bytes() > baseline,
        "OriginAlloc<Ets> must account for live ETS slabs/rows"
    );

    // Memory word reported by info/2 must be non-zero.
    let mem_words = vm
        .call(p1, "info", 2, |_, a| vec![anon_t, atom(a, "memory")])
        .unwrap()
        .as_small()
        .expect("memory small int");
    assert!(mem_words > 0);

    // Kill p1: both tables should transfer to their heirs.
    vm.dead_pids.insert(p1.0);
    let dead_set = &vm.dead_pids;
    let exit_batch = vm.ets.handle_owner_exit(p1, |p| !dead_set.contains(&p.0));
    assert_eq!(exit_batch.destroyed_tables.len(), 0);
    assert_eq!(exit_batch.transfers.len(), 2);

    // Check transfer messages delivered to p2 and p3 via build_transfer_message_in_heap.
    let mut saw_anon = false;
    let mut saw_named = false;
    for tr in &exit_batch.transfers {
        let msg_s = vm.inspect(|h, a| {
            let msg = tr.build_transfer_message_in_heap(h, a);
            decode_term(h, a, msg)
        });
        if tr.recipient == p2 {
            saw_anon = true;
            assert!(msg_s.contains("ETS-TRANSFER"));
            assert!(msg_s.contains("{gift,42}"));
            assert!(msg_s.contains("#Ref"));
        } else if tr.recipient == p3 {
            saw_named = true;
            assert!(msg_s.contains("ETS-TRANSFER"));
            assert!(msg_s.contains("named_heir"));
            assert!(msg_s.contains("hello"));
        }
    }
    assert!(saw_anon && saw_named);

    // Confirm owners updated.
    assert_eq!(
        vm.call(p2, "info", 2, |_, a| vec![anon_t, atom(a, "owner")]),
        Ok(p2)
    );
    assert_eq!(
        vm.call(p3, "info", 2, |_, a| vec![named_t, atom(a, "owner")]),
        Ok(p3)
    );

    // give_away from p2 back to p3 on anon_t.
    vm.transfers.clear();
    assert_eq!(
        vm.call(p2, "give_away", 3, |h, a| {
            let gift = h.alloc_tuple2(atom(a, "pass"), RawWord::small(7));
            vec![anon_t, p3, gift]
        }),
        Ok(RawWord::atom(ATOM_TRUE))
    );
    assert_eq!(vm.transfers.len(), 1);
    assert_eq!(vm.transfers[0].recipient, p3);
    assert_eq!(
        vm.call(p3, "info", 2, |_, a| vec![anon_t, atom(a, "owner")]),
        Ok(p3)
    );

    // Self give_away or dead target fails with badarg.
    assert_eq!(
        vm.call(p3, "give_away", 3, |_, _| vec![
            anon_t,
            p3,
            RawWord::small(1)
        ]),
        Err(BifErr::BadArg)
    );
    assert_eq!(
        vm.call(p3, "give_away", 3, |_, _| vec![
            anon_t,
            p1,
            RawWord::small(1)
        ]),
        Err(BifErr::BadArg)
    );

    // Kill p3 without changing heir: anon_t has heir=p2 (alive -> transfers to p2),
    // named_t has heir=p3 (self -> destroyed!).
    vm.dead_pids.insert(p3.0);
    let dead_set = &vm.dead_pids;
    let batch2 = vm.ets.handle_owner_exit(p3, |p| !dead_set.contains(&p.0));
    assert_eq!(batch2.destroyed_tables.len(), 1);
    assert_eq!(batch2.transfers.len(), 1);
    assert_eq!(batch2.transfers[0].recipient, p2);
    assert_eq!(
        vm.call(p2, "whereis", 1, |_, a| vec![atom(a, "named_heir")]),
        Ok(RawWord::atom(ATOM_UNDEFINED))
    );

    // Kill p2 -> anon_t's heir is still p2 (dead) -> destroyed!
    vm.dead_pids.insert(p2.0);
    let dead_set = &vm.dead_pids;
    let batch3 = vm.ets.handle_owner_exit(p2, |p| !dead_set.contains(&p.0));
    assert_eq!(batch3.destroyed_tables.len(), 1);
    drop(exit_batch);
    drop(batch2);
    drop(batch3);
    vm.transfers.clear();
    assert_eq!(
        Ets::live_bytes(),
        baseline,
        "all ETS OriginAlloc<Ets> bytes must return to baseline after destruction"
    );
}

#[test]
fn four_table_types_key_equality_and_late_atom_ordering() {
    let mut vm = TestVm::new();
    let owner = pid(1);

    let t_set = vm
        .call(owner, "new", 2, |h, a| {
            vec![atom(a, "s"), list(h, &[atom(a, "set")])]
        })
        .unwrap();
    let t_ord = vm
        .call(owner, "new", 2, |h, a| {
            let kp = h.alloc_tuple2(atom(a, "keypos"), RawWord::small(2));
            vec![atom(a, "o"), list(h, &[atom(a, "ordered_set"), kp])]
        })
        .unwrap();
    let t_bag = vm
        .call(owner, "new", 2, |h, a| {
            vec![atom(a, "b"), list(h, &[atom(a, "bag")])]
        })
        .unwrap();
    let t_dup = vm
        .call(owner, "new", 2, |h, a| {
            vec![atom(a, "d"), list(h, &[atom(a, "duplicate_bag")])]
        })
        .unwrap();

    // Set keeps `1` and `1.0` distinct; OrderedSet conflates `1 == 1.0`.
    vm.call(owner, "insert", 2, |h, _| {
        let r1 = h.alloc_tuple2(RawWord::small(1), RawWord::small(10));
        let f1 = h.alloc_float(1.0);
        let r2 = h.alloc_tuple2(f1, RawWord::small(20));
        vec![t_set, list(h, &[r1, r2])]
    })
    .unwrap();
    assert_eq!(
        vm.call(owner, "info", 2, |_, a| vec![t_set, atom(a, "size")])
            .unwrap()
            .as_small(),
        Some(2)
    );
    let set_lookup_int = vm
        .call(owner, "lookup", 2, |_, _| vec![t_set, RawWord::small(1)])
        .unwrap();
    assert_eq!(vm.decode(set_lookup_int), "[{1,10}]");

    // OrderedSet with keypos = 2: insert {a, 1}, then {b, 1.0} overwrites key 1.
    // Also test late-interned atoms ("zeta" interned before "alpha").
    let _z = vm.atoms.intern("zeta");
    vm.call(owner, "insert", 2, |h, a| {
        let r1 = h.alloc_tuple2(atom(a, "first"), RawWord::small(1));
        let f1 = h.alloc_float(1.0);
        let r2 = h.alloc_tuple2(atom(a, "second"), f1);
        let rz = h.alloc_tuple2(atom(a, "z"), atom(a, "zeta"));
        vec![t_ord, list(h, &[r1, r2, rz])]
    })
    .unwrap();
    let _alpha = vm.atoms.intern("alpha");
    vm.call(owner, "insert", 2, |h, a| {
        let ra = h.alloc_tuple2(atom(a, "a"), atom(a, "alpha"));
        vec![t_ord, ra]
    })
    .unwrap();

    let ord_list = vm.call(owner, "tab2list", 1, |_, _| vec![t_ord]).unwrap();
    let ord_str = vm.decode(ord_list);
    assert_eq!(
        vm.call(owner, "info", 2, |_, a| vec![t_ord, atom(a, "size")])
            .unwrap()
            .as_small(),
        Some(3)
    );
    assert!(
        ord_str.find("alpha").unwrap() < ord_str.find("zeta").unwrap(),
        "late-interned 'alpha' must sort before 'zeta' in ordered_set: {ord_str}"
    );
    // Bag deduplicates identical tuples; DuplicateBag keeps them.
    for t in [t_bag, t_dup] {
        vm.call(owner, "insert", 2, |h, a| {
            let r1 = h.alloc_tuple2(atom(a, "k"), RawWord::small(1));
            let r2 = h.alloc_tuple2(atom(a, "k"), RawWord::small(2));
            let r3 = h.alloc_tuple2(atom(a, "k"), RawWord::small(1));
            vec![t, list(h, &[r1, r2, r3])]
        })
        .unwrap();
    }
    assert_eq!(
        vm.call(owner, "info", 2, |_, a| vec![t_bag, atom(a, "size")])
            .unwrap()
            .as_small(),
        Some(2)
    );
    assert_eq!(
        vm.call(owner, "info", 2, |_, a| vec![t_dup, atom(a, "size")])
            .unwrap()
            .as_small(),
        Some(3)
    );

    // insert_new behavior on Bag/DuplicateBag (OTP semantics: succeeds only if key absent).
    let in_new_dup = vm
        .call(owner, "insert_new", 2, |h, a| {
            let r = h.alloc_tuple2(atom(a, "k"), RawWord::small(9));
            vec![t_dup, r]
        })
        .unwrap();
    assert_eq!(in_new_dup, RawWord::atom(ATOM_FALSE));
}

#[test]
fn select_replace_lookup_element_4_and_update_counter_bigint() {
    let mut vm = TestVm::new();
    let owner = pid(1);

    // 1) lookup_element/4 (OTP 26+/29 default argument).
    let t_bag = vm
        .call(owner, "new", 2, |h, a| {
            vec![atom(a, "b"), list(h, &[atom(a, "bag")])]
        })
        .unwrap();
    vm.call(owner, "insert", 2, |h, _| {
        let r1 = h.alloc_tuple2(RawWord::small(1), RawWord::small(10));
        let r2 = h.alloc_tuple2(RawWord::small(1), RawWord::small(20));
        vec![t_bag, list(h, &[r1, r2])]
    })
    .unwrap();
    let found = vm
        .call(owner, "lookup_element", 4, |_, a| {
            vec![t_bag, RawWord::small(1), RawWord::small(2), atom(a, "def")]
        })
        .unwrap();
    assert_eq!(vm.decode(found), "[10,20]");
    let missing_def = vm
        .call(owner, "lookup_element", 4, |_, a| {
            vec![t_bag, RawWord::small(99), RawWord::small(2), atom(a, "def")]
        })
        .unwrap();
    assert_eq!(missing_def, atom(&vm.atoms, "def"));
    // Key present, pos out of bounds still raises badarg even with default!
    assert_eq!(
        vm.call(owner, "lookup_element", 4, |_, a| {
            vec![t_bag, RawWord::small(1), RawWord::small(5), atom(a, "def")]
        }),
        Err(BifErr::BadArg)
    );

    // 2) select_replace/2: rejected on bag, static key mutation rejected even when empty,
    // and partial duplicate_bag replacement preserves unmatched siblings in exact order.
    let ms_keep_key_add_10 = |h: &mut HeapMut<'_>, a: &AtomTable| {
        let head = h.alloc_tuple2(atom(a, "$1"), atom(a, "$2"));
        let cond = h.alloc_tuple(&[atom(a, "=:="), atom(a, "$2"), RawWord::small(2)]);
        let guards = list(h, &[cond]);
        let new_val = h.alloc_tuple(&[atom(a, "+"), atom(a, "$2"), RawWord::small(10)]);
        let body_tup = h.alloc_tuple2(atom(a, "$1"), new_val);
        let body_escaped = h.alloc_tuple(&[body_tup]);
        let body_list = list(h, &[body_escaped]);
        let clause = h.alloc_tuple(&[head, guards, body_list]);
        list(h, &[clause])
    };
    assert_eq!(
        vm.call(owner, "select_replace", 2, |h, a| {
            let ms = ms_keep_key_add_10(h, a);
            vec![t_bag, ms]
        }),
        Err(BifErr::BadArg)
    );

    let t_dup = vm
        .call(owner, "new", 2, |h, a| {
            vec![atom(a, "d"), list(h, &[atom(a, "duplicate_bag")])]
        })
        .unwrap();
    vm.call(owner, "insert", 2, |h, a| {
        let r1 = h.alloc_tuple2(atom(a, "x"), RawWord::small(1));
        let r2 = h.alloc_tuple2(atom(a, "x"), RawWord::small(2));
        let r3 = h.alloc_tuple2(atom(a, "x"), RawWord::small(3));
        vec![t_dup, list(h, &[r1, r2, r3])]
    })
    .unwrap();
    let replaced_count = vm
        .call(owner, "select_replace", 2, |h, a| {
            let ms = ms_keep_key_add_10(h, a);
            vec![t_dup, ms]
        })
        .unwrap();
    assert_eq!(replaced_count.as_small(), Some(1));
    let after_replace = vm
        .call(owner, "lookup", 2, |_, a| vec![t_dup, atom(a, "x")])
        .unwrap();
    assert_eq!(vm.decode(after_replace), "[{x,1},{x,12},{x,3}]");

    // Static key mutation rejected even on empty set.
    let t_empty = vm
        .call(owner, "new", 2, |h, a| {
            vec![atom(a, "empty"), list(h, &[atom(a, "set")])]
        })
        .unwrap();
    assert_eq!(
        vm.call(owner, "select_replace", 2, |h, a| {
            let head = h.alloc_tuple2(RawWord::small(1), atom(a, "$1"));
            let body_tup = h.alloc_tuple2(RawWord::small(2), atom(a, "$1"));
            let escaped = h.alloc_tuple(&[body_tup]);
            let body_list = list(h, &[escaped]);
            let clause = h.alloc_tuple(&[head, RawWord::nil(), body_list]);
            vec![t_empty, list(h, &[clause])]
        }),
        Err(BifErr::BadArg)
    );

    // 3) update_counter/3,4 threshold & BigInt i61 <-> BigInt promotion/demotion.
    let big_start: i128 = (1_i128 << 60) - 5; // fits in signed i61 (small int max is (1<<60)-1)
    vm.call(owner, "insert", 2, |h, _| {
        let start = from_i128(h, big_start);
        let row = h.alloc_tuple(&[RawWord::small(10), start, RawWord::small(0)]);
        vec![t_empty, row]
    })
    .unwrap();

    // Promote past i61 max into BigInt.
    let promoted = vm
        .call(owner, "update_counter", 3, |h, _| {
            let op = h.alloc_tuple2(RawWord::small(2), RawWord::small(20));
            vec![t_empty, RawWord::small(10), op]
        })
        .unwrap();
    assert_eq!(vm.decode(promoted), (big_start + 20).to_string());

    // Demote back below i61 max -> becomes small int again.
    let demoted = vm
        .call(owner, "update_counter", 3, |h, _| {
            let op = h.alloc_tuple2(RawWord::small(2), RawWord::small(-30));
            vec![t_empty, RawWord::small(10), op]
        })
        .unwrap();
    assert!(
        demoted.as_small().is_some(),
        "expected demotion back to small int"
    );
    assert_eq!(vm.decode(demoted), (big_start - 10).to_string());

    // Default tuple on missing key + threshold wraparound.
    let wrapped = vm
        .call(owner, "update_counter", 4, |h, _| {
            let op = h.alloc_tuple(&[
                RawWord::small(2),
                RawWord::small(5),
                RawWord::small(10),
                RawWord::small(0),
            ]);
            let def = h.alloc_tuple2(RawWord::small(77), RawWord::small(8));
            vec![t_empty, RawWord::small(77), op, def]
        })
        .unwrap();
    assert_eq!(wrapped.as_small(), Some(0));
}

#[test]
fn pagination_select_reverse_match_navigation_and_info_contract() {
    let mut vm = TestVm::new();
    let owner = pid(5);
    let t = vm
        .call(owner, "new", 2, |h, a| {
            let rc_opt = h.alloc_tuple2(atom(a, "read_concurrency"), RawWord::atom(ATOM_TRUE));
            let opts = list(
                h,
                &[
                    atom(a, "ordered_set"),
                    atom(a, "named_table"),
                    atom(a, "compressed"),
                    rc_opt,
                ],
            );
            vec![atom(a, "ord"), opts]
        })
        .unwrap();

    for k in [1_i64, 2, 3, 4, 5] {
        vm.call(owner, "insert", 2, |h, _| {
            let row = h.alloc_tuple2(RawWord::small(k), RawWord::small(k * 10));
            vec![t, row]
        })
        .unwrap();
    }

    // select_reverse/3 with limit=2 over ordered_set (5 items -> [5,4], [3,2], [1], '$end_of_table').
    let p1 = vm
        .call(owner, "select_reverse", 3, |h, a| {
            let head = h.alloc_tuple2(atom(a, "$1"), atom(a, "_"));
            let body_list = list(h, &[atom(a, "$1")]);
            let clause = h.alloc_tuple(&[head, RawWord::nil(), body_list]);
            vec![t, list(h, &[clause]), RawWord::small(2)]
        })
        .unwrap();
    let (batch1, c1) = vm.inspect(|h, _| {
        let e = tuple_elems(h, p1);
        (e[0], e[1])
    });
    assert_eq!(vm.decode(batch1), "[5,4]");

    let p2 = vm
        .call(owner, "select_reverse", 1, |_, _| vec![c1])
        .unwrap();
    let (batch2, c2) = vm.inspect(|h, _| {
        let e = tuple_elems(h, p2);
        (e[0], e[1])
    });
    assert_eq!(vm.decode(batch2), "[3,2]");

    let p3 = vm
        .call(owner, "select_reverse", 1, |_, _| vec![c2])
        .unwrap();
    let (batch3, eot) = vm.inspect(|h, _| {
        let e = tuple_elems(h, p3);
        (e[0], e[1])
    });
    assert_eq!(vm.decode(batch3), "[1]");
    assert_eq!(vm.decode(eot), "'$end_of_table'");

    // info/1 key order & info/2 items.
    let info1 = vm.call(owner, "info", 1, |_, _| vec![t]).unwrap();
    let info_keys: Vec<String> = vm.inspect(|h, a| {
        collect_list(h, info1)
            .into_iter()
            .map(|pair| decode_term(h, a, tuple_elems(h, pair)[0]))
            .collect()
    });
    assert_eq!(
        info_keys,
        vec![
            "id",
            "decentralized_counters",
            "read_concurrency",
            "write_concurrency",
            "compressed",
            "memory",
            "owner",
            "heir",
            "name",
            "size",
            "node",
            "named_table",
            "type",
            "keypos",
            "protection",
        ]
    );
    assert_eq!(
        vm.call(owner, "info", 2, |_, a| vec![t, atom(a, "compressed")]),
        Ok(RawWord::atom(ATOM_TRUE))
    );
    let where_ord = vm
        .call(owner, "whereis", 1, |_, a| vec![atom(a, "ord")])
        .unwrap();
    assert!(vm.inspect(|h, _| is_ets_ref(h, where_ord)));
    assert_eq!(
        vm.call(owner, "info", 2, |_, a| vec![where_ord, atom(a, "name")]),
        Ok(atom(&vm.atoms, "ord"))
    );
    let all_tabs = vm.call(owner, "all", 0, |_, _| vec![]).unwrap();
    assert_eq!(vm.inspect(|h, _| collect_list(h, all_tabs).len()), 1);

    // first / next / prev / last navigation.
    assert_eq!(
        vm.call(owner, "first", 1, |_, _| vec![t]),
        Ok(RawWord::small(1))
    );
    assert_eq!(
        vm.call(owner, "next", 2, |_, _| vec![t, RawWord::small(1)]),
        Ok(RawWord::small(2))
    );
    assert_eq!(
        vm.call(owner, "last", 1, |_, _| vec![t]),
        Ok(RawWord::small(5))
    );
    assert_eq!(
        vm.call(owner, "prev", 2, |_, _| vec![t, RawWord::small(5)]),
        Ok(RawWord::small(4))
    );

    // Compat #[bif] bridge test via CoreBifEnv + bind_core_ets_registry.
    let compat_all = lookup_compat_bif("all", 0);
    let stub_ets = CoreHeapStubRegistry::new();
    let _guard = bind_core_ets_registry(&stub_ets, Arc::clone(&vm.ets));
    let atoms = &vm.atoms;
    let compat_count = with_active_core_ets_registry(&vm.ets, || {
        let (res, _) = vm
            .region
            .with_bif_ctx(|ctx| {
                let mut cenv = CoreBifEnv {
                    ctx,
                    self_pid: owner,
                    atoms,
                    ets: &stub_ets,
                    bad_culprit: RawWord::nil(),
                };
                let list_w = (compat_all.func)(&mut cenv, &[])
                    .into_result()
                    .expect("compat ets:all/0")
                    .raw();
                collect_list(&cenv.ctx.heap, list_w).len()
            })
            .unwrap();
        res
    });
    assert_eq!(compat_count, 1);
}

#[test]
fn concurrent_write_concurrency_stress() {
    let _mem_read_guard = TEST_MEM_RWLOCK
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let registry = Arc::new(CoreEtsRegistry::new());
    let atoms = Arc::new(AtomTable::with_bootstrap());
    let owner = pid(999);
    let mut owner_region = RegionOwner::with_capacity(4096, 1024);
    let tab = owner_region
        .with_bif_ctx(|ctx| {
            let opts = dreamvm_ets::core_rehost::CoreEtsCreateOptions {
                access: AccessMode::Public,
                table_type: TableType::Set,
                write_concurrency: dreamvm_ets::WriteConcurrency::On,
                ..Default::default()
            };
            let (_, handle) = registry
                .create_table(
                    &mut ctx.heap,
                    &atoms,
                    owner,
                    atoms.intern("stress"),
                    opts,
                    None,
                )
                .expect("create table");
            for slot in 0..16_i64 {
                let row = ctx
                    .heap
                    .alloc_tuple2(RawWord::small(slot), RawWord::small(0));
                registry
                    .resolve_table(&ctx.heap, handle)
                    .unwrap()
                    .insert_in_heap(&mut ctx.heap, owner, row)
                    .unwrap();
            }
            handle
        })
        .unwrap()
        .0;

    let table = owner_region
        .with_bif_ctx(|ctx| registry.resolve_table(&ctx.heap, tab).unwrap())
        .unwrap()
        .0;

    let threads = 8_usize;
    let iters = 250_i64;
    let mut joins = Vec::new();
    for tid in 0..threads {
        let table = Arc::clone(&table);
        let p = pid((tid + 1) as u32);
        joins.push(thread::spawn(move || {
            let mut reg = RegionOwner::with_capacity(8192, 1024);
            reg.with_bif_ctx(|ctx| {
                for i in 0..iters {
                    let key = RawWord::small(i % 16);
                    let op = ctx.heap.alloc_tuple2(RawWord::small(2), RawWord::small(1));
                    let _ = table
                        .update_counter_in_heap(&mut ctx.heap, p, key, op, None)
                        .expect("update_counter");
                    if i % 17 == 0 {
                        let got = table.lookup_in_heap(&mut ctx.heap, p, key).expect("lookup");
                        assert!(!got.is_nil());
                    }
                }
            });
        }));
    }
    for j in joins {
        j.join().expect("worker join");
    }

    let total: i64 = owner_region
        .with_bif_ctx(|ctx| {
            let mut sum = 0_i64;
            for slot in 0..16_i64 {
                let val = table
                    .lookup_element_in_heap(&mut ctx.heap, owner, RawWord::small(slot), 2)
                    .expect("final lookup");
                sum += val.as_small().expect("small sum");
            }
            sum
        })
        .unwrap()
        .0;
    assert_eq!(total, (threads as i64) * iters);
}

#[test]
fn otp29_differential_oracle_matches_core_rehost() {
    let otp = OtpInstallation::discover().expect("discover pinned OTP 29.0.5 toolchain");
    otp.require_canonical_beam()
        .expect("OTP toolchain meets canonical BEAM requirement");
    let erl = otp.executable("erl").expect("locate erl executable");

    let erl_script = r#"
        TSet = ets:new(d_set, [set]),
        ets:insert(TSet, [{1, a}, {1.0, b}]),
        SetSize = ets:info(TSet, size),

        TOrd = ets:new(d_ord, [ordered_set]),
        ets:insert(TOrd, [{1, a}, {1.0, b}, {2, c}, {3, d}]),
        OrdSize = ets:info(TOrd, size),
        OrdVals = ets:lookup_element(TOrd, 1, 2),

        TBag = ets:new(d_bag, [bag]),
        ets:insert(TBag, [{k, 10}, {k, 20}]),
        BagDefMissing = ets:lookup_element(TBag, missing, 2, fallback),
        BagDefFound = ets:lookup_element(TBag, k, 2, fallback),

        TDup = ets:new(d_dup, [duplicate_bag]),
        ets:insert(TDup, [{x, 1}, {x, 2}, {x, 1}]),
        RepN = ets:select_replace(TDup, [{{x, '$1'}, [{'=:=', '$1', 2}], [{{x, {'+', '$1', 10}}}]}]),
        DupAfter = ets:lookup(TDup, x),

        Rev1 = ets:select_reverse(TOrd, [{{'$1', '_'}, [], ['$1']}], 2),
        {RevB1, RevC1} = Rev1,
        Rev2 = ets:select_reverse(RevC1),
        {RevB2, RevEot} = Rev2,

        WhereAnon = ets:whereis(d_set),
        TNamed = ets:new(d_named, [named_table, public]),
        WhereNamedOk = is_reference(ets:whereis(d_named)),

        io:format("set_size=~p~n", [SetSize]),
        io:format("ord_size=~p~n", [OrdSize]),
        io:format("ord_val=~p~n", [OrdVals]),
        io:format("bag_def_missing=~p~n", [BagDefMissing]),
        io:format("bag_def_found=~p~n", [BagDefFound]),
        io:format("dup_rep_n=~p~n", [RepN]),
        io:format("dup_after=~p~n", [DupAfter]),
        io:format("rev_b1=~p~n", [RevB1]),
        io:format("rev_b2=~p~n", [RevB2]),
        io:format("rev_eot=~p~n", [RevEot]),
        io:format("where_anon=~p~n", [WhereAnon]),
        io:format("where_named_ref=~p~n", [WhereNamedOk]),
        ets:delete(TNamed),
        halt(0).
    "#;

    let mut child = Command::new(&erl)
        .args(["-noshell", "-eval", erl_script])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn erl");
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(&[]);
    }
    let out = child.wait_with_output().expect("wait erl");
    assert!(
        out.status.success(),
        "erl failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    let otp_vals: std::collections::BTreeMap<&str, &str> =
        stdout.lines().filter_map(|l| l.split_once('=')).collect();

    // Now run the exact equivalent sequence against CoreEtsRegistry.
    let mut vm = TestVm::new();
    let p = pid(1);

    let t_set = vm
        .call(p, "new", 2, |h, a| {
            vec![atom(a, "d_set"), list(h, &[atom(a, "set")])]
        })
        .unwrap();
    vm.call(p, "insert", 2, |h, a| {
        let r1 = h.alloc_tuple2(RawWord::small(1), atom(a, "a"));
        let f1 = h.alloc_float(1.0);
        let r2 = h.alloc_tuple2(f1, atom(a, "b"));
        vec![t_set, list(h, &[r1, r2])]
    })
    .unwrap();
    let set_size = vm
        .call(p, "info", 2, |_, a| vec![t_set, atom(a, "size")])
        .unwrap();
    assert_eq!(vm.decode(set_size), otp_vals["set_size"]);

    let t_ord = vm
        .call(p, "new", 2, |h, a| {
            vec![atom(a, "d_ord"), list(h, &[atom(a, "ordered_set")])]
        })
        .unwrap();
    vm.call(p, "insert", 2, |h, a| {
        let r1 = h.alloc_tuple2(RawWord::small(1), atom(a, "a"));
        let f1 = h.alloc_float(1.0);
        let r2 = h.alloc_tuple2(f1, atom(a, "b"));
        let r3 = h.alloc_tuple2(RawWord::small(2), atom(a, "c"));
        let r4 = h.alloc_tuple2(RawWord::small(3), atom(a, "d"));
        vec![t_ord, list(h, &[r1, r2, r3, r4])]
    })
    .unwrap();
    let ord_size = vm
        .call(p, "info", 2, |_, a| vec![t_ord, atom(a, "size")])
        .unwrap();
    let ord_val = vm
        .call(p, "lookup_element", 3, |_, _| {
            vec![t_ord, RawWord::small(1), RawWord::small(2)]
        })
        .unwrap();
    assert_eq!(vm.decode(ord_size), otp_vals["ord_size"]);
    assert_eq!(vm.decode(ord_val), otp_vals["ord_val"]);

    let t_bag = vm
        .call(p, "new", 2, |h, a| {
            vec![atom(a, "d_bag"), list(h, &[atom(a, "bag")])]
        })
        .unwrap();
    vm.call(p, "insert", 2, |h, a| {
        let r1 = h.alloc_tuple2(atom(a, "k"), RawWord::small(10));
        let r2 = h.alloc_tuple2(atom(a, "k"), RawWord::small(20));
        vec![t_bag, list(h, &[r1, r2])]
    })
    .unwrap();
    let bag_def_missing = vm
        .call(p, "lookup_element", 4, |_, a| {
            vec![
                t_bag,
                atom(a, "missing"),
                RawWord::small(2),
                atom(a, "fallback"),
            ]
        })
        .unwrap();
    let bag_def_found = vm
        .call(p, "lookup_element", 4, |_, a| {
            vec![t_bag, atom(a, "k"), RawWord::small(2), atom(a, "fallback")]
        })
        .unwrap();
    assert_eq!(vm.decode(bag_def_missing), otp_vals["bag_def_missing"]);
    assert_eq!(vm.decode(bag_def_found), otp_vals["bag_def_found"]);

    let t_dup = vm
        .call(p, "new", 2, |h, a| {
            vec![atom(a, "d_dup"), list(h, &[atom(a, "duplicate_bag")])]
        })
        .unwrap();
    vm.call(p, "insert", 2, |h, a| {
        let r1 = h.alloc_tuple2(atom(a, "x"), RawWord::small(1));
        let r2 = h.alloc_tuple2(atom(a, "x"), RawWord::small(2));
        let r3 = h.alloc_tuple2(atom(a, "x"), RawWord::small(1));
        vec![t_dup, list(h, &[r1, r2, r3])]
    })
    .unwrap();
    let rep_n = vm
        .call(p, "select_replace", 2, |h, a| {
            let head = h.alloc_tuple2(atom(a, "x"), atom(a, "$1"));
            let guard = h.alloc_tuple(&[atom(a, "=:="), atom(a, "$1"), RawWord::small(2)]);
            let guards = list(h, &[guard]);
            let plus = h.alloc_tuple(&[atom(a, "+"), atom(a, "$1"), RawWord::small(10)]);
            let body_t = h.alloc_tuple2(atom(a, "x"), plus);
            let escaped = h.alloc_tuple(&[body_t]);
            let body_list = list(h, &[escaped]);
            let clause = h.alloc_tuple(&[head, guards, body_list]);
            vec![t_dup, list(h, &[clause])]
        })
        .unwrap();
    let dup_after = vm
        .call(p, "lookup", 2, |_, a| vec![t_dup, atom(a, "x")])
        .unwrap();
    assert_eq!(vm.decode(rep_n), otp_vals["dup_rep_n"]);
    assert_eq!(vm.decode(dup_after), otp_vals["dup_after"]);

    let rev1 = vm
        .call(p, "select_reverse", 3, |h, a| {
            let head = h.alloc_tuple2(atom(a, "$1"), atom(a, "_"));
            let body_list = list(h, &[atom(a, "$1")]);
            let clause = h.alloc_tuple(&[head, RawWord::nil(), body_list]);
            vec![t_ord, list(h, &[clause]), RawWord::small(2)]
        })
        .unwrap();
    let (rev_b1, rev_c1) = vm.inspect(|h, _| {
        let e = tuple_elems(h, rev1);
        (e[0], e[1])
    });
    let rev2 = vm
        .call(p, "select_reverse", 1, |_, _| vec![rev_c1])
        .unwrap();
    let (rev_b2, rev_eot) = vm.inspect(|h, _| {
        let e = tuple_elems(h, rev2);
        (e[0], e[1])
    });
    assert_eq!(vm.decode(rev_b1), otp_vals["rev_b1"]);
    assert_eq!(vm.decode(rev_b2), otp_vals["rev_b2"]);
    assert_eq!(vm.decode(rev_eot), otp_vals["rev_eot"]);

    let where_anon = vm
        .call(p, "whereis", 1, |_, a| vec![atom(a, "d_set")])
        .unwrap();
    assert_eq!(vm.decode(where_anon), otp_vals["where_anon"]);

    let t_named = vm
        .call(p, "new", 2, |h, a| {
            vec![
                atom(a, "d_named"),
                list(h, &[atom(a, "named_table"), atom(a, "public")]),
            ]
        })
        .unwrap();
    assert_eq!(t_named, atom(&vm.atoms, "d_named"));
    let where_named = vm
        .call(p, "whereis", 1, |_, a| vec![atom(a, "d_named")])
        .unwrap();
    assert!(vm.inspect(|h, _| is_ets_ref(h, where_named)));
    assert_eq!(otp_vals["where_named_ref"], "true");
    assert_eq!(
        vm.call(p, "info", 2, |_, a| vec![where_named, atom(a, "name")]),
        Ok(t_named)
    );
}
