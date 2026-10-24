//! The Tokio-task process context.

use super::*;

/// The pid, mailbox, messaging, and lifecycle effects available to an async
/// process body.
///
/// Receive awaits the resident mailbox owner without occupying a VM scheduler.
pub struct AsyncCtx {
    pub(super) pid: DreamPid,
    pub(super) mailbox: Arc<NativeMailbox>,
    pub(super) ack: AckLatch,
    pub(super) host_op_tx: RuntimeHostEffects,
    pub(super) kernel_mask: KernelMask,
    pub(super) resource_owner: ResourceOwner,
}

impl AsyncCtx {
    fn ensure_live(&self) -> Result<(), ProcessEffectError> {
        self.mailbox.ensure_live_for_effect(&self.host_op_tx)
    }

    /// Enter a BEAM function as this process and resume with its result.
    ///
    /// The applied function shares this pid, mailbox, dictionary and group
    /// leader. An uncaught BEAM exception terminates this process. Use
    /// [`Self::apply_caught`] to inspect an exception and continue. Missing
    /// initial code uses ordinary runtime loading and error-handler rules; an
    /// embedded runtime does not load code automatically.
    ///
    /// # Errors
    ///
    /// Reports unavailable BEAM execution, rejected argument installation or
    /// storage admission, and a closed process. Missing exports follow ordinary
    /// BEAM exception rules. No companion process is created.
    ///
    /// # Cancellation
    ///
    /// After dispatch, dropping this future before it returns terminates the
    /// process and closes its context, including when a result was published
    /// concurrently. Later context operations refuse. Returning a result
    /// disarms cancellation.
    #[cfg(feature = "beam")]
    pub async fn apply(
        &mut self,
        module: Atom,
        function: Atom,
        arguments: Vec<OwnedTerm>,
    ) -> Result<OwnedTerm, dreamvm_node_substrate::ProcessApplyError> {
        self.apply_owned(
            dreamvm_node_substrate::ProcessApplyTarget::Mfa { module, function },
            arguments,
            false,
        )
        .await
    }

    /// Enter BEAM as this process and return exceptions to the Rust continuation.
    ///
    /// An exception preserves its class, original reason and BEAM stacktrace.
    /// The same dictionary, unread mailbox and group leader survive return or
    /// exception. Initial targets use the runtime's ordinary code-loading policy.
    ///
    /// # Errors
    ///
    /// Returns the exact caught exception or the admission errors from
    /// [`Self::apply`]. Cancellation has the same process-terminal policy.
    #[cfg(feature = "beam")]
    pub async fn apply_caught(
        &mut self,
        module: Atom,
        function: Atom,
        arguments: Vec<OwnedTerm>,
    ) -> Result<OwnedTerm, dreamvm_node_substrate::ProcessApplyError> {
        self.apply_owned(
            dreamvm_node_substrate::ProcessApplyTarget::Mfa { module, function },
            arguments,
            true,
        )
        .await
    }

    /// Invoke an owned BEAM fun as this process and resume with its result.
    ///
    /// The fun shares this pid, mailbox, dictionary and group leader. Its
    /// initial target uses ordinary code-loading policy. Builtin funs need no
    /// loaded OTP wrapper module. An uncaught exception terminates this
    /// process; use [`Self::apply_fun_caught`] to inspect it and continue.
    /// Entry failures such as `badfun` and `badarity` include the runtime's
    /// `dreamvm_native_apply:apply/2` frame. Accepted tail calls discard that
    /// frame, including when the called function raises.
    ///
    /// # Errors
    ///
    /// Returns the admission and closed-process errors from [`Self::apply`].
    ///
    /// # Cancellation
    ///
    /// Dropping a dispatched call before it returns terminates this process,
    /// with the same policy as [`Self::apply`].
    #[cfg(feature = "beam")]
    pub async fn apply_fun(
        &mut self,
        fun: OwnedTerm,
        arguments: Vec<OwnedTerm>,
    ) -> Result<OwnedTerm, dreamvm_node_substrate::ProcessApplyError> {
        self.apply_owned(
            dreamvm_node_substrate::ProcessApplyTarget::Fun(fun),
            arguments,
            false,
        )
        .await
    }

    /// Invoke an owned BEAM fun and return exceptions to this continuation.
    ///
    /// Exceptions retain their exact class, reason and BEAM stacktrace,
    /// including the entry-failure frame described by [`Self::apply_fun`].
    /// The fun's initial target uses ordinary code-loading policy; builtin
    /// funs need no loaded OTP wrapper. The first apply acknowledges readiness.
    ///
    /// # Errors
    ///
    /// Returns the caught exception or admission errors from [`Self::apply_fun`].
    #[cfg(feature = "beam")]
    pub async fn apply_fun_caught(
        &mut self,
        fun: OwnedTerm,
        arguments: Vec<OwnedTerm>,
    ) -> Result<OwnedTerm, dreamvm_node_substrate::ProcessApplyError> {
        self.apply_owned(
            dreamvm_node_substrate::ProcessApplyTarget::Fun(fun),
            arguments,
            true,
        )
        .await
    }

