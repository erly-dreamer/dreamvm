//! rebar3 compile and eunit through the pinned toolchain compared against OTP.

#[allow(unused_imports)]
use crate::support;

#[cfg(unix)]
use std::path::{Path, PathBuf};
#[cfg(unix)]
use std::process::Command;
#[cfg(unix)]
use std::time::Duration;

#[cfg(unix)]
use support::cli::{
    command_output_with_timeout_drained, compat_path_symlink_dir, path_with_prepended,
};

/// Locate the pinned OTP-29 `rebar3` escript that ships with the mise Elixir
/// install. rebar3 is the Erlang-side equivalent of mix: an escript that boots
/// the OTP compiler + eunit/CT on the host VM.
#[cfg(unix)]
fn pinned_rebar3() -> Result<Option<std::path::PathBuf>, String> {
    let Some(elixir_root) = support::elixir_root() else {
        return Ok(None);
    };
    let archive_dir = elixir_root.join(".mix/elixir");
    let entries = std::fs::read_dir(&archive_dir).map_err(|error| {
        format!(
            "could not inspect pinned Elixir rebar3 directory {}: {error}",
            archive_dir.display()
        )
    })?;
    let mut candidates = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|error| {
            format!(
                "could not inspect pinned Elixir rebar3 directory {}: {error}",
                archive_dir.display()
            )
        })?;
        let candidate = entry.path().join("rebar3");
        if candidate.is_file() {
            candidates.push(candidate);
        }
    }
    candidates.sort();
    if candidates.len() != 1 {
        return Err(format!(
            "expected exactly one rebar3 escript in {}, found {candidates:?}",
            archive_dir.display()
        ));
    }
    Ok(candidates.pop())
}

