//! Real-PTY end-to-end tests for both DREAM `erl -remsh` roles.
//!
//! A pinned OTP `erl` client connects to a named DREAM node and drives the
//! remote shell through a real pseudoterminal. The test covers prompt startup,
//! evaluation, and history recall. A second test connects both OTP's `erl` and
//! DREAM's `erl` to the same OTP target and compares the observed behavior.
//!
//! Both nodes use a dedicated `epmd` port. DREAM runs as a named `-noshell`
//! target; the OTP client runs `erl -remsh` under the PTY driver.
//!
//! Reaching the prompt also verifies that `net_kernel:get_net_ticktime/0`
//! returns the positive seconds value expected by `user_drv`. Tab completion is
//! outside this test: the target's code-documentation cache does not yet satisfy
//! `edlin_expand`, and that gap is tracked separately.
//!
//! The PTY plumbing is an embedded Python `pty` driver, keeping the `unsafe`
//! fork-and-controlling-terminal setup outside the Rust test crate. The driver
//! parses the terminal stream and emits plain status tokens.
//! Hard wall-clock caps wrap every step. Skips cleanly where `/dev/ptmx`,
//! python3, or the pinned OTP is unavailable.

use std::io::Write;
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

fn mise_otp_root() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    let root = Path::new(&home).join(".local/share/mise/installs/erlang/29.0.1");
    root.is_dir().then_some(root)
}

fn otp_erl() -> Option<PathBuf> {
    let p = mise_otp_root()?.join("bin/erl");
    p.is_file().then_some(p)
}

fn otp_epmd() -> Option<PathBuf> {
    let p = mise_otp_root()?.join("bin/epmd");
    p.is_file().then_some(p)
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

fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0")
        .expect("bind ephemeral port")
        .local_addr()
        .expect("local_addr")
        .port()
}

fn tempdir() -> PathBuf {
    let mut p = std::env::temp_dir();
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    p.push(format!("dream-remsh-{}-{nanos}", std::process::id()));
    std::fs::create_dir_all(&p).expect("create tempdir");
    p
}

/// A child process killed (SIGTERM, then SIGKILL) on drop.
struct ChildGuard(Option<Child>);

