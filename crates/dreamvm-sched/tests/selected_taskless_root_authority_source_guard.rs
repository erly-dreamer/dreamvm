//! Source laws for selected taskless resident root authority consumption.

fn declaration_body<'source>(source: &'source str, declaration: &str) -> &'source str {
    let start = source
        .find(declaration)
        .unwrap_or_else(|| panic!("missing declaration: {declaration}"));
    let body_start = source[start..]
        .find('{')
        .map(|offset| start + offset)
        .expect("declaration body must open");
    let mut depth = 0usize;
    for (offset, byte) in source.as_bytes()[body_start..].iter().enumerate() {
        match *byte {
            b'{' => depth += 1,
            b'}' => {
                depth -= 1;
                if depth == 0 {
                    return &source[start..body_start + offset + 1];
                }
            }
            _ => {}
        }
    }
    panic!("declaration body must close: {declaration}")
}

#[test]
fn taskless_store_proof_has_no_recursive_reborrow_surface() {
    let store = include_str!("../src/resident_store.rs");
    let authority = declaration_body(store, "impl TasklessResidentStoreRootAuthority<'_>");
    assert!(authority.contains("pub(crate) fn retain(&self)"));
    assert!(!authority.contains("fn reborrow"));

    let kernel = include_str!("../src/process_kernel.rs");
    for (declaration, exact_scopes) in [
        ("pub(crate) fn drain_selected_resident_staging(", 1),
        ("fn drive_selected_deferred_message(", 1),
        ("fn drive_selected_signal_fold_message(", 1),
        ("pub(crate) fn complete_taskless_selected_system_tasks(", 2),
        ("pub(crate) fn complete_taskless_selected_introspect(", 2),
    ] {
        let body = declaration_body(kernel, declaration);
        assert_eq!(
            body.matches("TasklessResidentRootAuthorities {").count(),
            exact_scopes,
            "{declaration} must construct one proof per exact purpose scope"
        );
        let mut suffix = body;
        for _ in 0..exact_scopes {
            let construction = declaration_body(suffix, "TasklessResidentRootAuthorities {");
            assert!(
                construction.contains("store: store_roots,"),
                "{declaration} must move every taskless Store proof"
            );
            assert!(
                !construction.contains("reborrow()"),
                "{declaration} must not duplicate taskless Store authority"
            );
            let offset = suffix
                .find("TasklessResidentRootAuthorities {")
                .expect("counted taskless authority construction");
            suffix = &suffix[offset + construction.len()..];
        }
    }
}

#[test]
fn stable_front_and_deferred_operations_finish_inside_one_scope() {
    let kernel = include_str!("../src/process_kernel.rs");
    let drain = declaration_body(kernel, "pub(crate) fn drain_selected_resident_staging(");
    let taskless_at = drain
        .find("ResidentExecutionKind::Taskless =>")
        .expect("staging includes a taskless destination");
    let taskless = &drain[taskless_at..];
    assert_eq!(taskless.matches("with_taskless_gc_scope").count(), 1);
    assert!(taskless.contains("let Some(front) = drain.claim_front()"));
    assert!(taskless.contains("install_and_publish_running_resident_inbox"));
    assert!(taskless.contains("into_postcommit_parts"));
    assert!(taskless.contains("transaction.restore_retry(entry)"));
    assert!(taskless.contains("TasklessResidentStagedDrainStep::Published"));

    for declaration in [
        "fn drive_selected_deferred_message(",
        "fn drive_selected_signal_fold_message(",
    ] {
        let body = declaration_body(kernel, declaration);
        assert!(body.contains("with_taskless_gc_scope"));
        assert!(body.contains("let _ = lease.restore_origin()"));
    }
}

#[test]
fn system_tasks_separate_reply_detach_from_collection_and_commit() {
    let kernel = include_str!("../src/process_kernel.rs");
    let body = declaration_body(
        kernel,
        "pub(crate) fn complete_taskless_selected_system_tasks(",
    );
    assert_eq!(body.matches("with_taskless_gc_scope").count(), 2);
    let detach_at = body
        .find("detach_owned_term_cohort")
        .expect("reply identifiers detach under the first inventory");
    let collect_at = body
        .find("collect_with_region_root_inventory")
        .expect("GC uses a fresh exact inventory");
    let commit_at = body
        .find("commit_selected_pending_system_gc")
        .expect("accepted tasks retire after successful collection");
    let restore_at = body
        .rfind("restore_origin()")
        .expect("the taskless lease is always restored");
    assert!(detach_at < collect_at && collect_at < commit_at && commit_at < restore_at);
    assert!(body.contains("process.request_gc(mode)"));
    assert!(body.contains("return SelectedSystemTaskService::Retry"));
}

#[test]
fn introspection_import_and_final_detach_use_successive_exact_scopes() {
    let kernel = include_str!("../src/process_kernel.rs");
    let body = declaration_body(
        kernel,
        "pub(crate) fn complete_taskless_selected_introspect(",
    );
    assert_eq!(body.matches("with_taskless_gc_scope").count(), 2);
    let source_at = body
        .find("let source_preparation =")
        .expect("source preparation has an explicit transaction");
    let import_at = body
        .find("prepare_same_vm_owned_term_term_build")
        .expect("the first scope imports the detached source");
    let final_at = body
        .find("prepare_term_build_with_pins")
        .expect("the second scope builds the reply");
    let remove_at = body
        .find("pending_introspect.remove(0)")
        .expect("success retires the exact request");
    let restore_at = body
        .find("let restored = lease.restore_origin();")
        .expect("completion preserves its consuming restore result");
    assert!(source_at < import_at && import_at < final_at);
    assert!(final_at < remove_at && remove_at < restore_at);
    assert!(
        body.matches("clear_selected_taskless_introspect_source")
            .count()
            >= 3
    );
    assert!(body.contains("Err(SelectedIntrospectTargetBuildFailure::Retry)"));
    assert!(body.contains("Err(SelectedIntrospectTargetBuildFailure::Fatal)"));
}
