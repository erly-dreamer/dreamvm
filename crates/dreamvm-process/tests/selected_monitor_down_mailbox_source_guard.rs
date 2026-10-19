//! Source guards for selected delivered monitor-DOWN mailbox metadata.

#[path = "support/module_source.rs"]
mod module_source;

#[path = "support/rust_source.rs"]
mod rust_source;

fn process_source(name: &str) -> String {
    module_source::module_source(name)
}

#[test]
fn monitor_down_identity_has_one_dedicated_private_carrier() {
    let inbox = process_source("inbox.rs");
    let entry = rust_source::item(&inbox, "pub enum InboxEntry");
    assert!(!entry.contains("monitor_ref"));
    assert!(!entry.contains("Ref,"));

    let token = rust_source::item(&inbox, "pub enum ResidentInboxMsgToken");
    assert!(token.contains("MonitorDown(ResidentMonitorDownMessageBox)"));
    let carrier = rust_source::item(&inbox, "struct ResidentMonitorDownMessage");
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
    let ordinary = rust_source::item(&inbox, "pub fn reserve_message_insertion(");
    assert!(ordinary.contains("reserve_message_insertion_with_monitor(token, None"));
    assert!(!ordinary.contains("monitor_ref"));

    let down = rust_source::item(&inbox, "pub fn reserve_monitor_down_message_insertion(");
    assert!(down.contains("ResidentMonitorDownMessageBox::try_new(monitor_ref)"));
    assert!(down.contains("Some(monitor_down)"));
    assert!(!down.contains("ExecutionWord"));
    assert!(!down.contains("Term"));
    assert!(!down.contains("OwnedTerm"));

    let publish = rust_source::item(&inbox, "pub fn publish_reserved_messages(");
    assert!(publish.contains("ResidentInboxMsgToken::MonitorDown("));
    assert!(publish.contains("monitor_down.install_token(token)"));
}

#[test]
fn demonitor_flush_is_allocation_free_and_exact_current_only() {
    let inbox = process_source("inbox.rs");
    let remove = rust_source::item(&inbox, "fn remove_delivered_monitor_down(");
    for forbidden in [
        "try_reserve",
        "Box::",
        "Vec::",
        "ExecutionWord",
        "OwnedTerm",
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
    let has = rust_source::item(&ops, "pub fn has_exact_current_delivered_monitor_down(");
    let remove = rust_source::item(&ops, "pub fn remove_exact_current_delivered_monitor_down(");
    assert!(has.contains("process.inbox.has_delivered_monitor_down(monitor_ref)"));
    assert!(remove.contains("process.inbox.remove_delivered_monitor_down(monitor_ref)"));
    for terminal in [&has, &remove] {
        assert!(!terminal.contains("ProcessTermContext"));
        assert!(!terminal.contains("ExecutionWord"));
        assert!(!terminal.contains("Term"));
    }
}
