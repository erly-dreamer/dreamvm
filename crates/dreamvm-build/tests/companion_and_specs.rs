//! Integration tests for `dreamvm_build::companion_stubs` and `dreamvm_build::spec_check`.

#![allow(missing_docs)]

use std::collections::BTreeSet;
use std::fs;
use std::io::Read;
use std::process::Command;
use std::time::Duration;

use dreamvm_build::{
    CompanionBuildError, CompanionExportSpec, CompanionModuleInput, discover_beam_artifacts,
    is_spec_verified, pack_application_with_companions, synthesize_companion_beam,
    verify_beam_artifacts, write_companion_stubs_to_ebin,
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
    let mut packed_beam = Vec::new();
    zip.by_name("ebin/my_rust_math.beam")
        .expect("companion beam member")
        .read_to_end(&mut packed_beam)
        .expect("read companion member");
    // Staging copies the source tree, so the packed member must equal the deterministic
    // synthesis result byte for byte.
    assert_eq!(
        packed_beam,
        synthesize_companion_beam(&companion).expect("resynthesize companion"),
        "packed companion member must equal the deterministic synthesis result"
    );
    assert!(
        !ebin.join("my_rust_math.beam").exists(),
        "staged packaging must not mutate the source ebin"
    );

    let written = write_companion_stubs_to_ebin(&ebin, &[companion]).expect("write to ebin");
    assert_eq!(written.len(), 1);
    let updated_app = fs::read_to_string(ebin.join("demo_app.app")).expect("read .app");
    assert!(
        updated_app.contains("my_rust_math"),
        ".app should list companion module: {updated_app}"
    );
}

fn companion(module: &str) -> CompanionModuleInput {
    CompanionModuleInput {
        module: module.to_owned(),
        exports: vec![CompanionExportSpec {
            name: "ping".to_owned(),
            arity: 0,
            drmt_spec: None,
        }],
        spec_verified: false,
        rust_crate: None,
    }
}

