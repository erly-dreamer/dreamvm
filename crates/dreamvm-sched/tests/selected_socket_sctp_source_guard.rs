//! Structural and oracle laws for selected active SCTP delivery.
//!
//! The selected scheduler composition still stops at the unrelated direct
//! EntryPoint constructor cut. Until that final compile blocker is removed,
//! this executable default-feature guard checks the selected source boundary
//! without pretending to execute a selected scheduler binary.

use std::collections::BTreeSet;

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

fn enum_variants(source: &str, marker: &str) -> BTreeSet<String> {
    let source = item(source, marker);
    source
        .lines()
        .filter_map(|line| {
            let rest = line.strip_prefix("    ")?;
            if rest.starts_with(' ') || rest.starts_with("///") || rest.starts_with('#') {
                return None;
            }
            let name = rest.split(['(', '{', ',']).next()?.trim();
            (!name.is_empty() && name != "}").then(|| name.to_owned())
        })
        .collect()
}

#[test]
fn selected_routing_exhausts_the_typed_socket_message_universe_before_raw_default() {
    let socket = include_str!("../../dreamvm-resources/src/socket_delivery.rs");
    assert_eq!(
        enum_variants(socket, "pub enum SocketMessage {"),
        BTreeSet::from([
            "Closed".to_owned(),
            "Data".to_owned(),
            "Datagram".to_owned(),
            "Error".to_owned(),
            "ErrorThenClosed".to_owned(),
            "Framed".to_owned(),
            "FramedHttp".to_owned(),
            "FramedList".to_owned(),
            "Passive".to_owned(),
            "PortData".to_owned(),
            "Sctp".to_owned(),
        ]),
        "a new socket carrier needs an explicit selected destination route"
    );

    let registry_drain = item(socket, "    pub fn drain_where(");
    let framing_pair = registry_drain
        .find("SocketMessage::ErrorThenClosed(reason)")
        .expect("framing errors expand before scheduler routing");
    let framing_pair = &registry_drain[framing_pair..];
    let error = framing_pair
        .find("message: SocketMessage::Error(reason)")
        .expect("framing error is retained first");
    let closed = framing_pair
        .find("message: SocketMessage::Closed")
        .expect("framing close is retained second");
    assert!(error < closed);

    let drain = include_str!("../src/run_loop/drain.rs");
    let ingress = item(drain, "pub(crate) fn deliver_async_io_messages(&mut self)");
    let raw_tail = ingress
        .find("// #47: build the active-delivery term")
        .expect("default raw socket tail remains visible");
    let selected_prefix = &ingress[..raw_tail];
    for route in [
        "socket_delivery::SocketMessage::Passive",
        "socket_delivery::SocketMessage::Data(_)",
        "socket_delivery::SocketMessage::Datagram { .. }",
        "socket_delivery::SocketMessage::Sctp { .. }",
        "socket_delivery::SocketMessage::PortData { .. }",
        "socket_delivery::SocketMessage::Framed { .. }",
        "socket_delivery::SocketMessage::FramedList(_)",
        "socket_delivery::SocketMessage::FramedHttp",
        "socket_delivery::SocketMessage::Closed | socket_delivery::SocketMessage::Error(_)",
    ] {
        assert!(
            selected_prefix.contains(route),
            "selected routing missed typed carrier {route}"
        );
    }
    assert_eq!(
        selected_prefix
            .matches(
                "#[cfg(feature = \"term-heap-kernel-migration\")]\n            if let socket_delivery::SocketMessage::FramedHttp",
            )
            .count(),
        2,
        "list and binary HTTP each retain an explicit selected route"
    );
}

