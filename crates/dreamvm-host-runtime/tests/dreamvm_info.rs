//! `dreamvm:build_info/0` and `dreamvm:resource_info/0,1` on the SDK host VM.
//!
//! The `dreamvm_info_contract` module is real bytecode that calls the public
//! functions, so the test covers the path BEAM code takes: the call is
//! resolved against the registered BIFs even though `dreamvm` is also a loaded
//! Erlang support module.

#![cfg(feature = "beam")]

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc;
use std::time::Duration;

use dreamvm_host_runtime::{Delivery, ProcessSpec, ShutdownOutcome, Vm, VmConfig};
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

/// An import the loaded contract module does not export, so `native_info/1`
/// reports it as dangling.
#[dreamvm_nif::beam_module("dreamvm_info_contract")]
mod contract_imports {
    #[import]
    pub fn not_exported(value: i64) -> i64;
}

fn boot() -> Vm {
    boot_with(VmConfig::new())
}

fn boot_with(config: VmConfig) -> Vm {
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
        config.with_beam_bytes(include_bytes!("../fixtures/dreamvm_info_contract.beam").to_vec()),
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

fn pool_info(vm: &Vm) -> (i64, i64) {
    vm.node()
        .eval_blocking(
            "dreamvm_info_contract",
            "blocking_pool_info",
            &[] as &[i64],
            TIMEOUT,
        )
        .expect("probe runs")
}

#[test]
fn blocking_pool_info_counts_the_thread_homes_that_hold_permits() {
    let vm = boot_with(VmConfig::new().thread_ceiling(3));
    assert_eq!(pool_info(&vm), (0, 3), "an idle VM holds no permit");

    // A Thread home holds its permit until its body returns.
    let (ready_tx, ready) = mpsc::channel();
    let holder = vm
        .node()
        .spawn_process_blocking(ProcessSpec::thread(move |mut ctx| {
            ctx.ready();
            let _ = ready_tx.send(());
            while !matches!(ctx.recv::<String>(), Some(Delivery::Info(stop)) if stop == "stop") {}
            Ok(())
        }))
        .expect("thread home starts");
    ready.recv_timeout(TIMEOUT).expect("thread home is running");
    assert_eq!(pool_info(&vm), (1, 3));

    holder
        .send_blocking("stop".to_owned())
        .expect("stop the thread home");
    let deadline = std::time::Instant::now() + TIMEOUT;
    while pool_info(&vm).0 != 0 {
        assert!(
            std::time::Instant::now() < deadline,
            "the permit is released"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

#[test]
fn native_info_reports_a_served_nif_package() {
    let otp = dreamvm_test::toolchain::OtpInstallation::discover().expect("pinned OTP");
    let vm = boot_with(VmConfig::new().library_dir(otp.root().join("lib")));
    let thread = vm
        .node()
        .spawn_process_blocking(ProcessSpec::thread(move |mut ctx| {
            ctx.ready();
            while !matches!(ctx.recv::<String>(), Some(Delivery::Info(stop)) if stop == "stop") {}
            Ok(())
        }))
        .expect("thread home starts");
    let result = probe_with(&vm, "native_info_crypto_interception", &thread.pid());
    let _ = thread.send_blocking("stop".to_owned());
    let _ = thread.wait_blocking();
    assert_eq!(result, "ok");
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

fn probe_with<A: dreamvm_nif::core_codec::BeamEncode>(vm: &Vm, function: &str, arg: &A) -> String {
    vm.node()
        .eval_blocking(
            "dreamvm_info_contract",
            function,
            std::slice::from_ref(arg),
            TIMEOUT,
        )
        .expect("probe runs")
}

#[test]
fn native_info_describes_native_processes() {
    let vm = boot();
    let node = vm.node();
    let (ready_tx, ready) = mpsc::channel();
    let mut fibers = Vec::new();
    // Enough fibers to need a second page, plus one thread home.
    for _ in 0..300 {
        let ready_tx = ready_tx.clone();
        fibers.push(
            node.spawn_process_blocking(ProcessSpec::fiber(move |fiber| {
                let _ = ready_tx.send(());
                // Any delivery releases the fiber.
                let _ = fiber.recv::<String>();
                Ok(())
            }))
            .expect("fiber starts"),
        );
    }
    let thread = node
        .spawn_process_blocking(ProcessSpec::thread(move |mut ctx| {
            ctx.ready();
            while !matches!(ctx.recv::<String>(), Some(Delivery::Info(stop)) if stop == "stop") {}
            Ok(())
        }))
        .expect("thread home starts");
    for _ in 0..300 {
        ready.recv_timeout(TIMEOUT).expect("fiber is running");
    }

    let results = [
        probe_with(&vm, "native_info_fiber", &fibers[0].pid()),
        probe_with(&vm, "native_info_fiber", &fibers[299].pid()),
        probe_with(&vm, "native_info_thread", &thread.pid()),
        probe_with(&vm, "native_info_diagnostics", &thread.pid()),
        probe_with(&vm, "native_info_paging", &301_i64),
        probe(&vm, "native_info_beam"),
        probe(&vm, "native_info_badarg"),
    ];

    // Release every native process before asserting: a failed assertion would
    // otherwise leave them running and hang the VM's drop.
    for fiber in &fibers {
        let _ = fiber.send_blocking("stop".to_owned());
    }
    let _ = thread.send_blocking("stop".to_owned());
    // Let every native process finish before the VM stops.
    let deadline = std::time::Instant::now() + TIMEOUT;
    while probe(&vm, "native_info_idle") != "ok" && std::time::Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    let stopped = vm.stop_blocking();
    assert_eq!(results, ["ok"; 7]);
    assert_eq!(stopped, ShutdownOutcome::Drained);
}