/// The real-world Erlang-developer flow: a tiny hand-written rebar3 project
/// (`rebar.config` + `.app.src` + a module + an eunit suite) must `rebar3
/// compile` AND `rebar3 eunit` ON DREAM and produce the SAME results OTP does.
///
/// This is the broadest single VM-path exerciser DREAM has for the Erlang
/// toolchain: running the rebar3 escript boots the escript archive, the rebar3
/// provider graph, the OTP compiler (`compile:file/2` over `src/` and `test/`),
/// and the eunit test runner -- all on DREAM's interpreter. eunit spawns a
/// process per test, evaluates `?assert` / `?assertEqual` / `?assertError`, and
/// prints the `N tests, M failures` summary. A divergence anywhere in that
/// chain shows up as a differing summary or a differing failure block.
///
/// Two passes:
///   1. all-green -- the eunit summary must equal OTP's oracle exactly
///      (`3 tests, 0 failures`).
///   2. one deliberately-failing `?assertEqual` -- the failure block (the
///      `expected:`/`got:` diff AND the `{file, line}` location with the
///      `test/` directory component intact) must match OTP's, and the exit
///      status must be rebar3's non-zero test-failure code.
///
/// This pins the fix for the `re:run` trailing-non-participating-group
/// truncation divergence: pre-fix, `rebar_utils:version_tuple/1` crashed with
/// `badarg` (a spurious trailing `[]` from `re:run` flowed into
/// `list_to_integer/1`) and `rebar3 eunit` never reached the test run.
///
/// This test runs by default. Run it directly with `cargo test -p dreamvm-cli
/// --test dream_rebar3_compile dream_rebar3_compile_and_eunit_matches_otp -- --nocapture
/// --test-threads=1`.
#[cfg(unix)]
#[test]
fn dream_rebar3_compile_and_eunit_matches_otp() {
    let Some(otp_root) = support::otp_root() else {
        eprintln!("skip: dream_rebar3_compile_and_eunit_matches_otp requires mise-pinned OTP");
        return;
    };
    let rebar3 = match pinned_rebar3() {
        Ok(Some(path)) => path,
        Ok(None) => {
            eprintln!(
                "skip: dream_rebar3_compile_and_eunit_matches_otp requires the pinned Elixir rebar3 escript"
            );
            return;
        }
        Err(error) => panic!("invalid pinned rebar3 installation: {error}"),
    };
    let otp_escript = otp_root.join("bin/escript");
    if !otp_escript.is_file() {
        eprintln!(
            "skip: pinned OTP escript missing at {}",
            otp_escript.display()
        );
        return;
    }

    // Deadline ordering. This test runs by default, so nextest's whole-test cap
    // applies, and the cap must never fire before one of the deadlines below:
    // the cap SIGKILLs and prints "test timed out", where these panic with the
    // child's stdout and stderr. The four legs are sequential, so what has to
    // fit under the 180s cap is their SUM, not the largest one.
    //
    // Measured in a debug build -- the profile every ordinary sweep runs -- on
    // a host under parallel load: C BEAM 351ms and 300ms, DREAM 2.81s and
    // 2.96s, 6.46s for the whole test. The previous 120/300/120/300 budgets
    // summed to 840s, more than four times the cap, so no leg's diagnostic
    // could ever fire.
    //
    // The two kinds of leg are sized differently on purpose. The C BEAM legs
    // shell out to the pinned OTP escript, so DREAM's build profile does not
    // touch them and a flat constant is the honest description. The DREAM legs
    // run rebar3 on DREAM's interpreter and do pay the debug penalty, so they
    // take `scaled`. That lands at 140s in a debug build and 68s in a release
    // one, leaving the cap a real bound with room for process startup.
    let otp_eunit_timeout = std::time::Duration::from_secs(30);
    let dream_eunit_timeout = support::scaled(std::time::Duration::from_secs(4));

    // Hand-write the tiniest viable rebar3 project. We do NOT `rebar3 new` --
    // that pulls bbmustache templates and is slower; a literal project is
    // canonical and keeps the build tiny.
    let tmp = tempfile::TempDir::new().expect("create rebar3-test tempdir");
    let project = tmp.path().join("myapp");
    std::fs::create_dir_all(project.join("src")).expect("mkdir src");
    std::fs::create_dir_all(project.join("test")).expect("mkdir test");

    std::fs::write(
        project.join("rebar.config"),
        "{erl_opts, [debug_info]}.\n{deps, []}.\n",
    )
    .expect("write rebar.config");
    std::fs::write(
        project.join("src/myapp.app.src"),
        "{application, myapp,\n\
         \x20[{description, \"Tiny rebar3 probe app\"},\n\
         \x20 {vsn, \"0.1.0\"},\n\
         \x20 {registered, []},\n\
         \x20 {applications, [kernel, stdlib]},\n\
         \x20 {env, []},\n\
         \x20 {modules, []}\n\
         \x20]}.\n",
    )
    .expect("write app.src");
    std::fs::write(
        project.join("src/my_mod.erl"),
        "-module(my_mod).\n\
         -export([add/2, double/1, boom/0]).\n\
         \n\
         add(A, B) -> A + B.\n\
         double(X) -> X * 2.\n\
         boom() -> error(kaboom).\n",
    )
    .expect("write my_mod.erl");
    std::fs::write(
        project.join("test/my_mod_tests.erl"),
        "-module(my_mod_tests).\n\
         -include_lib(\"eunit/include/eunit.hrl\").\n\
         \n\
         add_test() -> ?assert(my_mod:add(2, 3) =:= 5).\n\
         double_test() -> ?assertEqual(10, my_mod:double(5)).\n\
         boom_test() -> ?assertError(kaboom, my_mod:boom()).\n",
    )
    .expect("write my_mod_tests.erl");

    // Each engine compiles its own copy of the inputs, so neither starts from
    // the other's build output.
    let dream_project = tmp.path().join("dream").join("myapp");
    copy_dir_all(&project, &dream_project).expect("copy rebar3 project for DREAM");

    // rebar3 shells out to `erlc`/`escript`; put DREAM's compat symlinks first
    // on PATH so those subprocesses are DREAM too (mirrors the mix-test flow).
    let syms = compat_path_symlink_dir();
    let dream_path = path_with_prepended(syms.path());
    let dream_bin = assert_cmd::cargo::cargo_bin("dreamvm");

    // The eunit summary line is the per-VM observable that must match.
    let summary_line = |out: &str| -> String {
        out.lines()
            .find(|l| l.contains(" tests, ") && l.contains("failures"))
            .unwrap_or("<no eunit summary line>")
            .trim()
            // Strip the trailing ANSI reset rebar3 colourises the line with so
            // the comparison is on the textual summary, identical on both VMs.
            .trim_end_matches(|c: char| {
                c == '\u{1b}' || c == '[' || c == 'm' || c.is_numeric() || c == ';'
            })
            .to_string()
    };

    // -- OTP oracle: rebar3 compile + eunit, all green. --
    let mut otp_eunit = std::process::Command::new(&otp_escript);
    otp_eunit
        .arg(&rebar3)
        .arg("eunit")
        .current_dir(&project)
        .env("REBAR_OFFLINE", "1")
        .env("PATH", path_with_prepended(otp_root.join("bin").as_path()));
    let otp = command_output_with_timeout_drained(
        otp_eunit,
        otp_eunit_timeout,
        "C BEAM rebar3 eunit (green)",
    );
    assert!(
        otp.status.success(),
        "OTP rebar3 eunit oracle must pass\nstdout:\n{}\nstderr:\n{}",
        otp.stdout,
        otp.stderr
    );
    let otp_summary = summary_line(&otp.stdout);
    assert!(
        otp_summary.contains("3 tests, 0 failures"),
        "OTP oracle summary changed; update the expectation\nsummary:{otp_summary}\nstdout:\n{}",
        otp.stdout
    );

    // DREAM: same inputs in its own directory, same commands.
    let mut dream_eunit = std::process::Command::new(&dream_bin);
    dream_eunit
        .arg("escript")
        .arg(&rebar3)
        .arg("eunit")
        .current_dir(&dream_project)
        .env("PATH", &dream_path)
        .env("DREAMVM_OTP_ROOT", &otp_root)
        .env("DREAMVM_LOG", "warn")
        .env("REBAR_OFFLINE", "1");
    let dream = command_output_with_timeout_drained(
        dream_eunit,
        dream_eunit_timeout,
        "DREAM rebar3 eunit (green)",
    );
    assert!(
        dream.status.success(),
        "DREAM rebar3 eunit must run the whole suite to a clean pass\nstdout:\n{}\nstderr:\n{}",
        dream.stdout,
        dream.stderr
    );
    assert_eq!(
        summary_line(&dream.stdout),
        otp_summary,
        "DREAM eunit summary must match OTP's exactly\nDREAM stdout:\n{}\nDREAM stderr:\n{}",
        dream.stdout,
        dream.stderr
    );

    // -- Pass 2: a deliberately-failing assertion. Both VMs must report the
    // same failure block (the expected/got diff + the {file, line} with the
    // `test/` path component) and the same non-zero exit code. --
    for root in [&project, &dream_project] {
        std::fs::write(
            root.join("test/fail_tests.erl"),
            "-module(fail_tests).\n\
             -include_lib(\"eunit/include/eunit.hrl\").\n\
             \n\
             deliberate_fail_test() -> ?assertEqual(5, my_mod:add(2, 2)).\n",
        )
        .expect("write fail_tests.erl");
    }

    // The failure block carries the assertion diff and the source location.
    // Stop at the "Finished in ..." line (non-deterministic timing).
    let failure_block = |out: &str, root: &Path| -> String {
        let mut block = Vec::new();
        let mut in_block = false;
        for l in out.lines() {
            if l.contains("Failures:") {
                in_block = true;
            }
            if in_block {
                if l.contains("Finished in") {
                    break;
                }
                block.push(l);
            }
        }
        // Each engine runs in its own project directory.
        block
            .join("\n")
            .replace(root.to_str().expect("utf8 project path"), "<project>")
    };

    let mut otp_fail = std::process::Command::new(&otp_escript);
    otp_fail
        .arg(&rebar3)
        .arg("eunit")
        .current_dir(&project)
        .env("REBAR_OFFLINE", "1")
        .env("PATH", path_with_prepended(otp_root.join("bin").as_path()));
    let otp_fail = command_output_with_timeout_drained(
        otp_fail,
        otp_eunit_timeout,
        "C BEAM rebar3 eunit (failing)",
    );
    assert!(
        !otp_fail.status.success(),
        "OTP rebar3 eunit with a failing test must exit non-zero\nstdout:\n{}",
        otp_fail.stdout
    );
    let otp_fail_block = failure_block(&otp_fail.stdout, &project);
    assert!(
        otp_fail_block.contains("test/fail_tests.erl")
            && otp_fail_block.contains("expected: 5")
            && otp_fail_block.contains("got: 4"),
        "OTP failure block must carry the assertion diff + path\nblock:\n{otp_fail_block}"
    );

    let mut dream_fail = std::process::Command::new(&dream_bin);
    dream_fail
        .arg("escript")
        .arg(&rebar3)
        .arg("eunit")
        .current_dir(&dream_project)
        .env("PATH", &dream_path)
        .env("DREAMVM_OTP_ROOT", &otp_root)
        .env("DREAMVM_LOG", "warn")
        .env("REBAR_OFFLINE", "1");
    let dream_fail = command_output_with_timeout_drained(
        dream_fail,
        dream_eunit_timeout,
        "DREAM rebar3 eunit (failing)",
    );
    assert!(
        !dream_fail.status.success(),
        "DREAM rebar3 eunit with a failing test must exit non-zero\nstdout:\n{}\nstderr:\n{}",
        dream_fail.stdout,
        dream_fail.stderr
    );
    // A numeric nonzero code from each leg: two signal deaths (no code) must not
    // pass as equal.
    let otp_code = otp_fail.status.code();
    assert!(
        otp_code.is_some_and(|code| code != 0),
        "OTP rebar3 eunit failure must exit with a nonzero code, got {:?}",
        otp_fail.status
    );
    assert_eq!(
        dream_fail.status.code(),
        otp_code,
        "DREAM rebar3 eunit failure exit code must match OTP's ({:?})",
        dream_fail.status
    );
    assert_eq!(
        failure_block(&dream_fail.stdout, &dream_project),
        otp_fail_block,
        "DREAM eunit failure block (assertion diff + source path) must match OTP's\n\
         DREAM stdout:\n{}\nDREAM stderr:\n{}",
        dream_fail.stdout,
        dream_fail.stderr
    );
}

