#![cfg(feature = "beam")]

//! Real-BEAM oracle for selected `whereis/1` and `function_exported/3`.

use std::process::Command;
use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_bif_traits::BifVisibility;
use dreamvm_bif_traits::{BifArgs, BifCostModel, BifRegistration, ExceptionSpec, NativeCall};
use dreamvm_ir::{DreamModule, Instruction, lower};
use dreamvm_process::{ExitReason, SpawnOpts};
use dreamvm_sched::{EntryPoint, RunResult, Scheduler, SchedulerExitReason};
use dreamvm_term::{BifResolver, OwnedTerm, OwnedTermVisitEvent, OwnedTermVisitor, Pid, Port};
use erly_symbols::Atom;

const FIXTURE: &str = "selected_name_export_observation";
const DRIVE_BUDGET: usize = 1_000;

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
            let module = Atom::from_utf8(module.as_bytes()).expect("canonical module atom");
            let function = Atom::from_utf8(function.as_bytes()).expect("canonical function atom");
            table.resolve_bif(&module, &function, arity).is_none()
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

fn function_body<'module>(
    module: &'module DreamModule,
    name: &str,
    arity: u32,
) -> &'module [Instruction] {
    let name = Atom::from_utf8(name.as_bytes()).expect("fixture function name is a valid atom");
    let start = module
        .resolve_function(&name, arity)
        .unwrap_or_else(|| panic!("fixture must define {name}/{arity}"));
    let end = module.instructions[start..]
        .iter()
        .position(|instruction| matches!(instruction, Instruction::FuncInfo { .. }))
        .map_or(module.instructions.len(), |offset| start + offset);
    &module.instructions[start..end]
}

fn is_process_bif_call(
    module: &DreamModule,
    instruction: &Instruction,
    expected_module: &str,
    expected_function: &str,
    expected_arity: u32,
    process_bif_index: u32,
) -> bool {
    let dest = match instruction {
        Instruction::CallExt { arity, dest } | Instruction::CallExtOnly { arity, dest }
            if *arity == expected_arity =>
        {
            dest
        }
        _ => return false,
    };
    module
        .atom(dest.module)
        .is_some_and(|atom| atom.as_str() == expected_module)
        && module
            .atom(dest.function)
            .is_some_and(|atom| atom.as_str() == expected_function)
        && dest.arity == expected_arity
        && dest.bif_ref().is_none()
        && dest.process_bif_index() == Some(process_bif_index)
}

#[derive(Debug, PartialEq, Eq)]
enum Value {
    Atom(String),
    Pid(Pid),
    Port(Port),
}

#[derive(Default)]
struct ValueVisitor(Vec<Value>);

impl OwnedTermVisitor for ValueVisitor {
    type Error = &'static str;

    fn visit(&mut self, event: OwnedTermVisitEvent) -> Result<(), Self::Error> {
        self.0.push(match event {
            OwnedTermVisitEvent::Atom(value) => Value::Atom(value.as_str().to_owned()),
            OwnedTermVisitEvent::Pid(value) => Value::Pid(value),
            OwnedTermVisitEvent::Port(value) => Value::Port(value),
            _ => return Err("unexpected selected observation result family"),
        });
        Ok(())
    }
}

fn decode(value: OwnedTerm) -> Value {
    let mut visitor = ValueVisitor::default();
    assert!(
        value.visit_consuming(&mut visitor).is_ok(),
        "selected observation result has one scalar or identity value",
    );
    assert_eq!(visitor.0.len(), 1, "one observation publishes one value");
    visitor.0.pop().expect("one observed value")
}

struct Scenario {
    scheduler: Scheduler,
    observer: Arc<dreamvm_code_server::ActivatedExecutionModule>,
    retained_target: Arc<dreamvm_code_server::ActivatedExecutionModule>,
}

