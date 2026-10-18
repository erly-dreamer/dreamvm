//! The native receive endpoint and the `TaskBridge` resident owner.

use super::*;

pub(super) fn drive_selected_task_bridge_delivery<T: Decode>(
    source: OwnedTerm,
    kernel_mask: KernelMask,
    reply_scope: &dreamvm_messaging::ReplyScope,
) -> Delivery<T> {
    let mut progress = classify_scoped::<T>(source, kernel_mask, reply_scope)
        .resume(TASK_BRIDGE_DELIVERY_WORK_BUDGET);
    loop {
        progress = match progress {
            SelectedDeliveryProgress::Pending { session, .. } => {
                session.resume(TASK_BRIDGE_DELIVERY_WORK_BUDGET)
            }
            SelectedDeliveryProgress::NeedCapacity {
                session,
                request: OwnedDecodeCapacityRequest::CursorWork(required),
                ..
            } => {
                std::thread::yield_now();
                session
                    .reserve_cursor_capacity(required)
                    .resume(TASK_BRIDGE_DELIVERY_WORK_BUDGET)
            }
            SelectedDeliveryProgress::NeedCapacity { session, .. } => {
                std::thread::yield_now();
                session.resume(TASK_BRIDGE_DELIVERY_WORK_BUDGET)
            }
            SelectedDeliveryProgress::RoleSelectionFailed {
                failure,
                draft,
                scope,
                work_charged,
            } if failure.rejection == OwnedTermRoleSelectionRejection::Storage => {
                std::thread::yield_now();
                SelectedDeliveryProgress::RoleSelectionFailed {
                    failure,
                    draft,
                    scope,
                    work_charged,
                }
                .retry_role_selection()
            }
            SelectedDeliveryProgress::RoleSelectionFailed {
                failure,
                draft,
                scope,
                ..
            } => {
                let rejection = failure.rejection;
                retire_selected_task_bridge_payload(failure.source);
                retire_native_home_value((failure.paths, draft, scope));
                panic!("selected task-bridge role selection invariant failed: {rejection:?}");
            }
            SelectedDeliveryProgress::Ready {
                delivery,
                retired_source,
                ..
            } => {
                if let Some(source) = retired_source {
                    retire_selected_task_bridge_payload(source);
                }
                return delivery;
            }
            SelectedDeliveryProgress::Failed { source, .. } => {
                retire_selected_task_bridge_payload(source);
                panic!("selected task-bridge delivery projection invariant failed");
            }
        };
    }
}

#[cfg(feature = "beam")]
pub(super) struct ProcessApplyCancellation {
    mailbox: Arc<NativeMailbox>,
    effects: RuntimeHostEffects,
    pid: DreamPid,
    generation: u64,
    armed: bool,
}

#[cfg(feature = "beam")]
impl Drop for ProcessApplyCancellation {
    fn drop(&mut self) {
        if self.armed {
            self.mailbox.close();
            let _ = self.effects.send(HostOp::CancelProcessApply {
                pid: self.pid.clone(),
                generation: self.generation,
            });
        }
    }
}

/// One receive intent and one independently owned completion. Unread values
/// never enter this endpoint; they remain in the resident inbox.
#[derive(Default)]
pub(crate) struct NativeMailbox {
    pub(super) state: Mutex<NativeMailboxState>,
}

#[derive(Default)]
pub(super) struct NativeMailboxState {
    pub(super) generation: u64,
    pub(super) request: Option<NativeReceiveRequest>,
    closed: bool,
    pub(super) scope_waker: Option<std::task::Waker>,
    pub(super) owner_prompt: Option<NativeOwnerPrompt>,
}

/// The actual outstanding owner prompt, acknowledged only by endpoint service.
/// Its private receiver is inspected with `try_recv`, never polled or awaited.
pub(super) struct NativeOwnerPrompt {
    pub(super) ack: ProcessEffectAck,
    receive: tokio::sync::oneshot::Receiver<Result<ProcessEffectOutcome, ProcessEffectError>>,
}

#[derive(Clone, Copy)]
pub(super) enum NativeReceivePurpose {
    Message,
    Service,
    System,
    SysMetadata,
}

pub(crate) enum NativeServiceMessage {
    Message(OwnedTerm),
    ParentExit(OwnedTerm),
}

pub(super) enum NativeReceiveReply {
    Message(OwnedTerm),
    ParentExit(OwnedTerm),
    SysMetadata(dreamvm_process::ResidentNativeSysMetadata),
}

