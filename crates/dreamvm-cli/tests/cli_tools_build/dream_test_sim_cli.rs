//! CLI integration test for `dreamvm test --sim`: multi-seed exploration, chaos
//! `ddmin` shrinking to `.sim.cbor`, and bit-for-bit `--replay <file.sim.cbor>`.

use std::process::{Command, Stdio};

use serde_json::Value;

#[test]
fn dream_test_sim_cli_seeds_shrink_and_cbor_replay() {
    let otp = dreamvm_test::toolchain::OtpInstallation::discover().expect("discover OTP");
    let tmp = tempfile::tempdir().expect("tempdir");

    let erl_src = tmp.path().join("cli_sim_suite.erl");
    std::fs::write(
        &erl_src,
        r#"-module(cli_sim_suite).
-export([pass_entry/0, fail_on_enospc/0]).

pass_entry() ->
    true = dreamvm_sim:is_active(),
    _ = erlang:send_after(10000, self(), wake_up),
    receive
        wake_up -> ok
    end.

fail_on_enospc() ->
    fail_loop(8).

fail_loop(0) -> ok;
fail_loop(N) ->
    _ = erlang:send_after(5, self(), step),
    receive step -> ok end,
    case dreamvm_sim:check_fs_fault(<<"/sim/data/state.db">>) of
        {error, enospc} -> erlang:error(disk_full_unhandled);
        ok -> fail_loop(N - 1)
    end.
"#,
    )
    .expect("write erl");

    let st = Command::new(otp.executable("erlc").expect("erlc"))
        .arg("-o")
        .arg(tmp.path())
        .arg(&erl_src)
        .stdin(Stdio::null())
        .status()
        .expect("erlc");
    assert!(st.success(), "erlc failed");

    let bin = env!("CARGO_BIN_EXE_dreamvm");

    // 1. Run 5 passing seeds across 3 simulated nodes with 10s virtual timers (completes in <1s):
    let pass_out = Command::new(bin)
        .args([
            "test",
            "--sim",
            "--seeds",
            "5",
            "--nodes",
            "3",
            "--pa",
            tmp.path().to_str().unwrap(),
            "--module",
            "cli_sim_suite",
            "--function",
            "pass_entry",
            "--json",
        ])
        .stdin(Stdio::null())
        .output()
        .expect("run dreamvm test --sim pass_entry");
    assert!(
        pass_out.status.success(),
        "expected pass_entry to succeed: {}",
        String::from_utf8_lossy(&pass_out.stderr)
    );
    let pass_json: Value = serde_json::from_slice(&pass_out.stdout).expect("pass json");
    assert_eq!(pass_json["status"], "ok");
    assert_eq!(pass_json["seeds_passed"], 5);

    // 2. Run with `--chaos net,vfs` against `fail_on_enospc` -> shrinks to <= 1 fault & writes `.sim.cbor`!
    let repro_path = tmp.path().join("counterexample.sim.cbor");
    let fail_out = Command::new(bin)
        .args([
            "test",
            "--sim",
            "--seeds",
            "20",
            "--nodes",
            "3",
            "--chaos",
            "net,vfs",
            "--pa",
            tmp.path().to_str().unwrap(),
            "--module",
            "cli_sim_suite",
            "--function",
            "fail_on_enospc",
            "--out-reproducer",
            repro_path.to_str().unwrap(),
            "--json",
        ])
        .stdin(Stdio::null())
        .output()
        .expect("run dreamvm test --sim fail_on_enospc");
    assert!(
        !fail_out.status.success(),
        "expected chaos run to catch disk_full_unhandled"
    );
    assert!(repro_path.exists(), "expected .sim.cbor reproducer on disk");
    let fail_json: Value = serde_json::from_slice(&fail_out.stdout).expect("fail json");
    assert_eq!(fail_json["status"], "failed");
    assert_eq!(
        fail_json["shrunk_faults"], 1,
        "expected ddmin to shrink chaos faults down to 1 single fs_fault: {fail_json}"
    );

    // 3. Replay `--replay counterexample.sim.cbor` and verify `bit_identical_digest == true`:
    let replay_out = Command::new(bin)
        .args([
            "test",
            "--sim",
            "--pa",
            tmp.path().to_str().unwrap(),
            "--replay",
            repro_path.to_str().unwrap(),
            "--json",
        ])
        .stdin(Stdio::null())
        .output()
        .expect("run dreamvm test --sim --replay");
    assert!(!replay_out.status.success());
    let replay_json: Value = serde_json::from_slice(&replay_out.stdout).expect("replay json");
    assert_eq!(replay_json["mode"], "replay");
    assert_eq!(replay_json["reproduced"], true);
    assert_eq!(replay_json["bit_identical_digest"], true);
    assert_eq!(replay_json["trace_digest"], fail_json["trace_digest"]);
}

