//! Selected move-only reply capabilities.

use std::any::Any;
use std::panic::{AssertUnwindSafe, catch_unwind};

use dreamvm_nif::__private::RegionSetTermBuildRejection;
use dreamvm_nif::{
    Encode, OwnedTerm, SelectedEncodeFailure, SelectedEncodeRecipe, SelectedEncodeRejection,
};
use dreamvm_term::{Pid, Ref, VmIdentityDomain};

/// Opaque identity for the VM that produced a process-home reply capability.
#[doc(hidden)]
#[derive(Clone)]
pub struct ReplyScope(VmIdentityDomain);

impl ReplyScope {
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

    /// Whether this scope belongs to an explicitly held VM identity.
    #[must_use]
    pub fn belongs_to(&self, domain: &VmIdentityDomain) -> bool {
        self.0.same_vm(domain)
    }
}

impl std::fmt::Debug for ReplyScope {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("ReplyScope(..)")
    }
}

/// The exact destination selected by one reply capability.
#[doc(hidden)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReplyTarget {
    /// Reply to the caller pid.
    Pid(Pid),
    /// Reply through the timeout-aware process alias.
    Alias(Ref),
}

/// Why a process-home reply capability could not be used with a runtime.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReplyScopeError {
    /// The capability or calling context is not bound to a VM.
    Unbound,
    /// The capability belongs to a different VM runtime.
    ForeignVm,
}

impl std::fmt::Display for ReplyScopeError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unbound => formatter.write_str("reply capability or context is not VM-bound"),
            Self::ForeignVm => formatter.write_str("reply capability belongs to another VM"),
        }
    }
}

impl std::error::Error for ReplyScopeError {}

/// Selected builds do not expose the synchronous environment reply path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReplyError {
    /// The selected process-home capability requires scheduler settlement.
    ProcessHomeCapability,
}

/// Panic payload retained while settling one selected semantic Node reply.
#[doc(hidden)]
pub type SelectedNodeReplyPanic = Box<dyn Any + Send + 'static>;

trait PrepareSelectedNodeReply: Send {
    fn prepare(
        &mut self,
        identity_domain: Option<&dreamvm_term::VmIdentityDomain>,
    ) -> SelectedNodeReplyPreparation;

    fn retire(self: Box<Self>) -> Option<SelectedNodeReplyPanic>;
}

struct TypedSelectedNodeReply<T> {
    source: Option<T>,
}

impl<T: Encode + Send + 'static> PrepareSelectedNodeReply for TypedSelectedNodeReply<T> {
    fn prepare(
        &mut self,
        identity_domain: Option<&dreamvm_term::VmIdentityDomain>,
    ) -> SelectedNodeReplyPreparation {
        let source = self
            .source
            .as_ref()
            .expect("a selected node reply source prepares at most once");
        let recipe = match identity_domain {
            Some(domain) => SelectedEncodeRecipe::try_from_borrowed_in(source, domain),
            None => SelectedEncodeRecipe::try_from_borrowed(source),
        };
        match recipe {
            Ok(recipe) => {
                let source = self
                    .source
                    .take()
                    .expect("successful node reply preparation retains its source");
                let incident = retire_one_contained(source);
                let retirement_incident = incident.is_some();
                if let Some(incident) = incident {
                    contain_panic_payload(incident);
                }
                SelectedNodeReplyPreparation::Ready {
                    recipe,
                    retirement_incident,
                }
            }
            Err(failure) => {
                let (owned_roles, rejection, mut incident) = failure.into_parts();
                merge_incident(&mut incident, retire_roles_contained(owned_roles));
                if incident.is_none()
                    && rejection
                        .as_ref()
                        .is_some_and(selected_encode_rejection_is_retryable)
                {
                    return SelectedNodeReplyPreparation::Retry(
                        rejection.expect("a retryable encode refusal retains its rejection"),
                    );
                }
                let source = self
                    .source
                    .take()
                    .expect("a fatal node reply preparation retains its source");
                merge_incident(&mut incident, retire_one_contained(source));
                SelectedNodeReplyPreparation::Fatal {
                    rejection,
                    incident,
                }
            }
        }
    }

    fn retire(mut self: Box<Self>) -> Option<SelectedNodeReplyPanic> {
        self.source.take().and_then(retire_one_contained)
    }
}

