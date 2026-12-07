//! Integration tests for `dreamvm_build::companion_stubs` and `dreamvm_build::spec_check`.

#![allow(missing_docs)]

use std::collections::BTreeSet;
use std::fs;
use std::io::Read;
use std::process::Command;
use std::time::Duration;

use dreamvm_build::companion_stubs::{
    CompanionBuildError, CompanionExportSpec, CompanionModuleInput, is_spec_verified,
    pack_application_with_companions, synthesize_companion_beam, write_companion_stubs_to_ebin,
};
use dreamvm_build::spec_check::{SpecBuildError, discover_beam_artifacts, verify_beam_artifacts};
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

    let written = write_companion_stubs_to_ebin(&ebin, Some("demo_app"), &[companion])
        .expect("write to ebin");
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

    let repeated =
        write_companion_stubs_to_ebin(&ebin, None, &[companion("twice"), companion("twice")]);
    assert!(
        matches!(repeated, Err(CompanionBuildError::DuplicateModule(ref m)) if m == "twice"),
        "a repeated module name must be refused, got {repeated:?}"
    );
    let invalid = write_companion_stubs_to_ebin(
        &ebin,
        None,
        &[companion("first"), companion(&"x".repeat(300))],
    );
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
    let blocked =
        write_companion_stubs_to_ebin(&ebin, None, &[companion("first"), companion("second")]);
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

/// The writer only touches the descriptor it was asked for: several descriptors
/// without a selected application are ambiguous, and a selected descriptor must
/// declare that application. Neither case writes a stub or edits a descriptor.
#[test]
fn companion_writer_never_edits_descriptors_it_was_not_asked_to() {
    let tmp = tempdir().expect("tempdir");
    let ebin = tmp.path().join("ebin");
    fs::create_dir_all(&ebin).expect("create ebin");
    let first = b"{application, first, [{vsn, \"1\"}, {modules, []}]}.\n";
    let second = b"{application, second, [{vsn, \"1\"}, {modules, []}]}.\n";
    fs::write(ebin.join("first.app"), first).expect("write first.app");
    fs::write(ebin.join("second.app"), second).expect("write second.app");

    let ambiguous = write_companion_stubs_to_ebin(&ebin, None, &[companion("stub")]);
    assert!(
        matches!(ambiguous, Err(CompanionBuildError::AmbiguousAppResource { ref found, .. }) if found.len() == 2),
        "two descriptors without a selected app must be refused, got {ambiguous:?}"
    );

    fs::write(ebin.join("wrong.app"), second).expect("write mismatched wrong.app");
    let mismatch = write_companion_stubs_to_ebin(&ebin, Some("wrong"), &[companion("stub")]);
    assert!(
        matches!(mismatch, Err(CompanionBuildError::AppNameMismatch { ref expected, ref actual, .. }) if expected == "wrong" && actual == "second"),
        "a descriptor declaring another application must be refused, got {mismatch:?}"
    );

    assert!(
        !ebin.join("stub.beam").exists(),
        "a refused request must not publish a stub"
    );

    let selected = write_companion_stubs_to_ebin(&ebin, Some("first"), &[companion("stub")])
        .expect("the selected descriptor is updated");
    assert_eq!(selected, [ebin.join("stub.beam")]);
    let updated = fs::read_to_string(ebin.join("first.app")).expect("read first.app");
    assert!(
        updated.contains("stub"),
        "selected descriptor lists the stub: {updated}"
    );
    assert_eq!(
        fs::read(ebin.join("second.app")).expect("read second.app"),
        second,
        "an unselected descriptor must stay untouched"
    );
}