impl NativeReceiveReply {
    fn into_message(self) -> OwnedTerm {
        match self {
            Self::Message(message) => message,
            Self::SysMetadata(_) | Self::ParentExit(_) => {
                unreachable!("message receive retains its original purpose")
            }
        }
    }
}

pub(super) struct NativeReceiveRequest {
    generation: u64,
    purpose: NativeReceivePurpose,
    deadline: Option<std::time::Instant>,
    probe: bool,
    claimed: bool,
    pub(super) result: Option<Result<NativeReceiveReply, RecvTimeout>>,
    waker: Option<std::task::Waker>,
}

pub(super) struct NativeReceiveGuard {
    mailbox: Arc<NativeMailbox>,
    effects: RuntimeHostEffects,
    generation: u64,
}

impl Drop for NativeReceiveGuard {
    fn drop(&mut self) {
        let retired = {
            let mut state = self
                .mailbox
                .state
                .lock()
                .expect("native receive endpoint poisoned");
            if state
                .request
                .as_ref()
                .is_some_and(|request| request.generation == self.generation)
            {
                state.request.take()
            } else {
                None
            }
        };
        // Owned delivery retirement and arbitrary resource destructors run
        // outside the endpoint lock. Owner service cancels source preparation.
        retire_native_home_value(retired);
        self.mailbox.prompt_owner(&self.effects);
    }
}

impl NativeMailbox {
    fn prompt_owner(&self, effects: &RuntimeHostEffects) {
        let (retired, accepted) = {
            let mut state = self.state.lock().expect("native receive endpoint poisoned");
            if state.closed {
                return;
            }
            if let Some(prompt) = state.owner_prompt.as_mut()
                && matches!(
                    prompt.receive.try_recv(),
                    Err(tokio::sync::oneshot::error::TryRecvError::Empty)
                )
            {
                return;
            }
            let (ack, receive) = ProcessEffectAck::channel();
            let retired = state
                .owner_prompt
                .replace(NativeOwnerPrompt { ack, receive });
            // Publish while holding the endpoint lock: owner entry cannot
            // acknowledge this receipt before its prompt has been enqueued.
            (retired, effects.wake_scheduler())
        };
        retire_native_home_value(retired);
        if !accepted {
            self.close();
        }
    }

    pub(crate) fn ensure_live(&self) -> Result<(), ProcessEffectError> {
        if self.state.lock().expect("native context poisoned").closed {
            return Err(ProcessEffectError::ProcessGone);
        }
        Ok(())
    }

    pub(crate) async fn receive(
        self: &Arc<Self>,
        effects: &RuntimeHostEffects,
        timeout: Option<Duration>,
        probe: bool,
    ) -> Result<OwnedTerm, RecvTimeout> {
        self.receive_selected(effects, timeout, probe, NativeReceivePurpose::Message)
            .await
            .map(NativeReceiveReply::into_message)
    }

    pub(crate) async fn receive_service(
        self: &Arc<Self>,
        effects: &RuntimeHostEffects,
        timeout: Option<Duration>,
        probe: bool,
        suspended: bool,
    ) -> Result<NativeServiceMessage, RecvTimeout> {
        let purpose = if suspended {
            NativeReceivePurpose::System
        } else {
            NativeReceivePurpose::Service
        };
        match self
            .receive_selected(effects, timeout, probe, purpose)
            .await?
        {
            NativeReceiveReply::Message(message) => Ok(NativeServiceMessage::Message(message)),
            NativeReceiveReply::ParentExit(message) => {
                Ok(NativeServiceMessage::ParentExit(message))
            }
            NativeReceiveReply::SysMetadata(_) => {
                unreachable!("service receive retains its original purpose")
            }
        }
    }

    pub(crate) async fn sys_metadata(
        self: &Arc<Self>,
        effects: &RuntimeHostEffects,
    ) -> Result<dreamvm_process::ResidentNativeSysMetadata, RecvTimeout> {
        match self
            .receive_selected(effects, None, false, NativeReceivePurpose::SysMetadata)
            .await?
        {
            NativeReceiveReply::SysMetadata(metadata) => Ok(metadata),
            NativeReceiveReply::Message(_) | NativeReceiveReply::ParentExit(_) => {
                unreachable!("metadata retains its original endpoint purpose")
            }
        }
    }