    #[cfg(feature = "beam")]
    async fn apply_owned(
        &mut self,
        target: dreamvm_node_substrate::ProcessApplyTarget,
        arguments: Vec<OwnedTerm>,
        caught: bool,
    ) -> Result<OwnedTerm, dreamvm_node_substrate::ProcessApplyError> {
        self.apply_arguments(
            target,
            dreamvm_node_substrate::ProcessApplyArguments::Owned(arguments),
            caught,
        )
        .await
    }

    async fn apply_arguments(
        &mut self,
        target: dreamvm_messaging::ProcessApplyTarget,
        arguments: dreamvm_node_substrate::ProcessApplyArguments,
        caught: bool,
    ) -> dreamvm_messaging::ProcessApplyResult {
        let pending = PendingProcessApply::new(target, arguments);
        self.mailbox
            .wait_owner_idle(&self.host_op_tx)
            .await
            .map_err(|_| dreamvm_node_substrate::ProcessApplyError::Closed)?;
        self.ensure_live()
            .map_err(|_| dreamvm_node_substrate::ProcessApplyError::Closed)?;
        self.ack.fire(InitAck::Ready);
        if !self.ack.wait_startup_ready().await {
            return Err(dreamvm_node_substrate::ProcessApplyError::Closed);
        }
        let (target, arguments) = pending.into_parts();
        #[cfg(feature = "beam")]
        {
            self.mailbox
                .apply(&self.host_op_tx, &self.pid, target, arguments, caught)
                .await
        }
        #[cfg(not(feature = "beam"))]
        {
            let _ = caught;
            retire_native_home_value(target);
            retire_native_home_value(arguments);
            Err(dreamvm_messaging::ProcessApplyError::Unavailable)
        }
    }

    /// Call a typed service request as this process through `gen_server:call/3`.
    ///
    /// Pass a BEAM destination such as a pid, registered atom, or a
    /// `(via, module, name)` tuple. Registry callbacks run under this pid and
    /// dictionary. Selective receive leaves unrelated mail unread. The timeout
    /// is passed in milliseconds and bounds ordinary BEAM reply waiting;
    /// registry resolution follows the registry's own behavior.
    ///
    /// Destination and request may borrow local non-Send state. They encode and
    /// retire on the caller's executor before their owned recipe enters the
    /// original process heap. An encoding or subsequent preparation retirement
    /// panic closes the process with `system_limit`; capacity refusal remains a
    /// typed error. Dropping an unpolled call only retires its inputs.
    ///
    /// Dropping an active call terminates this process.
    ///
    /// # Errors
    ///
    /// Returns [`crate::CallError::Apply`] for admission errors or exact caught
    /// BEAM exceptions, including timeout and calling self. A runtime without
    /// BEAM execution reports `Unavailable`. Reply decoding uses the request's
    /// associated reply type and reports ordinary codec errors.
    pub fn call<R, D>(
        &mut self,
        destination: D,
        request: R,
        timeout: Duration,
    ) -> impl std::future::Future<Output = Result<R::Reply, crate::CallError>>
    where
        R: dreamvm_messaging::Request,
        D: Encode,
    {
        let sources = BorrowedCallSources {
            destination: Some(destination),
            request: Some(request),
        };
        async move {
            self.ensure_live().map_err(|_| {
                crate::CallError::Apply(dreamvm_messaging::ProcessApplyError::Closed)
            })?;
            self.ack.fire(InitAck::Ready);
            if !self.ack.wait_startup_ready().await {
                return Err(crate::CallError::Apply(
                    dreamvm_messaging::ProcessApplyError::Closed,
                ));
            }
            let (destination, request) = sources.into_parts();
            #[cfg(not(feature = "beam"))]
            {
                let _ = timeout;
                let mut incident = None;
                for retirement in [
                    std::panic::catch_unwind(AssertUnwindSafe(|| drop(destination))),
                    std::panic::catch_unwind(AssertUnwindSafe(|| drop(request))),
                ] {
                    if let Err(later) = retirement {
                        if incident.is_none() {
                            incident = Some(later);
                        } else {
                            retire_native_home_value(later);
                        }
                    }
                }
                if let Some(incident) = incident {
                    self.mailbox.close();
                    if let Err(source) = self.host_op_tx.send_selected_native_exit_source(
                        self.pid.clone(),
                        SelectedNativeExitSource::system_limit(),
                    ) {
                        crate::retire_selected_native_exit_source(source);
                    }
                    retire_native_home_value(incident);
                    return Err(crate::CallError::Apply(
                        dreamvm_messaging::ProcessApplyError::Closed,
                    ));
                }
                Err(crate::CallError::Apply(
                    dreamvm_messaging::ProcessApplyError::Unavailable,
                ))
            }
            #[cfg(feature = "beam")]
            {
                let arguments =
                    self.prepare_borrowed_call_arguments(destination, request, timeout)?;
                self.apply_arguments(process_call_target(), arguments, true)
                    .await
                    .map_err(crate::CallError::Apply)
                    .and_then(crate::node::decode_process_call_reply)
            }
        }
    }

