#![cfg(feature = "beam")]

//! Differential battery for monitor / demonitor / link / unlink + exit-signal
//! + DOWN-message semantics, driven end-to-end through the DREAM scheduler.
//!
//! # What this covers
//!
//! A single real `.beam` fixture (`monitor_link_signal_battery`) compiled from
//! `.erl` against the `mise.toml`-pinned OTP (29.0.5) exercises the
//! DREAM-owned signal surface and self-checks every observation against the
//! value OTP produces, returning `pass` only on a full match. Each leg encodes
//! an OTP-29.0.5-captured expectation; a mismatch crashes the fixture with a
//! descriptive `{Tag, Got}` reason, so a divergence surfaces as a named
//! `RunResult::Exception` rather than a silent wrong answer.
//!
//! Legs (every expected value verified live against OTP 29.0.5):
//!
//! - `{'DOWN', Ref, process, Pid, Reason}` with the 4th element a PID for a
//!   pid-target monitor, and the exact reason term for `normal` / a crash
//!   term / `killed` (`exit(P, kill)`).
//! - `monitor` of an already-dead local pid -> immediate `noproc` DOWN (4th =
//!   pid); of an unregistered local name -> immediate `noproc` DOWN whose 4th
//!   element is `{Name, node()}`.
//! - A name-target monitor reports `{Name, node()}` as the DOWN object even
//!   when the name was unregistered before the target exited.
//! - `demonitor(Ref, [info])` is `true` for an active monitor, `false` for one
//!   that already fired or a made-up ref; `[flush]` scrubs a delivered DOWN.
//! - `exit(P, kill)` is untrappable: a trapping target dies (its observer sees
//!   `killed`), it does NOT receive `{'EXIT', _, killed}`.
//! - `exit(P, normal)` to another process is a no-op.
//! - A process that both links and monitors a crashing target receives the
//!   `{'EXIT', ...}` BEFORE the `{'DOWN', ...}` (links walked before monitors).
//! - `monitor(process, self())` returns a ref and fires no immediate DOWN.
//! - Linked normal exit is a no-op to non-trapping partners and a trappable
//!   `{'EXIT', Pid, normal}` to trapping partners.
//! - Linked abnormal exit terminates a non-trapping partner with the crash reason.
//! - `demonitor(Ref, [flush])` before target exit suppresses the `'DOWN'`.
//! - Late `process_flag(trap_exit, true)` flip before receive traps an exit from
//!   a process linked while non-trapping.
//! - Ring send/receive token passing through multiple cooperating processes.
//! - gen_server request-reply ping-pong loop with alias-demonitor protocol.
//! - Alias reply mode auto-deactivates after first message; DOWN precedes late reply;
//!   demonitor withdraws alias.
//! - Receive timeout variants: zero timeout with empty, matched, and skipped mailbox;
//!   finite and infinity timeout variants.
//! - Save-pointer signal conversion preserves skipped messages in mailbox order.
//! - Process priority flag transitions and high-priority scheduling precedence.
//! - Sequential trace token propagation across send and receive boundaries.
//!
//! Compiles the fixture at test time (the `demonitor_flush.rs` pattern) so the
//! battery lives next to the assertions it encodes and skips cleanly when the
//! pinned OTP is not installed.
//!
//! OTP citations: `erts/emulator/beam/bif.c` (`monitor_2`, `demonitor_2`,
//! `exit_2`); `erts/emulator/beam/erl_proc_sig_queue.c` (`handle_exit_signal`,
//! `make_down_message`, the `ERTS_ML_FLG_NAME` `{Name, node()}` object,
//! lines ~4946-4959; the `kill -> killed` rewrite for `op == EXIT`).

use std::path::PathBuf;
use std::process::Command;
use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::{DreamModule, lower};
use dreamvm_process::SpawnOpts;
use dreamvm_sched::{EntryPoint, RunResult, Scheduler, SchedulerExitReason};
use dreamvm_test_toolchain::OtpInstallation;

