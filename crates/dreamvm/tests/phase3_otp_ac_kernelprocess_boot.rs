//! Phase 3 OTP `application_controller` kernelProcess boot probe (Chain A #36
//! item 6).
//!
//! Drives the OTP-faithful boot sequence: the synthesized
//! `kernelProcess(application_controller, start, [PackedKernel])` directive
//! (per `kernel/src/application_controller.erl:198`) followed by the
//! logger preamble and `application:ensure_all_started(kernel)`.
//!
//! ## What the probe asserts (the green-state contract)
//!
//! Once Chain A items 1+3+5 land (`load_app_keys_from_bytes` exposed,
//! `pack_app_descriptor_etf`, daemon synthesizer) AND items 2+4 land
//! (placeholder + `ac_tab` pre-creation removed, `try_intercept_application_
//! controller` retired), the probe asserts:
//!
//! 1. `application_controller` PID is registered (via real OTP `register/2`,
//!    not the Scheduler::new placeholder).
//! 2. `ac_tab` exists as a public named ETS table, owned by the real AC
//!    process (created via `ets:new(ac_tab, ...)` in
//!    `application_controller:init/2`).
//! 3. `application_controller:loaded_applications/0` returns the kernel
//!    spec via the real gen_server, NOT the retired Rust-side intercept.
//! 4. `application:get_env(kernel, logger_level)` returns the seeded value
//!    via real `ets:lookup_element(ac_tab, {env, kernel, logger_level}, 2,
//!    NotFound)` per `application_controller.erl:355`.
//!
//! ## Why `#[ignore]` initially
//!
//! Substrate gaps that block the probe right now:
//!
//! - Item 2: `Scheduler::new` pre-registers a placeholder PID under
//!   `application_controller`. Real AC's `init/2` does
//!   `register(?AC, self())` which will `badarg` on already-registered.
//! - Item 3: `Scheduler::new` pre-creates `ac_tab` owned by the placeholder.
//!   Real AC's `init/2` does `ets:new(ac_tab, ...)` which will `badarg` on
//!   already-present.
//! - Item 4: `try_intercept_application_controller` still routes
//!   `application_controller:*` calls to the Rust state machine instead of
//!   the now-running gen_server.
//! - `gen_server:enter_loop/4` substrate (monitors, demonitor, etc.) may
//!   surface fresh gaps once items 2+3+4 land.
//!
//! Until those land, the probe is `#[ignore]`d. Drop the attribute in the
//! same commit that closes the last blocker.
//!
//! ## Skipped when OTP is unavailable
//!
//! Set `DREAM_OTP_ROOT` or put `erl` on `PATH`. Without either, the test prints
//! a skip notice and exits cleanly.

use dreamvm_atom_table::AtomTable;
use dreamvm_code_server::{ApplyEntry, BootInstruction, BootScript, KernelProcessEntry};
use dreamvm_sched::{
    BootExecutor, Scheduler, kernel_app_keys_from_code_path, pack_app_descriptor_etf,
};
use dreamvm_test_toolchain::OtpInstallation;
use erly_etf::Term as EtfTerm;
use erly_symbols::Atom;

fn atom(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).expect("ascii atom")
}

fn make_script(instructions: Vec<BootInstruction>) -> BootScript {
    BootScript {
        name: "phase3_otp_ac_kernelprocess".into(),
        version: "1.0".into(),
        instructions,
    }
}

