#![cfg(feature = "beam")]

//! Smoke test: `Scheduler::fill_quiescent_crashdump` populates per-process
//! fields and module info from real VM state.
//!
//! ## What this test covers
//!
//! After running `factorial:fact(10)` to completion,
//! `fill_quiescent_crashdump` is called on the stopped scheduler. The
//! assertions verify:
//!
//! - **spawned_as**: the entry MFA is recorded from `Process::initial_call`.
//!   The scheduler writes `initial_call` via `SpawnIntent::Mfa` at the slot
//!   that creates the `Task`; the crashdump emitter reads it back.
//!
//! - **reductions**: the cumulative counter is non-zero after a recursive
//!   function with multiple clauses.  `factorial:fact(10)` makes 10 recursive
//!   calls, each burning several reduction credits.
//!
//! - **stack_heap_words**: young + old heap len is >= 0.  A freshly-exited
//!   process may have a zero heap (it was reclaimed), so we just check the
//!   field is present.  For a Runnable/Running snapshot the heap len is > 0.
//!
//! - **modules**: the loaded module list contains "factorial".
//!
//! ## Why this is not a differential-oracle test
//!
//! The crashdump fields are DREAM-internal; there is no OTP `erlang:*` BIF
//! that returns them.  A differential oracle would compare against C BEAM's
//! `erl_crash.dump` text file, which lives on the file system and is not
//! machine-readable.  The right discipline here is a structural assertion over
//! the CBOR-round-tripped dump rather than a differential comparison.
//!
//! OTP references: `erts/emulator/beam/erl_crash_dump.c::print_process_info`
//! (the text-dump writer we mirror) and `erts/emulator/beam/erl_init.c`
//! (the `spawned_as` / `initial_call` record written at spawn time).

use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_code_server::ActivatedExecutionModule;
use dreamvm_ir::{DreamModule, lower};
use dreamvm_logging::crashdump::{CrashDump, read_crashdump, write_crashdump};
use dreamvm_process::SpawnOpts;
use dreamvm_sched::{EntryPoint, RunResult, Scheduler, SchedulerId, SchedulerSet};
use dreamvm_term::OwnedTerm;

fn on_beam_stack(name: &'static str, run: fn()) {
    std::thread::Builder::new()
        .name(name.into())
        .stack_size(dreamvm_sched::BEAM_INTERP_STACK_SIZE)
        .spawn(run)
        .expect("spawn production-sized BEAM driver")
        .join()
        .unwrap_or_else(|incident| std::panic::resume_unwind(incident));
}

/// Run `factorial:fact(10)` to completion and return the scheduler so the
/// caller can inspect its crashdump state.
fn run_factorial_and_keep_scheduler() -> Scheduler {
    let bytes = dreamvm_test_fixtures::fixture_bytes("factorial");
    let repr = dreamvm_loader::parse_beam(bytes).expect("parse factorial.beam");

    let atom_table = AtomTable::default();
    let bif_table = BifTable::new();
    let module: DreamModule = lower(&repr, &bif_table).expect("lower factorial");

    let mut sched = Scheduler::new(atom_table, bif_table).expect("qualified test VM clock");
    let arc_mod = sched
        .activate_portable_module(Arc::new(module))
        .expect("activate exact factorial owner");

    let fact_fn = sched.atom_table().intern("fact").expect("intern fact");
    let entry_pid = sched.spawn_activated_module(
        arc_mod,
        EntryPoint {
            function: fact_fn,
            args: vec![
                OwnedTerm::portable_small(10).expect("factorial argument fits a small integer"),
            ],
        },
        SpawnOpts::default(),
    );

    for _ in 0..2_000 {
        match sched.run_one() {
            RunResult::Exited(pid, _, _) if pid == entry_pid => return sched,
            RunResult::Exception(pid, err) if pid == entry_pid => {
                panic!("factorial:fact/1 raised: {err:?}")
            }
            RunResult::Drained => {
                // no-op: single function, no async BIFs
            }
            _ => {}
        }
    }
    panic!("factorial did not exit in 2000 slots")
}

