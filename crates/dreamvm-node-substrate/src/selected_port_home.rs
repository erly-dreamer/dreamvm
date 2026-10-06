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
use dreamvm_term::{OwnedTerm, Port};

/// Existing selected call source, or the byte-valued control callback input.
#[doc(hidden)]
#[must_use = "an original home operation must execute or retire after leases"]
pub enum SelectedPortHomeCall {
    Call(ResidentPortCall),
    /// Original bang command scalars; the caller retains its message result.
    BangConnect {
        connected: dreamvm_term::Pid,
        new_owner: dreamvm_term::Pid,
    },
    /// The target checks its driver capability before traversing original iodata.
    CommandSource {
        data: OwnedTerm,
        policy: ResidentPortCommandPolicy,
        return_role: ResidentPortReturnRole,
    },
    Control {
        operation: u32,
        data: Vec<u8>,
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
            Self::Control { .. } | Self::CommandSource { .. } | Self::BangConnect { .. } => true,
            Self::ConnectAwait { prepared, .. } => prepared.port() == port,
            Self::Call(call) => match call {
                ResidentPortCall::Command { port: original, .. }
                | ResidentPortCall::Close { port: original }
                | ResidentPortCall::Connect { port: original, .. }
                | ResidentPortCall::Info { port: original, .. }
                | ResidentPortCall::GetData { port: original }
                | ResidentPortCall::SetData { port: original, .. }
                | ResidentPortCall::Monitor { port: original, .. }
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
            Self::BangConnect { .. } => Ok(()),
            Self::CommandSource { data, .. } => {
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(data)))
            }
            Self::Control { data, .. } => {
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(data)))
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

/// Move-only message for one original caller and one original Port-table home.
/// The existing resident completion capability supplies exact caller generation.
#[doc(hidden)]
#[must_use = "a prepared home request must transfer or retire its sole source"]
pub struct SelectedPortHomeRequest {
    pub port: Port,
    pub resume_ip: usize,
    pub call: SelectedPortHomeCall,
    pub completion: ResidentHostEffects,
}

impl std::fmt::Debug for SelectedPortHomeRequest {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("SelectedPortHomeRequest")
            .field("port", &self.port)
            .field("resume_ip", &self.resume_ip)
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

    /// Move the same executed result to the original caller's canonical builder.
    #[must_use]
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

/// Terminal produced after the original home has completed its table operation.
#[doc(hidden)]
#[must_use = "a home result must install or retire its sole source"]
pub enum SelectedPortHomeResult {
    Call(Result<SelectedPortHomeTerminal, ResidentPortCallError>),
    /// A contained callback incident has no invented operation result.
    IncidentOnly,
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
            Self::Control {
                result: Ok(bytes), ..
            } => std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(bytes))),
            Self::Call(Err(_)) | Self::Control { result: Err(_), .. } | Self::IncidentOnly => {
                Ok(())
            }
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
