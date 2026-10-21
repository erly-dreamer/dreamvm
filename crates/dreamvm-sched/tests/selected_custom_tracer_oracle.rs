//! Real Rustler initialization and process-free custom tracer delivery.
//!
//! The committed fixture also runs against stock BEAM in the Rustler oracle.
//! The send branch proves optional callback precedence. The meta branch uses
//! mandatory callbacks and verifies retained State and actual Env.send effects.

use std::path::{Path, PathBuf};
use std::process::Command;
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
        Some(mode)
            if mode == meta_remove()
                && (tag == trace_status() || tag == call() || tag == send()) =>
        {
            remove()
        }
        Some(mode) if (tag == call() || tag == exception_from()) && mode == meta_emit() => trace(),
        _ => discard(),
    }
}

#[rustler::nif]
fn enabled_send(tag: Atom, state: rustler::Term<'_>, _tracee: rustler::Term<'_>) -> Atom {
    let marker: Option<(LocalPid, (Atom, rustler::Term<'_>, rustler::Term<'_>))> =
        state.decode().ok();
    if let Some((_, (mode, _, _))) = marker {
        if mode == meta_remove() && (tag == trace_status() || tag == send()) {
            return remove();
        }
    }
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
    for name in ["otp/erlang", "otp/erts_internal", "otp/lists"] {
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

struct TempDir(PathBuf);
impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn unique_tmpdir(tag: &str) -> TempDir {
    let mut p = std::env::temp_dir();
    p.push(format!(
        "dreamvm-custom-tracer-{tag}-{}-{:?}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    TempDir(p)
}

fn compile(erlc: &Path, dir: &Path, name: &str, src: &str) {
    let erl = dir.join(format!("{name}.erl"));
    std::fs::write(&erl, src).expect("write .erl");
    let status = Command::new(erlc)
        .arg("-o")
        .arg(dir)
        .arg(&erl)
        .status()
        .expect("spawn erlc");
    assert!(status.success(), "erlc failed for {name}");
}

#[test]
fn custom_tracer_trace_status_remove_under_sibling_migration_clears_tracer_and_flags_together_on_both_engines()
 {
    std::thread::Builder::new()
        .name("custom-tracer-remove-oracle".into())
        .stack_size(dreamvm_sched::BEAM_INTERP_STACK_SIZE)
        .spawn(|| {
            let otp = match dreamvm_test_toolchain::OtpInstallation::discover() {
                Ok(otp) => otp,
                Err(error) if error.is_absent() => {
                    eprintln!("skipping pinned OTP differential: {error}");
                    return;
                }
                Err(error) => panic!("pinned OTP discovery failed: {error}"),
            };
            otp.require_canonical_beam()
                .expect("oracle must be C BEAM");
            let erlc = otp.executable("erlc").expect("pinned erlc");
            let erl = otp.executable("erl").expect("pinned erl");

            let tmp = unique_tmpdir("status-remove");
            std::fs::create_dir_all(&tmp.0).expect("create temp dir");

            let src = "-module(custom_tracer_status_remove_oracle).\n\
-export([run/0, run_with_nif/0]).\n\
run() ->\n\
    Parent = self(),\n\
    Tracer = spawn(fun() -> receive die -> ok end end),\n\
    Worker = spawn_link(fun Loop() ->\n\
        receive\n\
            {send, Dest, Msg} ->\n\
                Dest ! Msg,\n\
                Loop();\n\
            stop -> ok\n\
        end\n\
    end),\n\
    1 = erlang:trace(Worker, true, [send, {tracer, Tracer}]),\n\
    {tracer, Tracer} = erlang:trace_info(Worker, tracer),\n\
    {flags, FlagsBefore} = erlang:trace_info(Worker, flags),\n\
    true = lists:member(send, FlagsBefore),\n\
    Tracer ! die,\n\
    timer:sleep(50),\n\
    Worker ! {send, Parent, ping},\n\
    receive ping -> ok after 1000 -> error(ping_timeout) end,\n\
    {tracer, []} = erlang:trace_info(Worker, tracer),\n\
    {flags, []} = erlang:trace_info(Worker, flags),\n\
    Worker ! stop,\n\
    ok.\n\
run_with_nif() ->\n\
    Parent = self(),\n\
    State = {Parent, {meta_remove, make_ref(), []}},\n\
    Worker = spawn_link(fun Loop() ->\n\
        receive\n\
            migrate ->\n\
                erlang:process_flag(scheduler, 2),\n\
                WaitSched2 = fun W() ->\n\
                    case erlang:system_info(scheduler_id) of\n\
                        2 -> Parent ! migrated;\n\
                        _ -> erlang:yield(), W()\n\
                    end\n\
                end,\n\
                WaitSched2(),\n\
                Loop();\n\
            {send, Dest, Msg} ->\n\
                Dest ! Msg,\n\
                Loop();\n\
            stop -> ok\n\
        end\n\
    end),\n\
    1 = erlang:trace(Worker, true, [send, {tracer, 'Elixir.PortedNif.Native', State}]),\n\
    {tracer, {'Elixir.PortedNif.Native', State}} = erlang:trace_info(Worker, tracer),\n\
    {flags, FlagsBefore} = erlang:trace_info(Worker, flags),\n\
    true = lists:member(send, FlagsBefore),\n\
    Worker ! migrate,\n\
    receive migrated -> ok after 1000 -> error(migrate_timeout) end,\n\
    Worker ! {send, Parent, ping},\n\
    receive ping -> ok after 1000 -> error(ping_timeout) end,\n\
    {tracer, []} = erlang:trace_info(Worker, tracer),\n\
    {flags, []} = erlang:trace_info(Worker, flags),\n\
    {ok, Worker}.\n";

            compile(&erlc, &tmp.0, "custom_tracer_status_remove_oracle", src);

            // 1. C BEAM engine verification
            let output = Command::new(&erl)
                .args(["-noshell", "-pa"])
                .arg(&tmp.0)
                .args([
                    "-eval",
                    "ok = custom_tracer_status_remove_oracle:run(), io:format(\"c_beam_ok\"), halt().",
                ])
                .output()
                .expect("spawn pinned OTP oracle");
            assert!(
                output.status.success(),
                "C BEAM oracle failed: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            assert_eq!(String::from_utf8_lossy(&output.stdout), "c_beam_ok");

            // 2. DREAM engine verification under N>1 sibling migration
            let _ = dreamvm_bif_erlang::selected_stateless_bif_link_anchor();
            let _ = dreamvm_bif_lists::selected_stateless_bif_link_anchor();
            let _ = dreamvm_bif_maps::selected_stateless_bif_link_anchor();
            let mut bifs = BifTable::new();
            bifs.extend_process_bif_resolver();
            let mut primary = Scheduler::new(AtomTable::default(), bifs).expect("scheduler");
            for name in ["otp/erlang", "otp/erts_internal", "otp/lists"] {
                activate(&mut primary, name);
            }
            let native = activate(&mut primary, "Elixir.PortedNif.Native");
            assert!(
                matches!(run(&mut primary, Arc::clone(&native), "load"), Term::Atom(ref atom) if atom.as_str() == "ok")
            );

            let beam_bytes = std::fs::read(tmp.0.join("custom_tracer_status_remove_oracle.beam")).expect("read beam");
            let repr = dreamvm_loader::parse_beam(&beam_bytes).expect("parse beam");
            let module = dreamvm_ir::lower(&repr, primary.arc_environment().bifs.bif_table.as_ref()).expect("lower beam");
            let test_mod = primary.activate_portable_module(Arc::new(module)).expect("activate module");

            let mut schedulers = dreamvm_sched::SchedulerSet::build(primary, 2).into_schedulers();
            let mut sched0 = schedulers.remove(0);
            let mut sched1 = schedulers.remove(0);

            let function = sched0
                .atom_table()
                .intern("run_with_nif")
                .expect("intern real entry");
            let entry = sched0.spawn_activated_module(
                test_mod,
                EntryPoint {
                    function,
                    args: Vec::new(),
                },
                SpawnOpts::default(),
            );
            let mut worker_pid = None;
            for _ in 0..100_000 {
                let out0 = sched0.run_one();
                let out1 = sched1.run_one();
                for out in [out0, out1] {
                    if let RunResult::Exception(
                        pid,
                        dreamvm_interp::InterpError::OwnedUncaughtException(exception),
                    ) = out
                    {
                        let (class, flags, reason, stack) = exception.into_parts();
                        panic!(
                            "process {pid:?} raised {class:?} {flags:?}: {:?}, stack {:?}",
                            dreamvm_etf::owned_to_etf(reason),
                            dreamvm_etf::owned_to_etf(stack)
                        );
                    }
                    if let RunResult::Exception(pid, err) = out {
                        panic!("process {pid:?} raised exception: {err:?}");
                    }
                    if let RunResult::Exited(ref pid, SchedulerExitReason::Normal, ref val) = out
                        && *pid == entry
                    {
                        let term = dreamvm_etf::owned_to_etf(val.clone()).unwrap();
                        if let Term::Tuple(ref elems) = term
                            && elems.len() == 2
                            && matches!(elems[0], Term::Atom(ref a) if a.as_str() == "ok")
                            && let Term::Pid(ref p) = elems[1]
                        {
                            worker_pid = sched0
                                .test_with_resident_ops(|residents| residents.vm_live_pids())
                                .into_iter()
                                .find(|live| live.to_erly() == *p);
                            break;
                        }
                    }
                    if let RunResult::Exited(ref pid, ref reason, _) = out
                        && *pid == entry
                    {
                        panic!("entry exited abnormally: {reason:?}");
                    }
                }
                if worker_pid.is_some() {
                    break;
                }
            }
            let worker = worker_pid.expect("entry must exit normally returning {ok, Worker}");
            let flags0 = sched0.test_with_resident(&worker, |p| p.flags.trace_flags);
            let flags1 = sched1.test_with_resident(&worker, |p| p.flags.trace_flags);
            let trace_flags = flags0.or(flags1).expect("worker resident exists");
            assert_eq!(trace_flags, 0, "resident trace_flags must be 0 after custom tracer status remove");
        })
        .expect("spawn test thread")
        .join()
        .unwrap_or_else(|panic| std::panic::resume_unwind(panic));
}