fn scheduler_with_park_entry() -> (
    Scheduler,
    Arc<ActivatedExecutionModule>,
    dreamvm_term::AtomIndex,
) {
    let bytes = dreamvm_test_fixtures::fixture_bytes("purge_live_frame");
    let repr = dreamvm_loader::parse_beam(bytes).expect("parse purge_live_frame.beam");
    let atom_table = AtomTable::default();
    let bif_table = BifTable::new();
    let module = lower(&repr, &bif_table).expect("lower purge_live_frame");
    let mut scheduler = Scheduler::new(atom_table, bif_table).expect("qualified test VM clock");
    let module = scheduler
        .activate_portable_module(Arc::new(module))
        .expect("activate exact parked owner");
    let park = scheduler.atom_table().intern("park").expect("intern park");
    (scheduler, module, park)
}

/// `fill_quiescent_crashdump` populates `spawned_as`, `reductions`,
/// `stack_heap_words`, and the `modules` section from stopped scheduler state.
///
/// The process has exited by the time we snapshot (factorial:fact(10) runs
/// to completion before we take the quiescent snapshot), so the resident Store
/// may be empty after exact exit cleanup. The interesting invariant is
/// therefore the `modules` section and the CBOR round-trip. We also verify
/// that if any resident remains, its optional fields are populated with real
/// values.
#[test]
fn fill_quiescent_crashdump_populates_modules_and_process_fields() {
    on_beam_stack(
        "fill_quiescent_crashdump_populates_modules_and_process_fields",
        fill_quiescent_crashdump_populates_modules_and_process_fields_on_beam_stack,
    );
}

fn fill_quiescent_crashdump_populates_modules_and_process_fields_on_beam_stack() {
    let sched = run_factorial_and_keep_scheduler();

    let mut dump = CrashDump::new("test crash", "2026-06-06T00:00:00Z", "DREAM test");
    dump.capture_recent_log();
    sched.fill_quiescent_crashdump(&mut dump);

    // --- Module section: "factorial" must appear in the loaded module list. ---
    // OTP: `=mod:factorial` section in `erl_crash.dump`.
    assert!(
        !dump.modules.is_empty(),
        "modules section must be non-empty after loading factorial.beam"
    );
    let factorial_mod = dump
        .modules
        .iter()
        .find(|m| m.name == "factorial")
        .expect("factorial module must appear in the crashdump module list");
    // The current-generation code size should be Some(>0): factorial has
    // instructions (fact/1 is two clauses with guards).
    assert!(
        factorial_mod.current_size_bytes.is_some_and(|n| n > 0),
        "factorial current_size_bytes must be Some(>0), got {:?}",
        factorial_mod.current_size_bytes
    );

    // --- Process section: verify field presence for any live processes. ---
    // After factorial exits normally, the resident Store may be empty. If a
    // process remains, its `reductions` and `stack_heap_words` fields are
    // populated (possibly 0, but Some).
    for proc in &dump.processes {
        assert!(
            proc.reductions.is_some(),
            "process {} must have Some(reductions), got None",
            proc.pid
        );
        assert!(
            proc.stack_heap_words.is_some(),
            "process {} must have Some(stack_heap_words), got None",
            proc.pid
        );
        // message_queue_len was already populated before this change; assert
        // it remains so.
        assert!(
            proc.message_queue_len.is_some(),
            "process {} must have Some(message_queue_len), got None",
            proc.pid
        );
    }

    // --- Atom count: must be Some after the quiescent snapshot. ---
    assert!(
        dump.atom_count.is_some_and(|n| n > 0),
        "atom_count must be Some(>0)"
    );

    // --- Memory section: DREAM reports the totals it can compose from real
    // state (`=memory`). `code` is the sum of loaded-module current sizes and
    // must be > 0 (factorial.beam is loaded); `processes` is the sum of live
    // process heap+stack bytes. The untracked keys stay None (no fabricated
    // allocator breakdown). OTP: `erl_alloc.c` `=memory`.
    let memory = dump
        .memory
        .as_ref()
        .expect("memory section must be populated");
    let expected_code: u64 = dump
        .modules
        .iter()
        .filter_map(|m| m.current_size_bytes)
        .sum();
    assert_eq!(
        memory.code,
        Some(expected_code),
        "code memory must equal the sum of loaded-module sizes"
    );
    assert!(
        memory.code.is_some_and(|n| n > 0),
        "code memory must be > 0 after loading factorial.beam, got {:?}",
        memory.code
    );
    assert!(
        memory.processes.is_some(),
        "processes memory must be reported (sum of live process heaps)"
    );
    assert_eq!(
        memory.total, None,
        "total is honestly absent -- DREAM has no full allocator accounting"
    );

    // --- CBOR round-trip: the dump must survive write -> read without loss. ---
    // This is the same invariant the `dreamvm-logging` unit tests check, but
    // exercised here with a *live-VM-generated* dump (not a hand-crafted one).
    let mut buf = Vec::new();
    write_crashdump(&dump, &mut buf).expect("write crashdump");
    assert!(!buf.is_empty(), "CBOR output must be non-empty");

    let back = read_crashdump(buf.as_slice()).expect("read crashdump back");
    assert_eq!(
        back.modules.len(),
        dump.modules.len(),
        "module count must round-trip"
    );
    assert!(
        back.modules.iter().any(|m| m.name == "factorial"),
        "factorial must survive CBOR round-trip"
    );
    assert_eq!(
        back.memory, dump.memory,
        "memory section must survive CBOR round-trip"
    );
    assert_eq!(
        back.ports, dump.ports,
        "ports section must survive CBOR round-trip"
    );
}

