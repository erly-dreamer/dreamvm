//! Native `os_mon` services and Phoenix LiveDashboard callback probe.
//!
//! Proves the following end-to-end through DREAM's real loader, interpreter,
//! scheduler, and hosted-service path:
//!
//!   1. `application:ensure_all_started(os_mon)` starts registered native
//!      `cpu_sup`, `memsup`, and `disksup` workers under OTP's real supervisor.
//!      The workers restart, cache samples, manage alarms, and stop cleanly
//!      with the application without relying on OTP's C port programs.
//!
//!   2. The EXACT MFA sequence Phoenix LiveDashboard's `os_mon_callback/0`
//!      runs returns real (non-dummy) data of sane shape + range. Verified
//!      against `phoenix_live_dashboard/lib/phoenix/live_dashboard/system_info.ex::os_mon_callback/0`:
//!      `cpu_sup:util([detailed, per_cpu])`, `disksup:get_disk_data/0`,
//!      `cpu_sup:avg1/avg5/avg15/nprocs`, `memsup:get_system_memory_data/0`.
//!
//!   3. Public and service protocols share application configuration, while
//!      cached public/direct reads agree, CPU caller state is cleaned up by
//!      monitors, and setters preserve OTP's pre-start behavior.
//!
//! The Erlang driver (`os_mon_callback_probe:run/0`) is the definitive
//! expression of the chain; every step is a pattern match / guard that crashes
//! loudly on a shape/range violation, so this harness gets a precise blocker
//! if anything regresses. Values are nondeterministic, so the driver pins
//! SHAPE + invariant RANGES (the O-1..O-5 discipline), not exact equality.
//!
//! NOT a full Phoenix/LiveDashboard web boot -- that acceptance smoke is heavy
//! and flaky and is tracked separately (see `docs/design/otp-surface/os-mon.md`). This
//! probe proves the data LiveDashboard needs is available without a web boot.
//!
//! ## OTP dependency chain
//!
//! os_mon (start/2 -> supervisor) -> kernel/stdlib application machinery
//! (application, application_controller, supervisor, gen_server, gen, ...).
//! All loaded from the selected OTP code path.
//!
//! ## Skips when OTP is unavailable
//!
//! Set `DREAM_OTP_ROOT` or put `erl` on `PATH`.

use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_code_server::{ApplyEntry, BootInstruction, BootScript, KernelProcessEntry};
use dreamvm_host_runtime::{SchedulerTopology, ShutdownOutcome, Vm, VmConfig};
use dreamvm_ir::{AtomLowerer, DreamModule};
use dreamvm_sched::{
    BEAM_INTERP_STACK_SIZE, BootExecutor, Scheduler, kernel_app_keys_from_code_path,
    pack_app_descriptor_etf,
};
use dreamvm_test_toolchain::OtpInstallation;
use erly_etf::Term as EtfTerm;
use erly_symbols::Atom;
use tokio::runtime::Builder as TokioBuilder;

// ---------------------------------------------------------------------------
// Helpers (mirror gen_event_probe.rs / dets_probe.rs)
// ---------------------------------------------------------------------------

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
    let Ok(otp) = OtpInstallation::discover() else {
        eprintln!(
            "skipping os_mon_callback_probe: no OTP installation available. \
             Set DREAM_OTP_ROOT or run `mise install`."
        );
        return;
    };

    // All OTP 29.0.5 ebin dirs on the code path so os_mon.beam + its
    // transitive deps (application, application_controller, supervisor,
    // gen_server, cpu_sup, memsup, disksup, ...) are loadable.
    let otp_ebins = otp.ebin_dirs().unwrap_or_else(|error| panic!("{error}"));

    // The full BIF table includes os_mon's application callbacks. The public
    // cpu_sup / memsup / disksup modules remain ordinary OTP bytecode and call
    // the registered native services started below.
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
    dreamvm_host_runtime::install_native_spawner(&mut sched, &handle);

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
             get_almost_full_threshold / configuration setters\n\
             First failure:\n  {e}\n\n\
             Hint: run with DREAMVM_TRACE_DISPATCH=1 for a full dispatch trace."
        );
    }
}

/// `memsup:get_memory_data/0` must select the largest process from the whole
/// VM, even when that process is resident on a scheduler other than memsup's.
#[test]
fn memsup_largest_process_spans_every_scheduler() {
    const CONTENDED_VM_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(60);

    let Ok(otp) = OtpInstallation::discover() else {
        eprintln!(
            "skipping memsup multi-scheduler probe: no OTP installation available. \
             Set DREAM_OTP_ROOT or run `mise install`."
        );
        return;
    };

    let fixture_root = tempfile::tempdir().expect("temporary fixture library");
    let ebin = fixture_root.path().join("os_mon_probe-1.0").join("ebin");
    std::fs::create_dir_all(&ebin).expect("create fixture ebin");
    std::fs::write(
        ebin.join("os_mon_callback_probe.beam"),
        dreamvm_test_fixtures::fixture_bytes("os_mon_callback_probe"),
    )
    .expect("stage os_mon callback probe");

    let topology = SchedulerTopology::new(2).expect("two-scheduler topology");
    let vm = Vm::start_blocking(
        VmConfig::new()
            .scheduler_topology(topology)
            .library_dirs([otp.root().join("lib"), fixture_root.path().to_path_buf()])
            .shutdown_timeout(CONTENDED_VM_TIMEOUT)
            .start_application("os_mon"),
    )
    .expect("boot two-scheduler VM with os_mon");

    let result: Atom = vm
        .node()
        .eval_blocking(
            "os_mon_callback_probe",
            "largest_process_across_schedulers",
            &[] as &[i64],
            CONTENDED_VM_TIMEOUT,
        )
        .expect("run multi-scheduler memsup probe");
    assert_eq!(result.as_str(), "ok");
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}
