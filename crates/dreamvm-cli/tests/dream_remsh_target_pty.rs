//! Real-PTY end-to-end tests for both DREAM `erl -remsh` roles.
//!
//! A pinned OTP `erl` client connects to a named DREAM node and drives the
//! remote shell through a real pseudoterminal. The test covers prompt startup,
//! evaluation, and history recall. A second test connects both OTP's `erl` and
//! DREAM's `erl` to the same OTP target and compares the observed behavior.
//!
//! Both targets use a dedicated `epmd` port. The client differential leaves
//! both clients unnamed, exercising OTP's dynamic local-node behavior rather
//! than requiring an incidental `-name` just to open a remote shell.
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
//! Python 3, or the reference OTP is unavailable.

use std::io::Write;
use std::net::TcpListener;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

mod support;

use support::{dream_bin, otp_root, python3, tempdir, tool_bin, toolchain_path};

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

fn short_hostname() -> Option<String> {
    let output = Command::new("uname").arg("-n").output().ok()?;
    if !output.status.success() {
        return None;
    }
    let hostname = String::from_utf8(output.stdout).ok()?;
    let hostname = hostname.trim().split('.').next()?;
    (!hostname.is_empty()).then(|| hostname.to_owned())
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
    let (Some(otp_root), Some(py)) = (otp_root(), python3()) else {
        return;
    };
    let erl = tool_bin(&otp_root, "erl");
    let epmd = tool_bin(&otp_root, "epmd");
    let reference_path = toolchain_path(&otp_root);
    if !have_ptmx() {
        eprintln!("skip: remsh pty test needs /dev/ptmx (no PTY in this sandbox)");
        return;
    }

    let dir = tempdir("remsh-target");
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
            .env("PATH", &reference_path)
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
        .env("PATH", &reference_path)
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
/// against the same reference OTP target over real PTYs.
#[test]
fn dream_remsh_client_matches_otp_against_an_otp_target() {
    let (Some(otp_root), Some(py)) = (otp_root(), python3()) else {
        return;
    };
    let erl = tool_bin(&otp_root, "erl");
    let epmd = tool_bin(&otp_root, "epmd");
    let reference_path = toolchain_path(&otp_root);
    if !have_ptmx() {
        eprintln!("skip: remsh client differential needs /dev/ptmx");
        return;
    }
    let Some(short_host) = short_hostname() else {
        eprintln!("skip: remsh client differential could not determine the short hostname");
        return;
    };

    let dir = tempdir("remsh-client");
    let epmd_port = free_port();
    let cookie = "dream_remsh_client_probe_cookie";
    let unique = std::process::id();
    let target_short = format!("otp_remsh_t{unique}");
    let target_node = format!("{target_short}@{short_host}");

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
            .arg("-sname")
            .arg(&target_short)
            .arg("-setcookie")
            .arg(cookie)
            .arg("-noshell")
            .env("PATH", &reference_path)
            .env("ERL_EPMD_PORT", epmd_port.to_string())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn OTP target node"),
    ));

    let deadline = Instant::now() + Duration::from_secs(15);
    while !epmd_names(&epmd, epmd_port).contains(&target_short) {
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
            .env("PATH", &reference_path)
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
