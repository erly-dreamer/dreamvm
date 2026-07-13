// Criterion benchmark: node cold-start / boot-to-ready latency.
//
// PURPOSE -- this is a MEASUREMENT rig, not a pass/fail test. It answers one
// operator-facing question with numbers: how long does it take a fresh DREAM
// process to go from nothing to a *ready node* -- kernel_sup up, code_server +
// file_server_2 + kernel_safe_sup registered, the OTP application_controller
// running with kernel marked `running`. That is the Class-4 cold-start bar in
// `docs/stewardship/performance-bar.md`:
//
//   "Bar: <100ms cold-start for the daemon without an app; under 1.5x of
//    equivalent `erl -boot` cold start for the Phoenix app."
//
// The v0.5 baseline noted in that doc was ~1030ms for the *Phoenix-app* cold
// start (full OTP boot + Phoenix endpoint). This rig measures the layer
// BENEATH that -- the bare kernel/OTP boot with no application started -- so
// the readiness audit can see where the daemon's no-app boot time goes and
// whether the contingent JIT-Tier-2 / AOT-prebake work (gated on this number,
// per performance-bar.md class 4) is warranted.
//
// # The two phases measured (so the rig shows where boot time goes)
//
//   scheduler_init     -- `Scheduler::new(AtomTable::default(), build_bif_table())`
//                         plus wiring the OTP ebin dirs onto the code path. This
//                         is the bare-VM-init floor: atom table, the full BIF
//                         inventory walk, the pre-loaded `dreamvm_boot_driver`
//                         module, and code-path registration. NO bytecode is
//                         executed -- no kernel, no gen_servers. Subtract this
//                         from the boot-to-ready figure to isolate the cost of
//                         actually running the OTP boot script.
//
//   kernel_boot_to_ready -- the full thing: a fresh Scheduler PLUS the
//                         OTP-faithful boot script
//                         (`kernelProcess(application_controller, start, ...)`,
//                         the logger kernelProcess, then
//                         `application:ensure_all_started(kernel)`) driven to
//                         completion by the production `BootExecutor`. After it
//                         returns, the node is ready: this is the headline
//                         Class-4 figure for the no-app daemon boot.
//
// # What is timed
//
// criterion times the closure body. Setup that is NOT part of cold start
// (discovering the OTP root, listing ebin dirs) happens once outside the timed
// region. Each `kernel_boot_to_ready` iteration builds a brand-new `Scheduler`
// and boots it from scratch -- a genuine COLD start every iteration (no warm
// scheduler reuse), which is the figure an operator sees on `dreamvm` startup.
//
// Boot is expensive (real OTP modules load + execute), so the sample size is
// small and the iteration count is low by construction -- this is a
// few-boots-per-run measurement rig, NOT a hot microbench. Do NOT raise the
// sample size into the hundreds; a multi-minute cold-start bench informs
// nothing because nobody runs it. criterion stores its own baselines across
// runs; this rig hard-codes NO numbers and asserts NO bar (the bar lives in
// performance-bar.md; this rig feeds it).
//
// HOW TO RUN IT:
//   cargo bench -p dreamvm --bench cold_start
//   cargo bench -p dreamvm --bench cold_start -- --quick   # fast smoke
//
// Read `cold_start/kernel_boot_to_ready` as the headline number and
// `cold_start/scheduler_init` as the floor; the difference is the OTP-boot
// cost. Compare against the Class-4 <100ms daemon-no-app bar in
// `docs/stewardship/performance-bar.md`.
//
// REQUIRES the `mise`-pinned OTP (29.0.1) installed -- the kernel boot loads
// real OTP `.beam` files off the install's ebin dirs. Without it the bench
// prints a skip notice and runs only the (OTP-free) `scheduler_init` phase, so
// the rig still compiles and runs in a bare CI.
//
// DISCIPLINE: this boots the REAL OTP kernel via the production `BootExecutor`
// over a real `Scheduler` -- the exact shape the `phase3_otp_ac_kernelprocess_
// boot` integration test uses to prove boot-to-ready. No mock VM, no stubbed
// kernel: a cold-start bench over a mock would measure the mock's constructor,
// not the node's boot.

#![allow(missing_docs)]

use std::hint::black_box;
use std::path::{Path, PathBuf};

use criterion::{BatchSize, Criterion, criterion_group, criterion_main};
use dreamvm_atom_table::AtomTable;
use dreamvm_code_server::{ApplyEntry, BootInstruction, BootScript, KernelProcessEntry};
use dreamvm_sched::{
    BEAM_INTERP_STACK_SIZE, BootExecutor, Scheduler, kernel_app_keys_from_code_path,
    pack_app_descriptor_etf,
};
use erly_etf::Term as EtfTerm;
use erly_symbols::Atom;

// ---------------------------------------------------------------------------
// OTP install discovery (outside the timed region) -- mirrors the phase3
// OTP-AC boot probe's `mise`-pinned root + ebin collection.
// ---------------------------------------------------------------------------

/// The `mise`-pinned OTP install root. Returns `None` when not installed --
/// the kernel-boot phase is then skipped (the rig still runs `scheduler_init`).
fn mise_otp_root() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    let root = Path::new(&home).join(".local/share/mise/installs/erlang/29.0.1");
    root.is_dir().then_some(root)
}

