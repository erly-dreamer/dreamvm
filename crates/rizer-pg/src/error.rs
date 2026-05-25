//! Error type for the sans-io `pg` codec.
//!
//! Per ADR 0017, the sans-io error captures the codec-side failure modes
//! (decoder shape mismatches, encode-side RPC failures). The blocking drive
//! loop's failure modes (Connect, Adapter, RpcTimeout, NodeDown) live in
//! `rizer_pg_blocking::PgClientError`, which wraps this type via
//! `From<PgError>`.

use rizer_etf::Term;

pub use rizer_etf::TermDescription;
pub(crate) use rizer_etf::describe_term;

// ---------------------------------------------------------------------------
// PgError
// ---------------------------------------------------------------------------

/// Errors returned by the sans-io codec for the `pg` BIF family.
///
/// Covers the failure modes that surface without I/O: the `{badrpc, Reason}`
/// remote-crash envelope (`BadRpc`), decoder-shape mismatches
/// (`UnexpectedReply`, `DecodeMember`). The blocking-drive-loop failures
/// (Connect, Adapter, RpcTimeout, NodeDown) live in
/// `rizer_pg_blocking::PgClientError`, which wraps this type.
#[derive(Debug, thiserror::Error)]
pub enum PgError {
    /// The remote node wrapped the reply in a `{badrpc, Reason}` envelope.
    ///
    /// OTP's `rpc:call/4` wraps remote crashes and nodedown failures in this
    /// shape (`rpc.erl::execute_call/3` lines 306-323 and
    /// `rpcify_exception/1` lines 550-563). The `reason` field preserves the
    /// full reason term so consumers can distinguish `nodedown` from
    /// `{'EXIT', system_limit}` and other crash shapes.
    ///
    /// For `which_groups`, the `{badrpc, {'EXIT', {badarg, _}}}` shape also
    /// surfaces here (unknown scope: `pg.erl` lines 411-413 has no
    /// `try`/`catch` around its `ets:match` call). `get_members` and
    /// `get_local_members` catch `error:badarg` internally and return `[]` for
    /// unknown scopes, so they produce this variant only for genuine crashes.
    #[error("remote RPC error in {call}: {{badrpc, {reason:?}}}")]
    BadRpc {
        /// The remote call that returned the badrpc envelope.
        call: &'static str,
        /// The reason term from `{badrpc, Reason}`. Boxed so this variant
        /// stays the same size as the others.
        reason: Box<Term>,
    },

    /// RPC reply was an unexpected shape. The two real-world triggers are:
    ///
    /// 1. **`which_groups` against an unknown scope.** `pg:which_groups/1`
    ///    (`pg.erl` lines 411-413) has **no `try`/`catch`** around its
    ///    `ets:match` call, so an unknown scope lets the ETS `badarg`
    ///    propagate; the rex worker exits and the reply arrives as
    ///    `{badrpc, {'EXIT', {badarg, _}}}`. This now surfaces as `BadRpc`.
    /// 2. **Malformed envelope.** A reply term that is not a list at
    ///    all -- e.g. a bare atom or tuple where the wire shape demands
    ///    `[Term]` or `[pid()]`.
    #[error("unexpected reply to {call}: {term:?}")]
    UnexpectedReply {
        /// The remote call whose reply was malformed.
        call: &'static str,
        /// The reply term as received. Boxed so error variants stay small.
        term: Box<Term>,
    },

    /// An element of the member list was not a `Pid`.
    ///
    /// The wire shape of both `get_members` and `get_local_members` is a
    /// proper list of pids; a non-pid element triggers this variant.
    #[error("decode failed for member in {call}: {got}")]
    DecodeMember {
        /// The remote call whose reply contained the bad element.
        call: &'static str,
        /// Description of the unexpected element shape.
        got: TermDescription,
    },
}

// ---------------------------------------------------------------------------
// Unit tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use rizer_symbols::Atom;

    fn known_atom(s: &str) -> Atom {
        Atom::from_utf8(s.as_bytes()).unwrap()
    }

    #[test]
    fn unexpected_reply_displays_call_name() {
        let err = PgError::UnexpectedReply {
            call: "pg:which_groups",
            term: Box::new(Term::Atom(known_atom("badrpc"))),
        };
        let msg = err.to_string();
        assert!(msg.contains("pg:which_groups"), "{msg}");
    }

    #[test]
    fn decode_member_displays_call_and_got() {
        let err = PgError::DecodeMember {
            call: "pg:get_members",
            got: TermDescription::Atom("not_a_pid".to_owned()),
        };
        let msg = err.to_string();
        assert!(msg.contains("pg:get_members"), "{msg}");
        assert!(msg.contains("not_a_pid"), "{msg}");
    }

    #[test]
    fn describe_term_atom() {
        let t = Term::Atom(known_atom("hello"));
        assert_eq!(describe_term(&t), TermDescription::Atom("hello".to_owned()));
    }

    #[test]
    fn describe_term_small_integer() {
        let t = Term::SmallInteger(42);
        assert_eq!(describe_term(&t), TermDescription::Integer(42));
    }

    #[test]
    fn describe_term_tuple() {
        let t = Term::Tuple(vec![Term::SmallInteger(1), Term::SmallInteger(2)]);
        assert_eq!(describe_term(&t), TermDescription::Tuple(2));
    }

    #[test]
    fn describe_term_nil() {
        assert_eq!(
            describe_term(&Term::Nil),
            TermDescription::List { length: 0 }
        );
    }

    #[test]
    fn describe_term_list() {
        let t = Term::List {
            elements: vec![Term::SmallInteger(1)],
            tail: Box::new(Term::Nil),
        };
        assert_eq!(describe_term(&t), TermDescription::List { length: 1 });
    }

    #[test]
    fn describe_term_binary() {
        let t = Term::Binary(vec![0, 1, 2]);
        assert_eq!(describe_term(&t), TermDescription::Binary { bytes: 3 });
    }

    #[test]
    fn describe_term_pid() {
        let node = known_atom("nonode@nohost");
        use rizer_symbols::Pid;
        let t = Term::Pid(Pid::new(node, 0, 0, 1));
        assert_eq!(describe_term(&t), TermDescription::Pid);
    }

    #[test]
    fn term_description_display_variants() {
        assert_eq!(
            TermDescription::Atom("foo".into()).to_string(),
            "atom `foo`"
        );
        assert_eq!(TermDescription::Integer(42).to_string(), "integer 42");
        assert_eq!(TermDescription::Tuple(3).to_string(), "tuple/3");
        assert_eq!(TermDescription::List { length: 2 }.to_string(), "list(2)");
        assert_eq!(TermDescription::Map { entries: 4 }.to_string(), "map(4)");
        assert_eq!(
            TermDescription::Binary { bytes: 8 }.to_string(),
            "binary(8)"
        );
        assert_eq!(TermDescription::Pid.to_string(), "pid");
        assert_eq!(TermDescription::OtherShape.to_string(), "other term shape");
    }
}
