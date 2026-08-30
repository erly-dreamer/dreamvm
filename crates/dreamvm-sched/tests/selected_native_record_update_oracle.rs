//! Real-BEAM differential for selected OTP 29 native-record operations.

#![cfg(feature = "term-heap-kernel-migration")]

use std::process::Command;
use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::{DreamModule, lower};
use dreamvm_process::SpawnOpts;
use dreamvm_sched::{EntryPoint, RunResult, Scheduler, SchedulerExitReason};
use dreamvm_term::{OwnedTerm, OwnedTermVisitEvent, OwnedTermVisitor, Term};
use erly_symbols::Atom;

const FIXTURE: &str = "native_records";
const DRIVE_BUDGET: usize = 100_000;

#[derive(Debug, PartialEq, Eq)]
enum Token {
    Atom(String),
    Small(i64),
    BeginTuple(usize),
    BeginNativeRecord {
        module: String,
        name: String,
        is_exported: bool,
        field_names: Vec<String>,
    },
    End,
}

#[derive(Default)]
struct TokenVisitor(Vec<Token>);

impl OwnedTermVisitor for TokenVisitor {
    type Error = &'static str;

    fn visit(&mut self, event: OwnedTermVisitEvent) -> Result<(), Self::Error> {
        let token = match event {
            OwnedTermVisitEvent::Atom(value) => Token::Atom(value.as_str().to_owned()),
            OwnedTermVisitEvent::Small(value) => Token::Small(value),
            OwnedTermVisitEvent::BeginTuple { arity } => Token::BeginTuple(arity),
            OwnedTermVisitEvent::BeginNativeRecord(header) => Token::BeginNativeRecord {
                module: header.module.as_str().to_owned(),
                name: header.name.as_str().to_owned(),
                is_exported: header.is_exported,
                field_names: header
                    .field_names
                    .iter()
                    .map(|field| field.as_str().to_owned())
                    .collect(),
            },
            OwnedTermVisitEvent::End => Token::End,
            _ => return Err("unexpected selected native-record result family"),
        };
        self.0.push(token);
        Ok(())
    }
}

fn decode(value: OwnedTerm) -> Vec<Token> {
    let mut visitor = TokenVisitor::default();
    value
        .visit_consuming(&mut visitor)
        .expect("selected native-record result has one portable shape");
    visitor.0
}

struct Scenario {
    scheduler: Scheduler,
    owner: Arc<dreamvm_code_server::ActivatedExecutionModule>,
}

impl Scenario {
    fn new() -> Self {
        let repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(FIXTURE))
            .expect("parse native_records.beam");
        let module: DreamModule =
            lower(&repr, &BifTable::new()).expect("lower native-record fixture");
        let mut scheduler = Scheduler::new(AtomTable::default(), BifTable::new());
        let owner = scheduler
            .activate_portable_module(Arc::new(module))
            .expect("activate exact selected native-record owner");
        Self { scheduler, owner }
    }

    fn run(&mut self, function: &str, args: Vec<Term>) -> Vec<Token> {
        let function = self
            .scheduler
            .atom_table()
            .intern(function)
            .expect("intern native-record fixture function");
        let entry = self.scheduler.spawn_activated_module(
            Arc::clone(&self.owner),
            EntryPoint { function, args },
            SpawnOpts::default(),
        );

        for _ in 0..DRIVE_BUDGET {
            match self.scheduler.run_one() {
                RunResult::Exited(pid, SchedulerExitReason::Normal, value) if pid == entry => {
                    return decode(value);
                }
                RunResult::Exited(pid, reason, _) if pid == entry => {
                    panic!("selected native-record fixture exited abnormally: {reason:?}")
                }
                RunResult::Exception(pid, error) if pid == entry => {
                    panic!("selected native-record fixture raised: {error:?}")
                }
                RunResult::NodeTerminated(_) | RunResult::HaltRequested(_) => {
                    panic!("node terminated while driving selected native-record fixture")
                }
                _ => {}
            }
        }
        panic!("selected native-record fixture did not finish")
    }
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
        "{{module,native_records}} = code:load_abs(\"{}\"), \
         io:format(\"~0p~n~0p~n~0p~n~0p~n~0p~n~0p~n~0p~n~0p~n~0p~n~0p~n~0p~n~0p~n\", \
         [native_records:update(1,7), \
          native_records:err_badfield_update(1), \
          native_records:err_badrecord_update(notrec), \
          native_records:rname(a), \
          native_records:rname(b), \
          native_records:rname(other), \
          native_records:accessible(exported), \
          native_records:accessible(wrong), \
          native_records:mk_get(5,6), \
          native_records:ext_mk_get(5,6), \
          native_records:err_badfield_read(), \
          native_records:err_badrecord_read(notrec)]), halt().",
        fixture_stem.display()
    );
    let output = Command::new(erl)
        .args(["-noshell", "-eval"])
        .arg(eval)
        .output()
        .expect("run pinned OTP native-record oracle");
    assert!(
        output.status.success(),
        "OTP native-record oracle failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    Some(String::from_utf8(output.stdout).expect("OTP output is UTF-8"))
}