/// Collect every `lib/*/ebin` dir under the OTP root, sorted for determinism.
fn collect_otp_ebin_dirs(otp_root: &Path) -> Vec<PathBuf> {
    let lib_dir = otp_root.join("lib");
    let Ok(read) = std::fs::read_dir(&lib_dir) else {
        return Vec::new();
    };
    let mut ebins: Vec<PathBuf> = read
        .filter_map(|e| e.ok())
        .map(|e| e.path().join("ebin"))
        .filter(|p| p.is_dir())
        .collect();
    ebins.sort();
    ebins
}

fn atom(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).expect("ascii atom")
}

// ---------------------------------------------------------------------------
// Phase 1: scheduler_init -- the bare-VM floor (no bytecode executed).
// ---------------------------------------------------------------------------

/// Build a fresh `Scheduler` and wire the OTP ebin dirs onto its code path.
/// This is the bare-init cost beneath the boot: atom table, BIF inventory, the
/// pre-loaded boot driver, code-path registration. No kernel runs here.
fn scheduler_init(ebins: &[PathBuf]) -> Scheduler {
    let sched = Scheduler::new(AtomTable::default(), dreamvm::build_bif_table());
    for ebin in ebins {
        sched.code_path_mut().add_pathz(ebin.clone());
    }
    sched
}

// ---------------------------------------------------------------------------
// Phase 2: kernel_boot_to_ready -- a fresh scheduler driven through the
// OTP-faithful boot script to a ready node. Mirrors `phase3_otp_ac_
// kernelprocess_boot` exactly.
// ---------------------------------------------------------------------------

/// Drive a (fresh) `Scheduler` through the OTP kernel boot to ready. On return
/// the node is ready: application_controller running, kernel marked `running`,
/// code_server + file_server_2 + kernel_safe_sup registered.
///
/// Runs on a scoped thread with `BEAM_INTERP_STACK_SIZE` (16 MiB) because the
/// real OTP supervisor/gen_server boot path recurses deeply through
/// `apply_fun` -- the same stack the phase5 boot test uses.
fn boot_kernel_to_ready(mut sched: Scheduler) {
    let atoms = sched.arc_atom_table();
    let kernel_keys = kernel_app_keys_from_code_path(&sched.code_path(), &atoms)
        .expect("kernel.app must be on the code path for cold-start boot");
    let packed_kernel = pack_app_descriptor_etf("kernel", &kernel_keys, &atoms);

    let script = BootScript {
        name: "cold_start_kernel_boot".into(),
        version: "1.0".into(),
        instructions: vec![
            BootInstruction::KernelProcess(KernelProcessEntry {
                name: atom("application_controller"),
                module: atom("application_controller"),
                function: atom("start"),
                args: vec![packed_kernel],
            }),
            BootInstruction::KernelProcess(KernelProcessEntry {
                name: atom("logger"),
                module: atom("logger_server"),
                function: atom("start_link"),
                args: vec![],
            }),
            BootInstruction::Apply(ApplyEntry {
                module: atom("application"),
                function: atom("ensure_all_started"),
                args: vec![EtfTerm::Atom(atom("kernel"))],
            }),
        ],
    };

    let outcome = std::thread::scope(|s| {
        std::thread::Builder::new()
            .name("cold-start-boot".into())
            .stack_size(BEAM_INTERP_STACK_SIZE)
            .spawn_scoped(s, || BootExecutor::new(&mut sched).run(&script))
            .expect("spawn cold-start boot thread")
            .join()
            .expect("cold-start boot thread panicked")
    });
    outcome.expect("kernel boot to ready must succeed");
    black_box(&sched);
}

// ---------------------------------------------------------------------------
// Benchmarks
// ---------------------------------------------------------------------------

fn bench_cold_start(c: &mut Criterion) {
    let mut group = c.benchmark_group("cold_start");
    // Boot is expensive; keep this a few-boots-per-run rig, not a hot microbench.
    group.sample_size(10);

    let otp_root = mise_otp_root();
    let ebins = otp_root
        .as_deref()
        .map(collect_otp_ebin_dirs)
        .unwrap_or_default();

    // Phase 1: bare-VM init floor. Always runs (no OTP needed). When OTP is
    // present the ebin dirs are wired on, so this measures the same scheduler
    // shape the boot phase starts from -- subtract it to isolate boot cost.
    group.bench_function("scheduler_init", |b| {
        b.iter(|| {
            let sched = scheduler_init(black_box(&ebins));
            black_box(sched);
        });
    });

    // Phase 2: full boot-to-ready. Each iteration builds a brand-new scheduler
    // (genuine cold start) in the untimed setup, then boots it in the timed
    // body. Skipped with a notice when the pinned OTP is not installed.
    if ebins.is_empty() {
        eprintln!(
            "cold_start: skipping kernel_boot_to_ready -- mise OTP 29.0.1 not installed \
             (the scheduler_init floor still ran)"
        );
    } else {
        group.bench_function("kernel_boot_to_ready", |b| {
            b.iter_batched(
                || scheduler_init(&ebins),
                boot_kernel_to_ready,
                BatchSize::PerIteration,
            );
        });
    }

    group.finish();
}

criterion_group!(benches, bench_cold_start);
criterion_main!(benches);
