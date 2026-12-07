use super::*;
use dreamvm_core_heap::bigint::BigInt;

fn module(atom: u32) -> CodeModule {
    CodeModule::new(atom, &[Insn::ret(0)], Arc::from([RawWord::nil()]), &[], 0)
}

#[test]
fn on_load_hook_error_and_unwind_retire_only_the_pending_generation() {
    let mut server = CodeServer::new();
    let name = 7;
    let current = server.register_module(module(name));
    let current_id = server.active_id_of(name);
    let epoch = server.module_epoch_of(name);
    let pending = || {
        let mut code = module(name);
        code.literal_pool =
            LiteralSnapshot::from_words(&[RawWord::nil(), RawWord::small(42), RawWord::nil()]);
        code
    };

    assert_eq!(
        server
            .load_with_on_load(pending(), |_| Err("hook rejected"))
            .err(),
        Some("hook rejected")
    );
    assert!(server.get_pending(name).is_none());
    assert!(server.modules_by_id[1].is_none());
    assert_eq!(server.literal_pool().take_notifications(), 1);
    assert_eq!(server.module_epoch_of(name), epoch);

    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        server.load_with_on_load::<()>(pending(), |code| {
            assert!(code.literal_block.is_some());
            panic!("hook unwound");
        })
    }));
    assert_eq!(
        result.err().unwrap().downcast_ref::<&str>(),
        Some(&"hook unwound")
    );
    assert!(server.get_pending(name).is_none());
    assert!(server.modules_by_id[2].is_none());
    assert_eq!(server.literal_pool().take_notifications(), 1);
    assert_eq!(server.active_id_of(name), current_id);
    assert!(Arc::ptr_eq(server.get_active(name).unwrap(), &current));
    assert_eq!(server.module_epoch_of(name), epoch);
}

#[test]
fn export_identities_are_independent_of_pending_callability() {
    let mut server = CodeServer::new();
    let (name, imported, fun) = (7, 8, 9);
    let mut candidate = module(name);
    candidate.exports.insert((fun, 0), 0);
    candidate.imports_table = alloc_code_slice(&[ImportDesc {
        mod_atom: imported,
        fun_atom: fun,
        arity: 0,
    }]);

    server.make_export_stub(imported, fun, 1);
    assert!(!server.export_entry_active(imported, fun, 1));
    assert_eq!(server.delete_module(name), Ok(false));
    assert!(server.export_entry_active(imported, fun, 1));

    server.stage_on_load(candidate, RawWord::nil()).unwrap();
    assert_eq!(server.resolve_export(name, fun, 0), None);
    assert!(server.abort_on_load(name));
    assert_eq!(server.resolve_export(name, fun, 0), None);
    assert!(server.export_entry_active(imported, fun, 0));
}

#[test]
fn hard_purge_keeps_the_old_generation_if_the_callback_unwinds() {
    let mut server = CodeServer::new();
    let name = 7;
    let mut first = module(name);
    first.literal_pool =
        LiteralSnapshot::from_words(&[RawWord::nil(), RawWord::small(42), RawWord::nil()]);
    let old = server.register_module(first);
    let old_id = server.active_id_of(name).unwrap();
    server.register_module(module(name));
    let curr_id = server.active_id_of(name);

    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        server.purge(name, |id| {
            assert_eq!(id, old_id);
            panic!("host purge callback unwound");
        })
    }));
    assert!(result.is_err());
    assert_eq!(server.old_id_of(name), Some(old_id));
    assert_eq!(server.active_id_of(name), curr_id);
    assert!(Arc::ptr_eq(
        server.modules_by_id[old_id as usize].as_ref().unwrap(),
        &old
    ));
    assert!(server.purge(name, |_| 1));
    assert!(server.modules_by_id[old_id as usize].is_none());
}

