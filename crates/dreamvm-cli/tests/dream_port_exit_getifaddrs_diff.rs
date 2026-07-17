//! Differential sweep for two close-and-enumerate surfaces vs OTP 29.0.1.
//!
//! Both probes boot DREAM's full OTP runtime via `dreamvm escript` and the pinned
//! OTP `escript`, then assert line-exact equality on every `tag=value` probe.
//!
//! ## `port_close/1` link-exit (bug: trapping owner never woke)
//!
//! `erlang:port_close/1` terminates the port with reason `normal` and
//! propagates the exit over the open-time owner<->port link
//! (`erts_internal_port_close_1` -> `erts_port_exit(BIF_P, 0, ...)`;
//! `erl_bif_port.c` `erts_link_create`; `io.c` `terminate_port`). A trapping
//! owner receives `{'EXIT', Port, normal}`; a non-trapping owner is unaffected
//! (a `normal` link-exit is silently absorbed). DREAM's `port_close` arm used to
//! discard the owner and send nothing, so a trapping owner blocked until the
//! `receive` timed out.
//!
//! ## `inet:getifaddrs/0` (bug: Ref-shaped socket vs `is_port` guard)
//!
//! DREAM sockets are `Resource` handles, so the default `inet` backend's
//! `prim_inet:getifaddrs(Socket)` (`prim_inet.erl:1108`, guards `is_port`)
//! raises a `function_clause`. DREAM shadows `inet:getifaddrs/0` with a native
//! `getifaddrs(3)` walk. Both DREAM and OTP enumerate the SAME host, so the full
//! `{ok, [{Ifname, Ifopts}]}` term -- interface names, flags, and the host's
//! actual addresses -- is compared exactly.
//!
//! ## Load robustness: the `getifaddrs` host-state window
//!
//! The reference (OTP) and DREAM legs are two SEPARATE subprocess runs, and the
//! OTP leg is captured BEFORE DREAM's leg. DREAM's leg boots the full OTP
//! runtime, which takes ~13s idle and stretches toward the 60s wall cap under a
//! saturated parallel-agent sweep. `getifaddrs` reads LIVE host interface state,
//! and a real host mutates that state on its own schedule: dynamic global IPv6
//! addresses carry finite RA lifetimes (this dev host has one with
//! `preferred_lft` ~260s), Wi-Fi interfaces flap `up`/`running`, and addresses
//! are added/removed by the OS. When such a change lands in the widening gap
//! between the OTP capture and the DREAM capture, the raw `getifaddrs` line
//! differs even though DREAM's shim is byte-correct -- it faithfully reports the
//! host at ITS capture instant, which is simply a later instant than OTP's. This
//! is a host race, not a DREAM divergence and not an internal probe timeout
//! (proven: mutating `lo`'s address set between the two captures diverges ONLY
//! the `getifaddrs` line; every deterministic probe still matches).
//!
//! The fix keeps the comparison exact without a widened assertion or a retry:
//! DREAM's `getifaddrs` capture must exactly equal the host state at SOME instant
//! inside the DREAM window, and OTP brackets that window with a second, cheap
//! `getifaddrs`-only capture taken right AFTER the DREAM leg. DREAM's line must
//! equal the before-capture or the after-capture exactly. When the host was
//! stable (before == after, the common case) this reduces to the original exact
//! full-term equality; a genuine DREAM getifaddrs bug matches neither bracket and
//! still fails. Every non-`getifaddrs` probe is compared line-exact and reports a
//! truncated DREAM transcript distinctly (`assert_result_lines_match`).
//!
//! ## Cost
//!
//! Each run boots DREAM's full OTP runtime and the pinned OTP oracle -- slow
//! (~66s under load), but `#[ignore]` was lifted (family 1F) so it runs in the
//! default `nextest` sweep; nextest's per-test process bounds it.

mod support;

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};
use support::{TempFile, assert_result_lines_match, tempfile};

// ---------------------------------------------------------------------------
// Harness helpers
// ---------------------------------------------------------------------------

fn mise_otp_root() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    let root = Path::new(&home).join(".local/share/mise/installs/erlang/29.0.1");
    root.is_dir().then_some(root)
}

fn otp_bin(otp_root: &Path, name: &str) -> PathBuf {
    otp_root.join("bin").join(name)
}

fn dream_bin() -> PathBuf {
    let bin = PathBuf::from(env!("CARGO_BIN_EXE_dreamvm"));
    assert!(bin.exists(), "CARGO_BIN_EXE_dreamvm missing: {bin:?}");
    bin
}

