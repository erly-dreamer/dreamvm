use super::*;

fn module(atom: u32) -> CodeModule {
    CodeModule::new(atom, &[Insn::ret(0)], Arc::from([RawWord::nil()]), &[], 0)
}

#[test]
fn epoch_rollover_skips_zero() {
    let epoch = ModuleEpoch::new(u64::MAX);
    assert_eq!(epoch.bump(), 1);
    assert_eq!(epoch.get(), 1);
    assert_eq!(epoch.bump(), 2);
}

#[test]
fn boot_restore_owns_the_captured_slot_epoch() {
    let mut server = CodeServer::new();
    let name = 7;
    server.register_module(module(name));
    server.register_module(module(name));
    let template_epoch = &server.slots[&name].epoch;
    let captured_epoch = u64::MAX - 1;
    template_epoch
        .counter
        .store(captured_epoch, Ordering::Release);
    let snapshot = server.export_boot_snapshot();
    assert_eq!(snapshot.slots[0].epoch, captured_epoch);
    assert_eq!(template_epoch.bump(), u64::MAX);
    let restored = CodeServer::from_boot_snapshot(
        snapshot_codec::CodeServerRestoreInput {
            epoch: snapshot.epoch,
            modules_by_id: &snapshot.modules_by_id,
            module_atoms_by_id: &snapshot.module_atoms_by_id,
            slots: &snapshot.slots,
            active_export_stubs: &snapshot.active_export_stubs,
            fun_entries: &snapshot.fun_entries,
            fun_identities: &snapshot.fun_identities,
            literal_source: dreamvm_core_heap::literal_pool::LiteralWordsSource::Owned(
                snapshot.literal_words,
            ),
            literal_blocks: vec![],
            persistent_terms: &snapshot.persistent_terms,
            app_env: snapshot.app_env,
            started_apps: &snapshot.started_apps,
            autoload_paths: &snapshot.autoload_paths,
            autoload_handed_off: snapshot.autoload_handed_off,
            autoload_kept: snapshot.autoload_kept,
            code_server_started: snapshot.code_server_started,
            boot_started: snapshot.boot_started,
            export_redirect: snapshot.export_redirect,
            boot_init: snapshot.boot_init,
            literal_area_collector: snapshot.literal_area_collector,
            init_args: snapshot.init_args,
            plain_args: snapshot.plain_args,
            isolate_fresh_ics: false,
        },
        dreamvm_core_heap::cold_resources::SharedColdResourceTable::default(),
        |_| None,
    );
    assert_eq!(restored.module_epoch_of(name), captured_epoch);
    let slot = &restored.slots[&name];
    assert!(!Arc::ptr_eq(&slot.epoch, template_epoch));
    for (id, code) in slot.curr.iter().chain(&slot.old) {
        assert!(Arc::ptr_eq(
            code,
            restored.modules_by_id[*id as usize].as_ref().unwrap()
        ));
        assert!(Arc::ptr_eq(
            code,
            snapshot.modules_by_id[*id as usize].as_ref().unwrap()
        ));
    }
    let current = slot.curr.as_ref().unwrap().0 as usize;
    assert_eq!(
        restored.mod_gen_epochs_slice()[current].load(Ordering::Acquire),
        captured_epoch
    );
    assert_eq!(slot.epoch.bump(), u64::MAX);
    assert_eq!(template_epoch.bump(), 1);
    assert_eq!(slot.epoch.get(), u64::MAX);
}

#[test]
fn policy_change_keeps_pending_code_indexes_and_epoch_together() {
    let mut server = CodeServer::new();
    let name = 7;
    let (id, pending) = server.stage_on_load(module(name), RawWord::nil()).unwrap();
    pending.publish_jit_rx_with_fast(1, &[2], Arc::new(()));
    let previous_view = server.clone();
    let previous_epoch = &previous_view.slots[&name].epoch;
    let epoch = previous_epoch.get();

    server.set_sandbox_policy_mut(SandboxPolicy::pure_script());

    let slot = &server.slots[&name];
    let indexed = server.modules_by_id[id as usize].as_ref().unwrap();
    assert!(Arc::ptr_eq(indexed, &slot.pending.as_ref().unwrap().1));
    assert!(Arc::ptr_eq(&slot.epoch, previous_epoch));
    assert_eq!(slot.epoch.get(), epoch);
    assert!(indexed.jit_keepalive_ref().is_none());
    assert_eq!(
        previous_view.get_pending(name).unwrap().rx_entry_for_pc(0),
        0
    );
    assert_ne!(server.view_stamp(), previous_view.view_stamp());
}

