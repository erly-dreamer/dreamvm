//! Public embedding coverage for VM-wide queue backstops.

#![cfg(feature = "beam")]

use std::io::{Cursor, Write};
use std::time::Duration;

use dreamvm_code_server::{APPLICATION_FILE_MODE, APPLICATION_INDEX_HEADER};
use dreamvm_host_runtime::{
    ApplicationBundle, EmbeddedApplication, PendingWorkLimit, PendingWorkLimits, RuntimeBundle,
    ShutdownOutcome, Vm, VmConfig,
};
use erly_symbols::Atom;
use sha2::{Digest, Sha256};

fn sha256(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn probe_bundle() -> ApplicationBundle {
    let app =
        b"{application, queue_limit_probe, [{vsn, \"1.0.0\"}, {modules, [mailbox_cap_overflow]}]}.";
    let beam = dreamvm_test_fixtures::fixture_bytes("mailbox_cap_overflow");
    // The actual linked-spawn and flood producers execute OTP wrappers.
    let erlang = dreamvm_test_fixtures::otp_fixture_bytes("erlang")
        .expect("committed pinned erlang wrapper");
    let lists =
        dreamvm_test_fixtures::otp_fixture_bytes("lists").expect("committed pinned lists wrapper");
    let files = [
        ("ebin/erlang.beam", erlang),
        ("ebin/lists.beam", lists),
        ("ebin/mailbox_cap_overflow.beam", beam),
        ("ebin/queue_limit_probe.app", app.as_slice()),
    ];
    let mut index = format!("{APPLICATION_INDEX_HEADER}\nname=queue_limit_probe\nversion=1.0.0\n");
    for (path, bytes) in files {
        index.push_str(&format!(
            "file={path}\t{}\t{:o}\t{}\n",
            bytes.len(),
            APPLICATION_FILE_MODE,
            sha256(bytes)
        ));
    }

    let mut archive = Vec::new();
    {
        let mut zip = zip::ZipWriter::new(Cursor::new(&mut archive));
        let options = zip::write::FileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated)
            .last_modified_time(zip::DateTime::default())
            .unix_permissions(APPLICATION_FILE_MODE);
        zip.start_file(".dreamvm/index", options).unwrap();
        zip.write_all(index.as_bytes()).unwrap();
        for (path, bytes) in files {
            zip.start_file(path, options).unwrap();
            zip.write_all(bytes).unwrap();
        }
        zip.finish().unwrap();
    }

    let application =
        EmbeddedApplication::from_zip_bytes("queue_limit_probe", "1.0.0", archive).unwrap();
    ApplicationBundle::new([application]).unwrap()
}

fn run_probe(config: VmConfig) -> (Atom, i64) {
    let vm = Vm::start_blocking(config).expect("start embedded VM");
    let result = vm
        .node()
        .eval_blocking(
            "mailbox_cap_overflow",
            "run",
            &[] as &[i64],
            Duration::from_secs(2),
        )
        .expect("run mailbox probe");
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
    result
}

#[test]
fn mailbox_backstop_is_configurable_and_scoped_to_one_vm() {
    let runtime = RuntimeBundle::minimal(probe_bundle());
    let bounded = run_probe(
        VmConfig::new()
            .runtime_bundle(runtime.clone())
            .pending_work_limits(
                PendingWorkLimits::new().with_pending_messages(PendingWorkLimit::new(10).unwrap()),
            ),
    );
    let unbounded = run_probe(VmConfig::new().runtime_bundle(runtime));

    assert_eq!(bounded, (Atom::known("killed"), 10));
    assert_eq!(unbounded, (Atom::known("survived"), 40));
}
