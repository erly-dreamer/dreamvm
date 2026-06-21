//! Differential sweep of `erlang` PORT lifecycle BIFs on DREAM vs the pinned
//! OTP 29.0.1, driving a real external program (`/bin/cat`, `/bin/sh`) over a
//! port and asserting DREAM produces byte-identical escript stdout to OTP's own
//! `escript`.
//!
//! Three contracts pinned here, all reproduced on a fresh worktree binary:
//!
//! 1. **`port_close/1` is silent.** The `erlang:port_close/1` BIF
//!    (`erts_internal:port_close/1`) does NOT deliver `{Port, closed}` to the
//!    owner. OTP reaches `terminate_port` with the bang-op flag clear -- the
//!    `ERTS_PORT_SFLG_SEND_CLOSED`-guarded `deliver_result(..., am_closed)` is
//!    skipped (`erts_internal_port_close_1` calls `erts_port_exit(BIF_P, 0, ..)`
//!    in `erl_bif_port.c`). The `{Port, closed}` ack belongs solely to the
//!    bang-op `Port ! {Owner, close}` form. DREAM previously sent `{Port,
//!    closed}` from the BIF path too -- this test pins the silent close.
//!
//! 2. **`port_info(Port, registered_name)` returns a bare `[]`.** When a port
//!    has no registered name OTP returns the bare `NIL` (`[]`), NOT
//!    `{registered_name, []}` -- the same quirk as `process_info`. Only a
//!    registered port returns `{registered_name, Name}`. OTP:
//!    `erl_bif_info.c::erts_bld_port_info` `am_registered_name`.
//!
//! 3. **Port-death link-exit propagation.** `open_port/2` links the port to its
//!    opener (`erl_bif_port.c` lines 92-100). A trapping owner therefore
//!    receives `{'EXIT', Port, Reason}` when the port terminates. This is a
//!    regression guard: the close fix above touches the same port-exit area,
//!    and the link-exit signal must keep flowing (DREAM already matches OTP).
//!
//! Why differential, not golden: the message shapes + exit_status are the port
//! contract; we assert DREAM emits the *same* bytes as OTP-29 on the same
//! script, so the test tracks OTP if it shifts. Every spawned external program
//! is bounded by a hard wall timeout and the port is closed, so no external
//! procs leak.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// The `mise`-pinned OTP install root. `None` when not installed (CI without
/// `mise install` skips rather than fails).
fn mise_otp_root() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    let root = Path::new(&home).join(".local/share/mise/installs/erlang/29.0.1");
    root.is_dir().then_some(root)
}

fn dream_bin() -> PathBuf {
    let bin = PathBuf::from(env!("CARGO_BIN_EXE_dreamvm-cli"));
    assert!(bin.exists(), "CARGO_BIN_EXE_dreamvm-cli missing: {bin:?}");
    bin
}

struct Run {
    stdout: String,
    stderr: String,
    code: i32,
    timed_out: bool,
}

/// Run a command with a hard wall-clock bound, killing it (and its port-driven
/// children) on timeout so a wedged port never leaks an external process.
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

/// Write `body` as a `-noshell` escript, run it on OTP's `escript` and on
/// DREAM's `escript` subcommand, and assert byte-identical stdout + exit code.
fn assert_escript_matches(otp_root: &Path, label: &str, body: &str) {
    let script = std::env::temp_dir().join(format!(
        "dream_port_lifecycle_{label}_{}.escript",
        std::process::id()
    ));
    std::fs::write(&script, body).expect("write escript");

    let mut otp_cmd = Command::new(otp_root.join("bin").join("escript"));
    otp_cmd.arg(&script);
    let otp = run_bounded(otp_cmd, Duration::from_secs(20));

    let mut dream_cmd = Command::new(dream_bin());
    dream_cmd
        .arg("escript")
        .arg(&script)
        .env("DREAM_OTP_ROOT", otp_root)
        .env("RUST_LOG", "off");
    let dream = run_bounded(dream_cmd, Duration::from_secs(40));

    let _ = std::fs::remove_file(&script);

    assert!(!otp.timed_out, "[{label}] OTP escript timed out");
    assert!(
        !dream.timed_out,
        "[{label}] DREAM escript timed out; stderr:\n{}",
        dream.stderr
    );
    assert_eq!(
        otp.code, 0,
        "[{label}] OTP escript nonzero exit; stderr:\n{}",
        otp.stderr
    );
    assert_eq!(
        dream.code, 0,
        "[{label}] DREAM escript nonzero exit; stderr:\n{}",
        dream.stderr
    );
    assert_eq!(
        dream.stdout, otp.stdout,
        "[{label}] port-lifecycle stdout diverged from OTP.\n\
         --- OTP ---\n{}\n--- DREAM ---\n{}",
        otp.stdout, dream.stdout
    );
}

