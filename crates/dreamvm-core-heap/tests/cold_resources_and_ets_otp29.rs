#![forbid(unsafe_code)]
#![allow(missing_docs, clippy::missing_errors_doc, clippy::missing_panics_doc)]

use std::process::Command;
use std::sync::atomic::{AtomicI64, AtomicU64, AtomicUsize, Ordering as AtomicOrd};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use dreamvm_core_heap::binary::{alloc_binary_raw, sub_binary_slice_raw, sub_bitstring_slice_raw};
use dreamvm_core_heap::cold_resources::{
    BytePinSlab, ColdHandleId, ColdKind, ColdResourceTable, MagicRefPayload, PinnedBin,
    ResourceArc, ResourceMonitor, SharedColdResourceTable, alloc_untracked_cold_handle_in_heap,
    read_cold_handle, read_cold_handle_in_heap,
};
use dreamvm_core_heap::compare::beam_eq_exact_in_heap;
use dreamvm_core_heap::etf_wire::{EtfEncodeOpts, VmIdentity, encode_etf_v131};
use dreamvm_core_heap::ets_full::{
    CounterOp, EtsTable, EtsTableOptions, EtsTableType, EtsWriteConcurrency, WalkFrom,
    hash_term_exact,
};
use dreamvm_core_heap::flatmap::alloc_flatmap_pairs_raw;
use dreamvm_core_heap::hamt::map_put_raw;
use dreamvm_core_heap::match_spec::{CompiledMatchSpec, LocalProcess};
use dreamvm_core_heap::{AllocCategory, Binary, Ets, HeapErr, HeapMut, Processes, RegionOwner};
use dreamvm_core_word::{
    ATOM_EXIT_UPPER, ATOM_FALSE, ATOM_OK, ATOM_TRUE, AtomTable, NodeIdentityTable, RawWord,
    SMALL_MAX, TAG_OVERFLOW, decode_vm_local_ref_id,
};

static ORIGIN_LOCK: Mutex<()> = Mutex::new(());

