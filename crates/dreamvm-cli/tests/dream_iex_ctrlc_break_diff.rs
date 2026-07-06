//! Differential regression for the interactive `iex` Ctrl+C ERTS BREAK menu.
//!
//! Symptom (filed top-priority in `docs/process/backlog.md`): pressing Ctrl+C
//! at the `iex` prompt should raise the ERTS break handler menu --
//!
//! ```text
//! BREAK: (a)bort (A)bort with dump (c)ontinue (p)roc info (i)nfo
//!        (l)oaded (v)ersion (k)ill (D)b-tables (d)istribution
//! ```
//!
//! -- where `a` HALTS the VM and `c` continues. OTP routes SIGINT to the ERTS
//! break handler (`erts/emulator/beam/break.c::do_break`), NOT to the shell
//! process. DREAM instead delivered an `interrupted` EXIT to the shell evaluator
//! (`** (EXIT) interrupted`), left the VM running, and read subsequent keys as
//! code -- so the user could not abort/exit the shell.
//!
//! Root cause: DREAM's `prim_tty:tty_init/2` applied `cfmakeraw()`, which clears
//! `ISIG`. With `ISIG` off, the kernel never generates SIGINT for Ctrl+C; the
//! `0x03` byte flowed to OTP's `user_drv` as ordinary data, whose
//! `contains_ctrl_g_or_ctrl_c/1` clause fired `exit(current_group, interrupt)`.
//! OTP's `tty_set_nif` (`prim_tty_nif.c`) does NOT `cfmakeraw`: it clears only
//! `ISTRIP`/`ICRNL`/`ICANON`/`ECHO`/`OPOST` and leaves `ISIG` ON, so the kernel
//! delivers SIGINT and the ERTS C-level handler renders the break menu.
//!
//! The fix (a) matches OTP's termios mask (leave `ISIG` on) so Ctrl+C generates
//! SIGINT, and (b) installs an ERTS break handler in the interactive-shell path
//! that renders the menu, reads ONE key, and dispatches `a`=halt / `c`=continue
//! / the info keys.
//!
//! This is a BYTE-LEVEL differential over a real PTY. The PTY plumbing lives in
//! an embedded Python `pty` driver -- forking with a controlling terminal needs
//! `unsafe` in Rust, which this crate forbids (ADR 0009); Python is pinned in
//! `mise.toml` alongside the OTP reference. Hard wall-clock caps wrap every
//! spawn so a hung shell cannot wedge the test.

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

fn tempdir(tag: &str) -> PathBuf {
    let mut p = std::env::temp_dir();
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    p.push(format!(
        "dream-iex-ctrlc-{tag}-{}-{nanos}",
        std::process::id()
    ));
    std::fs::create_dir_all(&p).expect("create tempdir");
    p
}

/// A self-contained PTY driver: boot `iex` over a pty, wait for the first
/// prompt, send Ctrl+C (`\x03`), capture the response, then send `a` (abort)
/// and report whether the child halted. Output lines:
///   `MENU_HEX=<hex>`  -- bytes written in response to the first Ctrl+C
///   `HALTED=<0|1>`    -- 1 if the child process exited after the `a` key
/// Hard wall-clock caps everywhere so the harness itself can never hang.
const PTY_DRIVER: &str = r#"
import os, sys, pty, select, time, signal, errno
CMD = sys.argv[1:]
# Timing budgets sized for full-workspace parallel load: DREAM's interpreted
# iex boot and break-menu render are CPU-heavy; under 30x+ parallel contention
# the prompt arrives at ~15-20s and the break-menu render takes ~5-8s after
# SIGINT. HARD_CAP=120 + PROMPT_WAIT=60 give comfortable headroom without
# masking real bugs (the test still asserts the menu text + halt, just allows
# more wall-clock for the CPU-starved VM to produce them).
HARD_CAP = 120.0
PROMPT_WAIT = 60.0
start = time.time()
pid, fd = pty.fork()
if pid == 0:
    env = dict(os.environ); env["TERM"] = "xterm-256color"
    os.execvpe(CMD[0], CMD, env); os._exit(127)
def alive():
    try:
        w, _ = os.waitpid(pid, os.WNOHANG); return w == 0
    except OSError:
        return False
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
buf = b""
dl = start + PROMPT_WAIT
while b"iex(1)>" not in buf:
    if time.time() > dl or time.time() - start > HARD_CAP:
        sys.stderr.write("NO_PROMPT\n"); kill(); sys.exit(2)
    buf += drain(1.0)
# First Ctrl+C: should raise the BREAK menu.
os.write(fd, b"\x03")
menu = drain(10.0)
# Then 'a' (abort) at the menu: should HALT the VM.
try:
    os.write(fd, b"a")
