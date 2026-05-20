//! Round-trip tests.
//!
//! Verifies `from_term(to_term(s)) == Ok(s)` and
//! `parse_bytes(encode_bytes(s)) == Ok(s)` for each instruction variant.

use rizer_boot_script::{
    ApplyMfa, BootScript, Instruction, encode_bytes, from_term, parse_bytes, to_term,
};
use rizer_etf::Term;
use rizer_symbols::Atom;

fn atom(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).unwrap()
}

fn atom_term(s: &str) -> Term {
    Term::Atom(atom(s))
}

fn script(insts: Vec<Instruction>) -> BootScript {
    BootScript {
        name: "Erlang/OTP".to_string(),
        vsn: "27.0".to_string(),
        instructions: insts,
    }
}

fn round_trip_term(s: &BootScript) {
    let term = to_term(s);
    let parsed =
        from_term(term).unwrap_or_else(|e| panic!("from_term failed on to_term output: {e:?}"));
    assert_eq!(&parsed, s);
}

fn round_trip_bytes(s: &BootScript) {
    let bytes = encode_bytes(s);
    let parsed = parse_bytes(&bytes)
        .unwrap_or_else(|e| panic!("parse_bytes failed on encode_bytes output: {e:?}"));
    assert_eq!(&parsed, s);
}

fn round_trip(s: &BootScript) {
    round_trip_term(s);
    round_trip_bytes(s);
}

// ---------------------------------------------------------------------------
// Per-instruction round-trips
// ---------------------------------------------------------------------------

#[test]
fn preloaded_round_trip() {
    let s = script(vec![Instruction::PreLoaded(vec![
        atom("erlang"),
        atom("erts_internal"),
        atom("prim_inet"),
    ])]);
    round_trip(&s);
}

#[test]
fn preloaded_empty_round_trip() {
    let s = script(vec![Instruction::PreLoaded(vec![])]);
    round_trip(&s);
}

#[test]
fn progress_round_trip() {
    let s = script(vec![Instruction::Progress(Term::Atom(atom("preloaded")))]);
    round_trip(&s);
}

#[test]
fn path_round_trip() {
    let s = script(vec![Instruction::Path(vec![
        "$ROOT/lib/kernel/ebin".to_string(),
        "$ROOT/lib/stdlib/ebin".to_string(),
    ])]);
    round_trip(&s);
}

#[test]
fn path_empty_round_trip() {
    let s = script(vec![Instruction::Path(vec![])]);
    round_trip(&s);
}

#[test]
fn prim_load_round_trip() {
    let s = script(vec![Instruction::PrimLoad(vec![
        atom("kernel"),
        atom("stdlib"),
        atom("sasl"),
    ])]);
    round_trip(&s);
}

#[test]
fn kernel_load_completed_round_trip() {
    let s = script(vec![Instruction::KernelLoadCompleted]);
    round_trip(&s);
}

#[test]
fn kernel_process_round_trip() {
    let s = script(vec![Instruction::KernelProcess {
        server: atom("application_controller"),
        mfa: ApplyMfa {
            module: atom("kernel"),
            function: atom("start"),
            args: vec![atom_term("normal"), Term::Nil],
        },
    }]);
    round_trip(&s);
}

#[test]
fn apply_round_trip() {
    let s = script(vec![Instruction::Apply(ApplyMfa {
        module: atom("application"),
        function: atom("start_boot"),
        args: vec![atom_term("kernel"), atom_term("permanent")],
    })]);
    round_trip(&s);
}

// ---------------------------------------------------------------------------
// Multi-arg MFA round-trip
// ---------------------------------------------------------------------------

#[test]
fn apply_multi_arg_round_trip() {
    let s = script(vec![Instruction::Apply(ApplyMfa {
        module: atom("user_drv"),
        function: atom("start"),
        args: vec![
            Term::Tuple(vec![atom_term("tty_sl -c -e"), atom_term("shell")]),
            Term::SmallInteger(0),
            atom_term("foo"),
        ],
    })]);
    round_trip(&s);
}

// ---------------------------------------------------------------------------
// UTF-8 string round-trip
// ---------------------------------------------------------------------------

#[test]
fn utf8_name_vsn_round_trip() {
    let s = BootScript {
        name: "Erlang/OTP".to_string(),
        vsn: "27.0.1".to_string(),
        instructions: vec![],
    };
    round_trip(&s);
}

// ---------------------------------------------------------------------------
// All seven instructions in one script
// ---------------------------------------------------------------------------

#[test]
fn all_instructions_round_trip() {
    let s = script(vec![
        Instruction::PreLoaded(vec![atom("erlang")]),
        Instruction::Progress(Term::Atom(atom("preloaded"))),
        Instruction::Path(vec!["$ROOT/lib".to_string()]),
        Instruction::PrimLoad(vec![atom("kernel")]),
        Instruction::KernelLoadCompleted,
        Instruction::KernelProcess {
            server: atom("application_controller"),
            mfa: ApplyMfa {
                module: atom("kernel"),
                function: atom("start"),
                args: vec![atom_term("normal"), Term::Nil],
            },
        },
        Instruction::Apply(ApplyMfa {
            module: atom("application"),
            function: atom("start_boot"),
            args: vec![atom_term("kernel"), atom_term("permanent")],
        }),
    ]);
    round_trip(&s);
}

// ---------------------------------------------------------------------------
// Empty instructions round-trip
// ---------------------------------------------------------------------------

#[test]
fn empty_instructions_round_trip() {
    let s = script(vec![]);
    round_trip(&s);
}
