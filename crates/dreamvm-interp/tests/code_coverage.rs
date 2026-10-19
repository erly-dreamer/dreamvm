//! `code` coverage substrate integration tests.
//!
//! Validates OTP 27+ native code coverage substrate:
//! - `code:coverage_support/0`
//! - `code:get_coverage_mode/0`
//! - `code:get_coverage_mode/1`
//! - `code:set_coverage_mode/1`
//! - `code:get_coverage/2`
//! - `code:reset_coverage/1`

#[path = "support/portable_terms.rs"]
mod portable_terms;
use portable_terms::*;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_error::Class;
use dreamvm_sched::{RunResult, Scheduler, SpawnOpts};
use dreamvm_term::CoverageMode;
use erly_etf::Term;
use std::sync::Arc;

fn atom(name: &str) -> Term {
    Term::Atom(erly_symbols::Atom::from_utf8(name.as_bytes()).unwrap())
}

fn list(items: Vec<Term>) -> Term {
    items
        .into_iter()
        .rev()
        .fold(Term::Nil, |tail, head| cons(head, tail))
}

fn assert_badarg(result: Result<Term, dreamvm_interp::InterpError>) {
    match result {
        Err(dreamvm_interp::InterpError::OwnedUncaughtException(exception)) => {
            let (class, _, reason, _) = exception.into_parts();
            assert_eq!(class, Class::Error);
            assert_eq!(portable(reason), atom("badarg"));
        }
        other => panic!("expected badarg exception, got {other:?}"),
    }
}

struct PersistentRunner {
    sched: Scheduler,
}

impl PersistentRunner {
    fn new(coverage_mode: Option<CoverageMode>) -> Self {
        let _ = dreamvm_bif_lists::selected_stateless_bif_link_anchor();
        let mut bifs = BifTable::new();
        bifs.extend_process_bif_resolver();
        let mut sched =
            Scheduler::new(AtomTable::default(), bifs).expect("qualified test VM clock");
        if let Some(mode) = coverage_mode {
            sched.vm_registries().set_coverage_mode(mode);
        }
        for fixture in [
            "otp/erlang",
            "otp/erts_internal",
            "otp/lists",
            "otp/maps",
            "otp/code",
        ] {
            let bytes = dreamvm_test_fixtures::fixture_bytes(fixture);
            let repr = dreamvm_loader::parse_beam(bytes).expect("parse fixture");
            let module = dreamvm_ir::lower(&repr, sched.arc_environment().bifs.bif_table.as_ref())
                .expect("lower fixture");
            sched
                .activate_portable_module(Arc::new(module))
                .expect("activate fixture");
        }
        Self { sched }
    }

    fn load_fixture(&mut self, name: &str) {
        let bytes = if name.starts_with("otp/") {
            dreamvm_test_fixtures::fixture_bytes(name).to_vec()
        } else {
            std::fs::read(dreamvm_test_fixtures::fixture_path(name)).expect("read fixture")
        };
        let repr = dreamvm_loader::parse_beam(&bytes).expect("parse fixture");
        let module = dreamvm_ir::lower(&repr, self.sched.arc_environment().bifs.bif_table.as_ref())
            .expect("lower fixture");
        self.sched
            .activate_portable_module(Arc::new(module))
            .expect("activate fixture");
    }

    fn load_cover_compiled_line_mode(&mut self) {
        let bytes = std::fs::read(dreamvm_test_fixtures::fixture_path("cover_compiled"))
            .expect("read fixture");
        let mut repr = dreamvm_loader::parse_beam(&bytes).expect("parse fixture");
        if let Some(lt) = repr.line_table.as_mut() {
            lt.flags &= !2; // clear BEAMFILE_FORCE_LINE_COUNTERS, leaving BEAMFILE_EXECUTABLE_LINE
        }
        let module = dreamvm_ir::lower(&repr, self.sched.arc_environment().bifs.bif_table.as_ref())
            .expect("lower fixture");
        self.sched
            .activate_portable_module(Arc::new(module))
            .expect("activate fixture");
    }

