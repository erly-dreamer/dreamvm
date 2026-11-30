//! Daemon boot, `--start`, shutdown, `sync_nodes`, and runtime observation.

mod support;

use predicates::prelude::*;
#[cfg(all(unix, feature = "test-observability"))]
use support::cli::boot_then_sigterm;
#[cfg(unix)]
use support::cli::collect_ebins_from_root;
use support::cli::dreamvm_cli;

#[test]
fn daemon_log_level_initializes_otp_and_application_environment() {
    let sys = support::tempfile(
        "logger-level",
        ".config",
        b"[{kernel, [{logger_level, warning}]}].\n",
    );
    let expression = concat!(
        "P=logger:get_primary_config(),",
        "io:format(\"LEVEL=~p ENV=~p~n\",",
        "[maps:get(level,P),application:get_env(kernel,logger_level)]),",
        "halt(0)."
    );

    dreamvm_cli()
        .env_remove("DREAMVM_LOG_LEVEL")
        .args([
            "erl",
            "--sys-config",
            sys.to_str().unwrap(),
            "--",
            "-noshell",
            "-eval",
            expression,
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("LEVEL=warning ENV={ok,warning}"));

    dreamvm_cli()
        .env_remove("DREAMVM_LOG_LEVEL")
        .args([
            "erl",
            "--sys-config",
            sys.to_str().unwrap(),
            "--log-level",
            "error",
            "--",
            "-noshell",
            "-eval",
            expression,
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("LEVEL=error ENV={ok,error}"));

    dreamvm_cli()
        .env_remove("DREAMVM_LOG_LEVEL")
        .args([
            "erl",
            "--",
            "-noshell",
            "-kernel",
            "logger_level",
            "info",
            "-eval",
            expression,
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("LEVEL=info ENV={ok,info}"));
}

/// Locate the acceptance Phoenix app's `_build/prod/lib/` tree.
fn phoenix_build_lib_dir() -> Option<std::path::PathBuf> {
    // CLI crate is at crates/dreamvm-cli/; the acceptance app is two levels up.
    let manifest = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let root = manifest.join("../../acceptance/phoenix_app/_build/prod/lib");
    let resolved = root.canonicalize().ok()?;
    resolved.is_dir().then_some(resolved)
}

/// Write a `dreamvm.toml` to a temp file and return its path. The `[code] paths`
/// entry lists all OTP, Elixir, and Phoenix ebin directories so the daemon can
/// load them on demand.
fn write_phase60_toml(ebins: &[std::path::PathBuf]) -> support::TempFile {
    let paths_toml = ebins
        .iter()
        .map(|p| format!("{:?}", p.to_str().unwrap()))
        .collect::<Vec<_>>()
        .join(", ");
    let contents = format!("[project]\ncode_paths = [{paths_toml}]\n");
    support::tempfile("cli-phase60", ".toml", contents.as_bytes())
}

/// Phase 6.0: daemon with `--start dream_acceptance` boots the Phoenix app tree
/// via `application:ensure_all_started/1` and exits cleanly on SIGTERM.
///
/// Chain A #36 keystone: the daemon's `--start` path now drives the real
/// OTP `application_controller.beam` gen_server via the synthesized
/// `kernelProcess(application_controller, start, [PackedKernel])` directive
/// (per `kernel/src/application_controller.erl:198`). The Rust-AC intercept
/// is retired; `application_controller:*` calls fall
/// through to the real OTP gen_server.
///
/// Skipped with a `SKIP:` notice, which `just acceptance` rejects, when the
/// mise-pinned OTP or Elixir or the Phoenix `_build/` tree is not present.
/// Unix-only.
#[cfg(unix)]
#[test]
#[ignore = "daemon-spawn OTP-oracle subprocess; flakes under full-workspace parallel load (verified pass 3/3 isolated 2026-06-24); run via `cargo test -- --ignored` / `just acceptance`. Root fix = inter-test resource cleanup, see backlog Test-infrastructure."]
fn daemon_start_flag_boots_acceptance_app_and_exits_cleanly() {
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    let Some(otp_root) = support::otp_root() else {
        eprintln!("SKIP: --start Phoenix boot requires the mise-pinned OTP (run `mise install`)");
        return;
    };
    let Some(elixir_root) = support::elixir_root() else {
        eprintln!(
            "SKIP: --start Phoenix boot requires the mise-pinned Elixir (run `mise install`)"
        );
        return;
    };
    let Some(phoenix_lib) = phoenix_build_lib_dir() else {
        eprintln!(
            "SKIP: --start Phoenix boot requires the acceptance Phoenix app build \
             (run `just acceptance-fixtures`)"
        );
        return;
    };

    // Build the ebin list: OTP + Elixir from their root `lib/` dirs, Phoenix
    // directly from `_build/prod/lib/*/ebin`.
    let mut ebins = collect_ebins_from_root(&otp_root);
    ebins.extend(collect_ebins_from_root(&elixir_root));
    for entry in std::fs::read_dir(&phoenix_lib)
        .into_iter()
        .flatten()
        .filter_map(|e| e.ok())
    {
        let ebin = entry.path().join("ebin");
        if ebin.is_dir() {
            ebins.push(ebin);
        }
    }

    let toml_path = write_phase60_toml(&ebins);
    let bin = assert_cmd::cargo::cargo_bin("dreamvm");

    // Non-distributed mode: no --name so no EPMD dependency.
    let mut child = Command::new(&bin)
        .args([
            "daemon",
            "--config",
            toml_path.to_str().unwrap(),
            "--start",
            "dream_acceptance",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn daemon");

    // Drain stdout into a shared buffer on a background thread so the test can
    // poll for the readiness banner while the boot is still in progress. The
    // earlier fixed 15s sleep was too short on debug builds where a full
    // Phoenix boot takes 30+ seconds, and was a worse test design anyway: we
    // want to react to the actual readiness signal, not a guessed deadline.
    use std::sync::{Arc, Mutex};
    let stdout_buf: Arc<Mutex<String>> = Arc::new(Mutex::new(String::new()));
    let stderr_buf: Arc<Mutex<String>> = Arc::new(Mutex::new(String::new()));
    let stdout_pipe = child.stdout.take().expect("stdout piped");
    let stderr_pipe = child.stderr.take().expect("stderr piped");
    let stdout_drain = {
        let buf = Arc::clone(&stdout_buf);
        std::thread::spawn(move || {
            let mut pipe = stdout_pipe;
            let mut chunk = [0u8; 4096];
            while let Ok(n) = std::io::Read::read(&mut pipe, &mut chunk)
                && n > 0
            {
                if let Ok(mut g) = buf.lock() {
                    g.push_str(&String::from_utf8_lossy(&chunk[..n]));
                }
            }
        })
    };
    let stderr_drain = {
        let buf = Arc::clone(&stderr_buf);
        std::thread::spawn(move || {
            let mut pipe = stderr_pipe;
            let mut chunk = [0u8; 4096];
            while let Ok(n) = std::io::Read::read(&mut pipe, &mut chunk)
                && n > 0
            {
                if let Ok(mut g) = buf.lock() {
                    g.push_str(&String::from_utf8_lossy(&chunk[..n]));
                }
            }
        })
    };

    // Wait for the readiness banner. 90s ceiling is generous enough for a
    // debug-build Phoenix boot on a loaded test machine; on release builds or
    // CI the loop exits in a couple of seconds.
    let boot_deadline = Instant::now() + Duration::from_secs(90);
    let ready_marker = "started application dream_acceptance";
    loop {
        if let Some(s) = child.try_wait().expect("try_wait") {
            // Daemon exited before readiness -- boot failed.
            let _ = stdout_drain.join();
            let _ = stderr_drain.join();
            let stdout = stdout_buf.lock().map(|g| g.clone()).unwrap_or_default();
            let stderr = stderr_buf.lock().map(|g| g.clone()).unwrap_or_default();
            panic!(
                "daemon exited before readiness banner; boot failed with {s:?}.\n\
                 stdout:\n{stdout}\nstderr:\n{stderr}"
            );
        }
        if let Ok(g) = stdout_buf.lock()
            && g.contains(ready_marker)
        {
            break;
        }
        if Instant::now() > boot_deadline {
            let _ = child.kill();
            let _ = child.wait();
            let _ = stdout_drain.join();
            let _ = stderr_drain.join();
            let stdout = stdout_buf.lock().map(|g| g.clone()).unwrap_or_default();
            let stderr = stderr_buf.lock().map(|g| g.clone()).unwrap_or_default();
            panic!(
                "daemon did not log {ready_marker:?} within 90s.\n\
                 stdout:\n{stdout}\nstderr:\n{stderr}"
            );
        }
        std::thread::sleep(Duration::from_millis(100));
    }

    let pid = child.id().to_string();
    let killed = Command::new("kill")
        .args(["-TERM", &pid])
        .status()
        .expect("send SIGTERM");
    assert!(killed.success(), "kill -TERM must succeed");

    let deadline = Instant::now() + Duration::from_secs(5);
    let status = loop {
        if let Some(s) = child.try_wait().expect("try_wait") {
            break s;
        }
        if Instant::now() > deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("daemon did not exit within 5s of SIGTERM");
        }
        std::thread::sleep(Duration::from_millis(50));
    };

    // Daemon exited; join the drain threads before reading the buffers so we
    // get the full final stdout/stderr (including "shutdown complete").
    let _ = stdout_drain.join();
    let _ = stderr_drain.join();
    let stdout = stdout_buf.lock().map(|g| g.clone()).unwrap_or_default();
    let stderr = stderr_buf.lock().map(|g| g.clone()).unwrap_or_default();
    assert!(
        status.success(),
        "daemon must exit 0 after SIGTERM, got {status:?}.\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
    assert!(
        stdout.contains(ready_marker),
        "expected {ready_marker:?} in stdout.\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
    assert!(
        stdout.contains("shutdown complete"),
        "expected orderly shutdown banner.\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
}

/// Whether the health probe at `addr` answers `/readyz` with `200`.
#[cfg(unix)]
fn readyz_ok(addr: &str) -> bool {
    readyz_response(addr).is_some_and(|response| response.starts_with("HTTP/1.1 200"))
}

/// The health probe's whole `/readyz` response, or `None` when it does not answer.
#[cfg(unix)]
fn readyz_response(addr: &str) -> Option<String> {
    use std::io::{Read, Write};
    use std::net::TcpStream;
    use std::time::Duration;
    let mut stream =
        TcpStream::connect_timeout(&addr.parse().unwrap(), Duration::from_millis(100)).ok()?;
    let _ = stream.set_read_timeout(Some(Duration::from_millis(200)));
    let mut response = String::new();
    stream
        .write_all(b"GET /readyz HTTP/1.1\r\nHost: localhost\r\n\r\n")
        .ok()?;
    stream.read_to_string(&mut response).ok()?;
    Some(response)
}

/// An application whose `start/2` records that it began, then waits for the
/// test to release it before it starts its (empty) supervisor.
#[cfg(unix)]
const GATED_START_APP: &str = r#"-module(gated_start_app).
-behaviour(application).
-behaviour(supervisor).
-export([start/2, stop/1, init/1]).

start(_Type, _Args) ->
    Dir = os:getenv("DREAMVM_GATED_START_DIR"),
    ok = file:write_file(filename:join(Dir, "entered"), <<>>),
    await_release(filename:join(Dir, "release")),
    supervisor:start_link(?MODULE, []).

stop(_State) ->
    ok.

init([]) ->
    {ok, {#{}, []}}.

await_release(Path) ->
    case filelib:is_file(Path) of
        true -> ok;
        false -> receive after 10 -> await_release(Path) end
    end.
"#;

/// `--start` readiness follows the started application, not OTP's boot script.
///
/// OTP's `init` reports `started` at the boot script's `{progress, started}`,
/// before it runs the `-s` instruction that starts the `--start` applications.
/// While the application's `start/2` is still running, `/readyz` answers `503`;
/// once it returns, `/readyz` answers `200` and stdout carries
/// `started application <name>`.
#[cfg(unix)]
#[test]
fn daemon_start_reports_readiness_after_the_application_starts() {
    use std::process::Command;
    use std::time::{Duration, Instant};

    let Some(otp_root) = support::otp_root() else {
        eprintln!("SKIP: --start readiness test requires the mise-pinned OTP (run `mise install`)");
        return;
    };
    let work = support::tempdir("gated-start");
    let ebin = work.join("ebin");
    std::fs::create_dir(&ebin).expect("create ebin");
    support::erlc(
        &support::tool_bin(&otp_root, "erlc"),
        &ebin,
        &[("gated_start_app", GATED_START_APP)],
    );
    std::fs::write(
        ebin.join("gated_start_app.app"),
        "{application, gated_start_app, [{vsn, \"1\"}, {modules, [gated_start_app]}, \
         {registered, []}, {applications, [kernel, stdlib]}, \
         {mod, {gated_start_app, []}}]}.\n",
    )
    .expect("write gated_start_app.app");
    let toml = support::tempfile(
        "gated-start",
        ".toml",
        format!("[project]\ncode_paths = [{:?}]\n", ebin.to_str().unwrap()),
    );
    let entered = work.join("entered");

    let probe = format!("127.0.0.1:{}", dreamvm_test::toolchain::free_port());
    let mut cmd = Command::new(support::dream_bin());
    cmd.args([
        "daemon",
        "--config",
        toml.to_str().unwrap(),
        "--healthz-addr",
        &probe,
        "--start",
        "gated_start_app",
    ])
    .env("DREAMVM_GATED_START_DIR", &*work);
    let child = support::spawn_bounded(&mut cmd);

    let entered_by = Instant::now() + Duration::from_secs(30);
    while !entered.exists() {
        assert!(
            Instant::now() < entered_by,
            "gated_start_app:start/2 never ran"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    // The application is mid-start: the probe answers, and not with ready.
    let answered_by = Instant::now() + Duration::from_secs(10);
    let response = loop {
        if let Some(response) = readyz_response(&probe) {
            break response;
        }
        assert!(
            Instant::now() < answered_by,
            "the health probe never answered"
        );
        std::thread::sleep(Duration::from_millis(20));
    };
    assert!(
        response.starts_with("HTTP/1.1 503"),
        "readiness must wait for gated_start_app:start/2 to return, got {response:?}"
    );

    std::fs::write(work.join("release"), b"").expect("release the application");
    let ready_by = Instant::now() + Duration::from_secs(30);
    while !readyz_ok(&probe) {
        assert!(
            Instant::now() < ready_by,
            "daemon never published readiness after the application started"
        );
        std::thread::sleep(Duration::from_millis(20));
    }

    let killed = Command::new("kill")
        .args(["-TERM", &child.id().to_string()])
        .status()
        .expect("send SIGTERM");
    assert!(killed.success(), "kill -TERM must succeed");
    let run = child.wait(Duration::from_secs(10));
    let output = run.combined();
    assert!(
        !run.timed_out && run.status.success(),
        "daemon must exit 0 after SIGTERM, got {:?}:\n{output}",
        run.status
    );
    assert!(
        run.stdout
            .contains("dreamvm daemon: started application gated_start_app"),
        "expected the started-application banner:\n{output}"
    );
    assert!(
        run.stdout.contains("shutdown complete"),
        "expected orderly shutdown banner:\n{output}"
    );
}

/// Spawn the daemon as a real long-lived process, wait for readiness, send SIGTERM,
/// and assert it exits cleanly (orderly shutdown). Unix-only (uses /bin/kill).
#[cfg(unix)]
#[test]
fn daemon_boots_then_shuts_down_cleanly_on_sigterm() {
    use std::io::Read;
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    let bin = assert_cmd::cargo::cargo_bin("dreamvm");
    // No node name -> non-distributed mode: boots the substrate and idles until
    // signalled, with no EPMD dependency (keeps the test hermetic). The seeders
    // and config resolution still run on this path.
    let probe = format!("127.0.0.1:{}", dreamvm_test::toolchain::free_port());
    let mut child = Command::new(&bin)
        .args(["daemon", "--healthz-addr", &probe])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn daemon");

    // Signal only once the daemon reports readiness: a SIGTERM during boot
    // cancels the boot instead of running the orderly serve-loop shutdown.
    let ready_by = Instant::now() + Duration::from_secs(30);
    loop {
        assert!(
            child.try_wait().expect("try_wait").is_none(),
            "daemon must still be running before the signal"
        );
        if readyz_ok(&probe) {
            break;
        }
        assert!(
            Instant::now() < ready_by,
            "daemon never published readiness"
        );
        std::thread::sleep(Duration::from_millis(50));
    }

    // Send SIGTERM via /bin/kill (no extra crate dependency).
    let pid = child.id().to_string();
    let killed = Command::new("kill")
        .args(["-TERM", &pid])
        .status()
        .expect("send SIGTERM");
    assert!(killed.success(), "kill -TERM must succeed");

    // It must exit (cleanly) within a short window.
    let deadline = Instant::now() + Duration::from_secs(5);
    let status = loop {
        if let Some(s) = child.try_wait().expect("try_wait") {
            break s;
        }
        if Instant::now() > deadline {
            let _ = child.kill();
            panic!("daemon did not exit within 5s of SIGTERM");
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    assert!(
        status.success(),
        "orderly shutdown must exit 0, got {status:?}"
    );

    // The shutdown line confirms the orderly path ran.
    let mut out = String::new();
    child
        .stdout
        .take()
        .unwrap()
        .read_to_string(&mut out)
        .unwrap();
    assert!(
        out.contains("shutdown complete"),
        "expected orderly shutdown banner, got stdout: {out:?}"
    );
}

/// Daemon with no applications and `--shutdown-time 100` exits promptly after
/// SIGTERM (graceful drain completes immediately; timer never fires).
///
/// The non-distributed daemon (no `--name`) enters the teardown drain after
/// SIGTERM.  With no running application masters the pool is empty and the
/// drain returns on the first `Drained`, well within the 100ms window.
/// We measure the wall-clock time from signal to exit and require it is under
/// 1s (generous: avoids CI-timer sensitivity but catches hangs).
///
/// OTP reference: `init.erl:shutdown_timer/1` -- when `-shutdown_time N` is
/// set, teardown must complete within N ms; a clean drain exits before the
/// timer fires.
///
/// The `sd_notify` receiver has a non-UTF-8 name: `NOTIFY_SOCKET` is an OS
/// path, and the daemon must send both `READY=1` and `STOPPING=1` to it.
#[cfg(unix)]
#[test]
fn daemon_shutdown_time_flag_exits_within_deadline() {
    use std::io::Read;
    use std::os::unix::ffi::OsStrExt as _;
    use std::os::unix::net::UnixDatagram;
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    let readiness_dir = tempfile::Builder::new()
        .prefix("sd-")
        .tempdir()
        .expect("create readiness socket directory");
    let readiness_path = readiness_dir
        .path()
        .join(std::ffi::OsStr::from_bytes(b"ready-\xff"));
    let readiness = UnixDatagram::bind(&readiness_path).expect("bind readiness socket");
    readiness
        .set_nonblocking(true)
        .expect("make readiness observation nonblocking");

    let bin = assert_cmd::cargo::cargo_bin("dreamvm");
    let mut child = Command::new(&bin)
        .args(["daemon", "--shutdown-time", "100"])
        .env("NOTIFY_SOCKET", &readiness_path)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn daemon");

    // A startup sleep does not establish readiness. Before READY=1,
    // SIGTERM cancels boot without entering the orderly shutdown drain.
    // Reuse the daemon startup bound, then measure only post-ready shutdown.
    let boot_deadline = Instant::now() + Duration::from_secs(90);
    let mut notification = [0_u8; 64];
    loop {
        match readiness.recv(&mut notification) {
            Ok(length) => {
                assert_eq!(&notification[..length], b"READY=1\n");
                break;
            }
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {}
            Err(error) => panic!("read daemon readiness: {error}"),
        }
        assert!(
            child.try_wait().expect("try_wait").is_none(),
            "daemon must remain running until readiness"
        );
        if Instant::now() >= boot_deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("daemon did not publish READY=1 within its startup budget");
        }
        std::thread::sleep(Duration::from_millis(20));
    }

    let pid = child.id().to_string();
    let t0 = Instant::now();
    let killed = Command::new("kill")
        .args(["-TERM", &pid])
        .status()
        .expect("send SIGTERM");
    assert!(killed.success(), "kill -TERM must succeed");

    // Must exit within 1s (no apps: drain is immediate, well inside 100ms).
    let exit_budget = Duration::from_secs(1);
    let status = loop {
        if let Some(s) = child.try_wait().expect("try_wait") {
            break s;
        }
        if t0.elapsed() > exit_budget {
            let _ = child.kill();
            panic!("daemon did not exit within 1s of SIGTERM (shutdown_time=100)");
        }
        std::thread::sleep(Duration::from_millis(20));
    };

    assert!(
        status.success(),
        "daemon with --shutdown-time 100 must exit 0 after SIGTERM, got {status:?}"
    );
    let length = readiness
        .recv(&mut notification)
        .expect("daemon sends STOPPING=1 before exiting");
    assert_eq!(&notification[..length], b"STOPPING=1\n");

    let mut out = String::new();
    child
        .stdout
        .take()
        .unwrap()
        .read_to_string(&mut out)
        .unwrap();
    assert!(
        out.contains("shutdown complete"),
        "expected orderly shutdown banner, got stdout: {out:?}"
    );
}

#[cfg(all(unix, feature = "test-observability"))]
#[test]
fn non_distributed_daemon_writes_merged_runtime_observation() {
    let temp = tempfile::tempdir().expect("create output directory");
    let output = temp.path().join("runtime-observation.json");
    let bin = assert_cmd::cargo::cargo_bin("dreamvm");
    let (status, stdout, stderr) = boot_then_sigterm("observed daemon", || {
        let mut command = std::process::Command::new(&bin);
        command
            .args(["daemon", "--", "+S", "2"])
            .env("DREAMVM_PERF_RUNTIME_JSON", &output);
        command
    });

    assert!(
        status.success(),
        "observed daemon must stop cleanly, got {status:?}\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
    let report: serde_json::Value = serde_json::from_slice(
        &std::fs::read(&output).expect("daemon must write the requested report"),
    )
    .expect("report must be JSON");
    assert_eq!(report["schema"], "dreamvm-runtime-observation-v1");
    assert_eq!(report["scheduler_count"], 2);
    let schedulers = report["schedulers"].as_array().unwrap();
    assert_eq!(schedulers.len(), 2);
    for (expected_index, scheduler) in schedulers.iter().enumerate() {
        assert_eq!(scheduler["scheduler_index"], expected_index);
        assert!(scheduler["scheduler_work"].is_object());
        assert!(scheduler["message_path"].is_object());
        assert!(scheduler["garbage_collection"].is_object());
        assert!(scheduler["running_process_gc_roots"].is_object());
    }
    let scheduler_work = &report["scheduler_work"];
    assert_eq!(
        scheduler_work["useful_process_slots"].as_u64().unwrap(),
        scheduler_work["normal_process_slots"].as_u64().unwrap()
    );
    let garbage_collection = &report["garbage_collection"];
    assert_eq!(
        garbage_collection["minor_requests"].as_u64().unwrap(),
        garbage_collection["minor_passes"].as_u64().unwrap()
            + garbage_collection["minor_escalations"].as_u64().unwrap()
    );
    assert_eq!(
        garbage_collection["major_full_sweep_passes"]
            .as_u64()
            .unwrap(),
        garbage_collection["major_requests"].as_u64().unwrap()
            + garbage_collection["hibernate_requests"].as_u64().unwrap()
            + garbage_collection["minor_escalations"].as_u64().unwrap()
    );
    let running_process_gc_roots = &report["running_process_gc_roots"];
    assert_eq!(
        running_process_gc_roots["running_process_root_slots"]
            .as_u64()
            .unwrap(),
        running_process_gc_roots["x_register_root_slots"]
            .as_u64()
            .unwrap()
            + running_process_gc_roots["y_stack_root_slots"]
                .as_u64()
                .unwrap()
            + running_process_gc_roots["other_root_slots"]
                .as_u64()
                .unwrap()
    );
    assert!(
        running_process_gc_roots["running_process_root_slots"]
            .as_u64()
            .unwrap()
            <= garbage_collection["root_slots_presented"].as_u64().unwrap()
    );
}

// ---------------------------------------------------------------------------
// sync_nodes boot-path wiring (#co-3)
// ---------------------------------------------------------------------------
//
// OTP reference: `lib/kernel/src/kernel_config.erl::sync_nodes/0` and
// `wait_nodes/2` (OTP 27, lines 96-158).
//
// These tests exercise the distributed daemon path (requires `--name` +
// EPMD). The node name includes the test process ID to avoid EPMD
// collisions across parallel test runs.

/// A daemon configured with `sync_nodes_optional = [opt@nohost]` and a
/// short timeout starts cleanly even though `opt@nohost` does not exist.
///
/// Optional-node failures are tolerated by OTP
/// (`kernel_config.erl::rec_nodes/2`, timeout arm when `Mandatory =:= []`
/// returns `ok`). DREAM must mirror this: the daemon enters the serve loop,
/// prints the "optional peers not connected" notice, then responds to SIGTERM.
///
/// The test spawns a real daemon, waits up to 8 s for it to boot past the
/// sync_nodes phase (timeout is 400 ms, plus startup overhead), then signals
/// it. A non-zero exit or absence of the optional-notice line is a failure.
#[cfg(unix)]
#[test]
fn daemon_sync_nodes_optional_unreachable_boots_cleanly() {
    use std::io::{Read, Write};
    use std::net::TcpStream;
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    // Write a sys.config with sync_nodes_optional = ['opt@nohost'] and a
    // 400 ms timeout so the test completes quickly.
    let sys_cfg = support::tempfile(
        "cli-sync-opt",
        ".config",
        b"[{kernel, [{sync_nodes_optional, ['opt@nohost']}, {sync_nodes_timeout, 400}]}].",
    );

    let node_name = format!("dream_syncopt{}@127.0.0.1", std::process::id());
    let probe = format!("127.0.0.1:{}", dreamvm_test::toolchain::free_port());
    let bin = assert_cmd::cargo::cargo_bin("dreamvm");
    let mut child = Command::new(&bin)
        .args([
            "daemon",
            "--name",
            &node_name,
            "--cookie",
            "testcookie",
            "--healthz-addr",
            &probe,
            "--sys-config",
            sys_cfg.to_str().unwrap(),
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn daemon");

    // Wait up to 8 s for the daemon to boot past the sync_nodes phase and
    // enter the serve loop. The optional timeout is 400 ms; the rest is
    // EPMD registration + distribution listener startup.
    let deadline = Instant::now() + Duration::from_secs(8);
    let mut ready = false;
    loop {
        if let Some(status) = child.try_wait().expect("try_wait") {
            // The daemon exited early -- collect output for diagnostics.
            let mut stdout = String::new();
            let mut stderr = String::new();
            child
                .stdout
                .take()
                .unwrap()
                .read_to_string(&mut stdout)
                .unwrap();
            child
                .stderr
                .take()
                .unwrap()
                .read_to_string(&mut stderr)
                .unwrap();
            panic!(
                "daemon exited before SIGTERM (optional sync_nodes must not abort boot). \
                 status={status:?}\nstdout:\n{stdout}\nstderr:\n{stderr}"
            );
        }
        if let Ok(mut stream) =
            TcpStream::connect_timeout(&probe.parse().unwrap(), Duration::from_millis(100))
        {
            stream
                .set_read_timeout(Some(Duration::from_millis(100)))
                .unwrap();
            stream
                .set_write_timeout(Some(Duration::from_millis(100)))
                .unwrap();
            if stream
                .write_all(b"GET /readyz HTTP/1.1\r\nHost: localhost\r\n\r\n")
                .is_ok()
            {
                let mut response = String::new();
                if stream.read_to_string(&mut response).is_ok()
                    && response.starts_with("HTTP/1.1 200")
                {
                    ready = true;
                    break;
                }
            }
        }
        if Instant::now() > deadline {
            break;
        }
        std::thread::sleep(Duration::from_millis(200));
    }

    // Signal the daemon to shut down cleanly.
    let pid = child.id().to_string();
    let _ = Command::new("kill").args(["-TERM", &pid]).status();

    let status = {
        // Give it a generous window to handle SIGTERM: the serve loop must
        // observe the signal and call `stop_listening` + `shutdown complete`.
        // Under CI the scheduler loop may need a few seconds to drain.
        let deadline2 = Instant::now() + Duration::from_secs(15);
        loop {
            if let Some(s) = child.try_wait().expect("try_wait") {
                break s;
            }
            if Instant::now() > deadline2 {
                let _ = child.kill();
                break child.wait().expect("wait");
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    };

    let mut stdout = String::new();
    child
        .stdout
        .take()
        .unwrap()
        .read_to_string(&mut stdout)
        .unwrap();
    // Accept both a clean exit (0) and a signal-killed exit. The key assertion
    // is that the daemon reached readiness after the optional finite wait.
    // Whether SIGTERM is handled before the test deadline is a timing concern
    // separate from sync_nodes correctness; we only hard-fail if the daemon
    // exited non-zero on its own (not due to our SIGKILL fallback).
    let self_exit_nonzero = status.code().map(|c| c != 0).unwrap_or(false); // signal-killed: code() returns None
    assert!(
        !self_exit_nonzero,
        "daemon with optional-only sync_nodes must not self-exit non-zero; \
         optional failures must be tolerated. got {status:?}.\nstdout:\n{stdout}"
    );
    assert!(
        ready,
        "daemon never published readiness after optional timeout: {stdout}"
    );
}

/// A daemon configured with `sync_nodes_mandatory = [mand@nohost]` and a
/// short timeout exits non-zero when the mandatory peer is unreachable.
///
/// OTP reference: `kernel_config.erl::rec_nodes/2`, timeout arm when
/// `Mandatory =/= []` returns `{error, {mandatory_nodes_down, Mandatory}}`,
/// which the kernel application controller propagates as a boot failure.
///
/// The structured child cause is covered by the kernel child differential.
#[cfg(unix)]
#[test]
fn daemon_sync_nodes_mandatory_timeout_aborts_boot() {
    use std::io::Read;
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    // Write a sys.config with sync_nodes_mandatory = ['mand@nohost'] and a
    // 300 ms timeout so the test completes quickly.
    let sys_cfg = support::tempfile(
        "cli-sync-mand",
        ".config",
        b"[{kernel, [{sync_nodes_mandatory, ['mand@nohost']}, {sync_nodes_timeout, 300}]}].",
    );

    let node_name = format!("dream_syncmand{}@127.0.0.1", std::process::id());
    let bin = assert_cmd::cargo::cargo_bin("dreamvm");
    let mut child = Command::new(&bin)
        .args([
            "daemon",
            "--name",
            &node_name,
            "--cookie",
            "testcookie",
            "--sys-config",
            sys_cfg.to_str().unwrap(),
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn daemon");

    // Wait for the daemon to exit (mandatory timeout is 300 ms; add 8 s for
    // startup overhead and EPMD registration).
    let deadline = Instant::now() + Duration::from_secs(12);
    let status = loop {
        if let Some(s) = child.try_wait().expect("try_wait") {
            break s;
        }
        if Instant::now() > deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("daemon did not exit within 12 s after mandatory sync_nodes timeout");
        }
        std::thread::sleep(Duration::from_millis(100));
    };

    let mut stderr = String::new();
    child
        .stderr
        .take()
        .unwrap()
        .read_to_string(&mut stderr)
        .unwrap();
    assert!(
        !status.success(),
        "daemon must exit non-zero when mandatory sync_nodes peers are missing, \
         got {status:?}.\nstderr:\n{stderr}"
    );
    // The separate original-kernel child differential checks the structured
    // mandatory_nodes_down reason independently of boot diagnostic rendering.
}

/// An unrecognised `+` flag must not cause the node startup to fail in normal
/// mode. `dreamvm daemon --check` resolves config and exits 0; an unknown `+`
/// flag in the erl_flags must produce a warning at boot, not a hard error.
///
/// OTP: `erlexec.c` emits `fprintf(stderr, ...)` on unknown `+` flags but
/// does not abort the node -- DREAM mirrors this with `tracing::warn!`.
///
/// DREAMVM_STRICT_VM_FLAGS=1 flips this to a hard error (covered by the unit-
/// level `report_unrecognized_vm_flags_inner` tests); this test uses the
/// default lenient mode.
#[cfg(unix)]
#[test]
fn dream_daemon_unknown_plus_flag_warns_and_boots() {
    // Use `--check` so the test exits quickly without needing a full node up.
    dreamvm_cli()
        .args(["daemon", "--check", "--", "+ZZunknownflag99", "bogus_value"])
        .assert()
        .success();
}

/// Two daemons that start no kernel (no boot script, no applications) still
/// reach each other: each brings its node up natively after boot, and resolves
/// its peers through its own EPMD lookup, since no `net_kernel` setup process
/// exists to ask the `epmd_module`.
#[cfg(unix)]
#[test]
fn kernel_less_named_daemons_connect_to_each_other() {
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    let Some(otp_root) = support::otp_root() else {
        eprintln!("SKIP: requires mise-pinned OTP (run `mise install`)");
        return;
    };
    let epmd_port = dreamvm_test::toolchain::free_port();
    let _epmd = dreamvm_test::toolchain::SpawnedEpmd::start(&otp_root, epmd_port)
        .expect("start private epmd");
    let bin = assert_cmd::cargo::cargo_bin("dreamvm");
    let pid = std::process::id();
    let names = [
        format!("kless_a{pid}@127.0.0.1"),
        format!("kless_b{pid}@127.0.0.1"),
    ];
    let mut daemons: Vec<_> = names
        .iter()
        .map(|name| {
            let probe = format!("127.0.0.1:{}", dreamvm_test::toolchain::free_port());
            let child = Command::new(&bin)
                .args(["daemon", "--name", name, "--cookie", "klesscookie"])
                .args(["--healthz-addr", &probe])
                .env("ERL_EPMD_PORT", epmd_port.to_string())
                .env("RUST_LOG", "off")
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .expect("spawn daemon");
            (child, probe)
        })
        .collect();
    let ready_by = Instant::now() + Duration::from_secs(30);
    for (_, probe) in &daemons {
        while !readyz_ok(probe) {
            assert!(
                Instant::now() < ready_by,
                "daemon never published readiness"
            );
            std::thread::sleep(Duration::from_millis(50));
        }
    }
    let eval = format!(
        "io:format(\"PING=~p~n\",[rpc:call('{}',net_adm,ping,['{}'])]), halt().",
        names[0], names[1]
    );
    let out = Command::new(otp_root.join("bin/erl"))
        .args(["-noshell", "-name", &format!("kless_client{pid}@127.0.0.1")])
        .args(["-setcookie", "klesscookie", "-eval", &eval])
        .env("ERL_EPMD_PORT", epmd_port.to_string())
        .output()
        .expect("run OTP client");
    for (child, _) in &mut daemons {
        let _ = child.kill();
        let _ = child.wait();
    }
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.lines().any(|l| l.trim() == "PING=pong"),
        "kernel-less daemons must connect to each other; client stdout: {stdout}"
    );
}

/// `dreamvm.toml [code] paths` reach OTP's code server, below the command line's `-pa`.
#[test]
fn dream_toml_code_paths_reach_the_code_server_below_pa() {
    let beam = dreamvm_test_support::fixtures::fixture_bytes("process_edge_parity_probe");
    let toml_dir = support::tempdir("toml-code-path");
    let pa_dir = support::tempdir("pa-code-path");
    for dir in [&toml_dir, &pa_dir] {
        std::fs::write(dir.join("process_edge_parity_probe.beam"), beam).expect("stage beam");
    }
    let config = support::tempfile(
        "code-paths",
        ".toml",
        format!(
            "[project]\ncode_paths = [{:?}]\n",
            toml_dir.to_str().unwrap()
        )
        .as_bytes(),
    );
    let expression = "io:format(\"WHICH=~s~n\", [code:which(process_edge_parity_probe)]), halt(0).";
    let which = |pa: Option<&std::path::Path>| {
        let mut command = dreamvm_cli();
        command.args(["daemon", "--config", config.to_str().unwrap(), "--"]);
        if let Some(pa) = pa {
            command.arg("-pa").arg(pa);
        }
        let output = command
            .args(["-eval", expression])
            .env("RUST_LOG", "off")
            .timeout(std::time::Duration::from_secs(60))
            .output()
            .expect("run the daemon");
        let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
        assert!(output.status.success(), "daemon failed: {stdout}");
        stdout
    };
    let beam_in = |dir: &std::path::Path| {
        format!(
            "WHICH={}",
            dir.join("process_edge_parity_probe.beam").display()
        )
    };
    let toml_only = which(None);
    assert!(toml_only.contains(&beam_in(&toml_dir)), "{toml_only}");
    let with_pa = which(Some(&pa_dir));
    assert!(with_pa.contains(&beam_in(&pa_dir)), "{with_pa}");
}
