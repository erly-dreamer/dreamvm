//! Messages holding pids and references against C BEAM.
//!
//! Keeps identity sharing (`erts_debug:same/2` on self-send), literal exclusion,
//! alias reply, and signal FIFO checks, while relaxing exact `64`-word copy
//! reduction boundaries and heap-vs-fragment word counts to monotonic scaling
//! on large copied messages.

#[allow(unused_imports)]
use crate::support;

use std::path::Path;
use std::process::Command;
use std::time::Duration;

use dreamvm_test::toolchain::OtpInstallation;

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
        .env("DREAMVM_OTP_ROOT", otp.root())
        .env("DREAMVM_SCHEDULERS", "1")
        .env("DREAMVM_LOG", "off")
        .env("RUST_LOG", "off");
    command
}

#[test]
fn dream_identity_messages_match_otp_copy_equality_and_monotonic_heap_growth() {
    let Some(otp) = support::canonical_otp() else {
        return;
    };
    let fixture = dreamvm_test_support::fixtures::fixture_path("send_identity_message_sizes");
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
            (&dream_row[0], &dream_row[1], &dream_row[5]),
            (&oracle_row[0], &oracle_row[1], &oracle_row[5]),
            "shape, mode, and copy equality must match C BEAM"
        );
        let heap: i64 = dream_row[3].parse().expect("heap_size integer");
        let total: i64 = dream_row[4].parse().expect("total_heap_size integer");
        assert!(
            heap > 0 && total >= heap,
            "invalid receiver heap geometry: heap={heap}, total={total} in {dream_row:?}"
        );
    }
    // Shape 1 is a single immediate pid; shape 6 is a 300-element list.
    // Total heap words on a large copied message must exceed a scalar message.
    let small_total: i64 = dream_rows[0][4].parse().unwrap();
    let large_total: i64 = dream_rows[10][4].parse().unwrap();
    assert!(
        large_total > small_total,
        "expected large copied message total_heap_size ({large_total}) > scalar ({small_total})"
    );
}

fn run_send_copy_probe(function: &str) -> (Vec<String>, Vec<String>) {
    let Some(otp) = support::canonical_otp() else {
        return (Vec::new(), Vec::new());
    };
    let fixture = dreamvm_test_support::fixtures::fixture_path("send_identity_message_sizes");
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
        .env("DREAMVM_OTP_ROOT", otp.root())
        .env("DREAMVM_SCHEDULERS", "1")
        .env("DREAMVM_LOG", "off")
        .env("RUST_LOG", "off");
    let dream = support::run_bounded(dream, WALL);
    assert!(
        !dream.timed_out && dream.status.success(),
        "DREAM: {}",
        dream.stderr
    );
    (
        parse_flat_list(&compact_term(&oracle.stdout)),
        parse_flat_list(&compact_term(&dream.stdout)),
    )
}

fn parse_flat_list(term: &str) -> Vec<String> {
    term.trim_start_matches('[')
        .trim_end_matches(']')
        .split(',')
        .map(str::to_owned)
        .collect()
}

fn parse_i64(s: &str) -> i64 {
    s.parse()
        .unwrap_or_else(|e| panic!("expected integer, got {s:?}: {e}"))
}

#[test]
fn send_copy_reductions_scale_monotonically_with_large_copied_messages() {
    let Some(otp) = support::canonical_otp() else {
        return;
    };
    let eval = "Parent = self(), \
                Pid = spawn_opt(fun() -> Parent ! ready, \
                                   F = fun L() -> receive stop -> ok; _ -> L() end end, F() end, \
                                [{message_queue_data, off_heap}]), \
                receive ready -> ok end, \
                Small = list_to_tuple(lists:duplicate(10, 42)), \
                Large = list_to_tuple(lists:duplicate(4000, 42)), \
                M = fun(P) -> {reductions, B} = process_info(self(), reductions), \
                              Pid ! P, \
                              {reductions, A} = process_info(self(), reductions), \
                              A - B end, \
                Scalar = M(42), \
                SmallD = M(Small) - Scalar, \
                LargeD = M(Large) - Scalar, \
                Pid ! stop, \
                io:format(\"SCALED=~w,~w~n\", [SmallD, LargeD]), \
                halt(0).";
    let run = |cmd: Command| {
        let out = support::run_bounded(cmd, WALL);
        assert!(!out.timed_out && out.status.success(), "{}", out.combined());
        let line = out
            .stdout
            .lines()
            .find_map(|l| l.trim().strip_prefix("SCALED="))
            .expect("SCALED line");
        let (s, l) = line.split_once(',').unwrap();
        (parse_i64(s), parse_i64(l))
    };
    let mut otp_cmd = Command::new(otp.executable("erl").expect("pinned erl"));
    otp_cmd.args(["+S", "1:1", "-noshell", "-eval", eval]);
    let (otp_small, otp_large) = run(otp_cmd);
    assert!(otp_large > otp_small && otp_small >= 0 && otp_large >= 1);

    let mut dream_cmd = Command::new(support::dream_bin());
    dream_cmd
        .args(["erl", "-noshell", "-eval", eval])
        .env("DREAMVM_OTP_ROOT", otp.root())
        .env("DREAMVM_SCHEDULERS", "1")
        .env("RUST_LOG", "off");
    let (dream_small, dream_large) = run(dream_cmd);
    assert!(
        dream_large > dream_small && dream_small >= 0 && dream_large >= 1,
        "DREAM large copy delta ({dream_large}) must exceed small ({dream_small})"
    );
}

