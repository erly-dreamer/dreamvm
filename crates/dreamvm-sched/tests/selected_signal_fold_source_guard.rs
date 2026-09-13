//! Source laws for the selected arrival-ordered signal fold.

fn rust_item<'source>(source: &'source str, marker: &str) -> &'source str {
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
fn selected_signal_fold_retains_one_rooted_source_until_its_terminal() {
    let process = include_str!("../../dreamvm-process/src/process.rs");
    let admission = rust_item(process, "pub fn admit_next_resident_signal_fold(");
    for required in [
        "next_signal_is_resident_fold_candidate",
        "install_resident_signal_fold_placeholder",
        "ResidentSignalFoldHolder { request, signal }",
    ] {
        assert!(
            admission.contains(required),
            "missing admission law: {required}"
        );
    }

    let roots = rust_item(process, "pub fn visit_execution_roots_mut<");
    assert!(roots.contains("ProcessExecutionRootKind::ResidentSignalFold"));
    assert!(roots.contains("holder.visit_roots_mut"));
}

#[test]
fn selected_signal_fold_reserves_before_build_and_publishes_once() {
    let inventory = include_str!("../src/root_inventory.rs");
    let drive = rust_item(inventory, "fn drive_resident_signal_fold_slice<");
    let reserve = drive
        .find("reserve_resident_signal_fold_publication")
        .expect("publication is reserved");
    let build = drive
        .find("build_deferred_message_slice")
        .expect("the bounded build is driven");
    let publish = drive
        .find("publish_resident_signal_fold")
        .expect("the exact terminal publishes");
    assert!(reserve < build && build < publish);
    assert!(drive.contains("cancel_resident_signal_fold_publication"));
    for forbidden in ["Term::", "OffHeapTerm", ".into_term()"] {
        assert!(
            !drive.contains(forbidden),
            "the selected fold rebuilt a raw source: {forbidden}"
        );
    }
}

#[test]
fn selected_drain_uses_the_fold_before_taking_rootless_control_signals() {
    let kernel = include_str!("../src/process_kernel.rs");
    let drain = rust_item(kernel, "fn drain_native_process_signals_with_service(");
    let fold = drain
        .find("drive_next_selected_signal_fold")
        .expect("the selected owner fold is driven");
    let take = drain
        .find("dreamvm_process::Process::next_signal")
        .expect("the rootless control tail remains");
    assert!(fold < take);
    for variant in [
        "Signal::Down { .. }",
        "Signal::PortExit { .. }",
        "Signal::AliasMsg { .. }",
        "Signal::ResidentSignalFold { .. }",
    ] {
        assert!(
            drain.contains(variant),
            "missing unreachable root guard: {variant}"
        );
    }
    assert!(drain.contains("only direct kill bypasses the selected arrival-ordered fold"));
}

#[test]
fn general_service_settles_a_waiting_resident_signal_before_wake() {
    let drain = include_str!("../src/run_loop/drain.rs");
    let wake = rust_item(drain, "fn finish_drained_resident_signal_wakeup(");
    let waiting = wake
        .find("service_authority\n            && status == ProcessStatus::Waiting")
        .expect("General service recognizes a Waiting resident signal boundary");
    let pending = wake[waiting..]
        .find("dreamvm_process::Process::has_pending_signals")
        .map(|offset| waiting + offset)
        .expect("the boundary observes the resident Inbox prefix");
    let fold = wake[pending..]
        .find("match self.fold_parked_signals(pid)")
        .map(|offset| pending + offset)
        .expect("the same service owns the selected signal fold");
    let status = wake[fold..]
        .find("match status")
        .map(|offset| fold + offset)
        .expect("status wake policy follows signal settlement");
    assert!(waiting < pending && pending < fold && fold < status);
    assert!(wake[status..].contains("ProcessStatus::TrapWaiting"));
}
