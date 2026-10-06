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

use std::convert::Infallible;
use std::sync::{Arc, mpsc};

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_code_server::{ApplyEntry, BootInstruction, BootScript, KernelProcessEntry};
use dreamvm_host_runtime::{
    SchedulerRuntimeService, SchedulerTopology, ShutdownOutcome, Vm, VmConfig, runtime_assembly,
};
use dreamvm_ir::DreamModule;
use dreamvm_process::SpawnOpts;
use dreamvm_sched::{
    BEAM_INTERP_STACK_SIZE, BootExecutor, EntryPoint, Scheduler, kernel_app_keys_from_code_path,
    pack_app_descriptor_etf,
};
use dreamvm_term::{AtomIndex, Pid as DreamPid};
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
fn lower_bytes(_sched: &Scheduler, label: &str, bytes: &[u8]) -> DreamModule {
    let repr = dreamvm_loader::parse_beam(bytes)
        .unwrap_or_else(|e| panic!("{label}.beam: parse failed: {e:?}"));
    dreamvm_ir::lower(&repr, &BifTable::new())
        .unwrap_or_else(|e| panic!("{label}.beam: lower failed: {e:?}"))
}

fn preload_bytes(sched: &mut Scheduler, label: &str, bytes: &[u8]) {
    let module = lower_bytes(sched, label, bytes);
    let _module = sched
        .activate_portable_module(Arc::new(module))
        .expect("portable test module activates");
}

/// Test-only runtime composition which admits one real BEAM process directly
/// on the sole sibling scheduler. Ordinary BEAM children remain pinned to
/// their parent's owner; this service does not select, move, or rebalance them.
struct SiblingMemoryCandidateService {
    module: Arc<DreamModule>,
    function: AtomIndex,
    spawn_on_drive: bool,
    attempted: bool,
    admitted: mpsc::SyncSender<Result<DreamPid, String>>,
}

impl SchedulerRuntimeService for SiblingMemoryCandidateService {
    fn worker_service(&mut self) -> Option<Box<dyn SchedulerRuntimeService>> {
        Some(Box::new(Self {
            module: Arc::clone(&self.module),
            function: self.function.clone(),
            spawn_on_drive: true,
            attempted: false,
            admitted: self.admitted.clone(),
        }))
    }

    fn drive(&mut self, scheduler: &mut Scheduler, _runtime: &tokio::runtime::Handle) {
        if !self.spawn_on_drive || self.attempted {
            return;
        }
        self.attempted = true;
        let result = scheduler
            .try_spawn_module_arc(
                Arc::clone(&self.module),
                EntryPoint {
                    function: self.function.clone(),
                    args: Vec::new(),
                },
                SpawnOpts::default(),
            )
            .map_err(|error| error.to_string());
        let _ = self.admitted.send(result);
    }

    fn begin_shutdown(&mut self, _scheduler: &mut Scheduler, _runtime: &tokio::runtime::Handle) {}

    fn finish_shutdown(
        self: Box<Self>,
        _scheduler: &mut Scheduler,
        _runtime: &tokio::runtime::Handle,
    ) {
    }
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