fn selected_encode_rejection_is_retryable(rejection: &SelectedEncodeRejection) -> bool {
    matches!(
        rejection,
        SelectedEncodeRejection::Storage
            | SelectedEncodeRejection::Plan(
                RegionSetTermBuildRejection::Capacity | RegionSetTermBuildRejection::Allocation
            )
    )
}

fn retire_one_contained<T>(value: T) -> Option<SelectedNodeReplyPanic> {
    catch_unwind(AssertUnwindSafe(|| drop(value))).err()
}

fn retire_roles_contained(mut roles: Vec<OwnedTerm>) -> Option<SelectedNodeReplyPanic> {
    let mut first = None;
    while let Some(role) = roles.pop() {
        if let Some(incident) = retire_one_contained(role) {
            if first.is_none() {
                first = Some(incident);
            } else {
                contain_panic_payload(incident);
            }
        }
    }
    first
}

fn merge_incident(
    first: &mut Option<SelectedNodeReplyPanic>,
    later: Option<SelectedNodeReplyPanic>,
) {
    let Some(later) = later else {
        return;
    };
    if first.is_none() {
        *first = Some(later);
    } else {
        contain_panic_payload(later);
    }
}

fn contain_panic_payload(payload: SelectedNodeReplyPanic) {
    if let Err(replacement) = catch_unwind(AssertUnwindSafe(|| drop(payload))) {
        std::mem::forget(replacement);
    }
}

/// One move-only, thread-safe semantic reply source for the Node HostOp lane.
///
/// It owns no term build plan. A resident scheduler invokes [`Self::prepare`]
/// only after exact RustHost and destination admission. An off-VM reply retains
/// it behind ordered ingress before preparation. A retry leaves the same source
/// installed in this carrier.
#[doc(hidden)]
#[must_use = "a selected node reply source must be prepared or retired"]
pub struct SelectedNodeReplySource {
    source: Option<Box<dyn PrepareSelectedNodeReply>>,
}

impl SelectedNodeReplySource {
    fn new<T: Encode + Send + 'static>(reply_tag: OwnedTerm, value: T) -> Self {
        Self {
            source: Some(Box::new(TypedSelectedNodeReply {
                source: Some((reply_tag, value)),
            })),
        }
    }

    /// Attempt scheduler-local destination-plan construction once.
    ///
    /// # Panics
    ///
    /// Panics if called after a previous attempt returned Ready or Fatal.
    /// A Retry outcome retains the source for another attempt.
    pub fn prepare(&mut self) -> SelectedNodeReplyPreparation {
        self.prepare_in_optional_domain(None)
    }

    /// Prepare typed identities for the receiving VM without importing foreign roots.
    #[doc(hidden)]
    pub fn prepare_in(
        &mut self,
        identity_domain: &dreamvm_term::VmIdentityDomain,
    ) -> SelectedNodeReplyPreparation {
        self.prepare_in_optional_domain(Some(identity_domain))
    }

    fn prepare_in_optional_domain(
        &mut self,
        identity_domain: Option<&dreamvm_term::VmIdentityDomain>,
    ) -> SelectedNodeReplyPreparation {
        self.source
            .as_mut()
            .expect("a selected node reply source prepares at most once")
            .prepare(identity_domain)
    }

    /// Retire the exact source while returning its first destructor incident.
    pub fn retire_with_incident(mut self) -> Option<SelectedNodeReplyPanic> {
        self.source.take().and_then(|source| source.retire())
    }
}

/// One move-only semantic message source for the selected Node HostOp lane.
///
/// Unlike [`SelectedNodeReplySource`], this source carries no reply tag. It is
/// used by installed resident hosts for ordinary typed sends. The scheduler
/// prepares the destination-local plan after retaining the sender generation
/// and exact destination preflight, and storage pressure leaves this source
/// available for retry.
#[doc(hidden)]
#[must_use = "a selected node message source must be prepared or retired"]
pub struct SelectedNodeMessageSource {
    source: Option<Box<dyn PrepareSelectedNodeReply>>,
}