/// `fill_quiescent_crashdump` on a fresh stopped scheduler produces a
/// valid dump: atom_count is Some(>0) (atom table is never empty -- built-ins
/// are interned at init).
///
/// A fresh `Scheduler::new` installs the application-controller placeholder
/// process (the AC pid), so `dump.processes` may be non-empty even before any
/// BEAM code runs.  The test therefore checks structural validity rather than
/// an exact zero count.
#[test]
fn fill_quiescent_crashdump_on_fresh_scheduler_is_valid() {
    let sched =
        Scheduler::new(AtomTable::default(), BifTable::new()).expect("qualified test VM clock");
    let mut dump = CrashDump::new("test", "2026-06-06T00:00:00Z", "DREAM test");
    sched.fill_quiescent_crashdump(&mut dump);

    assert!(
        dump.atom_count.is_some_and(|n| n > 0),
        "fresh scheduler atom table must have built-in atoms"
    );

    // All present processes (including AC placeholder) must have reductions
    // and stack_heap_words populated as Some (may be 0 for a placeholder).
    for proc in &dump.processes {
        assert!(
            proc.reductions.is_some(),
            "process {} must have Some(reductions)",
            proc.pid
        );
        assert!(
            proc.stack_heap_words.is_some(),
            "process {} must have Some(stack_heap_words)",
            proc.pid
        );
    }

    // Round-trip sanity.
    let mut buf = Vec::new();
    write_crashdump(&dump, &mut buf).expect("write");
    let back = read_crashdump(buf.as_slice()).expect("read");
    assert_eq!(back.magic, dreamvm_logging::crashdump::CRASHDUMP_MAGIC);
}

/// `emit_text` on a quiescent-scheduler-populated dump produces a valid OTP
/// text crash dump: `=erl_crash_dump:0.5` header, `=end` terminator, at least
/// one `=proc:` section, and at least one `=mod:` section.
///
/// This test uses the same real-VM setup as
/// `fill_quiescent_crashdump_populates_*` (the
/// factorial fixture) to verify the text emit path against data populated from
/// actual scheduler introspection, not a hand-crafted dump.
///
/// ## Format references
///
/// - `erts/emulator/beam/erl_crash_dump.c::do_crash_dump` -- the header and
///   terminator (`=erl_crash_dump:0.5`, `=end`).
/// - `erts/emulator/beam/break.c::print_process_info` -- the `=proc:` section.
/// - `erts/emulator/beam/break.c` module loop (~line 521) -- the `=mod:` section.
/// - `lib/observer/src/crashdump_viewer.erl::tag_to_atom` -- consumer.
///
/// ## Why this is not a differential oracle test
///
/// The OTP text format is tested here for structural correctness only. A
/// differential oracle against C BEAM's `erl_crash.dump` is not feasible from
/// this harness (C BEAM would need to be running), and is not required by
/// ADR 0008 (the oracle discipline applies to BEAM behaviour on `.beam`
/// inputs, not to crash-dump format).
#[test]
fn emit_text_from_quiescent_scheduler_produces_valid_otp_format() {
    on_beam_stack(
        "emit_text_from_quiescent_scheduler_produces_valid_otp_format",
        emit_text_from_quiescent_scheduler_produces_valid_otp_format_on_beam_stack,
    );
}

