//! Integration tests for `dreamvm-cli` using `assert_cmd`.
//!
//! These tests drive the real binary and verify exit codes and stdout/stderr.
//! All tests use the committed `.beam` fixtures from `dreamvm-test-fixtures`.

mod support;

#[cfg(unix)]
use support::cli::{
    command_output_with_timeout, command_output_with_timeout_drained, compat_path_symlink_dir,
    mise_elixir_root_dir, mise_otp_root_dir, path_with_prepended,
};

/// The same argv-preservation bug hit Elixir's post-`-extra` plain arguments:
/// `IO.puts("ok")` reached Elixir as `IO.puts(ok)`.
#[cfg(unix)]
#[test]
fn dream_elixir_e_preserves_string_literals() {
    let (Some(otp_root), Some(elixir_root)) = (mise_otp_root_dir(), mise_elixir_root_dir()) else {
        eprintln!(
            "skip: dream_elixir_e_preserves_string_literals requires mise OTP 29.0.5 \
             and Elixir 1.20.2-otp-29"
        );
        return;
    };
    let real_elixir = elixir_root.join("bin/elixir");
    if !real_elixir.is_file() {
        eprintln!(
            "skip: pinned Elixir frontend missing at {}",
            real_elixir.display()
        );
        return;
    }

    let expr = r#"IO.puts("ok")"#;
    let mut c_elixir = std::process::Command::new(&real_elixir);
    c_elixir.args(["-e", expr]);
    let c_elixir = command_output_with_timeout(
        c_elixir,
        std::time::Duration::from_secs(30),
        "C BEAM elixir string-literal eval",
    );

    let bin = assert_cmd::cargo::cargo_bin("dreamvm");
    let mut dream = std::process::Command::new(&bin);
    dream
        .args(["elixir", "-e", expr])
        .env("DREAM_OTP_ROOT", &otp_root)
        .env("DREAM_ELIXIR_ROOT", &elixir_root)
        .env("DREAM_LOG", "warn");
    let dream = command_output_with_timeout(
        dream,
        std::time::Duration::from_secs(45),
        "DREAM elixir string-literal eval",
    );

    // System Elixir emits a locale-dependent latin1 native-encoding warning
    // to stderr when the shell locale is not UTF-8; DREAM's launcher does not.
    // That warning is environment noise outside this test's contract (a string
    // literal in `-e` survives to stdout), so normalize it out before the
    // stderr differential -- a genuine DREAM error on stderr still fails here.
    let strip_encoding_warning = |s: &str| {
        s.lines()
            .filter(|l| !l.contains("native name encoding of latin1"))
            .collect::<Vec<_>>()
            .join("\n")
    };
    assert_eq!(dream.status.code(), c_elixir.status.code());
    assert_eq!(dream.stdout, c_elixir.stdout);
    assert_eq!(
        strip_encoding_warning(&dream.stderr),
        strip_encoding_warning(&c_elixir.stderr)
    );
    assert_eq!(dream.stdout, "ok\n");
}

/// A compat-tool launcher (`elixir`/`iex`/`mix`/`escript`) must keep stdout
/// pristine BY DEFAULT -- without a `DREAM_LOG` override. `dreamvm elixir -e
/// 'IO.puts(:ok)'` must print exactly `ok\n` on stdout, never the daemon's
/// `INFO dreamvm_cli::daemon_cmd: ...` boot lines.
///
/// Regression: the daemon's operator notes demote to `tracing::info!` in
/// launcher mode (`QUIET_LAUNCHER`), but the default tracing level was raised
/// to `warn` ONLY for the interactive shell (`args.shell`); launchers fell
/// through to the config default (`info`), so the demoted notes were emitted
/// -- onto stdout, the program's output contract. The other elixir `-e` tests
/// set `DREAM_LOG=warn`, which masked this; this test deliberately does NOT.
#[cfg(unix)]
#[test]
fn dream_elixir_launcher_keeps_stdout_clean_without_dream_log() {
    let (Some(otp_root), Some(elixir_root)) = (mise_otp_root_dir(), mise_elixir_root_dir()) else {
        eprintln!(
            "skip: dream_elixir_launcher_keeps_stdout_clean_without_dream_log requires \
             mise OTP 29.0.5 and Elixir 1.20.2-otp-29"
        );
        return;
    };

    let bin = assert_cmd::cargo::cargo_bin("dreamvm");
    let mut dream = std::process::Command::new(&bin);
    // Deliberately NO `DREAM_LOG` env: this pins the default launcher contract.
    dream
        .args(["elixir", "-e", "IO.puts(:ok)"])
        .env("DREAM_OTP_ROOT", &otp_root)
        .env("DREAM_ELIXIR_ROOT", &elixir_root)
        .env_remove("DREAM_LOG");
    let dream = command_output_with_timeout(
        dream,
        std::time::Duration::from_secs(45),
        "DREAM elixir default-launcher stdout cleanliness",
    );

    assert_eq!(
        dream.stdout, "ok\n",
        "default `dreamvm elixir -e` stdout must be exactly the program output, \
         with no daemon log lines. Got stdout:\n{}\nstderr:\n{}",
        dream.stdout, dream.stderr
    );
    assert!(
        !dream.stdout.contains("dreamvm_cli::daemon_cmd"),
        "daemon tracing lines must never reach a launcher's stdout. stdout:\n{}",
        dream.stdout
    );
}

