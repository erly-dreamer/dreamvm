//! Per-instruction `to_term` tests.
//!
//! Constructs `BootScript` values with each instruction variant, calls
//! `to_term`, and asserts the produced `Term` shape.

use rizer_boot_script::{ApplyMfa, BootScript, Instruction, to_term};
use rizer_etf::Term;
use rizer_symbols::Atom;

fn atom(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).unwrap()
}

fn atom_term(s: &str) -> Term {
    Term::Atom(atom(s))
}

/// Build a script with a single instruction for to_term shape assertions.
fn script_with(name: &str, vsn: &str, inst: Instruction) -> BootScript {
    BootScript {
        name: name.to_string(),
        vsn: vsn.to_string(),
        instructions: vec![inst],
    }
}

// ---------------------------------------------------------------------------
// Top-level shape
// ---------------------------------------------------------------------------

#[test]
fn to_term_produces_3_tuple_with_script_tag() {
    let script = BootScript {
        name: "Erlang/OTP".to_string(),
        vsn: "27".to_string(),
        instructions: vec![],
    };
    let term = to_term(&script);

    match term {
        Term::Tuple(ref elems) => {
            assert_eq!(elems.len(), 3);
            assert!(matches!(&elems[0], Term::Atom(a) if a.as_str() == "script"));
        }
        other => panic!("expected Tuple, got {:?}", other),
    }
}

#[test]
fn to_term_identifier_is_2_tuple_of_strings() {
    let script = BootScript {
        name: "Test".to_string(),
        vsn: "1.2.3".to_string(),
        instructions: vec![],
    };
    let term = to_term(&script);

    let id = match term {
        Term::Tuple(elems) => elems.into_iter().nth(1).unwrap(),
        other => panic!("expected Tuple, got {:?}", other),
    };

    match id {
        Term::Tuple(ref elems) => {
            assert_eq!(elems.len(), 2);
        }
        other => panic!("expected id Tuple, got {:?}", other),
    }
}

// ---------------------------------------------------------------------------
// Per-instruction shape
// ---------------------------------------------------------------------------

#[test]
fn to_term_preloaded() {
    let script = script_with(
        "t",
        "1",
        Instruction::PreLoaded(vec![atom("erlang"), atom("erts_internal")]),
    );
    let term = to_term(&script);
    let insts = extract_instructions(term);
    assert_eq!(insts.len(), 1);

    match &insts[0] {
        Term::Tuple(elems) => {
            assert!(matches!(&elems[0], Term::Atom(a) if a.as_str() == "preLoaded"));
            assert_eq!(elems.len(), 2);
        }
        other => panic!("expected Tuple, got {:?}", other),
    }
}

#[test]
fn to_term_progress() {
    let script = script_with("t", "1", Instruction::Progress(atom_term("preloaded")));
    let term = to_term(&script);
    let insts = extract_instructions(term);

    match &insts[0] {
        Term::Tuple(elems) => {
            assert!(matches!(&elems[0], Term::Atom(a) if a.as_str() == "progress"));
            assert!(matches!(&elems[1], Term::Atom(a) if a.as_str() == "preloaded"));
        }
        other => panic!("expected Tuple, got {:?}", other),
    }
}

#[test]
fn to_term_path() {
    let script = script_with(
        "t",
        "1",
        Instruction::Path(vec!["$ROOT/lib/kernel/ebin".to_string()]),
    );
    let term = to_term(&script);
    let insts = extract_instructions(term);

    match &insts[0] {
        Term::Tuple(elems) => {
            assert!(matches!(&elems[0], Term::Atom(a) if a.as_str() == "path"));
            // Path entries are encoded as string terms (list or Nil).
            assert!(matches!(&elems[1], Term::List { .. }));
        }
        other => panic!("expected Tuple, got {:?}", other),
    }
}

