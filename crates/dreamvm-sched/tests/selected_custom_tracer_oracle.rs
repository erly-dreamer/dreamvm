//! Real Rustler initialization and process-free custom tracer delivery.
//!
//! The committed fixture also runs against stock BEAM in the Rustler oracle.
//! The send branch proves optional callback precedence. The meta branch uses
//! mandatory callbacks and verifies retained State and actual Env.send effects.

use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_process::SpawnOpts;
use dreamvm_sched::{EntryPoint, RunResult, Scheduler, SchedulerExitReason};
use erly_etf::Term;
use rustler::{Atom, LocalPid};

rustler::atoms! {
    /// Callback message label used by the committed tracer workload.
    custom_trace,
    /// Mandatory meta callback message label.
    custom_meta,
    /// OTP call event tag.
    call,
    /// OTP exceptional terminal event tag.
    exception_from,
    /// OTP tracer association status probe.
    trace_status,
    /// OTP verdict removing a tracer association.
    remove,
    /// State marker enabling mandatory call delivery.
    meta_emit,
    /// State marker removing a meta association.
    meta_remove,
    /// OTP send event tag.
    send,
    /// OTP verdict enabling event delivery.
    trace,
    /// OTP verdict suppressing event delivery.
    discard,
    /// Successful callback result.
    ok,
}

#[rustler::nif]
fn enabled(tag: Atom, state: rustler::Term<'_>, _tracee: rustler::Term<'_>) -> Atom {
    let marker: Option<(LocalPid, (Atom, rustler::Term<'_>, rustler::Term<'_>))> =
        state.decode().ok();
    match marker.map(|(_, (mode, _, _))| mode) {
        Some(mode) if tag == trace_status() && mode == meta_remove() => remove(),
        Some(mode) if (tag == call() || tag == exception_from()) && mode == meta_emit() => trace(),
        _ => discard(),
    }
}

#[rustler::nif]
fn enabled_send(tag: Atom, _state: rustler::Term<'_>, _tracee: rustler::Term<'_>) -> Atom {
    if tag == send() { trace() } else { discard() }
}

#[rustler::nif(name = "trace")]
fn generic_trace<'a>(
    env: rustler::Env<'a>,
    tag: Atom,
    state: rustler::Term<'a>,
    tracee: rustler::Term<'a>,
    message: rustler::Term<'a>,
    options: rustler::Term<'a>,
) -> rustler::NifResult<Atom> {
    let (observer, _marker): (LocalPid, rustler::Term<'a>) = state.decode()?;
    env.send(
        &observer,
        (custom_meta(), tag, state, tracee, message, options),
    )
    .map_err(|_| rustler::Error::BadArg)?;
    Ok(ok())
}

#[rustler::nif]
fn trace_send<'a>(
    env: rustler::Env<'a>,
    tag: Atom,
    state: rustler::Term<'a>,
    tracee: rustler::Term<'a>,
    message: rustler::Term<'a>,
    options: rustler::Term<'a>,
) -> rustler::NifResult<Atom> {
    let (observer, _marker): (LocalPid, rustler::Term<'a>) = state.decode()?;
    env.send(
        &observer,
        (custom_trace(), tag, state, tracee, message, options),
    )
    .map_err(|_| rustler::Error::BadArg)?;
    Ok(ok())
}

rustler::init!("Elixir.PortedNif.Native");

fn activate(
    scheduler: &mut Scheduler,
    name: &str,
) -> Arc<dreamvm_code_server::ActivatedExecutionModule> {
    let repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(name))
        .expect("parse committed custom tracer dependency");
    let module = dreamvm_ir::lower(&repr, scheduler.arc_environment().bifs.bif_table.as_ref())
        .expect("lower committed custom tracer dependency");
    scheduler
        .activate_portable_module(Arc::new(module))
        .expect("activate exact custom tracer module owner")
}

