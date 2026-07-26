//! Reply capabilities for received gen_call requests.

use dreamvm_bif_traits::EnvOps;
use dreamvm_nif::Encode;
use dreamvm_term::{OffHeapTerm, Pid, Ref, ReprView, Term, VmIdentityDomain};

/// Opaque identity for the VM that produced a process-home reply capability.
///
/// Runtime crates share one value across every scheduler and host handle for a
/// VM. Application code never constructs or inspects it.
#[doc(hidden)]
#[derive(Clone)]
pub struct ReplyScope(VmIdentityDomain);

impl ReplyScope {
    /// Create a scope for one VM runtime.
    #[doc(hidden)]
    #[must_use]
    pub fn new() -> Self {
        Self(VmIdentityDomain::new())
    }

    /// Bind reply capabilities to an existing VM identity.
    #[doc(hidden)]
    #[must_use]
    pub fn from_domain(domain: VmIdentityDomain) -> Self {
        Self(domain)
    }

    /// Whether two handles belong to the same VM runtime.
    #[doc(hidden)]
    #[must_use]
    pub fn same_vm(&self, other: &Self) -> bool {
        self.0.same_vm(&other.0)
    }

    /// Borrow the canonical VM identity behind this purpose-specific scope.
    #[doc(hidden)]
    #[must_use]
    pub fn domain(&self) -> &VmIdentityDomain {
        &self.0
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
/// A native process answers through its async, thread, or fiber context. Move
/// the capability into detached work only when that work also has the
/// originating VM's `Node` handle. [`Self::reply_in_env`] is the narrower path
/// for a raw gen-call envelope parsed inside an in-scheduler native call; it
/// rejects capabilities received through a process home.
///
/// The capability contains an alias-or-pid reply target and its correlation
/// ref. [`classify`](crate::classify) constructs it from a valid gen_call
/// envelope.
#[derive(Debug)]
pub struct ReplyTo {
    /// The caller pid (element 0 of the `{FromPid, Tag}` From tuple). The reply
    /// target for the plain-reference form.
    from_pid: Pid,
    /// The correlation ref: the reply tag (plain form) or the alias ref inside
    /// either alias-tag form, and the reply target for the alias forms.
    reply_ref: Ref,
    /// The complete reply tag. Keeping the detached term matters for
    /// `gen_server:multi_call/4`, whose tag also carries its monitor ref.
    reply_tag: OffHeapTerm,
    /// Whether the From `Tag` routes through a process alias. It selects the
    /// reply target (alias ref vs caller pid); `reply_tag` preserves the exact
    /// tag sent back at element 0 of `{Tag, Reply}`.
    alias: bool,
    /// The VM whose process-home receive path classified this capability.
    /// `None` is reserved for the immediate in-scheduler
    /// [`Self::reply_in_env`] path, where the caller classified a raw envelope
    /// against its current `Env`.
    scope: Option<ReplyScope>,
}

/// The only two destinations an OTP reply capability can name.
///
/// Runtime adapters use this typed form to route a detached reply without
/// rebuilding a generic term and parsing it again. It stays behind
/// [`crate::runtime`]; native process authors use the opaque [`ReplyTo`]
/// capability instead.
#[doc(hidden)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReplyTarget {
    /// Reply to the caller pid used by the plain-reference gen-call form.
    Pid(erly_symbols::Pid),
    /// Reply through the process alias used by timeout-aware gen calls.
    Alias(erly_symbols::Ref),
}

impl ReplyTarget {
    fn into_term(self) -> Term {
        match self {
            Self::Pid(pid) => Term::pid(Pid::new(pid)),
            Self::Alias(reference) => Term::reference(Ref::new(reference)),
        }
    }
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

/// Why [`ReplyTo::reply_in_env`] could not deliver.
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
    /// is not a well-formed From (`gen.erl` `From()` shape). This accepts every
    /// `gen:reply_tag()` form: a plain reference, `[alias | Ref]`, or an
    /// improper list whose head is `[alias | Ref]`.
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
            reply_tag: OffHeapTerm::detach(&from_elems[1]),
            alias,
            scope: None,
        })
    }

    /// Bind a parsed capability to the VM whose process context received it.
    #[must_use]
    pub(crate) fn bind_scope(mut self, scope: &ReplyScope) -> Self {
        self.scope = Some(scope.clone());
        self
    }

    /// Check that this capability belongs to `scope`.
    pub(crate) fn check_scope(&self, scope: &ReplyScope) -> Result<(), ReplyScopeError> {
        match &self.scope {
            None => Err(ReplyScopeError::Unbound),
            Some(own) if own.same_vm(scope) => Ok(()),
            Some(_) => Err(ReplyScopeError::ForeignVm),
        }
    }

    /// Reply to an unscoped raw envelope through an in-scheduler environment.
    ///
    /// The method consumes the capability, allowing one reply. It is for a
    /// capability obtained by applying [`crate::classify`] to a raw gen-call
    /// envelope in the current native call. It does not suspend.
    ///
    /// On the wire this sends `{Tag, Reply}`: to the caller pid for the plain
    /// form, or to the alias ref (which routes to its owner) for the alias form
    /// (`gen:reply/2`).
    ///
    /// The generic accepts both concrete environments and `&mut dyn EnvOps`.
    ///
    /// # Errors
    ///
    /// Returns [`ReplyError::BadTarget`] when the environment rejects the
    /// reply target as structurally invalid. A capability received through a
    /// process home returns [`ReplyError::ProcessHomeCapability`]; answer it
    /// through that process context or its `Node` instead.
    pub fn reply_in_env<E: EnvOps + ?Sized>(
        self,
        env: &mut E,
        value: impl Encode,
    ) -> Result<(), ReplyError> {
        let (target, msg) = self.into_unscoped_reply_message(value)?;
        env.send(&target, msg).map_err(|_| ReplyError::BadTarget)
    }

    /// Build a reply after verifying the VM which owns the capability.
    #[doc(hidden)]
    pub fn into_reply_message_for(
        self,
        scope: &ReplyScope,
        value: impl Encode,
    ) -> Result<(Term, Term), ReplyScopeError> {
        let (target, message) = self.into_scoped_reply_parts(scope, value)?;
        Ok((target.into_term(), message))
    }

    pub(crate) fn into_scoped_reply_parts(
        self,
        scope: &ReplyScope,
        value: impl Encode,
    ) -> Result<(ReplyTarget, Term), ReplyScopeError> {
        self.check_scope(scope)?;
        Ok(self.build_reply_parts(value))
    }

    /// Build a reply from a capability parsed directly from a raw envelope.
    ///
    /// Runtime test plumbing and the in-scheduler fiber fallback use this path
    /// when no VM scope exists. A capability received through a process home
    /// must instead go through [`Self::into_reply_message_for`].
    ///
    /// # Errors
    ///
    /// Returns [`ReplyError::ProcessHomeCapability`] rather than bypassing the
    /// VM ownership check on a scoped capability.
    #[doc(hidden)]
    pub fn into_unscoped_reply_message(
        self,
        value: impl Encode,
    ) -> Result<(Term, Term), ReplyError> {
        if self.scope.is_some() {
            return Err(ReplyError::ProcessHomeCapability);
        }
        Ok(self.build_reply_message(value))
    }

    /// Build a reply around an already encoded DREAM term.
    ///
    /// Runtime adapters use this to preserve the complete reply tag without
    /// translating a typed callback result through ETF.
    pub(crate) fn into_unscoped_reply_term(self, value: Term) -> Result<(Term, Term), ReplyError> {
        if self.scope.is_some() {
            return Err(ReplyError::ProcessHomeCapability);
        }
        Ok(self.build_reply_term(value))
    }

    fn build_reply_message(self, value: impl Encode) -> (Term, Term) {
        let (target, message) = self.build_reply_parts(value);
        (target.into_term(), message)
    }

    fn build_reply_parts(self, value: impl Encode) -> (ReplyTarget, Term) {
        let target = self.reply_target();
        let tag = self.reply_tag.into_term();
        let message = Term::tuple2(tag, dreamvm_nif::encode_owned_to_term(value));
        (target, message)
    }

    fn build_reply_term(self, reply_term: Term) -> (Term, Term) {
        let target = self.reply_target().into_term();
        let tag = self.reply_tag.into_term();
        (target, Term::tuple2(tag, reply_term))
    }

    fn reply_target(&self) -> ReplyTarget {
        if self.alias {
            ReplyTarget::Alias(self.reply_ref.inner().clone())
        } else {
            ReplyTarget::Pid(self.from_pid.inner().clone())
        }
    }
}

/// Parse the three `gen:reply_tag()` forms documented by OTP. Returns the
/// correlation/alias ref and whether replies route through the alias.
fn parse_reply_tag(tag: &Term) -> Option<(Ref, bool)> {
    match tag.view() {
        // Plain-ref From (`gen.erl` local-infinity `do_call/4`): `Tag = Mref`.
        ReprView::Ref(r) => Some((r.clone(), false)),
        // Alias From (`gen.erl` general/timeout `do_call/4`):
        // `Tag = [alias | Mref]`.
        _ if alias_ref(tag).is_some() => Some((alias_ref(tag)?, true)),
        // `gen_server:multi_call/4`: `Tag = [[alias | Alias] | MonitorRef]`.
        ReprView::Cons(head, _) => Some((alias_ref(head)?, true)),
        _ => None,
    }
}

fn alias_ref(tag: &Term) -> Option<Ref> {
    let ReprView::Cons(head, tail) = tag.view() else {
        return None;
    };
    if head.as_atom().map(|a| a.atom().as_str()) == Some("alias") {
        tail.as_reference().cloned()
    } else {
        None
    }
}
