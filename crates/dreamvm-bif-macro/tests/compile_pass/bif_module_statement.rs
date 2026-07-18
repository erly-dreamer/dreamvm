//! Compile-pass: the statement form `bif_module!("mod");` + module-less `#[bif]`.
//!
//! `bif_module!("erlang");` emits a crate-root `__BIF_MODULE` const, and a
//! `#[bif]` with no `module` defaults to `module = crate::__BIF_MODULE`. This is
//! the native twin of a Rustler crate's `init!` + top-level `#[nif]`s: functions
//! stay flat, the module is named once. An explicit per-fn `module = "..."`
//! still overrides, and the const is a plain `&str`.

use dreamvm_bif_macro::{bif, bif_module};
use dreamvm_bif_traits::{BifProcess, SchedulingPolicy};
use dreamvm_error::Exception;
use dreamvm_term::Term;

struct TestPolicy;

impl SchedulingPolicy for TestPolicy {
    const COST_MULTIPLIER_NUMERATOR: u32 = 1;
    const COST_MULTIPLIER_DENOMINATOR: u32 = 1;
}

struct TestProcess {
    exception: Option<Exception>,
    fcalls: i32,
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

// Name the module once for the whole crate.
bif_module!("erlang");

// Module-less `#[bif]`s default to `crate::__BIF_MODULE` -- flat, top-level,
// reads like a Rustler `#[nif]`.
#[bif]
fn echo(val: Term) -> Result<Term, Exception> {
    Ok(val)
}

#[bif(cost = "len(arg1)")]
fn reverse(list: Term) -> Result<Term, Exception> {
    Ok(list)
}

// An explicit per-fn module still overrides the crate default.
#[bif(module = "lists", name = "flatten")]
fn flatten(list: Term) -> Result<Term, Exception> {
    Ok(list)
}

fn main() {
    let mut proc = TestProcess {
        exception: None,
        fcalls: 2000,
    };

    let _ = echo_bif::<TestPolicy, _>(&mut proc, &[Term::int(1)]);
    let _ = reverse_bif::<TestPolicy, _>(&mut proc, &[Term::nil()]);
    let _ = flatten_bif::<TestPolicy, _>(&mut proc, &[Term::nil()]);

    // The statement form defined the crate-root const, and the module-less
    // BIFs resolved their module through it. The explicit one overrode it.
    assert_eq!(__BIF_MODULE, "erlang");
    assert_eq!(ECHO_MODULE, "erlang");
    assert_eq!(REVERSE_MODULE, "erlang");
    assert_eq!(FLATTEN_MODULE, "lists");
}