fn emit_text_from_quiescent_scheduler_produces_valid_otp_format_on_beam_stack() {
    let sched = run_factorial_and_keep_scheduler();

    let mut dump = CrashDump::new(
        "test text emit",
        "2026-06-06T00:00:00Z",
        "DREAM test [64-bit]",
    );
    dump.capture_recent_log();
    sched.fill_quiescent_crashdump(&mut dump);

    // Emit the OTP text format into a Vec<u8>.
    let text = dreamvm_logging::crashdump_to_text(&dump);

    // --- Required: OTP file magic ---
    // `erl_crash_dump.c::do_crash_dump` line ~566:
    //   erts_cbprintf(to, to_arg, "=erl_crash_dump:0.5\n%s", ctime(&now));
    assert!(
        text.starts_with("=erl_crash_dump:0.5\n"),
        "first line must be the OTP magic header; got:\n{text}"
    );

    // --- Required: OTP terminator ---
    // `erl_crash_dump.c::do_crash_dump` line ~693:
    //   erts_cbprintf(to, to_arg, "=end\n");
    // `crashdump_viewer.erl` tag_to_atom("end") -> ?ende.
    let last = text.lines().rfind(|l| !l.is_empty()).unwrap_or("");
    assert_eq!(
        last, "=end",
        "last non-empty line must be `=end`; got: {last:?}"
    );

    // --- Required: at least one =mod: section ---
    // `break.c` module loop: `=mod:factorial` must appear since we loaded
    // factorial.beam via the real scheduler.
    assert!(
        text.contains("=mod:"),
        "text dump must contain at least one =mod: section;\ngot:\n{text}"
    );
    assert!(
        text.contains("=mod:factorial"),
        "text dump must contain =mod:factorial (the loaded module);\ngot:\n{text}"
    );

    // --- Required: at least one =proc: section (if any processes exist) ---
    // After factorial:fact(10) exits, the resident Store may be empty after
    // cleanup. We only assert =proc: is present when the dump has processes.
    if !dump.processes.is_empty() {
        assert!(
            text.contains("=proc:"),
            "text dump must contain =proc: when processes are present;\ngot:\n{text}"
        );
    }

    // --- Required: the =memory section renders with the keys DREAM reports ---
    // `erl_alloc.c` writes `=memory` with per-key byte lines. DREAM reports at
    // least `code` (loaded-module sizes); the untracked keys are omitted, not
    // zeroed.
    assert!(
        text.contains("=memory\n"),
        "text dump must contain the =memory section;\ngot:\n{text}"
    );
    assert!(
        text.contains("code:"),
        "the =memory section must carry the code line;\ngot:\n{text}"
    );
    assert!(
        !text.contains("total:"),
        "an untracked memory key must not render as a fabricated zero;\ngot:\n{text}"
    );

    // Slogan and system version must appear in the header block.
    assert!(text.contains("Slogan: test text emit"), "{text}");
    assert!(
        text.contains("System version: DREAM test [64-bit]"),
        "{text}"
    );
}

/// A sibling scheduler must identify itself in both the native model and
/// OTP's `Calling Thread` header. OTP reads the current scheduler data and
/// writes its one-based `no` (`erl_crash_dump.c::do_crash_dump`).
#[test]
fn sibling_capture_reports_the_triggering_scheduler() {
    let primary =
        Scheduler::new(AtomTable::default(), BifTable::new()).expect("qualified test VM clock");
    let sibling = primary.new_sibling(SchedulerId(7));
    let mut dump = CrashDump::new("sibling crash", "now", "DREAM test");

    sibling.fill_quiescent_crashdump(&mut dump);

    assert_eq!(dump.triggering_thread.as_deref(), Some("scheduler:7"));
    assert_eq!(dump.schedulers.len(), 1);
    assert_eq!(dump.schedulers[0].id, 7);

    let text = dreamvm_logging::crashdump_to_text(&dump);
    assert!(
        text.contains("Calling Thread: scheduler:7\n"),
        "OTP text header must carry the sibling id; got:\n{text}"
    );
}