#[cfg(unix)]
fn copy_dir_all(src: &Path, dst: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dst)?;
    for entry in std::fs::read_dir(src)? {
        let entry = entry?;
        let file_type = entry.file_type()?;
        if file_type.is_dir() {
            copy_dir_all(&entry.path(), &dst.join(entry.file_name()))?;
        } else {
            std::fs::copy(entry.path(), dst.join(entry.file_name()))?;
        }
    }
    Ok(())
}

#[cfg(unix)]
fn collect_relative_files(base: &Path) -> Vec<PathBuf> {
    fn collect(dir: &Path, base: &Path, acc: &mut Vec<PathBuf>) {
        let entries = std::fs::read_dir(dir)
            .unwrap_or_else(|error| panic!("read template dir {}: {error}", dir.display()));
        for entry in entries {
            let path = entry
                .unwrap_or_else(|error| panic!("read entry of {}: {error}", dir.display()))
                .path();
            let rel = path.strip_prefix(base).unwrap_or_else(|error| {
                panic!("{} outside {}: {error}", path.display(), base.display())
            });
            acc.push(rel.to_path_buf());
            if path.is_dir() {
                collect(&path, base, acc);
            }
        }
    }
    let mut files = Vec::new();
    collect(base, base, &mut files);
    files.sort();
    files
}

#[cfg(unix)]
fn have_ptmx() -> bool {
    Path::new("/dev/ptmx").exists()
}

/// rebar3 `new app` and `new lib` generate template project trees.
/// Both templates run bbmustache templating and file emission on the VM.
/// C BEAM and DREAM must produce identical directory and file layouts.
#[cfg(unix)]
#[test]
#[ignore = "bounded rebar3 new differential against C BEAM"]
fn dream_runs_rebar3_new_app_and_lib_like_beam() {
    let Some(otp_root) = support::otp_root() else {
        eprintln!("skip: dream_runs_rebar3_new_app_and_lib_like_beam requires mise OTP");
        return;
    };
    let rebar3 = match pinned_rebar3() {
        Ok(Some(path)) => path,
        Ok(None) => {
            eprintln!("skip: dream_runs_rebar3_new_app_and_lib_like_beam requires pinned rebar3");
            return;
        }
        Err(error) => panic!("invalid pinned rebar3 installation: {error}"),
    };
    let otp_escript = otp_root.join("bin/escript");
    if !otp_escript.is_file() {
        eprintln!(
            "skip: pinned OTP escript missing at {}",
            otp_escript.display()
        );
        return;
    }

    let syms = compat_path_symlink_dir();
    let dream_path = path_with_prepended(syms.path());
    let dream_bin = assert_cmd::cargo::cargo_bin("dreamvm");

    let otp_timeout = Duration::from_secs(30);
    let dream_timeout = support::scaled(Duration::from_secs(15));

    let otp_tmp = support::tempdir("rebar3-new-otp");
    let dream_tmp = support::tempdir("rebar3-new-dream");

    // 1. rebar3 new app sample_app
    let mut otp_new_app = Command::new(&otp_escript);
    otp_new_app
        .arg(&rebar3)
        .args(["new", "app", "sample_app"])
        .current_dir(&otp_tmp)
        .env("PATH", path_with_prepended(otp_root.join("bin").as_path()))
        .env("REBAR_OFFLINE", "1");
    let otp_res =
        command_output_with_timeout_drained(otp_new_app, otp_timeout, "OTP rebar3 new app");
    assert!(
        otp_res.status.success(),
        "OTP rebar3 new app failed:\nstdout:\n{}\nstderr:\n{}",
        otp_res.stdout,
        otp_res.stderr
    );

    let mut dream_new_app = Command::new(&dream_bin);
    dream_new_app
        .arg("escript")
        .arg(&rebar3)
        .args(["new", "app", "sample_app"])
        .current_dir(&dream_tmp)
        .env("PATH", &dream_path)
        .env("DREAMVM_OTP_ROOT", &otp_root)
        .env("DREAMVM_LOG", "warn")
        .env("REBAR_OFFLINE", "1");
    let dream_res =
        command_output_with_timeout_drained(dream_new_app, dream_timeout, "DREAM rebar3 new app");
    assert!(
        dream_res.status.success(),
        "DREAM rebar3 new app failed:\nstdout:\n{}\nstderr:\n{}",
        dream_res.stdout,
        dream_res.stderr
    );

    let otp_app_files = collect_relative_files(&otp_tmp.join("sample_app"));
    let dream_app_files = collect_relative_files(&dream_tmp.join("sample_app"));
    assert_eq!(
        dream_app_files, otp_app_files,
        "DREAM rebar3 new app files must match OTP's structure exactly"
    );
    assert!(
        dream_tmp
            .join("sample_app/src/sample_app_app.erl")
            .is_file(),
        "sample_app_app.erl must exist"
    );

    // 2. rebar3 new lib sample_lib
    let mut otp_new_lib = Command::new(&otp_escript);
    otp_new_lib
        .arg(&rebar3)
        .args(["new", "lib", "sample_lib"])
        .current_dir(&otp_tmp)
        .env("PATH", path_with_prepended(otp_root.join("bin").as_path()))
        .env("REBAR_OFFLINE", "1");
    let otp_lib_res =
        command_output_with_timeout_drained(otp_new_lib, otp_timeout, "OTP rebar3 new lib");
    assert!(
        otp_lib_res.status.success(),
        "OTP rebar3 new lib failed:\nstdout:\n{}\nstderr:\n{}",
        otp_lib_res.stdout,
        otp_lib_res.stderr
    );

    let mut dream_new_lib = Command::new(&dream_bin);
    dream_new_lib
        .arg("escript")
        .arg(&rebar3)
        .args(["new", "lib", "sample_lib"])
        .current_dir(&dream_tmp)
        .env("PATH", &dream_path)
        .env("DREAMVM_OTP_ROOT", &otp_root)
        .env("DREAMVM_LOG", "warn")
        .env("REBAR_OFFLINE", "1");
    let dream_lib_res =
        command_output_with_timeout_drained(dream_new_lib, dream_timeout, "DREAM rebar3 new lib");
    assert!(
        dream_lib_res.status.success(),
        "DREAM rebar3 new lib failed:\nstdout:\n{}\nstderr:\n{}",
        dream_lib_res.stdout,
        dream_lib_res.stderr
    );

    let otp_lib_files = collect_relative_files(&otp_tmp.join("sample_lib"));
    let dream_lib_files = collect_relative_files(&dream_tmp.join("sample_lib"));
    assert_eq!(
        dream_lib_files, otp_lib_files,
        "DREAM rebar3 new lib files must match OTP's structure exactly"
    );
    assert!(
        dream_tmp.join("sample_lib/src/sample_lib.erl").is_file(),
        "sample_lib.erl must exist"
    );
}

