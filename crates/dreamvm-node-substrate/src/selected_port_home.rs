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
use dreamvm_resources::cancel::CancelToken;
use dreamvm_term::{OwnedTerm, Port};

/// Existing selected call source, or the byte-valued control callback input.
#[doc(hidden)]
#[must_use = "an original home operation must execute or retire after leases"]
pub enum SelectedPortHomeCall {
    Call(ResidentPortCall),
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
    },
}

impl SelectedPortHomeCall {
    fn matches_port(&self, port: &Port) -> bool {
        match self {
            Self::Control { .. } | Self::CommandSource { .. } => true,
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
            } => {
                let mut first = None;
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
                if let Some(outcome) = outcome {
                    if let Err(incident) = outcome.retire() {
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
    pub cancellation: CancelToken,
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
            cancellation,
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
        retire!(cancellation);
        retire!(port);
        first.map_or(Ok(()), Err)
    }
}

/// Terminal produced after the original home has completed its table operation.
#[doc(hidden)]
#[must_use = "a home result must install or retire its sole source"]
pub enum SelectedPortHomeResult {
    Call(Result<ResidentPortSettlementPlan, ResidentPortCallError>),
    Control(Result<Vec<u8>, ResidentPortControlError>),
}

impl SelectedPortHomeResult {
    /// Retire a completed result outside all destination and table loans.
    ///
    /// # Errors
    /// Returns the original contained result retirement incident.
    pub fn retire(self) -> std::thread::Result<()> {
        match self {
            Self::Call(Ok(result)) => result.retire(),
            Self::Control(Ok(bytes)) => {
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(bytes)))
            }
            Self::Call(Err(_)) | Self::Control(Err(_)) => Ok(()),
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
}

impl SelectedPortHomeCompletion {
    /// Retire a stale original completion after every owner loan ends.
    ///
    /// # Errors
    /// Returns the original contained terminal-source incident.
    pub fn retire(self) -> std::thread::Result<()> {
        let Self { result, port, .. } = self;
        let first = result.retire().err();
        let second = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(port)));
        match (first, second) {
            (None, result) => result,
            (Some(first), Ok(())) => Err(first),
            (Some(first), Err(second)) => {
                if let Err(replacement) =
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(second)))
                {
                    std::mem::forget(replacement);
                }
                Err(first)
            }
        }
    }
}