impl SelectedNodeMessageSource {
    /// Erase one Send-safe typed message without constructing a DREAM term.
    #[doc(hidden)]
    pub fn new<T: Encode + Send + 'static>(value: T) -> Self {
        Self {
            source: Some(Box::new(TypedSelectedNodeReply {
                source: Some(value),
            })),
        }
    }

    /// Attempt scheduler-local destination-plan construction once.
    ///
    /// # Panics
    ///
    /// Panics if called after a previous attempt returned Ready or Fatal.
    /// A Retry outcome retains the source for another attempt.
    pub fn prepare(&mut self) -> SelectedNodeReplyPreparation {
        self.prepare_in_optional_domain(None)
    }

    /// Prepare typed identities for the receiving VM without importing foreign roots.
    #[doc(hidden)]
    pub fn prepare_in(
        &mut self,
        identity_domain: &dreamvm_term::VmIdentityDomain,
    ) -> SelectedNodeReplyPreparation {
        self.prepare_in_optional_domain(Some(identity_domain))
    }

    fn prepare_in_optional_domain(
        &mut self,
        identity_domain: Option<&dreamvm_term::VmIdentityDomain>,
    ) -> SelectedNodeReplyPreparation {
        self.source
            .as_mut()
            .expect("a selected node message source prepares at most once")
            .prepare(identity_domain)
    }

    /// Retire the exact source while returning its first destructor incident.
    pub fn retire_with_incident(mut self) -> Option<SelectedNodeReplyPanic> {
        self.source.take().and_then(|source| source.retire())
    }
}

impl std::fmt::Debug for SelectedNodeMessageSource {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("SelectedNodeMessageSource")
            .field("pending", &self.source.is_some())
            .finish()
    }
}

impl Drop for SelectedNodeMessageSource {
    fn drop(&mut self) {
        let Some(source) = self.source.take() else {
            return;
        };
        if let Some(incident) = source.retire() {
            contain_panic_payload(incident);
        }
    }
}

impl std::fmt::Debug for SelectedNodeReplySource {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("SelectedNodeReplySource")
            .field("pending", &self.source.is_some())
            .finish()
    }
}

impl Drop for SelectedNodeReplySource {
    fn drop(&mut self) {
        let Some(source) = self.source.take() else {
            return;
        };
        if let Some(incident) = source.retire() {
            contain_panic_payload(incident);
        }
    }
}

/// Scheduler-local attempt to seal one selected semantic Node reply.
#[doc(hidden)]
#[must_use = "a selected node reply preparation must be settled"]
#[allow(
    clippy::large_enum_variant,
    reason = "reply preparation transfers its retained recipe without another allocation"
)]
pub enum SelectedNodeReplyPreparation {
    /// The sole thread-bound build recipe is ready for resident settlement.
    Ready {
        /// Destination-owned reply envelope recipe.
        recipe: SelectedEncodeRecipe,
        /// Source retirement observed a contained destructor incident.
        retirement_incident: bool,
    },
    /// Host-only storage can grow before retrying the same installed source.
    Retry(SelectedEncodeRejection),
    /// Semantic preparation or source retirement failed terminally.
    Fatal {
        /// Typed semantic rejection, absent when the encoder panicked.
        rejection: Option<SelectedEncodeRejection>,
        /// First retained panic payload, if any.
        incident: Option<SelectedNodeReplyPanic>,
    },
}

impl std::fmt::Display for ReplyError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("selected reply capability requires scheduler settlement")
    }
}

impl std::error::Error for ReplyError {}

/// One single-use selected gen-call reply capability.
#[derive(Debug)]
pub struct ReplyTo {
    from_pid: Pid,
    reply_ref: Ref,
    reply_tag: OwnedTerm,
    alias: bool,
    scope: Option<ReplyScope>,
}

impl ReplyTo {
    /// Assemble a capability from one already-validated selected envelope.
    #[doc(hidden)]
    #[must_use]
    pub fn from_selected_parts(
        from_pid: Pid,
        reply_ref: Ref,
        reply_tag: OwnedTerm,
        alias: bool,
    ) -> Self {
        Self {
            from_pid,
            reply_ref,
            reply_tag,
            alias,
            scope: None,
        }
    }

    /// Borrow the exact caller identity retained by this capability.
    #[doc(hidden)]
    #[must_use]
    pub fn caller(&self) -> &Pid {
        &self.from_pid
    }

    /// Consume an unscoped capability into its route and exact reply tag.
    ///
    /// Raw ETF host facades use this to compile the enclosing reply tuple into
    /// the same selected host-send transaction as every other host effect.
    #[doc(hidden)]
    pub fn into_unscoped_etf_parts(self) -> Result<(ReplyTarget, OwnedTerm), Self> {
        if self.scope.is_some() {
            return Err(self);
        }
        let target = if self.alias {
            ReplyTarget::Alias(self.reply_ref)
        } else {
            ReplyTarget::Pid(self.from_pid)
        };
        Ok((target, self.reply_tag))
    }