#[cfg(unix)]
#[test]
fn dream_elixir_runs_exs_file_through_parallel_checker() {
    let (Some(otp_root), Some(elixir_root)) = (mise_otp_root_dir(), mise_elixir_root_dir()) else {
        eprintln!(
            "skip: dream_elixir_runs_exs_file_through_parallel_checker requires mise OTP 29.0.5 \
             and Elixir 1.20.2-otp-29"
        );
        return;
    };

    let tmp = tempfile::TempDir::new().expect("create Elixir script tempdir");
    let script = tmp.path().join("hello.exs");
    std::fs::write(&script, "IO.puts(\"hi\")\n").expect("write Elixir script");

    let bin = assert_cmd::cargo::cargo_bin("dreamvm");
    let mut dream = std::process::Command::new(&bin);
    dream
        .arg("elixir")
        .arg(script.as_os_str())
        .env("DREAM_OTP_ROOT", &otp_root)
        .env("DREAM_ELIXIR_ROOT", &elixir_root)
        .env("DREAM_LOG", "warn");
    let dream = command_output_with_timeout(
        dream,
        std::time::Duration::from_secs(45),
        "DREAM elixir .exs file eval",
    );

    assert!(
        dream.status.success(),
        "DREAM elixir .exs must exit 0\nstdout:\n{}\nstderr:\n{}",
        dream.stdout,
        dream.stderr
    );
    assert_eq!(dream.stdout, "hi\n");
    assert_eq!(dream.stderr, "");
}

#[cfg(unix)]
#[test]
fn dream_elixir_file_touch_creates_file() {
    let (Some(otp_root), Some(elixir_root)) = (mise_otp_root_dir(), mise_elixir_root_dir()) else {
        eprintln!(
            "skip: dream_elixir_file_touch_creates_file requires mise OTP 29.0.5 \
             and Elixir 1.20.2-otp-29"
        );
        return;
    };

    let tmp = tempfile::TempDir::new().expect("create Elixir touch tempdir");
    let path = tmp.path().join("touch-target");
    let path_literal = format!("{:?}", path.to_str().unwrap());
    let expr = format!("File.touch!({path_literal}); IO.puts(File.exists?({path_literal}))");

    let bin = assert_cmd::cargo::cargo_bin("dreamvm");
    let mut dream = std::process::Command::new(&bin);
    dream
        .args(["elixir", "-e", &expr])
        .env("DREAM_OTP_ROOT", &otp_root)
        .env("DREAM_ELIXIR_ROOT", &elixir_root)
        .env("DREAM_LOG", "warn");
    let dream = command_output_with_timeout(
        dream,
        std::time::Duration::from_secs(45),
        "DREAM elixir File.touch eval",
    );

    assert!(
        dream.status.success(),
        "DREAM elixir File.touch must exit 0\nstdout:\n{}\nstderr:\n{}",
        dream.stdout,
        dream.stderr
    );
    assert_eq!(dream.stdout, "true\n");
    assert_eq!(dream.stderr, "");
    assert!(path.is_file(), "File.touch must create the target path");
}

