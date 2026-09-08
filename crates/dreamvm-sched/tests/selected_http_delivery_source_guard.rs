//! Source and real-oracle laws for selected active HTTP delivery.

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
fn selected_socket_ingress_keeps_parsed_bytes_and_resource_identity_typed() {
    let socket = include_str!("../../dreamvm-resources/src/socket_delivery.rs");
    let delivery = item(socket, "pub struct PendingDelivery {");
    assert!(delivery.contains("pub socket: ResourceRef"));
    assert!(delivery.contains("pub message: SocketMessage"));

    let framed = item(socket, "    FramedHttp {");
    assert!(framed.contains("parsed: HttpParsed"));
    assert!(!framed.contains("Term"));
    assert!(!framed.contains("OffHeapTerm"));
}

#[test]
fn selected_builder_is_bounded_without_a_total_message_cap() {
    let http = include_str!("../../dreamvm-resources/src/http_delivery.rs");
    assert!(http.contains("pub const HTTP_CHARLIST_CELLS_PER_SLICE: usize = 256"));
    let builder = item(http, "pub struct SelectedDeferredHttpMessageBuilder {");
    for required in [
        "parsed: HttpParsed",
        "socket: ResourceRef",
        "current: Option<ExecutionWord>",
        "built: Vec<ExecutionWord>",
    ] {
        assert!(
            builder.contains(required),
            "missing selected field {required}"
        );
    }
    for forbidden in ["Term,", "OffHeapTerm", "max_message", "truncate"] {
        assert!(
            !builder.contains(forbidden),
            "selected builder regained forbidden authority {forbidden}"
        );
    }

    let prepare = item(http, "    fn prepare_plan(&self)");
    assert!(prepare.contains("HTTP_CHARLIST_CELLS_PER_SLICE"));
    assert!(prepare.contains("DeferredMessageBuildDisposition::Yielded"));
    assert!(prepare.contains("prepare_complete"));
    assert!(!prepare.contains("while"));
}

#[test]
fn selected_http_bin_uses_rootless_destination_builds() {
    let http = include_str!("../../dreamvm-resources/src/http_delivery.rs");
    let data = item(http, "pub fn prepare_selected_http_bin_message_plan(");
    for required in [
        "PreparedTermBuildPlan::build(0",
        "builder.binary(OwnedBinaryBytes::from_vec",
        "selected_http_payload",
        "builder.resource(socket)",
        "builder.select_result(message)",
    ] {
        assert!(data.contains(required), "missing http_bin law {required}");
    }
    for forbidden in ["Term::", "OffHeapTerm", "ExecutionWord"] {
        assert!(
            !data.contains(forbidden),
            "http_bin plan regained forbidden authority {forbidden}",
        );
    }

    let passive = item(http, "pub fn prepare_selected_http_passive_plan(");
    assert!(passive.contains("PreparedTermBuildPlan::build(0"));
    assert!(passive.contains("builder.resource(socket)"));
    assert!(passive.contains("builder.select_result(message)"));
}

#[test]
fn placeholder_and_partial_roots_survive_every_precommit_retry() {
    let process = include_str!("../../dreamvm-process/src/process.rs");
    let install = item(
        process,
        "pub fn try_push_selected_deferred_message_builder(",
    );
    let reserve_signal = install
        .find("try_reserve_deferred_message_signal")
        .expect("placeholder capacity is reserved");
    let reserve_builder = install
        .find("deferred_message_builders.try_reserve(1)")
        .expect("builder holder capacity is reserved");
    let insert_builder = install
        .find("deferred_message_builders.insert")
        .expect("builder is installed");
    let publish_signal = install
        .find("push_signal(Signal::DeferredMessage")
        .expect("placeholder is published");
    assert!(reserve_signal < reserve_builder);
    assert!(reserve_builder < insert_builder);
    assert!(insert_builder < publish_signal);

    let inventory = include_str!("../src/root_inventory.rs");
    let drive = item(inventory, "fn drive_deferred_message_slice(");
    let prepare = drive
        .find("prepare_selected_deferred_message_builder")
        .expect("builder remains in its holder during preparation");
    let reserve = drive
        .find("reserve_deferred_message_publication")
        .expect("final mailbox seats are reserved before mutation");
    let build = drive
        .find("build_deferred_message_slice(")
        .expect("bounded heap build follows reservation");
    let cancel = drive
        .find("cancel_deferred_message_publication")
        .expect("a failed build cancels only the final seat reservation");
    let publish = drive
        .find("publish_deferred_messages")
        .expect("publication is the complete terminal");
    let finish = drive
        .find("finish_selected_deferred_message_builder")
        .expect("the holder retires after publication");
    assert!(prepare < reserve && reserve < build);
    assert!(build < cancel && cancel < publish && publish < finish);
    assert!(!drive.contains("take_next_deferred_message_signal"));
}

