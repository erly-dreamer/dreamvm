#![forbid(unsafe_code)]
#![allow(missing_docs, clippy::missing_errors_doc, clippy::missing_panics_doc)]

//! Export inline-cache lifetime across unrelated module loads, using real BEAM fixtures:
//! `CodeServer` epochs, `ExportIC` probe/populate/invalidation over sequential target
//! generations, and the `OriginAlloc<Code>` byte reclaim around them.

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use dreamvm_core_code::CodeServer;
use dreamvm_core_code::beam_loader::load_beam_module;
use dreamvm_core_heap::{AllocCategory, Code};
use dreamvm_core_word::AtomTable;

static CODE_ORIGIN_LOCK: Mutex<()> = Mutex::new(());

fn shared_fixture_path(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../dreamvm-test-support/fixtures")
        .join(format!("{name}.beam"))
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