impl Scenario {
    fn new() -> Self {
        let table = fixture_bif_table();
        let whereis_index = table
            .resolve_process_bif_index(&Atom::known("erlang"), &Atom::known("whereis"), 1)
            .expect("selected resolver links erlang:whereis/1");
        let exported_index = table
            .resolve_process_bif_index(&Atom::known("erlang"), &Atom::known("function_exported"), 3)
            .expect("selected resolver links erlang:function_exported/3");

        let observer_repr =
            dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(FIXTURE))
                .expect("parse selected observation fixture");
        let observer_module: DreamModule =
            lower(&observer_repr, &table).expect("lower selected observation fixture");
        assert_eq!(
            function_body(&observer_module, "whereis_value", 1)
                .iter()
                .filter(|instruction| {
                    is_process_bif_call(
                        &observer_module,
                        instruction,
                        "erlang",
                        "whereis",
                        1,
                        whereis_index,
                    )
                })
                .count(),
            1,
            "whereis_value/1 retains one exact selected process-BIF call",
        );
        assert_eq!(
            function_body(&observer_module, "function_exported_value", 3)
                .iter()
                .filter(|instruction| {
                    is_process_bif_call(
                        &observer_module,
                        instruction,
                        "erlang",
                        "function_exported",
                        3,
                        exported_index,
                    )
                })
                .count(),
            1,
            "function_exported_value/3 retains one exact selected process-BIF call",
        );

        let target_repr =
            dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes("export_table_gate"))
                .expect("parse export-table fixture");
        let target_module: DreamModule =
            lower(&target_repr, &table).expect("lower export-table fixture");
        let mut scheduler =
            Scheduler::new(AtomTable::default(), table).expect("qualified test VM clock");
        let observer = scheduler
            .activate_portable_module(Arc::new(observer_module))
            .expect("activate selected observation owner");
        let retained_target = scheduler
            .activate_portable_module(Arc::new(target_module))
            .expect("activate export-table target");
        Self {
            scheduler,
            observer,
            retained_target,
        }
    }

    fn spawn(&mut self, function: &str, args: Vec<OwnedTerm>) -> Pid {
        let function = self
            .scheduler
            .atom_table()
            .intern(function)
            .expect("intern selected observation function");
        self.scheduler.spawn_activated_module(
            Arc::clone(&self.observer),
            EntryPoint { function, args },
            SpawnOpts::default(),
        )
    }

    fn drive(&mut self, entry: &Pid) -> Value {
        for _ in 0..DRIVE_BUDGET {
            let result = self.scheduler.run_one();
            match result {
                RunResult::Exited(pid, SchedulerExitReason::Normal, value) if &pid == entry => {
                    return decode(value);
                }
                RunResult::Exited(pid, reason, _) if &pid == entry => {
                    panic!("selected observation exited abnormally: {reason:?}")
                }
                RunResult::Exception(pid, error) if &pid == entry => {
                    panic!("selected observation raised outside its catcher: {error:?}")
                }
                // Synchronous BEAM behavior can require bounded postlease
                // source/build turns before the original observation returns.
                RunResult::Yielded(pid) if &pid == entry => {}
                RunResult::NodeTerminated(_) | RunResult::HaltRequested(_) => {
                    panic!("node terminated while driving selected observation")
                }
                RunResult::ProcessCapacityWait(_) => {
                    panic!("selected observation exhausted process capacity")
                }
                RunResult::ResidentActionWait(_)
                | RunResult::ProfileDeliveryWait
                | RunResult::TraceLifecycleWait
                | RunResult::Drained => {
                    self.scheduler.park_for_io_public(10);
                }
                _ => {}
            }
        }
        panic!("selected observation {entry:?} exceeded its drive budget")
    }

    fn run(&mut self, function: &str, args: Vec<OwnedTerm>) -> Value {
        let entry = self.spawn(function, args);
        self.drive(&entry)
    }

    fn exported(&mut self, module: &str, function: &str, arity: i64) -> Value {
        self.run(
            "function_exported_value",
            vec![
                OwnedTerm::portable_atom(Atom::known(module)),
                OwnedTerm::portable_atom(Atom::known(function)),
                OwnedTerm::portable_small(arity).expect("oracle arity fits selected small"),
            ],
        )
    }
}