#[test]
fn explicit_import_contract_requires_an_export_from_a_loaded_callee() {
    let (caller, callee, fun) = (1, 2, 3);
    let mut candidate = module(caller);
    let mut types = ModuleTypeTable::empty();
    types.typed_imports = alloc_code_vec_with(1, |_| TypedImportContract {
        mod_atom: callee,
        fun_atom: fun,
        arity: 0,
        caller_fun_atom: 0,
        caller_arity: 0,
        sig_fingerprint: 1,
        mod_name: alloc_code_slice(b"callee"),
        fun_name: alloc_code_slice(b"f"),
        caller_fun_name: alloc_code_slice(b"*"),
        expected_sig: alloc_code_slice(b"() -> integer()"),
    });
    candidate.type_table = type_table::LazyTypeTable::ready(types);
    let mut server = CodeServer::new();
    assert!(
        server
            .collect_reload_signature_mismatches(&candidate)
            .is_empty()
    );
    server.register_module(module(callee));
    let errors = server.collect_reload_signature_mismatches(&candidate);
    assert_eq!(errors.len(), 1);
    assert_eq!(errors[0].actual, "<missing export>");

    let mut untyped = module(callee);
    untyped.exports.insert((fun, 0), 0);
    server.register_module(untyped);
    assert!(
        server
            .collect_reload_signature_mismatches(&candidate)
            .is_empty()
    );
    server.register_module(candidate);
    let errors = server.collect_reload_signature_mismatches(&module(callee));
    assert_eq!(errors.len(), 1);
    assert_eq!(errors[0].actual, "<missing export>");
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
    // The boot image keeps the `system_logger` setting a booted logger chose.
    let logger = RawWord::local_pid(0, 0, 9).0;
    server.system_logger.store(logger, Ordering::Release);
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
            retired_lambdas: &snapshot.retired_lambdas,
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
            system_logger: snapshot.system_logger,
            init_args: snapshot.init_args,
            plain_args: snapshot.plain_args,
            isolate_fresh_ics: false,
        },
        dreamvm_core_heap::cold_resources::SharedColdResourceTable::default(),
        |_| None,
    );
    assert_eq!(restored.module_epoch_of(name), captured_epoch);
    assert_eq!(restored.system_logger.load(Ordering::Acquire), logger);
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
    assert!(pending.publish_jit_rx_with_fast(0, 1, &[2], Arc::new(())));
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
        1
    );
    assert_ne!(server.view_stamp(), previous_view.view_stamp());
}

