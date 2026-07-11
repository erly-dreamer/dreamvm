//! [`ReplyTo`] -- the typed reply capability (DATA, not a connection).

use dreamvm_bif_traits::pole::Pole;
use dreamvm_bif_traits::{BifProcess, Env};
use dreamvm_nif::Encode;
use dreamvm_term::{Pid, Ref, ReprView, Term};

/// The typed reply capability carried by [`Delivery::Call`](crate::Delivery::Call).
///
/// DATA, not a connection: the receiver answers without knowing who asked or
/// what language they speak. A deferred reply is just keeping the `ReplyTo` and
/// answering later -- no machinery. On the wire this is the gen_call reply
/// idiom, so a late reply after a caller timeout drops silently,
/// BEAM-faithfully.
///
/// Private: an alias-or-pid reply target plus the correlation ref. Constructed
/// only by [`classify`](crate::classify) via [`ReplyTo::from_wire`].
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

/// Why [`ReplyTo::reply`] could not deliver.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReplyError {
    /// The reply target was structurally invalid (`erlang:send` badarg). A
    /// merely DEAD target is NOT an error -- BEAM drops that reply silently, so
    /// [`ReplyTo::reply`] returns `Ok(())` for it (the late-reply-drop
    /// semantics come free from the alias wire idiom).
    BadTarget,
}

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

    /// POLE-GENERIC: a reply is a SEND, not a suspend, so a `NoSuspend` callback
    /// replies exactly like a fiber. Consumes `self` -- one reply per capability
    /// (a late reply drops BEAM-faithfully because the alias/monitor is spent
    /// caller-side, not because of anything here).
    ///
    /// On the wire this sends `{Tag, Reply}` -- to the caller pid for the plain
    /// form, or to the alias ref (which routes to the owner) for the alias form
    /// (`gen.erl` `reply/2`, lines 549-554).
    pub fn reply<P: BifProcess, S: Pole>(
        self,
        env: &mut Env<'_, '_, P, S>,
        value: &impl Encode,
    ) -> Result<(), ReplyError> {
        let (target, msg) = self.into_reply_message(value);
        env.send(&target, msg).map_err(|_| ReplyError::BadTarget)
    }

    /// Build the reply's `(target, {Tag, Reply})` wire pair, consuming the
    /// capability. The shared core of [`reply`](Self::reply) (which then just
    /// `env.send`s the pair) -- and the seam an OFF-`Env` relay context uses
    /// (the in-scheduler specialist proof drives the reply through this pair
    /// against the real `ProcessTable`, since a scheduler test has no `Env`).
    /// Doc-hidden: not a stable author-facing API; authors reply through
    /// [`reply`](Self::reply).
    #[doc(hidden)]
    pub fn into_reply_message(self, value: &impl Encode) -> (Term, Term) {
        let reply_term = dreamvm_nif::encode_to_term(value);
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
