//! NIF-5 zstd through the ACTUAL multi-thread offload path (NIF-4 in situ).
//!
//! The facade differential (`dreamvm-test/tests/zstd_diff.rs`) runs the dirty
//! BIFs SYNCHRONOUSLY (current-thread `run_scheduled`), which validates the
//! codec + OTP interop but NOT the dirty-scheduler offload. This test drives the
//! scheduler under a real `new_multi_thread` tokio runtime, where
//! `should_offload()` is true: `zstd:compress`/`decompress` take the
//! `spawn_blocking` trap path, park the process in `TrapWaiting`, run on the
//! blocking pool, and resume via `resume_completed_traps` -- exercising the
//! whole NIF-4 offload + cancel mechanism end to end through the VM. Mirrors the
//! `file_streaming_diff_probe` daemon harness.

use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_ir::{AtomLowerer, lower};
use dreamvm_process::{ExitReason, ProcessStatus};
use dreamvm_sched::{EntryPoint, RunResult, Scheduler, SpawnOpts};
use dreamvm_term::Term;

const TRAP_PARK_BUDGET_MS: u64 = 30_000;

/// Adapter so `lower` can resolve atoms through the scheduler's table.
struct TableLowerer<'a>(&'a AtomTable);

impl AtomLowerer for TableLowerer<'_> {
    fn lower_atom(&self, atom: &erly_symbols::Atom) -> dreamvm_term::AtomIndex {
        self.0.intern(atom.as_str()).expect("atom table cap")
    }
}

/// Drive the scheduler until `entry` exits, parking (not deadlock-flagging)
/// while a process is `TrapWaiting` on an in-flight dirty offload.
fn drive_to_exit(sched: &mut Scheduler, entry: &erly_symbols::Pid) -> Result<Term, String> {
    let mut consecutive_idle_drains = 0;
    let mut trap_park_ms_total: u64 = 0;
    for _ in 0..500_000 {
        match sched.run_one() {
            RunResult::Exited(pid, ExitReason::Normal, value) if &pid == entry => return Ok(value),
            RunResult::Exited(pid, reason, _) if &pid == entry => {
                return Err(format!("entry exited abnormally: {reason:?}"));
            }
            RunResult::Exception(pid, exc) if &pid == entry => {
                return Err(format!("entry raised: {exc:?}"));
            }
            RunResult::Drained => {
                let has_trap_waiting = sched.process_table().iter_pids().any(|pid| {
                    sched
                        .process_table()
                        .get(&pid)
                        .map(|p| p.status == ProcessStatus::TrapWaiting)
                        .unwrap_or(false)
                });
                if has_trap_waiting {
                    if trap_park_ms_total >= TRAP_PARK_BUDGET_MS {
                        return Err("a dirty offload trap never completed".into());
                    }
                    std::thread::sleep(std::time::Duration::from_millis(1));
                    trap_park_ms_total += 1;
                    consecutive_idle_drains = 0;
                } else {
                    consecutive_idle_drains += 1;
                    if consecutive_idle_drains > 10 {
                        return Err("scheduler drained with no pending trap: deadlock".into());
                    }
                }
            }
            _ => consecutive_idle_drains = 0,
        }
    }
    Err("entry did not complete within 500_000 slots".into())
}

fn run_probe(function: &str, arg: &[u8]) -> Vec<u8> {
    let mut sched = Scheduler::new(AtomTable::default(), dreamvm::build_bif_table());

    let beam = dreamvm_test_fixtures::fixture_bytes("zstd_probe");
    let repr = dreamvm_loader::parse_beam(beam).expect("parse zstd_probe.beam");
    let module = lower(
        &repr,
        &TableLowerer(sched.atom_table()),
        &dreamvm::build_bif_table(),
    )
    .expect("lower zstd_probe");
    sched.register_module(Arc::new(module.clone()));

    let func = sched
        .atom_table()
        .intern(function)
        .expect("intern function");
    let entry = sched.spawn(
        module,
        EntryPoint {
            function: func,
            args: vec![Term::binary(arg.to_vec())],
        },
        SpawnOpts::default(),
    );

    let result = drive_to_exit(&mut sched, &entry)
        .unwrap_or_else(|e| panic!("zstd_probe:{function}/1: {e}"));
    result
        .as_binary()
        .expect("zstd_probe returns a binary")
        .to_vec()
}

/// The whole test runs under a MULTI-THREAD runtime, so the dirty BIFs offload
/// (`should_offload()` is true): compress/decompress trap onto the blocking pool
/// and resume. If the offload+resume path were broken, `drive_to_exit` would
/// hit the 30s TrapWaiting budget and fail rather than hang forever.
#[test]
fn zstd_round_trips_through_the_multi_thread_offload_path() {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("build multi-thread runtime");
    rt.block_on(async {
        for data in [
            Vec::new(),
            b"x".to_vec(),
            b"the quick brown fox".repeat(64),
            (0u8..=255).cycle().take(8192).collect::<Vec<u8>>(),
        ] {
            let back = run_probe("roundtrip", &data);
            assert_eq!(
                back,
                data,
                "offload round-trip must reproduce {} bytes",
                data.len()
            );
        }
    });
}
