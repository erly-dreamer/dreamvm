//! Integration and OTP 29 differential tests for `dreamvm-ets::registry`.

#![forbid(unsafe_code)]

use std::collections::BTreeSet;
use std::process::{Command, Stdio};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::Duration;

use dreamvm_core_bif::{
    BIF_RAW, BifCtx, BifErr, BifVal, CoreBifEntry, CoreBifEnv, RegionOwnerBifExt,
};
use dreamvm_core_heap::bigint::{from_i128, to_i128_in_heap};
use dreamvm_core_heap::ets::EtsRegistry as CoreHeapStubRegistry;
use dreamvm_core_heap::ets_full::term_eq_exact_cross;
use dreamvm_core_heap::origin_alloc::{AllocCategory, Ets};
use dreamvm_core_heap::region::{HeapMut, RegionOwner};
use dreamvm_core_word::{
    ATOM_FALSE, ATOM_TRUE, ATOM_UNDEFINED, AtomTable, EMPTY_TUPLE_RAW, HDR_BIG_INT, HDR_FLOAT,
    HDR_LOCAL_REF, HDR_SUBTAG_MASK, RawWord, SMALL_MAX, TAG_BOXED, TAG_CONS, TAG_TUPLE,
};
use dreamvm_ets::registry::{
    AccessMode, CORE_ETS_BIF_TABLE, CORE_ETS_COMPAT_BIF_TABLE, CoreEtsBifEnv, CoreEtsBifFn,
    CoreEtsOwnerTransfer, CoreEtsRegistry, TableType, bind_core_ets_registry,
    with_active_core_ets_registry,
};
use dreamvm_test_toolchain::{OtpInstallation, output_bounded};

/// Wall deadline for one pinned-OTP differential child. Generous against a
/// loaded sweep (a healthy leg boots `erl` and halts in well under a second)
/// while staying below nextest's 180s runner cap, so a wedge reports the
/// child's own transcript instead of "test timed out".
const OTP_LEG_WALL: Duration = Duration::from_secs(60);

/// Parses the tagged `key=value` transcript an OTP leg printed on stdout.
/// Every non-empty line must carry a `key=value` field, labels must be
/// unique, and the transcript must contain exactly `expected_fields`
/// entries: the fields are indexed by name below, so stray noise lines or
/// an unexpected extra field must fail loudly rather than slip past.
fn parse_otp_transcript(
    stdout: &str,
    expected_fields: usize,
) -> std::collections::BTreeMap<&str, &str> {
    let mut vals = std::collections::BTreeMap::new();
    for line in stdout.lines().filter(|l| !l.is_empty()) {
        let Some((k, v)) = line.split_once('=') else {
            panic!("transcript line without '=': {line:?}");
        };
        assert!(
            vals.insert(k, v).is_none(),
            "duplicate transcript label {k:?}"
        );
    }
    assert_eq!(
        vals.len(),
        expected_fields,
        "unexpected transcript field set: {:?}",
        vals.keys().collect::<Vec<_>>()
    );
    vals
}

/// FIFO-fair reader/writer lock for coordinating `Ets::live_bytes()` checks across
/// parallel tests without writer or reader starvation and without poison cascades.
struct FairMemState {
    next_ticket: u64,
    serving: u64,
    active_readers: usize,
    writer_active: bool,
}

struct FairMemLock {
    state: Mutex<FairMemState>,
    cv: Condvar,
}

