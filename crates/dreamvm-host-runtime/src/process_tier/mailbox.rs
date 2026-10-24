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
                required_cursor_work,
                ..
            } => {
                std::thread::yield_now();
                session
                    .reserve_cursor_capacity(required_cursor_work)
                    .resume(TASK_BRIDGE_DELIVERY_WORK_BUDGET)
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
pub(super) struct ProcessApplyCancellation<'a> {
    mailbox: &'a NativeMailbox,
    effects: &'a RuntimeHostEffects,
    pid: &'a DreamPid,
    generation: u64,
    armed: bool,
}

#[cfg(feature = "beam")]
impl Drop for ProcessApplyCancellation<'_> {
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
    idle_waker: Option<std::task::Waker>,
    pub(super) owner_prompt: Option<NativeOwnerPrompt>,
    pending_ready: Option<AckLatch>,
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
    Request,
    ProcessRequest,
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
    request_ref: Option<DreamRef>,
    process_control: Option<Arc<dreamvm_node_substrate::ProcessRequestControl>>,
    deadline: Option<std::time::Instant>,
    probe: bool,
    claimed: bool,
    cancelled: bool,
    pub(super) result: Option<Result<NativeReceiveReply, RecvTimeout>>,
    waker: Option<std::task::Waker>,
}

pub(super) struct NativeProcessRequestGuard<'a> {
    mailbox: &'a NativeMailbox,
    effects: &'a RuntimeHostEffects,
    control: Arc<dreamvm_node_substrate::ProcessRequestControl>,
    armed: bool,
}

impl NativeProcessRequestGuard<'_> {
    pub(super) fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for NativeProcessRequestGuard<'_> {
    fn drop(&mut self) {
        if self.armed {
            self.control.cancel();
            self.mailbox.prompt_owner(self.effects);
        }
    }
}

pub(super) struct NativeReceiveGuard<'a> {
    mailbox: &'a NativeMailbox,
    effects: &'a RuntimeHostEffects,
    generation: u64,
}

impl Drop for NativeReceiveGuard<'_> {
    fn drop(&mut self) {
        let (retired, wake, ready) = {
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
                if state
                    .request
                    .as_ref()
                    .is_some_and(|request| request.result.is_some())
                {
                    (
                        state.request.take(),
                        state.idle_waker.take(),
                        state.pending_ready.take(),
                    )
                } else {
                    let request = state
                        .request
                        .as_mut()
                        .expect("the matching receive intent remains installed");
                    request.cancelled = true;
                    (None, request.waker.take(), None)
                }
            } else {
                (None, state.idle_waker.take(), state.pending_ready.take())
            }
        };
        // A pending intent remains as a tombstone until the scheduler cancels
        // its exact mailbox preparation. Owned delivery retirement and
        // arbitrary resource destructors run outside the endpoint lock.
        retire_native_home_value(retired);
        if let Some(waker) = wake {
            wake_without_unwind(waker);
        }
        if let Some(ack) = ready {
            ack.fire(InitAck::Ready);
        }
        self.mailbox.prompt_owner(self.effects);
    }
}

