#![cfg(feature = "beam")]

//! Real-BEAM oracle for selected direct-port build-retirement settlement.

#![cfg(feature = "test-observability")]

use std::process::Command;
use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_bif_traits::BifVisibility;
use dreamvm_bif_traits::{
    BifArgs, BifCostModel, BifRegistration, ExceptionSpec, NativeCall, NifCallTermDocument,
};
use dreamvm_ir::{DreamModule, Instruction, lower};
use dreamvm_process::SpawnOpts;
use dreamvm_sched::{EntryPoint, ProcessKernel, RunResult, Scheduler, SchedulerExitReason};
use dreamvm_term::{BifResolver, OwnedTerm, OwnedTermVisitEvent, OwnedTermVisitor};
use erly_symbols::Atom;

const FIXTURE: &str = "selected_port_build_retirement";
const DRIVE_BUDGET: usize = 10_000;

struct PortDataSender;

impl dreamvm_rust_process::RustProcess for PortDataSender {
    fn handle_message_owned(&mut self, _message: OwnedTerm) {}
}

fn fixture_bif_table() -> BifTable {
    fn unexpected_fixture_bif<'call>(
        call: &mut NativeCall<'call>,
        _args: BifArgs<'call>,
    ) -> dreamvm_bif_traits::NativeOutcome<'call> {
        call.raise(ExceptionSpec::Badarg)
            .expect("the fixture-only selected terminal installs")
    }

    let mut table = BifTable::new();
    table.extend_process_bif_resolver();
    let missing = dreamvm_bif_erlang::CANONICAL_BIFS
        .iter()
        .copied()
        .filter(|&(module, function, arity)| {
            module != "ets"
                && !matches!((module, function, arity), ("erlang", "ports", 0))
                && table.lookup(module, function, arity).is_none()
                && table
                    .resolve_process_bif_index(&Atom::known(module), &Atom::known(function), arity)
                    .is_none()
        })
        .map(|(module, function, arity)| BifRegistration {
            module,
            function,
            arity,
            cost_model: BifCostModel::Constant(1),
            func: unexpected_fixture_bif,
            cost_metadata: dreamvm_bif_traits::BifCostMetadata::legacy(),
            capability: None,
            visibility: BifVisibility::Public,
            native_impl: env!("CARGO_PKG_NAME"),
            origin: module_path!(),
        })
        .collect::<Vec<_>>();
    table.extend_entries(missing);
    table
}

fn function_body<'module>(module: &'module DreamModule, name: &str) -> &'module [Instruction] {
    let name = Atom::from_utf8(name.as_bytes()).expect("fixture function name is an atom");
    let start = module
        .resolve_function(&name, 0)
        .unwrap_or_else(|| panic!("fixture must define {name}/0"));
    let end = module.instructions[start..]
        .iter()
        .position(|instruction| matches!(instruction, Instruction::FuncInfo { .. }))
        .map_or(module.instructions.len(), |offset| start + offset);
    &module.instructions[start..end]
}

#[derive(Default)]
struct AtomVisitor(Option<String>);

impl OwnedTermVisitor for AtomVisitor {
    type Error = &'static str;

    fn visit(&mut self, event: OwnedTermVisitEvent) -> Result<(), Self::Error> {
        match event {
            OwnedTermVisitEvent::Atom(atom) if self.0.is_none() => {
                self.0 = Some(atom.as_str().to_owned());
                Ok(())
            }
            _ => Err("unexpected selected port-retirement result family"),
        }
    }
}

fn decode_atom(value: OwnedTerm) -> String {
    let mut visitor = AtomVisitor::default();
    assert!(
        value.visit_consuming(&mut visitor).is_ok(),
        "selected port-retirement result is one atom"
    );
    visitor.0.expect("selected port-retirement result atom")
}

struct Scenario {
    scheduler: Scheduler,
    owner: Arc<dreamvm_code_server::ActivatedExecutionModule>,
}