#[test]
fn clearing_native_entries_retires_occupied_compilation_slots() {
    let code = Arc::new(module(7));
    let owner = Arc::new(());
    code.publish_jit_rx_with_fast(0, 1, &[2], owner.clone());
    code.clear_jit_entries_and_ics();
    for _ in 0..JIT_WARMUP_THRESHOLD {
        code.note_warmup_call(0);
    }
    assert!(code.try_claim_tierup(0).is_none());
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

/// A module whose one literal is the tuple `{Name}`, after the reserved `[]`.
fn module_with_literal(name: u32) -> CodeModule {
    let mut code = module(name);
    code.literal_pool = LiteralSnapshot::from_words(&[
        RawWord::nil(),
        RawWord::tuple_header(1),
        RawWord::small(i64::from(name)),
    ]);
    code.root_literals = alloc_code_slice(&[RawWord::direct(
        dreamvm_core_word::TAG_TUPLE,
        SPACE_LITERAL,
        1,
    )]);
    code
}

/// The element of `code`'s literal tuple, read through `literals`.
fn literal_element(code: &CodeModule, literals: &[RawWord]) -> Option<i64> {
    let tuple = code.root_literals[0];
    assert_eq!(tuple.ptr_space(), SPACE_LITERAL);
    literals[tuple.ptr_index() + 1].as_small()
}

/// A loaded module's literals are in the VM pool, read through `global_literals`. The module
/// keeps no snapshot of the pool: lazy loading publishes the pool between loads, so one per
/// module would hold a copy of the whole pool for each module as long as it stays loaded.
#[test]
fn loaded_modules_keep_no_pool_copy_and_preserve_spec_verified_attrs() {
    let atoms = dreamvm_core_word::AtomTable::new();
    let verified_key = atoms.intern("dreamvm_spec_verified");
    let mut server = CodeServer::new();
    for name in 7..12 {
        let loaded = server.register_module(module_with_literal(name));
        assert!(
            loaded.literal_pool.len() <= 1,
            "module {name} keeps a pool snapshot"
        );
        // A process that runs the module next publishes the pool.
        let _ = server.global_literals();
    }

    // A hand-built module whose `-dreamvm_spec_verified(true)` lives only in `attributes_lit`
    // (with `LazyTypeTable::empty()`) resolves via `is_spec_verified_with_literals` against
    // `global_literals()` after relocation clears its module-local literal snapshot.
    let mut verified = module(atoms.intern("synthetic_verified"));
    verified.literal_pool = LiteralSnapshot::from_words(&[
        RawWord::nil(),
        RawWord::atom(dreamvm_core_word::ATOM_TRUE),
        RawWord::nil(),
        RawWord::tuple_header(2),
        RawWord::atom(verified_key),
        RawWord::direct(dreamvm_core_word::TAG_CONS, SPACE_LITERAL, 1),
        RawWord::direct(dreamvm_core_word::TAG_TUPLE, SPACE_LITERAL, 3),
        RawWord::nil(),
    ]);
    verified.attributes_lit = RawWord::direct(dreamvm_core_word::TAG_CONS, SPACE_LITERAL, 6);
    assert!(verified.is_spec_verified(Some(&atoms)));
    let loaded_verified = server.register_module(verified);
    assert!(loaded_verified.literal_pool.len() <= 1);

    let literals = server.global_literals();
    assert!(loaded_verified.is_spec_verified_with_literals(&literals, Some(&atoms)));
    for name in 7..12 {
        let loaded = server.get_active(name).unwrap();
        assert_eq!(literal_element(loaded, &literals), Some(i64::from(name)));
        let clone = loaded.clone_with_fresh_ics();
        assert!(clone.literal_pool.len() <= 1);
        assert_eq!(literal_element(&clone, &literals), Some(i64::from(name)));
    }
}

/// A code server restored from a boot snapshot with fresh caches reads every module's
/// literals from the pool it restored without re-pinning the snapshot onto each module.
#[test]
fn a_restored_boot_snapshot_reads_each_modules_literals_without_pinning_pool_copies() {
    let atoms = dreamvm_core_word::AtomTable::new();
    let verified_key = atoms.intern("dreamvm_spec_verified");
    let verified_mod_atom = atoms.intern("boot_verified");

    let mut server = CodeServer::new();
    for name in 7..10 {
        server.register_module(module_with_literal(name));
        let _ = server.global_literals();
    }
    let mut verified = module(verified_mod_atom);
    verified.literal_pool = LiteralSnapshot::from_words(&[
        RawWord::nil(),
        RawWord::atom(dreamvm_core_word::ATOM_TRUE),
        RawWord::nil(),
        RawWord::tuple_header(2),
        RawWord::atom(verified_key),
        RawWord::direct(dreamvm_core_word::TAG_CONS, SPACE_LITERAL, 1),
        RawWord::direct(dreamvm_core_word::TAG_TUPLE, SPACE_LITERAL, 3),
        RawWord::nil(),
    ]);
    verified.attributes_lit = RawWord::direct(dreamvm_core_word::TAG_CONS, SPACE_LITERAL, 6);
    server.register_module(verified);

    let snapshot = server.export_boot_snapshot();
    let restored = CodeServer::from_boot_snapshot(
        snapshot_codec::CodeServerRestoreInput {
            epoch: snapshot.epoch,
            modules_by_id: &snapshot.modules_by_id,
            module_atoms_by_id: &snapshot.module_atoms_by_id,
            slots: &snapshot.slots,
            active_export_stubs: &snapshot.active_export_stubs,
            fun_entries: &snapshot.fun_entries,
            fun_identities: &snapshot.fun_identities,
            retired_lambdas: &snapshot.retired_lambdas,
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
            system_logger: snapshot.system_logger,
            init_args: snapshot.init_args,
            plain_args: snapshot.plain_args,
            isolate_fresh_ics: true,
        },
        dreamvm_core_heap::cold_resources::SharedColdResourceTable::default(),
        |_| None,
    );
    let literals = restored.global_literals();
    for name in 7..10 {
        let module = restored.get_active(name).unwrap();
        assert!(
            module.literal_pool.len() <= 1,
            "restored module {name} must not hold a copy of the literal pool"
        );
        assert_eq!(literal_element(module, &literals), Some(i64::from(name)));
    }
    let restored_verified = restored.get_active(verified_mod_atom).unwrap();
    assert!(restored_verified.literal_pool.len() <= 1);
    assert!(restored_verified.is_spec_verified_with_literals(&literals, Some(&atoms)));
}

#[test]
fn a_module_clone_gets_its_own_instance_and_claim() {
    let code = module(7);
    let claim_of = |code: &CodeModule| code.whole_module_claim(Ordering::Acquire);
    code.whole_module_claim
        .store(WHOLE_MODULE_COMPILING, Ordering::Release);
    let clone = code.clone_with_fresh_ics();
    assert_ne!(clone.instance_id(), code.instance_id());
    assert_eq!(claim_of(&clone), WHOLE_MODULE_IDLE);

    assert!(code.publish_jit_rx_with_fast(0, 1, &[2], Arc::new(())));
    assert!(!code.publish_jit_rx_with_fast(0, 3, &[4], Arc::new(())));
    assert_eq!(code.rx_entry_for_pc(0), 1);
    assert_eq!(claim_of(&code.clone_with_fresh_ics()), WHOLE_MODULE_READY);
    let stripped = code.clone_with_fresh_ics_without_jit();
    assert_eq!(claim_of(&stripped), WHOLE_MODULE_IDLE);

    code.clear_jit_entries_and_ics();
    assert_eq!(claim_of(&code), WHOLE_MODULE_REFUSED);
    // The retired code stays behind, so the clone can compile its replacement.
    assert_eq!(claim_of(&code.clone_with_fresh_ics()), WHOLE_MODULE_IDLE);
}

#[test]
fn lowering_the_surface_keeps_the_previous_views_native_entries() {
    let mut server = CodeServer::new();
    for name in [7, 8] {
        server.register_module(module(name));
    }
    let owner: NativeOwner = Arc::new(());
    let (whole, split) = (
        Arc::clone(server.get_active(7).unwrap()),
        Arc::clone(server.get_active(8).unwrap()),
    );
    assert!(whole.publish_jit_rx_with_fast(0, 1, &[2], Arc::clone(&owner)));
    assert!(split.publish_func_jit_rx_with_fast(0, 0, 3, 4, Arc::clone(&owner)));
    let previous_view = server.clone();

    server.set_sandbox_surface_mut(dreamvm_core_bif::SandboxSurface::PureScript);

    for (name, kept, rx) in [(7, whole, 1), (8, split, 3)] {
        assert!(Arc::ptr_eq(previous_view.get_active(name).unwrap(), &kept));
        let entry = kept.native_entry_for_call(0, 0).expect("kept entry");
        assert_eq!((entry.rx, Arc::ptr_eq(entry.owner, &owner)), (rx, true));
        let fresh = server.get_active(name).unwrap();
        assert_ne!(fresh.instance_id(), kept.instance_id());
        assert!(fresh.native_entry_for_call(0, 0).is_none());
        assert_eq!(
            fresh.whole_module_claim(Ordering::Acquire),
            WHOLE_MODULE_IDLE
        );
    }
}

#[test]
fn lowering_the_surface_separates_the_export_caches_of_cold_modules() {
    let with_call = || {
        let mut caller = module(7);
        caller.export_ics = alloc_code_vec_with(1, |_| ExportIC::new());
        caller
    };
    let mut server = CodeServer::new();
    server.register_module(with_call());
    let previous_view = server.clone();

    server.set_sandbox_surface_mut(dreamvm_core_bif::SandboxSurface::PureScript);

    let (old, new) = (
        previous_view.get_active(7).unwrap(),
        server.get_active(7).unwrap(),
    );
    assert!(!Arc::ptr_eq(old, new));
    old.export_ics[0].populate_with_rx(5, 1, 0, 0x10);
    assert_eq!(old.export_ics[0].probe_with_rx(5), Some((1, 0, 0x10)));
    assert_eq!(new.export_ics[0].probe_with_rx(5), None);

    // A module no one else holds is cleared in place.
    let mut server = CodeServer::new();
    server.register_module(with_call());
    let cold = server.get_active(7).unwrap();
    cold.export_ics[0].populate_with_rx(5, 1, 0, 0);
    let (instance, epoch) = (cold.instance_id(), cold.jit_epoch());
    server.set_sandbox_surface_mut(dreamvm_core_bif::SandboxSurface::PureScript);
    let cleared = server.get_active(7).unwrap();
    assert_eq!(cleared.instance_id(), instance);
    assert_ne!(cleared.jit_epoch(), epoch);
    assert_eq!(cleared.export_ics[0].probe_with_rx(5), None);
}

#[test]
fn a_retired_function_has_no_native_entry() {
    let code = module(7);
    assert!(code.publish_func_jit_rx_with_fast(0, 0, 3, 4, Arc::new(())));
    assert!(code.native_entry_for_call(0, 0).is_some());
    code.clear_jit_entries_and_ics();
    assert!(code.native_entry_for_call(0, 0).is_none());
}

#[test]
fn clearing_while_claiming_and_publishing_leaves_no_claim_behind() {
    for round in 0..300 {
        let code = Arc::new(module(7));
        let start = std::sync::Barrier::new(3);
        std::thread::scope(|scope| {
            scope.spawn(|| {
                start.wait();
                for _ in 0..20 {
                    code.clear_jit_entries_and_ics();
                }
            });
            for publishes in [false, true] {
                let (code, start) = (&code, &start);
                scope.spawn(move || {
                    start.wait();
                    for _ in 0..20 {
                        for _ in 0..JIT_WARMUP_THRESHOLD {
                            code.note_warmup_call(0);
                        }
                        let Some(token) = code.try_claim_tierup(0) else {
                            continue;
                        };
                        if publishes && round % 2 == 0 {
                            code.publish_jit_rx_with_fast(token.epoch(), 1, &[2], Arc::new(()));
                        }
                    }
                });
            }
        });
        let claim = code.whole_module_claim(Ordering::Acquire);
        let published = code.rx_entry_for_pc(0) != 0;
        match claim {
            WHOLE_MODULE_READY => assert!(published),
            // Published, then cleared.
            WHOLE_MODULE_REFUSED => assert!(!published && code.jit_keepalive_ref().is_some()),
            WHOLE_MODULE_IDLE => {
                for _ in 0..JIT_WARMUP_THRESHOLD {
                    code.note_warmup_call(0);
                }
                assert!(code.try_claim_tierup(0).is_some(), "claimable again");
            }
            other => panic!("round {round}: claim {other}"),
        }
    }
}

#[test]
fn a_module_is_published_as_a_whole_or_by_function() {
    for _ in 0..300 {
        let code = module(7);
        let start = std::sync::Barrier::new(3);
        let owners: [NativeOwner; 2] = [Arc::new(1u8), Arc::new(2u8)];
        let (whole, function, clone) = std::thread::scope(|scope| {
            let whole = scope.spawn(|| {
                start.wait();
                code.publish_jit_rx_with_fast(0, 1, &[2], Arc::clone(&owners[0]))
            });
            let function = scope.spawn(|| {
                start.wait();
                code.publish_func_jit_rx_with_fast(0, 0, 3, 4, Arc::clone(&owners[1]))
            });
            start.wait();
            let clone = code.clone_with_fresh_ics();
            (whole.join().unwrap(), function.join().unwrap(), clone)
        });
        assert_ne!(whole, function, "exactly one publishes");
        let (rx, owner) = if whole {
            (1, &owners[0])
        } else {
            (3, &owners[1])
        };
        let is_winner = |code: &CodeModule, entry: NativeEntry<'_>| {
            entry.rx == rx && code.fast_jit_entry(0) == rx + 1 && Arc::ptr_eq(entry.owner, owner)
        };
        let entry = code.native_entry_for_call(0, 0).expect("published");
        assert!(is_winner(&code, entry));
        // The clone has all of the publication or nothing.
        match clone.native_entry_for_call(0, 0) {
            Some(entry) => assert!(is_winner(&clone, entry)),
            None => assert_eq!(clone.fast_jit_entry(0), 0),
        }
    }
}

