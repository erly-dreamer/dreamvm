// Unit tests for the Pass trait + run_passes runner.

use erly_symbols::Atom;
use erly_syntax::erl_ast::{Anno, Clause, Expr, Form, Module};
use erly_syntax::erl_rewrite::{Pass, RewriteError, run_passes};

// ---------------------------------------------------------------------------
// Helper passes
// ---------------------------------------------------------------------------

struct Noop;
impl Pass for Noop {
    fn name(&self) -> &'static str {
        "noop"
    }
    fn run(&self, m: Module) -> Result<Module, RewriteError> {
        Ok(m)
    }
}

struct PrependAtom {
    atom: &'static str,
}
impl Pass for PrependAtom {
    fn name(&self) -> &'static str {
        "PrependAtom"
    }
    fn run(&self, mut m: Module) -> Result<Module, RewriteError> {
        for form in &mut m.forms {
            if let Form::Function { clauses, .. } = form {
                for clause in clauses.iter_mut() {
                    clause.body.insert(
                        0,
                        Expr::Atom {
                            value: self.atom.parse::<Atom>().unwrap(),
                            anno: Anno::new(0),
                        },
                    );
                }
            }
        }
        Ok(m)
    }
}

struct AlwaysFail;
impl Pass for AlwaysFail {
    fn name(&self) -> &'static str {
        "AlwaysFail"
    }
    fn run(&self, _m: Module) -> Result<Module, RewriteError> {
        Err(RewriteError::InvariantViolation {
            pass: "AlwaysFail",
            reason: "intentional failure".to_owned(),
        })
    }
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn empty_module() -> Module {
    Module {
        name: "m".parse::<Atom>().unwrap(),
        forms: vec![Form::Function {
            name: "f".parse::<Atom>().unwrap(),
            arity: 0,
            clauses: vec![Clause {
                patterns: vec![],
                guards: vec![],
                body: vec![Expr::Atom {
                    value: "ok".parse::<Atom>().unwrap(),
                    anno: Anno::new(1),
                }],
                anno: Anno::new(1),
            }],
            anno: Anno::new(1),
        }],
    }
}

fn first_body_len(module: &Module) -> usize {
    match &module.forms[0] {
        Form::Function { clauses, .. } => clauses[0].body.len(),
        _ => panic!("expected Function"),
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[test]
fn empty_pass_list_returns_module_unchanged() {
    let module = empty_module();
    let result = run_passes(module.clone(), &[]).unwrap();
    assert_eq!(module, result);
}

#[test]
fn single_noop_returns_module_unchanged() {
    let module = empty_module();
    let result = run_passes(module.clone(), &[&Noop]).unwrap();
    assert_eq!(module, result);
}

#[test]
fn passes_applied_in_order() {
    // PrependAtom("first") then PrependAtom("second"):
    // body becomes [second, first, ok] (second is prepended last but first in body).
    let first = PrependAtom { atom: "first" };
    let second = PrependAtom { atom: "second" };
    let module = empty_module();
    let result = run_passes(module, &[&first, &second]).unwrap();
    assert_eq!(first_body_len(&result), 3);
    // After first: [first, ok]. After second: [second, first, ok].
    match &result.forms[0] {
        Form::Function { clauses, .. } => {
            assert!(
                matches!(&clauses[0].body[0], Expr::Atom { value, .. } if value.as_str() == "second")
            );
            assert!(
                matches!(&clauses[0].body[1], Expr::Atom { value, .. } if value.as_str() == "first")
            );
        }
        _ => panic!(),
    }
}

#[test]
fn error_short_circuits_pipeline() {
    let first = PrependAtom { atom: "first" };
    let fail = AlwaysFail;
    let second = PrependAtom { atom: "second" };
    // After first: [first, ok]. AlwaysFail returns Err. Second is never run.
    let module = empty_module();
    let result = run_passes(module, &[&first, &fail, &second]);
    assert!(result.is_err(), "pipeline should short-circuit on error");
    match result.unwrap_err() {
        RewriteError::InvariantViolation { pass, .. } => {
            assert_eq!(pass, "AlwaysFail");
        }
        other => panic!("expected InvariantViolation, got {other:?}"),
    }
}

#[test]
fn pass_name_is_accessible() {
    let p = Noop;
    assert_eq!(p.name(), "noop");
}

#[test]
fn rewrite_error_display_contains_pass_name() {
    let e = RewriteError::InvariantViolation {
        pass: "MyPass",
        reason: "something broke".to_owned(),
    };
    let s = format!("{e}");
    assert!(s.contains("MyPass"), "error display must contain pass name");
    assert!(s.contains("something broke"));
}

#[test]
fn unsupported_construct_error_carries_anno() {
    let anno = Anno::new(42);
    let e = RewriteError::UnsupportedConstruct {
        pass: "TestPass",
        anno: anno.clone(),
        kind: "weird_node",
    };
    let s = format!("{e}");
    assert!(s.contains("42"), "error display should include line number");
    assert!(s.contains("weird_node"));
}

#[test]
fn ambiguous_site_error_carries_anno() {
    let anno = Anno::new(7);
    let e = RewriteError::AmbiguousSite {
        pass: "TestPass",
        anno: anno.clone(),
        reason: "clause index out of range".to_owned(),
    };
    let s = format!("{e}");
    assert!(s.contains("7"));
    assert!(s.contains("clause index out of range"));
}