    #[allow(clippy::result_large_err)]
    fn call(
        &mut self,
        module: &str,
        function: &str,
        args: &[Term],
    ) -> Result<Term, dreamvm_interp::InterpError> {
        let erlang_atom = self
            .sched
            .atom_table()
            .intern("erlang")
            .expect("intern erlang");
        let erlang_module = self
            .sched
            .acquire_current_dispatch_module(&erlang_atom)
            .expect("erlang module dispatch");
        let apply_atom = self
            .sched
            .atom_table()
            .intern("apply")
            .expect("intern apply");
        let apply_args = vec![atom(module), atom(function), list(args.to_vec())];
        let selected_entry = self
            .sched
            .prepare_selected_direct_entry(apply_atom, &apply_args)
            .expect("prepare apply entry");
        let pid =
            self.sched
                .spawn_activated_module(erlang_module, selected_entry, SpawnOpts::default());
        for _ in 0..100_000 {
            match self.sched.run_one() {
                RunResult::Exited(p, _, value) if p == pid => {
                    return Ok(dreamvm_etf::owned_to_etf(value).expect("export result"));
                }
                RunResult::Exception(p, error) if p == pid => {
                    return Err(error);
                }
                RunResult::Drained => break,
                _ => {}
            }
        }
        panic!("call {module}:{function} did not complete");
    }
}

#[test]
fn coverage_support_returns_true() {
    let mut runner = PersistentRunner::new(None);
    let res = runner.call("code", "coverage_support", &[]);
    assert_eq!(res.expect("coverage_support/0 succeeds"), atom("true"));
}

#[test]
fn get_coverage_mode_default_is_none() {
    let mut runner = PersistentRunner::new(None);

    let res = runner.call("code", "get_coverage_mode", &[]);
    assert_eq!(res.expect("get_coverage_mode/0 succeeds"), atom("none"));

    let res = runner.call("code", "get_coverage_mode", &[atom("lists")]);
    assert_eq!(
        res.expect("get_coverage_mode/1 for lists succeeds"),
        atom("none")
    );
}

#[test]
fn set_coverage_mode_transitions_and_validates() {
    let mut runner = PersistentRunner::new(None);

    // Initial mode is none
    let res = runner.call("code", "get_coverage_mode", &[]);
    assert_eq!(res.expect("get_coverage_mode/0 succeeds"), atom("none"));

    // none -> function
    let res = runner.call("code", "set_coverage_mode", &[atom("function")]);
    assert_eq!(res.expect("set_coverage_mode succeeds"), atom("none"));
    let res = runner.call("code", "get_coverage_mode", &[]);
    assert_eq!(res.expect("get_coverage_mode/0 succeeds"), atom("function"));

    // function -> function_counters
    let res = runner.call("code", "set_coverage_mode", &[atom("function_counters")]);
    assert_eq!(res.expect("set_coverage_mode succeeds"), atom("function"));
    let res = runner.call("code", "get_coverage_mode", &[]);
    assert_eq!(
        res.expect("get_coverage_mode/0 succeeds"),
        atom("function_counters")
    );

    // function_counters -> line
    let res = runner.call("code", "set_coverage_mode", &[atom("line")]);
    assert_eq!(
        res.expect("set_coverage_mode succeeds"),
        atom("function_counters")
    );
    let res = runner.call("code", "get_coverage_mode", &[]);
    assert_eq!(res.expect("get_coverage_mode/0 succeeds"), atom("line"));

    // line -> line_counters
    let res = runner.call("code", "set_coverage_mode", &[atom("line_counters")]);
    assert_eq!(res.expect("set_coverage_mode succeeds"), atom("line"));
    let res = runner.call("code", "get_coverage_mode", &[]);
    assert_eq!(
        res.expect("get_coverage_mode/0 succeeds"),
        atom("line_counters")
    );

    // line_counters -> none
    let res = runner.call("code", "set_coverage_mode", &[atom("none")]);
    assert_eq!(
        res.expect("set_coverage_mode succeeds"),
        atom("line_counters")
    );
    let res = runner.call("code", "get_coverage_mode", &[]);
    assert_eq!(res.expect("get_coverage_mode/0 succeeds"), atom("none"));

    // Invalid mode atom -> badarg
    assert_badarg(runner.call("code", "set_coverage_mode", &[atom("invalid_mode")]));
    assert_badarg(runner.call("code", "set_coverage_mode", &[integer(42)]));
}

