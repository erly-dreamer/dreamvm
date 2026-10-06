//! The `public_key` OS CA cache belongs to one VM.
//!
//! Two persistent schedulers remain live while calls are interleaved. This
//! catches a process-wide cache: clearing VM B after VM A loads would return
//! `true`, and VM A's subsequent clear would return `false`.

use dreamvm::Vm;
use dreamvm_host_runtime::{SchedulerRuntime, ShutdownOutcome};
use dreamvm_test_fixtures::fixture_bytes;
use erly_symbols::Atom;
use std::time::Duration;
use std::{fs, io::Write};

fn boot() -> SchedulerRuntime {
    let mut vm = Vm::new();
    // Captured-function spawn and library calls execute their genuine OTP wrappers.
    let otp =
        dreamvm_test_toolchain::OtpInstallation::discover().expect("pinned OTP must be installed");
    vm.configure_code_path(dreamvm::CodePath::from_dirs(
        otp.ebin_dirs().expect("pinned OTP code path"),
    ));
    vm.load_bytes(fixture_bytes("cacerts_vm_isolation_probe"))
        .expect("load CA-cache probe");
    SchedulerRuntime::spawn(
        vm.build_persistent_scheduler()
            .expect("scheduler seed activation"),
    )
    .expect("scheduler runtime starts")
}

fn fixture_path() -> String {
    format!(
        "{}/../dreamvm-bif-crypto/tests/fixtures/cacerts_bundle.pem",
        env!("CARGO_MANIFEST_DIR")
    )
}

fn large_bundle() -> tempfile::NamedTempFile {
    let fixture = fs::read(fixture_path()).expect("read CA fixture");
    let mut bundle = tempfile::NamedTempFile::new().expect("create large CA bundle");
    for _ in 0..512 {
        bundle.write_all(&fixture).expect("repeat CA fixture");
    }
    bundle.flush().expect("flush large CA bundle");
    bundle
}

#[test]
fn ca_load_runs_siblings_and_cached_get_returns_the_complete_graph() {
    let vm = boot();
    let bundle = large_bundle();
    let path = bundle.path().to_string_lossy().into_owned();

    // Ordinary OTP wrappers decode the complete bundle in this VM. The debug
    // interpreter measures about 277 seconds. Allow headroom for this whole
    // operation to complete and report its own timeout.
    let (loaded, load_ticks): (Atom, i64) = vm
        .node()
        .eval_blocking(
            "cacerts_vm_isolation_probe",
            "load_with_progress",
            &[path],
            Duration::from_secs(360),
        )
        .expect("load the large CA bundle");
    assert_eq!(loaded.as_str(), "ok");
    assert!(
        load_ticks > 0,
        "a sibling must run while cacerts_load/1 reads and decodes the bundle"
    );

    let (count, _get_ticks): (i64, i64) = vm
        .node()
        .eval_blocking(
            "cacerts_vm_isolation_probe",
            "get_with_progress",
            &[] as &[String],
            Duration::from_secs(20),
        )
        .expect("read the cached CA bundle");
    assert_eq!(count, 1024);
    // OTP pubkey_os_cacerts:get/0 returns the persistent certificate graph
    // directly. A cache hit does not decode or park; the pinned OTP probe can
    // return zero sibling ticks while still returning the complete graph.

    assert_eq!(vm.shutdown(), ShutdownOutcome::Drained);
}

#[test]
fn cancelled_ca_load_does_not_replace_the_cache() {
    let vm = boot();
    let bundle = large_bundle();
    let seed = fixture_path();
    let replacement = bundle.path().to_string_lossy().into_owned();

    let count: i64 = vm
        .node()
        .eval_blocking(
            "cacerts_vm_isolation_probe",
            "cancelled_load_preserves",
            &[seed, replacement],
            Duration::from_secs(20),
        )
        .expect("kill a CA loader and read the surviving cache");
    assert_eq!(
        count, 2,
        "a killed loader must not replace the cache selected by its dead caller"
    );

    assert_eq!(vm.shutdown(), ShutdownOutcome::Drained);
}

#[test]
fn sibling_vms_do_not_share_the_public_key_ca_cache() {
    let vm_a = boot();
    let vm_b = boot();

    let loaded: Atom = vm_a
        .node()
        .eval_blocking(
            "cacerts_vm_isolation_probe",
            "load",
            &[fixture_path()],
            Duration::from_secs(2),
        )
        .expect("load VM A's CA cache");
    assert_eq!(loaded.as_str(), "ok");

    let b_was_loaded: Atom = vm_b
        .node()
        .eval_blocking(
            "cacerts_vm_isolation_probe",
            "clear",
            &[] as &[String],
            Duration::from_secs(2),
        )
        .expect("clear VM B's CA cache");
    assert_eq!(
        b_was_loaded.as_str(),
        "false",
        "VM B must start with its own empty CA cache"
    );

    let a_was_loaded: Atom = vm_a
        .node()
        .eval_blocking(
            "cacerts_vm_isolation_probe",
            "clear",
            &[] as &[String],
            Duration::from_secs(2),
        )
        .expect("clear VM A's CA cache");
    assert_eq!(
        a_was_loaded.as_str(),
        "true",
        "clearing VM B must not clear VM A's CA cache"
    );

    assert_eq!(vm_a.shutdown(), ShutdownOutcome::Drained);
    assert_eq!(vm_b.shutdown(), ShutdownOutcome::Drained);
}
