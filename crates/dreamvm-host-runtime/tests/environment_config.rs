//! Public embedding tests for the VM-owned BEAM environment.

#![cfg(feature = "beam")]

use dreamvm_host_runtime::{BeamEnvironment, ShutdownOutcome, Vm, VmConfig};
use dreamvm_nif::IoData;
use erly_symbols::Atom;
use std::time::Duration;

const KEY: &str = "DREAMVM_EMBED_ENVIRONMENT_CONFIG_7D3A";

fn config(environment: BeamEnvironment) -> VmConfig {
    VmConfig::new()
        .library_dir(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures"))
        .beam_environment(environment)
}

#[test]
fn vm_config_controls_beam_environment_and_child_inheritance() {
    assert_eq!(std::env::var(KEY), Err(std::env::VarError::NotPresent));

    let vm = Vm::start_blocking(config(
        BeamEnvironment::from_pairs([(KEY, "configured")]).expect("valid explicit environment"),
    ))
    .expect("start with explicit environment");

    let configured: IoData = vm
        .node()
        .eval_blocking(
            "environment_probe",
            "getenv",
            &[KEY.to_string()],
            Duration::from_secs(2),
        )
        .expect("os:getenv/1 reads VmConfig environment");
    assert_eq!(configured.as_slice(), b"configured");

    let written: Atom = vm
        .node()
        .eval_blocking(
            "environment_probe",
            "putenv",
            &[KEY.to_string(), "changed-in-vm".to_string()],
            Duration::from_secs(2),
        )
        .expect("os:putenv/2 mutates VM environment");
    assert_eq!(written.as_str(), "true");
    assert_eq!(std::env::var(KEY), Err(std::env::VarError::NotPresent));

    #[cfg(unix)]
    {
        let output: IoData = vm
            .node()
            .eval_blocking(
                "environment_probe",
                "cmd",
                &[format!("printf %s \"${KEY}\"")],
                Duration::from_secs(2),
            )
            .expect("os:cmd/1 inherits current VM environment");
        assert_eq!(output.as_slice(), b"changed-in-vm");
    }
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);

    let vm =
        Vm::start_blocking(config(BeamEnvironment::empty())).expect("start with empty environment");
    let missing: Atom = vm
        .node()
        .eval_blocking(
            "environment_probe",
            "getenv",
            &[KEY.to_string()],
            Duration::from_secs(2),
        )
        .expect("os:getenv/1 returns false for missing variable");
    assert_eq!(missing.as_str(), "false");
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);

    if let Ok(host_path) = std::env::var("PATH") {
        let vm = Vm::start_blocking(config(BeamEnvironment::host_snapshot()))
            .expect("start with host snapshot");
        let vm_path: IoData = vm
            .node()
            .eval_blocking(
                "environment_probe",
                "getenv",
                &["PATH".to_string()],
                Duration::from_secs(2),
            )
            .expect("default environment snapshots PATH");
        assert_eq!(vm_path.as_slice(), host_path.as_bytes());
        assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
    }
}