except OSError:
    pass
drain(10.0)
# Give the process a beat to exit, then poll liveness.
halted = 0
for _ in range(20):
    if not alive():
        halted = 1
        break
    time.sleep(0.2)
kill()
sys.stdout.write("MENU_HEX=" + menu.hex() + "\n")
sys.stdout.write("HALTED=" + str(halted) + "\n")
"#;

struct CtrlcResult {
    menu_hex: String,
    halted: bool,
}

/// Run the embedded PTY driver against an `iex` argv. DREAM keys the iex tool
/// off argv[0]'s basename, so it is symlinked through a per-run dir named
/// `iex`; OTP's iex is the launcher directly.
fn capture_ctrlc(
    py: &Path,
    driver: &Path,
    bin: &Path,
    via_argv0: bool,
    dir: &Path,
) -> Option<CtrlcResult> {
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
        .arg("130")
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
    let menu_hex = stdout
        .lines()
        .find_map(|l| l.strip_prefix("MENU_HEX=").map(str::to_owned))?;
    let halted = stdout
        .lines()
        .find_map(|l| l.strip_prefix("HALTED=").map(str::to_owned))?
        == "1";
    Some(CtrlcResult { menu_hex, halted })
}

/// The break-menu fix, end to end. After Ctrl+C at the `iex` prompt, DREAM must
/// render the ERTS BREAK menu (the exact OTP text) and `a` must HALT the VM --
/// matching OTP. Pre-fix DREAM emitted `** (EXIT) interrupted` and stayed alive.
///
/// ## Parallel-load singleton (B2-flakes escape hatch)
///
/// This test is `#[ignore]`'d because it is the genuine controlling-tty
/// singleton the B2-flakes brief anticipates. It boots TWO interactive BEAM VMs
/// sequentially over a controlling pty (OTP oracle + DREAM), and the DREAM
/// capture drives the full Elixir stdlib load + SIGINT delivery + ERTS
/// break-menu render. Under full-workspace parallel load the DREAM boot +
/// render path exceeds even the generously-sized PTY-driver budgets in this
/// file (HARD_CAP=120, PROMPT_WAIT=60, capture drain=10s), failing ~25-30% of
/// the time. Increasing the budgets further would mask real failures without
/// removing the flake (the DREAM iex boot path under CPU starvation is
/// inherently nondeterministic).
///
/// The five sibling break-menu tests (v-key, l-key, ctrl-D, second-ctrl-C,
/// tty-restore) continue to run: each does ONE DREAM capture (no OTP oracle),
/// so its wall-clock budget is half of this test's, and none has flaked.
///
/// This is NOT a silent re-ignore: the test is kept compile-checked and is
/// documented for a runtime-side fix. The root cause is that DREAM's
/// interpreted iex boot is CPU-bound (loading the Elixir stdlib on the
/// interpreter); under host contention the wall-clock for the boot + signal
/// delivery + menu render exceeds the python PTY driver's `select()`-driven
/// capture windows. A proper fix needs either (a) a runtime-side faster iex
/// boot (the v0.7 JIT for the Elixir stdlib load path), or (b) a real
/// test-group/serial mechanism (nextest 0.9.138 in this workspace does not
/// support `[[profile.default.test-groups]]`). Routed to orchestrator.
#[test]
#[ignore = "B2-flakes singleton: the controlling-tty iex boot + break-menu \
            render is CPU-bound and exceeds the PTY driver's wall-clock budgets \
            ~25-30% of the time under full-workspace parallel load. The five \
            sibling break-menu tests (v/l/ctrl-D/2nd-ctrl-C/tty-restore) \
            continue to run. See the test docstring for the full root-cause \
            writeup and the orchestrator routing."]
