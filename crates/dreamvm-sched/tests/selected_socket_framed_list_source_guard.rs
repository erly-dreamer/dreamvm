//! Source and real-oracle laws for selected framed list-mode sockets.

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
fn producers_and_registry_keep_list_frames_as_typed_bytes() {
    let socket = include_str!("../../dreamvm-resources/src/socket_delivery.rs");
    let variant = item(socket, "pub enum SocketMessage {");
    assert!(variant.contains("FramedList(Vec<u8>)"));

    let inet = include_str!("../../dreamvm-bif-inet/src/resource.rs");
    let frame = item(inet, "fn drain_active_frames(");
    assert!(frame.contains("SocketMessage::FramedList(frame)"));
    assert!(frame.contains("SocketMessage::FramedList(data)"));

    let registry = item(socket, "    pub fn drain_where(");
    let framed = registry
        .find("SocketMessage::FramedList(_)")
        .expect("the registry classifies list frames as data");
    let consume = registry[framed..]
        .find("let emit_passive = s.active.consume_one()")
        .expect("one list frame spends one active credit");
    let pending = registry[framed..]
        .find("out.push(PendingDelivery")
        .expect("the exact frame enters the typed delivery carrier");
    assert!(consume < pending);
}

#[test]
fn list_builder_is_bounded_and_retains_one_partial_root() {
    let socket = include_str!("../../dreamvm-resources/src/socket_delivery.rs");
    assert!(socket.contains("pub const SOCKET_CHARLIST_CELLS_PER_SLICE: usize = 256"));
    let builder = item(socket, "pub struct SelectedDeferredSocketListBuilder {");
    for required in [
        "data: Vec<u8>",
        "socket: ResourceRef",
        "next_byte: usize",
        "current: ExecutionWord",
    ] {
        assert!(
            builder.contains(required),
            "missing builder field {required}"
        );
    }
    for forbidden in ["Term", "OffHeapTerm"] {
        assert!(
            !builder.contains(forbidden),
            "list builder regained raw authority {forbidden}",
        );
    }

    let builder_impl = item(socket, "impl SelectedDeferredSocketListBuilder {");
    let prepare = item(builder_impl, "    fn prepare_slice(");
    for required in [
        "self.next_byte.min(SOCKET_CHARLIST_CELLS_PER_SLICE)",
        "PreparedTermBuildPlan::build(1",
        "builder.existing(",
        "builder.cons(byte, list)",
        "DeferredMessageBuildDisposition::Yielded",
        "message_count: 1 + usize::from(emit_passive)",
    ] {
        assert!(prepare.contains(required), "missing build law {required}");
    }
    assert!(!prepare.contains("max_message"));
    assert!(!prepare.contains("truncate"));
}

#[test]
fn selected_list_ingress_reuses_exact_fifo_restore_and_atomic_terminal() {
    let kernel = include_str!("../src/process_kernel.rs");
    let install = item(
        kernel,
        "pub(crate) fn install_selected_socket_list_delivery(",
    );
    assert!(install.contains("install_selected_socket_deferred_builder"));

    let drain = include_str!("../src/run_loop/drain.rs");
    let drain = item(drain, "pub(crate) fn deliver_async_io_messages(&mut self)");
    let list_at = drain
        .find("socket_delivery::SocketMessage::FramedList(_)")
        .expect("the selected list route remains explicit");
    let start = drain[..list_at]
        .rfind("if matches!(")
        .expect("the selected list route has one lexical arm");
    let end = drain[list_at..]
        .find("// `{packet,http}` list-mode fields")
        .map(|offset| list_at + offset)
        .expect("the HTTP route follows the framed-list arm");
    let ingress = &drain[start..end];
    for required in [
        "SelectedDeferredSocketListBuilder::try_from_delivery",
        "install_selected_socket_list_delivery",
        "restore_front(delivery)",
        "pending_selected_socket_deliveries = Some(socket_deliveries)",
        "SelectedSocketDataAdmission::Installed",
        "SelectedSocketDataAdmission::Retry",
        "break;",
    ] {
        assert!(ingress.contains(required), "missing ingress law {required}");
    }
    let build = ingress
        .find("SelectedDeferredSocketListBuilder::try_from_delivery")
        .expect("the claimed framed-list delivery prepares its builder");
    let install = ingress
        .find("install_selected_socket_list_delivery")
        .expect("the prepared builder enters destination admission");
    let retry = ingress
        .find("SelectedSocketDataAdmission::Retry")
        .expect("destination pressure selects retry");
    let restore = ingress[retry..]
        .find("restore_front(delivery)")
        .map(|offset| retry + offset)
        .expect("retry restores the exact FIFO head");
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

    let inventory = include_str!("../src/root_inventory.rs");
    let terminal = item(inventory, "fn drive_deferred_message_slice(");
    let reserve = terminal
        .find("reserve_deferred_message_publication")
        .expect("the one-or-two publication is reserved");
    let publish = terminal
        .find("publish_deferred_messages")
        .expect("the result tuple publishes atomically");
    assert!(reserve < publish);
}

#[test]
fn real_packet_line_list_oracle_pins_payload_then_passive_fifo() {
    let oracle = include_str!("../../dreamvm-cli/tests/dream_inet_active_count_diff.rs");
    for required in [
        "fn packet_line_list_active_two_fifo_matches_otp()",
        "{packet, line}",
        "is_list(Data)",
        r#"list_exhaust={{tcp_list,<<\"one\\n\">>},{tcp_list,<<\"two\\n\">>},tcp_passive,false}"#,
        "result_lines(&dream)",
        "result_lines(&otp)",
    ] {
        assert!(
            oracle.contains(required),
            "missing real oracle law {required}"
        );
    }
}
