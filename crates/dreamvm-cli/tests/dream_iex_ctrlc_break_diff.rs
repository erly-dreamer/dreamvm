//! Differential regression for the interactive `iex` Ctrl+C ERTS BREAK menu.
//!
//! Pressing Ctrl+C at the `iex` prompt should raise the ERTS break handler
//! menu:
//!
//! ```text
//! BREAK: (a)bort (A)bort with dump (c)ontinue (p)roc info (i)nfo
//!        (l)oaded (v)ersion (k)ill (D)b-tables (d)istribution
//! ```
//!
//! Here `a` halts the VM and `c` continues. OTP routes SIGINT to the ERTS
//! break handler (`erts/emulator/beam/break.c::do_break`), not to the shell
//! process. DREAM instead delivered an `interrupted` EXIT to the shell evaluator
//! (`** (EXIT) interrupted`), left the VM running, and read subsequent keys as
//! code -- so the user could not abort/exit the shell.
//!
//! Root cause: DREAM's `prim_tty:tty_init/2` applied `cfmakeraw()`, which clears
//! `ISIG`. With `ISIG` off, the kernel never generates SIGINT for Ctrl+C; the
//! `0x03` byte flowed to OTP's `user_drv` as ordinary data, whose
//! `contains_ctrl_g_or_ctrl_c/1` clause fired `exit(current_group, interrupt)`.
//! OTP's `tty_set_nif` (`prim_tty_nif.c`) does not `cfmakeraw`: it clears only
//! `ISTRIP`/`ICRNL`/`ICANON`/`ECHO`/`OPOST` and leaves `ISIG` ON, so the kernel
//! delivers SIGINT and the ERTS C-level handler renders the break menu.
//!
//! The fix (a) matches OTP's termios mask (leave `ISIG` on) so Ctrl+C generates
//! SIGINT, and (b) installs an ERTS break handler in the interactive-shell path
//! that renders the menu, reads ONE key, and dispatches `a`=halt / `c`=continue
//! / the info keys.
//!
//! This is a BYTE-LEVEL differential over a real PTY. The PTY plumbing lives in
//! an embedded Python `pty` driver. Forking with a controlling terminal needs
//! `unsafe` in Rust, which this crate forbids (ADR 0009), so the test uses the
//! Python 3 selected by `PYTHON3` or `PATH`. Hard wall-clock caps wrap every
//! spawn so a hung shell cannot wedge the test.

use std::ffi::{OsStr, OsString};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

mod support;

use support::{dream_bin, elixir_root, otp_root, python3, tempdir, tool_bin, toolchains_path};

struct PtyDependencies {
    otp_root: PathBuf,
    iex: PathBuf,
    python: PathBuf,
    reference_path: OsString,
}

fn dependencies() -> Option<PtyDependencies> {
    let otp_root = otp_root()?;
    let elixir_root = elixir_root()?;
    let python = python3()?;
    let iex = tool_bin(&elixir_root, "iex");
    let reference_path = toolchains_path(&[&otp_root, &elixir_root]);
    Some(PtyDependencies {
        otp_root,
        iex,
        python,
        reference_path,
    })
}

/// A self-contained PTY driver: boot `iex` over a pty, wait for the first
/// prompt, send Ctrl+C (`\x03`), capture the response, then send `a` (abort)
/// and report whether the child halted. Output lines:
///   `MENU_HEX=<hex>`  -- bytes written in response to the first Ctrl+C
///   `HALTED=<0|1>`    -- 1 if the child process exited after the `a` key
/// Hard wall-clock caps everywhere so the harness itself can never hang.
const PTY_DRIVER: &str = r#"
import os, sys, pty, select, time, signal, errno
CHECK_HALT = sys.argv[1] == "1"
CMD = sys.argv[2:]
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
def drain(t, until=None, stop_on_exit=False):
    got = b""; dl = time.time() + t
    while time.time() < dl:
        if time.time() - start > HARD_CAP: break
        wait = 0.05 if (until is not None and until in got) else 0.1
        r,_,_ = select.select([fd], [], [], wait)
        if fd in r:
            try: ch = os.read(fd, 8192)
            except OSError as e:
                if e.errno == errno.EIO: break
                raise
            if not ch: break
            got += ch
        else:
            if until is not None and until in got: break
            if stop_on_exit and not alive(): break
    return got