#[cfg(unix)]
#[test]
fn dream_mix_compile_fresh_project_succeeds() {
    let (Some(otp_root), Some(elixir_root)) = (mise_otp_root_dir(), mise_elixir_root_dir()) else {
        eprintln!(
            "skip: dream_mix_compile_fresh_project_succeeds requires mise OTP 29.0.5 \
             and Elixir 1.20.2-otp-29"
        );
        return;
    };
    let real_mix = elixir_root.join("bin/mix");
    if !real_mix.is_file() {
        eprintln!(
            "skip: pinned Mix frontend missing at {}",
            real_mix.display()
        );
        return;
    }

    let tmp = tempfile::TempDir::new().expect("create Mix compile tempdir");
    let project_dir = tmp.path().join("sample");

    let mut mix_new = std::process::Command::new(&real_mix);
    mix_new.arg("new").arg(project_dir.as_os_str());
    let mix_new = command_output_with_timeout(
        mix_new,
        std::time::Duration::from_secs(30),
        "C BEAM mix new sample",
    );
    assert!(
        mix_new.status.success(),
        "system mix new must succeed\nstdout:\n{}\nstderr:\n{}",
        mix_new.stdout,
        mix_new.stderr
    );

    let mix_exs = project_dir.join("mix.exs");
    let contents = std::fs::read_to_string(&mix_exs).expect("read generated mix.exs");
    let contents = contents.replace("elixir: \"~> 1.20\"", "elixir: \">= 1.20.0-rc.0\"");
    std::fs::write(&mix_exs, contents).expect("write generated mix.exs");

    let bin = assert_cmd::cargo::cargo_bin("dreamvm");
    let mut dream = std::process::Command::new(&bin);
    dream
        .arg("mix")
        .arg("compile")
        .current_dir(&project_dir)
        .env("DREAM_OTP_ROOT", &otp_root)
        .env("DREAM_ELIXIR_ROOT", &elixir_root)
        .env("DREAM_LOG", "warn");
    // Scaled for the same reason the cold `mix test` below is: this is the same
    // Mix compile pipeline on the same interpreter, measured at 3.0s release
    // against 31.8s debug, and it stretched to 85s inside a saturated
    // whole-workspace sweep. A bare 60s constant described only the idle debug
    // host. The `mix new` leg above is stock OTP and is unaffected by DREAM's
    // build profile, so it keeps its plain constant; the two together stay
    // inside this test's nextest slow-timeout.
    let dream = command_output_with_timeout(
        dream,
        support::scaled(std::time::Duration::from_secs(15)),
        "DREAM mix compile fresh project",
    );

    assert!(
        dream.status.success(),
        "DREAM mix compile must exit 0\nstdout:\n{}\nstderr:\n{}",
        dream.stdout,
        dream.stderr
    );
    assert!(
        dream.stdout.contains("Compiling 1 file (.ex)"),
        "DREAM mix compile must compile the fresh project\nstdout:\n{}",
        dream.stdout
    );
    assert!(
        dream.stdout.contains("Generated sample app"),
        "DREAM mix compile must generate the app file\nstdout:\n{}",
        dream.stdout
    );
    assert_eq!(dream.stderr, "");
    assert!(
        project_dir
            .join("_build/dev/lib/sample/ebin/Elixir.Sample.beam")
            .is_file()
    );
}