#[test]
fn function_coverage_mode_execution_and_reset() {
    let mut runner = PersistentRunner::new(None);

    // Set mode to function
    let res = runner.call("code", "set_coverage_mode", &[atom("function")]);
    assert_eq!(res.expect("set_coverage_mode succeeds"), atom("none"));

    // Load factorial after setting coverage mode
    runner.load_fixture("factorial");

    // Preloaded lists module stays none, but newly loaded factorial gets function
    let res = runner.call("code", "get_coverage_mode", &[atom("lists")]);
    assert_eq!(res.expect("lists mode"), atom("none"));
    let res = runner.call("code", "get_coverage_mode", &[atom("factorial")]);
    assert_eq!(res.expect("factorial mode"), atom("function"));

    // Initial coverage: fact/1 is not covered (false)
    let res = runner.call(
        "code",
        "get_coverage",
        &[atom("function"), atom("factorial")],
    );
    let value = res.expect("get_coverage/2 succeeds");
    let expected_initial = list(vec![Term::Tuple(vec![
        Term::Tuple(vec![atom("fact"), integer(1)]),
        atom("false"),
    ])]);
    assert_eq!(value, expected_initial);

    // Call factorial:fact(5) -> returns 120
    let res = runner.call("factorial", "fact", &[integer(5)]);
    assert_eq!(res.expect("fact(5) succeeds"), integer(120));

    // Coverage after call: fact/1 is covered (true)
    let res = runner.call(
        "code",
        "get_coverage",
        &[atom("function"), atom("factorial")],
    );
    let value = res.expect("get_coverage/2 succeeds");
    let expected_covered = list(vec![Term::Tuple(vec![
        Term::Tuple(vec![atom("fact"), integer(1)]),
        atom("true"),
    ])]);
    assert_eq!(value, expected_covered);

    // Reset coverage
    let res = runner.call("code", "reset_coverage", &[atom("factorial")]);
    assert_eq!(res.expect("reset_coverage succeeds"), atom("ok"));

    // Coverage after reset: fact/1 is false again
    let res = runner.call(
        "code",
        "get_coverage",
        &[atom("function"), atom("factorial")],
    );
    let value = res.expect("get_coverage/2 succeeds");
    assert_eq!(value, expected_initial);
}

#[test]
fn function_counters_coverage_mode() {
    let mut runner = PersistentRunner::new(Some(CoverageMode::FunctionCounters));
    runner.load_fixture("factorial");

    let res = runner.call("code", "get_coverage_mode", &[atom("factorial")]);
    assert_eq!(res.expect("factorial mode"), atom("function_counters"));

    // Initial coverage counter is 0
    let res = runner.call(
        "code",
        "get_coverage",
        &[atom("function"), atom("factorial")],
    );
    let value = res.expect("get_coverage/2 succeeds");
    let expected_zero = list(vec![Term::Tuple(vec![
        Term::Tuple(vec![atom("fact"), integer(1)]),
        integer(0),
    ])]);
    assert_eq!(value, expected_zero);

    // Call fact(3) -> 3, 2, 1, 0 = 4 function calls
    let res = runner.call("factorial", "fact", &[integer(3)]);
    assert_eq!(res.expect("fact(3) succeeds"), integer(6));

    let res = runner.call(
        "code",
        "get_coverage",
        &[atom("function"), atom("factorial")],
    );
    let value = res.expect("get_coverage/2 succeeds");
    let expected_four = list(vec![Term::Tuple(vec![
        Term::Tuple(vec![atom("fact"), integer(1)]),
        integer(4),
    ])]);
    assert_eq!(value, expected_four);

    // Call fact(1) -> 1, 0 = 2 more calls, total 6
    let res = runner.call("factorial", "fact", &[integer(1)]);
    assert_eq!(res.expect("fact(1) succeeds"), integer(1));

    let res = runner.call(
        "code",
        "get_coverage",
        &[atom("function"), atom("factorial")],
    );
    let value = res.expect("get_coverage/2 succeeds");
    let expected_six = list(vec![Term::Tuple(vec![
        Term::Tuple(vec![atom("fact"), integer(1)]),
        integer(6),
    ])]);
    assert_eq!(value, expected_six);

    // Reset counters to 0
    let res = runner.call("code", "reset_coverage", &[atom("factorial")]);
    assert_eq!(res.expect("reset_coverage succeeds"), atom("ok"));

    let res = runner.call(
        "code",
        "get_coverage",
        &[atom("function"), atom("factorial")],
    );
    let value = res.expect("get_coverage/2 succeeds");
    assert_eq!(value, expected_zero);
}

