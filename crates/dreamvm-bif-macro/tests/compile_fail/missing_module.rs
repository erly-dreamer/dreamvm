//! Compile-fail: a module-less `#[bif]` with no `bif_module!` in scope.
//!
//! A `#[bif]` without `module = "..."` defaults to `crate::__BIF_MODULE` (the
//! statement form's convention const). With neither an explicit `module` nor a
//! `bif_module!("...")` statement defining that const, the reference does not
//! resolve -- the author must add one or the other.

use dreamvm_bif_macro::bif;

#[bif(name = "abs", arity = 1, cost = 1)]
fn bif_abs(n: u32) -> u32 {
    n
}

fn main() {}