    // Full boot sequence (the AC must be up before `application:ensure_all_started`
    // -- the same precondition dets / inets probes have):
    //   1. Start application_controller (real OTP gen_server -- registers
    //      itself as `application_controller`, creates `ac_tab`).
    //   2. Start logger_server.
    //   3. ensure_all_started(kernel).
    //   4. os_mon_callback_probe:run/0 -- starts :os_mon then runs the
    //      LiveDashboard os_mon_callback/0 MFA sequence.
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
                let mut sched = Scheduler::new(AtomTable::default(), dreamvm::build_bif_table());
                dreamvm_host_runtime::install_compiled_native_child_factories(&sched, &handle);
                for ebin in &otp_ebins {
                    sched.code_path_mut().add_pathz(ebin.clone());
                }
                preload_bytes(
                    &mut sched,
                    "os_mon_callback_probe",
                    dreamvm_test_fixtures::fixture_bytes("os_mon_callback_probe"),
                );
                let atoms = sched.arc_atom_table();
                let kernel_keys = kernel_app_keys_from_code_path(&sched.code_path(), &atoms)
                    .expect("kernel.app must be on the code path for the os_mon probe");
                let packed_kernel = pack_app_descriptor_etf("kernel", &kernel_keys, &atoms)
                    .expect("pack the validated kernel application descriptor");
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
    // Three waits, three budgets, because one name spent three times is a sum
    // no reader sees. At 60s each they totalled 180s -- exactly nextest's cap,
    // so whichever leg hung, the report was "test timed out" rather than which
    // wait expired and what the VM had printed.
    //
    // Sized from measurement rather than from caution. Three runs of this test
    // on the arena collector (`dreamvm` defaults to `unsafe-arena`), debug
    // build, on a host at load average 54-58 across 32 cores: boot 2.8-3.1s
    // (untimed), admission 0.003-2.5ms, probe 0.84-1.15s, drain 0.15-0.28s.
    // Each budget below is at least 25x its leg's loaded maximum, and the three
    // together leave a third of the cap unspent for the untimed boot.

    /// The sibling runtime service reports the candidate admitted. Effectively
    /// instant -- it is admitted during boot, so the message is already queued
    /// when this waits for it -- and the budget is here for the case where it
    /// never arrives at all.
    const ADMISSION_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);
    /// `memsup:get_memory_data/0` walking every scheduler. The only leg that
    /// runs real BEAM work, so the only one with a budget worth its size.
    const PROBE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(60);
    /// Draining a two-scheduler VM with `os_mon` up.
    const SHUTDOWN_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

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
    let (admitted_tx, admitted_rx) = mpsc::sync_channel(1);
    let config = runtime_assembly::attach_runtime_service(
        VmConfig::new()
            .scheduler_topology(topology)
            .library_dirs([otp.root().join("lib"), fixture_root.path().to_path_buf()])
            .shutdown_timeout(SHUTDOWN_TIMEOUT)
            .start_application("os_mon"),
        move |scheduler, _runtime| {
            let module = Arc::new(lower_bytes(
                scheduler,
                "os_mon_callback_probe",
                dreamvm_test_fixtures::fixture_bytes("os_mon_callback_probe"),
            ));
            let function = scheduler
                .atom_table()
                .intern("sibling_memory_candidate")
                .expect("candidate function atom fits the VM atom table");
            Ok::<_, Infallible>(SiblingMemoryCandidateService {
                module,
                function,
                spawn_on_drive: false,
                attempted: false,
                admitted: admitted_tx.clone(),
            })
        },
    );
    let vm = Vm::start_blocking(config).expect("boot two-scheduler VM with os_mon");

    admitted_rx
        .recv_timeout(ADMISSION_TIMEOUT)
        .expect("sibling runtime service reports candidate admission")
        .expect("admit the memory candidate on scheduler 2");

    let result: Atom = vm
        .node()
        .eval_blocking(
            "os_mon_callback_probe",
            "largest_process_across_schedulers",
            &[] as &[i64],
            PROBE_TIMEOUT,
        )
        .unwrap_or_else(|error| {
            if matches!(&error, dreamvm_host_runtime::EvalError::Timeout) {
                let snapshot = vm.node().eval_terms_blocking(
                    "os_mon_callback_probe",
                    "shutdown_snapshot",
                    Vec::new(),
                    std::time::Duration::from_secs(2),
                );
                eprintln!(
                    "os_mon application-stop target snapshot: {:?}",
                    snapshot.map(dreamvm_etf::owned_to_etf),
                );
            }
            if let dreamvm_host_runtime::EvalError::Raised(exception) = &error {
                panic!(
                    "run multi-scheduler memsup probe: class={:?} reason={:?} stacktrace={:?}",
                    exception.class,
                    dreamvm_etf::owned_to_etf(exception.reason.clone()),
                    dreamvm_etf::owned_to_etf(exception.stacktrace.clone()),
                );
            }
            panic!("run multi-scheduler memsup probe: {error:?}");
        });
    assert_eq!(result.as_str(), "ok");
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}
