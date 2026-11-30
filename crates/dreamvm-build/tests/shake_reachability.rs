//! Tree shaking keeps every module the shipped code can reach, including
//! modules named only by an external fun literal or kept alive by an
//! `-on_load` hook, and refuses to prune on evidence it cannot read.

#![allow(missing_docs, clippy::missing_panics_doc)]

use std::io::{Cursor, Read, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use dreamvm_build::{
    AppArchiveInput, ShakeError, ShakeMode, ShakeRoots, pack_application, shake_bundle_archives,
};
use dreamvm_core_code::RuntimeProfile;
use dreamvm_test::toolchain::output_bounded;

fn erlc() -> PathBuf {
    let otp = dreamvm_test::toolchain::OtpInstallation::discover()
        .expect("pinned OTP installation required");
    otp.executable("erlc").expect("erlc executable")
}

/// Compiles one module with the pinned `erlc` into `ebin`.
fn compile_erl(erlc: &Path, ebin: &Path, module: &str, src: &str) {
    let src_dir = ebin.parent().unwrap().join("src");
    std::fs::create_dir_all(&src_dir).unwrap();
    std::fs::create_dir_all(ebin).unwrap();
    let erl = src_dir.join(format!("{module}.erl"));
    std::fs::write(&erl, src).unwrap();
    let mut cmd = Command::new(erlc);
    cmd.args(["-o", ebin.to_str().unwrap(), erl.to_str().unwrap()])
        .env("ERL_CRASH_DUMP", "/dev/null")
        .stdin(std::process::Stdio::null());
    let out = output_bounded(&mut cmd, Duration::from_secs(30));
    assert!(
        out.status.success(),
        "erlc failed on {module}.erl: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

fn zip_names(zip_bytes: &[u8]) -> Vec<String> {
    let archive = zip::ZipArchive::new(Cursor::new(zip_bytes)).unwrap();
    let mut names: Vec<String> = archive.file_names().map(str::to_owned).collect();
    names.sort();
    names
}

fn shake(apps: &[AppArchiveInput], otp_zip: Option<&[u8]>) -> Result<Vec<String>, ShakeError> {
    let profile = if otp_zip.is_some() {
        RuntimeProfile::Otp
    } else {
        RuntimeProfile::Minimal
    };
    let report = shake_bundle_archives(
        ShakeMode::Modules,
        profile,
        apps,
        otp_zip,
        None,
        &ShakeRoots::default(),
    )?;
    let mut names = zip_names(&report.apps[0].zip_bytes);
    if let Some(otp) = &report.otp_zip_bytes {
        names.extend(zip_names(otp));
    }
    Ok(names)
}

/// Builds `reach_probe`, whose start callback reaches `reach_fun_target` only
/// through `fun reach_fun_target:f/1` (a `LitT` export literal, absent from the
/// import and atom tables), and whose `reach_on_load` module is referenced by
/// nothing but runs an `-on_load` hook when the application loads.
fn reach_probe(erlc: &Path, root: &Path) -> AppArchiveInput {
    let ebin = root.join("ebin");
    compile_erl(
        erlc,
        &ebin,
        "reach_entry",
        "-module(reach_entry).\n-export([start/2]).\n\
         start(_, _) -> {ok, spawn(fun() -> lists:map(fun reach_fun_target:f/1, [1]) end)}.\n",
    );
    compile_erl(
        erlc,
        &ebin,
        "reach_fun_target",
        "-module(reach_fun_target).\n-export([f/1]).\nf(X) -> {reach_tag, X, [a, b]}.\n",
    );
    compile_erl(
        erlc,
        &ebin,
        "reach_on_load",
        "-module(reach_on_load).\n-on_load(init/0).\n\
         init() -> persistent_term:put(reach_on_load, loaded).\n",
    );
    compile_erl(
        erlc,
        &ebin,
        "reach_dead",
        "-module(reach_dead).\n-export([never/0]).\nnever() -> dead.\n",
    );
    std::fs::write(
        ebin.join("reach_probe.app"),
        "{application, reach_probe, [{vsn, \"0.1.0\"}, \
         {modules, [reach_entry, reach_fun_target, reach_on_load, reach_dead]}, \
         {applications, [kernel, stdlib]}, {mod, {reach_entry, []}}]}.\n",
    )
    .unwrap();
    AppArchiveInput {
        name: "reach_probe".to_owned(),
        version: "0.1.0".to_owned(),
        zip_bytes: pack_application("reach_probe", "0.1.0", root).unwrap(),
    }
}

#[test]
fn shake_keeps_external_fun_targets_and_on_load_modules() {
    let tmp = tempfile::tempdir().unwrap();
    let app = reach_probe(&erlc(), &tmp.path().join("reach_probe"));
    let names = shake(&[app], None).expect("shake");
    for kept in ["reach_entry", "reach_fun_target", "reach_on_load"] {
        assert!(
            names.contains(&format!("ebin/{kept}.beam")),
            "{kept} is reachable and must survive: {names:?}"
        );
    }
    assert!(
        !names.contains(&"ebin/reach_dead.beam".to_owned()),
        "unreachable reach_dead must be pruned: {names:?}"
    );
}

/// Replaces `entry` in an application archive, leaving every other member as is.
fn replace_member(zip_bytes: &[u8], entry: &str, bytes: &[u8]) -> Vec<u8> {
    let mut input = zip::ZipArchive::new(Cursor::new(zip_bytes)).unwrap();
    let mut out = Cursor::new(Vec::new());
    {
        let mut writer = zip::ZipWriter::new(&mut out);
        for idx in 0..input.len() {
            let mut member = input.by_index(idx).unwrap();
            let name = member.name().to_owned();
            let mut payload = Vec::new();
            member.read_to_end(&mut payload).unwrap();
            writer
                .start_file(name.as_str(), zip::write::FileOptions::default())
                .unwrap();
            writer
                .write_all(if name == entry { bytes } else { &payload })
                .unwrap();
        }
        writer.finish().unwrap();
    }
    out.into_inner()
}

/// Corrupts the first literal's external-term version byte, which the
/// container parser accepts and only literal decoding rejects.
fn corrupt_first_literal(beam: &[u8]) -> Vec<u8> {
    let at = beam
        .windows(4)
        .position(|window| window == b"LitT")
        .expect("module has a literal table");
    let mut bytes = beam.to_vec();
    // `LitT` id, chunk size, uncompressed marker, literal count, literal size.
    let version = at + 4 + 4 + 4 + 4 + 4;
    assert_eq!(bytes[version], 131, "uncompressed OTP literal table");
    bytes[version] = 0;
    bytes
}

#[test]
fn shake_refuses_modules_whose_references_cannot_be_read() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("reach_probe");
    let app = reach_probe(&erlc(), &root);
    let target = std::fs::read(root.join("ebin/reach_fun_target.beam")).unwrap();

    for (label, bytes) in [
        ("literal table", corrupt_first_literal(&target)),
        ("container", b"FOR1 not a beam".to_vec()),
    ] {
        let broken = AppArchiveInput {
            zip_bytes: replace_member(&app.zip_bytes, "ebin/reach_fun_target.beam", &bytes),
            ..app.clone()
        };
        match shake(&[broken], None) {
            Err(ShakeError::UnreadableBeam { archive, entry, .. }) => {
                assert_eq!(archive, "reach_probe", "{label}");
                assert_eq!(entry, "ebin/reach_fun_target.beam", "{label}");
            }
            other => panic!("unreadable {label} must stop the shake, got {other:?}"),
        }
    }
}

/// A runtime application directory whose version contains a hyphen still
/// belongs to the application named before its first hyphen, as OTP's code
/// server reads it, so the hooks and descriptor of a reachable application stay.
#[test]
fn shake_owns_runtime_modules_by_the_name_before_the_first_hyphen() {
    let erlc = erlc();
    let tmp = tempfile::tempdir().unwrap();
    let rt_ebin = tmp.path().join("rt/ebin");
    compile_erl(
        &erlc,
        &rt_ebin,
        "rtx_nif",
        "-module(rtx_nif).\n-on_load(init/0).\ninit() -> erlang:load_nif(\"rtx\", 0).\n",
    );
    let app_root = tmp.path().join("rtx_user");
    let app_ebin = app_root.join("ebin");
    compile_erl(
        &erlc,
        &app_ebin,
        "rtx_user",
        "-module(rtx_user).\n-export([start/2]).\nstart(_, _) -> {ok, self()}.\n",
    );
    std::fs::write(
        app_ebin.join("rtx_user.app"),
        "{application, rtx_user, [{vsn, \"0.1.0\"}, {modules, [rtx_user]}, \
         {applications, [kernel, stdlib, rtx]}, {mod, {rtx_user, []}}]}.\n",
    )
    .unwrap();
    let app = AppArchiveInput {
        name: "rtx_user".to_owned(),
        version: "0.1.0".to_owned(),
        zip_bytes: pack_application("rtx_user", "0.1.0", &app_root).unwrap(),
    };

    let mut otp = Cursor::new(Vec::new());
    {
        let mut writer = zip::ZipWriter::new(&mut otp);
        let options =
            zip::write::FileOptions::default().compression_method(zip::CompressionMethod::Deflated);
        writer
            .start_file("lib/rtx-1.0-rc1/ebin/rtx.app", options)
            .unwrap();
        writer
            .write_all(b"{application, rtx, [{vsn, \"1.0-rc1\"}, {modules, [rtx_nif]}]}.")
            .unwrap();
        writer
            .start_file("lib/rtx-1.0-rc1/ebin/rtx_nif.beam", options)
            .unwrap();
        writer
            .write_all(&std::fs::read(rt_ebin.join("rtx_nif.beam")).unwrap())
            .unwrap();
        writer.finish().unwrap();
    }
    let names = shake(&[app], Some(&otp.into_inner())).expect("shake");
    for kept in [
        "lib/rtx-1.0-rc1/ebin/rtx.app",
        "lib/rtx-1.0-rc1/ebin/rtx_nif.beam",
    ] {
        assert!(
            names.contains(&kept.to_owned()),
            "{kept} belongs to the reachable rtx application: {names:?}"
        );
    }
}