/// rebar3 Common Test pass and deliberate failure, cover analysis, and xref
/// analysis over the realistic `gizmo` fixture.
#[cfg(unix)]
#[test]
#[ignore = "bounded rebar3 ct, cover, and xref differential on gizmo against C BEAM"]
fn dream_runs_rebar3_ct_pass_and_fail_plus_cover_and_xref_on_gizmo_like_beam() {
    let Some(otp_root) = support::otp_root() else {
        eprintln!(
            "skip: dream_runs_rebar3_ct_pass_and_fail_plus_cover_and_xref_on_gizmo_like_beam requires mise OTP"
        );
        return;
    };
    let rebar3 = match pinned_rebar3() {
        Ok(Some(path)) => path,
        Ok(None) => {
            eprintln!(
                "skip: dream_runs_rebar3_ct_pass_and_fail_plus_cover_and_xref_on_gizmo_like_beam requires pinned rebar3"
            );
            return;
        }
        Err(error) => panic!("invalid pinned rebar3 installation: {error}"),
    };
    let otp_escript = otp_root.join("bin/escript");
    if !otp_escript.is_file() {
        eprintln!(
            "skip: pinned OTP escript missing at {}",
            otp_escript.display()
        );
        return;
    }

    let syms = compat_path_symlink_dir();
    let dream_path = path_with_prepended(syms.path());
    let dream_bin = assert_cmd::cargo::cargo_bin("dreamvm");

    let otp_timeout = Duration::from_secs(30);
    let dream_timeout = support::scaled(Duration::from_secs(20));

    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/gizmo");
    let otp_dir = support::tempdir("gizmo-ct-otp");
    let dream_dir = support::tempdir("gizmo-ct-dream");
    copy_dir_all(&fixture, &otp_dir).expect("copy gizmo to otp tempdir");
    copy_dir_all(&fixture, &dream_dir).expect("copy gizmo to dream tempdir");

    let pass_suite = "-module(gizmo_pass_SUITE).\n\
                      -include_lib(\"common_test/include/ct.hrl\").\n\
                      -export([all/0, pass_case/1]).\n\
                      all() -> [pass_case].\n\
                      pass_case(_Config) ->\n\
                          ok = application:ensure_started(gizmo),\n\
                          ok.\n";
    let fail_suite = "-module(gizmo_fail_SUITE).\n\
                      -include_lib(\"common_test/include/ct.hrl\").\n\
                      -export([all/0, fail_case/1]).\n\
                      all() -> [fail_case].\n\
                      fail_case(_Config) ->\n\
                          ct:fail(deliberate_ct_failure).\n";

    std::fs::create_dir_all(otp_dir.join("test")).expect("mkdir otp test");
    std::fs::create_dir_all(dream_dir.join("test")).expect("mkdir dream test");
    std::fs::write(otp_dir.join("test/gizmo_pass_SUITE.erl"), pass_suite)
        .expect("write otp pass suite");
    std::fs::write(dream_dir.join("test/gizmo_pass_SUITE.erl"), pass_suite)
        .expect("write dream pass suite");
    std::fs::write(otp_dir.join("test/gizmo_fail_SUITE.erl"), fail_suite)
        .expect("write otp fail suite");
    std::fs::write(dream_dir.join("test/gizmo_fail_SUITE.erl"), fail_suite)
        .expect("write dream fail suite");

    // 1. Common Test pass + cover instrumentation
    let mut otp_ct = Command::new(&otp_escript);
    otp_ct
        .arg(&rebar3)
        .args(["ct", "--suite", "test/gizmo_pass_SUITE.erl", "--cover"])
        .current_dir(&otp_dir)
        .env("PATH", path_with_prepended(otp_root.join("bin").as_path()))
        .env("REBAR_OFFLINE", "1");
    let otp_ct_res = command_output_with_timeout_drained(otp_ct, otp_timeout, "OTP rebar3 ct pass");
    assert!(
        otp_ct_res.status.success(),
        "OTP rebar3 ct pass failed:\nstdout:\n{}\nstderr:\n{}",
        otp_ct_res.stdout,
        otp_ct_res.stderr
    );
    assert!(otp_ct_res.stdout.contains("All 1 tests passed."));

    let mut dream_ct = Command::new(&dream_bin);
    dream_ct
        .arg("escript")
        .arg(&rebar3)
        .args(["ct", "--suite", "test/gizmo_pass_SUITE.erl", "--cover"])
        .current_dir(&dream_dir)
        .env("PATH", &dream_path)
        .env("DREAMVM_OTP_ROOT", &otp_root)
        .env("DREAMVM_LOG", "warn")
        .env("REBAR_OFFLINE", "1");
    let dream_ct_res =
        command_output_with_timeout_drained(dream_ct, dream_timeout, "DREAM rebar3 ct pass");
    assert!(
        dream_ct_res.status.success(),
        "DREAM rebar3 ct pass failed:\nstdout:\n{}\nstderr:\n{}",
        dream_ct_res.stdout,
        dream_ct_res.stderr
    );
    assert!(dream_ct_res.stdout.contains("All 1 tests passed."));

    // 2. Cover analysis
    let mut otp_cover = Command::new(&otp_escript);
    otp_cover
        .arg(&rebar3)
        .arg("cover")
        .current_dir(&otp_dir)
        .env("PATH", path_with_prepended(otp_root.join("bin").as_path()))
        .env("REBAR_OFFLINE", "1");
    let otp_cover_res =
        command_output_with_timeout_drained(otp_cover, otp_timeout, "OTP rebar3 cover");
    assert!(
        otp_cover_res.status.success(),
        "OTP rebar3 cover failed:\nstdout:\n{}\nstderr:\n{}",
        otp_cover_res.stdout,
        otp_cover_res.stderr
    );
    assert!(otp_cover_res.stdout.contains("cover summary written to"));

    let mut dream_cover = Command::new(&dream_bin);
    dream_cover
        .arg("escript")
        .arg(&rebar3)
        .arg("cover")
        .current_dir(&dream_dir)
        .env("PATH", &dream_path)
        .env("DREAMVM_OTP_ROOT", &otp_root)
        .env("DREAMVM_LOG", "warn")
        .env("REBAR_OFFLINE", "1");
    let dream_cover_res =
        command_output_with_timeout_drained(dream_cover, dream_timeout, "DREAM rebar3 cover");
    assert!(
        dream_cover_res.status.success(),
        "DREAM rebar3 cover failed:\nstdout:\n{}\nstderr:\n{}",
        dream_cover_res.stdout,
        dream_cover_res.stderr
    );
    assert!(dream_cover_res.stdout.contains("cover summary written to"));

    // 3. Xref analysis
    let mut otp_xref = Command::new(&otp_escript);
    otp_xref
        .arg(&rebar3)
        .arg("xref")
        .current_dir(&otp_dir)
        .env("PATH", path_with_prepended(otp_root.join("bin").as_path()))
        .env("REBAR_OFFLINE", "1");
    let otp_xref_res =
        command_output_with_timeout_drained(otp_xref, otp_timeout, "OTP rebar3 xref");
    assert!(
        otp_xref_res.status.success(),
        "OTP rebar3 xref failed:\nstdout:\n{}\nstderr:\n{}",
        otp_xref_res.stdout,
        otp_xref_res.stderr
    );
    assert!(
        otp_xref_res
            .stdout
            .contains("gizmo:config/0 is unused export (Xref)")
    );

    let mut dream_xref = Command::new(&dream_bin);
    dream_xref
        .arg("escript")
        .arg(&rebar3)
        .arg("xref")
        .current_dir(&dream_dir)
        .env("PATH", &dream_path)
        .env("DREAMVM_OTP_ROOT", &otp_root)
        .env("DREAMVM_LOG", "warn")
        .env("REBAR_OFFLINE", "1");
    let dream_xref_res =
        command_output_with_timeout_drained(dream_xref, dream_timeout, "DREAM rebar3 xref");
    assert!(
        dream_xref_res.status.success(),
        "DREAM rebar3 xref failed:\nstdout:\n{}\nstderr:\n{}",
        dream_xref_res.stdout,
        dream_xref_res.stderr
    );
    assert!(
        dream_xref_res
            .stdout
            .contains("gizmo:config/0 is unused export (Xref)")
    );

    // 4. Common Test fail
    let mut otp_fail = Command::new(&otp_escript);
    otp_fail
        .arg(&rebar3)
        .args(["ct", "--suite", "test/gizmo_fail_SUITE.erl"])
        .current_dir(&otp_dir)
        .env("PATH", path_with_prepended(otp_root.join("bin").as_path()))
        .env("REBAR_OFFLINE", "1");
    let otp_fail_res =
        command_output_with_timeout_drained(otp_fail, otp_timeout, "OTP rebar3 ct fail");
    assert!(
        !otp_fail_res.status.success(),
        "OTP rebar3 ct fail must exit non-zero"
    );
    assert!(otp_fail_res.stdout.contains("deliberate_ct_failure"));
    assert!(
        otp_fail_res
            .stdout
            .contains("Failed 1 tests. Passed 0 tests.")
    );

    let mut dream_fail = Command::new(&dream_bin);
    dream_fail
        .arg("escript")
        .arg(&rebar3)
        .args(["ct", "--suite", "test/gizmo_fail_SUITE.erl"])
        .current_dir(&dream_dir)
        .env("PATH", &dream_path)
        .env("DREAMVM_OTP_ROOT", &otp_root)
        .env("DREAMVM_LOG", "warn")
        .env("REBAR_OFFLINE", "1");
    let dream_fail_res =
        command_output_with_timeout_drained(dream_fail, dream_timeout, "DREAM rebar3 ct fail");
    assert!(
        !dream_fail_res.status.success(),
        "DREAM rebar3 ct fail must exit non-zero"
    );
    assert_eq!(dream_fail_res.status.code(), otp_fail_res.status.code());
    assert!(dream_fail_res.stdout.contains("deliberate_ct_failure"));
    assert!(
        dream_fail_res
            .stdout
            .contains("Failed 1 tests. Passed 0 tests.")
    );
}

