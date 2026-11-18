//! Sole prepared Port operation source transferred to its original table home.
//!
//! The caller retains its original interpreter request and argument roots. This
//! carrier has no table seat, process word, effect callback, or result cell. The
//! target requalifies the full Port against its original table before preparing
//! any effect. A completed effect must never be invoked again on reply refusal.

use crate::ResidentHostEffects;
use dreamvm_port::{
    ResidentPortCall, ResidentPortCallError, ResidentPortCommandPolicy, ResidentPortControlError,
    ResidentPortReturnRole, ResidentPortSettlementPlan,
};
use dreamvm_term::{OwnedTerm, Pid, Port, VmIdentityDomain};

use dreamvm_etf::{
    SelectedEtfDecodeEffect, SelectedEtfDecodeEffectRequest, SelectedEtfDecodeEffectResolution,
    SelectedEtfDecodeFailure, SelectedEtfDecodeProgress, SelectedEtfDecodeSession,
    SelectedEtfTermBuildRecipe,
};
use std::sync::Arc;

/// Decode progress contains only scalar work and never another command owner.
#[doc(hidden)]
pub enum ClassicDatagramPreparationProgress {
    /// Pending at the original source, with actual charged decode work.
    Pending {
        /// Actual decode work completed by this edge.
        work_charged: usize,
    },
    /// Effect at the original source, with actual charged decode work.
    Effect {
        /// Actual decode work completed by this edge.
        work_charged: usize,
    },
    /// Ready at the original source, with actual charged decode work.
    Ready {
        /// Actual decode work completed by this edge.
        work_charged: usize,
    },
    /// Retry at the original source, with actual charged decode work.
    Retry {
        /// Actual decode work completed by this edge.
        work_charged: usize,
    },
}

enum CallerTagPreparation {
    Start,
    Decoding(SelectedEtfDecodeSession),
    Effect(SelectedEtfDecodeEffectRequest),
    Ready {
        recipe: Option<Arc<SelectedEtfTermBuildRecipe>>,
        publish: bool,
    },
}

/// The original task purpose retains this source until its callback commits.
/// It owns neither a result cell nor a second request or completion queue.
#[doc(hidden)]
pub struct ClassicDatagramPreparation {
    command: dreamvm_bif_inet::PreparedClassicDriverCommand,
    identity_domain: dreamvm_term::VmIdentityDomain,
    tag: CallerTagPreparation,
}

impl ClassicDatagramPreparation {
    /// Borrow the original flat callback input before any driver effect.
    /// TCP outputv input requires its actual vector windows instead.
    #[must_use]
    pub fn flat_receive_command_bytes(&self) -> Option<&[u8]> {
        self.command.flat_receive_command_bytes()
    }

    /// Borrow the original TCP callback vector before any driver effect.
    #[must_use]
    pub fn outputv_receive_command(&self) -> Option<(&[u8], &[dreamvm_term::RetainedBinaryRange])> {
        self.command.outputv_receive_command()
    }

    /// Retain one original command and its exact identity domain.
    pub fn new(
        command: impl Into<dreamvm_bif_inet::PreparedClassicDriverCommand>,
        identity_domain: dreamvm_term::VmIdentityDomain,
    ) -> Self {
        Self {
            command: command.into(),
            identity_domain,
            tag: CallerTagPreparation::Start,
        }
    }

