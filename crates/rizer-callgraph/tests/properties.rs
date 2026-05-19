//! Property tests for rizer-callgraph.
//!
//! Asserts the structural invariants the scope doc commits to:
//! every defined function appears in the graph; reachable_from is a
//! superset of direct_callees; reverse_reachable_from is a superset
//! of direct_callers.

use std::collections::BTreeSet;

use proptest::prelude::*;
use rizer_callgraph::{build, build_program};
use rizer_core_erlang::{Anno, CApply, CCall, CLiteral, CVar, Cerl, FunctionName, Module, VarName};
use rizer_etf::Term;
use rizer_symbols::{Atom, FunctionRef, ModuleRef};

fn arb_atom_letter() -> impl Strategy<Value = String> {
    "[a-z][a-z0-9_]{0,5}".prop_map(|s| s.to_string())
}

fn atom(s: &str) -> Atom {
    s.parse().expect("atom")
}

fn lit_atom(s: &str) -> Cerl {
    Cerl::Literal(CLiteral {
        anno: Anno::default(),
        val: Term::Atom(atom(s)),
    })
}

fn var_fname(name: &str, arity: u32) -> Cerl {
    Cerl::Var(CVar {
        anno: Anno::default(),
        name: VarName::FunctionName(FunctionName {
            name: atom(name),
            arity,
        }),
    })
}