#[test]
fn selected_http_admission_returns_refusal_without_panicking_or_publishing() {
    let kernel = include_str!("../src/process_kernel.rs");
    let admission = item(kernel, "pub(crate) fn install_selected_http_delivery(");
    for required in [
        ") -> SelectedSocketDataAdmission",
        "SelectedDeferredHttpMessageBuilder::try_new",
        "try_push_selected_deferred_message_builder",
        "SelectedSocketDataAdmission::Absent",
        "SelectedSocketDataAdmission::Retry",
        "SelectedSocketDataAdmission::Installed",
    ] {
        assert!(
            admission.contains(required),
            "missing selected HTTP refusal law {required}"
        );
    }
    for forbidden in [
        "active HTTP builder scratch allocation failed",
        "active HTTP placeholder allocation failed",
        "unwrap_or_else(|_| panic!",
    ] {
        assert!(
            !admission.contains(forbidden),
            "selected HTTP admission regained fatal refusal {forbidden}"
        );
    }

    let prepare = admission
        .find("SelectedDeferredHttpMessageBuilder::try_new")
        .expect("builder scratch is prepared first");
    let placeholder = admission
        .find("try_push_selected_deferred_message_builder")
        .expect("placeholder is admitted after scratch preparation");
    let installed = admission
        .rfind("SelectedSocketDataAdmission::Installed")
        .expect("success is reported only after placeholder admission");
    assert!(prepare < placeholder && placeholder < installed);
}

#[test]
fn selected_http_refusal_restores_the_claimed_fifo_head() {
    let drain = include_str!("../src/run_loop/drain.rs");
    let ingress = item(drain, "pub(crate) fn deliver_async_io_messages(&mut self)");
    let http = ingress
        .find("install_selected_http_delivery")
        .expect("selected HTTP ingress is live");
    let http_bin = ingress
        .find("prepare_selected_http_bin_message_plan")
        .expect("selected http_bin ingress follows list-mode HTTP");
    let selected = &ingress[http..http_bin];
    for required in [
        "parsed.clone()",
        "delivery.socket.clone()",
        "SelectedSocketDataAdmission::Installed",
        "SelectedSocketDataAdmission::Absent",
        "SelectedSocketDataAdmission::Retry",
        "socket_deliveries.restore_front(delivery)",
        "pending_selected_socket_deliveries = Some(socket_deliveries)",
        "break;",
    ] {
        assert!(
            selected.contains(required),
            "missing selected HTTP FIFO refusal law {required}"
        );
    }
    let install = selected
        .find("install_selected_http_delivery")
        .expect("destination admission is attempted");
    let restore = selected
        .find("socket_deliveries.restore_front(delivery)")
        .expect("the claimed head is restored");
    let retain = selected
        .find("pending_selected_socket_deliveries = Some(socket_deliveries)")
        .expect("the untouched suffix remains scheduler-owned");
    assert!(install < restore && restore < retain);
}

#[test]
fn final_publication_replaces_one_placeholder_with_one_or_two_messages() {
    let inbox = include_str!("../../dreamvm-process/src/inbox.rs");
    let reserve = item(inbox, "pub fn reserve_deferred_message_publication(");
    assert!(reserve.contains("if !(1..=2).contains(&message_count)"));
    assert!(reserve.contains("checked_add(message_count, message_count)"));
    assert!(reserve.contains("checked_add(u64::from(message_count > 1))"));
    assert!(reserve.contains("entries.try_reserve(message_count - 1)"));

    let publish = item(inbox, "pub fn publish_deferred_messages(");
    let replace = publish
        .find("self.entries[reservation.index] = InboxEntry::Message")
        .expect("the first result replaces the placeholder");
    let insert = publish
        .find("self.entries.insert(")
        .expect("the optional passive result remains adjacent");
    let finish = publish
        .find("reservation.reservation.finish()")
        .expect("exclusive publication retires last");
    assert!(replace < insert && insert < finish);
}

