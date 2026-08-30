//! Source and real-oracle laws for selected socket terminal publication.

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
fn selected_socket_terminals_use_one_rootless_destination_plan() {
    let socket = include_str!("../../dreamvm-resources/src/socket_delivery.rs");
    let plan = item(socket, "pub fn prepare_selected_socket_terminal_plan(");
    for required in [
        "SocketMessage::Closed",
        "SocketMessage::Error(reason)",
        "PreparedTermBuildPlan::build(0",
        "builder.atom(tag)",
        "builder.resource(socket)",
        "builder.select_result(message)",
    ] {
        assert!(plan.contains(required), "missing terminal law {required}");
    }
    for forbidden in ["Term::", "OffHeapTerm", "ExecutionWord"] {
        assert!(
            !plan.contains(forbidden),
            "terminal plan regained forbidden authority {forbidden}",
        );
    }
}

#[test]
fn selected_drain_intercepts_terminals_before_the_legacy_term_bridge() {
    let drain = include_str!("../src/run_loop/drain.rs");
    let selected = drain
        .find("prepare_selected_socket_terminal_plan")
        .expect("selected terminal publication is live");
    let selected_start = drain[..selected]
        .rfind("            #[cfg(feature = \"term-heap-kernel-migration\")]")
        .expect("selected terminal cfg starts before its plan");
    let legacy = drain[selected..]
        .find("socket_delivery::message_term")
        .map(|offset| selected + offset)
        .expect("default socket publication remains available");
    assert!(selected < legacy);
    let ingress_end = drain[selected..]
        .find("            #[cfg(not(feature = \"term-heap-kernel-migration\"))]")
        .map(|offset| selected + offset)
        .expect("default HTTP branch follows the selected terminal arm");
    let ingress = &drain[selected_start..ingress_end];
    assert!(ingress.contains("publish_selected_message_build_plan"));
    assert!(ingress.contains("continue;"));
    assert!(!ingress.contains("deliver_to_mailbox"));
}

#[test]
fn framing_error_expands_in_fifo_order_before_selected_publication() {
    let socket = include_str!("../../dreamvm-resources/src/socket_delivery.rs");
    let drain = item(socket, "    pub fn drain_where(");
    let expansion = drain
        .find("SocketMessage::ErrorThenClosed(reason)")
        .expect("framing terminal pair remains explicit");
    let expansion = &drain[expansion..];
    let error = expansion
        .find("message: SocketMessage::Error(reason)")
        .expect("error is queued");
    let closed = expansion
        .find("message: SocketMessage::Closed")
        .expect("close is queued");
    assert!(error < closed);

    let oracle = include_str!("../../dreamvm-cli/tests/dream_inet_packet_size_diff.rs");
    for required in [
        "fn active_framing_error_fifo_matches_otp()",
        "active={tcp_error,socket,emsgsize}/{tcp_closed,socket}",
        "dream_active, otp_active",
    ] {
        assert!(
            oracle.contains(required),
            "missing real FIFO oracle {required}"
        );
    }
}