    /// One original selected decode edge. Invalid ETF suppresses only the
    /// reply. Allocation refusal preserves the original bytes for retry.
    pub fn advance(&mut self, byte_budget: usize) -> ClassicDatagramPreparationProgress {
        use ClassicDatagramPreparationProgress as Progress;
        if byte_budget == 0 {
            return Progress::Pending { work_charged: 0 };
        }
        if matches!(self.tag, CallerTagPreparation::Start) {
            let Some(bytes) = self
                .command
                .caller_tag_bytes()
                .filter(|bytes| !bytes.is_empty())
            else {
                self.tag = CallerTagPreparation::Ready {
                    recipe: None,
                    publish: false,
                };
                return Progress::Ready { work_charged: 0 };
            };
            let mut raw = Vec::new();
            if raw.try_reserve_exact(bytes.len()).is_err() {
                return Progress::Retry { work_charged: 0 };
            }
            raw.extend_from_slice(bytes);
            let work_charged = bytes.len();
            self.tag = CallerTagPreparation::Decoding(SelectedEtfDecodeSession::new_bounded(
                raw.into_boxed_slice(),
                dreamvm_etf::SelectedEtfDecodeOptions::new(false, false),
                self.identity_domain.clone(),
                dreamvm_etf::SelectedEtfTermBuildLimits::unlimited(),
                dreamvm_etf::DecodeLimits {
                    max_depth: dreamvm_etf::DecodeLimits::UNLIMITED_DEPTH,
                    max_size_bytes: usize::MAX,
                },
            ));
            return Progress::Pending { work_charged };
        }
        let state = std::mem::replace(&mut self.tag, CallerTagPreparation::Start);
        let session = match state {
            CallerTagPreparation::Decoding(session) => session,
            state @ CallerTagPreparation::Effect(_) => {
                self.tag = state;
                return Progress::Effect { work_charged: 0 };
            }
            state @ CallerTagPreparation::Ready { .. } => {
                self.tag = state;
                return Progress::Ready { work_charged: 0 };
            }
            CallerTagPreparation::Start => unreachable!("the original start edge was handled"),
        };
        match session.resume(byte_budget) {
            SelectedEtfDecodeProgress::Pending {
                session,
                work_charged,
            } => {
                self.tag = CallerTagPreparation::Decoding(session);
                Progress::Pending { work_charged }
            }
            SelectedEtfDecodeProgress::NeedEffect {
                request,
                work_charged,
            } => {
                self.tag = CallerTagPreparation::Effect(request);
                Progress::Effect { work_charged }
            }
            SelectedEtfDecodeProgress::Ready {
                decoded,
                work_charged,
            } => {
                let (recipe, _consumed) = decoded.into_parts();
                // io.c uses binary2term_prepare, whose first term may leave
                // trailing caller-tag bytes. Those bytes do not reject reply.
                self.tag = CallerTagPreparation::Ready {
                    recipe: Some(Arc::new(recipe)),
                    publish: true,
                };
                Progress::Ready { work_charged }
            }
            SelectedEtfDecodeProgress::Failed {
                error,
                work_charged,
            } => match error {
                SelectedEtfDecodeFailure::Badarg(_) => {
                    self.tag = CallerTagPreparation::Ready {
                        recipe: None,
                        publish: false,
                    };
                    Progress::Ready { work_charged }
                }
                SelectedEtfDecodeFailure::Capacity | SelectedEtfDecodeFailure::SystemLimit => {
                    // The selected decoder consumed its failed session. Its
                    // original command remains exact and seeds the next attempt.
                    Progress::Retry { work_charged }
                }
            },
        }
    }

    /// Borrow the original pending decoder publication effect.
    pub fn effect(&self) -> Option<&SelectedEtfDecodeEffect> {
        match &self.tag {
            CallerTagPreparation::Effect(request) => Some(request.effect()),
            _ => None,
        }
    }

    /// The scheduler admits the exact borrowed effect before this move.
    /// Resolve only the original pending decoder effect.
    pub fn resolve_effect(&mut self, resolution: SelectedEtfDecodeEffectResolution) {
        let CallerTagPreparation::Effect(request) =
            std::mem::replace(&mut self.tag, CallerTagPreparation::Start)
        else {
            panic!("only the original pending decode effect resolves");
        };
        self.tag = CallerTagPreparation::Decoding(
            request
                .resolve(resolution)
                .unwrap_or_else(|_| panic!("the scheduler pairs the original decode effect kind")),
        );
    }

    /// None suppresses the reply after an accepted callback, never its effect.
    pub fn caller_tag(&self) -> Option<&Arc<SelectedEtfTermBuildRecipe>> {
        match &self.tag {
            CallerTagPreparation::Ready {
                recipe,
                publish: true,
            } => recipe.as_ref(),
            _ => None,
        }
    }