impl Scenario {
    fn new() -> Self {
        let repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(FIXTURE))
            .expect("parse selected port-retirement fixture");
        let table = fixture_bif_table();
        let module: DreamModule =
            lower(&repr, &table).expect("lower selected port-retirement fixture");
        let ports_calls = function_body(&module, "observed_ports")
            .iter()
            .filter_map(|instruction| match instruction {
                Instruction::CallExt { arity: 0, dest }
                    if module
                        .atom(dest.module)
                        .is_some_and(|atom| atom.as_str() == "erlang")
                        && module
                            .atom(dest.function)
                            .is_some_and(|atom| atom.as_str() == "ports") =>
                {
                    Some(dest)
                }
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(
            ports_calls.len(),
            1,
            "observed_ports/0 executes one non-tail erlang:ports/0 CallExt",
        );
        assert!(
            ports_calls[0].bif_ref().is_none() && ports_calls[0].process_bif_index().is_none(),
            "ports/0 is owned only by the direct-port interceptor"
        );
        let observed_ports_ip = module
            .resolve_function(&Atom::known("observed_ports"), 0)
            .expect("fixture must define observed_ports/0");
        let probe_body = function_body(&module, "probe");
        let receive = probe_body
            .iter()
            .position(|instruction| matches!(instruction, Instruction::LoopRec { .. }))
            .expect("probe/0 waits at one receive loop");
        let remove = probe_body
            .iter()
            .position(|instruction| matches!(instruction, Instruction::RemoveMessage))
            .expect("probe/0 removes the exact continue message");
        let local_call = probe_body
            .iter()
            .position(|instruction| {
                matches!(
                    instruction,
                    Instruction::Call { arity: 0, label }
                        if module.label_offsets.get(label).copied() == Some(observed_ports_ip)
                )
            })
            .expect("probe/0 calls observed_ports/0 after removing continue");
        assert!(
            receive < remove && remove < local_call,
            "probe/0 receive removal is the exact boundary before observed_ports/0",
        );

        let mut scheduler =
            Scheduler::new(AtomTable::default(), table).expect("qualified test VM clock");
        for name in ["ets", "maps"] {
            let bytes = dreamvm_test_fixtures::otp_fixture_bytes(name)
                .unwrap_or_else(|| panic!("the pinned OTP {name} fixture is present"));
            let repr = dreamvm_loader::parse_beam(bytes).expect("parse OTP support module");
            let support = lower(&repr, &fixture_bif_table()).expect("lower OTP support module");
            scheduler
                .activate_portable_module(Arc::new(support))
                .expect("activate the actual OTP support module");
        }
        let owner = scheduler
            .activate_portable_module(Arc::new(module))
            .expect("activate selected port-retirement fixture");
        Self { scheduler, owner }
    }

    fn spawn_probe(&mut self) -> dreamvm_term::Pid {
        self.spawn_named_probe("probe")
    }

    fn spawn_named_probe(&mut self, name: &str) -> dreamvm_term::Pid {
        let function = self
            .scheduler
            .atom_table()
            .intern(name)
            .expect("intern selected port-retirement probe");
        self.scheduler.spawn_activated_module(
            Arc::clone(&self.owner),
            EntryPoint {
                function,
                args: Vec::new(),
            },
            SpawnOpts::default(),
        )
    }

    fn drive_to_probe_wait(&mut self, entry: &dreamvm_term::Pid) {
        for _ in 0..DRIVE_BUDGET {
            match self.scheduler.run_one() {
                RunResult::Waiting(pid) if &pid == entry => return,
                RunResult::Exited(pid, reason, _) if &pid == entry => {
                    panic!("selected port-retirement probe exited before waiting: {reason:?}")
                }
                RunResult::Exception(pid, error) if &pid == entry => {
                    panic!("selected port-retirement probe raised before waiting: {error:?}")
                }
                RunResult::NodeTerminated(_) | RunResult::HaltRequested(_) => {
                    panic!("node terminated before selected port-retirement probe waited")
                }
                _ => {}
            }
        }
        panic!("selected port-retirement probe did not reach its receive boundary")
    }

    fn drive_to_exit(&mut self, entry: &dreamvm_term::Pid) -> String {
        decode_atom(self.drive_to_return(entry))
    }

    fn drive_to_return(&mut self, entry: &dreamvm_term::Pid) -> OwnedTerm {
        let mut last_result = String::new();
        for _ in 0..DRIVE_BUDGET {
            let result = self.scheduler.run_one();
            last_result = format!("{result:?}");
            match result {
                RunResult::Exited(pid, SchedulerExitReason::Normal, value) if &pid == entry => {
                    return value;
                }
                RunResult::Exited(pid, reason, _) if &pid == entry => {
                    panic!("selected port-retirement probe exited abnormally: {reason:?}")
                }
                RunResult::Exception(pid, error) if &pid == entry => {
                    if let dreamvm_sched::SchedulerRunError::OwnedUncaughtException(exception) =
                        error
                    {
                        let (class, _, reason, stacktrace) = exception.into_parts();
                        panic!(
                            "selected port-retirement probe raised {class:?}: reason={:?}, stacktrace={:?}",
                            dreamvm_etf::owned_to_etf(reason),
                            dreamvm_etf::owned_to_etf(stacktrace)
                        );
                    }
                    panic!("selected port-retirement probe raised: {error:?}")
                }
                RunResult::NodeTerminated(_) | RunResult::HaltRequested(_) => {
                    panic!("node terminated while driving selected port-retirement probe")
                }
                _ => {}
            }
        }
        panic!("selected port-retirement probe did not finish; last result: {last_result}")
    }
}

fn run_probe(refuse_arm: bool, expected: &str) {
    let runtime = tokio::runtime::Runtime::new().expect("create selected port test runtime");
    let _runtime_guard = runtime.enter();
    let mut scenario = Scenario::new();
    let port_owner = scenario.scheduler.test_admit_resident(SpawnOpts::default());
    let port = scenario
        .scheduler
        .port_table_mut()
        .register_ram_file(true, port_owner)
        .expect("register one live local RAM-file port");
    let entry = scenario.spawn_probe();
    scenario.drive_to_probe_wait(&entry);

    assert_eq!(
        Scheduler::test_take_selected_resident_build_retirement_reports(),
        0,
    );
    assert!(ProcessKernel::test_selected_nif_callback_send(
        &mut scenario.scheduler,
        &entry,
        Arc::new(NifCallTermDocument::Atom(Atom::known("continue"))),
    ));
    scenario
        .scheduler
        .test_arm_process_region_term_build_retirement_incident();
    if refuse_arm {
        scenario.scheduler.test_arm_direct_port_call_refusal();
    }
    assert_eq!(
        Scheduler::test_take_selected_resident_build_retirement_reports(),
        0,
        "the committed build incident is not reported before ports/0 settles",
    );

    assert_eq!(scenario.drive_to_exit(&entry), expected);
    assert_eq!(
        Scheduler::test_take_selected_resident_build_retirement_reports(),
        1,
        "the direct-port build incident is reported after the defined outcome",
    );
    assert_eq!(
        Scheduler::test_take_selected_resident_build_retirement_reports(),
        0,
        "the direct-port build incident is reported exactly once",
    );
    assert_eq!(
        scenario.scheduler.port_table_mut().is_ram_file(&port),
        Ok(true),
        "ports/0 settlement leaves the observed live port unchanged",
    );
    scenario
        .scheduler
        .port_table_mut()
        .remove_port(&port)
        .expect("remove the exact RAM-file port")
        .retire_port_data()
        .expect("the removed RAM-file port has no hostile data owner");
    drop(scenario);
}

#[test]
fn direct_port_reports_injected_term_build_retirement_after_success_and_arm_failure() {
    run_probe(false, "port_success");
    run_probe(true, "caught_system_limit");
}

#[test]
fn direct_port_data_retains_dynamic_nested_maps_and_live_ets_reference() {
    let runtime = tokio::runtime::Runtime::new().expect("create selected port-data runtime");
    let _runtime_guard = runtime.enter();
    let mut scenario = Scenario::new();
    let port_owner = scenario
        .scheduler
        .admit_root_rust_host(
            PortDataSender,
            dreamvm_sched::RootRustHostConfig::new(SpawnOpts::default(), "port-data-sender"),
        )
        .expect("admit the actual host attachment producing the port-data message");
    let port = scenario
        .scheduler
        .port_table_mut()
        .register_ram_file(true, port_owner.clone())
        .expect("register the live RAM-file port for data publication");
    let entry = scenario.spawn_named_probe("probe_data");
    scenario.drive_to_probe_wait(&entry);
    let message = erly_etf::Term::Tuple(vec![
        erly_etf::Term::Atom(Atom::known("continue")),
        erly_etf::Term::Port(port.to_erly()),
    ]);
    let source = dreamvm_node_substrate::SelectedHostSendSource::from_etf(
        &message,
        scenario.scheduler.vm_identity_domain(),
    )
    .expect("the exact local port identity enters the selected message source");
    scenario
        .scheduler
        .host_op_sender()
        .send_selected_host_source(
            port_owner,
            dreamvm_node_substrate::SendDest::LocalPid(entry.clone()),
            source,
        )
        .unwrap_or_else(|_| panic!("the waiting port-data probe accepts its source"));
    let actual = scenario.drive_to_exit(&entry);
    assert_eq!(actual, "port_data_success");
    assert_eq!(
        scenario.scheduler.port_table_mut().is_ram_file(&port),
        Ok(false),
        "exit/2 consumes the live port after its dynamic map data is recovered"
    );

    let otp = dreamvm_test_toolchain::OtpInstallation::discover()
        .expect("the pinned OTP port-data oracle is installed");
    let fixture = dreamvm_test_fixtures::fixture_path(FIXTURE).with_extension("");
    let eval = format!(
        "{{module,{FIXTURE}}}=code:load_abs(\"{}\"), \
         process_flag(trap_exit,true), Port=open_port({{spawn,\"ram_file_drv\"}},[binary]), \
         self() ! {{continue,Port}}, Result={FIXTURE}:probe_data(), \
         io:format(\"~0p~n\",[Result]), halt().",
        fixture.display(),
    );
    let output = Command::new(otp.root().join("bin/erl"))
        .env("ERL_FLAGS", "+S 1:1 +SDcpu 1 +SDio 1")
        .args(["-noshell", "-eval"])
        .arg(eval)
        .output()
        .expect("run the pinned OTP direct port-data oracle");
    assert!(
        output.status.success(),
        "OTP port-data oracle fails: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(String::from_utf8(output.stdout).unwrap().trim(), actual);
}

#[test]
fn completed_return_retains_dynamic_nested_map_and_reference() {
    let runtime = tokio::runtime::Runtime::new().expect("create completed-return runtime");
    let _runtime_guard = runtime.enter();
    let mut scenario = Scenario::new();
    let entry = scenario.spawn_named_probe("probe_return");
    let returned = scenario.drive_to_return(&entry);
    let actual = dreamvm_etf::owned_to_etf(returned)
        .expect("the complete dynamic return projects through public scheduler egress");
    let erly_etf::Term::Map(pairs) = &actual else {
        panic!("completed return must retain its HAMT map");
    };
    assert_eq!(pairs.len(), 33);
    for key in 1..=32 {
        assert!(pairs.contains(&(
            erly_etf::Term::SmallInteger(key),
            erly_etf::Term::Atom(Atom::known("v")),
        )));
    }
    let nested = pairs
        .iter()
        .find(|(key, _)| key == &erly_etf::Term::Atom(Atom::known("nested")))
        .map(|(_, value)| value)
        .expect("the runtime replacement retains nested");
    let erly_etf::Term::Map(nested) = nested else {
        panic!("the runtime replacement remains a nested map");
    };
    assert_eq!(nested.len(), 2);
    assert!(nested.iter().any(
        |(key, value)| key == &erly_etf::Term::Atom(Atom::known("tid"))
            && matches!(value, erly_etf::Term::Reference(_))
    ));
    assert!(nested.contains(&(
        erly_etf::Term::Atom(Atom::known("value")),
        erly_etf::Term::Tuple(vec![
            erly_etf::Term::Atom(Atom::known("deep")),
            erly_etf::Term::List {
                elements: vec![
                    erly_etf::Term::SmallInteger(1),
                    erly_etf::Term::SmallInteger(2)
                ],
                tail: Box::new(erly_etf::Term::Nil),
            },
        ]),
    )));
}
