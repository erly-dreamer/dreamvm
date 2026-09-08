//! Source laws for selected off-VM fire-and-forget sends.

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

fn position(source: &str, marker: &str) -> usize {
    source
        .find(marker)
        .unwrap_or_else(|| panic!("missing selected off-VM send step: {marker}"))
}

#[test]
fn selected_ingress_carries_one_source_without_a_detached_term() {
    let host_op = include_str!("../../dreamvm-node-substrate/src/host_op.rs");
    let operation = declaration_body(host_op, "pub enum HostOp");
    let selected = operation
        .find("OffVmSendSource")
        .expect("selected HostOp variant remains present");
    let default = operation
        .find("OffVmSend {")
        .expect("default compatibility variant remains present");
    assert!(
        operation[default.saturating_sub(80)..default]
            .contains("#[cfg(not(feature = \"term-heap-kernel-migration\"))]")
    );
    let selected_variant = &operation[selected..];
    assert!(selected_variant.contains("source: SelectedHostSendSource"));
    assert!(!selected_variant[..selected_variant.find("},").unwrap()].contains("OffHeapTerm"));

    let eval = include_str!("../../dreamvm-node-substrate/src/eval.rs");
    for declaration in [
        "pub async fn send(\n        &self,\n        dest: SendDest,\n        source:",
        "pub fn send_blocking(\n        &self,\n        dest: SendDest,\n        source:",
        "pub fn try_send(\n        &self,\n        dest: SendDest,\n        source:",
    ] {
        let body = declaration_body(eval, declaration);
        assert!(body.contains("HostOp::OffVmSendSource"));
        assert!(!body.contains("OffHeapTerm"));
        assert!(!body.contains("transfer_off_heap_term_to_vm"));
    }
}

#[test]
fn node_send_and_cast_retain_typed_sources_until_scheduler_settlement() {
    let node = include_str!("../../dreamvm-host-runtime/src/node.rs");
    for declaration in ["async fn send_source(", "fn send_source_blocking("] {
        let body = declaration_body(node, declaration);
        assert!(body.contains("SelectedHostSendSource"));
        assert!(!body.contains("OffHeapTerm"));
        assert!(!body.contains("encode_owned_to_term"));
    }
    let cast = declaration_body(
        node,
        "impl<T: Encode> Encode for SelectedGenCastEnvelope<T>",
    );
    assert!(cast.contains("context.atom(Atom::known(\"$gen_cast\"))"));
    assert!(cast.contains("self.request.encode_selected(context)"));
    assert!(cast.contains("context.tuple(&[cast, request])"));
}

#[test]
fn one_fifo_head_advances_without_replaying_completed_stages() {
    let kernel = include_str!("../src/process_kernel.rs");
    let pending = declaration_body(kernel, "enum PendingSelectedOffVmSendState");
    for state in ["Semantic", "Build", "Owned"] {
        assert!(pending.contains(state));
    }
    assert!(!pending.contains("OffHeapTerm"));
    assert!(!pending.contains("ExecutionWord"));

    let drive = declaration_body(kernel, "pub(crate) fn drive_selected_off_vm_send(");
    let take = position(drive, "pending_selected_off_vm_send.take()");
    let prepare = position(drive, "source.prepare()");
    let build = position(drive, "build_off_vm_owned_plan_recoverable(");
    let settle = position(drive, "settle_selected_off_vm_send(");
    assert!(take < prepare && prepare < build && build < settle);
    assert!(drive.contains("SelectedHostSendPreparation::Retry"));
    assert!(drive.contains("OffVmRecoverableOwnedTermBuildFailure::Retry"));

    let cutoff = declaration_body(kernel, "pub(crate) fn selected_host_op_cutoff_active(");
    assert!(cutoff.contains("pending_selected_off_vm_send.is_some()"));
    let drain = include_str!("../src/run_loop/drain.rs");
    let host_ops = declaration_body(drain, "pub(super) fn drain_host_ops(");
    let drive_at = position(host_ops, "drive_selected_off_vm_send()");
    let trusted_at = position(host_ops, "take_one_trusted_host_op()");
    let bounded_at = position(host_ops, "take_one_bounded_host_op()");
    assert!(drive_at < trusted_at && drive_at < bounded_at);
}

#[test]
fn local_drop_and_remote_outbox_share_the_owned_terminal() {
    let kernel = include_str!("../src/process_kernel.rs");
    let settle = declaration_body(kernel, "fn settle_selected_off_vm_send(");
    for destination in [
        "SendDest::LocalPid",
        "SendDest::LocalName",
        "SendDest::LocalAliasRef",
        "SendDest::RemotePid",
        "SendDest::RemoteName",
        "SendDest::AliasRef",
    ] {
        assert!(
            settle.contains(destination),
            "missing destination: {destination}"
        );
    }

    let local = declaration_body(kernel, "fn settle_selected_off_vm_local_send(");
    assert!(local.contains("publish_selected_message_envelope"));
    assert!(local.contains("PendingSelectedOffVmSendState::Owned(message)"));
    let remote = declaration_body(kernel, "fn settle_selected_off_vm_remote_send(");
    let reserve = position(remote, "prepare_owned_dist_send(");
    let publish = position(remote, "commit_owned_dist_send(");
    assert!(reserve < publish);
    assert!(remote.contains("PendingSelectedOffVmSendState::Owned(message)"));

    let drain = include_str!("../src/run_loop/drain.rs");
    assert!(drain.contains("HostOp::OffVmSendSource { from, dest, source }"));
    let legacy = drain
        .find("fn apply_off_vm_send(")
        .expect("default detached consumer remains present");
    assert!(
        drain[legacy.saturating_sub(80)..legacy]
            .contains("#[cfg(not(feature = \"term-heap-kernel-migration\"))]")
    );
}