/// rebar3 relx release construction and standalone boot against C BEAM.
#[cfg(unix)]
#[test]
#[ignore = "bounded rebar3 release differential against C BEAM"]
fn dream_runs_rebar3_release_construction_and_boot_like_beam() {
    let Some(otp_root) = support::otp_root() else {
        eprintln!(
            "skip: dream_runs_rebar3_release_construction_and_boot_like_beam requires mise OTP"
        );
        return;
    };
    let rebar3 = match pinned_rebar3() {
        Ok(Some(path)) => path,
        Ok(None) => {
            eprintln!(
                "skip: dream_runs_rebar3_release_construction_and_boot_like_beam requires pinned rebar3"
            );
            return;
        }
        Err(error) => panic!("invalid pinned rebar3 installation: {error}"),
    };
    let otp_escript = otp_root.join("bin/escript");
    if !otp_escript.is_file() {
        eprintln!(
            "skip: pinned OTP escript missing at {}",
            otp_escript.display()
        );
        return;
    }

    let syms = compat_path_symlink_dir();
    let dream_path = path_with_prepended(syms.path());
    let dream_bin = assert_cmd::cargo::cargo_bin("dreamvm");

    let otp_timeout = Duration::from_secs(30);
    let dream_timeout = support::scaled(Duration::from_secs(20));

    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/gizmo");
    let otp_dir = support::tempdir("gizmo-rel-otp");
    let dream_dir = support::tempdir("gizmo-rel-dream");
    copy_dir_all(&fixture, &otp_dir).expect("copy gizmo to otp tempdir");
    copy_dir_all(&fixture, &dream_dir).expect("copy gizmo to dream tempdir");

    let relx_config = "\n{relx, [\n\
                       \x20   {release, {gizmo, \"0.1.0\"}, [gizmo]},\n\
                       \x20   {dev_mode, false},\n\
                       \x20   {include_erts, false}\n\
                       ]}.\n";
    {
        use std::io::Write;
        let mut f = std::fs::OpenOptions::new()
            .append(true)
            .open(otp_dir.join("rebar.config"))
            .expect("open otp rebar.config");
        f.write_all(relx_config.as_bytes())
            .expect("append to otp rebar.config");
        let mut f = std::fs::OpenOptions::new()
            .append(true)
            .open(dream_dir.join("rebar.config"))
            .expect("open dream rebar.config");
        f.write_all(relx_config.as_bytes())
            .expect("append to dream rebar.config");
    }

    // 1. rebar3 release on OTP
    let mut otp_rel = Command::new(&otp_escript);
    otp_rel
        .arg(&rebar3)
        .arg("release")
        .current_dir(&otp_dir)
        .env("PATH", path_with_prepended(otp_root.join("bin").as_path()))
        .env("REBAR_OFFLINE", "1");
    let otp_rel_res =
        command_output_with_timeout_drained(otp_rel, otp_timeout, "OTP rebar3 release");
    assert!(
        otp_rel_res.status.success(),
        "OTP rebar3 release failed:\nstdout:\n{}\nstderr:\n{}",
        otp_rel_res.stdout,
        otp_rel_res.stderr
    );
    let otp_bin_script = otp_dir.join("_build/default/rel/gizmo/bin/gizmo");
    assert!(otp_bin_script.is_file(), "OTP release script must exist");
    assert!(
        otp_dir
            .join("_build/default/rel/gizmo/releases/0.1.0/start.boot")
            .is_file()
    );

    // 2. rebar3 release on DREAM
    let mut dream_rel = Command::new(&dream_bin);
    dream_rel
        .arg("escript")
        .arg(&rebar3)
        .arg("release")
        .current_dir(&dream_dir)
        .env("PATH", &dream_path)
        .env("DREAMVM_OTP_ROOT", &otp_root)
        .env("DREAMVM_LOG", "warn")
        .env("REBAR_OFFLINE", "1");
    let dream_rel_res =
        command_output_with_timeout_drained(dream_rel, dream_timeout, "DREAM rebar3 release");
    assert!(
        dream_rel_res.status.success(),
        "DREAM rebar3 release failed:\nstdout:\n{}\nstderr:\n{}",
        dream_rel_res.stdout,
        dream_rel_res.stderr
    );
    let dream_bin_script = dream_dir.join("_build/default/rel/gizmo/bin/gizmo");
    assert!(
        dream_bin_script.is_file(),
        "DREAM release script must exist"
    );
    assert!(
        dream_dir
            .join("_build/default/rel/gizmo/releases/0.1.0/start.boot")
            .is_file()
    );

    // 3. Boot release under OTP
    let mut otp_boot = Command::new(&otp_bin_script);
    otp_boot
        .args([
            "foreground",
            "-eval",
            "io:format(\"RELEASE_BOOT_SUCCESS~n\"), init:stop().",
        ])
        .env("PATH", path_with_prepended(otp_root.join("bin").as_path()));
    let otp_boot_res =
        command_output_with_timeout_drained(otp_boot, otp_timeout, "OTP release boot foreground");
    assert!(
        otp_boot_res.status.success(),
        "OTP release boot failed:\nstdout:\n{}\nstderr:\n{}",
        otp_boot_res.stdout,
        otp_boot_res.stderr
    );
    assert!(otp_boot_res.stdout.contains("RELEASE_BOOT_SUCCESS"));

    // 4. Boot release under DREAM
    let mut dream_boot = Command::new(&dream_bin_script);
    dream_boot
        .args([
            "foreground",
            "-eval",
            "io:format(\"RELEASE_BOOT_SUCCESS~n\"), init:stop().",
        ])
        .env("PATH", &dream_path)
        .env("DREAMVM_OTP_ROOT", &otp_root)
        .env("DREAMVM_LOG", "warn");
    let dream_boot_res = command_output_with_timeout_drained(
        dream_boot,
        dream_timeout,
        "DREAM release boot foreground",
    );
    assert!(
        dream_boot_res.status.success(),
        "DREAM release boot failed:\nstdout:\n{}\nstderr:\n{}",
        dream_boot_res.stdout,
        dream_boot_res.stderr
    );
    assert!(dream_boot_res.stdout.contains("RELEASE_BOOT_SUCCESS"));
}

