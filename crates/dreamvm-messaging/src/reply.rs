//! Reply capabilities for received gen_call requests.

use dreamvm_bif_traits::EnvOps;
use dreamvm_nif::Encode;
use dreamvm_term::{Pid, Ref, ReprView, Term};
use std::sync::Arc;

/// Opaque identity for the VM that produced a process-home reply capability.
///
/// Runtime crates share one value across every scheduler and host handle for a
/// VM. Application code never constructs or inspects it.
#[doc(hidden)]
#[derive(Clone)]
pub struct ReplyScope(Arc<()>);

impl ReplyScope {
    /// Create a scope for one VM runtime.
    #[doc(hidden)]
    #[must_use]
    pub fn new() -> Self {
        Self(Arc::new(()))
    }

    /// Whether two handles belong to the same VM runtime.
    #[doc(hidden)]
    #[must_use]
    pub fn same_vm(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl Default for ReplyScope {
    fn default() -> Self {
        Self::new()
    }
}

impl std::fmt::Debug for ReplyScope {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ReplyScope(..)")
    }
}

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
    /// The VM whose process-home receive path classified this capability.
    /// `None` is reserved for the immediate in-scheduler [`Self::reply`] path,
    /// where the caller classified a raw envelope against its current `Env`.
    scope: Option<ReplyScope>,
}

/// Why a process-home reply capability could not be used with a runtime.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReplyScopeError {
    /// The capability was parsed from a raw term rather than received through
    /// a process context.
    Unbound,
    /// The capability belongs to a different VM runtime.
    ForeignVm,
}

impl std::fmt::Display for ReplyScopeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unbound => f.write_str("reply capability is not bound to a VM"),
            Self::ForeignVm => f.write_str("reply capability belongs to another VM"),
        }
    }
}

impl std::error::Error for ReplyScopeError {}

/// Why [`ReplyTo::reply`] could not deliver.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReplyError {
    /// The reply target was structurally invalid. A dead pid or spent alias is
    /// not an error; the reply is dropped.
    BadTarget,
    /// A process-home capability was passed to the immediate `Env` reply path.
    /// Use the originating process context or `Node` handle instead.
    ProcessHomeCapability,
}

impl std::fmt::Display for ReplyError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::BadTarget => f.write_str("reply target was neither a pid nor a process alias"),
            Self::ProcessHomeCapability => f.write_str(
                "process-home reply capability requires its originating context or Node",
            ),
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
            scope: None,
        })
    }

    /// Bind a parsed capability to the VM whose process context received it.
    #[doc(hidden)]
    #[must_use]
    pub fn bind_scope(mut self, scope: &ReplyScope) -> Self {
        self.scope = Some(scope.clone());
        self
    }

    /// Check that this capability belongs to `scope`.
    #[doc(hidden)]
    pub fn check_scope(&self, scope: &ReplyScope) -> Result<(), ReplyScopeError> {
        match &self.scope {
            None => Err(ReplyScopeError::Unbound),
            Some(own) if own.same_vm(scope) => Ok(()),
            Some(_) => Err(ReplyScopeError::ForeignVm),
        }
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
    /// reply target as structurally invalid. A capability received through a
    /// process home returns [`ReplyError::ProcessHomeCapability`]; answer it
    /// through that process context or its `Node` instead.
    pub fn reply<E: EnvOps + ?Sized>(
        self,
        env: &mut E,
        value: impl Encode,
    ) -> Result<(), ReplyError> {
        if self.scope.is_some() {
            return Err(ReplyError::ProcessHomeCapability);
        }
        let (target, msg) = self.into_reply_message(value);
        env.send(&target, msg).map_err(|_| ReplyError::BadTarget)
    }

    /// Build a reply after verifying the VM which owns the capability.
    #[doc(hidden)]
    pub fn into_reply_message_for(
        self,
        scope: &ReplyScope,
        value: impl Encode,
    ) -> Result<(Term, Term), ReplyScopeError> {
        self.check_scope(scope)?;
        Ok(self.into_reply_message(value))
    }

    /// Build the encoded `(target, {Tag, Reply})` pair used by reply hosts.
    ///
    /// This is runtime plumbing. Application code should use its process
    /// context's `reply` method, [`reply`](Self::reply), or `Node::reply` for
    /// detached work.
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
