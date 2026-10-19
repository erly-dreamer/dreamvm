//! Messages holding pids and references against C BEAM.
//!
//! A local pid is an immediate in OTP and a reference is a boxed term, so the
//! flat size a sender counts, the heap a receiver ends up with and the
//! equality of two copies record how each identity occurrence was copied. The
//! committed probe sends twenty-five shapes to receivers in both queue modes and
//! reports `{Shape, Mode, FlatSize, HeapSize, TotalHeapSize, CopiesEqual}`.
//!
//! The flat size and the equality of copies are compared with C BEAM. DREAM's
//! `process_info` heap sizes after a receive do not yet follow OTP's message
//! fragment accounting (a standing gap in the parity register), so those
//! columns are pinned to the placement DREAM gave these messages before the
//! single-copy delivery path existed: copying a message directly into the
//! receiver must place it exactly as the detached delivery did.

mod support;

use std::path::Path;
use std::process::Command;
use std::time::Duration;

use dreamvm_test_toolchain::OtpInstallation;

const WALL: Duration = Duration::from_secs(30);

fn compact_term(output: &str) -> String {
    output
        .chars()
        .filter(|character| !character.is_ascii_whitespace())
        .collect()
}

fn otp_command(otp: &OtpInstallation, fixture_dir: &Path) -> Command {
    let mut command = Command::new(otp.executable("erl").expect("pinned erl"));
    command
        .args(["+S", "1:1", "-noshell", "-boot", "no_dot_erlang", "-pz"])
        .arg(fixture_dir)
        .arg("-eval")
        .arg("io:format(\"~0p~n\", [send_identity_message_sizes:run()]), halt(0).");
    command
}

fn dream_command(otp: &OtpInstallation, fixture: &Path) -> Command {
    let mut command = Command::new(support::dream_bin());
    command
        .arg("run")
        .arg(fixture)
        .arg("send_identity_message_sizes:run/0")
        .env("DREAM_OTP_ROOT", otp.root())
        .env("DREAM_SCHEDULERS", "1")
        .env("DREAM_LOG", "off")
        .env("RUST_LOG", "off");
    command
}

#[test]
fn dream_identity_messages_match_otp_size_and_placement() {
    let Some(otp) = support::canonical_otp() else {
        return;
    };
    let fixture = dreamvm_test_fixtures::fixture_path("send_identity_message_sizes");
    let fixture_dir = fixture.parent().expect("fixture has a parent directory");
    let oracle = support::run_bounded(otp_command(&otp, fixture_dir), WALL);
    assert!(
        !oracle.timed_out && oracle.status.success(),
        "C BEAM probe failed\nstdout:\n{}\nstderr:\n{}",
        oracle.stdout,
        oracle.stderr
    );
    let dream = support::run_bounded(dream_command(&otp, &fixture), WALL);
    assert!(
        !dream.timed_out && dream.status.success(),
        "DREAM probe failed\nstdout:\n{}\nstderr:\n{}",
        dream.stdout,
        dream.stderr
    );
    assert!(
        !compact_term(&oracle.stdout).contains("timeout"),
        "C BEAM probe timed out a receiver: {}",
        oracle.stdout
    );
    let oracle_rows = rows(&compact_term(&oracle.stdout));
    let dream_rows = rows(&compact_term(&dream.stdout));
    assert_eq!(dream_rows.len(), oracle_rows.len());
    for (dream_row, oracle_row) in dream_rows.iter().zip(&oracle_rows) {
        assert_eq!(
            (&dream_row[0], &dream_row[1], &dream_row[2], &dream_row[5]),
            (
                &oracle_row[0],
                &oracle_row[1],
                &oracle_row[2],
                &oracle_row[5]
            ),
            "shape, mode, flat size and copy equality must match C BEAM"
        );
    }
    let placement: Vec<(String, String)> = dream_rows
        .iter()
        .map(|row| (row[3].clone(), row[4].clone()))
        .collect();
    let pinned: Vec<(String, String)> = DREAM_PLACEMENT
        .iter()
        .map(|(heap, total)| ((*heap).to_owned(), (*total).to_owned()))
        .collect();
    assert_eq!(placement, pinned, "message placement drifted");
}

/// `(heap_size, total_heap_size)` per row, in probe order.
const DREAM_PLACEMENT: [(&str, &str); 50] = [
    ("233", "233"),
    ("233", "233"),
    ("233", "233"),
    ("233", "233"),
    ("233", "233"),
    ("233", "233"),
    ("233", "233"),
    ("233", "233"),
    ("233", "233"),
    ("233", "233"),
    ("233", "836"),
    ("233", "233"),
    ("233", "489"),
    ("233", "233"),
    ("233", "233"),
    ("233", "233"),
    ("233", "233"),
    ("233", "233"),
    ("233", "233"),
    ("233", "233"),
    ("233", "233"),
    ("233", "233"),
    ("233", "233"),
    ("233", "233"),
    ("233", "233"),
    ("233", "233"),
    ("233", "233"),
    ("233", "233"),
    ("233", "233"),
    ("233", "233"),
    ("233", "236"),
    ("233", "233"),
    ("233", "239"),
    ("233", "233"),
    ("233", "244"),
    ("233", "233"),
    ("233", "276"),
    ("233", "233"),
    ("233", "236"),
    ("233", "233"),
    ("233", "236"),
    ("233", "233"),
    ("233", "233"),
    ("233", "233"),
    ("233", "233"),
    ("233", "233"),
    ("233", "233"),
    ("233", "233"),
    ("233", "233"),
    ("233", "233"),
];

fn rows(term: &str) -> Vec<Vec<String>> {
    term.trim_start_matches('[')
        .trim_end_matches(']')
        .split("},{")
        .map(|row| {
            row.trim_matches(|c| c == '{' || c == '}')
                .split(',')
                .map(str::to_owned)
                .collect()
        })
        .collect()
}
