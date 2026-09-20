//! Source guards for the selected native mailbox-await foundation.

#![cfg(feature = "term-heap-kernel-migration")]

use std::fs;
use std::path::Path;

fn process_source(name: &str) -> String {
    fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("src").join(name))
        .unwrap_or_else(|error| panic!("failed to read process source {name}: {error}"))
}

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
                depth = depth.checked_sub(1).expect("declaration braces balance");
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
fn selected_mailbox_await_state_has_one_named_resident_root() {
    let process = process_source("process.rs");
    let state = declaration_body(&process, "enum SelectedMailboxAwaitState");
    assert!(state.contains("Scanning"));
    assert!(state.contains("Matched"));
    assert!(state.contains("SelectingTerminal"));
    assert!(state.contains("PreparedTerminal"));
    assert!(state.contains("recipe: Box<dyn dreamvm_error::MailboxResumeRecipe + Send>"));
    assert!(state.contains("request: dreamvm_error::MailboxResumeRequest"));
    for forbidden in ["Term,", "OwnedTerm", "RegionSetTermRef", "ExecutionWord"] {
        assert!(
            !state.contains(forbidden),
            "mailbox-await lifecycle retained forbidden state: {forbidden}"
        );
    }

    let message = declaration_body(&process, "struct SelectedMailboxAwaitMessage");
    assert_eq!(message.matches("ExecutionWord").count(), 1);
    assert!(message.contains("removal: Option<PreparedResidentMailboxAwaitRemoval>"));
    assert!(message.contains("receive_trace_prepared: bool"));
    assert!(process.contains("ResidentMailboxAwaitMessage"));
    assert!(process.contains("SelectedMailboxAwaitState::message_root_count"));
    assert!(process.contains("SelectedMailboxAwaitState::message_root_mut"));
}

#[test]
fn selected_terminal_prepares_receive_trace_once_and_snapshots_no_authority() {
    let process = process_source("process.rs");
    let words = declaration_body(
        &process,
        "fn with_selected_mailbox_await_receive_trace_words<R>(",
    );
    assert!(words.contains("SelectedMailboxAwaitState::Matched"));
    assert!(words.contains("message.receive_trace_prepared"));
    assert!(words.contains("with_resident_mailbox_await_candidate_words"));
    assert!(words.contains("lend(message_word, live_trace)"));

    let mark = declaration_body(
        &process,
        "fn mark_selected_mailbox_await_receive_trace_prepared(",
    );
    assert!(mark.contains("SelectedMailboxAwaitState::Matched"));
    assert!(mark.contains("message.receive_trace_prepared = true"));

    let ops = process_source("resident_ops.rs");
    let prepare = declaration_body(&ops, "pub fn prepare_selected_mailbox_await_receive_trace(");
    assert!(prepare.contains("detach_owned_term_cohort(lease, &[message, label])"));
    assert!(prepare.contains("mark_selected_mailbox_await_receive_trace_prepared"));
    assert!(prepare.contains("OwnedSeqTraceToken::new(label, metadata)"));

    let commit = declaration_body(&ops, "fn commit_selected_mailbox_await_token(");
    assert!(commit.contains("token.monitor_down_ref()"));
    assert!(commit.contains("delivered_monitor, monitor"));
    assert!(commit.contains("token.into_seq_trace_token()"));
    let terminal = declaration_body(&ops, "pub fn commit_exact_current_selected_mailbox_await(");
    assert!(terminal.contains("&cleanup.monitor"));

    let snapshot = declaration_body(&process, "pub struct SelectedMailboxAwaitCleanupSnapshot");
    for field in ["reply_alias", "monitor", "target", "timeout_ref"] {
        assert!(
            snapshot.contains(field),
            "missing cleanup snapshot field: {field}"
        );
    }
    for forbidden in ["Term", "ExecutionWord", "OwnedTerm", "MailboxResumeRequest"] {
        assert!(
            !snapshot.contains(forbidden),
            "cleanup preflight retained forbidden authority: {forbidden}"
        );
    }
}

#[test]
fn selected_scan_uses_its_own_cursor_and_never_detaches_the_message() {
    let process = process_source("process.rs");
    let next = declaration_body(&process, "fn next_selected_mailbox_await_candidate(");
    let advance = declaration_body(&process, "fn advance_selected_mailbox_await_candidate(");
    for body in [next, advance] {
        assert!(body.contains("resident_mailbox_await_candidate"));
        assert!(!body.contains("resident_receive_candidate"));
        assert!(!body.contains("save_ptr"));
    }

    let ops = process_source("resident_ops.rs");
    let prepare = declaration_body(&ops, "pub fn prepare_next_selected_mailbox_await(");
    for required in [
        "next_selected_mailbox_await_candidate",
        "resident_mailbox_await_match",
        "advance_selected_mailbox_await_candidate",
        "claim_selected_mailbox_await_candidate",
    ] {
        assert!(prepare.contains(required), "missing scan law: {required}");
    }
    for forbidden in [
        "OwnedTerm",
        "detach",
        "ResidentFiberReceive",
        "take_native_mailbox",
    ] {
        assert!(
            !prepare.contains(forbidden),
            "mailbox-await scan regained a second owner: {forbidden}"
        );
    }
}

