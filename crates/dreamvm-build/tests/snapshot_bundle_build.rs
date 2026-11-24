//! Integration test for `dreamvm_build::capture_bundle_snapshot` and `.rodata` codegen (`SNAP-1`).

#![forbid(unsafe_code)]

use std::time::Duration;

use dreamvm_build::{capture_bundle_snapshot, capture_bundle_snapshot_rodata, pack_application};
use dreamvm_core_code::{ApplicationBundle, EmbeddedApplication, RuntimeBundle};
use dreamvm_host_runtime::core_vm::{CoreExecOutcome, CoreVm};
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

    // Restore a fresh CoreVm directly from `image` without loading any `.beam` files at runtime:
    // both `bundle_snap_app` and its `-on_load` `persistent_term` cache are already live!
    std::thread::Builder::new()
        .stack_size(dreamvm_core_exec::BEAM_INTERP_STACK_SIZE)
        .spawn(move || {
            let mut vm = CoreVm::from_snapshot(&image).expect("from_snapshot");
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
            assert_eq!(out, CoreExecOutcome::Value(Term::SmallInteger(43)));
        })
        .unwrap()
        .join()
        .unwrap();
}
