//! Differential `ExUnit.CaptureIO` device capture, DREAM vs the pinned
//! OTP 29.0.5 + Elixir 1.20.
//!
//! `capture_io(:stderr, fun)` works by *re-registering the name*: ExUnit's
//! `CaptureServer` unregisters `:standard_error`, registers a `StringIO` under
//! it, and puts the original back afterwards. So every write a test performs
//! must resolve `standard_error` through the name registry at the moment of the
//! write. Any shortcut that decides where `standard_error` goes without
//! consulting `whereis` sends the bytes to the real fd 2 instead, and the
//! capture comes back EMPTY -- the test then fails with an assertion about the
//! message, not with anything pointing at IO routing.
//!
//! Two DREAM defects produced exactly that, and this test pins both:
//!
//! 1. `io:put_chars/2` and `io:format/3` resolved the registered device only
//!    through the calling scheduler's process table. A device owned by a
//!    sibling therefore fell through to the direct host-stderr path. The
//!    historical reproducer used redistribution to expose that placement;
//!    this current test preserves concurrent name replacement and routing but
//!    does not assert that a `StringIO` occupies a sibling owner.
//! 2. `io:format/3` additionally treated `standard_error` as a fast-path atom
//!    that never consulted `whereis` at all, so it disagreed with
//!    `io:put_chars/2` on the same device.
//!
//! The suite here is deliberately CONCURRENT -- 24 async cases across the three
//! entry points Elixir code actually uses (`:io.put_chars/2`, `:io.format/3`,
//! `IO.warn/1`) -- because a serial capture passes even with both defects
//! present. Every case asserts on its OWN marker, so a case that sees another
//! case's output fails just as loudly as one that sees nothing.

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

/// Keep only the ExUnit verdict lines. Case ORDER is scheduling-dependent for
/// async tests and carries no contract, so the summary and any failure headers
/// are what this compares.
fn verdict(out: &str) -> String {
    let mut lines: Vec<String> = out
        .lines()
        .map(str::trim_end)
        .filter(|l| l.starts_with("Result:") || l.starts_with("Failed:") || l.contains(") test "))
        .map(|l| l.trim().to_owned())
        .collect();
    lines.sort();
    lines.join("\n")
}

/// 24 concurrent captures of `:standard_error`, eight through each of the three
/// entry points. Each case asserts on a marker unique to itself.
const CAPTURE_SCRIPT: &str = r#"ExUnit.start(seed: 0, colors: [enabled: false])

# Populate the live set before concurrent captures start. This keeps the
# historical workload shape and stresses registry replacement and cleanup, but
# current fixed residency does not make it a sibling-owner placement witness.
parent = self()

churn = fn ->
  send(parent, :up)
  Process.sleep(:infinity)
end

Enum.each(1..400, fn _ -> spawn(churn) end)

Enum.each(1..400, fn _ ->
  receive do
    :up -> :ok
  after
    5_000 -> raise "churn process never started"
  end
end)

defmodule CaptureDeviceTest do
  use ExUnit.Case, async: true
  import ExUnit.CaptureIO

  for i <- 1..8 do
    test "put_chars #{i}" do
      n = unquote(i)
      out = capture_io(:stderr, fn -> :io.put_chars(:standard_error, ~c"pc#{n}\n") end)
      assert out =~ "pc#{n}"
    end

    test "format #{i}" do
      n = unquote(i)
      out = capture_io(:stderr, fn -> :io.format(:standard_error, "fm~p~n", [n]) end)
      assert out =~ "fm#{n}"
    end

    test "warn #{i}" do
      n = unquote(i)
      out = capture_io(:stderr, fn -> IO.warn("wn#{n}") end)
      assert out =~ "wn#{n}"
    end
  end
end
"#;

#[test]
fn dream_concurrent_stderr_capture_matches_oracle() {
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
    // host under parallel load: oracle 1.7s, DREAM 28.6s, 31.0s for the whole
    // test. The previous 60/180 pair summed to exactly the cap, so neither leg's
    // diagnostic could fire.
    //
    // The oracle shells out to the pinned Elixir, which DREAM's build profile
    // does not touch, so a flat constant is the honest description. The DREAM leg
    // runs the same script on DREAM's interpreter and does pay the debug penalty,
    // so it takes `scaled`, sized from the debug measurement rather than from a
    // release one. That lands at 90s in a debug build and 27s in a release one.
    let oracle_timeout = Duration::from_secs(20);
    let dream_timeout = support::scaled(Duration::from_secs(7));

    let scratch = support::tempdir("capture-io-device");
    let script = scratch.join("capture_device_test.exs");
    std::fs::write(&script, CAPTURE_SCRIPT).expect("write script");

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

    // The oracle is the claim that these 24 captures are supposed to succeed:
    // if upstream ever stopped passing them, the comparison below would be
    // meaningless and this assertion says so first.
    assert!(
        oracle.stdout.contains("24 tests, 0 failures")
            || oracle.stdout.contains("Result: 24 passed"),
        "oracle must capture all 24 concurrent writes; stdout:\n{}",
        oracle.stdout
    );
    assert_eq!(
        dream.code, oracle.code,
        "DREAM exit code must match the oracle\nDREAM stdout:\n{}\nDREAM stderr:\n{}",
        dream.stdout, dream.stderr
    );
    assert_eq!(
        verdict(&dream.stdout),
        verdict(&oracle.stdout),
        "every concurrent `capture_io(:stderr, ...)` must see its own write on \
         DREAM exactly as on the oracle -- an empty capture means the write was \
         routed past the registered device\n=== DREAM ===\n{}\n=== ORACLE ===\n{}",
        dream.stdout,
        oracle.stdout
    );
}
