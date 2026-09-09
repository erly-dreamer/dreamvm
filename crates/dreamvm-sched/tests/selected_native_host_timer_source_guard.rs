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
fn selected_timer_cleanup_covers_every_owner_state_and_both_terminals() {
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
    assert_eq!(
        kernel
            .matches("self.retire_selected_native_timers_for(&pid, prepared.directory);")
            .count(),
        2,
        "ordinary and contained resident terminals retire native timer owners"
    );
    assert!(kernel.contains("self.forget_selected_native_timer_owner(&timer_ref);"));
    assert!(kernel.contains("for timer in std::mem::take(&mut self.selected_native_timer_owners)"));
}
