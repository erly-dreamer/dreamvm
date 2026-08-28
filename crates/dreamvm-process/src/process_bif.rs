//! Shared registration type for process-aware BIFs.
//!
//! Process-aware BIFs (`#[bif(..., wants_process)]`) take `&Pid`, `&[Term]`
//! and call-scoped [`ResidentOps`] -- context the stateless
//! [`dreamvm_error::BifFn`]
//! signature cannot carry. They are collected at link time via the same
//! `inventory` mechanism the stateless `BifRegistration` uses, so the dispatch
//! table can be assembled from every linked crate's `#[bif]` output without a
//! hand-curated static array.
//!
//! ## Why this type lives in `dreamvm-process`
//!
//! [`ProcessBifFn`] names [`ResidentOps`], so the type must sit at or above
//! the process tier. Both `dreamvm-bif-erlang` and `dreamvm-bif-ssl` emit
//! `ProcessBifRegistration` submissions, and `dreamvm-bif-ssl` cannot depend
//! on `dreamvm-bif-erlang` (it would invert the layer DAG). `dreamvm-process`
//! is the shared crate both already depend on, so the canonical type lives
//! here and both crates submit against it -- replacing the two structurally
//! identical `ProcessBifEntry`/`ProcessBifFn` clones the crates used to carry.
//!
//! `dreamvm-error` (which hosts the stateless `BifRegistration`) cannot host
//! this one: `ProcessBifFn` references `ResidentOps`, which lives above the
//! error tier.

use dreamvm_error::{BifCostModel, NativeOutcome};
use dreamvm_term::{Pid, Term};

#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_bif_traits::{BifArgs, NativeCall, NativeOutcome as SelectedNativeOutcome};

use crate::ResidentOps;

/// Result of the purpose-specific selected process-liveness query.
#[cfg(feature = "term-heap-kernel-migration")]
pub enum ProcessBifLiveness {
    /// The target is the current process and therefore live by construction.
    Alive,
    /// The PID names another node, which `is_process_alive/1` rejects.
    Remote,
    /// The caller must park until the target drains the ordered barrier.
    Await(dreamvm_resources::ProcessLivenessWait),
    /// The call-scoped post-call effect slot was unavailable.
    Dispatch,
}

/// Closed post-call recipe for one selected `process_info/2` request.
///
/// Rootless snapshot keys are named directly. Request values that must cross
/// into the target are identified only by their lexical argument role; the
/// scheduler detaches that role under the caller's complete root inventory
/// after the native terminal has passed validation.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
pub enum SelectedIntrospectRequest {
    DefaultList,
    CurrentStacktrace,
    Dictionary,
    DictionaryKey {
        request_argument: usize,
        tuple_element: usize,
    },
    StackSize,
    CatchLevel,
    Label,
    Backtrace,
    CurrentFunction,
    CurrentLocation,
    GcInfo,
    KeyList {
        request_argument: usize,
    },
    OwnerLayer6 {
        request_argument: usize,
    },
}

/// One purpose-bound post-call effect selected by a lexical process BIF.
///
/// After panic and terminal validation, the scheduler prepares every
/// destination carrier before publication. A root-bearing effect also records
/// the lexical argument whose role must be detached under the exact running
/// inventory.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
pub enum SelectedProcessBifEffect {
    /// Queue one ordered system task or deliver its immediate false reply.
    SystemTask {
        /// Local process that must execute the task.
        target: Pid,
        /// Process that receives the tagged result.
        requester: Pid,
        /// Validated task semantics.
        kind: crate::SystemTaskKind,
        /// Lexical argument containing `{Tag, RequestId, Payload}`.
        request_argument: usize,
    },
    /// Queue one ordered liveness request or deliver its immediate false reply.
    ProcessLiveness {
        /// Local process whose signal queue orders the observation.
        target: Pid,
        /// Current process that receives the rootless reply signal.
        requester: Pid,
        /// One-shot reply authority retained until caller-ingress completion.
        ack: dreamvm_resources::ProcessLivenessAck,
    },
    /// Queue one ordered process-introspection request or deliver the
    /// immediate `undefined` fallback.
    Introspection {
        /// Local process that owns the requested snapshot state.
        target: Pid,
        /// Current process that receives the stable reply signal.
        requester: Pid,
        /// The target is the lexical caller and must observe OTP `running`
        /// status rather than the trap transport's later parked state.
        observe_self_as_running: bool,
        /// Closed lexical recipe detached only after terminal validation.
        request: SelectedIntrospectRequest,
        /// One-shot reply authority retained until caller-ingress completion.
        ack: dreamvm_resources::ResidentIntrospectReplyAck,
    },
}