/// The public `mix` symlink must survive a cold `mix test` compile and require
/// `test/test_helper.exs` with the file bytes intact.
///
/// Regression: the launcher used `elixir -S mix`, whose PATH lookup found the
/// running `mix -> dreamvm` shim itself. Elixir then read the DREAM executable
/// as source and failed in `Code.require_file/2` with `UnicodeConversionError`.
/// Keep the launcher basename, shim-first PATH shape, cwd, and cold isolated
/// Mix state in the test: together they prove the executable is not recursively
/// selected as Mix's source script.
///
/// The budget is a hang bound, not a performance assertion. It is written for a
/// release build on an idle host and scaled by [`timeout_scale`], because what
/// this one `mix test` costs is dominated by the build and the host rather than
/// by anything the test controls: 3.1s release, 32-35s debug alone, 85s debug
/// inside a saturated whole-workspace sweep. Warming `_build` first does NOT
/// help -- a warm run measured 32.3s against a cold 32.3s -- because the cost
/// is Mix's compile pipeline booting on the interpreter once per invocation,
/// not the 82 lines of Elixir it then compiles. So there is no cold build here
/// to stop paying, and the deadline has to cover the spread instead.
#[cfg(unix)]
#[test]
fn dream_mix_symlink_cold_test_requires_test_helper_bytes_intact() {
    /// Release-build, idle-host budget for one cold `mix test` through the
    /// public symlink. Multiplied by [`timeout_scale`]; the debug default
    /// takes it to 150s, inside this test's nextest slow-timeout so this
    /// deadline fires first and reports the child's output.
    const COLD_MIX_TEST_BUDGET: std::time::Duration = std::time::Duration::from_secs(15);

    let tmp = tempfile::TempDir::new().expect("create cold Mix test tempdir");
    let shim_dir = tmp.path().join("bin");
    std::fs::create_dir_all(&shim_dir).expect("create shim directory");
    let fixture =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/cold_mix_helper");
    let project = tmp.path().join("project");
    std::fs::create_dir_all(project.join("lib")).expect("create copied lib directory");
    std::fs::create_dir_all(project.join("test")).expect("create copied test directory");
    for relative in ["mix.exs", "lib/cold_mix_helper.ex", "test/test_helper.exs"] {
        std::fs::copy(fixture.join(relative), project.join(relative))
            .unwrap_or_else(|error| panic!("copy cold Mix helper fixture {relative}: {error}"));
    }

    let dreamvm = assert_cmd::cargo::cargo_bin("dreamvm");
    std::os::unix::fs::symlink(&dreamvm, shim_dir.join("mix"))
        .expect("create mix -> dreamvm symlink");
    let path = std::env::join_paths(
        std::iter::once(shim_dir.clone()).chain(
            std::env::var_os("PATH")
                .into_iter()
                .flat_map(|value| std::env::split_paths(&value).collect::<Vec<_>>()),
        ),
    )
    .expect("prepend DREAM shim directory to PATH");

    let mut command = std::process::Command::new(shim_dir.join("mix"));
    command
        // Requiring only the helper keeps this focused on the recursive
        // File.read -> Code.require_file path selection. The lifecycle test
        // itself is covered by the full Mix ExUnit differential below.
        .args(["test", "--no-start", "test/test_helper.exs"])
        .current_dir(&project)
        // Exercise the stock CLI's embedded-runtime shim shape: no host OTP or
        // Elixir roots, with the compat directory first on PATH. A generated
        // binary assembly is covered by the separate application tests.
        .env_remove("DREAM_OTP_ROOT")
        .env_remove("DREAM_ELIXIR_ROOT")
        .env("DREAM_LOG", "warn")
        .env("PATH", path)
        .env("MIX_HOME", tmp.path().join("mix-home"))
        .env("HEX_HOME", tmp.path().join("hex-home"));
    let output = command_output_with_timeout(
        command,
        support::scaled(COLD_MIX_TEST_BUDGET),
        "DREAM public mix symlink cold test",
    );

    assert!(
        output.status.success(),
        "public `mix -> dreamvm` cold test must preserve test-helper bytes and pass ExUnit\n\
         stdout:\n{}\nstderr:\n{}",
        output.stdout,
        output.stderr
    );
    assert!(
        output.stdout.contains("Result: 0 tests"),
        "stdout:\n{}",
        output.stdout
    );
}

