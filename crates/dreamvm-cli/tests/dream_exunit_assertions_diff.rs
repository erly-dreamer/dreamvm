//! Differential ExUnit assertion-failure formatting + `elixirc` doctest, DREAM
//! vs the pinned OTP 29.0.5 + Elixir 1.20.2.
//!
//! ExUnit's FAILURE OUTPUT -- the `Assertion with == failed` block, the
//! `left:`/`right:` diff, the `assert_receive` mailbox dump, the `assert_raise`
//! message mismatch -- is what an Elixir developer reads when a test fails. It is
//! a byte-for-byte developer-facing contract, so DREAM must format it exactly as
//! Elixir-on-OTP does on the same `.beam` set (ADR 0012: DREAM runs Elixir's own
//! `ex_unit.beam`, it does not reimplement ExUnit).
//!
//! Two surfaces are pinned:
//!
//! 1. `assertions`: an intentionally-failing ExUnit `.exs` (the `==` diff, the
//!    `assert_receive` mailbox dump, an `assert_raise` message mismatch, a
//!    crashing-not-asserting test). The whole normalized output -- failure
//!    bodies AND the new 1.20 `Result:`/`Failed:` summary -- must match, and the
//!    exit code must be `2` (ExUnit's failure code) on both.
//! 2. `elixirc_doctest`: `dreamvm elixirc` compiles a module (emitting the `Docs`
//!    chunk), then `dreamvm elixir` runs a `doctest` over it -- the doctest path
//!    needs a compiled `.beam`, which an in-memory `.exs` cannot provide. The
//!    normalized output (a passing + a failing doctest, the `Doctest failed`
//!    block) must match the oracle, exercising the new `elixirc` launcher.
//!
//! Only timing (`Finished in ...`), the host-dependent `max_cases`, and the
//! latin1-encoding warning are normalized away; the failure bodies and summary
//! are asserted verbatim. The test shells out to Elixir four times, so it is
//! slower than the small launcher checks.

mod support;

use support::{elixir_root, otp_root};

use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// The DREAM binary under test.
fn dream_bin() -> PathBuf {
    let bin = PathBuf::from(env!("CARGO_BIN_EXE_dreamvm"));
    assert!(bin.exists(), "CARGO_BIN_EXE_dreamvm missing: {bin:?}");
    bin
}

/// Prepend the selected tool directories so child processes cannot switch to
/// an unrelated ambient `erl` or `elixir`.
fn prepend_path(dirs: &[PathBuf]) -> String {
    let existing = std::env::var_os("PATH").unwrap_or_default();
    let mut parts: Vec<PathBuf> = dirs.to_vec();
    parts.extend(std::env::split_paths(&existing));
    std::env::join_paths(parts)
        .expect("join PATH")
        .into_string()
        .expect("PATH is utf8")
}

struct Run {
    stdout: String,
    stderr: String,
    code: i32,
    timed_out: bool,
    elapsed: Duration,
}

fn run_bounded(mut cmd: Command, wall: Duration) -> Run {
    let start = Instant::now();
    let mut child = cmd
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn bounded command");

    let mut timed_out = false;
    loop {
        match child.try_wait().expect("poll bounded command") {
            Some(_) => break,
            None if start.elapsed() >= wall => {
                let _ = child.kill();
                timed_out = true;
                break;
            }
            None => std::thread::sleep(Duration::from_millis(100)),
        }
    }

    let out = child.wait_with_output().expect("collect bounded command");
    Run {
        stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        code: out.status.code().unwrap_or(-1),
        timed_out,
        elapsed: start.elapsed(),
    }
}

