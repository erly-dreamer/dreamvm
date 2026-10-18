//! inets boot + httpd round-trip probe (v0.6 re-probe, all steps green).
//!
//! ## What this test does
//!
//! Drives the full inets boot chain through DREAM:
//!
//! | Step | Erlang call | What it exercises |
//! |------|-------------|-------------------|
//! | 1 | kernel boot | AC + file_server_2 + kernel_sup registered |
//! | 2 | application:ensure_all_started(inets) | inets_sup -> httpc_sup -> httpc_manager (ETS) |
//! | 3 | inets:start(httpd, Config) | httpd supervisor + gen_tcp:listen/2 |
//! | 4 | httpd:info(Pid, [port]) | read back OS-assigned port |
//! | 5 | httpc:request/4 | full HTTP client round-trip to local httpd |
//!
//! All steps pass. httpc receives a 403 Forbidden response from httpd
//! (expected: `GET /` on `/tmp/` document_root is a directory).
//!
//! ## Config discipline
//!
//! The httpd config is kept minimal to avoid file_server_2 on the critical
//! path during startup:
//! - `{server_name, "dream-probe"}` avoids `net_adm:localhost()` -> `/etc/resolv.conf`.
//! - `{mime_types, [...]}` as a list avoids `filelib:is_file(MimePath)`.
//! - `{document_root, "/tmp"}` and `{server_root, "/tmp"}` exist; not read during init.
//!
//! ## Root cause of the original step-5 wedge (resolved)
//!
//! DREAM's `prim_file:open/2` was incorrectly opening directories in read-only
//! mode (Linux `open(dir, O_RDONLY)` succeeds, returning a dirfd). httpd called
//! `file:open("/tmp/", [raw, binary])` expecting `{error, eisdir}` but got
//! `{ok, Fd}`. httpd then sent a 200 OK with `Content-Length` = directory size
//! (4096 bytes), then a 500 error from the `file:read` crash on the dirfd.
//! httpc_handler parsed the 200 OK headers and waited for 4096 body bytes that
//! never arrived. Fix: check `metadata().is_dir()` after `open` in read-only
//! mode and return `{error, eisdir}` (matching OTP's `prim_file_nif.c`).
//!
//! ## Skips when OTP is unavailable
//!
//! Set `DREAM_OTP_ROOT` or put `erl` on `PATH`.

use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_code_server::{ApplyEntry, BootInstruction, BootScript, KernelProcessEntry};
use dreamvm_ir::DreamModule;
use dreamvm_sched::{
    BootExecutor, Scheduler, kernel_app_keys_from_code_path, pack_app_descriptor_etf,
};
use dreamvm_test_toolchain::OtpInstallation;
use erly_symbols::Atom;

// ---------------------------------------------------------------------------
// Helpers (same pattern as gen_event_probe.rs / dets_probe.rs)
// ---------------------------------------------------------------------------

fn atom(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).expect("ascii atom")
}

fn preload_bytes(sched: &mut Scheduler, label: &str, bytes: &[u8]) {
    let repr = dreamvm_loader::parse_beam(bytes)
        .unwrap_or_else(|e| panic!("{label}.beam: parse failed: {e:?}"));
    let module: DreamModule = dreamvm_ir::lower(&repr, &BifTable::new())
        .unwrap_or_else(|e| panic!("{label}.beam: lower failed: {e:?}"));
    let _module = sched
        .activate_portable_module(Arc::new(module))
        .expect("portable test module activates");
}

// ---------------------------------------------------------------------------
// Probe
// ---------------------------------------------------------------------------

