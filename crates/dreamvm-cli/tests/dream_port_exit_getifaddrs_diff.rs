//! Differential sweep for two close-and-enumerate surfaces vs OTP 29.0.1.
//!
//! Both probes boot DREAM's full OTP runtime via `dream escript` and the pinned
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
//! `getifaddrs(3)` walk. Because both DREAM and OTP enumerate the SAME host in
//! the same test, the full `{ok, [{Ifname, Ifopts}]}` term is compared
//! line-exact (interface names, flags, and the host's actual addresses).
//!
//! ## Why `#[ignore]`
//!
//! Each run boots DREAM's full OTP runtime and the pinned OTP oracle -- too slow
//! for the default inner loop. Run explicitly with:
//!
//! ```text
//! cargo test -p dreamvm-cli --test dream_port_exit_getifaddrs_diff -- --ignored
//! ```

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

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

fn write_escript(tag: &str, body: &str) -> PathBuf {
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let path = std::env::temp_dir().join(format!(
        "dream-port-getifaddrs-{tag}-{}-{stamp}.escript",
        std::process::id()
    ));
    std::fs::write(&path, body).expect("write escript");
    path
}

/// Keep only deterministic `tag=value` lines (lines containing `=`).
fn probe_lines(stdout: &str) -> String {
    let mut out = String::new();
    for line in stdout.lines() {
        if line.contains('=') {
            out.push_str(line);
            out.push('\n');
        }
    }
    out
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

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

/// Differential `port_close` link-exit + `getifaddrs` sweep: DREAM vs OTP.
#[test]
#[ignore = "boots the full OTP runtime on DREAM; run with --ignored"]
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
    let _ = std::fs::remove_file(&script);
    assert!(
        !dream_run.timed_out,
        "dream escript timed out; stderr:\n{}",
        dream_run.stderr
    );
    assert_eq!(
        dream_run.code, 0,
        "dream escript failed; stderr:\n{}\nstdout:\n{}",
        dream_run.stderr, dream_run.stdout
    );
    let dream_lines = probe_lines(&dream_run.stdout);

    assert_eq!(
        dream_lines, otp_lines,
        "DREAM port_close / getifaddrs output diverged from OTP 29.0.1.\n\
         --- OTP ---\n{otp_lines}\n--- DREAM ---\n{dream_lines}"
    );
}