/// Stable dense index of one process-aware BIF registration.
///
/// The raw slot is private to the process dispatch table. Interpreter and
/// scheduler requests carry this value so a stateless [`dreamvm_term::BifRef`]
/// can never be confused with a process-capability target.
#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProcessBifIndex(usize);

#[cfg(feature = "term-heap-kernel-migration")]
impl ProcessBifIndex {
    /// Brand one table-validated dense slot.
    #[doc(hidden)]
    #[must_use]
    pub const fn from_validated_slot(slot: usize) -> Self {
        Self(slot)
    }

    /// Recover the table-local slot after request validation.
    #[doc(hidden)]
    #[must_use]
    pub const fn slot(self) -> usize {
        self.0
    }
}

trait SelectedProcessBifResidents {
    fn local_node(&self) -> erly_symbols::Atom;
    fn current_pid(&self) -> Option<&Pid>;
    fn identity_domain(&self) -> &dreamvm_term::VmIdentityDomain;
    fn is_local_node(&self, node: &erly_symbols::Atom) -> bool;
}

impl SelectedProcessBifResidents for ResidentOps<'_> {
    fn local_node(&self) -> erly_symbols::Atom {
        ResidentOps::local_node(self)
    }

    fn current_pid(&self) -> Option<&Pid> {
        ResidentOps::current_pid(self)
    }

    fn identity_domain(&self) -> &dreamvm_term::VmIdentityDomain {
        ResidentOps::identity_domain(self)
    }

    fn is_local_node(&self, node: &erly_symbols::Atom) -> bool {
        ResidentOps::is_local_node(self, node)
    }
}

