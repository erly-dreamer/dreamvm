//! Integration test for process root latching in metadata-absent host startup.

#![cfg(feature = "beam")]

use dreamvm_host_runtime::{ShutdownOutcome, Vm, VmConfig};
use erly_symbols::Atom;
use std::path::PathBuf;
use std::time::Duration;

fn exclusive_vm() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Resolve the pinned OTP root through the sanctioned test-toolchain resolver.
fn otp_root() -> Option<PathBuf> {
    match dreamvm_test_toolchain::OtpInstallation::discover() {
        Ok(otp) => Some(otp.root().to_path_buf()),
        Err(error) if error.is_absent() => None,
        Err(error) => panic!("{error}"),
    }
}

#[test]
fn process_root_latching_in_metadata_absent_startup() {
    let Some(otp) = otp_root() else {
        eprintln!("SKIP: no OTP root (set DREAM_OTP_ROOT or put `erl` on PATH)");
        return;
    };
    let _vm = exclusive_vm();

    let vm = Vm::start_blocking(VmConfig::new().library_dir(otp.join("lib")))
        .expect("start Vm with library_dir and no explicit installation root metadata");
    let node = vm.node();

    node.compile_and_load_blocking(
        "-module(root_probe).\n\
         -export([root/0, add/1]).\n\
         root() -> unicode:characters_to_binary(code:root_dir()).\n\
         add(Dir) -> code:add_patha(unicode:characters_to_list(Dir)).\n",
        Duration::from_secs(10),
    )
    .expect("compile root_probe");

    let root_before: String = node
        .eval_blocking::<String, ()>("root_probe", "root", &[], Duration::from_secs(2))
        .expect("root_probe:root/0 succeeds");
    assert!(!root_before.is_empty(), "code:root_dir() must not be empty");
    assert_ne!(
        root_before, "/__dream_embedded_otp__",
        "embedded OTP must be materialized to disk"
    );

    let p = std::path::Path::new(&root_before);
    assert!(
        p.is_dir(),
        "root_dir must be an existing directory: {root_before}"
    );

    // Create an alien root structure on disk so code:add_patha succeeds.
    let alien_root =
        std::env::temp_dir().join(format!("dreamvm-alien-root-{}", std::process::id()));
    let alien_ebin = alien_root.join("lib").join("probe-1").join("ebin");
    std::fs::create_dir_all(&alien_ebin).expect("create alien ebin");
    let alien_ebin_str = alien_ebin
        .to_str()
        .expect("alien ebin is valid utf8")
        .to_owned();

    // Prepend a path from another root structure to verify initial root remains latched.
    let added: Atom = node
        .eval_blocking(
            "root_probe",
            "add",
            &[alien_ebin_str],
            Duration::from_secs(2),
        )
        .expect("root_probe:add/1 succeeds");
    assert_eq!(added.as_str(), "true");

    let root_after: String = node
        .eval_blocking::<String, ()>("root_probe", "root", &[], Duration::from_secs(2))
        .expect("root_probe:root/0 succeeds after add_patha");
    assert_eq!(
        root_before, root_after,
        "code:root_dir() must remain latched across code path changes"
    );

    let _ = std::fs::remove_dir_all(&alien_root);
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}