def kill():
    try: os.kill(pid, signal.SIGKILL); os.waitpid(pid, 0)
    except OSError: pass
buf = b""
dl = start + PROMPT_WAIT
while b"iex(1)>" not in buf:
    if time.time() > dl or time.time() - start > HARD_CAP:
        sys.stderr.write("NO_PROMPT\n"); kill(); sys.exit(2)
    buf += drain(1.0, until=b"iex(1)>")
# First Ctrl+C: should raise the BREAK menu.
os.write(fd, b"\x03")
menu = drain(10.0, until=b"(d)istribution")
halted = 0
if CHECK_HALT:
    # Then 'a' (abort) at the menu: should HALT the VM.
    try:
        os.write(fd, b"a\r")
    except OSError:
        pass
    drain(10.0, stop_on_exit=True)
    for _ in range(20):
        if not alive():
            halted = 1
            break
        time.sleep(0.1)
kill()
sys.stdout.write("MENU_HEX=" + menu.hex() + "\n")
sys.stdout.write("HALTED=" + str(halted) + "\n")
"#;

/// Parse the driver's single `HALTED=` report strictly: exactly one field,
/// and it must be `0` or `1`, so a malformed or duplicated report fails
/// loudly instead of silently reading as "did not halt".
fn parse_halted(stdout: &str) -> bool {
    let fields: Vec<&str> = stdout
        .lines()
        .filter_map(|l| l.strip_prefix("HALTED="))
        .collect();
    assert_eq!(
        fields.len(),
        1,
        "driver must report exactly one HALTED= field: {stdout}"
    );
    match fields[0] {
        "0" => false,
        "1" => true,
        other => panic!("invalid HALTED value {other:?}: {stdout}"),
    }
}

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
    check_halt: bool,
    dir: &Path,
    reference_path: &OsStr,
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

    let out = support::output_bounded(
        Command::new(py)
            .arg(driver)
            .arg(if check_halt { "1" } else { "0" })
            .arg(&target)
            .env("PATH", reference_path)
            .env("RUST_LOG", "off")
            // Keep signal delivery and output ordering deterministic. OTP ignores
            // DREAMVM_SCHEDULERS.
            .env("DREAMVM_SCHEDULERS", "1"),
        Duration::from_secs(130),
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    let menu_hex = stdout
        .lines()
        .find_map(|l| l.strip_prefix("MENU_HEX=").map(str::to_owned))?;
    let halted = parse_halted(&stdout);
    Some(CtrlcResult { menu_hex, halted })
}

