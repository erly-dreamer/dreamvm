//! Integration tests for `dreamvm-cli` using `assert_cmd`.
//!
//! These tests drive the real binary and verify exit codes and stdout/stderr.
//! All tests use the committed `.beam` fixtures from `dreamvm-test-fixtures`.

mod support;

#[cfg(unix)]
use support::cli::{
    command_output_with_timeout_drained, compat_path_symlink_dir, mise_elixir_root_dir,
    mise_otp_root_dir, path_with_prepended,
};

/// Locate the pinned OTP-29 `rebar3` escript that ships with the mise Elixir
/// install. rebar3 is the Erlang-side equivalent of mix: an escript that boots
/// the OTP compiler + eunit/CT on the host VM.
#[cfg(unix)]
fn pinned_rebar3() -> Result<Option<std::path::PathBuf>, String> {
    let Some(elixir_root) = mise_elixir_root_dir() else {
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
/// --test integration dream_rebar3_compile_and_eunit_matches_otp -- --nocapture
/// --test-threads=1`.
#[cfg(unix)]
#[test]
fn dream_rebar3_compile_and_eunit_matches_otp() {
    let Some(otp_root) = mise_otp_root_dir() else {
        eprintln!("skip: dream_rebar3_compile_and_eunit_matches_otp requires mise OTP 29.0.5");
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

    // -- DREAM: same project, same commands. --
    let mut dream_eunit = std::process::Command::new(&dream_bin);
    dream_eunit
        .arg("escript")
        .arg(&rebar3)
        .arg("eunit")
        .current_dir(&project)
        .env("PATH", &dream_path)
        .env("DREAM_OTP_ROOT", &otp_root)
        .env("DREAM_LOG", "warn")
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
    std::fs::write(
        project.join("test/fail_tests.erl"),
        "-module(fail_tests).\n\
         -include_lib(\"eunit/include/eunit.hrl\").\n\
         \n\
         deliberate_fail_test() -> ?assertEqual(5, my_mod:add(2, 2)).\n",
    )
    .expect("write fail_tests.erl");

    // The failure block carries the assertion diff and the source location.
    // Stop at the "Finished in ..." line (non-deterministic timing).
    let failure_block = |out: &str| -> String {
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
        block.join("\n")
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
    let otp_fail_block = failure_block(&otp_fail.stdout);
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
        .current_dir(&project)
        .env("PATH", &dream_path)
        .env("DREAM_OTP_ROOT", &otp_root)
        .env("DREAM_LOG", "warn")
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
    assert_eq!(
        dream_fail.status.code(),
        otp_fail.status.code(),
        "DREAM rebar3 eunit failure exit code must match OTP's"
    );
    assert_eq!(
        failure_block(&dream_fail.stdout),
        otp_fail_block,
        "DREAM eunit failure block (assertion diff + source path) must match OTP's\n\
         DREAM stdout:\n{}\nDREAM stderr:\n{}",
        dream_fail.stdout,
        dream_fail.stderr
    );
}