/// Generate a small synthetic single-module call graph.
///
/// Each module defines N=1..=5 functions named `f0/0..fN/0`. For each
/// function body we sprinkle in some local Apply calls (always to other
/// locally-defined functions) and optionally a remote `Cerl::Call` to
/// the fixed target `erlang:id/1`. The result has known local and remote
/// edge sets the property tests can verify against.
///
/// Returns `(module, local_edges, remote_caller_indices)` where
/// `local_edges` is the set of `(i, j)` pairs meaning `fi` locally calls
/// `fj`, and `remote_caller_indices` is the set of `i` values for which
/// `fi` body contains the remote call to `erlang:id/1`.
fn arb_module() -> impl Strategy<Value = (Module, BTreeSet<(usize, usize)>, BTreeSet<usize>)> {
    (1usize..=5, arb_atom_letter()).prop_flat_map(|(n_funs, mod_name)| {
        // edge_flags: n_funs * n_funs adjacency bitmap for local calls.
        // remote_flags: n_funs booleans -- whether fi also makes a remote call.
        let total = n_funs * n_funs + n_funs;
        proptest::collection::vec(any::<bool>(), total).prop_map(move |flags| {
            let edge_flags = &flags[..n_funs * n_funs];
            let remote_flags = &flags[n_funs * n_funs..];

            let mut defs: Vec<(FunctionName, Cerl)> = Vec::new();
            let mut expected_local: BTreeSet<(usize, usize)> = BTreeSet::new();
            let mut expected_remote_callers: BTreeSet<usize> = BTreeSet::new();

            for i in 0..n_funs {
                let mut body_seq: Vec<Cerl> = Vec::new();

                // Local Apply calls.
                for j in 0..n_funs {
                    if edge_flags[i * n_funs + j] {
                        body_seq.push(Cerl::Apply(CApply {
                            anno: Anno::default(),
                            op: Box::new(var_fname(&format!("f{j}"), 0)),
                            args: Vec::new(),
                        }));
                        expected_local.insert((i, j));
                    }
                }

                // Remote Call to erlang:id/1 (literal module and name atoms).
                if remote_flags[i] {
                    body_seq.push(Cerl::Call(CCall {
                        anno: Anno::default(),
                        module: Box::new(lit_atom("erlang")),
                        name: Box::new(lit_atom("id")),
                        args: vec![lit_atom("ok")],
                    }));
                    expected_remote_callers.insert(i);
                }

                let body = if body_seq.is_empty() {
                    lit_atom("ok")
                } else if body_seq.len() == 1 {
                    body_seq.pop().expect("len 1")
                } else {
                    // Wrap in nested CSeq nodes to keep all calls.
                    body_seq
                        .into_iter()
                        .reduce(|a, b| {
                            Cerl::Seq(rizer_core_erlang::CSeq {
                                anno: Anno::default(),
                                arg: Box::new(a),
                                body: Box::new(b),
                            })
                        })
                        .expect("at least one")
                };
                defs.push((
                    FunctionName {
                        name: atom(&format!("f{i}")),
                        arity: 0,
                    },
                    body,
                ));
            }
            let module = Module {
                anno: Anno::default(),
                name: atom(&mod_name),
                exports: defs.iter().map(|(f, _)| f.clone()).collect(),
                attrs: Vec::new(),
                defs,
            };
            (module, expected_local, expected_remote_callers)
        })
    })
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 64, ..ProptestConfig::default() })]

    /// Every function in `Module.defs` appears in `defined`.
    #[test]
    fn every_def_appears_in_defined((module, _, _) in arb_module()) {
        let graph = build(&module);
        for (fname, _) in &module.defs {
            let arity_u8 = u8::try_from(fname.arity).expect("test arities fit");
            let fref = rizer_symbols::FunctionRef::new(
                ModuleRef::Erlang(module.name.clone()),
                fname.name.clone(),
                arity_u8,
            );
            prop_assert!(
                graph.defined.contains(&fref),
                "{fref:?} missing from defined set",
            );
        }
    }

    /// `reachable_from` is a superset of `direct_callees`.
    #[test]
    fn reachable_superset_of_direct((module, _, _) in arb_module()) {
        let pg = build_program(vec![module]).unwrap();
        for caller in pg.all_defined().cloned().collect::<Vec<_>>() {
            let direct: BTreeSet<_> =
                pg.direct_callees(&caller).cloned().collect();
            let reachable: BTreeSet<_> =
                pg.reachable_from(&caller).into_iter().collect();
            for c in &direct {
                prop_assert!(
                    reachable.contains(c),
                    "direct callee {c:?} of {caller:?} missing from reachable set",
                );
            }
        }
    }

    /// `reverse_reachable_from` is a superset of `direct_callers`.
    #[test]
    fn reverse_reachable_superset_of_direct_callers((module, _, _) in arb_module()) {
        let pg = build_program(vec![module]).unwrap();
        for callee in pg.all_defined().cloned().collect::<Vec<_>>() {
            let direct: BTreeSet<_> =
                pg.direct_callers(&callee).cloned().collect();
            let reverse: BTreeSet<_> =
                pg.reverse_reachable_from(&callee).into_iter().collect();
            for c in &direct {
                prop_assert!(
                    reverse.contains(c),
                    "direct caller {c:?} of {callee:?} missing from reverse-reachable set",
                );
            }
        }
    }

    /// Generated local edges match the expected edge set exactly.
    #[test]
    fn local_edges_match_generator((module, expected_local, _) in arb_module()) {
        let graph = build(&module);
        let mut actual: BTreeSet<(usize, usize)> = BTreeSet::new();
        for (caller, targets) in &graph.local_calls {
            let i: usize = caller.name().as_str()[1..].parse().expect("f<i>");
            for t in targets {
                let j: usize = t.name().as_str()[1..].parse().expect("f<j>");
                actual.insert((i, j));
            }
        }
        prop_assert_eq!(actual, expected_local);
    }

    /// Generated remote edges match the expected edge set exactly.
    ///
    /// Exercises the `Cerl::Call` classification path (`classify_call`)
    /// including literal-atom module and name extraction and arity-to-u8
    /// conversion.
    #[test]
    fn remote_edges_match_generator((module, _, expected_remote_callers) in arb_module()) {
        let graph = build(&module);
        let remote_target = FunctionRef::new(
            ModuleRef::Erlang(atom("erlang")),
            atom("id"),
            1u8,
        );
        // For each expected remote caller fi, verify the remote edge exists.
        for i in &expected_remote_callers {
            let fi = FunctionRef::new(
                ModuleRef::Erlang(module.name.clone()),
                atom(&format!("f{i}")),
                0u8,
            );
            let targets = graph.remote_calls.get(&fi);
            prop_assert!(
                targets.map_or(false, |t| t.contains(&remote_target)),
                "f{i} expected remote edge to erlang:id/1 but remote_calls={targets:?}",
            );
        }
        // Functions NOT in the expected set must have no remote edge to erlang:id/1.
        for i in 0..module.defs.len() {
            if expected_remote_callers.contains(&i) {
                continue;
            }
            let fi = FunctionRef::new(
                ModuleRef::Erlang(module.name.clone()),
                atom(&format!("f{i}")),
                0u8,
            );
            let targets = graph.remote_calls.get(&fi);
            prop_assert!(
                targets.map_or(true, |t| !t.contains(&remote_target)),
                "f{i} unexpected remote edge to erlang:id/1",
            );
        }
    }
}
