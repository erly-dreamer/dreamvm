//! Cancelling `dreamvm build` also cancels the active BEAM build tool.

#[allow(unused_imports)]
use crate::support;

use std::os::unix::fs::PermissionsExt as _;
use std::os::unix::process::ExitStatusExt as _;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use rustix::process::{Pid, Signal};
use support::{dream_bin, tempdir};

fn wait_for(path: &Path, timeout: Duration) {
    let started = Instant::now();
    while !path.exists() {
        assert!(
            started.elapsed() < timeout,
            "timed out waiting for {}",
            path.display()
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn pid_from(path: &Path) -> Pid {
    let raw = std::fs::read_to_string(path)
        .unwrap_or_else(|error| panic!("cannot read {}: {error}", path.display()))
        .trim()
        .parse()
        .unwrap_or_else(|error| panic!("{} does not contain a pid: {error}", path.display()));
    Pid::from_raw(raw).expect("a child pid is nonzero")
}

fn wait_for_exit(child: &mut std::process::Child, timeout: Duration) -> std::process::ExitStatus {
    let started = Instant::now();
    loop {
        match child.try_wait().expect("poll dreamvm build") {
            Some(status) => return status,
            None if started.elapsed() < timeout => {
                std::thread::sleep(Duration::from_millis(10));
            }
            None => {
                let _ = child.kill();
                let _ = child.wait();
                panic!("dreamvm build did not exit after its termination signal");
            }
        }
    }
}

fn assert_signal_cleans_up_producer(signal: Signal) {
    let workspace = tempdir("producer-signal-cleanup");
    let project = workspace.join("project");
    let scratch = workspace.join("scratch");
    let producer_pid_path = workspace.join("producer.pid");
    let descendant_pid_path = workspace.join("descendant.pid");
    let descendant_marker = workspace.join("descendant-survived");
    std::fs::create_dir_all(&project).expect("create producer project");
    std::fs::create_dir_all(&scratch).expect("create build scratch directory");
    std::fs::write(project.join("rebar.config"), "[].\n").expect("write rebar fixture");

    let tool = workspace.join("blocking-rebar3");
    std::fs::write(
        &tool,
        "#!/bin/sh\n\
         printf '%s\\n' \"$$\" > \"$DREAMVM_TEST_PRODUCER_PID\"\n\
         (sleep 1; printf survived > \"$DREAMVM_TEST_DESCENDANT_MARKER\") &\n\
         printf '%s\\n' \"$!\" > \"$DREAMVM_TEST_DESCENDANT_PID\"\n\
         sleep 30\n",
    )
    .expect("write blocking producer");
    let mut permissions = std::fs::metadata(&tool).unwrap().permissions();
    permissions.set_mode(0o755);
    std::fs::set_permissions(&tool, permissions).expect("make producer executable");

    let manifest = workspace.join("dreamvm.toml");
    std::fs::write(
        &manifest,
        format!(
            "[project]\nruntime = \"otp\"\n\n[[project.beam_projects]]\nkind = \"rebar3\"\nproject = \"project\"\ntool = {:?}\n",
            tool.display().to_string()
        ),
    )
    .expect("write build manifest");

    let mut build = Command::new(dream_bin())
        .args(["build", "--manifest"])
        .arg(&manifest)
        .args(["--scratch-dir"])
        .arg(&scratch)
        .env("DREAMVM_TEST_PRODUCER_PID", &producer_pid_path)
        .env("DREAMVM_TEST_DESCENDANT_PID", &descendant_pid_path)
        .env("DREAMVM_TEST_DESCENDANT_MARKER", &descendant_marker)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn dreamvm build");

    wait_for(&producer_pid_path, Duration::from_secs(10));
    wait_for(&descendant_pid_path, Duration::from_secs(10));
    let producer_pid = pid_from(&producer_pid_path);
    let descendant_pid = pid_from(&descendant_pid_path);
    rustix::process::kill_process(Pid::from_child(&build), signal).expect("signal dreamvm build");
    let status = wait_for_exit(&mut build, Duration::from_secs(5));

    std::thread::sleep(Duration::from_millis(1200));
    let descendant_survived = descendant_marker.exists();
    let producer_alive = rustix::process::test_kill_process(producer_pid).is_ok();
    let descendant_alive = rustix::process::test_kill_process(descendant_pid).is_ok();

    // Keep a failing regression run from leaving the fixture processes behind.
    let _ = rustix::process::kill_process_group(producer_pid, Signal::KILL);
    let _ = std::fs::remove_dir_all(&workspace);

    assert_eq!(status.signal(), Some(signal.as_raw()));
    assert!(
        !descendant_survived,
        "the producer descendant kept running after dreamvm build was cancelled"
    );
    assert!(!producer_alive, "the producer survived build cancellation");
    assert!(
        !descendant_alive,
        "the producer descendant survived build cancellation"
    );
}

#[test]
fn sigint_and_sigterm_stop_the_active_producer_group() {
    for signal in [Signal::INT, Signal::TERM] {
        assert_signal_cleans_up_producer(signal);
    }
}

#[test]
fn producer_supervisor_preserves_failure_status_and_output() {
    let workspace = tempdir("producer-supervisor-status");
    let project = workspace.join("project");
    let scratch = workspace.join("scratch");
    std::fs::create_dir_all(&project).expect("create producer project");
    std::fs::create_dir_all(&scratch).expect("create build scratch directory");
    std::fs::write(project.join("rebar.config"), "[].\n").expect("write rebar fixture");

    let tool = workspace.join("failing-rebar3");
    std::fs::write(
        &tool,
        "#!/bin/sh\nprintf 'producer-stdout\\n'\nprintf 'producer-stderr\\n' >&2\nexit 17\n",
    )
    .expect("write failing producer");
    let mut permissions = std::fs::metadata(&tool).unwrap().permissions();
    permissions.set_mode(0o755);
    std::fs::set_permissions(&tool, permissions).expect("make producer executable");

    let manifest = workspace.join("dreamvm.toml");
    std::fs::write(
        &manifest,
        format!(
            "[project]\nruntime = \"otp\"\n\n[[project.beam_projects]]\nkind = \"rebar3\"\nproject = \"project\"\ntool = {:?}\n",
            tool.display().to_string()
        ),
    )
    .expect("write build manifest");

    let output = Command::new(dream_bin())
        .args(["build", "--manifest"])
        .arg(&manifest)
        .args(["--scratch-dir"])
        .arg(&scratch)
        .output()
        .expect("run dreamvm build");
    let stderr = String::from_utf8_lossy(&output.stderr);

    let _ = std::fs::remove_dir_all(&workspace);
    assert_eq!(output.status.code(), Some(5), "{stderr}");
    assert!(stderr.contains("exit status: 17"), "{stderr}");
    assert!(stderr.contains("producer-stdout"), "{stderr}");
    assert!(stderr.contains("producer-stderr"), "{stderr}");
}
