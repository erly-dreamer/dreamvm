//! Source and real-oracle laws for selected active UDP datagrams.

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
fn datagram_producer_retains_only_typed_address_controls_and_bytes() {
    let socket = include_str!("../../dreamvm-resources/src/socket_delivery.rs");
    let variant = item(socket, "pub enum SocketMessage {");
    let datagram = item(variant, "    Datagram {");
    for required in [
        "from: DatagramFrom",
        "data: Vec<u8>",
        "ancillary: Vec<DatagramAncillary>",
        "list: bool",
    ] {
        assert!(
            datagram.contains(required),
            "missing typed datagram role {required}"
        );
    }
    assert!(!datagram.contains("Term"));
    assert!(!datagram.contains("OffHeapTerm"));

    let from = item(socket, "pub enum DatagramFrom {");
    assert!(from.contains("Inet(std::net::SocketAddr)"));
    assert!(from.contains("Unix(Vec<u8>)"));
    let ancillary = item(socket, "pub enum DatagramAncillary {");
    for required in ["Ttl(u8)", "Tos(u8)", "TClass(u8)"] {
        assert!(ancillary.contains(required));
    }

    let udp = include_str!("../../dreamvm-bif-inet/src/udp.rs");
    let producer = item(udp, "    fn datagram_message(");
    for required in [
        "Endpoint::Inet(addr) => DatagramFrom::Inet(addr)",
        "Endpoint::Unix(path) => DatagramFrom::Unix(path)",
        "let list_mode = !self.binary_mode.load",
        "SocketMessage::Datagram",
        "ancillary",
        "list: list_mode",
    ] {
        assert!(
            producer.contains(required),
            "missing producer law {required}"
        );
    }
    let receive = item(udp, "async fn udp_recv_datagram(");
    assert!(receive.contains("nix::cmsg_space!(libc::c_int, u8, libc::c_int)"));
    for required in [
        "ControlMessageOwned::Ipv4Ttl",
        "ControlMessageOwned::Ipv4Tos",
        "ControlMessageOwned::Ipv6TClass",
    ] {
        assert!(receive.contains(required), "missing control law {required}");
    }
}

#[test]
fn datagram_builder_bounds_payload_and_preserves_every_public_shape() {
    let socket = include_str!("../../dreamvm-resources/src/socket_delivery.rs");
    let builder_start = socket
        .find("pub struct SelectedDeferredSocketDatagramBuilder {")
        .expect("selected datagram builder");
    let selected = &socket[builder_start..];
    let builder = item(
        selected,
        "pub struct SelectedDeferredSocketDatagramBuilder {",
    );
    for required in [
        "from: DatagramFrom",
        "data: Vec<u8>",
        "ancillary: Vec<DatagramAncillary>",
        "list: bool",
        "next_byte: usize",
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
            "datagram builder regained raw authority {forbidden}"
        );
    }

    let constructor = item(selected, "    pub fn try_from_delivery(");
    for required in [
        "let SocketMessage::Datagram",
        "path.try_reserve_exact(source.len())",
        "data.try_reserve_exact(source_data.len())",
        "try_reserve_exact(source_ancillary.len())",
        "next_byte: if *list { data.len() } else { 0 }",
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
        "builder.binary(OwnedBinaryBytes::from_vec",
        "builder.cons(byte, payload)",
        "std::net::IpAddr::V4",
        "std::net::IpAddr::V6",
        "DatagramFrom::Unix(path) if path.is_empty()",
        "erly_symbols::Atom::from_utf8(b\"unspec\")",
        "erly_symbols::Atom::from_utf8(b\"local\")",
        "ancillary.iter().rev()",
        "DatagramAncillary::Ttl",
        "DatagramAncillary::Tos",
        "DatagramAncillary::TClass",
        "builder.tuple(&[udp, socket, address, port, payload])",
        "builder.tuple(&[udp, socket, address, port, controls, payload])",
        "builder.tuple(&[datagram, passive])",
        "DeferredMessageBuildDisposition::Yielded",
        "message_count: 1 + usize::from(emit_passive)",
    ] {
        assert!(prepare.contains(required), "missing build law {required}");
    }
}

#[test]
fn selected_ingress_restores_the_exact_datagram_before_stopping() {
    let kernel = include_str!("../src/process_kernel.rs");
    let install = item(
        kernel,
        "pub(crate) fn install_selected_socket_datagram_delivery(",
    );
    assert!(install.contains("install_selected_socket_deferred_builder"));

    let drain = include_str!("../src/run_loop/drain.rs");
    let start = drain
        .find("socket_delivery::SocketMessage::Datagram { .. }")
        .expect("selected datagram delivery arm");
    let end = drain[start..]
        .find("socket_delivery::SocketMessage::PortData { .. }")
        .expect("the port-data arm follows the datagram arm");
    let ingress = &drain[start..start + end];
    for required in [
        "SelectedDeferredSocketDatagramBuilder::try_from_delivery",
        "install_selected_socket_datagram_delivery",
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
fn real_udp_oracles_pin_list_binary_passive_ancillary_and_unix_shapes() {
    let active = include_str!("../../dreamvm-cli/tests/dream_inet_udp_active_passive_diff.rs");
    for required in [
        "fn dream_udp_active_passive_transitions_match_otp()",
        "ok = inet:setopts(S, [{mode, list}, {active, 1}])",
        "p(\"list_msg\", fun() -> mbox(600) end)",
        "p(\"list_passive\", fun() -> mbox(600) end)",
        "dream_lines, otp_lines",
    ] {
        assert!(active.contains(required), "missing active law {required}");
    }

    let ancillary = include_str!("../../dreamvm-cli/tests/dream_inet_udp_ancillary_diff.rs");
    for required in [
        "fn classic_udp_ancillary_data_matches_otp()",
        "v4_active={{127,0,0,1},[{ttl,41},{tos,32}],<<4>>}",
        "v6_passive={ok,{ok,{0,0,0,0,0,0,0,1},[{tclass,44}],<<5>>}",
        "assert_eq!(dream, otp",
    ] {
        assert!(
            ancillary.contains(required),
            "missing ancillary oracle law {required}"
        );
    }

    let unix = include_str!("../../dreamvm-cli/tests/dream_uds_datagram_options_diff.rs");
    for required in [
        "fn dream_uds_datagram_options_match_otp()",
        "p(\"recv_from_unnamed\"",
        "p(\"active_msg\"",
        "{local, Path}",
        "{unspec, <<>>}",
        "dream_lines, otp_lines",
    ] {
        assert!(
            unix.contains(required),
            "missing Unix oracle law {required}"
        );
    }
}