struct FairMemReadGuard(&'static FairMemLock);
struct FairMemWriteGuard(&'static FairMemLock);

impl Drop for FairMemReadGuard {
    fn drop(&mut self) {
        let mut st = self
            .0
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        st.active_readers -= 1;
        if st.active_readers == 0 {
            self.0.cv.notify_all();
        }
    }
}

impl Drop for FairMemWriteGuard {
    fn drop(&mut self) {
        let mut st = self
            .0
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        st.writer_active = false;
        st.serving = st.serving.wrapping_add(1);
        self.0.cv.notify_all();
    }
}

impl FairMemLock {
    const fn new() -> Self {
        Self {
            state: Mutex::new(FairMemState {
                next_ticket: 0,
                serving: 0,
                active_readers: 0,
                writer_active: false,
            }),
            cv: Condvar::new(),
        }
    }

    fn read(&'static self) -> Result<FairMemReadGuard, std::sync::PoisonError<FairMemReadGuard>> {
        let mut st = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let my_ticket = st.next_ticket;
        st.next_ticket = st.next_ticket.wrapping_add(1);
        while st.serving != my_ticket || st.writer_active {
            st = self
                .cv
                .wait(st)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
        }
        st.active_readers += 1;
        // Advance serving immediately so subsequent readers in FIFO order can enter concurrently;
        // a queued writer will wait until `active_readers == 0`.
        st.serving = st.serving.wrapping_add(1);
        self.cv.notify_all();
        Ok(FairMemReadGuard(self))
    }

    fn write(
        &'static self,
    ) -> Result<FairMemWriteGuard, std::sync::PoisonError<FairMemWriteGuard>> {
        let mut st = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let my_ticket = st.next_ticket;
        st.next_ticket = st.next_ticket.wrapping_add(1);
        while st.serving != my_ticket || st.writer_active || st.active_readers > 0 {
            st = self
                .cv
                .wait(st)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
        }
        st.writer_active = true;
        Ok(FairMemWriteGuard(self))
    }
}

static TEST_MEM_RWLOCK: FairMemLock = FairMemLock::new();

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
    self_messages: Vec<dreamvm_core_heap::ets_full::DetachedRow>,
    scheduler_count: usize,
    _mem_read_guard: Option<FairMemReadGuard>,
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

    fn new_with_guard(guard: Option<FairMemReadGuard>) -> Self {
        let atoms = Arc::new(AtomTable::with_bootstrap());
        let ets = Arc::new(CoreEtsRegistry::with_atoms(Arc::clone(&atoms)));
        Self {
            atoms,
            ets,
            region: RegionOwner::with_capacity(65_536, 4_096),
            dead_pids: BTreeSet::new(),
            transfers: Vec::new(),
            self_messages: Vec::new(),
            scheduler_count: 4,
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
        let self_msgs = &mut self.self_messages;
        let sched_cnt = self.scheduler_count;
        let (res, overflow) = self
            .region
            .with_bif_ctx(|ctx: &mut BifCtx<'_>| {
                let raw_args = build_args(&mut ctx.heap, atoms);
                let val_args: Vec<BifVal<'_>> = raw_args
                    .into_iter()
                    .map(|w| BifVal::from_raw_unchecked_call(BIF_RAW, w))
                    .collect();
                let alive_oracle = |p: RawWord| !dead.contains(&p.0);
                let mut transfer_cb = |tr: CoreEtsOwnerTransfer| {
                    transfers.push(tr);
                };
                let mut self_msg_cb = |row: dreamvm_core_heap::ets_full::DetachedRow| {
                    self_msgs.push(row);
                };
                let mut env = CoreEtsBifEnv {
                    ctx,
                    self_pid: caller,
                    atoms,
                    ets,
                    cold: dreamvm_core_bif::registry::fallback_resource_table(),
                    is_process_alive: Some(&alive_oracle),
                    on_transfer: Some(&mut transfer_cb),
                    on_self_message: Some(&mut self_msg_cb),
                    scheduler_count: sched_cnt,
                };
                func(&mut env, &val_args)
                    .into_result()
                    .map(|w| w.raw(BIF_RAW))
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
    // A distinct live recipient so the nonowner give_away rejection below
    // exercises the ownership check, not recipient eligibility (which the
    // heir test covers separately with a self-recipient).
    let recipient = pid(30);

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
    assert_eq!(
        vm.call(other, "insert", 2, |h, _| {
            let row = h.alloc_tuple2(RawWord::small(2), RawWord::small(200));
            vec![t_pub, row]
        }),
        Ok(RawWord::atom(ATOM_TRUE))
    );
    let got_new_row = vm
        .call(other, "lookup", 2, |_, _| vec![t_pub, RawWord::small(2)])
        .unwrap();
    assert_eq!(vm.decode(got_new_row), "[{2,200}]");
    assert_eq!(
        vm.call(other, "give_away", 3, |_, _| vec![
            t_pub,
            recipient,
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
        vm.call(other, "info", 2, |_, a| vec![t_prot, atom(a, "protection")]),
        Ok(atom(&vm.atoms, "protected"))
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
        vm.call(other, "insert", 2, |h, _| {
            let row = h.alloc_tuple2(RawWord::small(2), RawWord::small(200));
            vec![t_priv, row]
        }),
        Err(BifErr::BadArg)
    );
    assert_eq!(
        vm.call(other, "info", 2, |_, a| vec![t_priv, atom(a, "protection")]),
        Ok(atom(&vm.atoms, "private"))
    );

    // Public allows non-owner rename/delete_1. Renaming an unnamed table
    // updates the name metadata that `info/2` reports (matching OTP) while the
    // new name stays unregistered: the same tid comes back and `whereis/1`
    // finds no label for it.
    assert_eq!(
        vm.call(other, "info", 2, |_, a| vec![t_pub, atom(a, "name")]),
        Ok(atom(&vm.atoms, "pub_tab"))
    );
    let renamed = vm
        .call(other, "rename", 2, |_, a| {
            vec![t_pub, atom(a, "pub_renamed")]
        })
        .unwrap();
    assert_eq!(renamed, t_pub);
    assert_eq!(
        vm.call(other, "info", 2, |_, a| vec![t_pub, atom(a, "name")]),
        Ok(atom(&vm.atoms, "pub_renamed"))
    );
    assert_eq!(
        vm.call(other, "whereis", 1, |_, a| vec![atom(a, "pub_renamed")]),
        Ok(RawWord::atom(ATOM_UNDEFINED))
    );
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
fn heir_transfer_give_away_and_ets_alloc_returns_to_baseline() {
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

    // Check the exact `{'ETS-TRANSFER', Tab, FromPid, Data}` shape delivered
    // to p2 and p3 via build_transfer_message_in_heap.
    let mut saw_anon = false;
    let mut saw_named = false;
    for tr in &exit_batch.transfers {
        let msg_s = vm.inspect(|h, a| {
            let msg = tr.build_transfer_message_in_heap(h, a);
            decode_term(h, a, msg)
        });
        if tr.recipient == p2 {
            saw_anon = true;
            assert_eq!(msg_s, "{'ETS-TRANSFER',#Ref,#Pid<0.101.0>,{gift,42}}");
            // The decoded `#Ref` proves nothing about identity: the message's
            // table field must equal the anon table's tid by exact term value.
            assert!(
                vm.inspect(|h, a| {
                    let msg = tr.build_transfer_message_in_heap(h, a);
                    let msg_tab = tuple_elems(h, msg)[1];
                    term_eq_exact_cross(&*h, msg_tab, &*h, anon_t, Some(a))
                }),
                "the owner-exit transfer names anon_t's exact tid"
            );
        } else if tr.recipient == p3 {
            saw_named = true;
            assert_eq!(msg_s, "{'ETS-TRANSFER',named_heir,#Pid<0.101.0>,hello}");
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
    assert_eq!(vm.transfers[0].previous_owner, p2);
    assert!(!vm.transfers[0].named_table);
    {
        // The clone holds a detached gift row, so drop it before the final
        // live-bytes assertion below.
        let give_away_tr = vm.transfers[0].clone();
        assert_eq!(
            vm.inspect(|h, a| {
                let msg = give_away_tr.build_transfer_message_in_heap(h, a);
                decode_term(h, a, msg)
            }),
            "{'ETS-TRANSFER',#Ref,#Pid<0.102.0>,{pass,7}}"
        );
        assert!(
            vm.inspect(|h, a| {
                let msg = give_away_tr.build_transfer_message_in_heap(h, a);
                let msg_tab = tuple_elems(h, msg)[1];
                term_eq_exact_cross(&*h, msg_tab, &*h, anon_t, Some(a))
            }),
            "the give-away transfer names anon_t's exact tid"
        );
    }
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

/// An immediate-drop resource whose destructor re-enters its table's metadata
/// lock the way a real resource destructor may.
struct HeirLockProbe {
    table: Arc<dreamvm_ets::registry::CoreEtsTable>,
    ran: Arc<std::sync::atomic::AtomicUsize>,
}

impl Drop for HeirLockProbe {
    fn drop(&mut self) {
        let _name = self.table.name_atom();
        self.ran.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }
}

#[test]
fn replacing_heir_data_retires_its_resource_outside_the_metadata_guard() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use dreamvm_core_heap::cold_resources::{SharedColdResourceTable, alloc_cold_handle_in_heap};
    use dreamvm_ets::registry::CoreEtsCreateOptions;

    let atoms = Arc::new(AtomTable::with_bootstrap());
    let reg = Arc::new(CoreEtsRegistry::with_atoms(Arc::clone(&atoms)));
    let cold_table = SharedColdResourceTable::new();
    let owner = pid(41);
    let heir = pid(42);
    let ran = Arc::new(AtomicUsize::new(0));
    let name_atom = atoms.intern("heir_probe");

    // Region 1 installs the resource as heir data, then dies so the detached
    // heir row holds the resource's last custody.
    {
        let mut region = RegionOwner::with_capacity(2048, 512);
        let ((table, _handle), overflow) = region
            .with_heap_mut(|h| {
                reg.create_table(
                    h,
                    &atoms,
                    owner,
                    name_atom,
                    CoreEtsCreateOptions {
                        access: AccessMode::Public,
                        named_table: true,
                        ..CoreEtsCreateOptions::default()
                    },
                    None,
                )
                .expect("create table")
            })
            .expect("heap mut");
        assert!(overflow.is_none());
        let probe = HeirLockProbe {
            table: Arc::clone(&table),
            ran: Arc::clone(&ran),
        };
        let custody = cold_table.alloc_resource_immediate_drop(probe);
        let (res, overflow) = region
            .with_heap_mut(|h| {
                let data = alloc_cold_handle_in_heap(h, &custody);
                let opt = h.alloc_tuple(&[atom(&atoms, "heir"), heir, data]);
                reg.setopts_in_heap(h, &atoms, owner, RawWord::atom(name_atom), opt, None)
            })
            .expect("heap mut");
        assert!(overflow.is_none());
        assert_eq!(res, Ok(()));
        drop(custody);
        assert_eq!(ran.load(Ordering::SeqCst), 0);
        assert_eq!(
            cold_table.live_count(),
            1,
            "the heir row holds the resource"
        );
    }

    // Replacing the heir drops the detached row, the resource's last custody,
    // so its immediate-drop destructor runs synchronously inside setopts. It
    // must not run while setopts still holds the table's metadata write guard.
    let mut region = RegionOwner::with_capacity(2048, 512);
    let (res, overflow) = region
        .with_heap_mut(|h| {
            let opt = h.alloc_tuple2(atom(&atoms, "heir"), atom(&atoms, "none"));
            reg.setopts_in_heap(h, &atoms, owner, RawWord::atom(name_atom), opt, None)
        })
        .expect("heap mut");
    assert!(overflow.is_none());
    assert_eq!(res, Ok(()));
    assert_eq!(
        ran.load(Ordering::SeqCst),
        1,
        "the replaced heir's destructor ran exactly once"
    );
    assert_eq!(cold_table.live_count(), 0);
    let heir_after = region
        .with_heap_mut(|h| {
            reg.resolve_table(h, RawWord::atom(name_atom))
                .map(|t| t.heir_pid())
        })
        .expect("heap mut")
        .0;
    assert_eq!(heir_after, Some(None), "the table's heir is cleared");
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

    // 3) update_counter/3,4 threshold & small int <-> BigInt promotion/demotion.
    let big_start: i128 = i128::from(SMALL_MAX) - 4; // still a small int, 4 below SMALL_MAX
    vm.call(owner, "insert", 2, |h, _| {
        let start = from_i128(h, big_start);
        let row = h.alloc_tuple(&[RawWord::small(10), start, RawWord::small(0)]);
        vec![t_empty, row]
    })
    .unwrap();

    // Promote past SMALL_MAX into BigInt.
    let promoted = vm
        .call(owner, "update_counter", 3, |h, _| {
            let op = h.alloc_tuple2(RawWord::small(2), RawWord::small(20));
            vec![t_empty, RawWord::small(10), op]
        })
        .unwrap();
    assert_eq!(vm.decode(promoted), (big_start + 20).to_string());

    // Demote back below SMALL_MAX -> becomes small int again.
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

    // Compat #[bif] bridge: `ets:all/0` through `CoreBifEnv` resolves via the
    // thread-local active registry. (The independent bound-registry route is
    // covered by `lazy_tls_cache_resolves_worker_threads_switches_vms_and_drops_cleanly`.)
    let compat_all = lookup_compat_bif("all", 0);
    let stub_ets = CoreHeapStubRegistry::new();
    let atoms = &vm.atoms;
    let (compat_count, compat_overflow) = with_active_core_ets_registry(&vm.ets, || {
        vm.region
            .with_bif_ctx(|ctx| {
                let mut cenv = CoreBifEnv::with_defaults(ctx, owner, atoms, &stub_ets);
                let list_w = (compat_all.func)(&mut cenv, &[])
                    .into_result()
                    .expect("compat ets:all/0")
                    .raw(dreamvm_core_bif::BIF_RAW);
                collect_list(&cenv.ctx.heap, list_w).len()
            })
            .expect("bif ctx")
    });
    assert_eq!(compat_count, 1);
    assert!(
        compat_overflow.is_none(),
        "unexpected heap overflow in compat bridge"
    );
}

#[test]
fn terminal_multi_round_page_ends_at_eot_without_a_deferred_spec_handle() {
    use dreamvm_core_heap::cold_resources::SharedColdResourceTable;
    use dreamvm_core_heap::match_spec::CompiledMatchSpec;
    use dreamvm_ets::registry::CoreEtsCreateOptions;

    let atoms = Arc::new(AtomTable::with_bootstrap());
    let reg = Arc::new(CoreEtsRegistry::with_atoms(Arc::clone(&atoms)));
    let cold = SharedColdResourceTable::new();
    let owner = pid(9);

    let mut region = RegionOwner::with_capacity(65_536, 16_384);
    let (tab, overflow) = region
        .with_heap_mut(|h| {
            let (table, handle) = reg
                .create_table(
                    h,
                    &atoms,
                    owner,
                    atoms.intern("multi_round"),
                    CoreEtsCreateOptions {
                        table_type: TableType::OrderedSet,
                        access: AccessMode::Public,
                        ..CoreEtsCreateOptions::default()
                    },
                    None,
                )
                .expect("create table");
            for i in 1..=1_001_i64 {
                let row = h.alloc_tuple2(RawWord::small(i), RawWord::small(i));
                table.insert_in_heap(h, owner, None, row).expect("insert");
            }
            handle
        })
        .expect("heap mut");
    assert!(overflow.is_none());

    // 1,001 matches at chunk size 1,002: the first internal round (1,000
    // objects) ends before both the chunk and the table, and the resumed round
    // ends the page at '$end_of_table'. A page that carries no continuation
    // must leave no deferred MatchSpec handle in the cold table either.
    let ((page_len, cont_s), overflow) = region
        .with_heap_mut(|h| {
            let head = h.alloc_tuple2(atom(&atoms, "$1"), atom(&atoms, "_"));
            let body = list(h, &[atom(&atoms, "$1")]);
            let clause = h.alloc_tuple(&[head, RawWord::nil(), body]);
            let ms_word = list(h, &[clause]);
            let ms = Arc::new(
                CompiledMatchSpec::compile_from_heap(h, &atoms, ms_word).expect("compile ms"),
            );
            let heads = [head];
            let res = reg
                .select_chunk_in_heap(h, &atoms, &cold, owner, tab, ms, &heads, 1_002, false)
                .expect("select chunk");
            let elems = tuple_elems(h, res);
            (
                collect_list(h, elems[0]).len(),
                decode_term(h, &atoms, elems[1]),
            )
        })
        .expect("heap mut");
    assert!(overflow.is_none());
    assert_eq!(page_len, 1_001);
    assert_eq!(cont_s, "'$end_of_table'");
    assert_eq!(
        cold.live_count(),
        0,
        "a terminal multi-round page must not allocate a deferred spec handle"
    );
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
            let opts = dreamvm_ets::registry::CoreEtsCreateOptions {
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
                    .insert_in_heap(&mut ctx.heap, owner, None, row)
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
    // The barrier is a start rendezvous: every worker is admitted before its
    // first update, so the schedule is not serialized by thread startup. One
    // worker may still finish before the others begin updating.
    let barrier = Arc::new(std::sync::Barrier::new(threads));
    let mut joins = Vec::new();
    for tid in 0..threads {
        let table = Arc::clone(&table);
        let barrier = Arc::clone(&barrier);
        let p = pid((tid + 1) as u32);
        joins.push(thread::spawn(move || {
            let mut reg = RegionOwner::with_capacity(8192, 1024);
            let (_, overflow) = reg
                .with_bif_ctx(|ctx| {
                    barrier.wait();
                    for i in 0..iters {
                        let key = RawWord::small(i % 16);
                        let op = ctx.heap.alloc_tuple2(RawWord::small(2), RawWord::small(1));
                        table
                            .update_counter_in_heap(&mut ctx.heap, p, None, key, op, None)
                            .expect("update_counter");
                        if i % 17 == 0 {
                            let got = table
                                .lookup_in_heap(&mut ctx.heap, p, None, key)
                                .expect("lookup");
                            assert!(!got.is_nil());
                        }
                    }
                })
                .expect("worker bif ctx");
            assert!(overflow.is_none(), "worker heap overflow");
        }));
    }
    for j in joins {
        j.join().expect("worker join");
    }

    // Each thread updates key `i % 16` once per iteration, so every key's
    // final count is determined by the fixed schedule, not just the grand total.
    let per_key_hits = |slot: i64| (0..iters).filter(|i| i % 16 == slot).count() as i64;
    owner_region
        .with_bif_ctx(|ctx| {
            for slot in 0..16_i64 {
                let val = table
                    .lookup_element_in_heap(&mut ctx.heap, owner, None, RawWord::small(slot), 2)
                    .expect("final lookup")
                    .as_small()
                    .expect("small count");
                assert_eq!(
                    val,
                    threads as i64 * per_key_hits(slot),
                    "key {slot} lost updates under write concurrency"
                );
            }
        })
        .expect("bif ctx");
}

#[test]
fn otp29_differential_oracle_matches_core_rehost() {
    let otp = OtpInstallation::discover().expect("discover pinned OTP toolchain");
    otp.require_canonical_beam()
        .expect("OTP toolchain meets canonical BEAM requirement");
    let erl = otp.executable("erl").expect("locate erl executable");

    let erl_script = r#"
        TSet = ets:new(d_set, [set]),
        ets:insert(TSet, [{1, a}, {1.0, b}]),
        SetSize = ets:info(TSet, size),
        SetVal1 = ets:lookup(TSet, 1),
        SetValF = ets:lookup(TSet, 1.0),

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
        io:format("set_val_1=~p~n", [SetVal1]),
        io:format("set_val_f=~p~n", [SetValF]),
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

    let out = output_bounded(
        Command::new(&erl)
            .args([
                "-noshell",
                "-env",
                "ERL_CRASH_DUMP",
                "/dev/null",
                "-eval",
                erl_script,
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped()),
        OTP_LEG_WALL,
    );
    assert!(
        out.status.success(),
        "erl failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    let otp_vals = parse_otp_transcript(&stdout, 14);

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
    let set_val_1 = vm
        .call(p, "lookup", 2, |_, _| vec![t_set, RawWord::small(1)])
        .unwrap();
    let set_val_f = vm
        .call(p, "lookup", 2, |h, _| {
            let f = h.alloc_float(1.0);
            vec![t_set, f]
        })
        .unwrap();
    assert_eq!(vm.decode(set_val_1), otp_vals["set_val_1"]);
    assert_eq!(vm.decode(set_val_f), otp_vals["set_val_f"]);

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

#[test]
fn carbon_remediation_otp29_edge_cases_and_stdlib_internal_bifs() {
    let otp = OtpInstallation::discover().expect("discover pinned OTP toolchain");
    otp.require_canonical_beam()
        .expect("OTP toolchain meets canonical BEAM requirement");
    let erl = otp.executable("erl").expect("locate erl executable");

    let erl_script = r#"
        M = binary_to_atom(<<"ets">>),
        Call = fun(F, A) -> try {ok, apply(M, F, A)} catch C:R -> {C, R} end end,
        V1 = '$1',
        V2 = '$2',
        W = '_',

        %% 1. ets:info/1,2 on make_ref() vs deleted Tid vs missing atom with invalid item
        TLive = apply(M, new, [c_live, [set]]),
        TDel = apply(M, new, [c_del, [set]]),
        apply(M, delete, [TDel]),
        OrdRef = make_ref(),
        io:format("info1_ordref=~p~n", [Call(info, [OrdRef])]),
        io:format("info2_ordref_size=~p~n", [Call(info, [OrdRef, size])]),
        io:format("info2_del_baditem=~p~n", [Call(info, [TDel, bad_item])]),
        io:format("info2_noatom_nonatom=~p~n", [Call(info, [no_such_tab, 123])]),
        io:format("info2_live_baditem=~p~n", [Call(info, [TLive, bad_item])]),

        %% 2. select_reverse/3 + 1 with delete/insert interleaved between continuation steps + select('$end_of_table')
        TO = apply(M, new, [c_ord, [ordered_set]]),
        apply(M, insert, [TO, [{1, a}, {2, b}, {3, c}, {4, d}, {5, e}]]),
        {B1, C1} = apply(M, select_reverse, [TO, [{{V1, W}, [], [V1]}], 2]),
        apply(M, delete, [TO, 2]),
        apply(M, delete, [TO, 5]),
        apply(M, insert, [TO, [{0, z}, {3.5, mid}, {6, hi}]]),
        {B2, C2} = apply(M, select_reverse, [C1]),
        {B3, C3} = apply(M, select_reverse, [C2]),
        EndR = apply(M, select_reverse, [C3]),
        EotStep = apply(M, select, ['$end_of_table']),
        io:format("ord_rev_b1=~p~n", [B1]),
        io:format("ord_rev_b2=~p~n", [B2]),
        io:format("ord_rev_b3=~p~n", [B3]),
        io:format("ord_rev_end=~p~n", [EndR]),
        io:format("eot_step=~p~n", [EotStep]),

        %% 3. slot/2 terminal vs past-end
        TSlot = apply(M, new, [c_slot, [ordered_set]]),
        apply(M, insert, [TSlot, [{1, a}, {2, b}]]),
        io:format("slot_term=~p~n", [Call(slot, [TSlot, 2])]),
        io:format("slot_past=~p~n", [Call(slot, [TSlot, 3])]),

        %% 4. update_counter/3,4 [] + short default, update_element/3,4 missing + short default
        TE = apply(M, new, [c_ue, [set, {keypos, 2}]]),
        apply(M, insert, [TE, {val, k1, 10}]),
        io:format("uc_nil_pres=~p~n", [Call(update_counter, [TE, k1, []])]),
        io:format("uc_nil_miss=~p~n", [Call(update_counter, [TE, no_k, []])]),
        io:format("uc_nil_def=~p~n", [Call(update_counter, [TE, def_k, [], {tag, ignored, 99}])]),
        io:format("uc4_short_def=~p~n", [Call(update_counter, [TE, k1, {3, 5}, {short}])]),
        io:format("ue3_miss_badspec=~p~n", [Call(update_element, [TE, no_k, not_spec])]),
        io:format("ue4_short_def=~p~n", [Call(update_element, [TE, k1, {3, 5}, {short}])]),
        io:format("uc_nil_def_row=~p~n", [apply(M, lookup, [TE, def_k])]),
        io:format("short_def_k1_row=~p~n", [apply(M, lookup, [TE, k1])]),

        %% 5. ets:new option precedence, decentralized_counters, silent 2-tuple {heir, Pid}
        TOpt1 = apply(M, new, [o1, [ordered_set, set, public, protected, {write_concurrency, true}]]),
        io:format("opt1=~p~n", [{apply(M, info, [TOpt1, type]), apply(M, info, [TOpt1, protection]), apply(M, info, [TOpt1, decentralized_counters])}]),
        TOpt2 = apply(M, new, [o2, [set, {write_concurrency, auto}]]),
        io:format("opt2_dc=~p~n", [apply(M, info, [TOpt2, decentralized_counters])]),

        %% 6. select_replace compound key + match_spec_compile / is_compiled_ms / match_spec_run_r / internal_*
        TSR = apply(M, new, [c_sr, [set]]),
        apply(M, insert, [TSR, {{a, 1}, old_v}]),
        SRRes = Call(select_replace, [TSR, [{{{V1, 1}, V2}, [], [{{{{V1, 1}}, new_v}}]}]]),
        io:format("sr_comp=~p~n", [{SRRes, apply(M, lookup, [TSR, {a, 1}])}]),

        CMS = apply(M, match_spec_compile, [[{V1, [{is_integer, V1}], [{'+', V1, 10}]}, {W, [], ['$_']}]]),
        io:format("is_cms=~p~n", [{apply(M, is_compiled_ms, [CMS]), apply(M, is_compiled_ms, [OrdRef])}]),
        io:format("ms_run_r=~p~n", [apply(M, match_spec_run_r, [[1, atom_x, 5], CMS, tail_acc])]),
        DelAllCnt = apply(M, internal_delete_all, [TO, undefined]),
        DelAllCont = apply(M, internal_delete_all, [TO, keep_tok]),
        io:format("int_del_all=~p~n", [{DelAllCnt, DelAllCont, apply(M, info, [TO, size])}]),
        halt(0).
    "#;

    let out = output_bounded(
        Command::new(&erl)
            .args([
                "-noshell",
                "-env",
                "ERL_CRASH_DUMP",
                "/dev/null",
                "-eval",
                erl_script,
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped()),
        OTP_LEG_WALL,
    );
    assert!(
        out.status.success(),
        "erl failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    let otp_vals = parse_otp_transcript(&stdout, 26);

    let mut vm = TestVm::new();
    let p = pid(1);

    // 1. ets:info/1,2 on ordinary #Ref vs deleted Tid vs missing atom
    let t_live = vm
        .call(p, "new", 2, |h, a| {
            vec![atom(a, "c_live"), list(h, &[atom(a, "set")])]
        })
        .unwrap();
    let t_del = vm
        .call(p, "new", 2, |h, a| {
            vec![atom(a, "c_del"), list(h, &[atom(a, "set")])]
        })
        .unwrap();
    vm.call(p, "delete", 1, |_, _| vec![t_del]).unwrap();
    let ord_ref = vm.inspect(|h, _| h.alloc_local_ref(42));
    assert_eq!(
        vm.call(p, "info", 1, |_, _| vec![ord_ref]),
        Err(BifErr::BadArg)
    );
    assert_eq!(otp_vals["info1_ordref"], "{error,badarg}");
    assert_eq!(
        vm.call(p, "info", 2, |_, a| vec![ord_ref, atom(a, "size")]),
        Err(BifErr::BadArg)
    );
    assert_eq!(otp_vals["info2_ordref_size"], "{error,badarg}");
    assert_eq!(
        vm.call(p, "info", 2, |_, a| vec![t_del, atom(a, "bad_item")]),
        Ok(RawWord::atom(ATOM_UNDEFINED))
    );
    assert_eq!(otp_vals["info2_del_baditem"], "{ok,undefined}");
    assert_eq!(
        vm.call(p, "info", 2, |_, a| {
            vec![atom(a, "no_such_tab"), RawWord::small(123)]
        }),
        Ok(RawWord::atom(ATOM_UNDEFINED))
    );
    assert_eq!(otp_vals["info2_noatom_nonatom"], "{ok,undefined}");
    assert_eq!(
        vm.call(p, "info", 2, |_, a| vec![t_live, atom(a, "bad_item")]),
        Err(BifErr::BadArg)
    );
    assert_eq!(otp_vals["info2_live_baditem"], "{error,badarg}");

    // 2. Live key-bound OrderedReverse cursor across delete/insert interleaved
    // between continuation steps + '$end_of_table'
    let t_ord = vm
        .call(p, "new", 2, |h, a| {
            vec![atom(a, "c_ord"), list(h, &[atom(a, "ordered_set")])]
        })
        .unwrap();
    vm.call(p, "insert", 2, |h, a| {
        let rows = [
            h.alloc_tuple2(RawWord::small(1), atom(a, "a")),
            h.alloc_tuple2(RawWord::small(2), atom(a, "b")),
            h.alloc_tuple2(RawWord::small(3), atom(a, "c")),
            h.alloc_tuple2(RawWord::small(4), atom(a, "d")),
            h.alloc_tuple2(RawWord::small(5), atom(a, "e")),
        ];
        vec![t_ord, list(h, &rows)]
    })
    .unwrap();
    let p1 = vm
        .call(p, "select_reverse", 3, |h, a| {
            let head = h.alloc_tuple2(atom(a, "$1"), atom(a, "_"));
            let bl = list(h, &[atom(a, "$1")]);
            let clause = h.alloc_tuple(&[head, RawWord::nil(), bl]);
            vec![t_ord, list(h, &[clause]), RawWord::small(2)]
        })
        .unwrap();
    let (b1, c1) = vm.inspect(|h, _| {
        let e = tuple_elems(h, p1);
        (e[0], e[1])
    });
    vm.call(p, "delete", 2, |_, _| vec![t_ord, RawWord::small(2)])
        .unwrap();
    vm.call(p, "delete", 2, |_, _| vec![t_ord, RawWord::small(5)])
        .unwrap();
    vm.call(p, "insert", 2, |h, a| {
        let f35 = h.alloc_float(3.5);
        let rows = [
            h.alloc_tuple2(RawWord::small(0), atom(a, "z")),
            h.alloc_tuple2(f35, atom(a, "mid")),
            h.alloc_tuple2(RawWord::small(6), atom(a, "hi")),
        ];
        vec![t_ord, list(h, &rows)]
    })
    .unwrap();
    let p2 = vm.call(p, "select_reverse", 1, |_, _| vec![c1]).unwrap();
    let (b2, c2) = vm.inspect(|h, _| {
        let e = tuple_elems(h, p2);
        (e[0], e[1])
    });
    let p3 = vm.call(p, "select_reverse", 1, |_, _| vec![c2]).unwrap();
    let (b3, c3) = vm.inspect(|h, _| {
        let e = tuple_elems(h, p3);
        (e[0], e[1])
    });
    let end_r = vm.call(p, "select_reverse", 1, |_, _| vec![c3]).unwrap();
    let eot_step = vm
        .call(p, "select", 1, |_, a| vec![atom(a, "$end_of_table")])
        .unwrap();
    assert_eq!(vm.decode(b1), otp_vals["ord_rev_b1"]);
    assert_eq!(vm.decode(b2), otp_vals["ord_rev_b2"]);
    assert_eq!(vm.decode(b3), otp_vals["ord_rev_b3"]);
    assert_eq!(vm.decode(end_r), otp_vals["ord_rev_end"]);
    assert_eq!(vm.decode(eot_step), otp_vals["eot_step"]);

    // 3. slot/2 terminal vs past-end
    let t_slot = vm
        .call(p, "new", 2, |h, a| {
            vec![atom(a, "c_slot"), list(h, &[atom(a, "ordered_set")])]
        })
        .unwrap();
    vm.call(p, "insert", 2, |h, a| {
        let r1 = h.alloc_tuple2(RawWord::small(1), atom(a, "a"));
        let r2 = h.alloc_tuple2(RawWord::small(2), atom(a, "b"));
        vec![t_slot, list(h, &[r1, r2])]
    })
    .unwrap();
    let slot_term = vm
        .call(p, "slot", 2, |_, _| vec![t_slot, RawWord::small(2)])
        .unwrap();
    assert_eq!(vm.decode(slot_term), "'$end_of_table'");
    assert_eq!(otp_vals["slot_term"], "{ok,'$end_of_table'}");
    assert_eq!(
        vm.call(p, "slot", 2, |_, _| vec![t_slot, RawWord::small(3)]),
        Err(BifErr::BadArg)
    );
    assert_eq!(otp_vals["slot_past"], "{error,badarg}");

    // 4. update_counter/3,4 [] + short default, update_element/3,4 missing + short default
    let t_ue = vm
        .call(p, "new", 2, |h, a| {
            let kp = h.alloc_tuple2(atom(a, "keypos"), RawWord::small(2));
            vec![atom(a, "c_ue"), list(h, &[atom(a, "set"), kp])]
        })
        .unwrap();
    vm.call(p, "insert", 2, |h, a| {
        let row = h.alloc_tuple(&[atom(a, "val"), atom(a, "k1"), RawWord::small(10)]);
        vec![t_ue, row]
    })
    .unwrap();
    assert_eq!(
        vm.call(p, "update_counter", 3, |_, a| {
            vec![t_ue, atom(a, "k1"), RawWord::nil()]
        }),
        Ok(RawWord::nil())
    );
    assert_eq!(otp_vals["uc_nil_pres"], "{ok,[]}");
    assert_eq!(
        vm.call(p, "update_counter", 3, |_, a| {
            vec![t_ue, atom(a, "no_k"), RawWord::nil()]
        }),
        Err(BifErr::BadArg)
    );
    assert_eq!(otp_vals["uc_nil_miss"], "{error,badarg}");
    assert_eq!(
        vm.call(p, "update_counter", 4, |h, a| {
            let def = h.alloc_tuple(&[atom(a, "tag"), atom(a, "ignored"), RawWord::small(99)]);
            vec![t_ue, atom(a, "def_k"), RawWord::nil(), def]
        }),
        Ok(RawWord::nil())
    );
    assert_eq!(otp_vals["uc_nil_def"], "{ok,[]}");
    assert_eq!(
        vm.call(p, "update_counter", 4, |h, a| {
            let op = h.alloc_tuple2(RawWord::small(3), RawWord::small(5));
            let short = h.alloc_tuple(&[atom(a, "short")]);
            vec![t_ue, atom(a, "k1"), op, short]
        }),
        Err(BifErr::BadArg)
    );
    assert_eq!(otp_vals["uc4_short_def"], "{error,badarg}");
    assert_eq!(
        vm.call(p, "update_element", 3, |_, a| {
            vec![t_ue, atom(a, "no_k"), atom(a, "not_spec")]
        }),
        Ok(RawWord::atom(ATOM_FALSE))
    );
    assert_eq!(otp_vals["ue3_miss_badspec"], "{ok,false}");
    assert_eq!(
        vm.call(p, "update_element", 4, |h, a| {
            let spec = h.alloc_tuple2(RawWord::small(3), RawWord::small(5));
            let short = h.alloc_tuple(&[atom(a, "short")]);
            vec![t_ue, atom(a, "k1"), spec, short]
        }),
        Err(BifErr::BadArg)
    );
    assert_eq!(otp_vals["ue4_short_def"], "{error,badarg}");
    // The empty-op default call inserts its default row, and the rejected
    // short-default calls leave the existing row untouched.
    let def_row = vm
        .call(p, "lookup", 2, |_, a| vec![t_ue, atom(a, "def_k")])
        .unwrap();
    assert_eq!(vm.decode(def_row), otp_vals["uc_nil_def_row"]);
    assert_eq!(otp_vals["uc_nil_def_row"], "[{tag,def_k,99}]");
    let k1_row = vm
        .call(p, "lookup", 2, |_, a| vec![t_ue, atom(a, "k1")])
        .unwrap();
    assert_eq!(vm.decode(k1_row), otp_vals["short_def_k1_row"]);
    assert_eq!(otp_vals["short_def_k1_row"], "[{val,k1,10}]");

    // 5. ets:new option precedence, decentralized_counters, silent 2-tuple {heir, Pid}
    let t_opt1 = vm
        .call(p, "new", 2, |h, a| {
            let wc = h.alloc_tuple2(atom(a, "write_concurrency"), RawWord::atom(ATOM_TRUE));
            let opts = list(
                h,
                &[
                    atom(a, "ordered_set"),
                    atom(a, "set"),
                    atom(a, "public"),
                    atom(a, "protected"),
                    wc,
                ],
            );
            vec![atom(a, "o1"), opts]
        })
        .unwrap();
    let ets_arc = Arc::clone(&vm.ets);
    let opt1_tuple = vm.inspect(|h, a| {
        let t = ets_arc.resolve_table(h, t_opt1).expect("resolve t_opt1");
        let ty = t.info_item_in_heap(h, a, "type").unwrap();
        let pr = t.info_item_in_heap(h, a, "protection").unwrap();
        let dc = t.info_item_in_heap(h, a, "decentralized_counters").unwrap();
        let tup = h.alloc_tuple(&[ty, pr, dc]);
        decode_term(h, a, tup)
    });
    assert_eq!(opt1_tuple, otp_vals["opt1"]);

    let t_opt2 = vm
        .call(p, "new", 2, |h, a| {
            let wc = h.alloc_tuple2(atom(a, "write_concurrency"), atom(a, "auto"));
            vec![atom(a, "o2"), list(h, &[atom(a, "set"), wc])]
        })
        .unwrap();
    let opt2_dc = vm
        .call(p, "info", 2, |_, a| {
            vec![t_opt2, atom(a, "decentralized_counters")]
        })
        .unwrap();
    assert_eq!(vm.decode(opt2_dc), otp_vals["opt2_dc"]);

    // Silent 2-tuple {heir, Pid} transfer without 'ETS-TRANSFER' message
    let p_child = pid(77);
    let p_heir = pid(78);
    let t_silent = vm
        .call(p_child, "new", 2, |h, a| {
            let h_opt = h.alloc_tuple2(atom(a, "heir"), p_heir);
            vec![atom(a, "sh"), list(h, &[h_opt])]
        })
        .unwrap();
    // Reentrant callback check: query registry inside heir_is_live without deadlocking!
    let ets_ref = Arc::clone(&vm.ets);
    // Record each heir probe so the assertion below can prove the transfer
    // decision actually consulted this callback -- silent transfer with a
    // callback that was never called proves nothing about heir selection.
    // The callback is synchronous, so a plain local Vec borrowed by it
    // suffices.
    let mut heir_probes = Vec::new();
    let silent_batch = vm.ets.handle_owner_exit(p_child, |hp| {
        let _ = ets_ref.table_count();
        heir_probes.push(hp);
        hp == p_heir
    });
    assert_eq!(
        heir_probes,
        vec![p_heir],
        "owner-exit must consult the heir callback exactly once, with the eligible heir"
    );
    assert_eq!(
        silent_batch.transfers.len(),
        0,
        "2-tuple heir must transfer silently"
    );
    assert_eq!(silent_batch.destroyed_tables.len(), 0);
    assert_eq!(
        vm.call(p_heir, "info", 2, |_, a| vec![t_silent, atom(a, "owner")]),
        Ok(p_heir)
    );

    // 6. Compound select_replace key + match_spec_compile / is_compiled_ms / match_spec_run_r / internal_*
    let t_sr = vm
        .call(p, "new", 2, |h, a| {
            vec![atom(a, "c_sr"), list(h, &[atom(a, "set")])]
        })
        .unwrap();
    vm.call(p, "insert", 2, |h, a| {
        let k = h.alloc_tuple2(atom(a, "a"), RawWord::small(1));
        let row = h.alloc_tuple2(k, atom(a, "old_v"));
        vec![t_sr, row]
    })
    .unwrap();
    let sr_cnt = vm
        .call(p, "select_replace", 2, |h, a| {
            let hk = h.alloc_tuple2(atom(a, "$1"), RawWord::small(1));
            let head = h.alloc_tuple2(hk, atom(a, "$2"));
            let bk_inner = h.alloc_tuple2(atom(a, "$1"), RawWord::small(1));
            let bk_esc = h.alloc_tuple(&[bk_inner]);
            let body_inner = h.alloc_tuple2(bk_esc, atom(a, "new_v"));
            let body_esc = h.alloc_tuple(&[body_inner]);
            let bl = list(h, &[body_esc]);
            let clause = h.alloc_tuple(&[head, RawWord::nil(), bl]);
            vec![t_sr, list(h, &[clause])]
        })
        .unwrap();
    let sr_lookup = vm
        .call(p, "lookup", 2, |h, a| {
            let k = h.alloc_tuple2(atom(a, "a"), RawWord::small(1));
            vec![t_sr, k]
        })
        .unwrap();
    assert_eq!(
        format!("{{{{ok,{}}},{}}}", vm.decode(sr_cnt), vm.decode(sr_lookup)),
        otp_vals["sr_comp"]
    );

    let cms = vm
        .call(p, "match_spec_compile", 1, |h, a| {
            let g1 = h.alloc_tuple2(atom(a, "is_integer"), atom(a, "$1"));
            let b1 = h.alloc_tuple(&[atom(a, "+"), atom(a, "$1"), RawWord::small(10)]);
            let gl1 = list(h, &[g1]);
            let bl1 = list(h, &[b1]);
            let c1 = h.alloc_tuple(&[atom(a, "$1"), gl1, bl1]);
            let bl2 = list(h, &[atom(a, "$_")]);
            let c2 = h.alloc_tuple(&[atom(a, "_"), RawWord::nil(), bl2]);
            vec![list(h, &[c1, c2])]
        })
        .unwrap();
    let is_c1 = vm.call(p, "is_compiled_ms", 1, |_, _| vec![cms]).unwrap();
    let is_c2 = vm
        .call(p, "is_compiled_ms", 1, |_, _| vec![ord_ref])
        .unwrap();
    assert_eq!(
        format!("{{{},{}}}", vm.decode(is_c1), vm.decode(is_c2)),
        otp_vals["is_cms"]
    );
    let run_r = vm
        .call(p, "match_spec_run_r", 3, |h, a| {
            let inp = list(
                h,
                &[RawWord::small(1), atom(a, "atom_x"), RawWord::small(5)],
            );
            vec![inp, cms, atom(a, "tail_acc")]
        })
        .unwrap();
    // run_r is improper list `[15, atom_x, 11 | tail_acc]`!
    let (r_h1, r_h2, r_h3, r_tail) = vm.inspect(|h, _| {
        let p1 = h.object_tail(run_r, TAG_CONS).unwrap();
        let p2 = h.object_tail(p1[1], TAG_CONS).unwrap();
        let p3 = h.object_tail(p2[1], TAG_CONS).unwrap();
        (p1[0], p2[0], p3[0], p3[1])
    });
    assert_eq!(
        format!(
            "[{},{},{}|{}]",
            vm.decode(r_h1),
            vm.decode(r_h2),
            vm.decode(r_h3),
            vm.decode(r_tail)
        ),
        otp_vals["ms_run_r"]
    );

    let del_cnt = vm
        .call(p, "internal_delete_all", 2, |_, _| {
            vec![t_ord, RawWord::atom(ATOM_UNDEFINED)]
        })
        .unwrap();
    let del_cont = vm
        .call(p, "internal_delete_all", 2, |_, a| {
            vec![t_ord, atom(a, "keep_tok")]
        })
        .unwrap();
    let ord_sz_after = vm
        .call(p, "info", 2, |_, a| vec![t_ord, atom(a, "size")])
        .unwrap();
    assert_eq!(
        format!(
            "{{{},{},{}}}",
            vm.decode(del_cnt),
            vm.decode(del_cont),
            vm.decode(ord_sz_after)
        ),
        otp_vals["int_del_all"]
    );

    // internal_request_all/0 delivers `scheduler_count` reply tuples `{Ref, Handles}`
    vm.self_messages.clear();
    let req_ref = vm
        .call(p, "internal_request_all", 0, |_, _| vec![])
        .unwrap();
    assert!(vm.inspect(|h, _| is_ets_ref(h, req_ref)));
    assert_eq!(vm.self_messages.len(), vm.scheduler_count);
}

#[test]
fn guardrails_overflow_deep_terms_and_per_table_memory_isolation() {
    let mut vm = TestVm::new();
    let p = pid(9);

    // 1. Per-table memory_words() isolation: large table must NOT inflate empty sibling's memory!
    let t_big = vm
        .call(p, "new", 2, |h, a| {
            vec![atom(a, "t_big"), list(h, &[atom(a, "set")])]
        })
        .unwrap();
    let t_small = vm
        .call(p, "new", 2, |h, a| {
            vec![atom(a, "t_small"), list(h, &[atom(a, "set")])]
        })
        .unwrap();
    let small_before = vm
        .call(p, "info", 2, |_, a| vec![t_small, atom(a, "memory")])
        .unwrap()
        .as_small()
        .unwrap();
    for i in 0..200_i64 {
        vm.call(p, "insert", 2, |h, _| {
            let payload = list(h, &[RawWord::small(i); 32]);
            let row = h.alloc_tuple2(RawWord::small(i), payload);
            vec![t_big, row]
        })
        .unwrap();
    }
    let big_mem = vm
        .call(p, "info", 2, |_, a| vec![t_big, atom(a, "memory")])
        .unwrap()
        .as_small()
        .unwrap();
    let small_after = vm
        .call(p, "info", 2, |_, a| vec![t_small, atom(a, "memory")])
        .unwrap()
        .as_small()
        .unwrap();
    assert_eq!(
        small_before, small_after,
        "inserting into t_big must not inflate t_small info(memory)"
    );
    assert!(
        big_mem > small_after * 4,
        "t_big ({big_mem}) must report substantially more words than empty t_small ({small_after})"
    );

    // 2. Guardrail #2: TAG_OVERFLOW (0b111) mid-BIF inputs when young heap fills!
    let ets_arc = Arc::clone(&vm.ets);
    let t_small_tid_ref_id = vm.inspect(|h, _| {
        ets_arc
            .resolve_table(h, t_small)
            .expect("resolve t_small")
            .tid_ref_id()
    });
    let mut tiny_region = RegionOwner::with_capacity(16, 256);
    let insert_fn = lookup_direct_bif("insert", 2);
    let lookup_fn = lookup_direct_bif("lookup", 2);
    let (ov_res, ov_scratch) = tiny_region
        .with_bif_ctx(|ctx| {
            // Exhaust all 16 young words so handle, key, and row all spill to OverflowScratch (`TAG_OVERFLOW`)!
            for i in 0..16_i64 {
                let _ = ctx.heap.alloc_cons(RawWord::small(i), RawWord::nil());
            }
            let spilled_tab = ctx.heap.alloc_local_ref(t_small_tid_ref_id);
            assert_eq!(spilled_tab.tag(), dreamvm_core_word::TAG_OVERFLOW);
            let spilled_key = ctx
                .heap
                .alloc_tuple2(RawWord::small(777), RawWord::small(888));
            assert_eq!(spilled_key.tag(), dreamvm_core_word::TAG_OVERFLOW);
            let spilled_row = ctx.heap.alloc_tuple2(spilled_key, RawWord::small(999));
            assert_eq!(spilled_row.tag(), dreamvm_core_word::TAG_OVERFLOW);

            let mut env = CoreEtsBifEnv {
                ctx,
                self_pid: p,
                atoms: &vm.atoms,
                ets: &vm.ets,
                cold: dreamvm_core_bif::registry::fallback_resource_table(),
                is_process_alive: None,
                on_transfer: None,
                on_self_message: None,
                scheduler_count: 1,
            };
            insert_fn(
                &mut env,
                &[
                    BifVal::from_raw_unchecked_call(BIF_RAW, spilled_tab),
                    BifVal::from_raw_unchecked_call(BIF_RAW, spilled_row),
                ],
            )
            .into_result()
            .expect("insert TAG_OVERFLOW row");

            let found = lookup_fn(
                &mut env,
                &[
                    BifVal::from_raw_unchecked_call(BIF_RAW, spilled_tab),
                    BifVal::from_raw_unchecked_call(BIF_RAW, spilled_key),
                ],
            )
            .into_result()
            .expect("lookup TAG_OVERFLOW key")
            .raw(dreamvm_core_bif::BIF_RAW);
            !found.is_nil()
        })
        .expect("tiny bif ctx");
    assert!(ov_scratch.is_some(), "expected OverflowScratch spill");
    assert!(
        ov_res,
        "TAG_OVERFLOW key must match inserted TAG_OVERFLOW row"
    );

    // 3. Guardrail #7: 5,000-deep nested tuple/cons term inserted, hashed, compared, and looked up with 0 Rust stack overflow!
    let mut deep_region = RegionOwner::with_capacity(32_768, 4_096);
    let deep_ok = deep_region
        .with_bif_ctx(|ctx| {
            let tbl_ref = ctx.heap.alloc_local_ref(t_small_tid_ref_id);
            let mut deep = RawWord::small(42);
            for _ in 0..5_000 {
                deep = ctx.heap.alloc_tuple(&[deep]);
            }
            let row = ctx.heap.alloc_tuple2(deep, RawWord::small(1));
            let tbl = vm.ets.resolve_table(&ctx.heap, tbl_ref).unwrap();
            tbl.insert_in_heap(&mut ctx.heap, p, None, row).unwrap();
            tbl.member_in_heap(&ctx.heap, p, None, deep).unwrap()
        })
        .unwrap()
        .0;
    assert!(deep_ok);

    // 4. Guardrail #1 & #9: Boxed Ref / BigInt / Closure keys across minor GC SPACE_OLD promotion + OrderedSet 11-rank ordering!
    let t_ranks = vm
        .call(p, "new", 2, |h, a| {
            vec![atom(a, "t_ranks"), list(h, &[atom(a, "ordered_set")])]
        })
        .unwrap();
    vm.call(p, "insert", 2, |h, a| {
        let k_num = RawWord::small(-5);
        let k_big = from_i128(h, 1_i128 << 70);
        let k_atom = atom(a, "rank_atom");
        let k_ref = h.alloc_local_ref(777);
        let k_fun = h.alloc_closure(0, 1234, &[RawWord::small(1)]);
        let k_port = RawWord::port(3, 1);
        let k_pid = pid(55);
        let k_tup = h.alloc_tuple(&[]);
        let k_nil = RawWord::nil();
        let k_cons = h.alloc_cons(RawWord::small(1), RawWord::nil());
        let rows: Vec<RawWord> = [
            k_cons, k_nil, k_tup, k_pid, k_port, k_fun, k_ref, k_atom, k_big, k_num,
        ]
        .into_iter()
        .enumerate()
        .map(|(i, k)| h.alloc_tuple2(k, RawWord::small(i as i64)))
        .collect();
        vec![t_ranks, list(h, &rows)]
    })
    .unwrap();
    // Promote a boxed ref + closure key across two minor GCs into SPACE_OLD and verify exact lookup!
    let mut gc_reg = RegionOwner::with_capacity(1024, 1024);
    let mut roots = gc_reg
        .with_bif_ctx(|ctx| {
            let r = ctx.heap.alloc_local_ref(777);
            let f = ctx.heap.alloc_closure(0, 1234, &[RawWord::small(1)]);
            vec![r, f]
        })
        .unwrap()
        .0;
    let _ = gc_reg.collect_minor(&mut roots, None);
    let _ = gc_reg.collect_minor(&mut roots, None);
    assert_eq!(roots[0].ptr_space(), dreamvm_core_word::SPACE_OLD);
    assert_eq!(roots[1].ptr_space(), dreamvm_core_word::SPACE_OLD);
    let ranks_tbl = vm.inspect(|h, _| ets_arc.resolve_table(h, t_ranks).unwrap());
    let old_lookup_ok = gc_reg
        .with_bif_ctx(|ctx| {
            ranks_tbl
                .member_in_heap(&ctx.heap, p, None, roots[0])
                .unwrap()
                && ranks_tbl
                    .member_in_heap(&ctx.heap, p, None, roots[1])
                    .unwrap()
        })
        .unwrap()
        .0;
    assert!(
        old_lookup_ok,
        "SPACE_OLD promoted Ref and Closure keys must match by value"
    );
    let first_k = vm.call(p, "first", 1, |_, _| vec![t_ranks]).unwrap();
    let last_k = vm.call(p, "last", 1, |_, _| vec![t_ranks]).unwrap();
    assert_eq!(first_k, RawWord::small(-5));
    assert_eq!(vm.decode(last_k), "[1]");
}

/// A compiled match specification is a cold handle held by term custody: its
/// slot stays live while the heap names it and retires when the heap goes,
/// with no registry entry left behind.
#[test]
fn compiled_match_spec_lives_exactly_as_long_as_its_terms() {
    let atoms = AtomTable::with_bootstrap();
    let ets = CoreEtsRegistry::new();
    let cold = dreamvm_core_heap::cold_resources::SharedColdResourceTable::new();
    let mut owner = RegionOwner::with_capacity(256, 0);
    owner
        .with_heap_mut(|h| {
            let any = RawWord::atom(atoms.intern("_"));
            let body = h.alloc_cons(RawWord::atom(atoms.intern("$_")), RawWord::nil());
            let clause = h.alloc_tuple(&[any, RawWord::nil(), body]);
            let ms = h.alloc_cons(clause, RawWord::nil());
            let compiled = ets
                .compile_match_spec_in_heap(h, &atoms, &cold, ms)
                .unwrap();
            assert!(CoreEtsRegistry::is_compiled_ms_in_heap(h, &cold, compiled));
            assert_eq!(cold.live_count(), 1);
        })
        .unwrap();
    assert_eq!(cold.live_count(), 1, "the heap still names the handle");
    drop(owner);
    assert_eq!(
        cold.live_count(),
        0,
        "the last term's custody retires the slot"
    );
}

/// Creates a table with `{keypos, 2}` through `env`, reads its `keypos` with
/// `info/2`, and deletes it. Atoms are interned in `atoms`, the VM's own table,
/// where `keypos` gets an ID that `other_atoms` resolves differently, so an env
/// carrying another VM's atom table fails here.
fn assert_info_resolves_through_vm_atoms(
    env: &mut CoreBifEnv<'_, '_, '_>,
    atoms: &AtomTable,
    other_atoms: &AtomTable,
) {
    for i in 0..8 {
        atoms.intern(&format!("vm_local_padding_{i}"));
    }
    let keypos = atoms.intern("keypos");
    assert_ne!(
        other_atoms.resolve(keypos).as_deref(),
        Some("keypos"),
        "the probe needs an atom ID the other VM resolves differently"
    );
    let kp = env
        .ctx
        .heap
        .alloc_tuple2(RawWord::atom(keypos), RawWord::small(2));
    let opts = list(&mut env.ctx.heap, &[atom(atoms, "set"), kp]);
    let tab = (lookup_compat_bif("new", 2).func)(
        env,
        &[
            BifVal::from_raw_unchecked_call(BIF_RAW, atom(atoms, "local_probe")),
            BifVal::from_raw_unchecked_call(BIF_RAW, opts),
        ],
    )
    .into_result()
    .expect("new in the current VM")
    .raw(dreamvm_core_bif::BIF_RAW);
    let got = (lookup_compat_bif("info", 2).func)(
        env,
        &[
            BifVal::from_raw_unchecked_call(BIF_RAW, tab),
            BifVal::from_raw_unchecked_call(BIF_RAW, RawWord::atom(keypos)),
        ],
    )
    .into_result()
    .expect("info(Tab, keypos) in the current VM")
    .raw(dreamvm_core_bif::BIF_RAW);
    assert_eq!(got, RawWord::small(2));
    (lookup_compat_bif("delete", 1).func)(env, &[BifVal::from_raw_unchecked_call(BIF_RAW, tab)])
        .into_result()
        .expect("delete in the current VM");
}

#[test]
fn lazy_tls_cache_resolves_worker_threads_switches_vms_and_drops_cleanly() {
    let _mem_write_guard = TEST_MEM_RWLOCK
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let base_ets = Ets::live_bytes();

    let compat_new = lookup_compat_bif("new", 2);
    let compat_insert = lookup_compat_bif("insert", 2);
    let compat_lookup = lookup_compat_bif("lookup", 2);
    let compat_all = lookup_compat_bif("all", 0);
    let compat_give_away = lookup_compat_bif("give_away", 3);

    // Run on a dedicated worker thread with NO `with_active_core_ets_registry` installed:
    // the first ETS call lazily populates TLS from `BOUND_CORE_ETS` and subsequent calls
    // hit TLS directly without dropping/leaking registries across VM lifetimes.
    thread::spawn(move || {
        let atoms = Arc::new(AtomTable::with_bootstrap());
        let owner = pid(10);
        let recipient = pid(20);
        let transfers = Arc::new(std::sync::Mutex::new(Vec::new()));
        let transfers_sink = Arc::clone(&transfers);

        let stub_a = CoreHeapStubRegistry::new();
        let stub_b = CoreHeapStubRegistry::new();
        let reg_a = Arc::new(CoreEtsRegistry::with_atoms(Arc::clone(&atoms)));
        reg_a.set_host_hooks(dreamvm_ets::registry::CoreEtsHostHooks {
            is_alive: Some(Arc::new(|_| true)),
            on_transfer: Some(Arc::new(move |tr| {
                transfers_sink.lock().unwrap().push((
                    tr.recipient,
                    tr.previous_owner,
                    tr.named_table,
                    tr.tid_ref_id,
                    tr.data.root,
                ));
            })),
            on_self_message: None,
            scheduler_count: 2,
        });
        // Each VM owns its own atom table, as separate VMs do.
        let atoms_b = Arc::new(AtomTable::with_bootstrap());
        let reg_b = Arc::new(CoreEtsRegistry::with_atoms(Arc::clone(&atoms_b)));

        let guard_a = bind_core_ets_registry(&stub_a, Arc::clone(&reg_a));
        let guard_b = bind_core_ets_registry(&stub_b, Arc::clone(&reg_b));

        let mut region = RegionOwner::with_capacity(4096, 1024);
        let (tab_a, tab_a_ref_id) = region
            .with_bif_ctx(|ctx| {
                // Create table in VM A via compat BIF (populates lazy TLS cache for stub_a).
                let mut env_a = CoreBifEnv::with_defaults(ctx, owner, &atoms, &stub_a);
                let opts_a = list(
                    &mut env_a.ctx.heap,
                    &[atom(&atoms, "set"), atom(&atoms, "public")],
                );
                let tab_a = (compat_new.func)(
                    &mut env_a,
                    &[
                        BifVal::from_raw_unchecked_call(BIF_RAW, atom(&atoms, "t_a")),
                        BifVal::from_raw_unchecked_call(BIF_RAW, opts_a),
                    ],
                )
                .into_result()
                .expect("new in A")
                .raw(dreamvm_core_bif::BIF_RAW);
                let row_a = env_a
                    .ctx
                    .heap
                    .alloc_tuple2(RawWord::small(1), RawWord::small(111));
                (compat_insert.func)(
                    &mut env_a,
                    &[
                        BifVal::from_raw_unchecked_call(BIF_RAW, tab_a),
                        BifVal::from_raw_unchecked_call(BIF_RAW, row_a),
                    ],
                )
                .into_result()
                .expect("insert in A");
                let got_a = (compat_lookup.func)(
                    &mut env_a,
                    &[
                        BifVal::from_raw_unchecked_call(BIF_RAW, tab_a),
                        BifVal::from_raw_unchecked_call(BIF_RAW, RawWord::small(1)),
                    ],
                )
                .into_result()
                .expect("lookup in A")
                .raw(dreamvm_core_bif::BIF_RAW);
                // The compatibility lookup must return exactly the inserted
                // row -- a mere non-nil result could not distinguish a wrong
                // table's payload or a stale entry.
                let rows = collect_list(&env_a.ctx.heap, got_a);
                assert_eq!(
                    rows.len(),
                    1,
                    "lookup in A must return exactly one row, got {rows:?}"
                );
                assert_eq!(
                    tuple_elems(&env_a.ctx.heap, rows[0]),
                    vec![RawWord::small(1), RawWord::small(111)],
                    "lookup in A must return the inserted row's key and value"
                );

                // Verify lazy host_hooks still fires on give_away/3.
                (compat_give_away.func)(
                    &mut env_a,
                    &[
                        BifVal::from_raw_unchecked_call(BIF_RAW, tab_a),
                        BifVal::from_raw_unchecked_call(BIF_RAW, recipient),
                        BifVal::from_raw_unchecked_call(BIF_RAW, RawWord::small(42)),
                    ],
                )
                .into_result()
                .expect("give_away in A");
                let tab_a_ref_id = reg_a
                    .resolve_table(&env_a.ctx.heap, tab_a)
                    .expect("A resolves its own table")
                    .tid_ref_id();

                // Switch to VM B on the same thread: lazy TLS must refresh cleanly.
                let mut env_b = CoreBifEnv::with_defaults(env_a.ctx, owner, &atoms_b, &stub_b);
                let all_b = (compat_all.func)(&mut env_b, &[])
                    .into_result()
                    .expect("all in B")
                    .raw(dreamvm_core_bif::BIF_RAW);
                assert!(all_b.is_nil(), "VM B must not see VM A's tables");
                // The identity-sensitive fast route must refuse A's table handle
                // too: the TLS slot carries the creating registry's identity, so
                // B must fail the lookup instead of answering from A.
                let stale_b = (compat_lookup.func)(
                    &mut env_b,
                    &[
                        BifVal::from_raw_unchecked_call(BIF_RAW, tab_a),
                        BifVal::from_raw_unchecked_call(BIF_RAW, RawWord::small(1)),
                    ],
                )
                .into_result();
                assert!(
                    stale_b.is_err(),
                    "VM B must not resolve VM A's table handle"
                );
                assert_info_resolves_through_vm_atoms(&mut env_b, &atoms_b, &atoms);
                (tab_a, tab_a_ref_id)
            })
            .unwrap()
            .0;

        // One transfer of A's anonymous table from its owner to the recipient,
        // carrying the gift.
        assert_eq!(
            *transfers.lock().unwrap(),
            vec![(recipient, owner, false, tab_a_ref_id, RawWord::small(42))]
        );

        // Unbind VM A and VM B, keeping `reg_a` alive across VM C's lookup so
        // the cached `Weak<CoreEtsTable>` can still upgrade and only the
        // epoch/registry-id check rejects `tab_a`.
        drop(guard_a);
        drop(guard_b);
        drop(reg_b);

        // Rebind a fresh VM C onto stub_a's exact address: epoch bump must invalidate stale TLS!
        let atoms_c = Arc::new(AtomTable::with_bootstrap());
        let reg_c = Arc::new(CoreEtsRegistry::with_atoms(Arc::clone(&atoms_c)));
        // Hold only a `Weak` view of VM C's registry: after the worker drops
        // C's binding guard and its own Arc below, an upgrade must fail. That
        // directly disproves a strong one-slot registry cache in the TLS.
        let weak_c = Arc::downgrade(&reg_c);
        let guard_c = bind_core_ets_registry(&stub_a, Arc::clone(&reg_c));
        region
            .with_bif_ctx(|ctx| {
                let mut env_c = CoreBifEnv::with_defaults(ctx, owner, &atoms_c, &stub_a);
                let all_c = (compat_all.func)(&mut env_c, &[])
                    .into_result()
                    .expect("all in C")
                    .raw(dreamvm_core_bif::BIF_RAW);
                assert!(all_c.is_nil(), "rebound VM C must start empty");
                // Even while `reg_a`'s table remains allocated, the rebound
                // registry's identity/epoch must reject `tab_a` on the fast route.
                let stale_c = (compat_lookup.func)(
                    &mut env_c,
                    &[
                        BifVal::from_raw_unchecked_call(BIF_RAW, tab_a),
                        BifVal::from_raw_unchecked_call(BIF_RAW, RawWord::small(1)),
                    ],
                )
                .into_result();
                assert!(
                    stale_c.is_err(),
                    "rebound VM C must not resolve A's live-but-unbound table handle"
                );
                assert_info_resolves_through_vm_atoms(&mut env_c, &atoms_c, &atoms);
            })
            .unwrap();
        // Now drop `reg_a`. Observe the allocation category INSIDE the worker,
        // while this thread's TLS cache slots and the owning heap are still
        // live: that is what proves the cache entries are weak ownership and
        // not references the thread only sheds at teardown, which the post-
        // join reading could not distinguish.
        drop(reg_a);
        assert_eq!(
            Ets::live_bytes(),
            base_ets,
            "lazy TLS Weak cache must not retain ETS bytes while the worker's TLS is still live"
        );
        drop(guard_c);
        drop(reg_c);
        assert!(
            weak_c.upgrade().is_none(),
            "TLS must not hold a strong reference to the bound registry"
        );
    })
    .join()
    .expect("worker thread");
}

#[test]
fn catree_concurrent_ordered_set_and_fast_match_spec_differential_otp29() {
    let otp = OtpInstallation::discover().expect("discover pinned OTP toolchain");
    otp.require_canonical_beam()
        .expect("OTP toolchain meets canonical BEAM requirement");
    let erl = otp.executable("erl").expect("locate erl executable");

    let erl_script = r#"
        T = ets:new(cat_t, [ordered_set, public, {write_concurrency, true}, {decentralized_counters, true}]),
        lists:foreach(fun(I) ->
            ets:insert(T, {I, I * 2, active}),
            ets:insert(T, {{p, I rem 4, I}, I, {sub, I}})
        end, lists:seq(1, 120)),
        ets:insert(T, {10.0, 999, float_overwrite}),
        Sz = ets:info(T, size),
        El10 = ets:lookup_element(T, 10, 2),
        ElDef = ets:lookup_element(T, 9999, 2, missing_val),
        Uc1 = ets:update_counter(T, 12, {2, 5}),
        PrefixSel = ets:select(T, [{{{p, 2, '$1'}, '$2', '_'}, [{'>=', '$1', 90}, {'=<', '$1', 110}], [{{'$1', '$2'}}]}]),
        FastCnt = ets:select_count(T, [{{'$1', '$2', active}, [{is_integer, '$1'}, {'>', '$2', 180}], [true]}]),
        ets:delete(T),
        io:format("sz=~p~nel10=~p~neldef=~p~nuc1=~p~nprefix=~p~nfastcnt=~p~n",
            [Sz, El10, ElDef, Uc1, PrefixSel, FastCnt]),
        halt(0).
    "#;

    let out = output_bounded(
        Command::new(&erl)
            .args([
                "-noshell",
                "-env",
                "ERL_CRASH_DUMP",
                "/dev/null",
                "-eval",
                erl_script,
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped()),
        OTP_LEG_WALL,
    );
    assert!(
        out.status.success(),
        "erl failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    let otp_vals = parse_otp_transcript(&stdout, 6);

    let _mem_write_guard = TEST_MEM_RWLOCK
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let base_ets = Ets::live_bytes();

    {
        let mut vm = TestVm::new_unlocked();
        let owner = pid(1);
        let t = vm
            .call(owner, "new", 2, |h, a| {
                let wc = h.alloc_tuple2(atom(a, "write_concurrency"), RawWord::atom(ATOM_TRUE));
                let dc =
                    h.alloc_tuple2(atom(a, "decentralized_counters"), RawWord::atom(ATOM_TRUE));
                vec![
                    atom(a, "cat_t"),
                    list(h, &[atom(a, "ordered_set"), atom(a, "public"), wc, dc]),
                ]
            })
            .unwrap();

        // Populate across 4 worker threads concurrently, then check ordered_set
        // content and match-spec results after the writers join. Split and join
        // transitions themselves are witnessed deterministically by
        // `catree_cross_base_cursor_honors_pivot_after_join` in
        // `dreamvm-core-heap/src/ets_full.rs`.
        let table = vm
            .region
            .with_bif_ctx(|ctx| vm.ets.resolve_table(&ctx.heap, t).unwrap())
            .unwrap()
            .0;
        let mut joins = Vec::new();
        for tid in 0..4_i64 {
            let table = Arc::clone(&table);
            let atoms = Arc::clone(&vm.atoms);
            let p = pid((tid + 2) as u32);
            joins.push(thread::spawn(move || {
                let mut reg = RegionOwner::with_capacity(8192, 1024);
                reg.with_bif_ctx(|ctx| {
                    let act = atom(&atoms, "active");
                    let p_atom = atom(&atoms, "p");
                    let sub_atom = atom(&atoms, "sub");
                    let mut i = tid + 1;
                    while i <= 120 {
                        let r1 =
                            ctx.heap
                                .alloc_tuple(&[RawWord::small(i), RawWord::small(i * 2), act]);
                        table.insert_in_heap(&mut ctx.heap, p, None, r1).unwrap();
                        let pk = ctx.heap.alloc_tuple(&[
                            p_atom,
                            RawWord::small(i % 4),
                            RawWord::small(i),
                        ]);
                        let sv = ctx.heap.alloc_tuple2(sub_atom, RawWord::small(i));
                        let r2 = ctx.heap.alloc_tuple(&[pk, RawWord::small(i), sv]);
                        table.insert_in_heap(&mut ctx.heap, p, None, r2).unwrap();
                        i += 4;
                    }
                })
                .unwrap();
            }));
        }
        for j in joins {
            j.join().expect("catree worker join");
        }
        drop(table);

        vm.call(owner, "insert", 2, |h, a| {
            let f10 = h.alloc_float(10.0);
            let row = h.alloc_tuple(&[f10, RawWord::small(999), atom(a, "float_overwrite")]);
            vec![t, row]
        })
        .unwrap();

        let sz = vm
            .call(owner, "info", 2, |_, a| vec![t, atom(a, "size")])
            .unwrap();
        let el10 = vm
            .call(owner, "lookup_element", 3, |_, _| {
                vec![t, RawWord::small(10), RawWord::small(2)]
            })
            .unwrap();
        let eldef = vm
            .call(owner, "lookup_element", 4, |_, a| {
                vec![
                    t,
                    RawWord::small(9999),
                    RawWord::small(2),
                    atom(a, "missing_val"),
                ]
            })
            .unwrap();
        let uc1 = vm
            .call(owner, "update_counter", 3, |h, _| {
                let op = h.alloc_tuple2(RawWord::small(2), RawWord::small(5));
                vec![t, RawWord::small(12), op]
            })
            .unwrap();
        let prefix_sel = vm
            .call(owner, "select", 2, |h, a| {
                let k = h.alloc_tuple(&[atom(a, "p"), RawWord::small(2), atom(a, "$1")]);
                let head = h.alloc_tuple(&[k, atom(a, "$2"), atom(a, "_")]);
                let g1 = h.alloc_tuple(&[atom(a, ">="), atom(a, "$1"), RawWord::small(90)]);
                let g2 = h.alloc_tuple(&[atom(a, "=<"), atom(a, "$1"), RawWord::small(110)]);
                let guards = list(h, &[g1, g2]);
                let body_tup = h.alloc_tuple2(atom(a, "$1"), atom(a, "$2"));
                let body_esc = h.alloc_tuple(&[body_tup]);
                let body = list(h, &[body_esc]);
                let clause = h.alloc_tuple(&[head, guards, body]);
                vec![t, list(h, &[clause])]
            })
            .unwrap();
        let fast_cnt = vm
            .call(owner, "select_count", 2, |h, a| {
                let head = h.alloc_tuple(&[atom(a, "$1"), atom(a, "$2"), atom(a, "active")]);
                let g1 = h.alloc_tuple2(atom(a, "is_integer"), atom(a, "$1"));
                let g2 = h.alloc_tuple(&[atom(a, ">"), atom(a, "$2"), RawWord::small(180)]);
                let guards = list(h, &[g1, g2]);
                let body = list(h, &[RawWord::atom(ATOM_TRUE)]);
                let clause = h.alloc_tuple(&[head, guards, body]);
                vec![t, list(h, &[clause])]
            })
            .unwrap();

        assert_eq!(vm.decode(sz), otp_vals["sz"]);
        assert_eq!(vm.decode(el10), otp_vals["el10"]);
        assert_eq!(vm.decode(eldef), otp_vals["eldef"]);
        assert_eq!(vm.decode(uc1), otp_vals["uc1"]);
        assert_eq!(vm.decode(prefix_sel), otp_vals["prefix"]);
        assert_eq!(vm.decode(fast_cnt), otp_vals["fastcnt"]);

        vm.call(owner, "delete", 1, |_, _| vec![t]).unwrap();
    }

    assert_eq!(
        Ets::live_bytes(),
        base_ets,
        "CATree ordered_set and match-spec cache must release 100% of OriginAlloc<Ets> bytes"
    );
}

#[test]
fn fresh_eyes_catree_match_spec_and_multi_stripe_insert_regressions_otp29() {
    let otp = OtpInstallation::discover().expect("discover pinned OTP toolchain");
    otp.require_canonical_beam()
        .expect("OTP toolchain meets canonical BEAM requirement");
    let erl = otp.executable("erl").expect("locate erl executable");

    let erl_script = r#"
        T = ets:new(cat_oob, [ordered_set, public, {write_concurrency, true}]),
        ets:insert(T, {1, {10, 20}}),
        %% try/of cannot be spoofed by a thrown {'EXIT', {badarg, _}} (a throw
        %% is not an error and escapes to crash the leg), and an ordinary
        %% return lands in the of-branch and fails this match.
        Oob = (try ets:update_counter(T, 1, {4, 1}) of
                  V -> {unexpected_return, V}
              catch error:badarg -> badarg
              end),
        badarg = Oob,
        AfterOob = ets:lookup(T, 1),
        ets:delete(T),

        S = ets:new(ms_reg, [ordered_set, public]),
        BigBin = list_to_binary(lists:duplicate(80, $x)),
        ets:insert(S, [{1, 100, alpha}, {2, 5, {nested, 77}}, {3, 9, BigBin}]),
        MsStale = [
            {{'$1', '$2', '$3'}, [{'>', '$2', 50}], ['$$']},
            {{'$1', '_', '_'}, [{'<', '$1', 3}], ['$$']}
        ],
        SelStale = ets:select(S, MsStale),
        MsSparse = [{{'$1', '_', '$3'}, [{'<', '$1', 2}], ['$$']}],
        SelSparse = ets:select(S, MsSparse),
        SelWhole = ets:select(S, [{{'$1', '$2', '$3'}, [{'<', '$1', 3}], ['$_']}]),
        SelWholeBinSz = hd([byte_size(element(3, R)) || R <- ets:select(S, [{{3, '_', '_'}, [], ['$_']}])]),
        ets:delete(S),

        M = ets:new(multi_ins, [set, public, {write_concurrency, true}]),
        InDup = ets:insert_new(M, [{k, 1}, {k, 2}]),
        InDupLookup = ets:lookup(M, k),
        InConflict = ets:insert_new(M, [{fresh_k, 7}, {k, 99}]),
        FreshLookup = ets:lookup(M, fresh_k),
        ets:delete(M),

        io:format("oob_badarg=~p~nafter_oob=~0p~nsel_stale=~0p~nsel_sparse=~0p~nsel_whole=~0p~nsel_binsz=~0p~nin_dup=~0p~n", [
            Oob,
            AfterOob,
            SelStale,
            SelSparse,
            SelWhole,
            SelWholeBinSz,
            {InDup, InDupLookup, InConflict, FreshLookup}
        ]),
        halt(0).
    "#;

    let out = output_bounded(
        Command::new(&erl)
            .args([
                "-noshell",
                "-env",
                "ERL_CRASH_DUMP",
                "/dev/null",
                "-eval",
                erl_script,
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped()),
        OTP_LEG_WALL,
    );
    assert!(
        out.status.success(),
        "erl failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    let otp_vals = parse_otp_transcript(&stdout, 7);

    let _mem_guard = TEST_MEM_RWLOCK
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let base_ets = Ets::live_bytes();

    {
        let mut vm = TestVm::new_unlocked();
        let owner = pid(1);

        // 1. P0 #1: OrderedCatree out-of-bounds update_counter on nested tuple must raise badarg without corrupting nested tuple.
        let t = vm
            .call(owner, "new", 2, |h, a| {
                let wc = h.alloc_tuple2(atom(a, "write_concurrency"), RawWord::atom(ATOM_TRUE));
                vec![
                    atom(a, "cat_oob"),
                    list(h, &[atom(a, "ordered_set"), atom(a, "public"), wc]),
                ]
            })
            .unwrap();
        vm.call(owner, "insert", 2, |h, _| {
            let inner = h.alloc_tuple2(RawWord::small(10), RawWord::small(20));
            let row = h.alloc_tuple2(RawWord::small(1), inner);
            vec![t, row]
        })
        .unwrap();
        let oob_res = vm.call(owner, "update_counter", 3, |h, _| {
            let op = h.alloc_tuple2(RawWord::small(4), RawWord::small(1));
            vec![t, RawWord::small(1), op]
        });
        assert_eq!(
            oob_res,
            Err(BifErr::BadArg),
            "out-of-bounds update_counter on OrderedCatree must fail with badarg"
        );
        assert_eq!(otp_vals["oob_badarg"], "badarg");
        let after_oob = vm
            .call(owner, "lookup", 2, |_, _| vec![t, RawWord::small(1)])
            .unwrap();
        assert_eq!(vm.decode(after_oob), otp_vals["after_oob"]);
        vm.call(owner, "delete", 1, |_, _| vec![t]).unwrap();

        // 2. P0 #2: Multi-clause `'$$'` stale binding reset, sparse `$1`+`$3` `'$$'` (`NON_VALUE` skip), and `WholeRow` `'$_'` on compound/refc-bin rows.
        let s = vm
            .call(owner, "new", 2, |h, a| {
                vec![
                    atom(a, "ms_reg"),
                    list(h, &[atom(a, "ordered_set"), atom(a, "public")]),
                ]
            })
            .unwrap();
        vm.call(owner, "insert", 2, |h, a| {
            let r1 = h.alloc_tuple(&[RawWord::small(1), RawWord::small(100), atom(a, "alpha")]);
            let nested = h.alloc_tuple2(atom(a, "nested"), RawWord::small(77));
            let r2 = h.alloc_tuple(&[RawWord::small(2), RawWord::small(5), nested]);
            let big = dreamvm_core_heap::binary::alloc_binary_raw(h, &[b'x'; 80]);
            let r3 = h.alloc_tuple(&[RawWord::small(3), RawWord::small(9), big]);
            vec![s, list(h, &[r1, r2, r3])]
        })
        .unwrap();

        let sel_stale = vm
            .call(owner, "select", 2, |h, a| {
                let h1 = h.alloc_tuple(&[atom(a, "$1"), atom(a, "$2"), atom(a, "$3")]);
                let gt50 = h.alloc_tuple(&[atom(a, ">"), atom(a, "$2"), RawWord::small(50)]);
                let g1 = list(h, &[gt50]);
                let b_all = list(h, &[atom(a, "$$")]);
                let c1 = h.alloc_tuple(&[h1, g1, b_all]);
                let h2 = h.alloc_tuple(&[atom(a, "$1"), atom(a, "_"), atom(a, "_")]);
                let lt3 = h.alloc_tuple(&[atom(a, "<"), atom(a, "$1"), RawWord::small(3)]);
                let g2 = list(h, &[lt3]);
                let c2 = h.alloc_tuple(&[h2, g2, b_all]);
                vec![s, list(h, &[c1, c2])]
            })
            .unwrap();
        assert_eq!(vm.decode(sel_stale), otp_vals["sel_stale"]);

        let sel_sparse = vm
            .call(owner, "select", 2, |h, a| {
                let h1 = h.alloc_tuple(&[atom(a, "$1"), atom(a, "_"), atom(a, "$3")]);
                let lt2 = h.alloc_tuple(&[atom(a, "<"), atom(a, "$1"), RawWord::small(2)]);
                let g1 = list(h, &[lt2]);
                let b_all = list(h, &[atom(a, "$$")]);
                let c1 = h.alloc_tuple(&[h1, g1, b_all]);
                vec![s, list(h, &[c1])]
            })
            .unwrap();
        assert_eq!(vm.decode(sel_sparse), otp_vals["sel_sparse"]);

        let sel_whole = vm
            .call(owner, "select", 2, |h, a| {
                let h1 = h.alloc_tuple(&[atom(a, "$1"), atom(a, "$2"), atom(a, "$3")]);
                let lt3 = h.alloc_tuple(&[atom(a, "<"), atom(a, "$1"), RawWord::small(3)]);
                let g1 = list(h, &[lt3]);
                let b_whole = list(h, &[atom(a, "$_")]);
                let c1 = h.alloc_tuple(&[h1, g1, b_whole]);
                vec![s, list(h, &[c1])]
            })
            .unwrap();
        assert_eq!(vm.decode(sel_whole), otp_vals["sel_whole"]);

        let sel_whole_bin = vm
            .call(owner, "select", 2, |h, a| {
                let h1 = h.alloc_tuple(&[RawWord::small(3), atom(a, "_"), atom(a, "_")]);
                let b_whole = list(h, &[atom(a, "$_")]);
                let c1 = h.alloc_tuple(&[h1, RawWord::nil(), b_whole]);
                vec![s, list(h, &[c1])]
            })
            .unwrap();
        let bin_word = vm
            .region
            .with_heap_mut(|h| {
                let rows = collect_list(h, sel_whole_bin);
                assert_eq!(rows.len(), 1);
                let elems = tuple_elems(h, rows[0]);
                assert_eq!(elems.len(), 3);
                assert_eq!(elems[2].ptr_space(), dreamvm_core_word::SPACE_YOUNG);
                elems[2]
            })
            .unwrap()
            .0;
        // One typed read scope decides both claims about the row's third
        // element -- its logical byte size and its exact contents -- so a
        // different boxed subtag or a same-length payload cannot satisfy it.
        let bin_len = vm
            .region
            .with_turn_read(bin_word, |read, root| {
                let view = dreamvm_core_heap::binary::read_binary(read, root)
                    .expect("row 3 element is a whole-byte binary");
                assert_eq!(
                    view.as_slice(),
                    [b'x'; 80].as_slice(),
                    "binary must hold the inserted 80 'x' bytes"
                );
                view.as_slice().len()
            })
            .expect("read scope over the returned binary");
        assert_eq!(bin_len, 80);
        assert_eq!(bin_len.to_string(), otp_vals["sel_binsz"]);
        vm.call(owner, "delete", 1, |_, _| vec![s]).unwrap();

        // 3. P1 #3: CATree key-only route pivot (zero RefcBin / ColdRef retention) & full topology reset on delete_all_objects.
        {
            use dreamvm_core_heap::ets_full::{
                EtsTable, EtsTableOptions, EtsTableType, EtsWriteConcurrency,
            };
            let cat_tab = EtsTable::with_options(
                EtsTableType::OrderedSet,
                1,
                Some(Arc::clone(&vm.atoms)),
                EtsTableOptions {
                    private: false,
                    read_concurrency: true,
                    write_concurrency: EtsWriteConcurrency::On,
                    decentralized_counters: true,
                    debug_random_split_join: true,
                },
            )
            .unwrap();
            let empty_catree_bytes = Ets::live_bytes();
            let cold = dreamvm_core_heap::cold_resources::SharedColdResourceTable::new();
            let mut key_bin_arcs = Vec::with_capacity(80);
            let mut val_bin_arcs = Vec::with_capacity(80);
            let mut tmp_owner = RegionOwner::with_capacity(8192, 1024);
            for i in 0..80_i64 {
                tmp_owner
                    .with_heap_mut(|h| {
                        let any = RawWord::atom(vm.atoms.intern("_"));
                        let body =
                            h.alloc_cons(RawWord::atom(vm.atoms.intern("$_")), RawWord::nil());
                        let clause = h.alloc_tuple(&[any, RawWord::nil(), body]);
                        let ms = h.alloc_cons(clause, RawWord::nil());
                        let cold_term = vm
                            .ets
                            .compile_match_spec_in_heap(h, &vm.atoms, &cold, ms)
                            .unwrap();
                        let mut key_bytes = vec![b'k'; 96];
                        key_bytes[0] = (i & 0xFF) as u8;
                        let k_arc =
                            Arc::new(dreamvm_core_heap::region::alloc_tracked_bin_box(&key_bytes));
                        let v_arc = Arc::new(dreamvm_core_heap::region::alloc_tracked_bin_box(
                            &[b'v'; 128],
                        ));
                        let key_bin = dreamvm_core_heap::binary::alloc_shared_refc_bin_raw(
                            h,
                            Arc::clone(&k_arc),
                        );
                        let val_bin = dreamvm_core_heap::binary::alloc_shared_refc_bin_raw(
                            h,
                            Arc::clone(&v_arc),
                        );
                        key_bin_arcs.push(k_arc);
                        val_bin_arcs.push(v_arc);
                        let row = h.alloc_tuple(&[key_bin, val_bin, cold_term]);
                        cat_tab.insert_in_heap(h, row).unwrap();
                    })
                    .unwrap();
            }
            drop(tmp_owner);
            assert_eq!(cold.live_count(), 80);

            // Delete every row individually WITHOUT calling delete_all_objects yet:
            // route nodes remain in topology, so any RefcBin or ColdRef retained in route pivots would leak here!
            let mut del_owner = RegionOwner::with_capacity(4096, 512);
            for i in 0..80_i64 {
                del_owner
                    .with_heap_mut(|h| {
                        let mut key_bytes = vec![b'k'; 96];
                        key_bytes[0] = (i & 0xFF) as u8;
                        let key_bin = dreamvm_core_heap::binary::alloc_binary_raw(h, &key_bytes);
                        let _ = cat_tab.delete_key_in_heap(h, key_bin);
                    })
                    .unwrap();
            }
            drop(del_owner);
            assert_eq!(
                cold.live_count(),
                0,
                "CATree route pivots must retain 0 ColdRefs after row deletion"
            );
            cold.drain_finalizers();
            drop(cold);
            assert!(
                key_bin_arcs.iter().all(|a| Arc::strong_count(a) == 1)
                    && val_bin_arcs.iter().all(|a| Arc::strong_count(a) == 1),
                "CATree route pivots must retain 0 Arc<TrackedBinBox> handles after row deletion"
            );
            drop(key_bin_arcs);
            drop(val_bin_arcs);

            // Re-populate to force split chunks/route nodes, then call delete_all_objects_counted and verify full topology reset!
            let mut pop_owner = RegionOwner::with_capacity(8192, 1024);
            for i in 0..160_i64 {
                pop_owner
                    .with_heap_mut(|h| {
                        let mut key_bytes = vec![b'z'; 96];
                        key_bytes[0] = (i & 0xFF) as u8;
                        let key_bin = dreamvm_core_heap::binary::alloc_binary_raw(h, &key_bytes);
                        let row = h.alloc_tuple2(key_bin, RawWord::small(i));
                        cat_tab.insert_in_heap(h, row).unwrap();
                    })
                    .unwrap();
            }
            drop(pop_owner);
            assert!(Ets::live_bytes() > empty_catree_bytes);
            assert_eq!(cat_tab.delete_all_objects_counted(), 160);
            assert_eq!(
                Ets::live_bytes(),
                empty_catree_bytes,
                "delete_all_objects on CATree must drop all split chunks/route/retired nodes back to fresh single-base-node baseline"
            );
        }

        // 4. P2 #4: Multi-stripe insert / insert_new parity and concurrent atomicity.
        let m = vm
            .call(owner, "new", 2, |h, a| {
                let wc = h.alloc_tuple2(atom(a, "write_concurrency"), RawWord::atom(ATOM_TRUE));
                vec![
                    atom(a, "multi_ins"),
                    list(h, &[atom(a, "set"), atom(a, "public"), wc]),
                ]
            })
            .unwrap();
        let in_dup = vm
            .call(owner, "insert_new", 2, |h, a| {
                let r1 = h.alloc_tuple2(atom(a, "k"), RawWord::small(1));
                let r2 = h.alloc_tuple2(atom(a, "k"), RawWord::small(2));
                vec![m, list(h, &[r1, r2])]
            })
            .unwrap();
        let in_dup_lookup = vm
            .call(owner, "lookup", 2, |_, a| vec![m, atom(a, "k")])
            .unwrap();
        let in_conflict = vm
            .call(owner, "insert_new", 2, |h, a| {
                let r1 = h.alloc_tuple2(atom(a, "fresh_k"), RawWord::small(7));
                let r2 = h.alloc_tuple2(atom(a, "k"), RawWord::small(99));
                vec![m, list(h, &[r1, r2])]
            })
            .unwrap();
        let fresh_lookup = vm
            .call(owner, "lookup", 2, |_, a| vec![m, atom(a, "fresh_k")])
            .unwrap();
        let got_summary = vm
            .region
            .with_bif_ctx(|ctx| {
                ctx.heap
                    .alloc_tuple(&[in_dup, in_dup_lookup, in_conflict, fresh_lookup])
            })
            .unwrap()
            .0;
        assert_eq!(vm.decode(got_summary), otp_vals["in_dup"]);

        // Concurrent race test: `insert_new(m, [{101, i}, {202, i}])` racing against single-tuple `insert(m, {202, -i})`.
        //
        // A rejected batch must actually happen: the table is seeded with
        // `{202, 0}` and worker 1 skips its `{202, ...}` delete on the first
        // iteration, so the first `insert_new` is guaranteed to conflict and
        // the rollback assertion below is provably visited rather than
        // unreachable on a benign interleaving.
        vm.call(owner, "insert", 2, |h, _| {
            let row = h.alloc_tuple2(RawWord::small(202), RawWord::small(0));
            vec![m, row]
        })
        .unwrap();
        let m_tab = vm
            .region
            .with_bif_ctx(|ctx| vm.ets.resolve_table(&ctx.heap, m).unwrap())
            .unwrap()
            .0;
        let t1_tab = Arc::clone(&m_tab);
        let t2_tab = Arc::clone(&m_tab);
        let j1 =
            thread::spawn(move || {
                let mut reg = RegionOwner::with_capacity(4096, 512);
                let p = pid(10);
                for i in 1..=500_i64 {
                    reg.with_bif_ctx(|ctx| {
                    let _ = t1_tab.delete_key_in_heap(&ctx.heap, p, None, RawWord::small(101));
                    // Iteration 1 keeps the seeded `{202, 0}` row so the
                    // batch is rejected; later iterations race worker 2.
                    if i > 1 {
                        let _ = t1_tab.delete_key_in_heap(&ctx.heap, p, None, RawWord::small(202));
                    }
                    let a = ctx.heap.alloc_tuple2(RawWord::small(101), RawWord::small(i));
                    let b = ctx.heap.alloc_tuple2(RawWord::small(202), RawWord::small(i));
                    let tail = ctx.heap.alloc_cons(b, RawWord::nil());
                    let lst = ctx.heap.alloc_cons(a, tail);
                    let ok = t1_tab.insert_new_in_heap(&mut ctx.heap, p, None, lst).unwrap();
                    if i == 1 {
                        // The seeded row guarantees this batch conflicts; a
                        // buggy always-true insert_new must not skip the
                        // rollback check below.
                        assert!(
                            !ok,
                            "seeded first-iteration insert_new must be rejected"
                        );
                    }
                    if !ok {
                        assert!(
                            !t1_tab.inner().member_in_heap(&ctx.heap, RawWord::small(101)),
                            "failed multi-stripe insert_new must never leave partial first tuple"
                        );
                    }
                })
                .unwrap();
                }
            });
        let j2 = thread::spawn(move || {
            let mut reg = RegionOwner::with_capacity(4096, 512);
            let p = pid(11);
            for i in 1..=500_i64 {
                reg.with_bif_ctx(|ctx| {
                    let b = ctx
                        .heap
                        .alloc_tuple2(RawWord::small(202), RawWord::small(-i));
                    t2_tab.insert_in_heap(&mut ctx.heap, p, None, b).unwrap();
                })
                .unwrap();
            }
        });
        j1.join().unwrap();
        j2.join().unwrap();
        drop(m_tab);
        vm.call(owner, "delete", 1, |_, _| vec![m]).unwrap();
    }

    assert_eq!(Ets::live_bytes(), base_ets);
}

#[test]
fn s2b_compiled_match_spec_run_r_and_simd_prefilter_otp29_parity() {
    let otp = OtpInstallation::discover().expect("OTP installation");
    otp.require_canonical_beam().expect("canonical BEAM");
    let erl = otp.executable("erl").expect("erl");
    let erl_script = r#"
        T = ets:new(s2b_tab, [ordered_set, public]),
        [ets:insert(T, case I rem 3 of
            0 -> {I, short};
            _ -> case I rem 2 of
                0 -> {I, tag_ok, I * 10, I + 1};
                _ -> {I, tag_skip, I * 10, I + 1}
            end
        end) || I <- lists:seq(1, 25)],
        Spec = [{{'$1', tag_ok, '$2', '_'}, [{'>', '$2', 50}], [{{'$1', '$2'}}]}],
        Sel = ets:select(T, Spec),
        C = ets:match_spec_compile(Spec),
        RunR = ets:match_spec_run_r([777, not_a_tuple, {2, short}, {4, tag_ok, 40, 5}, {8, tag_ok, 80, 9}, {12, tag_ok, 120, 13}], C, []),
        io:format("~w|~w", [Sel, RunR]),
        halt(0).
    "#;
    let out = output_bounded(
        Command::new(erl)
            .args(["-noshell", "-eval", erl_script])
            .env("ERL_CRASH_DUMP", "/dev/null")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped()),
        OTP_LEG_WALL,
    );
    assert!(out.status.success());
    let stdout = String::from_utf8(out.stdout).unwrap();
    let (exp_sel, exp_run_r) = stdout.trim().split_once('|').unwrap();

    let _write_guard = TEST_MEM_RWLOCK
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    dreamvm_core_bif::registry::fallback_resource_table().drain_finalizers();
    let base_ets = Ets::live_bytes();
    {
        let mut vm = TestVm::new_unlocked();
        let owner = pid(42);
        let tab = vm
            .call(owner, "new", 2, |h, a| {
                let opts = list(h, &[atom(a, "ordered_set"), atom(a, "public")]);
                vec![atom(a, "s2b_tab"), opts]
            })
            .unwrap();

        // Populate mixed arities (2, 3, 4) and non-tuple terms in `match_spec_run_r/3` input list
        // to exercise both `[RawWord]::as_chunks::<4>()` tuple-prefix rejection and direct
        // `DetachedRow` `match_spec_run_r/3` evaluation against live OTP 29!
        for i in 1..=25_i64 {
            vm.call(owner, "insert", 2, |h, a| {
                let row = if i % 3 == 0 {
                    h.alloc_tuple2(RawWord::small(i), atom(a, "short"))
                } else if i % 2 == 0 {
                    h.alloc_tuple(&[
                        RawWord::small(i),
                        atom(a, "tag_ok"),
                        RawWord::small(i * 10),
                        RawWord::small(i + 1),
                    ])
                } else {
                    h.alloc_tuple(&[
                        RawWord::small(i),
                        atom(a, "tag_skip"),
                        RawWord::small(i * 10),
                        RawWord::small(i + 1),
                    ])
                };
                vec![tab, row]
            })
            .unwrap();
        }

        let compiled_ms = vm
            .call(owner, "match_spec_compile", 1, |h, a| {
                let v1 = atom(a, "$1");
                let v2 = atom(a, "$2");
                let wild = atom(a, "_");
                let head = h.alloc_tuple(&[v1, atom(a, "tag_ok"), v2, wild]);
                let guard = h.alloc_tuple(&[atom(a, ">"), v2, RawWord::small(50)]);
                let guards = list(h, &[guard]);
                let proj_inner = h.alloc_tuple2(v1, v2);
                let proj = h.alloc_tuple(&[proj_inner]);
                let body = list(h, &[proj]);
                let clause = h.alloc_tuple(&[head, guards, body]);
                vec![list(h, &[clause])]
            })
            .unwrap();

        let sel_out = vm
            .call(owner, "select", 2, |h, a| {
                let v1 = atom(a, "$1");
                let v2 = atom(a, "$2");
                let wild = atom(a, "_");
                let head = h.alloc_tuple(&[v1, atom(a, "tag_ok"), v2, wild]);
                let guard = h.alloc_tuple(&[atom(a, ">"), v2, RawWord::small(50)]);
                let proj_inner = h.alloc_tuple2(v1, v2);
                let proj = h.alloc_tuple(&[proj_inner]);
                let guards_l = list(h, &[guard]);
                let body_l = list(h, &[proj]);
                let clause = h.alloc_tuple(&[head, guards_l, body_l]);
                vec![tab, list(h, &[clause])]
            })
            .unwrap();

        let run_r_out = vm
            .call(owner, "match_spec_run_r", 3, |h, a| {
                let items = [
                    RawWord::small(777),
                    atom(a, "not_a_tuple"),
                    h.alloc_tuple2(RawWord::small(2), atom(a, "short")),
                    h.alloc_tuple(&[
                        RawWord::small(4),
                        atom(a, "tag_ok"),
                        RawWord::small(40),
                        RawWord::small(5),
                    ]),
                    h.alloc_tuple(&[
                        RawWord::small(8),
                        atom(a, "tag_ok"),
                        RawWord::small(80),
                        RawWord::small(9),
                    ]),
                    h.alloc_tuple(&[
                        RawWord::small(12),
                        atom(a, "tag_ok"),
                        RawWord::small(120),
                        RawWord::small(13),
                    ]),
                ];
                vec![list(h, &items), compiled_ms, RawWord::nil()]
            })
            .unwrap();

        assert_eq!(vm.decode(sel_out), exp_sel);
        assert_eq!(vm.decode(run_r_out), exp_run_r);

        vm.call(owner, "delete", 1, |_, _| vec![tab]).unwrap();
    }
    dreamvm_core_bif::registry::fallback_resource_table().drain_finalizers();
    assert_eq!(Ets::live_bytes(), base_ets);
}

fn call_compat_with_cause(
    entry: &CoreBifEntry,
    owner: &mut RegionOwner,
    stub_ets: &CoreHeapStubRegistry,
    atoms: &AtomTable,
    caller: RawWord,
    build_args: impl FnOnce(&mut HeapMut<'_>, &AtomTable) -> Vec<RawWord>,
) -> (Result<RawWord, BifErr>, Option<&'static str>) {
    dreamvm_core_bif::registry::clear_bif_call_meta();
    let (res, _) = owner
        .with_bif_ctx(|ctx| {
            let raw_args = build_args(&mut ctx.heap, atoms);
            let args: Vec<BifVal<'_>> = raw_args
                .into_iter()
                .map(|w| BifVal::from_raw_unchecked_call(BIF_RAW, w))
                .collect();
            let mut env = CoreBifEnv::with_defaults(ctx, caller, atoms, stub_ets);
            (entry.func)(&mut env, &args)
                .into_result()
                .map(|w| w.raw(BIF_RAW))
        })
        .expect("bif ctx");
    let cause = dreamvm_core_bif::registry::take_error_cause();
    (res, cause)
}

#[test]
fn restore_boot_snapshot_invalidates_retained_tables_and_fast_cache() {
    let _mem_guard = TEST_MEM_RWLOCK.read().unwrap();
    let atoms = Arc::new(AtomTable::with_bootstrap());
    let reg = Arc::new(CoreEtsRegistry::with_atoms(Arc::clone(&atoms)));
    let stub = CoreHeapStubRegistry::new();
    let _bind = bind_core_ets_registry(&stub, Arc::clone(&reg));
    let mut owner_region = RegionOwner::with_capacity(4096, 1024);
    let p1 = pid(1);

    let (old_arc, old_handle) = owner_region
        .with_heap_mut(|h| {
            reg.create_table(
                h,
                &atoms,
                p1,
                atoms.intern("old_named"),
                dreamvm_ets::CoreEtsCreateOptions {
                    named_table: true,
                    access: AccessMode::Public,
                    ..Default::default()
                },
                None,
            )
            .expect("create old_named")
        })
        .unwrap()
        .0;

    // Warm the thread-local fast table cache under `with_active_core_ets_registry` so
    // parallel tests bumping `BOUND_ETS_EPOCH` cannot mask a stale `alive_in_registry` flag.
    let compat_lookup = lookup_compat_bif("lookup", 2);
    with_active_core_ets_registry(&reg, || {
        let (res, cause) = call_compat_with_cause(
            compat_lookup,
            &mut owner_region,
            &stub,
            &atoms,
            p1,
            |_, _| vec![old_handle, RawWord::small(1)],
        );
        assert_eq!(res, Ok(RawWord::nil()));
        assert_eq!(cause, None);

        // Replace the directory via restore while still holding `old_arc` alive.
        reg.restore_boot_snapshot(1, Vec::new())
            .expect("empty restore succeeds");

        // Fast path must no longer resolve the retired `old_named` table.
        let (res_after, cause_after) = call_compat_with_cause(
            compat_lookup,
            &mut owner_region,
            &stub,
            &atoms,
            p1,
            |_, _| vec![old_handle, RawWord::small(1)],
        );
        assert_eq!(res_after, Err(BifErr::BadArg));
        assert_eq!(cause_after, Some("id"));
    });
    assert_eq!(reg.table_count(), 0);
    drop(old_arc);
}

#[test]
fn table_quota_reservation_releases_to_reserving_account_across_scopes() {
    use dreamvm_core_heap::quota::{IsolateMemoryQuota, IsolateQuotaAccount, with_isolate_quota};

    let _mem_guard = TEST_MEM_RWLOCK.read().unwrap();
    let atoms = Arc::new(AtomTable::with_bootstrap());
    let mut region = RegionOwner::with_capacity(4096, 1024);
    let p1 = pid(1);

    let acct_a = IsolateQuotaAccount::new(IsolateMemoryQuota {
        max_ets_tables: 2,
        ..IsolateMemoryQuota::default()
    });
    let acct_b = IsolateQuotaAccount::new(IsolateMemoryQuota {
        max_ets_tables: 2,
        ..IsolateMemoryQuota::default()
    });

    let reg = CoreEtsRegistry::with_atoms(Arc::clone(&atoms));
    let (h1, h2) = with_isolate_quota(Some(&acct_a), || {
        let (_, h1) = region
            .with_heap_mut(|h| {
                reg.create_table(h, &atoms, p1, atoms.intern("qa1"), Default::default(), None)
                    .unwrap()
            })
            .unwrap()
            .0;
        let (_, h2) = region
            .with_heap_mut(|h| {
                reg.create_table(h, &atoms, p1, atoms.intern("qa2"), Default::default(), None)
                    .unwrap()
            })
            .unwrap()
            .0;
        (h1, h2)
    });
    assert_eq!(acct_a.snapshot().ets_tables, 2);

    // Delete first table with NO active quota scope -> must still release `acct_a`.
    region
        .with_heap_mut(|h| reg.delete_table(h, p1, h1).unwrap())
        .unwrap();
    assert_eq!(acct_a.snapshot().ets_tables, 1);

    // Delete second table inside `acct_b` -> must release `acct_a`, leaving `acct_b` untouched.
    with_isolate_quota(Some(&acct_b), || {
        region
            .with_heap_mut(|h| reg.delete_table(h, p1, h2).unwrap())
            .unwrap();
    });
    assert_eq!(acct_a.snapshot().ets_tables, 0);
    assert_eq!(acct_b.snapshot().ets_tables, 0);

    // Restore under `acct_b` replaces a table created under `acct_a` and releases `acct_a`.
    with_isolate_quota(Some(&acct_a), || {
        region
            .with_heap_mut(|h| {
                reg.create_table(h, &atoms, p1, atoms.intern("qa3"), Default::default(), None)
                    .unwrap()
            })
            .unwrap();
    });
    assert_eq!(acct_a.snapshot().ets_tables, 1);
    let (next_id, snaps) = reg.export_boot_snapshot();
    with_isolate_quota(Some(&acct_b), || {
        reg.restore_boot_snapshot(next_id, snaps).unwrap();
    });
    assert_eq!(acct_a.snapshot().ets_tables, 0);
    assert_eq!(acct_b.snapshot().ets_tables, 1);

    // Dropping the registry releases remaining reservations automatically.
    drop(reg);
    assert_eq!(acct_b.snapshot().ets_tables, 0);
}

#[test]
fn create_table_quota_audit_runs_outside_lock_and_estimates_lock_stripes() {
    use dreamvm_core_heap::quota::{
        IsolateMemoryQuota, IsolateQuotaAccount, IsolateQuotaAuditEvent, IsolateQuotaKind,
        with_isolate_quota,
    };
    use dreamvm_ets::WriteConcurrency;

    let _mem_guard = TEST_MEM_RWLOCK.read().unwrap();
    let atoms = Arc::new(AtomTable::with_bootstrap());
    let reg = Arc::new(CoreEtsRegistry::with_atoms(Arc::clone(&atoms)));
    let mut region = RegionOwner::with_capacity(4096, 1024);
    let p1 = pid(1);

    let acct = IsolateQuotaAccount::new(IsolateMemoryQuota {
        max_ets_tables: 1,
        ..IsolateMemoryQuota::default()
    });
    let observed_count = Arc::new(std::sync::atomic::AtomicUsize::new(usize::MAX));
    let reg_hook = Arc::clone(&reg);
    let obs_hook = Arc::clone(&observed_count);
    acct.set_audit_hook(Some(Arc::new(move |ev| {
        if matches!(
            ev,
            IsolateQuotaAuditEvent::MemoryHardRefusal {
                kind: IsolateQuotaKind::EtsTables,
                ..
            }
        ) {
            // Would deadlock if `try_acquire_ets_table` ran under `reg.inner.write()`.
            obs_hook.store(reg_hook.table_count(), std::sync::atomic::Ordering::SeqCst);
        }
    })));

    let (tx, rx) = std::sync::mpsc::channel();
    let reg_worker = Arc::clone(&reg);
    let atoms_worker = Arc::clone(&atoms);
    let handle = thread::spawn(move || {
        let mut worker_region = RegionOwner::with_capacity(4096, 1024);
        with_isolate_quota(Some(&acct), || {
            worker_region
                .with_heap_mut(|h| {
                    reg_worker
                        .create_table(
                            h,
                            &atoms_worker,
                            p1,
                            atoms_worker.intern("t1"),
                            Default::default(),
                            None,
                        )
                        .expect("first table fits");
                    let err = reg_worker.create_table(
                        h,
                        &atoms_worker,
                        p1,
                        atoms_worker.intern("t2"),
                        Default::default(),
                        None,
                    );
                    assert!(matches!(
                        err,
                        Err(dreamvm_core_heap::region::HeapErr::SystemLimit)
                    ));
                })
                .unwrap();
        });
        let _ = tx.send(());
    });
    rx.recv_timeout(std::time::Duration::from_secs(5))
        .expect("create_table quota audit hook deadlocked on registry write lock");
    handle.join().expect("quota audit worker thread panicked");
    assert_eq!(observed_count.load(std::sync::atomic::Ordering::SeqCst), 1);

    // Explicit 32,768 lock stripes (~4 MiB) must be refused by a 64 KiB ETS byte cap.
    let byte_acct = IsolateQuotaAccount::new(IsolateMemoryQuota {
        max_ets_bytes: 64 * 1024,
        ..IsolateMemoryQuota::default()
    });
    let reg_bytes = CoreEtsRegistry::with_atoms(Arc::clone(&atoms));
    with_isolate_quota(Some(&byte_acct), || {
        region
            .with_heap_mut(|h| {
                let err = reg_bytes.create_table(
                    h,
                    &atoms,
                    p1,
                    atoms.intern("huge_locks"),
                    dreamvm_ets::CoreEtsCreateOptions {
                        access: AccessMode::Public,
                        write_concurrency: WriteConcurrency::ExplicitLocks(32_768),
                        ..Default::default()
                    },
                    None,
                );
                assert!(matches!(
                    err,
                    Err(dreamvm_core_heap::region::HeapErr::SystemLimit)
                ));
            })
            .unwrap();
    });
}

#[test]
fn restore_boot_snapshot_validates_inventory_limit_and_rolls_back_quota() {
    use dreamvm_core_heap::ets::ETS_TID_REF_FLAG;
    use dreamvm_core_heap::quota::{IsolateMemoryQuota, IsolateQuotaAccount, with_isolate_quota};
    use dreamvm_ets::registry::EtsTableSnapshot;

    let _mem_guard = TEST_MEM_RWLOCK.read().unwrap();
    let atoms = Arc::new(AtomTable::with_bootstrap());
    let reg = CoreEtsRegistry::with_atoms(Arc::clone(&atoms));
    let mut region = RegionOwner::with_capacity(4096, 1024);
    let p1 = pid(1);

    let (_, existing_handle) = region
        .with_heap_mut(|h| {
            reg.create_table(
                h,
                &atoms,
                p1,
                atoms.intern("keep_me"),
                dreamvm_ets::CoreEtsCreateOptions {
                    named_table: true,
                    ..Default::default()
                },
                None,
            )
            .unwrap()
        })
        .unwrap()
        .0;

    let make_snap = |id_num: u64, name: &str, named_table: bool| EtsTableSnapshot {
        id_num,
        tid_ref_id: ETS_TID_REF_FLAG | id_num,
        table_type: TableType::Set,
        named_table,
        name_atom: atoms.intern(name),
        owner_pid: p1,
        access: AccessMode::Public,
        initial_private: false,
        keypos_1based: 1,
        read_concurrency: false,
        write_concurrency: dreamvm_ets::WriteConcurrency::Off,
        compressed: false,
        decentralized_counters: false,
        heir: None,
        fixation: Default::default(),
        rows: Vec::new(),
    };

    // 1. Inconsistent `tid_ref_id`, duplicate `id_num`, duplicate named table, `next_id <= id_num`.
    let mut bad_ref = make_snap(1, "s1", false);
    bad_ref.tid_ref_id = ETS_TID_REF_FLAG | 99;
    assert!(reg.restore_boot_snapshot(2, vec![bad_ref]).is_err());
    assert!(
        reg.restore_boot_snapshot(3, vec![make_snap(1, "a", false), make_snap(1, "b", false)])
            .is_err()
    );
    assert!(
        reg.restore_boot_snapshot(
            3,
            vec![make_snap(1, "dup", true), make_snap(2, "dup", true)]
        )
        .is_err()
    );
    assert!(
        reg.restore_boot_snapshot(2, vec![make_snap(2, "a", false)])
            .is_err()
    );

    // 2. Destination `max_tables` ceiling.
    reg.set_max_tables(1);
    assert!(matches!(
        reg.restore_boot_snapshot(3, vec![make_snap(1, "a", false), make_snap(2, "b", false)]),
        Err(dreamvm_core_heap::region::HeapErr::SystemLimit)
    ));
    reg.set_max_tables(u32::MAX);

    // 3. Isolate quota refusal mid-snapshot must leave existing directory intact and leak 0 slots.
    let acct = IsolateQuotaAccount::new(IsolateMemoryQuota {
        max_ets_tables: 1,
        ..IsolateMemoryQuota::default()
    });
    with_isolate_quota(Some(&acct), || {
        let err =
            reg.restore_boot_snapshot(3, vec![make_snap(1, "a", true), make_snap(2, "b", true)]);
        assert!(matches!(
            err,
            Err(dreamvm_core_heap::region::HeapErr::SystemLimit)
        ));
    });
    assert_eq!(acct.snapshot().ets_tables, 0);
    assert_eq!(reg.table_count(), 1);
    let still_live = region
        .with_heap_mut(|h| reg.resolve_table(h, existing_handle).is_some())
        .unwrap()
        .0;
    assert!(still_live);
}

#[test]
fn default_registry_exceeds_8192_tables_and_batched_shutdown_preserves_order() {
    let _mem_guard = TEST_MEM_RWLOCK.read().unwrap();
    let atoms = Arc::new(AtomTable::with_bootstrap());
    let reg = CoreEtsRegistry::with_atoms(Arc::clone(&atoms));
    let mut region = RegionOwner::with_capacity(65536, 4096);
    let p_keep = pid(1);
    let p_drop = pid(2);

    assert_eq!(reg.max_tables(), u32::MAX);

    // Explicit `set_max_tables` below 8,192 is honored directly.
    let capped = CoreEtsRegistry::with_atoms(Arc::clone(&atoms));
    capped.set_max_tables(2);
    assert_eq!(capped.max_tables(), 2);
    region
        .with_heap_mut(|h| {
            capped
                .create_table(
                    h,
                    &atoms,
                    p_keep,
                    atoms.intern("c1"),
                    Default::default(),
                    None,
                )
                .unwrap();
            capped
                .create_table(
                    h,
                    &atoms,
                    p_keep,
                    atoms.intern("c2"),
                    Default::default(),
                    None,
                )
                .unwrap();
            assert!(matches!(
                capped.create_table(
                    h,
                    &atoms,
                    p_keep,
                    atoms.intern("c3"),
                    Default::default(),
                    None
                ),
                Err(dreamvm_core_heap::region::HeapErr::SystemLimit)
            ));
        })
        .unwrap();

    // Default registry allows > 8,192 tables (matching OTP 29 where +e is a sizing hint).
    let (k1, k2) = region
        .with_heap_mut(|h| {
            let (t_first, _) = reg
                .create_table(
                    h,
                    &atoms,
                    p_keep,
                    atoms.intern("k1"),
                    Default::default(),
                    None,
                )
                .unwrap();
            let tmp_name = atoms.intern("tmp_tab");
            for _ in 0..8_200 {
                reg.create_table(h, &atoms, p_drop, tmp_name, Default::default(), None)
                    .expect("default registry must allow > 8192 tables");
            }
            let (t_last, _) = reg
                .create_table(
                    h,
                    &atoms,
                    p_keep,
                    atoms.intern("k2"),
                    Default::default(),
                    None,
                )
                .unwrap();
            (t_first.id(), t_last.id())
        })
        .unwrap()
        .0;
    assert_eq!(reg.table_count(), 8_202);
    let removed = reg.shutdown_owner_without_heir(p_drop);
    assert_eq!(removed, 8_200);
    let remaining: Vec<_> = reg.tables().into_iter().map(|t| t.id()).collect();
    assert_eq!(remaining, vec![k1, k2]);
}

#[test]
fn give_away_reverts_when_recipient_dies_concurrently_without_settlement() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let _mem_guard = TEST_MEM_RWLOCK.read().unwrap();
    let atoms = Arc::new(AtomTable::with_bootstrap());
    let reg = CoreEtsRegistry::with_atoms(Arc::clone(&atoms));
    let mut region = RegionOwner::with_capacity(4096, 1024);
    let p1 = pid(1);
    let p2 = pid(2);

    let (table, handle) = region
        .with_heap_mut(|h| {
            reg.create_table(
                h,
                &atoms,
                p1,
                atoms.intern("ga_race"),
                Default::default(),
                None,
            )
            .unwrap()
        })
        .unwrap()
        .0;

    // Alive for the two pre-commit probes, dead on the post-commit verification probe.
    let probes = AtomicUsize::new(0);
    let is_alive = |p: RawWord| -> bool {
        if p == p2 {
            probes.fetch_add(1, Ordering::SeqCst) < 2
        } else {
            true
        }
    };
    let res = region
        .with_heap_mut(|h| {
            reg.give_away_in_heap(h, p1, handle, p2, atom(&atoms, "gift"), Some(&is_alive))
        })
        .unwrap()
        .0;
    assert!(matches!(
        res,
        Err(dreamvm_core_heap::region::HeapErr::BadArg)
    ));
    assert_eq!(table.owner_pid(), p1);
}

#[test]
fn handle_owner_exit_probes_concurrently_changed_heir() {
    let _mem_guard = TEST_MEM_RWLOCK.read().unwrap();
    let atoms = Arc::new(AtomTable::with_bootstrap());
    let reg = CoreEtsRegistry::with_atoms(Arc::clone(&atoms));
    let mut region = RegionOwner::with_capacity(4096, 1024);
    let p_owner = pid(1);
    let p_heir_1 = pid(2);
    let p_heir_2 = pid(3);

    let (t1, t2, h2) = region
        .with_heap_mut(|h| {
            let (t1, _) = reg
                .create_table(
                    h,
                    &atoms,
                    p_owner,
                    atoms.intern("he1"),
                    dreamvm_ets::CoreEtsCreateOptions {
                        silent_heir: Some(p_heir_1),
                        ..Default::default()
                    },
                    None,
                )
                .unwrap();
            let (t2, h2) = reg
                .create_table(
                    h,
                    &atoms,
                    p_owner,
                    atoms.intern("he2"),
                    Default::default(),
                    None,
                )
                .unwrap();
            (t1, t2, h2)
        })
        .unwrap()
        .0;

    let mut mutated = false;
    let batch = reg.handle_owner_exit(p_owner, |hp| {
        if hp == p_heir_1 && !mutated {
            mutated = true;
            // Simulate concurrent `setopts` installing a previously unprobed heir on `t2`.
            region
                .with_heap_mut(|h| {
                    let opt = h.alloc_tuple2(atom(&atoms, "heir"), p_heir_2);
                    reg.setopts_in_heap(h, &atoms, p_owner, h2, opt, None)
                        .expect("setopts during probe");
                })
                .unwrap();
        }
        hp == p_heir_1 || hp == p_heir_2
    });
    assert!(batch.destroyed_tables.is_empty());
    assert_eq!(t1.owner_pid(), p_heir_1);
    assert_eq!(t2.owner_pid(), p_heir_2);
}

#[test]
fn compat_error_causes_match_otp29_and_fast_path_does_not_retry() {
    use dreamvm_core_heap::quota::{
        IsolateMemoryQuota, IsolateQuotaAccount, IsolateQuotaAuditEvent, with_isolate_quota,
    };
    use std::sync::atomic::{AtomicUsize, Ordering};

    let _mem_guard = TEST_MEM_RWLOCK.read().unwrap();
    let atoms = Arc::new(AtomTable::with_bootstrap());
    let reg = Arc::new(CoreEtsRegistry::with_atoms(Arc::clone(&atoms)));
    let stub = CoreHeapStubRegistry::new();
    let _bind = bind_core_ets_registry(&stub, Arc::clone(&reg));
    let mut region = RegionOwner::with_capacity(8192, 2048);
    let p_owner = pid(1);
    let p_other = pid(2);
    let p_dead = pid(3);

    reg.set_host_hooks(dreamvm_ets::CoreEtsHostHooks {
        is_alive: Some(Arc::new(move |p| p != p_dead)),
        ..Default::default()
    });

    let c_new = lookup_compat_bif("new", 2);
    let c_insert = lookup_compat_bif("insert", 2);
    let c_le3 = lookup_compat_bif("lookup_element", 3);
    let c_uc3 = lookup_compat_bif("update_counter", 3);
    let c_uc4 = lookup_compat_bif("update_counter", 4);
    let c_ue3 = lookup_compat_bif("update_element", 3);
    let c_ue4 = lookup_compat_bif("update_element", 4);
    let c_ga = lookup_compat_bif("give_away", 3);
    let c_so = lookup_compat_bif("setopts", 2);
    let c_sd = lookup_compat_bif("select_delete", 2);

    // 1. `new/2`: duplicate name with valid options -> `already_exists`; invalid option -> `None`.
    let (res, cause) =
        call_compat_with_cause(c_new, &mut region, &stub, &atoms, p_owner, |h, a| {
            vec![
                atom(a, "dup_tab"),
                list(h, &[atom(a, "named_table"), atom(a, "public")]),
            ]
        });
    let t_pub = res.expect("create dup_tab");
    assert_eq!(cause, None);

    let (res, cause) =
        call_compat_with_cause(c_new, &mut region, &stub, &atoms, p_owner, |h, a| {
            vec![atom(a, "dup_tab"), list(h, &[atom(a, "named_table")])]
        });
    assert_eq!(res, Err(BifErr::BadArg));
    assert_eq!(cause, Some("already_exists"));

    let (res, cause) =
        call_compat_with_cause(c_new, &mut region, &stub, &atoms, p_owner, |h, a| {
            vec![
                atom(a, "dup_tab"),
                list(h, &[atom(a, "named_table"), atom(a, "bogus_opt")]),
            ]
        });
    assert_eq!(res, Err(BifErr::BadArg));
    assert_eq!(cause, None);

    // 2. Fast `insert/2`: quota refusal must fire audit ONCE (no retry via slow path).
    let (res, _) = call_compat_with_cause(c_insert, &mut region, &stub, &atoms, p_owner, |h, a| {
        vec![t_pub, h.alloc_tuple2(atom(a, "k1"), RawWord::small(10))]
    });
    assert_eq!(res, Ok(RawWord::atom(ATOM_TRUE)));

    let acct = IsolateQuotaAccount::new(IsolateMemoryQuota {
        max_ets_bytes: 1,
        ..IsolateMemoryQuota::default()
    });
    let refusals = Arc::new(AtomicUsize::new(0));
    let ref_hook = Arc::clone(&refusals);
    acct.set_audit_hook(Some(Arc::new(move |ev| {
        if matches!(ev, IsolateQuotaAuditEvent::MemoryHardRefusal { .. }) {
            ref_hook.fetch_add(1, Ordering::SeqCst);
        }
    })));
    with_isolate_quota(Some(&acct), || {
        let (res, cause) =
            call_compat_with_cause(c_insert, &mut region, &stub, &atoms, p_owner, |h, a| {
                vec![t_pub, h.alloc_tuple2(atom(a, "k_q"), RawWord::small(1))]
            });
        assert_eq!(res, Err(BifErr::SystemLimit));
        assert_eq!(cause, None);
    });
    assert_eq!(refusals.load(Ordering::SeqCst), 1);

    // 3. `lookup_element/3`: invalid pos on missing key -> `None`; bad table + bad pos -> `id`;
    //    missing key with valid pos -> `badkey`; OOB on present key -> `None`.
    let (res, cause) =
        call_compat_with_cause(c_le3, &mut region, &stub, &atoms, p_owner, |_, a| {
            vec![t_pub, atom(a, "missing"), RawWord::small(0)]
        });
    assert_eq!(res, Err(BifErr::BadArg));
    assert_eq!(cause, None);

    let (res, cause) =
        call_compat_with_cause(c_le3, &mut region, &stub, &atoms, p_owner, |_, a| {
            vec![
                atom(a, "no_such_tab"),
                atom(a, "missing"),
                RawWord::small(0),
            ]
        });
    assert_eq!(res, Err(BifErr::BadArg));
    assert_eq!(cause, Some("id"));

    let (res, cause) =
        call_compat_with_cause(c_le3, &mut region, &stub, &atoms, p_owner, |_, a| {
            vec![t_pub, atom(a, "missing"), RawWord::small(2)]
        });
    assert_eq!(res, Err(BifErr::BadArg));
    assert_eq!(cause, Some("badkey"));

    let (res, cause) =
        call_compat_with_cause(c_le3, &mut region, &stub, &atoms, p_owner, |_, a| {
            vec![t_pub, atom(a, "k1"), RawWord::small(5)]
        });
    assert_eq!(res, Err(BifErr::BadArg));
    assert_eq!(cause, None);

    // 4. `give_away/3`: table/access -> recipient is_pid/alive -> `not_owner` -> `owner`.
    let (res, cause) = call_compat_with_cause(c_ga, &mut region, &stub, &atoms, p_other, |_, a| {
        vec![t_pub, atom(a, "not_pid"), atom(a, "g")]
    });
    assert_eq!(res, Err(BifErr::BadArg));
    assert_eq!(cause, None);

    let (res, cause) = call_compat_with_cause(c_ga, &mut region, &stub, &atoms, p_other, |_, a| {
        vec![t_pub, p_dead, atom(a, "g")]
    });
    assert_eq!(res, Err(BifErr::BadArg));
    assert_eq!(cause, None);

    let (res, cause) = call_compat_with_cause(c_ga, &mut region, &stub, &atoms, p_other, |_, a| {
        vec![t_pub, p_owner, atom(a, "g")]
    });
    assert_eq!(res, Err(BifErr::BadArg));
    assert_eq!(cause, Some("not_owner"));

    let (res, cause) = call_compat_with_cause(c_ga, &mut region, &stub, &atoms, p_owner, |_, a| {
        vec![t_pub, p_owner, atom(a, "g")]
    });
    assert_eq!(res, Err(BifErr::BadArg));
    assert_eq!(cause, Some("owner"));

    // Protected table: non-owner gets `access` before recipient check, and `select_delete(T, [])` fails.
    let (t_prot, _) = call_compat_with_cause(c_new, &mut region, &stub, &atoms, p_owner, |h, a| {
        vec![atom(a, "prot_tab"), list(h, &[atom(a, "protected")])]
    });
    let t_prot = t_prot.expect("create prot_tab");

    let (res, cause) = call_compat_with_cause(c_ga, &mut region, &stub, &atoms, p_other, |_, a| {
        vec![t_prot, atom(a, "not_pid"), atom(a, "g")]
    });
    assert_eq!(res, Err(BifErr::BadArg));
    assert_eq!(cause, Some("access"));

    let (res, cause) = call_compat_with_cause(c_sd, &mut region, &stub, &atoms, p_other, |_, _| {
        vec![t_prot, RawWord::nil()]
    });
    assert_eq!(res, Err(BifErr::BadArg));
    assert_eq!(cause, Some("access"));

    // 5. `update_counter/3`: arithmetic operands validated before `keypos`/`position`; missing -> `badkey`.
    let (res, cause) =
        call_compat_with_cause(c_uc3, &mut region, &stub, &atoms, p_owner, |h, a| {
            vec![
                t_pub,
                atom(a, "k1"),
                h.alloc_tuple2(RawWord::small(1), atom(a, "not_int")),
            ]
        });
    assert_eq!(res, Err(BifErr::BadArg));
    assert_eq!(cause, None);

    let (res, cause) =
        call_compat_with_cause(c_uc3, &mut region, &stub, &atoms, p_owner, |h, a| {
            vec![
                t_pub,
                atom(a, "k1"),
                h.alloc_tuple(&[
                    RawWord::small(1),
                    RawWord::small(1),
                    atom(a, "not_int"),
                    RawWord::small(0),
                ]),
            ]
        });
    assert_eq!(res, Err(BifErr::BadArg));
    assert_eq!(cause, None);

    let (res, cause) =
        call_compat_with_cause(c_uc3, &mut region, &stub, &atoms, p_owner, |h, a| {
            vec![
                t_pub,
                atom(a, "k1"),
                h.alloc_tuple2(RawWord::small(1), RawWord::small(1)),
            ]
        });
    assert_eq!(res, Err(BifErr::BadArg));
    assert_eq!(cause, Some("keypos"));

    let (res, cause) =
        call_compat_with_cause(c_uc3, &mut region, &stub, &atoms, p_owner, |h, a| {
            vec![
                t_pub,
                atom(a, "k1"),
                h.alloc_tuple2(RawWord::small(5), RawWord::small(1)),
            ]
        });
    assert_eq!(res, Err(BifErr::BadArg));
    assert_eq!(cause, Some("position"));

    let (res, cause) =
        call_compat_with_cause(c_uc3, &mut region, &stub, &atoms, p_owner, |h, a| {
            vec![
                t_pub,
                atom(a, "missing"),
                h.alloc_tuple2(RawWord::small(2), RawWord::small(1)),
            ]
        });
    assert_eq!(res, Err(BifErr::BadArg));
    assert_eq!(cause, Some("badkey"));

    // BigInt single-arg increment on 1-tuple -> `position`.
    let _ = call_compat_with_cause(c_insert, &mut region, &stub, &atoms, p_owner, |h, a| {
        vec![t_pub, h.alloc_tuple(&[atom(a, "k_short")])]
    });
    let (res, cause) =
        call_compat_with_cause(c_uc3, &mut region, &stub, &atoms, p_owner, |h, a| {
            vec![t_pub, atom(a, "k_short"), from_i128(h, 1_i128 << 80)]
        });
    assert_eq!(res, Err(BifErr::BadArg));
    assert_eq!(cause, Some("position"));

    // 6. `setopts/2`: non-owner on `public` table emits `cause == None`, on `protected` emits `"access"`.
    let (res, cause) = call_compat_with_cause(c_so, &mut region, &stub, &atoms, p_other, |h, a| {
        vec![t_pub, h.alloc_tuple2(atom(a, "heir"), atom(a, "none"))]
    });
    assert_eq!(res, Err(BifErr::BadArg));
    assert_eq!(cause, None);

    let (res, cause) = call_compat_with_cause(c_so, &mut region, &stub, &atoms, p_other, |h, a| {
        vec![t_prot, h.alloc_tuple2(atom(a, "heir"), atom(a, "none"))]
    });
    assert_eq!(res, Err(BifErr::BadArg));
    assert_eq!(cause, Some("access"));

    // 7. `bag` + bad default validates default BEFORE table type (matching OTP 29.1.2).
    let (t_bag, _) = call_compat_with_cause(c_new, &mut region, &stub, &atoms, p_owner, |h, a| {
        vec![atom(a, "bag_err"), list(h, &[atom(a, "bag")])]
    });
    let t_bag = t_bag.expect("create bag_err");

    let (res, cause) =
        call_compat_with_cause(c_uc4, &mut region, &stub, &atoms, p_owner, |_, a| {
            vec![t_bag, atom(a, "k"), RawWord::small(1), atom(a, "not_tuple")]
        });
    assert_eq!(res, Err(BifErr::BadArg));
    assert_eq!(cause, Some("default"));

    let (res, cause) =
        call_compat_with_cause(c_ue4, &mut region, &stub, &atoms, p_owner, |h, a| {
            vec![
                t_bag,
                atom(a, "k"),
                h.alloc_tuple2(RawWord::small(2), RawWord::small(1)),
                atom(a, "not_tuple"),
            ]
        });
    assert_eq!(res, Err(BifErr::BadArg));
    assert_eq!(cause, Some("default"));

    let (res, cause) =
        call_compat_with_cause(c_uc4, &mut region, &stub, &atoms, p_owner, |h, a| {
            vec![
                t_bag,
                atom(a, "k"),
                RawWord::small(1),
                h.alloc_tuple2(atom(a, "k"), RawWord::small(0)),
            ]
        });
    assert_eq!(res, Err(BifErr::BadArg));
    assert_eq!(cause, Some("table_type"));

    let (res, cause) =
        call_compat_with_cause(c_ue4, &mut region, &stub, &atoms, p_owner, |h, a| {
            vec![
                t_bag,
                atom(a, "k"),
                h.alloc_tuple2(RawWord::small(2), RawWord::small(1)),
                h.alloc_tuple2(atom(a, "k"), RawWord::small(0)),
            ]
        });
    assert_eq!(res, Err(BifErr::BadArg));
    assert_eq!(cause, None);

    // 8. Left-to-right cell-by-cell error_info ordering for `update_counter` & `update_element`.
    let _ = call_compat_with_cause(c_insert, &mut region, &stub, &atoms, p_owner, |h, a| {
        vec![
            t_pub,
            h.alloc_tuple(&[atom(a, "k_lr"), atom(a, "not_int"), RawWord::small(10)]),
        ]
    });

    // `[{2,1},{5,1}]` on `{k_lr, not_int, 10}` fails on cell 1 (non-int target -> `None`).
    let (res, cause) =
        call_compat_with_cause(c_uc3, &mut region, &stub, &atoms, p_owner, |h, a| {
            let op1 = h.alloc_tuple2(RawWord::small(2), RawWord::small(1));
            let op2 = h.alloc_tuple2(RawWord::small(5), RawWord::small(1));
            vec![t_pub, atom(a, "k_lr"), list(h, &[op1, op2])]
        });
    assert_eq!(res, Err(BifErr::BadArg));
    assert_eq!(cause, None);

    // `[{5,1},{2,not_int}]` fails on cell 1 (`5 > arity` -> `"position"`) before cell 2.
    let (res, cause) =
        call_compat_with_cause(c_uc3, &mut region, &stub, &atoms, p_owner, |h, a| {
            let op1 = h.alloc_tuple2(RawWord::small(5), RawWord::small(1));
            let op2 = h.alloc_tuple2(RawWord::small(2), atom(a, "not_int"));
            vec![t_pub, atom(a, "k_lr"), list(h, &[op1, op2])]
        });
    assert_eq!(res, Err(BifErr::BadArg));
    assert_eq!(cause, Some("position"));

    // `[{5,1}|bad_tail]` fails on cell 1 (`"position"`) before inspecting improper tail.
    let (res, cause) =
        call_compat_with_cause(c_uc3, &mut region, &stub, &atoms, p_owner, |h, a| {
            let op1 = h.alloc_tuple2(RawWord::small(5), RawWord::small(1));
            let improper = h.alloc_cons(op1, atom(a, "bad_tail"));
            vec![t_pub, atom(a, "k_lr"), improper]
        });
    assert_eq!(res, Err(BifErr::BadArg));
    assert_eq!(cause, Some("position"));

    // `update_element/3`: `[{5,a},bad]` and `[{5,a}|bad_tail]` fail on cell 1 (`"position"`).
    let (res, cause) =
        call_compat_with_cause(c_ue3, &mut region, &stub, &atoms, p_owner, |h, a| {
            let op1 = h.alloc_tuple2(RawWord::small(5), atom(a, "a"));
            vec![t_pub, atom(a, "k_lr"), list(h, &[op1, atom(a, "bad")])]
        });
    assert_eq!(res, Err(BifErr::BadArg));
    assert_eq!(cause, Some("position"));

    let (res, cause) =
        call_compat_with_cause(c_ue3, &mut region, &stub, &atoms, p_owner, |h, a| {
            let op1 = h.alloc_tuple2(RawWord::small(5), atom(a, "a"));
            let improper = h.alloc_cons(op1, atom(a, "bad_tail"));
            vec![t_pub, atom(a, "k_lr"), improper]
        });
    assert_eq!(res, Err(BifErr::BadArg));
    assert_eq!(cause, Some("position"));
}

#[test]
fn empty_tuple_select_continuation_is_refused_before_table_lookup() {
    use dreamvm_core_heap::cold_resources::SharedColdResourceTable;
    use dreamvm_core_heap::region::HeapErr;

    let atoms = Arc::new(AtomTable::with_bootstrap());
    let reg = Arc::new(CoreEtsRegistry::with_atoms(Arc::clone(&atoms)));
    let cold = SharedColdResourceTable::new();
    let mut region = RegionOwner::with_capacity(1024, 256);
    let caller = pid(1);

    // A pointer-form `{}` immediately followed by a cons cell in the same
    // young space: the continuation decoder must bound its field slice by the
    // arity, so the adjacent cell is never mistaken for the table identifier.
    let cont = region.try_alloc_tuple(&[]).expect("empty tuple on young");
    let (_, overflow) = region
        .with_heap_mut(|h| h.alloc_cons(atom(&atoms, "not_a_table"), RawWord::nil()))
        .expect("heap mut");
    assert!(overflow.is_none());

    let (res, overflow) = region
        .with_heap_mut(|h| reg.select_continue_in_heap(h, &atoms, &cold, caller, cont))
        .expect("heap mut");
    assert!(overflow.is_none());
    assert_eq!(res, Err(HeapErr::BadArg));
    assert_eq!(
        dreamvm_core_bif::registry::take_error_cause(),
        None,
        "a malformed shape must be refused before the table lookup attaches a cause"
    );
}

#[test]
fn select_replace_rejects_multi_expr_body_and_keyless_head_projection() {
    let mut vm = TestVm::new();
    let owner = pid(1);

    let tab = vm
        .call(owner, "new", 2, |h, a| {
            vec![
                atom(a, "sr_valid"),
                list(h, &[atom(a, "set"), atom(a, "public")]),
            ]
        })
        .unwrap();
    vm.call(owner, "insert", 2, |h, a| {
        vec![tab, h.alloc_tuple2(atom(a, "k1"), RawWord::small(10))]
    })
    .unwrap();

    // 1. Multi-expression body must be rejected even if the last expression preserves the key.
    let multi_body = vm.call(owner, "select_replace", 2, |h, a| {
        let head = h.alloc_tuple2(atom(a, "k1"), atom(a, "$1"));
        let repl_inner = h.alloc_tuple2(atom(a, "k1"), atom(a, "$1"));
        let repl = h.alloc_tuple(&[repl_inner]);
        let body = list(h, &[RawWord::small(1), repl]);
        let clause = h.alloc_tuple(&[head, RawWord::nil(), body]);
        vec![tab, list(h, &[clause])]
    });
    assert_eq!(multi_body, Err(BifErr::BadArg));

    // 2. `{element, KeyPos, '$_'}` without a key-bearing head tuple (`'_'` or `'$1'`) must fail.
    for head_name in ["_", "$1"] {
        let res = vm.call(owner, "select_replace", 2, |h, a| {
            let proj = h.alloc_tuple(&[atom(a, "element"), RawWord::small(1), atom(a, "$_")]);
            let repl_inner = h.alloc_tuple2(proj, RawWord::small(99));
            let repl = h.alloc_tuple(&[repl_inner]);
            let body = list(h, &[repl]);
            let clause = h.alloc_tuple(&[atom(a, head_name), RawWord::nil(), body]);
            vec![tab, list(h, &[clause])]
        });
        assert_eq!(
            res,
            Err(BifErr::BadArg),
            "head {head_name} must be rejected"
        );
    }

    // 3. Key-bearing head tuple with `{element, 1, '$_'}` and whole-row `'$_'` with wildcard head still succeed.
    let ok_proj = vm
        .call(owner, "select_replace", 2, |h, a| {
            let head = h.alloc_tuple2(atom(a, "k1"), atom(a, "_"));
            let proj = h.alloc_tuple(&[atom(a, "element"), RawWord::small(1), atom(a, "$_")]);
            let repl_inner = h.alloc_tuple2(proj, RawWord::small(99));
            let repl = h.alloc_tuple(&[repl_inner]);
            let body = list(h, &[repl]);
            let clause = h.alloc_tuple(&[head, RawWord::nil(), body]);
            vec![tab, list(h, &[clause])]
        })
        .unwrap();
    assert_eq!(ok_proj, RawWord::small(1));

    let ok_whole = vm
        .call(owner, "select_replace", 2, |h, a| {
            let body = list(h, &[atom(a, "$_")]);
            let clause = h.alloc_tuple(&[atom(a, "_"), RawWord::nil(), body]);
            vec![tab, list(h, &[clause])]
        })
        .unwrap();
    assert_eq!(ok_whole, RawWord::small(1));
}

#[test]
fn standalone_match_spec_supports_zero_arg_ops_and_whole_row_in_maps() {
    let mut vm = TestVm::new();
    let owner = pid(1);

    // 1. Zero-argument operator `{node}` must compile and evaluate via `match_spec_run_r/3`.
    let ms_node = vm
        .call(owner, "match_spec_compile", 1, |h, a| {
            let node_call = h.alloc_tuple(&[atom(a, "node")]);
            let body = list(h, &[node_call]);
            let clause = h.alloc_tuple(&[atom(a, "_"), RawWord::nil(), body]);
            vec![list(h, &[clause])]
        })
        .expect("{node} must compile");
    let node_out = vm
        .call(owner, "match_spec_run_r", 3, |h, _| {
            vec![list(h, &[RawWord::small(1)]), ms_node, RawWord::nil()]
        })
        .unwrap();
    assert_eq!(vm.decode(node_out), "[nonode@nohost]");

    // 2. `'$_'` inside map keys and values must refer to the original item, not `{Item}`,
    //    while `{const, #{k => '$_'}}` stays literal.
    let ms_map = vm
        .call(owner, "match_spec_compile", 1, |h, a| {
            let map_val = dreamvm_core_heap::flatmap::alloc_flatmap_pairs_with_atoms_raw(
                h,
                Some(a),
                &[(atom(a, "k"), atom(a, "$_"))],
            )
            .unwrap();
            let map_key = dreamvm_core_heap::flatmap::alloc_flatmap_pairs_with_atoms_raw(
                h,
                Some(a),
                &[(atom(a, "$_"), atom(a, "ok"))],
            )
            .unwrap();
            let lit_map = dreamvm_core_heap::flatmap::alloc_flatmap_pairs_with_atoms_raw(
                h,
                Some(a),
                &[(atom(a, "c"), atom(a, "$_"))],
            )
            .unwrap();
            let const_map = h.alloc_tuple2(atom(a, "const"), lit_map);
            let res_inner = h.alloc_tuple(&[map_val, map_key, const_map]);
            let res_expr = h.alloc_tuple(&[res_inner]);
            let body = list(h, &[res_expr]);
            let clause = h.alloc_tuple(&[atom(a, "_"), RawWord::nil(), body]);
            vec![list(h, &[clause])]
        })
        .expect("map match spec must compile");

    let map_out = vm
        .call(owner, "match_spec_run_r", 3, |h, _| {
            vec![list(h, &[RawWord::small(42)]), ms_map, RawWord::nil()]
        })
        .unwrap();
    let elems_ok = vm
        .region
        .with_heap_mut(|h| {
            let items = collect_list(h, map_out);
            assert_eq!(items.len(), 1);
            let tup = tuple_elems(h, items[0]);
            assert_eq!(tup.len(), 3);
            let p_val = dreamvm_core_heap::etf_wire::collect_map_pairs_iter(h, tup[0]).unwrap();
            let p_key = dreamvm_core_heap::etf_wire::collect_map_pairs_iter(h, tup[1]).unwrap();
            let p_const = dreamvm_core_heap::etf_wire::collect_map_pairs_iter(h, tup[2]).unwrap();
            assert_eq!(p_val, vec![(atom(&vm.atoms, "k"), RawWord::small(42))]);
            assert_eq!(p_key, vec![(RawWord::small(42), atom(&vm.atoms, "ok"))]);
            assert_eq!(p_const, vec![(atom(&vm.atoms, "c"), atom(&vm.atoms, "$_"))]);
            true
        })
        .unwrap()
        .0;
    assert!(elems_ok);
}

#[test]
fn dropping_older_binding_guard_preserves_replacement_binding() {
    let _mem_guard = TEST_MEM_RWLOCK.read().unwrap();
    let atoms = Arc::new(AtomTable::with_bootstrap());
    let stub = CoreHeapStubRegistry::new();
    let reg1 = Arc::new(CoreEtsRegistry::with_atoms(Arc::clone(&atoms)));
    let reg2 = Arc::new(CoreEtsRegistry::with_atoms(Arc::clone(&atoms)));
    let mut region = RegionOwner::with_capacity(4096, 1024);
    let p1 = pid(1);

    region
        .with_heap_mut(|h| {
            reg2.create_table(
                h,
                &atoms,
                p1,
                atoms.intern("from_reg2"),
                dreamvm_ets::CoreEtsCreateOptions {
                    named_table: true,
                    ..Default::default()
                },
                None,
            )
            .unwrap();
        })
        .unwrap();

    let guard1 = bind_core_ets_registry(&stub, Arc::clone(&reg1));
    let guard2 = bind_core_ets_registry(&stub, Arc::clone(&reg2));

    // Dropping the older guard must NOT disturb `guard2`'s active binding.
    drop(guard1);

    let compat_whereis = lookup_compat_bif("whereis", 1);
    let (res, cause) =
        call_compat_with_cause(compat_whereis, &mut region, &stub, &atoms, p1, |_, a| {
            vec![atom(a, "from_reg2")]
        });
    assert_eq!(cause, None);
    let w = res.expect("whereis must succeed");
    assert_ne!(w, RawWord::atom(ATOM_UNDEFINED));
    drop(guard2);
}

#[test]
fn safe_fixtable_uses_vm_monotonic_clock_domain() {
    let mut vm = TestVm::new();
    let owner = pid(1);

    let tab = vm
        .call(owner, "new", 2, |h, a| {
            vec![
                atom(a, "fix_clk"),
                list(h, &[atom(a, "set"), atom(a, "public")]),
            ]
        })
        .unwrap();

    let t_before = dreamvm_core_heap::clock::monotonic_time_ns();
    vm.call(owner, "safe_fixtable", 2, |_, _| {
        vec![tab, RawWord::atom(ATOM_TRUE)]
    })
    .unwrap();
    let t_after = dreamvm_core_heap::clock::monotonic_time_ns();

    let info_w = vm
        .call(owner, "info", 2, |_, a| {
            vec![tab, atom(a, "safe_fixed_monotonic_time")]
        })
        .unwrap();
    let mono_val = vm
        .region
        .with_heap_mut(|h| {
            let elems = tuple_elems(h, info_w);
            assert_eq!(elems.len(), 2);
            to_i128_in_heap(h, elems[0]).expect("monotonic time integer") as i64
        })
        .unwrap()
        .0;
    assert!(
        mono_val >= t_before && mono_val <= t_after,
        "fixation monotonic timestamp {mono_val} must lie within VM monotonic range [{t_before}, {t_after}]"
    );
    assert!(
        mono_val < 0,
        "BEAM monotonic clock domain starts near MONOTONIC_START_NS (< 0), got {mono_val}"
    );
}

#[test]
fn update_element_4_publishes_updated_default_row_atomically() {
    let mut vm = TestVm::new();
    let owner = pid(1);

    let tab = vm
        .call(owner, "new", 2, |h, a| {
            vec![
                atom(a, "ue4_atom"),
                list(h, &[atom(a, "set"), atom(a, "public")]),
            ]
        })
        .unwrap();

    // Missing key: default tuple gets key patched AND element updated atomically.
    let res = vm
        .call(owner, "update_element", 4, |h, a| {
            let upd = h.alloc_tuple2(RawWord::small(2), RawWord::small(77));
            let def = h.alloc_tuple(&[atom(a, "ignored"), RawWord::small(0), atom(a, "tail")]);
            vec![tab, atom(a, "k_new"), upd, def]
        })
        .unwrap();
    assert_eq!(res, RawWord::atom(ATOM_TRUE));

    let rows = vm
        .call(owner, "lookup", 2, |_, a| vec![tab, atom(a, "k_new")])
        .unwrap();
    assert_eq!(vm.decode(rows), "[{k_new,77,tail}]");

    // Present key: update pos 3 even when the unused default tuple only has arity 2 (>= keypos).
    let res2 = vm
        .call(owner, "update_element", 4, |h, a| {
            let upd = h.alloc_tuple2(RawWord::small(3), atom(a, "updated_tail"));
            let short_def = h.alloc_tuple2(atom(a, "ignored"), RawWord::small(0));
            vec![tab, atom(a, "k_new"), upd, short_def]
        })
        .unwrap();
    assert_eq!(res2, RawWord::atom(ATOM_TRUE));

    let rows2 = vm
        .call(owner, "lookup", 2, |_, a| vec![tab, atom(a, "k_new")])
        .unwrap();
    assert_eq!(vm.decode(rows2), "[{k_new,77,updated_tail}]");

    // Missing key with out-of-range pos against default tuple must fail with `position`
    // and must NOT publish an un-updated default row into the table.
    dreamvm_core_bif::registry::clear_bif_call_meta();
    let res_oob = vm.call(owner, "update_element", 4, |h, a| {
        let upd = h.alloc_tuple2(RawWord::small(5), atom(a, "boom"));
        let short_def = h.alloc_tuple2(atom(a, "ignored"), RawWord::small(0));
        vec![tab, atom(a, "k_missing_oob"), upd, short_def]
    });
    assert_eq!(res_oob, Err(BifErr::BadArg));
    assert_eq!(
        dreamvm_core_bif::registry::take_error_cause(),
        Some("position")
    );
    let rows_oob = vm
        .call(owner, "lookup", 2, |_, a| {
            vec![tab, atom(a, "k_missing_oob")]
        })
        .unwrap();
    assert_eq!(rows_oob, RawWord::nil());
}

#[test]
fn duplicate_bag_select_replace_counts_committed_replacements() {
    let mut vm = TestVm::new();
    let owner = pid(1);

    let tab = vm
        .call(owner, "new", 2, |h, a| {
            vec![
                atom(a, "dbag_sr"),
                list(h, &[atom(a, "duplicate_bag"), atom(a, "public")]),
            ]
        })
        .unwrap();
    vm.call(owner, "insert", 2, |h, a| {
        let r1 = h.alloc_tuple2(atom(a, "k"), RawWord::small(1));
        let r2 = h.alloc_tuple2(atom(a, "k"), RawWord::small(2));
        let r3 = h.alloc_tuple2(atom(a, "k"), RawWord::small(2));
        vec![tab, list(h, &[r1, r2, r3])]
    })
    .unwrap();

    let replaced = vm
        .call(owner, "select_replace", 2, |h, a| {
            let head = h.alloc_tuple2(atom(a, "k"), RawWord::small(2));
            let repl_inner = h.alloc_tuple2(atom(a, "k"), RawWord::small(20));
            let repl = h.alloc_tuple(&[repl_inner]);
            let body = list(h, &[repl]);
            let clause = h.alloc_tuple(&[head, RawWord::nil(), body]);
            vec![tab, list(h, &[clause])]
        })
        .unwrap();
    assert_eq!(replaced, RawWord::small(2));

    let rows = vm
        .call(owner, "lookup", 2, |_, a| vec![tab, atom(a, "k")])
        .unwrap();
    assert_eq!(vm.decode(rows), "[{k,1},{k,20},{k,20}]");
}

#[test]
fn safe_fixtable_next_advances_strictly_forward_on_deleted_colliding_keys_and_defers_resize() {
    use std::collections::HashSet;

    let _mem_guard = TEST_MEM_RWLOCK.read().unwrap();
    let mut vm = TestVm::new();
    let owner = pid(1);

    for ttype in ["set", "bag", "duplicate_bag"] {
        let tab = vm
            .call(owner, "new", 2, |h, a| {
                vec![
                    atom(a, "fix_next_probe"),
                    list(h, &[atom(a, ttype), atom(a, "public")]),
                ]
            })
            .unwrap();

        // Insert enough integer keys to populate multiple probe chains with collisions.
        for k in 1..=64i64 {
            vm.call(owner, "insert", 2, |h, _| {
                vec![
                    tab,
                    h.alloc_tuple2(RawWord::small(k), RawWord::small(k * 10)),
                ]
            })
            .unwrap();
        }

        // Fix the table so hash resize is deferred and deleted keys retain forward-scan tombstones.
        let fixed = vm
            .call(owner, "safe_fixtable", 2, |_, _| {
                vec![tab, RawWord::atom(ATOM_TRUE)]
            })
            .unwrap();
        assert_eq!(fixed, RawWord::atom(ATOM_TRUE));

        // Never-existed key must STILL raise `badarg` on `ets:next/2` while fixed.
        let bad = vm.call(owner, "next", 2, |_, _| vec![tab, RawWord::small(999_999)]);
        assert_eq!(
            bad,
            Err(BifErr::BadArg),
            "{ttype}: next/2 on never-existed key while fixed must raise badarg"
        );

        // Traverse via first/next while deleting EVERY visited key immediately before calling next/2!
        // Previously, deleting a colliding key at `home + 1` caused `next` to reset to `home` and
        // infinite-loop `K1 -> K2 -> K1`.
        let mut cur = vm.call(owner, "first", 1, |_, _| vec![tab]).unwrap();
        let mut seen = HashSet::new();
        let mut steps = 0usize;
        while cur != atom(&vm.atoms, "$end_of_table") {
            let k = cur.as_small().expect("integer key");
            assert!(
                seen.insert(k),
                "{ttype}: safe_fixtable traversal revisited key {k} (infinite loop!)"
            );
            if k <= 64 {
                vm.call(owner, "delete", 2, |_, _| vec![tab, cur]).unwrap();
            }
            // Also insert new keys while fixed to verify deferred resize / overflow slots never loop.
            if steps < 40 {
                let extra = 1000 + steps as i64;
                vm.call(owner, "insert", 2, |h, _| {
                    vec![
                        tab,
                        h.alloc_tuple2(RawWord::small(extra), RawWord::small(extra)),
                    ]
                })
                .unwrap();
            }
            cur = vm.call(owner, "next", 2, |_, _| vec![tab, cur]).unwrap();
            steps += 1;
            assert!(steps <= 256, "{ttype}: traversal exceeded upper bound");
        }
        for orig in 1..=64i64 {
            assert!(
                seen.contains(&orig),
                "{ttype}: original key {orig} was skipped during fixed-table traversal"
            );
        }

        // Unfix purges fixed tombstones and performs deferred resize cleanly.
        let unfixed = vm
            .call(owner, "safe_fixtable", 2, |_, _| {
                vec![tab, RawWord::atom(ATOM_FALSE)]
            })
            .unwrap();
        assert_eq!(unfixed, RawWord::atom(ATOM_TRUE));

        // Deleted key must now raise `badarg` after unfix purged tombstones.
        let after_unfix = vm.call(owner, "next", 2, |_, _| vec![tab, RawWord::small(1)]);
        assert_eq!(
            after_unfix,
            Err(BifErr::BadArg),
            "{ttype}: deleted key tombstone must be purged on final unfix"
        );
        // All 40 keys inserted while fixed must still be live and reachable.
        for extra in 1000..1040i64 {
            let found = vm
                .call(owner, "lookup", 2, |_, _| vec![tab, RawWord::small(extra)])
                .unwrap();
            assert_ne!(
                found,
                RawWord::nil(),
                "{ttype}: missing key {extra} after unfix"
            );
        }
    }
}

#[test]
fn update_counter_4_default_tuple_is_atomic_and_quota_checked() {
    use dreamvm_core_heap::quota::{
        ExhaustionPolicy, IsolateMemoryQuota, IsolateQuotaAccount, with_isolate_quota,
    };

    let _mem_guard = TEST_MEM_RWLOCK.read().unwrap();
    let mut vm = TestVm::new();
    let owner = pid(1);

    let tab = vm
        .call(owner, "new", 2, |h, a| {
            vec![
                atom(a, "uc4_atomic"),
                list(h, &[atom(a, "set"), atom(a, "public")]),
            ]
        })
        .unwrap();

    // 1. Invalid op against default tuple must fail with `badarg` WITHOUT inserting the default.
    let bad = vm.call(owner, "update_counter", 4, |h, a| {
        let def = h.alloc_tuple2(atom(a, "ignored"), atom(a, "not_an_int"));
        vec![tab, atom(a, "k_bad"), RawWord::small(1), def]
    });
    assert_eq!(bad, Err(BifErr::BadArg));
    let rows_bad = vm
        .call(owner, "lookup", 2, |_, a| vec![tab, atom(a, "k_bad")])
        .unwrap();
    assert_eq!(
        rows_bad,
        RawWord::nil(),
        "failed update_counter/4 must never publish default tuple"
    );

    // 2. Valid update_counter/4 inserts the ALREADY-incremented tuple with patched key.
    let res = vm
        .call(owner, "update_counter", 4, |h, a| {
            let def = h.alloc_tuple2(atom(a, "ignored_key"), RawWord::small(10));
            vec![tab, atom(a, "k_ok"), RawWord::small(5), def]
        })
        .unwrap();
    assert_eq!(res, RawWord::small(15));
    let rows_ok = vm
        .call(owner, "lookup", 2, |_, a| vec![tab, atom(a, "k_ok")])
        .unwrap();
    assert_eq!(vm.decode(rows_ok), "[{k_ok,15}]");

    // 3. Existing key is updated in place without clobbering by the default tuple.
    let res_existing = vm
        .call(owner, "update_counter", 4, |h, a| {
            let def = h.alloc_tuple2(atom(a, "ignored_key"), RawWord::small(0));
            vec![tab, atom(a, "k_ok"), RawWord::small(7), def]
        })
        .unwrap();
    assert_eq!(res_existing, RawWord::small(22));

    // 4. ETS quota enforcement refuses default tuple insertion cleanly without inserting it.
    let tight = IsolateQuotaAccount::new(IsolateMemoryQuota {
        max_ets_bytes: 16,
        max_total_bytes: 16,
        on_exhaustion: ExhaustionPolicy::RaiseSystemLimit,
        ..IsolateMemoryQuota::unlimited()
    });
    let quota_res = with_isolate_quota(Some(&tight), || {
        vm.call(owner, "update_counter", 4, |h, a| {
            let big = dreamvm_core_heap::binary::alloc_binary_raw(h, &[0xCC; 128]);
            let def = h.alloc_tuple(&[atom(a, "k_quota"), RawWord::small(0), big]);
            vec![tab, atom(a, "k_quota"), RawWord::small(1), def]
        })
    });
    assert_eq!(quota_res, Err(BifErr::SystemLimit));
    let rows_quota = vm
        .call(owner, "lookup", 2, |_, a| vec![tab, atom(a, "k_quota")])
        .unwrap();
    assert_eq!(rows_quota, RawWord::nil());
}

#[test]
fn select_replace_empty_match_spec_matches_otp_and_match_spec_run_r_resolves_live_node() {
    use dreamvm_core_word::NodeIdentityTable;

    let mut vm = TestVm::new();
    let owner = pid(41);
    let other = pid(42);

    // 1. Empty match spec `[]` is a valid no-op returning 0 for set, ordered_set, and
    //    duplicate_bag, while bag and unauthorized callers or non-list specs raise badarg.
    for (name, ty_name) in [
        ("sr_empty_set", "set"),
        ("sr_empty_ord", "ordered_set"),
        ("sr_empty_dup", "duplicate_bag"),
    ] {
        let tab = vm
            .call(owner, "new", 2, |h, a| {
                let opts = list(h, &[atom(a, ty_name), atom(a, "protected")]);
                vec![atom(a, name), opts]
            })
            .unwrap();
        let _ = vm
            .call(owner, "insert", 2, |h, a| {
                let row = h.alloc_tuple2(atom(a, "k1"), RawWord::small(10));
                vec![tab, row]
            })
            .unwrap();
        let replaced = vm
            .call(owner, "select_replace", 2, |_, _| vec![tab, RawWord::nil()])
            .unwrap();
        assert_eq!(replaced, RawWord::small(0), "{ty_name} empty ms returns 0");
        let lookup_res = vm
            .call(owner, "lookup", 2, |_, a| vec![tab, atom(a, "k1")])
            .unwrap();
        assert_eq!(vm.decode(lookup_res), "[{k1,10}]");
        // Unauthorized write access still raises badarg even for `[]`.
        assert_eq!(
            vm.call(other, "select_replace", 2, |_, _| vec![tab, RawWord::nil()]),
            Err(BifErr::BadArg)
        );
        // Non-list match spec still raises badarg.
        assert_eq!(
            vm.call(owner, "select_replace", 2, |_, _| vec![
                tab,
                RawWord::small(7)
            ]),
            Err(BifErr::BadArg)
        );
    }

    let bag_tab = vm
        .call(owner, "new", 2, |h, a| {
            let opts = list(h, &[atom(a, "bag"), atom(a, "public")]);
            vec![atom(a, "sr_empty_bag"), opts]
        })
        .unwrap();
    assert_eq!(
        vm.call(owner, "select_replace", 2, |_, _| vec![
            bag_tab,
            RawWord::nil()
        ]),
        Err(BifErr::BadArg),
        "bag tables must reject select_replace/2 even with []"
    );

    // 2. Dynamic local node resolution in `ets:info(Tab, node)` and `ets:match_spec_run_r/3`.
    let nodes = Arc::new(NodeIdentityTable::new());
    vm.atoms.attach_node_table(Arc::clone(&nodes));
    let pre_dist_tab = vm
        .call(owner, "new", 2, |h, a| {
            let opts = list(h, &[atom(a, "set"), atom(a, "public")]);
            vec![atom(a, "node_tab"), opts]
        })
        .unwrap();
    let _ = vm
        .call(owner, "insert", 2, |h, a| {
            let row = h.alloc_tuple2(atom(a, "k"), RawWord::small(1));
            vec![pre_dist_tab, row]
        })
        .unwrap();

    // Before distribution starts, both info/2 and match_spec_run_r/3 report nonode@nohost.
    let before_node = vm
        .call(owner, "info", 2, |_, a| vec![pre_dist_tab, atom(a, "node")])
        .unwrap();
    assert_eq!(vm.decode(before_node), "nonode@nohost");

    let cms = vm
        .call(owner, "match_spec_compile", 1, |h, a| {
            let body_expr = h.alloc_tuple(&[atom(a, "node")]);
            let body = list(h, &[body_expr]);
            let clause = h.alloc_tuple(&[atom(a, "a"), RawWord::nil(), body]);
            vec![list(h, &[clause])]
        })
        .unwrap();
    let run_before = vm
        .call(owner, "match_spec_run_r", 3, |h, a| {
            vec![list(h, &[atom(a, "a")]), cms, RawWord::nil()]
        })
        .unwrap();
    assert_eq!(vm.decode(run_before), "[nonode@nohost]");

    // After adopting a distributed node name, both existing tables and standalone
    // `match_spec_run_r/3` evaluate `{node}` and `info(Tab, node)` to the live node name.
    nodes.set_local("ets_live@node", 1);
    let after_node = vm
        .call(owner, "info", 2, |_, a| vec![pre_dist_tab, atom(a, "node")])
        .unwrap();
    assert_eq!(vm.decode(after_node), "ets_live@node");

    let run_after = vm
        .call(owner, "match_spec_run_r", 3, |h, a| {
            vec![list(h, &[atom(a, "a")]), cms, RawWord::nil()]
        })
        .unwrap();
    assert_eq!(vm.decode(run_after), "[ets_live@node]");

    let sel_after = vm
        .call(owner, "select", 2, |h, a| {
            let head = h.alloc_tuple2(atom(a, "k"), RawWord::small(1));
            let body_expr = h.alloc_tuple(&[atom(a, "node")]);
            let body = list(h, &[body_expr]);
            let clause = h.alloc_tuple(&[head, RawWord::nil(), body]);
            vec![pre_dist_tab, list(h, &[clause])]
        })
        .unwrap();
    assert_eq!(vm.decode(sel_after), "[ets_live@node]");
}

#[test]
fn boot_snapshot_preserves_initial_private_backend_and_active_fixations() {
    let _mem_guard = TEST_MEM_RWLOCK.read().unwrap();
    let atoms = Arc::new(AtomTable::with_bootstrap());
    let reg = CoreEtsRegistry::with_atoms(Arc::clone(&atoms));
    let mut region = RegionOwner::with_capacity(4096, 1024);
    let owner = pid(50);
    let fixer = pid(51);

    let (tbl, handle) = region
        .with_heap_mut(|h| {
            reg.create_table(
                h,
                &atoms,
                owner,
                atoms.intern("priv_then_pub"),
                dreamvm_ets::CoreEtsCreateOptions {
                    named_table: true,
                    access: AccessMode::Private,
                    ..Default::default()
                },
                None,
            )
            .unwrap()
        })
        .unwrap()
        .0;
    assert!(tbl.is_backend_private());

    // Change protection from `private` to `public` after creation; backend privacy remains true.
    region
        .with_heap_mut(|h| {
            let opt = h.alloc_tuple2(
                RawWord::atom(atoms.intern("protection")),
                RawWord::atom(atoms.intern("public")),
            );
            reg.setopts_in_heap(h, &atoms, owner, handle, opt, None)
                .unwrap();
        })
        .unwrap();
    assert_eq!(tbl.access(), AccessMode::Public);
    assert!(tbl.is_backend_private());

    // Fix the table from two processes (including nested fixation counts).
    tbl.safe_fixtable(owner, true);
    tbl.safe_fixtable(owner, true);
    tbl.safe_fixtable(fixer, true);
    assert!(tbl.is_fixed());

    let (next_id, snaps) = reg.export_boot_snapshot();
    assert_eq!(snaps.len(), 1);
    assert!(snaps[0].initial_private);
    assert_eq!(snaps[0].access, AccessMode::Public);
    assert_eq!(snaps[0].fixation.processes.len(), 2);

    let restored = CoreEtsRegistry::with_atoms(Arc::clone(&atoms));
    restored.restore_boot_snapshot(next_id, snaps).unwrap();
    let rtbl = region
        .with_heap_mut(|h| restored.resolve_table(h, RawWord::atom(atoms.intern("priv_then_pub"))))
        .unwrap()
        .0
        .expect("restored table");
    assert_eq!(rtbl.access(), AccessMode::Public);
    assert!(
        rtbl.is_backend_private(),
        "creation-time private backend mode must survive snapshot restore"
    );
    assert!(
        rtbl.is_fixed(),
        "active fixation state must survive snapshot restore"
    );

    // Unfixing all restored counts cleanly clears fixation.
    rtbl.safe_fixtable(owner, false);
    assert!(rtbl.is_fixed());
    rtbl.safe_fixtable(owner, false);
    assert!(rtbl.is_fixed());
    rtbl.safe_fixtable(fixer, false);
    assert!(!rtbl.is_fixed());

    // Forged non-PID fixing entries (e.g. heap tuple/boxed pointers or small ints) must be rejected.
    let (next_id2, mut bad_snaps) = reg.export_boot_snapshot();
    bad_snaps[0].fixation.processes[0].0 = RawWord::direct(TAG_TUPLE, 0, 0);
    let forged_reg = CoreEtsRegistry::with_atoms(Arc::clone(&atoms));
    assert_eq!(
        forged_reg.restore_boot_snapshot(next_id2, bad_snaps),
        Err(dreamvm_core_heap::HeapErr::BadArg),
        "restore_boot_snapshot must reject non-PID fixation words"
    );
}

#[test]
fn select_replace_is_atomic_with_concurrent_point_ops_and_reads() {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Barrier};

    let _mem_guard = TEST_MEM_RWLOCK.read().unwrap();
    let atoms = Arc::new(AtomTable::with_bootstrap());
    let reg = Arc::new(CoreEtsRegistry::with_atoms(Arc::clone(&atoms)));
    let owner = pid(70);
    let worker_a = pid(71);
    let worker_b = pid(72);

    // Part 1: `set` table — concurrent `select_replace` (+1 on all keys) and
    // `update_counter` (+1 on all keys) must never lose an increment.
    let mut setup_region = RegionOwner::with_capacity(8192, 1024);
    let set_tbl = setup_region
        .with_heap_mut(|h| {
            let (tbl, _) = reg
                .create_table(
                    h,
                    &atoms,
                    owner,
                    atoms.intern("sr_conc_set"),
                    dreamvm_ets::CoreEtsCreateOptions {
                        table_type: TableType::Set,
                        access: AccessMode::Public,
                        write_concurrency: dreamvm_ets::WriteConcurrency::On,
                        ..Default::default()
                    },
                    None,
                )
                .unwrap();
            for k in 1..=8i64 {
                let row = h.alloc_tuple2(RawWord::small(k), RawWord::small(0));
                tbl.insert_in_heap(h, owner, None, row).unwrap();
            }
            tbl
        })
        .unwrap()
        .0;

    const REPLACE_ITERS: i64 = 80;
    const COUNTER_ITERS: i64 = 200;
    let barrier = Arc::new(Barrier::new(2));

    let t1 = {
        let tbl = Arc::clone(&set_tbl);
        let atoms = Arc::clone(&atoms);
        let barrier = Arc::clone(&barrier);
        std::thread::spawn(move || {
            let mut region = RegionOwner::with_capacity(16384, 2048);
            barrier.wait();
            for _ in 0..REPLACE_ITERS {
                region
                    .with_heap_mut(|h| {
                        // `[{{'$1', '$2'}, [], [{{'$1', {'+', '$2', 1}}}]}]`
                        let v1 = atom(&atoms, "$1");
                        let v2 = atom(&atoms, "$2");
                        let head = h.alloc_tuple2(v1, v2);
                        let add = h.alloc_tuple(&[atom(&atoms, "+"), v2, RawWord::small(1)]);
                        let new_row = h.alloc_tuple2(v1, add);
                        let wrapped = h.alloc_tuple(&[new_row]);
                        let body = list(h, &[wrapped]);
                        let clause = h.alloc_tuple(&[head, RawWord::nil(), body]);
                        let ms = list(h, &[clause]);
                        let replaced = tbl
                            .select_replace_in_heap(h, &atoms, worker_a, None, ms)
                            .unwrap();
                        assert_eq!(replaced, 8);
                    })
                    .unwrap();
                region.young_top = 0;
            }
        })
    };

    let t2 = {
        let tbl = Arc::clone(&set_tbl);
        let barrier = Arc::clone(&barrier);
        std::thread::spawn(move || {
            let mut region = RegionOwner::with_capacity(4096, 512);
            barrier.wait();
            for _ in 0..COUNTER_ITERS {
                region
                    .with_heap_mut(|h| {
                        for k in 1..=8i64 {
                            let _ = tbl
                                .update_counter_in_heap(
                                    h,
                                    worker_b,
                                    None,
                                    RawWord::small(k),
                                    RawWord::small(1),
                                    None,
                                )
                                .unwrap();
                        }
                    })
                    .unwrap();
                region.young_top = 0;
            }
        })
    };

    t1.join().expect("select_replace thread");
    t2.join().expect("update_counter thread");

    setup_region
        .with_heap_mut(|h| {
            for k in 1..=8i64 {
                let val = set_tbl
                    .lookup_element_in_heap(h, owner, None, RawWord::small(k), 2)
                    .unwrap();
                assert_eq!(
                    val.as_small(),
                    Some(REPLACE_ITERS + COUNTER_ITERS),
                    "key {k} lost an increment during concurrent select_replace"
                );
            }
        })
        .unwrap();

    // Part 2: `duplicate_bag` — concurrent `lookup` must never observe a torn
    // key with the anchor row temporarily missing while `select_replace` runs.
    let key_atom = atom(&atoms, "bag_k");
    let anchor_atom = atom(&atoms, "anchor");
    let bag_tbl = setup_region
        .with_heap_mut(|h| {
            let (tbl, _) = reg
                .create_table(
                    h,
                    &atoms,
                    owner,
                    atoms.intern("sr_conc_dup_bag"),
                    dreamvm_ets::CoreEtsCreateOptions {
                        table_type: TableType::DuplicateBag,
                        access: AccessMode::Public,
                        write_concurrency: dreamvm_ets::WriteConcurrency::On,
                        ..Default::default()
                    },
                    None,
                )
                .unwrap();
            let anchor = h.alloc_tuple2(key_atom, anchor_atom);
            tbl.insert_in_heap(h, owner, None, anchor).unwrap();
            for i in 0..4i64 {
                let row = h.alloc_tuple2(key_atom, RawWord::small(i));
                tbl.insert_in_heap(h, owner, None, row).unwrap();
            }
            tbl
        })
        .unwrap()
        .0;

    let done = Arc::new(AtomicBool::new(false));
    let bag_barrier = Arc::new(Barrier::new(2));

    let reader = {
        let tbl = Arc::clone(&bag_tbl);
        let atoms = Arc::clone(&atoms);
        let done = Arc::clone(&done);
        let barrier = Arc::clone(&bag_barrier);
        std::thread::spawn(move || {
            let mut region = RegionOwner::with_capacity(8192, 1024);
            barrier.wait();
            let mut reads = 0usize;
            while !done.load(Ordering::Acquire) || reads < 64 {
                region
                    .with_heap_mut(|h| {
                        assert_eq!(tbl.len(), 5, "duplicate_bag len observed torn count");
                        assert!(
                            !tbl.is_empty(),
                            "duplicate_bag is_empty observed torn state"
                        );
                        assert_eq!(
                            tbl.info_item_in_heap(h, &atoms, "size")
                                .and_then(|w| w.as_small()),
                            Some(5),
                            "duplicate_bag info(size) observed torn count"
                        );
                        let rows = tbl.lookup_in_heap(h, worker_b, None, key_atom).unwrap();
                        let mut cur = rows;
                        let mut count = 0usize;
                        let mut saw_anchor = false;
                        while cur.tag() == dreamvm_core_word::TAG_CONS {
                            let pair = h.object_tail(cur, dreamvm_core_word::TAG_CONS).unwrap();
                            let elem = pair[0];
                            let tup = h.object_tail(elem, TAG_TUPLE).unwrap();
                            if tup[2] == anchor_atom {
                                saw_anchor = true;
                            }
                            count += 1;
                            cur = pair[1];
                        }
                        assert!(
                            saw_anchor,
                            "duplicate_bag reader observed torn state without anchor row"
                        );
                        assert_eq!(count, 5, "duplicate_bag reader observed partial row count");
                    })
                    .unwrap();
                region.young_top = 0;
                reads += 1;
            }
        })
    };

    let replacer = {
        let tbl = Arc::clone(&bag_tbl);
        let atoms = Arc::clone(&atoms);
        let done = Arc::clone(&done);
        let barrier = Arc::clone(&bag_barrier);
        std::thread::spawn(move || {
            let mut region = RegionOwner::with_capacity(16384, 2048);
            barrier.wait();
            for _ in 0..100 {
                region
                    .with_heap_mut(|h| {
                        // `[{{bag_k, '$1'}, [{is_integer, '$1'}], [{{bag_k, {'+', '$1', 1}}}]}]`
                        let v1 = atom(&atoms, "$1");
                        let head = h.alloc_tuple2(key_atom, v1);
                        let guard = h.alloc_tuple2(atom(&atoms, "is_integer"), v1);
                        let guards = list(h, &[guard]);
                        let add = h.alloc_tuple(&[atom(&atoms, "+"), v1, RawWord::small(1)]);
                        let new_row = h.alloc_tuple2(key_atom, add);
                        let wrapped = h.alloc_tuple(&[new_row]);
                        let body = list(h, &[wrapped]);
                        let clause = h.alloc_tuple(&[head, guards, body]);
                        let ms = list(h, &[clause]);
                        let replaced = tbl
                            .select_replace_in_heap(h, &atoms, worker_a, None, ms)
                            .unwrap();
                        assert_eq!(replaced, 4);
                    })
                    .unwrap();
                region.young_top = 0;
            }
            done.store(true, Ordering::Release);
        })
    };

    replacer.join().expect("duplicate_bag replacer thread");
    reader.join().expect("duplicate_bag reader thread");
}

#[test]
fn update_element_and_update_counter_quota_audit_hook_does_not_deadlock() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use dreamvm_core_heap::HeapErr;
    use dreamvm_core_heap::binary::alloc_binary_raw;
    use dreamvm_core_heap::quota::{IsolateMemoryQuota, IsolateQuotaAccount, with_isolate_quota};

    let _mem_guard = TEST_MEM_RWLOCK.read().unwrap();
    let atoms = Arc::new(AtomTable::with_bootstrap());
    let reg = Arc::new(CoreEtsRegistry::with_atoms(Arc::clone(&atoms)));
    let owner = pid(80);
    let mut region = RegionOwner::with_capacity(16384, 2048);

    let tbl = region
        .with_heap_mut(|h| {
            let (tbl, _) = reg
                .create_table(
                    h,
                    &atoms,
                    owner,
                    atoms.intern("quota_audit_reentrant"),
                    dreamvm_ets::CoreEtsCreateOptions {
                        table_type: TableType::Set,
                        access: AccessMode::Public,
                        ..Default::default()
                    },
                    None,
                )
                .unwrap();
            tbl
        })
        .unwrap()
        .0;

    // Install a quota whose synchronous audit hook takes `CoreEtsRegistry::inner`
    // (`table_count`) AND `CoreEtsTable::mutation_write()` (`delete_all_objects`).
    // If `update_element_in_heap` or `update_counter_in_heap` held `mutation_read()`
    // across `enforce_ets_bytes` / `try_reserve_ets_bytes`, `delete_all_objects` would
    // self-deadlock on the same thread immediately.
    let audit_hits = Arc::new(AtomicUsize::new(0));
    let acct = IsolateQuotaAccount::new(IsolateMemoryQuota {
        max_ets_bytes: 1,
        ..IsolateMemoryQuota::unlimited()
    });
    acct.set_audit_hook(Some(Arc::new({
        let reg = Arc::clone(&reg);
        let tbl = Arc::clone(&tbl);
        let audit_hits = Arc::clone(&audit_hits);
        move |_ev| {
            assert_eq!(reg.table_count(), 1);
            let _ = tbl.len();
            tbl.delete_all_objects(owner, None).unwrap();
            audit_hits.fetch_add(1, Ordering::Relaxed);
        }
    })));

    region
        .with_heap_mut(|h| {
            let key = atom(&atoms, "k");
            let big = alloc_binary_raw(h, &[0x42u8; 256]);
            let seed = h.alloc_tuple2(key, RawWord::small(0));

            // 1. `update_element/3` single-pair `{Pos, Val}` fast path.
            tbl.insert_in_heap(h, owner, None, seed).unwrap();
            let pair_spec = h.alloc_tuple2(RawWord::small(2), big);
            let r1 = with_isolate_quota(Some(&acct), || {
                tbl.update_element_in_heap(h, owner, None, key, pair_spec, None)
            });
            assert_eq!(r1, Err(HeapErr::SystemLimit));

            // 2. `update_element/3` list-spec path.
            tbl.insert_in_heap(h, owner, None, seed).unwrap();
            let list_spec = list(h, &[pair_spec]);
            let r2 = with_isolate_quota(Some(&acct), || {
                tbl.update_element_in_heap(h, owner, None, key, list_spec, None)
            });
            assert_eq!(r2, Err(HeapErr::SystemLimit));

            // 3. `update_element/4` default-tuple path.
            let def_row = h.alloc_tuple2(key, big);
            let r3 = with_isolate_quota(Some(&acct), || {
                tbl.update_element_in_heap(h, owner, None, key, list_spec, Some(def_row))
            });
            assert_eq!(r3, Err(HeapErr::SystemLimit));

            // 4. `update_counter/4` default-tuple path.
            let counter_def = h.alloc_tuple(&[key, RawWord::small(0), big]);
            let r4 = with_isolate_quota(Some(&acct), || {
                tbl.update_counter_in_heap(
                    h,
                    owner,
                    None,
                    key,
                    RawWord::small(1),
                    Some(counter_def),
                )
            });
            assert_eq!(r4, Err(HeapErr::SystemLimit));
        })
        .unwrap();

    assert_eq!(
        audit_hits.load(Ordering::Relaxed),
        4,
        "all four quota refusal paths must invoke the reentrant audit hook cleanly"
    );
}

#[test]
fn explicit_lock_count_is_reduced_once_for_report_storage_and_restore() {
    use dreamvm_ets::WriteConcurrency;

    let _mem_guard = TEST_MEM_RWLOCK.read().unwrap();
    let atoms = Arc::new(AtomTable::with_bootstrap());
    let reg = CoreEtsRegistry::with_atoms(Arc::clone(&atoms));
    let mut region = RegionOwner::with_capacity(4096, 1024);
    let owner = pid(60);

    // Typed requests bypass the BEAM option parser, so creation reduces them:
    // rounded down to a power of two, floored at 64, capped at 32,768.
    for (requested, reduced) in [
        (0, 64),
        (1, 64),
        (64, 64),
        (100, 64),
        (200, 128),
        (4_096, 4_096),
        (40_000, 32_768),
        (u32::MAX, 32_768),
    ] {
        let (table, _) = region
            .with_heap_mut(|h| {
                reg.create_table(
                    h,
                    &atoms,
                    owner,
                    atoms.intern("locks"),
                    dreamvm_ets::CoreEtsCreateOptions {
                        access: AccessMode::Public,
                        write_concurrency: WriteConcurrency::ExplicitLocks(requested),
                        ..Default::default()
                    },
                    None,
                )
                .unwrap()
            })
            .unwrap()
            .0;
        assert_eq!(
            table.write_concurrency(),
            WriteConcurrency::ExplicitLocks(reduced),
            "reported count for request {requested}"
        );
        assert_eq!(
            table.inner().lock_count(),
            reduced as usize,
            "allocated count for request {requested}"
        );
    }

    // A decoded boot image may carry an unreduced count; restore reduces it too.
    let (next_id, mut snaps) = reg.export_boot_snapshot();
    let snap = snaps.last_mut().expect("snapshot of the last table");
    snap.write_concurrency = WriteConcurrency::ExplicitLocks(200);
    let restored = CoreEtsRegistry::with_atoms(Arc::clone(&atoms));
    restored.restore_boot_snapshot(next_id, snaps).unwrap();
    let rtbl = restored.tables().pop().expect("restored table");
    assert_eq!(
        rtbl.write_concurrency(),
        WriteConcurrency::ExplicitLocks(128)
    );
    assert_eq!(rtbl.inner().lock_count(), 128);
}

#[test]
fn select_replace_key_proof_treats_wide_match_variables_as_variables() {
    let mut vm = TestVm::new();
    let owner = pid(61);
    let tab = vm
        .call(owner, "new", 2, |h, a| {
            vec![
                atom(a, "wide_vars"),
                list(h, &[atom(a, "set"), atom(a, "public")]),
            ]
        })
        .unwrap();
    vm.call(owner, "insert", 2, |h, a| {
        vec![tab, h.alloc_tuple2(atom(a, "foo"), RawWord::small(1))]
    })
    .unwrap();

    // `'$N'` is a variable for every N: a `{const, '$N'}` key cannot be proved to
    // keep the matched key, exactly as pinned OTP refuses it (`badarg`).
    for var in ["$255", "$256", "$300", "$12345678"] {
        let res = vm.call(owner, "select_replace", 2, |h, a| {
            let head = h.alloc_tuple2(atom(a, var), atom(a, "$1"));
            let key = h.alloc_tuple2(atom(a, "const"), atom(a, var));
            let new_row = h.alloc_tuple2(key, atom(a, "$1"));
            let wrapped = h.alloc_tuple(&[new_row]);
            let body = list(h, &[wrapped]);
            let clause = h.alloc_tuple(&[head, RawWord::nil(), body]);
            vec![tab, list(h, &[clause])]
        });
        assert_eq!(res, Err(BifErr::BadArg), "{{const, '{var}'}} key");
    }
    let rows = vm.call(owner, "tab2list", 1, |_, _| vec![tab]).unwrap();
    assert_eq!(vm.decode(rows), "[{foo,1}]");

    // The same variable on both sides is a preserved key and is admitted.
    let res = vm
        .call(owner, "select_replace", 2, |h, a| {
            let head = h.alloc_tuple2(atom(a, "$300"), atom(a, "$1"));
            let new_row = h.alloc_tuple2(atom(a, "$300"), atom(a, "$1"));
            let wrapped = h.alloc_tuple(&[new_row]);
            let body = list(h, &[wrapped]);
            let clause = h.alloc_tuple(&[head, RawWord::nil(), body]);
            vec![tab, list(h, &[clause])]
        })
        .unwrap();
    assert_eq!(res, RawWord::small(1));
}

#[test]
fn select_continuations_refuse_a_count_that_disagrees_with_their_rows() {
    let mut vm = TestVm::new();
    let owner = pid(62);

    for ty in ["set", "ordered_set"] {
        let tab = vm
            .call(owner, "new", 2, |h, a| {
                vec![
                    atom(a, "cont_tab"),
                    list(h, &[atom(a, ty), atom(a, "public"), atom(a, "named_table")]),
                ]
            })
            .unwrap();
        for k in 1..=40_i64 {
            vm.call(owner, "insert", 2, |h, _| {
                vec![tab, h.alloc_tuple2(RawWord::small(k), RawWord::small(k))]
            })
            .unwrap();
        }
        let page = vm
            .call(owner, "select", 3, |h, a| {
                let head = h.alloc_tuple2(atom(a, "$1"), atom(a, "_"));
                let body = list(h, &[atom(a, "$1")]);
                let clause = h.alloc_tuple(&[head, RawWord::nil(), body]);
                vec![tab, list(h, &[clause]), RawWord::small(3)]
            })
            .unwrap();
        let cont = vm.inspect(|h, _| tuple_elems(h, page)[1]);
        let fields = vm.inspect(|h, _| tuple_elems(h, cont));
        let (count_ix, rows_ix) = if ty == "set" { (5, 4) } else { (7, 5) };

        // The untouched continuation resumes.
        vm.call(owner, "select", 1, |_, _| vec![cont]).unwrap();

        // A count above the retained rows, or retained rows without a count, is refused.
        for (count, rows) in [(1_i64, None), (0, Some(RawWord::small(1)))] {
            let forged = vm.inspect(|h, _| {
                let mut f = fields.clone();
                f[count_ix] = RawWord::small(count);
                if let Some(extra) = rows {
                    f[rows_ix] = h.alloc_cons(extra, RawWord::nil());
                }
                h.alloc_tuple(&f)
            });
            assert_eq!(
                vm.call(owner, "select", 1, |_, _| vec![forged]),
                Err(BifErr::BadArg),
                "{ty} continuation with count {count} and rows {rows:?}"
            );
        }
        if ty == "ordered_set" {
            // An accumulator that already fills the page leaves nothing to resume:
            // the walk stops on `got == chunk`, which one more match would pass.
            let full = |vm: &mut TestVm, held: i64| {
                vm.inspect(|h, _| {
                    let mut f = fields.clone();
                    let rows: Vec<_> = (0..held).map(RawWord::small).collect();
                    f[5] = list(h, &rows);
                    f[7] = RawWord::small(held);
                    h.alloc_tuple(&f)
                })
            };
            let at_chunk = full(&mut vm, 3);
            assert_eq!(
                vm.call(owner, "select", 1, |_, _| vec![at_chunk]),
                Err(BifErr::BadArg),
                "an accumulator equal to the chunk is refused"
            );
            let below = full(&mut vm, 2);
            vm.call(owner, "select", 1, |_, _| vec![below])
                .expect("an accumulator below the chunk resumes");
        }
        vm.call(owner, "delete", 1, |_, a| vec![atom(a, "cont_tab")])
            .unwrap();
    }
}

#[test]
fn name_addressed_operations_refuse_a_retired_alias_under_the_table_lock() {
    let atoms = Arc::new(AtomTable::with_bootstrap());
    let reg = CoreEtsRegistry::with_atoms(Arc::clone(&atoms));
    let mut region = RegionOwner::with_capacity(4096, 1024);
    let owner = pid(63);
    let old = atoms.intern("alias_old");
    let new = atoms.intern("alias_new");
    let key = RawWord::small(1);

    let ((table, handle), _) = region
        .with_heap_mut(|h| {
            reg.create_table(
                h,
                &atoms,
                owner,
                old,
                dreamvm_ets::CoreEtsCreateOptions {
                    named_table: true,
                    access: AccessMode::Public,
                    ..Default::default()
                },
                None,
            )
            .unwrap()
        })
        .unwrap();
    region
        .with_heap_mut(|h| {
            let row = h.alloc_tuple2(key, RawWord::small(7));
            table.insert_in_heap(h, owner, Some(old), row)
        })
        .unwrap()
        .0
        .unwrap();
    region
        .with_heap_mut(|h| reg.rename_table(h, owner, handle, new))
        .unwrap()
        .0
        .unwrap();

    let (outcomes, _) = region
        .with_heap_mut(|h| {
            let row = h.alloc_tuple2(key, RawWord::small(8));
            let counter_op = RawWord::small(1);
            [
                table.lookup_in_heap(h, owner, Some(old), key).is_err(),
                table
                    .lookup_element_in_heap(h, owner, Some(old), key, 2)
                    .is_err(),
                table
                    .lookup_element_default_in_heap(h, owner, Some(old), key, 2, RawWord::nil())
                    .is_err(),
                table
                    .lookup_immediate_element(owner, Some(old), key, 2)
                    .is_none(),
                table.member_in_heap(h, owner, Some(old), key).is_err(),
                table.insert_in_heap(h, owner, Some(old), row).is_err(),
                table
                    .update_counter_in_heap(h, owner, Some(old), key, counter_op, None)
                    .is_err(),
            ]
        })
        .unwrap();
    assert_eq!(outcomes, [true; 7], "every retired-alias call is refused");

    // Neither the new name nor a table-id call is refused, and no refused call wrote.
    let (rows, _) = region
        .with_heap_mut(|h| {
            let by_new = table.lookup_in_heap(h, owner, Some(new), key).unwrap();
            let by_id = table.lookup_in_heap(h, owner, None, key).unwrap();
            (collect_list(h, by_new).len(), collect_list(h, by_id).len())
        })
        .unwrap();
    assert_eq!(rows, (1, 1));
    let (value, _) = region
        .with_heap_mut(|h| {
            table
                .lookup_element_in_heap(h, owner, Some(new), key, 2)
                .unwrap()
        })
        .unwrap();
    assert_eq!(
        value,
        RawWord::small(7),
        "refused insert/counter must not write"
    );
}

#[test]
fn restore_boot_snapshot_quota_audit_runs_outside_the_directory_guard() {
    use dreamvm_core_heap::quota::{
        IsolateMemoryQuota, IsolateQuotaAccount, IsolateQuotaAuditEvent, IsolateQuotaKind,
        with_isolate_quota,
    };

    let _mem_guard = TEST_MEM_RWLOCK.read().unwrap();
    let atoms = Arc::new(AtomTable::with_bootstrap());
    let source = CoreEtsRegistry::with_atoms(Arc::clone(&atoms));
    let mut region = RegionOwner::with_capacity(4096, 1024);
    for name in ["img_a", "img_b"] {
        region
            .with_heap_mut(|h| {
                source
                    .create_table(
                        h,
                        &atoms,
                        pid(1),
                        atoms.intern(name),
                        dreamvm_ets::CoreEtsCreateOptions {
                            named_table: true,
                            ..Default::default()
                        },
                        None,
                    )
                    .unwrap();
            })
            .unwrap();
    }
    let (next_id, snaps) = source.export_boot_snapshot();
    assert_eq!(snaps.len(), 2);

    let dest = Arc::new(CoreEtsRegistry::with_atoms(Arc::clone(&atoms)));
    region
        .with_heap_mut(|h| {
            dest.create_table(
                h,
                &atoms,
                pid(1),
                atoms.intern("resident"),
                Default::default(),
                None,
            )
            .unwrap();
        })
        .unwrap();

    let acct = IsolateQuotaAccount::new(IsolateMemoryQuota {
        max_ets_tables: 1,
        ..IsolateMemoryQuota::default()
    });
    let observed = Arc::new(std::sync::atomic::AtomicUsize::new(usize::MAX));
    let (dest_hook, observed_hook) = (Arc::clone(&dest), Arc::clone(&observed));
    acct.set_audit_hook(Some(Arc::new(move |ev| {
        if matches!(
            ev,
            IsolateQuotaAuditEvent::MemoryHardRefusal {
                kind: IsolateQuotaKind::EtsTables,
                ..
            }
        ) {
            // Would deadlock if admission ran under `dest.inner.write()`, and would
            // observe an already-cleared directory if it ran after the clear.
            observed_hook.store(dest_hook.table_count(), std::sync::atomic::Ordering::SeqCst);
        }
    })));

    let (tx, rx) = std::sync::mpsc::channel();
    let dest_worker = Arc::clone(&dest);
    let handle = thread::spawn(move || {
        let res = with_isolate_quota(Some(&acct), || {
            dest_worker.restore_boot_snapshot(next_id, snaps)
        });
        let _ = tx.send(res);
    });
    let res = rx
        .recv_timeout(Duration::from_secs(5))
        .expect("restore quota audit hook deadlocked on the directory guard");
    handle.join().expect("restore worker thread panicked");
    assert_eq!(res, Err(dreamvm_core_heap::region::HeapErr::SystemLimit));
    assert_eq!(
        observed.load(std::sync::atomic::Ordering::SeqCst),
        1,
        "the refusal is audited against the intact directory"
    );
    assert_eq!(dest.table_count(), 1);
}

/// A row resource whose destructor parks after the insert that retires it has
/// released the table, then uses the table.
struct ParkedDestructor {
    table: Arc<dreamvm_ets::registry::CoreEtsTable>,
    entered: Mutex<std::sync::mpsc::Sender<()>>,
    release: Mutex<std::sync::mpsc::Receiver<()>>,
}

impl Drop for ParkedDestructor {
    fn drop(&mut self) {
        let _ = self.entered.lock().unwrap().send(());
        let _ = self
            .release
            .lock()
            .unwrap()
            .recv_timeout(Duration::from_secs(10));
        // A destructor may use its table, as a real resource may. It runs after
        // the retiring call released the table's lock, so a queued exclusive
        // operation cannot deadlock these reads.
        let _name = self.table.name_atom();
        let _len = self.table.len();
    }
}

/// A named public table whose row `{1, Resource}` holds the only custody of a
/// [`ParkedDestructor`].
struct ParkedTable {
    table: Arc<dreamvm_ets::registry::CoreEtsTable>,
    handle: RawWord,
    name: u32,
    entered: std::sync::mpsc::Receiver<()>,
    release: std::sync::mpsc::Sender<()>,
    /// Keeps the resource's slot table alive for the test's duration.
    _cold: dreamvm_core_heap::cold_resources::SharedColdResourceTable,
}

const PARK_OWNER: u32 = 70;

fn parked_table(
    reg: &Arc<CoreEtsRegistry>,
    atoms: &Arc<AtomTable>,
    name: &str,
    table_type: TableType,
) -> ParkedTable {
    use dreamvm_core_heap::cold_resources::{SharedColdResourceTable, alloc_cold_handle_in_heap};
    use dreamvm_ets::registry::CoreEtsCreateOptions;

    let owner = pid(PARK_OWNER);
    let name_atom = atoms.intern(name);
    let mut region = RegionOwner::with_capacity(4096, 1024);
    let ((table, handle), _) = region
        .with_heap_mut(|h| {
            reg.create_table(
                h,
                atoms,
                owner,
                name_atom,
                CoreEtsCreateOptions {
                    table_type,
                    access: AccessMode::Public,
                    named_table: true,
                    ..CoreEtsCreateOptions::default()
                },
                None,
            )
            .expect("create table")
        })
        .expect("heap mut");
    let (entered_tx, entered) = std::sync::mpsc::channel();
    let (release, release_rx) = std::sync::mpsc::channel();
    let cold = SharedColdResourceTable::new();
    let custody = cold.alloc_resource_immediate_drop(ParkedDestructor {
        table: Arc::clone(&table),
        entered: Mutex::new(entered_tx),
        release: Mutex::new(release_rx),
    });
    region
        .with_heap_mut(|h| {
            let data = alloc_cold_handle_in_heap(h, &custody);
            let row = h.alloc_tuple2(RawWord::small(1), data);
            table.insert_in_heap(h, owner, Some(name_atom), row)
        })
        .expect("heap mut")
        .0
        .expect("insert probe row");
    drop(custody);
    ParkedTable {
        table,
        handle,
        name: name_atom,
        entered,
        release,
        _cold: cold,
    }
}

/// Starts the insert that replaces the probe row and parks in its destructor,
/// after the insert has released the table.
fn park_replacing_insert(parked: &ParkedTable) -> thread::JoinHandle<()> {
    let table = Arc::clone(&parked.table);
    let name = parked.name;
    let worker = thread::spawn(move || {
        let mut region = RegionOwner::with_capacity(4096, 1024);
        region
            .with_heap_mut(|h| {
                let row = h.alloc_tuple2(RawWord::small(1), RawWord::small(7));
                table.insert_in_heap(h, pid(PARK_OWNER), Some(name), row)
            })
            .expect("heap mut")
            .0
            .expect("replacing insert");
    });
    parked
        .entered
        .recv_timeout(Duration::from_secs(10))
        .expect("the insert reached the probe's destructor");
    worker
}

/// Starts a thread that holds the table's shared mutation guard, as an
/// operation in flight does, until the returned sender fires.
fn park_under_read_lock(
    parked: &ParkedTable,
) -> (thread::JoinHandle<()>, std::sync::mpsc::Sender<()>) {
    let table = Arc::clone(&parked.table);
    let (entered_tx, entered) = std::sync::mpsc::channel();
    let (release, release_rx) = std::sync::mpsc::channel::<()>();
    let worker = thread::spawn(move || {
        table.with_mutation_read_held(|| {
            let _ = entered_tx.send(());
            let _ = release_rx.recv_timeout(Duration::from_secs(10));
        });
    });
    entered
        .recv_timeout(Duration::from_secs(10))
        .expect("the worker holds the table's read guard");
    (worker, release)
}

fn join_within<T>(worker: thread::JoinHandle<T>, what: &str) -> T {
    let deadline = std::time::Instant::now() + Duration::from_secs(15);
    while !worker.is_finished() {
        assert!(
            std::time::Instant::now() < deadline,
            "{what} did not finish: the table locks are deadlocked"
        );
        thread::sleep(Duration::from_millis(5));
    }
    worker.join().expect(what)
}

#[test]
fn a_retired_resource_destructor_runs_after_the_table_lock_is_released() {
    let atoms = Arc::new(AtomTable::with_bootstrap());
    let reg = Arc::new(CoreEtsRegistry::with_atoms(Arc::clone(&atoms)));
    for (n, table_type) in [TableType::Set, TableType::OrderedSet]
        .into_iter()
        .enumerate()
    {
        let parked = parked_table(&reg, &atoms, &format!("park_old_{n}"), table_type);
        let new = atoms.intern(&format!("park_new_{n}"));
        let inserter = park_replacing_insert(&parked);

        // The insert is parked in the destructor of the row it replaced. Had the
        // destructor run under the insert's read guard, this rename would wait
        // for the exclusive guard until the destructor finished, and the
        // destructor's own `len()` would then wait behind the queued rename.
        let renamer = {
            let reg = Arc::clone(&reg);
            let handle = parked.handle;
            thread::spawn(move || {
                let mut region = RegionOwner::with_capacity(1024, 256);
                region
                    .with_heap_mut(|h| reg.rename_table(h, pid(PARK_OWNER), handle, new))
                    .expect("heap mut")
                    .0
            })
        };
        assert!(
            join_within(renamer, "rename while a destructor is parked").is_ok(),
            "the rename commits without waiting for the destructor"
        );
        parked.release.send(()).unwrap();
        join_within(inserter, "the replacing insert");
        assert_eq!(parked.table.name_atom(), new);
    }
}

#[test]
fn name_addressed_bifs_refuse_a_name_retired_between_resolution_and_the_table_lock() {
    use dreamvm_core_bif::BifErr;

    let atoms = Arc::new(AtomTable::with_bootstrap());
    let reg = Arc::new(CoreEtsRegistry::with_atoms(Arc::clone(&atoms)));
    type Build = fn(&mut HeapMut<'_>, &AtomTable, RawWord) -> Vec<RawWord>;
    let ops: Vec<(&str, u8, Build)> = vec![
        ("lookup", 2, |_, _, t| vec![t, RawWord::small(1)]),
        ("member", 2, |_, _, t| vec![t, RawWord::small(1)]),
        ("lookup_element", 3, |_, _, t| {
            vec![t, RawWord::small(1), RawWord::small(2)]
        }),
        ("insert", 2, |h, _, t| {
            vec![t, h.alloc_tuple2(RawWord::small(2), RawWord::small(9))]
        }),
        ("insert_new", 2, |h, _, t| {
            vec![t, h.alloc_tuple2(RawWord::small(3), RawWord::small(9))]
        }),
        ("delete", 2, |_, _, t| vec![t, RawWord::small(1)]),
        ("take", 2, |_, _, t| vec![t, RawWord::small(1)]),
        ("update_element", 3, |h, _, t| {
            vec![
                t,
                RawWord::small(1),
                h.alloc_tuple2(RawWord::small(2), RawWord::small(99)),
            ]
        }),
        ("first", 1, |_, _, t| vec![t]),
        ("last", 1, |_, _, t| vec![t]),
        ("next", 2, |_, _, t| vec![t, RawWord::small(0)]),
        ("tab2list", 1, |_, _, t| vec![t]),
        ("delete_all_objects", 1, |_, _, t| vec![t]),
        ("match", 2, |_, a, t| vec![t, atom(a, "_")]),
        ("select", 2, |h, a, t| {
            let body = list(h, &[atom(a, "$_")]);
            let clause = h.alloc_tuple(&[atom(a, "_"), RawWord::nil(), body]);
            vec![t, list(h, &[clause])]
        }),
        ("select_count", 2, |h, a, t| {
            let body = list(h, &[atom(a, "true")]);
            let clause = h.alloc_tuple(&[atom(a, "_"), RawWord::nil(), body]);
            vec![t, list(h, &[clause])]
        }),
        ("select", 3, |h, a, t| {
            let body = list(h, &[atom(a, "$_")]);
            let clause = h.alloc_tuple(&[atom(a, "_"), RawWord::nil(), body]);
            vec![t, list(h, &[clause]), RawWord::small(1)]
        }),
    ];

    for (n, table_type) in [TableType::Set, TableType::OrderedSet]
        .into_iter()
        .enumerate()
    {
        let old = format!("alias_old_{n}");
        let new = format!("alias_new_{n}");
        let parked = parked_table(&reg, &atoms, &old, table_type);
        let old_atom = atom(&atoms, &old);
        let (inserter, release) = park_under_read_lock(&parked);

        // Rename queues first for exclusive access; every operation then
        // resolves the old name, which is still current, and queues behind it.
        let renamer = {
            let reg = Arc::clone(&reg);
            let handle = parked.handle;
            let new_atom = atoms.intern(&new);
            thread::spawn(move || {
                let mut region = RegionOwner::with_capacity(1024, 256);
                region
                    .with_heap_mut(|h| reg.rename_table(h, pid(PARK_OWNER), handle, new_atom))
                    .expect("heap mut")
                    .0
                    .expect("rename")
            })
        };
        thread::sleep(Duration::from_millis(150));
        let workers: Vec<_> = ops
            .iter()
            .map(|&(name, arity, build)| {
                let (atoms, reg) = (Arc::clone(&atoms), Arc::clone(&reg));
                thread::spawn(move || {
                    let mut vm = TestVm::new_unlocked();
                    vm.atoms = atoms;
                    vm.ets = reg;
                    let res = vm.call(pid(PARK_OWNER), name, arity, |h, a| build(h, a, old_atom));
                    (name, arity, res)
                })
            })
            .collect();
        thread::sleep(Duration::from_millis(150));
        release.send(()).unwrap();
        join_within(inserter, "the lock holder");
        join_within(renamer, "rename");
        for worker in workers {
            let (name, arity, res) = join_within(worker, "a name-addressed call");
            assert!(
                matches!(res, Err(BifErr::BadArg)),
                "{table_type:?} ets:{name}/{arity} acted on the table through its retired name: {res:?}"
            );
        }

        // No refused call wrote: the table still holds only the probe row.
        let mut vm = TestVm::new_unlocked();
        vm.atoms = Arc::clone(&atoms);
        vm.ets = Arc::clone(&reg);
        let new_atom = atom(&atoms, &new);
        let size = vm
            .call(pid(PARK_OWNER), "info", 2, |_, a| {
                vec![new_atom, atom(a, "size")]
            })
            .unwrap();
        assert_eq!(size, RawWord::small(1), "{table_type:?}");
        let has_probe = vm
            .call(pid(PARK_OWNER), "member", 2, |_, _| {
                vec![new_atom, RawWord::small(1)]
            })
            .unwrap();
        assert_eq!(has_probe, RawWord::atom(ATOM_TRUE), "{table_type:?}");
    }
}

#[test]
fn rename_refuses_a_name_retired_before_it_commits_and_delete_by_the_old_name_is_refused() {
    let atoms = Arc::new(AtomTable::with_bootstrap());
    let reg = Arc::new(CoreEtsRegistry::with_atoms(Arc::clone(&atoms)));
    let old = "dir_old";
    let new = atoms.intern("dir_new");
    let parked = parked_table(&reg, &atoms, old, TableType::Set);
    let old_atom = atom(&atoms, old);
    let (inserter, release) = park_under_read_lock(&parked);

    // Rename queues for exclusive access first, then a second rename queues
    // behind it having resolved the name that is still current.
    let renamer = {
        let (reg, handle) = (Arc::clone(&reg), parked.handle);
        thread::spawn(move || {
            let mut region = RegionOwner::with_capacity(1024, 256);
            region
                .with_heap_mut(|h| reg.rename_table(h, pid(PARK_OWNER), handle, new))
                .expect("heap mut")
                .0
                .expect("the first queued rename commits")
        })
    };
    thread::sleep(Duration::from_millis(150));
    let second = {
        let (atoms, reg) = (Arc::clone(&atoms), Arc::clone(&reg));
        thread::spawn(move || {
            let mut vm = TestVm::new_unlocked();
            vm.atoms = atoms;
            vm.ets = reg;
            vm.call(pid(PARK_OWNER), "rename", 2, |_, a| {
                vec![old_atom, atom(a, "dir_elsewhere")]
            })
        })
    };
    thread::sleep(Duration::from_millis(150));
    release.send(()).unwrap();
    join_within(inserter, "the lock holder");
    join_within(renamer, "rename");
    let res = join_within(second, "the second rename");
    assert!(
        matches!(res, Err(BifErr::BadArg)),
        "ets:rename/2 acted on the table through its retired name: {res:?}"
    );
    assert_eq!(parked.table.name_atom(), new, "the table kept its new name");

    // Deleting by the retired name is refused where the directory is mutated.
    let mut vm = TestVm::new_unlocked();
    vm.atoms = Arc::clone(&atoms);
    vm.ets = Arc::clone(&reg);
    let res = vm.call(pid(PARK_OWNER), "delete", 1, |_, _| vec![old_atom]);
    assert!(matches!(res, Err(BifErr::BadArg)), "{res:?}");
    let mut region = RegionOwner::with_capacity(256, 0);
    let survivor = region
        .with_heap_mut(|h| reg.resolve_table(h, RawWord::atom(new)).is_some())
        .unwrap()
        .0;
    assert!(
        survivor,
        "delete/1 by the retired name left the table alone"
    );
}

#[test]
fn restore_keys_write_concurrency_on_creation_time_privacy() {
    use dreamvm_ets::WriteConcurrency;

    let _mem_guard = TEST_MEM_RWLOCK.read().unwrap();
    let atoms = Arc::new(AtomTable::with_bootstrap());
    let reg = CoreEtsRegistry::with_atoms(Arc::clone(&atoms));
    let mut region = RegionOwner::with_capacity(4096, 1024);
    let owner = pid(61);
    let create = |region: &mut RegionOwner, name: &str| {
        region
            .with_heap_mut(|h| {
                reg.create_table(
                    h,
                    &atoms,
                    owner,
                    atoms.intern(name),
                    dreamvm_ets::CoreEtsCreateOptions {
                        access: AccessMode::Public,
                        write_concurrency: WriteConcurrency::ExplicitLocks(200),
                        ..Default::default()
                    },
                    None,
                )
                .unwrap()
            })
            .unwrap()
            .0
    };

    // A table created public that is private only now keeps its explicit locks.
    let (late_private, handle) = create(&mut region, "late_private");
    region
        .with_heap_mut(|h| {
            let opt = h.alloc_tuple2(atom(&atoms, "protection"), atom(&atoms, "private"));
            reg.setopts_in_heap(h, &atoms, owner, handle, opt, None)
                .unwrap();
        })
        .unwrap();
    assert_eq!(late_private.access(), AccessMode::Private);
    assert!(!late_private.is_backend_private());
    assert_eq!(
        late_private.write_concurrency(),
        WriteConcurrency::ExplicitLocks(128)
    );

    // A table created private never has explicit locks; an image that claims
    // both is read as the private table it says it is.
    let (_forged, _) = create(&mut region, "forged_private");

    let (next_id, mut snaps) = reg.export_boot_snapshot();
    let forged = snaps.last_mut().expect("the forged table's snapshot");
    assert!(!forged.initial_private);
    forged.initial_private = true;
    let restored = CoreEtsRegistry::with_atoms(Arc::clone(&atoms));
    restored.restore_boot_snapshot(next_id, snaps).unwrap();
    let tables = restored.tables();
    let find = |name: &str| {
        tables
            .iter()
            .find(|t| t.name_atom() == atoms.intern(name))
            .unwrap_or_else(|| panic!("restored table {name}"))
    };

    let late = find("late_private");
    assert_eq!(late.access(), AccessMode::Private);
    assert!(!late.is_backend_private());
    assert_eq!(
        late.write_concurrency(),
        WriteConcurrency::ExplicitLocks(128),
        "creation-time publicity keeps the explicit locks across a later `private`"
    );
    assert_eq!(late.inner().lock_count(), 128);

    let forged = find("forged_private");
    assert!(forged.is_backend_private());
    assert_eq!(
        forged.write_concurrency(),
        WriteConcurrency::Off,
        "a creation-time private table reports no explicit locks"
    );
    assert_eq!(
        forged.inner().lock_count(),
        1,
        "and allocates only the private backend's lock"
    );
}

#[test]
fn snapshot_keeps_the_deleted_key_anchors_of_a_fixed_hash_traversal() {
    // Twelve small integer keys and three 128-byte (reference-counted) binary
    // keys, so a restore has to rebuild boxed anchors and several of them share
    // a shard while the live rows around them are rehashed.
    fn key(h: &mut HeapMut<'_>, i: i64) -> RawWord {
        if i <= 12 {
            RawWord::small(i)
        } else {
            let byte = b'a' + u8::try_from(i).unwrap();
            dreamvm_core_heap::binary::alloc_binary_raw(h, &[byte; 128])
        }
    }
    const DELETED: [i64; 5] = [3, 7, 13, 11, 14];

    let mut vm = TestVm::new();
    let owner = pid(64);
    for ty in ["set", "bag", "duplicate_bag"] {
        let tab = vm
            .call(owner, "new", 2, |h, a| {
                vec![
                    atom(a, "fixed_tab"),
                    list(h, &[atom(a, ty), atom(a, "public"), atom(a, "named_table")]),
                ]
            })
            .unwrap();
        for k in 1..=15_i64 {
            vm.call(owner, "insert", 2, |h, _| {
                let key = key(h, k);
                vec![tab, h.alloc_tuple2(key, RawWord::small(k))]
            })
            .unwrap();
        }
        vm.call(owner, "safe_fixtable", 2, |_, _| {
            vec![tab, RawWord::atom(ATOM_TRUE)]
        })
        .unwrap();

        // A fixed traversal that deletes the keys it stands on can still step on.
        let mut deleted = Vec::new();
        for k in DELETED {
            let w = vm.inspect(|h, _| key(h, k));
            deleted.push(key_text(&mut vm, w));
            vm.call(owner, "delete", 2, |h, _| vec![tab, key(h, k)])
                .unwrap();
            vm.call(owner, "next", 2, |h, _| vec![tab, key(h, k)])
                .expect("the live table resumes from the deleted key");
        }
        let live: Vec<String> = (1..=15_i64)
            .filter(|k| !DELETED.contains(k))
            .map(|k| {
                let w = vm.inspect(|h, _| key(h, k));
                key_text(&mut vm, w)
            })
            .collect();

        let (next_id, snaps) = vm.ets.export_boot_snapshot();
        let restored = Arc::new(CoreEtsRegistry::with_atoms(Arc::clone(&vm.atoms)));
        restored.restore_boot_snapshot(next_id, snaps).unwrap();
        let live_registry = std::mem::replace(&mut vm.ets, restored);

        // The restored table rebuilds its slots, so it may order the keys after
        // an anchor differently; every traversal must still resume from every
        // anchor and reach the end through live keys only, each once.
        let end = vm.inspect(|_, a| atom(a, "$end_of_table"));
        let mut resumed_onto_live_keys = 0;
        for (k, name) in DELETED.iter().zip(&deleted) {
            let mut seen: Vec<String> = Vec::new();
            let mut at = key_step(&mut vm, owner, tab, |h| key(h, *k), ty, name);
            while at != end {
                let text = key_text(&mut vm, at);
                assert!(
                    live.contains(&text) && !seen.contains(&text),
                    "{ty}: resuming from {name} reached {text} after {seen:?}; live {live:?}"
                );
                seen.push(text);
                at = key_step(&mut vm, owner, tab, |_| at, ty, name);
            }
            resumed_onto_live_keys += seen.len();
        }
        assert!(
            resumed_onto_live_keys > 0,
            "{ty}: no anchor resumed onto a live key"
        );

        // A traversal from the start visits exactly the live keys.
        let mut seen: Vec<String> = Vec::new();
        let mut at = vm.call(owner, "first", 1, |_, _| vec![tab]).unwrap();
        while at != end {
            seen.push(key_text(&mut vm, at));
            assert!(seen.len() <= live.len(), "{ty}: the traversal does not end");
            at = vm
                .call(owner, "next", 2, |_, _| vec![tab, at])
                .unwrap_or_else(|e| panic!("{ty}: next failed: {e:?}"));
        }
        seen.sort();
        let mut expected = live.clone();
        expected.sort();
        assert_eq!(seen, expected, "{ty}");

        // The anchors are the traversal's, not rows: the table still holds the live ones.
        let size = vm
            .call(owner, "info", 2, |_, a| vec![tab, atom(a, "size")])
            .unwrap();
        assert_eq!(size, RawWord::small(live.len() as i64), "{ty}");

        vm.call(owner, "safe_fixtable", 2, |_, _| {
            vec![tab, RawWord::atom(ATOM_FALSE)]
        })
        .unwrap();
        vm.call(owner, "delete", 1, |_, _| vec![tab]).unwrap();
        vm.ets = live_registry;
        vm.call(owner, "delete", 1, |_, _| vec![tab]).unwrap();
    }
}

#[test]
fn restore_rejects_a_deleted_key_anchor_that_collides_with_a_live_row() {
    let mut vm = TestVm::new();
    let owner = pid(64);
    let make = |vm: &mut TestVm, name: &str, keys: &[i64]| {
        let tab = vm
            .call(owner, "new", 2, |h, a| {
                vec![
                    atom(a, name),
                    list(
                        h,
                        &[atom(a, "set"), atom(a, "public"), atom(a, "named_table")],
                    ),
                ]
            })
            .unwrap();
        for &k in keys {
            vm.call(owner, "insert", 2, |h, _| {
                vec![tab, h.alloc_tuple2(RawWord::small(k), RawWord::small(k))]
            })
            .unwrap();
        }
        tab
    };
    let fixed = make(&mut vm, "anchored", &[1, 2, 3]);
    vm.call(owner, "safe_fixtable", 2, |_, _| {
        vec![fixed, RawWord::atom(ATOM_TRUE)]
    })
    .unwrap();
    vm.call(owner, "delete", 2, |_, _| vec![fixed, RawWord::small(2)])
        .unwrap();
    make(&mut vm, "donor", &[2]);

    let (next_id, mut snaps) = vm.ets.export_boot_snapshot();
    let donor = snaps.iter().position(|s| s.rows.len() == 1).unwrap();
    let live_two = snaps[donor].rows[0].clone();
    let anchored = 1 - donor;
    assert!(
        snaps[anchored]
            .rows
            .iter()
            .any(dreamvm_core_heap::ets_full::EtsTable::is_fixed_anchor_row)
    );
    snaps[anchored].rows.push(live_two);

    let restored = CoreEtsRegistry::with_atoms(Arc::clone(&vm.atoms));
    assert!(
        restored.restore_boot_snapshot(next_id, snaps).is_err(),
        "a tombstone must not overwrite a live row"
    );
}

/// A key's identity: the integer, or the first byte of a binary key.
fn key_text(vm: &mut TestVm, w: RawWord) -> String {
    if let Some(n) = w.as_small() {
        return n.to_string();
    }
    vm.region
        .with_turn_read(w, |read, root| {
            let view = dreamvm_core_heap::binary::read_binary(read, root)
                .expect("a key is an integer or a whole-byte binary");
            assert_eq!(view.as_slice().len(), 128);
            format!("bin{}", view.as_slice()[0])
        })
        .expect("read scope over the key")
}

/// `ets:next(Tab, Key)` with the key `build` makes.
fn key_step(
    vm: &mut TestVm,
    owner: RawWord,
    tab: RawWord,
    build: impl FnOnce(&mut HeapMut<'_>) -> RawWord,
    ty: &str,
    from: &str,
) -> RawWord {
    vm.call(owner, "next", 2, |h, _| vec![tab, build(h)])
        .unwrap_or_else(|e| panic!("{ty}: the restored table lost the anchor {from}: {e:?}"))
}

#[test]
fn ordered_select_with_a_sparse_match_yields_between_rounds() {
    use dreamvm_core_bif::yielding::{BifColdOutcome, CoreYieldStep, take_pending_cold_outcome};
    use dreamvm_core_heap::cold_resources::ColdResourceTable;

    let mut vm = TestVm::new();
    let owner = pid(65);
    let tab = vm
        .call(owner, "new", 2, |h, a| {
            vec![
                atom(a, "sparse_tab"),
                list(
                    h,
                    &[
                        atom(a, "ordered_set"),
                        atom(a, "public"),
                        atom(a, "named_table"),
                    ],
                ),
            ]
        })
        .unwrap();
    // 2,999 rows that cannot match, then the only one that can.
    const ROWS: i64 = 3_000;
    for k in 1..=ROWS {
        vm.call(owner, "insert", 2, |h, a| {
            let tag = atom(a, if k == ROWS { "hit" } else { "miss" });
            vec![tab, h.alloc_tuple2(RawWord::small(k), tag)]
        })
        .unwrap();
    }

    let atoms = Arc::clone(&vm.atoms);
    let ets = Arc::clone(&vm.ets);
    let (outcome, overflow) = vm
        .region
        .with_bif_ctx(|ctx: &mut BifCtx<'_>| {
            let head = ctx
                .heap
                .alloc_tuple2(atom(&atoms, "_"), atom(&atoms, "hit"));
            let body = list(&mut ctx.heap, &[atom(&atoms, "$_")]);
            let clause = ctx.heap.alloc_tuple(&[head, RawWord::nil(), body]);
            let spec = list(&mut ctx.heap, &[clause]);
            let args =
                [tab, spec, RawWord::small(1)].map(|w| BifVal::from_raw_unchecked_call(BIF_RAW, w));
            let mut env = CoreEtsBifEnv {
                ctx,
                self_pid: owner,
                atoms: &atoms,
                ets: &ets,
                cold: dreamvm_core_bif::registry::fallback_resource_table(),
                is_process_alive: None,
                on_transfer: None,
                on_self_message: None,
                scheduler_count: 1,
            };
            let ret = lookup_direct_bif("select", 3)(&mut env, &args);
            assert!(
                ret.is_cold_outcome(),
                "a limit of 1 does not bound the scan: the first 1,000 rows have no match, \
                 so the call gives the scheduler back instead of walking the table"
            );
            let Some(pending) = take_pending_cold_outcome() else {
                panic!("a stashed yield");
            };
            let BifColdOutcome::Yield {
                mut work,
                mut roots,
            } = *pending
            else {
                panic!("the ordered page yields as a cooperative BIF");
            };

            // A runnable peer gets the processor after the first round and after
            // every slice that follows it: no slice walks more than one round.
            let mut resources = ColdResourceTable::new();
            let mut slices = 0;
            let result = loop {
                slices += 1;
                assert!(slices <= 4, "the scan ends within its three rounds");
                match work.step(env.ctx, &atoms, &mut resources, &mut roots, 4_000) {
                    CoreYieldStep::BudgetExhausted { reductions }
                    | CoreYieldStep::Yielded { reductions } => {
                        assert!(
                            (1..=1_000).contains(&reductions),
                            "a slice is billed by the objects it evaluated: {reductions}"
                        );
                    }
                    CoreYieldStep::Complete { result, reductions } => {
                        // The last round's objects, plus building the one-row list.
                        assert!((1..=1_001).contains(&reductions), "{reductions}");
                        break result;
                    }
                    _ => panic!("the scan neither failed nor declined"),
                }
            };
            assert_eq!(
                slices, 2,
                "rows 1,001..2,000 yield; rows 2,001..3,000 finish"
            );
            decode_term(&env.ctx.heap, &atoms, result)
        })
        .expect("bif ctx");
    assert!(overflow.is_none());
    assert!(
        outcome.starts_with("{[{3000,hit}],{"),
        "the page holds the one match and a continuation: {outcome}"
    );
}

#[test]
fn a_parked_ordered_scan_rechecks_read_access_on_every_slice() {
    use dreamvm_core_bif::yielding::{BifColdOutcome, CoreYieldStep, take_pending_cold_outcome};
    use dreamvm_core_heap::cold_resources::ColdResourceTable;

    let mut vm = TestVm::new();
    let (owner, reader) = (pid(66), pid(67));
    let tab = vm
        .call(owner, "new", 2, |h, a| {
            vec![
                atom(a, "revoked_tab"),
                list(
                    h,
                    &[
                        atom(a, "ordered_set"),
                        atom(a, "protected"),
                        atom(a, "named_table"),
                    ],
                ),
            ]
        })
        .unwrap();
    for k in 1..=3_000_i64 {
        vm.call(owner, "insert", 2, |h, a| {
            vec![tab, h.alloc_tuple2(RawWord::small(k), atom(a, "miss"))]
        })
        .unwrap();
    }

    let atoms = Arc::clone(&vm.atoms);
    let ets = Arc::clone(&vm.ets);
    let (outcome, overflow) = vm
        .region
        .with_bif_ctx(|ctx: &mut BifCtx<'_>| {
            let head = ctx
                .heap
                .alloc_tuple2(atom(&atoms, "_"), atom(&atoms, "hit"));
            let body = list(&mut ctx.heap, &[atom(&atoms, "$_")]);
            let clause = ctx.heap.alloc_tuple(&[head, RawWord::nil(), body]);
            let spec = list(&mut ctx.heap, &[clause]);
            let args =
                [tab, spec, RawWord::small(1)].map(|w| BifVal::from_raw_unchecked_call(BIF_RAW, w));
            let mut env = CoreEtsBifEnv {
                ctx,
                self_pid: reader,
                atoms: &atoms,
                ets: &ets,
                cold: dreamvm_core_bif::registry::fallback_resource_table(),
                is_process_alive: None,
                on_transfer: None,
                on_self_message: None,
                scheduler_count: 1,
            };
            // A protected table is readable by anyone: the scan starts.
            let ret = lookup_direct_bif("select", 3)(&mut env, &args);
            assert!(ret.is_cold_outcome(), "the first round parks the scan");
            let Some(pending) = take_pending_cold_outcome() else {
                panic!("a stashed yield");
            };
            let BifColdOutcome::Yield {
                mut work,
                mut roots,
            } = *pending
            else {
                panic!("the ordered page yields as a cooperative BIF");
            };

            // The owner makes the table private between two slices.
            {
                let protection = atom(&atoms, "protection");
                let private = atom(&atoms, "private");
                let opt = env.ctx.heap.alloc_tuple2(protection, private);
                let args = [tab, opt].map(|w| BifVal::from_raw_unchecked_call(BIF_RAW, w));
                let mut owner_env = CoreEtsBifEnv {
                    ctx: &mut *env.ctx,
                    self_pid: owner,
                    atoms: &atoms,
                    ets: &ets,
                    cold: dreamvm_core_bif::registry::fallback_resource_table(),
                    is_process_alive: None,
                    on_transfer: None,
                    on_self_message: None,
                    scheduler_count: 1,
                };
                let ret = lookup_direct_bif("setopts", 2)(&mut owner_env, &args);
                assert!(!ret.is_err(), "the owner may change the protection");
            }

            let mut resources = ColdResourceTable::new();
            match work.step(env.ctx, &atoms, &mut resources, &mut roots, 4_000) {
                CoreYieldStep::Failed { err, .. } => {
                    assert!(matches!(err, dreamvm_core_bif::BifErr::BadArg), "{err:?}");
                }
                _ => panic!("the resumed slice must fail once the table is private"),
            }
            dreamvm_core_bif::registry::take_error_cause()
        })
        .expect("bif ctx");
    assert!(overflow.is_none());
    assert_eq!(outcome, Some("access"));
}