fn unique_tmpdir(tag: &str) -> PathBuf {
    let mut p = std::env::temp_dir();
    p.push(format!(
        "dreamvm-mon-link-battery-{tag}-{}-{:?}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&p).expect("mkdir");
    p
}

const BATTERY_SRC: &str = include_str!("fixtures_src/monitor_link_signal_battery.erl");

fn run_fixture_entry(function: &str, expected: &str) {
    let Ok(otp) = OtpInstallation::discover() else {
        eprintln!("skipping: mise OTP 29.0.5 not installed");
        return;
    };
    let erlc = otp.executable("erlc").expect("pinned OTP erlc");
    let dir = unique_tmpdir(function);
    let erl = dir.join("monitor_link_signal_battery.erl");
    std::fs::write(&erl, BATTERY_SRC).expect("write .erl");
    let status = Command::new(&erlc)
        .arg("-o")
        .arg(&dir)
        .arg(&erl)
        .status()
        .expect("spawn erlc");
    assert!(status.success(), "erlc failed for the battery fixture");

    let erl_bin = otp.executable("erl").expect("pinned OTP erl");
    let otp_output = Command::new(&erl_bin)
        .args(["-noshell", "-pa"])
        .arg(&dir)
        .args([
            "-eval",
            &format!(
                "halt(case monitor_link_signal_battery:{function}() of {expected} -> 0; _ -> 1 end)."
            ),
        ])
        .output()
        .expect("spawn pinned OTP erl");
    assert!(
        otp_output.status.success(),
        "pinned OTP oracle failed for monitor_link_signal_battery:{function}():\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&otp_output.stdout),
        String::from_utf8_lossy(&otp_output.stderr)
    );

    let mut bifs = BifTable::new();
    bifs.extend_process_bif_resolver();
    let mut sched = Scheduler::new(AtomTable::default(), bifs).expect("qualified test VM clock");
    for fixture in ["otp/erlang", "otp/lists"] {
        let repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(fixture))
            .expect("parse the pinned runtime wrappers");
        let module = lower(&repr, sched.arc_environment().bifs.bif_table.as_ref())
            .expect("lower the pinned runtime wrappers");
        sched
            .activate_portable_module(Arc::new(module))
            .expect("activate the exact runtime wrapper owner");
    }
    sched.code_path_mut().add_pathz(dir.clone());

    let bytes =
        std::fs::read(dir.join("monitor_link_signal_battery.beam")).expect("read fixture .beam");
    let repr = dreamvm_loader::parse_beam(&bytes).expect("parse fixture");
    let module: DreamModule =
        lower(&repr, sched.arc_environment().bifs.bif_table.as_ref()).expect("lower fixture");
    let module = sched
        .activate_portable_module(Arc::new(module))
        .expect("activate exact fixture owner");

    let run_fn = sched.atom_table().intern(function).expect("intern entry");
    let entry = sched.spawn_activated_module(
        module,
        EntryPoint {
            function: run_fn,
            args: vec![],
        },
        SpawnOpts::default(),
    );

    // Drive to completion. On `Drained`, sleep so any `receive ... after`
    // timer advances; bail after sustained no-progress to turn a hang into a
    // failure rather than a wedge.
    let mut consecutive_drains = 0;
    let mut value = None;
    for _ in 0..50_000 {
        match sched.run_one() {
            RunResult::Exited(pid, SchedulerExitReason::Normal, v) if pid == entry => {
                value = Some(v);
                break;
            }
            RunResult::Exited(pid, reason, _) if pid == entry => {
                panic!("fixture entry {function} exited abnormally: {reason:?}")
            }
            RunResult::Exception(pid, err) if pid == entry => match err {
                dreamvm_sched::SchedulerRunError::OwnedUncaughtException(exception) => {
                    let (class, _, reason, stack) = exception.into_parts();
                    let reason = dreamvm_etf::owned_to_etf(reason);
                    let stack = dreamvm_etf::owned_to_etf(stack);
                    panic!(
                        "fixture entry {function} raised (DREAM diverged from OTP): \
                         class={class:?}, reason={reason:?}, stack={stack:?}"
                    );
                }
                other => {
                    panic!("fixture entry {function} raised (DREAM diverged from OTP): {other:?}")
                }
            },
            RunResult::Drained => {
                consecutive_drains += 1;
                if consecutive_drains >= 200 {
                    panic!("fixture entry {function}: scheduler drained without forward progress")
                }
                std::thread::sleep(std::time::Duration::from_millis(2));
            }
            _ => consecutive_drains = 0,
        }
    }

    let value = value.expect("fixture entry did not exit within the slot budget");
    assert_eq!(
        value.as_portable_atom().map(|atom| atom.as_str()),
        Some(expected),
        "fixture entry {function} must return `{expected}` (matching OTP 29.0.5)"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn monitor_link_signal_battery_matches_otp() {
    run_fixture_entry("run", "pass");
}

#[test]
fn link_establishment_precedes_a_later_direct_kill_from_the_same_sender() {
    run_fixture_entry("link_kill_order", "ok");
}

#[test]
fn linked_normal_exit_nontrapping_noop() {
    run_fixture_entry("linked_normal_exit_nontrapping_noop", "ok");
}

#[test]
fn linked_normal_exit_trapping_delivers_message() {
    run_fixture_entry("linked_normal_exit_trapping_delivers_message", "ok");
}

#[test]
fn linked_abnormal_exit_kills_nontrapping_partner() {
    run_fixture_entry("linked_abnormal_exit_kills_nontrapping_partner", "ok");
}

#[test]
fn demonitor_before_exit_suppresses_down() {
    run_fixture_entry("demonitor_before_exit_suppresses_down", "ok");
}

#[test]
fn late_trap_exit_flip_traps_linked_exit() {
    run_fixture_entry("late_trap_exit_flip_traps_linked_exit", "ok");
}

#[test]
fn ring_send_receive() {
    run_fixture_entry("ring_send_receive", "ok");
}

#[test]
fn gen_server_ping_pong() {
    run_fixture_entry("gen_server_ping_pong", "ok");
}

#[test]
fn alias_reply_demonitor_order() {
    run_fixture_entry("alias_reply_demonitor_order", "ok");
}

#[test]
fn receive_timeout_variants() {
    run_fixture_entry("receive_timeout_variants", "ok");
}

#[test]
fn save_pointer_signal_conversion() {
    run_fixture_entry("save_pointer_signal_conversion", "ok");
}

#[test]
fn priority_ordering() {
    run_fixture_entry("priority_ordering", "ok");
}

#[test]
fn seq_trace_propagation() {
    run_fixture_entry("seq_trace_propagation", "ok");
}
