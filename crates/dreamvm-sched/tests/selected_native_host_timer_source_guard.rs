//! Guards the selected native-host timer ownership boundary.
//!
//! The selected path carries a move-only semantic source to the scheduler,
//! prepares it at the HostOp FIFO head, and publishes an already-owned payload
//! to the timer wheel. Process disappearance and shutdown must retire every
//! in-flight, prepared, and published owner without reconstructing a raw term.

fn production(source: &'static str, marker: &str) -> &'static str {
    source
        .split_once(marker)
        .map_or(source, |(source, _)| source)
}

fn item_body<'a>(source: &'a str, marker: &str) -> &'a str {
    let start = source
        .find(marker)
        .unwrap_or_else(|| panic!("missing source marker {marker:?}"));
    let open = source[start..]
        .find('{')
        .map(|offset| start + offset)
        .unwrap_or_else(|| panic!("source marker {marker:?} has no body"));
    let mut depth = 0usize;
    for (offset, byte) in source.as_bytes()[open..].iter().copied().enumerate() {
        match byte {
            b'{' => depth += 1,
            b'}' => {
                depth -= 1;
                if depth == 0 {
                    return &source[start..=open + offset];
                }
            }
            _ => {}
        }
    }
    panic!("source marker {marker:?} has an unterminated body")
}

fn assert_destination_precedes_timer_authority(source: &str, marker: &str) {
    let body = item_body(source, marker);
    let destination = body
        .find("timer_dest_to_selected(")
        .unwrap_or_else(|| panic!("{marker:?} converts its destination"));
    for later in [
        "fresh_process_ref(",
        "SelectedHostSendSource::from_typed(",
        "send_selected_native_timer_source(",
    ] {
        let later = body
            .find(later)
            .unwrap_or_else(|| panic!("{marker:?} retains {later}"));
        assert!(
            destination < later,
            "{marker:?} must reject its destination before {later}"
        );
    }
}

#[test]
fn selected_timer_ingress_uses_one_move_only_source_and_scalar_destination() {
    let host_op = production(
        include_str!("../../dreamvm-node-substrate/src/host_op.rs"),
        "\n#[cfg(test)]\nmod tests {",
    );
    for required in [
        "pub enum SelectedNativeTimerDestination",
        "ArmNativeTimerSource {",
        "source: SelectedHostSendSource",
        "destination: SelectedNativeTimerDestination",
        "send_selected_native_timer_source(",
        "Err(source)",
    ] {
        assert!(
            host_op.contains(required),
            "selected ingress retains {required}"
        );
    }
    for raw_variant in [
        "    ArmNativeTimer {",
        "    CommitNativeTimer {",
        "    CancelNativeTimer {",
        "    ReadNativeTimer {",
    ] {
        let index = host_op
            .find(raw_variant)
            .unwrap_or_else(|| panic!("default timer authority retains {raw_variant}"));
        let prefix = &host_op[..index];
        assert!(
            prefix.ends_with("#[cfg(not(feature = \"term-heap-kernel-migration\"))]\n"),
            "raw timer variant is absent from the selected HostOp"
        );
    }
}

#[test]
fn selected_timer_producers_never_reconstruct_a_raw_term() {
    let tier = include_str!("../../dreamvm-host-runtime/src/process_tier.rs");
    let raw = include_str!("../../dreamvm-host-runtime/src/raw_gen_server.rs");
    let typed = include_str!("../../dreamvm-host-runtime/src/typed_gen_server.rs");
    for source in [tier, raw, typed] {
        assert!(source.contains("send_selected_native_timer_source("));
        assert!(source.contains("SelectedHostSendSource::from_"));
    }
    assert!(tier.contains("timer_dest_to_selected("));
    assert!(raw.contains("SelectedNativeTimerDestination"));
    assert!(typed.contains("timer_dest_to_selected("));
}

