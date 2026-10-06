//! Original raw UDP command preparation before callback publication.

use dreamvm_etf::{
    SelectedEtfDecodeEffect, SelectedEtfDecodeEffectRequest, SelectedEtfDecodeEffectResolution,
    SelectedEtfDecodeFailure, SelectedEtfDecodeProgress, SelectedEtfDecodeSession,
    SelectedEtfTermBuildRecipe,
};
use std::sync::Arc;

/// Decode progress contains only scalar work and never another command owner.
pub(crate) enum ClassicDatagramPreparationProgress {
    Pending { work_charged: usize },
    Effect { work_charged: usize },
    Ready { work_charged: usize },
    Retry { work_charged: usize },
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
pub(crate) struct ClassicDatagramPreparation {
    command: dreamvm_bif_inet::PreparedClassicUdpCommand,
    identity_domain: dreamvm_term::VmIdentityDomain,
    tag: CallerTagPreparation,
}

impl ClassicDatagramPreparation {
    pub(crate) fn new(
        command: dreamvm_bif_inet::PreparedClassicUdpCommand,
        identity_domain: dreamvm_term::VmIdentityDomain,
    ) -> Self {
        Self {
            command,
            identity_domain,
            tag: CallerTagPreparation::Start,
        }
    }

    /// One original selected decode edge. Invalid ETF suppresses only the
    /// reply. Allocation refusal preserves the original bytes for retry.
    pub(crate) fn advance(&mut self, byte_budget: usize) -> ClassicDatagramPreparationProgress {
        use ClassicDatagramPreparationProgress as Progress;
        if byte_budget == 0 {
            return Progress::Pending { work_charged: 0 };
        }
        if matches!(self.tag, CallerTagPreparation::Start) {
            let Some(bytes) = self.command.caller_tag_bytes() else {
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
                dreamvm_etf::SelectedEtfTermBuildLimits::new(usize::MAX, usize::MAX),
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

    pub(crate) fn effect(&self) -> Option<&SelectedEtfDecodeEffect> {
        match &self.tag {
            CallerTagPreparation::Effect(request) => Some(request.effect()),
            _ => None,
        }
    }

    /// The scheduler admits the exact borrowed effect before this move.
    pub(crate) fn resolve_effect(&mut self, resolution: SelectedEtfDecodeEffectResolution) {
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
    pub(crate) fn caller_tag(&self) -> Option<&Arc<SelectedEtfTermBuildRecipe>> {
        match &self.tag {
            CallerTagPreparation::Ready {
                recipe,
                publish: true,
            } => recipe.as_ref(),
            _ => None,
        }
    }

    pub(crate) fn prepare_payload(&mut self) -> Result<(), ()> {
        assert!(matches!(self.tag, CallerTagPreparation::Ready { .. }));
        self.command.prepare_payload()
    }

    pub(crate) fn activity_source(
        &self,
    ) -> Option<&dreamvm_resources::port_profile::PortActivitySource> {
        self.command.activity_source()
    }

    /// Move only after original reply/activity and callback latch admission.
    /// The residual decode recipe retires outside all resident/heap loans.
    pub(crate) fn into_parts(
        self,
    ) -> (
        dreamvm_bif_inet::PreparedClassicUdpCommand,
        Option<Arc<SelectedEtfTermBuildRecipe>>,
        bool,
    ) {
        let CallerTagPreparation::Ready { recipe, publish } = self.tag else {
            panic!("callback publication requires complete original caller decode");
        };
        (self.command, recipe, publish)
    }
}

/// The same dormant worker latch as selected OS port commands. Dropping an
/// unpublished latch leaves the worker to retire original sources offlease.
pub(crate) struct PreparedClassicDatagramCallback {
    start: Option<tokio::sync::oneshot::Sender<()>>,
}

impl PreparedClassicDatagramCallback {
    /// Open only after original result/IP and preceding trace publication.
    pub(crate) fn commit(mut self) {
        let _ = self
            .start
            .take()
            .expect("one original callback latch")
            .send(());
    }
}

impl ClassicDatagramPreparation {
    /// All reply, activity, destination and source admission precedes this
    /// ordinary dormant worker. It never owns a resident or table authority.
    pub(crate) fn prepare_callback(
        self,
        notice: Option<dreamvm_resources::socket_delivery::PreparedSocketNotice>,
        activity: Arc<dreamvm_resources::port_profile::PortActivityToken>,
        runtime: &tokio::runtime::Handle,
        home: dreamvm_node_substrate::HostOpSender,
        port: dreamvm_term::Port,
    ) -> PreparedClassicDatagramCallback {
        let (command, recipe, publish) = self.into_parts();
        assert_eq!(
            notice.is_some(),
            publish,
            "the original valid tag has its admitted notice"
        );
        let future = command
            .start_after_caller_admission()
            .unwrap_or_else(|_| panic!("original payload preparation precedes worker admission"));
        let (start, ready) = tokio::sync::oneshot::channel();
        runtime.spawn(async move {
            use futures_util::FutureExt;
            let mut incident = None;
            let mut notice = notice;
            macro_rules! contained {
                ($effect:expr) => {
                    if let Err(payload) =
                        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| $effect))
                    {
                        if incident.is_none() {
                            incident = Some(payload);
                        } else if let Err(secondary) =
                            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(payload)))
                        {
                            std::mem::forget(secondary);
                        }
                    }
                };
            }
            if ready.await.is_err() {
                contained!(drop(future));
            } else {
                contained!({
                    let _ = activity.activate();
                });
                match std::panic::AssertUnwindSafe(future).catch_unwind().await {
                    Ok(dreamvm_bif_inet::ClassicUdpCommandDisposition::Reply { result }) => {
                        if let Some(notice) = notice.take() {
                            contained!(notice.commit_inet_reply(result));
                        }
                    }
                    Ok(dreamvm_bif_inet::ClassicUdpCommandDisposition::Fatal) => {
                        // The table-home lane remains independent of a caller
                        // or later controlling-owner replacement.
                        contained!(
                            home.send(dreamvm_node_substrate::HostOp::ClassicDatagramFailed {
                                port
                            })
                        );
                    }
                    Err(payload) => {
                        if incident.is_none() {
                            incident = Some(payload);
                        } else {
                            contained!(drop(payload));
                        }
                    }
                }
            }
            // Every independent source retires even if an earlier wake or
            // payload destructor panics. No resident or heap loan is present.
            contained!(drop(notice));
            contained!(drop(recipe));
            contained!(drop(activity));
            if let Some(payload) = incident {
                std::panic::resume_unwind(payload);
            }
        });
        PreparedClassicDatagramCallback { start: Some(start) }
    }
}

/// One original CommandOwned request in the task's existing materialization
/// seat. Publication leaves source custody here until postlease cleanup.
pub(crate) struct PendingResidentClassicDatagram {
    pub(crate) request: Option<dreamvm_interp::ResidentPortSettlementRequest>,
    pub(crate) port: dreamvm_term::Port,
    pub(crate) preparation: Option<ClassicDatagramPreparation>,
    pub(crate) deliveries: Arc<dreamvm_resources::socket_delivery::SocketDeliveryRegistry>,
    pub(crate) home: dreamvm_node_substrate::HostOpSender,
    pub(crate) runtime: tokio::runtime::Handle,
    pub(crate) published: Option<PreparedClassicDatagramCallback>,
}

impl PendingResidentClassicDatagram {
    /// Source retirement is called only after its exact task and heap loans end.
    /// A published latch opens once; an unpublished latch cancels its worker.
    pub(crate) fn retire_after_lease(mut self, activate: bool) -> std::thread::Result<()> {
        let mut incident = None;
        macro_rules! retire {
            ($effect:expr) => {
                if let Err(payload) =
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| $effect))
                {
                    if incident.is_none() {
                        incident = Some(payload);
                    } else if let Err(secondary) =
                        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(payload)))
                    {
                        std::mem::forget(secondary);
                    }
                }
            };
        }
        if let Some(callback) = self.published.take() {
            if activate || self.request.is_none() {
                retire!(callback.commit());
            } else {
                retire!(drop(callback));
            }
        }
        if let Some(request) = self.request.take() {
            if let Err(payload) = request.retire() {
                if incident.is_none() {
                    incident = Some(payload);
                } else {
                    retire!(drop(payload));
                }
            }
        }
        retire!(drop(self.preparation.take()));
        retire!(drop(self.deliveries));
        retire!(drop(self.home));
        retire!(drop(self.runtime));
        retire!(drop(self.port));
        incident.map_or(Ok(()), Err)
    }
}

