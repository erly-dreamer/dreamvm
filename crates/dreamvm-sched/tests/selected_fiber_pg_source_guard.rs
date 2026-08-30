//! Source guards for the selected native-fiber PG subscription vertical.

use std::fs;
use std::path::{Path, PathBuf};

fn read(path: impl AsRef<Path>) -> String {
    fs::read_to_string(path.as_ref())
        .unwrap_or_else(|error| panic!("failed to read {}: {error}", path.as_ref().display()))
}

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("dreamvm-sched remains below <workspace>/crates")
        .to_path_buf()
}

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

fn position(source: &str, marker: &str) -> usize {
    source
        .find(marker)
        .unwrap_or_else(|| panic!("missing PG vertical step: {marker}"))
}

#[test]
fn selected_pg_producer_arms_before_the_destination_recipe() {
    let root = workspace_root();
    let handle = read(root.join("crates/dreamvm-fiber/src/handle.rs"));
    let selected = &handle[position(&handle, "/// Selected pg subscription")..];
    let monitor = rust_item(selected, "pub fn pg_monitor(");

    let arm = position(monitor, "self.arm_pg_mask()");
    let encode = position(monitor, "prepare_encode_recipe((");
    let call = position(monitor, "self.gen_call_owned(Dest::Name(scope)");
    let decode = position(monitor, "self.decode_owned(reply)");
    assert!(arm < encode && encode < call && call < decode);
    for forbidden in ["Term::", "OffHeapTerm", "from_raw", "into_term"] {
        assert!(
            !monitor.contains(forbidden),
            "selected PG producer retains legacy authority: {forbidden}"
        );
    }

    let arm_mask = rust_item(&handle, "fn arm_pg_mask(");
    let desire = position(arm_mask, "record_desire(Desire::ArmPgMask)");
    let suspend = position(arm_mask, "self.yielder.suspend(())");
    let install = position(
        arm_mask,
        "self.kernel_mask = self.kernel_mask.with(KernelMask::PG)",
    );
    assert!(desire < suspend && suspend < install);
    assert!(arm_mask.contains("Resume::EffectDone"));
}

#[test]
fn scheduler_arms_the_resident_mask_before_acknowledging_the_fiber() {
    let root = workspace_root();
    let drain = read(root.join("crates/dreamvm-sched/src/run_loop/drain.rs"));
    let start = position(&drain, "Desire::ArmPgMask => {");
    let end = start + position(&drain[start..], "Desire::MonitorNodes => {");
    let arm = &drain[start..end];
    let resident = position(
        arm,
        "proc.flags.arm_kernel(dreamvm_process::KernelMask::PG)",
    );
    let reply = position(
        arm,
        "proc.set_fiber_park(FiberPark::Deliver(FiberDeliver::EffectDone))",
    );
    assert!(resident < reply);
    for forbidden in ["Term", "OffHeapTerm", "ExecutionWord", "MailboxAwait"] {
        assert!(
            !arm.contains(forbidden),
            "PG mask acknowledgement reaches legacy state: {forbidden}"
        );
    }
}

#[test]
fn selected_delivery_classifies_pg_from_one_owned_source() {
    let root = workspace_root();
    let delivery = read(root.join("crates/dreamvm-messaging/src/selected_delivery.rs"));
    for required in [
        "KernelMask::PG",
        "DraftKind::PgJoin",
        "DraftKind::PgLeave",
        "OwnedTermRolePath::root()",
        "select_same_backing_roles",
    ] {
        assert!(
            delivery.contains(required),
            "missing PG decode law: {required}"
        );
    }
    for forbidden in ["OffHeapTerm", "TermRef", "DecodeRef", "from_raw"] {
        assert!(
            !delivery.contains(forbidden),
            "selected PG decode retains legacy authority: {forbidden}"
        );
    }
}

#[test]
fn real_scheduler_oracle_pins_the_otp_subscription_and_join_delta() {
    let root = workspace_root();
    let oracle = read(root.join("crates/dreamvm-sched/tests/fiber_effects.rs"));
    let fixture = rust_item(
        &oracle,
        "fn fiber_pg_monitor_subscribes_and_classifies_a_join_delta()",
    );
    for required in [
        "pg_monitor(scope_b, group_b, Timeout::infinity())",
        "\"$gen_call\"",
        "\"subscribe\"",
        "\"group\"",
        "Delivery::PgJoin",
        "the fiber must complete",
    ] {
        assert!(
            fixture.contains(required),
            "real PG oracle lost OTP evidence: {required}"
        );
    }
}
