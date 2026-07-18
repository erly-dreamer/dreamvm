//! Compile-pass: the derived-field forms of `#[bif]`.
//!
//! `module` stays required; `name`, `arity`, and `cost` are optional. This
//! fixture pins that every combination expands to the same generated surface
//! (wrapper, shim, `<FN>_ARITY`/`<FN>_NAME` constants) as the fully-spelled
//! form -- the derivation is compile-time sugar over the existing `#[bif]`.
//!
//!   - fully terse: `#[bif(module = "...")]` -- name from the fn ident, arity
//!     from the signature, cost defaulted.
//!   - `name` override kept, arity/cost derived.
//!   - `arity` present as a cross-check against the derived value.
//!   - a derived arity paired with a `len(argN)` dynamic cost, so the cost DSL
//!     resolves against the same arity the signature implies.

use dreamvm_bif_macro::bif;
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
// Derived-field BIF definitions
// ---------------------------------------------------------------------------

/// Fully terse: name = "add" (from the ident), arity = 2 (from the signature),
/// cost defaulted.
#[bif(module = "erlang")]
fn add(left: u64, right: u64) -> u64 {
    left + right
}

/// Zero-arity, fully terse. Derived arity of an empty signature is 0.
#[bif(module = "erlang")]
fn noop() {}

/// `name` override retained (the BEAM name is not the fn ident); arity and cost
/// still derived.
#[bif(module = "erlang", name = "+")]
fn plus(left: i64, right: i64) -> i64 {
    left + right
}

/// `arity` present as a cross-check assertion; it must equal the derived value.
#[bif(module = "erlang", arity = 1)]
fn echo(val: Term) -> Result<Term, Exception> {
    Ok(val)
}

/// Derived arity paired with a dynamic `len(argN)` cost: the DSL resolves
/// against the arity the signature implies (1).
#[bif(module = "lists", name = "reverse", cost = "len(arg1)")]
fn reverse(list: Term) -> Result<Term, Exception> {
    Ok(list)
}

// ---------------------------------------------------------------------------
// Call-site exercise
// ---------------------------------------------------------------------------

fn main() {
    let mut proc = TestProcess {
        exception: None,
        fcalls: 2000,
    };

    let _ = add_bif::<TestPolicy, _>(&mut proc, &[Term::int(2), Term::int(3)]);
    let _ = noop_bif::<TestPolicy, _>(&mut proc, &[]);
    let _ = plus_bif::<TestPolicy, _>(&mut proc, &[Term::int(2), Term::int(3)]);
    let _ = echo_bif::<TestPolicy, _>(&mut proc, &[Term::int(7)]);
    let _ = reverse_bif::<TestPolicy, _>(&mut proc, &[Term::nil()]);

    // Derived metadata is still emitted and auditable.
    assert_eq!(ADD_ARITY, 2);
    assert_eq!(ADD_NAME, "add");
    assert_eq!(NOOP_ARITY, 0);
    assert_eq!(PLUS_NAME, "+");
    assert_eq!(REVERSE_ARITY, 1);

    // The generated shims are part of the surface; reference one so the
    // default-path shim is compile-checked under the terse form too.
    let _shim: fn(&[Term]) -> ::dreamvm_error::NativeOutcome = add_shim;
}
