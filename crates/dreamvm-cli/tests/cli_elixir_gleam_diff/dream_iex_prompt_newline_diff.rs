//! Differential regression for the interactive `iex` prompt-newline STAIRCASE.
//!
//! Symptom: in a real terminal, every fresh `iex>` prompt drifted one column
//! to the right of the previous one. The newline that terminates an evaluated
//! result (and so immediately precedes the next prompt) was emitted as a bare
//! `\n` on DREAM where OTP emits a cooked `\r\n`. In raw mode the terminal's
//! `OPOST`/`ONLCR` is cleared, so a bare `\n` moves the cursor down without
//! returning it to column 0 -- the staircase.
//!
//! Root cause: OTP routes the shell's result output through
//! `user_drv` -> `prim_tty`, whose `insert_buf` translates `\n` -> `\r\n`
//! (`lib/kernel/src/prim_tty.erl`, the `NLCR =:= $\n` clause). DREAM's
//! `io:put_chars` fast path writes the rendered result directly to host stdout,
//! bypassing that device, so it emitted the raw `\n`. The fix re-applies the
//! ONLCR cook (`\n` -> `\r\n`) on the direct-to-stdout path while the output
//! tty is in raw mode (`prim_tty::cook_stdout_nl`, gated on the raw-mode flag
//! set by `tty_init/2`).
//!
//! This is a BYTE-LEVEL differential over a real PTY: it drives `iex` to a
//! prompt, sends `1+1\r`, and compares the exact bytes DREAM writes after the
//! input against OTP's. Every `iex` spawn runs in its own process group under a
//! hard wall budget, so a hung shell cannot wedge the test or outlive it.
//!
//! The PTY plumbing lives in an embedded Python `pty` driver. Forking with a
//! controlling terminal needs `unsafe` in Rust, which this crate forbids
//! (ADR 0009), so the test uses the Python 3 selected by `PYTHON3` or `PATH`.

use std::ffi::OsStr;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

#[allow(unused_imports)]
use crate::support;

use support::{dream_bin, elixir_root, otp_root, python3, tempdir, tool_bin, toolchains_path};

/// A self-contained PTY driver: boot `iex` over a pty, wait for the first
/// prompt, send `1+1\r`, capture the bytes written after the input, and print
/// the hex of that segment on its own line prefixed with `HEX=`. Hard
/// wall-clock caps everywhere so the harness itself can never hang.
const PTY_DRIVER: &str = r#"
import os, sys, pty, select, time, signal, errno
CMD = sys.argv[1:]
HARD_CAP = 45.0
PROMPT_WAIT = 40.0
POST_WAIT = 6.0
start = time.time()
pid, fd = pty.fork()
if pid == 0:
    env = dict(os.environ); env["TERM"] = "xterm-256color"
    os.execvpe(CMD[0], CMD, env); os._exit(127)
buf = b""
def drain(t):
    got = b""; dl = time.time() + t
    while time.time() < dl:
        if time.time() - start > HARD_CAP: break
        r,_,_ = select.select([fd], [], [], 0.2)
        if fd in r:
            try: ch = os.read(fd, 4096)
            except OSError as e:
                if e.errno == errno.EIO: break
                raise
            if not ch: break
            got += ch
    return got
def kill():
    try: os.kill(pid, signal.SIGKILL); os.waitpid(pid, 0)
    except OSError: pass
dl = start + PROMPT_WAIT
while b"iex(1)>" not in buf:
    if time.time() > dl or time.time() - start > HARD_CAP:
        sys.stderr.write("NO_PROMPT boot_tail=" + repr(buf[-16384:]) + "\n"); kill(); sys.exit(2)
    buf += drain(1.0)
boot = len(buf)
os.write(fd, b"1+1\r")
time.sleep(0.3)
buf += drain(POST_WAIT)
kill()
sys.stdout.write("HEX=" + buf[boot:].hex() + "\n")
"#;

/// Run the embedded PTY driver against an `iex` argv and return the hex of the
/// post-input byte segment. `argv0_iex` controls whether the launched binary
/// sees `iex` as its argv[0] basename (DREAM dispatches the iex tool by
/// basename, so it is symlinked through a per-run dir named `iex`).
fn capture_post_input_hex(
    py: &Path,
    driver: &Path,
    bin: &Path,
    via_argv0: bool,
    dir: &Path,
    reference_path: &OsStr,
) -> Option<String> {
    // DREAM keys the iex tool off argv[0]'s basename; OTP's iex is the launcher
    // directly. For DREAM, symlink the binary to `<dir>/iex` so the basename is
    // `iex`; for OTP, invoke it directly.
    let target: PathBuf = if via_argv0 {
        let link = dir.join("iex");
        let _ = std::fs::remove_file(&link);
        #[cfg(unix)]
        std::os::unix::fs::symlink(bin, &link).expect("symlink iex");
        link
    } else {
        bin.to_path_buf()
    };

    // The 60 s wall is belt-and-suspenders on top of the driver's own caps.
    let out = support::output_bounded(
        Command::new(py)
            .arg(driver)
            .arg(&target)
            .env("PATH", reference_path)
            .env("RUST_LOG", "off")
            // Keep redraw timing and output ordering deterministic. OTP ignores
            // DREAMVM_SCHEDULERS.
            .env("DREAMVM_SCHEDULERS", "1"),
        Duration::from_secs(60),
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    let captured = stdout
        .lines()
        .find_map(|l| l.strip_prefix("HEX=").map(str::to_owned));
    if captured.is_none() {
        eprintln!(
            "PTY capture failed for {}: status={}\nstdout={}\nstderr={}",
            target.display(),
            out.status,
            stdout,
            String::from_utf8_lossy(&out.stderr),
        );
    }
    captured
}

/// The staircase fix, end to end. DREAM's `iex` byte stream after `1+1\r` must
/// match OTP's `iex` byte-for-byte, which crucially means the result line ends
/// `\r\n` (`...0d0a`) and not a bare `\n` (`...0a`). Pre-fix the result line
/// carried a bare `\n` and the streams diverged at exactly that byte.
#[test]
fn iex_post_input_bytes_match_otp() {
    let (Some(otp_root), Some(elixir_root), Some(py)) = (otp_root(), elixir_root(), python3())
    else {
        return;
    };
    let otp_iex = tool_bin(&elixir_root, "iex");
    let reference_path = toolchains_path(&[&otp_root, &elixir_root]);

    let dir = tempdir("match");
    let driver = dir.join("pty_driver.py");
    let mut f = std::fs::File::create(&driver).expect("write pty driver");
    f.write_all(PTY_DRIVER.as_bytes())
        .expect("write driver body");
    drop(f);

    let otp_hex = capture_post_input_hex(&py, &driver, &otp_iex, false, &dir, &reference_path)
        .expect("OTP iex produced no HEX= line (oracle failed to reach a prompt)");
    let dream_hex = capture_post_input_hex(&py, &driver, &dream_bin(), true, &dir, &reference_path)
        .expect("DREAM iex produced no HEX= line (failed to reach a prompt)");

    // Sanity: the OTP oracle really did cook the result line to CRLF, so a plain
    // equality check below is meaningful (not two identically-broken streams).
    assert!(
        otp_hex.contains("0d0a6965782832293e20"),
        "OTP oracle did not show a CRLF before the iex(2)> prompt; got:\n{otp_hex}"
    );

    assert_eq!(
        dream_hex, otp_hex,
        "DREAM iex post-input bytes diverged from OTP.\n--- OTP   ---\n{otp_hex}\n--- DREAM ---\n{dream_hex}"
    );
}
