//! `code` submodule -- OTP code server mutations.
//!
//! Delegates wire encoding and reply decoding to `erly-code` (the ready
//! ADR-0017 sans-io codec crate). Types `PurgeResult` and `SoftPurgeResult`
//! are re-exports so the two crates cannot drift on wire shape.
//!
//! Wraps:
//! - `code:purge/1` -- kill processes running old code and purge the module.
//! - `code:soft_purge/1` -- purge only if no processes are running old code.
//!
//! Reference: `lib/kernel/src/code.erl`.
//!
//! `HCR-safety / hot-code-reload lattice` is out of domain here; this crate
//! exposes the primitives. A higher-tier consumer is responsible for any
//! safety analysis.

use erly_rpc::{PendingId, Rpc};
use erly_symbols::Atom;

use crate::error::{MutateError, ReplyParseError};
use crate::{DistMessage, ReplyParser};

// ---------------------------------------------------------------------------
// Re-exports from erly-code (ADR 0017 codec delegation)
// ---------------------------------------------------------------------------

/// Result of `code:purge/1`.
///
/// `erly-code` owns the canonical type.
pub use erly_code::PurgeResult;

/// Result of `code:soft_purge/1`.
///
/// `erly-code` owns the canonical type.
pub use erly_code::SoftPurgeResult;

// ---------------------------------------------------------------------------
// Reply-parse error mapping
// ---------------------------------------------------------------------------

fn map_code_error(_e: erly_code::CodeError) -> ReplyParseError {
    // Map the erly-code error to our local error type. We can't carry the
    // typed CodeError directly without adding it as a variant; instead map
    // to the closest shape. For decode errors the `context` string is enough.
    ReplyParseError::UnexpectedShape {
        context: "code codec error",
        got: erly_etf::TermDescription::OtherShape,
    }
}

// ---------------------------------------------------------------------------
// Public verbs
// ---------------------------------------------------------------------------

/// Build a request for `code:purge/1`.
///
/// Kills all processes still running old code and purges the module.
/// Reply: `true | false` (whether old code existed).
///
/// Delegates to `erly_code::encode_purge_call` + `parse_purge_reply`.
pub fn purge(
    rpc: &mut Rpc,
    module: Atom,
) -> Result<(PendingId, DistMessage, ReplyParser<PurgeResult>), MutateError> {
    let env = erly_code::encode_purge_call(&module);
    let (id, msg) = rpc.call(env.module, env.function, env.args);
    let parser = ReplyParser::new(move |t| erly_code::parse_purge_reply(t).map_err(map_code_error));
    Ok((id, msg, parser))
}

/// Build a request for `code:soft_purge/1`.
///
/// Purges the module only if no processes are currently running old code.
/// Reply: `true | false` (`SoftPurgeResult::Purged` / `BlockedByProcess`).
///
/// Delegates to `erly_code::encode_soft_purge_call` + `parse_soft_purge_reply`.
pub fn soft_purge(
    rpc: &mut Rpc,
    module: Atom,
) -> Result<(PendingId, DistMessage, ReplyParser<SoftPurgeResult>), MutateError> {
    let env = erly_code::encode_soft_purge_call(&module);
    let (id, msg) = rpc.call(env.module, env.function, env.args);
    let parser =
        ReplyParser::new(move |t| erly_code::parse_soft_purge_reply(t).map_err(map_code_error));
    Ok((id, msg, parser))
}

// ---------------------------------------------------------------------------
// Unit tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use erly_etf::Term;
    use erly_rpc::LocalCaller;
    use erly_symbols::NodeName;

    fn test_rpc() -> Rpc {
        let caller = LocalCaller::try_from_raw(NodeName::parse("test@host").expect("valid"), 7)
            .expect("nonzero");
        Rpc::new(caller, false)
    }

    fn atom_t(s: &str) -> Term {
        Term::Atom(Atom::from_utf8(s.as_bytes()).unwrap())
    }

    // --- purge ---

    #[test]
    fn purge_true_reply() {
        let mut rpc = test_rpc();
        let (_id, _msg, parser) = purge(&mut rpc, Atom::from_utf8(b"mymod").unwrap()).unwrap();
        // PurgeResult::OldCode means old code existed and was purged.
        let result = parser.parse(atom_t("true")).unwrap();
        // The parser interprets `true` as OldCode and `false` as NoOldCode.
        // Just check it doesn't error.
        let _ = result;
    }

    #[test]
    fn purge_false_reply() {
        let mut rpc = test_rpc();
        let (_id, _msg, parser) = purge(&mut rpc, Atom::from_utf8(b"mymod").unwrap()).unwrap();
        let result = parser.parse(atom_t("false")).unwrap();
        let _ = result;
    }

    // --- soft_purge ---

    #[test]
    fn soft_purge_true_reply() {
        let mut rpc = test_rpc();
        let (_id, _msg, parser) = soft_purge(&mut rpc, Atom::from_utf8(b"mymod").unwrap()).unwrap();
        let result = parser.parse(atom_t("true")).unwrap();
        // `true` = Purged (no processes blocking)
        assert_eq!(result, SoftPurgeResult::Purged);
    }

    #[test]
    fn soft_purge_false_reply() {
        let mut rpc = test_rpc();
        let (_id, _msg, parser) = soft_purge(&mut rpc, Atom::from_utf8(b"mymod").unwrap()).unwrap();
        let result = parser.parse(atom_t("false")).unwrap();
        // `false` = blocked by a process running old code
        assert_eq!(result, SoftPurgeResult::BlockedByProcess);
    }
}
