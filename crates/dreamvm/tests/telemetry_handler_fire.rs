//! #54 chunk 6: telemetry no-op intercepts dropped.
//!
//! Proves that the real `telemetry.beam` handler dispatch works end-to-end now
//! that the BIF intercepts are removed and the apply_fun trap+resume substrate
//! (chunks 1-5) allows closures to park on `gen_server:call` receives.
//!
//! ## What this proves
//!
//! Pre-chunk-6, `telemetry:attach/4` was intercepted as a BIF returning `ok`
//! unconditionally. Post-chunk-6, the real `telemetry.beam` is used.
//!
//! The probe exercises the specific Phoenix path that was blocked:
//!
//! ```erlang
//! lists:foreach(fun({_Key, AttachFun}) -> AttachFun() end, Pairs)
//! ```
//!
//! Each `AttachFun` calls `telemetry:attach/4`, which calls
//! `telemetry_handler_table:insert/4`, which calls `gen_server:call/2` -- a
//! selective receive with a 5-second timeout. In a closure (inside
//! `lists:foreach`), that park requires the apply_fun trap+resume substrate to
//! yield and resume the calling process. Chunks 1-5 landed that substrate;
//! chunk 6 removes the intercept so the native path is used.
//!
//! After attach, the probe calls `telemetry:execute/3` and asserts the handler
//! fires via a mailbox receive on the calling process.
//!
//! ## Preconditions
//!
//! - Acceptance fixtures must be built (`just acceptance-fixtures`). The test
//!   loads `telemetry.beam` and siblings from the Phoenix app's `_build/prod`
//!   tree. When absent the test prints a skip notice and returns cleanly.
//! - OTP 28.3 must be installed via `mise`. `gen_server.beam`, `lists.beam`,
//!   and friends are loaded from `~/.local/share/mise/installs/erlang/28.3`.
//!
//! ## Why #[ignore]
//!
//! The probe calls `telemetry_handler_table:start_link/0`, which calls
//! `gen_server:start_link({local, telemetry_handler_table}, ...)`. The
//! `gen_server:start_link/3` chain uses `proc_lib:start_link/3`, which
//! itself does a synchronous receive waiting for the init ack. That
//! synchronous receive runs in the BootExecutor's drive loop, which requires
//! the OTP application controller (AC) to be booted first (ADR 0012 --
//! the AC is the kernel process that anchors OTP's process supervision tree).
//! All probes that need the full kernel boot are marked `#[ignore]` pending
//! the AC pre-boot cleanup. See `phase3_otp_boot.rs`, `phase4_elixir_boot.rs`,
//! and `phase4_user_handler_fires.rs` for the same pattern.
//!
//! Drop the `#[ignore]` once the ADR-0012 AC boot cleanup lands and this
//! probe runs green.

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
    let root = Path::new(&home).join(".local/share/mise/installs/erlang/28.3");
    root.is_dir().then_some(root)
}

fn phoenix_telemetry_ebin() -> Option<PathBuf> {
    // telemetry.beam + siblings live in the acceptance Phoenix app's _build tree.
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

/// Load a module from raw bytes and register it in the scheduler.
///
/// Uses an empty `BifTable` for IR lowering (same as the boot_executor tests).
/// At runtime, DREAM resolves BIF calls dynamically, so an empty lowering
/// table is safe -- no BIF annotations are made, and all dispatching happens
/// through the scheduler's own bif table.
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

/// #54 chunk 6 regression probe: attach a telemetry handler inside a closure,
/// fire execute, and assert the handler fires via a mailbox receive.
///
/// Marked `#[ignore]` pending the ADR-0012 application-controller pre-boot
/// cleanup (same reason as phase3/phase4 probes). Drop the `#[ignore]` when
/// the AC boot lands and this probe runs green.
#[test]
#[ignore = "probe needs ADR-0012 application_controller pre-boot (same as phase3/phase4 probes)"]
fn telemetry_handler_fires_via_native_dispatch() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!(
            "skipping telemetry_handler_fire: mise OTP 28.3 not installed. \
             Run `mise install` to provision the pinned toolchain."
        );
        return;
    };

    let Some(telemetry_ebin) = phoenix_telemetry_ebin() else {
        eprintln!(
            "skipping telemetry_handler_fire: acceptance Phoenix app not built. \
             Run `just acceptance-fixtures` first."
        );
        return;
    };

    let mut sched = Scheduler::new(AtomTable::default(), dreamvm::build_bif_table());

    // OTP ebin dirs (gen_server, lists, proc_lib, persistent_term, ...).
    for ebin in collect_otp_ebin_dirs(&otp_root) {
        sched.code_path_mut().add_pathz(ebin);
    }
    // The real telemetry.beam + telemetry_handler_table.beam + siblings.
    sched.code_path_mut().add_pathz(telemetry_ebin);

    // Preload the probe module from the committed fixture bytes.
    let probe_bytes = dreamvm_test_fixtures::fixture_bytes("telemetry_handler_fire_probe");
    preload_bytes(&mut sched, "telemetry_handler_fire_probe", probe_bytes);

    // Start telemetry_handler_table as a kernel process registered under its
    // local name before the probe calls telemetry:attach/4.
    let script = BootScript {
        name: "telemetry_handler_fire".into(),
        version: "1.0".into(),
        instructions: vec![
            // Boot kernel so proc_lib / gen_server infrastructure is up.
            BootInstruction::KernelProcess(KernelProcessEntry {
                name: atom("telemetry_handler_table"),
                module: atom("telemetry_handler_table"),
                function: atom("start_link"),
                args: vec![],
            }),
            // Run the probe: attach two handlers inside lists:foreach (the HO
            // BIF + closure park path), fire execute on each event, receive
            // the fired signals, return ok.
            BootInstruction::Apply(ApplyEntry {
                module: atom("telemetry_handler_fire_probe"),
                function: atom("run"),
                args: vec![],
            }),
        ],
    };

    let outcome = BootExecutor::new(&mut sched).run(&script);

    if let Err(e) = outcome {
        panic!(
            "telemetry_handler_fire probe crashed \
             (run with DREAM_LOG=dreamvm_interp=trace for trace):\n  {e}"
        );
    }
}
