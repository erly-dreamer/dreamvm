//! Real-BEAM differential for process-qualified `erlang:node/1`.

use std::process::Command;
use std::sync::Arc;

#[cfg(feature = "term-heap-kernel-migration")]
use std::any::Any;
#[cfg(feature = "term-heap-kernel-migration")]
use std::convert::Infallible;

#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_atom_table::AtomTable;
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_bif_erlang::BifTable;
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_bif_traits::{
    BifArgs, BifCostModel, BifRegistration, ExceptionSpec, NativeCall, NativeOutcome,
};
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_bif_traits::BifVisibility;
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_ir::{DreamModule, Instruction, lower};
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_process::SpawnOpts;
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_sched::{EntryPoint, RunResult, Scheduler, SchedulerExitReason};
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_term::Term;
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_term::{BifResolver, PreparedTermBuildPlan};
use dreamvm_term::{ErasedResource, ResourceRef};
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_test_harness::Harness;
use erly_etf::Term as EtfTerm;
use erly_symbols::{Atom, Pid as ErlPid, Port as ErlPort, Ref as ErlRef};

const FIXTURE: &str = "named_boot_probe";
#[cfg(feature = "term-heap-kernel-migration")]
const DRIVE_BUDGET: usize = 100_000;

fn atom(name: &str) -> Atom {
    Atom::from_utf8(name.as_bytes()).expect("fixture atom")
}

fn etf_atom(name: &str) -> EtfTerm {
    EtfTerm::Atom(atom(name))
}

fn etf_tuple(fields: impl IntoIterator<Item = EtfTerm>) -> EtfTerm {
    EtfTerm::Tuple(fields.into_iter().collect())
}

fn etf_list(fields: impl IntoIterator<Item = EtfTerm>) -> EtfTerm {
    EtfTerm::List {
        elements: fields.into_iter().collect(),
        tail: Box::new(EtfTerm::Nil),
    }
}

fn invalid_argument() -> EtfTerm {
    etf_tuple([
        etf_atom("not_identity"),
        etf_tuple([etf_atom("nested"), EtfTerm::SmallInteger(42)]),
    ])
}

fn expected_ok(node: &str) -> EtfTerm {
    etf_tuple([etf_atom("ok"), etf_atom(node)])
}

fn expected_badarg() -> EtfTerm {
    let argument = invalid_argument();
    etf_tuple([
        etf_atom("error"),
        etf_atom("badarg"),
        etf_tuple([
            etf_atom("erlang"),
            etf_atom("node"),
            argument,
            etf_atom("erl_erts_errors"),
        ]),
    ])
}

fn external_identities(peer: Atom) -> [EtfTerm; 3] {
    [
        EtfTerm::Pid(ErlPid::new(peer.clone(), 17, 3, 3)),
        EtfTerm::Port(ErlPort::new(peer.clone(), 19, 3)),
        EtfTerm::Reference(ErlRef::new(peer, 3, &[23, 29, 31]).expect("valid external reference")),
    ]
}

fn erlang_binary(bytes: &[u8]) -> String {
    let bytes = bytes
        .iter()
        .map(u8::to_string)
        .collect::<Vec<_>>()
        .join(",");
    format!("<<{bytes}>>")
}

fn run_pinned_otp(local_node: Option<&str>, peer_node: &str) -> EtfTerm {
    let otp = dreamvm_test_toolchain::OtpInstallation::discover()
        .expect("pinned OTP must be installed for the node/1 differential");
    let erl = otp.executable("erl").expect("pinned erl must exist");
    let fixture = dreamvm_test_fixtures::fixture_path(FIXTURE).with_extension("");
    let peer = atom(peer_node);
    let [pid, port, reference] = external_identities(peer);
    let pid = erlang_binary(&erly_etf::encode_with_prefix(&pid));
    let port = erlang_binary(&erly_etf::encode_with_prefix(&port));
    let reference = erlang_binary(&erly_etf::encode_with_prefix(&reference));
    let eval = format!(
        "{{module,{FIXTURE}}}=code:load_abs(\"{}\"), \
         Port=open_port({{spawn_executable,\"/bin/cat\"}},[]), \
         Ref=make_ref(), Resource=zlib:open(), \
         ExternalPid=binary_to_term({pid}), \
         ExternalPort=binary_to_term({port}), \
         ExternalRef=binary_to_term({reference}), \
         LocalNode=node(), Invalid={{not_identity,{{nested,42}}}}, \
         Result={{LocalNode,[{FIXTURE}:node_one_result(self()), \
                             {FIXTURE}:node_one_result(Port), \
                             {FIXTURE}:node_one_result(Ref), \
                             {FIXTURE}:node_one_result(Resource), \
                             {FIXTURE}:node_one_result(ExternalPid), \
                             {FIXTURE}:node_one_result(ExternalPort), \
                             {FIXTURE}:node_one_result(ExternalRef), \
                             {FIXTURE}:node_one_result(Invalid), \
                             {FIXTURE}:node_one_guard(self(),LocalNode), \
                             {FIXTURE}:node_one_guard(Invalid,LocalNode)]}}, \
         ok=zlib:close(Resource), true=port_close(Port), \
         ok=file:write_file(\"/dev/stdout\",term_to_binary(Result)), halt().",
        fixture.display(),
    );
    let mut command = Command::new(erl);
    if let Some(local_node) = local_node {
        command.args(["-name", local_node, "-setcookie", "dreamvm_node_one"]);
    }
    let output = command
        .args(["-noshell", "-eval"])
        .arg(eval)
        .output()
        .expect("run pinned OTP node/1 oracle");
    assert!(
        output.status.success(),
        "pinned OTP node/1 oracle failed: {}",
        String::from_utf8_lossy(&output.stderr),
    );
    erly_etf::decode_with_prefix(&output.stdout).expect("pinned OTP emits one node/1 ETF term")
}