#[test]
fn selected_sctp_retry_retains_the_exact_head_and_untouched_suffix() {
    let drain = include_str!("../src/run_loop/drain.rs");
    let drain = item(drain, "pub(crate) fn deliver_async_io_messages(&mut self)");
    let start = drain
        .find("socket_delivery::SocketMessage::Sctp { .. }")
        .expect("selected SCTP route");
    let end = drain[start..]
        .find("socket_delivery::SocketMessage::PortData { .. }")
        .expect("the next typed route bounds the SCTP arm");
    let ingress = &drain[start..start + end];

    for required in [
        "SelectedDeferredSocketSctpBuilder::try_from_delivery",
        "install_selected_socket_sctp_delivery",
        "SelectedSocketDataAdmission::Installed",
        "SelectedSocketDataAdmission::Absent => {}",
        "SelectedSocketDataAdmission::Retry",
        "pending_selected_socket_deliveries = Some(socket_deliveries)",
        "nominate_pending_resident_service(",
    ] {
        assert!(
            ingress.contains(required),
            "missing SCTP ingress law {required}"
        );
    }
    let build = ingress
        .find("SelectedDeferredSocketSctpBuilder::try_from_delivery")
        .expect("the exact SCTP head prepares its builder");
    let copy_refusal = ingress
        .find("Err(()) =>")
        .expect("builder allocation has one retry branch");
    let copy_restore = ingress[copy_refusal..]
        .find("restore_front(delivery)")
        .map(|offset| copy_refusal + offset)
        .expect("builder refusal restores the exact head");
    let copy_suffix = ingress[copy_restore..]
        .find("pending_selected_socket_deliveries = Some(socket_deliveries)")
        .map(|offset| copy_restore + offset)
        .expect("builder refusal retains the iterator suffix");
    let copy_stop = ingress[copy_suffix..]
        .find("break;")
        .map(|offset| copy_suffix + offset)
        .expect("builder refusal stops before the suffix");
    let install = ingress
        .find("install_selected_socket_sctp_delivery")
        .expect("destination admission");
    let wake = ingress
        .find("nominate_pending_resident_service(")
        .expect("post-publication service nomination");
    let absent = ingress
        .find("SelectedSocketDataAdmission::Absent => {}")
        .expect("dead destination consumes once");
    let retry = ingress
        .find("SelectedSocketDataAdmission::Retry")
        .expect("destination pressure has one retry branch");
    let retry_restore = ingress[retry..]
        .find("restore_front(delivery)")
        .map(|offset| retry + offset)
        .expect("destination refusal restores the exact head");
    let retry_suffix = ingress[retry_restore..]
        .find("pending_selected_socket_deliveries = Some(socket_deliveries)")
        .map(|offset| retry_restore + offset)
        .expect("destination refusal retains the iterator suffix");
    let retry_stop = ingress[retry_suffix..]
        .find("break;")
        .map(|offset| retry_suffix + offset)
        .expect("destination refusal stops before the suffix");
    let continue_after_match = ingress
        .rfind("continue;")
        .expect("all non-retry terminals consume the claimed head");
    assert!(build < copy_refusal && copy_refusal < copy_restore);
    assert!(copy_restore < copy_suffix && copy_suffix < copy_stop && copy_stop < install);
    assert!(install < wake);
    assert!(install < absent && absent < retry && retry < retry_restore);
    assert!(retry_restore < retry_suffix && retry_suffix < retry_stop);
    assert!(retry_stop < continue_after_match);
    for forbidden in [
        "socket_term",
        "message_term",
        "passive_term",
        "deliver_to_mailbox",
        "with_resident_ops",
        "residents.send",
        "publish_selected_message_build_plan",
        "VecDeque",
    ] {
        assert!(
            !ingress.contains(forbidden),
            "selected SCTP regained a raw or second publication path: {forbidden}"
        );
    }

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
        assert!(!restore.contains(forbidden));
    }
}

#[test]
fn one_process_kernel_wrapper_reuses_placeholder_admission_before_wake() {
    let kernel = include_str!("../src/process_kernel.rs");
    let wrapper = item(
        kernel,
        "pub(crate) fn install_selected_socket_sctp_delivery(",
    );
    assert_eq!(
        wrapper
            .matches("install_selected_socket_deferred_builder")
            .count(),
        1
    );
    for forbidden in [
        "try_push_selected_deferred_message_builder",
        "push_signal",
        "publish_selected",
        "VecDeque",
        "Sender",
    ] {
        assert!(
            !wrapper.contains(forbidden),
            "the typed wrapper gained a second authority: {forbidden}"
        );
    }

    let generic = item(kernel, "    fn install_selected_socket_deferred_builder(");
    let placeholder = generic
        .find("try_push_selected_deferred_message_builder")
        .expect("generic installer publishes the destination placeholder");
    let installed = generic
        .rfind("SelectedSocketDataAdmission::Installed")
        .expect("success follows placeholder admission");
    assert!(placeholder < installed);
    for owner in [
        "with_active_beam",
        "with_taskless_gc_scope",
        "with_rust_host_gc_scope",
    ] {
        assert!(generic.contains(owner), "missing destination owner {owner}");
    }
}

