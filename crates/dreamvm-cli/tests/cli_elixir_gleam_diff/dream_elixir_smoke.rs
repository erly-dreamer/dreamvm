//! End-to-end smoke test for `dreamvm elixir` (CB-3).
//!
//! DREAM consumes Elixir's own `elixir.beam` and app ebins on DREAM's VM
//! (ADR 0012). The launcher assembles the same shape as the pinned
//! `bin/elixir` wrapper, then routes through `run_as_erl`.
//!
//! The old bounded cliff probe is retired: current debug and release
//! launchers complete a trivial `-e` evaluation. This test pins that user
//! visible contract by comparing stdout with the system Elixir on the same
//! pinned install.

#[allow(unused_imports)]
use crate::support;

use support::{elixir_root, otp_root};

use std::io::Write;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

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

fn run_bounded_with_stdin(mut cmd: Command, input: &[u8], wall: Duration) -> Run {
    let start = Instant::now();
    let mut child = cmd
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn bounded command");

    child
        .stdin
        .take()
        .expect("child stdin pipe")
        .write_all(input)
        .expect("write child stdin");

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

#[test]
fn dream_elixir_eval_matches_system() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let Some(elixir_root) = elixir_root() else {
        return;
    };

    let mut sys_cmd = Command::new(elixir_root.join("bin").join("elixir"));
    sys_cmd.args(["-e", "IO.puts(:ok)"]);
    let sys = run_bounded(sys_cmd, Duration::from_secs(10));
    assert!(
        !sys.timed_out,
        "system elixir timed out after {:?}",
        sys.elapsed
    );
    assert_eq!(sys.code, 0, "system elixir stderr:\n{}", sys.stderr);

    let mut dream_cmd = Command::new(support::dream_bin());
    dream_cmd
        .arg("elixir")
        .args(["-e", "IO.puts(:ok)"])
        .env("DREAMVM_OTP_ROOT", &otp_root)
        .env("DREAMVM_ELIXIR_ROOT", &elixir_root)
        .env("RUST_LOG", "off");
    let dream = run_bounded(dream_cmd, Duration::from_secs(20));

    assert!(
        !dream.timed_out,
        "dreamvm elixir timed out after {:?}; stderr:\n{}",
        dream.elapsed, dream.stderr
    );
    assert_eq!(dream.code, 0, "dreamvm elixir stderr:\n{}", dream.stderr);
    assert_eq!(
        dream.stdout, sys.stdout,
        "dreamvm elixir stdout must match system elixir on the same pinned install"
    );
}

#[test]
fn dream_elixir_reads_piped_standard_input_like_system() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let Some(elixir_root) = elixir_root() else {
        return;
    };

    let expression = r#"IO.write(inspect({IO.read(:stdio, 5), IO.gets(""), IO.gets("")}))"#;
    let input = b"hello from a pipe\n";

    let mut sys_cmd = Command::new(elixir_root.join("bin").join("elixir"));
    sys_cmd.args(["-e", expression]);
    let sys = run_bounded_with_stdin(sys_cmd, input, Duration::from_secs(10));
    assert!(!sys.timed_out, "system elixir timed out");
    assert_eq!(sys.code, 0, "system elixir stderr:\n{}", sys.stderr);

    let mut dream_cmd = Command::new(support::dream_bin());
    dream_cmd
        .arg("elixir")
        .args(["-e", expression])
        .env("DREAMVM_OTP_ROOT", &otp_root)
        .env("DREAMVM_ELIXIR_ROOT", &elixir_root)
        .env("RUST_LOG", "off");
    let dream = run_bounded_with_stdin(dream_cmd, input, Duration::from_secs(20));

    assert!(
        !dream.timed_out,
        "dreamvm elixir timed out after {:?}; stderr:\n{}",
        dream.elapsed, dream.stderr
    );
    assert_eq!(dream.code, 0, "dreamvm elixir stderr:\n{}", dream.stderr);
    assert_eq!(
        dream.stdout, sys.stdout,
        "piped standard input must match the pinned Elixir runtime"
    );
}

#[test]
fn dream_erl_reads_a_piped_term_like_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };

    let expression = r#"io:format("~tp", [io:read("")]), halt()."#;
    let input = b"{answer, 42}.\n";

    let mut otp_cmd = Command::new(otp_root.join("bin").join("erl"));
    otp_cmd.args(["-noshell", "-eval", expression]);
    let otp = run_bounded_with_stdin(otp_cmd, input, Duration::from_secs(10));
    assert!(!otp.timed_out, "OTP erl timed out");
    assert_eq!(otp.code, 0, "OTP erl stderr:\n{}", otp.stderr);

    let mut dream_cmd = Command::new(support::dream_bin());
    dream_cmd
        .arg("erl")
        .args(["-noshell", "-eval", expression])
        .env("DREAMVM_OTP_ROOT", &otp_root)
        .env("RUST_LOG", "off");
    let dream = run_bounded_with_stdin(dream_cmd, input, Duration::from_secs(20));

    assert!(
        !dream.timed_out,
        "dreamvm erl timed out after {:?}; stderr:\n{}",
        dream.elapsed, dream.stderr
    );
    assert_eq!(dream.code, 0, "dreamvm erl stderr:\n{}", dream.stderr);
    assert_eq!(
        dream.stdout, otp.stdout,
        "piped io:read/1 must match the pinned OTP runtime"
    );
}

#[test]
fn an_on_disk_elixir_root_still_has_the_dreamvm_elixir_modules() {
    let (Some(otp_root), Some(elixir_root)) = (otp_root(), elixir_root()) else {
        return;
    };
    let mut dream = Command::new(support::dream_bin());
    dream
        .args(["elixir", "-e"])
        .arg(
            "mods = [DreamVM, DreamVM.Native, DreamVM.Sim, DreamVM.Debug, DreamVM.Grain]; \
             IO.inspect({Enum.map(mods, &:code.is_loaded/1), \
             Enum.map(mods ++ [:dreamvm_grain], &Code.ensure_loaded?/1)})",
        )
        .env("DREAMVM_OTP_ROOT", &otp_root)
        .env("DREAMVM_ELIXIR_ROOT", &elixir_root)
        .env("RUST_LOG", "off")
        .stdin(Stdio::null());
    let out = support::output_bounded(&mut dream, Duration::from_secs(40));
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "{[false, false, false, false, false], [true, true, true, true, true, true]}\n",
        "stderr:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
}
