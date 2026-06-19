//! os_mon application no-op + Phoenix LiveDashboard callback probe
//! (observability O-6).
//!
//! Proves two things end-to-end through DREAM's REAL dispatch surface (loader
//! -> IR -> interp -> `try_intercept_os_mon`), not the dispatch-table-only
//! path the `dreamvm-bif-os-mon` unit tests cover:
//!
//!   1. `application:ensure_all_started(os_mon)` SUCCEEDS without the C port
//!      programs. OTP's os_mon application (`os_mon.erl`, `start/2`) starts a
//!      supervisor whose children are the `cpu_sup` / `memsup` / `disksup`
//!      gen_servers. The public-API MFAs are served natively by DREAM's
//!      dispatch intercept, so the app starts cleanly for apps that list
//!      os_mon as a dependency (LiveDashboard, PromEx).
//!
//!   2. The EXACT MFA sequence Phoenix LiveDashboard's `os_mon_callback/0`
//!      runs returns real (non-dummy) data of sane shape + range. Verified
//!      against `phoenix_live_dashboard/lib/phoenix/live_dashboard/system_info.ex::os_mon_callback/0`:
//!      `cpu_sup:util([detailed, per_cpu])`, `disksup:get_disk_data/0`,
//!      `cpu_sup:avg1/avg5/avg15/nprocs`, `memsup:get_system_memory_data/0`.
//!
//! The Erlang driver (`os_mon_callback_probe:run/0`) is the definitive
//! expression of the chain; every step is a pattern match / guard that crashes
//! loudly on a shape/range violation, so this harness gets a precise blocker
//! if anything regresses. Values are nondeterministic, so the driver pins
//! SHAPE + invariant RANGES (the O-1..O-5 discipline), not exact equality.
//!
//! NOT a full Phoenix/LiveDashboard web boot -- that acceptance smoke is heavy
//! and flaky and is tracked separately (see `docs/design/os-mon.md`). This
//! probe proves the data LiveDashboard needs is available without a web boot.
//!
//! ## OTP dependency chain
//!
//! os_mon (start/2 -> supervisor) -> kernel/stdlib application machinery
//! (application, application_controller, supervisor, gen_server, gen, ...).
//! All loaded from the live mise-pinned OTP 29.0.1 code path.
//!
//! ## Skips cleanly when OTP 29.0.1 is not installed
//!
//! `mise install` provisions the pinned OTP. CI has it; local agents that have
//! not run `mise install` get a skip notice instead of a failure.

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
use tokio::runtime::Builder as TokioBuilder;

// ---------------------------------------------------------------------------
// Helpers (mirror gen_event_probe.rs / dets_probe.rs)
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
/// IR lowering uses an empty BifTable (same pattern as the gen_event /
/// boot_executor probes); DREAM resolves BIF calls dynamically at dispatch
/// time against the full table the scheduler holds.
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

/// Starts :os_mon, then runs the LiveDashboard `os_mon_callback/0` MFA
/// sequence and asserts every field is real, sane-shaped data.
///
/// The Erlang driver returns `ok` on full success; any pattern-match /
/// range-guard failure propagates as an `InterpError` this test reports.
#[test]
fn os_mon_app_starts_and_livedashboard_callback_returns_real_data() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!(
            "skipping os_mon_callback_probe: mise OTP 29.0.1 not installed. \
             Run `mise install` to provision the pinned toolchain."
        );
        return;
    };

    // All OTP 29.0.1 ebin dirs on the code path so os_mon.beam + its
    // transitive deps (application, application_controller, supervisor,
    // gen_server, cpu_sup, memsup, disksup, ...) are loadable.
    let otp_ebins = collect_otp_ebin_dirs(&otp_root);
    assert!(
        !otp_ebins.is_empty(),
        "expected ebin dirs under {}/lib",
        otp_root.display()
    );

    // The full BIF table includes the os_mon /proc backend, so
    // `try_intercept_os_mon` resolves the cpu_sup / memsup / disksup MFAs.
    let mut sched = Scheduler::new(AtomTable::default(), dreamvm::build_bif_table());
    for ebin in &otp_ebins {
        sched.code_path_mut().add_pathz(ebin.clone());
    }

    // Preload the probe fixture so os_mon_callback_probe:run/0 is callable.
    let probe_bytes = dreamvm_test_fixtures::fixture_bytes("os_mon_callback_probe");
    preload_bytes(&mut sched, "os_mon_callback_probe", probe_bytes);

    // Build the packed kernel descriptor off the code path -- the same shape
    // `daemon_cmd::run_start_apps` synthesizes at boot.
    let atoms = sched.arc_atom_table();
    let kernel_keys = kernel_app_keys_from_code_path(&sched.code_path(), &atoms)
        .expect("kernel.app must be on the code path for the os_mon probe");
    let packed_kernel = pack_app_descriptor_etf("kernel", &kernel_keys, &atoms);

    // Full boot sequence (the AC must be up before `application:ensure_all_started`
    // -- the same precondition dets / inets probes have):
    //   1. Start application_controller (real OTP gen_server -- registers
    //      itself as `application_controller`, creates `ac_tab`).
    //   2. Start logger_server.
    //   3. ensure_all_started(kernel).
    //   4. os_mon_callback_probe:run/0 -- starts :os_mon then runs the
    //      LiveDashboard os_mon_callback/0 MFA sequence.
    let script = BootScript {
        name: "os_mon_callback_probe".into(),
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
                module: atom("os_mon_callback_probe"),
                function: atom("run"),
                args: vec![],
            }),
        ],
    };

    // Multi-thread tokio runtime so any async prim_file BIFs the kernel boot
    // path triggers (pread/pwrite) can spawn their blocking tasks; the
    // boot-executor thread enters the handle so `Handle::try_current()`
    // succeeds inside `trap_io`.
    let runtime = TokioBuilder::new_multi_thread()
        .enable_all()
        .build()
        .expect("tokio runtime for os_mon probe");
    let handle = runtime.handle().clone();

    // The application boot chain + os_mon supervisor start involve selective
    // receives (gen_server:call), which require the full interp stack.
    let outcome = std::thread::scope(|s| {
        std::thread::Builder::new()
            .name("os-mon-callback-probe-bootexec".into())
            .stack_size(BEAM_INTERP_STACK_SIZE)
            .spawn_scoped(s, || {
                let _guard = handle.enter();
                BootExecutor::new(&mut sched).run(&script)
            })
            .expect("spawn os-mon-callback probe thread")
            .join()
            .expect("os-mon-callback probe thread panicked")
    });

    if let Err(e) = outcome {
        panic!(
            "os_mon_app_starts_and_livedashboard_callback_returns_real_data: probe failed.\n\
             Steps: ensure_all_started(os_mon) / which_applications / \
             cpu_sup:util([detailed,per_cpu]) / disksup:get_disk_data / \
             cpu_sup:avg1/avg5/avg15/nprocs / memsup:get_system_memory_data / \
             memsup:get_memory_data/get_os_wordsize/get_check_interval / \
             disksup:get_disk_info/0,1 + get_check_interval + \
             get_almost_full_threshold\n\
             First failure:\n  {e}\n\n\
             Hint: run with DREAMVM_TRACE_DISPATCH=1 for a full dispatch trace."
        );
    }
}
