//! Source guards for the selected timer storage and mailbox boundary.

use std::fs;
use std::path::Path;

#[path = "support/rust_source.rs"]
mod rust_source;

fn process_source(name: &str) -> String {
    fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("src").join(name))
        .unwrap_or_else(|error| panic!("failed to read process source {name}: {error}"))
}

#[test]
fn selected_timer_payload_has_one_owned_preserve_token_recipe() {
    let inbox = process_source("inbox.rs");
    let constructor = rust_source::item(&inbox, "pub fn try_from_selected_timer_payload(");
    assert!(constructor.contains("Self::try_from_selected_system_payload(payload)"));
    let shared = rust_source::item(&inbox, "pub fn try_from_selected_system_payload(");
    for required in [
        "payload: dreamvm_term::OwnedTerm",
        "source.try_reserve_exact(1)",
        "source.push(payload)",
        "ResidentStagedSeqTrace::Preserve",
        "false",
    ] {
        assert!(shared.contains(required), "missing timer law: {required}");
    }
    for forbidden in ["ExecutionWord", "OffHeapTerm", "Term::", "Reset", "Live("] {
        assert!(
            !constructor.contains(forbidden) && !shared.contains(forbidden),
            "timer staging regained forbidden authority: {forbidden}"
        );
    }
}

#[test]
fn selected_wheel_exposes_one_head_and_allocation_free_commit() {
    let table = process_source("table.rs");
    let take = rust_source::item(&table, "pub fn take_next_expired_timer(");
    assert!(take.contains("self.timers.take_next_expired(now)"));

    let reserve = rust_source::item(&table, "pub fn reserve_selected_timer_insertion(");
    assert!(reserve.contains("self.timers.reserve_selected_insertion()"));

    let commit = rust_source::item(&table, "pub fn commit_selected_timer(");
    assert!(commit.contains(".commit_selected("));
    for forbidden in [
        "Vec::",
        "HashMap::",
        "try_reserve",
        "ExecutionWord",
        "OffHeapTerm",
    ] {
        assert!(
            !commit.contains(forbidden),
            "selected commit regained post-reservation work: {forbidden}"
        );
    }
}
