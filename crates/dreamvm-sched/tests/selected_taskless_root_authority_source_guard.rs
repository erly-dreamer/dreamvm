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
fn arrival_front_and_deferred_operations_finish_inside_one_scope() {
    let kernel = include_str!("../src/process_kernel.rs");
    let drain = declaration_body(kernel, "pub(crate) fn drain_selected_resident_staging(");
    let match_marker = "let transaction = match kind {";
    let outer_match = drain
        .find(match_marker)
        .expect("the staging consumer selects its resident kind");
    let inner_match_at = drain[outer_match + match_marker.len()..]
        .find(match_marker)
        .map(|offset| outer_match + match_marker.len() + offset)
        .expect("the rooted consumer has one inner execution-kind transaction");
    let rooted_match = declaration_body(&drain[inner_match_at..], match_marker);
    let taskless_at = rooted_match
        .find("ResidentExecutionKind::Taskless => {")
        .expect("staging includes a taskless destination");
    let terminal_at = rooted_match[taskless_at..]
        .find("ResidentExecutionKind::Fiber")
        .map(|offset| taskless_at + offset)
        .expect("the native consumer bounds the taskless arm");
    let taskless = &rooted_match[taskless_at..terminal_at];
    assert!(taskless.contains("with_taskless_action_gc_scope"));
    assert!(taskless.contains("install_running_resident_inbox_publication"));
    assert!(taskless.contains("into_postcommit_parts"));
    assert!(taskless.contains("transaction.restore_retry(entry)"));
    assert!(taskless.contains("transaction.restore_and_take_owner_claim()"));
    assert!(taskless.contains("transaction.commit_and_take_owner_claim()"));
    assert!(taskless.contains("TasklessResidentStagedDrainStep::Published"));
    let scope = taskless
        .find("with_taskless_action_gc_scope")
        .expect("one exact taskless action scope owns the operation");
    let install = taskless
        .find("install_running_resident_inbox_publication")
        .expect("the scope installs the prepared front");
    let publish = taskless
        .find("prepare_scheduler_resident_inbox_postcommit")
        .expect("the exact process publishes its postcommit work");
    let success = taskless
        .find("Ok((postcommit, obsolete_failure)) => {")
        .expect("the successful taskless install remains explicit");
    let commit = success
        + taskless[success..]
            .find("transaction.commit_and_take_owner_claim()")
            .expect("the FIFO front commits while retaining its arrival owner");
    let restore = commit
        + taskless[commit..]
            .find("process.restore_arrival_owner_claim(owner)")
            .expect("the successful taskless front restores its arrival owner");
    let published = restore
        + taskless[restore..]
            .find("TasklessResidentStagedDrainStep::Published")
            .expect("the restored owner precedes the published result");
    assert!(scope < install && install < publish && publish < commit);
    assert!(commit < restore && restore < published);

    let after_rooted_match = &drain[inner_match_at + rooted_match.len()..];
    let native_at = after_rooted_match
        .find("ResidentExecutionKind::Fiber | ResidentExecutionKind::RustHost =>")
        .expect("the native transaction follows taskless settlement");
    let rooted_settlement = &after_rooted_match[..native_at];
    let settle = rooted_settlement
        .find("finish_selected_staged_action_lease")
        .expect("the taskless action lease reaches the common settlement tail");
    let outcome = rooted_settlement[settle..]
        .find("transaction")
        .map(|offset| settle + offset)
        .expect("the settled taskless transaction determines the drain outcome");
    assert!(settle < outcome);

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
