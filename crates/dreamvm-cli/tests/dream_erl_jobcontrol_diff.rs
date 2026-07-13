//! Byte-level differential for OTP's interactive job-control surface, DREAM vs
//! C BEAM: SIGWINCH terminal-resize, the `^G` user-switch menu, and the
//! SIGSTOP/SIGCONT suspend-resume cycle.
//!
//! DREAM runs OTP's REAL `user_drv` / `group` / `prim_tty` / `prim_tty_sighandler`
//! modules unchanged atop DREAM's native `prim_tty` NIF surface
//! (`dreamvm-bif-erlang/src/prim_tty.rs`) and its OS-signal plumbing
//! (`os:set_signal/2` -> a tokio watcher -> `os_signal_inbox` -> the scheduler's
//! signal drain -> `{notify, Sig}` to `erl_signal_server` -> the
//! `prim_tty_sighandler` gen_event handler). The line editor was already proven
//! byte-exact by `dream_erl_lineedit_diff.rs`; the ERTS break menu by
//! `dream_iex_ctrlc_break_diff.rs`. This closes the remaining interactive
//! residual: JOB CONTROL and TERMINAL SIGNALS.
//!
//! Three legs, each a real-PTY differential against the mise-pinned OTP 29.0.1:
//!
//!   (a) SIGWINCH RESIZE. Boot at 80 cols, then narrow the master to 30 cols via
//!       `ioctl(TIOCSWINSZ)` (the kernel delivers SIGWINCH to the child's
//!       foreground pgrp). After the async signal chain settles, type 50 `a`s.
//!       At the new cached width the line WRAPS: the terminal's auto-margin
//!       (`xn`) glitch makes OTP emit a `\x20\x08` (space + backspace) at the
//!       last column. The wrap appears after exactly `cols - len("1> ")` = 27
//!       `a`s, i.e. column 30 -- proving the full signal chain updated
//!       `prim_tty`'s cached `#state.cols`. We assert the OTP oracle shows that
//!       wrap (so the geometry change really reached the line editor -- no
//!       vacuous pass) and that DREAM's echo stream is byte-identical.
//!
//!       NOTE: `io:columns/1` is NOT a usable SIGWINCH oracle: `prim_tty:
//!       window_size/1` re-queries `TIOCGWINSZ` live on every `tty_geometry`
//!       request, so it reflects a resize whether or not SIGWINCH was ever
//!       delivered. The cached `#state.cols` that drives line-wrap redraw is the
//!       ONLY state SIGWINCH actually mutates, so wrap-after-resize is the
//!       faithful differential.
//!
//!   (b) `^G` USER-SWITCH (job control). At the prompt, `^G` raises the
//!       "User switch command" menu; `s` starts a second shell job; `j` lists
//!       both jobs; `c` connects to the new one (re-emitting the Eshell banner).
//!       Asserts DREAM's menu/list/connect byte stream is identical to OTP --
//!       proving the multi-shell job-control substrate (not just the menu text)
//!       behaves like C BEAM.
//!
//!   (c) SIGSTOP / SIGCONT suspend-resume. An explicit SIGTSTP is DISCARDED by
//!       the kernel here (the `pty.fork()` child is an orphaned session-leader
//!       pgrp, and default-stop terminal signals are discarded for orphaned
//!       pgrps) -- DREAM matches OTP (both stay runnable). SIGSTOP (uncatchable)
//!       then forces a real stop, and SIGCONT resumes; DREAM's `prim_tty`
//!       sigcont handler re-inits the tty exactly as OTP's does (no spurious
//!       output), and the shell evaluates `2+3.` -> `5` byte-identically after
//!       resume. We assert the OS stop/cont state transitions and the post-resume
//!       eval stream match.
//!
//!       The genuine keystroke Ctrl-Z (VSUSP -> SIGTSTP) suspend cannot be
//!       exercised headless: it needs a real controlling job-control shell as
//!       parent so the child's pgrp is NOT orphaned. Under `pty.fork()` the child
//!       is a session leader and the kernel discards the stop. The covered
//!       SIGSTOP/SIGCONT cycle exercises the same resume / re-init path; the
//!       manual check for the keystroke path is: run `dreamvm erl` under an
//!       interactive shell, press Ctrl-Z (job suspends to the shell, `[1]+
//!       Stopped`), `fg` (SIGCONT -> the prompt redraws and input works) --
//!       matching `erl` to the keystroke.
//!
//! Mechanics mirror `dream_erl_lineedit_diff.rs`: an embedded Python `pty`
//! driver (forking with a controlling terminal needs `unsafe` in Rust, which
//! this crate forbids per ADR 0009; Python is mise-pinned alongside OTP), a
//! `+S 1` / `DREAM_SCHEDULERS=1` single-scheduler pin so emission is
//! deterministic, paced keystrokes, and hard wall-clock caps so a wedged shell
//! cannot hang the test. Skips when `/dev/ptmx`, python3, or the pinned OTP is
//! unavailable.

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
/// oracle version under us (see the sibling line-edit diff for the rationale).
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
/// `/dev/ptmx` (the PTY driver could only `pty.fork()` and fail, proving nothing).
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
        "dream-erl-jobctl-{tag}-{}-{nanos}",
        std::process::id()
    ));
    std::fs::create_dir_all(&p).expect("create tempdir");
    p
}

