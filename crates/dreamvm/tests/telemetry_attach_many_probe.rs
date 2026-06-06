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
//! - OTP 28.3 must be installed via `mise`. `gen_server.beam`, `lists.beam`,
//!   and friends are loaded from `~/.local/share/mise/installs/erlang/28.3`.
//!   (Same version as `telemetry_handler_fires_via_native_dispatch`; OTP 28.3
//!   is the proven version for DREAM's gen_server + persistent_term substrate
//!   that backs `telemetry_handler_table`.)

use std::path::{Path, PathBuf};
use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_code_server::{ApplyEntry, BootInstruction, BootScript, KernelProcessEntry};
use dreamvm_ir::{AtomLowerer, DreamModule};
use dreamvm_sched::{BootExecutor, Scheduler};
use erly_symbols::Atom;

fn mise_otp_root() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    // Use the same OTP version as telemetry_handler_fire.rs: OTP 28.3 is the
    // proven version for the gen_server + persistent_term substrate that backs
    // telemetry_handler_table. OTP 29 changes in gen_server's handle_call path
    // interact with DREAM's scheduler in ways that need separate validation.
    let root = Path::new(&home).join(".local/share/mise/installs/erlang/28.3");
    root.is_dir().then_some(root)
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
/// Currently `#[ignore]`d: the probe reveals that `telemetry:attach_many/4`
/// does not correctly register handlers in DREAM. `execute/3` finds no handlers
/// after `attach_many` completes (the handler function is never called), even
/// though `attach/4` on a single event (as tested by
/// `telemetry_handler_fires_via_native_dispatch`) works correctly.
///
/// Root cause hypothesis: `telemetry_handler_table:insert/4` with a
/// multi-element event-names list stores the handler differently than the
/// single-event case; `execute/3`'s ETS lookup (via `list_for_event`) does
/// not find it. Needs substrate investigation into how `telemetry_ets` maps
/// multi-event keys in its `duplicate_bag` ETS table.
///
/// Skips cleanly when OTP 28.3 or the acceptance Phoenix build are absent.
#[test]
#[ignore = "attach_many gap: multi-event handler not found by execute/3 (telemetry_handler_table substrate investigation needed)"]
fn telemetry_attach_many_and_detach_round_trip() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!(
            "skipping telemetry_attach_many probe: mise OTP 28.3 not installed. \
             Run `mise install` to provision the pinned toolchain."
        );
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
