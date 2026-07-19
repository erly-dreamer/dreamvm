//! Compile-pass: `#[bif(module = <const-path>)]`.
//!
//! `module` accepts a const-path (a `&'static str` const) as well as a string
//! literal, mirroring `cost = SOME_CONST`. This is the enabler for the Rustler
//! shim: `rustler::init!("Mod")` binds the module once via a crate-root const,
//! and each `#[nif]`-lowered `#[bif]` references it -- one module per crate.
//!
//! Both a bare-ident const and a `crate::`-qualified path are exercised, and
//! the generated `<FN>_MODULE` metadata is asserted to carry the const's value.

use dreamvm_bif_macro::bif;
use dreamvm_error::Exception;
use dreamvm_term::Term;

const BARE_MODULE: &str = "erlang";
const QUALIFIED_MODULE: &str = "lists";

// Bare-ident const path; name/arity/cost derived.
#[bif(module = BARE_MODULE)]
fn echo(val: Term) -> Result<Term, Exception> {
    Ok(val)
}

// `crate::`-qualified const path.
#[bif(module = crate::QUALIFIED_MODULE, name = "reverse")]
fn reverse(list: Term) -> Result<Term, Exception> {
    Ok(list)
}

fn main() {
    let _ = echo_shim(&[Term::int(1)]);
    let _ = reverse_shim(&[Term::nil()]);

    // The generated metadata resolves the const to its value.
    assert_eq!(ECHO_MODULE, "erlang");
    assert_eq!(REVERSE_MODULE, "lists");
    assert_eq!(ECHO_NAME, "echo");
    assert_eq!(REVERSE_ARITY, 1);
}