/// The original BEAM bang-send continuation retains its exact trace and result
/// sources until the callback and sender terminal have both been admitted.
pub(crate) struct PendingResidentClassicDatagramSend {
    pub(crate) request: Option<dreamvm_interp::SelectedSendRequest>,
    pub(crate) ordinary: Vec<crate::task::PendingResidentOrdinarySendTrace>,
    pub(crate) seq_trace: Option<crate::task::PendingResidentSeqTraceSend>,
    pub(crate) return_message: Option<dreamvm_term::OwnedTerm>,
    pub(crate) port: dreamvm_term::Port,
    pub(crate) preparation: Option<Result<ClassicDatagramPreparation, Vec<u8>>>,
    pub(crate) deliveries: Arc<dreamvm_resources::socket_delivery::SocketDeliveryRegistry>,
    pub(crate) home: dreamvm_node_substrate::HostOpSender,
    pub(crate) runtime: tokio::runtime::Handle,
    pub(crate) prepared_callback: Option<PreparedClassicDatagramCallback>,
    pub(crate) published: Option<PreparedClassicDatagramCallback>,
}
impl PendingResidentClassicDatagramSend {
    pub(crate) fn retire_after_lease(mut self) -> std::thread::Result<()> {
        let mut incident = None;
        macro_rules! retire {
            ($effect:expr) => {
                if let Err(payload) =
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| $effect))
                {
                    if incident.is_none() {
                        incident = Some(payload);
                    } else {
                        crate::host_attachment::retire_panic_contained(payload);
                    }
                }
            };
        }
        if let Some(callback) = self.prepared_callback.take() {
            retire!(drop(callback));
        }
        // Accepted driver callbacks remain accepted when their caller exits.
        if let Some(callback) = self.published.take() {
            retire!(callback.commit());
        }
        for event in self.ordinary {
            match event {
                crate::task::PendingResidentOrdinarySendTrace::ModuleEvent(event)
                | crate::task::PendingResidentOrdinarySendTrace::PreparedModuleEvent(event)
                | crate::task::PendingResidentOrdinarySendTrace::CallbackReady(event) => {
                    if let Err(payload) = event.retire() {
                        if incident.is_none() {
                            incident = Some(payload);
                        } else {
                            crate::host_attachment::retire_panic_contained(payload);
                        }
                    }
                }
                other => retire!(drop(other)),
            }
        }
        retire!(drop(self.seq_trace));
        retire!(drop(self.return_message));
        retire!(drop(self.preparation));
        retire!(drop(self.request));
        retire!(drop(self.deliveries));
        retire!(drop(self.home));
        retire!(drop(self.runtime));
        retire!(drop(self.port));
        incident.map_or(Ok(()), Err)
    }
}
