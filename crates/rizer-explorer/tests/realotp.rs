//! Real-OTP integration tests for `rizer-explorer`.
//!
//! Tests self-skip via `OtpFixture::start` returning `None` when
//! `epmd`/`erl` are absent. Run directly:
//!   cargo test -p rizer-explorer --test realotp
//!
//! Requires `epmd` and `erl` on PATH (from the `mise.toml`-pinned OTP
//! toolchain). If either binary is absent the test prints a hint and
//! returns without failing.
//!
//! Mirrors `crates/rizer-cluster/tests/realotp.rs` in structure.

use std::ffi::OsString;
use std::net::TcpListener;
use std::process::{Child, Command};
use std::thread;
use std::time::Duration;

use rizer_explorer::cli;

// ---------------------------------------------------------------------------
// Infrastructure helpers (same as rizer-cluster realotp)
// ---------------------------------------------------------------------------

fn free_port() -> u16 {
    let l = TcpListener::bind("127.0.0.1:0").expect("bind 0");
    l.local_addr().expect("local_addr").port()
}

struct EpmdGuard {
    child: Child,
    port: u16,
}

impl EpmdGuard {
    fn start(port: u16) -> Option<Self> {
        let child = Command::new("epmd")
            .arg("-daemon")
            .arg("-port")
            .arg(port.to_string())
            .spawn()
            .ok()?;
        thread::sleep(Duration::from_millis(200));
        Some(Self { child, port })
    }
}

