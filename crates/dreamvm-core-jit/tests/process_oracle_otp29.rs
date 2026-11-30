#![forbid(unsafe_code)]
#![allow(missing_docs, clippy::missing_errors_doc, clippy::missing_panics_doc)]

#[path = "common/micro_oracle_harness.rs"]
mod micro_oracle_harness;

use std::collections::BTreeSet;
use std::path::Path;
use std::process::Command;
use std::time::Duration;

use dreamvm_test::toolchain::output_bounded;
use micro_oracle_harness::{DualExecOutcome, MicroCoreHarness, parse_term_notation};
use serde::Deserialize;

#[derive(Debug, Deserialize)]
struct ProcessOracleFile {
    provenance: ProcessOracleProvenance,
    entries: Vec<ProcessOracleEntry>,
}

#[derive(Debug, Deserialize)]
struct ProcessOracleProvenance {
    otp_version: String,
}

#[derive(Debug, Deserialize)]
struct ProcessOracleEntry {
    name: String,
    expected_kind: String,
    expected_value: String,
}

#[test]
fn all_8_process_oracle_entries_match_otp29_across_interp_and_cranelift_jit() {
    let oracle_path =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/oracles/process_oracle.toml");
    let oracle_text = std::fs::read_to_string(&oracle_path).expect("read process_oracle.toml");
    let oracle: ProcessOracleFile =
        toml::from_str(&oracle_text).expect("parse process_oracle.toml");
    assert_eq!(oracle.provenance.otp_version, "29.1.2");
    assert_eq!(oracle.entries.len(), 8);
    let names: BTreeSet<&str> = oracle.entries.iter().map(|e| e.name.as_str()).collect();
    assert_eq!(
        names.len(),
        8,
        "process_oracle.toml entry names must be unique"
    );

    let scratch = tempfile::tempdir().expect("tempdir");
    let scratch_dir = scratch.path();

    let erl_src = r#"-module(proc_oracle_suite).
-export([
    spawn_alive_probe/0,
    park_forever/0,
    linked_abnormal_non_trapping_victim/0,
    trap_exit_abnormal_mailbox_len/0,
    normal_exit_non_trapping_mailbox_len/0,
    monitor_down_count/0,
    demonitor_flush_down_count/0,
    trapping_park_victim/1,
    kill_trapping_victim/0,
    normal_exit_trapping_mailbox_len/0,
    count_downs/1
]).

park_forever() ->
    receive after infinity -> ok end.

spawn_alive_probe() ->
    Pid = spawn(?MODULE, park_forever, []),
    Alive = is_process_alive(Pid),
    exit(Pid, kill),
    Alive.

linked_abnormal_non_trapping_victim() ->
    spawn_link(fun() -> exit(boom) end),
    receive after 500 -> stayed_alive end.

trap_exit_abnormal_mailbox_len() ->
    process_flag(trap_exit, true),
    {Pid, Ref} = spawn_opt(fun() -> exit(boom) end, [link, monitor]),
    receive {'DOWN', Ref, process, Pid, boom} -> ok end,
    {message_queue_len, N} = process_info(self(), message_queue_len),
    N.

normal_exit_non_trapping_mailbox_len() ->
    {Pid, Ref} = spawn_opt(fun() -> ok end, [link, monitor]),
    receive {'DOWN', Ref, process, Pid, normal} -> ok end,
    {message_queue_len, N} = process_info(self(), message_queue_len),
    N.

monitor_down_count() ->
    T = spawn(fun() -> ok end),
    _Ref = monitor(process, T),
    timer:sleep(20),
    count_downs(0).

demonitor_flush_down_count() ->
    T = spawn(fun() -> ok end),
    Ref = monitor(process, T),
    timer:sleep(20),
    demonitor(Ref, [flush]),
    count_downs(0).

count_downs(Acc) ->
    receive
        {'DOWN', _, process, _, _} -> count_downs(Acc + 1)
    after 0 ->
        Acc
    end.

trapping_park_victim(Ctrl) ->
    process_flag(trap_exit, true),
    Ctrl ! {armed, self()},
    receive
        {'EXIT', _, _} -> exit(delivered_exit_msg_illegally)
    end.

kill_trapping_victim() ->
    Ctrl = self(),
    {V, Ref} = spawn_monitor(fun() -> trapping_park_victim(Ctrl) end),
    receive {armed, V} -> ok end,
    exit(V, kill),
    receive {'DOWN', Ref, process, V, Reason} -> Reason end.

normal_exit_trapping_mailbox_len() ->
    process_flag(trap_exit, true),
    {Pid, Ref} = spawn_opt(fun() -> ok end, [link, monitor]),
    receive {'DOWN', Ref, process, Pid, normal} -> ok end,
    {message_queue_len, N} = process_info(self(), message_queue_len),
    N.
"#;

    let erl_path = scratch_dir.join("proc_oracle_suite.erl");
    std::fs::write(&erl_path, erl_src).unwrap();
    let otp = dreamvm_test::toolchain::OtpInstallation::discover()
        .expect("pinned OTP installation required");
    otp.require_canonical_beam()
        .expect("canonical C BEAM required");
    let erlc = otp.executable("erlc").expect("erlc executable");
    let status = output_bounded(
        Command::new(erlc).args([
            "-o",
            scratch_dir.to_str().unwrap(),
            erl_path.to_str().unwrap(),
        ]),
        Duration::from_secs(20),
    )
    .status;
    assert!(status.success(), "erlc must compile proc_oracle_suite.erl");

    let mut harness = MicroCoreHarness::new();
    harness.load_otp_stdlib_module("timer");
    let beam_bytes = std::fs::read(scratch_dir.join("proc_oracle_suite.beam")).unwrap();
    harness.load_beam_bytes(&beam_bytes, "proc_oracle_suite");

    let mut verified = 0usize;

    for entry in &oracle.entries {
        match entry.name.as_str() {
            "spawn_registers_pid_in_table" => {
                assert_eq!(entry.expected_kind, "pid_in_table");
                let expected = parse_term_notation(&entry.expected_value).unwrap();
                let out = harness.call_dual("proc_oracle_suite", "spawn_alive_probe", &[], true);
                assert_eq!(out, DualExecOutcome::Value(expected), "{}", entry.name);
                verified += 1;
            }
            "linked_abnormal_exit_kills_non_trapping" => {
                assert_eq!(entry.expected_kind, "exit_reason");
                let expected = parse_term_notation(&entry.expected_value).unwrap();
                let out = harness.call_dual(
                    "proc_oracle_suite",
                    "linked_abnormal_non_trapping_victim",
                    &[],
                    true,
                );
                assert_eq!(
                    out,
                    DualExecOutcome::Exited(expected),
                    "{}: a non-trapping linked partner must be killed by the exit signal",
                    entry.name
                );
                verified += 1;
            }
            "trap_exit_converts_abnormal_exit_to_message" => {
                assert_eq!(entry.expected_kind, "mailbox_len");
                let expected = parse_term_notation(&entry.expected_value).unwrap();
                let out = harness.call_dual(
                    "proc_oracle_suite",
                    "trap_exit_abnormal_mailbox_len",
                    &[],
                    true,
                );
                assert_eq!(out, DualExecOutcome::Value(expected), "{}", entry.name);
                verified += 1;
            }
            "normal_exit_silently_consumed_when_trap_exit_false" => {
                assert_eq!(entry.expected_kind, "mailbox_len");
                let expected = parse_term_notation(&entry.expected_value).unwrap();
                let out = harness.call_dual(
                    "proc_oracle_suite",
                    "normal_exit_non_trapping_mailbox_len",
                    &[],
                    true,
                );
                assert_eq!(out, DualExecOutcome::Value(expected), "{}", entry.name);
                verified += 1;
            }
            "monitor_receives_down_on_target_exit" => {
                assert_eq!(entry.expected_kind, "signal_down_count");
                let expected = parse_term_notation(&entry.expected_value).unwrap();
                let out = harness.call_dual("proc_oracle_suite", "monitor_down_count", &[], true);
                assert_eq!(out, DualExecOutcome::Value(expected), "{}", entry.name);
                verified += 1;
            }
            "demonitor_flush_removes_pending_down" => {
                assert_eq!(entry.expected_kind, "signal_down_count");
                let expected = parse_term_notation(&entry.expected_value).unwrap();
                let out =
                    harness.call_dual("proc_oracle_suite", "demonitor_flush_down_count", &[], true);
                assert_eq!(out, DualExecOutcome::Value(expected), "{}", entry.name);
                verified += 1;
            }
            "kill_signal_bypasses_trap_exit" => {
                assert_eq!(entry.expected_kind, "exit_reason");
                let expected = parse_term_notation(&entry.expected_value).unwrap();
                // `exit(Victim, kill)` from BEAM code terminates a `trap_exit=true` victim. A
                // victim that handled an `{'EXIT', ...}` message would exit with
                // `delivered_exit_msg_illegally` instead.
                let out = harness.call_dual("proc_oracle_suite", "kill_trapping_victim", &[], true);
                assert_eq!(out, DualExecOutcome::Value(expected), "{}", entry.name);
                verified += 1;
            }
            "normal_exit_with_trap_exit_delivers_message" => {
                assert_eq!(entry.expected_kind, "mailbox_len");
                let expected = parse_term_notation(&entry.expected_value).unwrap();
                let out = harness.call_dual(
                    "proc_oracle_suite",
                    "normal_exit_trapping_mailbox_len",
                    &[],
                    true,
                );
                assert_eq!(out, DualExecOutcome::Value(expected), "{}", entry.name);
                verified += 1;
            }
            other => panic!("unexpected process_oracle.toml entry: {other}"),
        }
    }

    assert_eq!(
        verified, 8,
        "all 8 process_oracle.toml entries must be verified"
    );
    eprintln!(
        "process_oracle_otp29: {verified}/8 entries matched the pinned OTP on Interp and Cranelift JIT"
    );
}
