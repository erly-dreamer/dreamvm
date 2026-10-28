//! Messages holding pids and references against C BEAM.
//!
//! A local pid is an immediate in OTP and a reference is a boxed term, so the
//! flat size a sender counts, the heap a receiver ends up with and the
//! equality of two copies record how each identity occurrence was copied. The
//! committed probe sends twenty-five shapes to receivers in both queue modes and
//! reports `{Shape, Mode, FlatSize, HeapSize, TotalHeapSize, CopiesEqual}`.
//!
//! Every column is compared with C BEAM: the flat size, the equality of
//! copies, and the `heap_size` and `total_heap_size` a receiver reports after
//! taking the message, which record whether the message landed on the heap or
//! in an attached fragment. The shapes are built at run time because OTP sends
//! a module literal by reference, and the receiver yields once so that the
//! collection a message larger than its free heap asks for has run, as it does
//! when a BIF returns in OTP.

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
    for (index, (dream_row, oracle_row)) in dream_rows.iter().zip(&oracle_rows).enumerate() {
        let dream_placement = (dream_row[3].as_str(), dream_row[4].as_str());
        let oracle_placement = (oracle_row[3].as_str(), oracle_row[4].as_str());
        if let Some((_, pinned, reason)) = KNOWN_GAPS.iter().find(|(row, ..)| *row == index) {
            assert_eq!(
                dream_placement, *pinned,
                "row {index} moved; {reason} has landed, so the pin retires"
            );
            continue;
        }
        assert_eq!(
            dream_placement, oracle_placement,
            "row {index}: heap_size and total_heap_size after a receive must match C BEAM"
        );
    }
}

fn assert_send_copy_oracle(function: &str, expected: &str) {
    let Some(otp) = support::canonical_otp() else {
        return;
    };
    let fixture = dreamvm_test_fixtures::fixture_path("send_identity_message_sizes");
    let fixture_dir = fixture.parent().expect("fixture has a parent directory");
    let mut oracle = Command::new(otp.executable("erl").expect("pinned erl"));
    oracle
        .args(["+S", "1:1", "-noshell", "-boot", "no_dot_erlang", "-pz"])
        .arg(fixture_dir)
        .arg("-eval")
        .arg(format!(
            r#"io:format("~0p~n", [send_identity_message_sizes:{function}()]), halt(0)."#
        ));
    let oracle = support::run_bounded(oracle, WALL);
    assert!(
        !oracle.timed_out && oracle.status.success(),
        "OTP: {}",
        oracle.stderr
    );
    let mut dream = Command::new(support::dream_bin());
    dream
        .arg("run")
        .arg(fixture)
        .arg(format!("send_identity_message_sizes:{function}/0"))
        .env("DREAM_OTP_ROOT", otp.root())
        .env("DREAM_SCHEDULERS", "1")
        .env("DREAM_LOG", "off")
        .env("RUST_LOG", "off");
    let dream = support::run_bounded(dream, WALL);
    assert!(
        !dream.timed_out && dream.status.success(),
        "DREAM: {}",
        dream.stderr
    );
    let actual_otp = compact_term(&oracle.stdout);
    assert_eq!(actual_otp, expected, "pinned OTP control");
    assert_eq!(compact_term(&dream.stdout), actual_otp, "sender copy debit");
}

#[test]
fn send_copy_reductions_match_otp_at_word_boundary() {
    assert_send_copy_oracle("send_copy_boundary", "[0,0,1]");
}

#[test]
fn send_copy_reductions_expand_sharing_and_exclude_literals() {
    assert_send_copy_oracle("send_copy_shapes", "[2,0,1]");
}

#[test]
fn send_copy_reductions_follow_live_alias_and_self_placement() {
    assert_send_copy_oracle("send_copy_destinations", "[1,1,1,0,0,0,1,1]");
}

#[test]
fn self_alias_copy_reductions_match_otp_in_both_queue_modes() {
    assert_send_copy_oracle("send_copy_self_alias", "[1,2,0,1,2,false,false]");
}

#[test]
fn send_copy_retains_global_fun_identity_across_two_hops() {
    assert_send_copy_oracle("send_copy_global_fun_two_hops", "[0,0,true]");
}

#[test]
fn beam_alias_reply_copy_matches_otp() {
    assert_send_copy_oracle("fiber_alias_copy_oracle", "[1,true]");
}

#[test]
fn sequential_token_copy_charges_follow_destination_purpose() {
    assert_send_copy_oracle("send_copy_seq_boundaries", "[0,0,1,1]");
}

#[test]
fn ordinary_trace_keeps_on_heap_self_send_shared() {
    assert_send_copy_oracle("send_copy_traced_self", "[0,true]");
}

#[test]
fn self_send_services_older_signal_and_receive_trace() {
    assert_send_copy_oracle("send_copy_self_gates", "[0,true]");
}

#[test]
fn self_send_gate_progress_preserves_identity_with_unconstrained_heap() {
    assert_send_copy_oracle("send_copy_self_gates_unconstrained", "[true]");
}

/// Probe rows (shape order, `on_heap` before `off_heap`) whose placement still
/// differs from C BEAM, with the placement DREAM gives them and why.
const KNOWN_GAPS: [(usize, (&str, &str), &str); 0] = [];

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
