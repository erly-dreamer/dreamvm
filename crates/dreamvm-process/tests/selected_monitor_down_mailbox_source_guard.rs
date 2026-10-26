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
    let ordinary_code = rust_source::code(&ordinary)
        .split_whitespace()
        .collect::<String>();
    assert!(ordinary_code.contains("reserve_message_insertion_with_mode("));
    assert!(!ordinary_code.contains("monitor_ref"));

    let ordinary_mode = rust_source::item(&inbox, "pub fn reserve_message_insertion_with_mode(");
    let ordinary_mode_code = rust_source::code(&ordinary_mode)
        .split_whitespace()
        .collect::<String>();
    assert!(ordinary_mode_code.contains(
        "reserve_message_insertion_with_monitor(token,None,priority,root_count,data_mode)"
    ));
    assert!(!ordinary_mode_code.contains("monitor_ref"));

    let down = rust_source::item(&inbox, "pub fn reserve_monitor_down_message_insertion(");
    let down_code = rust_source::code(&down)
        .split_whitespace()
        .collect::<String>();
    assert!(down_code.contains("reserve_monitor_down_message_insertion_with_mode("));

    let down_mode = rust_source::item(
        &inbox,
        "pub fn reserve_monitor_down_message_insertion_with_mode(",
    );
    let down_mode_code = rust_source::code(&down_mode)
        .split_whitespace()
        .collect::<String>();
    assert!(down_mode_code.contains("ResidentMonitorDownMessageBox::try_new(monitor_ref)"));
    assert!(
        down_mode_code.contains(
            "reserve_message_insertion_with_monitor(token,Some(monitor_down),priority,root_count,data_mode,)"
        ) || down_mode_code.contains(
            "reserve_message_insertion_with_monitor(token,Some(monitor_down),priority,root_count,data_mode)"
        )
    );
    assert!(!down_mode_code.contains("ExecutionWord"));
    assert!(!down_mode_code.contains("Term"));
    assert!(!down_mode_code.contains("OwnedTerm"));

    let publication = process_source("inbox/publication.rs");
    let publish = rust_source::item(&publication, "pub fn publish_reserved_messages(");
    let publish_code = rust_source::code(&publish)
        .split_whitespace()
        .collect::<String>();
    assert!(
        publish_code
            .contains("publish_reserved_messages_with_fragment_span(reservation,roots,0,None)")
    );
    assert!(!publish_code.contains("ResidentInboxMsgToken::MonitorDown("));
    assert!(!publish_code.contains("install_token("));

    let publish_with_fragment_span = rust_source::item(
        &publication,
        "pub fn publish_reserved_messages_with_fragment_span(",
    );
    let publish_with_fragment_span_code = rust_source::code(&publish_with_fragment_span)
        .split_whitespace()
        .collect::<String>();
    assert!(publish_with_fragment_span_code.contains("lettoken=matchmonitor_down"));
    assert!(
        publish_with_fragment_span_code
            .contains("ResidentInboxMsgToken::MonitorDown(monitor_down.install_token(token))")
    );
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
    let ops = process_source("resident_ops.rs");
    let has = rust_source::item(&ops, "pub fn has_exact_current_delivered_monitor_down(");
    let remove_ops = rust_source::item(&ops, "pub fn remove_exact_current_delivered_monitor_down(");
    assert!(has.contains("process.inbox.has_delivered_monitor_down(monitor_ref)"));
    assert!(remove_ops.contains("process.inbox.remove_delivered_monitor_down(monitor_ref)"));
    for terminal in [&has, &remove_ops] {
        assert!(!terminal.contains("ProcessTermContext"));
        assert!(!terminal.contains("ExecutionWord"));
        assert!(!terminal.contains("Term"));
    }

    let domain = dreamvm_term::VmIdentityDomain::new();
    let target = domain.mint_ref([41, 0, 0]).expect("target ref");
    let wrong = domain.mint_ref([42, 0, 0]).expect("wrong ref");
    let mut inbox = dreamvm_process::Inbox::new();

    let reservation = inbox
        .reserve_monitor_down_message_insertion(
            target.clone(),
            dreamvm_process::InboxMessageTokenPurpose::Preserve,
            false,
            1,
        )
        .expect("ordinary DOWN reservation");
    let proof = dreamvm_term::execution_word_proof();
    inbox.publish_reserved_messages(reservation, vec![proof.nil()].into_boxed_slice());

    assert!(inbox.has_delivered_monitor_down(&target));
    assert!(!inbox.has_delivered_monitor_down(&wrong));
    assert!(!inbox.remove_delivered_monitor_down(&wrong));
    assert!(inbox.has_delivered_monitor_down(&target));

    assert!(inbox.remove_delivered_monitor_down(&target));
    assert!(!inbox.has_delivered_monitor_down(&target));
    assert_eq!(inbox.message_len(), 0);

    let priority_target = domain.mint_ref([43, 0, 0]).expect("priority ref");
    let reservation = inbox
        .reserve_monitor_down_message_insertion(
            priority_target.clone(),
            dreamvm_process::InboxMessageTokenPurpose::Preserve,
            true,
            1,
        )
        .expect("priority DOWN reservation");
    inbox.publish_reserved_messages(reservation, vec![proof.nil()].into_boxed_slice());

    assert!(inbox.has_delivered_monitor_down(&priority_target));
    assert!(inbox.remove_delivered_monitor_down(&priority_target));
    assert!(!inbox.has_delivered_monitor_down(&priority_target));
    assert_eq!(inbox.message_len(), 0);
}