/// rebar3 compilation of a project with a locked dependency against C BEAM.
#[cfg(unix)]
#[test]
#[ignore = "bounded rebar3 locked hex dependency differential against C BEAM"]
fn dream_runs_rebar3_locked_hex_dependency_like_beam() {
    let Some(otp_root) = support::otp_root() else {
        eprintln!("skip: dream_runs_rebar3_locked_hex_dependency_like_beam requires mise OTP");
        return;
    };
    let rebar3 = match pinned_rebar3() {
        Ok(Some(path)) => path,
        Ok(None) => {
            eprintln!(
                "skip: dream_runs_rebar3_locked_hex_dependency_like_beam requires pinned rebar3"
            );
            return;
        }
        Err(error) => panic!("invalid pinned rebar3 installation: {error}"),
    };
    let otp_escript = otp_root.join("bin/escript");
    if !otp_escript.is_file() {
        eprintln!(
            "skip: pinned OTP escript missing at {}",
            otp_escript.display()
        );
        return;
    }

    let syms = compat_path_symlink_dir();
    let dream_path = path_with_prepended(syms.path());
    let dream_bin = assert_cmd::cargo::cargo_bin("dreamvm");

    let otp_timeout = Duration::from_secs(30);
    let dream_timeout = support::scaled(Duration::from_secs(20));

    let home = std::env::var_os("HOME").map(PathBuf::from);
    let source_hex_home = std::env::var_os("HEX_HOME")
        .map(PathBuf::from)
        .or_else(|| home.as_ref().map(|path| path.join(".hex")));
    let hex_tar = source_hex_home
        .as_ref()
        .map(|path| path.join("packages/hexpm/telemetry-1.4.1.tar"));
    let rebar_tar = home
        .as_ref()
        .map(|path| path.join(".cache/rebar3/hex/hexpm/packages/telemetry-1.4.1.tar"));

    let telemetry_tar = [hex_tar, rebar_tar]
        .into_iter()
        .flatten()
        .find(|p| p.is_file());
    let Some(telemetry_tar) = telemetry_tar else {
        eprintln!(
            "skip: dream_runs_rebar3_locked_hex_dependency_like_beam requires cached telemetry-1.4.1.tar"
        );
        return;
    };

    let hex_home = support::tempdir("rebar3-hex-home");
    let cache_dir = support::tempdir("rebar3-cache-dir");

    let target_hex_pkg_dir = cache_dir.join("hex/hexpm/packages");
    std::fs::create_dir_all(&target_hex_pkg_dir).expect("create target_hex_pkg_dir");
    std::fs::copy(
        &telemetry_tar,
        target_hex_pkg_dir.join("telemetry-1.4.1.tar"),
    )
    .expect("copy telemetry tar to rebar cache");

    let hex_home_pkg_dir = hex_home.join("packages/hexpm");
    std::fs::create_dir_all(&hex_home_pkg_dir).expect("create hex_home_pkg_dir");
    std::fs::copy(&telemetry_tar, hex_home_pkg_dir.join("telemetry-1.4.1.tar"))
        .expect("copy telemetry tar to hex home");

    if let Some(source) = &source_hex_home {
        for cache_name in ["cache.bin", "cache.ets"] {
            let cache_file = source.join(cache_name);
            if cache_file.is_file() {
                std::fs::copy(&cache_file, hex_home.join(cache_name))
                    .expect("copy Hex registry cache");
            }
        }
    }
    if let Some(h) = &home {
        let packages_idx = h.join(".cache/rebar3/hex/packages.idx");
        if packages_idx.is_file() {
            let _ = std::fs::copy(&packages_idx, cache_dir.join("hex/packages.idx"));
        }
    }

    let otp_dir = support::tempdir("rebar3-hex-otp");
    let dream_dir = support::tempdir("rebar3-hex-dream");

    let rebar_config = "{erl_opts, [debug_info]}.\n{deps, [{telemetry, \"1.4.1\"}]}.\n";
    let rebar_lock = "{\"1.2.0\",\n\
                      [{<<\"telemetry\">>,{pkg,<<\"telemetry\">>,<<\"1.4.1\">>},0}]}.\n\
                      [\n\
                      {pkg_hash,[\n\
                       {<<\"telemetry\">>, <<\"AB6DE178E2B29B58E8256B92B382EA3F590A47152CA3651EA857A6CAE05AC423\">>}]},\n\
                      {pkg_hash_ext,[\n\
                       {<<\"telemetry\">>, <<\"2172E05A27531D3D31DD9782841065C50DD5C3C7699D95266B2EDD54C2DAFA1C\">>}]}\n\
                      ].\n";
    let app_src = "{application, hex_locked_app,\n\
                   \x20[{description, \"Locked hex dependency test\"},\n\
                   \x20 {vsn, \"0.1.0\"},\n\
                   \x20 {registered, []},\n\
                   \x20 {applications, [kernel, stdlib, telemetry]},\n\
                   \x20 {modules, [hex_locked_app]}\n\
                   \x20]}.\n";
    let mod_src = "-module(hex_locked_app).\n\
                   -export([check_telemetry/0]).\n\
                   check_telemetry() -> telemetry:list_handlers([]).\n";

    for dir in [&otp_dir, &dream_dir] {
        std::fs::write(dir.join("rebar.config"), rebar_config).expect("write rebar.config");
        std::fs::write(dir.join("rebar.lock"), rebar_lock).expect("write rebar.lock");
        std::fs::create_dir_all(dir.join("src")).expect("mkdir src");
        std::fs::write(dir.join("src/hex_locked_app.app.src"), app_src).expect("write app.src");
        std::fs::write(dir.join("src/hex_locked_app.erl"), mod_src).expect("write mod.erl");
    }

    // 1. Compile on OTP
    let mut otp_compile = Command::new(&otp_escript);
    otp_compile
        .arg(&rebar3)
        .arg("compile")
        .current_dir(&otp_dir)
        .env("PATH", path_with_prepended(otp_root.join("bin").as_path()))
        .env("HEX_HOME", &hex_home)
        .env("HEX_OFFLINE", "1")
        .env("REBAR_CACHE_DIR", &cache_dir);
    let otp_res = command_output_with_timeout_drained(
        otp_compile,
        otp_timeout,
        "OTP rebar3 locked hex compile",
    );
    assert!(
        otp_res.status.success(),
        "OTP rebar3 compile failed:\nstdout:\n{}\nstderr:\n{}",
        otp_res.stdout,
        otp_res.stderr
    );
    assert!(
        otp_dir
            .join("_build/default/lib/telemetry/ebin/telemetry.beam")
            .is_file()
    );
    assert!(
        otp_dir
            .join("_build/default/lib/hex_locked_app/ebin/hex_locked_app.beam")
            .is_file()
    );

    // 2. Compile on DREAM
    let mut dream_compile = Command::new(&dream_bin);
    dream_compile
        .arg("escript")
        .arg(&rebar3)
        .arg("compile")
        .current_dir(&dream_dir)
        .env("PATH", &dream_path)
        .env("DREAMVM_OTP_ROOT", &otp_root)
        .env("DREAMVM_LOG", "warn")
        .env("HEX_HOME", &hex_home)
        .env("HEX_OFFLINE", "1")
        .env("REBAR_CACHE_DIR", &cache_dir);
    let dream_res = command_output_with_timeout_drained(
        dream_compile,
        dream_timeout,
        "DREAM rebar3 locked hex compile",
    );
    assert!(
        dream_res.status.success(),
        "DREAM rebar3 compile failed:\nstdout:\n{}\nstderr:\n{}",
        dream_res.stdout,
        dream_res.stderr
    );
    assert!(
        dream_dir
            .join("_build/default/lib/telemetry/ebin/telemetry.beam")
            .is_file()
    );
    assert!(
        dream_dir
            .join("_build/default/lib/hex_locked_app/ebin/hex_locked_app.beam")
            .is_file()
    );
}