#[test]
fn selected_native_records_match_pinned_otp() {
    let mut scenario = Scenario::new();
    assert_eq!(
        scenario.run("update", vec![Term::int(1), Term::int(7)]),
        vec![
            Token::BeginTuple(2),
            Token::Small(7),
            Token::Small(99),
            Token::End,
        ]
    );
    assert_eq!(
        scenario.run("err_badfield_update", vec![Term::int(1)]),
        vec![
            Token::BeginTuple(2),
            Token::Atom("badfield".to_owned()),
            Token::BeginTuple(2),
            Token::BeginTuple(2),
            Token::Atom("native_records".to_owned()),
            Token::Atom("pt3".to_owned()),
            Token::End,
            Token::Atom("bad".to_owned()),
            Token::End,
            Token::End,
        ]
    );
    assert_eq!(
        scenario.run(
            "err_badrecord_update",
            vec![Term::atom(Atom::known("notrec"))],
        ),
        vec![
            Token::BeginTuple(2),
            Token::Atom("badrecord".to_owned()),
            Token::BeginTuple(3),
            Token::Atom("a".to_owned()),
            Token::Atom("b".to_owned()),
            Token::Atom("c".to_owned()),
            Token::End,
            Token::End,
        ]
    );
    assert_eq!(
        scenario.run("rname", vec![Term::atom(Atom::known("a"))]),
        vec![Token::Atom("point".to_owned())]
    );
    assert_eq!(
        scenario.run("rname", vec![Term::atom(Atom::known("b"))]),
        vec![Token::Atom("pt3".to_owned())]
    );
    assert_eq!(
        scenario.run("rname", vec![Term::atom(Atom::known("other"))]),
        vec![Token::Atom("other".to_owned())]
    );
    assert_eq!(
        scenario.run("accessible", vec![Term::atom(Atom::known("exported"))]),
        vec![
            Token::BeginTuple(2),
            Token::Atom("ok".to_owned()),
            Token::Small(7),
            Token::End,
        ]
    );
    assert_eq!(
        scenario.run("accessible", vec![Term::atom(Atom::known("wrong"))]),
        vec![
            Token::BeginTuple(2),
            Token::Atom("error".to_owned()),
            Token::BeginTuple(2),
            Token::Atom("badrecord".to_owned()),
            Token::BeginNativeRecord {
                module: "native_records".to_owned(),
                name: "point".to_owned(),
                is_exported: false,
                field_names: vec!["x".to_owned(), "y".to_owned()],
            },
            Token::Small(1),
            Token::Small(2),
            Token::End,
            Token::End,
            Token::End,
        ]
    );
    assert_eq!(
        scenario.run("mk_get", vec![Term::int(5), Term::int(6)]),
        vec![
            Token::BeginTuple(2),
            Token::Small(5),
            Token::Small(6),
            Token::End,
        ]
    );
    assert_eq!(
        scenario.run("ext_mk_get", vec![Term::int(5), Term::int(6)]),
        vec![
            Token::BeginTuple(3),
            Token::Small(5),
            Token::Small(6),
            Token::Small(0),
            Token::End,
        ]
    );
    assert_eq!(
        scenario.run("err_badfield_read", vec![]),
        vec![
            Token::BeginTuple(2),
            Token::Atom("badfield".to_owned()),
            Token::BeginTuple(2),
            Token::BeginTuple(2),
            Token::Atom("native_records".to_owned()),
            Token::Atom("pt3".to_owned()),
            Token::End,
            Token::Atom("bad".to_owned()),
            Token::End,
            Token::End,
        ]
    );
    assert_eq!(
        scenario.run(
            "err_badrecord_read",
            vec![Term::atom(Atom::known("notrec"))],
        ),
        vec![
            Token::BeginTuple(2),
            Token::Atom("badrecord".to_owned()),
            Token::BeginTuple(3),
            Token::Atom("a".to_owned()),
            Token::Atom("b".to_owned()),
            Token::Atom("c".to_owned()),
            Token::End,
            Token::End,
        ]
    );

    let Some(otp) = run_pinned_otp() else {
        eprintln!("skipping OTP leg: pinned OTP 29.0.5 is unavailable");
        return;
    };
    assert_eq!(
        otp,
        "{7,99}\n{badfield,{{native_records,pt3},bad}}\n{badrecord,{a,b,c}}\npoint\npt3\nother\n{ok,7}\n{error,{badrecord,#native_records:point{x = 1,y = 2}}}\n{5,6}\n{5,6,0}\n{badfield,{{native_records,pt3},bad}}\n{badrecord,{a,b,c}}\n"
    );
}