    #[cfg(feature = "beam")]
    fn prepare_borrowed_call_arguments<D: Encode, R: Encode>(
        &self,
        destination: D,
        request: R,
        timeout: Duration,
    ) -> Result<dreamvm_node_substrate::ProcessApplyArguments, crate::CallError> {
        prepare_process_call_arguments(
            &self.host_op_tx,
            &self.mailbox,
            &self.pid,
            destination,
            request,
            timeout,
        )
    }

    /// This process's pid.
    pub fn self_pid(&self) -> DreamPid {
        self.pid.clone()
    }

    /// Borrow the VM-scoped owner capability for this process.
    ///
    /// Pass it to `Resource::new_owned` or `track_owner`. The capability is
    /// minted while this pid is live; process exit revokes it before draining
    /// owner-down hooks, including clones retained by detached work.
    pub fn resource_owner(&self) -> &ResourceOwner {
        &self.resource_owner
    }

    /// Explicitly ack init success for a loop-less body (one that never calls
    /// [`recv`](Self::recv) before doing its work). Idempotent.
    pub fn ready(&mut self) {
        if self
            .mailbox
            .ensure_live_for_effect(&self.host_op_tx)
            .is_ok()
        {
            self.ack.fire(InitAck::Ready);
        }
    }

    /// Send a typed message to a pid or registered name.
    ///
    /// This has OTP `!` semantics: the message is fire-and-forget, and sending
    /// to a pid that has already exited still succeeds.
    ///
    /// Local and remote pids, local names, and `{name, node}` destinations use
    /// the runtime's ordinary send path. `global` and `via` need a callback
    /// into BEAM and return [`ProcessEffectError::UnroutableDestination`].
    ///
    /// # Errors
    ///
    /// Returns [`ProcessEffectError::UnroutableDestination`] for a `global` or
    /// `via` destination. Returns [`ProcessEffectError::VmStopped`] if the VM
    /// stops before the send can be queued. Once queued, the selected runtime
    /// owns the payload at its FIFO cutoff and performs encoding on the
    /// scheduler thread. A later construction or publication failure exits
    /// this process; it cannot retroactively fail this enqueue-only call.
    ///
    /// The selected runtime therefore accepts only owned encoders that are
    /// safe to move to the scheduler thread. Borrowed payloads, `Rc` values,
    /// and encoders tied to thread-local state are not accepted.
    pub fn send<T>(&self, dest: impl IntoDest, msg: T) -> Result<(), ProcessEffectError>
    where
        T: Encode + Send + 'static,
    {
        self.ensure_live()?;
        send_from_process_home(&self.pid, &self.mailbox, &self.host_op_tx, dest, msg)
    }

    /// Answer a received gen call as this process.
    ///
    /// The reply follows the caller's pid or alias route and has ordinary OTP
    /// send semantics. A caller that has exited or cancelled its alias drops a
    /// late reply silently. The capability is consumed, preventing a second
    /// reply through the same value.
    ///
    /// # Errors
    ///
    /// Returns [`ProcessEffectError::VmStopped`] when the VM stops before
    /// the reply can be queued. Once queued, the selected runtime owns the
    /// payload at its FIFO cutoff and performs encoding on the scheduler
    /// thread. A later construction or publication failure exits this process;
    /// it cannot retroactively fail this enqueue-only call.
    ///
    /// The selected runtime therefore accepts only owned encoders that are
    /// safe to move to the scheduler thread. Borrowed payloads, `Rc` values,
    /// and encoders tied to thread-local state are not accepted.
    pub fn reply<T>(&self, to: ReplyTo, value: T) -> Result<(), ProcessEffectError>
    where
        T: Encode + Send + 'static,
    {
        self.ensure_live()?;
        reply_from_process_home(&self.pid, &self.mailbox, &self.host_op_tx, to, value)
    }

