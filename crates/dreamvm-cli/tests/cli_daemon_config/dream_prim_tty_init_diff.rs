//! Exercise OTP's public `prim_tty:init/1` and `reinit/2` wrappers over a PTY.
//!
//! The wrapper supplies `input` before it calls the private NIF. This test
//! therefore covers raw and cooked transitions with many ignored compound
//! options. Missing `input` and arbitrary direct NIF values need separate
//! internal boundary coverage.

#[allow(unused_imports)]
use crate::support;

use std::path::Path;
use std::process::Command;
use std::time::Duration;

use support::{dream_bin, otp_root, python3, tempdir, tool_bin, toolchain_path};

// The child waits for an acknowledgement after each marker, so the driver
// reads termios before the next reinit changes it. Both runs use the same PTY
// driver and report only the flags affected by raw/cooked mode.
const PTY_DRIVER: &str = r#"
import errno, os, pty, select, signal, sys, termios, time

ack_dir = sys.argv[1]
command = sys.argv[2:]
names = ("disabled", "raw", "raw_again", "cooked")
pid, fd = pty.fork()
if pid == 0:
    env = dict(os.environ, TERM="xterm-256color", TTY_ACK_DIR=ack_dir)
    os.execvpe(command[0], command, env)
    os._exit(127)

def flags():
    attrs = termios.tcgetattr(fd)
    return (
        int(bool(attrs[3] & termios.ECHO)),
        int(bool(attrs[3] & termios.ICANON)),
        int(bool(attrs[1] & termios.OPOST)),
        int(bool(attrs[0] & termios.ICRNL)),
    )

buffer = b""
rows = []
try:
    for name in names:
        marker = ("TTY_STEP=" + name).encode()
        deadline = time.monotonic() + 20
        while marker not in buffer:
            if time.monotonic() >= deadline:
                raise RuntimeError("missing %s; output=%r" % (name, buffer[-4096:]))
            ready, _, _ = select.select([fd], [], [], 0.1)
            if ready:
                try:
                    chunk = os.read(fd, 8192)
                except OSError as error:
                    if error.errno != errno.EIO:
                        raise
                    done, status = os.waitpid(pid, os.WNOHANG)
                    if done:
                        pid = None
                    raise RuntimeError(
                        "child closed before %s; status=%s; output=%r"
                        % (name, status if done else "running", buffer[-4096:])
                    ) from error
                if not chunk:
                    raise RuntimeError("child closed before %s" % name)
                buffer += chunk
        buffer = buffer[buffer.index(marker) + len(marker):]
        rows.append((name, flags()))
        with open(os.path.join(ack_dir, name), "wb") as ack:
            ack.write(b"ok")
    deadline = time.monotonic() + 10
    while time.monotonic() < deadline:
        done, status = os.waitpid(pid, os.WNOHANG)
        if done:
            pid = None
            if os.waitstatus_to_exitcode(status) != 0:
                raise RuntimeError("child exit status %s" % status)
            break
        time.sleep(0.05)
    if pid is not None:
        raise RuntimeError("child did not exit")
    for name, mode in rows:
        print("TTY_MODE=%s:%s" % (name, ",".join(map(str, mode))))
finally:
    if pid is not None:
        os.kill(pid, signal.SIGKILL)
        os.waitpid(pid, 0)
    os.close(fd)
"#;

fn capture(py: &Path, driver: &Path, otp: &Path, module_dir: &Path, dream: bool) -> String {
    let ack_dir = tempdir(if dream {
        "tty-dream-ack"
    } else {
        "tty-otp-ack"
    });
    let binary = if dream {
        dream_bin()
    } else {
        tool_bin(otp, "erl")
    };
    let mut command = Command::new(py);
    command.arg(driver).arg(&*ack_dir).arg(binary);
    if dream {
        command.arg("erl");
    }
    command
        .args(["+S", "1", "-noshell", "-pa"])
        .arg(module_dir)
        .args(["-eval", "dream_prim_tty_init_probe:main()."])
        .env("PATH", toolchain_path(otp))
        .env("DREAMVM_OTP_ROOT", otp)
        .env("DREAMVM_SCHEDULERS", "1")
        .env("RUST_LOG", "off");
    let output = support::output_bounded(&mut command, Duration::from_secs(75));
    assert!(
        output.status.success(),
        "prim_tty PTY driver failed: {}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).expect("driver output is UTF-8")
}

#[test]
fn public_prim_tty_init_and_reinit_match_otp_termios_modes() {
    if !Path::new("/dev/ptmx").exists() {
        eprintln!("SKIP: /dev/ptmx is unavailable");
        return;
    }
    let (Some(otp), Some(py)) = (otp_root(), python3()) else {
        return;
    };
    let dir = tempdir("prim-tty-init-diff");
    std::fs::write(
        dir.join("dream_prim_tty_init_probe.beam"),
        dreamvm_test_support::fixtures::fixture_bytes("dream_prim_tty_init_probe"),
    )
    .expect("stage committed prim_tty bytecode");
    let driver = support::tempfile("prim-tty-init-driver", ".py", PTY_DRIVER);
    let expected = capture(&py, &driver, &otp, &dir, false);
    let actual = capture(&py, &driver, &otp, &dir, true);
    assert!(expected.contains("TTY_MODE=raw:0,0,"), "{expected}");
    assert!(expected.contains("TTY_MODE=cooked:1,1,"), "{expected}");
    assert_eq!(actual, expected, "DREAM prim_tty PTY mode differs from OTP");
}