/// Whether the pinned OTP + python3 + a PTY are all present. Returns the
/// resolved OTP `erl` and python3 paths, or `None` to skip the test cleanly.
fn deps(tag: &str) -> Option<(PathBuf, PathBuf)> {
    let (Some(_root), Some(otp), Some(py)) = (mise_otp_root(), otp_erl(), python3()) else {
        eprintln!(
            "skip: erl job-control diff [{tag}] needs the mise-pinned OTP 29.0.1 + python3 \
             (run `mise install`)"
        );
        return None;
    };
    if !have_ptmx() {
        eprintln!("skip: erl job-control diff [{tag}] needs /dev/ptmx (no PTY in this sandbox)");
        return None;
    }
    Some((otp, py))
}

/// Run an embedded PTY `driver` (Python source) against an `erl` target and
/// return its full stdout. DREAM keys its `erl` shim off argv[0]'s basename, so
/// it is reached through a per-run symlink named `erl`; OTP's `erl` is the
/// launcher directly.
fn run_driver(py: &Path, driver_src: &str, bin: &Path, via_argv0: bool, dir: &Path) -> String {
    let driver = dir.join("pty_driver.py");
    let mut f = std::fs::File::create(&driver).expect("write pty driver");
    f.write_all(driver_src.as_bytes())
        .expect("write driver body");
    drop(f);

    let target: PathBuf = if via_argv0 {
        let link = dir.join("erl");
        let _ = std::fs::remove_file(&link);
        #[cfg(unix)]
        std::os::unix::fs::symlink(bin, &link).expect("symlink erl");
        link
    } else {
        bin.to_path_buf()
    };

    // Backstop only -- each driver self-caps internally via its own HARD_CAP.
    // Generous (150s) so it clears the SIGSTOP/SIGCONT driver's raised HARD_CAP
    // (120s): that driver's boot-to-prompt wait is CPU-starved under a saturated
    // full-workspace run and needs the headroom (see #152 note on PTY_DRIVER_STOP).
    let out = Command::new("timeout")
        .arg("150")
        .arg(py)
        .arg(&driver)
        .arg(&target)
        // `+S 1`: single scheduler so emission is timing-deterministic. OTP
        // honours `+S`; DREAM honours `DREAM_SCHEDULERS` (set below), which
        // outranks the flag -- pin both so neither VM's N=cores default perturbs
        // the byte stream.
        .arg("+S")
        .arg("1")
        .env("PATH", pinned_path())
        .env("RUST_LOG", "off")
        .env("DREAM_SCHEDULERS", "1")
        .output()
        .expect("spawn pty driver");
    String::from_utf8_lossy(&out.stdout).into_owned()
}

/// Pull a `KEY=<value>` line emitted by a driver out of its stdout.
fn line_value(stdout: &str, key: &str) -> Option<String> {
    let prefix = format!("{key}=");
    stdout
        .lines()
        .find_map(|l| l.strip_prefix(&prefix).map(str::to_owned))
}

