//! Integration tests for `VmConfig::{with_otp, with_elixir, from_project_dir}`
//! and `scaled_deadline`.

#![cfg(all(feature = "beam-std", feature = "config"))]

use std::time::Duration;

use dreamvm_host_runtime::time::scaled_deadline;
use dreamvm_host_runtime::{ConfigError, ShutdownOutcome, Vm, VmConfig};
use dreamvm_nif::core_codec::OwnedTerm;

#[test]
fn vm_config_with_otp_boots_and_evaluates_stdlib() {
    let config = VmConfig::with_otp()
        .expect("VmConfig::with_otp must discover OTP via DREAMVM_OTP_ROOT or PATH")
        .schedulers(1);
    let vm = Vm::start_blocking(config).expect("start VM with discovered OTP");
    let reversed: Vec<i64> = vm
        .node()
        .eval_blocking(
            "lists",
            "reverse",
            &[vec![1_i64, 2, 3]],
            scaled_deadline(Duration::from_secs(5)),
        )
        .expect("lists:reverse/1 succeeds");
    assert_eq!(reversed, vec![3, 2, 1]);
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

#[test]
fn vm_config_with_elixir_boots_and_evaluates_elixir_stdlib() {
    let config = VmConfig::with_elixir()
        .expect("VmConfig::with_elixir must discover OTP + Elixir")
        .schedulers(1);
    let vm = Vm::start_blocking(config).expect("start VM with discovered Elixir");
    let args = [
        OwnedTerm::encode(&vec!["dream".to_owned(), "vm".to_owned()]).expect("encode list"),
        OwnedTerm::encode(&"-".to_owned()).expect("encode sep"),
    ];
    let joined: String = vm
        .node()
        .eval_blocking(
            "Elixir.Enum",
            "join",
            &args,
            scaled_deadline(Duration::from_secs(5)),
        )
        .expect("Enum.join/2 succeeds");
    assert_eq!(joined, "dream-vm");
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

#[test]
fn vm_config_from_project_dir_supports_native_none_and_otp_manifests() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("proj");
    let nested = repo.join("sub").join("dir");
    std::fs::create_dir_all(&nested).unwrap();
    std::fs::create_dir_all(repo.join(".git")).unwrap();

    // Missing dreamvm.toml returns ConfigError::ProjectNotFound.
    let missing = VmConfig::from_project_dir(&nested);
    assert!(matches!(missing, Err(ConfigError::ProjectNotFound { .. })));

    // runtime = "none" boots pure native actor VM without BEAM roots.
    std::fs::write(
        repo.join("dreamvm.toml"),
        "[project]\nname = \"native_demo\"\nruntime = \"none\"\n\n[vm]\nschedulers = 1\n",
    )
    .unwrap();
    let native_cfg = VmConfig::from_project_dir(&nested).expect("load native project");
    let native_vm = Vm::start_blocking(native_cfg).expect("start native VM");
    assert_eq!(native_vm.stop_blocking(), ShutdownOutcome::Drained);

    // runtime = "otp" discovers OTP and boots kernel + stdlib from nested subdir.
    std::fs::write(
        repo.join("dreamvm.toml"),
        "[project]\nname = \"otp_demo\"\nruntime = \"otp\"\n\n[vm]\nschedulers = 1\n",
    )
    .unwrap();
    let otp_cfg = VmConfig::from_project_dir(&nested).expect("load otp project");
    let otp_vm = Vm::start_blocking(otp_cfg).expect("start otp VM");
    let len: i64 = otp_vm
        .node()
        .eval_blocking(
            "erlang",
            "length",
            &[vec![10_i64, 20, 30]],
            scaled_deadline(Duration::from_secs(5)),
        )
        .expect("erlang:length/1 succeeds");
    assert_eq!(len, 3);
    assert_eq!(otp_vm.stop_blocking(), ShutdownOutcome::Drained);
}

#[cfg(feature = "embedded-otp")]
#[test]
fn vm_config_with_embedded_otp_boots_from_compiled_archive() {
    let config = VmConfig::with_embedded_otp()
        .expect("with_embedded_otp succeeds when embedded-otp feature is enabled")
        .schedulers(1);
    let vm = Vm::start_blocking(config).expect("start VM with embedded OTP");
    let reversed: Vec<i64> = vm
        .node()
        .eval_blocking(
            "lists",
            "reverse",
            &[vec![4_i64, 5, 6]],
            scaled_deadline(Duration::from_secs(5)),
        )
        .expect("lists:reverse/1 succeeds on embedded OTP");
    assert_eq!(reversed, vec![6, 5, 4]);
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

#[cfg(feature = "embedded-elixir")]
#[test]
fn vm_config_with_embedded_elixir_boots_from_compiled_archive() {
    let config = VmConfig::with_embedded_elixir()
        .expect("with_embedded_elixir succeeds when embedded-elixir feature is enabled")
        .schedulers(1);
    let vm = Vm::start_blocking(config).expect("start VM with embedded Elixir");
    let args = [
        OwnedTerm::encode(&vec!["embedded".to_owned(), "elixir".to_owned()]).expect("encode list"),
        OwnedTerm::encode(&":".to_owned()).expect("encode sep"),
    ];
    let joined: String = vm
        .node()
        .eval_blocking(
            "Elixir.Enum",
            "join",
            &args,
            scaled_deadline(Duration::from_secs(5)),
        )
        .expect("Enum.join/2 succeeds on embedded Elixir");
    assert_eq!(joined, "embedded:elixir");
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}
