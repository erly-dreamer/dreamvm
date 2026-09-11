//! Source and real-oracle laws for selected raw socket-data publication.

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
fn raw_data_builder_is_rootless_and_prepares_the_complete_fifo() {
    let socket = include_str!("../../dreamvm-resources/src/socket_delivery.rs");
    let constructor = item(socket, "    pub fn try_from_delivery(");
    for required in [
        "let SocketMessage::Data(source)",
        "data.try_reserve_exact(source.len())",
        "data.extend_from_slice(source)",
        "socket: delivery.socket.clone()",
        "emit_passive: delivery.emit_passive",
    ] {
        assert!(
            constructor.contains(required),
            "missing source law {required}"
        );
    }

    let prepare = item(socket, "    fn prepare_complete(");
    for required in [
        "PreparedTermBuildPlan::build(0",
        "builder.binary(OwnedBinaryBytes::from_vec(data))",
        "let data = builder.tuple(&[data_tag, socket, payload])",
        "let passive = builder.tuple(&[passive_tag, socket])",
        "builder.tuple(&[data, passive])",
        "message_count: 1 + usize::from(emit_passive)",
    ] {
        assert!(prepare.contains(required), "missing build law {required}");
    }
    assert!(!prepare.contains("Term::"));
    assert!(!prepare.contains("OffHeapTerm"));
}

#[test]
fn scheduler_holder_restores_the_exact_head_without_allocating() {
    let io = include_str!("../src/io.rs");
    let holder = item(io, "pub(crate) struct PendingSelectedSocketDeliveries {");
    assert!(holder.contains("front: Option<dreamvm_resources::socket_delivery::PendingDelivery>"));
    assert!(
        holder.contains("std::vec::IntoIter<dreamvm_resources::socket_delivery::PendingDelivery>")
    );

    let restore = item(io, "    pub(crate) fn restore_front(");
    assert!(restore.contains("self.front.is_none()"));
    assert!(restore.contains("self.front = Some(delivery)"));
    for forbidden in ["push(", "insert(", "reserve(", "collect("] {
        assert!(
            !restore.contains(forbidden),
            "retry regained allocation through {forbidden}",
        );
    }
}

#[test]
fn admission_and_drain_consume_only_after_placeholder_installation() {
    let kernel = include_str!("../src/process_kernel.rs");
    let wrapper = item(
        kernel,
        "pub(crate) fn install_selected_socket_data_delivery(",
    );
    assert!(wrapper.contains("install_selected_socket_deferred_builder(pid, Box::new(builder))"));
    let admission = item(kernel, "fn install_selected_socket_deferred_builder(");
    for required in [
        "try_push_selected_deferred_message_builder",
        "with_active_beam",
        "with_taskless_gc_scope",
        "with_rust_host_gc_scope",
        "SelectedSocketDataAdmission::Installed",
        "SelectedSocketDataAdmission::Retry",
    ] {
        assert!(
            admission.contains(required),
            "missing admission law {required}"
        );
    }

    let drain = include_str!("../src/run_loop/drain.rs");
    let ingress = item(drain, "pub(crate) fn deliver_async_io_messages(&mut self)");
    let selected = item(
        ingress,
        "if matches!(&delivery.message, socket_delivery::SocketMessage::Data(_)) {",
    );
    for required in [
        "install_selected_socket_data_delivery",
        "restore_front(delivery)",
        "pending_selected_socket_deliveries = Some(socket_deliveries)",
        "SelectedSocketDataAdmission::Installed",
        "SelectedSocketDataAdmission::Absent",
        "SelectedSocketDataAdmission::Retry",
        "break;",
        "continue;",
    ] {
        assert!(selected.contains(required), "missing drain law {required}");
    }
    let build = selected
        .find("SelectedDeferredSocketDataBuilder::try_from_delivery")
        .expect("the claimed raw delivery prepares its builder");
    let install = selected
        .find("install_selected_socket_data_delivery")
        .expect("the prepared builder enters destination admission");
    let retry = selected
        .find("SelectedSocketDataAdmission::Retry")
        .expect("destination pressure selects retry");
    let restore = selected[retry..]
        .find("restore_front(delivery)")
        .map(|offset| retry + offset)
        .expect("retry restores the exact FIFO head");
    let suffix = selected[restore..]
        .find("pending_selected_socket_deliveries = Some(socket_deliveries)")
        .map(|offset| restore + offset)
        .expect("retry retains the untouched iterator suffix");
    let stop = selected[suffix..]
        .find("break;")
        .map(|offset| suffix + offset)
        .expect("retry stops before observing the suffix");
    assert!(build < install && install < retry);
    assert!(retry < restore && restore < suffix && suffix < stop);
    assert!(!selected.contains("deliver_to_mailbox"));
}

#[test]
fn real_raw_active_two_oracle_pins_data_then_passive_order() {
    let oracle = include_str!("../../dreamvm-cli/tests/dream_inet_active_count_diff.rs");
    for required in [
        "fn raw_tcp_active_two_fifo_matches_otp()",
        "{packet, raw}",
        "raw_exhaust={{tcp,<<1>>},{tcp,<<2,3>>},tcp_passive,false}",
        "result_lines(&dream)",
        "result_lines(&otp)",
    ] {
        assert!(
            oracle.contains(required),
            "missing real oracle law {required}"
        );
    }
}