/// A rejected companion set writes nothing, and packaging refuses inputs it
/// would otherwise overwrite or silently leave out.
#[test]
fn companion_writes_are_all_or_nothing_and_packaging_refuses_conflicts() {
    let tmp = tempdir().expect("tempdir");
    let ebin = tmp.path().join("ebin");
    fs::create_dir_all(&ebin).expect("create ebin");

    let repeated = write_companion_stubs_to_ebin(&ebin, &[companion("twice"), companion("twice")]);
    assert!(
        matches!(repeated, Err(CompanionBuildError::DuplicateModule(ref m)) if m == "twice"),
        "a repeated module name must be refused, got {repeated:?}"
    );
    let invalid =
        write_companion_stubs_to_ebin(&ebin, &[companion("first"), companion(&"x".repeat(300))]);
    assert!(
        matches!(invalid, Err(CompanionBuildError::InvalidAtom { .. })),
        "an over-long module name must be refused, got {invalid:?}"
    );
    assert_eq!(
        fs::read_dir(&ebin).expect("read ebin").count(),
        0,
        "a rejected companion set must not publish any stub"
    );
    fs::create_dir(ebin.join("second.beam")).expect("directory in a stub's place");
    let blocked = write_companion_stubs_to_ebin(&ebin, &[companion("first"), companion("second")]);
    assert!(
        matches!(blocked, Err(CompanionBuildError::Io(_))),
        "a directory in a stub's place must be refused, got {blocked:?}"
    );
    assert!(
        !ebin.join("first.beam").exists(),
        "a refused destination must not publish the other stubs"
    );

    let app_root = tmp.path().join("demo_app");
    let app_ebin = app_root.join("ebin");
    fs::create_dir_all(&app_ebin).expect("create app ebin");
    fs::write(
        app_ebin.join("demo_app.app"),
        b"{application, demo_app, [{vsn, \"0.1.0\"}, {modules, [owned]}]}.\n",
    )
    .expect("write .app");
    fs::write(
        app_ebin.join("owned.beam"),
        synthesize_companion_beam(&companion("owned")).expect("synthesize"),
    )
    .expect("write owned.beam");
    let conflict =
        pack_application_with_companions("demo_app", "0.1.0", &app_root, &[companion("owned")]);
    assert!(
        matches!(conflict, Err(CompanionBuildError::ModuleConflict { ref module, .. }) if module == "owned"),
        "a companion must not replace the application's own module, got {:?}",
        conflict.as_ref().map(Vec::len)
    );

    #[cfg(unix)]
    {
        fs::remove_file(app_ebin.join("owned.beam")).expect("remove owned.beam");
        fs::create_dir_all(app_root.join("priv")).expect("create priv");
        std::os::unix::fs::symlink("/dev/null", app_root.join("priv/link")).expect("symlink");
        let linked =
            pack_application_with_companions("demo_app", "0.1.0", &app_root, &[companion("owned")]);
        assert!(
            matches!(
                linked,
                Err(CompanionBuildError::Pack(
                    dreamvm_build::PackApplicationError::UnsupportedFileType(_)
                ))
            ),
            "a symlink must be refused as by pack_application, got {:?}",
            linked.as_ref().map(Vec::len)
        );

        fs::remove_dir_all(app_root.join("priv")).expect("remove priv");
        let real_priv = tmp.path().join("elsewhere");
        fs::create_dir_all(&real_priv).expect("create linked directory");
        std::os::unix::fs::symlink(&real_priv, app_root.join("priv")).expect("symlink priv");
        let linked_priv =
            pack_application_with_companions("demo_app", "0.1.0", &app_root, &[companion("owned")]);
        assert!(
            matches!(
                linked_priv,
                Err(CompanionBuildError::Pack(
                    dreamvm_build::PackApplicationError::UnsupportedFileType(_)
                ))
            ),
            "a symlinked priv directory must be refused as by pack_application, got {:?}",
            linked_priv.as_ref().map(Vec::len)
        );
    }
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

    // Pinned OTP `erlc` here is only the metadata producer: `ebin` is never added to the
    // compiler's code path, so OTP's own behaviour-lookup warning is not exercised. DREAM's
    // static checker below resolves `kv_beh` callbacks across the discovered module set.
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

    let report_nostamp =
        verify_beam_artifacts(&artifacts, false, &[]).expect("check without stamp");
    assert!(
        report_nostamp.summary.is_clean(),
        "unexpected diags: {:?}",
        report_nostamp.summary.diagnostics
    );
    assert!(report_nostamp.artifacts.iter().all(|a| !a.stamped_on_disk));

    let report_stamp = verify_beam_artifacts(&artifacts, true, &[]).expect("check and stamp");
    assert!(report_stamp.summary.is_clean());
    assert!(
        report_stamp
            .artifacts
            .iter()
            .all(|a| a.spec_verified && a.stamped_on_disk)
    );

    // Re-read from disk and confirm `-dreamvm_spec_verified(true)` persisted, the report covers
    // exactly the discovered modules, and each report row pairs its module with its input path.
    let expected_modules: BTreeSet<&str> = artifacts.iter().map(|a| a.module.as_str()).collect();
    let reported_modules: BTreeSet<&str> = report_stamp
        .artifacts
        .iter()
        .map(|a| a.module.as_str())
        .collect();
    assert_eq!(reported_modules, expected_modules);
    for art in &report_stamp.artifacts {
        assert_eq!(
            art.path,
            ebin.join(format!("{}.beam", art.module)),
            "report row must pair module {} with its discovered path",
            art.module
        );
        let disk_bytes = fs::read(&art.path).expect("read stamped beam");
        assert_eq!(
            disk_bytes,
            art.beam_bytes,
            "stamped file at {} must equal the reported payload",
            art.path.display()
        );
        assert!(is_spec_verified(&disk_bytes).expect("spec verified on disk"));
    }
}