#[test]
fn to_term_prim_load() {
    let script = script_with(
        "t",
        "1",
        Instruction::PrimLoad(vec![atom("kernel"), atom("stdlib")]),
    );
    let term = to_term(&script);
    let insts = extract_instructions(term);

    match &insts[0] {
        Term::Tuple(elems) => {
            assert!(matches!(&elems[0], Term::Atom(a) if a.as_str() == "primLoad"));
            assert_eq!(elems.len(), 2);
        }
        other => panic!("expected Tuple, got {:?}", other),
    }
}

#[test]
fn to_term_kernel_load_completed() {
    let script = script_with("t", "1", Instruction::KernelLoadCompleted);
    let term = to_term(&script);
    let insts = extract_instructions(term);

    match &insts[0] {
        Term::Tuple(elems) => {
            assert_eq!(elems.len(), 1);
            assert!(matches!(&elems[0], Term::Atom(a) if a.as_str() == "kernel_load_completed"));
        }
        other => panic!("expected Tuple, got {:?}", other),
    }
}

#[test]
fn to_term_kernel_process() {
    let script = script_with(
        "t",
        "1",
        Instruction::KernelProcess {
            server: atom("application_controller"),
            mfa: ApplyMfa {
                module: atom("kernel"),
                function: atom("start"),
                args: vec![atom_term("normal"), Term::Nil],
            },
        },
    );
    let term = to_term(&script);
    let insts = extract_instructions(term);

    match &insts[0] {
        Term::Tuple(elems) => {
            assert_eq!(elems.len(), 3);
            assert!(matches!(&elems[0], Term::Atom(a) if a.as_str() == "kernelProcess"));
            assert!(matches!(&elems[1], Term::Atom(a) if a.as_str() == "application_controller"));
            // MFA is a 3-tuple.
            assert!(matches!(&elems[2], Term::Tuple(inner) if inner.len() == 3));
        }
        other => panic!("expected Tuple, got {:?}", other),
    }
}

#[test]
fn to_term_apply() {
    let script = script_with(
        "t",
        "1",
        Instruction::Apply(ApplyMfa {
            module: atom("application"),
            function: atom("start_boot"),
            args: vec![atom_term("kernel"), atom_term("permanent")],
        }),
    );
    let term = to_term(&script);
    let insts = extract_instructions(term);

    match &insts[0] {
        Term::Tuple(elems) => {
            assert_eq!(elems.len(), 2);
            assert!(matches!(&elems[0], Term::Atom(a) if a.as_str() == "apply"));
            assert!(matches!(&elems[1], Term::Tuple(inner) if inner.len() == 3));
        }
        other => panic!("expected Tuple, got {:?}", other),
    }
}

// ---------------------------------------------------------------------------
// Empty path / empty module list
// ---------------------------------------------------------------------------

#[test]
fn to_term_empty_prim_load_produces_nil() {
    let script = script_with("t", "1", Instruction::PrimLoad(vec![]));
    let term = to_term(&script);
    let insts = extract_instructions(term);

    match &insts[0] {
        Term::Tuple(elems) => {
            assert!(matches!(&elems[1], Term::Nil));
        }
        other => panic!("expected Tuple, got {:?}", other),
    }
}

// ---------------------------------------------------------------------------
// encode_bytes produces non-empty bytes starting with ETF version byte
// ---------------------------------------------------------------------------

#[test]
fn encode_bytes_starts_with_etf_version() {
    let script = BootScript {
        name: "t".to_string(),
        vsn: "1".to_string(),
        instructions: vec![],
    };
    let bytes = rizer_boot_script::encode_bytes(&script);
    assert!(!bytes.is_empty());
    assert_eq!(bytes[0], 131, "ETF version byte must be 131");
}

// ---------------------------------------------------------------------------
// Helper
// ---------------------------------------------------------------------------

fn extract_instructions(term: Term) -> Vec<Term> {
    match term {
        Term::Tuple(elems) => {
            let insts_term = elems.into_iter().nth(2).unwrap();
            match insts_term {
                Term::Nil => vec![],
                Term::List { elements, .. } => elements,
                other => panic!("expected List or Nil, got {:?}", other),
            }
        }
        other => panic!("expected Tuple, got {:?}", other),
    }
}
