#![forbid(unsafe_code)]
#![allow(missing_docs, clippy::missing_errors_doc, clippy::missing_panics_doc)]

//! CR-4: `CodeServer` + `24 B` `ExportIC` per-module epoch scoping and `TraceCodeBarrier`
//! invalidation across unrelated module loads, target reloads, caller reloads, `delete_module`,
//! and global trace-pattern barriers (lifted from the retired `dreamvm-interp` selected-native-entry tests).

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::Ordering;

use dreamvm_core_code::beam_loader::load_beam_module;
use dreamvm_core_code::{CodeModule, CodeServer, ExportIC, ExtCallDesc, Insn, Opcode};
use dreamvm_core_heap::{AllocCategory, Code};
use dreamvm_core_word::{AtomTable, RawWord};

static CODE_ORIGIN_LOCK: Mutex<()> = Mutex::new(());

fn shared_fixture_path(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../dreamvm-test-fixtures/fixtures")
        .join(format!("{name}.beam"))
}

fn make_synthetic_caller(mod_a: u32, mod_b: u32, callee: u32) -> CodeModule {
    let mut m = CodeModule::new(
        mod_a,
        &[
            Insn::pack_ri32(Opcode::BCallExtOnly, 1, 0, 0),
            Insn::pack(Opcode::BReturn, 0, 0, 0, 0),
        ],
        std::sync::Arc::from([RawWord::nil()]),
        &[],
        0,
    );
    let mut eics = Vec::new_in(dreamvm_core_heap::OriginAlloc::new());
    eics.push(ExportIC::new(0));
    m.export_ics = eics.into_boxed_slice();

    let mut exts = Vec::new_in(dreamvm_core_heap::OriginAlloc::new());
    exts.push(ExtCallDesc {
        mod_atom: mod_b,
        fun_atom: callee,
        arity: 1,
        export_ic_idx: 0,
        bif_ic_idx: u32::MAX,
    });
    m.ext_calls = exts.into_boxed_slice();
    m
}

fn make_synthetic_callee(mod_atom: u32, callee: u32, ret_val: i32) -> CodeModule {
    let mut m = CodeModule::new(
        mod_atom,
        &[Insn::load_small(0, ret_val), Insn::ret(0)],
        std::sync::Arc::from([RawWord::nil()]),
        &[],
        0,
    );
    m.exports.insert((callee, 1), 0);
    m
}

