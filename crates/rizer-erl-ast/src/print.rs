//! Pretty-printer entry points.
//!
//! Emits syntactically-valid Erlang source for forms and expressions.
//! Round-trip is structural, not textual: re-parsing the printed
//! source through OTP's `erl_parse` yields a form list equivalent
//! to ours under the equivalence relation defined in
//! `docs/crates/rizer-erl-ast.md` (anno-erased AST with literal
//! canonicalisation; parenthesisation differences ignored).

use crate::form::{Form, Module};

/// Pretty-print a parsed [`Module`] back to Erlang source.
pub fn print_module(_module: &Module) -> String {
    todo!("phase 2 item 18: structural pretty printer")
}

/// Pretty-print a single [`Form`] back to Erlang source.
pub fn print_form(_form: &Form) -> String {
    todo!("phase 2 item 18: per-form structural pretty printer")
}
