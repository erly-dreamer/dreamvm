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
//! Reaching the prompt shows the remote shell started on the target; the
//! target's `net_kernel:get_net_ticktime/0` answer, which `user_drv` consults on
//! the way, is implied by that and not observed separately. Tab completion is
//! outside this test: the target's code-documentation cache does not yet satisfy
//! `edlin_expand`, and that gap is tracked separately.
//!
//! The PTY plumbing is an embedded Python `pty` driver, keeping the `unsafe`
//! fork-and-controlling-terminal setup outside the Rust test crate. The driver
//! parses the terminal stream and emits plain status tokens.
//! Hard wall-clock caps wrap every step, and every child is owned by a bounded
//! process group that is killed on drop. Skips cleanly where `/dev/ptmx`,
//! Python 3, or the reference OTP is unavailable.

use std::ffi::OsStr;
use std::io::Write;
use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};

#[allow(unused_imports)]
use crate::support;

use dreamvm_test::toolchain::free_port;
use support::{BoundedChild, dream_bin, otp_root, python3, tempdir, tool_bin, toolchain_path};

fn have_ptmx() -> bool {
    Path::new("/dev/ptmx").exists()
}

fn short_hostname() -> Option<String> {
    let mut command = Command::new("uname");
    command.arg("-n");
    // A missing `uname` is a skip, like any other unusable lookup.
    let run = support::try_spawn_bounded(&mut command)
        .ok()?
        .wait(Duration::from_secs(10));
    if run.timed_out || !run.status.success() {
        return None;
    }
    let hostname = run.stdout.trim().split('.').next()?;
    (!hostname.is_empty()).then(|| hostname.to_owned())
}

/// The value of the one `key=` row in the PTY driver's output. The driver
/// emits each key once, so a repeated key is a protocol error.
fn line_value(stdout: &str, key: &str) -> Option<String> {
    let prefix = format!("{key}=");
    let mut rows = stdout.lines().filter_map(|l| l.strip_prefix(&prefix));
    let value = rows.next().map(str::to_owned);
    assert!(
        rows.next().is_none(),
        "the PTY driver reported {key} more than once:\n{stdout}"
    );
    value
}

/// The names registered with the epmd on `port`, or why the query failed
/// (typically: the registrar is not listening yet).
fn epmd_names(epmd: &Path, port: u16) -> Result<Vec<String>, String> {
    let mut command = Command::new(epmd);
    command
        .arg("-port")
        .arg(port.to_string())
        .arg("-names")
        .env("ERL_EPMD_PORT", port.to_string());
    let run = support::run_bounded(command, Duration::from_secs(5));
    if run.timed_out || !run.status.success() {
        return Err(run.combined());
    }
    // Rows read `name <name> at port <port>`.
    Ok(run
        .stdout
        .lines()
        .filter_map(|row| row.strip_prefix("name "))
        .filter_map(|row| row.split(" at port ").next())
        .map(str::to_owned)
        .collect())
}

