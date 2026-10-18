//! Deep differential probe of the `httpc` HTTP client surface.
//!
//! Where `inets_probe.rs` proves a single GET round-trip against the OTP
//! `httpd` (and only checks `200 <= Code < 500`), this test drives `httpc`
//! through the full request surface against a hand-rolled in-process
//! `gen_tcp` HTTP/1.1 responder that the fixture fully controls -- so every
//! response is deterministic and every result can be matched byte-for-byte
//! against what C BEAM produces.
//!
//! ## What it exercises (all asserted EXACT inside the fixture)
//!
//! | Case | Surface |
//! |------|---------|
//! | GET 200 | `{{Version, Code, Reason}, Headers, Body}` shape; default body_format=string (list body); parsed headers |
//! | body_format=binary | body surfaced as a binary |
//! | HEAD | empty body, content-length header preserved |
//! | POST | `{Url, Headers, ContentType, Body}` request form; 201 Created |
//! | DELETE | 204 No Content, empty body |
//! | full_result=false | `{ok, {StatusCode, Body}}` two-tuple shape |
//! | chunked | transfer-encoding dechunk + header strip |
//! | 404 | non-2xx still `{ok, ...}` with the error body |
//! | async {sync,false} | `{ok, RequestId}` + `{http, {Id, Result}}` message (binary body) |
//! | connection refused | `{error, {failed_connect, _}}` shape |
//!
//! ## Differential discipline (ADR 0008)
//!
//! `sources/httpc_surface.erl` is the oracle: every assertion is a pattern
//! match against the exact value C BEAM yields, verified by running the same
//! `.beam` under the workspace-pinned `erl` before committing. If DREAM diverges on
//! any case, the in-fixture match fails, `run/0` crashes, and `BootExecutor`
//! reports the apply as failed -- panicking this test. A pass is proof DREAM's
//! `httpc` (and the `gen_tcp` layer beneath it) matches C BEAM on the surface.
//!
//! The test skips when neither `DREAM_OTP_ROOT` nor `erl` on `PATH` identifies
//! an OTP installation.
//!
//! Run: `cargo test -p dreamvm --test httpc_surface -- --nocapture`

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

/// Drives the full httpc surface fixture and asserts the boot apply succeeds.
#[test]
fn httpc_surface_matches_c_beam() {
    let Ok(otp) = OtpInstallation::discover() else {
        eprintln!(
            "skipping httpc_surface: no OTP installation available. \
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

    let probe_bytes = dreamvm_test_fixtures::fixture_bytes("httpc_surface");
    preload_bytes(&mut sched, "httpc_surface", probe_bytes);

    let atoms = sched.arc_atom_table();
    let kernel_keys = kernel_app_keys_from_code_path(&sched.code_path(), &atoms)
        .expect("kernel.app must be on the code path for the httpc surface probe");
    let packed_kernel = pack_app_descriptor_etf("kernel", &kernel_keys, &atoms)
        .expect("pack the validated kernel application descriptor");

    let script = BootScript {
        name: "httpc_surface".into(),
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
                module: atom("httpc_surface"),
                function: atom("run"),
                args: vec![],
            }),
        ],
    };

    // gen_tcp:listen / connect / accept spawn async driver tasks via the tokio
    // current handle; enter a runtime on this thread first (same contract as
    // inets_probe.rs).
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("tokio runtime for httpc_surface");
    let _guard = runtime.handle().enter();

    // The surface fixture runs ten httpc round-trips through the full OTP
    // gen_server message-passing chain (httpc_manager -> httpc_handler ->
    // responder -> back). The default 1M slot budget is too tight; 100M matches
    // inets_probe.rs and completes well under a minute in debug.
    // Admit the main driver only after the canonical init relay and kernel
    // I/O services exist, so it inherits a real group leader. Kernel user_sup
    // owns user registration, as in the ordinary boot path.
    let io_bootstrap = BootScript {
        name: "httpc_surface_kernel_io".into(),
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
            "httpc_surface_matches_c_beam: a request diverged from C BEAM.\n\
             The fixture asserts every httpc result against the exact value OTP \
             29.0.5 produces; the first mismatch crashed run/0.\n\
             First failure:\n  {e}\n\n\
             Hint: DREAMVM_TRACE_DISPATCH=1 for a dispatch trace; the fixture \
             source (crates/dreamvm-test-fixtures/sources/httpc_surface.erl) names \
             each assertion. Re-run the .beam under `erl` to confirm the oracle."
        );
    }
}
