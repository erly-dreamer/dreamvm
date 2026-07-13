//! v0.5 Phase 4: the empirical-loop instrument for the Elixir + `:logger`
//! boot leg.
//!
//! Phase 4 picks up where Phase 3 closed: kernel is `running`, and the next
//! gate is `application:ensure_all_started(elixir)` plus a `:logger`
//! handler-chain check. The model is the same `boot -> observe next blocker ->
//! implement -> repeat` loop (`docs/process/plan.md`). This integration test
//! is the Phase 4 instrument: it drives the OTP-path `BootExecutor` against
//! the real `mise`-pinned OTP 29.0.1 kernel *and* Elixir 1.20.0-rc.6 (built for
//! OTP 28) so each iteration names its own next target.
//!
//! Goal: `application:ensure_all_started(elixir)` returns `{ok, _}` and the
//! controller marks `elixir` as `running`. The same probe will subsequently
//! drive a `:logger` handler-chain check once the Elixir leg is green (the
//! known landmine: `logger:macro_log` short-circuits the OTP handler chain;
//! see `docs/process/backlog.md` *Known bugs (latent)*).
//!
//! ## Probe history
//!
//! Closed at iter 53: cross-module-closure dispatch fixed
//! (`op_call_fun` / `op_call_fun2` now resolve the closure's `fun_label`
//! against `closure.module` rather than the caller's `cur_module`), plus
//! `binary_to_atom/{1,2}` + `atom_to_binary/{1,2}` BIFs. The probe joins
//! the regular gate; a regression that breaks the elixir / `:logger` boot
//! lights up on `cargo test -p dreamvm`.
//!
//! ## Skipped when the pinned toolchain is not installed
//!
//! `mise install provisions OTP 29.0.1 + Elixir 1.20.0-rc.6-otp-29; when either is
//! absent the test prints a notice and returns cleanly.

use std::path::{Path, PathBuf};

