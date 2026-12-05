//! Per-instruction `to_term` tests.
//!
//! Constructs `BootScript` values with each instruction variant, calls
//! `to_term`, and asserts the produced `Term` shape.

use erly_etf::Term;
use erly_release::boot_script::{ApplyMfa, BootScript, Instruction, to_term};
use erly_symbols::Atom;

fn atom_term(s: &str) -> Term {
    Term::Atom(Atom::known(s))
}

/// The exact term shape `encode_string` produces: codepoints <= 255 as
/// `SmallInteger`, larger codepoints as `Integer`, empty as `Nil`.
fn string_term(s: &str) -> Term {
    if s.is_empty() {
        return Term::Nil;
    }
    let elements: Vec<Term> = s
        .chars()
        .map(|c| {
            let cp = c as u32;
            if cp <= 255 {
                Term::SmallInteger(cp as u8)
            } else {
                Term::Integer(cp as i32)
            }
        })
        .collect();
    Term::List {
        elements,
        tail: Box::new(Term::Nil),
    }
}

fn list_term(elements: Vec<Term>) -> Term {
    if elements.is_empty() {
        Term::Nil
    } else {
        Term::List {
            elements,
            tail: Box::new(Term::Nil),
        }
    }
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
    let mut term = to_term(&script);

    let id = match &mut term {
        Term::Tuple(elems) => elems.remove(1),
        other => panic!("expected Tuple, got {:?}", other),
    };

    match id {
        Term::Tuple(ref elems) => {
            assert_eq!(elems.len(), 2);
            assert_eq!(&elems[0], &string_term("Test"), "name slot");
            assert_eq!(&elems[1], &string_term("1.2.3"), "vsn slot");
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
        Instruction::PreLoaded(vec![Atom::known("erlang"), Atom::known("erts_internal")]),
    );
    let term = to_term(&script);
    let insts = extract_instructions(term);
    assert_eq!(insts.len(), 1);

    match &insts[0] {
        Term::Tuple(elems) => {
            assert!(matches!(&elems[0], Term::Atom(a) if a.as_str() == "preLoaded"));
            assert_eq!(elems.len(), 2);
            assert_eq!(
                &elems[1],
                &list_term(vec![atom_term("erlang"), atom_term("erts_internal")]),
                "module list payload"
            );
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
            assert_eq!(elems.len(), 2);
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
            assert_eq!(elems.len(), 2);
            // Path entries are encoded as a list of string terms (or Nil).
            assert_eq!(
                &elems[1],
                &list_term(vec![string_term("$ROOT/lib/kernel/ebin")]),
                "encoded path list"
            );
        }
        other => panic!("expected Tuple, got {:?}", other),
    }
}

#[test]
fn to_term_prim_load() {
    let script = script_with(
        "t",
        "1",
        Instruction::PrimLoad(vec![Atom::known("kernel"), Atom::known("stdlib")]),
    );
    let term = to_term(&script);
    let insts = extract_instructions(term);

    match &insts[0] {
        Term::Tuple(elems) => {
            assert!(matches!(&elems[0], Term::Atom(a) if a.as_str() == "primLoad"));
            assert_eq!(elems.len(), 2);
            assert_eq!(
                &elems[1],
                &list_term(vec![atom_term("kernel"), atom_term("stdlib")]),
                "module list payload"
            );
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
            server: Atom::known("application_controller"),
            mfa: ApplyMfa {
                module: Atom::known("kernel"),
                function: Atom::known("start"),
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
            // MFA: {kernel, start, [normal, nil]} as a 3-tuple of exact terms.
            assert_eq!(
                &elems[2],
                &Term::Tuple(vec![
                    atom_term("kernel"),
                    atom_term("start"),
                    list_term(vec![atom_term("normal"), Term::Nil]),
                ])
            );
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
            module: Atom::known("application"),
            function: Atom::known("start_boot"),
            args: vec![atom_term("kernel"), atom_term("permanent")],
        }),
    );
    let term = to_term(&script);
    let insts = extract_instructions(term);

    match &insts[0] {
        Term::Tuple(elems) => {
            assert_eq!(elems.len(), 2);
            assert!(matches!(&elems[0], Term::Atom(a) if a.as_str() == "apply"));
            assert_eq!(
                &elems[1],
                &Term::Tuple(vec![
                    atom_term("application"),
                    atom_term("start_boot"),
                    list_term(vec![atom_term("kernel"), atom_term("permanent")]),
                ])
            );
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
            assert!(matches!(&elems[0], Term::Atom(a) if a.as_str() == "primLoad"));
            assert_eq!(&elems[1], &Term::Nil);
        }
        other => panic!("expected Tuple, got {:?}", other),
    }
}

#[test]
fn to_term_empty_path_produces_nil() {
    let script = script_with("t", "1", Instruction::Path(vec![]));
    let term = to_term(&script);
    let insts = extract_instructions(term);

    match &insts[0] {
        Term::Tuple(elems) => {
            assert!(matches!(&elems[0], Term::Atom(a) if a.as_str() == "path"));
            assert_eq!(elems.len(), 2);
            assert_eq!(&elems[1], &Term::Nil, "empty path list encodes as Nil");
        }
        other => panic!("expected Tuple, got {:?}", other),
    }
}

#[test]
fn to_term_empty_preloaded_produces_nil() {
    let script = script_with("t", "1", Instruction::PreLoaded(vec![]));
    let term = to_term(&script);
    let insts = extract_instructions(term);

    match &insts[0] {
        Term::Tuple(elems) => {
            assert!(matches!(&elems[0], Term::Atom(a) if a.as_str() == "preLoaded"));
            assert_eq!(&elems[1], &Term::Nil);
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
    let bytes = erly_release::boot_script::encode_bytes(&script);
    assert!(!bytes.is_empty());
    assert_eq!(bytes[0], 131, "ETF version byte must be 131");
}

// ---------------------------------------------------------------------------
// Helper
// ---------------------------------------------------------------------------

fn extract_instructions(mut term: Term) -> Vec<Term> {
    match &mut term {
        Term::Tuple(elems) => {
            let mut insts_term = elems.remove(2);
            match &mut insts_term {
                Term::Nil => vec![],
                Term::List { elements, tail } => {
                    // The instruction list must be proper; establish that
                    // before handing the elements to the caller.
                    assert!(
                        matches!(tail.as_ref(), Term::Nil),
                        "instruction list must be a proper list, tail: {:?}",
                        tail
                    );
                    std::mem::take(elements)
                }
                other => panic!("expected List or Nil, got {:?}", other),
            }
        }
        other => panic!("expected Tuple, got {:?}", other),
    }
}