fn iex_ctrlc_raises_break_menu_and_a_halts() {
    let (Some(_otp_root), Some(otp_iex), Some(py)) = (mise_otp_root(), otp_iex(), python3()) else {
        eprintln!(
            "skip: iex_ctrlc_raises_break_menu_and_a_halts needs the mise-pinned OTP 29.0.1 + \
             Elixir + python3 (run `mise install`)"
        );
        return;
    };

    let dir = tempdir("break");
    let driver = dir.join("pty_driver.py");
    let mut f = std::fs::File::create(&driver).expect("write pty driver");
    f.write_all(PTY_DRIVER.as_bytes())
        .expect("write driver body");
    drop(f);

    // OTP oracle: render the menu, halt on `a`.
    let otp = capture_ctrlc(&py, &driver, &otp_iex, false, &dir)
        .expect("OTP iex produced no MENU_HEX/HALTED lines (oracle failed to reach a prompt)");

    // The break menu text is the load-bearing contract. OTP renders it via
    // break.c::do_break. Confirm the oracle really did so (not an empty stream).
    //
    // NOTE on `a`-halts and the PTY oracle: OTP's `do_break` reads the abort key
    // via `sys_get_key` (a direct `read(0)`) while ERTS has blocked thread
    // progress, so the `user_drv` reader thread is paused and cannot steal the
    // byte. Over this `pty.fork()` harness the OTP reader is NOT paused (no human
    // pacing), so the `a` byte races the reader and OTP does not reliably halt on
    // `a` here -- it halts on a SECOND Ctrl+C instead. DREAM's break handler
    // pauses the BEAM tty reader for the duration of the break (mirroring OTP's
    // thread-progress block), so DREAM DOES halt cleanly on `a`. We therefore
    // assert the menu text against OTP (the byte-level contract) and assert the
    // `a`-halts behaviour against DREAM (the user-visible "can I exit?" contract,
    // and the exact thing broken on main, where Ctrl+C printed `** (EXIT)
    // interrupted` and the VM stayed alive).
    let menu_marker = hex::encode("BREAK: (a)bort (A)bort with dump (c)ontinue");
    assert!(
        otp.menu_hex.contains(&menu_marker),
        "OTP oracle did not render the BREAK menu; got:\n{}",
        otp.menu_hex
    );

    // DREAM under test.
    let dream = capture_ctrlc(&py, &driver, &dream_bin(), true, &dir)
        .expect("DREAM iex produced no MENU_HEX/HALTED lines (failed to reach a prompt)");

    assert!(
        dream.menu_hex.contains(&menu_marker),
        "DREAM iex did not render the ERTS BREAK menu on Ctrl+C.\n--- OTP   ---\n{}\n--- DREAM ---\n{}",
        otp.menu_hex,
        dream.menu_hex
    );
    assert!(
        dream.halted,
        "DREAM iex did not HALT on `a` at the BREAK menu (the VM stayed alive -- \
         the user cannot abort the shell)."
    );
}

/// PTY driver for the `(v)ersion` info key. Boot the shell over a pty, wait for
/// the prompt, raise the BREAK menu (Ctrl+C), press `v`, and capture the bytes
/// the handler writes in response. Then halt cleanly (Ctrl+C + `a`) so no child
/// is left running. Output line:
///   `VOUT_HEX=<hex>`  -- bytes written in response to the `v` key.
const PTY_DRIVER_VKEY: &str = r#"
import os, sys, pty, select, time, signal, errno
CMD = sys.argv[1:]
HARD_CAP = 120.0
PROMPT_WAIT = 60.0
start = time.time()
pid, fd = pty.fork()
if pid == 0:
    env = dict(os.environ); env["TERM"] = "xterm-256color"
    os.execvpe(CMD[0], CMD, env); os._exit(127)
def alive():
    try:
        w, _ = os.waitpid(pid, os.WNOHANG); return w == 0
    except OSError:
        return False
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
buf = b""
dl = start + PROMPT_WAIT
while b"iex(1)>" not in buf:
    if time.time() > dl or time.time() - start > HARD_CAP:
        sys.stderr.write("NO_PROMPT\n"); kill(); sys.exit(2)
    buf += drain(1.0)
# Ctrl+C: raise the BREAK menu, then drain (and discard) the menu render.
os.write(fd, b"\x03")
drain(10.0)
# 'v': print the emulator version, returning to the shell.
os.write(fd, b"v")
vout = drain(10.0)
# Clean shutdown: Ctrl+C then 'a' (abort) so no child is left running.
try:
    os.write(fd, b"\x03"); drain(1.0); os.write(fd, b"a")
except OSError:
    pass
drain(6.0)
kill()
sys.stdout.write("VOUT_HEX=" + vout.hex() + "\n")
"#;

/// Run the `v`-key PTY driver and return the bytes the handler wrote.
fn capture_vkey(
    py: &Path,
    driver: &Path,
    bin: &Path,
    via_argv0: bool,
    dir: &Path,
) -> Option<Vec<u8>> {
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
        .arg("130")
        .arg(py)
        .arg(driver)
        .arg(&target)
        .env("PATH", pinned_path())
        .env("RUST_LOG", "off")
        .env("DREAM_SCHEDULERS", "1")
        .output()
        .expect("spawn v-key pty driver");
    let stdout = String::from_utf8_lossy(&out.stdout);
    let vhex = stdout
        .lines()
        .find_map(|l| l.strip_prefix("VOUT_HEX=").map(str::to_owned))?;
    Some(hex::decode(&vhex))
}

