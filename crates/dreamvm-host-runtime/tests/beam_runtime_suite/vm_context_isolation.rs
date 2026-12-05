//! Two VMs in one process keep separate `os:*` environments, and each VM's
//! children start from its own table rather than the host process's.
//!
//! `os:cmd/1` drives the child-environment half, so the file needs `ports`.

#![cfg(feature = "ports")]

use std::time::Duration;

use dreamvm_host_runtime::{BeamEnvironment, ShutdownOutcome, Vm, VmConfig, atom};
use dreamvm_nif::core_codec::OwnedTerm;

const KEY: &str = "DREAMVM_VM_CONTEXT_ISOLATION_4F1C";
const TIMEOUT: Duration = Duration::from_secs(20);

fn chars(text: &str) -> Vec<u32> {
    text.chars().map(u32::from).collect()
}

fn text(term: &OwnedTerm) -> String {
    let codes: Vec<u32> = term.decode().expect("a charlist");
    codes.into_iter().filter_map(char::from_u32).collect()
}

fn start(otp_lib: &std::path::Path, seed: &str) -> Vm {
    let env = BeamEnvironment::from_pairs([(KEY, seed), ("PATH", "/usr/bin:/bin")])
        .expect("valid environment");
    Vm::start_blocking(
        VmConfig::new()
            .library_dir(otp_lib)
            .beam_environment(env)
            .start_application("kernel"),
    )
    .expect("start VM")
}

#[test]
fn each_vm_owns_its_environment_and_hands_it_to_children() {
    let Ok(otp) = dreamvm_test_toolchain::OtpInstallation::discover() else {
        eprintln!("skip: no OTP installation");
        return;
    };
    assert_eq!(std::env::var(KEY), Err(std::env::VarError::NotPresent));
    let otp_lib = otp.root().join("lib");
    let first = start(&otp_lib, "seed-a");
    let second = start(&otp_lib, "seed-b");

    for (vm, seed, value) in [(&first, "seed-a", "one"), (&second, "seed-b", "two")] {
        let node = vm.node();
        let seen: OwnedTerm = node
            .eval_blocking("os", "getenv", &[chars(KEY)], TIMEOUT)
            .expect("os:getenv/1");
        assert_eq!(
            text(&seen),
            seed,
            "each VM starts from its configured table"
        );
        let put: OwnedTerm = node
            .eval_blocking(
                "os",
                "putenv",
                &[
                    OwnedTerm::encode(&chars(KEY)).unwrap(),
                    OwnedTerm::encode(&chars(value)).unwrap(),
                ],
                TIMEOUT,
            )
            .expect("os:putenv/2");
        assert_eq!(put.as_portable_atom(), Some(&atom("true")));
    }

    for (vm, value) in [(&first, "one"), (&second, "two")] {
        let node = vm.node();
        let seen: OwnedTerm = node
            .eval_blocking("os", "getenv", &[chars(KEY)], TIMEOUT)
            .expect("os:getenv/1");
        assert_eq!(
            text(&seen),
            value,
            "a putenv in one VM never reaches the other"
        );
        let child: OwnedTerm = node
            .eval_blocking(
                "os",
                "cmd",
                &[chars(&format!("printf %s \"${KEY}\""))],
                TIMEOUT,
            )
            .expect("os:cmd/1");
        assert_eq!(
            text(&child),
            value,
            "a child process starts from its VM's table"
        );
    }
    assert_eq!(
        std::env::var(KEY),
        Err(std::env::VarError::NotPresent),
        "the host process environment is never mutated"
    );

    assert_eq!(first.stop_blocking(), ShutdownOutcome::Drained);
    assert_eq!(second.stop_blocking(), ShutdownOutcome::Drained);
}