#[test]
fn code_op_receipts_belong_to_one_operation() {
    let cs = CodeServer::new();
    let key = |kind| CodeOpReceiptKey {
        caller: 7,
        op_id: cs.alloc_code_op_id(),
        kind,
    };
    let result = |outcome| CodeOpResult {
        module: 1,
        expected_gen: None,
        published_cs_ver: cs.view_version(),
        outcome,
    };
    let (abandoned, purge, delete) = (
        key(CodeOpKind::Delete),
        key(CodeOpKind::Purge),
        key(CodeOpKind::Delete),
    );
    assert!(abandoned.op_id < purge.op_id && purge.op_id < delete.op_id);
    for receipt in [abandoned, delete] {
        cs.enqueue_code_op(StagedCodeOp::Delete { module: 1, receipt });
    }
    cs.enqueue_code_op(StagedCodeOp::Purge {
        module: 1,
        receipt: purge,
        step: PurgeStep::Complete,
    });

    // A caller that stopped waiting leaves nothing behind, whichever comes first.
    cs.discard_code_op_outcome(abandoned);
    cs.record_code_op_outcome(abandoned, result(CodeOpOutcome::NotLoaded));
    assert_eq!(cs.peek_code_op_outcome(abandoned), None);
    cs.record_code_op_outcome(purge, result(CodeOpOutcome::Purged));
    assert_eq!(cs.take_code_op_outcome(delete), None);
    assert_eq!(cs.peek_code_op_outcome(delete), None);
    cs.record_code_op_outcome(delete, result(CodeOpOutcome::Deleted));

    let deleted = Some(result(CodeOpOutcome::Deleted));
    assert_eq!(cs.peek_code_op_outcome(delete), deleted);
    assert_eq!(cs.take_code_op_outcome(delete), deleted);
    assert_eq!(cs.take_code_op_outcome(delete), None);
    assert_eq!(
        cs.take_code_op_outcome(purge),
        Some(result(CodeOpOutcome::Purged))
    );
}

