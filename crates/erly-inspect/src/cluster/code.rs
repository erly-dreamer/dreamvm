//! `code` submodule: code-server introspection verbs.
//!
//! Wraps:
//! - `code:all_loaded/0` (loaded modules and their source locations)
//! - `code:module_status/0` (bulk module status)
//!
//! Delegates envelope encoding and reply decoding to the crate-local
//! `crate::code` module so the code BIF wire shape lives in one place.
//! Maps `CodeError` onto `ReplyParseError` via the same
//! `TermDescription`-translating pattern used by `cluster::system` and
//! `cluster::app`.

use crate::code::{
    CodeError, encode_all_loaded_call, encode_module_status_all_call, encode_which_call,
    parse_all_loaded_reply, parse_module_status_all_reply, parse_which_reply,
};
use crate::deps::erly_erldist::DistMessage;
use crate::deps::erly_rpc::{PendingId, Rpc};
use erly_symbols::Atom;

use crate::cluster::{
    ReplyParser,
    error::{ClusterError, ReplyParseError},
};

/// One entry from `code:all_loaded/0`.
///
/// Re-exported from `erly_inspect::code` so callers of `erly_inspect::cluster` need not
/// name the codec module directly.
pub use crate::code::ModuleEntry;

/// Where a module's object code lives.
///
/// Re-exported from `erly_inspect::code`.
pub use crate::code::ModuleSource;

/// The status returned by `code:module_status/0`.
///
/// Re-exported from `erly_inspect::code`.
pub use crate::code::ModuleStatus;

/// Build a request for `code:all_loaded/0`.
///
/// Reply is a list of `{Module, Filename}` pairs where `Filename` is the
/// module's recorded origin: a charlist path, one of the origin atoms
/// `preloaded` / `cover_compiled`, or any other atom label accepted by
/// `load_binary/3`.
/// Reference: `lib/kernel/src/code.erl::all_loaded/0`.
pub fn all_loaded(
    rpc: &mut Rpc,
) -> Result<(PendingId, DistMessage, ReplyParser<Vec<ModuleEntry>>), ClusterError> {
    let env = encode_all_loaded_call();
    let (id, msg) = rpc.call(env.module, env.function, env.args);
    let parser =
        ReplyParser::new(move |t| parse_all_loaded_reply(t).map_err(reply_parse_error_from_code));
    Ok((id, msg, parser))
}

/// Build a request for `code:module_status/0`.
///
/// Reply is a list of `{Module, Status}` pairs where `Status` is one of
/// `loaded`, `modified`, `removed`, or `not_loaded`: the code server
/// samples its `all_loaded/0` snapshot first, so a module unloaded
/// between that snapshot and its status check is answered `not_loaded`
/// (`lib/kernel/src/code.erl:2055`, `:2093`).
/// Reference: `lib/kernel/src/code.erl::module_status/0`.
#[allow(clippy::type_complexity)]
pub fn module_status_all(
    rpc: &mut Rpc,
) -> Result<
    (
        PendingId,
        DistMessage,
        ReplyParser<Vec<(Atom, ModuleStatus)>>,
    ),
    ClusterError,
> {
    let env = encode_module_status_all_call();
    let (id, msg) = rpc.call(env.module, env.function, env.args);
    let parser = ReplyParser::new(move |t| {
        parse_module_status_all_reply(t).map_err(reply_parse_error_from_code)
    });
    Ok((id, msg, parser))
}