/// The real-world Elixir-developer flow: a tiny `mix new` project with a
/// doctest plus `assert` / `refute` / `assert_raise` ExUnit cases must run
/// its suite ON DREAM and produce the SAME results OTP does.
///
/// This is the broadest single VM-path exerciser DREAM has for the Elixir
/// stack: `mix test` boots mix, compiles `lib/` AND `test/` with the Elixir
/// compiler (running on DREAM's VM), starts the ExUnit application, spawns a
/// test process per case, extracts and runs the doctest, evaluates every
/// assertion macro, matches the `assert_raise` exception, and prints the
/// `N passed (M doctests, K tests)` summary. A divergence anywhere in that
/// chain shows up as a differing ExUnit summary or a differing failure block.
///
/// Two passes:
///   1. all-green -- the summary line must equal OTP's oracle exactly.
///   2. one deliberately-failing `assert` added -- the whole failure block
///      (the `code:`/`left:`/`right:` diff AND the
///      `{file, line}` stacktrace, directory component intact) must match
///      OTP's, and the exit status must be the ExUnit failure code.
///
/// The Elixir compiler is heavy, so this is `#[ignore]` by default; run with
/// `cargo test -p dreamvm-cli -- --ignored dream_mix_test_exunit`.
#[cfg(unix)]
#[test]
fn dream_mix_test_exunit_suite_matches_otp() {
    let (Some(otp_root), Some(elixir_root)) = (mise_otp_root_dir(), mise_elixir_root_dir()) else {
        eprintln!(
            "skip: dream_mix_test_exunit_suite_matches_otp requires mise OTP 29.0.5 \
             and Elixir 1.20.2-otp-29"
        );
        return;
    };
    let real_mix = elixir_root.join("bin/mix");
    if !real_mix.is_file() {
        eprintln!(
            "skip: pinned Mix frontend missing at {}",
            real_mix.display()
        );
        return;
    }

    // Deadline ordering. This test runs by default, so nextest's whole-test cap
    // applies, and the cap must never fire before one of the deadlines below:
    // the cap SIGKILLs and prints "test timed out", where these panic with the
    // child's stdout and stderr. The five legs are sequential, so what has to fit
    // under the 180s cap is their SUM.
    //
    // Measured in a debug build -- the profile every ordinary sweep runs -- on a
    // host under parallel load: `mix new` 0.35s, C BEAM green 0.75s, DREAM green
    // 12.5s, C BEAM failing 0.50s, DREAM failing 14.9s, 29.0s for the whole test.
    // The previous 30/60/240/60/240 budgets summed to 630s, three and a half
    // times the cap, so no leg's diagnostic could ever fire.
    //
    // The three C BEAM legs shell out to the pinned Mix, which DREAM's build
    // profile does not touch, so flat constants are the honest description. The
    // two DREAM legs run the same suite on DREAM's interpreter and do pay the
    // debug penalty, so they take `scaled`, sized from the debug measurements
    // rather than from release ones. That lands at 145s in a debug build and 55s
    // in a release one.
    let c_beam_timeout = std::time::Duration::from_secs(15);
    let dream_timeout = support::scaled(std::time::Duration::from_secs(5));

    // `mix new` the skeleton with the pinned toolchain, then overwrite lib +
    // test with a calculator that exercises a doctest, `assert`, `refute`, and
    // `assert_raise`. The point is the RUN on DREAM, so the skeleton itself is
    // generated by the reference Elixir to keep the project shape canonical.
    let tmp = tempfile::TempDir::new().expect("create mix-test tempdir");
    let project_dir = tmp.path().join("my_calc");

    let mut mix_new = std::process::Command::new(&real_mix);
    mix_new.arg("new").arg(project_dir.as_os_str());
    let mix_new = command_output_with_timeout(mix_new, c_beam_timeout, "C BEAM mix new my_calc");
    assert!(
        mix_new.status.success(),
        "system mix new must succeed\nstdout:\n{}\nstderr:\n{}",
        mix_new.stdout,
        mix_new.stderr
    );

    std::fs::write(
        project_dir.join("lib/my_calc.ex"),
        "defmodule MyCalc do\n\
         \x20 @moduledoc \"Tiny calculator exercising the Elixir/mix flow on DREAM.\"\n\
         \n\
         \x20 @doc \"\"\"\n\
         \x20 Adds two numbers.\n\
         \n\
         \x20     iex> MyCalc.add(2, 3)\n\
         \x20     5\n\
         \n\
         \x20     iex> MyCalc.add(-1, 1)\n\
         \x20     0\n\
         \x20 \"\"\"\n\
         \x20 def add(a, b), do: a + b\n\
         \n\
         \x20 @doc \"Divides; raises on a zero divisor.\"\n\
         \x20 def divide(_a, 0), do: raise(ArgumentError, \"cannot divide by zero\")\n\
         \x20 def divide(a, b), do: a / b\n\
         \n\
         \x20 @doc \"True when n is even.\"\n\
         \x20 def even?(n), do: rem(n, 2) == 0\n\
         end\n",
    )
    .expect("write lib/my_calc.ex");

    std::fs::write(
        project_dir.join("test/my_calc_test.exs"),
        "defmodule MyCalcTest do\n\
         \x20 use ExUnit.Case\n\
         \x20 doctest MyCalc\n\
         \n\
         \x20 test \"add sums two integers\" do\n\
         \x20   assert MyCalc.add(2, 2) == 4\n\
         \x20 end\n\
         \n\
         \x20 test \"even? rejects odd numbers\" do\n\
         \x20   refute MyCalc.even?(3)\n\
         \x20 end\n\
         \n\
         \x20 test \"even? accepts even numbers\" do\n\
         \x20   assert MyCalc.even?(4)\n\
         \x20 end\n\
         \n\
         \x20 test \"divide by zero raises ArgumentError\" do\n\
         \x20   assert_raise ArgumentError, \"cannot divide by zero\", fn ->\n\
         \x20     MyCalc.divide(1, 0)\n\
         \x20   end\n\
         \x20 end\n\
         end\n",
    )
    .expect("write test/my_calc_test.exs");

    // The ExUnit summary line is the per-VM observable that must match: it
    // names the doctest count, the test count, and the pass tally. Both VMs
    // run with a fixed seed so the output is otherwise deterministic.
    let summary_line = |out: &str| -> String {
        out.lines()
            .find(|l| l.starts_with("Result:") || l.contains(" doctests, "))
            .unwrap_or("<no summary line>")
            .to_string()
    };

    // -- Pass 1: all-green -- the summary must match OTP's oracle. --
    let mut otp_mix = std::process::Command::new(&real_mix);
    otp_mix
        .arg("test")
        .arg("--seed")
        .arg("0")
        .current_dir(&project_dir);
    let otp = command_output_with_timeout(otp_mix, c_beam_timeout, "C BEAM mix test (green)");
    assert!(
        otp.status.success(),
        "OTP mix test oracle must pass\nstdout:\n{}\nstderr:\n{}",
        otp.stdout,
        otp.stderr
    );
    let otp_summary = summary_line(&otp.stdout);
    assert_eq!(
        otp_summary, "Result: 6 passed (2 doctests, 4 tests)",
        "OTP oracle summary changed; update the expectation\nstdout:\n{}",
        otp.stdout
    );

    let bin = assert_cmd::cargo::cargo_bin("dreamvm");
    let mut dream_mix = std::process::Command::new(&bin);
    dream_mix
        .arg("mix")
        .arg("test")
        .arg("--seed")
        .arg("0")
        .current_dir(&project_dir)
        .env("DREAM_OTP_ROOT", &otp_root)
        .env("DREAM_ELIXIR_ROOT", &elixir_root)
        .env("DREAM_LOG", "warn");
    let dream = command_output_with_timeout(dream_mix, dream_timeout, "DREAM mix test (green)");
    assert!(
        dream.status.success(),
        "DREAM mix test must pass the whole ExUnit suite\nstdout:\n{}\nstderr:\n{}",
        dream.stdout,
        dream.stderr
    );
    assert_eq!(
        summary_line(&dream.stdout),
        otp_summary,
        "DREAM ExUnit summary must match OTP's exactly\n\
         DREAM stdout:\n{}\nDREAM stderr:\n{}",
        dream.stdout,
        dream.stderr
    );
    assert!(
        dream.stdout.contains("6 passed"),
        "DREAM must run the full suite (doctest + assert + refute + assert_raise)\nstdout:\n{}",
        dream.stdout
    );

    // -- Pass 2: one deliberately-failing assert -- the failure block and the
    // exit code must match OTP's. A failing ExUnit run exits non-zero. --
    std::fs::write(
        project_dir.join("test/fail_test.exs"),
        "defmodule FailTest do\n\
         \x20 use ExUnit.Case\n\
         \x20 test \"this deliberately fails\" do\n\
         \x20   assert MyCalc.add(2, 2) == 5\n\
         \x20 end\n\
         end\n",
    )
    .expect("write test/fail_test.exs");

    // The failure block (between the test title and the trailing summary)
    // carries the assertion diff and the `{file, line}` stacktrace. DREAM must
    // reproduce it verbatim -- including the `test/` directory component, which
    // a basename-truncating loader would drop. The non-deterministic timing
    // line ("Finished in ...") is excluded by stopping at the dotted run line.
    let failure_block = |out: &str| -> String {
        let mut lines = out
            .lines()
            .skip_while(|l| !l.contains("this deliberately fails"));
        let mut block = Vec::new();
        for l in lines.by_ref() {
            if l.trim_start().starts_with("Finished in")
                || l.chars().all(|c| c == '.') && !l.is_empty()
            {
                break;
            }
            block.push(l);
        }
        block.join("\n")
    };

    let mut otp_fail = std::process::Command::new(&real_mix);
    otp_fail
        .arg("test")
        .arg("--seed")
        .arg("0")
        .current_dir(&project_dir);
    let otp_fail =
        command_output_with_timeout(otp_fail, c_beam_timeout, "C BEAM mix test (failing)");
    assert!(
        !otp_fail.status.success(),
        "OTP mix test with a failing case must exit non-zero\nstdout:\n{}",
        otp_fail.stdout
    );
    let otp_fail_block = failure_block(&otp_fail.stdout);
    assert!(
        otp_fail_block.contains("test/fail_test.exs"),
        "OTP failure block must carry the test path\nblock:\n{otp_fail_block}"
    );

    let mut dream_fail = std::process::Command::new(&bin);
    dream_fail
        .arg("mix")
        .arg("test")
        .arg("--seed")
        .arg("0")
        .current_dir(&project_dir)
        .env("DREAM_OTP_ROOT", &otp_root)
        .env("DREAM_ELIXIR_ROOT", &elixir_root)
        .env("DREAM_LOG", "warn");
    let dream_fail =
        command_output_with_timeout(dream_fail, dream_timeout, "DREAM mix test (failing)");
    assert!(
        !dream_fail.status.success(),
        "DREAM mix test with a failing case must exit non-zero (ExUnit failure code)\nstdout:\n{}\nstderr:\n{}",
        dream_fail.stdout,
        dream_fail.stderr
    );
    assert_eq!(
        dream_fail.status.code(),
        otp_fail.status.code(),
        "DREAM mix test failure exit code must match OTP's"
    );
    assert_eq!(
        failure_block(&dream_fail.stdout),
        otp_fail_block,
        "DREAM ExUnit failure block (assertion diff + stacktrace path) must match OTP's\n\
         DREAM stdout:\n{}\nDREAM stderr:\n{}",
        dream_fail.stdout,
        dream_fail.stderr
    );
}

