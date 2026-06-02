//! v0.5 Phase 5: the empirical-loop instrument for the Phoenix-app boot leg.
//!
//! Phase 5 picks up where Phase 4 closed (iter 53): the `elixir` and
//! `:logger` Elixir applications boot, and `logger:log/2` exercises the
//! handler chain. Phase 5 boots the committed acceptance Phoenix app at
//! `acceptance/phoenix_app/_build/prod/lib/dream_acceptance/` which depends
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
//! `just acceptance-fixtures` builds the Phoenix app's `_build/` tree.
//! When the tree is absent the test prints a notice and returns cleanly.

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

fn phoenix_build_root() -> Option<PathBuf> {
    // The acceptance Phoenix app's `_build/prod/lib/`.
    let root =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../acceptance/phoenix_app/_build/prod/lib");
    let resolved = root.canonicalize().ok()?;
    resolved.is_dir().then_some(resolved)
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
#[test]
fn phase5_application_ensure_all_started_phoenix() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("skipping phase5 probe: mise OTP 28.3 not installed");
        return;
    };
    let Some(elixir_root) = mise_elixir_root() else {
        eprintln!("skipping phase5 probe: mise Elixir 1.19.4-otp-28 not installed");
        return;
    };
    let Some(phoenix_root) = phoenix_build_root() else {
        eprintln!(
            "skipping phase5 probe: acceptance Phoenix app not built. \
             Run `just acceptance-fixtures` first."
        );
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

    let script = make_script(vec![
        // 1. Start logger_server.
        BootInstruction::KernelProcess(KernelProcessEntry {
            name: atom("logger"),
            module: atom("logger_server"),
            function: atom("start_link"),
            args: vec![],
        }),
        // 2. Suppress OTP's default logger_std_h handler to avoid logger_olp startup.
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
        // 3. Install DREAM's ring-buffer handler.
        BootInstruction::Apply(ApplyEntry {
            module: atom("logger"),
            function: atom("add_handler"),
            args: vec![
                erly_etf::Term::Atom(atom("dream_ring_buffer")),
                erly_etf::Term::Atom(atom("dream_log_handler")),
                erly_etf::Term::Map(vec![]),
            ],
        }),
        // 4. Boot kernel, elixir, logger, then the acceptance app.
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
        BootInstruction::Apply(ApplyEntry {
            module: atom("application"),
            function: atom("ensure_all_started"),
            args: vec![erly_etf::Term::Atom(atom("dream_acceptance"))],
        }),
    ]);

    let outcome = BootExecutor::new(&mut sched).run(&script);

    if let Err(e) = outcome {
        panic!("phase5 probe: apply crashed (run with DREAMVM_TRACE_DISPATCH=1 for trace):\n  {e}");
    }

    let (ctrl, _ets) = sched.application_env_mut();
    assert!(
        ctrl.is_running("dream_acceptance"),
        "phase5 probe: apply returned normally but dream_acceptance is NOT running."
    );
}