struct Run {
    stdout: String,
    stderr: String,
    code: i32,
    timed_out: bool,
}

fn run_bounded(mut cmd: Command, wall: Duration) -> Run {
    use std::process::Stdio;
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
            None => std::thread::sleep(Duration::from_millis(50)),
        }
    }

    let out = child.wait_with_output().expect("collect bounded command");
    Run {
        stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        code: out.status.code().unwrap_or(-1),
        timed_out,
    }
}

fn write_escript(tag: &str, body: &str) -> TempFile {
    tempfile(&format!("port-getifaddrs-{tag}"), ".escript", body)
}

/// Keep only the `tag=value` result lines (lines containing `=`), in order.
fn probe_lines(stdout: &str) -> Vec<String> {
    stdout
        .lines()
        .filter(|line| line.contains('='))
        .map(str::to_string)
        .collect()
}

/// The single `getifaddrs=...` result line (the only host-volatile probe), and
/// the remaining deterministic probes, split out for separate treatment.
fn split_getifaddrs(lines: &[String]) -> (Option<String>, Vec<String>) {
    let mut getifaddrs = None;
    let mut rest = Vec::new();
    for line in lines {
        if line.starts_with("getifaddrs=") {
            getifaddrs = Some(line.clone());
        } else {
            rest.push(line.clone());
        }
    }
    (getifaddrs, rest)
}

fn run_otp(otp_root: &Path, script: &Path) -> Run {
    let mut cmd = Command::new(otp_bin(otp_root, "escript"));
    cmd.arg(script);
    run_bounded(cmd, Duration::from_secs(30))
}

fn run_dream(otp_root: &Path, script: &Path) -> Run {
    let mut cmd = Command::new(dream_bin());
    cmd.arg("escript")
        .arg(script)
        .env("DREAM_OTP_ROOT", otp_root)
        .env("RUST_LOG", "off");
    run_bounded(cmd, Duration::from_secs(60))
}

// ---------------------------------------------------------------------------
// Probe battery
// ---------------------------------------------------------------------------

/// `port_close/1` link-exit + `inet:getifaddrs/0` structural probe.
const BATTERY: &str = r#"#!/usr/bin/env escript
%%! -noshell

main(_) ->
    Pr = fun(Tag, V) -> io:format("~s=~0tp~n", [Tag, V]) end,

    %% --- port_close/1 delivers {'EXIT', Port, normal} to a trapping owner ---
    process_flag(trap_exit, true),
    P1 = open_port({spawn_executable, "/bin/sleep"},
                   [{args, ["30"]}, hide, binary]),
    catch erlang:port_close(P1),
    %% The receive pattern pins From == P1 (a port), so a wrong-typed or
    %% missing From fails the match and times out -- the original bug.
    R1 = receive {'EXIT', P1, Reason} -> Reason after 3000 -> timeout end,
    Pr("pc_trap_reason", R1),
    Pr("pc_trap_from_is_port", is_port(P1)),

    %% --- port_close/1 to a non-trapping owner is silently absorbed ---
    process_flag(trap_exit, false),
    P2 = open_port({spawn_executable, "/bin/sleep"},
                   [{args, ["30"]}, hide, binary]),
    catch erlang:port_close(P2),
    R2 = receive Any -> {unexpected, Any} after 1000 -> no_message end,
    Pr("pc_notrap_msg", R2),
    Pr("pc_notrap_alive", is_process_alive(self())),

    %% --- inet:getifaddrs/0 full structural compare (same host) ---
    %% Both DREAM and OTP enumerate the same host, so the whole term --
    %% interface names, flags, and the actual addresses -- must be identical.
    Pr("getifaddrs", inet:getifaddrs()),
    %% A targeted structural assertion that does not depend on host addresses:
    %% the loopback interface is always present with the loopback flag.
    {ok, IfList} = inet:getifaddrs(),
    LoOpts = proplists:get_value("lo", IfList),
    LoFlags = proplists:get_value(flags, LoOpts),
    Pr("lo_present", is_list(LoOpts)),
    Pr("lo_is_loopback", lists:member(loopback, LoFlags)),

    halt(0).
"#;

/// `getifaddrs`-only probe, printed in the exact same `getifaddrs=~0tp` shape as
/// the battery's line. Run on OTP right after the DREAM leg to bracket the host
/// state that DREAM observed during its (load-stretched) window.
const GIFA_PROBE: &str = r#"#!/usr/bin/env escript
%%! -noshell

