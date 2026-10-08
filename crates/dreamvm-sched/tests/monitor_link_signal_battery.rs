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

    let mut bifs = BifTable::new();
    bifs.extend_process_bif_resolver();
    let mut sched = Scheduler::new(AtomTable::default(), bifs).expect("qualified test VM clock");
    for fixture in ["otp/erlang", "otp/erts_internal", "otp/lists"] {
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
                dreamvm_interp::InterpError::OwnedUncaughtException(exception) => {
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