#[test]
fn line_and_cover_id_line_coverage_modes() {
    let mut runner = PersistentRunner::new(Some(CoverageMode::LineCounters));
    runner.load_fixture("cover_compiled");

    let res = runner.call("code", "get_coverage_mode", &[atom("cover_target")]);
    assert_eq!(res.expect("cover_target mode"), atom("line_counters"));

    // Initial lines and cover_ids have 0 counts
    let res = runner.call(
        "code",
        "get_coverage",
        &[atom("line"), atom("cover_target")],
    );
    let value = res.expect("get_coverage(line, cover_target) succeeds");
    let Term::List {
        elements: line_elements,
        ..
    } = &value
    else {
        panic!("expected list, got {value:?}");
    };
    assert!(!line_elements.is_empty(), "line entries must be non-empty");
    for elem in line_elements {
        let Term::Tuple(pair) = elem else {
            panic!("expected 2-tuple, got {elem:?}");
        };
        assert_eq!(pair.len(), 2);
        assert_eq!(pair[1], integer(0), "initial count must be 0");
    }

    let res = runner.call(
        "code",
        "get_coverage",
        &[atom("cover_id_line"), atom("cover_target")],
    );
    let value = res.expect("get_coverage(cover_id_line, cover_target) succeeds");
    let Term::List {
        elements: cover_elements,
        ..
    } = &value
    else {
        panic!("expected list, got {value:?}");
    };
    assert_eq!(
        cover_elements.len(),
        11,
        "cover_compiled.beam has 11 cover markers"
    );
    for elem in cover_elements {
        let Term::Tuple(pair) = elem else {
            panic!("expected 2-tuple, got {elem:?}");
        };
        assert_eq!(pair.len(), 2);
        assert_eq!(pair[1], integer(0), "initial count must be 0");
    }

    // Call cover_target:run()
    let res = runner.call("cover_target", "run", &[]);
    assert!(res.is_ok(), "cover_target:run() succeeds");

    // After running, counters are > 0
    let res = runner.call(
        "code",
        "get_coverage",
        &[atom("cover_id_line"), atom("cover_target")],
    );
    let value = res.expect("get_coverage(cover_id_line, cover_target) succeeds");
    let Term::List {
        elements: cover_elements_after,
        ..
    } = &value
    else {
        panic!("expected list, got {value:?}");
    };
    let non_zero_count = cover_elements_after
        .iter()
        .filter(|elem| {
            let Term::Tuple(pair) = elem else {
                return false;
            };
            match &pair[1] {
                Term::SmallInteger(v) => *v > 0,
                Term::Integer(v) => *v > 0,
                _ => false,
            }
        })
        .count();
    assert!(
        non_zero_count > 0,
        "at least some cover IDs must have non-zero execution counts"
    );

    // Reset coverage
    let res = runner.call("code", "reset_coverage", &[atom("cover_target")]);
    assert_eq!(res.expect("reset_coverage succeeds"), atom("ok"));

    // After reset, all cover ID counts are 0
    let res = runner.call(
        "code",
        "get_coverage",
        &[atom("cover_id_line"), atom("cover_target")],
    );
    let value = res.expect("get_coverage(cover_id_line, cover_target) succeeds");
    let Term::List {
        elements: cover_elements_reset,
        ..
    } = &value
    else {
        panic!("expected list, got {value:?}");
    };
    for elem in cover_elements_reset {
        let Term::Tuple(pair) = elem else {
            panic!("expected 2-tuple, got {elem:?}");
        };
        assert_eq!(pair[1], integer(0), "count after reset must be 0");
    }
}