#[test]
fn module_epoch_scoping_ignores_unrelated_publishes_and_invalidates_target_or_trace_barrier() {
    let _guard = CODE_ORIGIN_LOCK.lock().unwrap();
    let baseline_code = Code::live_bytes();
    {
        let atoms = AtomTable::with_bootstrap();
        let mod_a_atom = atoms.intern("cr4_mod_a");
        let mod_b_atom = atoms.intern("cr4_mod_b");
        let other_atom = atoms.intern("cr4_other_mod");
        let callee_atom = atoms.intern("callee");

        let mut server = CodeServer::new();

        // Publish initial generations of `mod_b` and `mod_a`.
        let b1 = server.register_module(make_synthetic_callee(mod_b_atom, callee_atom, 10));
        let a1 = server.register_module(make_synthetic_caller(mod_a_atom, mod_b_atom, callee_atom));
        let b1_id = server.active_id_of(mod_b_atom).unwrap();
        let a1_id = server.active_id_of(mod_a_atom).unwrap();

        let caller_epoch_1 = a1.module_epoch.get();
        let callee_epoch_1 = b1.module_epoch.get();
        let vm_epoch_1 = server.epoch();
        assert_eq!(server.module_epoch_of(mod_a_atom), caller_epoch_1);
        assert_eq!(server.module_epoch_of(mod_b_atom), callee_epoch_1);
        assert_eq!(
            server.mod_gen_epochs_slice()[b1_id as usize].load(Ordering::Acquire),
            callee_epoch_1
        );

        // Warm `mod_a`'s `ExportIC` (including a synthetic JIT RX pointer) targeting `mod_b:callee/1`.
        let (resolved_b1_id, b1_entry_pc) =
            server.resolve_export(mod_b_atom, callee_atom, 1).unwrap();
        assert_eq!(resolved_b1_id, b1_id);
        a1.export_ics[0].populate_with_rx(callee_epoch_1, b1_id, b1_entry_pc, 0xDEAD_BEEF_1000);
        assert_eq!(
            a1.export_ics[0].probe_with_rx(server.module_epoch_of(mod_b_atom)),
            Some((b1_id, b1_entry_pc, 0xDEAD_BEEF_1000))
        );

        // 1. Publish unrelated `other_mod`: VM-global `server.epoch()` increments,
        //    but neither `mod_a` nor `mod_b` `ModuleEpoch` changes, and `mod_a -> mod_b` ExportIC stays warm!
        let other_m = server.register_module(make_synthetic_callee(other_atom, callee_atom, 99));
        let other_epoch_1 = other_m.module_epoch.get();
        let vm_epoch_2 = server.epoch();
        assert_ne!(vm_epoch_2, vm_epoch_1);
        assert_eq!(a1.module_epoch.get(), caller_epoch_1);
        assert_eq!(b1.module_epoch.get(), callee_epoch_1);
        assert_eq!(server.module_epoch_of(mod_a_atom), caller_epoch_1);
        assert_eq!(server.module_epoch_of(mod_b_atom), callee_epoch_1);
        assert_eq!(
            a1.export_ics[0].probe_with_rx(server.module_epoch_of(mod_b_atom)),
            Some((b1_id, b1_entry_pc, 0xDEAD_BEEF_1000)),
            "unrelated module load must not invalidate mod_a -> mod_b ExportIC"
        );
        assert_eq!(
            a1.export_ics[0].probe_with_rx(
                server.mod_gen_epochs_slice()[b1_id as usize].load(Ordering::Acquire)
            ),
            Some((b1_id, b1_entry_pc, 0xDEAD_BEEF_1000)),
            "JIT per-mod_id epoch slot for b1 must stay warm across unrelated loads"
        );

        // 2. Reload `mod_b` -> `callee_epoch_2` increments, `mod_gen_epochs[b1_id]` zeroes (`b1` -> `old`),
        //    and `mod_a`'s ExportIC immediately misses on both Interp and JIT probes while `mod_a`'s own
        //    `caller_epoch_1` stays intact. Re-warming `ExportIC` for `b2` restores fast-path hits.
        let b2 = server.register_module(make_synthetic_callee(mod_b_atom, callee_atom, 20));
        let b2_id = server.active_id_of(mod_b_atom).unwrap();
        assert_ne!(b2_id, b1_id);
        assert!(b1.is_old_generation());
        let callee_epoch_2 = b2.module_epoch.get();
        assert_ne!(callee_epoch_2, callee_epoch_1);
        assert_eq!(a1.module_epoch.get(), caller_epoch_1);
        assert_eq!(
            server.mod_gen_epochs_slice()[b1_id as usize].load(Ordering::Acquire),
            0,
            "retired generation b1 mod_gen_epochs slot must zero immediately"
        );
        assert!(
            a1.export_ics[0]
                .probe(server.module_epoch_of(mod_b_atom))
                .is_none(),
            "Interp ExportIC probe must miss after target reload"
        );
        assert!(
            a1.export_ics[0]
                .probe_with_rx(
                    server.mod_gen_epochs_slice()[b1_id as usize].load(Ordering::Acquire)
                )
                .is_none(),
            "JIT ExportIC probe against b1_id must miss after target reload"
        );

        let (_, b2_entry_pc) = server.resolve_export(mod_b_atom, callee_atom, 1).unwrap();
        a1.export_ics[0].populate_with_rx(callee_epoch_2, b2_id, b2_entry_pc, 0xDEAD_BEEF_2000);
        assert_eq!(
            a1.export_ics[0].probe_with_rx(server.module_epoch_of(mod_b_atom)),
            Some((b2_id, b2_entry_pc, 0xDEAD_BEEF_2000))
        );

        // 3. Reload `mod_a` -> `caller_epoch_2` increments and `a1` transitions to `old` (`mod_gen_epochs[a1_id] == 0`).
        let a2 = server.register_module(make_synthetic_caller(mod_a_atom, mod_b_atom, callee_atom));
        let caller_epoch_2 = a2.module_epoch.get();
        assert_ne!(caller_epoch_2, caller_epoch_1);
        assert!(a1.is_old_generation());
        assert_eq!(
            server.mod_gen_epochs_slice()[a1_id as usize].load(Ordering::Acquire),
            0
        );
        a2.export_ics[0].populate_with_rx(callee_epoch_2, b2_id, b2_entry_pc, 0xDEAD_BEEF_2000);
        assert!(
            a2.export_ics[0]
                .probe_with_rx(server.module_epoch_of(mod_b_atom))
                .is_some()
        );

        // 4. `TraceCodeBarrier` (`bump_trace_code_barrier`) -> bumps VM `epoch()` AND every
        //    per-module `ModuleEpoch` + `mod_gen_epochs`, invalidating all warm `ExportIC`s globally!
        let vm_epoch_before_trace = server.epoch();
        server.bump_trace_code_barrier();
        assert_ne!(server.epoch(), vm_epoch_before_trace);
        assert_ne!(a2.module_epoch.get(), caller_epoch_2);
        assert_ne!(b2.module_epoch.get(), callee_epoch_2);
        assert_ne!(other_m.module_epoch.get(), other_epoch_1);
        assert!(
            a2.export_ics[0]
                .probe_with_rx(server.module_epoch_of(mod_b_atom))
                .is_none(),
            "TraceCodeBarrier must invalidate warm ExportIC on Interp path"
        );
        assert!(
            a2.export_ics[0]
                .probe_with_rx(
                    server.mod_gen_epochs_slice()[b2_id as usize].load(Ordering::Acquire)
                )
                .is_none(),
            "TraceCodeBarrier must invalidate warm ExportIC on JIT mod_gen_epochs path"
        );

        // 5. Purge old `mod_b`, then `delete_module(mod_b)` -> `module_epoch_of(mod_b)` becomes `0`
        //    so `probe(0)` always misses!
        assert!(!server.purge(mod_b_atom, |_| 0));
        let ep_after_re_warm = server.module_epoch_of(mod_b_atom);
        a2.export_ics[0].populate(ep_after_re_warm, b2_id, b2_entry_pc);
        assert!(a2.export_ics[0].probe(ep_after_re_warm).is_some());
        assert_eq!(server.delete_module(mod_b_atom), Ok(true));
        assert_eq!(server.module_epoch_of(mod_b_atom), 0);
        assert!(
            a2.export_ics[0]
                .probe(server.module_epoch_of(mod_b_atom))
                .is_none()
        );
    }
    assert_eq!(Code::live_bytes(), baseline_code);
}

