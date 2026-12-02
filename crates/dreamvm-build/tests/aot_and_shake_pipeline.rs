//! End-to-end verification of `dreamvm-build`'s build-time `.text` AOT emission
//! (`OpenWorld` & `ClosedWorld`) and whole-program `.beam` / `LitT` tree-shaking
//! (`ShakeMode::Modules` & `ShakeMode::Deep`).

#![allow(missing_docs, clippy::missing_errors_doc, clippy::missing_panics_doc)]

use std::io::{Cursor, Read, Write};
use std::path::Path;
use std::process::Command;

use dreamvm_build::aot::{
    AotBuildMode, build_bundle_aot_frozen_atoms, compile_bundle_aot_objects, emit_aot_build_rs,
    emit_aot_modules_rs, emit_aot_modules_rs_with_frozen_atoms,
};
use dreamvm_build::pack_application;
use dreamvm_build::shake::{AppArchiveInput, ShakeMode, ShakeRoots, shake_bundle_archives};
use dreamvm_build::snapshot::capture_bundle_snapshot;
use dreamvm_core_code::{ApplicationBundle, EmbeddedApplication, RuntimeBundle, RuntimeProfile};
use dreamvm_host_runtime::core_vm::VmIsolate;
use erly_beam::ParsedBeam;

/// Compiles `src` with the fixture's canonically checked `erlc` (resolved once per test).
fn compile_erl(erlc: &Path, ebin_dir: &Path, mod_name: &str, src: &str, extra_flags: &[&str]) {
    let src_dir = ebin_dir.parent().unwrap().join("erl_src_tmp");
    std::fs::create_dir_all(&src_dir).unwrap();
    std::fs::create_dir_all(ebin_dir).unwrap();
    let erl_path = src_dir.join(format!("{mod_name}.erl"));
    std::fs::write(&erl_path, src).unwrap();
    let mut cmd = Command::new(erlc);
    for flag in extra_flags {
        cmd.arg(flag);
    }
    let status = cmd
        .args(["-o", ebin_dir.to_str().unwrap(), erl_path.to_str().unwrap()])
        .env("ERL_CRASH_DUMP", "/dev/null")
        .stdin(std::process::Stdio::null())
        .status()
        .expect("erlc must execute");
    assert!(status.success(), "erlc failed on {mod_name}.erl");
    let _ = std::fs::remove_dir_all(&src_dir);
}