#[test]
fn selected_timer_rejects_aliases_before_creating_any_authority() {
    let tier = include_str!("../../dreamvm-host-runtime/src/process_tier.rs");
    let typed = include_str!("../../dreamvm-host-runtime/src/typed_gen_server.rs");
    let destination = item_body(tier, "pub(crate) fn timer_dest_to_selected(");

    assert!(
        destination.contains("Dest::Alias(_) => Err(ProcessEffectError::UnroutableDestination)")
    );
    assert!(!destination.contains("_ =>"));
    for forbidden in [
        "SelectedNativeTimerDestination::Alias",
        "fresh_process_ref(",
        "ProcessEffectAck::channel()",
        "SelectedHostSendSource",
        "send_selected_native_timer_source(",
    ] {
        assert!(
            !destination.contains(forbidden),
            "selected timer destination rejection retained {forbidden}"
        );
    }

    let async_context = item_body(tier, "impl AsyncCtx");
    assert_destination_precedes_timer_authority(async_context, "async fn arm_timer<T>(");
    let thread_context = item_body(tier, "impl ThreadCtx");
    assert_destination_precedes_timer_authority(thread_context, "fn arm_timer<T>(");
    for (context, marker) in [
        (async_context, "async fn arm_timer<T>("),
        (thread_context, "fn arm_timer<T>("),
    ] {
        let timer = item_body(context, marker);
        let destination = timer
            .find("timer_dest_to_selected(")
            .expect("selected process-home timer converts its destination");
        let acknowledgement = timer
            .find("ProcessEffectAck::channel()")
            .expect("selected process-home timer creates an acknowledgement");
        assert!(destination < acknowledgement);
    }
    let service_context = item_body(typed, "impl<'a> ServiceContext<'a>");
    assert_destination_precedes_timer_authority(service_context, "fn arm_timer<T>(");

    let host_op = include_str!("../../dreamvm-node-substrate/src/host_op.rs");
    let destination_type = item_body(host_op, "pub enum SelectedNativeTimerDestination");
    assert!(destination_type.contains("Pid(Pid)"));
    assert!(destination_type.contains("Name(Atom)"));
    assert!(!destination_type.contains("Alias"));
}

#[test]
fn selected_timer_fifo_reserves_before_publication_and_commits_once() {
    let kernel = production(
        include_str!("../src/process_kernel.rs"),
        "\n#[cfg(test)]\nmod tests {",
    );
    let settle = kernel
        .split_once("    fn settle_selected_native_timer(")
        .expect("selected timer settlement exists")
        .1
        .split_once("    pub(crate) fn commit_selected_native_timer(")
        .expect("selected timer commit follows settlement")
        .0;
    let owner_reserve = settle
        .find("self.selected_native_timer_owners.try_reserve(1)")
        .expect("owner metadata capacity is reserved");
    let wheel_reserve = settle
        .find("self.state.reserve_selected_timer_insertion()")
        .expect("wheel capacity is reserved");
    let wheel_commit = settle
        .find(".commit_selected_timer(")
        .expect("reserved timer is committed");
    assert!(owner_reserve < wheel_commit);
    assert!(wheel_reserve < wheel_commit);
    assert!(settle.contains("state: PendingSelectedOffVmSendState::Owned(payload)"));

    let drain = include_str!("../src/run_loop/drain.rs");
    for required in [
        "ResidentHostOp::ArmNativeTimerSource",
        "accept_selected_native_timer_source(",
        "commit_selected_native_timer(subject, generation, ref_)",
        "access_selected_native_timer(subject, generation, ref_, true, ack)",
    ] {
        assert!(
            drain.contains(required),
            "selected drain retains {required}"
        );
    }
}

#[test]
fn selected_timer_cleanup_covers_every_owner_state_and_every_terminal() {
    let kernel = production(
        include_str!("../src/process_kernel.rs"),
        "\n#[cfg(test)]\nmod tests {",
    );
    let retire = kernel
        .split_once("    fn retire_selected_native_timers_for(")
        .expect("selected timer retirement exists")
        .1
        .split_once("    fn settle_selected_off_vm_send(")
        .expect("timer retirement is purpose-bounded")
        .0;
    for required in [
        "pending_selected_off_vm_send",
        "prepared_selected_native_timers",
        ".retain(|timer| timer.owner != *owner || timer.generation != generation)",
        "selected_native_timer_owners",
        "access_native_timer(&timer.timer_ref, true)",
        "retire_panic_contained",
    ] {
        assert!(retire.contains(required), "retirement retains {required}");
    }
    let retire_call = "self.retire_selected_native_timers_for(&pid, prepared.directory);";
    for (marker, terminal) in [
        (
            "fn finish_selected_halt_terminal(",
            "VM-halt resident terminal",
        ),
        (
            "pub(crate) fn finish_contained_prepared_selected_resident_terminal(",
            "contained resident terminal",
        ),
        (
            "pub(crate) fn finish_prepared_selected_resident_terminal(",
            "ordinary resident terminal",
        ),
    ] {
        assert_eq!(
            item_body(kernel, marker).matches(retire_call).count(),
            1,
            "{terminal} retires its native timer owners exactly once"
        );
    }
    assert_eq!(
        kernel.matches(retire_call).count(),
        3,
        "only the three physical resident terminals retire native timer owners"
    );
    assert!(kernel.contains("self.forget_selected_native_timer_owner(&timer_ref);"));
    assert!(kernel.contains("for timer in std::mem::take(&mut self.selected_native_timer_owners)"));
}