/// An inferred sole `.app` is held to the same rules as a named one: it must be a
/// regular file and declare the application its file name gives.
#[test]
fn companion_writer_validates_an_inferred_sole_descriptor() {
    let tmp = tempdir().expect("tempdir");

    let misnamed = tmp.path().join("misnamed");
    fs::create_dir_all(&misnamed).expect("create ebin");
    let other = b"{application, other, [{vsn, \"1\"}, {modules, []}]}.\n";
    fs::write(misnamed.join("demo.app"), other).expect("write demo.app");
    let result = write_companion_stubs_to_ebin(&misnamed, None, &[companion("stub")]);
    assert!(
        matches!(result, Err(CompanionBuildError::AppNameMismatch { ref expected, ref actual, .. }) if expected == "demo" && actual == "other"),
        "a sole descriptor declaring another application must be refused, got {result:?}"
    );
    assert!(!misnamed.join("stub.beam").exists());
    assert_eq!(fs::read(misnamed.join("demo.app")).expect("read"), other);

    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt as _;
        // A non-UTF-8 file name must not collapse to an empty application name
        // that a descriptor declaring `''` would then satisfy.
        let odd = tmp.path().join("odd");
        fs::create_dir_all(&odd).expect("create ebin");
        let name = std::ffi::OsStr::from_bytes(b"\xff.app");
        fs::write(
            odd.join(name),
            b"{application, '', [{vsn, \"1\"}, {modules, []}]}.\n",
        )
        .expect("write non-UTF-8 descriptor");
        let result = write_companion_stubs_to_ebin(&odd, None, &[companion("stub")]);
        assert!(
            matches!(result, Err(CompanionBuildError::Io(ref e)) if e.kind() == std::io::ErrorKind::InvalidData),
            "a non-UTF-8 descriptor name must be refused, got {result:?}"
        );
        assert!(!odd.join("stub.beam").exists());

        let linked = tmp.path().join("linked");
        fs::create_dir_all(&linked).expect("create ebin");
        let real = tmp.path().join("real.app");
        let body = b"{application, demo, [{vsn, \"1\"}, {modules, []}]}.\n";
        fs::write(&real, body).expect("write real descriptor");
        std::os::unix::fs::symlink(&real, linked.join("demo.app")).expect("symlink");
        let result = write_companion_stubs_to_ebin(&linked, None, &[companion("stub")]);
        assert!(
            result.is_err(),
            "a symlinked sole descriptor must be refused, got {result:?}"
        );
        assert!(!linked.join("stub.beam").exists());
        assert_eq!(fs::read(&real).expect("read"), body);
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

    let expected_modules = BTreeSet::from(["kv_beh", "kv_ok"]);
    let module_path = |module: &str| ebin.join(format!("{module}.beam"));
    let compiled: Vec<Vec<u8>> = expected_modules
        .iter()
        .map(|module| fs::read(module_path(module)).expect("read compiled beam"))
        .collect();

    let artifacts = discover_beam_artifacts(std::slice::from_ref(&ebin)).expect("discover beams");
    let discovered: BTreeSet<&str> = artifacts.iter().map(|a| a.module.as_str()).collect();
    assert_eq!(discovered, expected_modules);

    let report_nostamp =
        verify_beam_artifacts(&artifacts, false, &[]).expect("check without stamp");
    assert!(
        report_nostamp.summary.is_clean(),
        "unexpected diags: {:?}",
        report_nostamp.summary.diagnostics
    );
    let reported: BTreeSet<&str> = report_nostamp
        .artifacts
        .iter()
        .map(|a| a.module.as_str())
        .collect();
    assert_eq!(reported, expected_modules);
    assert!(report_nostamp.artifacts.iter().all(|a| !a.stamped_on_disk));
    for (module, original) in expected_modules.iter().zip(&compiled) {
        assert_eq!(
            &fs::read(module_path(module)).expect("read unstamped beam"),
            original,
            "checking without --stamp must leave {module}.beam untouched"
        );
    }

    let report_stamp = verify_beam_artifacts(&artifacts, true, &[]).expect("check and stamp");
    assert!(report_stamp.summary.is_clean());
    let reported: BTreeSet<&str> = report_stamp
        .artifacts
        .iter()
        .map(|a| a.module.as_str())
        .collect();
    assert_eq!(reported, expected_modules);
    assert!(
        report_stamp
            .artifacts
            .iter()
            .all(|a| a.spec_verified && a.stamped_on_disk)
    );

    // Each report row pairs its module with its input path and the bytes now on disk.
    for art in &report_stamp.artifacts {
        assert_eq!(
            art.path,
            module_path(&art.module),
            "report row must pair module {} with its discovered path",
            art.module
        );
        assert_eq!(
            fs::read(&art.path).expect("read stamped beam"),
            art.beam_bytes,
            "stamped file at {} must equal the reported payload",
            art.path.display()
        );
    }
    // Re-read the known files to confirm `-dreamvm_spec_verified(true)` persisted.
    for module in &expected_modules {
        let disk_bytes = fs::read(module_path(module)).expect("read stamped beam");
        assert!(
            is_spec_verified(&disk_bytes).expect("stamped beam parses"),
            "{module}.beam must carry the stamp on disk"
        );
    }
}