#[test]
fn real_xcache_beam_fixtures_preserve_export_ic_across_unrelated_loads_and_reclaim_code_bytes() {
    let _guard = CODE_ORIGIN_LOCK.lock().unwrap();
    let baseline_code = Code::live_bytes();
    {
        let atoms = AtomTable::with_bootstrap();
        let mut server = CodeServer::new();

        let caller_bytes = std::fs::read(shared_fixture_path("xcache_caller")).unwrap();
        let gen1_bytes = std::fs::read(shared_fixture_path("xcache_target_gen1")).unwrap();
        let gen2_bytes = std::fs::read(shared_fixture_path("xcache_target_gen2")).unwrap();
        let arith_bytes = std::fs::read(shared_fixture_path("arith")).unwrap();

        let target_atom = atoms.intern("xcache_target");
        let mut gen1_mod = load_beam_module(&gen1_bytes, &atoms).unwrap();
        gen1_mod.name_atom = target_atom;
        server.register_module(gen1_mod);

        let caller_mod = server.register_module(load_beam_module(&caller_bytes, &atoms).unwrap());
        let ext = caller_mod
            .ext_calls
            .iter()
            .find(|e| e.mod_atom == target_atom)
            .expect("xcache_caller must import xcache_target");

        let ep1 = server.module_epoch_of(target_atom);
        let (tid1, pc1) = server
            .resolve_export(ext.mod_atom, ext.fun_atom, ext.arity)
            .unwrap();
        caller_mod.export_ics[ext.export_ic_idx as usize].populate(ep1, tid1, pc1);
        assert_eq!(
            caller_mod.export_ics[ext.export_ic_idx as usize]
                .probe(server.module_epoch_of(target_atom)),
            Some((tid1, pc1))
        );

        // Unrelated real `.beam` load (`arith.beam`) leaves `xcache_caller -> xcache_target` IC warm.
        server.register_module(load_beam_module(&arith_bytes, &atoms).unwrap());
        assert_eq!(
            caller_mod.export_ics[ext.export_ic_idx as usize]
                .probe(server.module_epoch_of(target_atom)),
            Some((tid1, pc1))
        );

        // Reloading `xcache_target` with `gen2` invalidates the cached `ep1` entry.
        let mut gen2_mod = load_beam_module(&gen2_bytes, &atoms).unwrap();
        gen2_mod.name_atom = target_atom;
        server.register_module(gen2_mod);
        assert!(
            caller_mod.export_ics[ext.export_ic_idx as usize]
                .probe(server.module_epoch_of(target_atom))
                .is_none()
        );
    }
    assert_eq!(Code::live_bytes(), baseline_code);
}