/// Run `dreamvm test --sim` with `args`, bounded, and return its captured run.
fn sim_run(args: &[&str]) -> dreamvm_test::toolchain::Run {
    let mut command = Command::new(env!("CARGO_BIN_EXE_dreamvm"));
    command.args(["test", "--sim"]).args(args);
    let run = dreamvm_test::toolchain::spawn_bounded(&mut command)
        .wait(std::time::Duration::from_secs(120));
    assert!(
        !run.timed_out,
        "dreamvm test --sim timed out: {}",
        run.stderr
    );
    run
}

#[test]
fn dream_test_sim_cli_rejects_bad_inputs_and_distinguishes_replay_failures() {
    let otp = dreamvm_test::toolchain::OtpInstallation::discover().expect("discover OTP");
    let tmp = tempfile::tempdir().expect("tempdir");
    let compile = |dir: &std::path::Path, body: &str| {
        std::fs::create_dir_all(dir).expect("mkdir");
        let src = dir.join("cli_sim_edge.erl");
        std::fs::write(&src, body).expect("write erl");
        let st = Command::new(otp.executable("erlc").expect("erlc"))
            .arg("-o")
            .arg(dir)
            .arg(&src)
            .stdin(Stdio::null())
            .status()
            .expect("erlc");
        assert!(st.success(), "erlc failed");
    };
    let failing = tmp.path().join("failing");
    compile(
        &failing,
        "-module(cli_sim_edge).\n-export([entry/0]).\nentry() -> erlang:error(first_failure).\n",
    );
    let other = tmp.path().join("other");
    compile(
        &other,
        "-module(cli_sim_edge).\n-export([entry/0]).\nentry() -> erlang:error(second_failure).\n",
    );
    let failing = failing.to_str().unwrap();
    let other = other.to_str().unwrap();

    // A missing input path is an error, not an empty module set.
    let missing = tmp.path().join("no-such-dir");
    let run = sim_run(&["--pa", missing.to_str().unwrap()]);
    assert_eq!(run.status.code(), Some(1), "{}", run.stderr);
    assert!(
        run.stderr.contains("cannot access input path"),
        "{}",
        run.stderr
    );

    // An unknown chaos family is rejected instead of running a clean baseline.
    let run = sim_run(&["--chaos", "net,disk"]);
    assert_eq!(run.status.code(), Some(1), "{}", run.stderr);
    assert!(
        run.stderr.contains("unknown chaos family \"disk\""),
        "{}",
        run.stderr
    );

    // A module that cannot load is a setup error: no counterexample is written.
    let broken = tmp.path().join("broken");
    std::fs::create_dir(&broken).expect("mkdir");
    std::fs::write(broken.join("cli_sim_edge.beam"), b"not a beam file").expect("write beam");
    let repro = tmp.path().join("setup.sim.cbor");
    let run = sim_run(&[
        "--pa",
        broken.to_str().unwrap(),
        "--module",
        "cli_sim_edge",
        "--function",
        "entry",
        "--out-reproducer",
        repro.to_str().unwrap(),
    ]);
    assert_eq!(run.status.code(), Some(1), "{}", run.stderr);
    assert!(
        run.stderr.contains("scenario setup failed"),
        "{}",
        run.stderr
    );
    assert!(
        !repro.exists(),
        "a setup error must not publish a counterexample"
    );

    // A failing entrypoint records its reason; replaying against different
    // code reports a different failure rather than a reproduction.
    let repro = tmp.path().join("entry.sim.cbor");
    let run = sim_run(&[
        "--pa",
        failing,
        "--module",
        "cli_sim_edge",
        "--function",
        "entry",
        "--out-reproducer",
        repro.to_str().unwrap(),
        "--json",
    ]);
    assert_eq!(run.status.code(), Some(1), "{}", run.stderr);
    let same = sim_run(&[
        "--pa",
        failing,
        "--replay",
        repro.to_str().unwrap(),
        "--json",
    ]);
    let same_json: Value = serde_json::from_str(&same.stdout).expect("replay json");
    assert_eq!(same_json["outcome"], "reproduced", "{same_json}");
    assert_eq!(same_json["reproduced"], true);
    let diff = sim_run(&["--pa", other, "--replay", repro.to_str().unwrap(), "--json"]);
    assert_eq!(diff.status.code(), Some(1), "{}", diff.stderr);
    let diff_json: Value = serde_json::from_str(&diff.stdout).expect("replay json");
    assert_eq!(diff_json["outcome"], "different_failure", "{diff_json}");
    assert_eq!(diff_json["reproduced"], false);
    assert_ne!(
        diff_json["failure_reason"],
        diff_json["recorded_failure_reason"]
    );
}
