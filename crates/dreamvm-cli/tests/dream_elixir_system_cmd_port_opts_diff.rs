//! `System.cmd/3` child-process options compared with the pinned Elixir and OTP.
//!
//! Elixir passes `:arg0` and `:use_stdio` directly to `Port.open/2`. These
//! probes therefore cover both the public Elixir API and DREAM's underlying
//! `{arg0, ...}` / `nouse_stdio` port behavior. The latter must put the port
//! pipes on file descriptors 3 and 4, leaving standard input and output for
//! direct terminal interaction.

mod support;

use std::ffi::OsString;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use support::{dream_bin, mise_elixir_root, mise_otp_root, tempdir};

const PROBE: &str = r#"
try do
  {arg0, 0} = System.cmd("/bin/sh", ["-c", ~S[printf 'arg0=%s\n' "$0"]], arg0: "dream-argv-zero")
  IO.write(arg0)
rescue
  error -> IO.puts("arg0_error=" <> inspect(error.__struct__))
end

{captured, status} =
  System.cmd("/bin/sh", ["-c", "printf 'direct-stdio\\n'"], use_stdio: false)

IO.puts("captured=" <> inspect(captured) <> " status=" <> Integer.to_string(status))

{merged, 0} =
  System.cmd(
    "/bin/sh",
    ["-c", "printf 'stdout\\n'; printf 'stderr\\n' >&2"],
    stderr_to_stdout: true,
    lines: 80
  )

IO.puts("merged_lines=" <> inspect(merged))
"#;

struct Run {
    stdout: String,
    stderr: String,
    code: i32,
    timed_out: bool,
}

fn run_bounded(mut command: Command, wall: Duration) -> Run {
    let start = Instant::now();
    let mut child = command
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn System.cmd option probe");
    let mut timed_out = false;

    loop {
        match child.try_wait().expect("poll System.cmd option probe") {
            Some(_) => break,
            None if start.elapsed() >= wall => {
                let _ = child.kill();
                timed_out = true;
                break;
            }
            None => std::thread::sleep(Duration::from_millis(25)),
        }
    }

    let output = child
        .wait_with_output()
        .expect("collect System.cmd option probe");
    Run {
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        code: output.status.code().unwrap_or(-1),
        timed_out,
    }
}

fn oracle_path(otp_root: &Path, elixir_root: &Path) -> OsString {
    let inherited = std::env::var_os("PATH").unwrap_or_default();
    let mut entries = vec![otp_root.join("bin"), elixir_root.join("bin")];
    entries.extend(std::env::split_paths(&inherited));
    std::env::join_paths(entries).expect("join pinned OTP and Elixir PATH")
}

#[cfg(unix)]
#[test]
fn system_cmd_arg0_and_non_stdio_ports_match_elixir() {
    let (Some(otp_root), Some(elixir_root)) = (mise_otp_root(), mise_elixir_root()) else {
        eprintln!("skip: System.cmd port-option differential requires pinned OTP and Elixir");
        return;
    };
    let scratch = tempdir("system-cmd-port-options");
    let script = scratch.join("probe.exs");
    std::fs::write(&script, PROBE).expect("write System.cmd option probe");

    let mut oracle_command = Command::new(elixir_root.join("bin/elixir"));
    oracle_command
        .arg(&script)
        .env("PATH", oracle_path(&otp_root, &elixir_root));
    let oracle = run_bounded(oracle_command, Duration::from_secs(20));

    let mut dream_command = Command::new(dream_bin());
    dream_command
        .args(["elixir"])
        .arg(&script)
        .env("DREAM_OTP_ROOT", &otp_root)
        .env("DREAM_ELIXIR_ROOT", &elixir_root)
        .env("RUST_LOG", "off");
    let dream = run_bounded(dream_command, Duration::from_secs(40));

    let _ = std::fs::remove_dir_all(&scratch);
    assert!(!oracle.timed_out, "pinned Elixir probe timed out");
    assert_eq!(oracle.code, 0, "pinned Elixir stderr:\n{}", oracle.stderr);
    assert!(
        !dream.timed_out,
        "DREAM probe timed out; stderr:\n{}",
        dream.stderr
    );
    assert_eq!(dream.code, 0, "DREAM stderr:\n{}", dream.stderr);
    assert_eq!(
        dream.stdout, oracle.stdout,
        "System.cmd option output diverged"
    );
    assert_eq!(
        dream.stderr, oracle.stderr,
        "System.cmd option stderr diverged"
    );
}