fn atom(value: &str) -> Value {
    Value::Atom(value.to_owned())
}

fn run_pinned_otp() -> Option<String> {
    let otp = dreamvm_test_toolchain::OtpInstallation::discover().ok()?;
    let erl = otp.executable("erl").ok()?;
    let observer = dreamvm_test_fixtures::fixture_path(FIXTURE).with_extension("");
    let target = dreamvm_test_fixtures::fixture_path("export_table_gate").with_extension("");
    let eval = format!(
        "{{module,selected_name_export_observation}}=code:load_abs(\"{}\"), \
         {{module,export_table_gate}}=code:load_abs(\"{}\"), \
         true=register(selected_observation_pid,self()), \
         Port=open_port({{spawn,\"cat\"}},[]), \
         true=register(selected_observation_port,Port), \
         W={{selected_name_export_observation:whereis_value(selected_observation_pid)=:=self(), \
             selected_name_export_observation:whereis_value(selected_observation_port)=:=Port, \
             selected_name_export_observation:whereis_value(selected_observation_missing), \
             selected_name_export_observation:whereis_badarg()}}, \
         E=[selected_name_export_observation:function_exported_value(erlang,self,0), \
            selected_name_export_observation:function_exported_value(erlang,list_to_tuple,1), \
            selected_name_export_observation:function_exported_value(export_table_gate,public,1), \
            selected_name_export_observation:function_exported_value(export_table_gate,secret,1), \
            selected_name_export_observation:function_exported_value(selected_observation_missing,run,0), \
            selected_name_export_observation:function_exported_value(erlang,self,-1), \
            selected_name_export_observation:function_exported_value(erlang,self,-4294967296), \
            selected_name_export_observation:function_exported_value(erlang,self,4294967296), \
            selected_name_export_observation:function_exported_value(erlang,self,4294967297), \
            selected_name_export_observation:function_exported_nonsmall()], \
         io:format(\"~0p~n~0p~n\",[W,E]), \
         unregister(selected_observation_pid), unregister(selected_observation_port), \
         port_close(Port), halt().",
        observer.display(),
        target.display(),
    );
    let output = Command::new(erl)
        .args(["-noshell", "-eval"])
        .arg(eval)
        .output()
        .expect("run pinned OTP selected observation oracle");
    assert!(
        output.status.success(),
        "OTP selected observation oracle failed: {}",
        String::from_utf8_lossy(&output.stderr),
    );
    Some(String::from_utf8(output.stdout).expect("OTP output is UTF-8"))
}

