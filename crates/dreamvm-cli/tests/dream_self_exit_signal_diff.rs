//! Differential sweep of `exit(self(), Reason)` self-exit semantics on DREAM
//! vs the pinned OTP 29.0.1 + Elixir 1.20.0-rc.6.
//!
//! OTP applies a self-targeted exit signal SYNCHRONOUSLY inside the `exit/2`
//! BIF (`erl_proc_sig_send_exit` forces the process exiting for an `op == EXIT`
//! signal to self; the `exit2_suicide` path). The documented quirk
//! (`erlang:exit/2`):
//!
//! - `exit(self(), normal)` on a process NOT trapping exits -> the process
//!   exits with reason `normal` (it does NOT continue running).
//! - `exit(self(), normal)` while trapping exits -> the signal becomes an
//!   `{'EXIT', self(), normal}` message; the process survives.
//! - `exit(self(), kill)` -> the process dies `killed`, even while trapping
//!   (`kill` via `op == EXIT` bypasses `trap_exit`).
//! - `exit(self(), Other)` -> the process dies with reason `Other`.
//!
//! DREAM previously drained signals only at receive / yield / termination
//! boundaries, so straight-line code after `exit(self(), normal)` kept running
//! until the next boundary -- the self-exit was observably deferred (a monitor
//! would still see the eventual reason, but code between the `exit` call and
//! the next yield ran, diverging from C BEAM where it never runs). The fix
//! arms a one-shot in `do_exit_2` for the self target and drains the running
//! process's signal queue immediately after the instruction.
//!
//! This battery pins the synchronous-suicide timing (a `send` placed after the
//! `exit` call must NOT be observed) plus the full reason x trap_exit matrix,
//! via a monitor that captures each child's `:DOWN` reason. Reasons and
//! "did the post-exit code run" booleans are deterministic; pids are not, so
//! the battery never prints a raw pid.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

fn mise_otp_root() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    let root = Path::new(&home).join(".local/share/mise/installs/erlang/29.0.1");
    root.is_dir().then_some(root)
}

fn mise_elixir_root() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    let root = Path::new(&home).join(".local/share/mise/installs/elixir/1.20.0-rc.6-otp-29");
    root.join("lib")
        .join("elixir")
        .join("ebin")
        .is_dir()
        .then_some(root)
}

