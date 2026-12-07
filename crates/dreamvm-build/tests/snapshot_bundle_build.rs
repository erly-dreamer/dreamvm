//! Integration test for `dreamvm_build::capture_bundle_snapshot` and `.rodata` codegen.

#![forbid(unsafe_code)]

use std::time::Duration;

use dreamvm_build::pack_application;
use dreamvm_build::snapshot::{capture_bundle_snapshot, capture_bundle_snapshot_rodata};
use dreamvm_core_code::{ApplicationBundle, EmbeddedApplication, RuntimeBundle};
use dreamvm_host_runtime::core_vm::{ExecOutcome, VmIsolate};
use dreamvm_test::toolchain::OtpOraclePool;
use erly_etf::Term;

const BUNDLE_SNAP_ERL: &str = r#"
-module(bundle_snap_app).
-on_load(init_cache/0).
-export([compute/1]).

init_cache() ->
    persistent_term:put({bundle_snap_app, factor}, 7),
    ok.

compute(X) ->
    Factor = persistent_term:get({bundle_snap_app, factor}),
    (X * Factor) + 1.
"#;

#[test]
fn pack_application_and_capture_bundle_snapshot_rodata_end_to_end() {
    let oracle = OtpOraclePool::global().expect("pinned C-BEAM oracle");
    let compiled = oracle
        .compile_erl(BUNDLE_SNAP_ERL, Duration::from_secs(15))
        .expect("compile bundle_snap_app");

    let tmp = tempfile::tempdir().expect("tempdir");
    let app_root = tmp.path().join("bundle_snap_app-0.1.0");
    std::fs::create_dir_all(app_root.join("ebin")).expect("create ebin");
    std::fs::write(
        app_root.join("ebin/bundle_snap_app.app"),
        b"{application, bundle_snap_app, [{vsn, \"0.1.0\"}, {modules, [bundle_snap_app]}]}.\n",
    )
    .expect("write .app");
    std::fs::write(app_root.join("ebin/bundle_snap_app.beam"), &compiled.bytes)
        .expect("write .beam");

    let archive_bytes =
        pack_application("bundle_snap_app", "0.1.0", &app_root).expect("pack_application");
    let embedded =
        EmbeddedApplication::from_zip_bytes("bundle_snap_app", "0.1.0", archive_bytes).unwrap();
    let app_bundle = ApplicationBundle::new([embedded]).unwrap();
    let runtime_bundle = RuntimeBundle::minimal(app_bundle);

    let image = capture_bundle_snapshot(&runtime_bundle).expect("capture_bundle_snapshot");
    let rodata_rs = capture_bundle_snapshot_rodata(&runtime_bundle, "dreamvm_cli::__snapshot_rt")
        .expect("capture_bundle_snapshot_rodata");
    assert!(rodata_rs.contains("#![forbid(unsafe_code)]"));
    assert!(rodata_rs.contains("use dreamvm_cli::__snapshot_rt::{"));
    assert!(
        rodata_rs.contains("pub static BOOT_SNAPSHOT: std::sync::LazyLock<PrevalidatedBootImage>")
    );

    // Restore a fresh VmIsolate directly from `image` without loading any `.beam` files at runtime:
    // both `bundle_snap_app` and its `-on_load` `persistent_term` cache are already live!
    std::thread::Builder::new()
        .stack_size(dreamvm_core_exec::BEAM_INTERP_STACK_SIZE)
        .spawn(move || {
            let mut vm = VmIsolate::from_snapshot(&image).expect("from_snapshot");
            assert!(
                vm.atoms()
                    .lookup("bundle_snap_app")
                    .and_then(|a| vm.code_server().active_id_of(a))
                    .is_some(),
                "bundled application module must already be active in restored CodeServer"
            );
            let out = vm
                .run_scheduled_etf("bundle_snap_app", "compute", &[Term::SmallInteger(6)])
                .expect("compute/1");
            assert_eq!(out, ExecOutcome::Value(Term::SmallInteger(43)));
        })
        .unwrap()
        .join()
        .unwrap();
}

const ON_LOAD_NIF_ERL: &str = r#"
-module(bundle_nif_app).
-on_load(load_nif/0).
-export([ping/0]).