// ---------------------------------------------------------------------------
// (a) SIGWINCH terminal-resize
// ---------------------------------------------------------------------------

/// Boot `erl` at 80 cols, narrow to 30 (SIGWINCH), let the async signal chain
/// settle, then type 50 `a`s and capture the echo. Output line:
///   `ECHO_HEX=<hex>`  -- the per-keystroke echo bytes after the resize.
const PTY_DRIVER_WINCH: &str = r#"
import os, sys, pty, select, time, signal, errno, struct, fcntl, termios, re
CMD = sys.argv[1:]
HARD_CAP = 50.0
PROMPT_WAIT = 40.0
start = time.time()
def set_winsize(fd, rows, cols):
    fcntl.ioctl(fd, termios.TIOCSWINSZ, struct.pack("HHHH", rows, cols, 0, 0))
pid, fd = pty.fork()
if pid == 0:
    env = dict(os.environ); env["TERM"] = "xterm-256color"
    os.execvpe(CMD[0], CMD, env); os._exit(127)
set_winsize(fd, 24, 80)   # explicit initial geometry before prim_tty reads it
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
        sys.stderr.write("NO_PROMPT got=%r\n" % buf[-200:]); kill(); sys.exit(2)
    buf += drain(1.0)
set_winsize(fd, 24, 30)   # narrow -> SIGWINCH to the child's foreground pgrp
time.sleep(1.5)           # let the os:set_signal -> inbox -> sighandler chain settle
drain(0.5)                # discard any spontaneous resize output
os.write(fd, b"{io:columns(),io:rows()}.\r")
geometry = b""
geometry_deadline = time.time() + 5.0
while b"2>" not in geometry and time.time() < geometry_deadline:
    geometry += drain(0.25)
match = re.search(rb"\{\{ok,[0-9]+\},\{ok,[0-9]+\}\}", geometry)
geometry_result = match.group(0).decode("ascii") if match else "missing"
out = b""
for _ in range(50):
    os.write(fd, b"a"); time.sleep(0.03); out += drain(0.3)
try:
    os.write(fd, b"\x01\x0b"); drain(0.2); os.write(fd, b"halt().\r"); drain(0.5)
except OSError:
    pass
kill()
sys.stdout.write("GEOMETRY=" + geometry_result + "\n")
sys.stdout.write("ECHO_HEX=" + out.hex() + "\n")
"#;

/// SIGWINCH RESIZE: after narrowing the terminal to 30 cols, the echoed line
/// must wrap at the new width -- byte-identically to C BEAM. The wrap proves the
/// full `os:set_signal(sigwinch, handle)` -> tokio watcher -> `os_signal_inbox`
/// -> scheduler drain -> `erl_signal_server` -> `prim_tty_sighandler` ->
/// `prim_tty:update_geometry` chain updated the cached `#state.cols`.
#[test]
fn sigwinch_resize_rewrap_matches_otp() {
    let Some((otp_erl, py)) = deps("sigwinch") else {
        return;
    };
    let dir = tempdir("winch");

    let otp_run = run_driver(&py, PTY_DRIVER_WINCH, &otp_erl, false, &dir);
    let otp_geometry =
        line_value(&otp_run, "GEOMETRY").expect("OTP erl produced no GEOMETRY result over the pty");
    assert_eq!(otp_geometry, "{{ok,30},{ok,24}}");
    let otp = line_value(&otp_run, "ECHO_HEX")
        .expect("OTP erl produced no ECHO_HEX (oracle failed to reach a prompt over the pty)");

    // Guard against a vacuous pass: the OTP oracle MUST show the auto-margin wrap
    // (`\x20\x08`) that only appears once the line crosses the narrowed width.
    // Its absence would mean the resize never reached the line editor in the
    // reference, so a DREAM==OTP match would prove nothing.
    let wrap = "2008";
    assert!(
        otp.contains(wrap),
        "OTP oracle showed no auto-margin wrap after the resize -- the SIGWINCH \
         geometry change did not reach the line editor; ECHO_HEX={otp}"
    );
    // The wrap lands at column 30: prompt `1> ` (3 cols) + 27 `a`s. 27 * "61".
    let leading_as = "61".repeat(27);
    assert!(
        otp.starts_with(&leading_as) && otp[leading_as.len()..].starts_with(wrap),
        "OTP oracle wrapped at an unexpected column (expected 27 `a`s then the \
         margin wrap at col 30); ECHO_HEX={otp}"
    );

    let dream_run = run_driver(&py, PTY_DRIVER_WINCH, &dream_bin(), true, &dir);
    let dream_geometry = line_value(&dream_run, "GEOMETRY")
        .expect("DREAM erl produced no GEOMETRY result over the pty");
    assert_eq!(dream_geometry, otp_geometry);
    let dream = line_value(&dream_run, "ECHO_HEX")
        .expect("DREAM erl produced no ECHO_HEX (failed to reach a prompt over the pty)");

    assert_eq!(
        dream, otp,
        "DREAM erl post-SIGWINCH echo diverged from C BEAM byte-for-byte.\n\
         --- OTP   hex ---\n{otp}\n--- DREAM hex ---\n{dream}\n\
         (SIGWINCH must update prim_tty's cached cols via the os_signal_inbox \
         -> erl_signal_server -> prim_tty_sighandler chain)"
    );
}