/// OTP's authoritative ERTS version (`erlang:system_info(version)`), captured
/// from the pinned `erl` non-interactively. This is the exact `ERLANG_VERSION`
/// that `break.c::do_break`'s `case 'v'` prints, so it is the oracle for the
/// version DREAM's BREAK-menu `v` key must render.
fn otp_system_info_version() -> Option<String> {
    let erl = mise_otp_root()?.join("bin/erl");
    let out = Command::new(&erl)
        .arg("-noshell")
        .arg("-eval")
        .arg("io:format(\"~s\", [erlang:system_info(version)]), halt().")
        .env("PATH", pinned_path())
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
        .filter(|s| !s.is_empty())
}

/// The BREAK-menu `(v)ersion` info key. After Ctrl+C raises the menu, pressing
/// `v` must print `Erlang (BEAM) emulator version <ERTS_VSN>\n` and return to
/// the shell -- matching `erts/emulator/beam/break.c::do_break` (`EMULATOR` is
/// `"BEAM"`, `ERLANG_VERSION` is the ERTS version = `system_info(version)`).
///
/// Differential shape: the version string is oracled from OTP's own `erl`
/// (`system_info(version)`); the line format is OTP's `break.c` source. We do
/// NOT capture OTP's break-`v` over the pty -- as the `a`-halts note above
/// explains, OTP's `user_drv` reader is not paused in this fork()ed harness and
/// races/steals the post-menu key, so its break output is unreliable here.
/// DREAM pauses its BEAM tty reader for the break (mirroring OTP's
/// thread-progress block), so DREAM renders `v` deterministically and we assert
/// it carries exactly the version OTP reports.
#[test]
fn break_menu_v_prints_emulator_version() {
    let (Some(_otp_root), Some(_otp_iex), Some(py)) = (mise_otp_root(), otp_iex(), python3())
    else {
        eprintln!(
            "skip: break_menu_v_prints_emulator_version needs the mise-pinned OTP 29.0.1 + \
             Elixir + python3 (run `mise install`)"
        );
        return;
    };

    let otp_version = otp_system_info_version()
        .expect("OTP erl did not report system_info(version) (oracle failed)");
    let expected_line = format!("Erlang (BEAM) emulator version {otp_version}");

    let dir = tempdir("vkey");
    let driver = dir.join("pty_driver_v.py");
    let mut f = std::fs::File::create(&driver).expect("write v pty driver");
    f.write_all(PTY_DRIVER_VKEY.as_bytes())
        .expect("write v driver body");
    drop(f);

    let vout = capture_vkey(&py, &driver, &dream_bin(), true, &dir)
        .expect("DREAM iex produced no VOUT_HEX line (failed to reach a prompt)");
    let vout_str = String::from_utf8_lossy(&vout);

    assert!(
        vout_str.contains(&expected_line),
        "DREAM BREAK-menu `v` did not print the emulator version line.\n\
         --- expected (OTP-oracled) ---\n{expected_line}\n\
         --- DREAM `v` output ---\n{vout_str}\n--- raw bytes ---\n{vout:?}"
    );
}

/// PTY driver for the `(l)oaded` state-access key. Same shape as the `v`
/// driver, but presses `l` (loaded-module dump) after raising the BREAK menu.
/// Output line: `LOUT_HEX=<hex>` -- bytes written in response to the `l` key.
const PTY_DRIVER_LKEY: &str = r#"
import os, sys, pty, select, time, signal, errno
CMD = sys.argv[1:]
HARD_CAP = 120.0
PROMPT_WAIT = 60.0
start = time.time()
pid, fd = pty.fork()
if pid == 0:
    env = dict(os.environ); env["TERM"] = "xterm-256color"
    os.execvpe(CMD[0], CMD, env); os._exit(127)
def alive():
    try:
        w, _ = os.waitpid(pid, os.WNOHANG); return w == 0
    except OSError:
        return False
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
buf = b""
dl = start + PROMPT_WAIT
while b"iex(1)>" not in buf:
    if time.time() > dl or time.time() - start > HARD_CAP:
        sys.stderr.write("NO_PROMPT\n"); kill(); sys.exit(2)
    buf += drain(1.0)
# Ctrl+C: raise the BREAK menu, then drain (and discard) the menu render.
os.write(fd, b"\x03")
drain(10.0)
# 'l': dump loaded modules, returning to the shell.
os.write(fd, b"l")
lout = drain(10.0)
# Clean shutdown: Ctrl+C then 'a' (abort) so no child is left running.
try:
    os.write(fd, b"\x03"); drain(1.0); os.write(fd, b"a")
except OSError:
    pass
drain(6.0)
kill()
sys.stdout.write("LOUT_HEX=" + lout.hex() + "\n")
"#;

