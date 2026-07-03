//! dets readiness probe (v0.6 investigation).
//!
//! Exercises the minimal dets path through DREAM:
//!   open_file -> insert -> lookup -> close
//!
//! The probe requires the full OTP AC boot (same sequence as
//! `phase3_otp_ac_kernelprocess_boot`) to bring up `kernel_safe_sup` before
//! calling `dets:open_file/2`.  Without `kernel_safe_sup`, `dets_server:
//! ensure_started/0` raises `noproc` and every dets operation fails.
//!
//! ## Boot sequence
//!
//! ```text
//! kernelProcess application_controller:start([PackedKernel])
//! kernelProcess logger_server:start_link([])
//! apply application:ensure_all_started(kernel)
//!   -> kernel_sup starts -> kernel_safe_sup registered
//! apply dets_probe:run/0
//!   -> dets:open_file/2
//!      -> dets_server:ensure_started()
//!         -> supervisor:start_child(kernel_safe_sup, DetsSupSpec)   <- now works
//!         -> supervisor:start_child(kernel_safe_sup, DetsServerSpec)
//!      -> dets:istart_link/1
//!      -> dets:internal_open/3
//!      -> file:open(File, [raw, binary, read, write])
//!         NOTE: raw mode goes through prim_file directly
//! dets:insert/2  -> gen_server:call to table pid
//! dets:lookup/2  -> gen_server:call to table pid
//! dets:close/1   -> dets_server:close/1
//! ```
//!
//! ## See also
//!
//! `docs/process/dets-readiness-investigation.md`

use std::path::{Path, PathBuf};
use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_code_server::{ApplyEntry, BootInstruction, BootScript, KernelProcessEntry};
use dreamvm_ir::{AtomLowerer, DreamModule};
use dreamvm_sched::{
    BEAM_INTERP_STACK_SIZE, BootExecutor, Scheduler, kernel_app_keys_from_code_path,
    pack_app_descriptor_etf,
};
use erly_etf::Term as EtfTerm;
use erly_symbols::Atom;

// Tokio is required: `prim_file:pwrite` and `prim_file:pread` are async BIFs
// that use `NativeOutcome::Trap(future)`.  The trap mechanism spawns a blocking
// task via `tokio::task::spawn_blocking`; without a live runtime on the
// calling thread `trap_io` falls into its `Err(_) -> badarg` arm and the
// BIF raises immediately.  We build a multi-thread runtime and enter it so
// every scheduler thread (including the boot-executor thread) can find it
// via `Handle::try_current()`.
use tokio::runtime::Builder as TokioBuilder;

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

/// dets standalone BIF surface probe.
///
/// Exercises the priority dets API through DREAM's prim_file substrate:
/// open_file, insert, lookup, member, safe_fixtable, info/1,2, sync,
/// first/next key iteration, foldl, select, match_object, traverse,
/// delete, delete_all_objects, close.
///
/// The full AC boot sequence brings up `kernel_safe_sup` (a child of
/// `kernel_sup`) which is required by `dets_server:ensure_started/0`.
/// Once `kernel_safe_sup` is registered, dets can start its own children
/// (`dets_sup` + `dets` server) under it and proceed with file operations.
///
/// ## Scan path (foldl / traverse / select / match_object)
///
/// `dets:foldl/3`, `dets:traverse/2`, `dets:select/2`, and
/// `dets:match_object/2` all use the `{match, ...}` + `{match_init, ...}`
/// gen_server protocol which triggers `scan_read` -> `pread_n` -> the dets
/// freelist scan path.  `dets_v9:scan_skip` extracts sub-binaries from the
/// raw file data and returns them in the `Ts` accumulator.  Those binaries are
/// passed to `erlang:binary_to_term/1` by `do_trav_bins`/`foldl_bins`.
///
/// The sub-binaries contain the ETF-encoded object followed by padding
/// and subsequent bucket data.  OTP's `binary_to_term/1` ignores trailing
/// bytes after the first complete term (documented in `dets_v9.erl`'s
/// "binary_to_term/1 ignores garbage at the end" comment).  DREAM's
/// `decode_with_prefix` previously rejected trailing bytes with
/// `TrailingBytes`, causing every scan to fail.  Fixed by switching to
/// `decode_one_term_from_prefix` in `dreamvm-etf::binary_to_term`.
///
/// ## History
///
/// - 2026-06-06 (B10): `op_apply_last` fix -- `Term` returns now call
///   `tail_return_step()`, `Trap` pops the frame before recording `resume_ip`.
/// - 2026-06-07 (this session): `binary_to_term` trailing-bytes fix unblocks
///   foldl / traverse / select / match_object (scan path).
#[test]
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

    // Build the packed kernel descriptor off the code path.  The same shape
    // that `daemon_cmd::run_start_apps` synthesizes at boot.
    let atoms = sched.arc_atom_table();
    let kernel_keys = kernel_app_keys_from_code_path(&sched.code_path(), &atoms)
        .expect("kernel.app must be on the code path for the dets probe");
    let packed_kernel = pack_app_descriptor_etf("kernel", &kernel_keys, &atoms);

    // Full boot sequence:
    //   1. Start application_controller (real OTP gen_server -- registers
    //      itself as `application_controller`, creates `ac_tab`).
    //   2. Start logger_server (kernel_safe_sup needs logger up).
    //   3. ensure_all_started(kernel) -- starts kernel_sup, which starts
    //      kernel_safe_sup as its last normal-mode child.
    //   4. dets_probe:run/0 -- exercises open_file/insert/lookup/close.
    let script = BootScript {
        name: "dets_probe".into(),
        version: "1.0".into(),
        instructions: vec![
            BootInstruction::KernelProcess(KernelProcessEntry {
                name: atom("application_controller"),
                module: atom("application_controller"),
                function: atom("start"),
                args: vec![packed_kernel],
            }),
            BootInstruction::KernelProcess(KernelProcessEntry {
                name: atom("logger"),
                module: atom("logger_server"),
                function: atom("start_link"),
                args: vec![],
            }),
            BootInstruction::Apply(ApplyEntry {
                module: atom("application"),
                function: atom("ensure_all_started"),
                args: vec![EtfTerm::Atom(atom("kernel"))],
            }),
            BootInstruction::Apply(ApplyEntry {
                module: atom("dets_probe"),
                function: atom("run"),
                args: vec![],
            }),
        ],
    };

    // Build a multi-thread tokio runtime so `prim_file:pwrite` and
    // `prim_file:pread` async BIFs can spawn their blocking tasks.
    // The boot-executor thread enters the runtime handle so
    // `Handle::try_current()` succeeds inside `trap_io`.
    let runtime = TokioBuilder::new_multi_thread()
        .enable_all()
        .build()
        .expect("tokio runtime for dets probe");
    let handle = runtime.handle().clone();

    let outcome = std::thread::scope(|s| {
        std::thread::Builder::new()
            .name("dets-probe-bootexec".into())
            .stack_size(BEAM_INTERP_STACK_SIZE)
            .spawn_scoped(s, || {
                let _guard = handle.enter();
                BootExecutor::new(&mut sched).run(&script)
            })
            .expect("spawn dets probe thread")
            .join()
            .expect("dets probe thread panicked")
    });

    if let Err(e) = outcome {
        panic!(
            "dets_open_insert_lookup_close: probe failed.\n\
             Steps: AC boot / open_file / insert / lookup / close\n\
             First failure:\n  {e}\n\n\
             Hint: run with DREAMVM_TRACE_DISPATCH=1 for a full dispatch trace.\n\
             See docs/process/dets-readiness-investigation.md for the dependency chain."
        );
    }
}
