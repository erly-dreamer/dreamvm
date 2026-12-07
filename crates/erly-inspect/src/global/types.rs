//! Typed argument shapes for the `global` mutation BIFs.
//!
//! - [`LockId`] -- the `{ResourceId, LockRequesterId}` 2-tuple identifying
//!   a `global` lock, used by `set_lock/1,2,3` and `del_lock/1,2`.
//! - [`LockRetries`] -- the finite retry count or `infinity` option accepted
//!   by `set_lock/3`.
//!
//! No outcome enum is needed here (contrast `erly-pg`'s `LeaveOutcome`):
//! `register_name/2` returns a plain `bool` (`yes` -> `true` / `no` ->
//! `false`); `unregister_name/1` and `re_register_name/2` always return a
//! single literal atom (`ok` / `yes` respectively) and decode to `()`;
//! `set_lock/1,2,3` returns a plain `bool` (`boolean()` per the OTP spec);
//! `del_lock/1,2` always returns the literal atom `true` and decodes to
//! `()`. Only the lock identity itself earns a dedicated type.

use erly_etf::Term;

// ---------------------------------------------------------------------------
// LockId
// ---------------------------------------------------------------------------

/// A lock id used by `global:set_lock/1,2,3` and `global:del_lock/1,2`.
///
/// Wraps the `{ResourceId, LockRequesterId}` 2-tuple per `global.erl`'s
/// `id()` type (`-type id() :: {ResourceId :: term(), LockRequesterId ::
/// term()}`, line 575). Both fields are arbitrary `term()`.
///
/// # Equality scope
///
/// Rust's `PartialEq`/`Eq` compare the stored ETF `Term` fields, so two
/// ids are equal only when their ETF representations match exactly (a
/// `SmallInteger(1)` differs from an `Integer(1)`). OTP decodes both
/// integer encodings to the same BEAM term before lock lookup, so the
/// peer matches locks on decoded term equality -- a wider equality than
/// this struct's.
///
/// OTP's note (`global.erl` lines 620-625) warns against using `dist_ac`,
/// `global`, `mnesia_adjust_log_writes`, or `mnesia_table_lock` as
/// `resource_id` -- those names are reserved for OTP's own internal
/// locking.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LockId {
    /// The resource being locked.
    pub resource_id: Term,
    /// The requester term that, together with `resource_id`, identifies the
    /// lock when matching (any term is legal per the OTP type). It is not
    /// the owning process: OTP's `global` records and monitors the calling
    /// pid of `set_lock` separately from this term.
    pub requester_id: Term,
}

impl LockId {
    /// Construct a `LockId` from its two term fields.
    pub fn new(resource_id: Term, requester_id: Term) -> Self {
        Self {
            resource_id,
            requester_id,
        }
    }

    /// Consume this id into the wire shape
    /// `{ResourceId, LockRequesterId}`.
    pub(crate) fn into_term(self) -> Term {
        Term::Tuple(vec![self.resource_id, self.requester_id])
    }
}

// ---------------------------------------------------------------------------
// LockRetries
// ---------------------------------------------------------------------------

/// Retry policy for `global:set_lock/3`.
///
/// [`Finite(0)`](Self::Finite) makes one immediate acquisition attempt and
/// returns `false` when another requester holds the resource. A positive
/// finite value permits that many retries after the first attempt.
/// [`Infinity`](Self::Infinity) retries until the lock is acquired.
///
/// OTP accepts any non-negative Erlang integer. The finite Rust surface uses
/// `u64`; values above `i32::MAX` encode losslessly as ETF bignums.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LockRetries {
    /// Retry at most this many times after the initial attempt.
    Finite(u64),
    /// Retry until the lock is acquired.
    Infinity,
}

#[cfg(test)]
mod tests {
    use super::*;
    use erly_symbols::Atom;

    #[test]
    fn lock_id_into_term_is_two_tuple() {
        let id = LockId::new(
            Term::Atom(Atom::known("my_resource")),
            Term::SmallInteger(1),
        );
        let t = id.into_term();
        match &t {
            Term::Tuple(elems) => {
                assert_eq!(elems.len(), 2);
                assert_eq!(elems[0], Term::Atom(Atom::known("my_resource")));
                assert_eq!(elems[1], Term::SmallInteger(1));
            }
            other => panic!("expected tuple, got {other:?}"),
        }
    }

    #[test]
    fn lock_id_clone_and_eq() {
        let a = LockId::new(Term::Atom(Atom::known("r")), Term::Atom(Atom::known("me")));
        let b = a.clone();
        assert_eq!(a, b);
    }

    #[test]
    fn lock_retries_clone_copy_and_eq() {
        let retries = LockRetries::Finite(3);
        let copied = retries;
        assert_eq!(retries, copied);
        assert_ne!(retries, LockRetries::Infinity);
    }
}