    /// Admit the original payload before opening the callback latch.
    ///
    /// # Errors
    /// Returns unchanged pre-effect payload admission refusal.
    #[allow(
        clippy::result_unit_err,
        reason = "the original source remains in its same retry seat"
    )]
    pub fn prepare_payload(&mut self) -> Result<(), ()> {
        assert!(matches!(self.tag, CallerTagPreparation::Ready { .. }));
        self.command.prepare_payload()
    }

    /// Borrow the original command callback activity admission source.
    pub fn activity_source(&self) -> Option<&dreamvm_resources::port_profile::PortActivitySource> {
        self.command.activity_source()
    }

    /// Move only after original reply/activity and callback latch admission.
    /// The residual decode recipe retires outside all resident/heap loans.
    pub fn into_parts(
        self,
    ) -> (
        dreamvm_bif_inet::PreparedClassicDriverCommand,
        Option<Arc<SelectedEtfTermBuildRecipe>>,
        bool,
    ) {
        let CallerTagPreparation::Ready { recipe, publish } = self.tag else {
            panic!("callback publication requires complete original caller decode");
        };
        (self.command, recipe, publish)
    }
}

/// Existing selected call source, or the byte-valued control callback input.
#[doc(hidden)]
#[must_use = "an original home operation must execute or retire after leases"]
#[allow(
    clippy::large_enum_variant,
    reason = "the original driver preparation retains its admitted storage across Home refusal"
)]
pub enum SelectedPortHomeCall {
    /// Original bang sender and command source, qualified by its actual Port home.
    Bang {
        operation: dreamvm_port::ResidentPortBang,
        data: Option<OwnedTerm>,
        policy: ResidentPortCommandPolicy,
    },
    Call(ResidentPortCall),
    /// Original malformed info item, checked only after observing the Port home.
    InfoInvalidItem,
    /// Caller-minted original monitor identity, never reminted at its target.
    Monitor {
        reference: dreamvm_term::Ref,
        registered_name: Option<dreamvm_term::AtomIndex>,
    },
    /// Removal of the exact caller-owned origin and target association.
    Demonitor {
        reference: dreamvm_term::Ref,
        options: dreamvm_port::ResidentPortDemonitorOptions,
    },
    /// Original bang command scalars; the caller retains its message result.
    BangConnect {
        connected: dreamvm_term::Pid,
        new_owner: dreamvm_term::Pid,
    },
    /// A bang sender already qualified at the original Home. Malformed iodata
    /// still uses bang badsig rather than a BIF error terminal.
    BangCommandSource {
        data: OwnedTerm,
        policy: ResidentPortCommandPolicy,
        return_role: ResidentPortReturnRole,
    },
    /// The target checks its driver capability before traversing original iodata.
    CommandSource {
        data: OwnedTerm,
        policy: ResidentPortCommandPolicy,
        return_role: ResidentPortReturnRole,
    },
    /// Exact flat callback bytes and arbitrary input retained through RECEIVE.
    FlatCommandPreparing {
        driver: dreamvm_port::SelectedFlatPortCommandDriver,
        bytes: Vec<u8>,
        policy: ResidentPortCommandPolicy,
        return_role: ResidentPortReturnRole,
        source: OwnedTerm,
    },
    /// The same original home FIFO head retains its classic caller-tag decode source.
    DatagramPreparing {
        preparation: ClassicDatagramPreparation,
        return_role: ResidentPortReturnRole,
        source: OwnedTerm,
    },
    Control {
        operation: u32,
        data: Vec<u8>,
    },
    /// The accepted same-Port UDP reconnect retains its synchronous reply.
    DatagramConnect {
        prepared: dreamvm_port::PreparedLinkedDatagramConnect,
        incident: Option<Box<dyn std::any::Any + Send>>,
    },
    /// A completed linked setup retains its sole reply until backing admission.
    /// The original callback bytes and host syscall are no longer replayable.
    ControlAwaitBacking {
        operation: u32,
        result: Vec<u8>,
        incident: Option<Box<dyn std::any::Any + Send>>,
    },
    /// The same original home FIFO head retains its original target grant.
    /// Later Port operations cannot overtake this acknowledgement.
    ConnectAwait {
        prepared: dreamvm_port::PreparedPortConnect,
        grant: Option<dreamvm_resources::inet_control::SelectedPrimitivePortConnectGrant>,
        wait: dreamvm_resources::inet_control::SelectedPrimitivePortConnectWait,
        outcome: Option<dreamvm_resources::inet_control::SelectedPrimitivePortConnectOutcome>,
        incident: Option<Box<dyn std::any::Any + Send>>,
    },
}