fn run_erl(eval: &str) -> String {
    let otp = dreamvm_test_toolchain::OtpInstallation::discover()
        .expect("pinned OTP installation required");
    otp.require_canonical_beam()
        .expect("canonical C BEAM required");
    let erl = otp.executable("erl").expect("erl executable");
    let mut cmd = Command::new(erl);
    cmd.current_dir(std::env::temp_dir())
        .args([
            "-noshell",
            "-eval",
            eval,
            "-s",
            "init",
            "stop",
            "-env",
            "ERL_CRASH_DUMP",
            "/dev/null",
        ])
        .stdin(std::process::Stdio::null());
    let out = dreamvm_test_toolchain::output_bounded(&mut cmd, Duration::from_secs(10));
    assert!(
        out.status.success(),
        "erl failed: stdout={} stderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

#[test]
fn ets_partial_bound_stops_at_a_nested_wildcard() {
    let _guard = ORIGIN_LOCK.lock().unwrap();
    let expected = run_erl(
        "T = ets:new(t, [ordered_set]), \
         ets:insert(T, [{{{1,1},2},1}, {{{1,2},0},2}, {{{1,3},2},3}]), \
         MS = [{{{{1,'_'},2},'$1'},[],['$1']}], \
         io:format(\"~w\", [{ets:select(T, MS), ets:select_reverse(T, MS)}]).",
    );
    let atoms = Arc::new(AtomTable::with_bootstrap());
    let mut owner = RegionOwner::with_capacity(256, 0);
    owner
        .with_heap_mut(|heap| {
            let prefix = heap.alloc_tuple2(RawWord::small(1), RawWord::atom(atoms.intern("_")));
            let pattern = heap.alloc_tuple2(prefix, RawWord::small(2));
            let var = RawWord::atom(atoms.intern("$1"));
            let head = heap.alloc_tuple2(pattern, var);
            let body = heap.alloc_cons(var, RawWord::nil());
            let clause = heap.alloc_tuple(&[head, RawWord::nil(), body]);
            let spec = heap.alloc_cons(clause, RawWord::nil());
            let spec = CompiledMatchSpec::compile_from_heap(heap, &atoms, spec).unwrap();
            for write_concurrency in [EtsWriteConcurrency::Off, EtsWriteConcurrency::On] {
                let table = EtsTable::with_options(
                    EtsTableType::OrderedSet,
                    1,
                    Some(Arc::clone(&atoms)),
                    EtsTableOptions {
                        write_concurrency,
                        ..EtsTableOptions::default()
                    },
                )
                .unwrap();
                for (i, suffix) in [(1, 2), (2, 0), (3, 2)] {
                    let inner = heap.alloc_tuple2(RawWord::small(1), RawWord::small(i));
                    let key = heap.alloc_tuple2(inner, RawWord::small(suffix));
                    let row = heap.alloc_tuple2(key, RawWord::small(i));
                    table.insert_in_heap(heap, row).unwrap();
                }
                let [forward, backward] = [false, true].map(|reverse| {
                    let (mut found, mut got) = (Vec::new(), 0);
                    table
                        .ordered_select_walk(
                            heap,
                            &spec,
                            &NO_PROCESS,
                            WalkFrom::PartlyBound(pattern),
                            reverse,
                            Some(pattern),
                            0,
                            usize::MAX,
                            Some(&mut found),
                            &mut got,
                        )
                        .unwrap();
                    found
                        .into_iter()
                        .map(|word| word.as_small().unwrap().to_string())
                        .collect::<Vec<_>>()
                        .join(",")
                });
                assert_eq!(format!("{{[{forward}],[{backward}]}}"), expected);
            }
        })
        .unwrap();
}

#[test]
fn ets_repeated_element_updates_keep_only_the_last_value() {
    let _guard = ORIGIN_LOCK.lock().unwrap();
    let expected = run_erl(
        "T = ets:new(t, [set]), ets:insert(T, {1,0}), \
         ets:update_element(T, 1, [{2,binary:copy(<<42>>,256)},{2,7}]), \
         io:format(\"~w\", [ets:lookup_element(T, 1, 2)]).",
    );
    let table = EtsTable::new(EtsTableType::Set, 1).unwrap();
    let mut owner = RegionOwner::with_capacity(256, 0);
    owner
        .with_heap_mut(|heap| {
            let key = RawWord::small(1);
            let row = heap.alloc_tuple2(key, RawWord::small(0));
            table.insert_in_heap(heap, row).unwrap();
            let binary = alloc_binary_raw(heap, &[42; 256]);
            assert!(
                table
                    .update_element_in_heap(heap, key, &[(2, binary), (2, RawWord::small(7))])
                    .unwrap()
            );
            let value = table.lookup_element_in_heap(heap, key, 2).unwrap();
            assert_eq!(value.as_small().unwrap().to_string(), expected);
            assert!(table.export_rows()[0].shared_bins.is_empty());
        })
        .unwrap();
}

/// These specs use neither `{self}` nor `node()`.
const NO_PROCESS: LocalProcess = LocalProcess {
    self_pid: RawWord::nil(),
    node: 0,
};

#[test]
fn cold_resource_table_handles_downcast_magic_ref_and_cr8_1500_chain_plus_panic_isolation() {
    let _guard = ORIGIN_LOCK.lock().unwrap();
    let base_proc = Processes::live_bytes();
    let base_bin = Binary::live_bytes();

    #[derive(Debug, PartialEq)]
    struct SocketState {
        fd: i32,
        label: String,
    }

    #[derive(Debug)]
    struct OtherType(#[allow(dead_code)] u64);

    // 1. Generational ColdHandleId + HDR_COLD_HANDLE roundtrip + downcast + monitors + MagicRef
    {
        let mut tbl = ColdResourceTable::new();
        let id_u64 = tbl.alloc_resource(0xCAFE_BABEu64);
        assert_eq!(id_u64.kind, ColdKind::Resource);
        assert_ne!(id_u64.generation, 0);

        let id_sock = tbl.alloc_resource(SocketState {
            fd: 17,
            label: "tcp".to_owned(),
        });
        assert_eq!(
            tbl.get_handle::<SocketState>(id_sock),
            Some(&SocketState {
                fd: 17,
                label: "tcp".to_owned()
            })
        );
        assert_eq!(
            tbl.get_probe(id_u64.slot_idx, id_u64.generation),
            Some(&0xCAFE_BABEu64)
        );
        assert!(
            tbl.get::<OtherType>(id_u64.slot_idx, id_u64.generation)
                .is_none()
        );
        assert!(tbl.get_any(id_u64.slot_idx, id_u64.generation).is_some());

        // Encode/decode HDR_COLD_HANDLE (0x5D) on HeapMut (Young + OverflowScratch) and TurnRead
        let mut owner = RegionOwner::with_capacity(4, 16);
        let (handle_raw, _) = owner
            .with_heap_mut(|heap| alloc_untracked_cold_handle_in_heap(heap, id_sock))
            .unwrap();
        let _ = owner
            .with_heap_mut(|heap| {
                assert_eq!(read_cold_handle_in_heap(heap, handle_raw), Some(id_sock));
            })
            .unwrap();
        owner
            .with_turn_read(handle_raw, |read, bw| {
                assert_eq!(read_cold_handle(read, bw), Some(id_sock));
            })
            .unwrap();

        let mut tiny_owner = RegionOwner::with_capacity(1, 16);
        let (spilled_handle, _ov) = tiny_owner
            .with_heap_mut(|heap| {
                let h = alloc_untracked_cold_handle_in_heap(heap, id_sock);
                assert_eq!(h.tag(), TAG_OVERFLOW);
                assert_eq!(read_cold_handle_in_heap(heap, h), Some(id_sock));
                h
            })
            .unwrap();
        assert_eq!(spilled_handle.tag(), TAG_OVERFLOW);

        // Monitor + retire + slot reuse bumps generation
        let mon = ResourceMonitor {
            pid_raw: RawWord::pid(9, 1),
            ref_raw: RawWord::small(777),
        };
        assert!(tbl.add_monitor(id_u64.slot_idx, id_u64.generation, mon));
        assert!(tbl.retire_handle(id_u64));
        assert!(tbl.get::<u64>(id_u64.slot_idx, id_u64.generation).is_none());
        assert_eq!(tbl.pending_count(), 1);

        let reused = tbl.alloc_resource(999u64);
        assert_eq!(reused.slot_idx, id_u64.slot_idx);
        let expected_next = match id_u64.generation.wrapping_add(1) {
            0 => 1,
            n => n,
        };
        assert_eq!(reused.generation, expected_next);
        assert!(tbl.get::<u64>(id_u64.slot_idx, id_u64.generation).is_none());
        assert_eq!(
            tbl.get::<u64>(reused.slot_idx, reused.generation),
            Some(&999)
        );

        // MagicRef variants (`Counters`, `Atomics`, `PersistentTerm`, `Alias`)
        let c_id = tbl.alloc_magic_ref(MagicRefPayload::Counters(Arc::from([
            AtomicI64::new(10),
            AtomicI64::new(-5),
        ])));
        let a_id = tbl.alloc_magic_ref(MagicRefPayload::Atomics {
            words: Arc::from([AtomicU64::new(42)]),
            signed: false,
        });
        assert_eq!(c_id.kind, ColdKind::MagicRef);
        assert!(matches!(
            tbl.get_magic_ref(c_id.slot_idx, c_id.generation),
            Some(MagicRefPayload::Counters(_))
        ));
        assert!(matches!(
            tbl.get_magic_ref(a_id.slot_idx, a_id.generation),
            Some(MagicRefPayload::Atomics { signed: false, .. })
        ));
        assert!(tbl.retire_handle(c_id));
        assert!(tbl.retire_handle(a_id));

        let stats = tbl.drain_finalizers();
        assert_eq!(stats.drained_resources, 1);
        assert_eq!(stats.drained_magic_refs, 2);
        assert_eq!(stats.panicked_destructors, 0);
        assert_eq!(stats.demonitored, vec![mon]);
    }

    // 2. CR-8: 1,500-deep recursive linked resource chain drains iteratively in O(1) stack space,
    //    AND panicking destructors never abort sibling destructors, monitors, or slot reclamation!
    {
        let table = Arc::new(SharedColdResourceTable::new());
        let dtor_runs = Arc::new(AtomicUsize::new(0));
        let drop_runs = Arc::new(AtomicUsize::new(0));

        struct ChainPayload {
            drops: Arc<AtomicUsize>,
        }
        impl Drop for ChainPayload {
            fn drop(&mut self) {
                self.drops.fetch_add(1, AtomicOrd::SeqCst);
            }
        }

        const CHAIN_LEN: usize = 1500;
        // Terms would hold this custody; the chain retires each child explicitly instead.
        let mut custodies = Vec::with_capacity(CHAIN_LEN);
        let mut next_id: Option<ColdHandleId> = None;
        for i in 0..CHAIN_LEN {
            let tbl_ref = Arc::clone(&table);
            let runs_ref = Arc::clone(&dtor_runs);
            let child = next_id;
            let panic_here = i == 750 || i == 1499;
            let cold = table.alloc_resource_with_dtor(
                ChainPayload {
                    drops: Arc::clone(&drop_runs),
                },
                move |_| {
                    runs_ref.fetch_add(1, AtomicOrd::SeqCst);
                    if let Some(cid) = child {
                        assert!(tbl_ref.retire_handle(cid));
                    }
                    if panic_here {
                        panic!("simulated CR-8 destructor panic at node {i}");
                    }
                },
            );
            next_id = Some(cold.id());
            custodies.push(cold);
        }

        // Attach a monitor to the panicking head node (1499); the drain must demonitor
        // exactly it while panicking destructors never abort monitors or siblings.
        let head = next_id.unwrap();
        let head_mon = ResourceMonitor {
            pid_raw: RawWord::pid(101, 1),
            ref_raw: RawWord::small(9001),
        };
        assert!(table.add_monitor(head.slot_idx, head.generation, head_mon));

        let sibling_runs = Arc::new(AtomicUsize::new(0));
        let s_runs = Arc::clone(&sibling_runs);
        let sib = table.alloc_resource_with_dtor(123u32, move |_| {
            s_runs.fetch_add(1, AtomicOrd::SeqCst);
        });

        // Retiring head must NOT run destructors while table is borrowed:
        assert!(table.retire_handle(head));
        assert!(table.retire_handle(sib.id()));
        assert_eq!(dtor_runs.load(AtomicOrd::SeqCst), 0);
        assert_eq!(drop_runs.load(AtomicOrd::SeqCst), 0);
        assert_eq!(table.live_count(), CHAIN_LEN - 1);

        // Drain iteratively without holding table locks!
        let stats = table.drain_finalizers();
        assert_eq!(dtor_runs.load(AtomicOrd::SeqCst), CHAIN_LEN);
        assert_eq!(drop_runs.load(AtomicOrd::SeqCst), CHAIN_LEN);
        assert_eq!(sibling_runs.load(AtomicOrd::SeqCst), 1);
        assert_eq!(stats.panicked_destructors, 2);
        assert_eq!(stats.drained_resources, (CHAIN_LEN - 2) + 1);
        assert_eq!(stats.demonitored, vec![head_mon]);
        assert_eq!(table.live_count(), 0);
        assert_eq!(table.pending_count(), 0);

        // Slots were reclaimed: allocating a new resource reuses existing slot capacity!
        let cap_before = table.slot_capacity();
        let reused = table.alloc_resource(42u64);
        assert_eq!(table.slot_capacity(), cap_before);
        assert!(table.retire_handle(reused.id()));
        let _ = table.drain_finalizers();

        // Dropping custody of explicitly retired slots retires nothing a second time.
        drop((custodies, sib, reused));
        assert_eq!(table.pending_count(), 0);
        assert_eq!(dtor_runs.load(AtomicOrd::SeqCst), CHAIN_LEN);
        assert_eq!(sibling_runs.load(AtomicOrd::SeqCst), 1);
    }

    assert_eq!(Processes::live_bytes(), base_proc);
    assert_eq!(Binary::live_bytes(), base_bin);
}

#[test]
fn byte_pin_slab_zero_copy_refc_and_unaligned_subbin_materialization_with_zero_leak() {
    let _guard = ORIGIN_LOCK.lock().unwrap();
    let base_proc = Processes::live_bytes();
    let base_bin = Binary::live_bytes();

    // Cross-check unaligned bitstring slice extraction against live OTP 29 erl!
    let erl_out = run_erl(
        "Bin = <<16#AA, 16#55, 16#F0, 16#0F, 16#12, 16#34>>, \
         <<_:3, Mid:3/binary, _:21>> = Bin, \
         io:format(\"~p\", [binary:bin_to_list(Mid)]), halt().",
    );
    assert_eq!(erl_out, "[82,175,128]");

    {
        let mut owner = RegionOwner::with_capacity(256, 256);
        let payload = [0xAAu8, 0x55, 0xF0, 0x0F, 0x12, 0x34];
        let large: Vec<u8> = (0u8..128).map(|i| i.wrapping_mul(3) ^ 0x5A).collect();

        let ((heap_bin, refc_bin, aligned_sub, unaligned_sub), _) = owner
            .with_heap_mut(|heap| {
                let hb = alloc_binary_raw(heap, &payload);
                let rb = alloc_binary_raw(heap, &large);
                let aligned = sub_binary_slice_raw(heap, rb, 16, 32).unwrap();
                // <<_:3, Mid:3/binary, _:21>> from `payload` (bit_offset = 3, bit_len = 24)
                let unaligned = sub_bitstring_slice_raw(heap, hb, 3, 24).unwrap();
                (hb, rb, aligned, unaligned)
            })
            .unwrap();

        let bin_after_owner = Binary::live_bytes();
        assert_eq!(bin_after_owner, base_bin + 128);

        let mut slab = BytePinSlab::new();
        // Empty BytePinSlab allocates 0 bytes in OriginAlloc<Binary>:
        assert_eq!(Binary::live_bytes(), bin_after_owner);

        owner
            .with_turn_read(refc_bin, |read, rb_bw| {
                let p_refc = slab.pin_bin_handle(read, rb_bw).unwrap();
                let p_aligned = slab.pin_bin_handle(read, read.brand(aligned_sub)).unwrap();
                assert!(matches!(p_refc, PinnedBin::BorrowedRefc { .. }));
                assert!(matches!(p_aligned, PinnedBin::BorrowedRefc { .. }));
                // Zero-copy RefcBin & aligned SubBin did NOT allocate any slab pages:
                assert_eq!(slab.page_count(), 0);
                assert_eq!(Binary::live_bytes(), bin_after_owner);

                let p_heap = slab.pin_bin_handle(read, read.brand(heap_bin)).unwrap();
                let p_unaligned = slab
                    .pin_bin_handle(read, read.brand(unaligned_sub))
                    .unwrap();
                assert!(matches!(p_heap, PinnedBin::Slab(_)));
                assert!(matches!(p_unaligned, PinnedBin::Slab(_)));
                assert!(slab.allocated_page_bytes() > 0);
                assert_eq!(
                    Binary::live_bytes(),
                    bin_after_owner + slab.allocated_page_bytes()
                );

                // All 4 `&'call [u8]` slices live simultaneously with 0 unsafe!
                let s_refc = slab.resolve_bin(read, p_refc).unwrap();
                let s_aligned = slab.resolve_bin(read, p_aligned).unwrap();
                let s_heap = slab.resolve_bin(read, p_heap).unwrap();
                let s_unaligned = slab.resolve_bin(read, p_unaligned).unwrap();

                assert_eq!(s_refc, &large[..]);
                assert_eq!(s_aligned, &large[16..48]);
                assert_eq!(s_heap, &payload[..]);
                assert_eq!(s_unaligned, &[82, 175, 128]);
            })
            .unwrap();

        drop(slab);
        assert_eq!(Binary::live_bytes(), bin_after_owner);
    }

    assert_eq!(Processes::live_bytes(), base_proc);
    assert_eq!(Binary::live_bytes(), base_bin);
}

fn collect_list_words(heap: &HeapMut<'_>, mut list: RawWord) -> Vec<RawWord> {
    let mut out = Vec::new();
    while !list.is_nil() {
        let pair = heap.object_tail(list, dreamvm_core_word::TAG_CONS).unwrap();
        out.push(pair[0]);
        list = pair[1];
    }
    out
}

#[test]
fn ets_full_4_modes_and_1_vs_1_0_and_navigation_match_otp29_erl() {
    let _guard = ORIGIN_LOCK.lock().unwrap();
    let base_ets = Ets::live_bytes();

    // Live OTP 29 oracle check for Set, OrderedSet, Bag, DuplicateBag + 1 vs 1.0 + +0.0 vs -0.0 + nav
    let erl_out = run_erl(
        "S = ets:new(s, [set]), \
         ets:insert(S, [{1, a}, {1.0, b}, {0.0, c}, {-0.0, d}]), \
         OS = ets:new(os, [ordered_set]), \
         ets:insert(OS, [{3, c}, {1, a}, {1.0, b}, {2, x}, {0.0, z}, {-0.0, nz}]), \
         B = ets:new(b, [bag]), \
         ets:insert(B, [{1, a}, {1, a}, {1, b}, {1.0, a}]), \
         DB = ets:new(db, [duplicate_bag]), \
         ets:insert(DB, [{1, a}, {1, a}, {1, b}, {1.0, a}]), \
         io:format(\"~p|~p|~p|~p|~p|~p|~p\", [ \
           ets:info(S, size), \
           ets:tab2list(OS), \
           ets:lookup(B, 1), \
           ets:lookup_element(DB, 1, 2), \
           ets:first(OS), \
           ets:next(OS, 1.5), \
           ets:prev(OS, 2.5) \
         ]), halt().",
    );
    assert_eq!(
        erl_out,
        "4|[{-0.0,nz},{1.0,b},{2,x},{3,c}]|[{1,a},{1,b}]|[a,a,b]|-0.0|2|2"
    );

    {
        let atoms = Arc::new(AtomTable::with_bootstrap());
        let a_a = atoms.intern("a");
        let a_b = atoms.intern("b");
        let a_c = atoms.intern("c");
        let a_d = atoms.intern("d");
        let a_x = atoms.intern("x");
        let a_z = atoms.intern("z");
        let a_nz = atoms.intern("nz");

        let mut owner = RegionOwner::with_capacity(512, 256);

        // 1. Set: 1, 1.0, +0.0, -0.0 are 4 distinct keys!
        let set_tab = EtsTable::with_atoms(EtsTableType::Set, 1, Arc::clone(&atoms)).unwrap();
        owner
            .with_heap_mut(|heap| {
                for (k, v) in [
                    (RawWord::small(1), a_a),
                    (heap.alloc_float(1.0), a_b),
                    (heap.alloc_float(0.0), a_c),
                    (heap.alloc_float(-0.0), a_d),
                ] {
                    let row = heap.alloc_tuple2(k, RawWord::atom(v));
                    set_tab.insert_in_heap(heap, row).unwrap();
                }
                assert_eq!(set_tab.len(), 4);
                assert_eq!(
                    set_tab
                        .lookup_element_in_heap(heap, RawWord::small(1), 2)
                        .unwrap(),
                    RawWord::atom(a_a)
                );
                let f_one = heap.alloc_float(1.0);
                assert_eq!(
                    set_tab.lookup_element_in_heap(heap, f_one, 2).unwrap(),
                    RawWord::atom(a_b)
                );
                let f_pos0 = heap.alloc_float(0.0);
                let f_neg0 = heap.alloc_float(-0.0);
                assert_eq!(
                    set_tab.lookup_element_in_heap(heap, f_pos0, 2).unwrap(),
                    RawWord::atom(a_c)
                );
                assert_eq!(
                    set_tab.lookup_element_in_heap(heap, f_neg0, 2).unwrap(),
                    RawWord::atom(a_d)
                );
            })
            .unwrap();

        // 2. OrderedSet: 1 == 1.0 and +0.0 == -0.0 collide/overwrite; sorted order + navigation
        let os_tab = EtsTable::with_atoms(EtsTableType::OrderedSet, 1, Arc::clone(&atoms)).unwrap();
        owner
            .with_heap_mut(|heap| {
                for (k, v) in [
                    (RawWord::small(3), a_c),
                    (RawWord::small(1), a_a),
                    (heap.alloc_float(1.0), a_b),
                    (RawWord::small(2), a_x),
                    (heap.alloc_float(0.0), a_z),
                    (heap.alloc_float(-0.0), a_nz),
                ] {
                    let row = heap.alloc_tuple2(k, RawWord::atom(v));
                    os_tab.insert_in_heap(heap, row).unwrap();
                }
                assert_eq!(os_tab.len(), 4);
                let list = os_tab.tab2list_in_heap(heap);
                let rows = collect_list_words(heap, list);
                assert_eq!(rows.len(), 4);
                let vals: Vec<u32> = rows
                    .iter()
                    .map(|&r| {
                        heap.object_tail(r, dreamvm_core_word::TAG_TUPLE).unwrap()[2]
                            .as_atom()
                            .unwrap()
                    })
                    .collect();
                assert_eq!(vals, vec![a_nz, a_b, a_x, a_c]);

                // Navigation: first, next(1.5) -> 2, prev(2.5) -> 2, last -> 3, slot
                let first = os_tab.first_in_heap(heap).unwrap();
                let f_neg0 = heap.alloc_float(-0.0);
                assert!(
                    os_tab.lookup_element_in_heap(heap, first, 2).unwrap() == RawWord::atom(a_nz)
                );
                assert_eq!(
                    heap.object_tail(first, dreamvm_core_word::TAG_BOXED)
                        .unwrap()[1]
                        .0,
                    f_neg0.as_small().map_or_else(
                        || heap
                            .object_tail(f_neg0, dreamvm_core_word::TAG_BOXED)
                            .unwrap()[1]
                            .0,
                        |x| x as u64
                    )
                );
                let k15 = heap.alloc_float(1.5);
                let k25 = heap.alloc_float(2.5);
                assert_eq!(
                    os_tab.next_in_heap(heap, k15).unwrap(),
                    Some(RawWord::small(2))
                );
                assert_eq!(
                    os_tab.prev_in_heap(heap, k25).unwrap(),
                    Some(RawWord::small(2))
                );
                assert_eq!(os_tab.last_in_heap(heap), Some(RawWord::small(3)));
                assert!(os_tab.slot_in_heap(heap, 4).is_none());
            })
            .unwrap();

        // 3. Bag & DuplicateBag: insertion order, dedup vs keep duplicates, take, delete_object
        let bag = EtsTable::with_atoms(EtsTableType::Bag, 1, Arc::clone(&atoms)).unwrap();
        let dbag = EtsTable::with_atoms(EtsTableType::DuplicateBag, 1, Arc::clone(&atoms)).unwrap();
        owner
            .with_heap_mut(|heap| {
                let f1 = heap.alloc_float(1.0);
                for (k, v) in [
                    (RawWord::small(1), a_a),
                    (RawWord::small(1), a_a),
                    (RawWord::small(1), a_b),
                    (f1, a_a),
                ] {
                    let row1 = heap.alloc_tuple2(k, RawWord::atom(v));
                    let row2 = heap.alloc_tuple2(k, RawWord::atom(v));
                    bag.insert_in_heap(heap, row1).unwrap();
                    dbag.insert_in_heap(heap, row2).unwrap();
                }
                assert_eq!(bag.len(), 3);
                assert_eq!(dbag.len(), 4);

                let bag_list = bag
                    .lookup_element_in_heap(heap, RawWord::small(1), 2)
                    .unwrap();
                let bag_elems = collect_list_words(heap, bag_list);
                assert_eq!(bag_elems, vec![RawWord::atom(a_a), RawWord::atom(a_b)]);

                let dbag_list = dbag
                    .lookup_element_in_heap(heap, RawWord::small(1), 2)
                    .unwrap();
                let dbag_elems = collect_list_words(heap, dbag_list);
                assert_eq!(
                    dbag_elems,
                    vec![RawWord::atom(a_a), RawWord::atom(a_a), RawWord::atom(a_b)]
                );

                let taken_list = bag.take_in_heap(heap, RawWord::small(1));
                let taken = collect_list_words(heap, taken_list);
                assert_eq!(taken.len(), 2);
                // Both returned rows must be the exact `{1, a}` / `{1, b}` tuples, and the
                // surviving row must be the `{1.0, a}` one.
                let mut taken_values = Vec::new();
                for &row in &taken {
                    let tail = heap.object_tail(row, dreamvm_core_word::TAG_TUPLE).unwrap();
                    assert_eq!(tail[1], RawWord::small(1));
                    taken_values.push(tail[2]);
                }
                assert!(
                    taken_values.contains(&RawWord::atom(a_a))
                        && taken_values.contains(&RawWord::atom(a_b))
                        && taken_values[0] != taken_values[1],
                    "take must return the `a` and `b` rows for key 1, got {taken_values:?}"
                );
                assert_eq!(bag.len(), 1);
                let f_survivor = heap.alloc_float(1.0);
                let survivor = bag.lookup_element_in_heap(heap, f_survivor, 2).unwrap();
                assert_eq!(collect_list_words(heap, survivor), vec![RawWord::atom(a_a)]);
                assert_eq!(
                    bag.lookup_element_in_heap(heap, RawWord::small(1), 2),
                    Err(HeapErr::BadArg)
                );

                // delete_object removes one matching row and leaves the key's other row.
                let before_dbag = dbag.len();
                let victim = heap.alloc_tuple2(RawWord::small(1), RawWord::atom(a_b));
                assert_eq!(dbag.delete_object_in_heap(heap, victim).unwrap(), 1);
                assert_eq!(dbag.len(), before_dbag - 1);
                let dbag_after = dbag
                    .lookup_element_in_heap(heap, RawWord::small(1), 2)
                    .unwrap();
                let dbag_after_elems = collect_list_words(heap, dbag_after);
                assert_eq!(
                    dbag_after_elems,
                    vec![RawWord::atom(a_a), RawWord::atom(a_a)]
                );
                // A non-matching object deletes nothing.
                let absent = heap.alloc_tuple2(RawWord::small(1), RawWord::atom(a_x));
                assert_eq!(dbag.delete_object_in_heap(heap, absent).unwrap(), 0);
                assert_eq!(dbag.len(), before_dbag - 1);
            })
            .unwrap();
    }

    assert_eq!(Ets::live_bytes(), base_ets);
}

#[test]
fn ets_full_boxed_identity_structural_hash_and_tag_overflow_spill_survive_minor_gc() {
    let _guard = ORIGIN_LOCK.lock().unwrap();
    let base_ets = Ets::live_bytes();

    {
        let atoms = Arc::new(AtomTable::with_bootstrap());
        let k_a = RawWord::atom(atoms.intern("alpha"));
        let k_b = RawWord::atom(atoms.intern("beta"));
        let set_tab = EtsTable::with_atoms(EtsTableType::Set, 1, Arc::clone(&atoms)).unwrap();

        // Tiny Young heap (6 words) forces OverflowScratch spill on insert!
        let mut writer = RegionOwner::with_capacity(6, 64);
        let (spilled_row, writer_ov) = writer
            .with_heap_mut(|heap| {
                let big_key =
                    dreamvm_core_heap::bigint::from_i128(heap, (SMALL_MAX as i128) * 1000 + 7);
                let map_key = alloc_flatmap_pairs_raw(
                    heap,
                    &[(k_a, RawWord::small(11)), (k_b, RawWord::small(22))],
                )
                .unwrap();
                let bin_key = alloc_binary_raw(heap, b"structural-key-payload");
                let compound_key = heap.alloc_tuple(&[big_key, map_key, bin_key]);
                let ref_val = heap.alloc_local_ref(0x1234_5678);
                let big_bin = alloc_binary_raw(heap, &[0x9E; 96]);
                let pair_val = heap.alloc_tuple2(ref_val, big_bin);
                let row = heap.alloc_tuple2(compound_key, pair_val);
                set_tab.insert_in_heap(heap, row).unwrap();
                row
            })
            .unwrap();
        assert_eq!(spilled_row.tag(), TAG_OVERFLOW);
        assert!(writer_ov.is_some());

        // Run Minor GC on writer & drop OverflowScratch; ETS row must remain intact!
        let mut roots = [spilled_row];
        writer.collect_minor(&mut roots, writer_ov.as_ref());
        drop(writer_ov);

        // Build an equivalent key on a completely different RegionOwner (and using SubBin
        // over a RefcBin instead of HeapBin for `bin_key` AND a reverse-inserted FlatMap),
        // so the lookup witnesses structural reconstruction, key-order normalization, and
        // different binary representations rather than any map-representation change:
        // both sides stay two-entry FlatMaps.
        let mut reader = RegionOwner::with_capacity(256, 256);
        let ((lookup_key, ref_val_expected), _) = reader
            .with_heap_mut(|heap| {
                let big_key =
                    dreamvm_core_heap::bigint::from_i128(heap, (SMALL_MAX as i128) * 1000 + 7);
                let m0 = alloc_flatmap_pairs_raw(heap, &[]).unwrap();
                let m1 = map_put_raw(heap, None, m0, k_b, RawWord::small(22)).unwrap();
                let map_key = map_put_raw(heap, None, m1, k_a, RawWord::small(11)).unwrap();

                let mut outer = b"PREFIX-".to_vec();
                outer.extend_from_slice(b"structural-key-payload");
                outer.extend_from_slice(&[0u8; 64]); // forces RefcBin!
                let refc = alloc_binary_raw(heap, &outer);
                let sub_bin_key =
                    sub_binary_slice_raw(heap, refc, 7, b"structural-key-payload".len()).unwrap();

                let compound_key = heap.alloc_tuple(&[big_key, map_key, sub_bin_key]);
                let got_elem = set_tab
                    .lookup_element_in_heap(heap, compound_key, 2)
                    .unwrap();
                (compound_key, got_elem)
            })
            .unwrap();

        // Also verify structural hash matches across writer (Heap) vs reader (Heap with SubBin)
        let mut h1 = 0u64;
        let mut h2 = 0u64;
        writer
            .with_heap_mut(|h| {
                let k_w = h
                    .object_tail(roots[0], dreamvm_core_word::TAG_TUPLE)
                    .unwrap()[1];
                h1 = hash_term_exact(&*h, k_w, None);
            })
            .unwrap();
        reader
            .with_heap_mut(|h| {
                h2 = hash_term_exact(&*h, lookup_key, None);
            })
            .unwrap();
        assert_eq!(h1, h2);

        // Verify the read-back tuple content matches!
        reader
            .with_turn_read(ref_val_expected, |read, bw| {
                let e1 = read.tuple_element_1based(bw, 1).unwrap().raw();
                let e2 = read.tuple_element_1based(bw, 2).unwrap().raw();
                // The returned reference must decode to the minted id; comparing words
                // to themselves proves nothing about identity across owners.
                assert!(e1.is_direct_ptr());
                let space = read.space_slice(e1.0);
                let base = e1.ptr_index();
                assert_eq!(
                    decode_vm_local_ref_id(space[base].0, space[base + 1].0),
                    Some(0x1234_5678)
                );
                assert!(e2.is_direct_ptr());
                let view = dreamvm_core_heap::binary::read_binary(read, read.brand(e2)).unwrap();
                assert_eq!(view.as_slice(), &[0x9E; 96]);
            })
            .unwrap();
    }

    assert_eq!(Ets::live_bytes(), base_ets);
}

#[test]
fn ets_full_update_counter_bigint_thresholds_update_element_and_match_spec_otp29() {
    let _guard = ORIGIN_LOCK.lock().unwrap();
    let base_ets = Ets::live_bytes();

    // Verify DirectMatchSpec + update_counter against live OTP 29 erl
    let erl_out = run_erl(
        "T = ets:new(t, [set]), \
         ets:insert(T, [{a, 10, #{k => 100}}, {b, 25, #{k => 200}}, {c, 30, #{}}]), \
         S1 = lists:sort(ets:select(T, [{{'$1', '$2', '$3'}, [{is_integer, '$2'}, {'>', '$2', 15}, {'=:=', {map_get, k, '$3'}, 200}], [{{'$1', {'+', '$2', 1}}}]}])), \
         SC = ets:select_count(T, [{{'$1', '$2', '_'}, [{'>=', '$2', 10}, {'=<', '$2', 25}], [true]}]), \
         SD = ets:select_delete(T, [{{'$1', '$2', '_'}, [{'==', '$2', 30}], [true]}]), \
         ets:insert(T, {big, (1 bsl 59) - 1}), \
         U1 = ets:update_counter(T, big, {2, 5}), \
         U2 = ets:update_counter(T, big, {2, -10}), \
         U3 = ets:update_counter(T, a, {2, 15, 20, 0}), \
         U4 = ets:update_counter(T, a, {2, -5, 0, 99}), \
         io:format(\"~p|~p|~p|~p|~p|~p|~p\", [S1, SC, SD, U1, U2, U3, U4]), halt().",
    );
    assert_eq!(
        erl_out,
        "[{b,26}]|2|1|576460752303423492|576460752303423482|0|99"
    );

    {
        let atoms = Arc::new(AtomTable::with_bootstrap());
        let a_a = RawWord::atom(atoms.intern("a"));
        let a_b = RawWord::atom(atoms.intern("b"));
        let a_c = RawWord::atom(atoms.intern("c"));
        let a_k = RawWord::atom(atoms.intern("k"));
        let a_big = RawWord::atom(atoms.intern("big"));
        let a_d1 = RawWord::atom(atoms.intern("$1"));
        let a_d2 = RawWord::atom(atoms.intern("$2"));
        let a_d3 = RawWord::atom(atoms.intern("$3"));
        let a_under = RawWord::atom(atoms.intern("_"));
        let a_is_int = RawWord::atom(atoms.intern("is_integer"));
        let a_gt = RawWord::atom(atoms.intern(">"));
        let a_ge = RawWord::atom(atoms.intern(">="));
        let a_le = RawWord::atom(atoms.intern("=<"));
        let a_eqeq = RawWord::atom(atoms.intern("=="));
        let a_eqex = RawWord::atom(atoms.intern("=:="));
        let a_plus = RawWord::atom(atoms.intern("+"));
        let a_map_get = RawWord::atom(atoms.intern("map_get"));

        let tab = EtsTable::with_atoms(EtsTableType::Set, 1, Arc::clone(&atoms)).unwrap();
        let mut owner = RegionOwner::with_capacity(1024, 512);

        owner
            .with_heap_mut(|heap| {
                let m1 = alloc_flatmap_pairs_raw(heap, &[(a_k, RawWord::small(100))]).unwrap();
                let m2 = alloc_flatmap_pairs_raw(heap, &[(a_k, RawWord::small(200))]).unwrap();
                let m3 = alloc_flatmap_pairs_raw(heap, &[]).unwrap();

                let r1 = heap.alloc_tuple(&[a_a, RawWord::small(10), m1]);
                let r2 = heap.alloc_tuple(&[a_b, RawWord::small(25), m2]);
                let r3 = heap.alloc_tuple(&[a_c, RawWord::small(30), m3]);
                tab.insert_in_heap(heap, r1).unwrap();
                tab.insert_in_heap(heap, r2).unwrap();
                tab.insert_in_heap(heap, r3).unwrap();

                // Compile BEAM MatchSpec: [{{'$1','$2','$3'}, [{is_integer,'$2'}, {'>','$2',15}, {'=:=',{map_get,k,'$3'},200}], [{{'$1',{'+','$2',1}}}]}]
                let pat1 = heap.alloc_tuple(&[a_d1, a_d2, a_d3]);
                let g1 = heap.alloc_tuple2(a_is_int, a_d2);
                let g2 = heap.alloc_tuple(&[a_gt, a_d2, RawWord::small(15)]);
                let mg = heap.alloc_tuple(&[a_map_get, a_k, a_d3]);
                let g3 = heap.alloc_tuple(&[a_eqex, mg, RawWord::small(200)]);
                let g_tail = heap.alloc_cons(g3, RawWord::nil());
                let g_mid = heap.alloc_cons(g2, g_tail);
                let guards = heap.alloc_cons(g1, g_mid);
                let add1 = heap.alloc_tuple(&[a_plus, a_d2, RawWord::small(1)]);
                let inner_body = heap.alloc_tuple2(a_d1, add1);
                let escaped_body = heap.alloc_tuple(&[inner_body]);
                let body = heap.alloc_cons(escaped_body, RawWord::nil());
                let clause = heap.alloc_tuple(&[pat1, guards, body]);
                let ms_word = heap.alloc_cons(clause, RawWord::nil());

                let ms = CompiledMatchSpec::compile_from_heap(heap, &atoms, ms_word).unwrap();
                let young_before = heap.young_top;
                let res = tab.select_in_heap(heap, &ms, &NO_PROCESS);
                let items = collect_list_words(heap, res);
                assert_eq!(items.len(), 1);
                let row_tail = heap
                    .object_tail(items[0], dreamvm_core_word::TAG_TUPLE)
                    .unwrap();
                assert_eq!(row_tail[1], a_b);
                assert_eq!(row_tail[2], RawWord::small(26));
                // Only 1 matching row + 1 cons cell allocated (not the 2 non-matching rows!)
                assert_eq!(heap.young_top - young_before, 3 + 2);

                // select_count: 2 rows in 10..=25, ZERO Young words allocated!
                let pat2 = heap.alloc_tuple(&[a_d1, a_d2, a_under]);
                let c_g1 = heap.alloc_tuple(&[a_ge, a_d2, RawWord::small(10)]);
                let c_g2 = heap.alloc_tuple(&[a_le, a_d2, RawWord::small(25)]);
                let c_g_tail = heap.alloc_cons(c_g2, RawWord::nil());
                let c_guards = heap.alloc_cons(c_g1, c_g_tail);
                let c_body = heap.alloc_cons(RawWord::atom(ATOM_TRUE), RawWord::nil());
                let c_clause = heap.alloc_tuple(&[pat2, c_guards, c_body]);
                let c_ms_word = heap.alloc_cons(c_clause, RawWord::nil());
                let c_ms = CompiledMatchSpec::compile_from_heap(heap, &atoms, c_ms_word).unwrap();
                let y0 = heap.young_top;
                assert_eq!(tab.select_count(&c_ms, &NO_PROCESS), 2);
                assert_eq!(heap.young_top, y0);

                // Non-matching select allocates ZERO Young words!
                let miss_pat = heap.alloc_tuple(&[RawWord::small(9999), a_d2, a_under]);
                let miss_clause = heap.alloc_tuple(&[miss_pat, RawWord::nil(), c_body]);
                let miss_ms_word = heap.alloc_cons(miss_clause, RawWord::nil());
                let miss_ms =
                    CompiledMatchSpec::compile_from_heap(heap, &atoms, miss_ms_word).unwrap();
                let y1 = heap.young_top;
                assert_eq!(
                    tab.select_in_heap(heap, &miss_ms, &NO_PROCESS),
                    RawWord::nil()
                );
                assert_eq!(heap.young_top, y1);

                // select_delete where $2 == 30
                let d_g = heap.alloc_tuple(&[a_eqeq, a_d2, RawWord::small(30)]);
                let d_guards = heap.alloc_cons(d_g, RawWord::nil());
                let d_clause = heap.alloc_tuple(&[pat2, d_guards, c_body]);
                let d_ms_word = heap.alloc_cons(d_clause, RawWord::nil());
                let d_ms = CompiledMatchSpec::compile_from_heap(heap, &atoms, d_ms_word).unwrap();
                assert_eq!(tab.select_delete(&d_ms, &NO_PROCESS), 1);
                assert_eq!(tab.len(), 2);

                // select with limit=1 Continuation: no page may exceed the bound, a
                // continuation page carries exactly one row and advances its match count
                // by one, and the terminating call may carry the final match when it sits
                // in the last slot. The pages together name both surviving rows exactly
                // once.
                let all_pat = heap.alloc_tuple(&[a_d1, a_d2, a_under]);
                let all_body = heap.alloc_cons(a_d1, RawWord::nil());
                let all_clause = heap.alloc_tuple(&[all_pat, RawWord::nil(), all_body]);
                let all_ms_word = heap.alloc_cons(all_clause, RawWord::nil());
                let all_ms = Arc::new(
                    CompiledMatchSpec::compile_from_heap(heap, &atoms, all_ms_word).unwrap(),
                );
                let mut seen = Vec::new();
                let mut slot = Some(0);
                while let Some(from) = slot {
                    let mut page = std::collections::VecDeque::new();
                    let mut got = 0;
                    slot = tab
                        .hash_select_walk(heap, &all_ms, &NO_PROCESS, from, 1, &mut page, &mut got)
                        .unwrap();
                    assert!(page.len() <= 1, "limit=1 bounds every page");
                    assert_eq!(got, page.len(), "the match count must name the page");
                    if slot.is_some() {
                        // A continuation exists only after a full chunk was matched.
                        assert_eq!(page.len(), 1);
                    }
                    seen.extend(page);
                }
                assert_eq!(seen.len(), 2);
                assert!(
                    (seen[0] == a_a && seen[1] == a_b) || (seen[0] == a_b && seen[1] == a_a),
                    "the two pages must carry exactly the rows for `a` and `b`"
                );

                // update_counter: Small probe, small int -> BigInt promotion, BigInt -> Small demotion, Threshold
                assert_eq!(
                    tab.update_counter_small_probe(a_a, 2, 5),
                    Some(RawWord::small(15))
                );
                let u3 = tab
                    .update_counter_in_heap(
                        heap,
                        a_a,
                        CounterOp::with_threshold(
                            2,
                            RawWord::small(10),
                            RawWord::small(20),
                            RawWord::small(0),
                        ),
                    )
                    .unwrap();
                assert_eq!(u3, RawWord::small(0));
                let u4 = tab
                    .update_counter_in_heap(
                        heap,
                        a_a,
                        CounterOp::with_threshold(
                            2,
                            RawWord::small(-5),
                            RawWord::small(0),
                            RawWord::small(99),
                        ),
                    )
                    .unwrap();
                assert_eq!(u4, RawWord::small(99));

                let big_row = heap.alloc_tuple2(a_big, RawWord::small(SMALL_MAX));
                tab.insert_in_heap(heap, big_row).unwrap();
                let u1 = tab
                    .update_counter_in_heap(heap, a_big, CounterOp::incr(2, RawWord::small(5)))
                    .unwrap();
                assert_eq!(
                    dreamvm_core_heap::bigint::to_i128_in_heap(heap, u1),
                    Some((SMALL_MAX as i128) + 5)
                );
                let u2 = tab
                    .update_counter_in_heap(heap, a_big, CounterOp::incr(2, RawWord::small(-10)))
                    .unwrap();
                assert_eq!(u2, RawWord::small(SMALL_MAX - 5));

                // Atomic rollback on multi-op failure & keypos rejection
                assert_eq!(
                    tab.update_counter_in_heap(heap, a_a, CounterOp::incr(1, RawWord::small(1))),
                    Err(HeapErr::BadArg)
                );
                assert_eq!(
                    tab.update_element_in_heap(heap, a_a, &[(1, a_b)]),
                    Err(HeapErr::BadArg)
                );
                assert!(
                    tab.update_element_in_heap(heap, a_a, &[(2, RawWord::atom(ATOM_OK))])
                        .unwrap()
                );
                assert_eq!(
                    tab.lookup_element_in_heap(heap, a_a, 2).unwrap(),
                    RawWord::atom(ATOM_OK)
                );
                assert_eq!(
                    tab.update_counter_in_heap(heap, a_a, CounterOp::incr(2, RawWord::small(1))),
                    Err(HeapErr::BadArg)
                );
                // Multi-op rollback: op 1 on valid int (pos 2 of `b` = 25), op 2 on non-int (pos 3 of `b` = map)
                assert_eq!(
                    tab.update_counter_many_in_heap(
                        heap,
                        a_b,
                        &[
                            CounterOp::incr(2, RawWord::small(5)),
                            CounterOp::incr(3, RawWord::small(1)),
                        ],
                    ),
                    Err(HeapErr::BadArg)
                );
                assert_eq!(
                    tab.lookup_element_in_heap(heap, a_b, 2).unwrap(),
                    RawWord::small(25)
                );
            })
            .unwrap();
    }

    assert_eq!(Ets::live_bytes(), base_ets);
}

#[test]
fn ets_full_match_spec_all_guards_repeated_var_bindings_match_object_and_set_tombstone_stress() {
    let _guard = ORIGIN_LOCK.lock().unwrap();
    let base_ets = Ets::live_bytes();

    // The guard-heavy select keeps row 1 only. Row 2 differs from it in several
    // decisive ways, so a second select with only the repeated `'$1'` isolates
    // exact-equality binding (`2` vs `2.0`). `match_object` returns row 1 whole.
    let erl_out = run_erl(
        "OS = ets:new(os, [ordered_set]), \
         ets:insert(OS, [{1, 1, ok, [1,2], <<1,2>>, 3.5}, {2, 2.0, err, [], <<1,2,3>>, 4}]), \
         R1 = ets:select(OS, [{{'$1', '$1', '$3', '$4', '$5', '$6'}, \
           [{is_atom, '$3'}, {is_list, '$4'}, {is_binary, '$5'}, {is_float, '$6'}, \
            {is_number, '$6'}, {'=/=', '$1', 99}, {'/=', '$1', 98}, {'<', '$1', 10}, \
            {'andalso', {'==', {size, '$5'}, 2}, {'orelse', {'not', false}, true}}, \
            {'>', {'*', {'-', {'+', '$1', 10}, 2}, 3}, {'+', {'div', 10, 3}, {'rem', 10, 3}}}, \
            {'==', {'band', 6, 3}, 2}, {'==', {'bor', 4, 1}, 5}, \
            {'=:=', {element, 2, {const, {x, y}}}, y}], \
           ['$$']}]), \
         R2 = ets:select(OS, [{{'$1', '$1', '_', '_', '_', '_'}, [], ['$1']}]), \
         MO = ets:match_object(OS, {'_', '_', ok, '_', '_', '_'}), \
         io:format(\"~p|~p|~p\", [R1, R2, MO]), halt().",
    );
    assert_eq!(
        erl_out,
        "[[1,ok,[1,2],<<1,2>>,3.5]]|[1]|[{1,1,ok,[1,2],<<1,2>>,3.5}]"
    );

    {
        let atoms = Arc::new(AtomTable::with_bootstrap());
        let a = |name: &str| RawWord::atom(atoms.intern(name));
        let tab = EtsTable::with_atoms(EtsTableType::OrderedSet, 1, Arc::clone(&atoms)).unwrap();
        let mut owner = RegionOwner::with_capacity(1024, 512);

        owner
            .with_heap_mut(|heap| {
                let list_12 = {
                    let t = heap.alloc_cons(RawWord::small(2), RawWord::nil());
                    heap.alloc_cons(RawWord::small(1), t)
                };
                let b2 = alloc_binary_raw(heap, &[1, 2]);
                let b3 = alloc_binary_raw(heap, &[1, 2, 3]);
                let f35 = heap.alloc_float(3.5);
                let f20 = heap.alloc_float(2.0);

                let row1 = heap.alloc_tuple(&[
                    RawWord::small(1),
                    RawWord::small(1),
                    RawWord::atom(ATOM_OK),
                    list_12,
                    b2,
                    f35,
                ]);
                let row2 = heap.alloc_tuple(&[
                    RawWord::small(2),
                    f20,
                    a("err"),
                    RawWord::nil(),
                    b3,
                    RawWord::small(4),
                ]);
                tab.insert_in_heap(heap, row1).unwrap();
                tab.insert_in_heap(heap, row2).unwrap();

                let pat = heap.alloc_tuple(&[a("$1"), a("$1"), a("$3"), a("$4"), a("$5"), a("$6")]);
                let tup_xy = heap.alloc_tuple2(a("x"), a("y"));
                let const_xy = heap.alloc_tuple2(a("const"), tup_xy);
                let elem_2 = heap.alloc_tuple(&[a("element"), RawWord::small(2), const_xy]);

                let g_list = [
                    heap.alloc_tuple2(a("is_atom"), a("$3")),
                    heap.alloc_tuple2(a("is_list"), a("$4")),
                    heap.alloc_tuple2(a("is_binary"), a("$5")),
                    heap.alloc_tuple2(a("is_float"), a("$6")),
                    heap.alloc_tuple2(a("is_number"), a("$6")),
                    heap.alloc_tuple(&[a("=/="), a("$1"), RawWord::small(99)]),
                    heap.alloc_tuple(&[a("/="), a("$1"), RawWord::small(98)]),
                    heap.alloc_tuple(&[a("<"), a("$1"), RawWord::small(10)]),
                    {
                        let sz = heap.alloc_tuple2(a("size"), a("$5"));
                        let eq_sz = heap.alloc_tuple(&[a("=="), sz, RawWord::small(2)]);
                        let not_f = heap.alloc_tuple2(a("not"), RawWord::atom(ATOM_FALSE));
                        let orelse =
                            heap.alloc_tuple(&[a("orelse"), not_f, RawWord::atom(ATOM_TRUE)]);
                        heap.alloc_tuple(&[a("andalso"), eq_sz, orelse])
                    },
                    {
                        let add = heap.alloc_tuple(&[a("+"), a("$1"), RawWord::small(10)]);
                        let sub = heap.alloc_tuple(&[a("-"), add, RawWord::small(2)]);
                        let mul = heap.alloc_tuple(&[a("*"), sub, RawWord::small(3)]);
                        let d =
                            heap.alloc_tuple(&[a("div"), RawWord::small(10), RawWord::small(3)]);
                        let r =
                            heap.alloc_tuple(&[a("rem"), RawWord::small(10), RawWord::small(3)]);
                        let dr = heap.alloc_tuple(&[a("+"), d, r]);
                        heap.alloc_tuple(&[a(">"), mul, dr])
                    },
                    {
                        let band =
                            heap.alloc_tuple(&[a("band"), RawWord::small(6), RawWord::small(3)]);
                        heap.alloc_tuple(&[a("=="), band, RawWord::small(2)])
                    },
                    {
                        let bor =
                            heap.alloc_tuple(&[a("bor"), RawWord::small(4), RawWord::small(1)]);
                        heap.alloc_tuple(&[a("=="), bor, RawWord::small(5)])
                    },
                    heap.alloc_tuple(&[a("=:="), elem_2, a("y")]),
                ];
                let mut guards = RawWord::nil();
                for g in g_list.into_iter().rev() {
                    guards = heap.alloc_cons(g, guards);
                }
                let body = heap.alloc_cons(a("$$"), RawWord::nil());
                let clause = heap.alloc_tuple(&[pat, guards, body]);
                let ms_w = heap.alloc_cons(clause, RawWord::nil());
                let ms = CompiledMatchSpec::compile_from_heap(heap, &atoms, ms_w).unwrap();
                let sel_list = tab.select_in_heap(heap, &ms, &NO_PROCESS);
                let selected = collect_list_words(heap, sel_list);
                assert_eq!(selected.len(), 1);
                let expected_bindings = {
                    let mut l = RawWord::nil();
                    for w in [RawWord::small(1), RawWord::atom(ATOM_OK), list_12, b2, f35]
                        .into_iter()
                        .rev()
                    {
                        l = heap.alloc_cons(w, l);
                    }
                    l
                };
                assert!(beam_eq_exact_in_heap(
                    heap,
                    None,
                    selected[0],
                    expected_bindings
                ));

                // Only the repeated `'$1'` decides here: row 2 binds `2` then `2.0`.
                let rep_pat = heap.alloc_tuple(&[a("$1"), a("$1"), a("_"), a("_"), a("_"), a("_")]);
                let rep_body = heap.alloc_cons(a("$1"), RawWord::nil());
                let rep_clause = heap.alloc_tuple(&[rep_pat, RawWord::nil(), rep_body]);
                let rep_w = heap.alloc_cons(rep_clause, RawWord::nil());
                let rep_ms = CompiledMatchSpec::compile_from_heap(heap, &atoms, rep_w).unwrap();
                let rep_list = tab.select_in_heap(heap, &rep_ms, &NO_PROCESS);
                assert_eq!(collect_list_words(heap, rep_list), vec![RawWord::small(1)]);

                // match_object
                let mo_pat = heap.alloc_tuple(&[
                    a("_"),
                    a("_"),
                    RawWord::atom(ATOM_OK),
                    a("_"),
                    a("_"),
                    a("_"),
                ]);
                let mo_list = tab.match_object_in_heap(heap, &atoms, mo_pat).unwrap();
                let mo_items = collect_list_words(heap, mo_list);
                assert_eq!(mo_items.len(), 1);
                assert!(beam_eq_exact_in_heap(heap, None, mo_items[0], row1));
            })
            .unwrap();

        // Set delete and reinsert: insert 200, delete 180, read back the 20 survivors,
        // reinsert all 200 with new values. This checks lengths, survivors and one
        // reinserted row; it does not observe rehashing or storage reuse.
        let stress_set = EtsTable::new(EtsTableType::Set, 1).unwrap();
        owner
            .with_heap_mut(|heap| {
                for i in 0..200i64 {
                    let row = heap.alloc_tuple2(RawWord::small(i), RawWord::small(i * 10));
                    stress_set.insert_in_heap(heap, row).unwrap();
                }
                assert_eq!(stress_set.len(), 200);
                for i in 0..180i64 {
                    assert!(stress_set.delete_key_in_heap(heap, RawWord::small(i)));
                }
                assert_eq!(stress_set.len(), 20);
                for i in 180..200i64 {
                    assert_eq!(
                        stress_set
                            .lookup_element_in_heap(heap, RawWord::small(i), 2)
                            .unwrap(),
                        RawWord::small(i * 10)
                    );
                }
                for i in 0..200i64 {
                    let row = heap.alloc_tuple2(RawWord::small(i), RawWord::small(i * 20));
                    stress_set.insert_in_heap(heap, row).unwrap();
                }
                assert_eq!(stress_set.len(), 200);
                assert_eq!(
                    stress_set
                        .lookup_element_in_heap(heap, RawWord::small(42), 2)
                        .unwrap(),
                    RawWord::small(840)
                );
            })
            .unwrap();
    }

    assert_eq!(Ets::live_bytes(), base_ets);
}

#[test]
fn cold_resource_keep_refs_defer_dtor_and_monitors_until_last_arc_drops() {
    let _guard = ORIGIN_LOCK.lock().unwrap();
    let base_proc = Processes::live_bytes();

    {
        let dtor_hits = Arc::new(AtomicUsize::new(0));
        let mut tbl = ColdResourceTable::new();

        let d_hit = Arc::clone(&dtor_hits);
        let (hid, arc1): (ColdHandleId, ResourceArc<u64>) = tbl.alloc_resource_arc(
            Arc::new(0xDEAD_BEEFu64),
            Some(Box::new(move |any| {
                assert_eq!(any.downcast_ref::<u64>(), Some(&0xDEAD_BEEF));
                d_hit.fetch_add(1, AtomicOrd::SeqCst);
            })),
        );
        assert_eq!(*arc1, 0xDEAD_BEEF);

        assert!(tbl.add_monitor(
            hid.slot_idx,
            hid.generation,
            ResourceMonitor {
                pid_raw: RawWord::small(101),
                ref_raw: RawWord::small(9001),
            },
        ));
        let arc2 = tbl
            .get_resource_arc::<u64>(hid.slot_idx, hid.generation)
            .expect("handle live");
        let arc3 = arc1.clone();
        assert_eq!(*arc2, 0xDEAD_BEEF);
        assert_eq!(*arc3, 0xDEAD_BEEF);

        // Retiring the table entry invalidates future handle lookups immediately,
        // while deferring dtor + ResourceMonitor firing until all external keep-refs drop.
        assert!(tbl.retire_handle(hid));
        assert!(!tbl.retire_handle(hid));
        assert!(tbl.get_handle::<u64>(hid).is_none());
        assert!(
            tbl.get_resource_arc::<u64>(hid.slot_idx, hid.generation)
                .is_none()
        );

        let s0 = tbl.drain_finalizers();
        assert_eq!(s0.drained_resources, 0);
        assert!(s0.demonitored.is_empty());
        assert_eq!(dtor_hits.load(AtomicOrd::SeqCst), 0);

        drop(arc1);
        drop(arc2);
        let s1 = tbl.drain_finalizers();
        assert_eq!(s1.drained_resources, 0);
        assert!(s1.demonitored.is_empty());
        assert_eq!(dtor_hits.load(AtomicOrd::SeqCst), 0);

        // Dropping the final external `ResourceArc` queues the finalizer onto `tbl`.
        drop(arc3);
        let s2 = tbl.drain_finalizers();
        assert_eq!(s2.drained_resources, 1);
        assert_eq!(dtor_hits.load(AtomicOrd::SeqCst), 1);
        assert_eq!(
            s2.demonitored,
            vec![ResourceMonitor {
                pid_raw: RawWord::small(101),
                ref_raw: RawWord::small(9001),
            }]
        );
    }

    assert_eq!(Processes::live_bytes(), base_proc);
}

#[test]
fn ets_deep_5000_singleton_map_chain_hashes_and_looks_up_on_a_512k_stack() {
    let _guard = ORIGIN_LOCK.lock().unwrap();
    let base_ets = Ets::live_bytes();

    // One 5,000-level map chain is built, hashed, inserted, looked up by an equal
    // key and dropped on a 512 KiB stack thread; the test shows this workload
    // completes there.
    std::thread::Builder::new()
        .name("ets-5000-map-hash".to_owned())
        .stack_size(512 * 1024)
        .spawn(|| {
            let tab = EtsTable::new(EtsTableType::Set, 1).unwrap();
            let mut owner = RegionOwner::with_capacity(64 * 1024, 4096);
            owner
                .with_heap_mut(|heap| {
                    let mut m1 = RawWord::small(0);
                    let mut m2 = RawWord::small(0);
                    for _ in 0..5_000 {
                        m1 = alloc_flatmap_pairs_raw(heap, &[(m1, RawWord::small(0))]).unwrap();
                        m2 = alloc_flatmap_pairs_raw(heap, &[(m2, RawWord::small(0))]).unwrap();
                    }
                    let h1 = hash_term_exact(&*heap, m1, None);
                    let h2 = hash_term_exact(&*heap, m2, None);
                    assert_eq!(h1, h2);

                    let row = heap.alloc_tuple2(m1, RawWord::small(777));
                    tab.insert_in_heap(heap, row).unwrap();
                    assert_eq!(
                        tab.lookup_element_in_heap(heap, m2, 2).unwrap(),
                        RawWord::small(777)
                    );
                })
                .unwrap();
        })
        .unwrap()
        .join()
        .unwrap();

    assert_eq!(Ets::live_bytes(), base_ets);
}

#[test]
fn ets_ordered_set_select_continuation_is_key_bound_under_interleaved_mutations() {
    let _guard = ORIGIN_LOCK.lock().unwrap();
    let base_ets = Ets::live_bytes();

    // Pages and mutations alternate on one process. OTP resumes from its own
    // continuation term; DREAM resumes the forward walk after the page's last key.
    // Both must skip deleted keys and keys inserted behind the cursor.
    let erl_out = run_erl(
        "MS = [{{'$1', '$2'}, [], ['$1']}], \
         T1 = ets:new(t1, [ordered_set]), \
         ets:insert(T1, [{10, a}, {20, b}, {30, c}, {40, d}, {50, e}]), \
         {B1, C1} = ets:select(T1, MS, 2), \
         ets:delete(T1, 10), ets:delete(T1, 20), \
         {B2, C2} = ets:select(C1), \
         {B3, _} = ets:select(C2), \
         T2 = ets:new(t2, [ordered_set]), \
         ets:insert(T2, [{10, a}, {20, b}, {30, c}, {40, d}]), \
         {I1, IC1} = ets:select(T2, MS, 2), \
         ets:insert(T2, [{5, z}, {15, y}, {25, x}]), \
         {I2, IC2} = ets:select(IC1), \
         {I3, _} = ets:select(IC2), \
         io:format(\"~w|~w\", [{B1, B2, B3}, {I1, I2, I3}]).",
    );
    assert_eq!(erl_out, "{[10,20],[30,40],[50]}|{[10,20],[25,30],[40]}");

    {
        let atoms = Arc::new(AtomTable::with_bootstrap());
        let a = |name: &str| RawWord::atom(atoms.intern(name));
        let mut owner = RegionOwner::with_capacity(2048, 512);

        owner
            .with_heap_mut(|heap| {
                let pat = heap.alloc_tuple2(a("$1"), a("$2"));
                let body = heap.alloc_cons(a("$1"), RawWord::nil());
                let clause = heap.alloc_tuple(&[pat, RawWord::nil(), body]);
                let ms_w = heap.alloc_cons(clause, RawWord::nil());
                let ms = CompiledMatchSpec::compile_from_heap(heap, &atoms, ms_w).unwrap();

                // Case 1: delete before cursor AND delete cursor key itself
                let t1 =
                    EtsTable::with_atoms(EtsTableType::OrderedSet, 1, Arc::clone(&atoms)).unwrap();
                for k in [10i64, 20, 30, 40, 50] {
                    let r = heap.alloc_tuple2(RawWord::small(k), RawWord::atom(ATOM_OK));
                    t1.insert_in_heap(heap, r).unwrap();
                }
                let (p1, k1) = ordered_page(&t1, heap, &ms, None);
                assert_eq!(p1, vec![RawWord::small(10), RawWord::small(20)]);
                assert!(t1.delete_key_in_heap(heap, RawWord::small(10)));
                assert!(t1.delete_key_in_heap(heap, RawWord::small(20)));
                let (p2, k2) = ordered_page(&t1, heap, &ms, k1);
                assert_eq!(p2, vec![RawWord::small(30), RawWord::small(40)]);
                let (p3, k3) = ordered_page(&t1, heap, &ms, k2);
                assert_eq!(p3, vec![RawWord::small(50)]);
                assert!(ordered_page(&t1, heap, &ms, k3).0.is_empty());

                // Case 2: insert before cursor AND insert after cursor (with compound tuple keys too)
                let t2 =
                    EtsTable::with_atoms(EtsTableType::OrderedSet, 1, Arc::clone(&atoms)).unwrap();
                for k in [10i64, 20, 30, 40] {
                    let kt = heap.alloc_tuple2(a("k"), RawWord::small(k));
                    let r = heap.alloc_tuple2(kt, RawWord::small(k));
                    t2.insert_in_heap(heap, r).unwrap();
                }
                let pat2 = heap.alloc_tuple2(a("_"), a("$1"));
                let clause2 = heap.alloc_tuple(&[pat2, RawWord::nil(), body]);
                let ms2_w = heap.alloc_cons(clause2, RawWord::nil());
                let ms2 = CompiledMatchSpec::compile_from_heap(heap, &atoms, ms2_w).unwrap();

                let (i1, ik1) = ordered_page(&t2, heap, &ms2, None);
                assert_eq!(i1, vec![RawWord::small(10), RawWord::small(20)]);
                for k in [5i64, 15, 25] {
                    let kt = heap.alloc_tuple2(a("k"), RawWord::small(k));
                    let r = heap.alloc_tuple2(kt, RawWord::small(k));
                    t2.insert_in_heap(heap, r).unwrap();
                }
                let (i2, ik2) = ordered_page(&t2, heap, &ms2, ik1);
                assert_eq!(i2, vec![RawWord::small(25), RawWord::small(30)]);
                let (i3, ik3) = ordered_page(&t2, heap, &ms2, ik2);
                assert_eq!(i3, vec![RawWord::small(40)]);
                assert!(ordered_page(&t2, heap, &ms2, ik3).0.is_empty());
            })
            .unwrap();
    }

    assert_eq!(Ets::live_bytes(), base_ets);
}

#[test]
fn ets_match_spec_guard_tuples_body_exit_leading_zero_vars_and_4limb_bigint_ops_match_otp29() {
    let _guard = ORIGIN_LOCK.lock().unwrap();
    let base_ets = Ets::live_bytes();

    let erl_out = run_erl(
        "G1 = ets:test_ms({a, 1, {}}, [{{'$1', '$2', '$3'}, [{'=:=', {{'$1', '$2'}}, {{a, 1}}}, {'=:=', '$3', {{}}}], [ok]}]), \
         B1 = ets:test_ms({b, 0, #{k => 9}}, [{{'$1', '$2', '$3'}, [], [{{'$1', {'+', 1, {'div', 10, '$2'}}, {element, 9, '$_'}, {map_get, missing, '$3'}}}]}]), \
         B2 = ets:test_ms({b, 0}, [{{'$1', '$2'}, [], [{'div', 10, '$2'}, ok]}]), \
         V1 = ets:test_ms({'$01', 7}, [{{'$01', '$0'}, [], ['$$']}]), \
         V2 = ets:test_ms({other, 7}, [{{'$01', '$0'}, [], ['$$']}]), \
         BigA = (1 bsl 200) + 123456789, BigB = (1 bsl 130) + 77, \
         M1 = ets:test_ms({BigA, BigB}, [{{'$1', '$2'}, [{'>', {'bsr', '$1', 190}, 1000}], \
                [{{{'div', '$1', '$2'}, {'rem', '$1', '$2'}, {'bxor', '$1', '$2'}, {'bsl', '$2', 5}, {'bnot', '$1'}}}]}]), \
         ExpBig = {ok, {BigA div BigB, BigA rem BigB, BigA bxor BigB, BigB bsl 5, bnot BigA}}, \
         BigHex = binary:encode_hex(term_to_binary(element(2, M1))), \
         SDT = ets:new(sdt, [set]), ets:insert(SDT, {k, 0}), \
         DelN = ets:select_delete(SDT, [{{'$1', '$2'}, [], [{'div', 10, '$2'}, true]}]), \
         io:format(\"~p|~p|~p|~p|~p|~p|~p|~s\", [G1, B1, B2, V1, V2, M1 =:= ExpBig, DelN, BigHex]).",
    );
    let (erl_out, otp_big_hex) = erl_out.rsplit_once('|').unwrap();
    assert_eq!(
        erl_out,
        "{ok,ok}|{ok,{b,'EXIT','EXIT','EXIT'}}|{ok,ok}|{ok,[7]}|{ok,false}|true|1"
    );

    {
        let atoms = Arc::new(AtomTable::with_bootstrap());
        let a = |name: &str| RawWord::atom(atoms.intern(name));
        let mut owner = RegionOwner::with_capacity(4096, 1024);

        let compile_clause = |heap: &mut HeapMut<'_>,
                              pat: RawWord,
                              guards: &[RawWord],
                              body: &[RawWord]|
         -> CompiledMatchSpec {
            let mut g_list = RawWord::nil();
            for &g in guards.iter().rev() {
                g_list = heap.alloc_cons(g, g_list);
            }
            let mut b_list = RawWord::nil();
            for &b in body.iter().rev() {
                b_list = heap.alloc_cons(b, b_list);
            }
            let cl = heap.alloc_tuple(&[pat, g_list, b_list]);
            let ms_w = heap.alloc_cons(cl, RawWord::nil());
            CompiledMatchSpec::compile_from_heap(heap, &atoms, ms_w).unwrap()
        };
        let select_vec =
            |heap: &mut HeapMut<'_>, tab: &EtsTable, ms: &CompiledMatchSpec| -> Vec<RawWord> {
                let list_w = tab.select_in_heap(heap, ms, &NO_PROCESS);
                collect_list_words(heap, list_w)
            };

        owner
            .with_heap_mut(|heap| {
                let tab = EtsTable::with_atoms(EtsTableType::Set, 1, Arc::clone(&atoms)).unwrap();

                // 1. Guard `{{...}}` escaped tuple construction + `{{}}` empty tuple
                let row_g1 = heap.alloc_tuple(&[a("a"), RawWord::small(1), RawWord::EMPTY_TUPLE]);
                tab.insert_in_heap(heap, row_g1).unwrap();
                let pat_g1 = heap.alloc_tuple(&[a("$1"), a("$2"), a("$3")]);
                let esc_lhs = {
                    let inner = heap.alloc_tuple2(a("$1"), a("$2"));
                    heap.alloc_tuple(&[inner])
                };
                let esc_rhs = {
                    let inner = heap.alloc_tuple2(a("a"), RawWord::small(1));
                    heap.alloc_tuple(&[inner])
                };
                let esc_empty = heap.alloc_tuple(&[RawWord::EMPTY_TUPLE]);
                let g1_a = heap.alloc_tuple(&[a("=:="), esc_lhs, esc_rhs]);
                let g1_b = heap.alloc_tuple(&[a("=:="), a("$3"), esc_empty]);
                let ms_g1 = compile_clause(heap, pat_g1, &[g1_a, g1_b], &[RawWord::atom(ATOM_OK)]);
                assert_eq!(select_vec(heap, &tab, &ms_g1), vec![RawWord::atom(ATOM_OK)]);

                // 2. Body `'EXIT'` (`ATOM_EXIT_UPPER`) without aborting enclosing tuple or subsequent exprs
                tab.delete_all_objects();
                let map_k9 = alloc_flatmap_pairs_raw(heap, &[(a("k"), RawWord::small(9))]).unwrap();
                let row_b = heap.alloc_tuple(&[a("b"), RawWord::small(0), map_k9]);
                tab.insert_in_heap(heap, row_b).unwrap();

                let div_zero = heap.alloc_tuple(&[a("div"), RawWord::small(10), a("$2")]);
                let plus_div = heap.alloc_tuple(&[a("+"), RawWord::small(1), div_zero]);
                let oob_elem = heap.alloc_tuple(&[a("element"), RawWord::small(9), a("$_")]);
                let miss_map = heap.alloc_tuple(&[a("map_get"), a("missing"), a("$3")]);
                let out_tup_inner = heap.alloc_tuple(&[a("$1"), plus_div, oob_elem, miss_map]);
                let out_tup_esc = heap.alloc_tuple(&[out_tup_inner]);
                let ms_b1 = compile_clause(heap, pat_g1, &[], &[out_tup_esc]);
                let b1_res = select_vec(heap, &tab, &ms_b1);
                assert_eq!(b1_res.len(), 1);
                let expected_exit_tup = heap.alloc_tuple(&[
                    a("b"),
                    RawWord::atom(ATOM_EXIT_UPPER),
                    RawWord::atom(ATOM_EXIT_UPPER),
                    RawWord::atom(ATOM_EXIT_UPPER),
                ]);
                assert!(beam_eq_exact_in_heap(
                    heap,
                    None,
                    b1_res[0],
                    expected_exit_tup
                ));

                // Multi-expression body `[{'div', 10, '$2'}, ok]` -> `[ok]` and `select_delete` `[{'div', 10, '$2'}, true]` -> 1
                let ms_b2 = compile_clause(heap, pat_g1, &[], &[div_zero, RawWord::atom(ATOM_OK)]);
                assert_eq!(select_vec(heap, &tab, &ms_b2), vec![RawWord::atom(ATOM_OK)]);

                let ms_del =
                    compile_clause(heap, pat_g1, &[], &[div_zero, RawWord::atom(ATOM_TRUE)]);
                assert_eq!(tab.select_delete(&ms_del, &NO_PROCESS), 1);
                assert!(tab.is_empty());

                // 3. In the head, leading-zero `$01` is a literal atom while `$0` is a variable.
                let row_v1 = heap.alloc_tuple2(a("$01"), RawWord::small(7));
                let row_v2 = heap.alloc_tuple2(a("other"), RawWord::small(7));
                tab.insert_in_heap(heap, row_v1).unwrap();
                tab.insert_in_heap(heap, row_v2).unwrap();
                let pat_v = heap.alloc_tuple2(a("$01"), a("$0"));
                let ms_v = compile_clause(heap, pat_v, &[], &[a("$$")]);
                let v_matches = select_vec(heap, &tab, &ms_v);
                assert_eq!(v_matches.len(), 1);
                assert_eq!(
                    collect_list_words(heap, v_matches[0]),
                    vec![RawWord::small(7)]
                );

                // In the body, leading-zero `$00` is a literal atom, not an unbound variable.
                let ms_lit_00 = compile_clause(heap, pat_v, &[], &[a("$00")]);
                assert_eq!(select_vec(heap, &tab, &ms_lit_00), vec![a("$00")]);

                // 4. Arbitrary 4-limb (200-bit+) BigInt div/rem/bxor/bsl/bsr/bnot in DirectMatchSpec
                tab.delete_all_objects();
                let one = RawWord::small(1);
                let pow200 = dreamvm_core_heap::bigint::bigint_bsl_i64(heap, one, 200).unwrap();
                let big_a = dreamvm_core_heap::bigint::bigint_add(
                    heap,
                    pow200,
                    RawWord::small(123_456_789),
                )
                .unwrap();
                let pow130 = dreamvm_core_heap::bigint::bigint_bsl_i64(heap, one, 130).unwrap();
                let big_b = dreamvm_core_heap::bigint::bigint_add(heap, pow130, RawWord::small(77))
                    .unwrap();
                let row_big = heap.alloc_tuple2(big_a, big_b);
                tab.insert_in_heap(heap, row_big).unwrap();

                let pat_2 = heap.alloc_tuple2(a("$1"), a("$2"));
                let bsr_expr = heap.alloc_tuple(&[a("bsr"), a("$1"), RawWord::small(190)]);
                let g_bsr = heap.alloc_tuple(&[a(">"), bsr_expr, RawWord::small(1000)]);
                let b_div = heap.alloc_tuple(&[a("div"), a("$1"), a("$2")]);
                let b_rem = heap.alloc_tuple(&[a("rem"), a("$1"), a("$2")]);
                let b_bxor = heap.alloc_tuple(&[a("bxor"), a("$1"), a("$2")]);
                let b_bsl = heap.alloc_tuple(&[a("bsl"), a("$2"), RawWord::small(5)]);
                let b_bnot = heap.alloc_tuple2(a("bnot"), a("$1"));
                let b_inner = heap.alloc_tuple(&[b_div, b_rem, b_bxor, b_bsl, b_bnot]);
                let b_tup = heap.alloc_tuple(&[b_inner]);
                let ms_big = compile_clause(heap, pat_2, &[g_bsr], &[b_tup]);
                let big_sel = select_vec(heap, &tab, &ms_big);
                assert_eq!(big_sel.len(), 1);

                let exp_div = dreamvm_core_heap::bigint::bigint_div(heap, big_a, big_b).unwrap();
                let exp_rem = dreamvm_core_heap::bigint::bigint_rem(heap, big_a, big_b).unwrap();
                let exp_bxor = dreamvm_core_heap::bigint::bigint_bxor(heap, big_a, big_b).unwrap();
                let exp_bsl = dreamvm_core_heap::bigint::bigint_bsl_i64(heap, big_b, 5).unwrap();
                let exp_bnot = dreamvm_core_heap::bigint::bigint_bnot(heap, big_a).unwrap();
                let exp_tup = heap.alloc_tuple(&[exp_div, exp_rem, exp_bxor, exp_bsl, exp_bnot]);
                assert!(beam_eq_exact_in_heap(heap, None, big_sel[0], exp_tup));

                // The selected values themselves, against OTP's results as external terms.
                let nodes = NodeIdentityTable::new();
                let local_id = VmIdentity::new(&atoms, "nonode@nohost", 0);
                let dream_big = encode_etf_v131(
                    &*heap,
                    big_sel[0],
                    &atoms,
                    &nodes,
                    &local_id,
                    EtfEncodeOpts::default(),
                )
                .unwrap();
                let dream_big_hex: String = dream_big.iter().map(|b| format!("{b:02X}")).collect();
                assert_eq!(dream_big_hex, otp_big_hex);
            })
            .unwrap();
    }

    assert_eq!(Ets::live_bytes(), base_ets);
}

/// One forward page of two results from an ordered table, resuming after key
/// `after`, and the last key the page visited.
fn ordered_page(
    t: &EtsTable,
    heap: &mut dreamvm_core_heap::region::HeapMut<'_>,
    ms: &CompiledMatchSpec,
    after: Option<RawWord>,
) -> (Vec<RawWord>, Option<RawWord>) {
    let (mut found, mut got) = (Vec::new(), 0);
    let walk = t
        .ordered_select_walk(
            heap,
            ms,
            &NO_PROCESS,
            after.map_or(WalkFrom::End, WalkFrom::After),
            false,
            None,
            2,
            usize::MAX,
            Some(&mut found),
            &mut got,
        )
        .unwrap();
    (found, walk.last)
}
