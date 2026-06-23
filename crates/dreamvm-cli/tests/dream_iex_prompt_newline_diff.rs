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
//! input against OTP's. A hard `timeout(1)` wraps every `iex` spawn so a hung
//! shell cannot wedge the test (a missing timeout wedged an earlier lane).
//!
//! The PTY plumbing lives in an embedded Python `pty` driver -- forking with a
//! controlling terminal needs `unsafe` in Rust, which this crate forbids
//! (ADR 0009); Python is pinned in `mise.toml` alongside the OTP reference.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;

fn mise_otp_root() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    let root = Path::new(&home).join(".local/share/mise/installs/erlang/29.0.1");
    root.is_dir().then_some(root)
}

/// The mise-pinned Elixir `iex` launcher (OTP reference). `None` when the
/// pinned Elixir is not installed -- the test then skips.
fn otp_iex() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    let p = Path::new(&home).join(".local/share/mise/installs/elixir/1.20.0-rc.6-otp-29/bin/iex");
    p.is_file().then_some(p)
}

/// PATH front-loaded with the pinned OTP 29.0.1 + Elixir 1.20.0-rc.6 bins.
///
/// The pinned `bin/iex` resolves `erl` from PATH (ERL_EXEC="erl"), so the
/// oracle must front-load the pinned `erl`. Without this it silently inherits
/// whatever `erl` the ambient mise context resolves -- and `mise exec elixir`
/// from outside the project tree falls back to a GLOBAL default (Elixir 1.19.4
/// / OTP 28), the WRONG oracle. Pin explicitly so no ambient-PATH drift can
/// swap the reference version under us.
fn pinned_path() -> std::ffi::OsString {
    let home = std::env::var_os("HOME").unwrap_or_default();
    let base = Path::new(&home).join(".local/share/mise/installs");
    let existing = std::env::var_os("PATH").unwrap_or_default();
    let mut parts = vec![
        base.join("erlang/29.0.1/bin"),
        base.join("elixir/1.20.0-rc.6-otp-29/bin"),
    ];
    parts.extend(std::env::split_paths(&existing));
    std::env::join_paths(parts).expect("join pinned PATH")
}

fn dream_bin() -> PathBuf {
    let bin = PathBuf::from(env!("CARGO_BIN_EXE_dreamvm-cli"));
    assert!(bin.exists(), "CARGO_BIN_EXE_dreamvm-cli missing: {bin:?}");
    bin
}

fn python3() -> Option<PathBuf> {
    // Honour an explicit override, else fall back to PATH lookup via `which`.
    if let Some(p) = std::env::var_os("PYTHON3") {
        let p = PathBuf::from(p);
        if p.is_file() {
            return Some(p);
        }
    }
    let out = Command::new("sh")
        .arg("-c")
        .arg("command -v python3")
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let path = String::from_utf8_lossy(&out.stdout).trim().to_string();
    (!path.is_empty()).then(|| PathBuf::from(path))
}

fn tempdir(tag: &str) -> PathBuf {
    let mut p = std::env::temp_dir();
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    p.push(format!("dream-iex-nl-{tag}-{}-{nanos}", std::process::id()));
    std::fs::create_dir_all(&p).expect("create tempdir");
    p
}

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
        sys.stderr.write("NO_PROMPT\n"); kill(); sys.exit(2)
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

    // `timeout 60` is belt-and-suspenders on top of the driver's own caps.
    let out = Command::new("timeout")
        .arg("60")
        .arg(py)
        .arg(driver)
        .arg(&target)
        .env("PATH", pinned_path())
        .env("RUST_LOG", "off")
        // K-A chunk 6: byte-exact iex PTY diff -- pin the dream VM to a single
        // scheduler so the N=cores default does not perturb redraw timing or
        // ordering (DREAM_SCHEDULERS outranks the debug test-pin; OTP ignores it).
        .env("DREAM_SCHEDULERS", "1")
        .output()
        .expect("spawn pty driver");
    let stdout = String::from_utf8_lossy(&out.stdout);
    stdout
        .lines()
        .find_map(|l| l.strip_prefix("HEX=").map(str::to_owned))
}

/// The staircase fix, end to end. DREAM's `iex` byte stream after `1+1\r` must
/// match OTP's `iex` byte-for-byte, which crucially means the result line ends
/// `\r\n` (`...0d0a`) and not a bare `\n` (`...0a`). Pre-fix the result line
/// carried a bare `\n` and the streams diverged at exactly that byte.
#[test]
fn iex_post_input_bytes_match_otp() {
    let (Some(_otp_root), Some(otp_iex), Some(py)) = (mise_otp_root(), otp_iex(), python3()) else {
        eprintln!(
            "skip: iex_post_input_bytes_match_otp needs the mise-pinned OTP 29.0.1 + Elixir \
             + python3 (run `mise install`)"
        );
        return;
    };

    let dir = tempdir("match");
    let driver = dir.join("pty_driver.py");
    let mut f = std::fs::File::create(&driver).expect("write pty driver");
    f.write_all(PTY_DRIVER.as_bytes())
        .expect("write driver body");
    drop(f);

    let otp_hex = capture_post_input_hex(&py, &driver, &otp_iex, false, &dir)
        .expect("OTP iex produced no HEX= line (oracle failed to reach a prompt)");
    let dream_hex = capture_post_input_hex(&py, &driver, &dream_bin(), true, &dir)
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