#[cfg(unix)]
#[test]
fn dream_iex_version_exits_and_prints_banner() {
    let (Some(otp_root), Some(elixir_root)) = (mise_otp_root_dir(), mise_elixir_root_dir()) else {
        eprintln!(
            "skip: dream_iex_version_exits_and_prints_banner requires mise OTP 29.0.5 \
             and Elixir 1.20.2-otp-29"
        );
        return;
    };
    let real_iex = elixir_root.join("bin/iex");
    if !real_iex.is_file() {
        eprintln!(
            "skip: pinned IEx frontend missing at {}",
            real_iex.display()
        );
        return;
    }

    let bin = assert_cmd::cargo::cargo_bin("dreamvm");
    let mut dream = std::process::Command::new(&bin);
    dream
        .args(["iex", "--version"])
        .stdin(std::process::Stdio::null())
        .env("DREAM_OTP_ROOT", &otp_root)
        .env("DREAM_ELIXIR_ROOT", &elixir_root)
        .env("DREAM_LOG", "warn");
    let dream = command_output_with_timeout(
        dream,
        std::time::Duration::from_secs(45),
        "DREAM iex --version",
    );

    assert!(
        dream.status.success(),
        "DREAM iex --version must exit 0\nstdout:\n{}\nstderr:\n{}",
        dream.stdout,
        dream.stderr
    );
    assert!(
        dream.stdout.contains("IEx "),
        "DREAM iex --version stdout must include the IEx banner\nstdout:\n{}",
        dream.stdout
    );
}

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