    /// Arm a one-shot timer delivering `{timeout, Reference, Message}`.
    ///
    /// # Errors
    ///
    /// Returns [`ProcessEffectError::RemoteUnsupported`] for a remote destination,
    /// or [`ProcessEffectError::UnroutableDestination`] for an alias or registry
    /// destination. Returns [`ProcessEffectError::VmStopped`] if the arm or its
    /// acknowledgement cannot complete, or the scheduler's typed preparation
    /// failure if it refuses the timer source.
    pub async fn start_timer<T>(
        &mut self,
        dest: impl IntoDest,
        delay: Duration,
        msg: T,
    ) -> Result<DreamRef, ProcessEffectError>
    where
        T: Encode + Send + 'static,
    {
        self.arm_timer(dest, delay, msg, true).await
    }

    /// Arm a one-shot timer delivering the bare message.
    ///
    /// # Errors
    ///
    /// Returns [`ProcessEffectError::RemoteUnsupported`] for a remote destination,
    /// or [`ProcessEffectError::UnroutableDestination`] for an alias or registry
    /// destination. Returns [`ProcessEffectError::VmStopped`] if the arm or its
    /// acknowledgement cannot complete, or the scheduler's typed preparation
    /// failure if it refuses the timer source.
    pub async fn send_after<T>(
        &mut self,
        dest: impl IntoDest,
        delay: Duration,
        msg: T,
    ) -> Result<DreamRef, ProcessEffectError>
    where
        T: Encode + Send + 'static,
    {
        self.arm_timer(dest, delay, msg, false).await
    }

    async fn arm_timer<T>(
        &mut self,
        dest: impl IntoDest,
        delay: Duration,
        msg: T,
        wrapped: bool,
    ) -> Result<DreamRef, ProcessEffectError>
    where
        T: Encode + Send + 'static,
    {
        let destination = timer_dest_to_selected(
            self.host_op_tx.identity_domain(),
            &self.host_op_tx.live_node(),
            dest,
        )?;
        let reference = fresh_process_ref(self.host_op_tx.identity_domain());
        self.ensure_live()?;
        let (ack, rx) = ProcessEffectAck::channel();
        let source = SelectedHostSendSource::from_typed(msg);
        if let Err(source) = self.host_op_tx.send_selected_native_timer_source(
            self.pid.clone(),
            reference.clone(),
            destination,
            duration_to_relative_ms(delay),
            source,
            wrapped,
            true,
            Some(ack),
        ) {
            crate::retire_selected_host_send_source(source);
            return Err(ProcessEffectError::VmStopped);
        }
        let mut cancellation_guard =
            TimerArmCancellationGuard::new(&self.host_op_tx, &self.pid, reference.clone());
        match rx.await.map_err(|_| ProcessEffectError::VmStopped)?? {
            ProcessEffectOutcome::Done => {
                self.host_op_tx
                    .send_selected_native_timer_commit(self.pid.clone(), reference.clone())
                    .map_err(|_| ProcessEffectError::VmStopped)?;
                cancellation_guard.disarm();
                Ok(reference)
            }
            other => unreachable!("arm timer returned {other:?}"),
        }
    }

    /// Cancel a timer and return how long it had left.
    ///
    /// # Errors
    ///
    /// Returns [`ProcessEffectError::VmStopped`] if the VM stops before the
    /// cancellation can be queued or acknowledged. An unknown or already-fired
    /// `timer` is not an error: it resolves to `Ok(None)`.
    ///
    /// # Cancellation
    ///
    /// The first poll queues the cancellation. Dropping the future after that
    /// point abandons the remaining-time result, but does not retract the
    /// cancellation.
    pub async fn cancel_timer(
        &mut self,
        timer: &DreamRef,
    ) -> Result<Option<Duration>, ProcessEffectError> {
        self.access_timer(timer, true).await
    }

    /// Read a timer's remaining duration without cancelling it.
    ///
    /// # Errors
    ///
    /// Returns [`ProcessEffectError::VmStopped`] if the VM stops before the
    /// read can be queued or acknowledged. An unknown or already-fired `timer`
    /// is not an error: it resolves to `Ok(None)`.
    ///
    /// # Cancellation
    ///
    /// The first poll queues the read. Dropping the future after that point
    /// abandons its result; it does not cancel or modify the timer.
    pub async fn read_timer(
        &mut self,
        timer: &DreamRef,
    ) -> Result<Option<Duration>, ProcessEffectError> {
        self.access_timer(timer, false).await
    }