/// Evaluates `expr` with the fixture's canonically checked `erl` (resolved once per test).
fn eval_otp(erl: &Path, ebin: &Path, expr: &str) -> String {
    let full = format!("io:format(\"~w\", [{expr}]), halt(0).");
    let out = Command::new(erl)
        .args(["-noshell", "-pa", ebin.to_str().unwrap(), "-eval", &full])
        .env("ERL_CRASH_DUMP", "/dev/null")
        .stdin(std::process::Stdio::null())
        .output()
        .expect("erl oracle must execute");
    assert!(
        out.status.success(),
        "erl oracle failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap().trim().to_owned()
}

fn list_zip_beams(zip_bytes: &[u8]) -> Vec<(String, Vec<u8>)> {
    let mut archive = zip::ZipArchive::new(Cursor::new(zip_bytes)).unwrap();
    let mut out = Vec::new();
    for idx in 0..archive.len() {
        let mut f = archive.by_index(idx).unwrap();
        if f.name().ends_with(".beam") {
            let mut buf = Vec::new();
            f.read_to_end(&mut buf).unwrap();
            out.push((f.name().to_owned(), buf));
        }
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

#[test]
fn tree_shaking_modules_and_deep_prune_dead_code_preserve_dynamic_apply_and_emit_closed_aot() {
    // Resolve the pinned, canonically checked toolchain once for compilation and evaluation.
    let otp = dreamvm_test::toolchain::OtpInstallation::discover()
        .expect("pinned OTP installation required");
    otp.require_canonical_beam()
        .expect("canonical C BEAM required");
    let erlc = otp.executable("erlc").expect("erlc executable");
    let erl = otp.executable("erl").expect("erl executable");

    let tmp = tempfile::tempdir().unwrap();
    let app_root = tmp.path().join("shake_probe");
    let ebin = app_root.join("ebin");
    std::fs::create_dir_all(&ebin).unwrap();

    // Root application module (`{mod, {shake_entry, []}}`):
    // - Directly calls `shake_helper:compute/1`.
    // - Dynamically calls `apply(Target, bonus, [])` where `Target = shake_dyn_lit` lives inside a
    //   compound `LitT` tuple `{dispatch_spec, shake_dyn_lit}`!
    compile_erl(
        &erlc,
        &ebin,
        "shake_entry",
        r#"-module(shake_entry).
-export([start/2, run_probe/0, unused_big_literal_holder/1]).

start(_Type, _Args) -> {ok, self()}.

run_probe() ->
    {dispatch_spec, DynMod} = ?MODULE:unused_big_literal_holder(select),
    H = shake_helper:compute(10),
    D = apply(DynMod, bonus, []),
    K = apply(list_to_atom("shake_kept_plugin"), plug_val, []),
    H + D + K.

unused_big_literal_holder(select) ->
    {dispatch_spec, shake_dyn_lit};
unused_big_literal_holder(other) ->
    #{big_blob => <<"0123456789abcdef0123456789abcdef0123456789abcdef">>}.
"#,
        &["+debug_info"],
    );

    compile_erl(
        &erlc,
        &ebin,
        "shake_helper",
        r#"-module(shake_helper).
-export([compute/1]).
compute(X) -> X * 4.
"#,
        &["+debug_info"],
    );

    compile_erl(
        &erlc,
        &ebin,
        "shake_dyn_lit",
        r#"-module(shake_dyn_lit).
-export([bonus/0]).
bonus() -> 7.
"#,
        &["+debug_info"],
    );

    // Referenced ONLY via `list_to_atom("shake_kept_plugin")` at runtime, so `keep_modules`
    // (`"shake_kept_*"`) is what preserves it!
    compile_erl(
        &erlc,
        &ebin,
        "shake_kept_plugin",
        r#"-module(shake_kept_plugin).
-export([plug_val/0]).
plug_val() -> 100.
"#,
        &["+debug_info"],
    );

    // Completely unreachable module carrying large literals & debug info: MUST be pruned!
    compile_erl(
        &erlc,
        &ebin,
        "shake_dead_unused",
        r#"-module(shake_dead_unused).
-export([never_called/0]).
never_called() ->
    {dead_payload, <<"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa">>}.
"#,
        &["+debug_info"],
    );

    std::fs::write(
        ebin.join("shake_probe.app"),
        b"{application, shake_probe, [\
            {vsn, \"0.1.0\"},\
            {modules, [shake_entry, shake_helper, shake_dyn_lit, shake_kept_plugin, shake_dead_unused]},\
            {applications, [kernel, stdlib]},\
            {mod, {shake_entry, []}}\
        ]}.",
    )
    .unwrap();

    let otp_expected = eval_otp(&erl, &ebin, "shake_entry:run_probe()");
    assert_eq!(otp_expected, "147");

    let packed_zip = pack_application("shake_probe", "0.1.0", &app_root).unwrap();
    let app_input = [AppArchiveInput {
        name: "shake_probe".to_owned(),
        version: "0.1.0".to_owned(),
        zip_bytes: packed_zip,
    }];
    let keep = vec!["shake_kept_*".to_owned()];
    let keep_roots = ShakeRoots {
        keep_modules: &keep,
        ..ShakeRoots::default()
    };

    // 1. `ShakeMode::Modules`: prunes `shake_dead_unused.beam` while keeping `Dbgi` intact.
    let mod_report = shake_bundle_archives(
        ShakeMode::Modules,
        RuntimeProfile::Minimal,
        &app_input,
        None,
        None,
        &keep_roots,
    )
    .expect("shake modules");
    assert_eq!(mod_report.modules_before, 5);
    assert_eq!(mod_report.modules_after, 4);
    assert_eq!(mod_report.modules_pruned, 1);

    let mod_beams = list_zip_beams(&mod_report.apps[0].zip_bytes);
    let mod_names: Vec<&str> = mod_beams.iter().map(|(n, _)| n.as_str()).collect();
    assert_eq!(
        mod_names,
        vec![
            "ebin/shake_dyn_lit.beam",
            "ebin/shake_entry.beam",
            "ebin/shake_helper.beam",
            "ebin/shake_kept_plugin.beam",
        ]
    );
    // The rewritten descriptor must declare exactly the surviving modules.
    let mut mod_archive = zip::ZipArchive::new(Cursor::new(&mod_report.apps[0].zip_bytes)).unwrap();
    let mod_app_bytes = {
        let mut f = mod_archive.by_name("ebin/shake_probe.app").unwrap();
        let mut buf = Vec::new();
        f.read_to_end(&mut buf).unwrap();
        buf
    };
    let mod_app =
        erly_release::app_resource::from_source_bytes(&mod_app_bytes).expect("parse shaken .app");
    let mod_declared: Vec<&str> = mod_app.modules.iter().map(|m| m.as_str()).collect();
    assert_eq!(
        mod_declared,
        [
            "shake_entry",
            "shake_helper",
            "shake_dyn_lit",
            "shake_kept_plugin"
        ],
        "shaken descriptor must list exactly the surviving modules in declared order"
    );
    for (_, b) in &mod_beams {
        let parsed = ParsedBeam::parse(b).unwrap();
        assert!(
            parsed.chunk(b"Dbgi").is_some(),
            "`ShakeMode::Modules` must retain `Dbgi` chunks"
        );
    }

    // 2. `ShakeMode::Deep`: prunes `shake_dead_unused.beam` AND strips `Dbgi` chunks!
    let deep_report = shake_bundle_archives(
        ShakeMode::Deep,
        RuntimeProfile::Minimal,
        &app_input,
        None,
        None,
        &keep_roots,
    )
    .expect("shake deep");
    assert_eq!(deep_report.modules_pruned, 1);
    assert!(
        deep_report.chunks_stripped >= 4,
        "expected >= 4 `Dbgi` chunks stripped, got {}",
        deep_report.chunks_stripped
    );
    assert!(
        deep_report.bytes_after < mod_report.bytes_after,
        "`ShakeMode::Deep` archive ({} B) must be smaller than `ShakeMode::Modules` ({} B)",
        deep_report.bytes_after,
        mod_report.bytes_after
    );

    let deep_beams = list_zip_beams(&deep_report.apps[0].zip_bytes);
    let deep_names: Vec<&str> = deep_beams.iter().map(|(n, _)| n.as_str()).collect();
    assert_eq!(
        deep_names,
        vec![
            "ebin/shake_dyn_lit.beam",
            "ebin/shake_entry.beam",
            "ebin/shake_helper.beam",
            "ebin/shake_kept_plugin.beam",
        ],
        "Deep shake must retain exactly the Modules-mode survivor set"
    );
    for (_, b) in &deep_beams {
        let parsed = ParsedBeam::parse(b).unwrap();
        assert!(
            parsed.chunk(b"Dbgi").is_none(),
            "`ShakeMode::Deep` must strip Erlang `Dbgi` chunks"
        );
        ParsedBeam::parse_executable(b).expect("valid executable FOR1...BEAM");
    }

    // 3. Closed-World AOT emission and snapshot capture on the deep-shaken bundle. The checks
    //    below are separate witnesses: object/count/generated-source assertions cover emission,
    //    while the final in-memory snapshot restore exercises execution of the image only (it
    //    does not register or execute the emitted AOT objects; assembled execution of linked
    //    objects is covered by the CLI differential tests).
    let embedded_app = EmbeddedApplication::from_zip_bytes(
        "shake_probe",
        "0.1.0",
        deep_report.apps[0].zip_bytes.clone(),
    )
    .expect("shaken archive must pass EmbeddedApplication validation");
    let app_bundle = ApplicationBundle::new([embedded_app]).unwrap();
    let runtime_bundle =
        RuntimeBundle::from_archives(RuntimeProfile::Minimal, None, None, app_bundle).unwrap();

    let snap = capture_bundle_snapshot(&runtime_bundle).expect("capture snapshot of shaken bundle");
    let frozen = snap.frozen_atom_base().expect("snapshot FrozenAtomBase");

    let aot_report =
        compile_bundle_aot_objects(&runtime_bundle, &frozen, None, AotBuildMode::ClosedWorld)
            .expect("compile closed-world AOT objects");
    assert_eq!(
        aot_report.objects.len(),
        4,
        "all 4 surviving shaken modules must compile to `.o` against snapshot FrozenAtomBase"
    );
    assert!(
        aot_report.closed_callees >= 4,
        "closed-world index must record aggregate exported fast-callee eligibility (an aggregate count, not a per-callsite dispatch witness)"
    );
    assert!(
        aot_report.inlined_leaves >= 2,
        "closed-world index must record aggregate <= 8-insn pure leaf eligibility (candidates include `shake_helper:compute/1`, `shake_dyn_lit:bonus/0`, `shake_kept_plugin:plug_val/0`); not a per-callsite inline-substitution witness"
    );

    let aot_rs = emit_aot_modules_rs(&aot_report.objects);
    assert!(aot_rs.contains("#![allow(unsafe_code)]"));
    assert!(aot_rs.contains("pub static AOT_FROZEN_ATOMS_BYTES: Option<&'static [u8]> = None;"));
    assert!(aot_rs.contains("pub static STATIC_AOT_SPECS"));
    let build_rs = emit_aot_build_rs(&aot_report.objects);
    assert!(build_rs.contains("cargo:rustc-link-arg="));
    // Each emitted object must be paired with its own linker directive, factory symbol,
    // module name, and BEAM SHA-256 in `StaticAotModuleSpec`.
    for (idx, obj) in aot_report.objects.iter().enumerate() {
        let rel = format!(".dreamvm/aot/{}.o", obj.stem);
        let expected_link = format!(
            "println!(\"cargo:rustc-link-arg={{}}\", manifest_dir.join({rel:?}).display());"
        );
        assert!(
            build_rs.contains(&expected_link),
            "build.rs must emit rustc-link-arg for {rel}: {build_rs}"
        );
        assert!(
            aot_rs.contains(&format!("fn {}();", obj.meta.entry_symbol)),
            "aot_modules.rs must extern-declare each object's entry symbol: {}",
            obj.meta.entry_symbol
        );
        let expected_factory = format!(
            "fn make_aot_artifact_{idx}() -> StaticNativeArtifact {{\n    let entry_addr = {} as *const () as usize;",
            obj.meta.entry_symbol
        );
        assert!(
            aot_rs.contains(&expected_factory),
            "factory {idx} must bind {}: {aot_rs}",
            obj.meta.entry_symbol
        );
        let sha_lit = obj
            .meta
            .aot_key
            .iter()
            .map(|b| format!("0x{b:02x}"))
            .collect::<Vec<_>>()
            .join(", ");
        let expected_spec = format!(
            "    StaticAotModuleSpec {{\n        module_name: {:?},\n        aot_key: [{sha_lit}],\n        make_artifact: make_aot_artifact_{idx},\n    }},",
            obj.meta.module_name
        );
        assert!(
            aot_rs.contains(&expected_spec),
            "StaticAotModuleSpec[{idx}] must pair module, digest, and factory: {expected_spec}"
        );
    }

    // `--no-snapshot` AOT frozen-atom builder: compiles all 4 modules with `0` unfrozen skips!
    let nosnap_frozen = build_bundle_aot_frozen_atoms(&runtime_bundle, None)
        .expect("build standalone AOT FrozenAtomBase");
    let nosnap_report = compile_bundle_aot_objects(
        &runtime_bundle,
        &nosnap_frozen,
        None,
        AotBuildMode::OpenWorld,
    )
    .expect("compile OpenWorld AOT with standalone FrozenAtomBase");
    assert_eq!(nosnap_report.objects.len(), 4);
    assert_eq!(nosnap_report.skipped_unfrozen, 0);
    let nosnap_rs = emit_aot_modules_rs_with_frozen_atoms(&nosnap_report.objects, true);
    assert!(nosnap_rs.contains("Some(include_bytes!("));

    let static_snap: &'static dreamvm_host_runtime::core_vm::PrevalidatedBootImage =
        Box::leak(Box::new(snap));
    let mut vm = VmIsolate::from_snapshot(static_snap).expect("restore snapshot");
    let outcome = vm
        .run_scheduled_etf("shake_entry", "run_probe", &[])
        .expect("run shake_entry:run_probe/0 on deep-shaken snapshot");
    match outcome {
        dreamvm_host_runtime::core_vm::ExecOutcome::Value(val) => {
            assert_eq!(val, erly_etf::Term::SmallInteger(147));
        }
        other => panic!("expected Value(147), got {other:?}"),
    }

    // Verify runtime `.app` retention & transitive `-on_load`/NIF seeding when an
    // application references `crypto` via atom closure WITHOUT listing `crypto` in `.app`!
    let rt_tmp = tmp.path().join("rt_mock");
    let rt_ebin = rt_tmp.join("ebin");
    compile_erl(
        &erlc,
        &rt_ebin,
        "crypto",
        r#"-module(crypto).
-export([strong_bytes/1]).
-on_load(init_nif/0).
init_nif() -> erlang:load_nif("crypto", 0).
strong_bytes(N) -> N.
"#,
        &[],
    );
    compile_erl(
        &erlc,
        &rt_ebin,
        "crypto_unused_helper",
        r#"-module(crypto_unused_helper).
-export([unused/0]).
unused() -> never.
"#,
        &[],
    );
    compile_erl(
        &erlc,
        &rt_ebin,
        "snmp_dead",
        r#"-module(snmp_dead).
-export([dead/0]).
dead() -> dead.
"#,
        &[],
    );
    compile_erl(
        &erlc,
        &ebin,
        "shake_helper",
        r#"-module(shake_helper).
-export([compute/1, desired_runtime_app/0]).
compute(X) -> X * 4.
desired_runtime_app() -> crypto.
"#,
        &["+debug_info"],
    );
    let repacked_app = pack_application("shake_probe", "0.1.0", &app_root).unwrap();

    let mut otp_cursor = Cursor::new(Vec::new());
    {
        let mut zw = zip::ZipWriter::new(&mut otp_cursor);
        let opts =
            zip::write::FileOptions::default().compression_method(zip::CompressionMethod::Deflated);
        // Place `.app` entries BEFORE `.beam` entries to exercise ZIP entry order independence!
        zw.start_file("lib/crypto-5.5/ebin/crypto.app", opts)
            .unwrap();
        zw.write_all(
            b"{application, crypto, [{vsn, \"5.5\"}, {modules, [crypto, crypto_unused_helper]}, {applications, [kernel, stdlib]}]}.",
        )
        .unwrap();
        zw.start_file("lib/snmp-5.0/ebin/snmp.app", opts).unwrap();
        zw.write_all(
            b"{application, snmp, [{vsn, \"5.0\"}, {modules, [snmp_dead]}, {applications, [kernel, stdlib]}]}.",
        )
        .unwrap();
        zw.start_file("lib/crypto-5.5/ebin/crypto.beam", opts)
            .unwrap();
        zw.write_all(&std::fs::read(rt_ebin.join("crypto.beam")).unwrap())
            .unwrap();
        zw.start_file("lib/crypto-5.5/ebin/crypto_unused_helper.beam", opts)
            .unwrap();
        zw.write_all(&std::fs::read(rt_ebin.join("crypto_unused_helper.beam")).unwrap())
            .unwrap();
        zw.start_file("lib/snmp-5.0/ebin/snmp_dead.beam", opts)
            .unwrap();
        zw.write_all(&std::fs::read(rt_ebin.join("snmp_dead.beam")).unwrap())
            .unwrap();
        zw.finish().unwrap();
    }
    let mock_otp_zip = otp_cursor.into_inner();

    let rt_shaken = shake_bundle_archives(
        ShakeMode::Modules,
        RuntimeProfile::Otp,
        &[AppArchiveInput {
            name: "shake_probe".to_owned(),
            version: "0.1.0".to_owned(),
            zip_bytes: repacked_app,
        }],
        Some(&mock_otp_zip),
        None,
        &keep_roots,
    )
    .expect("shake with runtime archive");
    let shaken_otp = rt_shaken.otp_zip_bytes.expect("shaken otp.zip");
    let mut otp_arch = zip::ZipArchive::new(Cursor::new(shaken_otp)).unwrap();
    let otp_names: Vec<String> = otp_arch.file_names().map(str::to_owned).collect();
    assert!(
        otp_names
            .iter()
            .any(|n| n == "lib/crypto-5.5/ebin/crypto.app"),
        "atom-reached runtime app `crypto.app` MUST be retained: {otp_names:?}"
    );
    assert!(
        otp_names
            .iter()
            .any(|n| n == "lib/crypto-5.5/ebin/crypto.beam"),
        "atom-reached runtime app `-on_load`/NIF `crypto.beam` MUST be seeded: {otp_names:?}"
    );
    assert!(
        !otp_names.iter().any(|n| n.contains("snmp")),
        "unreferenced `snmp` app and beam MUST be pruned: {otp_names:?}"
    );
    assert!(
        !otp_names.iter().any(|n| n.contains("crypto_unused_helper")),
        "unreferenced helper module inside the reached `crypto` app MUST also be pruned: {otp_names:?}"
    );
    let crypto_app_bytes = {
        let mut f = otp_arch
            .by_name("lib/crypto-5.5/ebin/crypto.app")
            .expect("retained crypto.app");
        let mut buf = Vec::new();
        f.read_to_end(&mut buf).unwrap();
        buf
    };
    let crypto_app = erly_release::app_resource::from_source_bytes(&crypto_app_bytes)
        .expect("parse retained crypto.app");
    let crypto_declared: Vec<&str> = crypto_app.modules.iter().map(|m| m.as_str()).collect();
    assert_eq!(
        crypto_declared,
        ["crypto"],
        "retained descriptor must list exactly the surviving modules"
    );
}

/// The executable's entry module and its start applications stay reachable
/// even when no application callback or module references them.
#[test]
fn tree_shaking_keeps_the_entry_module_and_start_applications() {
    let otp = dreamvm_test::toolchain::OtpInstallation::discover()
        .expect("pinned OTP installation required");
    let erlc = otp.executable("erlc").expect("erlc executable");
    let tmp = tempfile::tempdir().unwrap();
    let app_root = tmp.path().join("roots_probe");
    let ebin = app_root.join("ebin");
    compile_erl(
        &erlc,
        &ebin,
        "roots_probe_app",
        "-module(roots_probe_app).\n-export([start/2]).\nstart(_, _) -> {ok, self()}.\n",
        &[],
    );
    compile_erl(
        &erlc,
        &ebin,
        "roots_probe_walkthrough",
        "-module(roots_probe_walkthrough).\n-export([run/0]).\nrun() -> ok.\n",
        &[],
    );
    std::fs::write(
        ebin.join("roots_probe.app"),
        "{application, roots_probe, [{vsn, \"0.1.0\"}, \
         {modules, [roots_probe_app, roots_probe_walkthrough]}, \
         {applications, [kernel, stdlib]}, {mod, {roots_probe_app, []}}]}.",
    )
    .unwrap();
    let apps = [AppArchiveInput {
        name: "roots_probe".to_owned(),
        version: "0.1.0".to_owned(),
        zip_bytes: pack_application("roots_probe", "0.1.0", &app_root).unwrap(),
    }];

    // `extra` starts the worker its callback arguments name, and includes
    // `extra_inc`, which does the same.
    let rt_ebin = tmp.path().join("rt_ebin");
    for (module, src) in [
        (
            "extra_sup",
            "-module(extra_sup).\n-export([start/2]).\nstart(_, Worker) -> Worker:start_link().\n",
        ),
        (
            "extra_worker",
            "-module(extra_worker).\n-export([start_link/0]).\nstart_link() -> {ok, self()}.\n",
        ),
        (
            "extra_inc_sup",
            "-module(extra_inc_sup).\n-export([start/2]).\nstart(_, Worker) -> Worker:start_link().\n",
        ),
        (
            "extra_inc_worker",
            "-module(extra_inc_worker).\n-export([start_link/0]).\nstart_link() -> {ok, self()}.\n",
        ),
    ] {
        compile_erl(&erlc, &rt_ebin, module, src, &[]);
    }
    let mut otp_cursor = Cursor::new(Vec::new());
    {
        let mut zw = zip::ZipWriter::new(&mut otp_cursor);
        let opts =
            zip::write::FileOptions::default().compression_method(zip::CompressionMethod::Deflated);
        zw.start_file("lib/extra-1.0/ebin/extra.app", opts).unwrap();
        zw.write_all(
            b"{application, extra, [{vsn, \"1.0\"}, {modules, [extra_sup, extra_worker]}, \
              {applications, [kernel, stdlib]}, {included_applications, [extra_inc]}, \
              {mod, {extra_sup, extra_worker}}]}.",
        )
        .unwrap();
        zw.start_file("lib/extra_inc-1.0/ebin/extra_inc.app", opts)
            .unwrap();
        zw.write_all(
            b"{application, extra_inc, [{vsn, \"1.0\"}, {modules, [extra_inc_sup, extra_inc_worker]}, \
              {applications, [kernel, stdlib]}, {mod, {extra_inc_sup, extra_inc_worker}}]}.",
        )
        .unwrap();
        for (app, module) in [
            ("extra", "extra_sup"),
            ("extra", "extra_worker"),
            ("extra_inc", "extra_inc_sup"),
            ("extra_inc", "extra_inc_worker"),
        ] {
            zw.start_file(format!("lib/{app}-1.0/ebin/{module}.beam"), opts)
                .unwrap();
            zw.write_all(&std::fs::read(rt_ebin.join(format!("{module}.beam"))).unwrap())
                .unwrap();
        }
        zw.finish().unwrap();
    }
    let otp_zip = otp_cursor.into_inner();

    let shake = |roots: &ShakeRoots<'_>| {
        let report = shake_bundle_archives(
            ShakeMode::Modules,
            RuntimeProfile::Otp,
            &apps,
            Some(&otp_zip),
            None,
            roots,
        )
        .expect("shake modules");
        let app_beams: Vec<String> = list_zip_beams(&report.apps[0].zip_bytes)
            .into_iter()
            .map(|(name, _)| name)
            .collect();
        let otp_beams: Vec<String> = list_zip_beams(&report.otp_zip_bytes.expect("shaken otp.zip"))
            .into_iter()
            .map(|(name, _)| name)
            .collect();
        (app_beams, otp_beams)
    };

    let (app_beams, otp_beams) = shake(&ShakeRoots::default());
    assert_eq!(app_beams, ["ebin/roots_probe_app.beam"]);
    assert!(otp_beams.is_empty(), "{otp_beams:?}");

    let start_apps = ["extra".to_owned()];
    let (app_beams, otp_beams) = shake(&ShakeRoots {
        entry_module: Some("roots_probe_walkthrough"),
        start_apps: &start_apps,
        ..ShakeRoots::default()
    });
    assert_eq!(
        app_beams,
        [
            "ebin/roots_probe_app.beam",
            "ebin/roots_probe_walkthrough.beam"
        ]
    );
    assert_eq!(
        otp_beams,
        [
            "lib/extra-1.0/ebin/extra_sup.beam",
            "lib/extra-1.0/ebin/extra_worker.beam",
            "lib/extra_inc-1.0/ebin/extra_inc_sup.beam",
            "lib/extra_inc-1.0/ebin/extra_inc_worker.beam",
        ]
    );
}