#[test]
fn a_load_origin_becomes_the_modules_with_the_generation_its_load_installs() {
    let mut cs = CodeServer::new();
    let key = |op_id| CodeOpReceiptKey {
        caller: u64::MAX,
        op_id,
        kind: CodeOpKind::LoadBinary,
    };
    let result = |cs: &CodeServer, outcome| CodeOpResult {
        module: 9,
        expected_gen: None,
        published_cs_ver: cs.view_version(),
        outcome,
    };
    // Queues a load of module 9 whose caller says it came from `origin`.
    let queue = |cs: &CodeServer, receipt, origin| {
        cs.expect_load_origin(receipt, 9, origin);
        cs.enqueue_binary_load_for(9, StagedImage::Decoded(Box::new(module(9))), Some(receipt));
    };
    let install = |cs: &mut CodeServer| {
        assert!(cs.pop_staged_binary_load().is_some());
        cs.soft_purge(9, |_| false);
        cs.load_together(vec![module(9)]).expect("install");
    };
    let (first, second, failed, abandoned) = (key(1), key(2), key(3), key(4));

    queue(&cs, first, LoadOrigin::File("/first.beam".into()));
    assert_eq!(cs.load_origin(9), None, "a queued load has no origin yet");
    install(&mut cs);
    assert_eq!(
        cs.load_origin(9),
        Some(LoadOrigin::File("/first.beam".into())),
        "the origin is visible as soon as the generation is installed, before any answer"
    );

    // The second origin is a list of integers that is no string.
    let ints = vec![BigInt::from(-1), BigInt::from(1_114_112)];
    queue(&cs, second, LoadOrigin::IntList(ints.clone()));
    install(&mut cs);
    assert_eq!(cs.load_origin(9), Some(LoadOrigin::IntList(ints.clone())));
    assert_eq!(cs.autoload_path(9), None, "a list origin names no file");
    cs.record_code_op_outcome(first, result(&cs, CodeOpOutcome::Loaded));
    cs.record_code_op_outcome(second, result(&cs, CodeOpOutcome::Loaded));
    assert_eq!(cs.load_origin(9), Some(LoadOrigin::IntList(ints)));

    // A load that never installs leaves the origin alone.
    queue(&cs, failed, LoadOrigin::File("/failed.beam".into()));
    assert!(cs.pop_staged_binary_load().is_some());
    cs.record_code_op_outcome(failed, result(&cs, CodeOpOutcome::OnLoadFailed));
    assert!(matches!(cs.load_origin(9), Some(LoadOrigin::IntList(_))));

    // A caller that stops waiting does not take its queued load's origin with it.
    queue(&cs, abandoned, LoadOrigin::Marker(77));
    cs.discard_code_op_outcome(abandoned);
    install(&mut cs);
    assert_eq!(cs.load_origin(9), Some(LoadOrigin::Marker(77)));
    cs.record_code_op_outcome(abandoned, result(&cs, CodeOpOutcome::Loaded));
    assert_eq!(cs.load_origin(9), Some(LoadOrigin::Marker(77)));
}

