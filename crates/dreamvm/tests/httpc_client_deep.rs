//! DEEP differential probe of the `httpc` HTTP client behaviour.
//!
//! Where `httpc_surface.rs` proves the basic request/response surface, this
//! test drives the behaviours that layer on top of a single round-trip -- the
//! ones most likely to expose a divergence in the `gen_tcp`/`ssl` substrate
//! beneath OTP's `inets` bytecode:
//!
//! | Case | Surface |
//! |------|---------|
//! | redirect 303 POST | followed as GET, body dropped (method demotion) |
//! | redirect 307/308 POST | method + body preserved |
//! | redirect 301 GET | followed; relative `Location` resolved |
//! | autoredirect=false | the 302 surfaced directly, `Location` intact |
//! | redirect loop | NO error -- the final 3xx surfaced as `{ok, ...}` |
//! | cookies | Set-Cookie stored, resent next request; which/reset_cookies |
//! | `{stream, self}` | `stream_start`/`stream`/`stream_end` async messages |
//! | `{stream, {self, once}}` | 4-tuple `stream_start` + `stream_next/1` pull |
//! | async cancel | `{sync,false}` -> `{ok, Id}`; `cancel_request/1` -> ok |
//! | keep-alive | two requests reuse one connection (per-conn counter proof) |
//! | gzip | NOT auto-decompressed; raw gzip bytes surfaced |
//! | profiles | `inets:start(httpc, [{profile,_}])` + per-profile options |
//! | get_options | `max_sessions`=2, `keep_alive_timeout`=120000 defaults |
//!
//! ## Differential discipline (ADR 0008)
//!
//! `sources/httpc_client_deep.erl` is the oracle: every assertion is a pattern
//! match against the exact value C BEAM yields, verified by running the same
//! scenarios under the workspace-pinned `erl`/escript before committing. If DREAM
//! diverges on any case, the in-fixture match fails, `run/0` crashes, and
//! `BootExecutor` reports the apply as failed -- panicking this test. A pass is
//! proof DREAM's `httpc` (and the `gen_tcp` layer beneath it) matches C BEAM on
//! the deep surface.
//!
//! The test skips when neither `DREAM_OTP_ROOT` nor `erl` on `PATH` identifies
//! an OTP installation.
//!
//! Run: `cargo test -p dreamvm --test httpc_client_deep -- --nocapture`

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

/// Drives the deep httpc behaviour fixture and asserts the boot apply succeeds.
#[test]
fn httpc_client_deep_matches_c_beam() {
    let Ok(otp) = OtpInstallation::discover() else {
        eprintln!(
            "skipping httpc_client_deep: no OTP installation available. \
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

    let probe_bytes = dreamvm_test_fixtures::fixture_bytes("httpc_client_deep");
    preload_bytes(&mut sched, "httpc_client_deep", probe_bytes);

    let atoms = sched.arc_atom_table();
    let kernel_keys = kernel_app_keys_from_code_path(&sched.code_path(), &atoms)
        .expect("kernel.app must be on the code path for the httpc deep probe");
    let packed_kernel = pack_app_descriptor_etf("kernel", &kernel_keys, &atoms)
        .expect("pack the validated kernel application descriptor");

    let script = BootScript {
        name: "httpc_client_deep".into(),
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
                module: atom("httpc_client_deep"),
                function: atom("run"),
                args: vec![],
            }),
        ],
    };

    // gen_tcp:listen / connect / accept spawn async driver tasks via the tokio
    // current handle; enter a runtime on this thread first (same contract as
    // httpc_surface.rs).
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("tokio runtime for httpc_client_deep");
    let _guard = runtime.handle().enter();

    // The deep fixture runs ~14 httpc behaviours, several of which follow
    // redirects (two round-trips each) through the full OTP gen_server chain.
    // The 100M apply slot budget matches httpc_surface.rs and completes well
    // under a minute in debug.
    // Admit the main driver only after the canonical init relay and kernel
    // I/O services exist, so it inherits a real group leader. Kernel user_sup
    // owns user registration, as in the ordinary boot path.
    let io_bootstrap = BootScript {
        name: "httpc_client_deep_kernel_io".into(),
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
            "httpc_client_deep_matches_c_beam: an httpc behaviour diverged from C BEAM.\n\
             The fixture asserts every result against the exact value OTP 29.0.5 \
             produces; the first mismatch crashed run/0.\n\
             First failure:\n  {e}\n\n\
             Hint: DREAMVM_TRACE_DISPATCH=1 for a dispatch trace; the fixture \
             source (crates/dreamvm-test-fixtures/sources/httpc_client_deep.erl) names \
             each assertion. Re-run the .beam under `erl` to confirm the oracle."
        );
    }
}
