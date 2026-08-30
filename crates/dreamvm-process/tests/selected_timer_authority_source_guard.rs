//! Source guards for the selected timer storage and mailbox boundary.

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
fn selected_timer_payload_has_one_owned_preserve_token_recipe() {
    let inbox = process_source("inbox.rs");
    let constructor = declaration_body(&inbox, "pub fn try_from_selected_timer_payload(");
    for required in [
        "payload: dreamvm_term::OwnedTerm",
        "source.try_reserve_exact(1)",
        "source.push(payload)",
        "ResidentStagedSeqTrace::Preserve",
        "false",
    ] {
        assert!(
            constructor.contains(required),
            "missing timer law: {required}"
        );
    }
    for forbidden in ["ExecutionWord", "OffHeapTerm", "Term::", "Reset", "Live("] {
        assert!(
            !constructor.contains(forbidden),
            "timer staging regained forbidden authority: {forbidden}"
        );
    }
}

#[test]
fn selected_wheel_exposes_one_head_and_allocation_free_commit() {
    let table = process_source("table.rs");
    let take = declaration_body(&table, "pub fn take_next_expired_timer(");
    assert!(take.contains("self.timers.take_next_expired(now)"));

    let reserve = declaration_body(&table, "pub fn reserve_selected_timer_insertion(");
    assert!(reserve.contains("self.timers.reserve_selected_insertion()"));

    let commit = declaration_body(&table, "pub fn commit_selected_timer(");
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

#[test]
fn legacy_timer_holders_and_arm_terminals_are_default_only() {
    let table = process_source("table.rs");
    assert!(table.contains(
        "#[cfg(not(feature = \"term-heap-kernel-migration\"))]\nstruct PreparedNativeTimer"
    ));
    for function in [
        "arm_native_timer(",
        "arm_native_timer_abs(",
        "arm_native_timer_with_ref(",
        "prepare_native_timer_with_ref(",
        "commit_prepared_native_timer(",
    ] {
        let start = table
            .find(function)
            .unwrap_or_else(|| panic!("missing legacy default function {function}"));
        let prefix = &table[start.saturating_sub(180)..start];
        assert!(
            prefix.contains("#[cfg(not(feature = \"term-heap-kernel-migration\"))]"),
            "legacy timer function is not cfg-default: {function}"
        );
    }

    let ops = process_source("resident_ops.rs");
    assert!(!ops.contains("pub fn selected_arm_native_timer"));
    assert!(!ops.contains("pub fn selected_start_timer"));
    assert!(!ops.contains("pub fn selected_start_timer_abs"));
}
