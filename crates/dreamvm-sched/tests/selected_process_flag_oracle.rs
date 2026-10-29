#![cfg(feature = "beam")]

//! Real-BEAM and pinned-OTP oracle for selected `erlang:process_flag/2`.

use std::process::Command;
use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_bif_traits::BifVisibility;
use dreamvm_bif_traits::{BifArgs, BifCostModel, BifRegistration, ExceptionSpec, NativeCall};
use dreamvm_ir::{
    DreamModule, FunctionIr, Instruction, Label, LabelOffsets, ModuleValue, Operand,
    PortableModuleAtomImage, Register, lower,
};
use dreamvm_process::SpawnOpts;
use dreamvm_sched::{RunResult, Scheduler, SchedulerExitReason};
use dreamvm_term::{
    BifResolver, OwnedTerm, OwnedTermVisitEvent, OwnedTermVisitor, Pid as DreamPid,
};
use erly_symbols::Atom;

const FIXTURE: &str = "process_flag_selected";
const DRIVE_BUDGET: usize = 10_000;
const EXPECTED_OTP: &str = concat!(
    "{false,true,normal,high,false,true,error_handler,process_flag_selected,233,233,",
    "610,65535,4464,46422,46422,75113,#{error_logger => true,include_shared_binaries => false,",
    "kill => true,size => 0},#{error_logger => false,include_shared_binaries => true,",
    "kill => false,size => 2000},on_heap,off_heap,false,true,0,1,2,3,0,1,2,0,1,0,2,3}\n",
    "[{badarg,badopt},{badarg,badopt},badarg,badarg,badarg,badarg,badarg,badarg,",
    "badarg,badarg,badarg,badarg,badarg,badarg,badarg,badarg,badarg,badarg,",
    "badarg,badarg,badarg,badarg,badarg,badarg,badarg,badarg,badarg,badarg,",
    "badarg,badarg,badarg,badarg,badarg,badarg,badarg,badarg,badarg,badarg]\n",
    "{badarg,false,true,badarg,normal,high,badarg,false,true,badarg,error_handler,",
    "process_flag_selected,badarg,233,610,badarg,65535,42,badarg,46422,75113,",
    "badarg,#{error_logger => true,include_shared_binaries => false,kill => true,",
    "size => 0},#{error_logger => true,include_shared_binaries => false,kill => true,",
    "size => 2000},badarg,on_heap,off_heap,badarg,false,true,badarg,0,1,badarg,0,2}\n",
    "false\n",
);

