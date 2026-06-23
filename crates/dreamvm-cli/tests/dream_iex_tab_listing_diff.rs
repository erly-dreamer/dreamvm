//! Differential regression for the interactive `iex` double-TAB completion
//! LISTING.
//!
//! Symptom (filed top-priority in `docs/process/backlog.md`): pressing TAB
//! twice on a non-empty prefix (`Enum.`) at the `iex` prompt should print the
//! paged multi-column completion listing -- e.g.
//! `all?/1  all?/2  ...` followed by a `rows 1 to 7 of 35` pager line. OTP
//! renders it; DREAM rendered NOTHING (only the prompt redraw), and a follow-up
//! keystroke could crash the `user_drv` gen_statem.
//!
//! Two independent root causes, both fixed:
//!
//! 1. **`prim_tty:tty_window_size/1` returned `{ok, {0, 0}}` on a PTY with no
//!    window size** (e.g. one created by `pty.fork()` without `TIOCSWINSZ`),
//!    where OTP's NIF returns `{error, enotsup}`. The OTP NIF seeds both
//!    dimensions at `-1`, adopts each only when the ioctl reports it strictly
//!    positive, and returns `enotsup` when neither is available -- which lets
//!    `prim_tty:window_size/1` fall back to its 80x24 defaults. With `{0, 0}`,
//!    the fallback is skipped and `edlin_expand:format_matches/2` is handed
//!    `Width = 0`, collapsing the column listing to an empty `"\n"`.
//!    (`crates/dreamvm-bif-erlang/src/prim_tty.rs::bif_prim_tty_tty_window_size`,
//!    mirroring `erts/.../prim_tty_nif.c::tty_window_size_nif`.)
//!
//! 2. **`unicode:characters_to_binary/1` returned an `{error, ..}` tuple on a
//!    wrong-TYPE list element** (a tuple / atom / float), where OTP raises
//!    `badarg`. `prim_tty.erl::characters_to_output/1` wraps the call in
//!    `try .. catch error:badarg`, relying on the RAISE to re-encode its
//!    `{ansi, _}` SGR markers; a returned error tuple slipped through and
//!    crashed `iolist_to_iovec` in the driver once the listing (with its
//!    coloured `rows N to M of K` status line) actually rendered.
//!    (`crates/dreamvm-bif-erlang/src/unicode.rs`, the chardata walk now
//!    distinguishes a type error -> `badarg` from a value error -> `{error}`.)
//!
//! This is a BYTE-LEVEL differential over a real PTY (created with no window
//! size, exactly the case that exposed the geometry bug): drive `iex` to a
//! prompt, type `Enum.`, send TAB TAB, and compare the exact bytes DREAM writes
//! against OTP's. Hard wall-clock caps wrap every `iex` spawn so a hung shell
//! cannot wedge the test (a missing timeout wedged an earlier lane).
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
    p.push(format!(
        "dream-iex-tab-{tag}-{}-{nanos}",
        std::process::id()
    ));
    std::fs::create_dir_all(&p).expect("create tempdir");
    p
}

/// A self-contained PTY driver: boot `iex` over a pty (no window size set --
/// `pty.fork()` leaves the winsize at 0x0), wait for the first prompt, type
/// `Enum.`, send TAB TAB, capture the bytes written after the input, and print
/// the hex of that segment prefixed with `HEX=`. Hard wall-clock caps
/// everywhere so the harness itself can never hang.
const PTY_DRIVER: &str = r#"
import os, sys, pty, select, time, signal, errno
CMD = sys.argv[1:]
HARD_CAP = 50.0
PROMPT_WAIT = 40.0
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
            try: ch = os.read(fd, 8192)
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
# Type the prefix, then settle. Drain (and discard) the echo so the captured
# segment is just the TAB-driven output.
os.write(fd, b"Enum.")
time.sleep(0.3)
buf += drain(1.0)
mark = len(buf)
# Two TABs: first completes/no-ops, second triggers the paged listing.
os.write(fd, b"\t")
time.sleep(0.25)
os.write(fd, b"\t")
buf += drain(8.0)
kill()
sys.stdout.write("HEX=" + buf[mark:].hex() + "\n")
"#;

/// Run the embedded PTY driver against an `iex` argv and return the hex of the
/// post-input byte segment. DREAM keys the iex tool off argv[0]'s basename, so
/// it is symlinked through a per-run dir named `iex`; OTP's iex is the launcher
/// directly.
fn capture_listing_hex(
    py: &Path,
    driver: &Path,
    bin: &Path,
    via_argv0: bool,
    dir: &Path,
) -> Option<String> {
    let target: PathBuf = if via_argv0 {
        let link = dir.join("iex");
        let _ = std::fs::remove_file(&link);
        #[cfg(unix)]
        std::os::unix::fs::symlink(bin, &link).expect("symlink iex");
        link
    } else {
        bin.to_path_buf()
    };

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

/// The completion-listing fix, end to end. After `Enum.` + TAB TAB, DREAM's
/// `iex` byte stream must match OTP's byte-for-byte -- which crucially means the
/// multi-column listing (`all?/1`, ...) and the `rows 1 to 7 of 35` pager line
/// actually appear. Pre-fix DREAM emitted only the prompt redraw (geometry bug),
/// and once that was fixed the coloured status line crashed the driver via the
/// `unicode:characters_to_binary` badarg-vs-error-tuple divergence.
#[test]
fn iex_double_tab_listing_bytes_match_otp() {
    let (Some(_otp_root), Some(otp_iex), Some(py)) = (mise_otp_root(), otp_iex(), python3()) else {
        eprintln!(
            "skip: iex_double_tab_listing_bytes_match_otp needs the mise-pinned OTP 29.0.1 + \
             Elixir + python3 (run `mise install`)"
        );
        return;
    };

    let dir = tempdir("list");
    let driver = dir.join("pty_driver.py");
    let mut f = std::fs::File::create(&driver).expect("write pty driver");
    f.write_all(PTY_DRIVER.as_bytes())
        .expect("write driver body");
    drop(f);

    let otp_hex = capture_listing_hex(&py, &driver, &otp_iex, false, &dir)
        .expect("OTP iex produced no HEX= line (oracle failed to reach a prompt)");
    let dream_hex = capture_listing_hex(&py, &driver, &dream_bin(), true, &dir)
        .expect("DREAM iex produced no HEX= line (failed to reach a prompt)");

    // Sanity: the OTP oracle really did render a listing (the first completion
    // and the `rows 1 to 7 of 35` pager line), so a plain equality check is
    // meaningful (not two identically-empty streams). `all?/1` -> 616c6c3f2f31;
    // `rows 1 to` -> 726f777320312074 6f.
    assert!(
        otp_hex.contains("616c6c3f2f31"),
        "OTP oracle did not render the completion listing (no `all?/1`); got:\n{otp_hex}"
    );
    assert!(
        otp_hex.contains(&hex::encode("rows 1 to 7 of 35")),
        "OTP oracle did not render the pager status line; got:\n{otp_hex}"
    );

    assert_eq!(
        dream_hex, otp_hex,
        "DREAM iex double-TAB listing bytes diverged from OTP.\n--- OTP   ---\n{otp_hex}\n--- DREAM ---\n{dream_hex}"
    );
}

/// Minimal local hex helpers (the crate has no `hex` dev-dependency).
mod hex {
    pub fn encode(s: &str) -> String {
        let mut out = String::with_capacity(s.len() * 2);
        for b in s.as_bytes() {
            out.push_str(&format!("{b:02x}"));
        }
        out
    }
}