use dreamvm_atom_table::AtomTable;
use dreamvm_code_server::{ApplyEntry, BootInstruction, BootScript, KernelProcessEntry};
use dreamvm_sched::{
    BootExecutor, Scheduler, is_app_running, kernel_app_keys_from_code_path,
    pack_app_descriptor_etf,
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

/// Collect the per-app ebin dirs under Elixir's `lib/`. Elixir layouts
/// `<elixir_root>/lib/<app>/ebin/` for each of {elixir, eex, ex_unit, iex,
/// logger, mix}; the `.app` files live alongside the `.beam`s. We add them
/// all so `application:load(elixir)` finds the `.app`.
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

fn make_script(instructions: Vec<BootInstruction>) -> BootScript {
    BootScript {
        name: "phase4_iter".into(),
        version: "1.0".into(),
        instructions,
    }
}

/// Phase 4 probe: drive `application:ensure_all_started(elixir)` through the
/// OTP-path boot executor and verify the controller actually marked elixir
/// as running afterwards. Until the empirical loop reaches its goal, this
/// panics with the current iteration's surface.
///
/// The authoritative current surface lives in `docs/process/plan.md` *Now*.
///
/// OTP 29.0.1 regression (same as phase3): `prim_tty` now calls
/// `erlang:load_nif/2`; DREAM returns `{error, notsup}` causing kernel boot
/// failure. Re-enable once prim_tty NIF handling is addressed (backlog.md).
#[test]

fn phase4_application_ensure_all_started_elixir() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("skipping phase4 probe: mise OTP 29.0.1 not installed");
        return;
    };
    let Some(elixir_root) = mise_elixir_root() else {
        eprintln!("skipping phase4 probe: mise Elixir 1.20.0-rc.6-otp-29 not installed");
        return;
    };

    let mut ebins = collect_otp_ebin_dirs(&otp_root);
    ebins.extend(collect_elixir_ebin_dirs(&elixir_root));
    assert!(
        !ebins.is_empty(),
        "expected at least one ebin dir under {} + {}",
        otp_root.display(),
        elixir_root.display()
    );

    let mut sched = Scheduler::new(AtomTable::default(), dreamvm::build_bif_table());
    for ebin in &ebins {
        sched.code_path_mut().add_pathz(ebin.clone());
    }

    // Chain A #36 keystone: with the Rust-AC intercept retired, the boot
    // script must start the real OTP `application_controller.beam` gen_server
    // via a kernelProcess directive before `application:ensure_all_started`
    // can be answered.
    let atoms = sched.arc_atom_table();
    let kernel_keys = kernel_app_keys_from_code_path(&sched.code_path(), &atoms)
        .expect("kernel.app must be on the code path for phase4 boot");
    let packed_kernel = pack_app_descriptor_etf("kernel", &kernel_keys, &atoms);

    // Phase 4 DoD: `application:ensure_all_started(elixir)` returns `{ok, _}`,
    // the Elixir `:logger` application boots, and a `Logger.info/1`-style
    // log call routes through the configured handler chain. The landmine
    // (`logger:macro_log` short-circuiting before user handlers run; see
    // backlog.md *Known bugs (latent)*) surfaces here if it fires.
    // The DREAM logger preamble (KernelProcess(logger_server) + suppress
    // logger_std_h + add dreamvm_log_handler), then the kernel/elixir/logger
    // boot and the probe log call. Helper from dreamvm_logging owns the
    // preamble shape (see make_logger_preamble); the local additions are
    // just the ensure_all_started steps and the assertion driver.
    let mut instructions = vec![BootInstruction::KernelProcess(KernelProcessEntry {
        name: atom("application_controller"),
        module: atom("application_controller"),
        function: atom("start"),
        args: vec![packed_kernel],
    })];
    instructions.extend(dreamvm_logging::make_logger_preamble(true));
    instructions.extend([
        // Boot kernel, elixir, and Elixir :logger.
        BootInstruction::Apply(ApplyEntry {
            module: atom("application"),
            function: atom("ensure_all_started"),
            args: vec![erly_etf::Term::Atom(atom("kernel"))],
        }),
        BootInstruction::Apply(ApplyEntry {
            module: atom("application"),
            function: atom("ensure_all_started"),
            args: vec![erly_etf::Term::Atom(atom("elixir"))],
        }),
        BootInstruction::Apply(ApplyEntry {
            module: atom("application"),
            function: atom("ensure_all_started"),
            args: vec![erly_etf::Term::Atom(atom("logger"))],
        }),
        // Phase 4 DoD: exercise the handler chain. Use OTP `logger:log/2`
        // directly (Elixir's `Logger.info/1` macro expands to a call into
        // the OTP logger module after the `:logger` application's handlers
        // are installed).
        BootInstruction::Apply(ApplyEntry {
            module: atom("logger"),
            function: atom("log"),
            args: vec![
                erly_etf::Term::Atom(atom("info")),
                erly_etf::Term::Binary(b"phase4 probe: logger handler chain check".to_vec()),
            ],
        }),
    ]);
    let script = make_script(instructions);

    // Chain A #36 keystone: with the real OTP AC now driving boot, the
    // boot-driver process recurses deeper through apply_fun than the prior
    // Rust-AC intercept path. Run on a scoped thread with the larger
    // BEAM_INTERP_STACK_SIZE (matches the phase6.3 pattern); the default
    // 8 MiB OS stack overflows during Inspect.Algebra recursion through
    // apply_fun (see `BEAM_INTERP_STACK_SIZE` doc + backlog
    // *BEAM-compat bugs (substantial substrate)*).
    let outcome = std::thread::scope(|s| {
        std::thread::Builder::new()
            .name("phase4-bootexec".into())
            .stack_size(dreamvm_sched::BEAM_INTERP_STACK_SIZE)
            .spawn_scoped(s, || BootExecutor::new(&mut sched).run(&script))
            .expect("spawn phase4 boot driver thread")
            .join()
            .expect("phase4 boot driver thread panicked")
    });

    if let Err(e) = outcome {
        panic!("phase4 probe: apply crashed (run with DREAMVM_TRACE_DISPATCH=1 for trace):\n  {e}");
    }

    // Chain A #36 item 4: running checks via `ac_tab` lookup of
    // `{application_master, AppName}` (OTP `application_controller.erl:462`).
    let (ctrl, ets) = sched.application_env_mut();
    let caller_pid = ctrl.ac.controller_pid().clone();
    assert!(
        is_app_running(ets, &atoms, &caller_pid, "elixir"),
        "phase4 probe: apply returned normally but elixir is NOT running \
         per `ac_tab` lookup. Re-run with DREAMVM_TRACE_DISPATCH=1 to see the \
         dispatch trace."
    );
    assert!(
        is_app_running(ets, &atoms, &caller_pid, "logger"),
        "phase4 probe: elixir runs but `:logger` is NOT running per `ac_tab` \
         lookup. Re-run with DREAMVM_TRACE_DISPATCH=1 to see the boot surface."
    );
}