    async fn access_timer(
        &mut self,
        timer: &DreamRef,
        cancel: bool,
    ) -> Result<Option<Duration>, ProcessEffectError> {
        self.ensure_live()?;
        let (ack, rx) = ProcessEffectAck::channel();
        self.host_op_tx
            .send_selected_native_timer_access(self.pid.clone(), timer.clone(), cancel, Some(ack))
            .map_err(|_| ProcessEffectError::VmStopped)?;
        match rx.await.map_err(|_| ProcessEffectError::VmStopped)?? {
            ProcessEffectOutcome::TimerAccess(remaining) => {
                Ok(remaining.map(Duration::from_millis))
            }
            other => unreachable!("timer access returned {other:?}"),
        }
    }

    /// Establish a bidirectional link to a process.
    ///
    /// The link then has normal BEAM semantics: a target that lost the race
    /// with publication produces the corresponding link-exit at this process.
    ///
    /// # Errors
    ///
    /// Returns [`ProcessEffectError::ProcessGone`] if this process no longer
    /// exists when the link is validated. Returns
    /// [`ProcessEffectError::NoProcess`] if `target` is local but has already
    /// been fully reclaimed (not merely mid-exit) at validation time. Returns
    /// [`ProcessEffectError::RemoteUnsupported`] if `target` is not local and
    /// this runtime has no distribution identity. Returns
    /// [`ProcessEffectError::VmStopped`] if the VM stops before the link can
    /// be validated or acknowledged.
    ///
    /// # Cancellation
    ///
    /// Dropping this future before it returns does not create a link. The poll
    /// that returns success queues its commit before completing.
    pub async fn link(&mut self, target: DreamPid) -> Result<(), ProcessEffectError> {
        self.ensure_live()?;
        let (ack, rx) = ProcessEffectAck::channel();
        let target_for_commit = target.clone();
        self.host_op_tx
            .send(HostOp::Link {
                from: self.pid.clone(),
                to: target,
                deferred: true,
                ack: Some(ack),
            })
            .map_err(|_| ProcessEffectError::VmStopped)?;
        match rx.await.map_err(|_| ProcessEffectError::VmStopped)?? {
            ProcessEffectOutcome::LinkPrepared { commit } => {
                if commit {
                    self.host_op_tx
                        .send(HostOp::CommitLink {
                            from: self.pid.clone(),
                            to: target_for_commit,
                        })
                        .map_err(|_| ProcessEffectError::VmStopped)?;
                }
                Ok(())
            }
            other => unreachable!("link returned {other:?}"),
        }
    }

    /// Remove a link to a process.
    ///
    /// Like BEAM's `unlink/1`, this is idempotent: an absent link or a target
    /// that has already exited still succeeds.
    ///
    /// # Errors
    ///
    /// Returns [`ProcessEffectError::ProcessGone`] if this process no longer
    /// exists when the unlink is applied. Returns
    /// [`ProcessEffectError::RemoteUnsupported`] if `target` is not local and
    /// this runtime has no distribution identity. Returns
    /// [`ProcessEffectError::VmStopped`] if the VM stops before the unlink can
    /// be queued or acknowledged.
    ///
    /// # Cancellation
    ///
    /// The first poll queues the unlink. Dropping the future after that point
    /// abandons only its result; the queued unlink still takes effect.
    pub async fn unlink(&mut self, target: DreamPid) -> Result<(), ProcessEffectError> {
        self.ensure_live()?;
        let (ack, rx) = ProcessEffectAck::channel();
        self.host_op_tx
            .send(HostOp::Unlink {
                from: self.pid.clone(),
                to: target,
                ack: Some(ack),
            })
            .map_err(|_| ProcessEffectError::VmStopped)?;
        match rx.await.map_err(|_| ProcessEffectError::VmStopped)?? {
            ProcessEffectOutcome::Done => Ok(()),
            other => unreachable!("unlink returned {other:?}"),
        }
    }