/// Heapless semantic process capability for one selected BIF body.
///
/// Lexical arguments and the underlying [`ResidentOps`] share the slot's one
/// `ProcessTermContext` lender. The provider surface exposes only heapless
/// identity and typed effect capabilities, so a body cannot recover a process
/// word, raw heap, or owning term carrier. Later root-bearing effects join this
/// boundary through closed staged recipes.
#[cfg(feature = "term-heap-kernel-migration")]
pub struct ProcessBifContext<'resident> {
    residents: &'resident mut dyn SelectedProcessBifResidents,
    effect: Option<SelectedProcessBifEffect>,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl<'resident> ProcessBifContext<'resident> {
    /// Join one heapless resident-operation facade to a lexical native call.
    #[doc(hidden)]
    #[must_use]
    pub fn from_resident_ops(residents: &'resident mut ResidentOps<'_>) -> Self {
        Self {
            residents,
            effect: None,
        }
    }

    /// Return the current VM's wire-visible node atom.
    #[must_use]
    pub fn local_node(&self) -> erly_symbols::Atom {
        self.residents.local_node()
    }

    /// Borrow the exact current process identity installed by the scheduler.
    #[must_use]
    pub fn current_pid(&self) -> Option<&Pid> {
        self.residents.current_pid()
    }

    /// Whether one PID belongs to this VM's canonical identity domain.
    ///
    /// OTP rejects a genuinely remote system-task target with `badarg`, while
    /// a stale PID from this VM remains a valid target that completes `false`.
    /// Keeping that distinction at the lexical BIF boundary prevents the
    /// later stable-route lookup from conflating locality with liveness.
    #[must_use]
    pub fn is_local_pid(&self, pid: &Pid) -> bool {
        pid.local_parts(self.residents.identity_domain()).is_some()
    }

    /// Query one canonical PID with OTP's signal-order liveness barrier.
    ///
    /// This is deliberately the only ordered liveness operation exposed by the
    /// selected context beyond current identity and node name. It carries no
    /// term, heap, or distribution authority.
    pub fn process_liveness(&mut self, target: &Pid) -> ProcessBifLiveness {
        if target
            .local_parts(self.residents.identity_domain())
            .is_none()
            && !self.residents.is_local_node(&target.node_atom())
        {
            return ProcessBifLiveness::Remote;
        }
        let Some(requester) = self.residents.current_pid().cloned() else {
            return ProcessBifLiveness::Dispatch;
        };
        if target.local_parts(self.residents.identity_domain())
            == requester.local_parts(self.residents.identity_domain())
        {
            return ProcessBifLiveness::Alive;
        }
        if self.effect.is_some() {
            return ProcessBifLiveness::Dispatch;
        }
        let (ack, wait) = dreamvm_resources::ProcessLivenessAck::channel();
        self.effect = Some(SelectedProcessBifEffect::ProcessLiveness {
            target: target.clone(),
            requester,
            ack,
        });
        ProcessBifLiveness::Await(wait)
    }

    /// Stage one ordered selected process-introspection request.
    ///
    /// `items` may retain immutable request values, but never a resident word.
    /// The scheduler prepares both stable routes before publishing the target
    /// request. A missing target route publishes the same default-`undefined`
    /// caller reply instead.
    #[doc(hidden)]
    pub fn select_introspection(
        &mut self,
        target: Pid,
        request: SelectedIntrospectRequest,
    ) -> Result<dreamvm_resources::ResidentIntrospectReplyWait, ()> {
        let Some(requester) = self.residents.current_pid().cloned() else {
            return Err(());
        };
        if target
            .local_parts(self.residents.identity_domain())
            .is_none()
        {
            return Err(());
        }
        if self.effect.is_some() {
            return Err(());
        }
        let (ack, wait) = dreamvm_resources::ResidentIntrospectReplyAck::channel();
        let observe_self_as_running = target == requester;
        self.effect = Some(SelectedProcessBifEffect::Introspection {
            target,
            requester,
            observe_self_as_running,
            request,
            ack,
        });
        Ok(wait)
    }

    /// Stage one validated system-task effect for post-call settlement.
    #[doc(hidden)]
    pub fn select_system_task(
        &mut self,
        target: Pid,
        requester: Pid,
        kind: crate::SystemTaskKind,
        request_argument: usize,
    ) -> Result<(), ()> {
        if self.effect.is_some() {
            return Err(());
        }
        self.effect = Some(SelectedProcessBifEffect::SystemTask {
            target,
            requester,
            kind,
            request_argument,
        });
        Ok(())
    }

    /// Take the sole effect after the selected terminal passed validation.
    #[doc(hidden)]
    pub fn take_effect(&mut self) -> Option<SelectedProcessBifEffect> {
        self.effect.take()
    }

    /// Validate the terminal/effect pairing before either becomes visible.
    #[doc(hidden)]
    pub fn effect_matches_outcome(&self, outcome: &SelectedNativeOutcome<'_>) -> bool {
        match (&self.effect, outcome) {
            (None, _) => true,
            (
                Some(SelectedProcessBifEffect::SystemTask { .. }),
                SelectedNativeOutcome::Return(_),
            ) => true,
            (
                Some(
                    SelectedProcessBifEffect::ProcessLiveness { .. }
                    | SelectedProcessBifEffect::Introspection { .. },
                ),
                SelectedNativeOutcome::TrapFuture(_),
            ) => true,
            (Some(_), _) => false,
        }
    }
}

