//! Source guard for the selected mailbox/current-message authority cut.

use std::fs;
use std::path::{Path, PathBuf};

fn read(path: impl AsRef<Path>) -> String {
    fs::read_to_string(path.as_ref())
        .unwrap_or_else(|error| panic!("failed to read {}: {error}", path.as_ref().display()))
}

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("dreamvm-interp remains below <workspace>/crates")
        .to_path_buf()
}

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

fn cfg_prefix<'source>(source: &'source str, marker: &str) -> &'source str {
    let position = source
        .find(marker)
        .unwrap_or_else(|| panic!("missing selected authority marker: {marker}"));
    &source[position.saturating_sub(512)..position]
}

fn rust_sources_below(root: &Path, out: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(root)
        .unwrap_or_else(|error| panic!("failed to list {}: {error}", root.display()))
    {
        let path = entry.expect("read-dir entry").path();
        if path.is_dir() {
            rust_sources_below(&path, out);
        } else if path.extension().is_some_and(|extension| extension == "rs") {
            out.push(path);
        }
    }
}

#[test]
fn legacy_interpreter_mailbox_authorities_are_default_only() {
    let root = workspace_root();
    let interp = read(root.join("crates/dreamvm-interp/src/lib.rs"));
    let error = read(root.join("crates/dreamvm-error/src/lib.rs"));

    for marker in [
        "MailboxAwaitContinue,",
        "pub mailbox_await_parked: bool,",
        "pub fn service_parked_process_signals(",
        "pub fn process_jit_loop_rec_peek(",
        "pub fn process_jit_loop_rec_end(",
        "pub fn process_jit_remove_message(",
        "pub fn process_jit_wait(",
    ] {
        assert!(
            cfg_prefix(&interp, marker).contains("not(feature = \"term-heap-kernel-migration\")"),
            "legacy selected mailbox authority must remain default-only: {marker}",
        );
    }

    let loop_rec = rust_item(&interp, "fn op_loop_rec(");
    let selected_loop_rec = loop_rec
        .split("#[cfg(not(feature = \"term-heap-kernel-migration\"))]")
        .next()
        .expect("selected LoopRec prefix");
    assert!(selected_loop_rec.contains("install_exact_current_receive_candidate"));
    assert!(!selected_loop_rec.contains("peek_current_message"));
    assert!(!selected_loop_rec.contains("alias_receive_snapshot"));

    let remove = rust_item(&interp, "fn op_remove_message(");
    let selected_remove = remove
        .split("#[cfg(not(feature = \"term-heap-kernel-migration\"))]")
        .next()
        .expect("selected RemoveMessage prefix");
    assert!(selected_remove.contains("ResidentReceiveRemovalRequested"));
    assert!(!selected_remove.contains("consume_current_message_state"));
    assert!(!selected_remove.contains("MsgToken"));

    for marker in [
        "AwaitMailbox(MailboxAwait),",
        "pub struct MailboxAwait {",
        "pub enum MailboxAwaitEvent {",
        "pub type MailboxAwaitContinuation =",
        "pub enum MailboxAwaitResult {",
    ] {
        assert!(
            cfg_prefix(&error, marker).contains("not(feature = \"term-heap-kernel-migration\")"),
            "legacy raw mailbox protocol must remain default-only: {marker}",
        );
    }
    for forbidden in [
        "fn reject_legacy_mailbox_await(",
        "selected native dispatch reached the retired mailbox-await authority",
    ] {
        assert!(
            !interp.contains(forbidden),
            "selected interpreter must not retain a fail-closed raw mailbox shadow: {forbidden}",
        );
    }
}

