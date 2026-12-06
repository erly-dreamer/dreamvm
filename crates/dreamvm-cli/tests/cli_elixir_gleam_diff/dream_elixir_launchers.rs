//! The `elixir`, `iex`, and `mix` launchers.

#[allow(unused_imports)]
use crate::support;

#[cfg(unix)]
use support::cli::command_output_with_timeout;

/// The same argv-preservation bug hit Elixir's post-`-extra` plain arguments:
/// `IO.puts("ok")` reached Elixir as `IO.puts(ok)`.
#[cfg(unix)]
#[test]
fn dream_elixir_e_preserves_string_literals() {
    let (Some(otp_root), Some(elixir_root)) = (support::otp_root(), support::elixir_root()) else {
        eprintln!(
            "skip: dream_elixir_e_preserves_string_literals requires mise-pinned OTP \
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
        .env("DREAMVM_OTP_ROOT", &otp_root)
        .env("DREAMVM_ELIXIR_ROOT", &elixir_root)
        .env("DREAMVM_LOG", "warn");
    let dream = command_output_with_timeout(
        dream,
        std::time::Duration::from_secs(45),
        "DREAM elixir string-literal eval",
    );

    // Elixir emits a locale-dependent latin1 native-encoding warning to stderr
    // when the shell locale is not UTF-8, under OTP and DREAM alike.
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
/// pristine by default, without a `DREAMVM_LOG` override. `dreamvm elixir -e
/// 'IO.puts(:ok)'` must print exactly `ok\n` on stdout, never the daemon's
/// `INFO dreamvm_cli::daemon_cmd: ...` boot lines.
///
/// Regression: the daemon's operator notes demote to `tracing::info!` in
/// launcher mode (`QUIET_LAUNCHER`), but the default tracing level was raised
/// to `warn` only for the interactive shell (`args.shell`); launchers fell
/// through to the config default (`info`), so the demoted notes were emitted
/// onto stdout, the program's output contract. The other elixir `-e` tests
/// set `DREAMVM_LOG=warn`, which masked this; this test deliberately does not.
#[cfg(unix)]
#[test]
fn dream_elixir_launcher_keeps_stdout_clean_without_dream_log() {
    let (Some(otp_root), Some(elixir_root)) = (support::otp_root(), support::elixir_root()) else {
        eprintln!(
            "skip: dream_elixir_launcher_keeps_stdout_clean_without_dream_log requires \
             mise-pinned OTP and Elixir 1.20.2-otp-29"
        );
        return;
    };

    let bin = assert_cmd::cargo::cargo_bin("dreamvm");
    let mut dream = std::process::Command::new(&bin);
    // Deliberately NO `DREAMVM_LOG` env: this pins the default launcher contract.
    dream
        .args(["elixir", "-e", "IO.puts(:ok)"])
        .env("DREAMVM_OTP_ROOT", &otp_root)
        .env("DREAMVM_ELIXIR_ROOT", &elixir_root)
        .env_remove("DREAMVM_LOG");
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
    let (Some(otp_root), Some(elixir_root)) = (support::otp_root(), support::elixir_root()) else {
        eprintln!(
            "skip: dream_elixir_runs_exs_file_through_parallel_checker requires mise-pinned OTP \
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
        .env("DREAMVM_OTP_ROOT", &otp_root)
        .env("DREAMVM_ELIXIR_ROOT", &elixir_root)
        .env("DREAMVM_LOG", "warn");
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
    let (Some(otp_root), Some(elixir_root)) = (support::otp_root(), support::elixir_root()) else {
        eprintln!(
            "skip: dream_elixir_file_touch_creates_file requires mise-pinned OTP \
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
        .env("DREAMVM_OTP_ROOT", &otp_root)
        .env("DREAMVM_ELIXIR_ROOT", &elixir_root)
        .env("DREAMVM_LOG", "warn");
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
    let (Some(otp_root), Some(elixir_root)) = (support::otp_root(), support::elixir_root()) else {
        eprintln!(
            "skip: dream_mix_compile_fresh_project_succeeds requires mise-pinned OTP \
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
        .env("DREAMVM_OTP_ROOT", &otp_root)
        .env("DREAMVM_ELIXIR_ROOT", &elixir_root)
        .env("DREAMVM_LOG", "warn");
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
        .env_remove("DREAMVM_OTP_ROOT")
        .env_remove("DREAMVM_ELIXIR_ROOT")
        .env("DREAMVM_LOG", "warn")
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
    let (Some(otp_root), Some(elixir_root)) = (support::otp_root(), support::elixir_root()) else {
        eprintln!(
            "skip: dream_mix_test_exunit_suite_matches_otp requires mise-pinned OTP \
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
        let rows: Vec<&str> = out
            .lines()
            .filter(|l| l.starts_with("Result:") || l.contains(" doctests, "))
            .collect();
        match rows.as_slice() {
            [row] => (*row).to_string(),
            _ => format!("<expected one summary line, found {}>", rows.len()),
        }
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
        .env("DREAMVM_OTP_ROOT", &otp_root)
        .env("DREAMVM_ELIXIR_ROOT", &elixir_root)
        .env("DREAMVM_LOG", "warn");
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
        .env("DREAMVM_OTP_ROOT", &otp_root)
        .env("DREAMVM_ELIXIR_ROOT", &elixir_root)
        .env("DREAMVM_LOG", "warn");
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
    let (Some(otp_root), Some(elixir_root)) = (support::otp_root(), support::elixir_root()) else {
        eprintln!(
            "skip: dream_iex_version_exits_and_prints_banner requires mise-pinned OTP \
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
        .env("DREAMVM_OTP_ROOT", &otp_root)
        .env("DREAMVM_ELIXIR_ROOT", &elixir_root)
        .env("DREAMVM_LOG", "warn");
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

#[cfg(unix)]
fn compare_elixir_cohort_path_override(emulator_path: bool) {
    let (Some(otp_root), Some(elixir_root)) = (support::otp_root(), support::elixir_root()) else {
        return;
    };
    let dir = support::tempdir("elixir-cohort-path");
    std::fs::write(
        dir.join("Elixir.URI.beam"),
        dreamvm_test_support::fixtures::fixture_bytes("elixir_uri_path_override"),
    )
    .unwrap();
    let expression = "Code.ensure_loaded!(URI); IO.puts(if function_exported?(URI, :dream_path_marker, 0), do: apply(URI, :dream_path_marker, []), else: :stock_path)";
    let flags = if emulator_path {
        vec!["--erl".to_owned(), format!("-pa {}", dir.display())]
    } else {
        vec!["-pa".to_owned(), dir.display().to_string()]
    };
    let mut oracle = std::process::Command::new(elixir_root.join("bin/elixir"));
    oracle.args(&flags).args(["-e", expression]);
    let oracle = command_output_with_timeout(
        oracle,
        std::time::Duration::from_secs(30),
        "Elixir cohort path oracle",
    );
    let mut dream = std::process::Command::new(assert_cmd::cargo::cargo_bin("dreamvm"));
    dream
        .arg("elixir")
        .args(&flags)
        .args(["-e", expression])
        .env("DREAMVM_OTP_ROOT", otp_root)
        .env("DREAMVM_ELIXIR_ROOT", elixir_root)
        .env("DREAMVM_LOG", "warn");
    let dream = command_output_with_timeout(
        dream,
        std::time::Duration::from_secs(45),
        "Elixir cohort path candidate",
    );
    assert!(oracle.status.success(), "oracle: {}", oracle.stderr);
    assert!(dream.status.success(), "candidate: {}", dream.stderr);
    assert_eq!(dream.stdout, oracle.stdout);
    assert_eq!(
        dream.stdout,
        if emulator_path {
            "stock_path\n"
        } else {
            "selected_user_path\n"
        }
    );
}

#[cfg(unix)]
#[test]
fn elixir_cli_path_override_precedes_cohort_activation() {
    compare_elixir_cohort_path_override(false);
}

#[cfg(unix)]
#[test]
fn elixir_emulator_path_override_precedes_cohort_activation() {
    compare_elixir_cohort_path_override(true);
}

#[cfg(unix)]
fn compare_elixir_startup_modules(expression: &str, expected_prefix: &str) {
    let (Some(otp_root), Some(elixir_root)) = (support::otp_root(), support::elixir_root()) else {
        return;
    };
    // Display the original module list without loading inspection, string or
    // enumeration helpers just to observe it. OTP's kernel module inventory
    // differs from DREAM's; compare the complete Elixir-owned subset.
    let mut oracle = std::process::Command::new(elixir_root.join("bin/elixir"));
    oracle.args(["-e", expression]);
    let mut command = std::process::Command::new(assert_cmd::cargo::cargo_bin("dreamvm"));
    command
        .args(["elixir", "-e", expression])
        .env("DREAMVM_OTP_ROOT", otp_root)
        .env("DREAMVM_ELIXIR_ROOT", &elixir_root)
        .env("DREAMVM_LOG", "warn");
    for name in [
        "ELIXIR_ERL_OPTIONS",
        "ERL_AFLAGS",
        "ERL_FLAGS",
        "ERL_ZFLAGS",
        "ERL_LIBS",
    ] {
        command.env_remove(name);
        oracle.env_remove(name);
    }
    let oracle = command_output_with_timeout(
        oracle,
        std::time::Duration::from_secs(30),
        "Elixir startup module oracle",
    );
    let output = command_output_with_timeout(
        command,
        std::time::Duration::from_secs(45),
        "Elixir startup module candidate",
    );
    assert!(oracle.status.success(), "{}", oracle.stderr);
    assert!(output.status.success(), "{}", output.stderr);
    let modules = |stdout: &str| {
        let list = stdout
            .strip_prefix(expected_prefix)
            .expect("completed evaluation output")
            .trim();
        let list = list
            .strip_prefix('[')
            .and_then(|list| list.strip_suffix(']'))
            .expect("erlang:display emits a module list");
        list.split(',')
            .map(|name| name.trim_matches('\''))
            .filter(|name| name.starts_with("Elixir.") || name.starts_with("elixir"))
            .map(str::to_owned)
            .collect::<std::collections::BTreeSet<_>>()
    };
    assert_eq!(modules(&output.stdout), modules(&oracle.stdout));
}

#[cfg(unix)]
#[test]
fn elixir_cli_startup_module_availability_matches_otp() {
    compare_elixir_startup_modules(
        "IO.puts(\"hello\"); :erlang.display(:lists.sort(:erlang.loaded()))",
        "hello\n",
    );
}

#[cfg(unix)]
#[test]
fn elixir_cli_minimal_module_availability_matches_otp() {
    compare_elixir_startup_modules(":erlang.display(:lists.sort(:erlang.loaded()))", "");
}

#[cfg(unix)]
#[test]
fn elixir_cli_resolves_logger_and_stdlib_from_dream_elixir_root() {
    let (Some(otp_root), Some(elixir_root)) = (support::otp_root(), support::elixir_root()) else {
        return;
    };
    let expression =
        "IO.puts(List.to_string(:code.which(Enum))); IO.puts(List.to_string(:code.which(Logger)))";
    let mut oracle = std::process::Command::new(elixir_root.join("bin/elixir"));
    oracle.args(["-e", expression]);
    let mut candidate = std::process::Command::new(assert_cmd::cargo::cargo_bin("dreamvm"));
    candidate
        .args(["elixir", "-e", expression])
        .env("DREAMVM_OTP_ROOT", otp_root)
        .env("DREAMVM_ELIXIR_ROOT", &elixir_root)
        .env("DREAMVM_LOG", "warn");
    for name in [
        "ELIXIR_ERL_OPTIONS",
        "ERL_AFLAGS",
        "ERL_FLAGS",
        "ERL_ZFLAGS",
        "ERL_LIBS",
    ] {
        candidate.env_remove(name);
        oracle.env_remove(name);
    }
    let oracle = command_output_with_timeout(
        oracle,
        std::time::Duration::from_secs(30),
        "Elixir code.which(Enum/Logger) oracle",
    );
    let candidate = command_output_with_timeout(
        candidate,
        std::time::Duration::from_secs(45),
        "Elixir code.which(Enum/Logger) candidate",
    );
    assert!(oracle.status.success(), "oracle: {}", oracle.stderr);
    assert!(
        candidate.status.success(),
        "candidate: {}",
        candidate.stderr
    );
    assert_eq!(candidate.stdout, oracle.stdout);
}

#[cfg(unix)]
fn boot_cache_snap_count(dir: &std::path::Path) -> usize {
    std::fs::read_dir(dir)
        .expect("read boot cache directory")
        .filter_map(Result::ok)
        .filter(|entry| entry.path().extension().and_then(|s| s.to_str()) == Some("snap"))
        .count()
}

/// With the embedded runtime, the code path an Elixir program sees is stock
/// Elixir's with only the install roots changed: the same entries in the same
/// order, Elixir's own under `bin/../lib` as `bin/elixir` spells them.
///
/// Programs act on those strings. `Code.delete_path/1` expands its argument
/// and `code:del_path/1` compares exactly, so deleting Elixir's `ebin` by its
/// expanded name removes nothing and modules not yet loaded stay loadable; Mix
/// relies on that whenever it compiles an Erlang-only project.
///
/// Three boots must agree with OTP, including the file a module loaded during
/// boot reports: one through `init` with the boot cache off, one that captures
/// a boot snapshot and runs from it, and one that restores the stored
/// snapshot.
#[cfg(unix)]
#[test]
fn embedded_elixir_code_path_matches_stock_launcher() {
    let (Some(_), Some(elixir_root)) = (support::otp_root(), support::elixir_root()) else {
        return;
    };
    let expression = ":erlang.display({:code.root_dir(), :code.lib_dir(:elixir), \
         :code.get_path(), :code.which(Enum), :code.which(:elixir_parser), :code.which(Mix), \
         Code.delete_path(:code.lib_dir(:elixir) ++ ~c\"/ebin\"), :code.ensure_loaded(URI), \
         :code.get_path()})";
    let scrub = |command: &mut std::process::Command| {
        for name in [
            "ELIXIR_ERL_OPTIONS",
            "ERL_AFLAGS",
            "ERL_FLAGS",
            "ERL_ZFLAGS",
            "ERL_LIBS",
        ] {
            command.env_remove(name);
        }
    };
    // `{"<otp root>","<elixir root>/bin/../lib/elixir",...}` with both roots
    // replaced by placeholders.
    let rooted = |stdout: &str| {
        let mut strings = stdout.split('"');
        let otp = strings.nth(1).expect("code:root_dir/0").to_owned();
        let elixir_lib = strings.nth(1).expect("code:lib_dir(elixir)");
        let elixir = elixir_lib
            .strip_suffix("/bin/../lib/elixir")
            .unwrap_or_else(|| panic!("Elixir lib dir is not under bin/../lib: {elixir_lib}"))
            .to_owned();
        stdout.replace(&elixir, "<elixir>").replace(&otp, "<otp>")
    };

    let mut oracle = std::process::Command::new(elixir_root.join("bin/elixir"));
    oracle.args(["-e", expression]);
    scrub(&mut oracle);
    let oracle = command_output_with_timeout(
        oracle,
        std::time::Duration::from_secs(30),
        "stock Elixir code path oracle",
    );
    assert!(oracle.status.success(), "oracle: {}", oracle.stderr);
    let expected = rooted(&oracle.stdout);

    let boot_cache = tempfile::TempDir::new().expect("create boot cache directory");
    for (boot, no_boot_cache) in [("uncached", "1"), ("capturing", "0"), ("restored", "0")] {
        let mut candidate = std::process::Command::new(assert_cmd::cargo::cargo_bin("dreamvm"));
        candidate
            .args(["elixir", "-e", expression])
            .env_remove("DREAMVM_OTP_ROOT")
            .env_remove("DREAMVM_ELIXIR_ROOT")
            .env("DREAMVM_NO_BOOT_CACHE", no_boot_cache)
            .env("DREAMVM_BOOT_CACHE_DIR", boot_cache.path())
            .env("DREAMVM_NO_EVAL_CACHE", "1")
            .env("DREAMVM_LOG", "warn");
        scrub(&mut candidate);
        let candidate = command_output_with_timeout(
            candidate,
            std::time::Duration::from_secs(45),
            "embedded Elixir code path candidate",
        );
        assert!(
            candidate.status.success(),
            "{boot} boot: {}",
            candidate.stderr
        );
        assert_eq!(rooted(&candidate.stdout), expected, "{boot} boot");
        match boot {
            "uncached" => assert_eq!(boot_cache_snap_count(boot_cache.path()), 0),
            "capturing" | "restored" => assert_eq!(
                boot_cache_snap_count(boot_cache.path()),
                1,
                "{boot} leg must populate and reuse a cached boot snapshot"
            ),
            _ => unreachable!(),
        }
    }
}

/// `dreamvm erl` with the embedded Elixir bundle must report the identical
/// `code:lib_dir(elixir)` whether boot caching is disabled, capturing, or
/// restoring from cache.
#[cfg(unix)]
#[test]
fn embedded_erl_code_lib_dir_elixir_matches_with_and_without_boot_cache() {
    let boot_cache = tempfile::TempDir::new().expect("create boot cache directory");
    let mut outputs = Vec::new();
    for (boot, no_boot_cache) in [("uncached", "1"), ("capturing", "0"), ("restored", "0")] {
        let mut cmd = std::process::Command::new(assert_cmd::cargo::cargo_bin("dreamvm"));
        cmd.args([
            "erl",
            "-noshell",
            "-eval",
            "io:format(\"~p~n\", [code:lib_dir(elixir)]), halt().",
        ])
        .env_remove("DREAMVM_OTP_ROOT")
        .env_remove("DREAMVM_ELIXIR_ROOT")
        .env_remove("ERL_AFLAGS")
        .env_remove("ERL_FLAGS")
        .env_remove("ERL_ZFLAGS")
        .env_remove("ERL_LIBS")
        .env("DREAMVM_NO_BOOT_CACHE", no_boot_cache)
        .env("DREAMVM_BOOT_CACHE_DIR", boot_cache.path())
        .env("DREAMVM_LOG", "warn");
        let out = command_output_with_timeout(
            cmd,
            std::time::Duration::from_secs(30),
            "embedded erl code:lib_dir(elixir)",
        );
        assert!(out.status.success(), "{boot} boot: {}", out.stderr);
        match boot {
            "uncached" => assert_eq!(boot_cache_snap_count(boot_cache.path()), 0),
            "capturing" | "restored" => assert_eq!(
                boot_cache_snap_count(boot_cache.path()),
                1,
                "{boot} leg must populate and reuse a cached OTP boot snapshot"
            ),
            _ => unreachable!(),
        }
        outputs.push(out.stdout);
    }
    assert!(
        outputs[0].contains("/bin/../lib/elixir"),
        "expected embedded Elixir lib dir, got: {:?}",
        outputs[0]
    );
    assert_eq!(
        outputs[1], outputs[0],
        "capturing boot diverged from uncached"
    );
    assert_eq!(
        outputs[2], outputs[0],
        "restored boot diverged from uncached"
    );
}

/// `mix deps.compile` builds an Erlang-only dependency and then an Elixir one
/// in the same VM. Compiling the Erlang project makes Mix prune the code path
/// down to what that project needs; the Elixir dependency's `mix.exs` and
/// sources then need compiler modules that were not loaded before the prune.
#[cfg(unix)]
#[test]
fn embedded_mix_compiles_an_elixir_dependency_after_an_erlang_one() {
    /// Release-build, idle-host budget for one `mix deps.compile` of two tiny
    /// path dependencies. Multiplied by [`support::timeout_scale`]; the debug
    /// default takes it to 150s, inside the nextest slow-timeout so this
    /// deadline fires first and reports the child's output.
    const DEPS_COMPILE_BUDGET: std::time::Duration = std::time::Duration::from_secs(15);

    let tmp = tempfile::TempDir::new().expect("create Mix project tempdir");
    let project = tmp.path().join("top");
    for (relative, contents) in [
        (
            "top/mix.exs",
            "defmodule Top.MixProject do\n  use Mix.Project\n\n  def project do\n    \
             [app: :top, version: \"0.1.0\", \
             deps: [{:erl_dep, path: \"../erl_dep\"}, {:ex_dep, path: \"../ex_dep\"}]]\n  \
             end\nend\n",
        ),
        (
            "erl_dep/mix.exs",
            "defmodule ErlDep.MixProject do\n  use Mix.Project\n\n  def project do\n    \
             [app: :erl_dep, version: \"0.1.0\", language: :erlang, deps: []]\n  end\nend\n",
        ),
        (
            "erl_dep/src/erl_dep.erl",
            "-module(erl_dep).\n-export([answer/0]).\n\nanswer() -> 42.\n",
        ),
        (
            "ex_dep/mix.exs",
            "defmodule ExDep.MixProject do\n  use Mix.Project\n\n  def project do\n    \
             [app: :ex_dep, version: \"0.1.0\", deps: [{:erl_dep, path: \"../erl_dep\"}]]\n  \
             end\nend\n",
        ),
        (
            "ex_dep/lib/ex_dep.ex",
            "defmodule ExDep do\n  def answer, do: inspect(:erl_dep.answer())\nend\n",
        ),
    ] {
        let path = tmp.path().join(relative);
        std::fs::create_dir_all(path.parent().expect("fixture file parent"))
            .expect("create fixture directory");
        std::fs::write(&path, contents).expect("write fixture file");
    }

    let mut command = std::process::Command::new(assert_cmd::cargo::cargo_bin("dreamvm"));
    command
        .args(["mix", "deps.compile"])
        .current_dir(&project)
        .env_remove("DREAMVM_OTP_ROOT")
        .env_remove("DREAMVM_ELIXIR_ROOT")
        .env_remove("MIX_ENV")
        .env_remove("MIX_TARGET")
        .env_remove("MIX_BUILD_PATH")
        .env_remove("MIX_DEPS_PATH")
        .env_remove("MIX_OS_DEPS_COMPILE_PARTITION_COUNT")
        .env_remove("ELIXIR_ERL_OPTIONS")
        .env_remove("ERL_AFLAGS")
        .env_remove("ERL_FLAGS")
        .env_remove("ERL_ZFLAGS")
        .env_remove("ERL_LIBS")
        .env("DREAMVM_LOG", "warn")
        .env("DREAMVM_BOOT_CACHE_DIR", tmp.path().join("boot-cache"))
        .env("MIX_HOME", tmp.path().join("mix-home"))
        .env("HEX_HOME", tmp.path().join("hex-home"));
    let output = command_output_with_timeout(
        command,
        support::scaled(DEPS_COMPILE_BUDGET),
        "embedded mix deps.compile of an Erlang then an Elixir dependency",
    );

    assert!(
        output.status.success(),
        "stdout:\n{}\nstderr:\n{}",
        output.stdout,
        output.stderr
    );
    let erlang = output.stdout.find("Generated erl_dep app");
    let elixir = output.stdout.find("Generated ex_dep app");
    assert!(
        matches!((erlang, elixir), (Some(erlang), Some(elixir)) if erlang < elixir),
        "the Erlang dependency compiles before the Elixir one\nstdout:\n{}",
        output.stdout
    );
    let build = project.join("_build/dev/lib");
    assert!(build.join("erl_dep/ebin/erl_dep.beam").is_file());
    assert!(build.join("ex_dep/ebin/Elixir.ExDep.beam").is_file());
}
