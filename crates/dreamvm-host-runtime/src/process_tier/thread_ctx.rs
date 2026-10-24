//! The OS-thread and fiber process context.

use super::*;

/// The pid, mailbox, messaging, and lifecycle effects available to a thread
/// process body.
///
/// Receiving blocks this process's admitted OS thread. It does not suspend
/// through a VM `Env`. After this execution context closes, all messaging,
/// timer and lifecycle effects refuse with [`ProcessEffectError::ProcessGone`]
/// before enqueue, even while PID teardown is pending. Apply reports `Closed`.
pub struct ThreadCtx {
    pub(super) pid: DreamPid,
    pub(super) mailbox: Arc<NativeMailbox>,
    pub(super) ack: AckLatch,
    pub(super) host_op_tx: RuntimeHostEffects,
    pub(super) kernel_mask: KernelMask,
    pub(super) resource_owner: ResourceOwner,
}

impl ThreadCtx {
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

    /// Explicitly ack init success for a loop-less body. Idempotent.
    pub fn ready(&mut self) {
        self.mailbox.ready(&self.host_op_tx, &self.ack);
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
        self.mailbox.ensure_live()?;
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
        self.mailbox.ensure_live()?;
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
    pub fn start_timer<T>(
        &mut self,
        dest: impl IntoDest,
        delay: Duration,
        msg: T,
    ) -> Result<DreamRef, ProcessEffectError>
    where
        T: Encode + Send + 'static,
    {
        self.arm_timer(dest, delay, msg, true)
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
    pub fn send_after<T>(
        &mut self,
        dest: impl IntoDest,
        delay: Duration,
        msg: T,
    ) -> Result<DreamRef, ProcessEffectError>
    where
        T: Encode + Send + 'static,
    {
        self.arm_timer(dest, delay, msg, false)
    }

    fn arm_timer<T>(
        &mut self,
        dest: impl IntoDest,
        delay: Duration,
        msg: T,
        wrapped: bool,
    ) -> Result<DreamRef, ProcessEffectError>
    where
        T: Encode + Send + 'static,
    {
        self.mailbox.ensure_live()?;
        let destination = timer_dest_to_selected(
            self.host_op_tx.identity_domain(),
            &self.host_op_tx.live_node(),
            dest,
        )?;
        let reference = fresh_process_ref(self.host_op_tx.identity_domain());
        let (ack, rx) = ProcessEffectAck::channel();
        let source = SelectedHostSendSource::from_typed(msg);
        if let Err(source) = self.host_op_tx.send_selected_native_timer_source(
            self.pid.clone(),
            reference.clone(),
            destination,
            duration_to_relative_ms(delay),
            source,
            wrapped,
            false,
            Some(ack),
        ) {
            crate::retire_selected_host_send_source(source);
            return Err(ProcessEffectError::VmStopped);
        }
        match rx
            .blocking_recv()
            .map_err(|_| ProcessEffectError::VmStopped)??
        {
            ProcessEffectOutcome::Done => Ok(reference),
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
    pub fn cancel_timer(
        &mut self,
        timer: &DreamRef,
    ) -> Result<Option<Duration>, ProcessEffectError> {
        self.access_timer(timer, true)
    }

    /// Read a timer's remaining duration without cancelling it.
    ///
    /// # Errors
    ///
    /// Returns [`ProcessEffectError::VmStopped`] if the VM stops before the
    /// read can be queued or acknowledged. An unknown or already-fired `timer`
    /// is not an error: it resolves to `Ok(None)`.
    pub fn read_timer(&mut self, timer: &DreamRef) -> Result<Option<Duration>, ProcessEffectError> {
        self.access_timer(timer, false)
    }

    fn access_timer(
        &mut self,
        timer: &DreamRef,
        cancel: bool,
    ) -> Result<Option<Duration>, ProcessEffectError> {
        self.mailbox.ensure_live()?;
        let (ack, rx) = ProcessEffectAck::channel();
        self.host_op_tx
            .send_selected_native_timer_access(self.pid.clone(), timer.clone(), cancel, Some(ack))
            .map_err(|_| ProcessEffectError::VmStopped)?;
        match rx
            .blocking_recv()
            .map_err(|_| ProcessEffectError::VmStopped)??
        {
            ProcessEffectOutcome::TimerAccess(remaining) => {
                Ok(remaining.map(Duration::from_millis))
            }
            other => unreachable!("timer access returned {other:?}"),
        }
    }

    /// Establish a bidirectional link to a process.
    ///
    /// # Errors
    ///
    /// Returns [`ProcessEffectError::ProcessGone`] if this process no longer
    /// exists when the link is applied. Returns
    /// [`ProcessEffectError::NoProcess`] if `target` is local but the link
    /// could not be published against it (the target has already exited).
    /// Returns [`ProcessEffectError::RemoteUnsupported`] if `target` is not
    /// local and this runtime has no distribution identity. Returns
    /// [`ProcessEffectError::VmStopped`] if the VM stops before the link can
    /// be applied or acknowledged.
    pub fn link(&mut self, target: DreamPid) -> Result<(), ProcessEffectError> {
        self.mailbox.ensure_live()?;
        let (ack, rx) = ProcessEffectAck::channel();
        self.host_op_tx
            .send(HostOp::Link {
                from: self.pid.clone(),
                to: target,
                deferred: false,
                ack: Some(ack),
            })
            .map_err(|_| ProcessEffectError::VmStopped)?;
        match rx
            .blocking_recv()
            .map_err(|_| ProcessEffectError::VmStopped)??
        {
            ProcessEffectOutcome::Done => Ok(()),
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
    /// be applied or acknowledged.
    pub fn unlink(&mut self, target: DreamPid) -> Result<(), ProcessEffectError> {
        self.mailbox.ensure_live()?;
        let (ack, rx) = ProcessEffectAck::channel();
        self.host_op_tx
            .send(HostOp::Unlink {
                from: self.pid.clone(),
                to: target,
                ack: Some(ack),
            })
            .map_err(|_| ProcessEffectError::VmStopped)?;
        match rx
            .blocking_recv()
            .map_err(|_| ProcessEffectError::VmStopped)??
        {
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
    /// trapping exits), the acknowledged signal unwinds the calling thread via
    /// [`std::panic::resume_unwind`] with a private rootless marker. The thread
    /// finalizer recognizes that marker as an already-published terminal,
    /// rather than reporting a second `{rust_panic, _}` exit.
    ///
    /// The selected runtime moves the owned encoder to the scheduler and
    /// acknowledges destination construction and publication. It may return
    /// [`ProcessEffectError::EncodingUnavailable`] before the signal becomes
    /// visible. Borrowed payloads, `Rc` values, and encoders tied to
    /// thread-local state are not accepted.
    pub fn exit<T>(&mut self, target: DreamPid, reason: T) -> Result<(), ProcessEffectError>
    where
        T: Encode + Send + 'static,
    {
        self.mailbox.ensure_live()?;
        {
            let source = SelectedHostSendSource::from_typed(reason);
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
            match rx
                .blocking_recv()
                .map_err(|_| ProcessEffectError::VmStopped)??
            {
                ProcessEffectOutcome::ExitAccepted { fatal_self: true } => {
                    raise_process_home_self_exit()
                }
                ProcessEffectOutcome::ExitAccepted { fatal_self: false } => Ok(()),
                other => unreachable!("exit returned {other:?}"),
            }
        }
    }

    /// Monitor a process.
    ///
    /// # Errors
    ///
    /// Returns [`ProcessEffectError::ProcessGone`] if this process no longer
    /// exists when the monitor is applied. Returns
    /// [`ProcessEffectError::RemoteUnsupported`] if `target` is not local and
    /// this runtime has no distribution identity. Returns
    /// [`ProcessEffectError::VmStopped`] if the VM stops before the monitor
    /// can be applied or acknowledged.
    pub fn monitor(&mut self, target: DreamPid) -> Result<ProcessMonitor, ProcessEffectError> {
        self.mailbox.ensure_live()?;
        let reference = fresh_process_ref(self.host_op_tx.identity_domain());
        let (ack, rx) = ProcessEffectAck::channel();
        self.host_op_tx
            .send(HostOp::Monitor {
                from: self.pid.clone(),
                target: HostMonitorTarget::Pid(target),
                ref_: reference.clone(),
                deferred: false,
                ack: Some(ack),
            })
            .map_err(|_| ProcessEffectError::VmStopped)?;
        match rx
            .blocking_recv()
            .map_err(|_| ProcessEffectError::VmStopped)??
        {
            ProcessEffectOutcome::Done => Ok(ProcessMonitor::new(reference)),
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
    /// can be applied or acknowledged. A `monitor` this process is not (or no
    /// longer) watching through is not an error: it resolves to `Ok(false)`.
    pub fn demonitor(&mut self, monitor: &ProcessMonitor) -> Result<bool, ProcessEffectError> {
        self.mailbox.ensure_live()?;
        let (ack, rx) = ProcessEffectAck::channel();
        self.host_op_tx
            .send(HostOp::Demonitor {
                from: self.pid.clone(),
                ref_: monitor.as_ref().clone(),
                ack: Some(ack),
            })
            .map_err(|_| ProcessEffectError::VmStopped)?;
        match rx
            .blocking_recv()
            .map_err(|_| ProcessEffectError::VmStopped)??
        {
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
    /// subscription can be applied or acknowledged.
    pub fn monitor_nodes(&mut self) -> Result<Vec<NodeName>, ProcessEffectError> {
        self.mailbox
            .wait_owner_idle_blocking(&self.host_op_tx)
            .map_err(|_| ProcessEffectError::ProcessGone)?;
        self.mailbox.ensure_live()?;
        let (ack, rx) = ProcessEffectAck::channel();
        self.host_op_tx
            .send(HostOp::MonitorNodes {
                subscriber: self.pid.clone(),
                ack,
            })
            .map_err(|_| ProcessEffectError::VmStopped)?;
        match rx
            .blocking_recv()
            .map_err(|_| ProcessEffectError::VmStopped)??
        {
            ProcessEffectOutcome::NodeSnapshot(nodes) => {
                self.kernel_mask = self.kernel_mask.with(KernelMask::NODES);
                Ok(nodes)
            }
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
    /// A closed execution context returns [`ProcessEffectError::ProcessGone`].
    /// For a live context without the `beam` feature, returns
    /// [`ProcessEffectError::SignalUnsupported`]: this runtime has no OS-signal
    /// delivery path. With the `beam` feature, returns
    /// [`ProcessEffectError::ProcessGone`] if this process no longer exists
    /// when the subscription is applied, and
    /// [`ProcessEffectError::VmStopped`] if the VM stops before the
    /// subscription can be applied or acknowledged.
    pub fn trap_signal(&mut self, signal: Sig) -> Result<(), ProcessEffectError> {
        self.mailbox.ensure_live()?;
        #[cfg(not(feature = "beam"))]
        {
            let _ = signal;
            Err(ProcessEffectError::SignalUnsupported)
        }

        #[cfg(feature = "beam")]
        {
            self.mailbox
                .wait_owner_idle_blocking(&self.host_op_tx)
                .map_err(|_| ProcessEffectError::ProcessGone)?;
            let (ack, rx) = ProcessEffectAck::channel();
            self.host_op_tx
                .send(HostOp::TrapSignal {
                    subscriber: self.pid.clone(),
                    signal,
                    ack,
                })
                .map_err(|_| ProcessEffectError::VmStopped)?;
            match rx
                .blocking_recv()
                .map_err(|_| ProcessEffectError::VmStopped)??
            {
                ProcessEffectOutcome::Done => {
                    self.kernel_mask = self.kernel_mask.with(KernelMask::SIGNALS);
                    Ok(())
                }
                other => unreachable!("trap signal returned {other:?}"),
            }
        }
    }

    /// Block this admitted thread until the resident owner takes a message.
    ///
    /// The first receive acknowledges readiness. Unread messages stay in this
    /// process's ordinary mailbox. Returns `None` after process or VM closure.
    /// A typed projection or storage refusal returns
    /// `Delivery::DecodeRejected` with the complete message and codec cause;
    /// the next receive remains usable.
    pub fn recv<T: Decode>(&mut self) -> Option<Delivery<T>> {
        self.mailbox
            .wait_owner_idle_blocking(&self.host_op_tx)
            .ok()?;
        self.ack.fire(InitAck::Ready);
        let source = self
            .mailbox
            .receive_blocking(&self.host_op_tx, None, false)
            .ok()?;
        Some(drive_selected_task_bridge_delivery::<T>(
            source,
            self.kernel_mask,
            self.host_op_tx.reply_scope(),
        ))
    }

    /// Ask the resident owner for its next message or an empty observation.
    ///
    /// This blocks the admitted thread for the owner roundtrip, including
    /// bounded message detachment. It does not wait for a later arrival. The
    /// first probe acknowledges readiness.
    ///
    /// # Errors
    /// Returns [`TryRecvError::Empty`] when no message exists at the owner
    /// cutoff, or [`TryRecvError::Closed`] after process or VM closure.
    pub fn probe<T: Decode>(&mut self) -> Result<Delivery<T>, TryRecvError> {
        self.mailbox
            .wait_owner_idle_blocking(&self.host_op_tx)
            .map_err(|error| match error {
                RecvTimeout::Timeout => TryRecvError::Empty,
                RecvTimeout::Closed => TryRecvError::Closed,
            })?;
        self.ack.fire(InitAck::Ready);
        let source = self
            .mailbox
            .receive_blocking(&self.host_op_tx, None, true)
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

    /// Block this thread until mail or the resident owner's deadline cutoff.
    ///
    /// A local timer prompts the owner; it never chooses timeout ahead of an
    /// already claimed message. The first receive acknowledges readiness.
    ///
    /// # Errors
    /// Returns [`RecvTimeout::Timeout`] when the owner deadline expires without
    /// mail, or [`RecvTimeout::Closed`] after process or VM closure.
    pub fn recv_timeout<T: Decode>(
        &mut self,
        timeout: Duration,
    ) -> Result<Delivery<T>, RecvTimeout> {
        self.mailbox.wait_owner_idle_blocking(&self.host_op_tx)?;
        self.ack.fire(InitAck::Ready);
        let source = self
            .mailbox
            .receive_blocking(&self.host_op_tx, Some(timeout), false)?;
        Ok(drive_selected_task_bridge_delivery::<T>(
            source,
            self.kernel_mask,
            self.host_op_tx.reply_scope(),
        ))
    }

    /// Enter an exported BEAM function as this process.
    ///
    /// This admitted thread parks while the ordinary scheduler runs BEAM under
    /// the same pid, mailbox, dictionary and group leader. Return resumes this
    /// exact thread. Initial targets use ordinary runtime loading and
    /// error-handler rules, including explicit code admission in embedded
    /// runtimes. An uncaught exception terminates this process; use
    /// [`Self::apply_caught`] to inspect exceptions and continue.
    ///
    /// # Errors
    /// Returns unavailable-execution, argument, storage or closed-process
    /// errors. Missing exports follow ordinary BEAM exception rules.
    #[cfg(feature = "beam")]
    pub fn apply(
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
    }

    /// Enter BEAM as this process and resume this thread with a caught exception.
    ///
    /// The exception retains its exact class, reason and BEAM stacktrace. The
    /// initial target uses ordinary code-loading policy. The first apply
    /// acknowledges readiness.
    ///
    /// # Errors
    /// Returns a caught exception or the admission errors from [`Self::apply`].
    #[cfg(feature = "beam")]
    pub fn apply_caught(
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
    /// The original OS thread resumes after the applied call, retaining its
    /// pool permit and finalizer throughout the operation.
    ///
    /// # Errors
    ///
    /// Returns the admission and closed-process errors from [`Self::apply`].
    #[cfg(feature = "beam")]
    pub fn apply_fun(
        &mut self,
        fun: OwnedTerm,
        arguments: Vec<OwnedTerm>,
    ) -> Result<OwnedTerm, dreamvm_node_substrate::ProcessApplyError> {
        self.apply_owned(
            dreamvm_node_substrate::ProcessApplyTarget::Fun(fun),
            arguments,
            false,
        )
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
    pub fn apply_fun_caught(
        &mut self,
        fun: OwnedTerm,
        arguments: Vec<OwnedTerm>,
    ) -> Result<OwnedTerm, dreamvm_node_substrate::ProcessApplyError> {
        self.apply_owned(
            dreamvm_node_substrate::ProcessApplyTarget::Fun(fun),
            arguments,
            true,
        )
    }

    #[cfg(feature = "beam")]
    fn apply_owned(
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
    }

    fn apply_arguments(
        &mut self,
        target: dreamvm_messaging::ProcessApplyTarget,
        arguments: dreamvm_node_substrate::ProcessApplyArguments,
        caught: bool,
    ) -> dreamvm_messaging::ProcessApplyResult {
        let pending = PendingProcessApply::new(target, arguments);
        self.ensure_apply_ready()?;
        let (target, arguments) = pending.into_parts();
        #[cfg(feature = "beam")]
        {
            self.mailbox
                .apply_blocking(&self.host_op_tx, &self.pid, target, arguments, caught)
        }
        #[cfg(not(feature = "beam"))]
        {
            let _ = caught;
            retire_native_home_value(target);
            retire_native_home_value(arguments);
            Err(dreamvm_messaging::ProcessApplyError::Unavailable)
        }
    }

    fn ensure_apply_ready(&self) -> Result<(), dreamvm_messaging::ProcessApplyError> {
        self.mailbox
            .wait_owner_idle_blocking(&self.host_op_tx)
            .map_err(|_| dreamvm_messaging::ProcessApplyError::Closed)?;
        self.mailbox
            .ensure_live()
            .map_err(|_| dreamvm_messaging::ProcessApplyError::Closed)?;
        self.ack.fire(InitAck::Ready);
        if self.ack.wait_startup_ready_blocking() {
            Ok(())
        } else {
            Err(dreamvm_messaging::ProcessApplyError::Closed)
        }
    }

    /// Send a typed service request as this process on its admitted OS thread.
    ///
    /// The runtime sends the ordinary OTP `'$gen_call'` envelope. Global and
    /// `via` names resolve under this pid before the request deadline begins.
    /// Pid and registered-name destinations also work without BEAM execution.
    /// The admitted thread and permit remain owned through cancellation cleanup.
    /// Destination and request encoders may borrow local non-Send values.
    /// Dropping an admitted request cancels its reply wait without terminating
    /// this process or withdrawing accepted server work.
    ///
    /// # Errors
    ///
    /// Returns [`dreamvm_messaging::ProcessCallError`] with the exact server
    /// exit reason, timeout, unrepresentable finite timeout, resolver error,
    /// or source-preserving reply decode failure.
    pub fn call<R, D>(
        &mut self,
        destination: D,
        request: R,
        timeout: impl Into<dreamvm_messaging::Timeout>,
    ) -> Result<R::Reply, dreamvm_messaging::ProcessCallError>
    where
        R: dreamvm_messaging::Request,
        D: IntoDest,
    {
        let sources = BorrowedCallSources {
            destination: Some(destination),
            request: Some(request),
        };
        self.ensure_apply_ready()
            .map_err(|_| dreamvm_messaging::ProcessCallError::Closed)?;
        let (destination, request) = sources.into_parts();
        let pending = prepare_native_process_request(
            Some(Arc::clone(&self.mailbox)),
            &self.host_op_tx,
            &self.pid,
            destination,
            request,
        )?;
        let (destination, reference, source) = pending.into_parts();
        let mut source = Some(source);
        let destination = match destination {
            ProcessRequestDestinationTransfer::Direct(destination) => destination,
            ProcessRequestDestinationTransfer::Resolve { module, name } => {
                let target = dreamvm_messaging::ProcessApplyTarget::Mfa {
                    module,
                    function: Atom::known("whereis_name"),
                };
                let arguments = dreamvm_node_substrate::ProcessApplyArguments::PreparedOne {
                    recipe: Box::new(name),
                };
                let resolved = match self.apply_arguments(target, arguments, true) {
                    Ok(resolved) => resolved,
                    Err(error) => {
                        retire_process_request_source(
                            &self.mailbox,
                            &self.host_op_tx,
                            &self.pid,
                            source.take().expect("the request source remains owned"),
                        )?;
                        return Err(process_request_resolve_error(error));
                    }
                };
                let target = match crate::node::decode_process_request_pid(resolved) {
                    Ok(target) => target,
                    Err(error) => {
                        retire_process_request_source(
                            &self.mailbox,
                            &self.host_op_tx,
                            &self.pid,
                            source.take().expect("the request source remains owned"),
                        )?;
                        return Err(error);
                    }
                };
                if target
                    .local_parts(self.host_op_tx.identity_domain())
                    .is_some()
                {
                    SendDest::LocalPid(target)
                } else {
                    SendDest::RemotePid(target)
                }
            }
        };
        let deadline = match process_request_deadline(timeout.into()) {
            Ok(deadline) => deadline,
            Err(error) => {
                retire_process_request_source(
                    &self.mailbox,
                    &self.host_op_tx,
                    &self.pid,
                    source.take().expect("the request source remains owned"),
                )?;
                return Err(error);
            }
        };
        let reply = self.mailbox.process_request_blocking(
            &self.host_op_tx,
            &self.pid,
            reference,
            destination,
            source.take().expect("one request source is published once"),
            deadline,
        )?;
        crate::node::decode_native_process_request_reply(reply)
    }
}

impl dreamvm_nif::imports::PrepareProcessImportHost for ThreadCtx {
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

impl dreamvm_nif::imports::BlockingProcessImportHost for ThreadCtx {
    fn invoke_process_import(
        &mut self,
        registration: &dreamvm_nif::imports::BeamImportRegistration,
        arguments: dreamvm_nif::EncodeRecipeTransfer,
    ) -> Result<OwnedTerm, dreamvm_nif::ImportError> {
        self.apply_arguments(
            process_import_target(registration),
            process_import_arguments(registration, arguments),
            true,
        )
        .map_err(|failure| process_import_failure(failure, registration))
    }
}
