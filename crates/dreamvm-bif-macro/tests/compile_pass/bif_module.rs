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
//! The generated shims/metadata are referenced in `main` so the stamped
//! attributes are compile-checked end to end.

use dreamvm_bif_macro::{bif, bif_module};
use dreamvm_error::Exception;
use dreamvm_term::Term;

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
    let _ = echo_shim(&[Term::int(7)]);
    let _ = reverse_shim(&[Term::nil()]);
    let _ = flatten_shim(&[Term::nil()]);
    let _ = probe_shim(&[Term::int(1)]);

    // The header module is hoisted; the per-fn override wins for `flatten`.
    assert_eq!(ECHO_MODULE, "erlang");
    assert_eq!(REVERSE_MODULE, "erlang");
    assert_eq!(FLATTEN_MODULE, "lists");
    assert_eq!(FLATTEN_NAME, "flatten");
    assert_eq!(PROBE_MODULE, "dreamvm_test");

    // The un-attributed helper is a plain fn, callable directly.
    assert_eq!(not_a_bif(1), 2);
}