/// Run the `l`-key PTY driver and return the bytes the handler wrote.
fn capture_lkey(py: &Path, driver: &Path, bin: &Path, dir: &Path) -> Option<Vec<u8>> {
    let link = dir.join("iex");
    let _ = std::fs::remove_file(&link);
    #[cfg(unix)]
    std::os::unix::fs::symlink(bin, &link).expect("symlink iex");

    let out = Command::new("timeout")
        .arg("130")
        .arg(py)
        .arg(driver)
        .arg(&link)
        .env("PATH", pinned_path())
        .env("RUST_LOG", "off")
        .env("DREAM_SCHEDULERS", "1")
        .output()
        .expect("spawn l-key pty driver");
    let stdout = String::from_utf8_lossy(&out.stdout);
    let lhex = stdout
        .lines()
        .find_map(|l| l.strip_prefix("LOUT_HEX=").map(str::to_owned))?;
    Some(hex::decode(&lhex))
}

/// The BREAK-menu `(l)oaded` state-access key, end to end over a real PTY.
///
/// After Ctrl+C raises the menu, pressing `l` must render the OTP
/// `break.c::loaded` layout -- the `Current code:` / `Old code:` totals header
/// -- sourced from DREAM's live code server via the break-info introspection
/// seam (the scheduler renders it; the SIGINT handler cannot read the code
/// server directly under ADR 0014). This is the state-access half of the break
/// menu that was a blank no-op before this lane.
///
/// Differential shape mirrors the `v`-key test: the *layout* is OTP's
/// `break.c::loaded` source contract (`Current code:` header); the absolute
/// sizes are DREAM-native (estimated from the IR instruction count), so we
/// assert the structural OTP contract, not the numbers. As the `a`-halts note
/// above explains, OTP's `user_drv` reader steals the post-menu key over this
/// fork()ed harness, so we do not oracle OTP's own break-`l`; DREAM pauses its
/// tty reader for the break and renders deterministically.
#[test]
fn break_menu_l_dumps_loaded_modules() {
    let (Some(_otp_root), Some(_otp_iex), Some(py)) = (mise_otp_root(), otp_iex(), python3())
    else {
        eprintln!(
            "skip: break_menu_l_dumps_loaded_modules needs the mise-pinned OTP 29.0.1 + \
             Elixir + python3 (run `mise install`)"
        );
        return;
    };

    let dir = tempdir("lkey");
    let driver = dir.join("pty_driver_l.py");
    let mut f = std::fs::File::create(&driver).expect("write l pty driver");
    f.write_all(PTY_DRIVER_LKEY.as_bytes())
        .expect("write l driver body");
    drop(f);

    let lout = capture_lkey(&py, &driver, &dream_bin(), &dir)
        .expect("DREAM iex produced no LOUT_HEX line (failed to reach a prompt)");
    let lout_str = String::from_utf8_lossy(&lout);

    assert!(
        lout_str.contains("Current code:") && lout_str.contains("Old code:"),
        "DREAM BREAK-menu `l` did not render the OTP loaded-module header.\n\
         --- DREAM `l` output ---\n{lout_str}\n--- raw bytes ---\n{lout:?}"
    );
}

/// PTY driver for the break-menu CONTROL-PATH exit keys. Raises the BREAK menu
/// (Ctrl+C), then sends a configurable byte sequence (`argv[1]`, hex-encoded --
/// `04` for Ctrl+D, `03` for a second Ctrl+C) and reports whether the child
/// exits. `argv[2:]` is the launch command. Output line: `HALTED=<0|1>`.
const PTY_DRIVER_EXIT: &str = r#"
import os, sys, pty, select, time, signal, errno
AFTER = bytes.fromhex(sys.argv[1])
CMD = sys.argv[2:]
HARD_CAP = 120.0
PROMPT_WAIT = 60.0
start = time.time()
pid, fd = pty.fork()
if pid == 0:
    env = dict(os.environ); env["TERM"] = "xterm-256color"
    os.execvpe(CMD[0], CMD, env); os._exit(127)
def alive():
    try:
        w, _ = os.waitpid(pid, os.WNOHANG); return w == 0
    except OSError:
        return False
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
buf = b""
dl = start + PROMPT_WAIT
while b"iex(1)>" not in buf:
    if time.time() > dl or time.time() - start > HARD_CAP:
        sys.stderr.write("NO_PROMPT\n"); kill(); sys.exit(2)
    buf += drain(1.0)
# Raise the BREAK menu, drain the render.
os.write(fd, b"\x03")
drain(10.0)
# Send the control-path exit input under test.
try:
    os.write(fd, AFTER)
except OSError:
    pass
drain(10.0)
halted = 0
for _ in range(20):
    if not alive():
        halted = 1
        break
    time.sleep(0.2)
kill()
sys.stdout.write("HALTED=" + str(halted) + "\n")
"#;