    /// Send an `exit/2`-style signal to `target` with an arbitrary BEAM reason.
    ///
    /// A missing local pid is a successful no-op, matching BEAM. `normal` is
    /// ignored by a different non-trapping process, `kill` is untrappable, and
    /// a process trapping exits receives [`Delivery::Exit`]. A remote pid uses
    /// Erlang distribution when available; a native-only runtime returns
    /// [`ProcessEffectError::RemoteUnsupported`].
    ///
    /// # Errors
    ///
    /// Returns [`ProcessEffectError::ProcessGone`] if this process no longer
    /// exists when the signal is applied. Returns
    /// [`ProcessEffectError::RemoteUnsupported`] if `target` is not local and
    /// this runtime has no distribution identity. Returns
    /// [`ProcessEffectError::VmStopped`] if the VM stops before the signal can
    /// be queued or acknowledged.
    ///
    /// # Panics
    ///
    /// Does not panic in the ordinary sense. When `target` is this process's
    /// own pid and the signal is fatal to it (`kill`, or any reason while not
    /// trapping exits), the acknowledged signal unwinds the calling task via
    /// [`std::panic::resume_unwind`] with a private rootless marker. The drive
    /// loop recognizes that marker as an already-published terminal, rather
    /// than reporting a second `{rust_panic, _}` exit.
    ///
    /// # Cancellation
    ///
    /// The first poll queues the signal. Dropping the future after that point
    /// abandons only this acknowledgement; an accepted exit signal cannot be
    /// recalled.
    ///
    /// The selected runtime moves the owned encoder to the scheduler and
    /// acknowledges destination construction and publication. It may return
    /// [`ProcessEffectError::EncodingUnavailable`] before the signal becomes
    /// visible. Borrowed payloads, `Rc` values, and encoders tied to
    /// thread-local state are not accepted.
    pub async fn exit<T>(&mut self, target: DreamPid, reason: T) -> Result<(), ProcessEffectError>
    where
        T: Encode + Send + 'static,
    {
        {
            let source = SelectedHostSendSource::from_typed(reason);
            self.ensure_live()?;
            let (ack, rx) = ProcessEffectAck::channel();
            if let Err(source) = self.host_op_tx.send_selected_exit_source(
                self.pid.clone(),
                target,
                source,
                Some(ack),
            ) {
                crate::retire_selected_host_send_source(source);
                return Err(ProcessEffectError::VmStopped);
            }
            match rx.await.map_err(|_| ProcessEffectError::VmStopped)?? {
                ProcessEffectOutcome::ExitAccepted { fatal_self: true } => {
                    raise_process_home_self_exit()
                }
                ProcessEffectOutcome::ExitAccepted { fatal_self: false } => Ok(()),
                other => unreachable!("exit returned {other:?}"),
            }
        }
    }

    /// Monitor a process. A dead local target still returns a handle and queues
    /// an immediate `Delivery::Down` with reason `noproc`; an unreachable
    /// remote target produces `noconnection` through the distribution driver.
    ///
    /// # Errors
    ///
    /// Returns [`ProcessEffectError::ProcessGone`] if this process no longer
    /// exists when the monitor is validated. Returns
    /// [`ProcessEffectError::RemoteUnsupported`] if `target` is not local and
    /// this runtime has no distribution identity. Returns
    /// [`ProcessEffectError::VmStopped`] if the VM stops before the monitor
    /// can be validated or acknowledged.
    ///
    /// # Cancellation
    ///
    /// Dropping this future before it returns does not create a monitor. The
    /// poll that returns its handle queues the commit before completing.
    pub async fn monitor(
        &mut self,
        target: DreamPid,
    ) -> Result<ProcessMonitor, ProcessEffectError> {
        let reference = fresh_process_ref(self.host_op_tx.identity_domain());
        self.ensure_live()?;
        let (ack, rx) = ProcessEffectAck::channel();
        let target = HostMonitorTarget::Pid(target);
        self.host_op_tx
            .send(HostOp::Monitor {
                from: self.pid.clone(),
                target: target.clone(),
                ref_: reference.clone(),
                deferred: true,
                ack: Some(ack),
            })
            .map_err(|_| ProcessEffectError::VmStopped)?;
        match rx.await.map_err(|_| ProcessEffectError::VmStopped)?? {
            ProcessEffectOutcome::Done => {
                self.host_op_tx
                    .send(HostOp::CommitMonitor {
                        from: self.pid.clone(),
                        target,
                        ref_: reference.clone(),
                    })
                    .map_err(|_| ProcessEffectError::VmStopped)?;
                Ok(ProcessMonitor::new(reference))
            }
            other => unreachable!("monitor returned {other:?}"),
        }
    }

    /// Remove a monitor, returning whether it was still active.
    ///
    /// # Errors
    ///
    /// Returns [`ProcessEffectError::ProcessGone`] if this process no longer
    /// exists when the demonitor is applied. Returns
    /// [`ProcessEffectError::VmStopped`] if the VM stops before the demonitor
    /// can be queued or acknowledged. A `monitor` this process is not (or no
    /// longer) watching through is not an error: it resolves to `Ok(false)`.
    ///
    /// # Cancellation
    ///
    /// The first poll queues the demonitor. Dropping the future after that
    /// point abandons the active-state result, but does not retract the queued
    /// removal.
    pub async fn demonitor(
        &mut self,
        monitor: &ProcessMonitor,
    ) -> Result<bool, ProcessEffectError> {
        self.ensure_live()?;
        let (ack, rx) = ProcessEffectAck::channel();
        self.host_op_tx
            .send(HostOp::Demonitor {
                from: self.pid.clone(),
                ref_: monitor.as_ref().clone(),
                ack: Some(ack),
            })
            .map_err(|_| ProcessEffectError::VmStopped)?;
        match rx.await.map_err(|_| ProcessEffectError::VmStopped)?? {
            ProcessEffectOutcome::Demonitored(active) => Ok(active),
            other => unreachable!("demonitor returned {other:?}"),
        }
    }

