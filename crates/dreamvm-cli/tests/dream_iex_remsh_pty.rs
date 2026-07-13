//! Real-PTY differential for IEx's `--remsh` startup path.
//!
//! Both the pinned Elixir launcher and DREAM connect to the same pinned Elixir
//! target. The PTY driver requires the target node in the prompt, evaluates on
//! that node, and recalls the prior expression from line history. This covers
//! IEx's `-user elixir` path, which reads `--remsh` from the plain arguments;
//! Erlang's pre-`-extra` `-remsh` path is covered separately.

use std::io::Write;
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

const OTP_VERSION: &str = "29.0.1";
const ELIXIR_VERSION: &str = "1.20.0-rc.6-otp-29";

fn install_root(tool: &str, version: &str) -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    let root = Path::new(&home)
        .join(".local/share/mise/installs")
        .join(tool)
        .join(version);
    root.is_dir().then_some(root)
}

fn pinned_executable(tool: &str, version: &str, executable: &str) -> Option<PathBuf> {
    let path = install_root(tool, version)?.join("bin").join(executable);
    path.is_file().then_some(path)
}

fn pinned_path() -> std::ffi::OsString {
    let home = std::env::var_os("HOME").unwrap_or_default();
    let base = Path::new(&home).join(".local/share/mise/installs");
    let existing = std::env::var_os("PATH").unwrap_or_default();
    let mut parts = vec![
        base.join(format!("erlang/{OTP_VERSION}/bin")),
        base.join(format!("elixir/{ELIXIR_VERSION}/bin")),
    ];
    parts.extend(std::env::split_paths(&existing));
    std::env::join_paths(parts).expect("join pinned PATH")
}

fn dream_bin() -> PathBuf {
    let binary = PathBuf::from(env!("CARGO_BIN_EXE_dreamvm"));
    assert!(binary.exists(), "CARGO_BIN_EXE_dreamvm missing: {binary:?}");
    binary
}

fn python3() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("PYTHON3") {
        let path = PathBuf::from(path);
        if path.is_file() {
            return Some(path);
        }
    }

    let output = Command::new("sh")
        .arg("-c")
        .arg("command -v python3")
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let path = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    (!path.is_empty()).then(|| PathBuf::from(path))
}

fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0")
        .expect("bind ephemeral port")
        .local_addr()
        .expect("read ephemeral port")
        .port()
}

fn tempdir() -> PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let path = std::env::temp_dir().join(format!("dream-iex-remsh-{}-{nanos}", std::process::id()));
    std::fs::create_dir_all(&path).expect("create temp directory");
    path
}

struct ChildGuard(Option<Child>);

impl Drop for ChildGuard {
    fn drop(&mut self) {
        let Some(mut child) = self.0.take() else {
            return;
        };

        let _ = Command::new("kill")
            .arg("-TERM")
            .arg(child.id().to_string())
            .status();
        let deadline = Instant::now() + Duration::from_millis(800);
        while Instant::now() < deadline {
            match child.try_wait() {
                Ok(Some(_)) => return,
                Ok(None) => std::thread::sleep(Duration::from_millis(20)),
                Err(_) => break,
            }
        }
        let _ = child.kill();
        let _ = child.wait();
    }
}

fn epmd_names(epmd: &Path, port: u16) -> String {
    Command::new(epmd)
        .arg("-port")
        .arg(port.to_string())
        .arg("-names")
        .env("ERL_EPMD_PORT", port.to_string())
        .output()
        .map(|output| String::from_utf8_lossy(&output.stdout).into_owned())
        .unwrap_or_default()
}

fn line_value<'a>(stdout: &'a str, key: &str) -> Option<&'a str> {
    let prefix = format!("{key}=");
    stdout.lines().find_map(|line| line.strip_prefix(&prefix))
}

const PTY_DRIVER: &str = r#"
import errno, os, pty, re, select, signal, sys, time

CMD = sys.argv[1:]
EXPECTED_NODE = os.environ["REM_SH_EXPECTED_NODE"].encode()
HARD_CAP = 55.0
start = time.time()
pid, fd = pty.fork()
if pid == 0:
    env = dict(os.environ)
    env["TERM"] = "xterm-256color"
    os.execvpe(CMD[0], CMD, env)
    os._exit(127)

ansi = re.compile(rb"\x1b\[[0-?]*[ -/]*[@-~]")

def plain(data):
    return ansi.sub(b"", data)

def drain(seconds):
    data = b""
    deadline = time.time() + seconds
    while time.time() < deadline and time.time() - start < HARD_CAP:
        readable, _, _ = select.select([fd], [], [], 0.1)
        if fd not in readable:
            continue
        try:
            chunk = os.read(fd, 8192)
        except OSError as error:
            if error.errno == errno.EIO:
                break
            raise
        if not chunk:
            break
        data += chunk
    return data

def kill_child():
    try:
        os.kill(pid, signal.SIGKILL)
        os.waitpid(pid, 0)
    except OSError:
        pass

transcript = b""
prompt = b"iex(" + EXPECTED_NODE + b")1>"
deadline = start + 40.0
while prompt not in plain(transcript):
    if time.time() > deadline or time.time() - start > HARD_CAP:
        print("PROMPT_OK=0")
        print("TRANSCRIPT_HEX=" + transcript[-16384:].hex())
        kill_child()
        sys.exit(0)
    transcript += drain(1.0)