#[test]
fn clearing_native_entries_retires_occupied_compilation_slots() {
    let code = module(7);
    let owner = Arc::new(());
    code.publish_jit_rx_with_fast(1, &[2], owner.clone());
    code.clear_jit_entries_and_ics();
    for _ in 0..JIT_WARMUP_THRESHOLD {
        code.note_warmup_call(0);
    }
    assert!(!code.try_claim_warmup_compile());
    assert_eq!(Arc::strong_count(&owner), 2);
    assert_eq!(code.rx_entry_for_pc(0), 0);
    assert_eq!(code.fast_jit_entry(0), 0);
}

#[test]
fn replacing_autoload_source_retries_a_miss() {
    let server = CodeServer::new();
    server.set_autoloader(Arc::new(|_, _| None));
    assert!(server.fetch_autoload_bytes(7, "example").is_none());
    assert!(!server.may_have_code(7));
    server.set_autoloader(Arc::new(|_, _| Some((vec![1], "example.beam".into()))));
    assert!(server.may_have_code(7));
    assert_eq!(server.fetch_autoload_bytes(7, "example"), Some(vec![1]));
}

#[test]
fn code_server_nif_audit_can_unregister_itself() {
    let server = Arc::new(CodeServer::new());
    let weak = Arc::downgrade(&server);
    server.set_deny_dynamic_nifs(
        true,
        Some(Arc::new(move |_, _| {
            let server = weak.upgrade().unwrap();
            // Try the write first so a regression fails instead of deadlocking the test.
            drop(
                server
                    .nif_reject_audit
                    .try_write()
                    .expect("audit runs outside read lock"),
            );
            server.set_deny_dynamic_nifs(false, None);
        })),
    );
    server.note_nif_load_rejected("example", "example.so");
    assert!(!server.is_dynamic_nif_denied());
}

#[test]
fn cow_weaving_preserves_descriptors_and_line_precedence() {
    let mut code = CodeModule::new(7, &[Insn::ret(0); 5], Arc::from([RawWord::nil()]), &[], 0);
    code.functions = alloc_code_slice(&[
        FunctionDesc {
            fun_atom: 8,
            arity: 0,
            is_exported: true,
            func_info_pc: 0,
            entry_pc: 1,
        },
        FunctionDesc {
            fun_atom: 9,
            arity: 0,
            is_exported: true,
            func_info_pc: 2,
            entry_pc: 3,
        },
    ]);
    code.map_key_ics = alloc_code_vec_with(1, |_| MapKeyIC::new(42));
    code.bif_ics = alloc_code_vec_with(1, |_| BifIC::new(123));
    code.line_spans = alloc_code_slice(&[
        LineSpanEntry {
            pc: 1,
            file_idx: 0,
            line: 8,
        },
        LineSpanEntry {
            pc: 2,
            file_idx: 0,
            line: 9,
        },
        LineSpanEntry {
            pc: 3,
            file_idx: 0,
            line: 8,
        },
    ]);
    code.debug_line_sites = alloc_code_slice(&[
        DebugLineSite { pc: 1, line: 9 },
        DebugLineSite { pc: 4, line: 10 },
        DebugLineSite { pc: 4, line: 11 },
    ]);
    let woven = code.weave_cow_instrumented();
    assert_eq!(woven.cow_debug_line_at(1), Some(8));
    assert_eq!(woven.cow_debug_line_at(2), None);
    assert_eq!(woven.cow_debug_line_at(3), Some(8));
    assert_eq!(woven.cow_debug_line_at(4), Some(10));
    assert_eq!(woven.map_key_ics[0].atom_idx, 42);
    assert_eq!(woven.bif_ics[0].arity_and_name, 123);
}