#[test]
fn selected_whereis_and_function_exported_match_current_otp_authority() {
    let mut scenario = Scenario::new();

    let pid_name = scenario
        .scheduler
        .atom_table()
        .intern("selected_observation_pid")
        .expect("intern pid name");
    let pid_entry = scenario.spawn(
        "whereis_value",
        vec![OwnedTerm::portable_atom(pid_name.atom().clone())],
    );
    scenario
        .scheduler
        .register_name(pid_name, pid_entry.clone())
        .expect("register exact observer pid");
    assert_eq!(scenario.drive(&pid_entry), Value::Pid(pid_entry));

    let port_name = scenario
        .scheduler
        .atom_table()
        .intern("selected_observation_port")
        .expect("intern port name");
    let port_owner = scenario.scheduler.test_admit_resident(SpawnOpts::default());
    let port = scenario
        .scheduler
        .port_table_mut()
        .register_ram_file(true, port_owner.clone())
        .expect("register a live VM-local RAM-file port");
    assert_eq!(
        scenario.scheduler.port_table_mut().is_ram_file(&port),
        Ok(true),
        "the registered name must point at a live PortTable identity",
    );
    scenario
        .scheduler
        .test_with_resident_ops(|residents| {
            residents.register_port(port_name.clone(), port.clone())
        })
        .expect("register exact VM-local port");
    assert_eq!(
        scenario.run(
            "whereis_value",
            vec![OwnedTerm::portable_atom(port_name.atom().clone())],
        ),
        Value::Port(port.clone()),
    );
    assert!(
        scenario
            .scheduler
            .test_with_resident_ops(|residents| { residents.unregister_name(&port_name) })
    );
    scenario
        .scheduler
        .port_table_mut()
        .remove_port(&port)
        .expect("remove the exact live RAM-file port")
        .retire_port_data()
        .expect("the removed RAM-file port carries no panicking data");
    assert_eq!(
        scenario.scheduler.port_table_mut().is_ram_file(&port),
        Ok(false),
    );
    scenario
        .scheduler
        .terminate_process(&port_owner, ExitReason::Normal);
    assert_eq!(
        scenario.run(
            "whereis_value",
            vec![OwnedTerm::portable_atom(Atom::known(
                "selected_observation_missing",
            ))],
        ),
        atom("undefined"),
    );
    assert_eq!(scenario.run("whereis_badarg", Vec::new()), atom("badarg"));

    assert_eq!(scenario.exported("erlang", "self", 0), atom("true"));
    assert_eq!(
        scenario.exported("erlang", "list_to_tuple", 1),
        atom("true"),
    );
    assert_eq!(
        scenario.exported("export_table_gate", "public", 1),
        atom("true"),
    );
    assert_eq!(
        scenario.exported("export_table_gate", "secret", 1),
        atom("false"),
    );
    assert_eq!(
        scenario.exported("selected_observation_missing", "run", 0),
        atom("false"),
    );
    for (arity, expected) in [
        (-1, "false"),
        (-4_294_967_296, "true"),
        (4_294_967_296, "true"),
        (4_294_967_297, "false"),
    ] {
        assert_eq!(scenario.exported("erlang", "self", arity), atom(expected));
    }
    assert_eq!(
        scenario.run("function_exported_nonsmall", Vec::new()),
        atom("badarg"),
    );

    let target = Atom::known("export_table_gate");
    let permission = {
        let mut code = scenario.scheduler.code_server();
        let dreamvm_code_server::CodePermissionAdmission::Acquired(permission) =
            code.try_code_permission(dreamvm_code_server::CodePermissionPurpose::Mutation)
        else {
            panic!("fixture deletion must acquire mutation permission");
        };
        assert!(matches!(
            code.delete_current(&permission, &target),
            Ok(dreamvm_code_server::DeleteResult::Deleted),
        ));
        permission
    };
    permission
        .release()
        .expect("release fixture mutation permission outside the code guard");
    let target_index = scenario
        .scheduler
        .atom_table()
        .intern("export_table_gate")
        .expect("intern deleted target module");
    scenario.scheduler.unregister_module(&target_index);
    assert!(
        scenario
            .retained_target
            .module()
            .resolve_function(&Atom::known("public"), 1)
            .is_some(),
        "the retained old owner still contains its public function",
    );
    assert_eq!(
        scenario.exported("export_table_gate", "public", 1),
        atom("false"),
        "a retained old callable owner is not the current export authority",
    );
    assert!(
        !scenario.scheduler.test_contains_resident(&port_owner),
        "later observation slots must finish the terminated port owner"
    );

    let Some(otp) = run_pinned_otp() else {
        eprintln!("skipping OTP leg: pinned OTP 29.0.5 is unavailable");
        return;
    };
    assert_eq!(
        otp,
        "{true,true,undefined,badarg}\n[true,true,true,false,false,false,true,true,false,badarg]\n",
    );
}