#[test]
fn one_service_driver_covers_beam_taskless_and_rust_host_owners() {
    let kernel = include_str!("../src/process_kernel.rs");
    let drive = item(kernel, "fn drive_selected_deferred_message(");
    for required in [
        "with_active_beam",
        "with_taskless_gc_scope",
        "with_rust_host_gc_scope",
        "RunningRootInventory::new",
        "RustHostRootInventory::new",
        "drive_deferred_message_slice",
    ] {
        assert!(drive.contains(required), "missing owner route {required}");
    }

    let service = item(kernel, "fn drain_native_process_signals_with_service(");
    assert!(service.contains("drive_selected_deferred_message"));
    assert!(service.contains("DeferredMessageSliceOutcome::Retry => break"));
    assert!(service.contains("DeferredMessageSliceOutcome::Yielded"));
    assert!(service.contains("DeferredMessageSliceOutcome::Installed"));

    let drain = include_str!("../src/run_loop/drain.rs");
    let ingress = item(drain, "pub(crate) fn deliver_async_io_messages(&mut self)");
    let selected = ingress
        .find("install_selected_http_delivery")
        .expect("typed selected ingress is live");
    let selected_binary = ingress
        .find("prepare_selected_http_bin_message_plan")
        .expect("typed selected http_bin ingress is live");
    let legacy = ingress
        .find("DeferredHttpMessageBuilder::new")
        .expect("default ingress remains available");
    assert!(selected < selected_binary && selected_binary < legacy);
    assert!(ingress[..legacy].contains("term-heap-kernel-migration"));
    let binary_ingress = &ingress[selected_binary..legacy];
    let prepare_passive = binary_ingress
        .find("prepare_selected_http_passive_plan")
        .expect("the optional passive plan is prepared before publication");
    let publish_data = binary_ingress
        .find("publish_selected_message_build_plan(&owner, data")
        .expect("data uses common destination publication");
    let publish_passive = binary_ingress
        .rfind("publish_selected_message_build_plan(&owner, passive")
        .expect("passive uses common destination publication");
    assert!(prepare_passive < publish_data && publish_data < publish_passive);
    assert!(!binary_ingress.contains("message_term"));
    assert!(!binary_ingress.contains("deliver_to_mailbox"));
}

#[test]
fn selected_http_never_reenters_the_legacy_interpreter_builder() {
    let interp = include_str!("../../dreamvm-interp/src/lib.rs");
    assert!(interp.contains(
        "#[cfg(not(feature = \"term-heap-kernel-migration\"))]\n    #[doc(hidden)]\n    #[error(\"deferred mailbox message build yielded"
    ));

    let finish = item(interp, "fn finish_deferred_message_yield(");
    assert!(finish.contains(
        "#[cfg(not(feature = \"term-heap-kernel-migration\"))]\n            Err(InterpError::DeferredMessageBuildYielded"
    ));

    let containment = item(interp, "fn contain_inline_apply_control<");
    assert!(containment.contains(
        "#[cfg(not(feature = \"term-heap-kernel-migration\"))]\n        InterpError::DeferredMessageBuildYielded"
    ));

    let selected_drain = item(
        interp,
        "#[cfg(feature = \"term-heap-kernel-migration\")]\nfn drain_signals(",
    );
    assert!(selected_drain.contains("InterpError::ResidentSignalServiceBoundary"));
    assert!(!selected_drain.contains("DeferredMessageBuildYielded"));

    let legacy_drain = interp
        .find("#[cfg(not(feature = \"term-heap-kernel-migration\"))]\nfn drain_signals_inner(")
        .expect("legacy builder consumer remains default-only");
    let legacy_builder = interp
        .find("resume_deferred_message_builder(caller_erl_pid, id)")
        .expect("default interpreter retains deferred-builder service");
    assert!(legacy_drain < legacy_builder);
}

#[test]
fn real_active_and_passive_http_oracle_remains_pinned() {
    let oracle = include_str!("../../dreamvm-cli/tests/dream_inet_http_active_diff.rs");
    for required in [
        "fn active_http_delivery_matches_otp()",
        "{packet, http}",
        "{packet, http_bin}",
        "{active, ActiveN}",
        "http_bin_long_active_n",
        "tcp_passive",
        "lists:duplicate(1536, $x)",
        "lists:duplicate(1543, $v)",
        "assert_eq!(\n        otp, dream",
    ] {
        assert!(
            oracle.contains(required),
            "missing real oracle law {required}"
        );
    }
}
