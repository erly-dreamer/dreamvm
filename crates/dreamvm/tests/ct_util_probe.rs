//! Common Test runtime smoke probe.
//!
//! Exercises the runtime calls Common Test uses while starting its logging and
//! test-server processes.
//!
//! The probe covers `os:timestamp/0`, `init:script_id/0`,
//! `code:objfile_extension/0`, and formatted iodata written through a raw
//! `prim_file` descriptor, including refusal by the process-based I/O API.
//!
//! ## OTP source citations
//!
//! - `kernel/src/os.erl:284` -- `os:timestamp/0` NIF stub
//! - `erts/preloaded/src/init.erl:402` -- `init:script_id/0`
//! - `kernel/src/code.erl:541-542` -- `code:objfile_extension/0`
//!
//! ## Skips cleanly when OTP is unavailable
//!
//! Set `DREAM_OTP_ROOT` or put `erl` on `PATH`. `mise install` provisions the
//! workspace-pinned version.

use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_code_server::{ApplyEntry, BootInstruction, BootScript};
use dreamvm_ir::DreamModule;
use dreamvm_sched::{BEAM_INTERP_STACK_SIZE, BootExecutor, Scheduler};
use dreamvm_test_toolchain::OtpInstallation;
use erly_symbols::Atom;

// ---------------------------------------------------------------------------
// Helpers (shared pattern with gen_event_probe.rs / dets_probe.rs)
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

/// Common Test runtime smoke probe.
///
/// Steps:
/// - `os:timestamp/0` returns a valid timestamp triple.
/// - `init:script_id/0` returns the actual boot script name and version.
/// - `code:objfile_extension/0` returns the charlist `".beam"`.
/// - A raw `prim_file` descriptor refuses `io:format/3` as OTP does.
/// - Formatted iodata written with `prim_file:write/2` preserves its bytes.
///
/// Run with:
///
///   cargo test -p dreamvm --test ct_util_probe common_test_runtime_smoke
///
#[test]
fn common_test_runtime_smoke() {
    let Ok(otp) = OtpInstallation::discover() else {
        eprintln!(
            "skipping ct_util_probe: no OTP installation available. \
             Set DREAM_OTP_ROOT or run `mise install`."
        );
        return;
    };

    // Add ALL OTP ebin dirs so ct_logs.beam, os.beam, code.beam, calendar.beam,
    // io_lib.beam, etc. all load on demand.
    let otp_ebins = otp.ebin_dirs().unwrap_or_else(|error| panic!("{error}"));

    let script = BootScript {
        name: "ct_util_probe".into(),
        version: "1.0".into(),
        instructions: vec![BootInstruction::Apply(ApplyEntry {
            module: atom("ct_util_probe"),
            function: atom("run"),
            args: vec![],
        })],
    };

    // The probe uses file:open + io:format + file:read_file, which may involve
    // selective receives; use the full BEAM interp stack.
    let outcome = std::thread::scope(|s| {
        std::thread::Builder::new()
            .name("ct-util-probe-bootexec".into())
            .stack_size(BEAM_INTERP_STACK_SIZE)
            .spawn_scoped(s, || {
                let mut sched = Scheduler::new(AtomTable::default(), dreamvm::build_bif_table())
                    .expect("qualified test VM clock");
                let init_args = std::sync::Arc::clone(&*sched.init_args());
                sched.set_init_args(
                    init_args
                        .as_ref()
                        .clone()
                        .with_script_id(script.name.clone(), script.version.clone()),
                );
                for ebin in &otp_ebins {
                    sched.code_path_mut().add_pathz(ebin.clone());
                }
                preload_bytes(
                    &mut sched,
                    "ct_util_probe",
                    dreamvm_test_fixtures::fixture_bytes("ct_util_probe"),
                );
                BootExecutor::new(&mut sched).run(&script)
            })
            .expect("spawn ct-util probe thread")
            .join()
            .expect("ct-util probe thread panicked")
    });

    if let Err(e) = outcome {
        let detail = match &e {
            dreamvm_sched::BootExecError::ApplyFailed { reason, .. } => {
                let root = dreamvm_term::OwnedTermRolePath::root();
                let first_frame = root.tuple_field(2).unwrap().cons_head().unwrap();
                let roles = reason.clone().select_same_backing_roles(
                    vec![
                        root.tuple_field(0).unwrap(),
                        root.tuple_field(1).unwrap(),
                        first_frame.tuple_field(0).unwrap(),
                        first_frame.tuple_field(1).unwrap(),
                    ]
                    .into_boxed_slice(),
                );
                match roles {
                    Ok(roles) => format!(
                        "class, reason, first-frame module/function: {:?}",
                        roles
                            .into_roles()
                            .into_iter()
                            .map(dreamvm_etf::owned_to_etf)
                            .collect::<Vec<_>>()
                    ),
                    Err(failure) => format!("exception projection: {:?}", failure.rejection),
                }
            }
            _ => e.to_string(),
        };
        panic!(
            "Common Test runtime smoke probe failed.\n\
             Steps: os:timestamp/0 / init:script_id/0 / code:objfile_extension/0 \
             / raw prim_file formatted output\n\
             First failure:\n  {e}\n  {detail}"
        );
    }
}