#[test]
fn selected_providers_cannot_construct_the_retired_mailbox_await() {
    let root = workspace_root();
    let crates = root.join("crates");
    let mut constructors = Vec::new();
    for entry in fs::read_dir(&crates).expect("workspace crates directory") {
        let path = entry.expect("crate directory entry").path();
        if !path
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.starts_with("dreamvm-bif-"))
        {
            continue;
        }
        let source_root = path.join("src");
        if !source_root.is_dir() {
            continue;
        }
        let mut sources = Vec::new();
        rust_sources_below(&source_root, &mut sources);
        for source_path in sources {
            let source = read(&source_path);
            if source.contains("NativeOutcome::AwaitMailbox(MailboxAwait") {
                constructors.push((source_path, source));
            }
        }
    }

    assert_eq!(
        constructors.len(),
        1,
        "one default-only diagnostic BIF awaits"
    );
    let (path, source) = &constructors[0];
    assert!(path.ends_with("dreamvm-bif-erlang/src/dreamvm_mod.rs"));
    for marker in [
        "pub fn bif_dreamvm_native_get_state_1(",
        "pub fn bif_dreamvm_native_get_state_2(",
        "fn get_state(",
    ] {
        assert!(
            cfg_prefix(source, marker).contains("not(feature = \"term-heap-kernel-migration\")"),
            "the sole mailbox-await producer remains default-only: {marker}",
        );
    }
}

#[test]
fn selected_signal_and_current_message_observation_is_scalar_only() {
    let root = workspace_root();
    let interp = read(root.join("crates/dreamvm-interp/src/lib.rs"));
    let resident_ops = read(root.join("crates/dreamvm-process/src/resident_ops.rs"));

    let drain = rust_item(
        &interp,
        "#[cfg(feature = \"term-heap-kernel-migration\")]\nfn drain_signals(",
    );
    assert!(drain.contains("exact_current_has_pending_signal"));
    assert!(drain.contains("ResidentSignalServiceBoundary"));
    for forbidden in ["Signal::", "MsgToken", "ExecutionWord", "Term"] {
        assert!(
            !drain.contains(forbidden),
            "selected interpreter signal observation exposes {forbidden}",
        );
    }

    let signal_query = rust_item(
        &resident_ops,
        "pub fn exact_current_has_pending_signal(&self, pid: &Pid)",
    );
    assert!(signal_query.contains("Process::has_pending_signals"));
    assert!(!signal_query.contains("next_signal"));

    let message_query = rust_item(
        &resident_ops,
        "pub fn exact_current_has_unscanned_message(&self, pid: &Pid)",
    );
    assert!(message_query.contains("process.inbox.has_unscanned_message()"));
    for forbidden in ["ExecutionWord", "MsgToken", "peek_current_message"] {
        assert!(!message_query.contains(forbidden));
    }
}

#[test]
fn scheduler_services_signals_after_returning_the_active_lease() {
    let root = workspace_root();
    let run_loop = read(root.join("crates/dreamvm-sched/src/run_loop/mod.rs"));
    let drain = read(root.join("crates/dreamvm-sched/src/run_loop/drain.rs"));

    let arm = run_loop
        .split_once("Err(InterpError::ResidentSignalServiceBoundary) =>")
        .expect("selected signal boundary arm")
        .1
        .split_once("Err(InterpError::ResidentExceptionUnwindRequested")
        .expect("selected signal boundary end")
        .0;
    assert!(arm.contains("ProcessStatus::Waiting"));
    assert!(arm.contains("selected_signal_service.replace"));
    assert!(!arm.contains("next_signal"));
    assert!(!arm.contains("Signal::"));

    let postlease = run_loop
        .split_once("if let Some(pid) = selected_signal_service.borrow_mut().take()")
        .expect("postlease signal nomination")
        .1;
    assert!(postlease.starts_with(" {\n                self.nominate_selected_resident_service"));

    let parked = rust_item(&drain, "fn fold_parked_signals(&mut self, pid: &DreamPid)");
    let selected = parked
        .split("#[cfg(not(feature = \"term-heap-kernel-migration\"))]")
        .next()
        .expect("selected parked signal fold");
    assert!(selected.contains("drain_native_process_signals_with_service_authority"));
    assert!(!selected.contains("service_parked_process_signals"));
}

#[test]
fn same_ip_service_restores_the_preinstruction_charge() {
    let root = workspace_root();
    let interp = read(root.join("crates/dreamvm-interp/src/lib.rs"));
    let arm = interp
        .split_once("e @ InterpError::ResidentSignalServiceBoundary")
        .expect("signal dispatch boundary")
        .1
        .split_once("#[cfg(feature = \"term-heap-kernel-migration\")]")
        .expect("next selected dispatch arm")
        .0;
    assert!(arm.contains("self.process.ip = ip"));
    assert!(arm.contains("self.process.fcalls = fcalls_before_instruction"));
    assert!(arm.contains("self.save_dispatch_module()"));
}
