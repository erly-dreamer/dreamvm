//! `code:get_debug_info/1` and `erl_debugger` toggle instrumentations integration tests.

#[path = "support/portable_terms.rs"]
mod portable_terms;
use portable_terms::*;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_error::Class;
use dreamvm_sched::{RunResult, Scheduler, SpawnOpts};
use dreamvm_test_harness::Harness;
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

fn new_harness() -> Harness {
    let mut harness = Harness::new();
    harness
        .load_fixture("otp/code")
        .expect("otp/code fixture must load");
    harness
}

fn call_bif(
    harness: &Harness,
    module: &str,
    function: &str,
    args: &[Term],
) -> dreamvm_test_harness::CallResult {
    harness.call(
        "erlang",
        "apply",
        &[atom(module), atom(function), list(args.to_vec())],
    )
}

struct PersistentRunner {
    sched: Scheduler,
}

impl PersistentRunner {
    fn new(debugger_enabled: bool) -> Self {
        let _ = dreamvm_bif_lists::selected_stateless_bif_link_anchor();
        let mut bifs = BifTable::new();
        bifs.extend_process_bif_resolver();
        let mut sched =
            Scheduler::new(AtomTable::default(), bifs).expect("qualified test VM clock");
        sched.vm_registries().set_debugger_enabled(debugger_enabled);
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
fn code_get_debug_info_for_unloaded_or_invalid_raises_badarg() {
    let harness = new_harness();

    // Absent module -> badarg
    let result = call_bif(
        &harness,
        "code",
        "get_debug_info",
        &[atom("nonexistent_mod_xyzzy")],
    );
    let exc = result.expect_exception();
    assert_eq!(exc.class(), Class::Error);
    assert_eq!(portable(exc.reason().clone()), atom("badarg"));

    // Non-atom argument -> badarg
    let result = call_bif(&harness, "code", "get_debug_info", &[integer(42)]);
    let exc = result.expect_exception();
    assert_eq!(exc.class(), Class::Error);
    assert_eq!(portable(exc.reason().clone()), atom("badarg"));
}

#[test]
fn code_get_debug_info_for_module_without_dbgb_returns_none() {
    let mut harness = new_harness();
    harness
        .load_fixture("factorial")
        .expect("factorial fixture must load");

    let result = call_bif(&harness, "code", "get_debug_info", &[atom("factorial")]);
    let value = result.result.map(portable).expect("call must succeed");
    assert_eq!(value, atom("none"));
}

#[test]
fn code_get_debug_info_returns_cooked_list_when_enabled() {
    let mut harness = new_harness();
    harness.configure_debugger(true);
    harness
        .load_fixture("debug_line_compiled")
        .expect("debug_line_compiled fixture must load");

    let result = call_bif(
        &harness,
        "code",
        "get_debug_info",
        &[atom("debug_line_target")],
    );
    let value = result.result.map(portable).expect("call must succeed");

    let Term::List { elements, tail } = &value else {
        panic!("expected Term::List, got {value:?}");
    };
    assert_eq!(**tail, Term::Nil);
    assert!(
        !elements.is_empty(),
        "debug_line_target must have debug info elements"
    );

    for elem in elements {
        let Term::Tuple(pair) = elem else {
            panic!("expected 2-tuple {elem:?}");
        };
        assert_eq!(pair.len(), 2, "item must be a 2-tuple");
        let line = small_integer(&pair[0]).expect("first element must be line integer");
        assert!(line > 0, "source line must be positive: {line}");

        let Term::Map(entries) = &pair[1] else {
            panic!("second element must be a Map, got {:?}", pair[1]);
        };
        let keys: Vec<_> = entries
            .iter()
            .map(|(k, _)| match k {
                Term::Atom(a) => a.as_str(),
                _ => panic!("unexpected map key: {k:?}"),
            })
            .collect();
        assert!(keys.contains(&"calls"), "map must contain calls key");
        assert!(
            keys.contains(&"frame_size"),
            "map must contain frame_size key"
        );
        assert!(keys.contains(&"vars"), "map must contain vars key");
    }
}

#[test]
fn code_get_debug_info_returns_nil_when_line_breakpoints_disabled() {
    let mut harness = new_harness();
    harness.configure_debugger(true);
    harness.configure_debugger_line_breakpoints(false);
    harness
        .load_fixture("debug_line_compiled")
        .expect("debug_line_compiled fixture must load");

    let result = call_bif(
        &harness,
        "code",
        "get_debug_info",
        &[atom("debug_line_target")],
    );
    let value = result.result.map(portable).expect("call must succeed");
    assert_eq!(value, Term::Nil);
}

#[test]
fn erl_debugger_instrumentations_query_and_toggle() {
    let mut runner = PersistentRunner::new(true);

    // erl_debugger:instrumentations/0
    let res = runner.call("erl_debugger", "instrumentations", &[]);
    let value = res.expect("instrumentations must succeed");
    assert_eq!(
        value,
        Term::Map(vec![(atom("line_breakpoint"), atom("true"))])
    );

    // erl_debugger:toggle_instrumentations/1
    let toggle_arg = Term::Map(vec![(atom("line_breakpoint"), atom("false"))]);
    let res = runner.call("erl_debugger", "toggle_instrumentations", &[toggle_arg]);
    let value = res.expect("toggle_instrumentations must succeed");
    assert_eq!(value, atom("ok"));

    // Verify instrumentations/0 now reports false
    let res = runner.call("erl_debugger", "instrumentations", &[]);
    let value = res.expect("instrumentations must succeed");
    assert_eq!(
        value,
        Term::Map(vec![(atom("line_breakpoint"), atom("false"))])
    );

    // Load debug_line_compiled after toggle -> line breakpoints disabled for module
    runner.load_fixture("debug_line_compiled");
    let res = runner.call("code", "get_debug_info", &[atom("debug_line_target")]);
    let value = res.expect("call must succeed");
    assert_eq!(value, Term::Nil);
}

#[test]
fn erts_debug_debugger_support_state() {
    let mut runner = PersistentRunner::new(false);

    let res = runner.call(
        "erts_debug",
        "get_internal_state",
        &[atom("debugger_support")],
    );
    let value = res.expect("get_internal_state must succeed");
    assert_eq!(value, atom("false"));

    let res = runner.call(
        "erts_debug",
        "set_internal_state",
        &[atom("debugger_support"), atom("true")],
    );
    let value = res.expect("set_internal_state must succeed");
    assert_eq!(value, atom("ok"));

    let res = runner.call(
        "erts_debug",
        "get_internal_state",
        &[atom("debugger_support")],
    );
    let value = res.expect("get_internal_state must succeed");
    assert_eq!(value, atom("true"));

    let res = runner.call(
        "erts_debug",
        "set_internal_state",
        &[atom("debugger_support"), atom("false")],
    );
    let value = res.expect("set_internal_state must succeed");
    assert_eq!(value, atom("badarg"));
}
