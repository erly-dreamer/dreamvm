//! Public embedding coverage for runtime bundles, application bundles, and VM isolation.

#![cfg(feature = "beam-std")]

use std::io::{Cursor, Write};
use std::time::Duration;

use dreamvm_host_runtime::{
    ApplicationBundle, EmbeddedApplication, RuntimeBundle, ShutdownOutcome, Vm, VmConfig, atom,
};
use dreamvm_nif::core_codec::OwnedTerm;
use erly_symbols::Atom;
use sha2::{Digest, Sha256};

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

fn build_zip_archive(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut archive = Vec::new();
    {
        let mut zip = zip::ZipWriter::new(Cursor::new(&mut archive));
        let opts = zip::write::FileOptions::default().unix_permissions(0o644);
        for &(path, contents) in entries {
            zip.start_file(path, opts).expect("start zip entry");
            zip.write_all(contents).expect("write zip entry");
        }
        zip.finish().expect("finish zip archive");
    }
    archive
}

fn build_app_archive(name: &str, version: &str, entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut sorted = entries.to_vec();
    sorted.sort_by_key(|(p, _)| *p);
    let mut index = format!("DREAM_APPLICATION_BUNDLE_V1\nname={name}\nversion={version}\n");
    for (path, bytes) in &sorted {
        index.push_str(&format!(
            "file={path}\t{}\t644\t{}\n",
            bytes.len(),
            sha256_hex(bytes)
        ));
    }
    let mut all = Vec::with_capacity(sorted.len() + 1);
    all.push((".dreamvm/index", index.as_bytes()));
    all.extend_from_slice(&sorted);
    build_zip_archive(&all)
}

/// `lib/<app>/ebin/*` from an installed runtime's `lib`, for `apps` whose
/// directory names start with each name.
fn runtime_zip(lib: &std::path::Path, apps: &[&str]) -> Vec<u8> {
    let mut files: Vec<(String, Vec<u8>)> = Vec::new();
    for entry in std::fs::read_dir(lib).expect("runtime lib dir").flatten() {
        let dir_name = entry.file_name().to_string_lossy().into_owned();
        let wanted = apps.iter().any(|app| {
            dir_name == *app
                || dir_name
                    .strip_prefix(app)
                    .is_some_and(|v| v.starts_with('-'))
        });
        if !wanted {
            continue;
        }
        let ebin = entry.path().join("ebin");
        for file in std::fs::read_dir(&ebin).expect("ebin").flatten() {
            let name = file.file_name().to_string_lossy().into_owned();
            let bytes = std::fs::read(file.path()).expect("ebin file");
            files.push((format!("lib/{dir_name}/ebin/{name}"), bytes));
        }
    }
    let entries: Vec<(&str, &[u8])> = files
        .iter()
        .map(|(path, bytes)| (path.as_str(), bytes.as_slice()))
        .collect();
    build_zip_archive(&entries)
}

fn otp_lib() -> std::path::PathBuf {
    dreamvm_test_toolchain::OtpInstallation::discover()
        .expect("pinned OTP")
        .root()
        .join("lib")
}

fn running_applications(vm: &Vm) -> Vec<String> {
    let running: Vec<(Atom, OwnedTerm, OwnedTerm)> = vm
        .node()
        .eval_blocking::<OwnedTerm, _>(
            "application",
            "which_applications",
            &[],
            Duration::from_secs(5),
        )
        .expect("application controller answers");
    running
        .into_iter()
        .map(|(app, _, _)| app.as_str().to_owned())
        .collect()
}