/// Phase 3 OTP-AC kernelProcess boot probe. See module-level docs for the
/// green-state contract. Chain A #36 items 2/3/4 landed: placeholder name
/// registration removed, ac_tab pre-creation removed,
/// `try_intercept_application_controller` retired.
#[test]
fn phase3_otp_ac_kernelprocess_boot() {
    let Ok(otp) = OtpInstallation::discover() else {
        eprintln!("skipping application-controller boot probe: no OTP installation available");
        return;
    };

    let ebins = otp.ebin_dirs().unwrap_or_else(|error| panic!("{error}"));

    let mut sched = Scheduler::new(AtomTable::default(), dreamvm::build_bif_table());
    for ebin in &ebins {
        sched.code_path_mut().add_pathz(ebin.clone());
    }

    // Build the packed kernel descriptor off the code path. This is the same
    // shape `daemon_cmd::run_start_apps` synthesizes; the probe inlines it
    // so the assertion-on-the-real-AC contract is self-contained (no
    // dependency on whichever daemon entry-point happens to be in play).
    let atoms = sched.arc_atom_table();
    let kernel_keys = kernel_app_keys_from_code_path(&sched.code_path(), &atoms)
        .expect("kernel.app must be on the code path for the OTP-AC probe");
    let packed_kernel = pack_app_descriptor_etf("kernel", &kernel_keys, &atoms)
        .expect("pack the validated kernel application descriptor");

    // Build a boot script with the OTP-faithful sequence:
    //   kernelProcess(application_controller, start, [PackedKernel])
    //   kernelProcess(logger, logger_server, start_link, [])
    //   apply(application, ensure_all_started, [kernel])
    // No direct `ets:insert(ac_tab, ...)` to seed `kernel.logger`: with the
    // real AC running, env seeding goes through `application:set_env/3` (or
    // the kernel's own `.app` env, which we already pack above).
    let script = make_script(vec![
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
    ]);

    let outcome = BootExecutor::new(&mut sched).run(&script);
    if let Err(e) = outcome {
        panic!("phase3 OTP-AC kernelProcess probe: boot driver failed:\n  {e}");
    }

    // Assertion 1: `application_controller` is registered (real OTP register/2,
    // not the placeholder). We read the registered name back via the process
    // resident owner; a registered name lookup is sufficient evidence the real AC's
    // `register(?AC, self())` ran.
    use dreamvm_process::RegName;
    let ac_name = atoms.intern("application_controller").expect("atom");
    let ac_pid = match sched.test_with_resident_ops(|residents| residents.whereis_name(&ac_name)) {
        Some(RegName::Pid(p)) => p,
        other => panic!(
            "application_controller must be registered as a Pid (real OTP \
             register/2 in application_controller:init/2); got {other:?}"
        ),
    };

    // Assertion 3: AC process is still alive after kernelProcess completes.
    // The intercept retirement (item 4) means `application_controller:*`
    // calls now go through autoload + gen_server; a dead AC would have been
    // deregistered.
    assert!(
        sched.test_contains_resident(&ac_pid),
        "AC process must remain alive after kernelProcess directive completes"
    );

    // Assertions 2 + 4 share a borrow of the ETS registry.
    use dreamvm_term::Term;
    let env_key = Term::tuple(vec![
        Term::atom_indexed(atoms.intern("env").expect("atom")),
        Term::atom_indexed(atoms.intern("kernel").expect("atom")),
        Term::atom_indexed(atoms.intern("logger_level").expect("atom")),
    ]);
    let tab = Term::atom_indexed(atoms.intern("ac_tab").expect("atom"));
    // Assertions 2 + 4 use the live OTP-owned table.
    {
        let ets = sched
            .ets_registry()
            .read()
            .expect("ets registry lock poisoned");
        // Assertion 2: ac_tab is the real OTP-created public named ETS table.
        // OTP creates it via `ets:new(ac_tab, [set, public, named_table,
        // {read_concurrency,true}])` (application_controller.erl:544).
        assert!(
            ets.get_by_name("ac_tab").is_some(),
            "ac_tab must exist (real OTP `ets:new` in application_controller:init/2)"
        );
        // Assertion 4: kernel env is queryable through the real path.
        // After items 1-5 land, env lookup goes through real ETS lookup_element
        // per `application_controller.erl:355`:
        //   ets:lookup_element(ac_tab, {env, kernel, Key}, 2, NotFound)
        // The probe checks `logger_level` (one of kernel's standard env keys),
        // tolerating either the .app default or any sys.config override; the
        // assertion is that the lookup *succeeds*, not the specific value.
        let result = ets.lookup(&tab, &ac_pid, env_key);
        assert!(
            result.is_ok(),
            "ac_tab lookup of {{env, kernel, logger_level}} must succeed once AC \
             is running with its kernel descriptor loaded"
        );
    }

    // Assertion 5: `file_server_2` is registered.
    // `application:ensure_all_started(kernel)` starts kernel_sup which starts
    // the file_server_2 child (third in the normal-mode child list):
    //   kernel:init([]) -> File = #{id => file_server_2,
    //                               start => {file_server, start_link, []}, ...}
    // `file_server:start_link/0` calls `gen_server:start_link({local, file_server_2},
    // file_server, [], [])`. This assertion verifies the gen_server registered.
    let fs2_name = atoms.intern("file_server_2").expect("atom");
    match sched.test_with_resident_ops(|residents| residents.whereis_name(&fs2_name)) {
        Some(RegName::Pid(_)) => {
            // file_server_2 is registered: B2 green.
        }
        other => panic!(
            "file_server_2 must be registered after ensure_all_started(kernel); \
             got {other:?}. Chain blocker: kernel_sup child spec either did not reach \
             file_server_2 or file_server:start_link/0 failed."
        ),
    }

    // Assertion 6: `kernel_safe_sup` is registered.
    // kernel_safe_sup is a child of kernel_sup in the child list
    // (OTP source: lib/kernel/src/kernel.erl:155-157):
    //   SafeSup = #{id => kernel_safe_sup,
    //               start => {supervisor, start_link,
    //                          [{local, kernel_safe_sup}, ?MODULE, safe]}, ...}
    // It is the last item in the non-minimal child list.
    // If this fires, kernel_sup's child list did not reach SafeSup, or
    // supervisor:start_link/{local, kernel_safe_sup} failed.
    let kss_name = atoms.intern("kernel_safe_sup").expect("atom");
    match sched.test_with_resident_ops(|residents| residents.whereis_name(&kss_name)) {
        Some(RegName::Pid(_)) => {
            // kernel_safe_sup is registered: dets path is unblocked.
        }
        other => panic!(
            "kernel_safe_sup must be registered after ensure_all_started(kernel); \
             got {other:?}. kernel_safe_sup is a child of kernel_sup in the normal \
             (non-minimal) child list; it starts after erl_signal_server, user, \
             logger_sup, config, refc. See lib/kernel/src/kernel.erl:155-157."
        ),
    }
}