#[test]
fn selected_sctp_builder_has_four_roots_bounded_phases_and_fallible_copies() {
    let socket = include_str!("../../dreamvm-resources/src/socket_delivery.rs");
    let selected_start = socket
        .find("struct SelectedOwnedSctpSndRcvInfo {")
        .expect("selected SCTP source owner");
    let selected_end = socket[selected_start..]
        .find("pub struct SelectedDeferredSocketFramedBuilder {")
        .map(|offset| selected_start + offset)
        .expect("the next selected socket builder bounds SCTP");
    let selected = &socket[selected_start..selected_end];

    let builder = item(selected, "pub struct SelectedDeferredSocketSctpBuilder {");
    for root in [
        "payload_or_causes: ExecutionWord",
        "event_info_flags: ExecutionWord",
        "current_ancillary_flags: ExecutionWord",
        "ancillary_list: ExecutionWord",
    ] {
        assert!(builder.contains(root), "missing exact SCTP root {root}");
    }
    for forbidden in ["Term", "OffHeapTerm"] {
        assert!(
            !builder.contains(forbidden),
            "selected SCTP source regained raw term ownership: {forbidden}"
        );
    }

    let phases = item(selected, "enum SelectedSocketSctpBuildPhase {");
    for phase in [
        "PayloadOrCauses",
        "EventInfoFlags",
        "CurrentAncillaryFlags",
        "AncillaryList",
    ] {
        assert!(phases.contains(phase), "missing bounded phase {phase}");
    }

    let constructor = item(selected, "    pub fn try_from_delivery(");
    for required in [
        "let SocketMessage::Sctp",
        "delivery.kind != SocketKind::Sctp",
        "try_reserve_exact(source.flags.len())",
        "try_reserve_exact(source_ancillary.len())",
        "data.try_reserve_exact(source.len())",
        "causes.try_reserve_exact(source.len())",
        "socket: delivery.socket.clone()",
        "emit_passive: delivery.emit_passive",
    ] {
        assert!(
            constructor.contains(required),
            "missing fallible typed-copy law {required}"
        );
    }

    assert!(
        selected.contains("pub const SOCKET_CHARLIST_CELLS_PER_SLICE: usize = 256")
            || socket.contains("pub const SOCKET_CHARLIST_CELLS_PER_SLICE: usize = 256")
    );
    assert!(
        selected
            .matches(".min(SOCKET_CHARLIST_CELLS_PER_SLICE)")
            .count()
            >= 4
    );
    assert!(selected.matches("PreparedTermBuildPlan::build(4").count() >= 8);
    let roots = item(selected, "    fn execution_word_roots_mut(");
    for root in [
        "&mut self.payload_or_causes",
        "&mut self.event_info_flags",
        "&mut self.current_ancillary_flags",
        "&mut self.ancillary_list",
    ] {
        assert!(roots.contains(root), "root visitor omitted {root}");
    }
    let count = item(selected, "    fn term_root_count(&self)");
    assert!(count.contains("4"));
    let prepare = item(selected, "    fn prepare_slice(&self)");
    for phase in [
        "prepare_payload_or_causes",
        "prepare_event_info_flags",
        "prepare_current_ancillary_flags",
        "prepare_ancillary_list",
    ] {
        assert!(prepare.contains(phase), "phase dispatcher omitted {phase}");
    }
    let commit = item(selected, "    fn commit_selected_yield(&mut self)");
    assert!(commit.contains("self.current_ancillary_flags ="));
    assert!(commit.contains("self.next_ancillary = self.next_ancillary.saturating_sub(1)"));
}

#[test]
fn raw_socket_terms_remain_default_only_and_selected_semantics_are_executable_below_scheduler() {
    let socket = include_str!("../../dreamvm-resources/src/socket_delivery.rs");
    for item in [
        "pub fn message_term<F>",
        "fn bytes_to_charlist",
        "fn port_data_payload",
        "pub fn passive_term<F>",
    ] {
        let offset = socket
            .find(item)
            .unwrap_or_else(|| panic!("missing {item}"));
        let prefix = &socket[..offset];
        assert!(
            prefix.ends_with("#[cfg(not(feature = \"term-heap-kernel-migration\"))]\n"),
            "raw socket helper is selected-visible: {item}"
        );
    }
    assert!(socket.contains(
        "#[cfg(not(feature = \"term-heap-kernel-migration\"))]\n    pub socket_term: Term"
    ));

    let drain = include_str!("../src/run_loop/drain.rs");
    let delivery = drain
        .find("// #47: build the active-delivery term")
        .expect("raw delivery tail");
    let raw_prefix = &drain[..delivery];
    assert!(raw_prefix.ends_with(
        "#[cfg(not(feature = \"term-heap-kernel-migration\"))]\n            {\n                "
    ));
    let mailbox = drain
        .find("pub(super) fn deliver_to_mailbox")
        .expect("default mailbox helper");
    assert!(
        drain[..mailbox].ends_with("#[cfg(not(feature = \"term-heap-kernel-migration\"))]\n    ")
    );

    for executable_resource_test in [
        "selected_sctp_binary_and_long_list_data_preserve_outer_address_shapes",
        "selected_sctp_ancillary_records_preserve_record_and_flag_order",
        "selected_sctp_builds_every_event_and_only_error_events_use_error_tag",
        "selected_sctp_prepare_is_repeatable_and_phase_roots_advance_exactly",
    ] {
        assert!(
            socket.contains(executable_resource_test),
            "missing selected resource test {executable_resource_test}"
        );
    }

    let oracle = include_str!("../../dreamvm-cli/tests/dream_gen_sctp_diff.rs");
    for required in [
        "fn dream_gen_sctp_matches_otp()",
        "has no classic SCTP on this host",
        "DREAM gen_sctp behavior diverged from OTP 29.0.5",
    ] {
        assert!(
            oracle.contains(required),
            "missing SCTP oracle law {required}"
        );
    }
}
