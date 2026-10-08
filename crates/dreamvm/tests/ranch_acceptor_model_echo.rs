//! ranch acceptor-model echo round-trip probe.
//!
//! Pins the gen_tcp / inet BIF surface that ranch 2.2.0's TCP acceptor pool
//! exercises: a TCP echo server accepts a connection, hands the socket to a
//! protocol process via `controlling_process/2`, the protocol process runs a
//! passive `recv`/`send` echo loop, and a client connects, sends, and asserts
//! the echo. This is the substrate ranch sits on (the `ranch_tcp` transport is
//! plain `gen_tcp` with passive `{active, false}` recv -- see
//! `ranch_acceptor.erl:loop/5` + `ranch_tcp.erl`).
//!
//! ## Why this shape (vs vendoring the full ranch lib)
//!
//! The real ranch 2.2.0 library (compiled from the pinned hex tarball against
//! mise OTP 29.0.5) runs green end-to-end on DREAM: `ranch_app:start/2`
//! (ranch_server ETS + ranch_sup) -> `ranch:start_listener/5` (ranch_listener_sup
//! -> ranch_acceptors_sup -> ranch_acceptor loop -> ranch_conns_sup) -> the
//! `ranch_echo_protocol` handshake + recv/send echo -> a client gen_tcp
//! round-trip. That empirical run confirmed NO additional BIF gaps beyond the
//! B1/B2/B3 blockers that already landed (prim_tty kernel supervisor,
//! file_server_2, erpc host).
//!
//! Vendoring 17 third-party ranch modules into the fixture tree is dep-mgmt
//! churn, not a fixture concern; this committed fixture reproduces ranch's
//! exact acceptor model over `gen_tcp` (the authorized substrate proof) so the
//! BIF surface stays pinned without the third-party vendoring.
//!
//! BEAM-compat (ADR 0008): the `gen_tcp:listen/accept/recv/send/close`,
//! `gen_tcp:controlling_process/2`, `gen_tcp:connect/4`, and `inet:port/1` /
//! `inet:setopts/2` semantics here match C BEAM. The fixture was verified PASS
//! under OTP 29.0.5 before committing.

use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_code_server::{ApplyEntry, BootInstruction, BootScript};
use dreamvm_ir::DreamModule;
use dreamvm_sched::{BootExecutor, Scheduler};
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

/// ranch acceptor-model echo round-trip: accept -> controlling_process handoff
/// -> passive recv/send echo -> client round-trip. Asserts the client receives
/// the exact bytes it sent.
#[test]
fn ranch_acceptor_model_echo_round_trip() {
    let mut sched = Scheduler::new(AtomTable::default(), dreamvm::build_bif_table())
        .expect("qualified test VM clock");

    // Captured-function spawn uses the genuine erlang:spawn/1 wrapper.
    let otp =
        dreamvm_test_toolchain::OtpInstallation::discover().expect("pinned OTP must be installed");
    for ebin in otp.ebin_dirs().expect("pinned OTP code path") {
        sched.code_path_mut().add_pathz(ebin);
    }

    let probe_bytes = dreamvm_test_fixtures::fixture_bytes("ranch_acceptor_model_echo");
    preload_bytes(&mut sched, "ranch_acceptor_model_echo", probe_bytes);

    // gen_tcp:listen/connect spawn async driver tasks via `Handle::try_current()`
    // inside the BIF body; without an entered tokio runtime they return
    // error:no_runtime. (Same pattern as tcp_active_controlling_process_probe.rs.)
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("tokio runtime");
    let _guard = runtime.handle().enter();

    // inet_config requires the genuine application environment owner.
    let atoms = sched.arc_atom_table();
    let kernel_keys = dreamvm_sched::kernel_app_keys_from_code_path(&sched.code_path(), &atoms)
        .expect("kernel.app on the genuine OTP code path");
    let packed_kernel = dreamvm_sched::pack_app_descriptor_etf("kernel", &kernel_keys, &atoms)
        .expect("pack the original kernel application descriptor");
    let script = BootScript {
        name: "ranch_acceptor_model_echo".into(),
        version: "1.0".into(),
        // The public TCP wrapper reads its default module from real inet_db.
        instructions: vec![
            dreamvm_code_server::BootInstruction::KernelProcess(
                dreamvm_code_server::KernelProcessEntry {
                    name: erly_symbols::Atom::from_utf8(b"application_controller")
                        .expect("AC atom"),
                    module: erly_symbols::Atom::from_utf8(b"application_controller")
                        .expect("AC atom"),
                    function: erly_symbols::Atom::from_utf8(b"start").expect("start atom"),
                    args: vec![packed_kernel],
                },
            ),
            BootInstruction::Apply(ApplyEntry {
                module: atom("inet_db"),
                function: atom("start"),
                args: vec![],
            }),
            BootInstruction::Apply(ApplyEntry {
                module: atom("ranch_acceptor_model_echo"),
                function: atom("run"),
                args: vec![],
            }),
        ],
    };

    let outcome = BootExecutor::new(&mut sched)
        .with_apply_slot_budget(10_000_000)
        .run(&script);

    if let Err(e) = outcome {
        panic!(
            "ranch_acceptor_model_echo_round_trip failed: {e}\n\
             This indicates the ranch TCP acceptor surface (accept + \
             controlling_process handoff + passive recv/send echo) is broken on DREAM."
        );
    }
}