#[test]
fn line_boolean_coverage_mode() {
    let mut runner = PersistentRunner::new(Some(CoverageMode::Line));
    runner.load_cover_compiled_line_mode();

    let res = runner.call("code", "get_coverage_mode", &[atom("cover_target")]);
    assert_eq!(res.expect("cover_target mode"), atom("line"));

    let res = runner.call(
        "code",
        "get_coverage",
        &[atom("line"), atom("cover_target")],
    );
    let value = res.expect("get_coverage(line, cover_target) succeeds");
    let Term::List { elements, .. } = &value else {
        panic!("expected list, got {value:?}");
    };
    assert!(!elements.is_empty(), "lines must be non-empty");
    for elem in elements {
        let Term::Tuple(pair) = elem else {
            panic!("expected 2-tuple, got {elem:?}");
        };
        assert_eq!(
            pair[1],
            atom("false"),
            "initial line coverage must be false"
        );
    }

    // Call cover_target:classify(0) -> returns zero, assert line 7 has true
    let res = runner.call("cover_target", "classify", &[integer(0)]);
    assert_eq!(res.expect("classify(0) succeeds"), atom("zero"));

    let res = runner.call(
        "code",
        "get_coverage",
        &[atom("line"), atom("cover_target")],
    );
    let value = res.expect("get_coverage(line, cover_target) succeeds");
    let Term::List {
        elements: after_elements,
        ..
    } = &value
    else {
        panic!("expected list, got {value:?}");
    };
    let mut hit_lines = Vec::new();
    for elem in after_elements {
        let Term::Tuple(pair) = elem else {
            panic!("expected 2-tuple, got {elem:?}");
        };
        let line = small_integer(&pair[0]).expect("line number");
        let covered = pair[1] == atom("true");
        if covered {
            hit_lines.push(line);
        }
    }
    assert!(hit_lines.contains(&7), "line 7 must be hit by classify(0)");

    // Assert code:get_coverage(function, cover_target) derives:
    // [{{classify,1},true}, {{sum_list,1},false}, {{sum_list,2},false}, {{fib,1},false}, {{run,0},false}]
    let res = runner.call(
        "code",
        "get_coverage",
        &[atom("function"), atom("cover_target")],
    );
    let value = res.expect("get_coverage(function, cover_target) succeeds");
    let expected_fn_coverage = list(vec![
        Term::Tuple(vec![
            Term::Tuple(vec![atom("classify"), integer(1)]),
            atom("true"),
        ]),
        Term::Tuple(vec![
            Term::Tuple(vec![atom("sum_list"), integer(1)]),
            atom("false"),
        ]),
        Term::Tuple(vec![
            Term::Tuple(vec![atom("sum_list"), integer(2)]),
            atom("false"),
        ]),
        Term::Tuple(vec![
            Term::Tuple(vec![atom("fib"), integer(1)]),
            atom("false"),
        ]),
        Term::Tuple(vec![
            Term::Tuple(vec![atom("run"), integer(0)]),
            atom("false"),
        ]),
    ]);
    assert_eq!(value, expected_fn_coverage);

    // cover_id_line on a module in line mode (not line_counters) raises badarg
    assert_badarg(runner.call(
        "code",
        "get_coverage",
        &[atom("cover_id_line"), atom("cover_target")],
    ));

    // Reset coverage
    let res = runner.call("code", "reset_coverage", &[atom("cover_target")]);
    assert_eq!(res.expect("reset_coverage succeeds"), atom("ok"));

    let res = runner.call(
        "code",
        "get_coverage",
        &[atom("line"), atom("cover_target")],
    );
    let value = res.expect("get_coverage(line, cover_target) succeeds");
    let Term::List {
        elements: reset_elements,
        ..
    } = &value
    else {
        panic!("expected list, got {value:?}");
    };
    for elem in reset_elements {
        let Term::Tuple(pair) = elem else {
            panic!("expected 2-tuple, got {elem:?}");
        };
        assert_eq!(
            pair[1],
            atom("false"),
            "line coverage after reset must be false"
        );
    }
}

#[test]
fn ensure_no_line_coverage_downgrades_to_none() {
    let mut runner_line = PersistentRunner::new(Some(CoverageMode::Line));
    runner_line.load_fixture("factorial");
    let res = runner_line.call("code", "get_coverage_mode", &[atom("factorial")]);
    assert_eq!(res.expect("factorial mode"), atom("none"));
    assert_badarg(runner_line.call(
        "code",
        "get_coverage",
        &[atom("function"), atom("factorial")],
    ));
    assert_badarg(runner_line.call("code", "get_coverage", &[atom("line"), atom("factorial")]));

    let mut runner_counters = PersistentRunner::new(Some(CoverageMode::LineCounters));
    runner_counters.load_fixture("factorial");
    let res = runner_counters.call("code", "get_coverage_mode", &[atom("factorial")]);
    assert_eq!(res.expect("factorial mode"), atom("none"));
    assert_badarg(runner_counters.call(
        "code",
        "get_coverage",
        &[atom("function"), atom("factorial")],
    ));
    assert_badarg(runner_counters.call("code", "get_coverage", &[atom("line"), atom("factorial")]));
}

#[test]
fn coverage_badarg_error_cases() {
    let mut runner = PersistentRunner::new(None);
    runner.load_fixture("factorial");

    // Unloaded module for get_coverage_mode/1
    assert_badarg(runner.call("code", "get_coverage_mode", &[atom("non_existent_module")]));
    assert_badarg(runner.call("code", "get_coverage_mode", &[integer(42)]));

    // Unloaded module for get_coverage/2
    assert_badarg(runner.call(
        "code",
        "get_coverage",
        &[atom("function"), atom("non_existent_module")],
    ));

    // Invalid inspection level
    assert_badarg(runner.call(
        "code",
        "get_coverage",
        &[atom("invalid_level"), atom("factorial")],
    ));

    // get_coverage(line, ...) on module in mode none raises badarg
    assert_badarg(runner.call("code", "get_coverage", &[atom("line"), atom("factorial")]));

    // reset_coverage/1 on module in mode none raises badarg
    assert_badarg(runner.call("code", "reset_coverage", &[atom("factorial")]));

    // reset_coverage/1 on unloaded module or invalid type raises badarg
    assert_badarg(runner.call("code", "reset_coverage", &[atom("non_existent_module")]));
    assert_badarg(runner.call("code", "reset_coverage", &[integer(42)]));
}