impl Drop for EpmdGuard {
    fn drop(&mut self) {
        let _ = Command::new("epmd")
            .arg("-port")
            .arg(self.port.to_string())
            .arg("-kill")
            .output();
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

struct OtpNodeGuard {
    child: Child,
}

impl Drop for OtpNodeGuard {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn epmd_available() -> bool {
    match Command::new("epmd").arg("-version").output() {
        Ok(out) => out.status.success() || !out.stderr.is_empty() || !out.stdout.is_empty(),
        Err(_) => {
            eprintln!("hint: `epmd` not found on PATH; install OTP via `mise install`");
            false
        }
    }
}

fn erl_available() -> bool {
    match Command::new("erl")
        .arg("-noshell")
        .arg("-eval")
        .arg("halt().")
        .output()
    {
        Ok(_) => true,
        Err(_) => {
            eprintln!("hint: `erl` not found on PATH; install OTP via `mise install`");
            false
        }
    }
}

fn os(s: &str) -> OsString {
    OsString::from(s)
}

// ---------------------------------------------------------------------------
// Integration test
// ---------------------------------------------------------------------------

/// Walk every v0.1 explorer subcommand against a real OTP node via
/// `cli::run`. Asserts on captured stdout / stderr / exit code.
#[test]
#[ignore = "uses a hand-rolled erl spawn + thread::sleep(500ms) instead of \
            OtpFixture::wait_for_applications; intermittently fails with \
            'remote node disconnected during the call' under parallel load. \
            Remove the gate by porting this test to OtpFixture so the \
            application_controller readiness probe gates each subcommand."]
fn explorer_verbs_against_real_otp() {
    if !epmd_available() || !erl_available() {
        return;
    }

    let epmd_port = free_port();
    let dist_port = free_port();

    let _epmd = match EpmdGuard::start(epmd_port) {
        Some(d) => d,
        None => {
            eprintln!("hint: could not start epmd on port {epmd_port}; skipping");
            return;
        }
    };

    let node_name = "explorertest@127.0.0.1";
    let cookie = "rizer_explorer_testcookie";

    let erl_child = Command::new("erl")
        .env("ERL_EPMD_PORT", epmd_port.to_string())
        .arg("-name")
        .arg(node_name)
        .arg("-setcookie")
        .arg(cookie)
        .arg("-noshell")
        .arg("-noinput")
        .arg("-kernel")
        .arg("inet_dist_listen_min")
        .arg(dist_port.to_string())
        .arg("-kernel")
        .arg("inet_dist_listen_max")
        .arg(dist_port.to_string())
        .arg("-epmd_port")
        .arg(epmd_port.to_string())
        .arg("-eval")
        .arg("timer:sleep(infinity)")
        .spawn();

    let erl_child = match erl_child {
        Ok(c) => c,
        Err(e) => {
            eprintln!("hint: could not start erl: {e}; skipping");
            return;
        }
    };
    let _node_guard = OtpNodeGuard { child: erl_child };

    // Give the OTP node time to start and register with EPMD.
    thread::sleep(Duration::from_millis(500));

    let epmd_addr = format!("127.0.0.1:{epmd_port}");
    let conn_flags = vec![
        "--node",
        node_name,
        "--cookie",
        cookie,
        "--epmd",
        &epmd_addr,
        "--connect-timeout",
        "10",
        "--rpc-timeout",
        "10",
    ];

    // -----------------------------------------------------------------------
    // nodes -- no --node flag, just --epmd
    // -----------------------------------------------------------------------
    {
        let argv: Vec<OsString> = ["rizer-explorer", "nodes", "--epmd", &epmd_addr]
            .iter()
            .map(|s| os(s))
            .collect();
        let mut stdout: Vec<u8> = Vec::new();
        let mut stderr: Vec<u8> = Vec::new();
        let code = cli::run(&argv, &mut stdout, &mut stderr);
        let out = String::from_utf8(stdout).expect("utf8");
        let err = String::from_utf8(stderr).expect("utf8");
        assert_eq!(code, 0, "nodes failed (code {code:?}): stderr={err}");
        assert!(
            out.contains("explorertest"),
            "expected explorertest in nodes output: {out}"
        );
    }

    // -----------------------------------------------------------------------
    // process list
    // -----------------------------------------------------------------------
    let first_pid_str = {
        let mut argv: Vec<OsString> = ["rizer-explorer", "process", "list"]
            .iter()
            .map(|s| os(s))
            .collect();
        for f in &conn_flags {
            argv.push(os(f));
        }
        let mut stdout: Vec<u8> = Vec::new();
        let mut stderr: Vec<u8> = Vec::new();
        let code = cli::run(&argv, &mut stdout, &mut stderr);
        let out = String::from_utf8(stdout.clone()).expect("utf8");
        let err = String::from_utf8(stderr).expect("utf8");
        assert_eq!(code, 0, "process list failed: stderr={err}");
        assert!(!out.is_empty(), "expected non-empty process list");
        // Each line is like "<1.42.0>@explorertest@127.0.0.1"
        let first_line = out.lines().next().expect("at least one pid");
        assert!(
            first_line.contains('<'),
            "expected pid format: {first_line}"
        );
        // Extract just the "<X.N.M>" portion for --pid
        first_line
            .split('@')
            .next()
            .expect("@ in pid line")
            .to_owned()
    };

    // -----------------------------------------------------------------------
    // process info -- use first pid from list
    // -----------------------------------------------------------------------
    {
        let mut argv: Vec<OsString> = ["rizer-explorer", "process", "info"]
            .iter()
            .map(|s| os(s))
            .collect();
        for f in &conn_flags {
            argv.push(os(f));
        }
        argv.push(os("--pid"));
        argv.push(os(&first_pid_str));

        let mut stdout: Vec<u8> = Vec::new();
        let mut stderr: Vec<u8> = Vec::new();
        let code = cli::run(&argv, &mut stdout, &mut stderr);
        let _out = String::from_utf8(stdout).expect("utf8");
        let err = String::from_utf8(stderr).expect("utf8");
        // The first pid from process list might be a very transient pid; allow
        // exit 3 (not found / already exited) as well as 0.
        assert!(
            code == 0 || code == 3,
            "process info unexpected exit {code:?}: stderr={err}"
        );
    }

    // -----------------------------------------------------------------------
    // process registered
    // -----------------------------------------------------------------------
    {
        let mut argv: Vec<OsString> = ["rizer-explorer", "process", "registered"]
            .iter()
            .map(|s| os(s))
            .collect();
        for f in &conn_flags {
            argv.push(os(f));
        }
        let mut stdout: Vec<u8> = Vec::new();
        let mut stderr: Vec<u8> = Vec::new();
        let code = cli::run(&argv, &mut stdout, &mut stderr);
        let out = String::from_utf8(stdout).expect("utf8");
        let err = String::from_utf8(stderr).expect("utf8");
        assert_eq!(code, 0, "process registered failed: stderr={err}");
        assert!(out.contains("init"), "expected init in registered: {out}");
    }

    // -----------------------------------------------------------------------
    // process whereis -- init is always registered
    // -----------------------------------------------------------------------
    {
        let mut argv: Vec<OsString> = ["rizer-explorer", "process", "whereis"]
            .iter()
            .map(|s| os(s))
            .collect();
        for f in &conn_flags {
            argv.push(os(f));
        }
        argv.push(os("--reg-name"));
        argv.push(os("init"));

        let mut stdout: Vec<u8> = Vec::new();
        let mut stderr: Vec<u8> = Vec::new();
        let code = cli::run(&argv, &mut stdout, &mut stderr);
        let out = String::from_utf8(stdout).expect("utf8");
        let err = String::from_utf8(stderr).expect("utf8");
        assert_eq!(code, 0, "whereis init failed: stderr={err}");
        assert!(out.contains('<'), "expected pid: {out}");
    }

    // -----------------------------------------------------------------------
    // process whereis -- unknown name exits 3
    // -----------------------------------------------------------------------
    {
        let mut argv: Vec<OsString> = ["rizer-explorer", "process", "whereis"]
            .iter()
            .map(|s| os(s))
            .collect();
        for f in &conn_flags {
            argv.push(os(f));
        }
        argv.push(os("--reg-name"));
        argv.push(os("no_such_process_xyz_99"));

        let mut stdout: Vec<u8> = Vec::new();
        let mut stderr: Vec<u8> = Vec::new();
        let code = cli::run(&argv, &mut stdout, &mut stderr);
        assert_eq!(code, 3, "whereis of unknown process should exit 3");
    }

    // -----------------------------------------------------------------------
    // process is-alive -- use init's pid
    // -----------------------------------------------------------------------
    {
        // First get init's pid.
        let mut argv: Vec<OsString> = ["rizer-explorer", "process", "whereis"]
            .iter()
            .map(|s| os(s))
            .collect();
        for f in &conn_flags {
            argv.push(os(f));
        }
        argv.push(os("--reg-name"));
        argv.push(os("init"));

        let mut stdout: Vec<u8> = Vec::new();
        let mut stderr: Vec<u8> = Vec::new();
        let _ = cli::run(&argv, &mut stdout, &mut stderr);
        let out = String::from_utf8(stdout).expect("utf8");
        let init_pid_str = out.trim().to_owned();

        if !init_pid_str.is_empty() {
            // Strip the trailing node info if any (whereis just prints <X.N.M>).
            let mut argv2: Vec<OsString> = ["rizer-explorer", "process", "is-alive"]
                .iter()
                .map(|s| os(s))
                .collect();
            for f in &conn_flags {
                argv2.push(os(f));
            }
            argv2.push(os("--pid"));
            argv2.push(OsString::from(init_pid_str.trim()));

            let mut stdout2: Vec<u8> = Vec::new();
            let mut stderr2: Vec<u8> = Vec::new();
            let code2 = cli::run(&argv2, &mut stdout2, &mut stderr2);
            let err2 = String::from_utf8(stderr2).expect("utf8");
            assert_eq!(code2, 0, "init should be alive: stderr={err2}");
        }
    }

    // -----------------------------------------------------------------------
    // app list
    // -----------------------------------------------------------------------
    {
        let mut argv: Vec<OsString> = ["rizer-explorer", "app", "list"]
            .iter()
            .map(|s| os(s))
            .collect();
        for f in &conn_flags {
            argv.push(os(f));
        }
        let mut stdout: Vec<u8> = Vec::new();
        let mut stderr: Vec<u8> = Vec::new();
        let code = cli::run(&argv, &mut stdout, &mut stderr);
        let out = String::from_utf8(stdout).expect("utf8");
        let err = String::from_utf8(stderr).expect("utf8");
        assert_eq!(code, 0, "app list failed: stderr={err}");
        assert!(out.contains("kernel"), "expected kernel in app list: {out}");
    }

    // -----------------------------------------------------------------------
    // app list --loaded
    // -----------------------------------------------------------------------
    {
        let mut argv: Vec<OsString> = ["rizer-explorer", "app", "list", "--loaded"]
            .iter()
            .map(|s| os(s))
            .collect();
        for f in &conn_flags {
            argv.push(os(f));
        }
        let mut stdout: Vec<u8> = Vec::new();
        let mut stderr: Vec<u8> = Vec::new();
        let code = cli::run(&argv, &mut stdout, &mut stderr);
        let out = String::from_utf8(stdout).expect("utf8");
        let err = String::from_utf8(stderr).expect("utf8");
        assert_eq!(code, 0, "app list --loaded failed: stderr={err}");
        assert!(
            out.contains("kernel"),
            "expected kernel in loaded apps: {out}"
        );
    }

    // -----------------------------------------------------------------------
    // app tree -- kernel_sup
    // -----------------------------------------------------------------------
    {
        let mut argv: Vec<OsString> = ["rizer-explorer", "app", "tree"]
            .iter()
            .map(|s| os(s))
            .collect();
        for f in &conn_flags {
            argv.push(os(f));
        }
        argv.push(os("--supervisor"));
        argv.push(os("kernel_sup"));

        let mut stdout: Vec<u8> = Vec::new();
        let mut stderr: Vec<u8> = Vec::new();
        let code = cli::run(&argv, &mut stdout, &mut stderr);
        let out = String::from_utf8(stdout).expect("utf8");
        let err = String::from_utf8(stderr).expect("utf8");
        assert_eq!(code, 0, "app tree failed: stderr={err}");
        assert!(!out.is_empty(), "expected supervision tree output");
    }

    // -----------------------------------------------------------------------
    // app master -- kernel
    // -----------------------------------------------------------------------
    {
        let mut argv: Vec<OsString> = ["rizer-explorer", "app", "master"]
            .iter()
            .map(|s| os(s))
            .collect();
        for f in &conn_flags {
            argv.push(os(f));
        }
        argv.push(os("--app"));
        argv.push(os("kernel"));

        let mut stdout: Vec<u8> = Vec::new();
        let mut stderr: Vec<u8> = Vec::new();
        let code = cli::run(&argv, &mut stdout, &mut stderr);
        let out = String::from_utf8(stdout).expect("utf8");
        let err = String::from_utf8(stderr).expect("utf8");
        assert_eq!(code, 0, "app master failed: stderr={err}");
        assert!(out.contains('<'), "expected pid: {out}");
    }

    // -----------------------------------------------------------------------
    // ets list
    // -----------------------------------------------------------------------
    {
        let mut argv: Vec<OsString> = ["rizer-explorer", "ets", "list"]
            .iter()
            .map(|s| os(s))
            .collect();
        for f in &conn_flags {
            argv.push(os(f));
        }
        let mut stdout: Vec<u8> = Vec::new();
        let mut stderr: Vec<u8> = Vec::new();
        let code = cli::run(&argv, &mut stdout, &mut stderr);
        let out = String::from_utf8(stdout).expect("utf8");
        let err = String::from_utf8(stderr).expect("utf8");
        assert_eq!(code, 0, "ets list failed: stderr={err}");
        assert!(!out.is_empty(), "expected ets table output");
    }

    // -----------------------------------------------------------------------
    // ets info -- ac_tab (always present)
    // -----------------------------------------------------------------------
    {
        let mut argv: Vec<OsString> = ["rizer-explorer", "ets", "info"]
            .iter()
            .map(|s| os(s))
            .collect();
        for f in &conn_flags {
            argv.push(os(f));
        }
        argv.push(os("--table"));
        argv.push(os("ac_tab"));

        let mut stdout: Vec<u8> = Vec::new();
        let mut stderr: Vec<u8> = Vec::new();
        let code = cli::run(&argv, &mut stdout, &mut stderr);
        let out = String::from_utf8(stdout).expect("utf8");
        let err = String::from_utf8(stderr).expect("utf8");
        assert_eq!(code, 0, "ets info ac_tab failed: stderr={err}");
        assert!(
            out.contains("ac_tab") || out.contains("name"),
            "expected table name: {out}"
        );
    }

    // -----------------------------------------------------------------------
    // system info (curated set)
    // -----------------------------------------------------------------------
    {
        let mut argv: Vec<OsString> = ["rizer-explorer", "system", "info"]
            .iter()
            .map(|s| os(s))
            .collect();
        for f in &conn_flags {
            argv.push(os(f));
        }
        let mut stdout: Vec<u8> = Vec::new();
        let mut stderr: Vec<u8> = Vec::new();
        let code = cli::run(&argv, &mut stdout, &mut stderr);
        let out = String::from_utf8(stdout).expect("utf8");
        let err = String::from_utf8(stderr).expect("utf8");
        assert_eq!(code, 0, "system info failed: stderr={err}");
        assert!(
            out.contains("otp_release") || out.contains("system_version"),
            "expected system_info output: {out}"
        );
    }

    // -----------------------------------------------------------------------
    // system info --key otp_release
    // -----------------------------------------------------------------------
    {
        let mut argv: Vec<OsString> = ["rizer-explorer", "system", "info", "--key", "otp_release"]
            .iter()
            .map(|s| os(s))
            .collect();
        for f in &conn_flags {
            argv.push(os(f));
        }
        let mut stdout: Vec<u8> = Vec::new();
        let mut stderr: Vec<u8> = Vec::new();
        let code = cli::run(&argv, &mut stdout, &mut stderr);
        let out = String::from_utf8(stdout).expect("utf8");
        let err = String::from_utf8(stderr).expect("utf8");
        assert_eq!(code, 0, "system info --key failed: stderr={err}");
        assert!(
            !out.trim().is_empty(),
            "expected non-empty otp_release: {out}"
        );
    }

    // -----------------------------------------------------------------------
    // system memory
    // -----------------------------------------------------------------------
    {
        let mut argv: Vec<OsString> = ["rizer-explorer", "system", "memory"]
            .iter()
            .map(|s| os(s))
            .collect();
        for f in &conn_flags {
            argv.push(os(f));
        }
        let mut stdout: Vec<u8> = Vec::new();
        let mut stderr: Vec<u8> = Vec::new();
        let code = cli::run(&argv, &mut stdout, &mut stderr);
        let out = String::from_utf8(stdout).expect("utf8");
        let err = String::from_utf8(stderr).expect("utf8");
        assert_eq!(code, 0, "system memory failed: stderr={err}");
        assert!(
            out.contains("total"),
            "expected total in memory output: {out}"
        );
        assert!(
            out.contains("bytes")
                || out.contains("KiB")
                || out.contains("MiB")
                || out.contains("GiB"),
            "expected byte unit: {out}"
        );
    }

    // -----------------------------------------------------------------------
    // system stats --key run_queue
    // -----------------------------------------------------------------------
    {
        let mut argv: Vec<OsString> = ["rizer-explorer", "system", "stats", "--key", "run_queue"]
            .iter()
            .map(|s| os(s))
            .collect();
        for f in &conn_flags {
            argv.push(os(f));
        }
        let mut stdout: Vec<u8> = Vec::new();
        let mut stderr: Vec<u8> = Vec::new();
        let code = cli::run(&argv, &mut stdout, &mut stderr);
        let out = String::from_utf8(stdout).expect("utf8");
        let err = String::from_utf8(stderr).expect("utf8");
        assert_eq!(code, 0, "system stats run_queue failed: stderr={err}");
        assert!(out.contains("run_queue"), "expected run_queue label: {out}");
    }

    // -----------------------------------------------------------------------
    // system schedulers
    // -----------------------------------------------------------------------
    {
        let mut argv: Vec<OsString> = ["rizer-explorer", "system", "schedulers"]
            .iter()
            .map(|s| os(s))
            .collect();
        for f in &conn_flags {
            argv.push(os(f));
        }
        let mut stdout: Vec<u8> = Vec::new();
        let mut stderr: Vec<u8> = Vec::new();
        let code = cli::run(&argv, &mut stdout, &mut stderr);
        let out = String::from_utf8(stdout).expect("utf8");
        let err = String::from_utf8(stderr).expect("utf8");
        assert_eq!(code, 0, "system schedulers failed: stderr={err}");
        // Should print a positive integer.
        let n: u32 = out
            .trim()
            .parse()
            .expect("expected integer from schedulers");
        assert!(n >= 1, "expected at least 1 scheduler");
    }

    // -----------------------------------------------------------------------
    // system peers
    // -----------------------------------------------------------------------
    {
        let mut argv: Vec<OsString> = ["rizer-explorer", "system", "peers"]
            .iter()
            .map(|s| os(s))
            .collect();
        for f in &conn_flags {
            argv.push(os(f));
        }
        let mut stdout: Vec<u8> = Vec::new();
        let mut stderr: Vec<u8> = Vec::new();
        let code = cli::run(&argv, &mut stdout, &mut stderr);
        let err = String::from_utf8(stderr).expect("utf8");
        assert_eq!(code, 0, "system peers failed: stderr={err}");
        // We do not assert on the content because the peer list may be empty
        // or may contain the rizer-explorer client node itself.
    }
}