impl SelectedPortHomeCall {
    fn matches_port(&self, port: &Port) -> bool {
        match self {
            Self::InfoInvalidItem
            | Self::Bang { .. }
            | Self::Monitor { .. }
            | Self::Demonitor { .. } => true,
            Self::Control { .. }
            | Self::ControlAwaitBacking { .. }
            | Self::CommandSource { .. }
            | Self::BangCommandSource { .. }
            | Self::DatagramPreparing { .. }
            | Self::BangConnect { .. } => true,
            Self::FlatCommandPreparing { driver, .. } => match driver {
                dreamvm_port::SelectedFlatPortCommandDriver::Os(commands) => {
                    commands.len() == 1 && commands[0].port() == port
                }
                dreamvm_port::SelectedFlatPortCommandDriver::Ram
                | dreamvm_port::SelectedFlatPortCommandDriver::PacketOverflow
                | dreamvm_port::SelectedFlatPortCommandDriver::Tracer => true,
            },
            Self::ConnectAwait { prepared, .. } => prepared.port() == port,
            Self::DatagramConnect { prepared, .. } => prepared.port() == port,
            Self::Call(call) => match call {
                ResidentPortCall::Command { port: original, .. }
                | ResidentPortCall::Close { port: original }
                | ResidentPortCall::Connect { port: original, .. }
                | ResidentPortCall::Info { port: original, .. }
                | ResidentPortCall::GetData { port: original }
                | ResidentPortCall::SetData { port: original, .. }
                | ResidentPortCall::Monitor { port: original, .. }
                | ResidentPortCall::Link { port: original }
                | ResidentPortCall::Unlink { port: original }
                | ResidentPortCall::Exit { port: original, .. } => original == port,
                // Birth and process-owned demonitor have their own original
                // admission routes, not an already-live Port home.
                ResidentPortCall::Ports
                | ResidentPortCall::Open { .. }
                | ResidentPortCall::Demonitor { .. } => false,
            },
        }
    }