#[test]
fn a_later_autoload_path_replaces_an_atom_or_list_origin() {
    let mut cs = CodeServer::new();
    for (earlier, path) in [
        (LoadOrigin::Marker(77), "/disk/m.beam"),
        (LoadOrigin::IntList(vec![BigInt::from(-1)]), "/disk/n.beam"),
    ] {
        cs.shared
            .installing_origins
            .lock()
            .unwrap()
            .insert(9, (None, earlier.clone()));
        cs.soft_purge(9, |_| false);
        cs.load_together(vec![module(9)]).expect("load");
        assert_eq!(cs.load_origin(9), Some(earlier));

        cs.set_autoload_path(9, path.into());
        cs.soft_purge(9, |_| false);
        cs.load_together(vec![module(9)]).expect("reload");
        assert_eq!(
            cs.load_origin(9),
            Some(LoadOrigin::File(path.into())),
            "an older atom origin must not shadow the file a later autoload read"
        );
    }
}

#[test]
fn a_refused_second_load_leaves_the_pending_loads_origin_and_views_alone() {
    let mut cs = CodeServer::new();
    let key = |op_id| CodeOpReceiptKey {
        caller: u64::MAX,
        op_id,
        kind: CodeOpKind::LoadBinary,
    };
    let queue = |cs: &CodeServer, receipt, origin| {
        cs.expect_load_origin(receipt, 9, origin);
        cs.enqueue_binary_load_for(9, StagedImage::Decoded(Box::new(module(9))), Some(receipt));
        assert!(cs.pop_staged_binary_load().is_some());
    };
    let (first, second) = (key(1), key(2));

    // The first load stays pending its `on_load` function.
    queue(&cs, first, LoadOrigin::File("/first.beam".into()));
    cs.stage_on_load(module(9), RawWord::nil()).expect("stage");
    assert_eq!(
        cs.load_origin(9),
        None,
        "a pending generation is not current"
    );

    // The second is popped while the first is pending, and refused.
    queue(&cs, second, LoadOrigin::Marker(77));
    assert_eq!(
        cs.stage_on_load(module(9), RawWord::nil()).map(|_| ()),
        Err(CodeLoadError::OnLoadAlreadyPending)
    );
    cs.record_code_op_outcome(
        second,
        CodeOpResult {
            module: 9,
            expected_gen: None,
            published_cs_ver: cs.view_version(),
            outcome: CodeOpOutcome::Refused,
        },
    );

    // A reader of the view before the commit keeps the origin that view had; the committed
    // view carries the first load's origin together with its generation.
    let before = cs.clone();
    cs.commit_on_load(9).expect("commit");
    assert_eq!(before.load_origin(9), None);
    assert_eq!(
        cs.load_origin(9),
        Some(LoadOrigin::File("/first.beam".into())),
        "the refused load neither replaced nor took the pending load's origin"
    );

    // An aborted `on_load` leaves the origin of the generation that stays current.
    queue(&cs, key(3), LoadOrigin::Marker(88));
    cs.soft_purge(9, |_| false);
    cs.stage_on_load(module(9), RawWord::nil()).expect("stage");
    let published = cs.clone();
    assert!(cs.abort_on_load(9));
    assert_eq!(
        cs.load_origin(9),
        Some(LoadOrigin::File("/first.beam".into()))
    );
    assert_eq!(published.load_origin(9), cs.load_origin(9));
}

