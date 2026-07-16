//! Spawn-port close semantics against the pinned OTP runtime.

#![cfg(unix)]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use dreamvm_port::{Port, PortConfig};
use dreamvm_test_toolchain::OtpInstallation;

const MARKER_ENV: &str = "DREAM_SPAWN_PORT_CLOSE_MARKER";
const CHILD_SCRIPT: &str = "trap '' PIPE; read _ || :; { printf probe; } 2>/dev/null; rc=$?; printf '%s' \"$rc\" > \"$DREAM_SPAWN_PORT_CLOSE_MARKER\"";

static NEXT_MARKER: AtomicU64 = AtomicU64::new(0);

struct Marker(PathBuf);

impl Marker {
    fn unique(runtime: &str) -> Self {
        let sequence = NEXT_MARKER.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "dreamvm-spawn-port-close-{runtime}-{}-{sequence}",
            std::process::id()
        ));
        let _ = fs::remove_file(&path);
        Self(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }

    fn wait_for_status(&self) -> String {
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            if let Ok(status) = fs::read_to_string(&self.0) {
                return status;
            }
            assert!(
                Instant::now() < deadline,
                "child did not survive descriptor close long enough to write {}",
                self.0.display()
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

impl Drop for Marker {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

fn erl_string(value: &str) -> String {
    value.replace('\\', "\\\\").replace('"', "\\\"")
}

fn otp_close_status(marker: &Marker) -> String {
    let otp = OtpInstallation::discover().expect("preflight requires the pinned OTP toolchain");
    let erl = otp
        .executable("erl")
        .expect("OTP installation contains erl");
    let marker_path = erl_string(&marker.path().to_string_lossy());
    let child_script = erl_string(CHILD_SCRIPT);
    let eval = format!(
        "P = open_port({{spawn_executable, \"/bin/sh\"}}, \
         [binary, {{args, [\"-c\", \"{child_script}\"]}}, \
          {{env, [{{\"{MARKER_ENV}\", \"{marker_path}\"}}]}}]), \
         true = port_close(P), timer:sleep(100), halt()."
    );
    let output = Command::new(erl)
        .args(["-noshell", "-eval", &eval])
        .output()
        .expect("run spawn-port close probe on OTP");
    assert!(
        output.status.success(),
        "OTP spawn-port probe failed: stdout={} stderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    marker.wait_for_status()
}

fn dream_close_status(marker: &Marker) -> String {
    let runtime = tokio::runtime::Runtime::new().expect("test tokio runtime");
    let handle = runtime.handle().clone();
    let node = erly_symbols::Atom::from_utf8(b"nonode@nohost").expect("static node atom");
    let id = erly_symbols::Port::new(node.clone(), 1, 0);
    let owner = erly_symbols::Pid::new(node, 1, 0, 0);
    let config = PortConfig {
        program: "/bin/sh".to_owned(),
        args: vec!["-c".to_owned(), CHILD_SCRIPT.to_owned()],
        env: vec![(
            MARKER_ENV.to_owned(),
            Some(marker.path().to_string_lossy().into_owned()),
        )],
        binary_mode: true,
        ..PortConfig::default()
    };
    let mut port = Port::spawn(
        &config,
        id,
        owner,
        &handle,
        std::sync::Arc::new(tokio::sync::Notify::new()),
    )
    .expect("spawn DREAM port child");
    port.close(&handle);
    marker.wait_for_status()
}

#[test]
fn explicit_close_drops_both_descriptors_without_killing_child() {
    let otp_marker = Marker::unique("otp");
    let otp_status = otp_close_status(&otp_marker);
    assert_ne!(
        otp_status, "0",
        "test premise: OTP closes the child data descriptor before command EOF"
    );

    let dream_marker = Marker::unique("dream");
    let dream_status = dream_close_status(&dream_marker);
    assert_eq!(
        dream_status, otp_status,
        "DREAM must close the data descriptor as well as the command descriptor, while leaving the child alive to observe both closures"
    );
}
