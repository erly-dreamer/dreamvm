//! Source laws for selected callback and resident-owner binding.

fn rust_item<'source>(source: &'source str, marker: &str) -> &'source str {
    let start = source
        .find(marker)
        .unwrap_or_else(|| panic!("missing Rust item: {marker}"));
    let body = source[start..]
        .find('{')
        .map(|offset| start + offset)
        .unwrap_or_else(|| panic!("missing Rust item body: {marker}"));
    let mut depth = 0usize;
    for (offset, byte) in source[body..].bytes().enumerate() {
        match byte {
            b'{' => depth += 1,
            b'}' => {
                depth = depth
                    .checked_sub(1)
                    .unwrap_or_else(|| panic!("unbalanced Rust item: {marker}"));
                if depth == 0 {
                    return &source[start..=body + offset];
                }
            }
            _ => {}
        }
    }
    panic!("unterminated Rust item: {marker}")
}

fn position(source: &str, marker: &str) -> usize {
    source
        .find(marker)
        .unwrap_or_else(|| panic!("missing owner-binding step: {marker}"))
}

#[test]
fn callbacks_use_their_exact_resident_owner_without_an_ambient_context() {
    let kernel = include_str!("../src/process_kernel.rs");
    assert!(
        kernel.contains("impl dreamvm_process::ResidentOwner for ResidentCallbackContext<'_, '_>")
    );
    assert!(!kernel.contains("ResidentOwner for ProcessKernel"));
    let owner_scope = rust_item(kernel, "pub(crate) fn with_resident_owner<R>(");
    assert!(owner_scope.contains("ResidentCallbackContext {"));
    assert!(owner_scope.contains("state: &mut self.state"));
    assert!(owner_scope.contains("ResidentAccess::Unleased(&mut self.residents)"));
    for forbidden in ["ProcessHeap", "ProcessTermScope", "heap_scope"] {
        assert!(
            !owner_scope.contains(forbidden),
            "resident callback scope exposed ambient heap authority: {forbidden}"
        );
    }

    let check = rust_item(kernel, "fn request_internal_system_code_check(");
    assert!(check.contains("self.state.prepare_resident_delivery_route"));
    assert_eq!(
        check
            .matches("commit_prepared_resident_signal_delivery(self,")
            .count(),
        2
    );
    assert!(!check.contains("self.context"));
    assert!(
        position(check, "prepare_process_liveness_reply")
            < position(check, "prepare_internal_system_task_request")
    );

    let purge = rust_item(kernel, "fn publish_hard_purge_kills(");
    assert!(purge.contains("self.state.identity_domain()"));
    assert!(purge.contains("self.state.prepare_resident_delivery_route"));
    assert!(purge.contains("commit_prepared_resident_signal_delivery(self, delivery)"));
    assert!(!purge.contains("self.context"));
}

#[test]
fn purge_prepares_the_complete_batch_before_any_kill_is_published() {
    let kernel = include_str!("../src/process_kernel.rs");
    let purge = rust_item(kernel, "fn publish_hard_purge_kills(");
    let prepare = position(purge, "prepare_hard_purge_kill");
    let publish_loop = position(purge, "for delivery in deliveries");
    let publish = position(
        purge,
        "commit_prepared_resident_signal_delivery(self, delivery)",
    );
    assert!(purge.contains(".map_err(|_| ())?"));
    assert!(prepare < publish_loop && publish_loop < publish);
}

#[test]
fn kernel_terminals_enter_the_exact_owner_scope_after_recovery() {
    let kernel = include_str!("../src/process_kernel.rs");
    for (declaration, terminals) in [
        (
            "pub(crate) fn drain_selected_resident_staging(",
            &[
                "commit_retired_system_task_request(owner, retired)",
                "commit_retired_introspect_request(owner, retired)",
            ][..],
        ),
        (
            "fn prepare_selected_resident_terminal_inner(",
            &["commit_contained_staged_failures(owner, &mut fatal)"][..],
        ),
        (
            "pub(crate) fn drive_due_pending_owner_exit(",
            &["commit_contained_staged_failures(owner, &mut fatal)"][..],
        ),
        (
            "pub(crate) fn finish_resident_staged_fatal(",
            &["commit_contained_staged_failures(owner, &mut fatal)"][..],
        ),
    ] {
        let body = rust_item(kernel, declaration);
        let owner = position(body, ".with_resident_owner(|owner|");
        for terminal in terminals {
            assert!(owner < position(body, terminal));
        }
    }

    for forbidden in [
        "commit_retired_system_task_request(self,",
        "commit_retired_introspect_request(self,",
        "commit_contained_staged_failures(self,",
        "commit_selected_introspect_completion(self,",
    ] {
        assert!(
            !kernel.contains(forbidden),
            "ProcessKernel bypasses the resident owner scope: {forbidden}"
        );
    }
}

#[test]
fn restored_introspection_and_liveness_publish_through_owner_scope() {
    let kernel = include_str!("../src/process_kernel.rs");
    for declaration in [
        "pub(crate) fn complete_taskless_selected_introspect(",
        "pub(crate) fn complete_parked_selected_introspect(",
    ] {
        let body = rust_item(kernel, declaration);
        let restore = position(body, "let restored = lease.restore_origin();");
        let owner = position(body, ".with_resident_owner(|owner|");
        let publish = position(
            body,
            "commit_selected_introspect_completion(owner, completion)",
        );
        assert!(restore < owner && owner < publish);
    }

    let drain = rust_item(kernel, "fn drain_native_process_signals_with_service(");
    let liveness = &drain[position(drain, "Signal::ProcessBooleanQuery")..];
    let alive = position(liveness, "reply.mark_process_liveness_alive()");
    let owner = position(liveness, ".with_resident_owner(|owner|");
    let publish = position(
        liveness,
        "commit_prepared_resident_signal_delivery(owner, reply)",
    );
    assert!(alive < owner && owner < publish);
    assert!(!liveness.contains("&mut self.context"));
}