/// Compiles `module` from `src` with the pinned `erlc` and `+debug_info` into `ebin`.
fn compile_with_debug_info(ebin: &std::path::Path, module: &str, src: &str) {
    let otp = OtpInstallation::discover().expect("pinned OTP");
    let erlc = otp.executable("erlc").expect("erlc");
    fs::create_dir_all(ebin).expect("create ebin");
    let erl = ebin.parent().unwrap().join(format!("{module}.erl"));
    fs::write(&erl, src).expect("write source");
    let mut cmd = Command::new(&erlc);
    cmd.arg("+debug_info").arg("-o").arg(ebin).arg(&erl);
    let out = output_bounded(&mut cmd, Duration::from_secs(15));
    assert!(
        out.status.success(),
        "erlc failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn spec_check_refuses_a_beam_that_names_no_module() {
    let tmp = tempdir().expect("tempdir");
    let ebin = tmp.path().join("ebin");
    compile_with_debug_info(&ebin, "nameless", "-module(nameless).\n");
    let path = ebin.join("nameless.beam");
    let compiled = fs::read(&path).expect("read beam");
    let mut chunks = erly_beam::ParsedBeam::parse(&compiled)
        .expect("parse beam")
        .to_chunks();
    for chunk in &mut chunks {
        if &chunk.id == b"AtU8" {
            chunk.data = 0u32.to_be_bytes().to_vec();
        }
    }
    fs::write(&path, erly_beam::encode_chunks(&chunks).expect("encode")).expect("write beam");

    match discover_beam_artifacts(std::slice::from_ref(&ebin)) {
        Err(SpecBuildError::MissingModuleName { path: reported }) => assert_eq!(reported, path),
        other => panic!("a beam without a module name must be reported, got {other:?}"),
    }
}

/// Stamping replaces each file with a new one (a hard link to the original
/// keeps the unstamped bytes, as an in-place rewrite would not), keeps its
/// permissions, leaves no staged file behind, and stamps the file a symlinked
/// input names rather than replacing the link.
#[cfg(unix)]
#[test]
fn spec_stamping_replaces_files_whole() {
    use std::os::unix::fs::PermissionsExt;

    let tmp = tempdir().expect("tempdir");
    let ebin = tmp.path().join("ebin");
    let src = "-module(kv_mode).\n-export([get/1]).\n-spec get(binary()) -> ok.\nget(_) -> ok.\n";
    compile_with_debug_info(&ebin, "kv_mode", src);
    let path = ebin.join("kv_mode.beam");
    fs::set_permissions(&path, fs::Permissions::from_mode(0o640)).expect("chmod");
    let original = fs::read(&path).expect("read");
    let snapshot = tmp.path().join("kv_mode.snapshot");
    fs::hard_link(&path, &snapshot).expect("hard link");

    let artifacts = discover_beam_artifacts(std::slice::from_ref(&ebin)).expect("discover");
    let report = verify_beam_artifacts(&artifacts, true, &[]).expect("check and stamp");
    assert!(report.artifacts.iter().all(|a| a.stamped_on_disk));
    assert!(is_spec_verified(&fs::read(&path).expect("read")).expect("parse"));
    assert_eq!(
        fs::read(&snapshot).expect("read snapshot"),
        original,
        "stamping must replace the file, not rewrite it in place"
    );
    let mode = fs::metadata(&path).expect("metadata").permissions().mode() & 0o777;
    assert_eq!(mode, 0o640, "stamping must keep the file's permissions");
    let leftovers: Vec<_> = fs::read_dir(&ebin)
        .expect("read ebin")
        .map(|entry| entry.expect("entry").file_name())
        .collect();
    assert_eq!(leftovers, ["kv_mode.beam"], "no staged file may remain");

    let real = tmp.path().join("real");
    compile_with_debug_info(&real, "kv_link", &src.replace("kv_mode", "kv_link"));
    let link = tmp.path().join("kv_link.beam");
    std::os::unix::fs::symlink(real.join("kv_link.beam"), &link).expect("symlink");
    let artifacts = discover_beam_artifacts(std::slice::from_ref(&link)).expect("discover");
    let report = verify_beam_artifacts(&artifacts, true, &[]).expect("check and stamp");
    assert!(report.artifacts.iter().all(|a| a.stamped_on_disk));
    assert!(
        fs::symlink_metadata(&link)
            .expect("link metadata")
            .file_type()
            .is_symlink(),
        "stamping must keep the symlink"
    );
    assert!(
        is_spec_verified(&fs::read(real.join("kv_link.beam")).expect("read")).expect("parse"),
        "stamping must stamp the file the symlink names"
    );
}

/// Byte-identical copies of a module are checked once; two different images
/// of one module are refused, naming both paths.
#[test]
fn spec_check_refuses_two_different_images_of_one_module() {
    let tmp = tempdir().expect("tempdir");
    let beh = "-module(kv_beh).\n-callback get(binary()) -> {ok, integer()} | error.\n";
    let clean = "-module(kv_ok).\n-behaviour(kv_beh).\n-export([get/1]).\n\
                 -spec get(binary()) -> {ok, non_neg_integer()} | error.\nget(_K) -> {ok, 0}.\n";
    let missing = "-module(kv_ok).\n-behaviour(kv_beh).\n-export([other/0]).\nother() -> ok.\n";
    let a = tmp.path().join("a/ebin");
    let b = tmp.path().join("b/ebin");
    compile_with_debug_info(&a, "kv_beh", beh);
    compile_with_debug_info(&a, "kv_ok", clean);

    fs::create_dir_all(&b).expect("create b");
    fs::copy(a.join("kv_ok.beam"), b.join("kv_ok.beam")).expect("copy");
    let artifacts = discover_beam_artifacts(&[a.clone(), b.clone()]).expect("discover copies");
    let modules: Vec<_> = artifacts
        .iter()
        .map(|x| (x.module.as_str(), &x.path))
        .collect();
    assert_eq!(
        modules,
        [
            ("kv_beh", &a.join("kv_beh.beam")),
            ("kv_ok", &a.join("kv_ok.beam"))
        ]
    );

    compile_with_debug_info(&b, "kv_ok", missing);
    match discover_beam_artifacts(&[a.clone(), b.clone()]) {
        Err(SpecBuildError::ConflictingModule {
            module,
            first,
            second,
        }) => {
            assert_eq!(module, "kv_ok");
            assert_eq!(first, a.join("kv_ok.beam"));
            assert_eq!(second, b.join("kv_ok.beam"));
        }
        other => panic!("two images of kv_ok must be refused, got {other:?}"),
    }
}