main(_) ->
    io:format("getifaddrs=~0tp~n", [inet:getifaddrs()]),
    halt(0).
"#;

/// Extract the single `getifaddrs=...` line from a probe's stdout.
fn getifaddrs_from(stdout: &str) -> Option<String> {
    stdout
        .lines()
        .find(|line| line.starts_with("getifaddrs="))
        .map(str::to_string)
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

/// Differential `port_close` link-exit + `getifaddrs` sweep: DREAM vs OTP.
#[test]
fn port_exit_and_getifaddrs_match_otp() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!(
            "skip: port_exit_and_getifaddrs_match_otp requires mise OTP 29.0.1 at \
             ~/.local/share/mise/installs/erlang/29.0.1"
        );
        return;
    };

    let script = write_escript("battery", BATTERY);

    // OTP reference.
    let otp_run = run_otp(&otp_root, &script);
    assert!(
        !otp_run.timed_out,
        "OTP escript timed out; stderr:\n{}",
        otp_run.stderr
    );
    assert_eq!(
        otp_run.code, 0,
        "OTP escript failed; stderr:\n{}\nstdout:\n{}",
        otp_run.stderr, otp_run.stdout
    );
    let otp_lines = probe_lines(&otp_run.stdout);
    assert!(
        !otp_lines.is_empty(),
        "OTP produced no probe lines; raw stdout:\n{}",
        otp_run.stdout
    );

    // DREAM.
    let dream_run = run_dream(&otp_root, &script);
    assert!(
        !dream_run.timed_out,
        "dreamvm escript timed out; stderr:\n{}",
        dream_run.stderr
    );
    assert_eq!(
        dream_run.code, 0,
        "dreamvm escript failed; stderr:\n{}\nstdout:\n{}",
        dream_run.stderr, dream_run.stdout
    );
    let dream_lines = probe_lines(&dream_run.stdout);

    // Bracket the DREAM window: capture the host's `getifaddrs` again on OTP,
    // right after the DREAM leg. DREAM read the host at some instant between
    // `otp_run` (before) and this capture (after), so DREAM's `getifaddrs` must
    // equal one of the two bracket states exactly. When the host held still
    // (before == after, the common case) this is the original exact full-term
    // equality; when the host mutated during the load-stretched window, it
    // accepts the equally-valid later snapshot -- without a retry or a widened
    // per-row assertion.
    let gifa_script = write_escript("gifa-after", GIFA_PROBE);
    let gifa_after_run = run_otp(&otp_root, &gifa_script);
    assert!(
        !gifa_after_run.timed_out,
        "OTP getifaddrs bracket probe timed out; stderr:\n{}",
        gifa_after_run.stderr
    );
    assert_eq!(
        gifa_after_run.code, 0,
        "OTP getifaddrs bracket probe failed; stderr:\n{}\nstdout:\n{}",
        gifa_after_run.stderr, gifa_after_run.stdout
    );

    let (otp_gifa_before, otp_rest) = split_getifaddrs(&otp_lines);
    let (dream_gifa, dream_rest) = split_getifaddrs(&dream_lines);
    let otp_gifa_after = getifaddrs_from(&gifa_after_run.stdout);

    // Every deterministic probe must match line-exact; a shorter DREAM side is
    // reported as a truncation (self-truncation signature under load) rather than
    // an unreadable bare list diff.
    assert_result_lines_match(
        &dream_rest,
        &otp_rest,
        &dream_run.stderr,
        "port_close / lo structural probes",
    );

    // The host-volatile `getifaddrs` line must equal the host state at some
    // instant inside the DREAM window, which OTP brackets.
    let otp_gifa_before = otp_gifa_before.expect("OTP battery emitted no getifaddrs line");
    let dream_gifa = dream_gifa.expect("DREAM battery emitted no getifaddrs line");
    let otp_gifa_after = otp_gifa_after.expect("OTP bracket probe emitted no getifaddrs line");
    assert!(
        dream_gifa == otp_gifa_before || dream_gifa == otp_gifa_after,
        "DREAM inet:getifaddrs/0 matched neither bracketing OTP host snapshot -- \
         a genuine shim divergence (the host-rotation window is already accounted \
         for by the before/after bracket; before {}= after).\n\
         --- OTP before ---\n{otp_gifa_before}\n\
         --- OTP after ---\n{otp_gifa_after}\n\
         --- DREAM ---\n{dream_gifa}",
        if otp_gifa_before == otp_gifa_after {
            "="
        } else {
            "!"
        }
    );
}