/// Build a request for `code:which(Module)`.
///
/// Returns the module's source location: `Some(ModuleSource)` when the
/// module is loaded (its recorded origin: a file path, a custom atom
/// label, `Preloaded`, or `CoverCompiled`), or, for a module that is not
/// loaded, the first code-path hit for it. `None` when the code server
/// replies `non_existing` (neither loaded nor found on the code path).
///
/// Note that a `Some` reply reflects the loaded origin without proving
/// current code-path membership: `code:which/1` consults the code path only
/// when the module is not loaded. The recorded path is not guaranteed
/// absolute: `load_binary/3` stores its `Filename` argument verbatim.
///
/// Delegates its wire shape to the crate-local `crate::code` codec's
/// `encode_which_call` / `parse_which_reply` (the same codec module as
/// `all_loaded` and `module_status_all`). The internal companion-presence probe
/// (`Session::ets_first_keys`) issues the same `code:which/1` call; this is the
/// public per-module verb a cluster-survey tool reaches for alongside
/// `all_loaded` and `module_status_all`.
///
/// Reference: `lib/kernel/src/code.erl::which/1`.
pub fn which(
    rpc: &mut Rpc,
    module: Atom,
) -> Result<(PendingId, DistMessage, ReplyParser<Option<ModuleSource>>), ClusterError> {
    let env = encode_which_call(&module);
    let (id, msg) = rpc.call(env.module, env.function, env.args);
    let parser =
        ReplyParser::new(move |t| parse_which_reply(t).map_err(reply_parse_error_from_code));
    Ok((id, msg, parser))
}

/// Map the `crate::code` sans-io codec error onto cluster's `ReplyParseError`.
///
/// Preserves the typed `TermDescription` from the source error rather than
/// collapsing everything to `TermDescription::Other`. Mirrors the pattern
/// used by `reply_parse_error_from_system_info` in `cluster::system`.
fn reply_parse_error_from_code(err: CodeError) -> ReplyParseError {
    use crate::cluster::error::TermDescription as Cluster;
    use crate::code::TermDescription as SrcTd;

    fn map_td(td: SrcTd) -> Cluster {
        match td {
            SrcTd::Atom(s) => Cluster::Atom(s),
            SrcTd::Integer(_) => Cluster::Integer,
            SrcTd::Tuple(n) => Cluster::Tuple { arity: n },
            SrcTd::List { length } => Cluster::List { length },
            SrcTd::Pid => Cluster::Pid,
            SrcTd::Port => Cluster::Port,
            SrcTd::Map { entries } => Cluster::Map { entries },
            SrcTd::NativeRecord { fields } => Cluster::NativeRecord { fields },
            SrcTd::Binary { bytes } => Cluster::Binary { bytes },
            SrcTd::BitBinary { .. } => Cluster::BitBinary,
            SrcTd::OtherShape => Cluster::Other,
        }
    }

    match err {
        CodeError::BadRpc { call, reason } => ReplyParseError::BadRpc {
            context: call,
            reason: crate::cluster::error::describe_term(&reason),
        },
        CodeError::UnexpectedReply { call, got } => ReplyParseError::UnexpectedShape {
            context: call,
            got: map_td(got),
        },
        CodeError::WrongElementType { call, got } => ReplyParseError::UnexpectedShape {
            context: call,
            got: map_td(got),
        },
        CodeError::WrongValueType { key: _, call, got } => ReplyParseError::UnexpectedShape {
            context: call,
            got: map_td(got),
        },
        CodeError::UnknownAtomValue {
            what: _,
            value,
            call,
        } => ReplyParseError::UnexpectedShape {
            context: call,
            got: Cluster::Atom(value),
        },
        CodeError::UnknownCodeMode { value, call } => ReplyParseError::UnexpectedShape {
            context: call,
            got: Cluster::Atom(value.as_str().to_owned()),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_unknown_module_status_atom() {
        let err = reply_parse_error_from_code(CodeError::UnknownAtomValue {
            what: "module_status",
            value: "weird_status".to_owned(),
            call: "code:module_status/0",
        });

        assert!(matches!(
            err,
            ReplyParseError::UnexpectedShape {
                context: "code:module_status/0",
                got: crate::cluster::TermDescription::Atom(value),
            } if value == "weird_status"
        ));
    }

    #[test]
    fn maps_unknown_code_mode_atom() {
        let err = reply_parse_error_from_code(CodeError::UnknownCodeMode {
            value: Atom::known("future_mode"),
            call: "code:get_mode",
        });

        assert!(matches!(
            err,
            ReplyParseError::UnexpectedShape {
                context: "code:get_mode",
                got: crate::cluster::TermDescription::Atom(value),
            } if value == "future_mode"
        ));
    }
}
