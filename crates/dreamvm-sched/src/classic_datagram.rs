//! Original raw UDP command preparation before callback publication.

pub(crate) use dreamvm_node_substrate::selected_port_home::{
    ClassicDatagramPreparation, ClassicDatagramPreparationProgress,
};
use std::sync::Arc;

type ClassicCallbackStart = (
    dreamvm_bif_inet::PreparedClassicDriverCommand,
    Option<dreamvm_resources::socket_delivery::PreparedSocketNotice>,
);

/// The same dormant worker latch as selected OS port commands. Dropping an
/// unpublished latch retires its owned source at the existing offlease owner.
/// A failed start returns that same admitted command for contained retirement.
pub(crate) struct PreparedClassicDatagramCallback {
    start: Option<tokio::sync::oneshot::Sender<ClassicCallbackStart>>,
    command: Option<dreamvm_bif_inet::PreparedClassicDriverCommand>,
    notice: Option<dreamvm_resources::socket_delivery::PreparedSocketNotice>,
}

impl PreparedClassicDatagramCallback {
    /// Open only after original result/IP and preceding trace publication.
    pub(crate) fn commit(mut self) {
        let mut command = self.command.take().expect("one original callback source");
        let mut notice = self.notice.take();
        command.admit_callback(&mut notice);
        // Admission captures effects without invoking notices. Their original
        // offloan containment must not prevent the admitted worker starting.
        let mut first = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            command.publish_callback_effects()
        }))
        .err();
        if let Err((command, notice)) = self
            .start
            .take()
            .expect("one original callback latch")
            .send((command, notice))
        {
            for result in [
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(command))),
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(notice))),
            ] {
                if let Err(incident) = result {
                    if first.is_none() {
                        first = Some(incident);
                    } else if let Err(secondary) =
                        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(incident)))
                    {
                        std::mem::forget(secondary);
                    }
                }
            }
        }
        if let Some(incident) = first {
            std::panic::resume_unwind(incident);
        }
    }
}

/// All reply, activity, destination and source admission precedes this
/// ordinary dormant worker. It never owns a resident or table authority.
pub(crate) fn prepare_classic_datagram_callback(
    preparation: ClassicDatagramPreparation,
    notice: Option<dreamvm_resources::socket_delivery::PreparedSocketNotice>,
    activity: Arc<dreamvm_resources::port_profile::PortActivityToken>,
    runtime: &tokio::runtime::Handle,
    home: dreamvm_node_substrate::HostOpSender,
    port: dreamvm_term::Port,
) -> PreparedClassicDatagramCallback {
    let (command, recipe, publish) = preparation.into_parts();
    assert_eq!(
        notice.is_some(),
        publish,
        "the original valid tag has its admitted notice"
    );
    let (start, ready) = tokio::sync::oneshot::channel::<ClassicCallbackStart>();
    runtime.spawn(async move {
        use futures_util::FutureExt;
        let mut incident = None;
        let mut notice = None;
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
        if let Ok((command, admitted_notice)) = ready.await {
            notice = admitted_notice;
            let future = command.start_after_caller_admission().unwrap_or_else(|_| {
                panic!("original payload preparation precedes worker admission")
            });
            contained!({
                let _ = activity.activate();
            });
            match std::panic::AssertUnwindSafe(future).catch_unwind().await {
                Ok(dreamvm_bif_inet::ClassicDriverCommandDisposition::Reply {
                    result,
                    close,
                    emit_closed,
                }) => {
                    if let Some(notice) = notice.take() {
                        contained!(notice.commit_inet_reply(result));
                    }
                    if close.is_some() || emit_closed {
                        contained!(
                            home.send(dreamvm_node_substrate::HostOp::ClassicDriverFailed(
                                Box::new(dreamvm_node_substrate::ClassicDriverFailedOp {
                                    port,
                                    reason: close,
                                    emit_closed,
                                    closed_receipt: None,
                                    closed_notice: None,
                                })
                            ))
                        );
                    }
                }
                Ok(dreamvm_bif_inet::ClassicDriverCommandDisposition::ReplyAndContinue {
                    result,
                    continuation,
                }) => {
                    if let Some(notice) = notice.take() {
                        contained!(notice.commit_inet_reply(result));
                    }
                    if let Err(payload) = std::panic::AssertUnwindSafe(continuation.finish())
                        .catch_unwind()
                        .await
                    {
                        if incident.is_none() {
                            incident = Some(payload);
                        } else {
                            contained!(drop(payload));
                        }
                    }
                }
                Ok(dreamvm_bif_inet::ClassicDriverCommandDisposition::Fatal) => {
                    // The table-home lane remains independent of a caller
                    // or later controlling-owner replacement.
                    contained!(
                        home.send(dreamvm_node_substrate::HostOp::ClassicDriverFailed(
                            Box::new(dreamvm_node_substrate::ClassicDriverFailedOp {
                                port,
                                reason: Some(erly_symbols::Atom::known("einval")),
                                emit_closed: false,
                                closed_receipt: None,
                                closed_notice: None,
                            })
                        ))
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
    PreparedClassicDatagramCallback {
        start: Some(start),
        command: Some(command),
        notice,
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
        if let Some(request) = self.request.take()
            && let Err(payload) = request.retire()
        {
            if incident.is_none() {
                incident = Some(payload);
            } else {
                retire!(drop(payload));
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
    pub(crate) ordinary: crate::task::PreparedResidentSendTraces,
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
        let _ = self.request;
        retire!(drop(self.deliveries));
        retire!(drop(self.home));
        retire!(drop(self.runtime));
        retire!(drop(self.port));
        incident.map_or(Ok(()), Err)
    }
}

pub(crate) struct PendingResidentClassicDatagramFlight {
    request: Option<dreamvm_interp::ResidentPortSettlementRequestTransfer>,
    port: dreamvm_term::Port,
    preparation: Option<ClassicDatagramPreparation>,
    deliveries: Arc<dreamvm_resources::socket_delivery::SocketDeliveryRegistry>,
    home: dreamvm_node_substrate::HostOpSender,
    runtime: tokio::runtime::Handle,
    published: Option<PreparedClassicDatagramCallback>,
}
impl PendingResidentClassicDatagram {
    pub(crate) fn into_owner_transfer(self) -> PendingResidentClassicDatagramFlight {
        let Self {
            request,
            port,
            preparation,
            deliveries,
            home,
            runtime,
            published,
        } = self;
        let request =
            request.map(dreamvm_interp::ResidentPortSettlementRequest::into_owner_transfer);
        PendingResidentClassicDatagramFlight {
            request,
            port,
            preparation,
            deliveries,
            home,
            runtime,
            published,
        }
    }
}
impl PendingResidentClassicDatagramFlight {
    pub(crate) fn restore(self) -> PendingResidentClassicDatagram {
        let Self {
            request,
            port,
            preparation,
            deliveries,
            home,
            runtime,
            published,
        } = self;
        let request = request.map(dreamvm_interp::ResidentPortSettlementRequestTransfer::restore);
        PendingResidentClassicDatagram {
            request,
            port,
            preparation,
            deliveries,
            home,
            runtime,
            published,
        }
    }
}
