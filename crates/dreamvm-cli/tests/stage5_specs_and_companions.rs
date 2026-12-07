#![forbid(unsafe_code)]
//! End-to-end Stage 5 tests for:
//! - `dreamvm check --specs [--json] [--stamp]` (real `.beam` fixtures, clean vs failing behaviours, idempotent stamping)
//! - `[rust] companion_modules` `.beam` stub discovery, `dev --once` emission, and `CoreVm` code loading (`code:which/1`, `erlang:function_exported/3`).

mod support;

use std::fs;
use std::process::Command;
use std::time::Duration;

use dreamvm_build::companion_stubs::{
    CompanionExportSpec, CompanionModuleInput, is_spec_verified, write_companion_stubs_to_ebin,
};
use dreamvm_test::toolchain::{OtpInstallation, output_bounded};
use serde_json::Value;

fn compile_erl_to_ebin(erl_path: &std::path::Path, ebin: &std::path::Path) {
    let otp = OtpInstallation::discover().expect("pinned OTP");
    let erlc = otp.executable("erlc").expect("erlc");
    let mut cmd = Command::new(&erlc);
    cmd.arg("+debug_info").arg("-o").arg(ebin).arg(erl_path);
    let out = output_bounded(&mut cmd, Duration::from_secs(15));
    assert!(
        out.status.success(),
        "erlc {} failed:\nstdout:\n{}\nstderr:\n{}",
        erl_path.display(),
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr),
    );
}

#[test]
fn check_specs_resolves_remote_types_against_the_installed_elixir_library() {
    let tmp = support::tempdir("stage5-check-specs-library");
    let ebin = tmp.join("ebin");
    fs::create_dir_all(&ebin).unwrap();
    let erl = tmp.join("pretty.erl");
    fs::write(
        &erl,
        "-module(pretty).\n-export([render/1]).\n\
         -spec render('Elixir.Inspect.Opts':t()) -> 'Elixir.String':t().\n\
         render(_Opts) -> <<>>.\n",
    )
    .unwrap();
    compile_erl_to_ebin(&erl, &ebin);
    let elixir = dreamvm_test::toolchain::ElixirInstallation::discover().expect("pinned Elixir");

    let mut check = Command::new(support::dream_bin());
    check
        .args(["check", "--specs", "--json"])
        .arg(&ebin)
        .env("DREAMVM_ELIXIR_ROOT", elixir.root());
    let out = output_bounded(&mut check, Duration::from_secs(15));
    let report: Value = serde_json::from_slice(&out.stdout).expect("valid JSON");
    assert!(
        out.status.success() && report["clean"] == true,
        "check --specs: {report}\nstderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// A named path that no selected phase reads is a usage error, not a clean
/// check of zero modules.
#[test]
fn check_rejects_a_path_no_selected_phase_reads() {
    let tmp = support::tempdir("stage5-check-path");
    let notes = tmp.join("notes.txt");
    fs::write(&notes, "not code\n").unwrap();
    let probe = tmp.join("probe.rs");
    fs::write(&probe, "fn main() {}\n").unwrap();
    for (args, path, expected) in [
        (
            &["check", "--specs"][..],
            &notes,
            "is not a `.rs` file, a `.beam` file, or a directory",
        ),
        (
            &["check", "--specs", "--json"][..],
            &probe,
            "is Rust source, which only `--lint` checks",
        ),
    ] {
        let mut check = Command::new(support::dream_bin());
        check.args(args).arg(path);
        let out = output_bounded(&mut check, Duration::from_secs(15));
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(2), "{args:?}: {stderr}");
        assert!(stderr.contains(expected), "{args:?}: {stderr}");
        assert!(
            out.stdout.is_empty(),
            "{args:?}: no report on a usage error"
        );
    }
}

/// A `[project].code_paths` entry that is not a directory is reported, not dropped from the
/// roots the specs check reads.
#[test]
fn check_specs_reports_a_declared_code_path_that_is_missing() {
    let tmp = support::tempdir("stage5-check-missing-code-path");
    fs::create_dir_all(tmp.join("present_ebin")).unwrap();
    fs::write(
        tmp.join("dreamvm.toml"),
        "[project]\nruntime = \"minimal\"\ncode_paths = [\"present_ebin\", \"absent_ebin\"]\n",
    )
    .unwrap();
    let mut check = Command::new(support::dream_bin());
    check.args(["check", "--specs"]).current_dir(&tmp);
    let out = output_bounded(&mut check, Duration::from_secs(30));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(2), "{stderr}");
    assert!(
        stderr.contains("configured project.code_paths entry") && stderr.contains("absent_ebin"),
        "{stderr}"
    );
    assert!(!stderr.contains("present_ebin"), "{stderr}");
}

