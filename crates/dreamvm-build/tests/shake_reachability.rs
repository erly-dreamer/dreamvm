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

/// A runtime application keeps its hooks and descriptor wherever its
/// directory lives: an ebin with a descriptor belongs to the application the
/// descriptor names, and one without falls back to the directory name before
/// its first hyphen, as OTP's code server reads it. Files outside `ebin/`,
/// even with a `.beam` extension, are resources.
#[test]
fn shake_owns_runtime_modules_by_their_application() {
    let erlc = erlc();
    let tmp = tempfile::tempdir().unwrap();
    let rt_ebin = tmp.path().join("rt/ebin");
    compile_erl(
        &erlc,
        &rt_ebin,
        "rtx_nif",
        "-module(rtx_nif).\n-on_load(init/0).\ninit() -> erlang:load_nif(\"rtx\", 0).\n",
    );
    compile_erl(
        &erlc,
        &rt_ebin,
        "rty_nif",
        "-module(rty_nif).\n-on_load(init/0).\ninit() -> erlang:load_nif(\"rty\", 0).\n",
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
         {applications, [kernel, stdlib, rtx, rty]}, {mod, {rtx_user, []}}]}.\n",
    )
    .unwrap();
    let app = AppArchiveInput {
        name: "rtx_user".to_owned(),
        version: "0.1.0".to_owned(),
        zip_bytes: pack_application("rtx_user", "0.1.0", &app_root).unwrap(),
    };

    let rtx_nif = std::fs::read(rt_ebin.join("rtx_nif.beam")).unwrap();
    let rty_nif = std::fs::read(rt_ebin.join("rty_nif.beam")).unwrap();
    let kept: [(&str, &[u8]); 5] = [
        (
            "lib/relocated-1/ebin/rtx.app",
            b"{application, rtx, [{vsn, \"1\"}, {modules, [rtx_nif]}]}.",
        ),
        ("lib/relocated-1/ebin/rtx_nif.beam", &rtx_nif),
        ("lib/relocated-1/priv/data.beam", b"resource bytes"),
        ("lib/rty-1.0-rc1/ebin/rty_nif.beam", &rty_nif),
        ("lib/rty-1.0-rc1/ebin/.beam", b"resource bytes"),
    ];
    let mut otp = Cursor::new(Vec::new());
    {
        let mut writer = zip::ZipWriter::new(&mut otp);
        let options =
            zip::write::FileOptions::default().compression_method(zip::CompressionMethod::Deflated);
        for (name, bytes) in kept {
            writer.start_file(name, options).unwrap();
            writer.write_all(bytes).unwrap();
        }
        writer.finish().unwrap();
    }
    let names = shake(&[app], Some(&otp.into_inner())).expect("shake");
    for (name, _) in kept {
        assert!(
            names.contains(&name.to_owned()),
            "{name} belongs to a reachable runtime application: {names:?}"
        );
    }
}

/// Moves `beam`'s literal table behind a decoy table of the same size whose
/// literals name nothing. Like ERTS, DREAM's loader uses the last occurrence of
/// a chunk, so the module still runs with its real literals.
fn with_decoy_literal_table(beam: &[u8]) -> Vec<u8> {
    let parsed = erly_beam::ParsedBeam::parse(beam).unwrap();
    let count = parsed.literals().unwrap().unwrap().len() as u32;
    let mut decoy = Vec::new();
    decoy.extend_from_slice(&0u32.to_be_bytes());
    decoy.extend_from_slice(&count.to_be_bytes());
    for _ in 0..count {
        let literal = [131, 119, 5, b'd', b'e', b'c', b'o', b'y'];
        decoy.extend_from_slice(&(literal.len() as u32).to_be_bytes());
        decoy.extend_from_slice(&literal);
    }
    let mut chunks = Vec::new();
    for chunk in parsed.to_chunks() {
        if &chunk.id == b"LitT" {
            chunks.push(erly_beam::Chunk {
                id: *b"LitT",
                data: decoy.clone(),
            });
        }
        chunks.push(chunk);
    }
    erly_beam::encode_chunks(&chunks).unwrap()
}

#[test]
fn shake_reads_the_literal_table_the_loader_uses() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("reach_probe");
    reach_probe(&erlc(), &root);
    let entry = root.join("ebin/reach_entry.beam");
    std::fs::write(
        &entry,
        with_decoy_literal_table(&std::fs::read(&entry).unwrap()),
    )
    .unwrap();
    let app = AppArchiveInput {
        name: "reach_probe".to_owned(),
        version: "0.1.0".to_owned(),
        zip_bytes: pack_application("reach_probe", "0.1.0", &root).unwrap(),
    };
    let names = shake(&[app], None).expect("shake");
    assert!(
        names.contains(&"ebin/reach_fun_target.beam".to_owned()),
        "the loader's literal table reaches reach_fun_target: {names:?}"
    );
}

/// Deep shaking a gzip-wrapped module with nothing to strip ships it unchanged.
#[test]
fn deep_shake_keeps_unchanged_modules_byte_for_byte() {
    let erlc = erlc();
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("gz_probe");
    let ebin = root.join("ebin");
    compile_erl(
        &erlc,
        &ebin,
        "gz_entry",
        "-module(gz_entry).\n-export([start/2]).\nstart(_, _) -> {ok, self()}.\n",
    );
    let compiled = std::fs::read(ebin.join("gz_entry.beam")).unwrap();
    let mut chunks = erly_beam::ParsedBeam::parse(&compiled).unwrap().to_chunks();
    chunks.retain(|chunk| !matches!(&chunk.id, b"Abst" | b"Docs" | b"ExDc" | b"Dbgi"));
    let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    gz.write_all(&erly_beam::encode_chunks(&chunks).unwrap())
        .unwrap();
    let gzipped = gz.finish().unwrap();
    std::fs::write(ebin.join("gz_entry.beam"), &gzipped).unwrap();
    std::fs::write(
        ebin.join("gz_probe.app"),
        "{application, gz_probe, [{vsn, \"0.1.0\"}, {modules, [gz_entry]}, \
         {mod, {gz_entry, []}}]}.\n",
    )
    .unwrap();
    let app = AppArchiveInput {
        name: "gz_probe".to_owned(),
        version: "0.1.0".to_owned(),
        zip_bytes: pack_application("gz_probe", "0.1.0", &root).unwrap(),
    };
    let report = shake_bundle_archives(
        ShakeMode::Deep,
        RuntimeProfile::Minimal,
        &[app],
        None,
        None,
        &ShakeRoots::default(),
    )
    .expect("deep shake");
    let mut archive = zip::ZipArchive::new(Cursor::new(&report.apps[0].zip_bytes)).unwrap();
    let mut shipped = Vec::new();
    archive
        .by_name("ebin/gz_entry.beam")
        .unwrap()
        .read_to_end(&mut shipped)
        .unwrap();
    assert_eq!(
        shipped, gzipped,
        "an unchanged module must ship its original bytes"
    );
}