// ---------------------------------------------------------------------------
// (b) `^G` user-switch (job control)
// ---------------------------------------------------------------------------

/// Boot `erl`, raise the `^G` user-switch menu, start a second shell (`s`), list
/// jobs (`j`), and connect to the new one (`c`). Output lines:
///   `MENU_HEX` / `S_HEX` / `JOBS_HEX` / `CONN_HEX`  -- the bytes for each step.
const PTY_DRIVER_CTRLG: &str = r#"
import os, sys, pty, select, time, signal, errno, struct, fcntl, termios
CMD = sys.argv[1:]
HARD_CAP = 50.0
PROMPT_WAIT = 40.0
start = time.time()
def set_winsize(fd, rows, cols):
    fcntl.ioctl(fd, termios.TIOCSWINSZ, struct.pack("HHHH", rows, cols, 0, 0))
pid, fd = pty.fork()
if pid == 0:
    env = dict(os.environ); env["TERM"] = "xterm-256color"
    os.execvpe(CMD[0], CMD, env); os._exit(127)
set_winsize(fd, 24, 80)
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
        sys.stderr.write("NO_PROMPT got=%r\n" % buf[-200:]); kill(); sys.exit(2)
    buf += drain(1.0)
os.write(fd, b"\x07"); time.sleep(0.1); menu = drain(2.0)   # ^G user-switch menu
os.write(fd, b"s\r"); time.sleep(0.15); s_out = drain(2.0)  # start a 2nd shell job
os.write(fd, b"j\r"); time.sleep(0.1); jobs = drain(2.0)    # list jobs (expect 2)
os.write(fd, b"c\r"); time.sleep(0.15); conn = drain(2.0)   # connect to the new job
try:
    os.write(fd, b"halt().\r"); drain(0.5)
except OSError:
    pass
kill()
sys.stdout.write("MENU_HEX=" + menu.hex() + "\n")
sys.stdout.write("S_HEX=" + s_out.hex() + "\n")
sys.stdout.write("JOBS_HEX=" + jobs.hex() + "\n")
sys.stdout.write("CONN_HEX=" + conn.hex() + "\n")
"#;