/// rebar3 interactive shell booted over a controlling PTY compared against OTP.
#[cfg(unix)]
#[test]
#[ignore = "bounded rebar3 shell over PTY differential against C BEAM"]
fn dream_runs_rebar3_shell_over_pty_like_beam() {
    let Some(otp_root) = support::otp_root() else {
        eprintln!("skip: dream_runs_rebar3_shell_over_pty_like_beam requires mise OTP");
        return;
    };
    let rebar3 = match pinned_rebar3() {
        Ok(Some(path)) => path,
        Ok(None) => {
            eprintln!("skip: dream_runs_rebar3_shell_over_pty_like_beam requires pinned rebar3");
            return;
        }
        Err(error) => panic!("invalid pinned rebar3 installation: {error}"),
    };
    let Some(py) = support::python3() else {
        eprintln!("skip: dream_runs_rebar3_shell_over_pty_like_beam requires python3");
        return;
    };
    if !have_ptmx() {
        eprintln!("skip: dream_runs_rebar3_shell_over_pty_like_beam requires /dev/ptmx");
        return;
    }
    let otp_escript = otp_root.join("bin/escript");
    if !otp_escript.is_file() {
        eprintln!(
            "skip: pinned OTP escript missing at {}",
            otp_escript.display()
        );
        return;
    }

    let syms = compat_path_symlink_dir();
    let dream_path = path_with_prepended(syms.path());
    let dream_bin = assert_cmd::cargo::cargo_bin("dreamvm");

    let timeout = support::scaled(Duration::from_secs(60));

    let otp_dir = support::tempdir("rebar3-shell-otp");
    let dream_dir = support::tempdir("rebar3-shell-dream");

    for dir in [&otp_dir, &dream_dir] {
        std::fs::write(dir.join("rebar.config"), "{deps, []}.\n").expect("write rebar.config");
        std::fs::create_dir_all(dir.join("src")).expect("mkdir src");
        std::fs::write(
            dir.join("src/pty_app.app.src"),
            "{application, pty_app, [{vsn, \"0.1.0\"}, {applications, [kernel, stdlib]}]}.\n",
        )
        .expect("write pty_app.app.src");
    }

    const PTY_SCRIPT: &str = r#"
import os, sys, pty, select, time, signal

CMD = sys.argv[1:]
start = time.time()
HARD_CAP = 50.0

pid, fd = pty.fork()
if pid == 0:
    env = dict(os.environ)
    env["TERM"] = "xterm-256color"
    os.execvpe(CMD[0], CMD, env)
    os._exit(127)

def drain(timeout):
    out = b""
    end = time.time() + timeout
    while time.time() < end:
        if time.time() - start > HARD_CAP:
            break
        r, _, _ = select.select([fd], [], [], 0.05)
        if fd in r:
            try:
                ch = os.read(fd, 4096)
                if not ch: break
                out += ch
            except OSError:
                break
    return out

def wait_for(token, timeout):
    buf = b""
    end = time.time() + timeout
    while token not in buf:
        if time.time() > end or time.time() - start > HARD_CAP:
            raise RuntimeError("timeout waiting for %r; got %r" % (token, buf))
        buf += drain(0.1)
    return buf

try:
    wait_for(b"1> ", 40.0)
    os.write(fd, b"1 + 1.\r")
    buf = wait_for(b"2> ", 15.0)
    assert b"2\r\n" in buf, "expected evaluation output '2\\r\\n' in buffer: %r" % buf
    os.write(fd, b"q().\r")
    drain(1.0)
    sys.stdout.write("EVAL_OK\n")
finally:
    try:
        os.kill(pid, signal.SIGKILL)
        os.waitpid(pid, 0)
    except OSError:
        pass
"#;

    let driver_file = support::tempfile("rebar3-pty-driver", ".py", PTY_SCRIPT);

    // 1. Run on OTP
    let mut otp_cmd = Command::new(&py);
    otp_cmd
        .arg(&*driver_file)
        .arg(&otp_escript)
        .arg(&rebar3)
        .arg("shell")
        .current_dir(&otp_dir)
        .env("PATH", path_with_prepended(otp_root.join("bin").as_path()))
        .env("REBAR_OFFLINE", "1");
    let otp_res =
        command_output_with_timeout_drained(otp_cmd, timeout, "OTP rebar3 shell over PTY");
    assert!(
        otp_res.status.success(),
        "OTP rebar3 shell PTY failed:\nstdout:\n{}\nstderr:\n{}",
        otp_res.stdout,
        otp_res.stderr
    );
    assert!(otp_res.stdout.contains("EVAL_OK"));

    // 2. Run on DREAM
    let mut dream_cmd = Command::new(&py);
    dream_cmd
        .arg(&*driver_file)
        .arg(&dream_bin)
        .arg("escript")
        .arg(&rebar3)
        .arg("shell")
        .current_dir(&dream_dir)
        .env("PATH", &dream_path)
        .env("DREAMVM_OTP_ROOT", &otp_root)
        .env("DREAMVM_LOG", "warn")
        .env("REBAR_OFFLINE", "1");
    let dream_res =
        command_output_with_timeout_drained(dream_cmd, timeout, "DREAM rebar3 shell over PTY");
    assert!(
        dream_res.status.success(),
        "DREAM rebar3 shell PTY failed:\nstdout:\n{}\nstderr:\n{}",
        dream_res.stdout,
        dream_res.stderr
    );
    assert!(dream_res.stdout.contains("EVAL_OK"));
}
