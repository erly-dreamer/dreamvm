//! dets readiness probe (v0.6 investigation).
//!
//! Exercises the minimal dets path through DREAM:
//!   open_file -> insert -> lookup -> close
//!
//! The probe is `#[ignore]`d; it exists to capture the first failure mode when
//! run explicitly.  The investigation document records the observed failure.
//!
//! ## OTP call chain under the probe
//!
//! ```text
//! dets:open_file/2
//!   -> dets_server:open_file/2     (gen_server:call to 'dets' process)
//!   -> dets_server:ensure_started()
//!      -> supervisor:start_child(kernel_safe_sup, DetsSupSpec)
//!      -> supervisor:start_child(kernel_safe_sup, DetsServerSpec)
//!   -> dets:istart_link/1          (table-per-process gen_server)
//!   -> dets:internal_open/3
//!   -> dets_utils:open/2
//!   -> file:open(File, [raw, binary, read, write])
//!      NOTE: raw mode goes through prim_file directly, not file_server_2
//! dets:insert/2  -> gen_server:call to table pid
//! dets:lookup/2  -> gen_server:call to table pid
//! dets:close/1   -> dets_server:close/1
//! ```
//!
//! ## Expected failure on DREAM (as of investigation date)
//!
//! `kernel_safe_sup` is not registered -- it is a child of `kernel_sup` which
//! requires the full Chain A AC boot (file_server_2 phase B1+B2).
//! `supervisor:start_child(kernel_safe_sup, ...)` raises `noproc` because
//! `kernel_safe_sup` does not exist, aborting `dets_server:ensure_started/0`.
//!
//! ## See also
//!
//! `docs/process/dets-readiness-investigation.md`

use std::path::{Path, PathBuf};
use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_code_server::{ApplyEntry, BootInstruction, BootScript};
use dreamvm_ir::{AtomLowerer, DreamModule};
use dreamvm_sched::{BEAM_INTERP_STACK_SIZE, BootExecutor, Scheduler};
use erly_symbols::Atom;

// ---------------------------------------------------------------------------
// Helpers (shared pattern with gen_event_probe.rs)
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

/// dets readiness probe: open_file -> insert -> lookup -> close.
///
/// Marked `#[ignore]` because it will fail until kernel_safe_sup and
/// file_server_2 are running under the real OTP AC boot (Chain A B1+B2).
/// Run explicitly with:
///
///   cargo test -p dreamvm --test dets_probe dets_open_insert_lookup_close -- --ignored
///
/// to capture the exact first failure mode.
#[test]
#[ignore = "dets blocked on kernel_safe_sup (Chain A B1+B2); see dets-readiness-investigation.md"]
fn dets_open_insert_lookup_close() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!(
            "skipping dets_probe: mise OTP 29.0.1 not installed. \
             Run `mise install` to provision the pinned toolchain."
        );
        return;
    };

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

    // Preload the dets_probe fixture so dets_probe:run/0 is callable.
    let probe_bytes = dreamvm_test_fixtures::fixture_bytes("dets_probe");
    preload_bytes(&mut sched, "dets_probe", probe_bytes);

    let script = BootScript {
        name: "dets_probe".into(),
        version: "1.0".into(),
        instructions: vec![BootInstruction::Apply(ApplyEntry {
            module: atom("dets_probe"),
            function: atom("run"),
            args: vec![],
        })],
    };

    let outcome = std::thread::scope(|s| {
        std::thread::Builder::new()
            .name("dets-probe-bootexec".into())
            .stack_size(BEAM_INTERP_STACK_SIZE)
            .spawn_scoped(s, || BootExecutor::new(&mut sched).run(&script))
            .expect("spawn dets probe thread")
            .join()
            .expect("dets probe thread panicked")
    });

    if let Err(e) = outcome {
        panic!(
            "dets_open_insert_lookup_close: probe failed.\n\
             Steps: open_file / insert / lookup / close\n\
             First failure:\n  {e}\n\n\
             Hint: run with DREAMVM_TRACE_DISPATCH=1 for a full dispatch trace.\n\
             See docs/process/dets-readiness-investigation.md for the dependency chain."
        );
    }
}
