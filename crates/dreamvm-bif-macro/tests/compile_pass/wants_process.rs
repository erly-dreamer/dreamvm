//! Compile-pass: `#[bif(wants_process = true)]` generates a valid process-
//! aware wrapper.
//!
//! Exercises three cases:
//!   1. arity = 0: caller + table only (erlang:self/0 shape).
//!   2. arity = 1: caller + 1 Erlang arg + table.
//!   3. arity = 3: caller + 3 Erlang args + table (erlang:spawn/3 shape).
//!
//! The generated wrappers reference `::dreamvm_bif_traits::SchedulingPolicy`
//! and `::dreamvm_bif_traits::BifProcess` in their where clauses. Stub impls
//! below satisfy those bounds so the generated items typecheck.
//!
//! The BIF bodies take `&mut ProcessTable` (the real process table): the
//! `wants_process` expansion emits a `ProcessBifRegistration` whose `func` is
//! typed `fn(&Pid, &[Term], &mut ProcessTable) -> NativeOutcome`, so the shim's
//! table type must be the concrete `ProcessTable` for the generated
//! registration to typecheck. (Before the registration was emitted, a fake
//! unconstrained table stood in; that shortcut no longer matches the
//! registration's `func` signature.)
//!
//! The wrappers are invoked in `main` to confirm the full generated
//! signature compiles end-to-end, not just at the item definition level.

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_macro::bif;
use dreamvm_bif_traits::{BifProcess, SchedulingPolicy};
use dreamvm_error::Exception;
use dreamvm_process::ProcessTable;
use dreamvm_term::{Pid, Term};
use erly_symbols::Atom;
use std::sync::Arc;

// ---------------------------------------------------------------------------
// Stubs
// ---------------------------------------------------------------------------

struct TestPolicy;

impl SchedulingPolicy for TestPolicy {
    const COST_MULTIPLIER_NUMERATOR: u32 = 1;
    const COST_MULTIPLIER_DENOMINATOR: u32 = 1;
}

struct TestProcess {
    exception: Option<Exception>,
    fcalls: i32,
}

impl TestProcess {
    fn new() -> Self {
        Self {
            exception: None,
            fcalls: 2000,
        }
    }
}

impl BifProcess for TestProcess {
    type Ctx<'a> = ();

    fn set_exception(&mut self, exc: Exception) {
        self.exception = Some(exc);
    }

    fn charge_reductions(&mut self, cost: u32) {
        self.fcalls -= cost as i32;
    }

    fn apply_fun(
        &mut self,
        _fun_term: &Term,
        _args: &[Term],
        _ctx: Option<&mut ()>,
    ) -> Result<Term, Exception> {
        // Stub: satisfies the trait bound for compile-pass testing.
        Err(Exception::error(Term::int(0)))
    }
}

// ---------------------------------------------------------------------------
// BIF definitions
// ---------------------------------------------------------------------------

/// Case 1: arity = 0, no Erlang args between caller and table.
#[bif(module = "erlang", name = "self", arity = 0, cost = 1, wants_process = true)]
fn bif_test_self(caller: &Pid, _table: &mut ProcessTable) -> Result<Term, Exception> {
    Ok(Term::pid(caller.clone()))
}

/// Case 2: arity = 1, one Erlang arg.
#[bif(
    module = "erlang",
    name = "echo",
    arity = 1,
    cost = "len(arg1)",
    wants_process = true
)]
fn bif_test_echo(_caller: &Pid, val: u64, _table: &mut ProcessTable) -> Result<u64, Exception> {
    Ok(val)
}

/// Case 3: arity = 3, three Erlang args (mirrors erlang:spawn/3 shape).
#[bif(module = "erlang", name = "spawn", arity = 3, cost = 5, wants_process = true)]
fn bif_test_spawn(
    _caller: &Pid,
    _module: Term,
    _function: Term,
    _args: Term,
    _table: &mut ProcessTable,
) -> Result<Term, Exception> {
    Err(Exception::error(Term::int(42)))
}

// ---------------------------------------------------------------------------
// Call-site exercise
// ---------------------------------------------------------------------------

fn make_pid() -> Pid {
    // Construct a minimal local Pid for testing.  erly_symbols::Pid::new
    // requires a node Atom; `nonode@nohost` is the standard single-node name.
    let node = Atom::from_utf8(b"nonode@nohost").expect("valid ASCII atom");
    Pid::new(erly_symbols::Pid::new(node, 1, 0, 0))
}

fn main() {
    let _declaration: dreamvm_error::BifDeclaration = BIF_TEST_SELF_BIF;
    let mut proc = TestProcess::new();
    let mut table = ProcessTable::new(Arc::new(AtomTable::default()));
    let caller = make_pid();

    // Case 1: self/0 -- no args from args slice.
    // The wrapper takes `table: &mut FakeTable` (concrete, from the inner fn).
    let _r = bif_test_self_bif::<TestPolicy, _>(&mut proc, &caller, &mut table, &[]);

    // Case 2: echo/1 -- one Term arg.
    let arg = Term::int(99);
    let _r = bif_test_echo_bif::<TestPolicy, _>(&mut proc, &caller, &mut table, &[arg]);

    // Case 3: spawn/3 -- three Term args.
    let nil = Term::nil();
    let _r = bif_test_spawn_bif::<TestPolicy, _>(
        &mut proc,
        &caller,
        &mut table,
        &[nil.clone(), nil.clone(), nil.clone()],
    );
}
