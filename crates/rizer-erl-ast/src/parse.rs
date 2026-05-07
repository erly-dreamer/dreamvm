//! Parser entry points.
//!
//! Bodies land in a subsequent item per the scope doc's cadence
//! (skeleton -> body + tests -> oracle -> v0.1 close, mirroring
//! `rizer-cookie`'s items 12-15).

use rizer_etf::Term;

use crate::error::ParseError;
use crate::form::{Form, Module};

/// Parse the bare form-list `Term` produced by the
/// `erl_abstract_code` Dbgi backend (surfaced by
/// `rizer_beam_format::DebugInfo::Erlang.abstract_code`) into a
/// typed [`Module`].
///
/// Takes ownership of the input so the parser can move atoms and
/// `Vec`s out rather than cloning every leaf. Callers that want to
/// keep the original term clone before calling.
///
/// **No `raw_abstract_v1` wrapper at this boundary.** The Dbgi
/// chunk stores `{erl_abstract_code, {AbstrCode, CompilerOpts}}`
/// and `rizer-beam-format` already pulls `AbstrCode` out as a bare
/// form list. The `{raw_abstract_v1, Forms}` shape is a `beam_lib`
/// compatibility wrapper for callers asking for the legacy
/// `abstract_code` chunk name; it never appears at this crate's
/// input boundary.
pub fn parse_forms(_forms: Term) -> Result<Module, ParseError> {
    todo!("phase 2 item 18: form-list decoding into Module")
}

/// Parse a single form term. Useful for tests, REPL-driven
/// exploration, and consumers that want to validate one form at a
/// time without building a full [`Module`].
pub fn parse_form(_term: Term) -> Result<Form, ParseError> {
    todo!("phase 2 item 18: per-form decoding")
}