    async fn receive_selected(
        self: &Arc<Self>,
        effects: &RuntimeHostEffects,
        timeout: Option<Duration>,
        probe: bool,
        purpose: NativeReceivePurpose,
    ) -> Result<NativeReceiveReply, RecvTimeout> {
        let (_guard, deadline) = self.begin_receive(effects, timeout, probe, purpose)?;
        self.prompt_owner(effects);
        // The timer only prompts the resident owner. It cannot select timeout
        // against mail or a candidate already undergoing bounded detachment.
        let mut timer =
            deadline.map(|deadline| Box::pin(tokio::time::sleep_until(deadline.into())));
        std::future::poll_fn(|context| {
            if let Some(sleep) = timer.as_mut()
                && sleep.as_mut().poll(context).is_ready()
            {
                self.prompt_owner(effects);
                timer = None;
            }
            let mut state = self.state.lock().expect("native receive endpoint poisoned");
            let closed = state.closed;
            let request = state
                .request
                .as_mut()
                .expect("an active receive retains its intent");
            if let Some(result) = request.result.take() {
                return std::task::Poll::Ready(result);
            }
            if closed {
                return std::task::Poll::Ready(Err(RecvTimeout::Closed));
            }
            request.waker = Some(context.waker().clone());
            std::task::Poll::Pending
        })
        .await
    }

    pub(crate) async fn apply(
        self: &Arc<Self>,
        effects: &RuntimeHostEffects,
        pid: &DreamPid,
        target: dreamvm_messaging::ProcessApplyTarget,
        arguments: dreamvm_node_substrate::ProcessApplyArguments,
        caught: bool,
    ) -> dreamvm_messaging::ProcessApplyResult {
        #[cfg(feature = "beam")]
        {
            let (receive, mut cancellation) =
                self.dispatch_apply(effects, pid, target, arguments, caught)?;
            let result = receive
                .await
                .map_err(|_| dreamvm_messaging::ProcessApplyError::Closed)?;
            cancellation.armed = false;
            result
        }
        #[cfg(not(feature = "beam"))]
        {
            let _ = (effects, pid, caught);
            retire_native_home_value((target, arguments));
            self.ensure_live()
                .map_err(|_| dreamvm_messaging::ProcessApplyError::Closed)?;
            Err(dreamvm_messaging::ProcessApplyError::Unavailable)
        }
    }

    #[cfg(feature = "beam")]
    pub(super) fn apply_blocking(
        self: &Arc<Self>,
        effects: &RuntimeHostEffects,
        pid: &DreamPid,
        target: dreamvm_messaging::ProcessApplyTarget,
        arguments: dreamvm_node_substrate::ProcessApplyArguments,
        caught: bool,
    ) -> dreamvm_messaging::ProcessApplyResult {
        let (receive, mut cancellation) =
            self.dispatch_apply(effects, pid, target, arguments, caught)?;
        let result = receive
            .blocking_recv()
            .map_err(|_| dreamvm_messaging::ProcessApplyError::Closed)?;
        cancellation.armed = false;
        result
    }

    fn begin_receive(
        self: &Arc<Self>,
        effects: &RuntimeHostEffects,
        timeout: Option<Duration>,
        probe: bool,
        purpose: NativeReceivePurpose,
    ) -> Result<(NativeReceiveGuard, Option<std::time::Instant>), RecvTimeout> {
        let (generation, deadline) = {
            let mut state = self.state.lock().expect("native receive endpoint poisoned");
            if state.closed {
                return Err(RecvTimeout::Closed);
            }
            assert!(
                state.request.is_none(),
                "a process context owns one receive intent"
            );
            state.generation = state
                .generation
                .checked_add(1)
                .expect("native receive generation exhausted");
            let generation = state.generation;
            let deadline =
                timeout.and_then(|duration| std::time::Instant::now().checked_add(duration));
            state.request = Some(NativeReceiveRequest {
                generation,
                purpose,
                deadline,
                probe,
                claimed: false,
                result: None,
                waker: None,
            });
            (generation, deadline)
        };
        let guard = NativeReceiveGuard {
            mailbox: Arc::clone(self),
            effects: effects.clone(),
            generation,
        };
        Ok((guard, deadline))
    }