fn run(
    scheduler: &mut Scheduler,
    module: Arc<dreamvm_code_server::ActivatedExecutionModule>,
    function: &str,
) -> Term {
    let function = scheduler
        .atom_table()
        .intern(function)
        .expect("intern real entry");
    let entry = scheduler.spawn_activated_module(
        module,
        EntryPoint {
            function,
            args: Vec::new(),
        },
        SpawnOpts::default(),
    );
    let mut last = None;
    for step in 0..1_000_000 {
        let outcome = scheduler.run_one();
        if step == 999_999 {
            last = Some(format!("{outcome:?}"));
        }
        match outcome {
            RunResult::Exited(pid, SchedulerExitReason::Normal, value) if pid == entry => {
                return dreamvm_etf::owned_to_etf(value).expect("project real tracer result");
            }
            RunResult::Exception(
                pid,
                dreamvm_interp::InterpError::OwnedUncaughtException(exception),
            ) => {
                let (class, flags, reason, stack) = exception.into_parts();
                panic!(
                    "custom tracer process {pid:?} raised {class:?} {flags:?}: {:?}, stack {:?}",
                    dreamvm_etf::owned_to_etf(reason),
                    dreamvm_etf::owned_to_etf(stack)
                );
            }
            RunResult::Exception(pid, error) => {
                panic!("custom tracer process {pid:?} failed: {error:?}")
            }
            RunResult::Exited(pid, reason, _) if pid == entry => {
                panic!("custom tracer entry exited: {reason:?}")
            }
            RunResult::NodeTerminated(reason) => panic!(
                "custom tracer node terminated: {:?}",
                dreamvm_etf::owned_to_etf(reason)
            ),
            RunResult::HaltRequested(status) => panic!("custom tracer requested halt {status}"),
            RunResult::Drained => std::thread::yield_now(),
            _ => {}
        }
    }
    let state = scheduler.test_with_resident(&entry, |process| {
        (
            process.status.clone(),
            process.pending_signal_len(),
            process.has_pending_selected_system_tasks(),
            process.has_pending_owner_exit_reason(),
            process.pending_trap.is_some(),
        )
    });
    let next_timer = scheduler.time_until_next_timer();
    let yielding_bif = scheduler.test_has_resident_yielding_bif(&entry);
    let completed_return = scheduler.test_has_completed_return(&entry);
    panic!(
        "real custom tracer entry did not finish within its slot budget: last={last:?} caller_state={state:?} next_timer={next_timer:?} yielding_bif={yielding_bif} completed_return={completed_return}"
    );
}

#[test]
fn selected_custom_tracer_retains_state_and_uses_optional_send_callback() {
    // Execute the real public trace wrapper on the interpreter stack budget.
    std::thread::Builder::new()
        .name("selected-custom-tracer".into())
        .stack_size(dreamvm_sched::BEAM_INTERP_STACK_SIZE)
        .spawn(run_custom_tracer)
        .expect("spawn interpreter test thread")
        .join()
        .unwrap_or_else(|panic| std::panic::resume_unwind(panic));
}

fn run_custom_tracer() {
    let _ = dreamvm_bif_erlang::selected_stateless_bif_link_anchor();
    let _ = dreamvm_bif_lists::selected_stateless_bif_link_anchor();
    let _ = dreamvm_bif_maps::selected_stateless_bif_link_anchor();
    let mut bifs = BifTable::new();
    bifs.extend_process_bif_resolver();
    let mut scheduler =
        Scheduler::new(AtomTable::default(), bifs).expect("qualified test VM clock");
    for name in ["otp/erlang", "otp/erts_internal", "otp/lists", "otp/trace"] {
        activate(&mut scheduler, name);
    }
    let native = activate(&mut scheduler, "Elixir.PortedNif.Native");
    assert!(
        matches!(run(&mut scheduler, Arc::clone(&native), "load"), Term::Atom(ref atom) if atom.as_str() == "ok")
    );
    assert!(
        scheduler
            .code_server()
            .module_nif_resources(&native)
            .is_some(),
        "successful initialization retains this exact module's loaded resource generation"
    );
    let driver = activate(&mut scheduler, "selected_custom_tracer");
    assert!(
        matches!(run(&mut scheduler, driver, "run"), Term::Atom(ref atom) if atom.as_str() == "custom_tracer_ok")
    );
}