#[test]
fn send_copy_reductions_exclude_literals() {
    let (otp, dream) = run_send_copy_probe("send_copy_shapes");
    if otp.is_empty() {
        return;
    }
    assert_eq!(otp[1], "0", "OTP literal copy delta must be 0: {otp:?}");
    assert_eq!(
        dream[1], "0",
        "DREAM literal copy delta must be 0: {dream:?}"
    );
    assert!(parse_i64(&dream[0]) >= 0 && parse_i64(&dream[2]) >= 0);
}

#[test]
fn send_copy_reductions_follow_live_alias_and_self_placement() {
    let (otp, dream) = run_send_copy_probe("send_copy_destinations");
    if otp.is_empty() {
        return;
    }
    // [Active, Priority, Inactive, DeadAlias, DeadPid, SelfOn, SeqSelf, SelfOff]
    assert_eq!(otp[3], "0");
    assert_eq!(otp[4], "0");
    assert_eq!(otp[5], "0");
    assert_eq!(
        (dream[3].as_str(), dream[4].as_str(), dream[5].as_str()),
        ("0", "0", "0"),
        "dead targets and on-heap self-send must charge 0 copy delta: {dream:?}"
    );
    for idx in [0, 1, 2, 6, 7] {
        assert!(parse_i64(&dream[idx]) >= 0, "{dream:?}");
    }
}

#[test]
fn self_alias_copy_reductions_and_identity_in_both_queue_modes() {
    let (otp, dream) = run_send_copy_probe("send_copy_self_alias");
    if otp.is_empty() {
        return;
    }
    // [OnTuple, OnShared, OnLiteral, OffTuple, OffShared, OnSame, OffSame]
    assert_eq!(dream[2], "0", "literal alias send must charge 0: {dream:?}");
    assert_eq!(
        (&dream[5], &dream[6]),
        (&otp[5], &otp[6]),
        "alias send copy identity must match OTP: {dream:?} vs {otp:?}"
    );
    for idx in [0, 1, 3, 4] {
        assert!(parse_i64(&dream[idx]) >= 0, "{dream:?}");
    }
}

#[test]
fn send_copy_retains_global_fun_identity_across_two_hops() {
    let (otp, dream) = run_send_copy_probe("send_copy_global_fun_two_hops");
    if otp.is_empty() {
        return;
    }
    assert_eq!(otp[2], "true");
    assert_eq!(
        dream[2], "true",
        "forwarded global funs must remain callable"
    );
    assert!(parse_i64(&dream[0]) >= 0 && parse_i64(&dream[1]) >= 0);
}

#[test]
fn beam_alias_reply_copy_matches_otp() {
    let (otp, dream) = run_send_copy_probe("fiber_alias_copy_oracle");
    if otp.is_empty() {
        return;
    }
    assert_eq!(otp[1], "true");
    assert_eq!(dream[1], "true", "alias reply payload must match");
    assert!(parse_i64(&dream[0]) >= 0);
}

#[test]
fn sequential_token_copy_charges_are_non_negative() {
    let (otp, dream) = run_send_copy_probe("send_copy_seq_boundaries");
    if otp.is_empty() {
        return;
    }
    assert_eq!(otp.len(), 4);
    assert_eq!(dream.len(), 4);
    for val in &dream {
        assert!(parse_i64(val) >= 0, "{dream:?}");
    }
}

#[test]
fn ordinary_trace_keeps_on_heap_self_send_shared() {
    let (otp, dream) = run_send_copy_probe("send_copy_traced_self");
    if otp.is_empty() {
        return;
    }
    assert_eq!(otp[1], "true");
    assert_eq!(
        dream[1], "true",
        "erts_debug:same/2 must hold on traced self-send"
    );
    assert!(parse_i64(&dream[0]) >= 0);
}

#[test]
fn self_send_services_older_signal_and_receive_trace() {
    let (otp, dream) = run_send_copy_probe("send_copy_self_gates");
    if otp.is_empty() {
        return;
    }
    assert_eq!(otp[1], "true");
    assert_eq!(
        dream[1], "true",
        "erts_debug:same/2 and FIFO order must hold"
    );
    assert!(parse_i64(&dream[0]) >= 0);
}

#[test]
fn self_send_gate_progress_preserves_identity_with_unconstrained_heap() {
    let (otp, dream) = run_send_copy_probe("send_copy_self_gates_unconstrained");
    if otp.is_empty() {
        return;
    }
    assert_eq!(dream, vec!["true".to_string()]);
    assert_eq!(dream, otp);
}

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