fn fixture_bif_table() -> BifTable {
    let _ = dreamvm_bif_lists::selected_stateless_bif_link_anchor();
    fn unexpected_fixture_bif<'call>(
        call: &mut NativeCall<'call>,
        _args: BifArgs<'call>,
    ) -> dreamvm_bif_traits::NativeOutcome<'call> {
        call.raise(ExceptionSpec::Badarg)
            .expect("the fixture-only selected terminal installs")
    }

    let mut table = BifTable::new();
    assert!(
        table.lookup("erlang", "process_flag", 2).is_none(),
        "selected process_flag/2 must not retain a stateless dispatch row",
    );
    table.extend_process_bif_resolver();
    let missing = dreamvm_bif_erlang::CANONICAL_BIFS
        .iter()
        .copied()
        .filter(|&(module, function, arity)| {
            table.lookup(module, function, arity).is_none()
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

#[cfg(feature = "test-observability")]
fn atom(name: &str) -> erly_etf::Term {
    erly_etf::Term::Atom(Atom::known(name))
}

#[cfg(feature = "test-observability")]
fn integer(value: i64) -> erly_etf::Term {
    match value {
        0..=255 => erly_etf::Term::SmallInteger(value as u8),
        value => erly_etf::Term::Integer(
            i32::try_from(value).expect("constructed process_flag integer fits ETF"),
        ),
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Value {
    Atom(String),
    Small(i64),
    Nil,
    Tuple(Vec<Self>),
    Cons(Box<Self>, Box<Self>),
    Map(Vec<(Self, Self)>),
}

impl Value {
    fn atom(name: &str) -> Self {
        Self::Atom(name.to_owned())
    }

    fn small(value: i64) -> Self {
        Self::Small(value)
    }

    fn tuple(fields: impl IntoIterator<Item = Self>) -> Self {
        Self::Tuple(fields.into_iter().collect())
    }

    fn list(fields: impl IntoIterator<Item = Self>) -> Self {
        fields
            .into_iter()
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .fold(Self::Nil, |tail, head| {
                Self::Cons(Box::new(head), Box::new(tail))
            })
    }

    fn map(fields: impl IntoIterator<Item = (&'static str, Self)>) -> Self {
        Self::atom_map(
            fields
                .into_iter()
                .map(|(key, value)| (Self::atom(key), value))
                .collect(),
        )
    }

    fn atom_map(mut fields: Vec<(Self, Self)>) -> Self {
        assert!(fields.iter().all(|(key, _)| matches!(key, Self::Atom(_))));
        fields.sort_unstable_by(|(left, _), (right, _)| {
            let (Self::Atom(left), Self::Atom(right)) = (left, right) else {
                unreachable!("validated policy atom keys");
            };
            left.cmp(right)
        });
        assert!(fields.windows(2).all(|rows| rows[0].0 != rows[1].0));
        Self::Map(fields)
    }
}

enum Token {
    Value(Value),
    BeginTuple(usize),
    BeginCons,
    BeginMap(usize),
    End,
}

#[derive(Default)]
struct TokenVisitor(Vec<Token>);

impl OwnedTermVisitor for TokenVisitor {
    type Error = &'static str;

    fn visit(&mut self, event: OwnedTermVisitEvent) -> Result<(), Self::Error> {
        self.0.push(match event {
            OwnedTermVisitEvent::Small(value) => Token::Value(Value::Small(value)),
            OwnedTermVisitEvent::Atom(value) => {
                Token::Value(Value::Atom(value.as_str().to_owned()))
            }
            OwnedTermVisitEvent::Nil => Token::Value(Value::Nil),
            OwnedTermVisitEvent::BeginTuple { arity } => Token::BeginTuple(arity),
            OwnedTermVisitEvent::BeginCons => Token::BeginCons,
            OwnedTermVisitEvent::BeginMap { pair_count } => Token::BeginMap(pair_count),
            OwnedTermVisitEvent::End => Token::End,
            _ => return Err("unexpected process_flag result family"),
        });
        Ok(())
    }
}

fn decode(value: OwnedTerm) -> Value {
    let mut visitor = TokenVisitor::default();
    value
        .visit_consuming(&mut visitor)
        .unwrap_or_else(|_| panic!("selected process_flag result is portable"));
    let mut tokens = visitor.0.into_iter();
    let value = decode_token(&mut tokens);
    assert!(
        tokens.next().is_none(),
        "process_flag result had trailing events"
    );
    value
}

fn decode_token(tokens: &mut impl Iterator<Item = Token>) -> Value {
    match tokens
        .next()
        .expect("process_flag result ended before its root")
    {
        Token::Value(value) => value,
        Token::BeginTuple(arity) => {
            let value = Value::Tuple((0..arity).map(|_| decode_token(tokens)).collect());
            assert!(matches!(tokens.next(), Some(Token::End)));
            value
        }
        Token::BeginCons => {
            let head = decode_token(tokens);
            let tail = decode_token(tokens);
            assert!(matches!(tokens.next(), Some(Token::End)));
            Value::Cons(Box::new(head), Box::new(tail))
        }
        Token::BeginMap(pair_count) => {
            let value = Value::atom_map(
                (0..pair_count)
                    .map(|_| (decode_token(tokens), decode_token(tokens)))
                    .collect(),
            );
            assert!(matches!(tokens.next(), Some(Token::End)));
            value
        }
        Token::End => panic!("process_flag result began with a container end"),
    }
}

struct Scenario {
    scheduler: Scheduler,
    owner: Arc<dreamvm_code_server::ActivatedExecutionModule>,
}

impl Scenario {
    fn new() -> Self {
        let repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(FIXTURE))
            .expect("parse process_flag_selected.beam");
        let table = fixture_bif_table();
        let module: DreamModule = lower(&repr, &table).expect("lower process_flag fixture");
        let mut scheduler =
            Scheduler::new(AtomTable::default(), table).expect("qualified test VM clock");
        let owner = scheduler
            .activate_portable_module(Arc::new(module))
            .expect("activate exact process_flag fixture owner");
        Self { scheduler, owner }
    }

    fn run(&mut self, function: &str) -> Value {
        self.run_args(function, &[])
    }

    fn run_args(&mut self, function: &str, args: &[erly_etf::Term]) -> Value {
        let function = self
            .scheduler
            .atom_table()
            .intern(function)
            .expect("intern process_flag fixture function");
        let entry = self
            .scheduler
            .prepare_selected_direct_entry(function, args)
            .expect("prepare process_flag fixture arguments");
        let entry = self.scheduler.spawn_activated_module(
            Arc::clone(&self.owner),
            entry,
            SpawnOpts::default(),
        );
        drive_to_exit(&mut self.scheduler, &entry)
    }
}

struct ConstructedScenario {
    scheduler: Scheduler,
    owner: Arc<dreamvm_code_server::ActivatedExecutionModule>,
}

impl ConstructedScenario {
    fn new() -> Self {
        let table = fixture_bif_table();
        let process_flag = table
            .resolve_bif(&Atom::known("erlang"), &Atom::known("process_flag"), 2)
            .expect("selected process_flag resolves to its process sentinel");
        assert!(
            table.lookup("erlang", "process_flag", 2).is_none(),
            "the constructed Bif2 must use the process sentinel, not a stateless row",
        );

        let names = [
            "selected_process_flag_bif2",
            "x_alias",
            "y_alias",
            "literal",
            "fail_branch",
            "no_fail",
            "monitor_replay",
            "max_map",
            "monitor_nodes",
            "trap_exit",
            "true",
        ];
        let atoms = names
            .iter()
            .map(|name| Atom::from_utf8(name.as_bytes()).expect("constructed atom"))
            .collect::<Vec<_>>();
        let atom_image = PortableModuleAtomImage::new(atoms.clone())
            .expect("constructed process_flag atoms are unique");
        let loci = atoms
            .iter()
            .map(|atom| atom_image.locus_of(atom).expect("constructed atom locus"))
            .collect::<Vec<_>>();
        let literal = |ordinal: usize| Operand::Literal(Box::new(ModuleValue::Atom(loci[ordinal])));
        let small = |value: i64| Operand::Literal(Box::new(ModuleValue::Small(value)));

        let mut instructions = vec![
            Instruction::Label { n: 1 },
            Instruction::Move {
                src: literal(8),
                dst: Register::X(0),
            },
            Instruction::Move {
                src: literal(10),
                dst: Register::X(1),
            },
            Instruction::Bif2 {
                fail: Label::NO_FAIL,
                bif: process_flag,
                a: Operand::Register(Register::X(0)),
                b: Operand::Register(Register::X(1)),
                dst: Register::X(0),
            },
            Instruction::Return,
            Instruction::Label { n: 10 },
            Instruction::Allocate {
                stack_need: 2,
                live: 0,
            },
            Instruction::Move {
                src: literal(8),
                dst: Register::Y(0),
            },
            Instruction::Move {
                src: literal(10),
                dst: Register::Y(1),
            },
            Instruction::Bif2 {
                fail: Label::NO_FAIL,
                bif: process_flag,
                a: Operand::Register(Register::Y(0)),
                b: Operand::Register(Register::Y(1)),
                dst: Register::Y(0),
            },
            Instruction::Move {
                src: Operand::Register(Register::Y(0)),
                dst: Register::X(0),
            },
            Instruction::Deallocate { n: 2 },
            Instruction::Return,
            Instruction::Label { n: 20 },
            Instruction::Bif2 {
                fail: Label::NO_FAIL,
                bif: process_flag,
                a: literal(8),
                b: literal(10),
                dst: Register::X(0),
            },
            Instruction::Return,
            Instruction::Label { n: 30 },
            Instruction::Move {
                src: literal(9),
                dst: Register::X(0),
            },
            Instruction::Move {
                src: small(7),
                dst: Register::X(1),
            },
            Instruction::Move {
                src: small(99),
                dst: Register::X(2),
            },
            Instruction::Bif2 {
                fail: Label(31),
                bif: process_flag,
                a: Operand::Register(Register::X(0)),
                b: Operand::Register(Register::X(1)),
                dst: Register::X(2),
            },
            Instruction::Move {
                src: small(-2),
                dst: Register::X(0),
            },
            Instruction::Return,
            Instruction::Label { n: 31 },
            Instruction::IsEqExact {
                fail: Label(32),
                a: Operand::Register(Register::X(0)),
                b: literal(9),
            },
            Instruction::IsEqExact {
                fail: Label(32),
                a: Operand::Register(Register::X(1)),
                b: small(7),
            },
            Instruction::IsEqExact {
                fail: Label(32),
                a: Operand::Register(Register::X(2)),
                b: small(99),
            },
            Instruction::Move {
                src: literal(10),
                dst: Register::X(1),
            },
            Instruction::Bif2 {
                fail: Label::NO_FAIL,
                bif: process_flag,
                a: Operand::Register(Register::X(0)),
                b: Operand::Register(Register::X(1)),
                dst: Register::X(0),
            },
            Instruction::Return,
            Instruction::Label { n: 32 },
            Instruction::Move {
                src: small(-1),
                dst: Register::X(0),
            },
            Instruction::Return,
            Instruction::Label { n: 40 },
            Instruction::Bif2 {
                fail: Label::NO_FAIL,
                bif: process_flag,
                a: literal(9),
                b: small(7),
                dst: Register::X(0),
            },
            Instruction::Return,
            Instruction::Label { n: 50 },
        ];
        for _ in 0..3 {
            instructions.push(Instruction::Bif2 {
                fail: Label::NO_FAIL,
                bif: process_flag,
                a: literal(8),
                b: literal(10),
                dst: Register::X(0),
            });
        }
        instructions.extend([
            Instruction::Return,
            Instruction::Label { n: 60 },
            Instruction::Bif2 {
                fail: Label::NO_FAIL,
                bif: process_flag,
                a: Operand::Register(Register::X(0)),
                b: Operand::Register(Register::X(1)),
                dst: Register::X(0),
            },
            Instruction::Return,
        ]);
        let mut label_offsets = LabelOffsets::new();
        for (index, instruction) in instructions.iter().enumerate() {
            if let Instruction::Label { n } = instruction {
                label_offsets.insert(Label(*n), index);
            }
        }
        let functions = [
            (1, 0, 1),
            (2, 0, 10),
            (3, 0, 20),
            (4, 0, 30),
            (5, 0, 40),
            (6, 0, 50),
            (7, 3, 60),
        ]
        .map(|(name, arity, entry)| FunctionIr {
            name: loci[name],
            arity,
            entry: Label(entry),
        })
        .into_iter()
        .collect();
        let module =
            DreamModule::with_defaults(atom_image, loci[0], functions, instructions, label_offsets);
        let mut scheduler =
            Scheduler::new(AtomTable::default(), table).expect("qualified test VM clock");
        let owner = scheduler
            .activate_portable_module(Arc::new(module))
            .expect("activate constructed Bif2 process_flag owner");
        Self { scheduler, owner }
    }

    fn spawn(&mut self, function: &str, args: &[erly_etf::Term]) -> DreamPid {
        let function = self
            .scheduler
            .atom_table()
            .intern(function)
            .expect("intern constructed process_flag function");
        let entry = self
            .scheduler
            .prepare_selected_direct_entry(function, args)
            .expect("prepare constructed process_flag entry");
        self.scheduler
            .spawn_activated_module(Arc::clone(&self.owner), entry, SpawnOpts::default())
    }

    fn run(&mut self, function: &str, args: &[erly_etf::Term]) -> Value {
        let pid = self.spawn(function, args);
        drive_to_exit(&mut self.scheduler, &pid)
    }
}

fn drive_to_exit(scheduler: &mut Scheduler, entry: &DreamPid) -> Value {
    for _ in 0..DRIVE_BUDGET {
        let result = scheduler.run_one();
        match result {
            RunResult::Exited(pid, SchedulerExitReason::Normal, value) if &pid == entry => {
                return decode(value);
            }
            RunResult::Exited(pid, reason, _) if &pid == entry => {
                panic!("process_flag fixture exited abnormally: {reason:?}")
            }
            RunResult::Exception(pid, error) if &pid == entry => match error {
                dreamvm_sched::SchedulerRunError::OwnedUncaughtException(exception) => {
                    let (class, flags, reason, stacktrace) = exception.into_parts();
                    panic!(
                        "process_flag fixture raised: class={class:?} flags={flags:?} reason={:?} stacktrace={:?}",
                        decode(reason),
                        decode(stacktrace),
                    )
                }
                error => panic!("process_flag fixture raised outside its catcher: {error:?}"),
            },
            RunResult::NodeTerminated(_) | RunResult::HaltRequested(_) => {
                panic!("node terminated while driving process_flag fixture")
            }
            RunResult::ResidentActionWait(_)
            | RunResult::ProfileDeliveryWait
            | RunResult::TraceLifecycleWait
            | RunResult::Drained => {
                scheduler.park_for_io_public(10);
            }
            _ => {}
        }
    }
    panic!("process_flag fixture exceeded its scheduler budget")
}

fn expected_run() -> Value {
    Value::tuple([
        Value::atom("false"),
        Value::atom("true"),
        Value::atom("normal"),
        Value::atom("high"),
        Value::atom("false"),
        Value::atom("true"),
        Value::atom("error_handler"),
        Value::atom("process_flag_selected"),
        Value::small(233),
        Value::small(233),
        Value::small(610),
        Value::small(65_535),
        Value::small(4_464),
        Value::small(46_422),
        Value::small(46_422),
        Value::small(75_113),
        Value::map([
            ("error_logger", Value::atom("true")),
            ("include_shared_binaries", Value::atom("false")),
            ("kill", Value::atom("true")),
            ("size", Value::small(0)),
        ]),
        Value::map([
            ("error_logger", Value::atom("false")),
            ("include_shared_binaries", Value::atom("true")),
            ("kill", Value::atom("false")),
            ("size", Value::small(2_000)),
        ]),
        Value::atom("on_heap"),
        Value::atom("off_heap"),
        Value::atom("false"),
        Value::atom("true"),
        Value::small(0),
        Value::small(1),
        Value::small(2),
        Value::small(3),
        Value::small(0),
        Value::small(1),
        Value::small(2),
        Value::small(0),
        Value::small(1),
        Value::small(0),
        Value::small(2),
        Value::small(3),
    ])
}

fn expected_invalid() -> Value {
    let mut rows = vec![
        Value::tuple([Value::atom("badarg"), Value::atom("badopt")]),
        Value::tuple([Value::atom("badarg"), Value::atom("badopt")]),
    ];
    rows.extend((0..36).map(|_| Value::atom("badarg")));
    Value::list(rows)
}

fn expected_invalid_nonmutation() -> Value {
    Value::tuple([
        Value::atom("badarg"),
        Value::atom("false"),
        Value::atom("true"),
        Value::atom("badarg"),
        Value::atom("normal"),
        Value::atom("high"),
        Value::atom("badarg"),
        Value::atom("false"),
        Value::atom("true"),
        Value::atom("badarg"),
        Value::atom("error_handler"),
        Value::atom("process_flag_selected"),
        Value::atom("badarg"),
        Value::small(233),
        Value::small(610),
        Value::atom("badarg"),
        Value::small(65_535),
        Value::small(42),
        Value::atom("badarg"),
        Value::small(46_422),
        Value::small(75_113),
        Value::atom("badarg"),
        Value::map([
            ("error_logger", Value::atom("true")),
            ("include_shared_binaries", Value::atom("false")),
            ("kill", Value::atom("true")),
            ("size", Value::small(0)),
        ]),
        Value::map([
            ("error_logger", Value::atom("true")),
            ("include_shared_binaries", Value::atom("false")),
            ("kill", Value::atom("true")),
            ("size", Value::small(2_000)),
        ]),
        Value::atom("badarg"),
        Value::atom("on_heap"),
        Value::atom("off_heap"),
        Value::atom("badarg"),
        Value::atom("false"),
        Value::atom("true"),
        Value::atom("badarg"),
        Value::small(0),
        Value::small(1),
        Value::atom("badarg"),
        Value::small(0),
        Value::small(2),
    ])
}

fn run_pinned_otp() -> Option<String> {
    let otp = dreamvm_test_toolchain::OtpInstallation::discover()
        .ok()?
        .root()
        .to_path_buf();
    let erl = otp.join("bin/erl");
    erl.is_file().then_some(())?;
    let fixture = dreamvm_test_fixtures::fixture_path(FIXTURE);
    let fixture_stem = fixture.with_extension("");
    let eval = format!(
        "{{module,{FIXTURE}}}=code:load_abs(\"{}\"), Parent=self(), \
         Run=fun(F)->P=spawn(fun()->Parent!{{self(),apply({FIXTURE},F,[])}} end), \
         receive {{P,V}}->V end end, \
         io:format(\"~0p~n~0p~n~0p~n~0p~n\",[Run(run),Run(invalid), \
         Run(invalid_nonmutation),Run(tail)]),halt().",
        fixture_stem.display(),
    );
    let output = Command::new(erl)
        .args(["+S", "1:1", "-noshell", "-eval"])
        .arg(eval)
        .output()
        .expect("run pinned OTP process_flag oracle");
    assert!(
        output.status.success(),
        "OTP process_flag oracle failed: {}",
        String::from_utf8_lossy(&output.stderr),
    );
    Some(String::from_utf8(output.stdout).expect("OTP output is UTF-8"))
}

#[test]
fn selected_process_flag_matches_supported_otp_surface() {
    let mut scenario = Scenario::new();
    assert_eq!(scenario.run("run"), expected_run());
    assert_eq!(scenario.run("invalid"), expected_invalid());
    assert_eq!(
        scenario.run("invalid_nonmutation"),
        expected_invalid_nonmutation(),
    );
    assert_eq!(scenario.run("tail"), Value::atom("false"));

    // The same real flag producer clamps against this VM's configured floor,
    // rather than a global default. The consecutive calls return each prior
    // value, exposing both the below-floor clamp and the rounded higher floor.
    let mut custom_floor = Scenario::new();
    custom_floor
        .scheduler
        .spawn_defaults_store()
        .with_mut(|defaults| {
            defaults.min_bin_vheap_size = 376;
        });
    let Value::Tuple(fields) = custom_floor.run("run") else {
        panic!("real process_flag fixture must return its observations");
    };
    assert_eq!(fields[13], Value::small(376));
    assert_eq!(fields[14], Value::small(376));
    assert_eq!(fields[15], Value::small(75113));

    let mut limits = Scenario::new();
    limits
        .scheduler
        .spawn_defaults_store()
        .with_mut(|defaults| {
            defaults.min_heap_size = 100_000;
        });
    assert_eq!(
        limits.run("min_bin_limits"),
        Value::tuple([
            Value::small(46422),
            Value::small(75113),
            Value::atom("true"),
            Value::atom("true"),
        ]),
        "changing the binary heap floor must preserve both current limits",
    );

    let Some(otp) = run_pinned_otp() else {
        eprintln!("pinned OTP unavailable; process_flag differential excluded precisely");
        return;
    };
    assert_eq!(otp, EXPECTED_OTP);
}

#[test]
fn selected_process_flag_caught_exceptions_resume_past_large_frame_pressure() {
    let mut scenario = Scenario::new();
    assert_eq!(scenario.run("invalid"), expected_invalid());
}

#[test]
fn selected_process_flag_bif2_preserves_arbitrary_operands_and_guard_failure() {
    let mut scenario = ConstructedScenario::new();
    assert_eq!(scenario.run("x_alias", &[]), Value::small(0));
    assert_eq!(scenario.run("y_alias", &[]), Value::small(0));
    assert_eq!(scenario.run("literal", &[]), Value::small(0));
    assert_eq!(
        scenario.run("fail_branch", &[]),
        Value::atom("false"),
        "the fail-label route preserves X sources and the destination, then proves the invalid transition did not mutate trap_exit",
    );
    assert_eq!(
        scenario.run("monitor_replay", &[]),
        Value::small(2),
        "three same-option enables return 0, 1, 2; same-IP materialization must not replay a body",
    );
}

#[cfg(feature = "test-observability")]
#[test]
fn selected_process_flag_bif2_survives_post_holder_owner_replacement() {
    assert_eq!(
        Scheduler::test_take_selected_resident_build_retirement_reports(),
        0,
    );
    let mut scenario = ConstructedScenario::new();
    let options = erly_etf::Term::Map(vec![(atom("size"), integer(2_000))]);
    // The fresh direct-entry owner reserves at least 64 words. The one-pair
    // options map uses six; a retained 55-word tuple leaves three vacant words.
    // The prior four-pair policy map needs twelve words, forcing replacement
    // after holder admission.
    // max_map/3 keeps the padding in X2 across Bif2, whose complete terminal
    // inventory retains the full X bank. This remains below the initial young
    // limit, avoiding an earlier GC.
    let padding = erly_etf::Term::Tuple(vec![integer(0); 54]);
    let pid = scenario.spawn("max_map", &[atom("max_heap_size"), options, padding]);
    let before = scenario
        .scheduler
        .test_selected_process_heap_observation(&pid)
        .expect("the admitted Bif2 process owns its argument heap");
    assert_eq!(before.gc_info.heap_size, 61);
    assert!(before.live_words < before.heap_size);
    scenario
        .scheduler
        .test_arm_process_region_term_build_retirement_incident();
    let result = drive_to_exit(&mut scenario.scheduler, &pid);
    assert_eq!(
        result,
        Value::map([
            ("error_logger", Value::atom("true")),
            ("include_shared_binaries", Value::atom("false")),
            ("kill", Value::atom("true")),
            ("size", Value::small(0)),
        ]),
    );
    assert_eq!(
        Scheduler::test_take_selected_resident_build_retirement_reports(),
        1,
        "the prepared prior-map terminal replaces its process-region owner after the boxed ProcessFlag holder is installed",
    );
    assert_eq!(
        Scheduler::test_take_selected_resident_build_retirement_reports(),
        0,
        "the one-shot replacement incident is neither replayed nor leaked into a later call",
    );
}

#[test]
fn selected_process_flag_bif2_no_fail_owns_exact_badarg_frame() {
    let mut scenario = ConstructedScenario::new();
    let pid = scenario.spawn("no_fail", &[]);
    let (reason, stacktrace) = (0..DRIVE_BUDGET)
        .find_map(|_| match scenario.scheduler.run_one() {
            RunResult::Exception(
                exited,
                dreamvm_sched::SchedulerRunError::OwnedUncaughtException(exception),
            ) if exited == pid => {
                let (_class, _flags, reason, stacktrace) = exception.into_parts();
                Some((decode(reason), decode(stacktrace)))
            }
            RunResult::Exited(exited, reason, _) if exited == pid => {
                panic!("NO_FAIL process_flag caller exited instead of raising: {reason:?}")
            }
            RunResult::Exception(exited, error) if exited == pid => {
                panic!("NO_FAIL process_flag caller raised a non-owned error: {error:?}")
            }
            RunResult::NodeTerminated(_) | RunResult::HaltRequested(_) => {
                panic!("node terminated while driving NO_FAIL process_flag caller")
            }
            _ => None,
        })
        .expect("NO_FAIL process_flag caller raises within its scheduler budget");
    assert_eq!(reason, Value::atom("badarg"));
    let Value::Cons(frame, _) = stacktrace else {
        panic!("process_flag badarg stacktrace is a nonempty list")
    };
    let Value::Tuple(fields) = *frame else {
        panic!("process_flag badarg top frame is an MFA tuple")
    };
    assert_eq!(fields[0], Value::atom("erlang"));
    assert_eq!(fields[1], Value::atom("process_flag"));
    assert_eq!(
        fields[2],
        Value::list([Value::atom("trap_exit"), Value::small(7)]),
    );
}

#[test]
fn remote_process_flag_preserves_reference_reply_and_issued_mutation() {
    let mut scenario = Scenario::new();
    let erlang = dreamvm_loader::parse_beam(
        dreamvm_test_fixtures::otp_fixture_bytes("erlang").expect("pinned erlang wrapper"),
    )
    .expect("parse actual public process_flag wrapper");
    let erlang = lower(&erlang, &fixture_bif_table()).expect("lower pinned erlang wrapper");
    scenario
        .scheduler
        .activate_portable_module(Arc::new(erlang))
        .expect("activate original public wrapper");
    let expected = Value::tuple([
        Value::small(0),
        Value::small(3),
        Value::atom("badarg"),
        Value::small(0),
        Value::small(4),
        Value::atom("badarg"),
        Value::small(2),
        Value::atom("badarg"),
        Value::small(5),
        Value::atom("badtype"),
        Value::atom("badtype"),
    ]);
    assert_eq!(scenario.run("remote_run"), expected);
    assert_eq!(
        scenario.run("remote_exit"),
        Value::tuple([Value::atom("true"), Value::atom("badarg")])
    );
    let otp = dreamvm_test_toolchain::OtpInstallation::discover().expect("pinned OTP");
    let fixture = dreamvm_test_fixtures::fixture_path(FIXTURE).with_extension("");
    let eval = format!(
        "{{module,{FIXTURE}}}=code:load_abs(\"{}\"), io:format(\"~0p~n\",[{FIXTURE}:remote_run()]), io:format(\"~0p~n\",[{FIXTURE}:remote_exit()]), halt().",
        fixture.display()
    );
    let output = Command::new("timeout")
        .arg("10s")
        .arg(otp.executable("erl").expect("stock erl"))
        .args(["+S", "1:1", "-noshell", "-eval", &eval])
        .output()
        .expect("run pinned remote flag oracle");
    assert!(
        output.status.success(),
        "stock failure: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8(output.stdout).unwrap(),
        "{0,3,badarg,0,4,badarg,2,badarg,5,badtype,badtype}\n{true,badarg}\n"
    );
}

#[derive(Debug)]
struct RemoteFlagResource {
    drops: Arc<std::sync::atomic::AtomicUsize>,
}

impl Drop for RemoteFlagResource {
    fn drop(&mut self) {
        self.drops.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }
}

impl dreamvm_term::ErasedResource for RemoteFlagResource {
    fn is_closed(&self) -> bool {
        false
    }
    fn force_close(&self) {}
    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}

fn remote_flag_resource_argument(
    scheduler: &mut Scheduler,
    drops: Arc<std::sync::atomic::AtomicUsize>,
) -> OwnedTerm {
    let resource = dreamvm_term::ResourceRef::from_erased(
        Arc::new(RemoteFlagResource { drops }),
        "selected_process_flag_oracle::RemoteFlagResource",
    );
    let plan = dreamvm_term::PreparedTermBuildPlan::build(0, move |builder, roots| {
        assert!(roots.is_empty());
        let resource = builder.resource(resource)?;
        // Both inputs are invalid compound arguments containing distinct
        // resource identities. Neither may disappear with the requester.
        let nil = builder.nil()?;
        let mut list = nil;
        for _ in 0..512 {
            list = builder.cons(resource, list)?;
        }
        let value = builder.tuple(&[resource, list])?;
        builder.select_result(value)
    })
    .expect("invalid heap-backed argument recipe");
    let (source, incident) = scheduler
        .test_with_resident_ops(|residents| {
            residents.with_term_domain_lease(|lease| {
                dreamvm_gc::ProcessHeap::build_off_vm_owned_plan(
                    lease,
                    plan,
                    |_| -> Result<dreamvm_term::AtomIndex, std::convert::Infallible> {
                        unreachable!()
                    },
                )
            })
        })
        .expect("build original resource argument");
    assert!(!incident);
    source
}

#[test]
fn remote_flag_invalid_inputs_outlive_requester_until_target_retirement() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    for target_exits in [false, true] {
        let Scenario { scheduler, owner } = Scenario::new();
        let mut schedulers = dreamvm_sched::SchedulerSet::build(scheduler, 2).into_schedulers();
        let mut target_home = schedulers.pop().expect("target scheduler");
        let mut caller_home = schedulers.pop().expect("requester scheduler");
        let target = target_home.test_admit_resident(SpawnOpts::default());
        if target_exits {
            target_home.test_with_resident_ops(|residents| {
                assert!(residents.enqueue_exit_signal(
                    &target,
                    target.clone(),
                    dreamvm_process::ExitReason::Kill,
                    false,
                    false,
                ));
            });
        }
        let flag_drops = Arc::new(AtomicUsize::new(0));
        let value_drops = Arc::new(AtomicUsize::new(0));
        let function = caller_home
            .atom_table()
            .intern("remote_invalid")
            .expect("fixture function");
        let mut entry = caller_home
            .prepare_selected_direct_entry(
                function,
                &[
                    erly_etf::Term::Pid(target.to_erly()),
                    erly_etf::Term::Nil,
                    erly_etf::Term::Nil,
                ],
            )
            .expect("original target argument");
        entry.args[1] = remote_flag_resource_argument(&mut caller_home, Arc::clone(&flag_drops));
        entry.args[2] = remote_flag_resource_argument(&mut caller_home, Arc::clone(&value_drops));
        let requester = caller_home.spawn_activated_module(owner, entry, SpawnOpts::default());
        assert_eq!(
            drive_to_exit(&mut caller_home, &requester),
            Value::atom("issued")
        );
        assert!(!caller_home.test_contains_resident(&requester));
        assert_eq!(flag_drops.load(Ordering::SeqCst), 0);
        assert_eq!(value_drops.load(Ordering::SeqCst), 0);
        for _ in 0..DRIVE_BUDGET {
            let _ = target_home.run_one();
            if flag_drops.load(Ordering::SeqCst) == 1 && value_drops.load(Ordering::SeqCst) == 1 {
                break;
            }
        }
        assert_eq!(
            flag_drops.load(Ordering::SeqCst),
            1,
            "flag input, target_exits={target_exits}"
        );
        assert_eq!(
            value_drops.load(Ordering::SeqCst),
            1,
            "value input, target_exits={target_exits}"
        );
        drop(target_home);
        drop(caller_home);
        assert_eq!(flag_drops.load(Ordering::SeqCst), 1);
        assert_eq!(value_drops.load(Ordering::SeqCst), 1);
    }

    // An issued valid request must still mutate after its requester is gone.
    // Keep the target home entirely undriven until physical requester exit,
    // rather than relying on a DOWN observed after possible target service.
    let Scenario { scheduler, owner } = Scenario::new();
    let mut schedulers = dreamvm_sched::SchedulerSet::build(scheduler, 2).into_schedulers();
    let mut target_home = schedulers.pop().expect("target scheduler");
    let mut caller_home = schedulers.pop().expect("requester scheduler");
    let target = target_home.test_admit_resident(SpawnOpts::default());
    let function = caller_home
        .atom_table()
        .intern("remote_invalid")
        .expect("fixture function");
    let entry = caller_home
        .prepare_selected_direct_entry(
            function,
            &[
                erly_etf::Term::Pid(target.to_erly()),
                erly_etf::Term::Atom(Atom::known("save_calls")),
                erly_etf::Term::SmallInteger(5),
            ],
        )
        .expect("valid original target request");
    let requester = caller_home.spawn_activated_module(owner, entry, SpawnOpts::default());
    assert_eq!(
        drive_to_exit(&mut caller_home, &requester),
        Value::atom("issued")
    );
    assert!(!caller_home.test_contains_resident(&requester));
    assert_eq!(
        target_home.test_with_resident(&target, |process| process.flags.save_calls_depth),
        Some(None)
    );
    for _ in 0..DRIVE_BUDGET {
        let _ = target_home.run_one();
        if target_home.test_with_resident(&target, |process| process.flags.save_calls_depth)
            == Some(Some(5))
        {
            break;
        }
    }
    assert_eq!(
        target_home.test_with_resident(&target, |process| process.flags.save_calls_depth),
        Some(Some(5))
    );
    assert!(!caller_home.test_contains_resident(&requester));
}

#[test]
fn selected_save_calls_preserves_mixed_events_and_sensitive_history() {
    let expected_otp = concat!(
        "{last_calls,['receive',{process_flag_selected,save_calls_mark,1},",
        "{erlang,send,2},send,{erlang,send,2},send,'receive',timeout,",
        "{erlang,process_info,2}]}\n",
        "{last_calls,['receive',{erlang,process_flag,2}]}\n",
        "{{noconnect,badarg,{last_calls,['receive',{erlang,send,3},",
        "{erlang,send,2},{erlang,process_info,2}]}},",
        "{last_calls,[{erlang,send,2},send,{erlang,send,2},send,",
        "{erlang,process_info,2}]},",
        "{last_calls,['receive',{erlang,send,2},send,'receive',timeout,",
        "{erlang,process_info,2}]},",
        "{16,{last_calls,['receive',timeout,{erlang,process_info,2}]},",
        "{last_calls,false}},{last_calls,[send]}}\n",
    );
    let otp = dreamvm_test_toolchain::OtpInstallation::discover()
        .expect("pinned OTP is required for the saved-call oracle");
    let fixture = dreamvm_test_fixtures::fixture_path(FIXTURE).with_extension("");
    let eval = format!(
        "{{module,{FIXTURE}}}=code:load_abs(\"{}\"), \
         io:format(\"~0p~n~0p~n~0p~n\",[{FIXTURE}:save_calls_events(), \
         {FIXTURE}:save_calls_sensitive(),{FIXTURE}:save_calls_boundaries()]),halt().",
        fixture.display(),
    );
    let output = Command::new("timeout")
        .args(["--kill-after=5s", "30s"])
        .arg(otp.executable("erl").expect("pinned erl executable"))
        .args(["+S", "1:1", "-noshell", "-eval"])
        .arg(eval)
        .output()
        .expect("run bounded pinned saved-call oracle");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(String::from_utf8(output.stdout).unwrap(), expected_otp);

    let mfa = |module: &str, function: &str, arity| {
        Value::tuple([
            Value::atom(module),
            Value::atom(function),
            Value::small(arity),
        ])
    };
    let mut scenario = Scenario::new();
    let erlang = dreamvm_loader::parse_beam(
        dreamvm_test_fixtures::otp_fixture_bytes("erlang").expect("pinned erlang wrapper"),
    )
    .expect("parse actual public process_flag wrapper");
    let erlang = lower(&erlang, &fixture_bif_table()).expect("lower pinned erlang wrapper");
    scenario
        .scheduler
        .activate_portable_module(Arc::new(erlang))
        .expect("activate original public wrapper");
    assert_eq!(
        scenario.run("save_calls_events"),
        Value::tuple([
            Value::atom("last_calls"),
            Value::list([
                Value::atom("receive"),
                mfa(FIXTURE, "save_calls_mark", 1),
                mfa("erlang", "send", 2),
                Value::atom("send"),
                mfa("erlang", "send", 2),
                Value::atom("send"),
                Value::atom("receive"),
                Value::atom("timeout"),
                mfa("erlang", "process_info", 2),
            ]),
        ]),
    );
    assert_eq!(
        scenario.run("save_calls_sensitive"),
        Value::tuple([
            Value::atom("last_calls"),
            Value::list([Value::atom("receive"), mfa("erlang", "process_flag", 2)]),
        ]),
    );
    let history =
        |events: Vec<Value>| Value::tuple([Value::atom("last_calls"), Value::list(events)]);
    assert_eq!(
        scenario.run("save_calls_boundaries"),
        Value::tuple([
            Value::tuple([
                Value::atom("noconnect"),
                Value::atom("badarg"),
                history(vec![
                    Value::atom("receive"),
                    mfa("erlang", "send", 3),
                    mfa("erlang", "send", 2),
                    mfa("erlang", "process_info", 2)
                ]),
            ]),
            history(vec![
                mfa("erlang", "send", 2),
                Value::atom("send"),
                mfa("erlang", "send", 2),
                Value::atom("send"),
                mfa("erlang", "process_info", 2)
            ]),
            history(vec![
                Value::atom("receive"),
                mfa("erlang", "send", 2),
                Value::atom("send"),
                Value::atom("receive"),
                Value::atom("timeout"),
                mfa("erlang", "process_info", 2)
            ]),
            Value::tuple([
                Value::small(16),
                history(vec![
                    Value::atom("receive"),
                    Value::atom("timeout"),
                    mfa("erlang", "process_info", 2)
                ]),
                Value::tuple([Value::atom("last_calls"), Value::atom("false")]),
            ]),
            history(vec![Value::atom("send")]),
        ]),
    );
}

#[test]
fn selected_save_calls_activation_matches_original_dispatch_boundaries() {
    let expected_otp = concat!(
        "[{external,{last_calls,[{process_flag_selected,save_calls_mark,1},",
        "{erlang,process_info,2}]}},{bif,{last_calls,[{erlang,process_info,2}]}},",
        "{process_info,{last_calls,[{erlang,process_info,2}]}},",
        "{light_bif,{last_calls,[{erlang,pid_to_list,1},",
        "{process_flag_selected,save_calls_mark,1},{erlang,process_info,2}]}},",
        "{send,{last_calls,[{erlang,send,2},send,'receive',",
        "{process_flag_selected,save_calls_mark,1},{erlang,process_info,2}]}},",
        "{'receive',{last_calls,['receive',{process_flag_selected,save_calls_mark,1},",
        "{erlang,process_info,2}]}},{timeout,{last_calls,[timeout,{erlang,process_info,2}]}},",
        "{yield,{last_calls,[{process_flag_selected,save_calls_mark,1},{erlang,process_info,2}]}},",
        "{remote,{last_calls,['receive',{process_flag_selected,save_calls_mark,1},",
        "{process_flag_selected,save_calls_mark,1},{erlang,process_info,2}]}},",
        "{remote_bif,{last_calls,['receive',{erlang,put,2},",
        "{process_flag_selected,save_calls_mark,1},{erlang,process_info,2}]}},",
        "{remote_yield,{last_calls,['receive',",
        "{process_flag_selected,save_calls_mark,1},{erlang,process_info,2}]}},",
        "{remote_apply,{last_calls,['receive',{erlang,yield,0},",
        "{process_flag_selected,save_calls_mark,1},{erlang,process_info,2}]}},",
        "{remote_fun,{last_calls,['receive',{erlang,yield,0},",
        "{process_flag_selected,save_calls_mark,1},{erlang,process_info,2}]}},",
        "{cross_crate_bif,{last_calls,[{lists,reverse,2},",
        "{process_flag_selected,save_calls_mark,1},{erlang,process_info,2}]}},",
        "{native_wrapper,{last_calls,[{erts_internal,binary_to_integer,2},",
        "{process_flag_selected,save_calls_mark,1},{erlang,process_info,2}]}}]\n",
    );
    let otp = dreamvm_test_toolchain::OtpInstallation::discover().expect("pinned OTP");
    let fixture = dreamvm_test_fixtures::fixture_path(FIXTURE).with_extension("");
    let eval = format!(
        "{{module,{FIXTURE}}}=code:load_abs(\"{}\"), \
         io:format(\"~0p~n\",[{FIXTURE}:save_calls_activation()]),halt().",
        fixture.display()
    );
    let output = Command::new("timeout")
        .args(["--kill-after=5s", "30s"])
        .arg(otp.executable("erl").expect("pinned erl executable"))
        .args(["+S", "1:1", "-noshell", "-eval"])
        .arg(eval)
        .output()
        .expect("run bounded pinned activation oracle");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(String::from_utf8(output.stdout).unwrap(), expected_otp);

    let mfa = |function, arity| {
        Value::tuple([
            Value::atom("erlang"),
            Value::atom(function),
            Value::small(arity),
        ])
    };
    let marker = || {
        Value::tuple([
            Value::atom(FIXTURE),
            Value::atom("save_calls_mark"),
            Value::small(1),
        ])
    };
    let query = || mfa("process_info", 2);
    let history = |mode, events| {
        Value::tuple([
            Value::atom(mode),
            Value::tuple([Value::atom("last_calls"), Value::list(events)]),
        ])
    };
    let expected = Value::list([
        history("external", vec![marker(), query()]),
        history("bif", vec![query()]),
        history("process_info", vec![query()]),
        history("light_bif", vec![mfa("pid_to_list", 1), marker(), query()]),
        history(
            "send",
            vec![
                mfa("send", 2),
                Value::atom("send"),
                Value::atom("receive"),
                marker(),
                query(),
            ],
        ),
        history("receive", vec![Value::atom("receive"), marker(), query()]),
        history("timeout", vec![Value::atom("timeout"), query()]),
        history("yield", vec![marker(), query()]),
        history(
            "remote",
            vec![Value::atom("receive"), marker(), marker(), query()],
        ),
        history(
            "remote_bif",
            vec![Value::atom("receive"), mfa("put", 2), marker(), query()],
        ),
        history(
            "remote_yield",
            vec![Value::atom("receive"), marker(), query()],
        ),
        history(
            "remote_apply",
            vec![Value::atom("receive"), mfa("yield", 0), marker(), query()],
        ),
        history(
            "remote_fun",
            vec![Value::atom("receive"), mfa("yield", 0), marker(), query()],
        ),
        history(
            "cross_crate_bif",
            vec![
                Value::tuple([
                    Value::atom("lists"),
                    Value::atom("reverse"),
                    Value::small(2),
                ]),
                marker(),
                query(),
            ],
        ),
        history(
            "native_wrapper",
            vec![
                Value::tuple([
                    Value::atom("erts_internal"),
                    Value::atom("binary_to_integer"),
                    Value::small(2),
                ]),
                marker(),
                query(),
            ],
        ),
    ]);
    let mut scenario = Scenario::new();
    let erlang = dreamvm_loader::parse_beam(
        dreamvm_test_fixtures::otp_fixture_bytes("erlang").expect("pinned erlang wrapper"),
    )
    .expect("parse actual public process_flag wrapper");
    let erlang = lower(&erlang, &fixture_bif_table()).expect("lower pinned erlang wrapper");
    scenario
        .scheduler
        .activate_portable_module(Arc::new(erlang))
        .expect("activate original public wrapper");
    assert_eq!(scenario.run("save_calls_activation"), expected);
}

#[test]
fn selected_save_calls_admission_precedes_trace_and_allows_peer_progress() {
    let expected_otp = concat!(
        "{{last_calls,['receive',{erlang,put,2}]},",
        "{last_calls,['receive',{erlang,put,2},'receive',",
        "{process_flag_selected,save_calls_mark,1},{erlang,process_info,2}]}}\n",
        "activation_progress\n",
    );
    let otp = dreamvm_test_toolchain::OtpInstallation::discover().expect("pinned OTP");
    let fixture = dreamvm_test_fixtures::fixture_path(FIXTURE).with_extension("");
    let output = Command::new("timeout")
        .args(["--kill-after=5s", "30s"])
        .arg(otp.executable("erl").expect("pinned erl executable"))
        .args(["+S", "1:1", "-noshell", "-eval"])
        .arg(format!(
            "{{module,{FIXTURE}}}=code:load_abs(\"{}\"), \
             io:format(\"~0p~n~0p~n\",[{FIXTURE}:save_calls_traced_entry(), \
             {FIXTURE}:save_calls_activation_progress()]),halt().",
            fixture.display()
        ))
        .output()
        .expect("run bounded pinned trace and scheduling oracle");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(String::from_utf8(output.stdout).unwrap(), expected_otp);

    let mut scenario = Scenario::new();
    let erlang = dreamvm_loader::parse_beam(
        dreamvm_test_fixtures::otp_fixture_bytes("erlang").expect("pinned erlang wrapper"),
    )
    .expect("parse public flag and trace wrappers");
    scenario
        .scheduler
        .activate_portable_module(Arc::new(
            lower(&erlang, &fixture_bif_table()).expect("lower public flag and trace wrappers"),
        ))
        .expect("activate public flag and trace wrappers");
    let mfa = |module, function, arity| {
        Value::tuple([
            Value::atom(module),
            Value::atom(function),
            Value::small(arity),
        ])
    };
    let history = |entries| Value::tuple([Value::atom("last_calls"), Value::list(entries)]);
    assert_eq!(
        scenario.run("save_calls_traced_entry"),
        Value::tuple([
            history(vec![Value::atom("receive"), mfa("erlang", "put", 2)]),
            history(vec![
                Value::atom("receive"),
                mfa("erlang", "put", 2),
                Value::atom("receive"),
                mfa(FIXTURE, "save_calls_mark", 1),
                mfa("erlang", "process_info", 2),
            ]),
        ])
    );
    assert_eq!(
        scenario.run("save_calls_activation_progress"),
        Value::atom("activation_progress")
    );
}