/// `port_close/1` must NOT deliver `{Port, closed}` to the owner: after reading
/// the echoed data and closing the port, the owner mailbox is empty.
#[test]
fn port_close_bif_is_silent_like_otp() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("skip: port_close_bif_is_silent_like_otp requires mise OTP 29.0.1");
        return;
    };
    assert_escript_matches(
        &otp_root,
        "close",
        "#!/usr/bin/env escript\n\
         %%! -noshell\n\
         main(_) ->\n\
         \x20\x20\x20\x20P = open_port({spawn_executable, \"/bin/cat\"}, [binary, exit_status, use_stdio]),\n\
         \x20\x20\x20\x20port_command(P, <<\"abc\">>),\n\
         \x20\x20\x20\x20D = receive {P, {data, Bin}} -> Bin after 2000 -> timeout end,\n\
         \x20\x20\x20\x20io:format(\"data=~p~n\", [D]),\n\
         \x20\x20\x20\x20port_close(P),\n\
         \x20\x20\x20\x20Rest = drain(P, []),\n\
         \x20\x20\x20\x20io:format(\"after_close=~p~n\", [Rest]),\n\
         \x20\x20\x20\x20halt(0).\n\
         drain(P, Acc) -> receive {P, X} -> drain(P, [X | Acc]) after 300 -> lists:reverse(Acc) end.\n",
    );
}

/// `port_info(Port, registered_name)` on an unnamed port returns the bare `[]`,
/// not `{registered_name, []}`.
#[test]
fn port_info_registered_name_is_bare_nil_like_otp() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("skip: port_info_registered_name_is_bare_nil_like_otp requires mise OTP 29.0.1");
        return;
    };
    assert_escript_matches(
        &otp_root,
        "regname",
        "#!/usr/bin/env escript\n\
         %%! -noshell\n\
         main(_) ->\n\
         \x20\x20\x20\x20P = open_port({spawn_executable, \"/bin/cat\"}, [binary, use_stdio]),\n\
         \x20\x20\x20\x20io:format(\"regname=~p~n\", [erlang:port_info(P, registered_name)]),\n\
         \x20\x20\x20\x20port_close(P),\n\
         \x20\x20\x20\x20halt(0).\n",
    );
}

/// A trapping owner receives `{'EXIT', Port, Reason}` when the port's external
/// program exits: the port<->owner link from `open_port/2` propagates the exit
/// signal. Regression guard against the silent-close fix.
#[test]
fn port_death_propagates_link_exit_like_otp() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("skip: port_death_propagates_link_exit_like_otp requires mise OTP 29.0.1");
        return;
    };
    assert_escript_matches(
        &otp_root,
        "linkexit",
        "#!/usr/bin/env escript\n\
         %%! -noshell\n\
         main(_) ->\n\
         \x20\x20\x20\x20process_flag(trap_exit, true),\n\
         \x20\x20\x20\x20P = open_port({spawn_executable, \"/bin/sh\"}, [exit_status, use_stdio, {args, [\"-c\", \"exit 3\"]}]),\n\
         \x20\x20\x20\x20Msgs = collect(P, [], 2),\n\
         \x20\x20\x20\x20io:format(\"msgs=~p~n\", [Msgs]),\n\
         \x20\x20\x20\x20halt(0).\n\
         collect(_P, Acc, 0) -> lists:reverse(Acc);\n\
         collect(P, Acc, N) ->\n\
         \x20\x20\x20\x20receive\n\
         \x20\x20\x20\x20\x20\x20\x20\x20{P, {exit_status, S}} -> collect(P, [{exit_status, S} | Acc], N - 1);\n\
         \x20\x20\x20\x20\x20\x20\x20\x20{'EXIT', P, R} -> collect(P, [{exit_signal, R} | Acc], N - 1)\n\
         \x20\x20\x20\x20after 1500 -> lists:reverse(Acc)\n\
         \x20\x20\x20\x20end.\n",
    );
}