load_nif() ->
    erlang:load_nif("nonexistent_target_nif_on_build_host", 0).

ping() ->
    erlang:nif_error(deferred_nif_sentinel_atom).
"#;

#[test]
fn snapshot_defers_on_load_nif_modules_while_pre_interning_their_atoms() {
    let oracle = OtpOraclePool::global().expect("pinned C-BEAM oracle");
    let compiled = oracle
        .compile_erl(ON_LOAD_NIF_ERL, Duration::from_secs(15))
        .expect("compile bundle_nif_app");

    let tmp = tempfile::tempdir().expect("tempdir");
    let app_root = tmp.path().join("bundle_nif_app-0.1.0");
    std::fs::create_dir_all(app_root.join("ebin")).expect("create ebin");
    std::fs::write(
        app_root.join("ebin/bundle_nif_app.app"),
        b"{application, bundle_nif_app, [{vsn, \"0.1.0\"}, {modules, [bundle_nif_app]}]}.\n",
    )
    .expect("write .app");
    std::fs::write(app_root.join("ebin/bundle_nif_app.beam"), &compiled.bytes)
        .expect("write .beam");

    let archive_bytes =
        pack_application("bundle_nif_app", "0.1.0", &app_root).expect("pack_application");
    let embedded =
        EmbeddedApplication::from_zip_bytes("bundle_nif_app", "0.1.0", archive_bytes).unwrap();
    let app_bundle = ApplicationBundle::new([embedded]).unwrap();
    let runtime_bundle = RuntimeBundle::minimal(app_bundle);

    let image = capture_bundle_snapshot(&runtime_bundle).expect(
        "on_load + load_nif/2 module must be deferred instead of failing build-host snapshot",
    );

    std::thread::Builder::new()
        .stack_size(dreamvm_core_exec::BEAM_INTERP_STACK_SIZE)
        .spawn(move || {
            let vm = VmIsolate::from_snapshot(&image).expect("from_snapshot");
            let mod_atom = vm
                .atoms()
                .lookup("bundle_nif_app")
                .expect("deferred module name atom must be pre-interned in snapshot");
            assert!(
                vm.atoms().lookup("deferred_nif_sentinel_atom").is_some(),
                "all atoms from deferred on_load NIF module must be pre-interned in snapshot"
            );
            assert!(
                vm.code_server().active_id_of(mod_atom).is_none(),
                "deferred on_load NIF module must not be preloaded on build host"
            );
        })
        .unwrap()
        .join()
        .unwrap();
}

fn deflated_zip(entries: &[(&str, &[u8])]) -> Vec<u8> {
    use std::io::Write as _;
    let mut out = std::io::Cursor::new(Vec::new());
    {
        let mut writer = zip::ZipWriter::new(&mut out);
        let options =
            zip::write::FileOptions::default().compression_method(zip::CompressionMethod::Deflated);
        for (path, bytes) in entries {
            writer.start_file(*path, options).unwrap();
            writer.write_all(bytes).unwrap();
        }
        writer.finish().unwrap();
    }
    out.into_inner()
}

/// A cohort module whose archive member cannot be read is a build failure that names
/// the module, not an absent optional module that warmup quietly skips.
#[test]
fn warmup_fails_on_an_unreadable_cohort_module_instead_of_skipping_it() {
    use dreamvm_build::snapshot::SnapshotBuildError;

    let mut zip_bytes = deflated_zip(&[("lib/stdlib-1/ebin/lists.beam", b"bytes whose crc lies")]);
    let central_directory = zip_bytes
        .windows(4)
        .position(|window| window == b"PK\x01\x02")
        .expect("central directory");
    // Flip a byte of the member's recorded CRC-32 so the read fails its check.
    zip_bytes[central_directory + 16] ^= 0xff;
    let bundle = RuntimeBundle::otp(zip_bytes, ApplicationBundle::empty()).unwrap();
    match capture_bundle_snapshot(&bundle) {
        Err(SnapshotBuildError::BundleRead { path, .. }) => assert_eq!(path, "lists.beam"),
        other => panic!("an unreadable cohort module must fail the capture, got {other:?}"),
    }
}
