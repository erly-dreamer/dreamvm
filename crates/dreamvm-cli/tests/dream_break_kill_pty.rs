//! Real-PTY behavioural test for the ERTS break-menu interactive `(k)ill`
//! process-killer sub-loop (`erts/emulator/beam/break.c::process_killer`).
//!
//! OTP's `k` at the break menu prints "Process Information", then walks the
//! process table newest-first and, per process, prints its `print_process_info`
//! block followed by the `(k)ill (n)ext (r)eturn:` prompt, reading ONE key:
//! `k` sends a `kill` exit signal (from init) and advances, `n` advances,
//! anything else returns to the shell. DREAM drives that same interactive
//! sub-loop from the SIGINT/break handler over the tty
//! (`daemon_cmd::run_process_killer`), routing each kill back to the scheduler
//! (`SubstrateQuery::KillProcess`).
//!
//! This is a BEHAVIOURAL test, not a byte-differential: the break `k` killer
//! walks the whole live process table, which is legitimately different between
//! DREAM and C BEAM (different system processes, pids, current-functions). So a
//! byte-for-byte diff against OTP would be meaningless; the faithful proof is
//! that the interactive protocol WORKS -- the operator can navigate the list
//! and kill a specific process, and that process is dead afterwards.
//!
//! Flow, all over a real PTY:
//!   1. Boot `dreamvm erl` (single scheduler for deterministic emission).
//!   2. `Victim = spawn(fun() -> receive after infinity -> ok end end).`
//!   3. `is_process_alive(Victim).` -> `true` (precondition).
//!   4. Ctrl+C -> the BREAK menu -> `k` -> the killer sub-loop.
//!   5. Per `(k)ill (n)ext (r)eturn:` prompt, parse the shown `=proc:` pid; press
//!      `n` until it is the victim, then `k` (kill) then `r` (return).
//!   6. `is_process_alive(Victim).` -> `false` (the kill took effect + the menu
//!      returned to a usable shell).
//!
//! The PTY plumbing is an embedded Python `pty` driver (forking with a
//! controlling terminal needs `unsafe` in Rust, forbidden by ADR 0009; Python is
//! mise-pinned). The driver parses the tty stream and emits plain status tokens
//! so the Rust side asserts on words, not raw bytes. Hard wall-clock caps wrap
//! every step so a wedged shell cannot hang the test. Skips cleanly where
//! `/dev/ptmx`, python3, or the pinned OTP is unavailable.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;

fn mise_otp_root() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    let root = Path::new(&home).join(".local/share/mise/installs/erlang/29.0.1");
    root.is_dir().then_some(root)
}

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

fn have_ptmx() -> bool {
    Path::new("/dev/ptmx").exists()
}

fn tempdir() -> PathBuf {
    let mut p = std::env::temp_dir();
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    p.push(format!("dream-break-kill-{}-{nanos}", std::process::id()));
    std::fs::create_dir_all(&p).expect("create tempdir");
    p
}

fn deps() -> Option<PathBuf> {
    let (Some(_root), Some(py)) = (mise_otp_root(), python3()) else {
        eprintln!(
            "skip: break-kill pty test needs the mise-pinned OTP 29.0.1 + python3 \
             (run `mise install`)"
        );
        return None;
    };
    if !have_ptmx() {
        eprintln!("skip: break-kill pty test needs /dev/ptmx (no PTY in this sandbox)");
        return None;
    }
    Some(py)
}

/// Pull a `KEY=<value>` line out of the driver's stdout.
fn line_value(stdout: &str, key: &str) -> Option<String> {
    let prefix = format!("{key}=");
    stdout
        .lines()
        .find_map(|l| l.strip_prefix(&prefix).map(str::to_owned))
}

/// The embedded PTY driver. Drives the full break-`k` navigate-and-kill flow and
/// emits plain status tokens (`VICTIM`, `ALIVE_BEFORE`, `MENU_OK`, `KILLED`,
/// `ALIVE_AFTER`) parsed from the tty stream.
///
/// Pid matching is by the numeric ID field: the shell prints a local pid as
/// `<0.ID.0>`, while the break dump renders it with the full node name
/// (`<nonode@nohost.ID.0>`) -- same ID, different node rendering -- so the driver
/// compares the middle number, not the whole text.
const PTY_DRIVER: &str = r#"
import os, sys, pty, select, time, errno, re
CMD = sys.argv[1:]
HARD_CAP = 45.0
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
def waitfor(marker, t):
    buf = b""; dl = time.time() + t
    while marker not in buf:
        if time.time() > dl or time.time() - start > HARD_CAP: break
        buf += drain(0.5)
    return buf
def kill_child():
    try: os.kill(pid, 9)
    except OSError: pass
def alive_token(b):
    s = b.decode('utf-8', 'replace')
    # The last is_process_alive result printed on its own line.
    if re.search(r"\btrue\b", s) and "false" not in s: return "true"
    if re.search(r"\bfalse\b", s): return "false"
    return "?"
