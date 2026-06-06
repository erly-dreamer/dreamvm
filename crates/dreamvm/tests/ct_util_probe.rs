//! ct_run BIF probe (v0.6 re-investigation after B1-B4 fixes).
//!
//! Tests the four BIF fixes that unblocked ct_run startup on DREAM.
//! Each step exercises the exact code path the original investigation
//! identified as blocked.
//!
//! | Blocker | BIF                       | Fix | Test step |
//! |---------|---------------------------|-----|-----------|
//! | B1      | os:timestamp/0            | delegates to erlang:timestamp/0 | test_b1_os_timestamp |
//! | B2      | init:script_id/0          | synthetic {dream, OtpRelease}   | test_b2_init_script_id |
//! | B3      | code:objfile_extension/0  | returns ".beam" charlist        | test_b3_code_objfile_extension |
//! | B4      | io:format/3 + prim_file   | routes through prim_file:write  | test_b4_io_format_prim_file_fd |
//!
//! Plus a `ct_logs:log_timestamp/1` smoke test that exercises the exact
//! B1 crash path (`?now` macro at ct_logs.erl:780 in the logger process).
//!
//! ## OTP source citations
//!
//! - `kernel/src/os.erl:284` -- `os:timestamp/0` nif stub (B1)
//! - `erts/preloaded/src/init.erl:402` -- `init:script_id/0` (B2)
//! - `kernel/src/code.erl:541-542` -- `code:objfile_extension/0` (B3)
//! - `ct_logs.erl:85,780` -- `?now` macro + logger startup (B1 path)
//!
//! ## Investigation reference
//!
//! `docs/process/ct-run-empirical-investigation.md`
//!
//! ## Skips cleanly when OTP 29.0.1 is not installed
//!
//! `mise install` provisions the pinned OTP. CI has it; local agents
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
// Helpers (shared pattern with gen_event_probe.rs / dets_probe.rs)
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

/// ct_run B1-B4 BIF probe: verifies all four blockers are resolved.
///
/// Steps:
///   B1: os:timestamp/0 returns a valid {MegaSecs, Secs, MicroSecs} triple.
///   B2: init:script_id/0 returns a {_, OtpRelease} tuple.
///   B3: code:objfile_extension/0 returns the charlist ".beam".
///   B4: io:format/3 with a prim_file fd writes to the file (not stdout).
///   ct_logs:log_timestamp/1 smoke: exercises the exact B1 crash path.
///
/// Run with:
///
///   cargo test -p dreamvm --test ct_util_probe ct_run_b1_b4_bif_probe
///
/// Or for a full dispatch trace:
///
///   DREAMVM_TRACE_DISPATCH=1 cargo test -p dreamvm --test ct_util_probe ct_run_b1_b4_bif_probe -- --nocapture
#[test]
fn ct_run_b1_b4_bif_probe() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!(
            "skipping ct_util_probe: mise OTP 29.0.1 not installed. \
             Run `mise install` to provision the pinned toolchain."
        );
        return;
    };

    // Add ALL OTP ebin dirs so ct_logs.beam, os.beam, code.beam, calendar.beam,
    // io_lib.beam, etc. all load on demand.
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

    // Preload the ct_util_probe fixture (the Erlang driver).
    let probe_bytes = dreamvm_test_fixtures::fixture_bytes("ct_util_probe");
    preload_bytes(&mut sched, "ct_util_probe", probe_bytes);

    let script = BootScript {
        name: "ct_util_probe".into(),
        version: "1.0".into(),
        instructions: vec![BootInstruction::Apply(ApplyEntry {
            module: atom("ct_util_probe"),
            function: atom("run"),
            args: vec![],
        })],
    };

    // The probe uses file:open + io:format + file:read_file, which may involve
    // selective receives; use the full BEAM interp stack.
    let outcome = std::thread::scope(|s| {
        std::thread::Builder::new()
            .name("ct-util-probe-bootexec".into())
            .stack_size(BEAM_INTERP_STACK_SIZE)
            .spawn_scoped(s, || BootExecutor::new(&mut sched).run(&script))
            .expect("spawn ct-util probe thread")
            .join()
            .expect("ct-util probe thread panicked")
    });

    if let Err(e) = outcome {
        panic!(
            "ct_run_b1_b4_bif_probe: probe failed.\n\
             Steps: B1 os:timestamp/0 / B2 init:script_id/0 / B3 code:objfile_extension/0 \
             / B4 io:format/3+prim_file / ct_logs:log_timestamp/1 smoke\n\
             First failure:\n  {e}\n\n\
             Hint: run with DREAMVM_TRACE_DISPATCH=1 for a full dispatch trace.\n\
             See docs/process/ct-run-empirical-investigation.md for blocker history."
        );
    }
}
