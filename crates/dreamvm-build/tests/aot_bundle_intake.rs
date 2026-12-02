//! Bundle AOT intake reports what it could not compile and why, and reads
//! every module form the loader accepts.

#![allow(missing_docs, clippy::missing_panics_doc)]

use std::io::{Cursor, Write};
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use dreamvm_build::aot::{
    AotBuildError, AotBuildMode, AotObjectArtifact, build_bundle_aot_frozen_atoms,
    compile_bundle_aot_objects, emit_aot_build_rs,
};
use dreamvm_build::pack_application;
use dreamvm_core_code::{ApplicationBundle, EmbeddedApplication, RuntimeBundle};
use dreamvm_core_jit::AotModuleMeta;
use dreamvm_core_word::FrozenAtomBase;
use dreamvm_test::toolchain::output_bounded;

fn otp_zip(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut out = Cursor::new(Vec::new());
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

fn frozen() -> Arc<FrozenAtomBase> {
    Arc::new(FrozenAtomBase::from_atoms(Vec::<String>::new()).unwrap())
}

#[test]
fn rejected_runtime_modules_are_named_not_counted_as_jit_refusals() {
    let bundle = RuntimeBundle::otp(
        otp_zip(&[("lib/stdlib-1/ebin/lists.beam", b"not a beam")]),
        ApplicationBundle::empty(),
    )
    .unwrap();
    let report =
        compile_bundle_aot_objects(&bundle, &frozen(), None, AotBuildMode::OpenWorld).unwrap();
    assert_eq!(report.skipped_not_admitted, 0, "{report:?}");
    let failed: Vec<&str> = report
        .load_failures
        .iter()
        .map(|failure| failure.module.as_str())
        .collect();
    assert_eq!(failed, ["lists"], "{report:?}");
}

#[test]
fn unreadable_runtime_modules_stop_the_build() {
    let mut zip_bytes = otp_zip(&[("lib/stdlib-1/ebin/maps.beam", b"bytes whose checksum lies")]);
    let cd = zip_bytes
        .windows(4)
        .position(|window| window == b"PK\x01\x02")
        .expect("central directory");
    zip_bytes[cd + 16] ^= 0xff;
    let bundle = RuntimeBundle::otp(zip_bytes, ApplicationBundle::empty()).unwrap();
    match compile_bundle_aot_objects(&bundle, &frozen(), None, AotBuildMode::OpenWorld) {
        Err(AotBuildError::BundleRead { path, .. }) => assert_eq!(path, "maps"),
        other => panic!("a module read failure must not read as absence, got {other:?}"),
    }
}

/// A module written by `erlc +compressed` is gzip-wrapped; its atoms still
/// enter the standalone frozen atom base.
#[test]
fn gzip_wrapped_modules_contribute_their_atoms() {
    let otp = dreamvm_test::toolchain::OtpInstallation::discover()
        .expect("pinned OTP installation required");
    let erlc = otp.executable("erlc").expect("erlc executable");
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("aot_gz");
    let ebin = root.join("ebin");
    std::fs::create_dir_all(&ebin).unwrap();
    let src = tmp.path().join("aot_gz_mod.erl");
    std::fs::write(
        &src,
        "-module(aot_gz_mod).\n-export([tag/0]).\ntag() -> aot_gz_only_atom.\n",
    )
    .unwrap();
    let mut cmd = Command::new(&erlc);
    cmd.args([
        "+compressed",
        "-o",
        ebin.to_str().unwrap(),
        src.to_str().unwrap(),
    ])
    .env("ERL_CRASH_DUMP", "/dev/null")
    .stdin(std::process::Stdio::null());
    let out = output_bounded(&mut cmd, Duration::from_secs(30));
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let beam = std::fs::read(ebin.join("aot_gz_mod.beam")).unwrap();
    assert_eq!(&beam[..2], b"\x1f\x8b", "erlc +compressed writes gzip");
    std::fs::write(
        ebin.join("aot_gz.app"),
        "{application, aot_gz, [{vsn, \"0.1.0\"}, {modules, [aot_gz_mod]}]}.\n",
    )
    .unwrap();
    let zip_bytes = pack_application("aot_gz", "0.1.0", &root).unwrap();
    let app = EmbeddedApplication::from_zip_bytes("aot_gz", "0.1.0", zip_bytes).unwrap();
    let bundle = RuntimeBundle::minimal(ApplicationBundle::new([app]).unwrap());

    let frozen = build_bundle_aot_frozen_atoms(&bundle, None).unwrap();
    assert!(
        frozen.lookup("aot_gz_only_atom").is_some(),
        "atoms of a gzip-wrapped module must be frozen"
    );
}

#[test]
fn build_script_quotes_object_paths() {
    let object = AotObjectArtifact {
        stem: "odd\"stem".to_owned(),
        object_bytes: Vec::new(),
        meta: AotModuleMeta {
            module_name: "odd".to_owned(),
            aot_key: [0; 32],
            entry_symbol: "dreamvm_aot_entry_odd".to_owned(),
            func_fast_symbols: Vec::new(),
        },
    };
    let build_rs = emit_aot_build_rs(&[object]);
    assert!(
        build_rs.contains(r#"println!("cargo:rerun-if-changed={}", ".dreamvm/aot/odd\"stem.o");"#),
        "{build_rs}"
    );
}

/// A module containing both a fast-callable function and a non-fast function
/// (`receive`) still compiles an AOT object, emitting a fast symbol for the
/// eligible function while leaving the non-fast function on the dispatcher /
/// interpreter fallback path.
#[test]
fn mixed_module_compiles_fast_functions_in_open_and_closed_world() {
    let otp = dreamvm_test::toolchain::OtpInstallation::discover()
        .expect("pinned OTP installation required");
    let erlc = otp.executable("erlc").expect("erlc executable");
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("aot_mixed");
    let ebin = root.join("ebin");
    std::fs::create_dir_all(&ebin).unwrap();
    let src = tmp.path().join("aot_mixed_mod.erl");
    std::fs::write(
        &src,
        "-module(aot_mixed_mod).\n\
         -export([fast_add/2, recv_once/0]).\n\
         fast_add(A, B) -> A + B.\n\
         recv_once() -> receive Msg -> Msg end.\n",
    )
    .unwrap();
    let mut cmd = Command::new(&erlc);
    cmd.args(["-o", ebin.to_str().unwrap(), src.to_str().unwrap()])
        .env("ERL_CRASH_DUMP", "/dev/null")
        .stdin(std::process::Stdio::null());
    let out = output_bounded(&mut cmd, Duration::from_secs(30));
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    std::fs::write(
        ebin.join("aot_mixed.app"),
        "{application, aot_mixed, [{vsn, \"0.1.0\"}, {modules, [aot_mixed_mod]}]}.\n",
    )
    .unwrap();
    let zip_bytes = pack_application("aot_mixed", "0.1.0", &root).unwrap();
    let app = EmbeddedApplication::from_zip_bytes("aot_mixed", "0.1.0", zip_bytes).unwrap();
    let bundle = RuntimeBundle::minimal(ApplicationBundle::new([app]).unwrap());
    let frozen = build_bundle_aot_frozen_atoms(&bundle, None).unwrap();

    for mode in [AotBuildMode::OpenWorld, AotBuildMode::ClosedWorld] {
        let report = compile_bundle_aot_objects(&bundle, &frozen, None, mode).unwrap();
        assert!(report.load_failures.is_empty(), "{mode:?}: {report:?}");
        assert_eq!(report.skipped_not_admitted, 0, "{mode:?}: {report:?}");
        assert_eq!(report.objects.len(), 1, "{mode:?}: {report:?}");
        let meta = &report.objects[0].meta;
        assert_eq!(meta.module_name, "aot_mixed_mod");
        let fast_count = meta
            .func_fast_symbols
            .iter()
            .filter(|s| s.is_some())
            .count();
        let non_fast_count = meta
            .func_fast_symbols
            .iter()
            .filter(|s| s.is_none())
            .count();
        assert!(
            fast_count >= 1,
            "{mode:?}: expected fast_add/2 to receive a fast AOT symbol: {:?}",
            meta.func_fast_symbols
        );
        assert!(
            non_fast_count >= 1,
            "{mode:?}: expected recv_once/0 to stay non-fast: {:?}",
            meta.func_fast_symbols
        );
        if mode == AotBuildMode::ClosedWorld {
            assert!(
                report.closed_callees >= 1,
                "expected fast_add/2 to be indexed in ClosedWorld: {report:?}"
            );
        }
    }
}