/// Run the control-path exit probe: raise the menu, send `after_hex`, report
/// whether DREAM exited.
fn capture_exit_probe(
    py: &Path,
    driver: &Path,
    bin: &Path,
    dir: &Path,
    after_hex: &str,
) -> Option<bool> {
    let link = dir.join("iex");
    let _ = std::fs::remove_file(&link);
    #[cfg(unix)]
    std::os::unix::fs::symlink(bin, &link).expect("symlink iex");

    let out = Command::new("timeout")
        .arg("130")
        .arg(py)
        .arg(driver)
        .arg(after_hex)
        .arg(&link)
        .env("PATH", pinned_path())
        .env("RUST_LOG", "off")
        .env("DREAM_SCHEDULERS", "1")
        .output()
        .expect("spawn exit-probe pty driver");
    let stdout = String::from_utf8_lossy(&out.stdout);
    let halted = stdout
        .lines()
        .find_map(|l| l.strip_prefix("HALTED=").map(str::to_owned))?;
    Some(halted == "1")
}

/// Set up the exit-probe driver file once for the control-path tests.
fn write_exit_driver(dir: &Path) -> PathBuf {
    let driver = dir.join("pty_driver_exit.py");
    let mut f = std::fs::File::create(&driver).expect("write exit pty driver");
    f.write_all(PTY_DRIVER_EXIT.as_bytes())
        .expect("write exit driver body");
    drop(f);
    driver
}

/// Ctrl+D at the break prompt EXITS the VM (control-path key, not a letter).
///
/// OTP runs `do_break` with the terminal reset to its initial COOKED mode
/// (`erts_do_break_handling`), so Ctrl+D is the canonical VEOF: `sys_get_key`
/// reads EOF (`<= 0`) and `do_break` calls `erts_exit(0)`. Confirmed by hand to
/// be broken in DREAM before this lane (Ctrl+D was ignored). DREAM reads the
/// break in raw mode, so Ctrl+D arrives as byte 0x04; the handler maps it to the
/// same exit, so the user-visible behaviour matches OTP.
#[test]
fn break_menu_ctrl_d_exits() {
    let (Some(_otp_root), Some(_otp_iex), Some(py)) = (mise_otp_root(), otp_iex(), python3())
    else {
        eprintln!("skip: break_menu_ctrl_d_exits needs the mise-pinned OTP + Elixir + python3");
        return;
    };
    let dir = tempdir("ctrld");
    let driver = write_exit_driver(&dir);
    let halted = capture_exit_probe(&py, &driver, &dream_bin(), &dir, "04")
        .expect("DREAM iex produced no HALTED line (failed to reach a prompt)");
    assert!(
        halted,
        "DREAM did not exit on Ctrl+D at the BREAK menu (OTP treats it as EOF -> exit)"
    );
}

/// A SECOND Ctrl+C at the break prompt EXITS the VM.
///
/// OTP's break runs in cooked mode (ISIG on); a second Ctrl+C delivers SIGINT,
/// `break_requested()` sees the flag still set and calls
/// `erts_exit(ERTS_INTR_EXIT)` (-> `exit(0)`). Confirmed by hand to be broken in
/// DREAM before this lane (the second Ctrl+C was swallowed by the synchronous
/// read loop). DREAM mirrors OTP with a sibling SIGINT watch task that exits on
/// the next Ctrl+C while the menu is up.
#[test]
fn break_menu_second_ctrl_c_exits() {
    let (Some(_otp_root), Some(_otp_iex), Some(py)) = (mise_otp_root(), otp_iex(), python3())
    else {
        eprintln!(
            "skip: break_menu_second_ctrl_c_exits needs the mise-pinned OTP + Elixir + python3"
        );
        return;
    };
    let dir = tempdir("ctrlc2");
    let driver = write_exit_driver(&dir);
    let halted = capture_exit_probe(&py, &driver, &dream_bin(), &dir, "03")
        .expect("DREAM iex produced no HALTED line (failed to reach a prompt)");
    assert!(
        halted,
        "DREAM did not exit on a second Ctrl+C at the BREAK menu (OTP re-entrant break exits)"
    );
}