    /// Consume an unscoped capability into its canonical wire components.
    #[doc(hidden)]
    pub fn into_unscoped_wire_parts(self) -> Result<(Pid, Ref, OwnedTerm, bool), Self> {
        if self.scope.is_some() {
            return Err(self);
        }
        Ok((self.from_pid, self.reply_ref, self.reply_tag, self.alias))
    }

    /// Bind the capability to its receiving VM.
    #[must_use]
    pub(crate) fn bind_scope(mut self, scope: &ReplyScope) -> Self {
        self.scope = Some(scope.clone());
        self
    }

    fn scope_error(&self, scope: &ReplyScope) -> Option<ReplyScopeError> {
        match &self.scope {
            None => Some(ReplyScopeError::Unbound),
            Some(own) if own.same_vm(scope) => None,
            Some(_) => Some(ReplyScopeError::ForeignVm),
        }
    }

    /// Verify the VM scope and seal `{Tag, Reply}` without building a term.
    #[allow(
        clippy::result_large_err,
        reason = "refusal retains the exact reply capability or tag, typed payload, and prepared roles without another allocation"
    )]
    pub(crate) fn into_scoped_reply_parts<T: Encode>(
        self,
        scope: &ReplyScope,
        value: T,
    ) -> Result<(ReplyTarget, SelectedEncodeRecipe), SelectedReplyFailure<T>> {
        if let Some(error) = self.scope_error(scope) {
            return Err(SelectedReplyFailure::Scope {
                capability: self,
                value,
                error,
            });
        }
        self.into_reply_parts(value)
    }

    /// Seal an unscoped reply for scheduler settlement.
    #[doc(hidden)]
    #[allow(
        clippy::result_large_err,
        reason = "refusal retains the exact reply capability or tag, typed payload, and prepared roles without another allocation"
    )]
    pub fn into_unscoped_reply_recipe<T: Encode>(
        self,
        value: T,
    ) -> Result<(ReplyTarget, SelectedEncodeRecipe), SelectedReplyFailure<T>> {
        if self.scope.is_some() {
            return Err(SelectedReplyFailure::Scope {
                capability: self,
                value,
                error: ReplyScopeError::ForeignVm,
            });
        }
        self.into_reply_parts(value)
    }

    /// Seal a thread-safe semantic source for the ordered Node HostOp lane.
    #[doc(hidden)]
    pub fn into_unscoped_node_reply_source<T: Encode + Send + 'static>(
        self,
        value: T,
    ) -> Result<(ReplyTarget, SelectedNodeReplySource), SelectedNodeReplySourceFailure<T>> {
        if self.scope.is_some() {
            return Err(SelectedNodeReplySourceFailure {
                capability: self,
                value,
                error: ReplyScopeError::ForeignVm,
            });
        }
        let target = if self.alias {
            ReplyTarget::Alias(self.reply_ref.clone())
        } else {
            ReplyTarget::Pid(self.from_pid.clone())
        };
        Ok((target, SelectedNodeReplySource::new(self.reply_tag, value)))
    }

    /// Verify one VM scope and retain a thread-safe semantic reply source.
    #[doc(hidden)]
    pub fn into_scoped_node_reply_source<T: Encode + Send + 'static>(
        self,
        scope: &ReplyScope,
        value: T,
    ) -> Result<(ReplyTarget, SelectedNodeReplySource), SelectedNodeReplySourceFailure<T>> {
        if let Some(error) = self.scope_error(scope) {
            return Err(SelectedNodeReplySourceFailure {
                capability: self,
                value,
                error,
            });
        }
        let target = if self.alias {
            ReplyTarget::Alias(self.reply_ref.clone())
        } else {
            ReplyTarget::Pid(self.from_pid.clone())
        };
        Ok((target, SelectedNodeReplySource::new(self.reply_tag, value)))
    }

    #[allow(
        clippy::result_large_err,
        reason = "encoding refusal returns the exact target, tag, typed reply, and already-created roles without allocating an error wrapper"
    )]
    fn into_reply_parts<T: Encode>(
        self,
        value: T,
    ) -> Result<(ReplyTarget, SelectedEncodeRecipe), SelectedReplyFailure<T>> {
        let target = if self.alias {
            ReplyTarget::Alias(self.reply_ref.clone())
        } else {
            ReplyTarget::Pid(self.from_pid.clone())
        };
        match SelectedEncodeRecipe::try_from_owned((self.reply_tag, value)) {
            Ok(recipe) => Ok((target, recipe)),
            Err(failure) => Err(SelectedReplyFailure::Encode { target, failure }),
        }
    }
}

