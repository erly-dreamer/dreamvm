//! Fixed-work requests through the real DREAM `user` I/O server.

#[cfg(all(target_os = "linux", not(loom)))]
fn main() {
    use std::sync::Arc;
    use std::thread;

    use dreamvm_atom_table::AtomTable;
    use dreamvm_bif_erlang::BifTable;
    use dreamvm_code_server::{BootInstruction, BootScript, KernelProcessEntry};
    use dreamvm_process::SpawnOpts;
    use dreamvm_sched::{BootExecutor, RunResult, Scheduler, SchedulerExitReason};
    use dreamvm_test_toolchain::OtpInstallation;
    use erly_etf::Term;
    use erly_symbols::Atom;

    const _: () = assert!(cfg!(feature = "user-io-latin1-consumer-bench"));
    const _: () = assert!(!cfg!(feature = "test-observability"));
    const CODEPOINTS: usize = 65_536;
    const DRIVE_BUDGET: usize = 100_000;

    fn list(values: impl IntoIterator<Item = Term>) -> Term {
        Term::List {
            elements: values.into_iter().collect(),
            tail: Box::new(Term::Nil),
        }
    }

    fn integer(value: i32) -> Term {
        u8::try_from(value).map_or_else(|_| Term::Integer(value), |value| Term::SmallInteger(value))
    }

    fn repeated_codepoint(codepoint: i32, count: usize) -> Term {
        list((0..count).map(|_| integer(codepoint)))
    }

    fn workload(case: &str) -> (&'static str, &'static str, Term, usize) {
        match case {
            "ascii" => (
                "run",
                "direct",
                repeated_codepoint(i32::from(b'a'), CODEPOINTS),
                CODEPOINTS,
            ),
            "latin1" => (
                "run",
                "direct",
                repeated_codepoint(233, CODEPOINTS),
                CODEPOINTS,
            ),
            "truncate" => (
                "run",
                "direct",
                list((0..CODEPOINTS / 2).flat_map(|_| [integer(256), integer(511)])),
                CODEPOINTS,
            ),
            "escaped" => (
                "run",
                "direct",
                repeated_codepoint(0x20ac, CODEPOINTS),
                CODEPOINTS,
            ),
            "utf8-binary" => (
                "run",
                "direct",
                Term::Binary((0..CODEPOINTS).flat_map(|_| [0xc7, 0xbf]).collect()),
                CODEPOINTS,
            ),
            "empty" => ("run", "direct", Term::Nil, 0),
            "small-ascii" => ("run", "direct", repeated_codepoint(i32::from(b'a'), 16), 16),
            "small-nested" => (
                "run",
                "direct",
                list([
                    list([integer(233), integer(256)]),
                    list([integer(511), integer(0x20ac)]),
                ]),
                4,
            ),
            "formatted" => (
                "run",
                "formatted",
                repeated_codepoint(233, CODEPOINTS),
                CODEPOINTS,
            ),
            "invalid-utf8" => ("invalid_utf8", "", Term::Binary(vec![0xff]), 0),
            "unicode-control" => ("unicode_control", "", repeated_codepoint(0x20ac, 1), 1),
            _ => panic!(
                "DREAM_F202_CASE must be ascii, latin1, truncate, escaped, utf8-binary, empty, small-ascii, small-nested, formatted, invalid-utf8, or unicode-control"
            ),
        }
    }

    fn activate_bytes(
        scheduler: &mut Scheduler,
        name: &str,
        bytes: &[u8],
    ) -> Arc<dreamvm_code_server::ActivatedExecutionModule> {
        let repr = dreamvm_loader::parse_beam(bytes)
            .unwrap_or_else(|error| panic!("parse {name}.beam: {error:?}"));
        let module = dreamvm_ir::lower(&repr, scheduler.arc_environment().bifs.bif_table.as_ref())
            .unwrap_or_else(|error| panic!("lower {name}.beam: {error:?}"));
        scheduler
            .activate_portable_module(Arc::new(module))
            .unwrap_or_else(|error| panic!("activate {name}.beam: {error:?}"))
    }

    fn activate_fixture(
        scheduler: &mut Scheduler,
        name: &str,
    ) -> Arc<dreamvm_code_server::ActivatedExecutionModule> {
        activate_bytes(scheduler, name, dreamvm_test_fixtures::fixture_bytes(name))
    }

    fn activate_pinned_otp_module(
        scheduler: &mut Scheduler,
        name: &str,
    ) -> Arc<dreamvm_code_server::ActivatedExecutionModule> {
        let otp = OtpInstallation::discover().expect("discover pinned OTP installation");
        let beam = otp
            .ebin_dirs()
            .expect("enumerate pinned OTP code directories")
            .into_iter()
            .map(|directory| directory.join(format!("{name}.beam")))
            .find(|path| path.is_file())
            .unwrap_or_else(|| panic!("pinned OTP module {name}.beam is installed"));
        let bytes = std::fs::read(&beam)
            .unwrap_or_else(|error| panic!("read pinned OTP module {}: {error}", beam.display()));
        activate_bytes(scheduler, name, &bytes)
    }

    fn run(case: String) {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .expect("create the host-sink Tokio runtime");
        let _runtime_context = runtime.enter();

        let (function_name, mode, chars, codepoints) = workload(&case);
        let _lists_bif_link_anchor = dreamvm_bif_lists::selected_stateless_bif_link_anchor();
        let mut scheduler =
            Scheduler::new(AtomTable::default(), BifTable::new()).expect("construct scheduler");

        for fixture in [
            "otp/lists",
            "otp/io_lib",
            "otp/proplists",
            "otp/string",
            "otp/unicode",
            "otp/unicode_util",
        ] {
            activate_fixture(&mut scheduler, fixture);
        }
        if case == "formatted" {
            activate_pinned_otp_module(&mut scheduler, "io_lib_format");
        }

        let boot = BootScript {
            name: "user_io_latin1_consumer".into(),
            version: "1.0".into(),
            instructions: vec![BootInstruction::KernelProcess(KernelProcessEntry {
                name: Atom::known("user"),
                module: Atom::known("dreamvm_user_io"),
                function: Atom::known("start_link"),
                args: vec![],
            })],
        };
        BootExecutor::new(&mut scheduler)
            .run(&boot)
            .expect("start the actual embedded user I/O server");

        let module = activate_fixture(&mut scheduler, "user_io_latin1_probe");
        let function = scheduler
            .atom_table()
            .intern(function_name)
            .expect("intern probe entry point");
        let args = if function_name == "run" {
            vec![
                Term::Atom(Atom::from_utf8(mode.as_bytes()).expect("probe mode atom")),
                Term::SmallInteger(1),
                chars,
            ]
        } else if function_name == "unicode_control" {
            vec![Term::SmallInteger(1), chars]
        } else {
            vec![chars]
        };
        let entry = scheduler
            .prepare_selected_direct_entry(function, &args)
            .expect("prepare probe call");
        let pid = scheduler.spawn_activated_module(module, entry, SpawnOpts::default());

        let mut drained_results = 0;
        let mut last_result = "not run";
        for _ in 0..DRIVE_BUDGET {
            let result = scheduler.run_one();
            last_result = match &result {
                RunResult::Drained => "Drained",
                RunResult::ProcessCapacityWait(_) => "ProcessCapacityWait",
                RunResult::ResidentActionWait(_) => "ResidentActionWait",
                RunResult::ProfileDeliveryWait => "ProfileDeliveryWait",
                RunResult::TraceLifecycleWait => "TraceLifecycleWait",
                RunResult::Yielded(_) => "Yielded",
                RunResult::Exited(_, _, _) => "Exited",
                RunResult::Exception(_, _) => "Exception",
                RunResult::Waiting(_) => "Waiting",
                RunResult::NodeTerminated(_) => "NodeTerminated",
                RunResult::HaltRequested(_) => "HaltRequested",
            };
            match result {
                RunResult::Drained => {
                    drained_results += 1;
                    scheduler.park_for_io_public(1);
                }
                RunResult::Exited(pid_out, SchedulerExitReason::Normal, result)
                    if pid_out == pid =>
                {
                    assert_eq!(
                        dreamvm_etf::owned_to_etf(result).expect("probe result converts to ETF"),
                        Term::Atom(Atom::known("ok")),
                        "fixture requires every io_request reply to match the expected behavior"
                    );
                    eprintln!(
                        "case={case} codepoints={codepoints} mode={mode} write_requests=1 setopts_requests={} drained_results={drained_results} last_result={last_result} result=ok",
                        usize::from(function_name == "unicode_control"),
                    );
                    return;
                }
                RunResult::Exited(pid_out, reason, _) if pid_out == pid => {
                    panic!("requester exited abnormally: {reason:?}")
                }
                RunResult::Exception(
                    pid_out,
                    dreamvm_sched::InterpError::OwnedUncaughtException(exception),
                ) if pid_out == pid => {
                    let (class, flags, reason, stacktrace) = exception.into_parts();
                    let snapshot = scheduler.render_process_snapshot();
                    panic!(
                        "requester raised: class={class:?} flags={flags:?} reason={:?} stacktrace={:?}; drained_results={drained_results} last_result={last_result} runnable={}\n{snapshot}",
                        dreamvm_etf::owned_to_etf(reason),
                        dreamvm_etf::owned_to_etf(stacktrace),
                        scheduler.has_runnable_work(),
                    )
                }
                RunResult::Exception(pid_out, exception) if pid_out == pid => {
                    panic!(
                        "requester interpreter fault: {exception:?}; drained_results={drained_results} last_result={last_result} runnable={}",
                        scheduler.has_runnable_work(),
                    )
                }
                RunResult::Exited(pid_out, reason, result) => {
                    let snapshot = scheduler.render_process_snapshot();
                    panic!(
                        "unexpected background process exit: pid={pid_out:?} reason={reason:?} result={:?}; drained_results={drained_results} last_result={last_result}\n{snapshot}",
                        dreamvm_etf::owned_to_etf(result),
                    )
                }
                RunResult::Exception(
                    pid_out,
                    dreamvm_sched::InterpError::OwnedUncaughtException(exception),
                ) => {
                    let (class, flags, reason, stacktrace) = exception.into_parts();
                    let snapshot = scheduler.render_process_snapshot();
                    panic!(
                        "unexpected background process exception: pid={pid_out:?} class={class:?} flags={flags:?} reason={:?} stacktrace={:?}; drained_results={drained_results} last_result={last_result}\n{snapshot}",
                        dreamvm_etf::owned_to_etf(reason),
                        dreamvm_etf::owned_to_etf(stacktrace),
                    )
                }
                RunResult::Exception(pid_out, exception) => {
                    let snapshot = scheduler.render_process_snapshot();
                    panic!(
                        "unexpected background process interpreter fault: pid={pid_out:?} error={exception:?}; drained_results={drained_results} last_result={last_result}\n{snapshot}"
                    )
                }
                RunResult::NodeTerminated(_) | RunResult::HaltRequested(_) => {
                    panic!("scheduler terminated during user I/O consumer")
                }
                _ => {}
            }
        }
        panic!(
            "user I/O requester exceeded {DRIVE_BUDGET} scheduler steps; drained_results={drained_results} last_result={last_result} runnable={}",
            scheduler.has_runnable_work()
        );
    }

    let case = std::env::var("DREAM_F202_CASE").expect("DREAM_F202_CASE is required");
    thread::Builder::new()
        .name("user-io-latin1-consumer".into())
        .stack_size(dreamvm_sched::BEAM_INTERP_STACK_SIZE)
        .spawn(move || run(case))
        .expect("spawn production-sized scheduler driver")
        .join()
        .unwrap_or_else(|incident| std::panic::resume_unwind(incident));
}

#[cfg(not(all(target_os = "linux", not(loom))))]
fn main() {
    panic!("user I/O consumer requires Linux without loom");
}