#[test]
fn a_receipt_answers_only_the_module_and_generation_asked_for() {
    let result = |module, expected_gen| CodeOpResult {
        module,
        expected_gen,
        published_cs_ver: 0,
        outcome: CodeOpOutcome::Loaded,
    };
    let pending = |expected_gen| PendingCodeOp {
        op_id: 1,
        kind: CodeOpKind::FinishOnLoad,
        module: 7,
        expected_gen,
    };
    assert!(pending(Some(3)).is_answered_by(&result(7, Some(3))));
    assert!(!pending(Some(3)).is_answered_by(&result(7, Some(4))));
    assert!(!pending(Some(3)).is_answered_by(&result(7, None)));
    assert!(!pending(Some(3)).is_answered_by(&result(8, Some(3))));
    assert!(pending(None).is_answered_by(&result(7, Some(4))));
    assert!(!pending(None).is_answered_by(&result(8, None)));
}

#[test]
fn finish_on_load_leaves_another_pending_generation_alone() {
    let mut server = CodeServer::new();
    let name = 7;
    let (first, _) = server.stage_on_load(module(name), RawWord::nil()).unwrap();
    assert_eq!(
        server.finish_on_load(name, first, false),
        CodeOpOutcome::OnLoadFailed
    );

    let (second, _) = server.stage_on_load(module(name), RawWord::nil()).unwrap();
    for keep in [true, false] {
        assert_eq!(
            server.finish_on_load(name, first, keep),
            CodeOpOutcome::Refused
        );
        assert_eq!(server.pending_id_of(name), Some(second));
    }
    assert_eq!(
        server.finish_on_load(name, second, true),
        CodeOpOutcome::Loaded
    );
    assert_eq!(server.active_id_of(name), Some(second));
    assert_eq!(
        server.finish_on_load(name, second, true),
        CodeOpOutcome::Refused
    );
}