/// Source-preserving scope refusal for a deferred Node reply.
///
/// No encoding or scheduler-local plan construction has run when this value is
/// returned. The exact capability and typed payload remain available to retry
/// or retire together.
#[must_use = "a rejected reply capability and value must be retried or retired"]
pub struct SelectedNodeReplySourceFailure<T> {
    /// Exact unconsumed capability.
    pub capability: ReplyTo,
    /// Exact unconsumed reply value.
    pub value: T,
    /// Scope mismatch observed before HostOp admission.
    pub error: ReplyScopeError,
}

/// A selected reply refusal retaining every move-only source.
#[must_use = "a failed reply capability and value must be retried or retired"]
pub enum SelectedReplyFailure<T> {
    /// VM scope validation failed before recipe construction.
    Scope {
        /// Exact unconsumed capability.
        capability: ReplyTo,
        /// Exact reply value.
        value: T,
        /// Scope mismatch.
        error: ReplyScopeError,
    },
    /// Destination-plan preparation failed.
    Encode {
        /// Exact already-selected target.
        target: ReplyTarget,
        /// Exact reply tuple source and any roles formed before refusal.
        failure: SelectedEncodeFailure<(OwnedTerm, T)>,
    },
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use dreamvm_nif::__private::{BuiltTerm, RegionSetTermBuildRejection};
    use dreamvm_nif::SelectedEncodeContext;
    use erly_symbols::Atom;

    use super::*;

    struct RetryEncode {
        attempts: Arc<AtomicUsize>,
    }

