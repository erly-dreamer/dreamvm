//! Source and real-oracle laws for selected standalone socket passive notices.

fn item<'source>(source: &'source str, marker: &str) -> &'source str {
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

#[test]
fn standalone_producer_is_typed_and_independent_of_reader_registration() {
    let socket = include_str!("../../dreamvm-resources/src/socket_delivery.rs");
    let pending = item(socket, "struct PendingPassive {");
    for required in ["owner: Pid", "socket: ResourceRef", "kind: SocketKind"] {
        assert!(
            pending.contains(required),
            "missing pending role {required}"
        );
    }

    let notify = item(socket, "    pub fn notify_passive(");
    assert!(notify.contains("pending_passive.push_back(PendingPassive"));
    assert!(!notify.contains("SocketRegistration"));
    assert!(!notify.contains("Receiver<SocketMessage>"));

    let drain = item(socket, "    pub fn drain_where(");
    let pending = drain
        .find("std::mem::take(&mut reg.pending_passive)")
        .expect("the standalone queue is drained explicitly");
    let delivery = drain[pending..]
        .find("message: SocketMessage::Passive")
        .expect("the typed pending notice becomes one delivery");
    assert!(delivery > 0, "the delivery follows ownership of the queue");
}

#[test]
fn passive_builder_is_rootless_and_builds_one_transport_tuple() {
    let socket = include_str!("../../dreamvm-resources/src/socket_delivery.rs");
    let builder = item(socket, "pub struct SelectedDeferredSocketPassiveBuilder {");
    assert!(builder.contains("socket: ResourceRef"));
    assert!(builder.contains("kind: SocketKind"));
    assert!(!builder.contains("Term"));
    assert!(!builder.contains("OffHeapTerm"));

    let builder_start = socket
        .find("pub struct SelectedDeferredSocketPassiveBuilder {")
        .expect("standalone passive builder");
    let prepare = item(&socket[builder_start..], "    fn prepare_complete(");
    for required in [
        "PreparedTermBuildPlan::build(0",
        "tcp_passive",
        "udp_passive",
        "builder.resource(socket)",
        "builder.tuple(&[passive_tag, socket])",
        "DeferredMessageBuildDisposition::Complete { message_count: 1 }",
    ] {
        assert!(prepare.contains(required), "missing build law {required}");
    }
}

#[test]
fn selected_ingress_restores_the_exact_notice_before_stopping() {
    let kernel = include_str!("../src/process_kernel.rs");
    let install = item(
        kernel,
        "pub(crate) fn install_selected_socket_passive_delivery(",
    );
    assert!(install.contains("install_selected_socket_deferred_builder"));

    let drain = include_str!("../src/run_loop/drain.rs");
    let drain = item(drain, "pub(crate) fn deliver_async_io_messages(&mut self)");
    let start = drain
        .find("if matches!(&delivery.message, socket_delivery::SocketMessage::Passive) {")
        .expect("selected passive delivery arm");
    let end = drain[start..]
        .find("if matches!(&delivery.message, socket_delivery::SocketMessage::Data(_)) {")
        .expect("the data arm follows the standalone passive arm");
    let ingress = &drain[start..start + end];
    for required in [
        "SelectedDeferredSocketPassiveBuilder::try_from_delivery",
        "install_selected_socket_passive_delivery",
        "restore_front(delivery)",
        "pending_selected_socket_deliveries = Some(socket_deliveries)",
        "SelectedSocketDataAdmission::Installed",
        "SelectedSocketDataAdmission::Retry",
        "break;",
        "continue;",
    ] {
        assert!(ingress.contains(required), "missing ingress law {required}");
    }
    let build = ingress
        .find("SelectedDeferredSocketPassiveBuilder::try_from_delivery")
        .expect("the exact passive notice prepares first");
    let install = ingress
        .find("install_selected_socket_passive_delivery")
        .expect("the prepared notice enters destination admission");
    let retry = ingress
        .find("SelectedSocketDataAdmission::Retry")
        .expect("destination pressure selects retry");
    let restore = ingress[retry..]
        .find("restore_front(delivery)")
        .map(|offset| retry + offset)
        .expect("retry restores the exact passive notice");
    let suffix = ingress[restore..]
        .find("pending_selected_socket_deliveries = Some(socket_deliveries)")
        .map(|offset| restore + offset)
        .expect("retry retains the untouched iterator suffix");
    let stop = ingress[suffix..]
        .find("break;")
        .map(|offset| suffix + offset)
        .expect("retry stops before observing the suffix");
    assert!(build < install && install < retry);
    assert!(retry < restore && restore < suffix && suffix < stop);
    assert!(!ingress.contains("message_term"));
    assert!(!ingress.contains("deliver_to_mailbox"));
}

#[test]
fn real_active_count_oracle_pins_standalone_tcp_and_udp_order() {
    let oracle = include_str!("../../dreamvm-cli/tests/dream_inet_active_count_diff.rs");
    for required in [
        "fn classic_active_count_transitions_match_otp()",
        "tcp_listen_zero=tcp_passive",
        "tcp_connect_zero=tcp_passive",
        "udp_open_zero=udp_passive",
        "tcp_reverse={2,[tcp_passive]}",
        "udp_reverse={2,[udp_passive]}",
        "result_lines(&dream)",
        "result_lines(&otp)",
    ] {
        assert!(
            oracle.contains(required),
            "missing real oracle law {required}"
        );
    }
}