print("PROMPT_OK=1")

os.write(fd, b"node()\r")
time.sleep(0.3)
node_eval = plain(drain(2.5))
print("NODE_OK=%d" % (1 if EXPECTED_NODE in node_eval else 0))

expression = b"Enum.sum([1, 2, 3])"
os.write(fd, expression + b"\r")
time.sleep(0.3)
evaluation = plain(drain(2.5))
print("EVAL_OK=%d" % (1 if re.search(rb"(?:^|\r?\n)6\r?\n", evaluation) else 0))

os.write(fd, b"\x1b[A")
time.sleep(0.3)
recall = plain(drain(1.5))
os.write(fd, b"\r")
time.sleep(0.3)
reevaluation = plain(drain(2.0))
history_ok = expression in recall and re.search(rb"(?:^|\r?\n)6\r?\n", reevaluation)
print("HIST_OK=%d" % (1 if history_ok else 0))
kill_child()
"#;

fn shell_result(stdout: &str) -> [Option<&str>; 4] {
    [
        line_value(stdout, "PROMPT_OK"),
        line_value(stdout, "NODE_OK"),
        line_value(stdout, "EVAL_OK"),
        line_value(stdout, "HIST_OK"),
    ]
}

#[test]
fn dream_iex_remsh_matches_pinned_iex_against_the_same_target() {
    let (Some(iex), Some(elixir), Some(epmd), Some(python)) = (
        pinned_executable("elixir", ELIXIR_VERSION, "iex"),
        pinned_executable("elixir", ELIXIR_VERSION, "elixir"),
        pinned_executable("erlang", OTP_VERSION, "epmd"),
        python3(),
    ) else {
        eprintln!(
            "skip: IEx remsh differential needs mise-pinned OTP {OTP_VERSION}, Elixir \
             {ELIXIR_VERSION}, and python3"
        );
        return;
    };
    if !Path::new("/dev/ptmx").exists() {
        eprintln!("skip: IEx remsh differential needs /dev/ptmx");
        return;
    }

    let directory = tempdir();
    let epmd_port = free_port();
    let cookie = "dream_iex_remsh_cookie";
    let unique = std::process::id();
    let target_node = format!("iex_target_{unique}@127.0.0.1");
    let oracle_node = format!("iex_oracle_{unique}@127.0.0.1");
    let dream_node = format!("iex_dream_{unique}@127.0.0.1");

    let _epmd_guard = ChildGuard(Some(
        Command::new(&epmd)
            .arg("-port")
            .arg(epmd_port.to_string())
            .env("ERL_EPMD_PORT", epmd_port.to_string())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("start dedicated epmd"),
    ));
    std::thread::sleep(Duration::from_millis(300));

    let _target_guard = ChildGuard(Some(
        Command::new(&elixir)
            .arg("--name")
            .arg(&target_node)
            .arg("--cookie")
            .arg(cookie)
            .arg("--no-halt")
            .env("PATH", pinned_path())
            .env("ERL_EPMD_PORT", epmd_port.to_string())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("start pinned Elixir target"),
    ));

    let target_short_name = target_node.split('@').next().expect("target short name");
    let registration_deadline = Instant::now() + Duration::from_secs(20);
    while !epmd_names(&epmd, epmd_port).contains(target_short_name) {
        assert!(
            Instant::now() < registration_deadline,
            "pinned Elixir target {target_node} never registered with epmd"
        );
        std::thread::sleep(Duration::from_millis(100));
    }

    let driver = directory.join("iex_remsh_driver.py");
    let mut file = std::fs::File::create(&driver).expect("create PTY driver");
    file.write_all(PTY_DRIVER.as_bytes())
        .expect("write PTY driver");
    drop(file);

    let run_client = |argv: &[&str]| {
        let output = Command::new("timeout")
            .arg("90")
            .arg(&python)
            .arg(&driver)
            .args(argv)
            .env("PATH", pinned_path())
            .env("ERL_EPMD_PORT", epmd_port.to_string())
            .env("REM_SH_EXPECTED_NODE", &target_node)
            .env("DREAM_SCHEDULERS", "1")
            .env("RUST_LOG", "off")
            .output()
            .expect("run IEx remsh client under PTY");
        assert!(
            output.status.success(),
            "PTY driver failed:\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).into_owned()
    };

    let iex_string = iex.to_string_lossy();
    let oracle_stdout = run_client(&[
        iex_string.as_ref(),
        "--name",
        &oracle_node,
        "--cookie",
        cookie,
        "--remsh",
        &target_node,
    ]);

    let dream = dream_bin();
    let dream_string = dream.to_string_lossy();
    let dream_stdout = run_client(&[
        dream_string.as_ref(),
        "iex",
        "--name",
        &dream_node,
        "--cookie",
        cookie,
        "--remsh",
        &target_node,
    ]);

    let expected = [Some("1"), Some("1"), Some("1"), Some("1")];
    let oracle_result = shell_result(&oracle_stdout);
    assert_eq!(
        oracle_result, expected,
        "pinned IEx remsh oracle failed:\n{oracle_stdout}"
    );
    assert_eq!(
        shell_result(&dream_stdout),
        oracle_result,
        "DREAM IEx remsh differs from pinned IEx\nORACLE:\n{oracle_stdout}\nDREAM:\n{dream_stdout}"
    );
}