/// The break-menu fix, end to end. After Ctrl+C at the `iex` prompt, DREAM must
/// render the ERTS BREAK menu. This test compares a fragment of the menu
/// text (the load-bearing prefix; the full two-line render depends on terminal
/// wrapping) against the OTP oracle's bytes, and `a` must halt DREAM's VM.
/// OTP's own post-menu `a` is not asserted over this harness (see the PTY
/// note below). Pre-fix DREAM emitted `** (EXIT) interrupted` and stayed alive.
///
/// This test boots both the OTP oracle and DREAM over controlling PTYs. DREAM's
/// interpreted IEx startup is CPU-heavy enough that full-workspace contention
/// can exhaust the driver's wall-clock budget. Keep it out of parallel nextest;
/// `just compat-cli` and preflight run it serially so the release gate remains
/// mandatory. The five single-DREAM sibling tests stay in the ordinary suite.
#[test]
#[ignore = "serial compatibility gate: two CPU-heavy controlling-PTY IEx boots"]
fn iex_ctrlc_raises_break_menu_and_a_halts() {
    let Some(deps) = dependencies() else {
        return;
    };

    let dir = tempdir("break");
    let driver = dir.join("pty_driver.py");
    let mut f = std::fs::File::create(&driver).expect("write pty driver");
    f.write_all(PTY_DRIVER.as_bytes())
        .expect("write driver body");
    drop(f);

    // OTP oracle: render the menu (OTP's unpaused `user_drv` reader races `a`
    // in `pty.fork()`, as documented below, so skip the post-menu `a` wait here).
    let otp = capture_ctrlc(
        &deps.python,
        &driver,
        &deps.iex,
        false,
        false,
        &dir,
        &deps.reference_path,
    )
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
    let dream = capture_ctrlc(
        &deps.python,
        &driver,
        &dream_bin(),
        true,
        true,
        &dir,
        &deps.reference_path,
    )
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
/// the prompt, raise the BREAK menu (Ctrl+C), require the menu render before
/// pressing any key, press `v`, and capture the bytes the handler writes in
/// response. Then halt cleanly (Ctrl+C + `a`) so no child is left running.
/// Output line:
///   `VOUT_HEX=<hex>`  -- bytes written in response to the `v` key.
const PTY_DRIVER_VKEY: &str = r#"
import os, sys, pty, re, select, time, signal, errno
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
def drain(t, until=None, stop_on_exit=False):
    got = b""; dl = time.time() + t
    while time.time() < dl:
        if time.time() - start > HARD_CAP: break
        matched = (until(got) if callable(until) else (until in got)) if until is not None else False
        wait = 0.05 if matched else 0.1
        r,_,_ = select.select([fd], [], [], wait)
        if fd in r:
            try: ch = os.read(fd, 8192)
            except OSError as e:
                if e.errno == errno.EIO: break
                raise
            if not ch: break
            got += ch
        else:
            if matched: break
            if stop_on_exit and not alive(): break
    return got
VERSION_LINE = re.compile(rb"Erlang \(BEAM\) emulator version [^\r\n]*\r?\n")
def has_version_line(b):
    return VERSION_LINE.search(b) is not None
def kill():
    try: os.kill(pid, signal.SIGKILL); os.waitpid(pid, 0)
    except OSError: pass
buf = b""
dl = start + PROMPT_WAIT
while b"iex(1)>" not in buf:
    if time.time() > dl or time.time() - start > HARD_CAP:
        sys.stderr.write("NO_PROMPT\n"); kill(); sys.exit(2)
    buf += drain(1.0, until=b"iex(1)>")
# Ctrl+C: raise the BREAK menu. The render must actually appear before any
# key is sent: without this guard a lost menu sends `v` to the ordinary
# IEx prompt and the fixture measures shell errors instead of the handler.
os.write(fd, b"\x03")
menu = drain(10.0, until=b"(d)istribution")
if b"BREAK: (a)bort" not in menu:
    sys.stderr.write("NO_BREAK_MENU\n"); kill(); sys.exit(3)
# 'v': print the emulator version.
os.write(fd, b"v\r")
vout = drain(10.0, until=has_version_line)
# Clean shutdown: Ctrl+C then 'a' (abort) so no child is left running.
try:
    os.write(fd, b"\x03"); drain(5.0, until=b"(d)istribution"); os.write(fd, b"a\r")
except OSError:
    pass
drain(6.0, stop_on_exit=True)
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
    reference_path: &OsStr,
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

    let out = support::output_bounded(
        Command::new(py)
            .arg(driver)
            .arg(&target)
            .env("PATH", reference_path)
            .env("RUST_LOG", "off")
            .env("DREAMVM_SCHEDULERS", "1"),
        Duration::from_secs(130),
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    let vhex = stdout
        .lines()
        .find_map(|l| l.strip_prefix("VOUT_HEX=").map(str::to_owned))?;
    Some(hex::decode(&vhex))
}

/// OTP's authoritative ERTS version (`erlang:system_info(version)`), captured
/// from the reference `erl` non-interactively. This is the exact `ERLANG_VERSION`
/// that `break.c::do_break`'s `case 'v'` prints, so it is the oracle for the
/// version DREAM's BREAK-menu `v` key must render.
fn otp_system_info_version(otp_root: &Path, reference_path: &OsStr) -> Option<String> {
    let erl = tool_bin(otp_root, "erl");
    let out = Command::new(&erl)
        .arg("-noshell")
        .arg("-eval")
        .arg("io:format(\"~s\", [erlang:system_info(version)]), halt().")
        .env("PATH", reference_path)
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
        .filter(|s| !s.is_empty())
}

/// The BREAK-menu `(v)ersion` info key. After Ctrl+C raises the menu, pressing
/// `v` must print the complete line `Erlang (BEAM) emulator version <ERTS_VSN>`
/// terminated by a newline, matching `erts/emulator/beam/break.c::do_break`
/// (`EMULATOR` is `"BEAM"`, `ERLANG_VERSION` is the ERTS version =
/// `system_info(version)`). What the menu does after printing (return to the
/// shell or re-arm) is not observed by this fixture.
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
    let Some(deps) = dependencies() else {
        return;
    };

    let otp_version = otp_system_info_version(&deps.otp_root, &deps.reference_path)
        .expect("OTP erl did not report system_info(version) (oracle failed)");
    let expected_line = format!("Erlang (BEAM) emulator version {otp_version}");

    let dir = tempdir("vkey");
    let driver = dir.join("pty_driver_v.py");
    let mut f = std::fs::File::create(&driver).expect("write v pty driver");
    f.write_all(PTY_DRIVER_VKEY.as_bytes())
        .expect("write v driver body");
    drop(f);

    let vout = capture_vkey(
        &deps.python,
        &driver,
        &dream_bin(),
        true,
        &dir,
        &deps.reference_path,
    )
    .expect("DREAM iex produced no VOUT_HEX line (failed to reach a prompt)");
    let vout_str = String::from_utf8_lossy(&vout);

    // The full record, as a complete line: some line in the capture must be
    // exactly the version line, so a version-bearing fragment of other
    // output (a boot banner, an echoed key) cannot satisfy it. `.lines()`
    // makes the newline boundary part of the match; CRs on the wire are
    // line-ending artifacts (the handler's own CR plus the pty's ONLCR
    // translation of LF), so only a line's trailing CR is trimmed.
    let version_line_seen = vout_str
        .lines()
        .any(|line| line.strip_suffix('\r').unwrap_or(line) == expected_line);
    assert!(
        version_line_seen,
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
def drain(t, until=None, stop_on_exit=False):
    got = b""; dl = time.time() + t
    while time.time() < dl:
        if time.time() - start > HARD_CAP: break
        wait = 0.05 if (until is not None and until in got) else 0.1
        r,_,_ = select.select([fd], [], [], wait)
        if fd in r:
            try: ch = os.read(fd, 8192)
            except OSError as e:
                if e.errno == errno.EIO: break
                raise
            if not ch: break
            got += ch
        else:
            if until is not None and until in got: break
            if stop_on_exit and not alive(): break
    return got
def kill():
    try: os.kill(pid, signal.SIGKILL); os.waitpid(pid, 0)
    except OSError: pass
buf = b""
dl = start + PROMPT_WAIT
while b"iex(1)>" not in buf:
    if time.time() > dl or time.time() - start > HARD_CAP:
        sys.stderr.write("NO_PROMPT\n"); kill(); sys.exit(2)
    buf += drain(1.0, until=b"iex(1)>")
# Ctrl+C: raise the BREAK menu. The render must actually appear before any
# key is sent (same guard as the version driver).
os.write(fd, b"\x03")
menu = drain(10.0, until=b"(d)istribution")
if b"BREAK: (a)bort" not in menu:
    sys.stderr.write("NO_BREAK_MENU\n"); kill(); sys.exit(3)
# 'l': dump loaded modules, returning to the shell.
os.write(fd, b"l\r")
lout = drain(10.0, until=b"Old code:")
# Clean shutdown: Ctrl+C then 'a' (abort) so no child is left running.
try:
    os.write(fd, b"\x03"); drain(5.0, until=b"(d)istribution"); os.write(fd, b"a\r")
except OSError:
    pass
drain(6.0, stop_on_exit=True)
kill()
sys.stdout.write("LOUT_HEX=" + lout.hex() + "\n")
"#;

/// Run the `l`-key PTY driver and return the bytes the handler wrote.
fn capture_lkey(
    py: &Path,
    driver: &Path,
    bin: &Path,
    dir: &Path,
    reference_path: &OsStr,
) -> Option<Vec<u8>> {
    let link = dir.join("iex");
    let _ = std::fs::remove_file(&link);
    #[cfg(unix)]
    std::os::unix::fs::symlink(bin, &link).expect("symlink iex");

    let out = support::output_bounded(
        Command::new(py)
            .arg(driver)
            .arg(&link)
            .env("PATH", reference_path)
            .env("RUST_LOG", "off")
            .env("DREAMVM_SCHEDULERS", "1"),
        Duration::from_secs(130),
    );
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
    let Some(deps) = dependencies() else {
        return;
    };

    let dir = tempdir("lkey");
    let driver = dir.join("pty_driver_l.py");
    let mut f = std::fs::File::create(&driver).expect("write l pty driver");
    f.write_all(PTY_DRIVER_LKEY.as_bytes())
        .expect("write l driver body");
    drop(f);

    let lout = capture_lkey(
        &deps.python,
        &driver,
        &dream_bin(),
        &dir,
        &deps.reference_path,
    )
    .expect("DREAM iex produced no LOUT_HEX line (failed to reach a prompt)");
    let lout_str = String::from_utf8_lossy(&lout);

    assert!(
        lout_str.contains("Current code:") && lout_str.contains("Old code:"),
        "DREAM BREAK-menu `l` did not render the OTP loaded-module header.\n\
         --- DREAM `l` output ---\n{lout_str}\n--- raw bytes ---\n{lout:?}"
    );
    assert!(
        lout_str
            .matches("(instruction + literal storage, estimate)")
            .count()
            == 2,
        "both code totals come from the same DREAM storage estimate and must \
         each carry that label.\n\
         --- DREAM `l` output ---\n{lout_str}"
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
def drain(t, until=None, stop_on_exit=False):
    got = b""; dl = time.time() + t
    while time.time() < dl:
        if time.time() - start > HARD_CAP: break
        wait = 0.05 if (until is not None and until in got) else 0.1
        r,_,_ = select.select([fd], [], [], wait)
        if fd in r:
            try: ch = os.read(fd, 8192)
            except OSError as e:
                if e.errno == errno.EIO: break
                raise
            if not ch: break
            got += ch
        else:
            if until is not None and until in got: break
            if stop_on_exit and not alive(): break
    return got
def kill():
    try: os.kill(pid, signal.SIGKILL); os.waitpid(pid, 0)
    except OSError: pass
buf = b""
dl = start + PROMPT_WAIT
while b"iex(1)>" not in buf:
    if time.time() > dl or time.time() - start > HARD_CAP:
        sys.stderr.write("NO_PROMPT\n"); kill(); sys.exit(2)
    buf += drain(1.0, until=b"iex(1)>")
# Raise the BREAK menu, drain the render.
os.write(fd, b"\x03")
drain(10.0, until=b"(d)istribution")
# Send the control-path exit input under test.
try:
    os.write(fd, AFTER)
except OSError:
    pass
drain(10.0, stop_on_exit=True)
halted = 0
for _ in range(20):
    if not alive():
        halted = 1
        break
    time.sleep(0.1)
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
    reference_path: &OsStr,
) -> Option<bool> {
    let link = dir.join("iex");
    let _ = std::fs::remove_file(&link);
    #[cfg(unix)]
    std::os::unix::fs::symlink(bin, &link).expect("symlink iex");

    let out = support::output_bounded(
        Command::new(py)
            .arg(driver)
            .arg(after_hex)
            .arg(&link)
            .env("PATH", reference_path)
            .env("RUST_LOG", "off")
            .env("DREAMVM_SCHEDULERS", "1"),
        Duration::from_secs(130),
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    let halted = parse_halted(&stdout);
    Some(halted)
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
    let Some(deps) = dependencies() else {
        return;
    };
    let dir = tempdir("ctrld");
    let driver = write_exit_driver(&dir);
    let halted = capture_exit_probe(
        &deps.python,
        &driver,
        &dream_bin(),
        &dir,
        "04",
        &deps.reference_path,
    )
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
    let Some(deps) = dependencies() else {
        return;
    };
    let dir = tempdir("ctrlc2");
    let driver = write_exit_driver(&dir);
    let halted = capture_exit_probe(
        &deps.python,
        &driver,
        &dream_bin(),
        &dir,
        "03",
        &deps.reference_path,
    )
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
def drain(t, until=None, stop_on_exit=False):
    got = b""; dl = time.time() + t
    while time.time() < dl:
        if time.time() - start > HARD_CAP: break
        wait = 0.05 if (until is not None and until in got) else 0.1
        r,_,_ = select.select([fd], [], [], wait)
        if fd in r:
            try: ch = os.read(fd, 8192)
            except OSError as e:
                if e.errno == errno.EIO: break
                raise
            if not ch: break
            got += ch
        else:
            if until is not None and until in got: break
            if stop_on_exit and not alive(): break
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
    buf += drain(1.0, until=b"iex(1)>")
before = mode()
# Raise (e.g. the BREAK menu), then send the exit input under test.
if RAISE:
    os.write(fd, RAISE)
    drain(10.0, until=b"(d)istribution")
try:
    os.write(fd, EXIT)
except OSError:
    pass
drain(10.0, stop_on_exit=True)
halted = 0
for _ in range(25):
    if not alive():
        halted = 1
        break
    time.sleep(0.1)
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
    reference_path: &OsStr,
) -> Option<TtyRestoreResult> {
    let link = dir.join("iex");
    let _ = std::fs::remove_file(&link);
    #[cfg(unix)]
    std::os::unix::fs::symlink(bin, &link).expect("symlink iex");

    let out = support::output_bounded(
        Command::new(py)
            .arg(driver)
            .arg(raise_hex)
            .arg(exit_hex)
            .arg(&link)
            .env("PATH", reference_path)
            .env("RUST_LOG", "off")
            .env("DREAMVM_SCHEDULERS", "1"),
        Duration::from_secs(130),
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    let parse_pair = |prefix: &str| -> Option<(i32, i32)> {
        let v = stdout.lines().find_map(|l| l.strip_prefix(prefix))?;
        let (a, b) = v.split_once(',')?;
        Some((a.trim().parse().ok()?, b.trim().parse().ok()?))
    };
    let before = parse_pair("BEFORE=")?;
    let after = parse_pair("AFTER=")?;
    let halted = parse_halted(&stdout);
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
    let Some(deps) = dependencies() else {
        return;
    };

    let dir = tempdir("ttyrestore");
    let driver = write_tty_restore_driver(&dir);

    // Break menu `a` (abort): Ctrl+C raises the menu, `a` halts the VM.
    let break_a = capture_tty_restore(
        &deps.python,
        &driver,
        &dream_bin(),
        &dir,
        "03",
        "610d",
        &deps.reference_path,
    )
    .expect("DREAM iex produced no tty-restore lines for break-`a` (no prompt?)");
    assert_cooked_after_exit("break a-abort", &break_a);

    // Ctrl+D at the break menu: EOF-style exit.
    let ctrl_d = capture_tty_restore(
        &deps.python,
        &driver,
        &dream_bin(),
        &dir,
        "03",
        "04",
        &deps.reference_path,
    )
    .expect("DREAM iex produced no tty-restore lines for Ctrl+D (no prompt?)");
    assert_cooked_after_exit("break ctrl-D", &ctrl_d);

    // In-shell `System.halt()` -- the `erlang:halt` BIF exit path (no break menu).
    let halt_hex: String = "System.halt()\r"
        .bytes()
        .map(|b| format!("{b:02x}"))
        .collect();
    let halt = capture_tty_restore(
        &deps.python,
        &driver,
        &dream_bin(),
        &dir,
        "",
        &halt_hex,
        &deps.reference_path,
    )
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