impl Drop for ChildGuard {
    fn drop(&mut self) {
        if let Some(mut child) = self.0.take() {
            let _ = Command::new("kill")
                .arg("-TERM")
                .arg(child.id().to_string())
                .status();
            let deadline = Instant::now() + Duration::from_millis(800);
            loop {
                match child.try_wait() {
                    Ok(Some(_)) => return,
                    Ok(None) if Instant::now() < deadline => {
                        std::thread::sleep(Duration::from_millis(20));
                    }
                    _ => break,
                }
            }
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

fn line_value(stdout: &str, key: &str) -> Option<String> {
    let prefix = format!("{key}=");
    stdout
        .lines()
        .find_map(|l| l.strip_prefix(&prefix).map(str::to_owned))
}

/// Query the epmd on `port` for its registered-name dump.
fn epmd_names(epmd: &Path, port: u16) -> String {
    let out = Command::new(epmd)
        .arg("-port")
        .arg(port.to_string())
        .arg("-names")
        .env("ERL_EPMD_PORT", port.to_string())
        .output();
    out.map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
        .unwrap_or_default()
}

/// The embedded remsh CLIENT PTY driver. `argv` is the `erl -remsh ...` command.
/// Emits plain status tokens parsed from the remote shell's tty stream.
const PTY_DRIVER: &str = r#"
import os, sys, pty, select, time, errno, re
CMD = sys.argv[1:]
EXPECTED_NODE = os.environ["REM_SH_EXPECTED_NODE"].encode()
HARD_CAP = 55.0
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
def kill_child():
    try: os.kill(pid, 9)
    except OSError: pass
# Wait for the REMOTE shell prompt: `(<expected-node>)1>`. Requiring the target
# name prevents a healthy local shell from masquerading as a remsh success.
buf = b""; dl = start + 40
prompt = b"(" + EXPECTED_NODE + b")1>"
while prompt not in buf:
    if time.time() > dl or time.time() - start > HARD_CAP:
        sys.stdout.write("PROMPT_OK=0\n")
        sys.stdout.write("TRANSCRIPT_HEX=%s\n" % buf[-16384:].hex())
        kill_child(); sys.exit(0)
    buf += drain(1.0)
sys.stdout.write("PROMPT_OK=1\n")
# 1) Prove evaluation is on the remote node, not the client's local shell.
os.write(fd, b"node().\r"); time.sleep(0.4); node_eval = drain(2.0)
sys.stdout.write("NODE_OK=%d\n" % (1 if EXPECTED_NODE in node_eval else 0))
# 2) Eval on the remote node.
os.write(fd, b"1+2.\r"); time.sleep(0.4); ev = drain(2.0)
sys.stdout.write("EVAL_OK=%d\n" % (1 if b"3" in ev else 0))
# 3) History recall: up-arrow recalls the `1+2.` line, Enter re-evaluates it.
os.write(fd, b"\x1b[A"); time.sleep(0.4); recall = drain(1.5)
os.write(fd, b"\r"); time.sleep(0.4); reeval = drain(1.5)
sys.stdout.write("HIST_OK=%d\n" % (1 if (b"1+2." in recall and b"3" in reeval) else 0))
kill_child()
"#;

/// DREAM-as-remsh-target, end to end over a real PTY: an OTP `erl -remsh` client
/// gets a working interactive shell running on the DREAM node, including
/// evaluation and history recall.
#[test]
fn otp_remsh_into_dream_target_drives_an_interactive_shell() {
    let (Some(_root), Some(erl), Some(epmd), Some(py)) =
        (mise_otp_root(), otp_erl(), otp_epmd(), python3())
    else {
        eprintln!("skip: remsh pty test needs the mise-pinned OTP 29.0.1 + python3");
        return;
    };
    if !have_ptmx() {
        eprintln!("skip: remsh pty test needs /dev/ptmx (no PTY in this sandbox)");
        return;
    }

    let dir = tempdir();
    let epmd_port = free_port();
    let cookie = "dream_remsh_probe_cookie";
    let unique = std::process::id();
    let target_node = format!("dream_t{unique}@127.0.0.1");
    let client_node = format!("dream_c{unique}@127.0.0.1");

    // Dedicated epmd both nodes register with.
    let _epmd_guard = ChildGuard(Some(
        Command::new(&epmd)
            .arg("-port")
            .arg(epmd_port.to_string())
            .env("ERL_EPMD_PORT", epmd_port.to_string())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn epmd"),
    ));
    std::thread::sleep(Duration::from_millis(300));

    // DREAM target: a named, shell-less distributed node.
    let _target_guard = ChildGuard(Some(
        Command::new(dream_bin())
            .arg("erl")
            .arg("-name")
            .arg(&target_node)
            .arg("-setcookie")
            .arg(cookie)
            .arg("-noshell")
            .env("PATH", pinned_path())
            .env("ERL_EPMD_PORT", epmd_port.to_string())
            .env("DREAM_SCHEDULERS", "1")
            .env("RUST_LOG", "off")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn DREAM target node"),
    ));

    // Wait for the target to register in epmd (bounded).
    let short_name = target_node.split('@').next().unwrap();
    let deadline = Instant::now() + Duration::from_secs(30);
    let mut registered = false;
    while Instant::now() < deadline {
        if epmd_names(&epmd, epmd_port).contains(short_name) {
            registered = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(300));
    }
    assert!(
        registered,
        "DREAM target {target_node} never registered in epmd on port {epmd_port}"
    );

    // Drive the OTP remsh client over a PTY.
    let driver = dir.join("remsh_client_driver.py");
    let mut f = std::fs::File::create(&driver).expect("write pty driver");
    f.write_all(PTY_DRIVER.as_bytes())
        .expect("write driver body");
    drop(f);

    let out = Command::new("timeout")
        .arg("90")
        .arg(&py)
        .arg(&driver)
        .arg(&erl)
        .arg("-name")
        .arg(&client_node)
        .arg("-setcookie")
        .arg(cookie)
        .arg("-remsh")
        .arg(&target_node)
        .env("PATH", pinned_path())
        .env("ERL_EPMD_PORT", epmd_port.to_string())
        .env("REM_SH_EXPECTED_NODE", &target_node)
        .env("RUST_LOG", "off")
        .output()
        .expect("spawn remsh pty driver");
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();

    // The remote shell prompt was reached: remsh connected AND the DREAM target's
    // net_kernel answered `get_net_ticktime` (the crash-before-prompt guard).
    assert_eq!(
        line_value(&stdout, "PROMPT_OK").as_deref(),
        Some("1"),
        "OTP `erl -remsh {target_node}` never reached the remote shell prompt -- the \
         DREAM target-side remsh handshake failed (net_kernel:get_net_ticktime/0 must \
         answer a number, not {{error, unsupported}}); driver stdout:\n{stdout}"
    );
    assert_eq!(
        line_value(&stdout, "NODE_OK").as_deref(),
        Some("1"),
        "the remsh prompt did not evaluate on {target_node}; stdout:\n{stdout}"
    );
    assert_eq!(
        line_value(&stdout, "EVAL_OK").as_deref(),
        Some("1"),
        "an eval (`1+2.`) on the remsh'd DREAM shell must return 3; stdout:\n{stdout}"
    );
    assert_eq!(
        line_value(&stdout, "HIST_OK").as_deref(),
        Some("1"),
        "up-arrow must recall the prior line and re-evaluate it on the remsh'd shell; \
        stdout:\n{stdout}"
    );
}

fn shell_result(stdout: &str) -> [Option<String>; 4] {
    [
        line_value(stdout, "PROMPT_OK"),
        line_value(stdout, "NODE_OK"),
        line_value(stdout, "EVAL_OK"),
        line_value(stdout, "HIST_OK"),
    ]
}

/// DREAM as the connecting `erl -remsh` client, compared with OTP's client
/// against the same pinned OTP target over real PTYs.
#[test]
fn dream_remsh_client_matches_otp_against_an_otp_target() {
    let (Some(erl), Some(epmd), Some(py)) = (otp_erl(), otp_epmd(), python3()) else {
        eprintln!("skip: remsh client differential needs pinned OTP 29.0.1 + python3");
        return;
    };
    if !have_ptmx() {
        eprintln!("skip: remsh client differential needs /dev/ptmx");
        return;
    }

    let dir = tempdir();
    let epmd_port = free_port();
    let cookie = "dream_remsh_client_probe_cookie";
    let unique = std::process::id();
    let target_node = format!("otp_remsh_t{unique}@127.0.0.1");
    let otp_client_node = format!("otp_remsh_c{unique}@127.0.0.1");
    let dream_client_node = format!("dream_remsh_c{unique}@127.0.0.1");

    let _epmd_guard = ChildGuard(Some(
        Command::new(&epmd)
            .arg("-port")
            .arg(epmd_port.to_string())
            .env("ERL_EPMD_PORT", epmd_port.to_string())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn epmd"),
    ));
    std::thread::sleep(Duration::from_millis(300));

    let _target_guard = ChildGuard(Some(
        Command::new(&erl)
            .arg("-name")
            .arg(&target_node)
            .arg("-setcookie")
            .arg(cookie)
            .arg("-noshell")
            .env("PATH", pinned_path())
            .env("ERL_EPMD_PORT", epmd_port.to_string())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn OTP target node"),
    ));

    let short_name = target_node.split('@').next().unwrap();
    let deadline = Instant::now() + Duration::from_secs(15);
    while !epmd_names(&epmd, epmd_port).contains(short_name) {
        assert!(
            Instant::now() < deadline,
            "OTP target {target_node} never registered with epmd"
        );
        std::thread::sleep(Duration::from_millis(100));
    }

    let driver = dir.join("remsh_client_driver.py");
    let mut file = std::fs::File::create(&driver).expect("write PTY driver");
    file.write_all(PTY_DRIVER.as_bytes())
        .expect("write PTY driver body");
    drop(file);

    let run_client = |argv: &[&str]| {
        let out = Command::new("timeout")
            .arg("90")
            .arg(&py)
            .arg(&driver)
            .args(argv)
            .env("PATH", pinned_path())
            .env("ERL_EPMD_PORT", epmd_port.to_string())
            .env("REM_SH_EXPECTED_NODE", &target_node)
            .env("DREAM_SCHEDULERS", "1")
            .env("RUST_LOG", "off")
            .output()
            .expect("run remsh client under PTY");
        assert!(
            out.status.success(),
            "PTY driver failed: {}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).into_owned()
    };

    let erl_string = erl.to_string_lossy();
    let otp_stdout = run_client(&[
        erl_string.as_ref(),
        "-name",
        &otp_client_node,
        "-setcookie",
        cookie,
        "-remsh",
        &target_node,
    ]);

    let dream = dream_bin();
    let dream_string = dream.to_string_lossy();
    let dream_stdout = run_client(&[
        dream_string.as_ref(),
        "erl",
        "-name",
        &dream_client_node,
        "-setcookie",
        cookie,
        "-remsh",
        &target_node,
    ]);

    let otp_result = shell_result(&otp_stdout);
    let dream_result = shell_result(&dream_stdout);
    assert_eq!(
        otp_result,
        [
            Some("1".to_owned()),
            Some("1".to_owned()),
            Some("1".to_owned()),
            Some("1".to_owned())
        ],
        "OTP remsh reference failed:\n{otp_stdout}"
    );
    assert_eq!(
        dream_result, otp_result,
        "DREAM remsh client differs from OTP\nOTP:\n{otp_stdout}\nDREAM:\n{dream_stdout}"
    );
}
