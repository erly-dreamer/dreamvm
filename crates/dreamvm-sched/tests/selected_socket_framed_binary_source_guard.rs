//! Source and real-oracle laws for selected framed binary sockets.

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
fn inet_producers_carry_typed_frame_bytes_and_header() {
    let socket = include_str!("../../dreamvm-resources/src/socket_delivery.rs");
    let variant = item(socket, "pub enum SocketMessage {");
    let framed = item(variant, "    Framed {");
    assert!(framed.contains("data: Vec<u8>"));
    assert!(framed.contains("header: u32"));
    assert!(!framed.contains("OffHeapTerm"));

    let inet = include_str!("../../dreamvm-bif-inet/src/resource.rs");
    let producer = item(inet, "fn drain_active_frames(");
    assert_eq!(
        producer.matches("SocketMessage::Framed {").count(),
        2,
        "raw-with-header and framed binary paths are the complete producers"
    );
    assert!(!producer.contains("OffHeapTerm::detach"));

    let ssl = include_str!("../../dreamvm-bif-ssl/src/resource.rs");
    assert!(!ssl.contains("SocketMessage::Framed {"));
}

#[test]
fn framed_builder_preserves_all_header_boundaries_in_bounded_slices() {
    let socket = include_str!("../../dreamvm-resources/src/socket_delivery.rs");
    let builder = item(socket, "pub struct SelectedDeferredSocketFramedBuilder {");
    for required in [
        "data: Vec<u8>",
        "header: u32",
        "next_prefix: usize",
        "started: bool",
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
            "framed carrier regained raw authority {forbidden}"
        );
    }

    let prepare = item(socket, "    fn prepare_slice(");
    for required in [
        ".min(SOCKET_CHARLIST_CELLS_PER_SLICE)",
        "(self.header as usize) <= self.data.len()",
        "builder.binary(OwnedBinaryBytes::from_vec(tail))",
        "builder.nil()",
        "builder.cons(byte, payload)",
        "DeferredMessageBuildDisposition::Yielded",
        "message_count: 1 + usize::from(emit_passive)",
    ] {
        assert!(prepare.contains(required), "missing build law {required}");
    }

    let rendered = item(socket, "pub fn message_term<F>(");
    assert!(rendered.contains("SocketMessage::Framed { data, header }"));
    assert!(rendered.contains("port_data_payload(data, false, *header)"));
}

#[test]
fn selected_ingress_restores_the_exact_frame_before_stopping() {
    let kernel = include_str!("../src/process_kernel.rs");
    let install = item(
        kernel,
        "pub(crate) fn install_selected_socket_framed_delivery(",
    );
    assert!(install.contains("install_selected_socket_deferred_builder"));

    let drain = include_str!("../src/run_loop/drain.rs");
    let start = drain
        .find("socket_delivery::SocketMessage::Framed { .. }")
        .expect("selected framed delivery arm");
    let end = drain[start..]
        .find("socket_delivery::SocketMessage::FramedList(_)")
        .expect("the list arm follows the framed arm");
    let ingress = &drain[start..start + end];
    for required in [
        "SelectedDeferredSocketFramedBuilder::try_from_delivery",
        "install_selected_socket_framed_delivery",
        "restore_front(delivery)",
        "pending_selected_socket_deliveries = Some(socket_deliveries)",
        "SelectedSocketDataAdmission::Installed",
        "SelectedSocketDataAdmission::Retry",
        "break;",
    ] {
        assert!(ingress.contains(required), "missing ingress law {required}");
    }
    assert!(!ingress.contains("message_term"));
    assert!(!ingress.contains("deliver_to_mailbox"));
}

#[test]
fn real_packet_line_oracle_pins_binary_improper_proper_and_passive_order() {
    let oracle = include_str!("../../dreamvm-cli/tests/dream_inet_active_count_diff.rs");
    for required in [
        "fn packet_line_binary_header_shapes_match_otp()",
        "{header, 0}, {active, 3}",
        "{header, 3}",
        "{header, 10}",
        r#"framed_binary={{binary,<<\"plain\\n\">>},{improper,<<\"eig\">>,<<\"ht\\n\">>},{proper,<<\"ok\\n\">>},tcp_passive}"#,
        "result_lines(&dream)",
        "result_lines(&otp)",
    ] {
        assert!(
            oracle.contains(required),
            "missing real oracle law {required}"
        );
    }
}
