//! Structural laws for selected postpublication child-admission rollback.

use std::fs;
use std::path::PathBuf;

fn source(path: &str) -> String {
    let mut root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    root.push(path);
    fs::read_to_string(root).expect("source remains readable")
}

fn rust_item<'a>(source: &'a str, marker: &str) -> &'a str {
    let start = source.find(marker).expect("source marker remains present");
    let body = source[start..]
        .find('{')
        .map(|offset| start + offset)
        .expect("item retains a body");
    let mut depth = 0usize;
    for (offset, byte) in source[body..].bytes().enumerate() {
        match byte {
            b'{' => depth += 1,
            b'}' => {
                depth -= 1;
                if depth == 0 {
                    return &source[start..=body + offset];
                }
            }
            _ => {}
        }
    }
    panic!("unterminated Rust item: {marker}")
}

#[test]
fn selected_admission_prepares_before_publication_and_moves_one_abort_reason() {
    let spawn = source("src/spawn_child.rs");
    let staged = rust_item(&spawn, "struct StagedChild {");
    assert!(staged.contains("startup_ticket: Arc<StartupCloseTicket>"));
    assert!(staged.contains("abort_reason: dreamvm_process::SelectedStartupCloseReason"));
    assert!(staged.contains("cfg(feature = \"term-heap-kernel-migration\")"));

    let publish = rust_item(&spawn, "fn publish_pending(");
    let prepare = publish
        .find("SelectedStartupCloseReason::from_owned(")
        .expect("selected admission prepares canonical system_limit");
    assert!(publish[prepare..].contains("OwnedTerm::portable_atom(Atom::known(\"system_limit\"))"));
    let cleanup = publish
        .find("ExactChildCleanup::new(pid.clone(), generation, kind)")
        .expect("admission prepares one exact startup cleanup before publication");
    let attach = publish
        .find("cleanup.replace(exact_cleanup)")
        .expect("the pending execution carries the exact cleanup into publication");
    let visible = publish
        .find("publish_reserved_native_process(")
        .expect("resident publication remains explicit");
    let retain = publish
        .rfind("startup_ticket,")
        .expect("the published child retains the exact startup ticket");
    assert!(prepare < cleanup && cleanup < attach && attach < visible && visible < retain);

    let abort = rust_item(&spawn, "pub(crate) fn abort(&mut self)");
    let selected = abort
        .find("reap_failed_child_admission_owned(")
        .expect("selected abort consumes the retained owner directly");
    assert!(abort[..selected].contains("reap_pending_fiber_bootstrap"));
    assert!(abort[selected..].contains("staged.generation"));
    assert!(abort[selected..].contains("staged.kind"));
    assert!(abort[selected..].contains("staged.abort_reason"));
    assert!(abort[selected..].contains("&staged.startup_ticket"));
    assert!(!abort[selected..].contains("ExitReason::Kill"));
    assert!(!abort[selected..].contains("reap_failed_hosted_service_start"));

    let accept = rust_item(&spawn, "fn accepted_receipt(");
    assert!(accept.contains("ticket: Arc::clone(&staged.startup_ticket)"));
    assert!(!accept.contains("ExactChildCleanup::new"));
    assert!(!accept.contains("install_pending_child_cleanup"));
    assert!(!spawn.contains("fn request(&self, sender: ChildRequestSender)"));
    assert!(!spawn.contains("fn matches_request(&self, request: &ChildCleanupRequest)"));
    assert!(!spawn.contains("#[allow(dead_code)]\nimpl ExactChildCleanup"));
    let retain = accept
        .find("let abort_reason = staged.abort_reason")
        .expect("successful acceptance takes the unused fallback");
    let retire = accept[retain..]
        .find("drop(abort_reason)")
        .expect("successful acceptance retires the fallback once");
    assert_eq!(accept[retain..].matches("drop(abort_reason)").count(), 1);
    assert!(retire > 0);
}

#[test]
fn selected_abort_enters_complete_owner_exit_cleanup() {
    let kernel = source("src/process_kernel.rs");
    let purpose = rust_item(&kernel, "pub(crate) fn select_owned_child_admission_abort(");
    assert!(purpose.contains("select_owned_startup_close_request_inner("));
    assert!(purpose.contains("pid, generation, kind, reason, ticket, true"));
    let selection = rust_item(&kernel, "fn select_owned_startup_close_request_inner(");
    assert!(selection.contains("ticket.claim()"));
    assert!(selection.contains("ResidentExitMode::StartupClose"));
    assert!(selection.contains("absorb_cleanup_incidents"));
    let prepare = rust_item(&kernel, "fn select_owned_startup_close_inner(");
    assert!(prepare.contains("selected.prepared.absorb_holder_drop_panic"));
    assert!(prepare.contains("prepare_selected_resident_terminal_inner"));

    let exit = source("src/run_loop/exit_policy.rs");
    let upper = rust_item(&exit, "pub(crate) fn reap_failed_child_admission_owned(");
    assert!(upper.contains("select_owned_child_admission_abort("));
    assert!(upper.contains("pid, generation, kind, reason, ticket"));
    assert!(upper.contains("finish_selected_process_immediately(selected, 0)"));
    assert!(upper.contains("finish_prepared_selected_process_immediately(prepared)"));
    assert!(upper.contains("process_capacity_release_wake_guard"));
    assert!(!upper.contains("ExitReason::Kill"));
    assert!(!upper.contains("select_resident_halt"));
}
