//! Integration tests for `dreamvm_build::companion_stubs` and `dreamvm_build::spec_check`.

#![allow(missing_docs)]

use std::fs;
use std::process::Command;
use std::time::Duration;

use dreamvm_build::{
    CompanionExportSpec, CompanionModuleInput, discover_beam_artifacts, is_spec_verified,
    pack_application_with_companions, synthesize_companion_beam, verify_beam_artifacts,
    write_companion_stubs_to_ebin,
};
use dreamvm_test::toolchain::{OtpInstallation, output_bounded};
use tempfile::tempdir;

#[test]
fn companion_stub_synthesizes_writes_app_and_packs_valid_archive() {
    let tmp = tempdir().expect("tempdir");
    let app_root = tmp.path().join("demo_app");
    let ebin = app_root.join("ebin");
    fs::create_dir_all(&ebin).expect("create ebin");
    fs::write(
        ebin.join("demo_app.app"),
        b"{application, demo_app, [{vsn, \"0.1.0\"}, {modules, []}]}.\n",
    )
    .expect("write .app");

    let companion = CompanionModuleInput {
        module: "my_rust_math".to_owned(),
        exports: vec![
            CompanionExportSpec {
                name: "add".to_owned(),
                arity: 2,
                drmt_spec: Some(b"add(integer(), integer()) -> integer()".to_vec()),
            },
            CompanionExportSpec {
                name: "ping".to_owned(),
                arity: 0,
                drmt_spec: None,
            },
        ],
        spec_verified: true,
        rust_crate: Some("my_rust_math_nif".to_owned()),
    };

    let beam = synthesize_companion_beam(&companion).expect("synthesize companion");
    assert!(is_spec_verified(&beam).expect("spec_verified attr"));

    let packed = pack_application_with_companions(
        "demo_app",
        "0.1.0",
        &app_root,
        std::slice::from_ref(&companion),
    )
    .expect("pack app with companion");
    let mut zip = zip::ZipArchive::new(std::io::Cursor::new(packed)).expect("open zip");
    assert!(zip.by_name("ebin/my_rust_math.beam").is_ok());

    let written = write_companion_stubs_to_ebin(&ebin, &[companion]).expect("write to ebin");
    assert_eq!(written.len(), 1);
    let updated_app = fs::read_to_string(ebin.join("demo_app.app")).expect("read .app");
    assert!(
        updated_app.contains("my_rust_math"),
        ".app should list companion module: {updated_app}"
    );
}

#[test]
fn spec_check_discovers_and_stamps_clean_erlang_beams_on_disk() {
    let otp = OtpInstallation::discover().expect("pinned OTP");
    let erlc = otp.executable("erlc").expect("erlc");

    let tmp = tempdir().expect("tempdir");
    let ebin = tmp.path().join("ebin");
    fs::create_dir_all(&ebin).expect("create ebin");

    let beh_erl = tmp.path().join("kv_beh.erl");
    fs::write(
        &beh_erl,
        "-module(kv_beh).\n-callback get(binary()) -> {ok, integer()} | error.\n",
    )
    .expect("write beh");
    let ok_erl = tmp.path().join("kv_ok.erl");
    fs::write(
        &ok_erl,
        "-module(kv_ok).\n-behaviour(kv_beh).\n-export([get/1]).\n-spec get(binary()) -> {ok, non_neg_integer()} | error.\nget(_K) -> {ok, 0}.\n",
    )
    .expect("write ok impl");

    for erl in [&beh_erl, &ok_erl] {
        let mut cmd = Command::new(&erlc);
        cmd.arg("+debug_info").arg("-o").arg(&ebin).arg(erl);
        let out = output_bounded(&mut cmd, Duration::from_secs(15));
        assert!(
            out.status.success(),
            "erlc failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    let artifacts = discover_beam_artifacts(std::slice::from_ref(&ebin)).expect("discover beams");
    assert_eq!(artifacts.len(), 2);

    let report_nostamp = verify_beam_artifacts(&artifacts, false).expect("check without stamp");
    assert!(
        report_nostamp.summary.is_clean(),
        "unexpected diags: {:?}",
        report_nostamp.summary.diagnostics
    );
    assert!(report_nostamp.artifacts.iter().all(|a| !a.stamped_on_disk));

    let report_stamp = verify_beam_artifacts(&artifacts, true).expect("check and stamp");
    assert!(report_stamp.summary.is_clean());
    assert!(
        report_stamp
            .artifacts
            .iter()
            .all(|a| a.spec_verified && a.stamped_on_disk)
    );

    // Re-read from disk and confirm `-dreamvm_spec_verified(true)` persisted.
    for art in &report_stamp.artifacts {
        let disk_bytes = fs::read(&art.path).expect("read stamped beam");
        assert!(is_spec_verified(&disk_bytes).expect("spec verified on disk"));
    }
}
