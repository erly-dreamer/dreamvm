#![cfg(feature = "beam")]

//! Ordinary bytecode callbacks do not satisfy OTP's tracer NIF requirement.
//! `erl_trace.c::erts_term_to_tracer` rejects a missing `lookup_tracer_nif`.

use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_process::SpawnOpts;
use dreamvm_sched::{RunResult, Scheduler};
use erly_etf::Term;
use erly_symbols::Atom;

#[test]
fn bytecode_tracer_is_rejected_without_callbacks_like_pinned_otp() {
    std::thread::Builder::new()
        .name("bytecode-tracer-rejection".into())
        .stack_size(dreamvm_sched::BEAM_INTERP_STACK_SIZE)
        .spawn(|| {
            let _ = dreamvm_bif_erlang::selected_stateless_bif_link_anchor();
            let _ = dreamvm_bif_lists::selected_stateless_bif_link_anchor();
            let mut bifs = BifTable::new();
            bifs.extend_process_bif_resolver();
            let mut scheduler = Scheduler::new(AtomTable::default(), bifs).expect("qualified test VM clock");
            for name in ["otp/erlang", "otp/lists", "otp/erl_tracer"] {
                let parsed = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(name))
                    .expect("parse OTP wrapper");
                let module = dreamvm_ir::lower(&parsed, scheduler.arc_environment().bifs.bif_table.as_ref())
                    .expect("lower OTP wrapper");
                scheduler.activate_portable_module(Arc::new(module)).expect("activate OTP wrapper");
            }
            let parsed = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes("trace_events"))
                .expect("parse tracer rejection fixture");
            let module = dreamvm_ir::lower(&parsed, scheduler.arc_environment().bifs.bif_table.as_ref())
                .expect("lower tracer rejection fixture");
            let module = scheduler.activate_portable_module(Arc::new(module)).expect("activate caller");
            let function = scheduler.atom_table().intern("reject_bytecode_tracer").expect("entry atom");
            let entry = scheduler.prepare_selected_direct_entry(function, &[]).expect("prepare caller");
            let caller = scheduler.spawn_activated_module(module, entry, SpawnOpts::default());
            let mut actual = None;
            for _ in 0..200_000 {
                match scheduler.run_one() {
                    RunResult::Exited(pid, _, value) if pid == caller => {
                        actual = Some(dreamvm_etf::owned_to_etf(value).expect("project rejection"));
                        break;
                    }
                    RunResult::Exception(pid, error) if pid == caller => panic!("caller raised {error:?}"),
                    _ => {}
                }
            }
            let expected = Term::Tuple(vec![Term::Atom(Atom::known("badarg")), Term::Atom(Atom::known("no_callback"))]);
            assert_eq!(actual.expect("caller completes within original slot budget"), expected);

            let otp = dreamvm_test_toolchain::OtpInstallation::discover().expect("pinned OTP oracle");
            let fixture = dreamvm_test_fixtures::fixture_path("trace_events").with_extension("");
            let eval = format!("{{module,trace_events}}=code:load_abs({:?}), {{badarg,no_callback}}=trace_events:reject_bytecode_tracer(), halt().", fixture.to_str().expect("fixture path"));
            let mut child = Command::new(otp.executable("erl").expect("pinned erl"))
                .env("ERL_FLAGS", "+S 1:1 +SDcpu 1 +SDio 1")
                .args(["-noshell", "-eval", &eval])
                .stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::inherit())
                .spawn().expect("start pinned tracer oracle");
            let deadline = Instant::now() + Duration::from_secs(10);
            loop {
                if let Some(status) = child.try_wait().expect("poll oracle") {
                    assert!(status.success(), "pinned tracer rejection oracle failed: {status}");
                    break;
                }
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    panic!("pinned tracer oracle exceeded ten seconds");
                }
                std::thread::sleep(Duration::from_millis(10));
            }
        })
        .expect("start production-stack fixture")
        .join().unwrap_or_else(|incident| std::panic::resume_unwind(incident));
}
