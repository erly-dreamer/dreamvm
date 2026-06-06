//! gen_event verification probe (v0.6 investigation).
//!
//! Exercises the full gen_event lifecycle through DREAM:
//!
//! | Scenario        | API                              | Expected        |
//! |-----------------|----------------------------------|-----------------|
//! | start           | gen_event:start/0                | {ok, Mgr}       |
//! | add_handler     | gen_event:add_handler/3          | ok              |
//! | which_handlers  | gen_event:which_handlers/1       | [gen_event_probe]|
//! | notify          | gen_event:notify/2               | ok              |
//! | sync_notify     | gen_event:sync_notify/2          | ok + receive    |
//! | call            | gen_event:call/3                 | integer count   |
//! | swap_handler    | gen_event:swap_handler/3         | ok              |
//! | delete_handler  | gen_event:delete_handler/3       | ok              |
//! | stop            | gen_event:stop/1                 | ok              |
//!
//! The Erlang driver (`gen_event_probe:run/0`) is the definitive expression of
//! the full scenario chain.  This Rust harness launches it under DREAM and
//! captures the first failure, which names the exact blocker.
//!
//! ## logger:* cross-check
//!
//! logger:* smoke (Phase 4 user-handler probe) is in
//! `phase4_user_handler_fires.rs`.  gen_event sits under logger_server;
//! if gen_event is broken, logger will fail too.  The two probes are
//! independent so the simpler gen_event-only probe runs first.
//!
//! ## OTP dependency chain
//!
//! gen_event -> gen -> proc_lib -> sys -> error_logger -> logger
//! All loaded from the live mise-pinned OTP 29.0.1 code path.
//!
//! ## Skips cleanly when OTP 29.0.1 is not installed
//!
//! `mise install` provisions the pinned OTP.  CI has it; local agents
//! that have not run `mise install` get a skip notice instead of a failure.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_code_server::{ApplyEntry, BootInstruction, BootScript};
use dreamvm_ir::{AtomLowerer, DreamModule};
use dreamvm_sched::{BEAM_INTERP_STACK_SIZE, BootExecutor, Scheduler};
use erly_symbols::Atom;

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn mise_otp_root() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    let root = Path::new(&home).join(".local/share/mise/installs/erlang/29.0.1");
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

fn atom(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).expect("ascii atom")
}

/// Load a module from raw bytes and register it with the scheduler.
///
/// IR lowering uses an empty BifTable (same pattern as boot_executor tests).
/// DREAM resolves BIF calls dynamically at dispatch time.
fn preload_bytes(sched: &mut Scheduler, label: &str, bytes: &[u8]) {
    struct L<'a>(&'a AtomTable);
    impl AtomLowerer for L<'_> {
        fn lower_atom(&self, a: &erly_symbols::Atom) -> dreamvm_term::AtomIndex {
            self.0.intern(a.as_str()).expect("atom table cap")
        }
    }
    let repr = dreamvm_loader::parse_beam(bytes)
        .unwrap_or_else(|e| panic!("{label}.beam: parse failed: {e:?}"));
    let module: DreamModule = dreamvm_ir::lower(&repr, &L(sched.atom_table()), &BifTable::new())
        .unwrap_or_else(|e| panic!("{label}.beam: lower failed: {e:?}"));
    sched.register_module(Arc::new(module));
}

// ---------------------------------------------------------------------------
// Probe
// ---------------------------------------------------------------------------

/// gen_event lifecycle probe: start -> add -> which -> notify -> sync_notify ->
/// call -> swap -> delete -> stop.
///
/// The Erlang driver (`gen_event_probe:run/0`) runs the full chain and returns
/// `ok` on success.  Any pattern-match failure or exception propagates as an
/// `InterpError` which this test captures and reports.
#[test]
fn gen_event_full_lifecycle() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!(
            "skipping gen_event_probe: mise OTP 29.0.1 not installed. \
             Run `mise install` to provision the pinned toolchain."
        );
        return;
    };

    // Add all OTP 29.0.1 ebin dirs to the code path so gen_event.beam and its
    // transitive deps (gen, proc_lib, sys, lists, logger, ...) are loadable.
    let otp_ebins = collect_otp_ebin_dirs(&otp_root);
    assert!(
        !otp_ebins.is_empty(),
        "expected ebin dirs under {}/lib",
        otp_root.display()
    );

    let mut sched = Scheduler::new(AtomTable::default(), dreamvm::build_bif_table());
    for ebin in &otp_ebins {
        sched.code_path_mut().add_pathz(ebin.clone());
    }

    // Preload the gen_event_probe fixture so gen_event_probe:run/0 is callable.
    let probe_bytes = dreamvm_test_fixtures::fixture_bytes("gen_event_probe");
    preload_bytes(&mut sched, "gen_event_probe", probe_bytes);

    let script = BootScript {
        name: "gen_event_probe".into(),
        version: "1.0".into(),
        instructions: vec![
            // Run the probe: start -> add -> which -> notify -> sync_notify ->
            // call -> swap -> delete -> stop.  Returns ok on success;
            // any failure propagates as a pattern-match error.
            BootInstruction::Apply(ApplyEntry {
                module: atom("gen_event_probe"),
                function: atom("run"),
                args: vec![],
            }),
        ],
    };

    // The gen_event lifecycle involves selective receives (sync_notify waits
    // for a confirmation message) which requires the full interp stack.
    let outcome = std::thread::scope(|s| {
        std::thread::Builder::new()
            .name("gen-event-probe-bootexec".into())
            .stack_size(BEAM_INTERP_STACK_SIZE)
            .spawn_scoped(s, || BootExecutor::new(&mut sched).run(&script))
            .expect("spawn gen-event probe thread")
            .join()
            .expect("gen-event probe thread panicked")
    });

    if let Err(e) = outcome {
        panic!(
            "gen_event_full_lifecycle: probe failed.\n\
             Scenarios: start / add_handler / which_handlers / notify / sync_notify / \
             call / swap_handler / delete_handler / stop\n\
             First failure:\n  {e}\n\n\
             Hint: run with DREAMVM_TRACE_DISPATCH=1 for a full dispatch trace."
        );
    }
}