/// Strip the legitimately-varying bits from ExUnit output: the latin1 warning,
/// the wall-clock `Finished in ...` line, and the host-dependent `max_cases`.
/// Everything else -- failure bodies, the `left:`/`right:` diff, the mailbox
/// dump, the `Result:`/`Failed:` summary -- is asserted verbatim.
fn normalize(out: &str) -> String {
    out.lines()
        .filter(|l| !l.contains("native name encoding of latin1"))
        .map(|l| {
            let l = l.trim_end();
            if let Some(idx) = l.find("Finished in ") {
                format!("{}Finished in TIME", &l[..idx])
            } else if let Some(idx) = l.find("max_cases: ") {
                format!("{}max_cases: NN", &l[..idx])
            } else {
                l.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// The intentionally-failing ExUnit script. Exercises the `==` diff, the
/// `assert_receive` timeout mailbox dump, an `assert_raise` message mismatch, and
/// a crashing (not asserting) test -- the four highest-yield failure shapes.
///
/// The `==` diff cases deliberately avoid atom-keyed maps: OTP iterates
/// atom-keyed flatmaps in atom-table-index (interning) order, which has no
/// portable oracle (documented `known_divergence` -- map iteration order is
/// undefined in Erlang). Lists, tuples, integer-keyed maps, and strings all have
/// a deterministic term-order oracle and so compare byte-for-byte; those are
/// what the diff formatter is pinned against here.
const FAILING_SCRIPT: &str = r#"ExUnit.start(seed: 0, colors: [enabled: false])
defmodule AssertDiffTest do
  use ExUnit.Case
  test "list eq diff" do
    assert [1, 2, 3, 4] == [1, 2, 99, 4]
  end
  test "integer map eq diff" do
    assert %{1 => :a, 2 => :b, 3 => :c} == %{1 => :a, 2 => :b, 3 => :z}
  end
  test "tuple eq diff" do
    assert {:ok, "alpha"} == {:error, "beta"}
  end
  test "assert_receive mailbox dump" do
    send(self(), {:other, 1})
    send(self(), {:another, 2})
    assert_receive {:wanted, _}, 100
  end
  test "assert_raise message mismatch" do
    assert_raise RuntimeError, "expected msg", fn -> raise RuntimeError, "actual msg" end
  end
  test "raises not asserts" do
    Map.fetch!(%{}, :missing)
  end
end
"#;

#[test]
fn dream_exunit_assertion_failures_match_oracle() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let Some(elixir_root) = elixir_root() else {
        return;
    };

    // Deadline ordering. This test runs by default, so nextest's whole-test cap
    // applies, and the cap must never fire before one of the deadlines below:
    // the cap SIGKILLs and prints "test timed out", where these panic with the
    // child's stdout and stderr. The two legs are sequential, so what has to fit
    // under the 180s cap is their SUM.
    //
    // Measured in a debug build -- the profile every ordinary sweep runs -- on a
    // host under parallel load: oracle 0.7s, DREAM 17.6s, 18.6s for the whole
    // test. The previous 60/120 pair summed to exactly the cap, so neither leg's
    // diagnostic could fire.
    //
    // The oracle shells out to the pinned Elixir, which DREAM's build profile
    // does not touch, so a flat constant is the honest description. The DREAM leg
    // runs the same script on DREAM's interpreter and does pay the debug penalty,
    // so it takes `scaled`, sized from the debug measurement rather than from a
    // release one. That lands at 65s in a debug build and 20s in a release one.
    let oracle_timeout = Duration::from_secs(15);
    let dream_timeout = support::scaled(Duration::from_secs(5));

    let scratch = support::tempdir("exunit-assertions");
    let script = scratch.join("assert_diff_test.exs");
    std::fs::write(&script, FAILING_SCRIPT).expect("write script");

    // --- oracle: pinned bin/elixir on the same .beam set DREAM consumes ---
    let mut oracle_cmd = Command::new(elixir_root.join("bin").join("elixir"));
    oracle_cmd
        .arg(&script)
        .env(
            "PATH",
            prepend_path(&[otp_root.join("bin"), elixir_root.join("bin")]),
        )
        .env("ELIXIR_ERL_OPTIONS", "+fnu");
    let oracle = run_bounded(oracle_cmd, oracle_timeout);
    assert!(
        !oracle.timed_out,
        "oracle elixir timed out after {:?}; stderr:\n{}",
        oracle.elapsed, oracle.stderr
    );

    // --- DREAM: consume the same pinned Elixir .beam set on DREAM's VM ---
    let mut dream_cmd = Command::new(dream_bin());
    dream_cmd
        .args(["elixir", script.to_str().unwrap()])
        .env("DREAM_OTP_ROOT", &otp_root)
        .env("DREAM_ELIXIR_ROOT", &elixir_root)
        .env("ELIXIR_ERL_OPTIONS", "+fnu")
        .env("RUST_LOG", "off");
    let dream = run_bounded(dream_cmd, dream_timeout);
    assert!(
        !dream.timed_out,
        "dreamvm elixir timed out after {:?}; stderr:\n{}\nstdout:\n{}",
        dream.elapsed, dream.stderr, dream.stdout
    );

    // ExUnit's failure exit code is 2; both sides must agree.
    assert_eq!(
        oracle.code, 2,
        "oracle should exit 2 (ExUnit failures); stdout:\n{}",
        oracle.stdout
    );
    assert_eq!(
        dream.code, oracle.code,
        "DREAM exit code must match the oracle (ExUnit failure code 2)\n\
         DREAM stdout:\n{}\nDREAM stderr:\n{}",
        dream.stdout, dream.stderr
    );

    // The whole assertion-failure output -- diff bodies, mailbox dump, summary --
    // is the developer-facing contract and must match byte-for-byte (modulo
    // timing / max_cases / the latin1 warning).
    assert_eq!(
        normalize(&dream.stdout),
        normalize(&oracle.stdout),
        "DREAM ExUnit failure formatting must match the pinned OTP+Elixir oracle\n\
         === DREAM ===\n{}\n=== ORACLE ===\n{}",
        dream.stdout,
        oracle.stdout
    );
}

const DOCTEST_MODULE: &str = r#"defmodule DoctestMod do
  @doc """
  Adds two numbers.

      iex> DoctestMod.add(1, 2)
      3

      iex> DoctestMod.add(2, 2)
      5
  """
  def add(a, b), do: a + b
end
"#;

const DOCTEST_RUNNER: &str = r#"ExUnit.start(seed: 0, colors: [enabled: false])
defmodule DoctestModTest do
  use ExUnit.Case
  doctest DoctestMod
end
"#;

/// `dreamvm elixirc` compiles a module with its `Docs` chunk, then `dreamvm elixir`
/// runs a `doctest` over it. The doctest path needs a compiled `.beam` (an
/// in-memory `.exs` cannot surface `@doc`), so this is the smallest fixture that
/// exercises the `elixirc` launcher AND the doctest failure formatting end to
/// end -- one passing example, one failing (`Doctest failed` / `left:`/`right:`).
#[test]
fn dream_elixirc_doctest_matches_oracle() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let Some(elixir_root) = elixir_root() else {
        return;
    };

    // Deadline ordering. This test runs by default, so nextest's whole-test cap
    // applies, and the cap must never fire before one of the deadlines below:
    // the cap SIGKILLs and prints "test timed out", where these panic with the
    // child's stdout and stderr. The four legs are sequential, so what has to fit
    // under the 180s cap is their SUM.
    //
    // Measured in a debug build -- the profile every ordinary sweep runs -- on a
    // host under parallel load: oracle compile 0.40s and oracle run 0.40s, DREAM
    // compile 3.7s and DREAM run 11.8s, 16.5s for the whole test. The previous
    // 60/60/120/120 budgets summed to 360s, twice the cap, so no leg's diagnostic
    // could fire.
    //
    // The oracle legs shell out to the pinned Elixir, which DREAM's build profile
    // does not touch, so flat constants are the honest description. The DREAM legs
    // run `elixirc` and the doctest runner on DREAM's interpreter and do pay the
    // debug penalty, so they take `scaled`, sized from the debug measurements
    // rather than from release ones. That lands at 70s in a debug build and 34s
    // in a release one.
    let oracle_timeout = Duration::from_secs(15);
    let dream_compile_timeout = support::scaled(Duration::from_secs(1));
    let dream_run_timeout = support::scaled(Duration::from_secs(3));

    let scratch = support::tempdir("elixirc-doctest");
    let module_src = scratch.join("doctest_mod.ex");
    let runner = scratch.join("doctest_mod_test.exs");
    std::fs::write(&module_src, DOCTEST_MODULE).expect("write module");
    std::fs::write(&runner, DOCTEST_RUNNER).expect("write runner");

    let oracle_path = prepend_path(&[otp_root.join("bin"), elixir_root.join("bin")]);

    // --- oracle: pinned bin/elixirc compile, then bin/elixir run ---
    let oracle_ebin = scratch.join("oracle_ebin");
    std::fs::create_dir_all(&oracle_ebin).expect("create oracle ebin");
    let mut oracle_compile = Command::new(elixir_root.join("bin").join("elixirc"));
    oracle_compile
        .args([
            "-o",
            oracle_ebin.to_str().unwrap(),
            module_src.to_str().unwrap(),
        ])
        .env("PATH", &oracle_path)
        .env("ELIXIR_ERL_OPTIONS", "+fnu");
    let oc = run_bounded(oracle_compile, oracle_timeout);
    assert!(
        !oc.timed_out,
        "oracle elixirc timed out; stderr:\n{}",
        oc.stderr
    );
    assert_eq!(oc.code, 0, "oracle elixirc failed; stderr:\n{}", oc.stderr);
    assert!(
        oracle_ebin.join("Elixir.DoctestMod.beam").exists(),
        "oracle elixirc produced no .beam"
    );

    let mut oracle_run = Command::new(elixir_root.join("bin").join("elixir"));
    oracle_run
        .args([
            "-pa",
            oracle_ebin.to_str().unwrap(),
            runner.to_str().unwrap(),
        ])
        .env("PATH", &oracle_path)
        .env("ELIXIR_ERL_OPTIONS", "+fnu");
    let oracle = run_bounded(oracle_run, oracle_timeout);
    assert!(
        !oracle.timed_out,
        "oracle doctest run timed out; stderr:\n{}",
        oracle.stderr
    );
    assert_eq!(
        oracle.code, 2,
        "oracle doctest should exit 2 (ExUnit failure code, one failing doctest); stdout:\n{}",
        oracle.stdout
    );

    // --- DREAM: its own elixirc compile, then its own elixir run ---
    let dream_ebin = scratch.join("dream_ebin");
    std::fs::create_dir_all(&dream_ebin).expect("create dream ebin");
    let mut dream_compile = Command::new(dream_bin());
    dream_compile
        .args([
            "elixirc",
            "-o",
            dream_ebin.to_str().unwrap(),
            module_src.to_str().unwrap(),
        ])
        .env("DREAM_OTP_ROOT", &otp_root)
        .env("DREAM_ELIXIR_ROOT", &elixir_root)
        .env("ELIXIR_ERL_OPTIONS", "+fnu")
        .env("RUST_LOG", "off");
    let dc = run_bounded(dream_compile, dream_compile_timeout);
    assert!(
        !dc.timed_out,
        "dreamvm elixirc timed out; stderr:\n{}",
        dc.stderr
    );
    assert_eq!(
        dc.code, 0,
        "dreamvm elixirc failed; stderr:\n{}\nstdout:\n{}",
        dc.stderr, dc.stdout
    );
    assert!(
        dream_ebin.join("Elixir.DoctestMod.beam").exists(),
        "dreamvm elixirc produced no .beam (the new launcher must compile)"
    );

    let mut dream_run = Command::new(dream_bin());
    dream_run
        .args([
            "elixir",
            "-pa",
            dream_ebin.to_str().unwrap(),
            runner.to_str().unwrap(),
        ])
        .env("DREAM_OTP_ROOT", &otp_root)
        .env("DREAM_ELIXIR_ROOT", &elixir_root)
        .env("ELIXIR_ERL_OPTIONS", "+fnu")
        .env("RUST_LOG", "off");
    let dream = run_bounded(dream_run, dream_run_timeout);
    assert!(
        !dream.timed_out,
        "dream doctest run timed out; stderr:\n{}\nstdout:\n{}",
        dream.stderr, dream.stdout
    );

    assert_eq!(
        dream.code, oracle.code,
        "DREAM doctest exit code must match the oracle\nDREAM stdout:\n{}\nDREAM stderr:\n{}",
        dream.stdout, dream.stderr
    );
    assert_eq!(
        normalize(&dream.stdout),
        normalize(&oracle.stdout),
        "DREAM doctest formatting must match the pinned OTP+Elixir oracle\n\
         === DREAM ===\n{}\n=== ORACLE ===\n{}",
        dream.stdout,
        oracle.stdout
    );
}