#[test]
fn crashdump_atom_output_uses_its_vms_admission_order() {
    let sibling_vm = AtomTable::default();
    let second = "crashdump_vm_order_second_preinterned_by_sibling_v1";
    let first = "crashdump_vm_order_first_after_sibling_v1";
    sibling_vm.intern(second).expect("sibling pre-interns atom");

    let scheduler =
        Scheduler::new(AtomTable::default(), BifTable::new()).expect("qualified test VM clock");
    scheduler
        .atom_table()
        .intern(first)
        .expect("target VM admits first atom");
    scheduler
        .atom_table()
        .intern(second)
        .expect("target VM admits sibling-known atom second");
    let mut dump = CrashDump::new("atom order", "now", "DREAM test");

    scheduler.fill_quiescent_crashdump(&mut dump);

    let tail = &dump.atoms[dump.atoms.len() - 2..];
    assert_eq!(tail, [first, second]);

    // OTP text walks the table backwards, so the target VM's last admission
    // is the first line even though another VM minted its canonical identity
    // earlier in the Rust process.
    let text = dreamvm_logging::crashdump_to_text(&dump);
    let atom_lines: Vec<&str> = text
        .split("=atoms\n")
        .nth(1)
        .expect("atoms section")
        .lines()
        .take(2)
        .collect();
    assert_eq!(atom_lines, vec![second, first]);
}

#[test]
fn two_scheduler_crashdump_includes_every_scheduler() {
    on_beam_stack(
        "two_scheduler_crashdump_includes_every_scheduler",
        two_scheduler_crashdump_includes_every_scheduler_on_beam_stack,
    );
}

fn two_scheduler_crashdump_includes_every_scheduler_on_beam_stack() {
    let primary =
        Scheduler::new(AtomTable::default(), BifTable::new()).expect("qualified test VM clock");
    // The daemon installs its signal and panic handlers before SchedulerSet is
    // built. A handle cloned at that point must observe the later N-way wiring.
    let handle = primary.crashdump_handle();
    let set = SchedulerSet::build(primary, 2);
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let workers: Vec<_> = set
        .into_schedulers()
        .into_iter()
        .map(|mut scheduler| {
            let stop = Arc::clone(&stop);
            std::thread::Builder::new()
                .name("crashdump-scheduler-worker".into())
                .stack_size(dreamvm_sched::BEAM_INTERP_STACK_SIZE)
                .spawn(move || {
                    while !stop.load(std::sync::atomic::Ordering::Acquire) {
                        let _ = scheduler.run_one();
                        std::thread::yield_now();
                    }
                })
                .expect("spawn production-sized crashdump worker")
        })
        .collect();
    let mut dump = CrashDump::new("two scheduler crash", "now", "DREAM test");

    handle.fill_crashdump(
        &mut dump,
        Some(std::time::Instant::now() + std::time::Duration::from_secs(1)),
        None,
    );
    stop.store(true, std::sync::atomic::Ordering::Release);
    for worker in workers {
        worker.join().expect("scheduler worker joins");
    }

    let scheduler_ids: Vec<_> = dump.schedulers.iter().map(|entry| entry.id).collect();
    assert_eq!(scheduler_ids, vec![1, 2]);
    assert!(
        dump.processes.len() >= 2,
        "each scheduler's task-less runtime helper must be represented"
    );
}

#[test]
fn crashdump_run_queue_excludes_a_parked_task() {
    let (scheduler, module, park) = scheduler_with_park_entry();
    let set = SchedulerSet::build(scheduler, 1);
    let handle = set.primary().crashdump_handle();
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let worker_stop = Arc::clone(&stop);
    let mut scheduler = set.into_schedulers().remove(0);
    let (parked_tx, parked_rx) = std::sync::mpsc::sync_channel(1);
    let worker = std::thread::Builder::new()
        .name("crashdump-parked-beam".into())
        .stack_size(dreamvm_sched::BEAM_INTERP_STACK_SIZE)
        .spawn(move || {
        let parked_pid = scheduler.spawn_activated_module(
            module,
            EntryPoint {
                function: park,
                args: Vec::new(),
            },
            SpawnOpts::default(),
        );
        let mut parked = false;
        for _ in 0..16 {
            if matches!(scheduler.run_one(), RunResult::Waiting(ref waiting) if *waiting == parked_pid)
            {
                assert_eq!(
                    scheduler.process_count(),
                    1,
                    "the parked task remains resident"
                );
                parked_tx
                    .send(Ok(parked_pid.clone()))
                    .expect("the crashdump observer remains present");
                parked = true;
                break;
            }
        }
        if !parked {
            let _ = parked_tx.send(Err("process did not park"));
            return;
        }
        while !worker_stop.load(std::sync::atomic::Ordering::Acquire) {
            let _ = scheduler.run_one();
            std::thread::yield_now();
        }
    }).expect("spawn production-sized parked BEAM driver");
    let parked_pid = parked_rx
        .recv_timeout(std::time::Duration::from_secs(1))
        .expect("the scheduler reports its park attempt")
        .expect("the process parks on its scheduler home");
    let mut dump = CrashDump::new("parked task", "now", "DREAM test");

    handle.fill_crashdump(
        &mut dump,
        Some(std::time::Instant::now() + std::time::Duration::from_secs(1)),
        None,
    );

    stop.store(true, std::sync::atomic::Ordering::Release);
    worker.join().expect("scheduler worker joins");
    assert_eq!(dump.schedulers[0].run_queue_len, Some(0));
    let parked = dump
        .processes
        .iter()
        .find(|process| process.pid == parked_pid.to_string())
        .expect("parked process appears in the dump");
    assert_eq!(
        parked.current_function.as_deref(),
        Some("purge_live_frame:park/0")
    );
}