    /// Retire the sole unaccepted input outside resident and table loans.
    ///
    /// # Errors
    /// Returns the original contained source retirement incident.
    pub fn retire(self) -> std::thread::Result<()> {
        match self {
            Self::Call(call) => call.retire(),
            Self::InfoInvalidItem | Self::Monitor { .. } | Self::Demonitor { .. } => Ok(()),
            Self::Bang { data, .. } => {
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(data)))
            }
            Self::BangConnect { .. } => Ok(()),
            Self::CommandSource { data, .. } | Self::BangCommandSource { data, .. } => {
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(data)))
            }
            Self::FlatCommandPreparing {
                driver,
                bytes,
                source,
                ..
            } => {
                let mut first = driver.retire().err();
                for result in [
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(bytes))),
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(source))),
                ] {
                    if let Err(incident) = result {
                        if first.is_none() {
                            first = Some(incident);
                        } else if let Err(secondary) =
                            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                                drop(incident)
                            }))
                        {
                            std::mem::forget(secondary);
                        }
                    }
                }
                first.map_or(Ok(()), Err)
            }
            Self::DatagramPreparing {
                preparation,
                source,
                ..
            } => {
                let first =
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(preparation)))
                        .err();
                let later = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(source)));
                match (first, later) {
                    (None, result) => result,
                    (Some(first), Ok(())) => Err(first),
                    (Some(first), Err(later)) => {
                        if let Err(replacement) =
                            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(later)))
                        {
                            std::mem::forget(replacement);
                        }
                        Err(first)
                    }
                }
            }
            Self::Control { data, .. } => {
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(data)))
            }
            Self::DatagramConnect { prepared, incident } => {
                let later = prepared.retire();
                match (incident, later) {
                    (None, result) => result,
                    (Some(first), Ok(())) => Err(first),
                    (Some(first), Err(later)) => {
                        if let Err(replacement) =
                            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(later)))
                        {
                            std::mem::forget(replacement);
                        }
                        Err(first)
                    }
                }
            }
            Self::ControlAwaitBacking {
                result, incident, ..
            } => {
                let later = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(result)));
                match (incident, later) {
                    (None, result) => result,
                    (Some(first), Ok(())) => Err(first),
                    (Some(first), Err(later)) => {
                        if let Err(replacement) =
                            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(later)))
                        {
                            std::mem::forget(replacement);
                        }
                        Err(first)
                    }
                }
            }
            Self::ConnectAwait {
                prepared,
                grant,
                wait,
                outcome,
                incident,
            } => {
                let mut first = incident;
                macro_rules! retire {
                    ($source:expr) => {
                        if let Err(incident) =
                            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop($source)))
                        {
                            if first.is_none() {
                                first = Some(incident);
                            } else if let Err(replacement) =
                                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                                    drop(incident)
                                }))
                            {
                                std::mem::forget(replacement);
                            }
                        }
                    };
                }
                retire!(grant);
                retire!(wait);
                if let Some(outcome) = outcome
                    && let Err(incident) = outcome.retire()
                {
                    if first.is_none() {
                        first = Some(incident);
                    } else if let Err(replacement) =
                        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(incident)))
                    {
                        std::mem::forget(replacement);
                    }
                }
                retire!(prepared);
                first.map_or(Ok(()), Err)
            }
        }
    }
}

/// Move-only acknowledgement of the original owner-exit operation.
#[doc(hidden)]
pub struct SelectedPortOwnerExitCompletion(
    /// Scalar completion and original DOWN publication gate.
    pub dreamvm_port::PortOwnerExitReceipt,
);
impl Drop for SelectedPortOwnerExitCompletion {
    fn drop(&mut self) {
        self.0.settle();
    }
}

/// Original recipient of a Port effect, or the actual dead link endpoint.
/// Process exit signals need no live caller generation or reply capability.
#[doc(hidden)]
pub enum SelectedPortHomeDestination {
    Caller(ResidentHostEffects),
    OwnerExit {
        subject: Pid,
        domain: VmIdentityDomain,
        receipt: SelectedPortOwnerExitCompletion,
    },
}

impl From<ResidentHostEffects> for SelectedPortHomeDestination {
    fn from(caller: ResidentHostEffects) -> Self {
        Self::Caller(caller)
    }
}

impl SelectedPortHomeDestination {
    /// Install only the original live caller's already-reserved link endpoint.
    #[doc(hidden)]
    pub fn with_port_link_publication<R>(&self, commit: impl FnOnce() -> R) -> Option<R> {
        match self {
            Self::Caller(caller) => caller.with_port_link_publication(commit),
            Self::OwnerExit { .. } => None,
        }
    }

    #[must_use]
    pub fn pid(&self) -> &Pid {
        match self {
            Self::Caller(caller) => caller.pid(),
            Self::OwnerExit { subject, .. } => subject,
        }
    }

    #[must_use]
    pub fn identity_domain(&self) -> &VmIdentityDomain {
        match self {
            Self::Caller(caller) => caller.identity_domain(),
            Self::OwnerExit { domain, .. } => domain,
        }
    }

    /// Retire an executed exit terminal rather than replying to a dead actor.
    /// The target invokes this only after restoring its original owner loans.
    ///
    /// # Errors
    /// Returns the original operation when its live caller ingress refuses it.
    pub fn send_recovering(
        &self,
        op: crate::ResidentHostOp,
    ) -> Result<(), crate::host_op::ResidentHostOpRejected> {
        match self {
            Self::Caller(caller) => caller.send_recovering(op),
            Self::OwnerExit { .. } => {
                op.reject_process_gone();
                Ok(())
            }
        }
    }
}