    impl Encode for RetryEncode {
        fn encode_selected<'build>(
            &self,
            context: &mut SelectedEncodeContext<'build, '_>,
        ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
            if self.attempts.fetch_add(1, Ordering::SeqCst) == 0 {
                return Err(RegionSetTermBuildRejection::Capacity);
            }
            context.signed(83)
        }
    }

    fn capability(tag: OwnedTerm) -> ReplyTo {
        let domain = VmIdentityDomain::new();
        ReplyTo::from_selected_parts(
            domain.mint_pid(79, 0).unwrap(),
            domain.mint_ref_words(&[2, 3, 5, 7, 11]).unwrap(),
            tag,
            false,
        )
    }

    fn assert_reply_tag(term: &OwnedTerm) {
        assert_eq!(
            term.as_portable_atom().map(Atom::as_str),
            Some("selected_reply_tag")
        );
    }

    #[test]
    fn unscoped_reply_seals_the_exact_tag_as_one_owned_role() {
        let tag = OwnedTerm::portable_atom(Atom::known("selected_reply_tag"));
        let (target, recipe) = match capability(tag).into_unscoped_reply_recipe(81_i64) {
            Ok(parts) => parts,
            Err(_) => panic!("valid selected reply must seal"),
        };
        assert!(matches!(target, ReplyTarget::Pid(_)));
        let (roles, _plan) = recipe.into_parts();
        assert_eq!(roles.len(), 1);
        assert_reply_tag(&roles[0]);
    }

    #[test]
    fn reply_recipe_rejection_recovers_the_exact_source_for_retry() {
        let tag = OwnedTerm::portable_atom(Atom::known("selected_reply_tag"));
        let attempts = Arc::new(AtomicUsize::new(0));
        let failure = capability(tag)
            .into_unscoped_reply_recipe(RetryEncode {
                attempts: Arc::clone(&attempts),
            })
            .unwrap_err();
        let SelectedReplyFailure::Encode { target, failure } = failure else {
            panic!("unscoped reply must reach selected encoding")
        };
        assert!(matches!(target, ReplyTarget::Pid(_)));
        assert_eq!(failure.owned_roles.len(), 1);
        assert_reply_tag(&failure.owned_roles[0]);
        let (recovered_tag, recovered_value) = failure.source;
        assert_reply_tag(&recovered_tag);
        let retried = match SelectedEncodeRecipe::try_from_owned((recovered_tag, recovered_value)) {
            Ok(recipe) => recipe,
            Err(_) => panic!("exact recovered reply source retries"),
        };
        assert_eq!(attempts.load(Ordering::SeqCst), 2);
        let (roles, _plan) = retried.into_parts();
        assert_eq!(roles.len(), 1);
        assert_reply_tag(&roles[0]);
    }

    #[test]
    fn node_reply_source_is_send_and_prepares_only_after_retry() {
        fn assert_send<T: Send>() {}
        assert_send::<SelectedNodeReplySource>();

        let tag = OwnedTerm::portable_atom(Atom::known("selected_reply_tag"));
        let attempts = Arc::new(AtomicUsize::new(0));
        let (target, mut source) =
            match capability(tag).into_unscoped_node_reply_source(RetryEncode {
                attempts: Arc::clone(&attempts),
            }) {
                Ok(parts) => parts,
                Err(_) => panic!("a semantic Node reply does not prepare off-thread"),
            };
        assert!(matches!(target, ReplyTarget::Pid(_)));
        assert!(matches!(
            source.prepare(),
            SelectedNodeReplyPreparation::Retry(SelectedEncodeRejection::Plan(
                RegionSetTermBuildRejection::Capacity
            ))
        ));
        let SelectedNodeReplyPreparation::Ready {
            recipe,
            retirement_incident,
        } = source.prepare()
        else {
            panic!("the same semantic source must prepare on retry")
        };
        assert!(!retirement_incident);
        assert_eq!(attempts.load(Ordering::SeqCst), 2);
        let (roles, _plan) = recipe.into_parts();
        assert_eq!(roles.len(), 1);
        assert_reply_tag(&roles[0]);
    }

    struct PanicOnRetireEncode {
        drops: Arc<AtomicUsize>,
    }

    impl Encode for PanicOnRetireEncode {
        fn encode_selected<'build>(
            &self,
            context: &mut SelectedEncodeContext<'build, '_>,
        ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
            context.signed(89)
        }
    }

    impl Drop for PanicOnRetireEncode {
        fn drop(&mut self) {
            self.drops.fetch_add(1, Ordering::SeqCst);
            panic!("hostile semantic reply source retirement")
        }
    }

    #[test]
    fn node_reply_source_contains_retirement_panic_after_preparation() {
        let tag = OwnedTerm::portable_atom(Atom::known("selected_reply_tag"));
        let drops = Arc::new(AtomicUsize::new(0));
        let (_target, mut source) =
            match capability(tag).into_unscoped_node_reply_source(PanicOnRetireEncode {
                drops: Arc::clone(&drops),
            }) {
                Ok(parts) => parts,
                Err(_) => panic!("a semantic Node reply retains its source"),
            };
        let SelectedNodeReplyPreparation::Ready {
            recipe,
            retirement_incident,
        } = source.prepare()
        else {
            panic!("valid semantic reply preparation must finish")
        };
        assert!(retirement_incident);
        assert_eq!(drops.load(Ordering::SeqCst), 1);
        drop(source);
        let (roles, _plan) = recipe.into_parts();
        assert_eq!(roles.len(), 1);
    }

    struct PanicWhileEncoding {
        drops: Arc<AtomicUsize>,
    }

    impl Encode for PanicWhileEncoding {
        fn selected_owned_role_count(&self) -> usize {
            1
        }

        fn encode_selected<'build>(
            &self,
            context: &mut SelectedEncodeContext<'build, '_>,
        ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
            let _ = context.owned_role(OwnedTerm::portable_atom(Atom::known("fresh_role")))?;
            panic!("hostile selected reply encoder")
        }
    }

    impl Drop for PanicWhileEncoding {
        fn drop(&mut self) {
            self.drops.fetch_add(1, Ordering::SeqCst);
            panic!("hostile selected reply source retirement")
        }
    }

    #[test]
    fn node_reply_source_catches_encode_unwind_inside_fresh_role_owner() {
        let tag = OwnedTerm::portable_atom(Atom::known("selected_reply_tag"));
        let drops = Arc::new(AtomicUsize::new(0));
        let (_target, mut source) =
            match capability(tag).into_unscoped_node_reply_source(PanicWhileEncoding {
                drops: Arc::clone(&drops),
            }) {
                Ok(parts) => parts,
                Err(_) => panic!("a semantic Node reply retains its source"),
            };
        let SelectedNodeReplyPreparation::Fatal {
            rejection: None,
            incident: Some(incident),
        } = source.prepare()
        else {
            panic!("an encoder unwind is terminal and retains its first incident")
        };
        assert_eq!(drops.load(Ordering::SeqCst), 1);
        contain_panic_payload(incident);
        drop(source);
        assert_eq!(drops.load(Ordering::SeqCst), 1);
    }
}