/// `^G` JOB CONTROL: the user-switch menu, start-new-shell (`s`), list-jobs
/// (`j` -> two jobs), and connect (`c` -> Eshell banner) must each be
/// byte-identical to C BEAM. Proves the multi-shell job-control substrate, not
/// just the menu text.
#[test]
fn ctrl_g_job_control_matches_otp() {
    let Some((otp_erl, py)) = deps("ctrlg") else {
        return;
    };
    let dir = tempdir("ctrlg");

    let otp_out = run_driver(&py, PTY_DRIVER_CTRLG, &otp_erl, false, &dir);
    let keys = ["MENU_HEX", "S_HEX", "JOBS_HEX", "CONN_HEX"];
    let otp: Vec<(&str, String)> = keys
        .iter()
        .map(|k| {
            (
                *k,
                line_value(&otp_out, k)
                    .unwrap_or_else(|| panic!("OTP erl produced no {k} (oracle failed)")),
            )
        })
        .collect();

    // Oracle sanity: the menu and job-list must be the real OTP renders, so a
    // DREAM match is not vacuous.
    let menu_marker = hex_of("User switch command");
    assert!(
        otp[0].1.contains(&menu_marker),
        "OTP oracle did not render the `^G` user-switch menu; MENU_HEX={}",
        otp[0].1
    );
    let jobs_marker = hex_of("{shell,start,[]}");
    assert!(
        otp[2].1.contains(&jobs_marker),
        "OTP oracle did not list a second shell job after `s`; JOBS_HEX={}",
        otp[2].1
    );

    let dream_out = run_driver(&py, PTY_DRIVER_CTRLG, &dream_bin(), true, &dir);
    for (k, otp_v) in &otp {
        let dream_v = line_value(&dream_out, k)
            .unwrap_or_else(|| panic!("DREAM erl produced no {k} (failed to reach a prompt)"));
        assert_eq!(
            &dream_v, otp_v,
            "DREAM erl `^G` job-control [{k}] diverged from C BEAM byte-for-byte.\n\
             --- OTP   hex ---\n{otp_v}\n--- DREAM hex ---\n{dream_v}"
        );
    }
}

// ---------------------------------------------------------------------------
// (c) SIGSTOP / SIGCONT suspend-resume
// ---------------------------------------------------------------------------

/// Boot `erl`, then: explicit SIGTSTP (discarded for the orphaned pgrp), SIGSTOP
/// (forced stop), SIGCONT (resume + prim_tty sigcont re-init), then evaluate
/// `2+3.`. Output lines:
///   `STATE_TSTP` / `STATE_STOP` / `STATE_CONT`  -- /proc/<pid>/stat state char
///   `CONT_HEX`                                  -- bytes emitted on SIGCONT
///   `EVAL_HEX`                                  -- the `2+3.` -> `5` exchange
const PTY_DRIVER_STOP: &str = r#"
import os, sys, pty, select, time, signal, errno, struct, fcntl, termios
CMD = sys.argv[1:]
# #152: this differential LOAD-FLAKES, not fails -- it passes isolated but under
# a MAX-concurrency full-workspace run the single-scheduler VM boot is CPU-starved
# and the `1>` prompt can take far longer than the old 40s to appear (the resume
# leg itself completes fine, just slowly). The waits below are BOUNDED polls, so
# raising the bounds only grants a saturated box more room; it does not mask a
# real hang (HARD_CAP still terminates a genuine wedge and the differential
# assertion still runs). PROMPT_WAIT 40->90, HARD_CAP 55->120.
HARD_CAP = 120.0
PROMPT_WAIT = 90.0
start = time.time()
def set_winsize(fd, rows, cols):
    fcntl.ioctl(fd, termios.TIOCSWINSZ, struct.pack("HHHH", rows, cols, 0, 0))
pid, fd = pty.fork()
if pid == 0:
    env = dict(os.environ); env["TERM"] = "xterm-256color"
    os.execvpe(CMD[0], CMD, env); os._exit(127)
set_winsize(fd, 24, 80)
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
def proc_state():
    try:
        with open("/proc/%d/stat" % pid) as f:
            return f.read().split(")")[-1].split()[0]
    except Exception:
        return "?"
def kill():
    try: os.kill(pid, signal.SIGKILL); os.waitpid(pid, 0)
    except OSError: pass
buf = b""
dl = start + PROMPT_WAIT
while b"1>" not in buf:
    if time.time() > dl or time.time() - start > HARD_CAP:
        sys.stderr.write("NO_PROMPT got=%r\n" % buf[-200:]); kill(); sys.exit(2)
    buf += drain(1.0)
os.kill(pid, signal.SIGTSTP); time.sleep(0.5); state_tstp = proc_state()
os.kill(pid, signal.SIGSTOP); time.sleep(0.5); state_stop = proc_state()
os.kill(pid, signal.SIGCONT); time.sleep(0.8); state_cont = proc_state()
cont_out = drain(1.0)
os.write(fd, b"2+3.\r"); time.sleep(0.2); eval_out = drain(2.0)
try:
    os.write(fd, b"halt().\r"); drain(0.5)
