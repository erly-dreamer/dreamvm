//! Source and real-oracle laws for selected classic inet port data.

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
fn stream_and_datagram_producers_retain_typed_bytes_and_options() {
    let socket = include_str!("../../dreamvm-resources/src/socket_delivery.rs");
    let variant = item(socket, "pub enum SocketMessage {");
    let port_data = item(variant, "    PortData {");
    for required in ["data: Vec<u8>", "list: bool", "header: u32"] {
        assert!(
            port_data.contains(required),
            "missing typed carrier role {required}"
        );
    }
    assert!(!port_data.contains("Term"));
    assert!(!port_data.contains("OffHeapTerm"));

    let stream = include_str!("../../dreamvm-bif-inet/src/resource.rs");
    let drain = item(stream, "fn drain_active_frames(");
    for required in [
        "port_data_message(new_bytes.to_vec(), binary_mode, header)",
        "port_data_message(data, binary_mode, header)",
        "port_data_message(line, binary_mode, header)",
        "port_data_message(frame, binary_mode, header)",
    ] {
        assert!(
            drain.contains(required),
            "missing stream producer {required}"
        );
    }
    let producer = item(stream, "fn port_data_message(");
    assert!(producer.contains("SocketMessage::PortData"));
    assert!(producer.contains("list: !binary_mode"));

    let udp = include_str!("../../dreamvm-bif-inet/src/udp.rs");
    let datagram = item(udp, "    fn datagram_message(");
    for required in [
        "let port_peer_prefix = encode_udp_port_peer(&peer)",
        "raw.extend_from_slice(&data)",
        "SocketMessage::PortData",
        "list: list_mode",
    ] {
        assert!(
            datagram.contains(required),
            "missing datagram producer {required}"
        );
    }
    let peer = item(udp, "fn encode_udp_port_peer(");
    for required in [
        "encoded.push(1)",
        "encoded.push(2)",
        "encoded.push(5)",
        "Endpoint::Unix(path) if path.is_empty() => vec![0]",
    ] {
        assert!(
            peer.contains(required),
            "missing peer-prefix law {required}"
        );
    }
}

#[test]
fn port_data_builder_bounds_all_list_and_header_shapes() {
    let socket = include_str!("../../dreamvm-resources/src/socket_delivery.rs");
    let builder_start = socket
        .find("pub struct SelectedDeferredSocketPortDataBuilder {")
        .expect("selected port-data builder");
    let selected = &socket[builder_start..];
    let builder = item(
        selected,
        "pub struct SelectedDeferredSocketPortDataBuilder {",
    );
    for required in [
        "data: Vec<u8>",
        "list: bool",
        "header: u32",
        "next_prefix: usize",
        "started: bool",
        "current: ExecutionWord",
    ] {
        assert!(
            builder.contains(required),
            "missing builder role {required}"
        );
    }
    for forbidden in ["Term", "OffHeapTerm"] {
        assert!(
            !builder.contains(forbidden),
            "port-data builder regained raw authority {forbidden}"
        );
    }

    let constructor = item(selected, "    pub fn try_from_delivery(");
    for required in [
        "let SocketMessage::PortData",
        "*list || (*header as usize) > data.len()",
        "data.try_reserve_exact(source.len())",
        "emit_passive: delivery.emit_passive",
    ] {
        assert!(
            constructor.contains(required),
            "missing constructor law {required}"
        );
    }

    let prepare = item(selected, "    fn prepare_slice(");
    for required in [
        ".min(SOCKET_CHARLIST_CELLS_PER_SLICE)",
        "!self.list && (self.header as usize) <= self.data.len()",
        "builder.binary(OwnedBinaryBytes::from_vec(tail))",
        "builder.nil()",
        "builder.cons(byte, payload)",
        "builder.tuple(&[data_tag, payload])",
        "builder.tuple(&[socket, data])",
        "builder.tuple(&[port_data, passive])",
        "DeferredMessageBuildDisposition::Yielded",
        "message_count: 1 + usize::from(emit_passive)",
    ] {
        assert!(prepare.contains(required), "missing build law {required}");
    }
}

#[test]
fn selected_ingress_restores_the_exact_port_data_before_stopping() {
    let kernel = include_str!("../src/process_kernel.rs");
    let install = item(
        kernel,
        "pub(crate) fn install_selected_socket_port_data_delivery(",
    );
    assert!(install.contains("install_selected_socket_deferred_builder"));

    let drain = include_str!("../src/run_loop/drain.rs");
    let start = drain
        .find("socket_delivery::SocketMessage::PortData { .. }")
        .expect("selected port-data delivery arm");
    let end = drain[start..]
        .find("socket_delivery::SocketMessage::Framed { .. }")
        .expect("the framed arm follows the port-data arm");
    let ingress = &drain[start..start + end];
    for required in [
        "SelectedDeferredSocketPortDataBuilder::try_from_delivery",
        "install_selected_socket_port_data_delivery",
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
fn real_deliver_port_oracle_pins_payload_shapes_and_active_order() {
    let oracle = include_str!("../../dreamvm-cli/tests/dream_inet_deliver_port_diff.rs");
    for required in [
        "fn classic_inet_deliver_port_matches_otp()",
        "[list,{deliver,port},{active,once}]",
        "[{packet,2},{deliver,port},{active,1}]",
        "{port_data,[103,104,105]}/tcp_passive",
        "{port_data,list,true}",
        "{port_data,binary,true}",
        "{port_data,header,true}",
        "assert_eq!(dream, otp",
    ] {
        assert!(
            oracle.contains(required),
            "missing real oracle law {required}"
        );
    }
}