    /// Subscribe to typed node-up and node-down deliveries.
    ///
    /// The returned connected-node snapshot is taken after the subscription is
    /// armed. A concurrent connection may appear in both the snapshot and a
    /// later [`Delivery::NodeUp`], but it is not missed.
    ///
    /// # Errors
    ///
    /// Returns [`ProcessEffectError::ProcessGone`] if this process no longer
    /// exists when the subscription is applied. Returns
    /// [`ProcessEffectError::VmStopped`] if the VM stops before the
    /// subscription can be queued or acknowledged; the kernel-mask bit
    /// [`recv`](Self::recv) uses to classify node deliveries is rolled back in
    /// that case.
    ///
    /// # Cancellation
    ///
    /// The subscription is committed once queued. Dropping this future
    /// abandons only the snapshot; later node events remain typed for this
    /// context.
    pub async fn monitor_nodes(&mut self) -> Result<Vec<NodeName>, ProcessEffectError> {
        self.ensure_live()?;
        let (ack, rx) = ProcessEffectAck::channel();
        let previous_mask = self.kernel_mask;
        self.kernel_mask = self.kernel_mask.with(KernelMask::NODES);
        if self
            .host_op_tx
            .send(HostOp::MonitorNodes {
                subscriber: self.pid.clone(),
                ack,
            })
            .is_err()
        {
            self.kernel_mask = previous_mask;
            return Err(ProcessEffectError::VmStopped);
        }
        match rx.await.map_err(|_| ProcessEffectError::VmStopped)?? {
            ProcessEffectOutcome::NodeSnapshot(nodes) => Ok(nodes),
            other => unreachable!("monitor nodes returned {other:?}"),
        }
    }

    /// Subscribe this process to typed deliveries for `signal`.
    ///
    /// Each occurrence arrives as [`Delivery::Signal`]. The subscription lasts
    /// until the process exits. Multiple calls for the same signal are
    /// idempotent. Native-only runtimes return
    /// [`ProcessEffectError::SignalUnsupported`].
    ///
    /// # Errors
    ///
    /// Without the `beam` feature, always returns
    /// [`ProcessEffectError::SignalUnsupported`]: this runtime has no OS-signal
    /// delivery path. With the `beam` feature, returns
    /// [`ProcessEffectError::ProcessGone`] if this process no longer exists
    /// when the subscription is applied, and
    /// [`ProcessEffectError::VmStopped`] if the VM stops before the
    /// subscription can be queued or acknowledged; the kernel-mask bit
    /// [`recv`](Self::recv) uses to classify signal deliveries is rolled back
    /// in that case.
    ///
    /// # Cancellation
    ///
    /// The first poll queues the subscription. Dropping the future after that
    /// point abandons only its acknowledgement; a queued subscription stays in
    /// effect until the process exits.
    pub async fn trap_signal(&mut self, signal: Sig) -> Result<(), ProcessEffectError> {
        #[cfg(not(feature = "beam"))]
        {
            let _ = signal;
            Err(ProcessEffectError::SignalUnsupported)
        }

        #[cfg(feature = "beam")]
        {
            self.ensure_live()?;
            let (ack, rx) = ProcessEffectAck::channel();
            let previous_mask = self.kernel_mask;
            self.kernel_mask = self.kernel_mask.with(KernelMask::SIGNALS);
            if self
                .host_op_tx
                .send(HostOp::TrapSignal {
                    subscriber: self.pid.clone(),
                    signal,
                    ack,
                })
                .is_err()
            {
                self.kernel_mask = previous_mask;
                return Err(ProcessEffectError::VmStopped);
            }
            match rx.await.map_err(|_| ProcessEffectError::VmStopped)? {
                Ok(ProcessEffectOutcome::Done) => Ok(()),
                Ok(other) => unreachable!("trap signal returned {other:?}"),
                Err(error) => {
                    self.kernel_mask = previous_mask;
                    Err(error)
                }
            }
        }
    }