/// A declared `[[project.applications]]` entry without an `ebin` directory is reported, even
/// when nothing needs compiling, instead of being filtered out of the roots and passing.
#[test]
fn check_specs_reports_a_declared_application_whose_ebin_is_missing() {
    let tmp = support::tempdir("stage5-check-missing-app-ebin");
    fs::create_dir_all(tmp.join("vendor/present/ebin")).unwrap();
    fs::create_dir_all(tmp.join("vendor/absent")).unwrap();
    fs::write(
        tmp.join("dreamvm.toml"),
        "[project]\nruntime = \"minimal\"\napplications = [\
         { name = \"present\", version = \"1\", path = \"vendor/present\" }, \
         { name = \"absent\", version = \"1\", path = \"vendor/absent\" }]\n",
    )
    .unwrap();
    let mut check = Command::new(support::dream_bin());
    check
        .args(["check", "--specs", "--no-compile"])
        .current_dir(&tmp);
    let out = output_bounded(&mut check, Duration::from_secs(30));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(2), "{stderr}");
    assert!(
        stderr.contains("declared application `absent`") && stderr.contains("vendor/absent"),
        "{stderr}"
    );
    assert!(!stderr.contains("`present`"), "{stderr}");
}

/// A manifest that does not parse is reported, not replaced by default discovery.
#[test]
fn check_reports_a_manifest_that_does_not_parse() {
    let tmp = support::tempdir("stage5-check-bad-manifest");
    fs::write(
        tmp.join("dreamvm.toml"),
        "[project\nruntime = \"minimal\"\n",
    )
    .unwrap();
    for phase in ["--only-config", "--specs", "--lint"] {
        let mut check = Command::new(support::dream_bin());
        check.args(["check", phase]).current_dir(&tmp);
        let out = output_bounded(&mut check, Duration::from_secs(30));
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(2), "{phase}: {stderr}");
        assert!(stderr.contains("dreamvm.toml"), "{phase}: {stderr}");
    }
}

