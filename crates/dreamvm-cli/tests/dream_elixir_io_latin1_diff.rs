//! Differential pin: `io:put_chars/2`, `IO.puts`, `IO.write` to the standard
//! devices must apply the device's latin1 down-coding, byte-for-byte with OTP.
//!
//! ## The divergence this guards
//!
//! Under the `-noshell` boot DREAM's compat binaries run, `standard_io` and
//! `standard_error` are latin1 io_servers (`io:getopts(standard_io)` reports
//! `{encoding, latin1}` on both OTP and DREAM). OTP's `io:request/3` resolves a
//! `standard_io` device argument to `group_leader()` and a `standard_error` /
//! `user` argument via `whereis/1`, forwarding the write as a
//! `{put_chars, unicode, Binary}` io_request. The receiving io_server then
//! DOWN-CODES the unicode payload to the device encoding: a codepoint > 255 is
//! rendered `\x{HEX}` (uppercase hex, no padding), a codepoint 256..511 is
//! truncated to its low byte, and a UTF-8 binary is decoded a codepoint at a
//! time before down-coding (so `<<0xC3,0xBF>>` becomes the single byte
//! `<<0xFF>>`, not the two raw bytes).
//!
//! DREAM previously short-circuited `io:put_chars/2` (and `IO.puts`/`IO.write`,
//! which call it with `:standard_io`) straight to host stdout/stderr as raw
//! bytes, bypassing the io_server's down-coding entirely -- so a snowman
//! `<<0xE2,0x98,0x83>>` reached the terminal as raw UTF-8 where OTP emits
//! `\x{2603}`. The `io:put_chars/1` (implicit group-leader) and
//! `io:format(standard_io, "~ts", _)` paths already routed through the
//! io_server and matched; only the explicit-device `put_chars/2` short-circuit
//! diverged.
//!
//! `io:put_chars/3` does NOT exist in OTP stdlib (`:io.put_chars/3 is
//! undefined`); the corpus does not exercise it.
//!
//! ## Why `#[ignore]`
//!
//! Boots the full Elixir runtime on DREAM (~1.5s cold) plus the OTP reference.
//! Run with `cargo test -p dreamvm-cli --test dream_elixir_io_latin1_diff --
//! --ignored`.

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

/// Each statement writes a unicode payload to `standard_io`. The payloads are
/// binaries / UTF-8 strings -- the shape `IO.puts`, `IO.write`, and idiomatic
/// Elixir actually pass. A raw codepoint list > 255 is an OTP noshell-device
/// edge case the common path never hits and is intentionally excluded.
const CORPUS: &str = "\
:io.put_chars(:standard_io, \"io2: snow=\u{2603} euro=\u{20AC} grin=\u{1F600}\\n\")\n\
IO.puts(\"ioputs: snow=\u{2603} euro=\u{20AC}\")\n\
IO.write(\"iowrite: \u{2603}\\n\")\n\
:io.format(:standard_io, \"fmt: ~ts~n\", [\"snow \u{2603}\"])\n\
:io.put_chars(:standard_io, \"latin1 boundary: \u{00FF} accent\\n\")\n\
:io.put_chars(:standard_io, \"ascii only: hello world\\n\")\n";

#[test]
#[ignore = "boots the full Elixir runtime on DREAM (~1.5s); run with --ignored"]
fn elixir_io_latin1_downcoding_matches_otp() {
    let (Some(otp_root), Some(elixir_root)) = (mise_otp_root(), mise_elixir_root()) else {
        eprintln!(
            "skip: elixir_io_latin1_downcoding_matches_otp requires mise OTP 29.0.1 + \
             Elixir 1.20.0-rc.6-otp-29"
        );
        return;
    };

    let script_path =
        std::env::temp_dir().join(format!("dream_elixir_io_latin1_{}.exs", std::process::id()));
    std::fs::write(&script_path, CORPUS).expect("write corpus .exs");

    // Reference: pinned OTP + Elixir.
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

    // DREAM consuming the same pinned Elixir ebins.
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
        "dream elixir timed out; stderr:\n{}",
        actual.stderr
    );
    assert_eq!(actual.code, 0, "dream elixir stderr:\n{}", actual.stderr);

    assert_eq!(
        actual.stdout, reference.stdout,
        "DREAM io:put_chars latin1 down-coding diverged from OTP.\n\
         --- OTP ---\n{}\n--- DREAM ---\n{}",
        reference.stdout, actual.stdout
    );
}
