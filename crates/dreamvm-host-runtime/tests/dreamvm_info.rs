//! `dreamvm:build_info/0` and `dreamvm:resource_info/0,1` on the SDK host VM.
//!
//! The `dreamvm_info_contract` module is real bytecode that calls the public
//! functions, so the test covers the path BEAM code takes: the call is
//! resolved against the registered BIFs even though `dreamvm` is also a loaded
//! Erlang support module.

#![cfg(feature = "beam")]

use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use dreamvm_host_runtime::{ShutdownOutcome, Vm, VmConfig};
use dreamvm_resources::{ApplicationBuildInfo, BuildInfo, NativeCrate, ResourceTypeInfo};

static LIVE_PROBE_A: AtomicUsize = AtomicUsize::new(0);
static LIVE_PROBE_B: AtomicUsize = AtomicUsize::new(0);

// Two Rust types may share one label; their counts are added.
inventory::submit! {
    ResourceTypeInfo { name: "info_probe", live: || LIVE_PROBE_A.load(Ordering::Relaxed) }
}
inventory::submit! {
    ResourceTypeInfo { name: "info_probe", live: || LIVE_PROBE_B.load(Ordering::Relaxed) }
}
// A registered type with no live instance stays in the map at zero.
inventory::submit! {
    ResourceTypeInfo { name: "info_idle", live: || 0 }
}

const TIMEOUT: Duration = Duration::from_secs(5);

fn boot() -> Vm {
    dreamvm_resources::set_build_info(BuildInfo {
        runtime_profile: "otp".into(),
        otp_archive_sha256: Some("otp-sha".into()),
        elixir_archive_sha256: None,
        rust_target: "x86_64-unknown-linux-gnu".into(),
        manifest_sha256: "manifest-sha".into(),
        lockfile_sha256: "lock-sha".into(),
        applications: vec![ApplicationBuildInfo {
            name: "probe".into(),
            version: "1.0.0".into(),
            sha256: "app-sha".into(),
        }],
        application_bundle_sha256: Some("bundle-sha".into()),
        natives: vec![NativeCrate {
            name: "ex_native".into(),
            source: "1.3.0".into(),
            rustler_shim: true,
        }],
    });
    Vm::start_blocking(
        VmConfig::new()
            .with_beam_bytes(include_bytes!("../fixtures/dreamvm_info_contract.beam").to_vec()),
    )
    .expect("VM boots with the info contract fixture")
}

fn probe(vm: &Vm, function: &str) -> String {
    vm.node()
        .eval_blocking("dreamvm_info_contract", function, &[] as &[i64], TIMEOUT)
        .expect("probe runs")
}

#[test]
fn build_info_reports_the_stamped_provenance() {
    let vm = boot();
    assert_eq!(probe(&vm, "build_info"), "ok");
    assert_eq!(probe(&vm, "build_info_dynamic"), "ok");
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

#[test]
fn resource_info_reports_live_counts_by_label() {
    let vm = boot();
    LIVE_PROBE_A.store(3, Ordering::Relaxed);
    LIVE_PROBE_B.store(4, Ordering::Relaxed);
    assert_eq!(probe(&vm, "resource_info"), "ok");
    assert_eq!(probe(&vm, "resource_info_one"), "ok");
    assert_eq!(probe(&vm, "resource_info_badarg"), "ok");
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}