    /// Await the next message from this process's resident mailbox.
    ///
    /// The first call acknowledges initialization. Returns `None` after
    /// process exit or VM shutdown. Unread mail stays visible to BEAM and
    /// standard process introspection until the scheduler commits the receive.
    /// If typed projection or output storage is refused after commit, the
    /// returned `Delivery::DecodeRejected` owns the complete original message
    /// and the codec cause; the receive is terminal and the next receive can
    /// continue normally.
    ///
    /// # Cancellation
    ///
    /// Dropping before scheduler commit leaves the message unread. Dropping
    /// after commit discards the delivery, including when a `select!` branch
    /// wins concurrently. Receive-trace settlement still completes exactly
    /// once. Use one exclusive context for receive and BEAM apply.
    pub async fn recv<T: Decode>(&mut self) -> Option<Delivery<T>> {
        self.mailbox.wait_owner_idle(&self.host_op_tx).await.ok()?;
        self.ack.fire(InitAck::Ready);
        let source = self
            .mailbox
            .receive(&self.host_op_tx, None, false)
            .await
            .ok()?;
        Some(drive_selected_task_bridge_delivery::<T>(
            source,
            self.kernel_mask,
            self.host_op_tx.reply_scope(),
        ))
    }

    /// Receive with a deadline selected by the resident mailbox owner.
    ///
    /// Mail available at the owner cutoff is considered before timeout. Once
    /// a candidate is claimed, its bounded detachment may finish after the
    /// deadline. Returns `Closed` after process exit or VM shutdown.
    ///
    /// # Cancellation
    ///
    /// Dropping before commit preserves unread mail. Dropping after commit
    /// discards the owned delivery, just as for [`Self::recv`].
    /// # Errors
    ///
    /// Returns [`RecvTimeout::Timeout`] if the owner cutoff reaches the deadline
    /// before taking mail, or [`RecvTimeout::Closed`] if the process closes.
    pub async fn recv_timeout<T: Decode>(
        &mut self,
        timeout: Duration,
    ) -> Result<Delivery<T>, RecvTimeout> {
        self.mailbox.wait_owner_idle(&self.host_op_tx).await?;
        self.ack.fire(InitAck::Ready);
        let source = self
            .mailbox
            .receive(&self.host_op_tx, Some(timeout), false)
            .await?;
        Ok(drive_selected_task_bridge_delivery::<T>(
            source,
            self.kernel_mask,
            self.host_op_tx.reply_scope(),
        ))
    }

    /// Ask the resident owner to inspect currently eligible mail.
    ///
    /// This probe awaits an owner turn; it does not wait for a new arrival.
    /// A selected large message may need several bounded detach turns.
    /// Cancellation has the same commit boundary as [`Self::recv`].
    ///
    /// # Errors
    ///
    /// Returns `Empty` at the owner's empty cutoff, or `Closed` after exit.
    pub async fn probe<T: Decode>(&mut self) -> Result<Delivery<T>, TryRecvError> {
        self.mailbox
            .wait_owner_idle(&self.host_op_tx)
            .await
            .map_err(|error| match error {
                RecvTimeout::Timeout => TryRecvError::Empty,
                RecvTimeout::Closed => TryRecvError::Closed,
            })?;
        self.ack.fire(InitAck::Ready);
        let source = self
            .mailbox
            .receive(&self.host_op_tx, None, true)
            .await
            .map_err(|error| match error {
                RecvTimeout::Timeout => TryRecvError::Empty,
                RecvTimeout::Closed => TryRecvError::Closed,
            })?;
        Ok(drive_selected_task_bridge_delivery::<T>(
            source,
            self.kernel_mask,
            self.host_op_tx.reply_scope(),
        ))
    }
}

impl dreamvm_nif::imports::PrepareProcessImportHost for AsyncCtx {
    fn prepare_process_import<A: dreamvm_nif::imports::ProcessImportArguments>(
        &mut self,
        registration: &dreamvm_nif::imports::BeamImportRegistration,
        arguments: A,
    ) -> Result<dreamvm_nif::EncodeRecipeTransfer, dreamvm_nif::ImportError> {
        prepare_original_process_arguments(
            &self.host_op_tx,
            Some(&self.mailbox),
            &self.pid,
            arguments,
        )
        .map_err(|failure| process_import_failure(failure, registration))
    }
}

impl dreamvm_nif::imports::AsyncProcessImportHost for AsyncCtx {
    async fn invoke_process_import(
        &mut self,
        registration: &'static dreamvm_nif::imports::BeamImportRegistration,
        arguments: dreamvm_nif::EncodeRecipeTransfer,
    ) -> Result<OwnedTerm, dreamvm_nif::ImportError> {
        self.apply_arguments(
            process_import_target(registration),
            process_import_arguments(registration, arguments),
            true,
        )
        .await
        .map_err(|failure| process_import_failure(failure, registration))
    }
}
