//! Source guards for selected delivered monitor-DOWN mailbox metadata.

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
fn monitor_down_identity_has_one_dedicated_private_carrier() {
    let inbox = process_source("inbox.rs");
    let entry = declaration_body(&inbox, "pub enum InboxEntry");
    assert!(!entry.contains("monitor_ref"));
    assert!(!entry.contains("Ref,"));

    let token = declaration_body(&inbox, "pub enum ResidentInboxMsgToken");
    assert!(token.contains("MonitorDown(ResidentMonitorDownMessageBox)"));
    let carrier = declaration_body(&inbox, "struct ResidentMonitorDownMessage");
    assert!(carrier.contains("monitor_ref: Ref"));
    assert!(carrier.contains("token: ResidentInboxMsgToken"));
    assert!(!carrier.contains("ExecutionWord"));
    assert!(!carrier.contains("Term"));

    let crate_root = process_source("lib.rs");
    assert!(!crate_root.contains("ResidentMonitorDownMessageBox"));
    assert!(!crate_root.contains("ResidentMonitorDownMessage"));
}

#[test]
fn only_the_monitor_down_reservation_can_mint_the_scalar_tag() {
    let inbox = process_source("inbox.rs");
    let ordinary = declaration_body(&inbox, "pub fn reserve_message_insertion(");
    assert!(ordinary.contains("reserve_message_insertion_with_monitor(token, None"));
    assert!(!ordinary.contains("monitor_ref"));

    let down = declaration_body(&inbox, "pub fn reserve_monitor_down_message_insertion(");
    assert!(down.contains("ResidentMonitorDownMessageBox::try_new(monitor_ref)"));
    assert!(down.contains("Some(monitor_down)"));
    assert!(!down.contains("ExecutionWord"));
    assert!(!down.contains("Term"));
    assert!(!down.contains("OwnedTerm"));

    let publish = declaration_body(&inbox, "pub fn publish_reserved_messages(");
    assert!(publish.contains("ResidentInboxMsgToken::MonitorDown("));
    assert!(publish.contains("monitor_down.install_token(token)"));
}

#[test]
fn demonitor_flush_is_allocation_free_and_exact_current_only() {
    let inbox = process_source("inbox.rs");
    let remove = declaration_body(&inbox, "fn remove_delivered_monitor_down(");
    for forbidden in [
        "try_reserve",
        "Box::",
        "Vec::",
        "ExecutionWord",
        "OwnedTerm",
        "ReprView",
        ".view(",
    ] {
        assert!(
            !remove.contains(forbidden),
            "selected DOWN removal regained forbidden work: {forbidden}"
        );
    }
    for required in [
        "priority_messages.iter().position",
        "entries.iter().position",
        "remove_message_counts(1, message_gc_root_count(&token))",
        "self.remove_entry(index)",
        "self.priority_save_ptr = 0",
        "self.save_ptr = 0",
    ] {
        assert!(remove.contains(required), "missing removal law: {required}");
    }

    let ops = process_source("resident_ops.rs");
    let has = declaration_body(&ops, "pub fn has_exact_current_delivered_monitor_down(");
    let remove = declaration_body(&ops, "pub fn remove_exact_current_delivered_monitor_down(");
    assert!(has.contains("process.inbox.has_delivered_monitor_down(monitor_ref)"));
    assert!(remove.contains("process.inbox.remove_delivered_monitor_down(monitor_ref)"));
    for terminal in [has, remove] {
        assert!(!terminal.contains("ProcessTermContext"));
        assert!(!terminal.contains("ExecutionWord"));
        assert!(!terminal.contains("Term"));
    }
}