#[test]
fn check_specs_verifies_stamps_and_reports_behaviour_mismatch_on_real_beams() {
    let tmp = support::tempdir("stage5-check-specs");
    let clean_dir = tmp.join("clean");
    let clean_ebin = clean_dir.join("ebin");
    fs::create_dir_all(&clean_ebin).unwrap();

    let beh_erl = clean_dir.join("worker_beh.erl");
    fs::write(
        &beh_erl,
        "-module(worker_beh).\n-callback handle(binary()) -> {ok, integer()} | error.\n",
    )
    .unwrap();
    let impl_erl = clean_dir.join("worker_ok.erl");
    fs::write(
        &impl_erl,
        "-module(worker_ok).\n-behaviour(worker_beh).\n-export([handle/1]).\n-spec handle(binary()) -> {ok, non_neg_integer()} | error.\nhandle(_B) -> {ok, 1}.\n",
    )
    .unwrap();
    compile_erl_to_ebin(&beh_erl, &clean_ebin);
    compile_erl_to_ebin(&impl_erl, &clean_ebin);

    let bin = support::dream_bin();

    // 1. Clean `dreamvm check --specs --json` before stamping.
    let mut check_json = Command::new(&bin);
    check_json
        .args(["check", "--specs", "--json"])
        .arg(&clean_ebin);
    let out = output_bounded(&mut check_json, Duration::from_secs(15));
    assert!(
        out.status.success(),
        "clean check --specs failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let parsed: Value = serde_json::from_slice(&out.stdout).expect("valid JSON");
    assert_eq!(parsed["clean"], true);
    assert_eq!(parsed["checked_modules"], 2);
    assert_eq!(parsed["stamped_modules"].as_array().unwrap().len(), 0);

    // 2. `dreamvm check --specs --stamp --json` stamps both `.beam` files on disk.
    let mut check_stamp = Command::new(&bin);
    check_stamp
        .args(["check", "--specs", "--stamp", "--json"])
        .arg(&clean_ebin);
    let out_stamp = output_bounded(&mut check_stamp, Duration::from_secs(15));
    assert!(out_stamp.status.success());
    let stamped_json: Value = serde_json::from_slice(&out_stamp.stdout).expect("valid JSON");
    assert_eq!(stamped_json["clean"], true);
    assert_eq!(stamped_json["stamped_modules"].as_array().unwrap().len(), 2);

    for mod_name in ["worker_beh", "worker_ok"] {
        let bytes = fs::read(clean_ebin.join(format!("{mod_name}.beam"))).unwrap();
        assert!(
            is_spec_verified(&bytes).unwrap(),
            "{mod_name} must be stamped"
        );
    }

    // 3. Re-running `--stamp` is idempotent (0 newly stamped).
    let mut recheck = Command::new(&bin);
    recheck
        .args(["check", "--specs", "--stamp", "--json"])
        .arg(&clean_ebin);
    let out_re = output_bounded(&mut recheck, Duration::from_secs(15));
    assert!(out_re.status.success());
    let re_json: Value = serde_json::from_slice(&out_re.stdout).expect("valid JSON");
    assert_eq!(re_json["stamped_modules"].as_array().unwrap().len(), 0);

    // 4. Failing behaviour implementation fails with non-zero exit code & JSON diagnostic.
    let bad_dir = tmp.join("bad");
    let bad_ebin = bad_dir.join("ebin");
    fs::create_dir_all(&bad_ebin).unwrap();
    compile_erl_to_ebin(&beh_erl, &bad_ebin);
    let bad_erl = bad_dir.join("worker_bad.erl");
    fs::write(
        &bad_erl,
        "-module(worker_bad).\n-behaviour(worker_beh).\n-export([other/0]).\nother() -> ok.\n",
    )
    .unwrap();
    compile_erl_to_ebin(&bad_erl, &bad_ebin);

    let mut check_bad = Command::new(&bin);
    check_bad
        .args(["check", "--specs", "--json"])
        .arg(&bad_ebin);
    let out_bad = output_bounded(&mut check_bad, Duration::from_secs(15));
    assert!(!out_bad.status.success(), "missing callback must fail");
    let bad_json: Value = serde_json::from_slice(&out_bad.stdout).expect("valid JSON");
    assert_eq!(bad_json["clean"], false);
    assert!(
        bad_json["diagnostics"]
            .as_array()
            .unwrap()
            .iter()
            .any(|d| d["kind"] == "missing_callback"),
        "expected missing_callback diagnostic: {bad_json}"
    );
}

#[test]
fn companion_modules_stubs_are_discoverable_by_code_which_and_function_exported() {
    let tmp = support::tempdir("stage5-companions");
    let ebin = tmp.join("ebin");
    fs::create_dir_all(&ebin).unwrap();
    fs::write(
        ebin.join("demo_companions.app"),
        b"{application, demo_companions, [{vsn, \"0.1.0\"}, {modules, []}]}.\n",
    )
    .unwrap();

    let companion = CompanionModuleInput {
        module: "rust_math_stub".to_owned(),
        exports: vec![
            CompanionExportSpec {
                name: "scale".to_owned(),
                arity: 2,
                drmt_spec: None,
            },
            CompanionExportSpec {
                name: "version".to_owned(),
                arity: 0,
                drmt_spec: None,
            },
        ],
        spec_verified: true,
        rust_crate: Some("rust_math".to_owned()),
    };
    write_companion_stubs_to_ebin(&ebin, None, &[companion]).expect("write companion stub");

    // Compile a real caller `.beam` that checks `code:which/1` and `erlang:function_exported/3`.
    let probe_erl = tmp.join("companion_probe.erl");
    fs::write(
        &probe_erl,
        "-module(companion_probe).\n-export([check/0]).\ncheck() ->\n  _ = code:ensure_loaded(rust_math_stub),\n  Which = code:which(rust_math_stub),\n  E2 = erlang:function_exported(rust_math_stub, scale, 2),\n  E0 = erlang:function_exported(rust_math_stub, version, 0),\n  Missing = erlang:function_exported(rust_math_stub, missing, 1),\n  {Which =/= non_existing, E2, E0, Missing}.\n",
    )
    .unwrap();
    compile_erl_to_ebin(&probe_erl, &ebin);

    let bin = support::dream_bin();
    let mut cmd = Command::new(&bin);
    cmd.args(["run", "--pa"])
        .arg(&ebin)
        .arg(ebin.join("companion_probe.beam"))
        .arg("companion_probe:check/0");
    let out = output_bounded(&mut cmd, Duration::from_secs(15));
    assert!(
        out.status.success(),
        "dreamvm run failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr),
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert_eq!(stdout.trim(), "{true,true,true,false}");
}

#[test]
fn dev_once_synthesizes_companion_modules_from_dream_toml_and_rust_bif_sources() {
    let tmp = support::tempdir("stage5-dev-companions");
    fs::create_dir_all(tmp.join("rust_bifs/src")).unwrap();
    fs::write(
        tmp.join("rust_bifs/Cargo.toml"),
        "[package]\nname = \"math_bif\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    )
    .unwrap();
    fs::write(
        tmp.join("rust_bifs/src/lib.rs"),
        "#[bif(module = \"native_calc\", arity = 2)]\nfn sum(_ctx: u8, _args: u8) {}\n",
    )
    .unwrap();
    fs::write(
        tmp.join("dreamvm.toml"),
        "[project]\nruntime = \"minimal\"\n[rust]\nmanifest = \"rust_bifs/Cargo.toml\"\ncompanion_modules = [\"native_calc\"]\n",
    )
    .unwrap();

    let bin = support::dream_bin();
    let mut cmd = Command::new(&bin);
    cmd.args(["dev", "--once", "--no-overlay"]).arg(&tmp);
    let out = output_bounded(&mut cmd, Duration::from_secs(15));
    assert!(
        out.status.success(),
        "dreamvm dev --once failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr),
    );
    let stub_beam = tmp.join(".dreamvm/companions/ebin/native_calc.beam");
    assert!(
        stub_beam.is_file(),
        "expected companion stub at {}",
        stub_beam.display()
    );
    let bytes = fs::read(&stub_beam).unwrap();
    assert!(
        !is_spec_verified(&bytes).unwrap(),
        "a stub derived from source text must not claim spec verification"
    );
    let exports: Vec<(String, u32)> = erly_beam::ParsedBeam::parse(&bytes)
        .expect("companion stub parses")
        .exports()
        .expect("companion stub export table decodes")
        .iter()
        .map(|export| (export.name.as_str().to_owned(), export.arity))
        .collect();
    assert!(
        exports.contains(&("sum".to_owned(), 2)),
        "the stub must export the discovered `sum/2`: {exports:?}"
    );
}

#[test]
fn dev_once_drops_removed_companions_and_fails_when_the_stub_directory_is_unwritable() {
    let tmp = support::tempdir("stage5-dev-companion-reconcile");
    fs::create_dir_all(tmp.join("rust_bifs/src")).unwrap();
    fs::write(
        tmp.join("rust_bifs/Cargo.toml"),
        "[package]\nname = \"math_bif\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    )
    .unwrap();
    fs::write(
        tmp.join("rust_bifs/src/lib.rs"),
        "#[bif(module = \"native_calc\", arity = 2)]\nfn sum(_ctx: u8, _args: u8) {}\n",
    )
    .unwrap();
    let with_companion = "[project]\nruntime = \"minimal\"\n[rust]\nmanifest = \"rust_bifs/Cargo.toml\"\ncompanion_modules = [\"native_calc\"]\n";
    let run_dev_once = || {
        let mut cmd = Command::new(support::dream_bin());
        cmd.args(["dev", "--once", "--no-overlay"]).arg(&tmp);
        output_bounded(&mut cmd, Duration::from_secs(30))
    };
    let stub = tmp.join(".dreamvm/companions/ebin/native_calc.beam");

    fs::write(tmp.join("dreamvm.toml"), with_companion).unwrap();
    assert!(run_dev_once().status.success());
    assert!(stub.is_file());

    fs::write(
        tmp.join("dreamvm.toml"),
        "[project]\nruntime = \"minimal\"\n[rust]\nmanifest = \"rust_bifs/Cargo.toml\"\n",
    )
    .unwrap();
    assert!(run_dev_once().status.success());
    assert!(
        !stub.exists(),
        "a removed companion must not leave its stub behind"
    );

    fs::write(tmp.join("dreamvm.toml"), with_companion).unwrap();
    let ebin = tmp.join(".dreamvm/companions/ebin");
    fs::create_dir_all(ebin.parent().unwrap()).unwrap();
    fs::remove_dir_all(&ebin).ok();
    fs::write(&ebin, "not a directory").unwrap();
    let out = run_dev_once();
    assert!(
        !out.status.success(),
        "an unwritable companion directory must fail dev --once"
    );
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("companion"),
        "stderr:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn dev_once_builds_the_rust_binary_from_a_nested_cargo_manifest() {
    let tmp = support::tempdir("stage5-dev-nested-manifest");
    fs::create_dir_all(tmp.join(".git")).unwrap();
    fs::create_dir_all(tmp.join("nested/src")).unwrap();
    fs::write(
        tmp.join("nested/Cargo.toml"),
        "[package]\nname = \"nested_outer\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n[workspace]\n",
    )
    .unwrap();
    fs::write(tmp.join("nested/src/main.rs"), "fn main() {}\n").unwrap();
    fs::write(
        tmp.join("dreamvm.toml"),
        "[project]\nname = \"nested_outer\"\nruntime = \"none\"\n\n[rust]\nmanifest = \"nested/Cargo.toml\"\n",
    )
    .unwrap();

    let mut cmd = Command::new(support::dream_bin());
    cmd.args(["dev", "--once", "--no-overlay"])
        .arg(&tmp)
        .env_remove("DREAMVM_CONFIG")
        .env("CARGO_TARGET_DIR", tmp.join("target"));
    let out = output_bounded(&mut cmd, Duration::from_secs(120));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success(),
        "dreamvm dev --once failed:\nstderr:\n{stderr}"
    );
    assert!(
        stderr.contains("--once: built `nested_outer` at"),
        "{stderr}"
    );
}

#[test]
fn dev_once_builds_a_virtual_workspace_binary_with_the_project_context() {
    let tmp = support::tempdir("stage5-dev-virtual-workspace");
    fs::create_dir_all(tmp.join(".git")).unwrap();
    fs::create_dir_all(tmp.join("app/src/bin")).unwrap();
    fs::write(
        tmp.join("Cargo.toml"),
        "[workspace]\nmembers = [\"app\"]\nresolver = \"3\"\n",
    )
    .unwrap();
    fs::write(
        tmp.join("app/Cargo.toml"),
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    )
    .unwrap();
    // The build script proves Cargo saw the project context dev exports.
    fs::write(
        tmp.join("app/build.rs"),
        "fn main() {\n    println!(\"cargo:rerun-if-env-changed=DREAMVM_MANIFEST\");\n    \
         assert!(std::env::var_os(\"DREAMVM_MANIFEST\").is_some(), \"DREAMVM_MANIFEST not exported\");\n}\n",
    )
    .unwrap();
    fs::write(tmp.join("app/src/lib.rs"), "\n").unwrap();
    fs::write(tmp.join("app/src/bin/server.rs"), "fn main() {}\n").unwrap();
    fs::write(
        tmp.join("dreamvm.toml"),
        "[project]\nname = \"app\"\nruntime = \"none\"\n\n[rust]\nbin = \"server\"\n",
    )
    .unwrap();

    let mut cmd = Command::new(support::dream_bin());
    cmd.args(["dev", "--once", "--no-overlay"])
        .arg(&tmp)
        .env_remove("DREAMVM_MANIFEST")
        .env_remove("DREAMVM_CONFIG")
        .env("CARGO_TARGET_DIR", tmp.join("target"));
    let out = output_bounded(&mut cmd, Duration::from_secs(120));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success(),
        "dreamvm dev --once failed:\nstderr:\n{stderr}"
    );
    assert!(stderr.contains("--once: built `server` at"), "{stderr}");
}