if b"1>" not in waitfor(b"1>", 30):
    sys.stderr.write("NO_PROMPT\n"); kill_child(); sys.exit(2)
# Spawn the victim + capture its pid id (the <0.ID.0> middle field).
os.write(fd, b"Victim = spawn(fun() -> receive after infinity -> ok end end).\r")
time.sleep(0.4); ev = drain(2.0)
m = re.search(rb"<0\.(\d+)\.0>", ev)
victim = m.group(1).decode() if m else "?"
sys.stdout.write("VICTIM=%s\n" % victim)
# Alive before.
os.write(fd, b"is_process_alive(Victim).\r"); time.sleep(0.4)
sys.stdout.write("ALIVE_BEFORE=%s\n" % alive_token(drain(2.0)))
# Ctrl+C -> BREAK menu -> k -> killer sub-loop.
os.write(fd, b"\x03"); time.sleep(0.3)
menu = drain(2.0)
sys.stdout.write("MENU_OK=%d\n" % (1 if (b"BREAK:" in menu and b"(k)ill" in menu) else 0))
os.write(fd, b"k"); time.sleep(0.3)
killed = False; steps = 0
while steps < 60 and not killed:
    steps += 1
    # The scheduler answers the initial process-list query asynchronously. A
    # fixed read window races that reply under a busy full-suite run, so wait
    # for the actual per-process prompt within the test's hard deadline.
    block = waitfor(b"(k)ill (n)ext (r)eturn:", 10.0)
    if b"(k)ill" not in block:
        os.write(fd, b"r"); break            # list ended: return to shell
    ids = re.findall(rb"=proc:<[^.>]*\.(\d+)\.\d+>", block)
    shown = ids[-1].decode() if ids else None
    if shown == victim:
        os.write(fd, b"k"); time.sleep(0.3); killed = True
        drain(1.0); os.write(fd, b"r"); time.sleep(0.3)
    else:
        os.write(fd, b"n"); time.sleep(0.2)
sys.stdout.write("KILLED=%d\n" % (1 if killed else 0))
drain(1.0)
# Alive after: the victim must be dead and the shell usable again.
os.write(fd, b"is_process_alive(Victim).\r"); time.sleep(0.5)
sys.stdout.write("ALIVE_AFTER=%s\n" % alive_token(drain(2.0)))
try:
    os.write(fd, b"halt().\r"); drain(0.5)
except OSError:
    pass
kill_child()
"#;

fn run_driver(py: &Path, dir: &Path) -> String {
    let driver = dir.join("break_kill_driver.py");
    let mut f = std::fs::File::create(&driver).expect("write pty driver");
    f.write_all(PTY_DRIVER.as_bytes())
        .expect("write driver body");
    drop(f);

    let out = Command::new("timeout")
        .arg("90")
        .arg(py)
        .arg(&driver)
        .arg(dream_bin())
        .arg("erl")
        // `+S 1` / `DREAM_SCHEDULERS=1`: single scheduler so emission is
        // deterministic and the process listing is stable across the walk.
        .arg("+S")
        .arg("1")
        .env("PATH", pinned_path())
        .env("RUST_LOG", "off")
        .env("DREAM_SCHEDULERS", "1")
        .output()
        .expect("spawn pty driver");
    String::from_utf8_lossy(&out.stdout).into_owned()
}

/// The interactive break-menu `(k)ill` sub-loop, end to end over a real PTY:
/// navigate the live process list and kill a specific spawned process, then
/// confirm it is dead and the shell is usable again.
#[test]
fn break_menu_k_kills_a_navigated_process() {
    let Some(py) = deps() else {
        return;
    };
    let dir = tempdir();
    let out = run_driver(&py, &dir);

    let victim = line_value(&out, "VICTIM")
        .filter(|v| v != "?")
        .unwrap_or_else(|| panic!("driver never captured the victim pid; stdout:\n{out}"));

    // Precondition: the victim was alive before the kill (so the test is not
    // vacuously killing a dead process).
    assert_eq!(
        line_value(&out, "ALIVE_BEFORE").as_deref(),
        Some("true"),
        "victim <0.{victim}.0> must be alive before the kill; stdout:\n{out}"
    );

    // The Ctrl+C actually raised the ERTS break menu (not, e.g., an `interrupted`
    // exit to the shell) -- otherwise `k` would never reach the killer.
    assert_eq!(
        line_value(&out, "MENU_OK").as_deref(),
        Some("1"),
        "Ctrl+C must raise the BREAK menu listing (k)ill; stdout:\n{out}"
    );

    // The driver navigated to the victim and pressed `k`.
    assert_eq!(
        line_value(&out, "KILLED").as_deref(),
        Some("1"),
        "the killer sub-loop must have navigated to the victim and killed it; stdout:\n{out}"
    );

    // The kill took effect AND the menu returned to a usable shell.
    assert_eq!(
        line_value(&out, "ALIVE_AFTER").as_deref(),
        Some("false"),
        "victim <0.{victim}.0> must be DEAD after the break-menu kill, and the shell \
         must be usable again to observe it; stdout:\n{out}"
    );
}