    pub(super) fn receive_blocking(
        self: &Arc<Self>,
        effects: &RuntimeHostEffects,
        timeout: Option<Duration>,
        probe: bool,
    ) -> Result<OwnedTerm, RecvTimeout> {
        let (_guard, mut deadline) =
            self.begin_receive(effects, timeout, probe, NativeReceivePurpose::Message)?;
        let waker =
            std::task::Waker::from(Arc::new(crate::node::ThreadWake(std::thread::current())));
        self.prompt_owner(effects);
        loop {
            {
                let mut state = self.state.lock().expect("native receive endpoint poisoned");
                let closed = state.closed;
                let request = state
                    .request
                    .as_mut()
                    .expect("an active receive retains its intent");
                if let Some(result) = request.result.take() {
                    return result.map(NativeReceiveReply::into_message);
                }
                if closed {
                    return Err(RecvTimeout::Closed);
                }
                request.waker = Some(waker.clone());
            }
            if let Some(cutoff) = deadline {
                let remaining = cutoff.saturating_duration_since(std::time::Instant::now());
                if !remaining.is_zero() {
                    std::thread::park_timeout(remaining);
                    continue;
                }
                // Only the resident owner chooses timeout. Prompt it once,
                // then wait for its answer or closure without polling.
                self.prompt_owner(effects);
                deadline = None;
            }
            std::thread::park();
        }
    }

    #[cfg(feature = "beam")]
    fn dispatch_apply(
        self: &Arc<Self>,
        effects: &RuntimeHostEffects,
        pid: &DreamPid,
        target: dreamvm_node_substrate::ProcessApplyTarget,
        arguments: dreamvm_node_substrate::ProcessApplyArguments,
        caught: bool,
    ) -> Result<
        (
            tokio::sync::oneshot::Receiver<dreamvm_node_substrate::ProcessApplyResult>,
            ProcessApplyCancellation,
        ),
        dreamvm_node_substrate::ProcessApplyError,
    > {
        let pending = PendingProcessApply::new(target, arguments);
        let generation = {
            let mut state = self.state.lock().expect("native context poisoned");
            if state.closed {
                return Err(dreamvm_node_substrate::ProcessApplyError::Closed);
            }
            assert!(
                state.request.is_none(),
                "apply borrows one exclusive process context"
            );
            state.generation = state
                .generation
                .checked_add(1)
                .expect("process operation generation exhausted");
            state.generation
        };
        let (target, arguments) = pending.into_parts();
        let (ack, receive) = dreamvm_node_substrate::ProcessApplyAck::channel();
        effects
            .send(HostOp::ApplyInProcess {
                pid: pid.clone(),
                request: dreamvm_node_substrate::ProcessApplyRequest {
                    generation,
                    target,
                    arguments,
                    caught,
                    ack,
                },
            })
            .map_err(|_| dreamvm_node_substrate::ProcessApplyError::Closed)?;
        let cancellation = ProcessApplyCancellation {
            mailbox: Arc::clone(self),
            effects: effects.clone(),
            pid: pid.clone(),
            generation,
            armed: true,
        };
        Ok((receive, cancellation))
    }

    pub(super) async fn scope_closed(&self) {
        std::future::poll_fn(|context| {
            let waker = context.waker().clone();
            let (poll, retired) = {
                let mut state = self.state.lock().expect("native receive endpoint poisoned");
                if state.closed {
                    (std::task::Poll::Ready(()), Some(waker))
                } else {
                    (std::task::Poll::Pending, state.scope_waker.replace(waker))
                }
            };
            retire_native_home_value(retired);
            poll
        })
        .await;
    }

    pub(crate) fn close(&self) {
        let (receive, scope, prompt) = {
            let mut state = self.state.lock().expect("native receive endpoint poisoned");
            state.closed = true;
            let receive = state
                .request
                .as_mut()
                .and_then(|request| request.waker.take());
            (receive, state.scope_waker.take(), state.owner_prompt.take())
        };
        retire_native_home_value(prompt);
        for waker in [receive, scope].into_iter().flatten() {
            let outcome = std::panic::catch_unwind(AssertUnwindSafe(|| waker.wake()));
            if let Err(incident) = outcome {
                retire_native_home_value(incident);
            }
        }
    }
}

/// One resident receive owner shared by native Rust execution homes.
pub(crate) struct TaskBridge {
    pub(super) mailbox: Arc<NativeMailbox>,
    pub(super) selected: Option<(u64, dreamvm_process::ResidentNativeMessageKind)>,
    pub(super) preparing: Option<u64>,
}

impl TaskBridge {
    pub(crate) fn new(mailbox: Arc<NativeMailbox>) -> Self {
        Self {
            mailbox,
            selected: None,
            preparing: None,
        }
    }
}

