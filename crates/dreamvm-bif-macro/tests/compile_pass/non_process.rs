//! Compile-pass: the default (non-process) `#[bif]` path generates a valid
//! per-pool wrapper, cost function, shim, metadata constants, and
//! `inventory::submit!` registration.
//!
//! This is the counterpart to `wants_process.rs`. The default expansion path
//! differs in two load-bearing ways that `wants_process = true` never
//! exercises:
//!
//!   1. It emits `::inventory::submit! { ::dreamvm_error::BifRegistration }`
//!      (suppressed for `wants_process = true`), so a consumer must depend
//!      directly on `inventory`.
//!   2. The `cost = "len(argN)"` DSL lowers to a list/binary length walk over
//!      the live `Term` representation -- a path no shipping BIF currently
//!      uses, so it is only ever compiled here.
//!
//! The wrappers are invoked in `main` to confirm the generated signature
//! compiles end-to-end with stub `BifProcess` / `SchedulingPolicy` impls.

use dreamvm_bif_macro::bif;
use dreamvm_bif_traits::{BifProcess, SchedulingPolicy};
use dreamvm_error::Exception;
use dreamvm_term::{Term};

// ---------------------------------------------------------------------------
// Stubs (mirrors wants_process.rs)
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
        Err(Exception::error(Term::int(0)))
    }
}

// ---------------------------------------------------------------------------
// BIF definitions
// ---------------------------------------------------------------------------

/// Literal cost: the common `cost = N` case.
#[bif(module = "erlang", name = "echo", arity = 1, cost = 1)]
fn bif_echo(val: Term) -> Result<Term, Exception> {
    Ok(val)
}

/// `len(argN)` cost DSL: lowers to a list/binary length walk over `Term`.
/// This is the path that exercises the cost-DSL lowering end-to-end.
#[bif(module = "lists", name = "reverse", arity = 1, cost = "len(arg1)")]
fn bif_reverse(list: Term) -> Result<Term, Exception> {
    Ok(list)
}

/// Compound `len(argN)` arithmetic with a literal.
#[bif(module = "lists", name = "zip", arity = 2, cost = "len(arg1) * len(arg2) + 1")]
fn bif_zip(_a: Term, _b: Term) -> Result<Term, Exception> {
    Ok(Term::nil())
}

/// Size-proportional `len(argN) / D` -- the K3 Gap B shape (`length/1`,
/// `++/2`, etc.). Exercises the `Div` lowering and the generated cost-slice
/// adapter + `cost_fn: Some(...)` registration end to end.
#[bif(module = "lists", name = "flatlen", arity = 1, cost = "len(arg1) / 16")]
fn bif_flatlen(list: Term) -> Result<Term, Exception> {
    Ok(list)
}

// ---------------------------------------------------------------------------
// Call-site exercise
// ---------------------------------------------------------------------------

fn list3() -> Term {
    // [1, 2, 3]
    Term::cons(Term::int(1), Term::cons(Term::int(2), Term::cons(Term::int(3), Term::nil(),),),)
}

fn main() {
    let mut proc = TestProcess::new();

    // Literal cost path.
    let _r = bif_echo_bif::<TestPolicy, _>(&mut proc, &[Term::int(7)]);

    // len(argN) over a proper list of length 3.
    let _r = bif_reverse_bif::<TestPolicy, _>(&mut proc, &[list3()]);

    // Compound len() arithmetic over two binaries.
    let bin = Term::binary(vec![1, 2, 3, 4]);
    let _r = bif_zip_bif::<TestPolicy, _>(&mut proc, &[bin.clone(), bin]);

    // Size-proportional `len(argN) / D` (the K3 Gap B shape).
    let _r = bif_flatlen_bif::<TestPolicy, _>(&mut proc, &[list3()]);

    // The shims are part of the generated surface; reference them so the
    // default-path shim is compile-checked too.
    let _shim: fn(&[Term]) -> Result<::dreamvm_error::BifReturn, Exception> = bif_echo_shim;

    // The generated cost-slice adapter (`cost_fn` for a dynamic `len(argN)/D`
    // cost) must have the `BifCostFn` shape the registry stores. Reference it
    // so the adapter is compile-checked end to end.
    let _cost_fn: ::dreamvm_error::BifCostFn = bif_flatlen_cost_slice;
    assert_eq!(_cost_fn(&[list3()]), 0); // len 3 / 16 == 0
}