/// PATH pinned to the explicit OTP 29.0.1 + Elixir 1.20.0-rc.6 install bins.
///
/// The pinned `bin/elixir` resolves `erl` from PATH (ERL_EXEC="erl"), so the
/// oracle must front-load the pinned `erl`. Without this the oracle silently
/// inherits whatever `erl`/`elixir` the ambient mise context resolves -- and
/// `mise exec elixir` from outside the project tree falls back to a GLOBAL
/// default (Elixir 1.19.4 / OTP 28), the WRONG oracle. Pin explicitly so no
/// ambient-PATH drift can swap the reference version under us.
fn oracle_path(otp_root: &Path, elixir_root: &Path) -> std::ffi::OsString {
    let existing = std::env::var_os("PATH").unwrap_or_default();
    let mut parts = vec![otp_root.join("bin"), elixir_root.join("bin")];
    parts.extend(std::env::split_paths(&existing));
    std::env::join_paths(parts).expect("join pinned PATH")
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

const BATTERY: &str = r#"
defmodule P do
  def line(s), do: IO.puts(s)
end

Process.register(self(), :tc)

# 1. exit(self, normal), not trapping: dies normal, and the `send` placed
#    AFTER the exit call must NOT run (synchronous suicide).
{_p1, r1} = spawn_monitor(fn -> Process.exit(self(), :normal); send(:tc, :p1_ran) end)
reason1 = receive do {:DOWN, ^r1, _, _, rs} -> rs after 500 -> :timeout end
P.line("p1_down ||| " <> inspect(reason1))
p1_ran = receive do :p1_ran -> true after 50 -> false end
P.line("p1_post_exit_code_ran ||| " <> inspect(p1_ran))

# 2. exit(self, kill): dies killed.
{_p2, r2} = spawn_monitor(fn -> Process.exit(self(), :kill); send(:tc, :p2_ran) end)
reason2 = receive do {:DOWN, ^r2, _, _, rs} -> rs after 500 -> :timeout end
P.line("p2_down ||| " <> inspect(reason2))

# 3. exit(self, custom): dies with the custom reason.
{_p3, r3} = spawn_monitor(fn -> Process.exit(self(), :my_reason); send(:tc, :p3_ran) end)
reason3 = receive do {:DOWN, ^r3, _, _, rs} -> rs after 500 -> :timeout end
P.line("p3_down ||| " <> inspect(reason3))

# 4. exit(self, normal) while trapping: becomes a message, process survives.
{_p4, _r4} = spawn_monitor(fn ->
  Process.flag(:trap_exit, true)
  Process.exit(self(), :normal)
  got = receive do {:EXIT, _, rsn} -> rsn after 200 -> :no_message end
  send(:tc, {:p4_got, got})
end)
p4 = receive do {:p4_got, g} -> g after 500 -> :timeout end
P.line("p4_trapped_message ||| " <> inspect(p4))

# 5. exit(self, kill) while trapping: kill bypasses trap_exit, dies killed.
{_p5, r5} = spawn_monitor(fn ->
  Process.flag(:trap_exit, true)
  Process.exit(self(), :kill)
  send(:tc, :p5_survived)
end)
reason5 = receive do {:DOWN, ^r5, _, _, rs} -> rs after 500 -> :timeout end
P.line("p5_down ||| " <> inspect(reason5))

# 6. exit(OtherPid, normal) to a non-trapping OTHER process: ignored (survives).
#    Prove survival by CONFIRMING the process still answers after the ignored
#    exit signal, with a bounded wait -- not by sampling `alive?` at a fixed
#    offset after fixed sleeps. The old sample-after-sleep form raced the
#    scheduler under a saturated sweep (the driver read liveness before the
#    signal had propagated); waiting for `other` to reply to a follow-up message
#    converges instead of guessing an absolute timing window. If the normal exit
#    had (wrongly) killed `other`, no reply arrives and survived=false catches
#    the divergence. `after 3000` bounds a genuine hang.
other = spawn(fn -> receive do :go -> send(:tc, :other_survived) after 3000 -> :ok end end)
Process.exit(other, :normal)
send(other, :go)
survived = receive do :other_survived -> true after 3000 -> false end
P.line("other_survived_normal_exit ||| " <> inspect(survived))
"#;

#[test]
fn self_exit_signal_matches_otp() {
    let (Some(otp_root), Some(elixir_root)) = (mise_otp_root(), mise_elixir_root()) else {
        eprintln!(
            "skip: self_exit_signal_matches_otp requires mise OTP 29.0.1 + \
             Elixir 1.20.0-rc.6-otp-29"
        );
        return;
    };

    let script_path =
        std::env::temp_dir().join(format!("dream_self_exit_signal_{}.exs", std::process::id()));
    std::fs::write(&script_path, BATTERY).expect("write battery .exs");

    let mut sys = Command::new(elixir_root.join("bin").join("elixir"));
    sys.arg(&script_path)
        .env("PATH", oracle_path(&otp_root, &elixir_root))
        .env("ELIXIR_ERL_OPTIONS", "+fnu");
    let reference = run_bounded(sys, Duration::from_secs(20));
    assert!(!reference.timed_out, "system elixir timed out");
    assert_eq!(
        reference.code, 0,
        "system elixir stderr:\n{}",
        reference.stderr
    );

    let mut dream = Command::new(dream_bin());
    dream
        .arg("elixir")
        .arg(&script_path)
        .env("DREAM_OTP_ROOT", &otp_root)
        .env("DREAM_ELIXIR_ROOT", &elixir_root)
        .env("ELIXIR_ERL_OPTIONS", "+fnu")
        .env("RUST_LOG", "off");
    let actual = run_bounded(dream, Duration::from_secs(40));
    let _ = std::fs::remove_file(&script_path);

    assert!(
        !actual.timed_out,
        "dreamvm elixir timed out; stderr:\n{}",
        actual.stderr
    );
    assert_eq!(actual.code, 0, "dreamvm elixir stderr:\n{}", actual.stderr);

    assert_eq!(
        actual.stdout, reference.stdout,
        "DREAM self-exit signal semantics diverged from OTP.\n\
         --- OTP ---\n{}\n--- DREAM ---\n{}",
        reference.stdout, actual.stdout
    );
}