except OSError:
    pass
kill()
sys.stdout.write("STATE_TSTP=%s\n" % state_tstp)
sys.stdout.write("STATE_STOP=%s\n" % state_stop)
sys.stdout.write("STATE_CONT=%s\n" % state_cont)
sys.stdout.write("CONT_HEX=" + cont_out.hex() + "\n")
sys.stdout.write("EVAL_HEX=" + eval_out.hex() + "\n")
"#;

/// SIGSTOP / SIGCONT SUSPEND-RESUME. An explicit SIGTSTP is discarded (orphaned
/// pgrp) -- DREAM stays runnable like OTP. SIGSTOP forces a real stop; SIGCONT
/// resumes and DREAM's `prim_tty` sigcont handler re-inits the tty exactly as
/// OTP's does (no spurious bytes). After resume the shell evaluates `2+3.` -> `5`
/// byte-identically. (The keystroke Ctrl-Z VSUSP path is untestable headless --
/// see the module doc -- so this covers the SIGCONT re-init / resume leg.)
#[test]
fn sigstop_sigcont_resume_matches_otp() {
    let Some((otp_erl, py)) = deps("stopcont") else {
        return;
    };
    let dir = tempdir("stopcont");

    let read_all = |out: &str| -> (String, String, String, String, String) {
        let g = |k: &str| {
            line_value(out, k).unwrap_or_else(|| panic!("driver produced no {k} (no prompt?)"))
        };
        (
            g("STATE_TSTP"),
            g("STATE_STOP"),
            g("STATE_CONT"),
            g("CONT_HEX"),
            g("EVAL_HEX"),
        )
    };

    let (o_tstp, o_stop, o_cont, o_cont_hex, o_eval) =
        read_all(&run_driver(&py, PTY_DRIVER_STOP, &otp_erl, false, &dir));

    // Oracle sanity: OTP must NOT stop on the discarded SIGTSTP, MUST stop on
    // SIGSTOP, and MUST be runnable again after SIGCONT.
    assert_eq!(o_stop, "T", "OTP should be stopped (T) after SIGSTOP");
    assert_ne!(
        o_tstp, "T",
        "OTP unexpectedly stopped on SIGTSTP (orphaned pgrp should discard it)"
    );
    assert_ne!(o_cont, "T", "OTP should have resumed after SIGCONT");

    let (d_tstp, d_stop, d_cont, d_cont_hex, d_eval) =
        read_all(&run_driver(&py, PTY_DRIVER_STOP, &dream_bin(), true, &dir));

    assert_eq!(
        d_tstp, o_tstp,
        "DREAM diverged from OTP on the discarded SIGTSTP (orphaned-pgrp stop): \
         DREAM={d_tstp}, OTP={o_tstp}"
    );
    assert_eq!(
        d_stop, o_stop,
        "DREAM diverged from OTP on SIGSTOP: DREAM={d_stop}, OTP={o_stop}"
    );
    assert_eq!(
        d_cont, o_cont,
        "DREAM diverged from OTP after SIGCONT: DREAM={d_cont}, OTP={o_cont}"
    );
    assert_eq!(
        d_cont_hex, o_cont_hex,
        "DREAM emitted different bytes than OTP on SIGCONT (prim_tty sigcont \
         re-init should be silent).\n--- OTP ---\n{o_cont_hex}\n--- DREAM ---\n{d_cont_hex}"
    );
    assert_eq!(
        d_eval, o_eval,
        "DREAM's post-resume `2+3.` evaluation diverged from C BEAM byte-for-byte \
         (the shell must be fully functional after SIGCONT).\n\
         --- OTP   hex ---\n{o_eval}\n--- DREAM hex ---\n{d_eval}"
    );
}

/// Hex-encode an ASCII marker string for substring search against a captured
/// hex stream (the crate has no `hex` dev-dependency).
fn hex_of(s: &str) -> String {
    let mut out = String::with_capacity(s.len() * 2);
    for b in s.as_bytes() {
        out.push_str(&format!("{b:02x}"));
    }
    out
}
