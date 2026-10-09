//! The ordinary CLI reports the pinned memory-query semantics without test
//! certification or a private allocator feature. The existing real-BEAM
//! fixture checks categories, snapshot relationships, traversal and errors.

mod support;

use std::path::Path;
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

use dreamvm_test_toolchain::OtpInstallation;

const WALL: Duration = Duration::from_secs(60);

struct ChildGuard(Option<Child>);

impl Drop for ChildGuard {
    fn drop(&mut self) {
        if let Some(mut child) = self.0.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

fn run_bounded(label: &str, mut command: Command) -> Output {
    let mut child = ChildGuard(Some(
        command
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap_or_else(|error| panic!("start {label}: {error}")),
    ));
    let deadline = Instant::now() + WALL;
    let timed_out = loop {
        let process = child.0.as_mut().expect("original child retained");
        if process.try_wait().expect("poll memory fixture").is_some() {
            break false;
        }
        if Instant::now() >= deadline {
            let _ = process.kill();
            break true;
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    let output = child
        .0
        .take()
        .expect("original child retained")
        .wait_with_output()
        .expect("collect memory fixture");
    assert!(
        !timed_out && output.status.success(),
        "{label} timed_out={timed_out}, status={}:\nstdout:\n{}\nstderr:\n{}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
    output
}

fn result(output: &Output) -> String {
    // This fixture returns only a list of atoms and booleans, so whitespace is
    // formatting rather than data. Keep every element and its original order.
    String::from_utf8(output.stdout.clone())
        .expect("memory result is UTF-8")
        .chars()
        .filter(|character| !character.is_ascii_whitespace())
        .collect()
}

#[test]
fn ordinary_run_memory_query_matches_pinned_otp() {
    let otp = OtpInstallation::discover().expect("pinned OTP must be installed");
    let fixture_dir =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../dreamvm-test-fixtures/fixtures");
    let fixture = fixture_dir.join("memory_query_parity.beam");
    assert!(fixture.is_file(), "committed memory fixture must exist");

    let mut oracle = Command::new(otp.executable("erl").expect("pinned erl"));
    oracle
        .args(["+S", "1:1", "-noshell", "-boot", "no_dot_erlang", "-pz"])
        .arg(&fixture_dir)
        .args([
            "-eval",
            "io:format(\"~w~n\", [memory_query_parity:run()]), halt().",
        ]);
    let expected = run_bounded("pinned OTP", oracle);

    let mut dream = Command::new(support::dream_bin());
    dream
        .arg("run")
        .arg(&fixture)
        .arg("memory_query_parity:run/0")
        .env("DREAM_OTP_ROOT", otp.root())
        .env("DREAM_LOG", "off")
        .env("RUST_LOG", "off");
    let actual = run_bounded("ordinary DREAM CLI", dream);
    assert_eq!(
        result(&actual),
        result(&expected),
        "ordinary run must preserve the complete pinned memory fixture result"
    );
}