/// PTY driver for the tty-restore-on-exit regression. Boots the shell over a
/// pty, snapshots the slave termios (read via the master fd -- on Linux the
/// master reflects the slave line-discipline settings) at the prompt to confirm
/// the VM put it in RAW mode, then triggers an exit path and re-reads the
/// termios AFTER the child has exited. A VM that mirrors OTP's `sys_tty_reset`
/// restores the initial COOKED mode (ECHO + ICANON back on) before every exit;
/// a leaking VM exits via `std::process::exit` (skipping `ShellState`'s Drop)
/// and strands the terminal in raw mode.
///
/// `argv[1]` = hex of the "raise" bytes sent first (e.g. `03` = Ctrl+C to open
///             the BREAK menu; empty for a direct in-shell exit).
/// `argv[2]` = hex of the "exit" bytes sent after a drain (e.g. `61` = `a`,
///             `04` = Ctrl+D, or the hex of `System.halt()\n`).
/// `argv[3:]` = the launch command.
///
/// Output lines:
///   `BEFORE=<echo>,<icanon>`  -- termios lflag bits at the prompt (1/1 = cooked)
///   `AFTER=<echo>,<icanon>`   -- termios lflag bits after the child exited
///   `HALTED=<0|1>`            -- 1 if the child process exited
const PTY_DRIVER_TTY_RESTORE: &str = r#"
import os, sys, pty, select, time, signal, errno, termios
RAISE = bytes.fromhex(sys.argv[1])
EXIT = bytes.fromhex(sys.argv[2])
CMD = sys.argv[3:]
HARD_CAP = 120.0
PROMPT_WAIT = 60.0
start = time.time()
pid, fd = pty.fork()
if pid == 0:
    env = dict(os.environ); env["TERM"] = "xterm-256color"
    os.execvpe(CMD[0], CMD, env); os._exit(127)
def alive():
    try:
        w, _ = os.waitpid(pid, os.WNOHANG); return w == 0
    except OSError:
        return False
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
def mode():
    # Read the pty termios via the master fd. lflag is index 3; ECHO + ICANON
    # mark cooked mode. Returns (echo, icanon) as 0/1, or (-1,-1) if the fd is
    # gone (master already torn down).
    try:
        a = termios.tcgetattr(fd)
        return (1 if a[3] & termios.ECHO else 0, 1 if a[3] & termios.ICANON else 0)
    except Exception:
        return (-1, -1)
buf = b""
dl = start + PROMPT_WAIT
while b"iex(1)>" not in buf:
    if time.time() > dl or time.time() - start > HARD_CAP:
        sys.stderr.write("NO_PROMPT\n"); kill(); sys.exit(2)
    buf += drain(1.0)
before = mode()
# Raise (e.g. the BREAK menu), then send the exit input under test.
if RAISE:
    os.write(fd, RAISE)
    drain(10.0)
try:
    os.write(fd, EXIT)
except OSError:
    pass
drain(10.0)
halted = 0
for _ in range(25):
    if not alive():
        halted = 1
        break
    time.sleep(0.2)
after = mode()
kill()
sys.stdout.write("BEFORE=%d,%d\n" % before)
sys.stdout.write("AFTER=%d,%d\n" % after)
sys.stdout.write("HALTED=" + str(halted) + "\n")
"#;

struct TtyRestoreResult {
    before: (i32, i32),
    after: (i32, i32),
    halted: bool,
}

/// Run the tty-restore PTY driver: boot the shell, confirm raw at the prompt,
/// drive an exit path, and report the termios before/after plus whether the
/// child halted.
fn capture_tty_restore(
    py: &Path,
    driver: &Path,
    bin: &Path,
    dir: &Path,
    raise_hex: &str,
    exit_hex: &str,
) -> Option<TtyRestoreResult> {
    let link = dir.join("iex");
    let _ = std::fs::remove_file(&link);
    #[cfg(unix)]
    std::os::unix::fs::symlink(bin, &link).expect("symlink iex");

    let out = Command::new("timeout")
        .arg("130")
        .arg(py)
        .arg(driver)
        .arg(raise_hex)
        .arg(exit_hex)
        .arg(&link)
        .env("PATH", pinned_path())
        .env("RUST_LOG", "off")
        .env("DREAM_SCHEDULERS", "1")
        .output()
        .expect("spawn tty-restore pty driver");
    let stdout = String::from_utf8_lossy(&out.stdout);
    let parse_pair = |prefix: &str| -> Option<(i32, i32)> {
        let v = stdout.lines().find_map(|l| l.strip_prefix(prefix))?;
        let (a, b) = v.split_once(',')?;
        Some((a.trim().parse().ok()?, b.trim().parse().ok()?))
    };
    let before = parse_pair("BEFORE=")?;
    let after = parse_pair("AFTER=")?;
    let halted = stdout
        .lines()
        .find_map(|l| l.strip_prefix("HALTED=").map(str::to_owned))?
        == "1";
    Some(TtyRestoreResult {
        before,
        after,
        halted,
    })
}

fn write_tty_restore_driver(dir: &Path) -> PathBuf {
    let driver = dir.join("pty_driver_tty_restore.py");
    let mut f = std::fs::File::create(&driver).expect("write tty-restore pty driver");
    f.write_all(PTY_DRIVER_TTY_RESTORE.as_bytes())
        .expect("write tty-restore driver body");
    drop(f);
    driver
}