#[test]
fn selected_process_alias_placeholder_is_invisible_and_generation_exact() {
    let aliases = process_source("alias_registry.rs");
    let reservation = declaration_body(&aliases, "pub struct SelectedProcessAliasReservation");
    assert!(reservation.contains("generation: core::num::NonZeroU64"));
    assert!(reservation.contains("active: bool"));
    for forbidden in ["Term", "ExecutionWord", "OwnedTerm"] {
        assert!(!reservation.contains(forbidden));
    }

    let commit = declaration_body(&aliases, "pub fn commit(mut self) -> bool");
    assert!(commit.contains("AliasTarget::PidReserved"));
    assert!(commit.contains("*generation == self.generation"));
    assert!(commit.contains("*target = AliasTarget::Pid(owner)"));
    assert!(!commit.contains("insert("));
    assert!(!commit.contains("try_reserve"));

    let resolve = declaration_body(&aliases, "pub fn get(&self, alias: &Ref) -> Option<Pid>");
    let invisible_reserved_arm = "Some((_, AliasTarget::PidReserved { .. })) => None";
    assert!(resolve.contains(invisible_reserved_arm));
}

#[test]
fn selected_admission_refusal_retains_the_once_only_recipe() {
    let process = process_source("process.rs");
    let failure = declaration_body(&process, "pub struct SelectedMailboxAwaitAdmissionFailure");
    assert!(failure.contains("reason: SelectedMailboxAwaitAdmissionFailureReason"));
    assert!(failure.contains("recipe: Box<dyn dreamvm_error::MailboxResumeRecipe + Send>"));

    let parts = declaration_body(&process, "pub fn into_parts(");
    assert!(parts.contains("SelectedMailboxAwaitAdmissionFailureReason"));
    assert!(parts.contains("Box<dyn dreamvm_error::MailboxResumeRecipe + Send>"));
    assert!(parts.contains("(self.reason, self.recipe)"));

    let prepare = declaration_body(&process, "pub fn prepare_selected_mailbox_await(");
    assert_eq!(
        prepare
            .matches("SelectedMailboxAwaitAdmissionFailure::new")
            .count(),
        4,
        "every prepublication failure returns the exact once-only recipe"
    );
}

#[test]
fn selected_owner_exit_retires_mailbox_await_external_state_exactly_once() {
    let table = process_source("table.rs");
    let snapshot = declaration_body(&table, "struct SelectedOwnerExitSnapshot");
    assert!(
        snapshot
            .contains("mailbox_await_cleanup: Option<crate::SelectedMailboxAwaitCleanupSnapshot>")
    );

    let cleanup = declaration_body(&table, "fn cleanup_prepared_selected_owner_exit_metadata(");
    assert!(cleanup.contains("owner.state_mut().cancel_receive_timer_ref(timer)"));
    assert!(cleanup.contains("cancel_pending_owned_mailbox_await"));
    assert!(cleanup.contains("cancelled_mailbox_monitor.as_ref() == Some(reference)"));

    let cancellation = declaration_body(&table, "pub fn cancel_pending_owned_mailbox_await(");
    for identity in ["monitor_ref", "reply_alias"] {
        assert!(
            cancellation.contains(identity),
            "mailbox-await cancellation lost its distinct {identity}"
        );
    }
    assert!(cancellation.contains("let (Some(monitor_index), Some(send_index))"));
    assert!(cancellation.contains("self.pending_dist_monitors.remove(monitor_index)"));
    assert!(cancellation.contains("self.pending_owned_dist_sends.remove(send_index)"));
}

#[test]
fn selected_process_surface_excludes_legacy_raw_mailbox_and_deferred_verbs() {
    let process = process_source("process.rs");
    for declaration in [
        "pub struct MailboxAwaitState",
        "pub enum MailboxAwaitResolution",
        "pub fn resolve_mailbox_await(",
        "pub fn push_deferred_message_builder(",
        "pub fn resume_deferred_message_builder(",
        "pub fn finish_deferred_message_builder(",
    ] {
        let start = process
            .find(declaration)
            .unwrap_or_else(|| panic!("missing inverse-gated declaration: {declaration}"));
        let prefix = &process[..start];
        let attribute = prefix
            .rfind("#[cfg(")
            .map(|offset| &prefix[offset..])
            .expect("inverse-gated declaration has a cfg attribute");
        assert!(
            attribute.starts_with("#[cfg(not(feature = \"term-heap-kernel-migration\"))]"),
            "selected build still admits legacy process verb: {declaration}"
        );
    }

    let resident_ops = process_source("resident_ops.rs");
    for declaration in [
        "pub fn resolve_mailbox_await(",
        "pub fn install_mailbox_await(",
        "pub fn fire_await_timeout(",
        "pub fn interrupt_mailbox_await(",
        "pub fn resume_deferred_message_builder(",
        "pub fn finish_deferred_message_builder(",
    ] {
        let start = resident_ops
            .find(declaration)
            .unwrap_or_else(|| panic!("missing inverse-gated declaration: {declaration}"));
        let prefix = &resident_ops[..start];
        let attribute = prefix
            .rfind("#[cfg(")
            .map(|offset| &prefix[offset..])
            .expect("inverse-gated declaration has a cfg attribute");
        assert!(
            attribute.starts_with("#[cfg(not(feature = \"term-heap-kernel-migration\"))]"),
            "selected build still admits legacy resident verb: {declaration}"
        );
    }
}