impl RustProcess for TaskBridge {
    fn take_message_owned(
        &mut self,
        residents: &mut dreamvm_process::ResidentOps<'_>,
        pid: &DreamPid,
    ) -> Result<
        Option<(OwnedTerm, Option<dreamvm_process::OwnedSeqTraceToken>)>,
        dreamvm_process::ResidentNativeMailboxTakeFailure,
    > {
        let Self {
            mailbox,
            selected,
            preparing,
        } = self;
        let mut state = mailbox
            .state
            .lock()
            .expect("native receive endpoint poisoned");
        if let Some(prompt) = state.owner_prompt.as_ref() {
            // Complete before inspecting current intent. The private receiver
            // has no registered waker, so this cannot run user code under the
            // endpoint lock. A subsequent producer must publish a fresh prompt.
            prompt.ack.complete(Ok(ProcessEffectOutcome::Done));
        }
        let generation = state.request.as_ref().map(|request| request.generation);
        if preparing.is_some() && *preparing != generation {
            drop(state);
            residents.cancel_native_mailbox_receive(pid);
            *preparing = None;
            // The prompt which published a replacement intent may have been
            // consumed by this cleanup turn. Recheck it now instead of waiting
            // for an idle polling backstop.
            state = mailbox
                .state
                .lock()
                .expect("native receive endpoint poisoned");
        }
        let Some(request) = state.request.as_mut() else {
            return Ok(None);
        };
        if request.result.is_some() || selected.is_some() {
            return Ok(None);
        }
        let mut message_kind = dreamvm_process::ResidentNativeMessageKind::Message;
        let taken = match request.purpose {
            NativeReceivePurpose::Service | NativeReceivePurpose::System => residents
                .take_native_service_message_owned(
                    pid,
                    matches!(request.purpose, NativeReceivePurpose::System),
                )
                .map(|message| {
                    message.map(|(source, token, kind)| {
                        message_kind = kind;
                        (source, token)
                    })
                }),
            NativeReceivePurpose::Message => {
                dreamvm_rust_process::take_native_message_with_residents(residents, pid)
            }
            NativeReceivePurpose::SysMetadata => {
                match residents.take_native_sys_metadata_owned(pid) {
                    Ok(Some(metadata)) => {
                        *preparing = None;
                        request.result = Some(Ok(NativeReceiveReply::SysMetadata(metadata)));
                        let waker = request.waker.take();
                        drop(state);
                        if let Some(waker) = waker {
                            waker.wake();
                        }
                        return Ok(None);
                    }
                    Ok(None) => Ok(None),
                    Err(failure) => Err(failure),
                }
            }
        };
        match &taken {
            Ok(Some(_)) => {
                *selected = Some((request.generation, message_kind));
                *preparing = None;
            }
            Err(dreamvm_process::ResidentNativeMailboxTakeFailure::Pending { .. }) => {
                request.claimed = true;
                *preparing = Some(request.generation);
            }
            Ok(None)
                if !request.claimed
                    && (request.probe
                        || request
                            .deadline
                            .is_some_and(|deadline| std::time::Instant::now() >= deadline)) =>
            {
                request.result = Some(Err(RecvTimeout::Timeout));
                let waker = request.waker.take();
                drop(state);
                if let Some(waker) = waker {
                    waker.wake();
                }
                return Ok(None);
            }
            _ => {}
        }
        taken
    }

    fn handle_message_owned(&mut self, source: OwnedTerm) -> Vec<OwnedTerm> {
        let (retired, waker) = {
            let mut state = self
                .mailbox
                .state
                .lock()
                .expect("native receive endpoint poisoned");
            let selected = self.selected.take();
            match state.request.as_mut().filter(|request| {
                Some(request.generation) == selected.map(|(generation, _)| generation)
            }) {
                Some(request) => {
                    let (_, kind) = selected
                        .expect("the original selected message retains its generation and kind");
                    request.result = Some(Ok(match kind {
                        dreamvm_process::ResidentNativeMessageKind::Message => {
                            NativeReceiveReply::Message(source)
                        }
                        dreamvm_process::ResidentNativeMessageKind::ParentExit => {
                            NativeReceiveReply::ParentExit(source)
                        }
                    }));
                    (None, request.waker.take())
                }
                None => (Some(source), None),
            }
        };
        if let Some(source) = retired {
            retire_selected_task_bridge_payload(source);
        }
        if let Some(waker) = waker {
            waker.wake();
        }
        Vec::new()
    }
}

impl Drop for TaskBridge {
    fn drop(&mut self) {
        self.mailbox.close();
    }
}
