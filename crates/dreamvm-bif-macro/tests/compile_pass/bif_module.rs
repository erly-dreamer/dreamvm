//! Compile-pass: `bif_module!` hoists the BEAM `module` (and `capability`) onto
//! the `#[bif]` attributes it contains, then hands them to the ordinary `#[bif]`
//! expander.
//!
//! Pins the load-bearing properties:
//!   - a bare `#[bif]` inside the block gains `module` from the header;
//!   - a `#[bif(cost = ...)]` keeps its own args and gains the module ahead of
//!     them;
//!   - a per-fn `#[bif(module = "...")]` overrides the header for that fn;
//!   - a plain `fn` with no `#[bif]` attribute stays an ordinary function (the
//!     block never turns it into a BIF);
//!   - a `capability:` header stamps ADR 0036's tag onto the plain-form BIFs.
//!
//! The generated wrappers/metadata are referenced in `main` so the stamped
//! attributes are compile-checked end to end.

use dreamvm_bif_macro::{bif, bif_module};
use dreamvm_bif_traits::{BifProcess, SchedulingPolicy};
use dreamvm_error::Exception;
use dreamvm_term::Term;

// ---------------------------------------------------------------------------
// Stubs (mirror non_process.rs)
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
// A module-once group.
// ---------------------------------------------------------------------------

bif_module! {
    module: "erlang",

    // Bare `#[bif]`: module from the header, name/arity/cost derived.
    #[bif]
    fn echo(val: Term) -> Result<Term, Exception> {
        Ok(val)
    }

    // Keeps its own `cost` arg; module hoisted ahead of it.
    #[bif(cost = "len(arg1)")]
    fn reverse(list: Term) -> Result<Term, Exception> {
        Ok(list)
    }

    // Per-fn `module` overrides the header for this function only.
    #[bif(module = "lists", name = "flatten")]
    fn flatten(list: Term) -> Result<Term, Exception> {
        Ok(list)
    }

    // No `#[bif]`: stays an ordinary helper, not a BIF. If the block treated
    // every fn as a BIF, this would collide or expand wrongly.
    fn not_a_bif(x: i64) -> i64 {
        x + 1
    }
}

// ---------------------------------------------------------------------------
// A capability-stamped group.
// ---------------------------------------------------------------------------

bif_module! {
    module: "dreamvm_test",
    capability: "test",

    #[bif]
    fn probe(val: Term) -> Result<Term, Exception> {
        Ok(val)
    }
}

// ---------------------------------------------------------------------------
// Call-site exercise
// ---------------------------------------------------------------------------

fn main() {
    let mut proc = TestProcess {
        exception: None,
        fcalls: 2000,
    };

    let _ = echo_bif::<TestPolicy, _>(&mut proc, &[Term::int(7)]);
    let _ = reverse_bif::<TestPolicy, _>(&mut proc, &[Term::nil()]);
    let _ = flatten_bif::<TestPolicy, _>(&mut proc, &[Term::nil()]);
    let _ = probe_bif::<TestPolicy, _>(&mut proc, &[Term::int(1)]);

    // The header module is hoisted; the per-fn override wins for `flatten`.
    assert_eq!(ECHO_MODULE, "erlang");
    assert_eq!(REVERSE_MODULE, "erlang");
    assert_eq!(FLATTEN_MODULE, "lists");
    assert_eq!(FLATTEN_NAME, "flatten");
    assert_eq!(PROBE_MODULE, "dreamvm_test");

    // The un-attributed helper is a plain fn, callable directly.
    assert_eq!(not_a_bif(1), 2);
}
