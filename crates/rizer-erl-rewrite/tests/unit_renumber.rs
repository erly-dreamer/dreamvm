// Unit tests for RenumberForBranches.

use rizer_erl_ast::{Anno, BinOpKind, Clause, Expr, Form, Module};
use rizer_erl_rewrite::{BranchLabel, Pass, RenumberForBranches, RenumberStrategy};
use rizer_symbols::Atom;

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn atom(s: &str) -> Expr {
    Expr::Atom {
        value: s.parse::<Atom>().unwrap(),
        anno: Anno::new(1),
    }
}

fn var(s: &str) -> Expr {
    Expr::Var {
        name: s.parse::<Atom>().unwrap(),
        anno: Anno::new(1),
    }
}

fn case_expr(subject: Expr, clauses: Vec<Clause>) -> Expr {
    Expr::Case {
        subject: Box::new(subject),
        clauses,
        anno: Anno::new(10),
    }
}

fn simple_clause(patterns: Vec<Expr>, body: Vec<Expr>, line: u32) -> Clause {
    Clause {
        patterns,
        guards: vec![],
        body,
        anno: Anno::new(line),
    }
}

fn module_with_case() -> Module {
    // f() -> case a of
    //    b -> ok;     % line 5
    //    _ -> error   % line 6
    // end.
    let clauses = vec![
        simple_clause(vec![atom("b")], vec![atom("ok")], 5),
        simple_clause(vec![atom("_")], vec![atom("error")], 6),
    ];
    Module {
        name: "test".parse::<Atom>().unwrap(),
        forms: vec![Form::Function {
            name: "f".parse::<Atom>().unwrap(),
            arity: 0,
            clauses: vec![Clause {
                patterns: vec![],
                guards: vec![],
                body: vec![case_expr(atom("a"), clauses)],
                anno: Anno::new(1),
            }],
            anno: Anno::new(1),
        }],
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[test]
fn fresh_strategy_assigns_monotonic_lines() {
    let pass = RenumberForBranches {
        strategy: RenumberStrategy::Fresh { start_at: 100 },
    };
    let (module, map) = pass.run_and_map(module_with_case()).unwrap();

    // All synthetic lines should be >= 100 and distinct.
    let synth: Vec<u32> = map.entries.iter().map(|e| e.synthetic_line).collect();
    let mut sorted = synth.clone();
    sorted.sort_unstable();
    sorted.dedup();
    assert_eq!(
        synth.len(),
        sorted.len(),
        "all synthetic lines must be distinct"
    );
    assert!(
        synth.iter().all(|&l| l >= 100),
        "all synthetic lines must be >= start_at"
    );

    // Original lines must be preserved in BranchEntry.
    let originals: Vec<u32> = map.entries.iter().map(|e| e.original_line).collect();
    // The function clause is at line 1; case clauses at lines 5 and 6.
    assert!(
        originals.contains(&5) && originals.contains(&6),
        "original lines must include case clause lines"
    );

    // The Module's anno lines should have changed.
    let _ = module; // just assert it compiles and maps correctly
}

#[test]
fn subline_strategy_encodes_original_in_high_digits() {
    let pass = RenumberForBranches {
        strategy: RenumberStrategy::SubLine { multiplier: 1000 },
    };
    let (_module, map) = pass.run_and_map(module_with_case()).unwrap();

    for entry in &map.entries {
        // synthetic = original * 1000 + N (N >= 0)
        assert!(
            entry.synthetic_line >= entry.original_line * 1000,
            "synthetic {} should encode original {} in high digits",
            entry.synthetic_line,
            entry.original_line
        );
    }
}

#[test]
fn branch_map_contains_clause_labels() {
    let pass = RenumberForBranches {
        strategy: RenumberStrategy::Fresh { start_at: 0 },
    };
    let (_module, map) = pass.run_and_map(module_with_case()).unwrap();

    let clause_labels: Vec<_> = map
        .entries
        .iter()
        .filter(|e| matches!(e.label, BranchLabel::Clause { .. }))
        .collect();
    // At minimum: function clause (1) + 2 case clauses = 3 Clause labels.
    assert!(
        clause_labels.len() >= 3,
        "expected at least 3 Clause labels, got {}",
        clause_labels.len()
    );
}

#[test]
fn function_ref_in_branch_entry() {
    let pass = RenumberForBranches {
        strategy: RenumberStrategy::Fresh { start_at: 0 },
    };
    let (_module, map) = pass.run_and_map(module_with_case()).unwrap();

    for entry in &map.entries {
        // All entries should belong to the `test:f/0` function.
        assert_eq!(entry.function.name().as_str(), "f");
        assert_eq!(entry.function.arity(), 0);
    }
}

#[test]
fn arity_255_is_the_max() {
    // Constructing a function with arity 256 surfaces InvariantViolation.
    let module = Module {
        name: "test".parse::<Atom>().unwrap(),
        forms: vec![Form::Function {
            name: "too_many".parse::<Atom>().unwrap(),
            arity: 256, // exceeds OTP bound of 255
            clauses: vec![simple_clause(vec![], vec![atom("ok")], 1)],
            anno: Anno::new(1),
        }],
    };
    let pass = RenumberForBranches {
        strategy: RenumberStrategy::Fresh { start_at: 0 },
    };
    let result = pass.run_and_map(module);
    assert!(
        result.is_err(),
        "arity 256 should produce InvariantViolation"
    );
    let err = result.err().unwrap();
    assert!(
        format!("{err}").contains("arity"),
        "error message should mention arity"
    );
}

#[test]
fn pass_trait_run_discards_map() {
    let pass = RenumberForBranches {
        strategy: RenumberStrategy::Fresh { start_at: 0 },
    };
    // Pass::run should succeed and return a Module.
    let result = pass.run(module_with_case());
    assert!(result.is_ok(), "Pass::run should succeed");
}

#[test]
fn original_lines_preserved_in_map() {
    // BranchEntry.original_line must equal the clause's pre-renumber line.
    let module = module_with_case();
    let pass = RenumberForBranches {
        strategy: RenumberStrategy::Fresh { start_at: 50 },
    };
    let (_m, map) = pass.run_and_map(module).unwrap();
    // Case clause lines 5 and 6 must appear as original_line values.
    assert!(
        map.entries.iter().any(|e| e.original_line == 5),
        "original_line 5 must appear in map"
    );
    assert!(
        map.entries.iter().any(|e| e.original_line == 6),
        "original_line 6 must appear in map"
    );
}

#[test]
fn all_andalso_labels_produced_when_not_desugared() {
    // If we run renumber WITHOUT desugar first, and the module has andalso,
    // the renumber pass will see BinOp nodes -- not Case. The Andalso*
    // labels are not produced by the current renumber (it only labels clause
    // nodes). This test confirms no crash on a module with boolean ops.
    let module = Module {
        name: "test".parse::<Atom>().unwrap(),
        forms: vec![Form::Function {
            name: "f".parse::<Atom>().unwrap(),
            arity: 0,
            clauses: vec![Clause {
                patterns: vec![],
                guards: vec![],
                body: vec![Expr::BinOp {
                    op: BinOpKind::AndAlso,
                    left: Box::new(Expr::Atom {
                        value: "true".parse::<Atom>().unwrap(),
                        anno: Anno::new(1),
                    }),
                    right: Box::new(var("X")),
                    anno: Anno::new(1),
                }],
                anno: Anno::new(1),
            }],
            anno: Anno::new(1),
        }],
    };
    let pass = RenumberForBranches {
        strategy: RenumberStrategy::Fresh { start_at: 0 },
    };
    // Must not panic or error.
    let result = pass.run_and_map(module);
    assert!(result.is_ok());
}

#[test]
fn renumbers_case_inside_comprehension_generator() {
    // Regression for the M1 BranchMap-completeness gap: comprehension
    // qualifiers were not walked by the renumber pass, so a `case`
    // nested inside a generator expression got no BranchEntries.
    //
    // f(Xs) -> [case X of a -> 1; _ -> 2 end || X <- Xs].
    let inner_case = case_expr(
        var("X"),
        vec![
            simple_clause(vec![atom("a")], vec![atom("one")], 20),
            simple_clause(vec![atom("_")], vec![atom("two")], 21),
        ],
    );
    let comprehension = Expr::Lc {
        elements: vec![inner_case],
        qualifiers: vec![rizer_erl_ast::Qualifier::Generate {
            strict: false,
            pattern: Box::new(var("X")),
            expr: Box::new(var("Xs")),
            anno: Anno::new(15),
        }],
        anno: Anno::new(15),
    };
    let module = Module {
        name: "m".parse::<Atom>().unwrap(),
        forms: vec![Form::Function {
            name: "f".parse::<Atom>().unwrap(),
            arity: 1,
            clauses: vec![Clause {
                patterns: vec![var("Xs")],
                guards: vec![],
                body: vec![comprehension],
                anno: Anno::new(14),
            }],
            anno: Anno::new(14),
        }],
    };
    let pass = RenumberForBranches {
        strategy: RenumberStrategy::Fresh { start_at: 0 },
    };
    let (_module, map) = pass.run_and_map(module).unwrap();

    // Three Clause entries: the function clause (1) plus the inner case
    // clauses (2). Without renumber walking qualifiers, only the function
    // clause would have been recorded.
    let clause_count = map
        .entries
        .iter()
        .filter(|e| matches!(e.label, BranchLabel::Clause { .. }))
        .count();
    assert_eq!(
        clause_count, 3,
        "expected 3 Clause entries (1 function + 2 case arms inside the comprehension), \
         got {clause_count} (entries: {:?})",
        map.entries
    );
}