/// Actual command callback admission, retained with the original request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum SelectedPortCommandExecution {
    /// The original caller serves its own Home before ordered ingress.
    Immediate,
    /// The original operation entered its Home's ordered task ingress.
    Queued,
}

/// Move-only message for one original caller and one original Port-table home.
/// The existing resident completion capability supplies exact caller generation.
#[doc(hidden)]
#[must_use = "a prepared home request must transfer or retire its sole source"]
pub struct SelectedPortHomeRequest {
    pub command_execution: SelectedPortCommandExecution,
    pub port: Port,
    pub resume_ip: usize,
    pub call: SelectedPortHomeCall,
    pub completion: SelectedPortHomeDestination,
}

impl std::fmt::Debug for SelectedPortHomeRequest {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("SelectedPortHomeRequest")
            .field("port", &self.port)
            .field("resume_ip", &self.resume_ip)
            .field("command_execution", &self.command_execution)
            .finish_non_exhaustive()
    }
}

impl SelectedPortHomeRequest {
    /// Qualify the original full Port and call without effects or source loss.
    ///
    /// # Errors
    /// Returns this complete original message on a foreign or mismatched input.
    #[allow(
        clippy::result_large_err,
        reason = "refusal retains the complete original source without allocation"
    )]
    pub fn qualify(self) -> Result<Self, Self> {
        if self
            .port
            .local_parts(self.completion.identity_domain())
            .is_some()
            && self.call.matches_port(&self.port)
            && (self.command_execution == SelectedPortCommandExecution::Queued
                || matches!(
                    self.call,
                    SelectedPortHomeCall::CommandSource { .. }
                        | SelectedPortHomeCall::BangCommandSource { .. }
                        | SelectedPortHomeCall::FlatCommandPreparing { .. }
                        | SelectedPortHomeCall::DatagramPreparing { .. }
                        | SelectedPortHomeCall::Bang {
                            operation: dreamvm_port::ResidentPortBang::Command { .. },
                            ..
                        }
                ))
            && match &self.completion {
                SelectedPortHomeDestination::Caller(_) => true,
                SelectedPortHomeDestination::OwnerExit {
                    subject, domain, ..
                } => {
                    subject.local_parts(domain).is_some()
                        && match &self.call {
                            SelectedPortHomeCall::Call(ResidentPortCall::Exit { .. }) => true,
                            SelectedPortHomeCall::Demonitor { reference, .. } => {
                                reference.local_parts(domain).is_some()
                            }
                            _ => false,
                        }
                }
            }
        {
            Ok(self)
        } else {
            Err(self)
        }
    }

    /// Withdraw the sole queued input only after restoring every owner loan.
    /// All independent fields are attempted even if source retirement panics.
    ///
    /// # Errors
    /// Returns the first contained incident in retirement order.
    pub fn retire(self) -> std::thread::Result<()> {
        let Self {
            command_execution: _,
            port,
            call,
            completion,
            ..
        } = self;
        let mut first = call.retire().err();
        macro_rules! retire {
            ($source:expr) => {
                if let Err(incident) =
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop($source)))
                {
                    if first.is_none() {
                        first = Some(incident);
                    } else if let Err(replacement) =
                        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(incident)))
                    {
                        std::mem::forget(replacement);
                    }
                }
            };
        }
        retire!(completion);
        retire!(port);
        first.map_or(Ok(()), Err)
    }
}

/// Executed terminal, excluding a deferred original-table effect recipe.
#[doc(hidden)]
#[must_use = "a home terminal must install or retire its sole source"]
pub struct SelectedPortHomeTerminal(ResidentPortSettlementPlan);

