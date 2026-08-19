//! v0.5 Phase 5: the empirical-loop instrument for the Phoenix-app boot leg.
//!
//! Phase 5 picks up where Phase 4 closed (iter 53): the `elixir` and
//! `:logger` Elixir applications boot, and `logger:log/2` exercises the
//! handler chain. Phase 5 boots the acceptance Phoenix app from its BUILT
//! tree at `acceptance/phoenix_app/_build/prod/lib/dream_acceptance/`. Only
//! the app's source is committed; `_build/` is generated, so this probe
//! depends on a fixture tree that may be absent or incomplete. It depends
//! on `kernel, stdlib, elixir, logger, phoenix, phoenix_live_view,
//! phoenix_pubsub, jason, bandit`. The same boot -> observe -> implement ->
//! repeat loop drives the iter cadence.
//!
//! Goal: `application:ensure_all_started(dream_acceptance)` returns
//! `{ok, _}` and the controller marks the acceptance app as `running`.
//! The HTTPS endpoint listen + LiveView mount are verified by the G1b
//! tests under `crates/dreamvm-acceptance/tests/cluster.rs`; this probe
//! is just the boot gate.
//!
//! ## Skipped when the acceptance fixtures are not built
//!
//! `just acceptance-fixtures` builds the Phoenix app's `_build/` tree. When
//! that tree is absent -- or present but missing the app's own `ebin`,
//! which is what an interrupted fixture build leaves behind -- the test
//! prints a `SKIP` notice and returns cleanly.

mod support;

use std::path::{Path, PathBuf};

use dreamvm_atom_table::AtomTable;
use dreamvm_code_server::{ApplyEntry, BootInstruction, BootScript, KernelProcessEntry};
use dreamvm_sched::{
    BootExecutor, Scheduler, kernel_app_keys_from_code_path, pack_app_descriptor_etf,
};
use erly_symbols::Atom;

fn otp_root() -> Option<PathBuf> {
    support::otp_root(file!())
}

fn elixir_root() -> Option<PathBuf> {
    support::elixir_root(file!())
}

fn collect_ebins(root: &Path) -> Vec<PathBuf> {
    let lib = root.join("lib");
    let read_root = if lib.is_dir() { &lib } else { root };
    let Ok(read) = std::fs::read_dir(read_root) else {
        return Vec::new();
    };
    let mut out: Vec<PathBuf> = read
        .filter_map(|e| e.ok())
        .map(|e| e.path().join("ebin"))
        .filter(|p| p.is_dir())
        .collect();
    out.sort();
    out
}

fn atom(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).expect("ascii atom")
}

fn make_script(instructions: Vec<BootInstruction>) -> BootScript {
    BootScript {
        name: "phase5_iter".into(),
        version: "1.0".into(),
        instructions,
    }
}

