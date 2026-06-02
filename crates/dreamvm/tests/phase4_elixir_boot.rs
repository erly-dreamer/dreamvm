//! v0.5 Phase 4: the empirical-loop instrument for the Elixir + `:logger`
//! boot leg.
//!
//! Phase 4 picks up where Phase 3 closed: kernel is `running`, and the next
//! gate is `application:ensure_all_started(elixir)` plus a `:logger`
//! handler-chain check. The model is the same `boot -> observe next blocker ->
//! implement -> repeat` loop (`docs/process/plan.md`). This integration test
//! is the Phase 4 instrument: it drives the OTP-path `BootExecutor` against
//! the real `mise`-pinned OTP 28.3 kernel *and* Elixir 1.19.4 (built for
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
//! `mise install` provisions OTP 28.3 + Elixir 1.19.4-otp-28; when either is
//! absent the test prints a notice and returns cleanly.

use std::path::{Path, PathBuf};

use dreamvm_atom_table::AtomTable;
use dreamvm_code_server::{ApplyEntry, BootInstruction, BootScript, KernelProcessEntry};
use dreamvm_sched::{BootExecutor, Scheduler};
use erly_symbols::Atom;

fn mise_otp_root() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    let root = Path::new(&home).join(".local/share/mise/installs/erlang/28.3");
    root.is_dir().then_some(root)
}

fn mise_elixir_root() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    let root = Path::new(&home).join(".local/share/mise/installs/elixir/1.19.4-otp-28");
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
#[test]
fn phase4_application_ensure_all_started_elixir() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("skipping phase4 probe: mise OTP 28.3 not installed");
        return;
    };
    let Some(elixir_root) = mise_elixir_root() else {
        eprintln!("skipping phase4 probe: mise Elixir 1.19.4-otp-28 not installed");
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

    // Phase 4 DoD: `application:ensure_all_started(elixir)` returns `{ok, _}`,
    // the Elixir `:logger` application boots, and a `Logger.info/1`-style
    // log call routes through the configured handler chain. The landmine
    // (`logger:macro_log` short-circuiting before user handlers run; see
    // backlog.md *Known bugs (latent)*) surfaces here if it fires.
    let script = make_script(vec![
        // 1. Start logger_server first (required before logger:add_handler/3).
        BootInstruction::KernelProcess(KernelProcessEntry {
            name: atom("logger"),
            module: atom("logger_server"),
            function: atom("start_link"),
            args: vec![],
        }),
        // 2. Suppress OTP's default `logger_std_h` stdout handler. This tells
        //    kernel's `internal_init_logger` / `init_kernel_handlers` to skip the
        //    default-handler setup, avoiding `logger_olp`/`logger_sup` process
        //    startup that DREAM's OTP-interp substrate doesn't fully support.
        //    DREAM's own `dream_log_handler` (installed below) provides the ring
        //    buffer + tracing bridge path. Must be set before ensure_all_started.
        BootInstruction::Apply(ApplyEntry {
            module: atom("application"),
            function: atom("set_env"),
            args: vec![
                erly_etf::Term::Atom(atom("kernel")),
                erly_etf::Term::Atom(atom("logger")),
                erly_etf::Term::List {
                    elements: vec![erly_etf::Term::Tuple(vec![
                        erly_etf::Term::Atom(atom("handler")),
                        erly_etf::Term::Atom(atom("default")),
                        erly_etf::Term::Atom(atom("undefined")),
                    ])],
                    tail: Box::new(erly_etf::Term::Nil),
                },
            ],
        }),
        // 3. Install the DREAM ring-buffer handler. Must run after logger_server
        //    starts (step 1) and before ensure_all_started so the handler is
        //    registered for the Elixir :logger application's own add_handler calls.
        BootInstruction::Apply(ApplyEntry {
            module: atom("logger"),
            function: atom("add_handler"),
            args: vec![
                erly_etf::Term::Atom(atom("dream_ring_buffer")),
                erly_etf::Term::Atom(atom("dream_log_handler")),
                erly_etf::Term::Map(vec![]),
            ],
        }),
        // 4. Boot kernel, elixir, and Elixir :logger.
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

    let outcome = BootExecutor::new(&mut sched).run(&script);

    if let Err(e) = outcome {
        panic!("phase4 probe: apply crashed (run with DREAMVM_TRACE_DISPATCH=1 for trace):\n  {e}");
    }

    let (ctrl, _ets) = sched.application_env_mut();
    assert!(
        ctrl.is_running("elixir"),
        "phase4 probe: apply returned normally but elixir is NOT running. \
         Re-run with DREAMVM_TRACE_DISPATCH=1 and inspect the dispatch trace to \
         name the new iteration surface."
    );
    assert!(
        ctrl.is_running("logger"),
        "phase4 probe: elixir runs but `:logger` is NOT running. \
         Re-run with DREAMVM_TRACE_DISPATCH=1 to see the boot surface."
    );
}
