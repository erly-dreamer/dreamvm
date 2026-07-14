//! Phoenix-feature follow-on: telemetry:attach_many/4 + detach/1 round-trip.
//!
//! The Phoenix-feature investigation identified `telemetry:attach_many/4` as an
//! untested path. The prior #54/chunk-6 probe (`telemetry_handler_fires_via_native_dispatch`)
//! called `telemetry:attach/4` individually from inside a `lists:foreach` closure.
//! `attach_many/4` takes a list of event names and registers the same handler for
//! all of them in one call -- internally it calls `telemetry_handler_table:insert_many/3`.
//!
//! ## What this pins
//!
//! - `telemetry:attach_many(Id, Events, HandlerFn, Config)` registers a single
//!   handler for three distinct events in one call.
//! - `telemetry:execute/3` fires the handler for each event individually.
//! - `telemetry:detach(Id)` removes the handler from all attached events.
//! - Post-detach `execute/3` does not fire the handler (confirms the purge).
//!
//! ## Preconditions
//!
//! - Acceptance fixtures must be built (`just acceptance-fixtures`). The test
//!   loads `telemetry.beam` and siblings from the Phoenix app's `_build/prod`
//!   tree. When absent the test prints a skip notice and returns cleanly.
//! - `gen_server.beam`, `lists.beam`, and friends are loaded from the selected
//!   OTP installation.

mod support;

use std::path::{Path, PathBuf};
use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_code_server::{ApplyEntry, BootInstruction, BootScript, KernelProcessEntry};
use dreamvm_ir::{AtomLowerer, DreamModule};
use dreamvm_sched::{BootExecutor, Scheduler};
use erly_symbols::Atom;

fn otp_root() -> Option<PathBuf> {
    support::otp_root(file!())
}

fn phoenix_telemetry_ebin() -> Option<PathBuf> {
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    let ebin = manifest
        .join("../../acceptance/phoenix_app/_build/prod/lib/telemetry/ebin")
        .canonicalize()
        .ok()?;
    ebin.is_dir().then_some(ebin)
}

fn collect_otp_ebin_dirs(otp_root: &Path) -> Vec<PathBuf> {
    support::otp_ebin_dirs(otp_root)
}

fn atom(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).expect("ascii atom")
}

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

/// Phoenix-feature follow-on: attach_many/4 registers one handler for three
/// events; execute/3 fires each; detach/1 removes all three; post-detach
/// execute/3 is silent.
///
/// The acceptance-build `telemetry_handler_table` stores the per-VM
/// implementation function in `persistent_term` and uses a non-named ETS
/// table keyed by `event_name` (`{keypos, 3}`). The post-detach `after 500 ->
/// ok` path parks the probe process via `wait_timeout 500`; the boot-executor
/// now pumps receive-after timers on `Drained` (mirrors `Scheduler::run()`)
/// so the probe completes cleanly instead of wedging.
///
/// Skips cleanly when OTP or the acceptance Phoenix build are absent.
#[test]
fn telemetry_attach_many_and_detach_round_trip() {
    let Some(otp_root) = otp_root() else {
        return;
    };

    let Some(telemetry_ebin) = phoenix_telemetry_ebin() else {
        eprintln!(
            "skipping telemetry_attach_many probe: acceptance Phoenix app not built. \
             Run `just acceptance-fixtures` first."
        );
        return;
    };

    let mut sched = Scheduler::new(AtomTable::default(), dreamvm::build_bif_table());

    for ebin in collect_otp_ebin_dirs(&otp_root) {
        sched.code_path_mut().add_pathz(ebin);
    }
    sched.code_path_mut().add_pathz(telemetry_ebin);

    let probe_bytes = dreamvm_test_fixtures::fixture_bytes("telemetry_attach_many_probe");
    preload_bytes(&mut sched, "telemetry_attach_many_probe", probe_bytes);

    let script = BootScript {
        name: "telemetry_attach_many".into(),
        version: "1.0".into(),
        instructions: vec![
            // Boot the gen_server infrastructure + telemetry_handler_table.
            BootInstruction::KernelProcess(KernelProcessEntry {
                name: atom("telemetry_handler_table"),
                module: atom("telemetry_handler_table"),
                function: atom("start_link"),
                args: vec![],
            }),
            // Run the probe: attach_many to three events, fire each, detach,
            // confirm post-detach silence. Returns ok on success; raises on failure.
            BootInstruction::Apply(ApplyEntry {
                module: atom("telemetry_attach_many_probe"),
                function: atom("run"),
                args: vec![],
            }),
        ],
    };

    let outcome = BootExecutor::new(&mut sched).run(&script);

    if let Err(e) = outcome {
        panic!(
            "telemetry_attach_many probe crashed \
             (run with DREAM_LOG=dreamvm_interp=trace for trace):\n  {e}"
        );
    }
}
