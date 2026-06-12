//! v0.5 Phase 4 follow-up: prove that user-installed handlers fire on a log
//! call now that the native `logger:*` BIF intercepts have been dropped.
//!
//! ## What this proves
//!
//! Option (a) from `docs/process/backlog.md`: DREAM drops the `logger:*` BIF
//! intercepts and lets `logger.beam` drive the handler chain. User-installed
//! handlers (including DREAM's own `dream_log_handler`) must fire when
//! `logger:log/2` is called.
//!
//! The test boots `:logger` (the same setup as Phase 4) and then calls
//! `logger:log(info, <<"probe: user handler fires">>)` via the OTP logger API.
//! The call routes through `logger.beam`'s `do_log` -> `logger_backend` ->
//! each registered handler's `log/2`. DREAM's `dream_log_handler` is one of
//! those handlers; its `log/2` calls `dream_internal:emit_log_event/1` which
//! pushes to `backend::ring`. The assertion: the event reaches the ring buffer.
//!
//! ## Skipped when the pinned toolchain is not installed
//!
//! `mise install` provisions OTP 28.3 + Elixir 1.19.4-otp-28; when either is
//! absent the test prints a notice and returns cleanly.

use std::path::{Path, PathBuf};

use dreamvm_atom_table::AtomTable;
use dreamvm_code_server::{ApplyEntry, BootInstruction, BootScript, KernelProcessEntry};
use dreamvm_logging::backend;
use dreamvm_sched::{
    BootExecutor, Scheduler, kernel_app_keys_from_code_path, pack_app_descriptor_etf,
};
use erly_symbols::Atom;

fn mise_otp_root() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    let root = Path::new(&home).join(".local/share/mise/installs/erlang/29.0.1");
    root.is_dir().then_some(root)
}

fn mise_elixir_root() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    let root = Path::new(&home).join(".local/share/mise/installs/elixir/1.20.0-rc.6-otp-29");
    root.is_dir().then_some(root)
}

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

fn collect_elixir_ebin_dirs(elixir_root: &Path) -> Vec<PathBuf> {
    let lib_dir = elixir_root.join("lib");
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

/// Phase 4 follow-up: user-installed handlers fire through `logger.beam`'s
/// handler chain (option (a): native BIF intercepts dropped).
///
/// Boots `:logger` (same preamble as `phase4_elixir_boot.rs`), then calls
/// `logger:log(info, <<"probe: user handler fires">>)` and asserts the event
/// reaches DREAM's ring buffer via `dream_log_handler:log/2`.
///
/// OTP 29.0.1 regression: `prim_tty` NIF cascade fails kernel boot. Same
/// root cause as phase3/phase4 probes. Re-enable after prim_tty fix (backlog).
#[test]

fn phase4_user_handler_fires_on_log_call() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("skipping phase4_user_handler_fires: mise OTP 29.0.1 not installed");
        return;
    };
    let Some(elixir_root) = mise_elixir_root() else {
        eprintln!("skipping phase4_user_handler_fires: mise Elixir 1.19.4-otp-28 not installed");
        return;
    };

    let mut ebins = collect_otp_ebin_dirs(&otp_root);
    ebins.extend(collect_elixir_ebin_dirs(&elixir_root));
    assert!(!ebins.is_empty(), "expected ebin dirs from OTP + Elixir");

    let mut sched = Scheduler::new(AtomTable::default(), dreamvm::build_bif_table());
    for ebin in &ebins {
        sched.code_path_mut().add_pathz(ebin.clone());
    }

    // Chain A #36 keystone: prepend the OTP-faithful AC kernelProcess directive
    // so the real OTP `application_controller.beam` gen_server owns `ac_tab`
    // (the make_logger_preamble below writes `kernel.logger` env via
    // `ets:insert(ac_tab, ...)` which would badarg without an `ac_tab` to write to).
    let atoms = sched.arc_atom_table();
    let kernel_keys = kernel_app_keys_from_code_path(&sched.code_path(), &atoms)
        .expect("kernel.app must be on the code path for phase4 user-handler probe");
    let packed_kernel = pack_app_descriptor_etf("kernel", &kernel_keys, &atoms);

    // The DREAM logger preamble (KernelProcess(logger_server) + suppress
    // logger_std_h + add dream_log_handler), followed by kernel boot and
    // the probe log call. Helper from dreamvm_logging is the single source
    // of truth for the preamble shape; see make_logger_preamble.
    let mut instructions = vec![BootInstruction::KernelProcess(KernelProcessEntry {
        name: atom("application_controller"),
        module: atom("application_controller"),
        function: atom("start"),
        args: vec![packed_kernel],
    })];
    instructions.extend(dreamvm_logging::make_logger_preamble(true));
    instructions.extend([
        // Boot kernel so logger infrastructure is up.
        BootInstruction::Apply(ApplyEntry {
            module: atom("application"),
            function: atom("ensure_all_started"),
            args: vec![erly_etf::Term::Atom(atom("kernel"))],
        }),
        // The actual assertion driver: call logger:log/2 with a unique
        // probe message. If the handler chain fires, the ring buffer
        // receives this event. The primary level after kernel boot is
        // notice or info; we use error which always passes the gate.
        BootInstruction::Apply(ApplyEntry {
            module: atom("logger"),
            function: atom("log"),
            args: vec![
                erly_etf::Term::Atom(atom("error")),
                erly_etf::Term::Binary(b"probe: user handler fires via dream_log_handler".to_vec()),
            ],
        }),
    ]);
    let script = BootScript {
        name: "phase4_user_handler_fires".into(),
        version: "1.0".into(),
        instructions,
    };

    // Snapshot the ring before the log call to detect the new event.
    // The ring is process-global; other tests may have emitted events too.
    let before_count = backend::recent_events()
        .iter()
        .filter(|e| e.message.contains("probe: user handler fires"))
        .count();

    // Chain A #36 keystone: run the boot driver on a scoped thread with
    // BEAM_INTERP_STACK_SIZE; the real-AC boot path recurses deeper through
    // apply_fun + Inspect.Algebra than the retired Rust-AC intercept.
    let outcome = std::thread::scope(|s| {
        std::thread::Builder::new()
            .name("phase4-user-handler-bootexec".into())
            .stack_size(dreamvm_sched::BEAM_INTERP_STACK_SIZE)
            .spawn_scoped(s, || BootExecutor::new(&mut sched).run(&script))
            .expect("spawn phase4 user-handler boot driver thread")
            .join()
            .expect("phase4 user-handler boot driver thread panicked")
    });

    if let Err(e) = outcome {
        panic!(
            "phase4_user_handler_fires: boot/log call crashed \
             (run with DREAMVM_TRACE_DISPATCH=1 for trace):\n  {e}"
        );
    }

    // Assert the log event reached the ring buffer via the handler chain.
    let after_count = backend::recent_events()
        .iter()
        .filter(|e| e.message.contains("probe: user handler fires"))
        .count();

    assert!(
        after_count > before_count,
        "phase4_user_handler_fires: logger:log/2 call did not produce an event in the \
         ring buffer. The handler chain did not fire through dream_log_handler:log/2. \
         before={before_count} after={after_count}. Run with \
         DREAMVM_TRACE_DISPATCH=1 to inspect the dispatch trace."
    );
}
