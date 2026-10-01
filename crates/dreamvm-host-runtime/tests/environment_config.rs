//! Public embedding tests for the VM-owned BEAM environment.

#![cfg(feature = "beam")]

use dreamvm_host_runtime::{BeamEnvironment, ShutdownOutcome, Vm, VmConfig};
use erly_symbols::Atom;
use std::time::Duration;

const KEY: &str = "DREAMVM_EMBED_ENVIRONMENT_CONFIG_7D3A";

fn config(environment: BeamEnvironment, otp: &dreamvm_test_toolchain::OtpInstallation) -> VmConfig {
    VmConfig::new()
        .library_dir(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures"))
        .library_dir(otp.root().join("lib"))
        .beam_environment(environment)
}

#[test]
fn vm_config_controls_beam_environment_and_child_inheritance() {
    let otp = match dreamvm_test_toolchain::OtpInstallation::discover() {
        Ok(otp) => otp,
        Err(error) if error.is_absent() => {
            eprintln!("SKIP: no pinned OTP installation ({error})");
            return;
        }
        Err(error) => panic!("{error}"),
    };
    assert_eq!(std::env::var(KEY), Err(std::env::VarError::NotPresent));

    let vm = Vm::start_blocking(config(
        BeamEnvironment::from_pairs([(KEY, "configured")]).expect("valid explicit environment"),
        &otp,
    ))
    .expect("start with explicit environment");

    let configured: Vec<u8> = vm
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
        // This minimal VM loads OTP modules without starting kernel. OTP's
        // kernel:start/2 initializes the shell used by the real os:cmd body.
        let initialized: Atom = vm
            .node()
            .eval_blocking(
                "os",
                "internal_init_cmd_shell",
                &[] as &[Atom],
                Duration::from_secs(2),
            )
            .expect("initialize OTP command shell in the minimal VM");
        assert_eq!(initialized.as_str(), "ok");

        let output: Vec<u8> = vm
            .node()
            .eval_blocking(
                "environment_probe",
                "cmd",
                &[format!("printf %s \"${KEY}\"")],
                Duration::from_secs(2),
            )
            .unwrap_or_else(|error| match error {
                dreamvm_host_runtime::EvalError::Raised(exception) => panic!(
                    "os:cmd raises {:?} with stack {:?}",
                    dreamvm_etf::owned_to_etf(exception.reason),
                    dreamvm_etf::owned_to_etf(exception.stacktrace),
                ),
                error => panic!("os:cmd/1 inherits current VM environment: {error}"),
            });
        assert_eq!(output.as_slice(), b"changed-in-vm");
    }
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);

    let vm = Vm::start_blocking(config(BeamEnvironment::empty(), &otp))
        .expect("start with empty environment");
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
        let vm = Vm::start_blocking(config(BeamEnvironment::host_snapshot(), &otp))
            .expect("start with host snapshot");
        let vm_path: Vec<u8> = vm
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
