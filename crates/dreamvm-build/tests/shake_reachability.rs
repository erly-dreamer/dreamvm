//! Tree shaking keeps every module the shipped code can reach, including
//! modules named only by an external fun literal or kept alive by an
//! `-on_load` hook, and refuses to prune on evidence it cannot read.

#![allow(missing_docs, clippy::missing_panics_doc)]

use std::io::{Cursor, Read, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use dreamvm_build::pack_application;
use dreamvm_build::shake::{
    AppArchiveInput, ShakeError, ShakeMode, ShakeRoots, shake_bundle_archives,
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

/// Packs one application `name` whose `ebin` holds `modules` (name, source)
/// and the descriptor `app_props` (the property list text).
fn app_with(
    erlc: &Path,
    root: &Path,
    name: &str,
    modules: &[(&str, &str)],
    app_props: &str,
) -> AppArchiveInput {
    let app_root = root.join(name);
    let ebin = app_root.join("ebin");
    for (module, src) in modules {
        compile_erl(erlc, &ebin, module, src);
    }
    std::fs::write(
        ebin.join(format!("{name}.app")),
        format!("{{application, {name}, [{{vsn, \"0.1.0\"}}, {app_props}]}}.\n"),
    )
    .unwrap();
    AppArchiveInput {
        name: name.to_owned(),
        version: "0.1.0".to_owned(),
        zip_bytes: pack_application(name, "0.1.0", &app_root).unwrap(),
    }
}

/// Writes a runtime archive from `(member, compression, bytes)` entries.
fn runtime_zip(members: &[(&str, zip::CompressionMethod, &[u8])]) -> Vec<u8> {
    let mut out = Cursor::new(Vec::new());
    {
        let mut writer = zip::ZipWriter::new(&mut out);
        for (name, method, bytes) in members {
            let options = zip::write::FileOptions::default().compression_method(*method);
            writer.start_file(*name, options).unwrap();
            writer.write_all(bytes).unwrap();
        }
        writer.finish().unwrap();
    }
    out.into_inner()
}

/// Two applications carry a module of the same name. Both images ship, so
/// what either one references survives.
#[test]
fn shake_follows_every_bundled_image_of_a_shared_module_name() {
    let erlc = erlc();
    let tmp = tempfile::tempdir().unwrap();
    let first = app_with(
        &erlc,
        tmp.path(),
        "dup_first",
        &[
            (
                "dup_entry",
                "-module(dup_entry).\n-export([start/2]).\n\
                 start(_, _) -> dup_shared:f(), {ok, self()}.\n",
            ),
            (
                "dup_shared",
                "-module(dup_shared).\n-export([f/0]).\nf() -> dup_first_dep:g().\n",
            ),
            (
                "dup_first_dep",
                "-module(dup_first_dep).\n-export([g/0]).\ng() -> first.\n",
            ),
        ],
        "{modules, [dup_entry, dup_shared, dup_first_dep]}, {mod, {dup_entry, []}}",
    );
    let second = app_with(
        &erlc,
        &tmp.path().join("second"),
        "dup_second",
        &[
            (
                "dup_shared",
                "-module(dup_shared).\n-export([f/0]).\nf() -> dup_second_dep:g().\n",
            ),
            (
                "dup_second_dep",
                "-module(dup_second_dep).\n-export([g/0]).\ng() -> second.\n",
            ),
        ],
        "{modules, [dup_shared, dup_second_dep]}",
    );
    let report = shake_bundle_archives(
        ShakeMode::Modules,
        RuntimeProfile::Minimal,
        &[first, second],
        None,
        None,
        &ShakeRoots::default(),
    )
    .expect("shake");
    let first_names = zip_names(&report.apps[0].zip_bytes);
    assert!(
        first_names.contains(&"ebin/dup_first_dep.beam".to_owned()),
        "the first dup_shared reaches dup_first_dep: {first_names:?}"
    );
    let second_names = zip_names(&report.apps[1].zip_bytes);
    assert!(
        second_names.contains(&"ebin/dup_second_dep.beam".to_owned()),
        "the second dup_shared reaches dup_second_dep: {second_names:?}"
    );
}

/// A runtime archive ships two images of one module name in two ebin
/// directories. Whichever the code path serves, its references survive.
#[test]
fn shake_follows_every_runtime_image_of_a_shared_module_name() {
    let erlc = erlc();
    let tmp = tempfile::tempdir().unwrap();
    let z_ebin = tmp.path().join("z/ebin");
    let a_ebin = tmp.path().join("a/ebin");
    compile_erl(
        &erlc,
        &z_ebin,
        "rts_shared",
        "-module(rts_shared).\n-export([f/0]).\nf() -> z.\n",
    );
    compile_erl(
        &erlc,
        &a_ebin,
        "rts_shared",
        "-module(rts_shared).\n-export([f/0]).\nf() -> rts_dep:g().\n",
    );
    compile_erl(
        &erlc,
        &a_ebin,
        "rts_dep",
        "-module(rts_dep).\n-export([g/0]).\ng() -> dep.\n",
    );
    let z_shared = std::fs::read(z_ebin.join("rts_shared.beam")).unwrap();
    let a_shared = std::fs::read(a_ebin.join("rts_shared.beam")).unwrap();
    let dep = std::fs::read(a_ebin.join("rts_dep.beam")).unwrap();
    let deflated = zip::CompressionMethod::Deflated;
    let otp = runtime_zip(&[
        ("lib/z-1/ebin/rts_shared.beam", deflated, &z_shared),
        ("lib/a-1/ebin/rts_shared.beam", deflated, &a_shared),
        ("lib/a-1/ebin/rts_dep.beam", deflated, &dep),
    ]);
    let app = app_with(
        &erlc,
        tmp.path(),
        "rts_user",
        &[(
            "rts_user",
            "-module(rts_user).\n-export([start/2]).\n\
             start(_, _) -> rts_shared:f(), {ok, self()}.\n",
        )],
        "{modules, [rts_user]}, {mod, {rts_user, []}}",
    );
    let names = shake(&[app], Some(&otp)).expect("shake");
    assert!(
        names.contains(&"lib/a-1/ebin/rts_dep.beam".to_owned()),
        "the a image of rts_shared references rts_dep: {names:?}"
    );
}

/// A library-only bundle keeps every module its archive carries, including
/// one its descriptor does not list.
#[test]
fn library_only_shake_keeps_modules_the_descriptor_omits() {
    let erlc = erlc();
    let tmp = tempfile::tempdir().unwrap();
    let app = app_with(
        &erlc,
        tmp.path(),
        "lib_only",
        &[
            (
                "lib_listed",
                "-module(lib_listed).\n-export([f/0]).\nf() -> listed.\n",
            ),
            (
                "lib_unlisted",
                "-module(lib_unlisted).\n-export([f/0]).\nf() -> unlisted.\n",
            ),
        ],
        "{modules, [lib_listed]}",
    );
    let names = shake(&[app], None).expect("shake");
    for kept in ["lib_listed", "lib_unlisted"] {
        assert!(
            names.contains(&format!("ebin/{kept}.beam")),
            "library-only bundles keep {kept}: {names:?}"
        );
    }
}

/// A `Stored` runtime module always ships, so the modules it references ship
/// with it even when nothing else reaches them.
#[test]
fn shake_keeps_what_a_stored_runtime_module_references() {
    let erlc = erlc();
    let tmp = tempfile::tempdir().unwrap();
    let rt_ebin = tmp.path().join("rt/ebin");
    compile_erl(
        &erlc,
        &rt_ebin,
        "rtz_stored",
        "-module(rtz_stored).\n-export([f/0]).\nf() -> rtz_stored_dep:g().\n",
    );
    compile_erl(
        &erlc,
        &rt_ebin,
        "rtz_stored_dep",
        "-module(rtz_stored_dep).\n-export([g/0]).\ng() -> dep.\n",
    );
    let stored = std::fs::read(rt_ebin.join("rtz_stored.beam")).unwrap();
    let dep = std::fs::read(rt_ebin.join("rtz_stored_dep.beam")).unwrap();
    let otp = runtime_zip(&[
        (
            "lib/rtz-1/ebin/rtz_stored.beam",
            zip::CompressionMethod::Stored,
            &stored,
        ),
        (
            "lib/rtz-1/ebin/rtz_stored_dep.beam",
            zip::CompressionMethod::Deflated,
            &dep,
        ),
    ]);
    let app = app_with(
        &erlc,
        tmp.path(),
        "rtz_user",
        &[(
            "rtz_user",
            "-module(rtz_user).\n-export([start/2]).\nstart(_, _) -> {ok, self()}.\n",
        )],
        "{modules, [rtz_user]}, {mod, {rtz_user, []}}",
    );
    let names = shake(&[app], Some(&otp)).expect("shake");
    assert!(
        names.contains(&"lib/rtz-1/ebin/rtz_stored_dep.beam".to_owned()),
        "the kept rtz_stored references rtz_stored_dep: {names:?}"
    );
}

#[test]
fn shake_refuses_a_runtime_boot_script_it_cannot_read() {
    let tmp = tempfile::tempdir().unwrap();
    let app = reach_probe(&erlc(), &tmp.path().join("reach_probe"));
    let otp = runtime_zip(&[(
        "bin/start.boot",
        zip::CompressionMethod::Deflated,
        b"not a boot script",
    )]);
    match shake(&[app], Some(&otp)) {
        Err(ShakeError::UnreadableBoot { archive, entry, .. }) => {
            assert_eq!(archive, "otp.zip");
            assert_eq!(entry, "bin/start.boot");
        }
        other => panic!("an unreadable boot script must stop the shake, got {other:?}"),
    }
}

/// Trimming a runtime descriptor's module list keeps every other property it
/// declares, including an external fun in its environment.
#[test]
fn shake_rewrites_a_runtime_descriptor_with_an_external_fun() {
    let erlc = erlc();
    let tmp = tempfile::tempdir().unwrap();
    let rt_ebin = tmp.path().join("rt/ebin");
    compile_erl(
        &erlc,
        &rt_ebin,
        "rtw_dead",
        "-module(rtw_dead).\n-export([f/0]).\nf() -> dead.\n",
    );
    let dead = std::fs::read(rt_ebin.join("rtw_dead.beam")).unwrap();
    let descriptor: &[u8] = b"{application, rtw, [{vsn, \"1\"}, {modules, [rtw_dead]}, \
                             {env, [{callback, fun erlang:length/1}]}]}.";
    let deflated = zip::CompressionMethod::Deflated;
    let otp = runtime_zip(&[
        ("lib/rtw-1/ebin/rtw.app", deflated, descriptor),
        ("lib/rtw-1/ebin/rtw_dead.beam", deflated, &dead),
    ]);
    let app = app_with(
        &erlc,
        tmp.path(),
        "rtw_user",
        &[(
            "rtw_user",
            "-module(rtw_user).\n-export([start/2]).\nstart(_, _) -> {ok, self()}.\n",
        )],
        "{modules, [rtw_user]}, {applications, [kernel, stdlib, rtw]}, {mod, {rtw_user, []}}",
    );
    let report = shake_bundle_archives(
        ShakeMode::Modules,
        RuntimeProfile::Otp,
        &[app],
        Some(&otp),
        None,
        &ShakeRoots::default(),
    )
    .expect("shake");
    let shaken = report.otp_zip_bytes.expect("shaken runtime archive");
    let mut archive = zip::ZipArchive::new(Cursor::new(shaken)).unwrap();
    assert!(archive.by_name("lib/rtw-1/ebin/rtw_dead.beam").is_err());
    let mut rewritten = Vec::new();
    archive
        .by_name("lib/rtw-1/ebin/rtw.app")
        .unwrap()
        .read_to_end(&mut rewritten)
        .unwrap();
    let parsed = erly_release::app_resource::from_source_bytes(&rewritten)
        .expect("the rewritten descriptor parses");
    assert!(parsed.modules.is_empty(), "{parsed:?}");
    let text = String::from_utf8(rewritten).unwrap();
    assert!(text.contains("fun erlang:length/1"), "{text}");
}
