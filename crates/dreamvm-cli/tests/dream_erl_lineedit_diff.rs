//! Byte-level differential for OTP's `edlin` line-editor keys, DREAM vs C BEAM.
//!
//! DREAM runs OTP's REAL `user_drv`/`group`/`edlin`/`shell` modules unchanged
//! atop DREAM's native `prim_tty` NIF surface (`dreamvm-bif-erlang/src/
//! prim_tty.rs`: terminfo `tigetstr`/`tputs`, `wcwidth`/`wcswidth`, the termios
//! mask). The interactive REPL works, but the *editing keys themselves* -- the
//! cursor/history/delete chords every shell user touches -- were unproven by a
//! differential: nothing asserted that DREAM's redraw escape stream matches C
//! BEAM's byte-for-byte. The redraw is entirely terminfo-driven, so any drift in
//! DREAM's `tigetstr`/`tputs` expansion or `wcwidth` column math would surface
//! here as a different cursor-positioning escape sequence.
//!
//! This drives two daily-driver chords over a real PTY against BOTH DREAM's
//! `erl` and the mise-pinned OTP `erl` (29.0.1), captures the master-side bytes,
//! and asserts they are IDENTICAL:
//!
//!   (a) HISTORY RECALL -- enter `atom_a.`, `atom_b.`, then Ctrl-P (`\x10`)
//!       twice. Proves the up-history redraw: backspace-over-current
//!       (`\x08...`), clear-to-end (`\x1b[J`), prompt re-emit (`N> `), and the
//!       recalled line text all match.
//!   (b) CURSOR + DELETE -- type `abcde`, Ctrl-A (`\x01`, home), Ctrl-D
//!       (`\x04`, delete-forward). Proves home moves the cursor with the same
//!       backspace run OTP emits, and delete-forward redraws the tail + trailing
//!       space + cursor-restore identically.
//!
//! The shell BANNER differs by design (DREAM prints `DREAM 0.6.0-dev ...`, OTP prints
//! `Erlang/OTP 29 ...`), so the driver drains and DISCARDS everything up to and
//! including the first `1> ` prompt, then compares ONLY the per-keystroke edit
//! responses. After the prompt both VMs run identical OTP `edlin` bytecode over
//! identical `prim_tty` terminfo, so the edit stream is byte-exact -- no escape
//! normalization is needed or wanted (normalizing would hide exactly the drift
//! this test exists to catch).
//!
//! Mechanics mirror `dream_iex_ctrlc_break_diff.rs`: an embedded Python `pty`
//! driver (forking with a controlling terminal needs `unsafe` in Rust, which
//! this crate forbids per ADR 0009; Python is mise-pinned alongside OTP), a
//! `+S 1` single-scheduler pin plus `DREAM_SCHEDULERS=1` so redraw timing is
//! deterministic, keystrokes paced one at a time so each redraw flushes before
//! the next key, and hard wall-clock caps so a wedged shell cannot hang the test.
//! Skips when `/dev/ptmx`, python3, or the pinned OTP is unavailable.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;

fn mise_otp_root() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    let root = Path::new(&home).join(".local/share/mise/installs/erlang/29.0.1");
    root.is_dir().then_some(root)
}

/// The mise-pinned OTP `erl` (the C BEAM reference). `None` when not installed.
fn otp_erl() -> Option<PathBuf> {
    let p = mise_otp_root()?.join("bin/erl");
    p.is_file().then_some(p)
}

/// PATH front-loaded with the pinned OTP 29.0.1 bins so the reference `erl`
/// resolves its own `erlexec`/runtime and no ambient mise context can swap the
/// oracle version under us (see the sibling ctrlc diff for the full rationale).
fn pinned_path() -> std::ffi::OsString {
    let home = std::env::var_os("HOME").unwrap_or_default();
    let base = Path::new(&home).join(".local/share/mise/installs");
    let existing = std::env::var_os("PATH").unwrap_or_default();
    let mut parts = vec![base.join("erlang/29.0.1/bin")];
    parts.extend(std::env::split_paths(&existing));
    std::env::join_paths(parts).expect("join pinned PATH")
}