impl SelectedPortHomeTerminal {
    /// Preserve the complete original plan if its table effect is still deferred.
    /// Accepted writers retain their same admitted outcome and return role.
    ///
    /// # Errors
    /// Returns the original unexecuted effect plan, without consuming its source.
    #[allow(
        clippy::result_large_err,
        reason = "refusal retains the complete original plan"
    )]
    pub fn try_new(plan: ResidentPortSettlementPlan) -> Result<Self, ResidentPortSettlementPlan> {
        if matches!(&plan, ResidentPortSettlementPlan::Effect(_)) {
            Err(plan)
        } else {
            Ok(Self(plan))
        }
    }

    /// Borrow the same executed semantic result without taking its source.
    pub fn plan(&self) -> &ResidentPortSettlementPlan {
        &self.0
    }

    /// Withdraw an already-admitted writer after original caller preparation.
    /// The remaining scalar is cleanup-only, never another public result.
    pub fn take_write(
        &mut self,
    ) -> Option<(
        dreamvm_port::SelectedPortWriteOutcome,
        bool,
        ResidentPortReturnRole,
    )> {
        if !matches!(&self.0, ResidentPortSettlementPlan::Write { .. }) {
            return None;
        }
        let ResidentPortSettlementPlan::Write {
            outcome,
            suspended,
            return_role,
        } = std::mem::replace(&mut self.0, ResidentPortSettlementPlan::Bool(false))
        else {
            unreachable!("qualified original writer");
        };
        Some((outcome, suspended, return_role))
    }

    /// Restore exactly the original admitted writer on caller trap-seat refusal.
    pub fn restore_write(
        &mut self,
        outcome: dreamvm_port::SelectedPortWriteOutcome,
        suspended: bool,
        return_role: ResidentPortReturnRole,
    ) {
        assert!(matches!(&self.0, ResidentPortSettlementPlan::Bool(false)));
        self.0 = ResidentPortSettlementPlan::Write {
            outcome,
            suspended,
            return_role,
        };
    }

    /// Move the same executed result to the original caller's canonical builder.
    pub fn into_plan(self) -> ResidentPortSettlementPlan {
        self.0
    }

    /// Retire an executed result outside every original table and heap loan.
    ///
    /// # Errors
    /// Returns the original contained result retirement incident.
    pub fn retire(self) -> std::thread::Result<()> {
        self.0.retire()
    }
}

/// The original busy wait before and after caller-specific resume preparation.
#[doc(hidden)]
pub enum SelectedPortSendBusyWait {
    /// Only the old port's drain/close notification is retained.
    Drain(dreamvm_port::SelectedPortBusyDrain),
    /// Caller trap-seat refusal retains its already prepared exact resume.
    Resume(dreamvm_process::TrapFuture),
}

/// Terminal produced after the original home has completed its table operation.
#[doc(hidden)]
#[must_use = "a home result must install or retire its sole source"]
pub enum SelectedPortHomeResult {
    /// The command remains unsent and its original caller must retry.
    BusySend(SelectedPortSendBusyWait),
    /// Original direct command stays unsent and retains its complete input.
    BusyCommand {
        wait: SelectedPortSendBusyWait,
        // Boxed: the retained command input is over two kilobytes, and a busy
        // port is the rare outcome beside a completed call.
        call: Box<SelectedPortHomeCall>,
    },
    Call(Result<SelectedPortHomeTerminal, ResidentPortCallError>),
    /// A contained callback incident has no invented operation result.
    IncidentOnly,
    /// Target removal acknowledgment; caller owns final origin/mailbox removal.
    Demonitor {
        reference: dreamvm_term::Ref,
        options: dreamvm_port::ResidentPortDemonitorOptions,
        was_active: bool,
    },
    Control {
        result: Result<Vec<u8>, ResidentPortControlError>,
        /// The original driver control flag determines binary versus byte list.
        binary_reply: bool,
    },
}

