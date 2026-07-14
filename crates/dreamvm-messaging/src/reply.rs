//! Reply capabilities for received gen_call requests.

use dreamvm_bif_traits::EnvOps;
use dreamvm_nif::Encode;
use dreamvm_term::{Pid, Ref, ReprView, Term};

/// The reply capability carried by [`Delivery::Call`](crate::Delivery::Call).
///
/// The receiver can answer without knowing whether the caller is Rust, Erlang,
/// or Elixir. Keep the value to reply later. A reply sent after the caller's
/// alias expires is dropped, matching OTP's gen_call behavior.
///
/// The capability contains an alias-or-pid reply target and its correlation
/// ref. [`classify`](crate::classify) constructs it from a valid gen_call
/// envelope.
pub struct ReplyTo {
    /// The caller pid (element 0 of the `{FromPid, Tag}` From tuple). The reply
    /// TARGET for the plain-ref form.
    from_pid: Pid,
    /// The correlation ref: the reply tag (plain form) or the ref inside
    /// `[alias | Ref]` (alias form), and the reply TARGET for the alias form.
    reply_ref: Ref,
    /// Whether the From `Tag` was the OTP-24+ `[alias | Ref]` improper list. It
    /// selects the reply target (alias ref vs caller pid) and the tag shape
    /// sent back at element 0 of `{Tag, Reply}`.
    alias: bool,
}

/// A runtime capable of delivering a reply after work leaves its process home.
///
/// Process contexts provide their own `reply` methods so ordinary replies keep
/// the process pid as their sender. A detached task that owns a [`ReplyTo`] can
/// use a host instead; `dreamvm-host-runtime` implements this trait for `Node`.
pub trait ReplyHost {
    /// Why a delivery failed (the host's own transport error).
    type Error;

    /// Deliver the pre-built reply `msg` to `target`.
    ///
    /// `target` is either the caller pid for the plain-reference form or a
    /// process alias reference for the OTP 24+ alias form. Delivery to a spent
    /// alias succeeds without producing a mailbox message.
    fn deliver(&self, target: Term, msg: Term) -> Result<(), Self::Error>;
}

/// Why [`ReplyTo::reply`] could not deliver.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReplyError {
    /// The reply target was structurally invalid. A dead pid or spent alias is
    /// not an error; the reply is dropped.
    BadTarget,
}

impl std::fmt::Display for ReplyError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::BadTarget => f.write_str("reply target was neither a pid nor a process alias"),
        }
    }
}

impl std::error::Error for ReplyError {}

impl ReplyTo {
    /// Parse a `{FromPid, Tag}` From tuple into a [`ReplyTo`], or `None` if it
    /// is not a well-formed From (`gen.erl` `From()` shape). `Tag` is EITHER a
    /// plain `reference()` OR the OTP-24+ `[alias | Ref]` improper list.
    pub(crate) fn from_wire(from: &Term) -> Option<ReplyTo> {
        let ReprView::Tuple(from_elems) = from.view() else {
            return None;
        };
        if from_elems.len() != 2 {
            return None;
        }
        let from_pid = from_elems[0].as_pid()?.clone();
        let (reply_ref, alias) = parse_reply_tag(&from_elems[1])?;
        Some(ReplyTo {
            from_pid,
            reply_ref,
            alias,
        })
    }

    /// Reply through an in-scheduler environment.
    ///
    /// The method consumes the capability, allowing one reply. It does not
    /// suspend, so it is available from non-suspending callbacks.
    ///
    /// On the wire this sends `{Tag, Reply}` -- to the caller pid for the plain
    /// form, or to the alias ref (which routes to the owner) for the alias form
    /// (`gen.erl` `reply/2`, lines 549-554).
    ///
    /// The generic accepts both concrete environments and `&mut dyn EnvOps`.
    ///
    /// # Errors
    ///
    /// Returns [`ReplyError::BadTarget`] when the environment rejects the
    /// reply target as structurally invalid.
    pub fn reply<E: EnvOps + ?Sized>(
        self,
        env: &mut E,
        value: impl Encode,
    ) -> Result<(), ReplyError> {
        let (target, msg) = self.into_reply_message(value);
        env.send(&target, msg).map_err(|_| ReplyError::BadTarget)
    }

    /// Reply through a runtime [`ReplyHost`].
    ///
    /// Use this after moving the capability into work detached from the
    /// receiving process. Inside a process body, prefer that body's `reply`
    /// method so tracing and other sender-sensitive behavior retain the
    /// process identity. This method consumes the capability and returns the
    /// host's delivery error unchanged.
    pub fn reply_via<H: ReplyHost>(self, host: &H, value: impl Encode) -> Result<(), H::Error> {
        let (target, msg) = self.into_reply_message(value);
        host.deliver(target, msg)
    }

    /// Build the encoded `(target, {Tag, Reply})` pair used by reply hosts.
    ///
    /// This is runtime plumbing. Application code should use its process
    /// context's `reply` method, [`reply`](Self::reply), or
    /// [`reply_via`](Self::reply_via) for detached work.
    #[doc(hidden)]
    pub fn into_reply_message(self, value: impl Encode) -> (Term, Term) {
        let reply_term = dreamvm_nif::encode_owned_to_term(value);
        (
            self.target_term(),
            Term::tuple2(self.tag_term(), reply_term),
        )
    }

    /// The reply TAG term placed at element 0 of `{Tag, Reply}`: a bare ref
    /// (plain form) or the `[alias | Ref]` improper list (alias form).
    fn tag_term(&self) -> Term {
        let r = Term::reference(self.reply_ref.clone());
        if self.alias {
            Term::cons(alias_atom(), r)
        } else {
            r
        }
    }

    /// The reply SEND target: the alias ref (alias form -- routes to the owner
    /// via the alias registry) or the caller pid (plain form).
    fn target_term(&self) -> Term {
        if self.alias {
            Term::reference(self.reply_ref.clone())
        } else {
            Term::pid(self.from_pid.clone())
        }
    }
}

/// Parse a gen_call reply `Tag`: a bare `reference()` (plain form -> `false`)
/// or the `[alias | Ref]` improper list (alias form -> `true`). Returns the
/// correlation ref and whether it was the alias form.
fn parse_reply_tag(tag: &Term) -> Option<(Ref, bool)> {
    match tag.view() {
        // Plain-ref From (`gen.erl` local-infinity `do_call/4`): `Tag = Mref`.
        ReprView::Ref(r) => Some((r.clone(), false)),
        // Alias From (`gen.erl` general/timeout `do_call/4`): `Tag = [alias | Mref]`
        // -- an improper list, atom `alias` at head, the ref at the tail.
        ReprView::Cons(head, tail) => {
            let is_alias = head.as_atom().map(|a| a.atom().as_str()) == Some("alias");
            let r = tail.as_reference()?;
            is_alias.then(|| (r.clone(), true))
        }
        _ => None,
    }
}

/// The atom `alias` (first-party name -> untabled; bounded by the type).
#[inline]
fn alias_atom() -> Term {
    Term::atom(erly_symbols::Atom::known("alias"))
}