/// Phase 5 probe: drive `application:ensure_all_started(dream_acceptance)`
/// and verify the controller actually marked the app as running. As of
/// iter 8 (commit landing the `bs_get_integer2` IR opcode) the boot
/// succeeds end-to-end and the probe joins the regular gate. The G1b
/// tests in `crates/dreamvm-acceptance/tests/cluster.rs` then drive
/// the live endpoint / PubSub / Presence assertions.
///
/// Chain A #36 keystone: `application_controller:*` calls now route through
/// the real OTP `application_controller.beam` gen_server (the Rust-AC
/// intercept is retired). The probe prepends a synthesized
/// `kernelProcess(application_controller, start, [PackedKernel])` directive
/// so the real AC owns `ac_tab`. Skips cleanly when acceptance fixtures absent.
#[test]
fn phase5_application_ensure_all_started_phoenix() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let Some(elixir_root) = elixir_root() else {
        return;
    };
    let Some(phoenix_root) = support::phoenix_build_root("phase5 probe") else {
        return;
    };

    let mut ebins = collect_ebins(&otp_root);
    ebins.extend(collect_ebins(&elixir_root));
    // The Phoenix _build tree is already a `lib/*/ebin` shape, but
    // `collect_ebins` expects `root/lib/*/ebin`. Walk one level lower.
    for e in std::fs::read_dir(&phoenix_root)
        .into_iter()
        .flatten()
        .filter_map(|e| e.ok())
    {
        let ebin = e.path().join("ebin");
        if ebin.is_dir() {
            ebins.push(ebin);
        }
    }

    let mut sched = Scheduler::new(AtomTable::default(), dreamvm::build_bif_table());
    for ebin in &ebins {
        sched.code_path_mut().add_pathz(ebin.clone());
    }

    // Chain A #36 keystone: prepend the OTP-faithful
    // `kernelProcess(application_controller, start, [PackedKernel])` directive
    // so the real OTP AC gen_server owns `ac_tab` and answers
    // `application:ensure_all_started/1`.
    let atoms = sched.arc_atom_table();
    let kernel_keys = kernel_app_keys_from_code_path(&sched.code_path(), &atoms)
        .expect("kernel.app must be on the code path for phase5 boot");
    let packed_kernel = pack_app_descriptor_etf("kernel", &kernel_keys, &atoms);

    // The DREAM logger preamble (KernelProcess(logger_server) + suppress
    // logger_std_h + add dreamvm_log_handler), then ensure_all_started for
    // the kernel / elixir / logger / dream_acceptance app chain. Helper
    // from dreamvm_logging owns the preamble shape.
    let mut instructions = vec![BootInstruction::KernelProcess(KernelProcessEntry {
        name: atom("application_controller"),
        module: atom("application_controller"),
        function: atom("start"),
        args: vec![packed_kernel],
    })];
    instructions.extend(dreamvm_logging::make_logger_preamble(true));
    for app in ["kernel", "elixir", "logger", "dream_acceptance"] {
        instructions.push(BootInstruction::Apply(ApplyEntry {
            module: atom("application"),
            function: atom("ensure_all_started"),
            args: vec![erly_etf::Term::Atom(atom(app))],
        }));
    }
    let script = make_script(instructions);

    // The acceptance app supervises a native child (`:pool_manager`, the
    // Tokenboard demo's Rust gen_server -- v0.8 E5 element 2), so this in-process
    // harness installs the same native-spawn seam the daemon does. Unlike the
    // phase6 probes this test had no tokio runtime at all; it needs one now,
    // because the spawn traps and the reply is bridged onto the runtime's
    // blocking pool. Without the seam `dreamvm:spawn_native/3` answers `notsup`,
    // the supervisor fails to start the child, and `dream_acceptance` -- which
    // this probe exists to assert is RUNNING -- never comes up.
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("tokio runtime for phase5 probe");
    let handle = runtime.handle().clone();

    use dreamvm_tokenboard as _;
    dreamvm_host_runtime::install_native_spawner(&mut sched, &handle);

    // ADR 0033: this probe has NO stable fiber home thread, and that is
    // structural, not an oversight. `sched` is a local owned by the TEST thread;
    // the BootExecutor drives it from a scoped `phase5-bootexec` thread (borrowed,
    // for the 32 MiB stack) and it is DROPPED back on the test thread at the end.
    // So a fiber polled during boot would pin to the bootexec thread and then be
    // force-unwound on the test thread at drop -- which the hard pin assert
    // catches (it caught exactly this, here: "dropped on ThreadId(2) but is pinned
    // to ThreadId(35)").
    //
    // The acceptance app's tree now contains a fiber (`:doc_watcher`, element 8),
    // so this probe declines to poll fibers AT ALL: deferral stays on for the
    // whole test. `dreamvm:spawn_native` does not await a fiber's init ack, so the
    // child still starts, is named and is linked -- which is all this probe
    // asserts (that `dream_acceptance` comes up). The fiber's body simply never
    // runs, its coroutine stays un-started, and the drop is a no-op on any thread.
    // Fiber EXECUTION is covered where it has a real home thread:
    // `dreamvm-sched`'s `fiber_thread_pin` / `fiber_integration` tests and
    // acceptance element 8 (`tokenboard_fiber_tier.rs`).
    sched.set_defer_fiber_polls(true);

    // Chain A #36 keystone: run the boot driver on a scoped thread with
    // BEAM_INTERP_STACK_SIZE (matches phase6.3 pattern). The real OTP AC
    // path recurses deeper through apply_fun + Inspect.Algebra than the
    // retired Rust-AC intercept, exhausting the default 8 MiB OS stack.
    let outcome = std::thread::scope(|s| {
        std::thread::Builder::new()
            .name("phase5-bootexec".into())
            .stack_size(dreamvm_sched::BEAM_INTERP_STACK_SIZE)
            .spawn_scoped(s, || {
                let _guard = handle.enter();
                BootExecutor::new(&mut sched).run(&script)
            })
            .expect("spawn phase5 boot driver thread")
            .join()
            .expect("phase5 boot driver thread panicked")
    });

    if let Err(e) = outcome {
        panic!(
            "phase5 probe: apply crashed (run with DREAM_LOG=dreamvm_interp=trace for trace):\n  {e}"
        );
    }

    // Chain A #36 item 4: running check via `ac_tab` lookup.
    //
    // A clean `outcome` above does NOT mean the applies succeeded. A boot
    // script discards every `apply` return value, exactly as OTP's
    // `init:eval_script/2` does, so an `ensure_all_started` that answered
    // `{error, Reason}` is indistinguishable from one that answered `{ok, _}`.
    // Only a RAISED exception reaches `outcome`. This lookup is therefore the
    // first place the boot's success is actually observed, and the reason it
    // failed is not in scope here -- re-run the apply through a wrapper that
    // raises on `{error, _}` to recover it.
    assert!(
        sched.is_application_running("dream_acceptance"),
        "phase5 probe: the boot script ran without raising, but dream_acceptance \
         is NOT running per `ac_tab`. The boot driver discards apply return \
         values, so `ensure_all_started` most likely answered `{{error, _}}`."
    );
}