fn dream_bin() -> PathBuf {
    let bin = PathBuf::from(env!("CARGO_BIN_EXE_dreamvm"));
    assert!(bin.exists(), "CARGO_BIN_EXE_dreamvm missing: {bin:?}");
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

/// A controlling terminal is required: skip cleanly where the sandbox has no
/// `/dev/ptmx` (then the PTY driver could only `pty.fork()` and fail, which is
/// not proof of anything).
fn have_ptmx() -> bool {
    Path::new("/dev/ptmx").exists()
}

fn tempdir(tag: &str) -> PathBuf {
    let mut p = std::env::temp_dir();
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    p.push(format!(
        "dream-erl-lineedit-{tag}-{}-{nanos}",
        std::process::id()
    ));
    std::fs::create_dir_all(&p).expect("create tempdir");
    p
}

/// Self-contained PTY driver. Boots the target `erl` over a pty, waits for the
/// first `1> ` prompt and DISCARDS the banner, then replays the keystroke
/// sequence for `SCENARIO` (env), pacing one key at a time so each redraw
/// flushes. Emits the concatenated master-side edit bytes as:
///   `EDIT_HEX=<hex>`
/// Cleanup keystrokes (clear line + `halt().`) are sent AFTER capture so they
/// never enter the compared buffer. Hard wall-clock caps everywhere.
const PTY_DRIVER: &str = r#"
import os, sys, pty, select, time, signal, errno
CMD = sys.argv[1:]
HARD_CAP = 50.0
PROMPT_WAIT = 40.0
SCEN = os.environ["SCENARIO"]
start = time.time()
pid, fd = pty.fork()
if pid == 0:
    env = dict(os.environ); env["TERM"] = "xterm-256color"
    os.execvpe(CMD[0], CMD, env); os._exit(127)
def drain(t):
    got = b""; dl = time.time() + t
    while time.time() < dl:
        if time.time() - start > HARD_CAP: break
        r,_,_ = select.select([fd], [], [], 0.1)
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
buf = b""
dl = start + PROMPT_WAIT
while b"1>" not in buf:
    if time.time() > dl or time.time() - start > HARD_CAP:
        sys.stderr.write("NO_PROMPT got=%r\n" % buf); kill(); sys.exit(2)
    buf += drain(1.0)
if SCEN == "history":
    seq = [b"atom_a.", b"\r", b"atom_b.", b"\r", b"\x10", b"\x10"]
    cleanup = b"\x01\x0b"   # Ctrl-A (home) then Ctrl-K (kill to EOL)
elif SCEN == "cursordel":
    seq = [b"a", b"b", b"c", b"d", b"e", b"\x01", b"\x04"]
    cleanup = b"\x05\x0b"   # Ctrl-E (end) then Ctrl-K (kill to EOL)
elif SCEN == "widechar":
    # Exercise both non-ASCII column widths in one line, then Ctrl-A (home) and
    # Ctrl-E (end) so the cursor-move redraw depends on the total column count:
    #   - U+4E2D CJK (UTF-8 e4 b8 ad) is TWO columns (wide)
    #   - U+0301 combining acute (UTF-8 cc 81) is ZERO columns: it stacks on the
    #     preceding 'e'
    # The old coarse table got the combining mark wrong (counted it as 1), so
    # this redraw discriminates the libc `wcwidth(3)` fix end-to-end.
    seq = [b"a", b"\xe4\xb8\xad", b"e", b"\xcc\x81", b"b", b"\x01", b"\x05"]
    cleanup = b"\x05\x0b"   # Ctrl-E (end) then Ctrl-K (kill to EOL)
else:
    sys.stderr.write("BAD_SCENARIO\n"); kill(); sys.exit(3)
out = b""
for k in seq:
    os.write(fd, k); time.sleep(0.06); out += drain(0.8)
try:
    os.write(fd, cleanup); drain(0.3); os.write(fd, b"halt().\r"); drain(0.8)
except OSError:
    pass
kill()
sys.stdout.write("EDIT_HEX=" + out.hex() + "\n")
"#;

/// Run the PTY driver against an `erl` target for `scenario` and return the
/// captured edit bytes (hex). DREAM keys its `erl` shim off argv[0]'s basename,
/// so it is reached through a per-run symlink named `erl`; OTP's `erl` is the
/// launcher directly.
fn capture_edits(
    py: &Path,
    driver: &Path,
    bin: &Path,
    via_argv0: bool,
    scenario: &str,
    dir: &Path,
) -> Option<String> {
    let target: PathBuf = if via_argv0 {
        let link = dir.join("erl");
        let _ = std::fs::remove_file(&link);
        #[cfg(unix)]
        std::os::unix::fs::symlink(bin, &link).expect("symlink erl");
        link
    } else {
        bin.to_path_buf()
    };

    let out = Command::new("timeout")
        .arg("70")
        .arg(py)
        .arg(driver)
        .arg(&target)
        // `+S 1`: single scheduler so redraw emission is timing-deterministic.
        // OTP honours `+S`; DREAM honours `DREAM_SCHEDULERS` (set below), which
        // outranks the flag -- pin both so neither VM's N=cores default can
        // perturb the byte stream.
        .arg("+S")
        .arg("1")
        .env("PATH", pinned_path())
        .env("RUST_LOG", "off")
        .env("DREAM_SCHEDULERS", "1")
        // Pin a generated UTF-8 locale for BOTH VMs so `setlocale(LC_CTYPE,"")`
        // resolves identically (the inherited LANG may name an ungenerated
        // locale that silently falls back to "C"). With UTF-8 active, libc
        // `wcwidth` reports wide chars as 2 columns -- the path the widechar
        // scenario exercises. ASCII scenarios are locale-invariant.
        .env("LC_ALL", "C.utf8")
        .env("SCENARIO", scenario)
        .output()
        .expect("spawn pty driver");
    let stdout = String::from_utf8_lossy(&out.stdout);
    stdout
        .lines()
        .find_map(|l| l.strip_prefix("EDIT_HEX=").map(str::to_owned))
}

/// Drive one chord against DREAM and OTP `erl` over a pty and assert the
/// per-keystroke edit byte streams are identical.
fn assert_edits_match(scenario: &str, tag: &str) {
    let (Some(_otp_root), Some(otp_erl), Some(py)) = (mise_otp_root(), otp_erl(), python3()) else {
        eprintln!(
            "skip: erl line-edit diff [{scenario}] needs the mise-pinned OTP 29.0.1 + python3 \
             (run `mise install`)"
        );
        return;
    };
    if !have_ptmx() {
        eprintln!("skip: erl line-edit diff [{scenario}] needs /dev/ptmx (no PTY in this sandbox)");
        return;
    }

    let dir = tempdir(tag);
    let driver = dir.join("pty_driver.py");
    let mut f = std::fs::File::create(&driver).expect("write pty driver");
    f.write_all(PTY_DRIVER.as_bytes())
        .expect("write driver body");
    drop(f);

    // OTP oracle first: a missing EDIT_HEX means the reference never reached a
    // prompt, so there is nothing to diff -- fail loud rather than vacuously pass.
    let otp = capture_edits(&py, &driver, &otp_erl, false, scenario, &dir)
        .expect("OTP erl produced no EDIT_HEX line (oracle failed to reach a prompt over the pty)");
    assert!(
        !otp.is_empty(),
        "OTP erl edit stream [{scenario}] was empty -- oracle captured no redraw bytes"
    );

    let dream = capture_edits(&py, &driver, &dream_bin(), true, scenario, &dir)
        .expect("DREAM erl produced no EDIT_HEX line (failed to reach a prompt over the pty)");

    assert_eq!(
        dream,
        otp,
        "DREAM erl edlin [{scenario}] diverged from C BEAM byte-for-byte.\n\
         --- OTP   hex ---\n{otp}\n--- DREAM hex ---\n{dream}\n\
         --- OTP   bytes ---\n{:?}\n--- DREAM bytes ---\n{:?}\n\
         (redraw is terminfo-driven -- suspect prim_tty.rs tigetstr/tputs \
         expansion or wcwidth column math)",
        DebugHex(&otp),
        DebugHex(&dream),
    );
}

/// HISTORY RECALL: Ctrl-P twice walks back through `atom_b.` then `atom_a.`.
/// Asserts DREAM's up-history redraw (backspace run, `\x1b[J` clear-to-end,
/// prompt re-emit, recalled text) is byte-identical to C BEAM.
#[test]
fn history_recall_ctrl_p_matches_otp() {
    assert_edits_match("history", "hist");
}

/// CURSOR + DELETE: Ctrl-A homes the cursor, Ctrl-D deletes forward. Asserts
/// DREAM's home-cursor backspace run and delete-forward tail redraw (tail bytes
/// + trailing space + cursor restore) are byte-identical to C BEAM.
#[test]
fn cursor_home_delete_forward_matches_otp() {
    assert_edits_match("cursordel", "curdel");
}

/// WIDE CHARACTER COLUMN MATH: type `a` `中` `b`, then Ctrl-A (home) and Ctrl-E
/// (end). The cursor-move redraw must treat the CJK `中` as TWO columns -- this
/// is the `prim_tty:wcwidth/1` -> libc `wcwidth(3)` path. Asserts DREAM's
/// wide-aware cursor redraw is byte-identical to C BEAM (both call the same host
/// `wcwidth` in the pinned `C.utf8` locale).
#[test]
fn wide_char_cursor_columns_match_otp() {
    assert_edits_match("widechar", "wide");
}

/// Render a hex edit stream as the byte string it decodes to, for legible diff
/// output (the raw hex is also printed). Best-effort: odd/invalid hex renders as
/// the literal string so the assertion message never panics.
struct DebugHex<'a>(&'a str);

impl std::fmt::Debug for DebugHex<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let s = self.0;
        if !s.len().is_multiple_of(2) {
            return write!(f, "<non-hex {s:?}>");
        }
        let b = s.as_bytes();
        let nib = |c: u8| -> Option<u8> {
            match c {
                b'0'..=b'9' => Some(c - b'0'),
                b'a'..=b'f' => Some(c - b'a' + 10),
                b'A'..=b'F' => Some(c - b'A' + 10),
                _ => None,
            }
        };
        let mut bytes = Vec::with_capacity(s.len() / 2);
        let mut i = 0;
        while i < b.len() {
            match (nib(b[i]), nib(b[i + 1])) {
                (Some(hi), Some(lo)) => bytes.push((hi << 4) | lo),
                _ => return write!(f, "<non-hex {s:?}>"),
            }
            i += 2;
        }
        write!(f, "{:?}", String::from_utf8_lossy(&bytes))
    }
}