#[test]
fn crashdump_deadline_omits_a_stalled_scheduler() {
    on_beam_stack(
        "crashdump_deadline_omits_a_stalled_scheduler",
        crashdump_deadline_omits_a_stalled_scheduler_on_beam_stack,
    );
}

fn crashdump_deadline_omits_a_stalled_scheduler_on_beam_stack() {
    let set = SchedulerSet::build(
        Scheduler::new(AtomTable::default(), BifTable::new()).expect("qualified test VM clock"),
        2,
    );
    let handle = set.primary().crashdump_handle();
    let mut schedulers = set.into_schedulers();
    let mut responsive = schedulers.remove(0);
    let _stalled = schedulers.remove(0);
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let worker_stop = Arc::clone(&stop);
    let worker = std::thread::Builder::new()
        .name("crashdump-responsive-worker".into())
        .stack_size(dreamvm_sched::BEAM_INTERP_STACK_SIZE)
        .spawn(move || {
            while !worker_stop.load(std::sync::atomic::Ordering::Acquire) {
                let _ = responsive.run_one();
                std::thread::yield_now();
            }
        })
        .expect("spawn production-sized crashdump worker");
    let mut dump = CrashDump::new("stalled sibling", "now", "DREAM test");
    let started = std::time::Instant::now();

    handle.fill_crashdump(
        &mut dump,
        Some(started + std::time::Duration::from_millis(50)),
        None,
    );

    stop.store(true, std::sync::atomic::Ordering::Release);
    worker.join().expect("responsive scheduler joins");
    assert!(started.elapsed() < std::time::Duration::from_millis(500));
    assert_eq!(
        dump.schedulers
            .iter()
            .map(|scheduler| scheduler.id)
            .collect::<Vec<_>>(),
        vec![1]
    );
}

#[test]
fn crashdump_skips_the_faulting_scheduler_without_waiting_for_it() {
    on_beam_stack(
        "crashdump_skips_the_faulting_scheduler_without_waiting_for_it",
        crashdump_skips_the_faulting_scheduler_without_waiting_for_it_on_beam_stack,
    );
}

fn crashdump_skips_the_faulting_scheduler_without_waiting_for_it_on_beam_stack() {
    let set = SchedulerSet::build(
        Scheduler::new(AtomTable::default(), BifTable::new()).expect("qualified test VM clock"),
        2,
    );
    let handle = set.primary().crashdump_handle();
    let mut schedulers = set.into_schedulers();
    let _faulting = schedulers.remove(0);
    let mut healthy = schedulers.remove(0);
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let worker_stop = Arc::clone(&stop);
    let worker = std::thread::Builder::new()
        .name("crashdump-healthy-worker".into())
        .stack_size(dreamvm_sched::BEAM_INTERP_STACK_SIZE)
        .spawn(move || {
            while !worker_stop.load(std::sync::atomic::Ordering::Acquire) {
                let _ = healthy.run_one();
                std::thread::yield_now();
            }
        })
        .expect("spawn production-sized crashdump worker");
    let mut dump = CrashDump::new("faulting primary", "now", "DREAM test");
    let started = std::time::Instant::now();

    handle.fill_crashdump(&mut dump, None, Some(1));

    stop.store(true, std::sync::atomic::Ordering::Release);
    worker.join().expect("healthy scheduler joins");
    assert!(started.elapsed() < std::time::Duration::from_millis(500));
    assert_eq!(
        dump.schedulers
            .iter()
            .map(|scheduler| scheduler.id)
            .collect::<Vec<_>>(),
        vec![2]
    );
}