/// inets boot + httpd round-trip probe.
///
/// Runs the full chain: kernel boot -> application:start(inets) ->
/// inets:start(httpd, Config) -> httpd:info/2 -> httpc:request/1 ->
/// application:stop(inets).
///
/// inets boot + httpd listen probe (steps 1-3).
///
/// Covers: kernel boot -> application:ensure_all_started(inets) ->
/// inets:start(httpd, Config) -> httpd:info(Pid, [port]) -> port > 0.
///
/// The port being > 0 proves gen_tcp:listen/2 succeeded inside httpd
/// (the OS assigned a free port).
///
/// The full httpc round-trip (step 4) is described below.
///
/// Steps 1-3 (inets boot + httpd listen) pass. Step 4 (httpc:request) is
/// attempted but may be slow in debug mode (large slot budget needed for the
/// full OTP gen_server message-passing chain). Run explicitly with
/// `--include-ignored --nocapture` to observe progress.
///
/// To include step 4: `cargo test -p dreamvm --test inets_probe -- --include-ignored --nocapture`
#[test]
fn inets_boot_httpd_httpc_roundtrip() {
    let Ok(otp) = OtpInstallation::discover() else {
        eprintln!(
            "skipping inets_probe: no OTP installation available. \
             Set DREAM_OTP_ROOT or run `mise install`."
        );
        return;
    };

    let otp_ebins = otp.ebin_dirs().unwrap_or_else(|error| panic!("{error}"));

    let mut sched = Scheduler::new(AtomTable::default(), dreamvm::build_bif_table())
        .expect("qualified test VM clock");
    for ebin in &otp_ebins {
        sched.code_path_mut().add_pathz(ebin.clone());
    }

    // Preload the inets_probe fixture so inets_probe:run/0 is callable.
    let probe_bytes = dreamvm_test_fixtures::fixture_bytes("inets_probe");
    preload_bytes(&mut sched, "inets_probe", probe_bytes);

    // Build the packed kernel descriptor for the AC boot directive.
    let atoms = sched.arc_atom_table();
    let kernel_keys = kernel_app_keys_from_code_path(&sched.code_path(), &atoms)
        .expect("kernel.app must be on the code path for the inets probe");
    let packed_kernel = pack_app_descriptor_etf("kernel", &kernel_keys, &atoms)
        .expect("pack the validated kernel application descriptor");

    // Boot sequence:
    //   1. kernelProcess(application_controller, start, [PackedKernel])
    //      -- starts the real OTP AC gen_server; owns ac_tab.
    //   2. kernelProcess(logger, logger_server, start_link, [])
    //      -- starts the logger server (AC boot prerequisite).
    //   3. apply(application, ensure_all_started, [kernel])
    //      -- starts kernel_sup -> file_server_2 + inet_db + kernel_safe_sup + ...
    //   4. apply(inets_probe, run, [])
    //      -- application:start(inets) -> httpd listen -> httpc round-trip.
    let script = BootScript {
        name: "inets_probe".into(),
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
                args: vec![erly_etf::Term::Atom(atom("kernel"))],
            }),
            BootInstruction::Apply(ApplyEntry {
                module: atom("inets_probe"),
                function: atom("run"),
                args: vec![],
            }),
        ],
    };

    // Tokio-runtime contract: gen_tcp:listen/2 and gen_tcp:connect/3,4 call
    // `Handle::try_current()` inside the BIF body to spawn async driver tasks.
    // Without an entered runtime, they return `error:no_runtime`. Create one
    // and enter it on this thread before driving the BootExecutor.
    // (Same pattern as phase6_endpoint_bind.rs.)
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("tokio runtime for inets_probe");
    let _guard = runtime.handle().enter();

    // The inets round-trip exercises a deep gen_server message-passing chain
    // (httpc_manager -> httpc_handler -> httpd -> httpc_handler ->
    // httpc_manager -> inets_probe) that exceeds the default 1M slot budget.
    // Empirically a 100M cap completes well under one minute on this hardware.
    // The default 1M is intentionally tight to surface boot-time regressions
    // early; the 100x bump here is specific to the inets round-trip depth.
    // The boot driver inherits its group leader when it is admitted. Prepare
    // the shipped init relay and kernel I/O before starting the kernel script;
    // kernel user_sup remains responsible for registering user.
    let io_bootstrap = BootScript {
        name: "inets_probe_kernel_io".into(),
        version: "1.0".into(),
        instructions: vec![
            BootInstruction::Apply(ApplyEntry {
                module: atom("dreamvm_user_io"),
                function: atom("ensure_init_relay"),
                args: vec![],
            }),
            BootInstruction::Apply(ApplyEntry {
                module: atom("dreamvm_user_io"),
                function: atom("ensure_kernel_io_no_user"),
                args: vec![],
            }),
        ],
    };
    BootExecutor::new(&mut sched)
        .run(&io_bootstrap)
        .expect("canonical init relay and kernel I/O bootstrap");
    dreamvm_sched::controllers::boot_executor::admit_boot_init_identity(&mut sched)
        .expect("original boot owner admits its init relay");

    let outcome = BootExecutor::new(&mut sched)
        .with_apply_slot_budget(100_000_000)
        .run(&script);

    if let Err(e) = outcome {
        panic!(
            "inets_boot_httpd_httpc_roundtrip: probe failed.\n\
             Chain: kernel boot -> application:start(inets) -> \
             inets:start(httpd, Config) -> httpd:info/2 -> httpc:request/1\n\
             First failure:\n  {e}\n\n\
             Hint: run with DREAMVM_TRACE_DISPATCH=1 for a full dispatch trace.\n\
             See the module header for the dependency chain."
        );
    }
}