#[test]
fn the_otp_profile_starts_kernel_and_stdlib_and_loads_bundled_code() {
    let mod_bytes = dreamvm_test_support::fixtures::fixture_bytes("bundle_calc");
    let app_file = br#"{application, bundle_app, [
        {description, "bundled test app"},
        {vsn, "0.1.0"},
        {modules, [bundle_calc]},
        {registered, []},
        {applications, [kernel, stdlib]}
    ]}."#;
    let app_zip = build_app_archive(
        "bundle_app",
        "0.1.0",
        &[
            ("ebin/bundle_app.app", app_file),
            ("ebin/bundle_calc.beam", mod_bytes),
        ],
    );
    let app = EmbeddedApplication::from_zip_bytes("bundle_app", "0.1.0", app_zip)
        .expect("valid EmbeddedApplication");
    let app_bundle = ApplicationBundle::new(vec![app]).expect("valid ApplicationBundle");
    let runtime = RuntimeBundle::otp(
        runtime_zip(&otp_lib(), &["erts", "kernel", "stdlib"]),
        app_bundle,
    )
    .expect("valid RuntimeBundle");

    let vm = Vm::start_blocking(VmConfig::new().runtime_bundle(runtime))
        .expect("start VM with RuntimeBundle");
    let running = running_applications(&vm);
    assert!(running.iter().any(|a| a == "kernel"), "{running:?}");
    assert!(running.iter().any(|a| a == "stdlib"), "{running:?}");
    // Bundled applications stay load-only unless named.
    assert!(!running.iter().any(|a| a == "bundle_app"), "{running:?}");
    let tripled: i64 = vm
        .node()
        .eval_blocking("bundle_calc", "triple", [14_i64], Duration::from_secs(2))
        .expect("autoload bundled module from RuntimeBundle");
    assert_eq!(tripled, 42);
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

#[test]
fn the_elixir_profile_also_starts_elixir() {
    let elixir = dreamvm_test_toolchain::ElixirInstallation::discover().expect("pinned Elixir");
    let runtime = RuntimeBundle::elixir(
        runtime_zip(&otp_lib(), &["erts", "kernel", "stdlib", "compiler"]),
        runtime_zip(&elixir.root().join("lib"), &["elixir"]),
        ApplicationBundle::new(Vec::new()).expect("empty bundle"),
    )
    .expect("valid RuntimeBundle");
    let vm = Vm::start_blocking(VmConfig::new().runtime_bundle(runtime))
        .expect("start VM with the elixir profile");
    let running = running_applications(&vm);
    assert!(running.iter().any(|a| a == "kernel"), "{running:?}");
    assert!(running.iter().any(|a| a == "stdlib"), "{running:?}");
    assert!(running.iter().any(|a| a == "elixir"), "{running:?}");
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

#[test]
fn the_minimal_profile_starts_nothing() {
    let runtime = RuntimeBundle::minimal(ApplicationBundle::new(Vec::new()).expect("empty"));
    let vm = Vm::start_blocking(VmConfig::new().runtime_bundle(runtime)).expect("VM boots");
    let controller: Atom = vm
        .node()
        .eval_blocking(
            "erlang",
            "whereis",
            &[atom("application_controller")],
            Duration::from_secs(5),
        )
        .expect("whereis answers");
    assert_eq!(controller, atom("undefined"));
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

#[test]
fn beam_bytes_boots_are_isolated_per_vm() {
    // One module name, `iso_probe`, whose `val/0` answers 101 in one and 202 in
    // the other.
    let bytes_a = dreamvm_test_support::fixtures::fixture_bytes("iso_probe_a").to_vec();
    let bytes_b = dreamvm_test_support::fixtures::fixture_bytes("iso_probe_b").to_vec();

    let vm_a = Vm::start_blocking(VmConfig::new().with_beam_bytes(bytes_a)).expect("boot vm_a");
    let vm_b = Vm::start_blocking(VmConfig::new().with_beam_bytes(bytes_b)).expect("boot vm_b");

    let val_a: i64 = vm_a
        .node()
        .eval_blocking("iso_probe", "val", &[] as &[i64], Duration::from_secs(2))
        .expect("eval on vm_a");
    let val_b: i64 = vm_b
        .node()
        .eval_blocking("iso_probe", "val", &[] as &[i64], Duration::from_secs(2))
        .expect("eval on vm_b");

    assert_eq!(val_a, 101);
    assert_eq!(val_b, 202);
    assert_eq!(vm_a.stop_blocking(), ShutdownOutcome::Drained);
    assert_eq!(vm_b.stop_blocking(), ShutdownOutcome::Drained);
}