fn wake_without_unwind(waker: std::task::Waker) {
    if let Err(incident) = std::panic::catch_unwind(AssertUnwindSafe(|| waker.wake())) {
        retire_native_home_value(incident);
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

    /// Acknowledge readiness immediately when the endpoint is idle. If a
    /// canceled receive still belongs to the resident owner, let that owner
    /// acknowledge readiness after it retires the exact receive first.
    pub(super) fn ready(&self, effects: &RuntimeHostEffects, ack: &AckLatch) {
        let (ready_now, retired) = {
            let mut state = self.state.lock().expect("native context poisoned");
            if state.closed {
                return;
            }
            if state.request.is_none() {
                (true, None)
            } else {
                (false, state.pending_ready.replace(ack.clone()))
            }
        };
        retire_native_home_value(retired);
        if ready_now {
            ack.fire(InitAck::Ready);
        } else {
            self.prompt_owner(effects);
        }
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

    pub(crate) async fn receive_request(
        self: &Arc<Self>,
        effects: &RuntimeHostEffects,
        request_ref: DreamRef,
        timeout: Option<Duration>,
    ) -> Result<OwnedTerm, RecvTimeout> {
        self.wait_owner_idle(effects).await?;
        let (guard, deadline) = self.begin_receive(
            effects,
            timeout,
            false,
            NativeReceivePurpose::Request,
            Some(request_ref),
        )?;
        self.prompt_owner(effects);
        let mut timer =
            deadline.map(|deadline| Box::pin(tokio::time::sleep_until(deadline.into())));
        std::future::poll_fn(|context| {
            if let Some(sleep) = timer.as_mut()
                && sleep.as_mut().poll(context).is_ready()
            {
                self.prompt_owner(effects);
                timer = None;
            }
            self.poll_receive_completion(guard.generation, context.waker())
        })
        .await
        .map(NativeReceiveReply::into_message)
    }

    pub(crate) async fn process_request(
        self: &Arc<Self>,
        effects: &RuntimeHostEffects,
        pid: &DreamPid,
        reference: DreamRef,
        destination: dreamvm_node_substrate::SendDest,
        source: dreamvm_nif::EncodeRecipeTransfer,
        deadline: Option<std::time::Instant>,
    ) -> Result<OwnedTerm, dreamvm_messaging::ProcessCallError> {
        let pending = PendingNativeProcessRequest::new(
            Arc::clone(self),
            effects.clone(),
            pid.clone(),
            ProcessRequestDestinationTransfer::Direct(destination),
            reference,
            source,
        );
        self.wait_owner_idle(effects)
            .await
            .map_err(|_| dreamvm_messaging::ProcessCallError::Closed)?;
        let (destination, reference, source) = pending.into_parts();
        let ProcessRequestDestinationTransfer::Direct(destination) = destination else {
            unreachable!("the mailbox request has one already-resolved destination")
        };
        let (mut guard, receive) = self.begin_process_request(
            effects,
            pid,
            reference,
            destination,
            source,
            deadline,
        )?;
        let mut receive = Box::pin(receive);
        let mut timer = deadline.map(|deadline| Box::pin(tokio::time::sleep_until(deadline.into())));
        let result = std::future::poll_fn(|context| {
            if let Some(sleep) = timer.as_mut()
                && sleep.as_mut().poll(context).is_ready()
            {
                timer = None;
                self.prompt_owner(effects);
            }
            match receive.as_mut().poll(context) {
                std::task::Poll::Ready(result) => std::task::Poll::Ready(
                    result.unwrap_or(Err(dreamvm_messaging::ProcessCallError::Closed)),
                ),
                std::task::Poll::Pending => std::task::Poll::Pending,
            }
        })
        .await;
        guard.disarm();
        self.wait_owner_idle(effects)
            .await
            .map_err(|_| dreamvm_messaging::ProcessCallError::Closed)?;
        result
    }

    pub(crate) fn process_request_blocking(
        self: &Arc<Self>,
        effects: &RuntimeHostEffects,
        pid: &DreamPid,
        reference: DreamRef,
        destination: dreamvm_node_substrate::SendDest,
        source: dreamvm_nif::EncodeRecipeTransfer,
        deadline: Option<std::time::Instant>,
    ) -> Result<OwnedTerm, dreamvm_messaging::ProcessCallError> {
        let pending = PendingNativeProcessRequest::new(
            Arc::clone(self),
            effects.clone(),
            pid.clone(),
            ProcessRequestDestinationTransfer::Direct(destination),
            reference,
            source,
        );
        self.wait_owner_idle_blocking(effects)
            .map_err(|_| dreamvm_messaging::ProcessCallError::Closed)?;
        let (destination, reference, source) = pending.into_parts();
        let ProcessRequestDestinationTransfer::Direct(destination) = destination else {
            unreachable!("the mailbox request has one already-resolved destination")
        };
        let (mut guard, receive) = self.begin_process_request(
            effects,
            pid,
            reference,
            destination,
            source,
            deadline,
        )?;
        let mut receive = Box::pin(receive);
        let waker = std::task::Waker::from(Arc::new(crate::node::ThreadWake(std::thread::current())));
        let mut context = std::task::Context::from_waker(&waker);
        let mut prompted = false;
        let result = loop {
            if let std::task::Poll::Ready(result) = receive.as_mut().poll(&mut context) {
                break result.unwrap_or(Err(dreamvm_messaging::ProcessCallError::Closed));
            }
            if !prompted && deadline.is_some_and(|deadline| std::time::Instant::now() >= deadline) {
                prompted = true;
                self.prompt_owner(effects);
            }
            match deadline.filter(|_| !prompted) {
                Some(deadline) => std::thread::park_timeout(
                    deadline.saturating_duration_since(std::time::Instant::now()),
                ),
                None => std::thread::park(),
            }
        };
        guard.disarm();
        self.wait_owner_idle_blocking(effects)
            .map_err(|_| dreamvm_messaging::ProcessCallError::Closed)?;
        result
    }

    fn begin_process_request<'a>(
        &'a self,
        effects: &'a RuntimeHostEffects,
        pid: &DreamPid,
        reference: DreamRef,
        destination: dreamvm_node_substrate::SendDest,
        source: dreamvm_nif::EncodeRecipeTransfer,
        deadline: Option<std::time::Instant>,
    ) -> Result<
        (
            NativeProcessRequestGuard<'a>,
            tokio::sync::oneshot::Receiver<Result<OwnedTerm, dreamvm_messaging::ProcessCallError>>,
        ),
        dreamvm_messaging::ProcessCallError,
    > {
        let mut publication = Some((destination, source));
        let admission = {
            let mut state = self.state.lock().expect("native context poisoned");
            if state.closed {
                None
            } else {
                assert!(
                    state.request.is_none(),
                    "one process context admits one request intent"
                );
                state.generation = state
                    .generation
                    .checked_add(1)
                    .expect("process operation generation exhausted");
                let generation = state.generation;
                let control = dreamvm_node_substrate::ProcessRequestControl::new(generation);
                let (ack, receive) = dreamvm_node_substrate::ProcessRequestAck::channel();
                state.request = Some(NativeReceiveRequest {
                    generation,
                    purpose: NativeReceivePurpose::ProcessRequest,
                    request_ref: Some(reference.clone()),
                    process_control: Some(Arc::clone(&control)),
                    deadline,
                    probe: false,
                    claimed: false,
                    cancelled: false,
                    result: None,
                    waker: None,
                });
                let (destination, source) = publication
                    .take()
                    .expect("one request source is installed after admission");
                let request = dreamvm_node_substrate::ProcessRequest {
                    generation,
                    reference,
                    destination,
                    source,
                    deadline,
                    control: Arc::clone(&control),
                    ack,
                };
                Some((generation, control, request, receive))
            }
        };
        let Some((generation, control, request, receive)) = admission else {
            retire_native_home_value(publication);
            return Err(dreamvm_messaging::ProcessCallError::Closed);
        };
        let guard = NativeProcessRequestGuard {
            mailbox: self,
            effects,
            control,
            armed: true,
        };
        let mut guard = guard;
        if effects
            .send(HostOp::RequestInProcess {
                pid: pid.clone(),
                request,
            })
            .is_err()
        {
            guard.disarm();
            self.rollback_process_request(generation);
            return Err(dreamvm_messaging::ProcessCallError::Closed);
        }
        Ok((guard, receive))
    }

    fn rollback_process_request(&self, generation: u64) {
        let (request, idle_waker, pending_ready) = {
            let mut state = self.state.lock().expect("native context poisoned");
            if state
                .request
                .as_ref()
                .is_some_and(|request| request.generation == generation)
            {
                (
                    state.request.take(),
                    state.idle_waker.take(),
                    state.pending_ready.take(),
                )
            } else {
                (None, None, None)
            }
        };
        retire_native_home_value(request);
        if let Some(waker) = idle_waker {
            wake_without_unwind(waker);
        }
        if let Some(ack) = pending_ready {
            ack.fire(InitAck::Ready);
        }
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
        self.wait_owner_idle(effects).await?;
        let (guard, deadline) = self.begin_receive(effects, timeout, probe, purpose, None)?;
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
            self.poll_receive_completion(guard.generation, context.waker())
        })
        .await
    }

    fn poll_receive_completion(
        &self,
        generation: u64,
        waker: &std::task::Waker,
    ) -> std::task::Poll<Result<NativeReceiveReply, RecvTimeout>> {
        let mut retired_waker = Some(waker.clone());
        let (poll, retired_request, idle_waker, pending_ready) = {
            let mut state = self.state.lock().expect("native receive endpoint poisoned");
            let request = state
                .request
                .as_ref()
                .expect("an active receive retains its intent");
            assert_eq!(request.generation, generation);
            if request.result.is_some() || state.closed {
                // Taking the completion also withdraws its intent. Otherwise
                // the owner can deliver another message into the cleared slot
                // before the original receive guard drops.
                let mut request = state
                    .request
                    .take()
                    .expect("the completed receive is installed");
                let result = request.result.take().unwrap_or(Err(RecvTimeout::Closed));
                (
                    std::task::Poll::Ready(result),
                    Some(request),
                    state.idle_waker.take(),
                    state.pending_ready.take(),
                )
            } else {
                std::mem::swap(
                    &mut state
                        .request
                        .as_mut()
                        .expect("the pending receive is installed")
                        .waker,
                    &mut retired_waker,
                );
                (std::task::Poll::Pending, None, None, None)
            }
        };
        retire_native_home_value(retired_request);
        retire_native_home_value(retired_waker);
        if let Some(waker) = idle_waker {
            wake_without_unwind(waker);
        }
        if let Some(ack) = pending_ready {
            ack.fire(InitAck::Ready);
        }
        poll
    }

    pub(super) async fn wait_owner_idle(
        &self,
        effects: &RuntimeHostEffects,
    ) -> Result<(), RecvTimeout> {
        std::future::poll_fn(|context| {
            let retired_waker = {
                let mut state = self.state.lock().expect("native context poisoned");
                if state.closed {
                    return std::task::Poll::Ready(Err(RecvTimeout::Closed));
                }
                if state.request.is_none() {
                    return std::task::Poll::Ready(Ok(()));
                }
                state.idle_waker.replace(context.waker().clone())
            };
            // A Waker may own arbitrary executor state. Retire it after the
            // endpoint lock is released.
            retire_native_home_value(retired_waker);
            self.prompt_owner(effects);
            std::task::Poll::Pending
        })
        .await
    }

    pub(super) fn wait_owner_idle_blocking(
        &self,
        effects: &RuntimeHostEffects,
    ) -> Result<(), RecvTimeout> {
        let waker =
            std::task::Waker::from(Arc::new(crate::node::ThreadWake(std::thread::current())));
        loop {
            let retired_waker = {
                let mut state = self.state.lock().expect("native context poisoned");
                if state.closed {
                    return Err(RecvTimeout::Closed);
                }
                if state.request.is_none() {
                    return Ok(());
                }
                state.idle_waker.replace(waker.clone())
            };
            retire_native_home_value(retired_waker);
            self.prompt_owner(effects);
            std::thread::park();
        }
    }

    pub(crate) async fn apply(
        self: &Arc<Self>,
        effects: &RuntimeHostEffects,
        pid: &DreamPid,
        target: dreamvm_messaging::ProcessApplyTarget,
        arguments: dreamvm_node_substrate::ProcessApplyArguments,
        caught: bool,
    ) -> dreamvm_messaging::ProcessApplyResult {
        self.wait_owner_idle(effects)
            .await
            .map_err(|_| dreamvm_messaging::ProcessApplyError::Closed)?;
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
        self.wait_owner_idle_blocking(effects)
            .map_err(|_| dreamvm_messaging::ProcessApplyError::Closed)?;
        let (receive, mut cancellation) =
            self.dispatch_apply(effects, pid, target, arguments, caught)?;
        let result = receive
            .blocking_recv()
            .map_err(|_| dreamvm_messaging::ProcessApplyError::Closed)?;
        cancellation.armed = false;
        result
    }

    fn begin_receive<'a>(
        self: &'a Arc<Self>,
        effects: &'a RuntimeHostEffects,
        timeout: Option<Duration>,
        probe: bool,
        purpose: NativeReceivePurpose,
        request_ref: Option<DreamRef>,
    ) -> Result<(NativeReceiveGuard<'a>, Option<std::time::Instant>), RecvTimeout> {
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
                request_ref,
                process_control: None,
                deadline,
                probe,
                claimed: false,
                cancelled: false,
                result: None,
                waker: None,
            });
            (generation, deadline)
        };
        let guard = NativeReceiveGuard {
            mailbox: self,
            effects,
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
        self.wait_owner_idle_blocking(effects)?;
        let (guard, mut deadline) =
            self.begin_receive(effects, timeout, probe, NativeReceivePurpose::Message, None)?;
        let waker =
            std::task::Waker::from(Arc::new(crate::node::ThreadWake(std::thread::current())));
        self.prompt_owner(effects);
        loop {
            if let std::task::Poll::Ready(result) =
                self.poll_receive_completion(guard.generation, &waker)
            {
                return result.map(NativeReceiveReply::into_message);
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
    fn dispatch_apply<'a>(
        self: &'a Arc<Self>,
        effects: &'a RuntimeHostEffects,
        pid: &'a DreamPid,
        target: dreamvm_node_substrate::ProcessApplyTarget,
        arguments: dreamvm_node_substrate::ProcessApplyArguments,
        caught: bool,
    ) -> Result<
        (
            tokio::sync::oneshot::Receiver<dreamvm_node_substrate::ProcessApplyResult>,
            ProcessApplyCancellation<'a>,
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
            mailbox: self,
            effects,
            pid,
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
        let (receive, scope, idle, prompt, pending_ready) = {
            let mut state = self.state.lock().expect("native receive endpoint poisoned");
            state.closed = true;
            let receive = state
                .request
                .as_mut()
                .and_then(|request| request.waker.take());
            (
                receive,
                state.scope_waker.take(),
                state.idle_waker.take(),
                state.owner_prompt.take(),
                state.pending_ready.take(),
            )
        };
        retire_native_home_value(prompt);
        retire_native_home_value(pending_ready);
        for waker in [receive, scope, idle].into_iter().flatten() {
            wake_without_unwind(waker);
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
    fn service_cancelled_receive(
        &mut self,
        residents: &mut dreamvm_process::ResidentOps<'_, '_>,
        pid: &DreamPid,
    ) -> bool {
        let generation = {
            let state = self
                .mailbox
                .state
                .lock()
                .expect("native receive endpoint poisoned");
            let Some(request) = state.request.as_ref() else {
                return false;
            };
            let cancelled_receive = request.process_control.is_none() && request.cancelled;
            let retired_process_request = request
                .process_control
                .as_ref()
                .is_some_and(|control| control.is_idle());
            if !cancelled_receive && !retired_process_request {
                return false;
            }
            request.generation
        };

        if self.preparing == Some(generation)
            || self.selected.is_some_and(|(selected, _)| selected == generation)
        {
            residents.cancel_native_mailbox_receive(pid);
            self.preparing = None;
            self.selected = None;
        }

        let (request, idle_waker, pending_ready, owner_prompt) = {
            let mut state = self
                .mailbox
                .state
                .lock()
                .expect("native receive endpoint poisoned");
            let still_retired = state.request.as_ref().is_some_and(|request| {
                request.generation == generation
                    && (request.process_control.is_none() && request.cancelled
                        || request
                            .process_control
                            .as_ref()
                            .is_some_and(|control| control.is_idle()))
            });
            if still_retired {
                (
                    state.request.take(),
                    state.idle_waker.take(),
                    state.pending_ready.take(),
                    state.owner_prompt.take(),
                )
            } else {
                (None, None, None, None)
            }
        };
        let serviced = request.is_some();

        if let Some(prompt) = owner_prompt {
            prompt.ack.complete(Ok(ProcessEffectOutcome::Done));
        }
        retire_native_home_value(request);
        if let Some(waker) = idle_waker {
            wake_without_unwind(waker);
        }
        if let Some(ack) = pending_ready {
            ack.fire(InitAck::Ready);
        }
        serviced
    }

    fn take_message_owned(
        &mut self,
        residents: &mut dreamvm_process::ResidentOps<'_, '_>,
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
        if let Some(control) = state
            .request
            .as_ref()
            .and_then(|request| request.process_control.as_ref())
        {
            if !control.is_idle() {
                return Ok(None);
            }
            let request = state.request.take();
            let idle_waker = state.idle_waker.take();
            let pending_ready = state.pending_ready.take();
            if let Some(prompt) = state.owner_prompt.as_ref() {
                prompt.ack.complete(Ok(ProcessEffectOutcome::Done));
            }
            drop(state);
            retire_native_home_value(request);
            if let Some(waker) = idle_waker {
                wake_without_unwind(waker);
            }
            if let Some(ack) = pending_ready {
                ack.fire(InitAck::Ready);
            }
            return Ok(None);
        }
        let generation = state.request.as_ref().map(|request| request.generation);
        let cancelled = state
            .request
            .as_ref()
            .is_some_and(|request| request.cancelled);
        if (preparing.is_some() && *preparing != generation) || cancelled {
            drop(state);
            residents.cancel_native_mailbox_receive(pid);
            *selected = None;
            *preparing = None;
            state = mailbox
                .state
                .lock()
                .expect("native receive endpoint poisoned");
        }
        if state
            .request
            .as_ref()
            .is_some_and(|request| request.cancelled)
        {
            let request = state.request.take();
            let idle_waker = state.idle_waker.take();
            let pending_ready = state.pending_ready.take();
            if let Some(prompt) = state.owner_prompt.as_ref() {
                // The endpoint is idle only after the exact in-flight receive
                // preparation has been canceled above.
                prompt.ack.complete(Ok(ProcessEffectOutcome::Done));
            }
            drop(state);
            retire_native_home_value(request);
            if let Some(waker) = idle_waker {
                wake_without_unwind(waker);
            }
            if let Some(ack) = pending_ready {
                ack.fire(InitAck::Ready);
            }
            return Ok(None);
        }
        if let Some(prompt) = state.owner_prompt.as_ref() {
            // The private receiver has no registered waker, so this cannot run
            // user code under the endpoint lock.
            prompt.ack.complete(Ok(ProcessEffectOutcome::Done));
        }
        let Some(request) = state.request.as_mut() else {
            let pending_ready = state.pending_ready.take();
            if let Some(waker) = state.idle_waker.take() {
                drop(state);
                if let Some(ack) = pending_ready {
                    ack.fire(InitAck::Ready);
                }
                wake_without_unwind(waker);
                return Ok(None);
            }
            drop(state);
            if let Some(ack) = pending_ready {
                ack.fire(InitAck::Ready);
            }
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
            NativeReceivePurpose::Request => residents.take_native_request_message_owned(
                pid,
                request
                    .request_ref
                    .as_ref()
                    .expect("a request receive retains its exact reference")
                    .clone(),
            ),
            NativeReceivePurpose::ProcessRequest => {
                unreachable!("the kernel owns an admitted process request")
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

    fn handle_message_owned(&mut self, source: OwnedTerm) {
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
                Some(request) if !request.cancelled => {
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
                Some(_) | None => (Some(source), None),
            }
        };
        if let Some(source) = retired {
            retire_selected_task_bridge_payload(source);
        }
        if let Some(waker) = waker {
            waker.wake();
        }
    }
}

impl Drop for TaskBridge {
    fn drop(&mut self) {
        self.mailbox.close();
    }
}

#[cfg(all(test, feature = "beam"))]
mod completion_tests {
    use super::*;
    use std::task::{Poll, Waker};

    #[test]
    fn consumed_completion_withdraws_intent_before_its_guard_drops() {
        std::thread::Builder::new()
            .stack_size(dreamvm_sched::BEAM_INTERP_STACK_SIZE)
            .spawn(|| {
                let mut scheduler = dreamvm_sched::Scheduler::new(
                    dreamvm_atom_table::AtomTable::default(),
                    dreamvm_bif_erlang::BifTable::new(),
                )
                .expect("test scheduler");
                let mailbox = Arc::new(NativeMailbox::default());
                let pid = scheduler
                    .admit_root_rust_host(
                        TaskBridge::new(Arc::clone(&mailbox)),
                        dreamvm_sched::RootRustHostConfig::new(
                            SpawnOpts::default(),
                            "completion-withdrawal",
                        ),
                    )
                    .expect("admit the real mailbox owner");
                let effects = RuntimeHostEffects::resident(
                    dreamvm_node_substrate::ResidentHostEffects::try_bind_current(
                        scheduler.host_op_sender(),
                        pid.clone(),
                    )
                    .expect("bind the original resident generation"),
                );
                let (first_guard, _) = mailbox
                    .begin_receive(&effects, None, false, NativeReceivePurpose::Message, None)
                    .unwrap();
                assert!(
                    mailbox
                        .poll_receive_completion(first_guard.generation, Waker::noop())
                        .is_pending()
                );
                mailbox.prompt_owner(&effects);
                assert!(
                    scheduler
                        .test_deliver_owned_message(&pid, OwnedTerm::portable_small(11).unwrap(),)
                );
                scheduler.run_one();
                assert!(
                    scheduler
                        .test_deliver_owned_message(&pid, OwnedTerm::portable_small(13).unwrap(),)
                );

                // Pause after the shared async/blocking completion consumer,
                // keeping its original guard alive while the owner runs again.
                let Poll::Ready(Ok(NativeReceiveReply::Message(first))) =
                    mailbox.poll_receive_completion(first_guard.generation, Waker::noop())
                else {
                    panic!("the original receive has its committed result")
                };
                assert_eq!(first.as_portable_small(), Some(11));
                assert!(mailbox.state.lock().unwrap().request.is_none());
                scheduler.run_one();
                assert_eq!(
                    scheduler.test_with_resident(&pid, |process| process.pending_message_len()),
                    Some(1),
                    "another owner turn cannot consume mail for the completed receive"
                );

                let (next_guard, _) = mailbox
                    .begin_receive(&effects, None, false, NativeReceivePurpose::Message, None)
                    .unwrap();
                drop(first_guard);
                assert_eq!(
                    mailbox
                        .state
                        .lock()
                        .unwrap()
                        .request
                        .as_ref()
                        .unwrap()
                        .generation,
                    next_guard.generation,
                    "the retired guard cannot withdraw the replacement intent"
                );
                mailbox.prompt_owner(&effects);
                scheduler.run_one();
                let Poll::Ready(Ok(NativeReceiveReply::Message(second))) =
                    mailbox.poll_receive_completion(next_guard.generation, Waker::noop())
                else {
                    panic!("the replacement receive consumes the original unread successor")
                };
                assert_eq!(second.as_portable_small(), Some(13));
                drop(next_guard);
                assert_eq!(
                    scheduler.test_with_resident(&pid, |process| process.pending_message_len()),
                    Some(0)
                );
            })
            .expect("spawn canonical scheduler stack")
            .join()
            .unwrap();
    }
}