/// Start the dedicated registrar and wait until it answers a names query.
fn start_epmd(epmd: &Path, port: u16) -> BoundedChild {
    let registrar = support::spawn_bounded(
        Command::new(epmd)
            .arg("-port")
            .arg(port.to_string())
            .env("ERL_EPMD_PORT", port.to_string()),
    );
    let deadline = Instant::now() + Duration::from_secs(15);
    let mut last = Err(String::new());
    while Instant::now() < deadline {
        last = epmd_names(epmd, port);
        if last.is_ok() {
            return registrar;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    panic!("epmd on port {port} never answered a names query: {last:?}");
}

/// Wait until `short_name` is registered with the epmd on `port`.
fn wait_registered(epmd: &Path, port: u16, short_name: &str, within: Duration) {
    let deadline = Instant::now() + within;
    loop {
        let names = epmd_names(epmd, port);
        if names
            .as_ref()
            .is_ok_and(|n| n.iter().any(|n| n == short_name))
        {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "{short_name} never registered with epmd on port {port}; last query: {names:?}"
        );
        std::thread::sleep(Duration::from_millis(200));
    }
}

/// The embedded remsh CLIENT PTY driver. `argv` is the `erl -remsh ...` command.
/// Emits plain status tokens parsed from the remote shell's tty stream.
const PTY_DRIVER: &str = r#"
import os, sys, pty, select, time, errno, re
CMD = sys.argv[1:]
EXPECTED_NODE = os.environ["REM_SH_EXPECTED_NODE"]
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
def plain(raw):
    # Terminal escape sequences removed; one entry per line, trimmed.
    text = re.sub(rb"\x1b\[[0-9;?]*[ -/]*[@-~]", b"", raw).decode("utf-8", "replace")
    return [l.strip() for l in text.replace("\r", "\n").split("\n") if l.strip()]
def run():
    # Wait for the REMOTE shell prompt: `(<expected-node>)1>`. Requiring the
    # target name prevents a healthy local shell from masquerading as remsh.
    buf = b""; dl = start + 40
    prompt = b"(" + EXPECTED_NODE.encode() + b")1>"
    while prompt not in buf:
        if time.time() > dl or time.time() - start > HARD_CAP:
            sys.stdout.write("PROMPT_OK=0\n")
            sys.stdout.write("TRANSCRIPT_HEX=%s\n" % buf[-16384:].hex())
            return
        buf += drain(1.0)
    sys.stdout.write("PROMPT_OK=1\n")
    # 1) Evaluation is on the remote node: its name is the printed result,
    #    on a line of its own, quoted or not as the atom requires (the prompt
    #    line also carries the name).
    os.write(fd, b"node().\r"); time.sleep(0.4); node_eval = drain(2.0)
    sys.stdout.write("NODE_OK=%d\n" % (1 if any(l in (EXPECTED_NODE, "'%s'" % EXPECTED_NODE) for l in plain(node_eval)) else 0))
    # 2) Eval on the remote node: the result is a line holding exactly `3`.
    os.write(fd, b"1+2.\r"); time.sleep(0.4); ev = drain(2.0)
    sys.stdout.write("EVAL_OK=%d\n" % (1 if "3" in plain(ev) else 0))
    # 3) History recall: up-arrow puts the full `1+2.` line back at a numbered
    #    prompt, and Enter re-evaluates it to a line holding exactly `3`.
    os.write(fd, b"\x1b[A"); time.sleep(0.4); recall = drain(1.5)
    os.write(fd, b"\r"); time.sleep(0.4); reeval = drain(1.5)
    recalled = any(re.search(r"\)\d+> 1\+2\.$", l) for l in plain(recall))
    sys.stdout.write("HIST_OK=%d\n" % (1 if (recalled and "3" in plain(reeval)) else 0))
try:
    run()
finally:
    # Every exit retires the PTY child, so no node outlives its test.
    try: os.kill(pid, 9)
    except OSError: pass
    try: os.waitpid(pid, 0)
    except OSError: pass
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
    let _epmd_guard = start_epmd(&epmd, epmd_port);

    // DREAM target: a named, shell-less distributed node.
    let _target_guard = support::spawn_bounded(
        Command::new(dream_bin())
            .arg("erl")
            .arg("-name")
            .arg(&target_node)
            .arg("-setcookie")
            .arg(cookie)
            .arg("-noshell")
            .env("PATH", &reference_path)
            .env("ERL_EPMD_PORT", epmd_port.to_string())
            .env("DREAMVM_SCHEDULERS", "1")
            .env("RUST_LOG", "off"),
    );

    // Wait for the target to register in epmd (bounded).
    let short_name = target_node.split('@').next().unwrap();
    wait_registered(&epmd, epmd_port, short_name, Duration::from_secs(30));

    // Drive the OTP remsh client over a PTY.
    let driver = dir.join("remsh_client_driver.py");
    let mut f = std::fs::File::create(&driver).expect("write pty driver");
    f.write_all(PTY_DRIVER.as_bytes())
        .expect("write driver body");
    drop(f);

    let out = support::output_bounded(
        Command::new(&py)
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
            .env("RUST_LOG", "off"),
        Duration::from_secs(65),
    );
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    assert!(
        out.status.success(),
        "PTY driver failed: {stdout}{}",
        String::from_utf8_lossy(&out.stderr)
    );

    // The remote shell prompt was reached: remsh connected and the target
    // brought up a shell for it.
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

    let _epmd_guard = start_epmd(&epmd, epmd_port);

    let _target_guard = support::spawn_bounded(
        Command::new(&erl)
            .arg("-sname")
            .arg(&target_short)
            .arg("-setcookie")
            .arg(cookie)
            .arg("-noshell")
            .env("PATH", &reference_path)
            .env("ERL_EPMD_PORT", epmd_port.to_string()),
    );
    wait_registered(&epmd, epmd_port, &target_short, Duration::from_secs(15));

    let driver = dir.join("remsh_client_driver.py");
    let mut file = std::fs::File::create(&driver).expect("write PTY driver");
    file.write_all(PTY_DRIVER.as_bytes())
        .expect("write PTY driver body");
    drop(file);

    let run_client = |argv: &[&OsStr]| {
        let out = support::output_bounded(
            Command::new(&py)
                .arg(&driver)
                .args(argv)
                .env("PATH", &reference_path)
                .env("ERL_EPMD_PORT", epmd_port.to_string())
                .env("REM_SH_EXPECTED_NODE", &target_node)
                .env("DREAMVM_SCHEDULERS", "1")
                .env("RUST_LOG", "off"),
            Duration::from_secs(65),
        );
        assert!(
            out.status.success(),
            "PTY driver failed: {}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).into_owned()
    };

    let otp_stdout = run_client(&[
        erl.as_os_str(),
        "-setcookie".as_ref(),
        cookie.as_ref(),
        "-remsh".as_ref(),
        target_node.as_ref(),
    ]);

    let dream = dream_bin();
    let dream_stdout = run_client(&[
        dream.as_os_str(),
        "erl".as_ref(),
        "-setcookie".as_ref(),
        cookie.as_ref(),
        "-remsh".as_ref(),
        target_node.as_ref(),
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