fn expected_pinned(local_node: &str, peer_node: &str) -> EtfTerm {
    etf_tuple([
        etf_atom(local_node),
        etf_list([
            expected_ok(local_node),
            expected_ok(local_node),
            expected_ok(local_node),
            expected_ok(local_node),
            expected_ok(peer_node),
            expected_ok(peer_node),
            expected_ok(peer_node),
            expected_badarg(),
            etf_atom(local_node),
            etf_atom("invalid"),
        ]),
    ])
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
#[derive(Debug)]
struct FixtureResource;

#[cfg(not(feature = "term-heap-kernel-migration"))]
impl ErasedResource for FixtureResource {
    fn is_closed(&self) -> bool {
        false
    }

    fn force_close(&self) {}

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn run_default(harness: &mut Harness, function: &str, args: &[Term]) -> EtfTerm {
    let result = harness
        .run_scheduled(FIXTURE, function, args)
        .result
        .unwrap_or_else(|error| panic!("{function} raised: {error:?}"));
    dreamvm_etf::dream_to_etf(&result).expect("default node/1 result is ETF-portable")
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
#[test]
fn default_node_one_matches_pinned_otp_including_resource() {
    let peer_node = format!("node_one_peer_{}@127.0.0.1", std::process::id());
    assert_eq!(
        run_pinned_otp(None, &peer_node),
        expected_pinned("nonode@nohost", &peer_node),
    );

    let mut harness = Harness::new();
    harness
        .load_fixture(FIXTURE)
        .expect("named_boot_probe fixture must load");
    let identity = dreamvm_term::VmIdentityDomain::new();
    let local = [
        Term::pid(identity.mint_pid(101, 7).expect("local pid")),
        Term::port(identity.mint_port(103).expect("local port")),
        Term::reference(identity.mint_ref([107, 0, 0]).expect("local reference")),
        Term::resource(ResourceRef::from_erased(
            Arc::new(FixtureResource),
            "selected_node_one_oracle::FixtureResource",
        )),
    ];
    for value in local {
        assert_eq!(
            run_default(&mut harness, "node_one_result", &[value]),
            expected_ok("nonode@nohost"),
        );
    }
    let peer = atom(&peer_node);
    for value in [
        Term::pid(dreamvm_term::Pid::external(ErlPid::new(
            peer.clone(),
            17,
            3,
            3,
        ))),
        Term::port(dreamvm_term::Port::external(ErlPort::new(
            peer.clone(),
            19,
            3,
        ))),
        Term::reference(dreamvm_term::Ref::external(
            ErlRef::new(peer, 3, &[23, 29, 31]).expect("external reference"),
        )),
    ] {
        assert_eq!(
            run_default(&mut harness, "node_one_result", &[value]),
            expected_ok(&peer_node),
        );
    }
    let invalid = Term::tuple2(
        Term::atom(atom("not_identity")),
        Term::tuple2(Term::atom(atom("nested")), Term::int(42)),
    );
    assert_eq!(
        run_default(
            &mut harness,
            "node_one_result",
            std::slice::from_ref(&invalid),
        ),
        expected_badarg(),
    );
    assert_eq!(
        run_default(
            &mut harness,
            "node_one_guard",
            &[
                Term::pid(identity.mint_pid(109, 7).expect("guard pid")),
                Term::atom(atom("nonode@nohost")),
            ],
        ),
        etf_atom("nonode@nohost"),
    );
    assert_eq!(
        run_default(
            &mut harness,
            "node_one_guard",
            &[invalid, Term::atom(atom("nonode@nohost"))],
        ),
        etf_atom("invalid"),
    );
}

#[cfg(feature = "term-heap-kernel-migration")]
fn fixture_bif_table() -> BifTable {
    fn unexpected_fixture_bif<'call>(
        call: &mut NativeCall<'call>,
        _args: BifArgs<'call>,
    ) -> NativeOutcome<'call> {
        call.raise(ExceptionSpec::Badarg)
            .expect("the fixture-only selected terminal installs")
    }

    let mut table = BifTable::new();
    table.extend_process_bif_resolver();
    let node = table
        .resolve_bif(&atom("erlang"), &atom("node"), 1)
        .expect("Bif1 lowering retains one process-qualified node/1 bridge");
    assert!(
        table.process_bif_index(node).is_some(),
        "the node/1 Bif1 bridge must resolve to the selected process provider",
    );
    assert!(
        table
            .resolve_process_bif_index(&atom("erlang"), &atom("node"), 1)
            .is_some(),
        "the selected process resolver owns erlang:node/1",
    );
    let missing = dreamvm_bif_erlang::CANONICAL_BIFS
        .iter()
        .copied()
        .filter(|&(module, function, arity)| {
            table.lookup(module, function, arity).is_none()
                && table
                    .resolve_process_bif_index(&atom(module), &atom(function), arity)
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

#[cfg(feature = "term-heap-kernel-migration")]
fn function_body<'module>(
    module: &'module DreamModule,
    name: &str,
    arity: u32,
) -> &'module [Instruction] {
    let start = module
        .resolve_function(&atom(name), arity)
        .unwrap_or_else(|| panic!("fixture must define {name}/{arity}"));
    let end = module.instructions[start..]
        .iter()
        .position(|instruction| matches!(instruction, Instruction::FuncInfo { .. }))
        .map_or(module.instructions.len(), |offset| start + offset);
    &module.instructions[start..end]
}

#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Debug)]
struct FixtureResource;

#[cfg(feature = "term-heap-kernel-migration")]
impl ErasedResource for FixtureResource {
    fn is_closed(&self) -> bool {
        false
    }

    fn force_close(&self) {}

    fn as_any(&self) -> &dyn Any {
        self
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
struct Scenario {
    scheduler: Scheduler,
    owner: Arc<dreamvm_code_server::ActivatedExecutionModule>,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl Scenario {
    fn new() -> Self {
        let repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(FIXTURE))
            .expect("parse named_boot_probe.beam");
        let table = fixture_bif_table();
        let node = table
            .resolve_bif(&atom("erlang"), &atom("node"), 1)
            .expect("selected node/1 Bif1 bridge");
        let module: DreamModule = lower(&repr, &table).expect("lower node/1 fixture");
        for (function, arity) in [("node_one_result", 1), ("node_one_guard", 2)] {
            assert_eq!(
                function_body(&module, function, arity)
                    .iter()
                    .filter(|instruction| {
                        matches!(instruction, Instruction::Bif1 { bif, .. } if *bif == node)
                    })
                    .count(),
                1,
                "{function}/{arity} must execute one real process-qualified node/1 Bif1",
            );
        }
        let mut scheduler = Scheduler::new(AtomTable::default(), table);
        let owner = scheduler
            .activate_portable_module(Arc::new(module))
            .expect("activate exact selected node/1 owner");
        Self { scheduler, owner }
    }

    fn run_etf(&mut self, function: &str, args: &[EtfTerm]) -> EtfTerm {
        let function = self
            .scheduler
            .atom_table()
            .intern(function)
            .expect("intern node/1 fixture function");
        let entry = self
            .scheduler
            .prepare_selected_direct_entry(function, args)
            .expect("prepare selected node/1 arguments");
        self.run_entry(entry)
    }

    fn run_resource(&mut self) -> EtfTerm {
        let resource = ResourceRef::from_erased(
            Arc::new(FixtureResource),
            "selected_node_one_oracle::FixtureResource",
        );
        let plan = PreparedTermBuildPlan::build(0, move |builder, roots| {
            assert!(roots.is_empty());
            let resource = builder.resource(resource)?;
            builder.select_result(resource)
        })
        .expect("resource argument build plan");
        let (resource, retirement_incident) = self
            .scheduler
            .test_with_resident_ops(|residents| {
                residents.with_term_domain_lease(|lease| {
                    dreamvm_gc::ProcessHeap::build_off_vm_owned_plan(
                        lease,
                        plan,
                        |_| -> Result<dreamvm_term::AtomIndex, Infallible> { unreachable!() },
                    )
                })
            })
            .expect("build one owned resource argument in the scheduler term domain");
        assert!(!retirement_incident);
        let function = self
            .scheduler
            .atom_table()
            .intern("node_one_result")
            .expect("intern node/1 resource fixture function");
        self.run_entry(EntryPoint {
            function,
            args: vec![resource],
        })
    }

    fn run_entry(&mut self, entry: EntryPoint) -> EtfTerm {
        let pid = self.scheduler.spawn_activated_module(
            Arc::clone(&self.owner),
            entry,
            SpawnOpts::default(),
        );
        for _ in 0..DRIVE_BUDGET {
            match self.scheduler.run_one() {
                RunResult::Exited(exited, SchedulerExitReason::Normal, value) if exited == pid => {
                    assert!(
                        !self.scheduler.test_contains_resident(&pid),
                        "the node/1 caller and its argument roots retire after completion",
                    );
                    return dreamvm_etf::owned_to_etf(value)
                        .expect("selected node/1 result is ETF-portable");
                }
                RunResult::Exited(exited, reason, _) if exited == pid => {
                    panic!("selected node/1 fixture exited abnormally: {reason:?}")
                }
                RunResult::Exception(exited, error) if exited == pid => {
                    panic!("selected node/1 fixture raised outside its catcher: {error:?}")
                }
                RunResult::NodeTerminated(_) | RunResult::HaltRequested(_) => {
                    panic!("node terminated while driving selected node/1 fixture")
                }
                RunResult::ResidentActionWait(_)
                | RunResult::ProfileDeliveryWait
                | RunResult::Drained => {
                    self.scheduler.park_for_io_public(10);
                }
                _ => {}
            }
        }
        panic!("selected node/1 fixture exceeded its scheduler budget")
    }

    fn activate(&mut self, node: &str) {
        let token = self
            .scheduler
            .vm_identity_domain()
            .begin_distribution_incarnation()
            .expect("reserve node/1 distribution incarnation");
        let mut reservation = dreamvm_term::NodeIdentityReservation::exact(
            erly_symbols::NodeName::parse(node).expect("valid selected node name"),
            3,
        )
        .expect("reserve selected node identity");
        self.scheduler
            .vm_identity_domain()
            .activate_distribution(&token, &mut reservation)
            .expect("activate selected node identity");
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
#[test]
fn selected_node_one_matches_pinned_otp_for_identity_resource_badarg_and_guard() {
    let local_node = format!("selected_node_one_{}@127.0.0.1", std::process::id());
    let peer_node = format!("node_one_peer_{}@127.0.0.1", std::process::id());
    assert_eq!(
        run_pinned_otp(None, &peer_node),
        expected_pinned("nonode@nohost", &peer_node),
    );
    assert_eq!(
        run_pinned_otp(Some(&local_node), &peer_node),
        expected_pinned(&local_node, &peer_node),
    );

    let mut scenario = Scenario::new();
    let local_pid = scenario
        .scheduler
        .vm_identity_domain()
        .mint_pid(70_001, 7)
        .expect("local node/1 pid");
    let local_port = scenario
        .scheduler
        .vm_identity_domain()
        .mint_port(70_003)
        .expect("local node/1 port");
    let local_ref = scenario
        .scheduler
        .vm_identity_domain()
        .mint_ref([70_007, 0, 0])
        .expect("local node/1 reference");
    let local_terms = || {
        [
            EtfTerm::Pid(local_pid.to_erly()),
            EtfTerm::Port(local_port.to_erly()),
            EtfTerm::Reference(local_ref.to_erly()),
        ]
    };
    for value in local_terms() {
        assert_eq!(
            scenario.run_etf("node_one_result", &[value]),
            expected_ok("nonode@nohost"),
        );
    }
    assert_eq!(scenario.run_resource(), expected_ok("nonode@nohost"));

    let peer = atom(&peer_node);
    for value in external_identities(peer.clone()) {
        assert_eq!(
            scenario.run_etf("node_one_result", &[value]),
            expected_ok(&peer_node),
        );
    }
    assert_eq!(
        scenario.run_etf("node_one_result", &[invalid_argument()]),
        expected_badarg(),
    );
    assert_eq!(
        scenario.run_etf(
            "node_one_guard",
            &[EtfTerm::Pid(local_pid.to_erly()), etf_atom("nonode@nohost")],
        ),
        etf_atom("nonode@nohost"),
    );
    assert_eq!(
        scenario.run_etf(
            "node_one_guard",
            &[invalid_argument(), etf_atom("nonode@nohost")],
        ),
        etf_atom("invalid"),
    );

    scenario.activate(&local_node);
    for value in local_terms() {
        assert_eq!(
            scenario.run_etf("node_one_result", &[value]),
            expected_ok(&local_node),
        );
    }
    assert_eq!(scenario.run_resource(), expected_ok(&local_node));
    for value in external_identities(peer) {
        assert_eq!(
            scenario.run_etf("node_one_result", &[value]),
            expected_ok(&peer_node),
            "external identity nodes stay fixed across local activation",
        );
    }
    assert_eq!(
        scenario.run_etf(
            "node_one_guard",
            &[EtfTerm::Pid(local_pid.to_erly()), etf_atom(&local_node)],
        ),
        etf_atom(&local_node),
    );
}