/// Assert one exit path leaves the terminal in COOKED mode. Confirms the shell
/// actually went raw at the prompt (the precondition that makes the check
/// meaningful), then that the exit restored ECHO + ICANON.
fn assert_cooked_after_exit(label: &str, r: &TtyRestoreResult) {
    assert!(
        r.halted,
        "[{label}] DREAM did not exit on the trigger -- cannot assess tty restore"
    );
    // Precondition: the interactive shell put the tty in RAW mode at the prompt.
    // If it did not (dumb-terminal fallback), the after-cooked check is vacuous,
    // so fail loudly rather than pass on nothing.
    assert_eq!(
        r.before,
        (0, 0),
        "[{label}] tty was not RAW at the iex prompt (ECHO,ICANON={:?}); the \
         restore check would be meaningless. Did the shell reach raw mode?",
        r.before
    );
    // The fix: on exit the VM restores the initial COOKED mode (ECHO + ICANON).
    assert_eq!(
        r.after,
        (1, 1),
        "[{label}] terminal left in RAW mode after VM exit (ECHO,ICANON={:?}); \
         expected cooked (1,1). The exit path skipped the tty restore -- typed \
         chars would not echo until a manual `reset`.",
        r.after
    );
}

/// Regression: exiting an interactive session must leave the terminal in cooked
/// mode, mirroring OTP's `sys_tty_reset` (`erts/emulator/sys/unix/sys.c`), which
/// restores `erl_sys_initial_tty_mode` before EVERY `exit()`. DREAM's exit paths
/// call `std::process::exit`, which skips `ShellState`'s `Drop`/`force_close`
/// tty-restore, so without an explicit restore the tty is stranded in raw mode.
///
/// Covers the break-menu `a` (abort), Ctrl+D, and an in-shell `System.halt()`
/// (the `erlang:halt` BIF path). Each must return the tty to ECHO + ICANON.
#[test]
fn exit_paths_restore_cooked_tty() {
    let (Some(_otp_root), Some(_otp_iex), Some(py)) = (mise_otp_root(), otp_iex(), python3())
    else {
        eprintln!(
            "skip: exit_paths_restore_cooked_tty needs the mise-pinned OTP 29.0.1 + Elixir + \
             python3 (run `mise install`)"
        );
        return;
    };

    let dir = tempdir("ttyrestore");
    let driver = write_tty_restore_driver(&dir);

    // Break menu `a` (abort): Ctrl+C raises the menu, `a` halts the VM.
    let break_a = capture_tty_restore(&py, &driver, &dream_bin(), &dir, "03", "61")
        .expect("DREAM iex produced no tty-restore lines for break-`a` (no prompt?)");
    assert_cooked_after_exit("break a-abort", &break_a);

    // Ctrl+D at the break menu: EOF-style exit.
    let ctrl_d = capture_tty_restore(&py, &driver, &dream_bin(), &dir, "03", "04")
        .expect("DREAM iex produced no tty-restore lines for Ctrl+D (no prompt?)");
    assert_cooked_after_exit("break ctrl-D", &ctrl_d);

    // In-shell `System.halt()` -- the `erlang:halt` BIF exit path (no break menu).
    let halt_hex: String = "System.halt()\r"
        .bytes()
        .map(|b| format!("{b:02x}"))
        .collect();
    let halt = capture_tty_restore(&py, &driver, &dream_bin(), &dir, "", &halt_hex)
        .expect("DREAM iex produced no tty-restore lines for System.halt() (no prompt?)");
    assert_cooked_after_exit("System.halt()", &halt);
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

    /// Decode a hex string (even length, lowercase or upper) into bytes.
    /// Non-hex / odd input yields an empty vec -- the test then fails on the
    /// missing version line with the raw output in the message.
    pub fn decode(s: &str) -> Vec<u8> {
        if !s.len().is_multiple_of(2) {
            return Vec::new();
        }
        let mut out = Vec::with_capacity(s.len() / 2);
        let b = s.as_bytes();
        let nib = |c: u8| -> Option<u8> {
            match c {
                b'0'..=b'9' => Some(c - b'0'),
                b'a'..=b'f' => Some(c - b'a' + 10),
                b'A'..=b'F' => Some(c - b'A' + 10),
                _ => None,
            }
        };
        let mut i = 0;
        while i < b.len() {
            match (nib(b[i]), nib(b[i + 1])) {
                (Some(hi), Some(lo)) => out.push((hi << 4) | lo),
                _ => return Vec::new(),
            }
            i += 2;
        }
        out
    }
}