/// The process-aware BIF function pointer type.
///
/// A process BIF receives the calling process's [`Pid`], its argument slice,
/// and a call-scoped semantic process-operation capability. It returns a
/// [`NativeOutcome`]
/// directly (NIF-1: the synchronous-raise path folds into
/// [`NativeOutcome::Except`]).
///
/// This is the canonical definition; `dreamvm-bif-erlang` and
/// `dreamvm-bif-ssl` re-export it rather than declaring their own clones.
pub type ProcessBifFn =
    fn(caller: &Pid, args: &[Term], residents: &mut ResidentOps<'_>) -> NativeOutcome;

/// Selected lexical process-aware callback.
#[cfg(feature = "term-heap-kernel-migration")]
pub type SelectedProcessBifFn = for<'call, 'resident> fn(
    caller: &Pid,
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    process: &mut ProcessBifContext<'resident>,
) -> SelectedNativeOutcome<'call>;

/// A process-aware BIF registration, submitted via `inventory::submit!` by the
/// `#[bif(..., wants_process)]` macro (and by the handful of hand-written
/// process shims that the macro cannot express).
///
/// `ProcessBifTable::new` (in `dreamvm-bif-erlang`) walks
/// `inventory::iter::<ProcessBifRegistration>()` at VM startup to build the
/// process-BIF dispatch table. Because `inventory` collects per linked binary,
/// the production node picks up both `dreamvm-bif-erlang`'s and
/// `dreamvm-bif-ssl`'s registrations automatically -- no manual `extend_from`
/// aggregation.
#[derive(Clone, Copy)]
pub struct ProcessBifRegistration {
    /// The Erlang module name, e.g. `"erlang"`.
    pub module: &'static str,
    /// The Erlang function name, e.g. `"monitor"`.
    pub function: &'static str,
    /// The Erlang arity.
    pub arity: u32,
    /// Executable reduction-cost model charged to the calling process.
    pub cost_model: BifCostModel,
    /// Cold authoring metadata for cost audit and calibration tooling.
    pub cost_metadata: dreamvm_error::BifCostMetadata,
    /// The process-aware BIF body (via the per-BIF shim the macro generates,
    /// or a hand-written shim of the same signature).
    pub func: ProcessBifFn,
    /// Where this registration was emitted, from `module_path!()` at the
    /// submission site. Used to name BOTH sides of a duplicate-MFA collision
    /// when the dispatch table is built (a collision across two crates is the
    /// diagnostic this field exists to serve).
    pub origin: &'static str,
    /// Cargo package that emitted this registration.
    pub native_impl: &'static str,
}

inventory::collect!(ProcessBifRegistration);

/// One lexical process-BIF registration at the selected resident boundary.
///
/// This inventory is deliberately distinct from [`ProcessBifRegistration`].
/// Unconverted process and environment poles retain their canonical table and
/// callback ABI while an explicitly converted MFA replaces its own producer
/// and consumer boundary without a legacy shadow row.
#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Clone, Copy)]
pub struct SelectedProcessBifRegistration {
    /// The Erlang module name.
    pub module: &'static str,
    /// The Erlang function name.
    pub function: &'static str,
    /// The Erlang arity.
    pub arity: u32,
    /// Executable lexical reduction cost.
    pub cost_model: dreamvm_bif_traits::BifCostModel,
    /// Cold authoring metadata for cost audit and calibration tooling.
    pub cost_metadata: dreamvm_error::BifCostMetadata,
    /// The lexical process-aware body.
    pub func: SelectedProcessBifFn,
    /// Rust declaration origin used by duplicate and overlay diagnostics.
    pub origin: &'static str,
    /// Cargo package that emitted this registration.
    pub native_impl: &'static str,
}

#[cfg(feature = "term-heap-kernel-migration")]
inventory::collect!(SelectedProcessBifRegistration);
