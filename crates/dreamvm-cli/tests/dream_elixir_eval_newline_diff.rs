//! Differential test for `dreamvm elixir -e <code>` when the `-e` value carries
//! an embedded newline (D1).
//!
//! `elixir -e $'IO.puts(:a)\nIO.puts(:b)'` is a single argv token whose value
//! spans two source lines. OTP keeps that token in its argv vector verbatim;
//! DREAM's launcher used to round-trip the forward-compat flags through
//! `vm.args` text, where the embedded newline split the value across two lines
//! and the re-parse raised `MalformedFlag` -- aborting the boot. This pins the
//! user-visible contract: DREAM must evaluate both expressions and match the
//! system Elixir's stdout byte-for-byte.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// The `mise`-pinned OTP install root. `None` when not installed.
fn mise_otp_root() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    let root = Path::new(&home).join(".local/share/mise/installs/erlang/29.0.1");
    root.is_dir().then_some(root)
}

/// The `mise`-pinned Elixir install root.
fn mise_elixir_root() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    let root = Path::new(&home).join(".local/share/mise/installs/elixir/1.20.0-rc.6-otp-29");
    root.join("lib")
        .join("elixir")
        .join("ebin")
        .is_dir()
        .then_some(root)
}

/// The DREAM binary under test.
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

/// A `-e` value with a literal newline: two `IO.puts` on two source lines.
const EVAL_WITH_NEWLINE: &str = "IO.puts(:a)\nIO.puts(:b)";

#[test]
fn dream_elixir_eval_embedded_newline_matches_system() {
    let (Some(otp_root), Some(elixir_root)) = (mise_otp_root(), mise_elixir_root()) else {
        eprintln!(
            "skip: dream_elixir_eval_embedded_newline_matches_system requires mise OTP 29.0.1 + \
             Elixir 1.20.0-rc.6-otp-29"
        );
        return;
    };

    let mut sys_cmd = Command::new(elixir_root.join("bin").join("elixir"));
    sys_cmd.args(["-e", EVAL_WITH_NEWLINE]);
    let sys = run_bounded(sys_cmd, Duration::from_secs(10));
    assert!(
        !sys.timed_out,
        "system elixir timed out after {:?}",
        sys.elapsed
    );
    assert_eq!(sys.code, 0, "system elixir stderr:\n{}", sys.stderr);
    assert_eq!(
        sys.stdout, "a\nb\n",
        "system elixir baseline must print both lines"
    );

    let mut dream_cmd = Command::new(dream_bin());
    dream_cmd
        .arg("elixir")
        .args(["-e", EVAL_WITH_NEWLINE])
        .env("DREAM_OTP_ROOT", &otp_root)
        .env("DREAM_ELIXIR_ROOT", &elixir_root)
        .env("RUST_LOG", "off");
    let dream = run_bounded(dream_cmd, Duration::from_secs(20));

    assert!(
        !dream.timed_out,
        "dreamvm elixir timed out after {:?}; stderr:\n{}",
        dream.elapsed, dream.stderr
    );
    assert_eq!(
        dream.code, 0,
        "dreamvm elixir must exit 0 on a `-e` value with an embedded newline; stderr:\n{}",
        dream.stderr
    );
    assert_eq!(
        dream.stdout, sys.stdout,
        "dreamvm elixir stdout must match system elixir for a `-e` value with an embedded newline"
    );
}