impl SelectedPortHomeResult {
    /// Retire a completed result outside all destination and table loans.
    ///
    /// # Errors
    /// Returns the original contained result retirement incident.
    pub fn retire(self) -> std::thread::Result<()> {
        match self {
            Self::Call(Ok(result)) => result.retire(),
            Self::BusyCommand { wait, call } => {
                let first =
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(wait))).err();
                let later = (*call).retire();
                match (first, later) {
                    (None, result) => result,
                    (Some(first), Ok(())) => Err(first),
                    (Some(first), Err(later)) => {
                        if let Err(secondary) =
                            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(later)))
                        {
                            std::mem::forget(secondary);
                        }
                        Err(first)
                    }
                }
            }
            Self::BusySend(wait) => {
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(wait)))
            }
            Self::Control {
                result: Ok(bytes), ..
            } => std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(bytes))),
            Self::Call(Err(_))
            | Self::Control { result: Err(_), .. }
            | Self::IncidentOnly
            | Self::Demonitor { .. } => Ok(()),
        }
    }
}

/// Sole completed terminal recipe; no target table or callback remains borrowed.
/// The caller installs it under its original complete root inventory. Capacity
/// refusal retains this same result and never replays the accepted target effect.
#[doc(hidden)]
#[must_use = "a home completion must install or retire its sole result"]
pub struct SelectedPortHomeCompletion {
    pub port: Port,
    pub resume_ip: usize,
    pub result: SelectedPortHomeResult,
    /// First incident after an accepted effect; it must never cause replay.
    pub incident: Option<Box<dyn std::any::Any + Send>>,
}

impl std::fmt::Debug for SelectedPortHomeCompletion {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("SelectedPortHomeCompletion")
            .field("port", &self.port)
            .field("resume_ip", &self.resume_ip)
            .finish_non_exhaustive()
    }
}

impl SelectedPortHomeCompletion {
    /// Retire a stale original completion after every owner loan ends.
    ///
    /// # Errors
    /// Returns the original contained terminal-source incident.
    pub fn retire(self) -> std::thread::Result<()> {
        let Self {
            result,
            port,
            incident,
            ..
        } = self;
        let mut first = incident;
        let result_incident = result.retire().err();
        let port_incident =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(port))).err();
        for incident in [result_incident, port_incident].into_iter().flatten() {
            if first.is_none() {
                first = Some(incident);
            } else if let Err(replacement) =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(incident)))
            {
                std::mem::forget(replacement);
            }
        }
        first.map_or(Ok(()), Err)
    }
}

/// Original name transaction transferred to the canonical Port Home FIFO.
#[doc(hidden)]
pub struct SelectedPortNameRequest {
    pub port: Port,
    pub operation: dreamvm_process::name_registry::SelectedNameRegistryOperation,
    pub resume_ip: usize,
    pub completion: ResidentHostEffects,
}
impl core::fmt::Debug for SelectedPortNameRequest {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("SelectedPortNameRequest")
            .field("port", &self.port)
            .field("resume_ip", &self.resume_ip)
            .finish_non_exhaustive()
    }
}
impl SelectedPortNameRequest {
    /// Retire the original uneffected transaction outside resident loans.
    pub fn retire(self) -> std::thread::Result<()> {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(self)))
    }
}

/// The sole original name result or an uneffected changed-target transaction.
#[doc(hidden)]
pub struct SelectedPortNameCompletion {
    pub port: Port,
    pub resume_ip: usize,
    pub retry: Option<dreamvm_process::name_registry::SelectedNameRegistryOperation>,
    pub rejection: Option<dreamvm_process::name_registry::SelectedNameRegistryRejection>,
    pub incident: Option<Box<dyn std::any::Any + Send>>,
}
impl core::fmt::Debug for SelectedPortNameCompletion {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("SelectedPortNameCompletion")
            .field("port", &self.port)
            .field("resume_ip", &self.resume_ip)
            .field("rejection", &self.rejection)
            .finish_non_exhaustive()
    }
}
impl SelectedPortNameCompletion {
    /// Retire this sole result, preserving its first contained incident.
    pub fn retire(mut self) -> std::thread::Result<()> {
        let mut first = self.incident.take();
        if let Err(later) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(self))) {
            if first.is_none() {
                first = Some(later);
            } else {
                if let Err(secondary) =
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(later)))
                {
                    std::mem::forget(secondary);
                }
            }
        }
        first.map_or(Ok(()), Err)
    }
}
