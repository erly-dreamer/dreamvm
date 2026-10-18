//! Original linked descriptor operations and their admitted reply receipts.
#![forbid(unsafe_code)]

use super::*;
use dreamvm_bif_inet::{InetDriverConnectOutcome, InetDriverConnectStart};
use std::future::Future;
use std::pin::Pin;
use std::task::Poll;

pub(super) enum ClassicIoWait {
    BankedTcpReceive {
        request: dreamvm_bif_inet::ClassicTcpReceiveRequest,
        deadline: accept::ClassicAcceptDeadline,
    },
    BankedTcpConnect {
        request: dreamvm_bif_inet::ClassicTcpConnectRequest,
        deadline: accept::ClassicAcceptDeadline,
    },
    Connect(Pin<Box<dyn Future<Output = InetDriverConnectOutcome> + Send>>),
    Receive(Pin<Box<dyn Future<Output = ClassicIoOutcome> + Send>>),
}

impl Future for ClassicIoWait {
    type Output = ClassicIoOutcome;

    fn poll(self: Pin<&mut Self>, cx: &mut std::task::Context<'_>) -> Poll<Self::Output> {
        match self.get_mut() {
            Self::BankedTcpReceive { .. } | Self::BankedTcpConnect { .. } => {
                unreachable!("canonical TCP input is polled by its original bank")
            }
            Self::Connect(future) => future.as_mut().poll(cx).map(ClassicIoOutcome::Connect),
            Self::Receive(future) => future.as_mut().poll(cx),
        }
    }
}

pub(super) enum ClassicIoOutcome {
    TcpOpened,
    Connect(InetDriverConnectOutcome),
    TcpReceive(dreamvm_bif_inet::ClassicTcpRecvResult),
    DatagramBound,
    ListenerBound,
    DatagramReceive(dreamvm_bif_inet::ClassicDatagramRecvResult),
}

/// One accepted operation in its original descriptor seat or delivery FIFO.
/// The future has no process terms; only the reply retains caller identity.
#[doc(hidden)]
pub struct PendingClassicAsyncIo {
    port: DreamPort,
    caller: DreamPid,
    reference: Option<u16>,
    directory: Arc<dreamvm_process::PidDirectory>,
    generation: dreamvm_process::DirectoryGeneration,
    lifecycle: Option<dreamvm_resources::trace_lifecycle::TraceLifecyclePermit>,
    future: Option<ClassicIoWait>,
    outcome: Option<ClassicIoOutcome>,
    status: Option<Result<(), erly_symbols::Atom>>,
    delivery: Option<dreamvm_process::PreparedResidentSignalDelivery>,
    completion_credit: Option<PendingPortDeliveryCredit>,
    runtime: tokio::runtime::Handle,
    wake: Arc<ClassicAsyncAcceptWake>,
    registry: dreamvm_bif_inet::ClassicBirthRegistry,
    monitors: Arc<dreamvm_bif_inet::InetMonitorRegistry>,
    deliveries: Arc<dreamvm_resources::socket_delivery::SocketDeliveryRegistry>,
    prepared: Option<dreamvm_bif_inet::PreparedClassicBirth>,
    output_completion: Option<dreamvm_bif_inet::ClassicTcpOutputCompletion>,
}

impl PendingClassicAsyncIo {
    #[allow(
        clippy::too_many_arguments,
        reason = "terminal transfer keeps the original accepted token and its publication receipts explicit"
    )]
    pub(super) fn completed_tcp_receive(
        port: DreamPort,
        caller: DreamPid,
        reference: u16,
        directory: Arc<dreamvm_process::PidDirectory>,
        generation: dreamvm_process::DirectoryGeneration,
        lifecycle: Option<dreamvm_resources::trace_lifecycle::TraceLifecyclePermit>,
        completion_credit: PendingPortDeliveryCredit,
        runtime: tokio::runtime::Handle,
        wake: Arc<ClassicAsyncAcceptWake>,
        registry: dreamvm_bif_inet::ClassicBirthRegistry,
        monitors: Arc<dreamvm_bif_inet::InetMonitorRegistry>,
        deliveries: Arc<dreamvm_resources::socket_delivery::SocketDeliveryRegistry>,
        result: dreamvm_bif_inet::ClassicTcpRecvResult,
    ) -> Self {
        Self {
            port,
            caller,
            reference: Some(reference),
            directory,
            generation,
            lifecycle,
            future: None,
            outcome: Some(ClassicIoOutcome::TcpReceive(result)),
            status: Some(Ok(())),
            delivery: None,
            completion_credit: Some(completion_credit),
            runtime,
            wake,
            registry,
            monitors,
            deliveries,
            prepared: None,
            output_completion: None,
        }
    }

    pub(super) fn banked_tcp_receive(
        &self,
    ) -> Option<(
        &dreamvm_bif_inet::ClassicTcpReceiveRequest,
        &accept::ClassicAcceptDeadline,
    )> {
        match self.future.as_ref()? {
            ClassicIoWait::BankedTcpReceive { request, deadline } => Some((request, deadline)),
            _ => None,
        }
    }

    pub(super) fn banked_tcp_connect(&self) -> Option<&dreamvm_bif_inet::ClassicTcpConnectRequest> {
        match self.future.as_ref()? {
            ClassicIoWait::BankedTcpConnect { request, .. } => Some(request),
            _ => None,
        }
    }

    pub(super) fn banked_tcp_deadline(&self) -> Option<&accept::ClassicAcceptDeadline> {
        match self.future.as_ref()? {
            ClassicIoWait::BankedTcpReceive { deadline, .. }
            | ClassicIoWait::BankedTcpConnect { deadline, .. } => Some(deadline),
            _ => None,
        }
    }

    pub(super) fn banked_tcp_length(&self) -> Option<usize> {
        match self.future.as_ref()? {
            ClassicIoWait::BankedTcpReceive { request, .. } => Some(request.length()),
            ClassicIoWait::BankedTcpConnect { .. } => Some(0),
            _ => None,
        }
    }

    pub(super) fn arm_banked_tcp_connect(&mut self, now: tokio::time::Instant) {
        if let Some(ClassicIoWait::BankedTcpConnect { deadline, .. }) = self.future.as_mut() {
            deadline.arm(now);
        }
    }

    pub(super) fn complete_banked_tcp_connect(
        &mut self,
        result: std::io::Result<()>,
        completion: dreamvm_bif_inet::ClassicTcpOutputCompletion,
    ) {
        assert!(
            self.output_completion.is_none(),
            "one original output return"
        );
        self.output_completion = Some(completion);
        assert!(self.is_banked_tcp(), "same original single TCP token");
        drop(self.future.take());
        self.status = Some(result.as_ref().map(|_| ()).map_err(|error| {
            erly_symbols::Atom::known(
                error
                    .raw_os_error()
                    .and_then(crate::errno::errno_name)
                    .unwrap_or("eio"),
            )
        }));
        self.outcome = Some(ClassicIoOutcome::Connect(match result {
            Ok(()) => InetDriverConnectOutcome::Connected,
            Err(error) => InetDriverConnectOutcome::Failed(error),
        }));
    }

    pub(super) fn complete_banked_tcp_connect_timeout(&mut self) {
        assert!(self.is_banked_tcp(), "same original single TCP token");
        drop(self.future.take());
        self.status = Some(Err(erly_symbols::Atom::known("timeout")));
        self.outcome = Some(ClassicIoOutcome::Connect(
            InetDriverConnectOutcome::TimedOut,
        ));
    }

    pub(super) fn arm_banked_tcp_receive(&mut self, now: tokio::time::Instant) -> bool {
        match self.future.as_mut() {
            Some(ClassicIoWait::BankedTcpReceive { deadline, .. })
                if matches!(deadline, accept::ClassicAcceptDeadline::Unarmed(_)) =>
            {
                deadline.arm(now);
                true
            }
            _ => false,
        }
    }

    pub(super) fn complete_banked_tcp_receive(
        &mut self,
        result: dreamvm_bif_inet::ClassicTcpRecvResult,
    ) {
        assert!(self.is_banked_tcp(), "same original single TCP token");
        drop(self.future.take());
        self.outcome = Some(ClassicIoOutcome::TcpReceive(result));
        self.status = Some(Ok(()));
    }

    pub(super) fn banked_tcp_complete(&self) -> bool {
        self.future.is_none()
            && self.status.is_some()
            && matches!(
                self.outcome,
                Some(ClassicIoOutcome::TcpReceive(_) | ClassicIoOutcome::Connect(_))
            )
    }

    pub(super) fn is_banked_tcp_receive(&self) -> bool {
        matches!(self.future, Some(ClassicIoWait::BankedTcpReceive { .. }))
    }

    pub(super) fn is_banked_tcp(&self) -> bool {
        matches!(
            self.future,
            Some(ClassicIoWait::BankedTcpReceive { .. } | ClassicIoWait::BankedTcpConnect { .. })
        )
    }

    pub(super) fn is_nominated(&self) -> bool {
        !self.is_banked_tcp()
            && (self.future.is_none() || self.wake.nominated.load(Ordering::Acquire))
    }

    /// Poll only the accepted host operation, never a caller continuation.
    pub fn poll_host(&mut self) -> Poll<()> {
        if self.is_banked_tcp() {
            return Poll::Pending;
        }
        let Some(future) = self.future.as_mut() else {
            return Poll::Ready(());
        };
        if !self.wake.nominated.swap(false, Ordering::AcqRel) {
            return Poll::Pending;
        }
        let _runtime = self.runtime.enter();
        let waker = std::task::Waker::from(Arc::clone(&self.wake));
        let mut context = std::task::Context::from_waker(&waker);
        let result = Pin::new(future).poll(&mut context);
        match result {
            Poll::Pending => Poll::Pending,
            Poll::Ready(result) => {
                // Release its descriptor borrow before any canonical transition.
                drop(self.future.take());
                self.outcome = Some(result);
                Poll::Ready(())
            }
        }
    }

    /// Original recipient, Port identity and driver token.
    ///
    /// # Panics
    /// Panics if called for a synchronous setup without an async token.
    #[must_use]
    pub fn destination(&self) -> (&DreamPid, &DreamPort, u16) {
        (
            &self.caller,
            &self.port,
            self.reference.expect("accepted async token"),
        )
    }

    /// Immediate CONNECT has already returned its synchronous driver result.
    #[must_use]
    pub fn needs_reply(&self) -> bool {
        self.reference.is_some()
    }

    /// Activate only a still-live original Port after destination publication.
    pub fn activate_ready(&mut self, live: bool) {
        if let Some(completion) = self.output_completion.as_mut() {
            completion.mark_published(live);
        }
        if let Some(prepared) = self.prepared.take()
            && live
        {
            prepared.activate();
        }
    }

    /// The same original recipient generation must still own the reply.
    #[must_use]
    pub fn caller_is_live(&self) -> bool {
        self.directory.directory_generation(&self.caller) == Some(self.generation)
    }

    /// Exact scalar result retained independently of destination refusal.
    #[must_use]
    pub fn status(&self) -> Option<&Result<(), erly_symbols::Atom>> {
        self.status.as_ref()
    }

    /// Build the retained host result under the original destination builder.
    ///
    /// # Errors
    /// Returns destination preparation refusal or an absent terminal result.
    pub fn build_result<'build>(
        &self,
        builder: &mut dreamvm_term::TermBuilder<'build>,
    ) -> Result<dreamvm_term::BuiltTerm<'build>, dreamvm_term::RegionSetTermBuildRejection> {
        match &self.outcome {
            Some(ClassicIoOutcome::TcpReceive(result)) => return result.build_result(builder),
            Some(ClassicIoOutcome::DatagramReceive(result)) => return result.build_result(builder),
            _ => {}
        }
        match self
            .status
            .as_ref()
            .ok_or(dreamvm_term::RegionSetTermBuildRejection::InvalidBuiltTerm)?
        {
            Ok(()) => builder.atom(erly_symbols::Atom::known("ok")),
            Err(reason) => {
                let error = builder.atom(erly_symbols::Atom::known("error"))?;
                let reason = builder.atom(reason.clone())?;
                builder.tuple(&[error, reason])
            }
        }
    }

    /// Retain the original prepared recipient publication across refusal.
    pub fn delivery_mut(&mut self) -> &mut Option<dreamvm_process::PreparedResidentSignalDelivery> {
        &mut self.delivery
    }

    /// Retire every independent source outside table and resident loans.
    ///
    /// # Errors
    /// Returns the first independently contained source retirement incident.
    pub fn retire(self) -> std::thread::Result<()> {
        let Self {
            port,
            caller,
            reference: _,
            directory,
            generation: _,
            lifecycle,
            future,
            outcome,
            status,
            delivery,
            completion_credit,
            runtime,
            wake,
            registry,
            monitors,
            deliveries,
            prepared,
            output_completion,
        } = self;
        let mut incident = None;
        macro_rules! retire {
            ($value:expr) => {
                PortTable::retain_first_incident(
                    &mut incident,
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop($value))),
                );
            };
        }
        retire!(output_completion);
        retire!(prepared);
        retire!(registry);
        retire!(monitors);
        retire!(deliveries);
        retire!(future);
        retire!(outcome);
        retire!(delivery);
        retire!(completion_credit);
        retire!(lifecycle);
        retire!(status);
        retire!(runtime);
        retire!(wake);
        retire!(directory);
        retire!(caller);
        retire!(port);
        incident.map_or(Ok(()), Err)
    }
}

/// One allocation-complete linked callback, separate from its table loan.
#[doc(hidden)]
#[must_use = "execute or retire the original admitted callback source"]
pub struct PreparedLinkedInetControl {
    key: u64,
    reply: Vec<u8>,
    operation: Option<PendingClassicAsyncIo>,
    action: LinkedInetControlAction,
    activity: Arc<crate::profile_activity::PortActivityToken>,
    resource: Option<dreamvm_term::ResourceRef>,
}

enum LinkedInetControlAction {
    Reply,
    Open([u8; 3]),
    Connect(dreamvm_bif_inet::InetDriverConnectRequest),
    BankedConnect {
        alarm: Option<Pin<Box<tokio::time::Sleep>>>,
    },
    Receive,
    Setopts(
        DreamPort,
        dreamvm_bif_inet::InetDriverSetoptsRequest,
        Vec<dreamvm_resources::socket_delivery::PreparedSocketNotice>,
    ),
    Bind(InetDriverBindRequest),
    DatagramConnect(InetDriverBindRequest),
    Listen(InetDriverListenRequest),
    Fdopen(dreamvm_bif_inet::InetDriverFdopenRequest),
}

impl PreparedLinkedInetControl {
    fn reply(reply: Vec<u8>, activity: Arc<crate::profile_activity::PortActivityToken>) -> Self {
        Self {
            key: 0,
            reply,
            operation: None,
            action: LinkedInetControlAction::Reply,
            activity,
            resource: None,
        }
    }

    /// Enter the original callback outside every table and resident loan.
    pub fn activate(&self) {
        let _ = self.activity.activate();
    }

    /// Execute this admitted source once at its original canonical table.
    /// Re-entry during activity capture cannot authorize a changed descriptor.
    ///
    /// # Errors
    /// Rejects a changed original Port, descriptor state or operation seat.
    ///
    /// # Panics
    /// Panics if the original admitted source or token inventory is inconsistent.
    pub fn execute(
        &mut self,
        table: &mut PortTable,
    ) -> Result<(), crate::ResidentPortControlError> {
        use crate::ResidentPortControlError as Error;
        let action = std::mem::replace(&mut self.action, LinkedInetControlAction::Reply);
        match action {
            LinkedInetControlAction::Reply => Ok(()),
            LinkedInetControlAction::Open(data) => {
                let operation = self.operation.as_mut().ok_or(Error::Badarg)?;
                let (driver, actual, _, pending) =
                    table.inet_drivers.get_mut(&self.key).ok_or(Error::Badarg)?;
                if actual != &operation.port || pending.is_some() {
                    return Err(Error::Badarg);
                }
                let opened = match driver.prepare_open(&data) {
                    Ok(prepared) => {
                        prepared.commit();
                        Ok(())
                    }
                    Err(error) => Err(error),
                };
                match opened {
                    Ok(()) => {
                        self.reply.push(1);
                        operation.outcome = Some(ClassicIoOutcome::TcpOpened);
                        *pending = self.operation.take();
                        table.installed_classic_io += 1;
                        table.data_notify.notify_one();
                    }
                    Err(error) => {
                        self.reply = selected_inet_control_reply(Some(error))?;
                    }
                }
                Ok(())
            }
            LinkedInetControlAction::Connect(request) => {
                let operation = self.operation.as_mut().ok_or(Error::Badarg)?;
                let (driver, actual, _, pending) =
                    table.inet_drivers.get_mut(&self.key).ok_or(Error::Badarg)?;
                if actual != &operation.port || pending.is_some() {
                    return Err(Error::Badarg);
                }
                let reference = operation
                    .reference
                    .expect("original prepared connect token");
                let _runtime = operation.runtime.enter();
                match driver.connect_after_admission(request) {
                    Ok(InetDriverConnectStart::Pending(future)) => {
                        operation.future = Some(ClassicIoWait::Connect(future));
                        driver.commit_async_reference();
                        self.reply.push(1);
                        self.reply.extend_from_slice(&reference.to_be_bytes());
                        drop(_runtime);
                        *pending = self.operation.take();
                        table.installed_classic_io += 1;
                        table.data_notify.notify_one();
                    }
                    Ok(InetDriverConnectStart::Immediate(InetDriverConnectOutcome::Connected)) => {
                        self.reply.push(1);
                        operation.reference = None;
                        operation.outcome = Some(ClassicIoOutcome::Connect(
                            InetDriverConnectOutcome::Connected,
                        ));
                        drop(_runtime);
                        *pending = self.operation.take();
                        table.installed_classic_io += 1;
                        table.data_notify.notify_one();
                    }
                    Ok(InetDriverConnectStart::Immediate(InetDriverConnectOutcome::Failed(
                        error,
                    ))) => {
                        self.reply.extend_from_slice(
                            SelectedInetBindReply::from_result(Err(InetDriverBindError::Host(
                                error,
                            )))
                            .as_bytes(),
                        );
                    }
                    Ok(InetDriverConnectStart::Immediate(InetDriverConnectOutcome::TimedOut)) => {
                        unreachable!("deadline requires an admitted wait")
                    }
                    Err(error) => self.reply.extend_from_slice(
                        SelectedInetBindReply::from_result(Err(error)).as_bytes(),
                    ),
                }
                Ok(())
            }
            LinkedInetControlAction::BankedConnect { mut alarm } => {
                let operation = self.operation.as_mut().ok_or(Error::Badarg)?;
                let Some(ClassicPortSeat::Live {
                    port,
                    resource,
                    accepts: Some(bank),
                }) = table.classic_ports.get_mut(&self.key)
                else {
                    return Err(Error::Badarg);
                };
                let reference = operation
                    .reference
                    .expect("original prepared CONNECT token");
                if port != &operation.port
                    || bank.next_reference != reference
                    || self.resource.as_ref().is_none_or(|original| {
                        original.as_ptr() != resource.as_resource_ref().as_ptr()
                    })
                    || resource.owner().is_none()
                {
                    return Err(Error::Badarg);
                }
                if !bank.io.is_empty() || bank.single_accept_pending() {
                    return Err(Error::SystemLimit);
                }
                let _runtime = operation.runtime.enter();
                let request = operation
                    .banked_tcp_connect()
                    .expect("original CONNECT operands");
                match bank
                    .tcp_input
                    .as_mut()
                    .expect("same TCP lender")
                    .admit_connect(request)
                {
                    Ok(true) => self.reply.push(1),
                    Ok(false) => {
                        drop(_runtime);
                        let now = tokio::time::Instant::now();
                        operation.arm_banked_tcp_connect(now);
                        if let Some(alarm) = alarm.as_mut() {
                            alarm.as_mut().reset(
                                operation
                                    .banked_tcp_deadline()
                                    .and_then(accept::ClassicAcceptDeadline::instant)
                                    .expect("finite original CONNECT timer"),
                            );
                        }
                        // A finite CONNECT replaces the one driver alarm.
                        // Infinity leaves any already-armed multi alarm alone.
                        if alarm.is_some() {
                            bank.tcp_alarm = alarm;
                        }
                        bank.next_reference = bank.next_reference.wrapping_add(1);
                        bank.io
                            .push(self.operation.take().expect("same admitted CONNECT"));
                        bank.tcp_wake
                            .as_ref()
                            .expect("original TCP wake")
                            .nominated
                            .store(true, Ordering::Release);
                        table.installed_classic_io += 1;
                        self.reply.push(1);
                        self.reply.extend_from_slice(&reference.to_be_bytes());
                        table.data_notify.notify_one();
                    }
                    Err(reason) => {
                        self.reply.push(0);
                        self.reply.extend_from_slice(reason.as_str().as_bytes());
                    }
                }
                Ok(())
            }
            LinkedInetControlAction::Receive => {
                let operation = self.operation.as_ref().ok_or(Error::Badarg)?;
                let Some(ClassicPortSeat::Live {
                    port,
                    resource,
                    accepts: Some(accepts),
                }) = table.classic_ports.get_mut(&self.key)
                else {
                    return Err(Error::Badarg);
                };
                let reference = operation
                    .reference
                    .expect("original prepared receive token");
                if port != &operation.port
                    || !accepts.io.is_empty()
                    || accepts.next_reference != reference
                    || self.resource.as_ref().is_none_or(|original| {
                        original.as_ptr() != resource.as_resource_ref().as_ptr()
                    })
                    || resource.owner().is_none()
                {
                    return Err(Error::Badarg);
                }
                accepts.next_reference = accepts.next_reference.wrapping_add(1);
                assert!(
                    accepts.io.capacity() > 0,
                    "original receive storage is admitted"
                );
                let mut operation = self.operation.take().expect("original prepared receive");
                if operation.is_banked_tcp_receive() {
                    accepts
                        .tcp_input
                        .as_mut()
                        .expect("canonical TCP input lender")
                        .admit_receive();
                    let wake = accepts.tcp_wake.as_ref().expect("original TCP bank wake");
                    wake.nominated.store(true, Ordering::Release);
                } else {
                    // UDP retains its original host operation and first attempt.
                    let _ = operation.poll_host();
                }
                accepts.io.push(operation);
                table.installed_classic_io += 1;
                self.reply.push(1);
                self.reply.extend_from_slice(&reference.to_be_bytes());
                table.data_notify.notify_one();
                Ok(())
            }
            LinkedInetControlAction::Setopts(port, request, mut notices) => {
                let (driver, actual, owner, _) =
                    table.inet_drivers.get_mut(&self.key).ok_or(Error::Badarg)?;
                if actual != &port {
                    return Err(Error::Badarg);
                }
                for notice in &mut notices {
                    if !notice.bind_passive_owner(&port, owner) {
                        return Err(Error::Badarg);
                    }
                }
                let mut notices = notices.into_iter();
                let result = match driver.setopts_after_admission(request, || {
                    notices
                        .next()
                        .expect("one original numeric-active notice")
                        .commit();
                }) {
                    dreamvm_bif_inet::InetDriverBindEffectResult::Finished(result) => result,
                    dreamvm_bif_inet::InetDriverBindEffectResult::Stale => {
                        return Err(Error::Badarg);
                    }
                };
                match result {
                    Ok(_) => self.reply.push(1),
                    Err(error) => self.reply.extend_from_slice(
                        SelectedInetBindReply::from_result(Err(error)).as_bytes(),
                    ),
                }
                Ok(())
            }
            action @ (LinkedInetControlAction::Bind(_)
            | LinkedInetControlAction::DatagramConnect(_)) => {
                let (request, connecting) = match action {
                    LinkedInetControlAction::Bind(request) => (request, false),
                    LinkedInetControlAction::DatagramConnect(request) => (request, true),
                    _ => unreachable!("checked datagram setup action"),
                };
                let operation = self.operation.as_ref().ok_or(Error::Badarg)?;
                let (driver, port, _, pending) =
                    table.inet_drivers.get_mut(&self.key).ok_or(Error::Badarg)?;
                if port != &operation.port || pending.is_some() {
                    return Err(Error::Badarg);
                }
                let effect = if connecting {
                    driver.datagram_connect_after_admission(&request)
                } else {
                    driver.bind_after_admission(&request)
                };
                let result = match effect {
                    dreamvm_bif_inet::InetDriverBindEffectResult::Finished(result) => result,
                    dreamvm_bif_inet::InetDriverBindEffectResult::Stale => {
                        return Err(Error::Badarg);
                    }
                };
                let succeeded = result.is_ok();
                if connecting {
                    match result {
                        Ok(_) => self.reply.push(1),
                        Err(error) => self.reply.extend_from_slice(
                            SelectedInetBindReply::from_result(Err(error)).as_bytes(),
                        ),
                    }
                } else {
                    self.reply
                        .extend_from_slice(SelectedInetBindReply::from_result(result).as_bytes());
                }
                if succeeded {
                    let mut operation = self.operation.take().expect("same prepared setup");
                    operation.outcome = Some(ClassicIoOutcome::DatagramBound);
                    table.advance_linked_tcp_connect_operation(self.key, false, operation);
                    table.data_notify.notify_one();
                }
                Ok(())
            }
            LinkedInetControlAction::Fdopen(request) => {
                let operation = self.operation.as_ref().ok_or(Error::Badarg)?;
                let (driver, actual, _, pending) =
                    table.inet_drivers.get_mut(&self.key).ok_or(Error::Badarg)?;
                if actual != &operation.port || pending.is_some() {
                    return Err(Error::Badarg);
                }
                let _runtime = operation.runtime.enter();
                let result = driver.fdopen_after_admission(request);
                drop(_runtime);
                let outcome = match result {
                    Ok(dreamvm_bif_inet::InetDriverFdopenResult::Open) => None,
                    Ok(dreamvm_bif_inet::InetDriverFdopenResult::Connected) => Some(
                        ClassicIoOutcome::Connect(InetDriverConnectOutcome::Connected),
                    ),
                    Ok(dreamvm_bif_inet::InetDriverFdopenResult::Datagram) => {
                        Some(ClassicIoOutcome::DatagramBound)
                    }
                    Err(InetDriverOpenError::BadSequence) => return Err(Error::Badarg),
                    Err(InetDriverOpenError::ResourceLimit) => return Err(Error::SystemLimit),
                    Err(error) => {
                        let error = match error {
                            InetDriverOpenError::Host(error) => InetDriverBindError::Host(error),
                            InetDriverOpenError::UnsupportedFamily => {
                                InetDriverBindError::UnsupportedFamily
                            }
                            _ => InetDriverBindError::Invalid,
                        };
                        self.reply.extend_from_slice(
                            SelectedInetBindReply::from_result(Err(error)).as_bytes(),
                        );
                        return Ok(());
                    }
                };
                self.reply.push(1);
                if let Some(outcome) = outcome {
                    let mut operation = self
                        .operation
                        .take()
                        .expect("same admitted external descriptor");
                    operation.outcome = Some(outcome);
                    table.advance_linked_tcp_connect_operation(self.key, false, operation);
                    table.data_notify.notify_one();
                }
                Ok(())
            }
            LinkedInetControlAction::Listen(request) => {
                let operation = self.operation.as_ref().ok_or(Error::Badarg)?;
                let (driver, port, _, pending) =
                    table.inet_drivers.get_mut(&self.key).ok_or(Error::Badarg)?;
                if port != &operation.port || pending.is_some() {
                    return Err(Error::Badarg);
                }
                let result = match driver.listen_after_admission(&request) {
                    dreamvm_bif_inet::InetDriverListenEffectResult::Finished(result) => result,
                    dreamvm_bif_inet::InetDriverListenEffectResult::Stale => {
                        return Err(Error::Badarg);
                    }
                };
                let succeeded = result.is_ok();
                match result {
                    Ok(()) => self.reply.push(1),
                    Err(error) => self.reply.extend_from_slice(
                        SelectedInetBindReply::from_result(Err(linked_listen_error(error)))
                            .as_bytes(),
                    ),
                }
                if succeeded {
                    let mut operation = self.operation.take().expect("same prepared setup");
                    operation.outcome = Some(ClassicIoOutcome::ListenerBound);
                    table.advance_linked_tcp_connect_operation(self.key, false, operation);
                    table.data_notify.notify_one();
                }
                Ok(())
            }
        }
    }

    /// Withdraw the one completed reply without repeating the callback.
    #[must_use]
    pub fn take_reply(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.reply)
    }

    /// Retire each source after its table loan ends, including an active token.
    ///
    /// # Errors
    /// Returns the first independently contained source retirement incident.
    pub fn retire(self) -> std::thread::Result<()> {
        let Self {
            reply,
            operation,
            action,
            activity,
            resource,
            ..
        } = self;
        let mut incident = operation.and_then(|operation| operation.retire().err());
        for result in [
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(reply))),
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(action))),
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(resource))),
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(activity))),
        ] {
            PortTable::retain_first_incident(&mut incident, result);
        }
        incident.map_or(Ok(()), Err)
    }
}

impl PortTable {
    #[allow(
        clippy::too_many_arguments,
        reason = "retain each original caller and publication capability at the accepted IO boundary"
    )]
    fn prepare_classic_io_operation(
        &mut self,
        port: &DreamPort,
        caller: &DreamPid,
        reference: u16,
        directory: Arc<dreamvm_process::PidDirectory>,
        runtime: tokio::runtime::Handle,
        registry: dreamvm_bif_inet::ClassicBirthRegistry,
        monitors: Arc<dreamvm_bif_inet::InetMonitorRegistry>,
        deliveries: Arc<dreamvm_resources::socket_delivery::SocketDeliveryRegistry>,
    ) -> Result<PendingClassicAsyncIo, crate::ResidentPortControlError> {
        use crate::ResidentPortControlError as Error;
        if !directory.belongs_to_vm(deliveries.identity_domain())
            || !directory.belongs_to_vm(monitors.identity_domain())
        {
            return Err(Error::Badarg);
        }
        let generation = directory
            .directory_generation(caller)
            .ok_or(Error::Badarg)?;
        let lifecycle = directory
            .try_admit_lifecycle()
            .map_err(|error| match error {
                dreamvm_process::PidReserveError::Lifecycle(
                    dreamvm_resources::trace_lifecycle::TraceLifecycleRefusal::Busy,
                ) => Error::SystemLimit,
                _ => Error::Badarg,
            })?;
        self.reserve_pending_port_delivery_capacity(1)
            .map_err(|_| Error::SystemLimit)?;
        self.pending_port_delivery_credits
            .fetch_add(1, Ordering::AcqRel);
        Ok(PendingClassicAsyncIo {
            port: port.clone(),
            caller: caller.clone(),
            reference: Some(reference),
            directory,
            generation,
            lifecycle,
            registry,
            monitors,
            deliveries,
            future: None,
            outcome: None,
            status: None,
            delivery: None,
            prepared: None,
            output_completion: None,
            completion_credit: Some(PendingPortDeliveryCredit {
                reserved: Arc::clone(&self.pending_port_delivery_credits),
                armed: true,
            }),
            runtime,
            wake: Arc::new(ClassicAsyncAcceptWake {
                nominated: std::sync::atomic::AtomicBool::new(true),
                notify: Arc::clone(&self.data_notify),
            }),
        })
    }

    /// Admit the original raw SETOPTS prefix before any callback effect.
    #[doc(hidden)]
    pub fn prepare_linked_setopts(
        &mut self,
        port: &DreamPort,
        data: &[u8],
    ) -> Result<Option<PreparedLinkedInetControl>, crate::ResidentPortControlError> {
        use crate::ResidentPortControlError as Error;
        let key = self.require_local_port(port).map_err(|_| Error::Badarg)?;
        let Some((driver, actual, owner, _)) = self.inet_drivers.get(&key) else {
            return Ok(None);
        };
        if actual != port {
            return Err(Error::Badarg);
        }
        let activity = driver
            .activity_source()
            .ok_or(Error::Badarg)?
            .reserve()
            .map_err(|_| Error::SystemLimit)?;
        let request = driver
            .prepare_setopts_request(data)
            .map_err(|_| Error::SystemLimit)?;
        let mut notices = Vec::new();
        let count = request.passive_notices();
        notices
            .try_reserve_exact(count)
            .map_err(|_| Error::SystemLimit)?;
        if count != 0 {
            let deliveries = dreamvm_resources::socket_delivery::current_registry()
                .filter(|route| route.accepts_owner(owner))
                .ok_or(Error::Badarg)?;
            let kind = if driver.protocol() == dreamvm_bif_inet::InetDriverProtocol::Tcp {
                dreamvm_resources::socket_delivery::SocketKind::Tcp
            } else {
                dreamvm_resources::socket_delivery::SocketKind::Udp
            };
            for _ in 0..count {
                notices.push(
                    deliveries
                        .prepare_passive_notice(owner.clone(), port.clone(), kind)
                        .map_err(|_| Error::SystemLimit)?,
                );
            }
        }
        let mut reply = Vec::new();
        reply
            .try_reserve_exact(32)
            .map_err(|_| Error::SystemLimit)?;
        Ok(Some(PreparedLinkedInetControl {
            key,
            reply,
            operation: None,
            action: LinkedInetControlAction::Setopts(port.clone(), request, notices),
            activity,
            resource: None,
        }))
    }

    fn prepare_banked_tcp_connect_control(
        &mut self,
        port: &DreamPort,
        caller: &DreamPid,
        data: &[u8],
        directory: Arc<dreamvm_process::PidDirectory>,
        runtime: tokio::runtime::Handle,
    ) -> Result<Option<PreparedLinkedInetControl>, crate::ResidentPortControlError> {
        use crate::ResidentPortControlError as Error;
        let key = self.require_local_port(port).map_err(|_| Error::Badarg)?;
        let Some(ClassicPortSeat::Live {
            port: actual,
            resource,
            accepts: Some(bank),
        }) = self.classic_ports.get_mut(&key)
        else {
            return Ok(None);
        };
        if actual != port {
            return Err(Error::Badarg);
        }
        if bank.tcp_input.is_none() {
            return Ok(None);
        }
        let activity = resource
            .activity_source()
            .ok_or(Error::Badarg)?
            .reserve()
            .map_err(|()| Error::SystemLimit)?;
        let original_resource = resource.as_resource_ref();
        let mut reply = Vec::new();
        reply
            .try_reserve_exact(32)
            .map_err(|_| Error::SystemLimit)?;
        let request = match resource.prepare_banked_tcp_connect(data) {
            Ok(request) => request,
            Err(reason) => {
                reply.push(0);
                reply.extend_from_slice(reason.as_str().as_bytes());
                return Ok(Some(PreparedLinkedInetControl::reply(reply, activity)));
            }
        };
        if !bank.io.is_empty() || bank.single_accept_pending() {
            // This is original bank storage refusal, not an invented driver
            // ealready reply. OTP ignores enq_async failure on CONNECT and
            // emits uninitialized token bytes when its single slot is full.
            return Err(Error::SystemLimit);
        }
        bank.io
            .try_reserve_exact(1)
            .map_err(|_| Error::SystemLimit)?;
        let reference = bank.next_reference;
        let deadline = request.timeout().map_or(
            accept::ClassicAcceptDeadline::Infinite,
            accept::ClassicAcceptDeadline::Unarmed,
        );
        let alarm = {
            let _runtime = runtime.enter();
            request
                .timeout()
                .map(|ms| Box::pin(tokio::time::sleep(std::time::Duration::from_millis(ms))))
        };
        let (registry, monitors, deliveries) = resource.io_reply_routes();
        let mut operation = self.prepare_classic_io_operation(
            port, caller, reference, directory, runtime, registry, monitors, deliveries,
        )?;
        operation.future = Some(ClassicIoWait::BankedTcpConnect { request, deadline });
        Ok(Some(PreparedLinkedInetControl {
            key,
            reply,
            operation: Some(operation),
            action: LinkedInetControlAction::BankedConnect { alarm },
            activity,
            resource: Some(original_resource),
        }))
    }

    /// Admit a raw linked TCP CONNECT at the descriptor's original Home.
    /// Reply and completion capacity precede the one host effect.
    #[doc(hidden)]
    pub fn prepare_linked_tcp_connect(
        &mut self,
        port: &DreamPort,
        caller: &DreamPid,
        data: &[u8],
        directory: Arc<dreamvm_process::PidDirectory>,
        runtime: tokio::runtime::Handle,
    ) -> Result<Option<PreparedLinkedInetControl>, crate::ResidentPortControlError> {
        use crate::ResidentPortControlError as Error;
        let key = self.require_local_port(port).map_err(|_| Error::Badarg)?;
        if !directory.belongs_to_vm(&self.identity_domain)
            || caller.local_parts(&self.identity_domain).is_none()
        {
            return Err(Error::Badarg);
        }
        if let Some(prepared) = self.prepare_banked_tcp_connect_control(
            port,
            caller,
            data,
            Arc::clone(&directory),
            runtime.clone(),
        )? {
            return Ok(Some(prepared));
        }
        let Some((driver, actual, _, pending)) = self.inet_drivers.get(&key) else {
            return Ok(None);
        };
        if actual != port {
            return Err(Error::Badarg);
        }
        if driver.protocol() != dreamvm_bif_inet::InetDriverProtocol::Tcp {
            return Ok(None);
        }
        let activity = driver
            .activity_source()
            .ok_or(Error::Badarg)?
            .reserve()
            .map_err(|()| Error::SystemLimit)?;
        if pending.is_some() {
            return selected_inet_control_reply(Some(InetDriverOpenError::Invalid))
                .map(|reply| Some(PreparedLinkedInetControl::reply(reply, activity)));
        }
        let request = match driver.prepare_connect_request(data) {
            Ok(request) => request,
            Err(error) => {
                return selected_inet_bind_reply(Err(error))
                    .map(|reply| Some(PreparedLinkedInetControl::reply(reply, activity)));
            }
        };
        let registry = dreamvm_bif_inet::snapshot_current_tcp_registry().ok_or(Error::Badarg)?;
        let monitors =
            dreamvm_bif_inet::snapshot_current_monitor_registry().ok_or(Error::Badarg)?;
        let context =
            dreamvm_bif_inet::ClassicBirthContext::capture().map_err(|_| Error::Badarg)?;
        if !directory.belongs_to_vm(context.deliveries().identity_domain())
            || !directory.belongs_to_vm(monitors.identity_domain())
        {
            return Err(Error::Badarg);
        }
        let deliveries = Arc::clone(context.deliveries());
        let reference = driver.async_reference();
        let generation = directory
            .directory_generation(caller)
            .ok_or(Error::Badarg)?;
        let lifecycle = directory
            .try_admit_lifecycle()
            .map_err(|error| match error {
                dreamvm_process::PidReserveError::Lifecycle(
                    dreamvm_resources::trace_lifecycle::TraceLifecycleRefusal::Busy,
                ) => Error::SystemLimit,
                _ => Error::Badarg,
            })?;
        let mut reply = Vec::new();
        reply
            .try_reserve_exact(32)
            .map_err(|_| Error::SystemLimit)?;
        self.reserve_pending_port_delivery_capacity(1)
            .map_err(|_| Error::SystemLimit)?;
        self.pending_port_delivery_credits
            .fetch_add(1, Ordering::AcqRel);
        let operation = PendingClassicAsyncIo {
            port: port.clone(),
            caller: caller.clone(),
            reference: Some(reference),
            directory,
            generation,
            lifecycle,
            registry: dreamvm_bif_inet::ClassicBirthRegistry::Tcp(registry),
            monitors,
            deliveries,
            prepared: None,
            output_completion: None,
            future: None,
            outcome: None,
            status: None,
            delivery: None,
            completion_credit: Some(PendingPortDeliveryCredit {
                reserved: Arc::clone(&self.pending_port_delivery_credits),
                armed: true,
            }),
            runtime,
            wake: Arc::new(ClassicAsyncAcceptWake {
                nominated: std::sync::atomic::AtomicBool::new(true),
                notify: Arc::clone(&self.data_notify),
            }),
        };
        Ok(Some(PreparedLinkedInetControl {
            key,
            reply,
            operation: Some(operation),
            action: LinkedInetControlAction::Connect(request),
            activity,
            resource: None,
        }))
    }

    /// Admit TCP_REQ_RECV or PACKET_REQ_RECV at the original descriptor Home.
    #[doc(hidden)]
    pub fn prepare_linked_receive(
        &mut self,
        port: &DreamPort,
        caller: &DreamPid,
        data: &[u8],
        directory: Arc<dreamvm_process::PidDirectory>,
        runtime: tokio::runtime::Handle,
        protocol: dreamvm_bif_inet::InetDriverProtocol,
    ) -> Result<Option<PreparedLinkedInetControl>, crate::ResidentPortControlError> {
        use crate::ResidentPortControlError as Error;
        let key = self.require_local_port(port).map_err(|_| Error::Badarg)?;
        if !directory.belongs_to_vm(&self.identity_domain)
            || caller.local_parts(&self.identity_domain).is_none()
        {
            return Err(Error::Badarg);
        }
        let Some(ClassicPortSeat::Live {
            port: actual,
            accepts: Some(accepts),
            resource,
            ..
        }) = self.classic_ports.get_mut(&key)
        else {
            return Ok(None);
        };
        if actual != port {
            return Err(Error::Badarg);
        }
        let activity = resource
            .activity_source()
            .ok_or(Error::Badarg)?
            .reserve()
            .map_err(|()| Error::SystemLimit)?;
        let original_resource = resource.as_resource_ref();
        if data.len() != 8 && protocol != dreamvm_bif_inet::InetDriverProtocol::Tcp {
            return selected_inet_control_reply(Some(InetDriverOpenError::Invalid))
                .map(|reply| Some(PreparedLinkedInetControl::reply(reply, activity)));
        }
        let banked_request = if protocol == dreamvm_bif_inet::InetDriverProtocol::Tcp {
            match resource.prepare_banked_tcp_receive(data) {
                Ok(request) => Some(request),
                Err(reason) => {
                    let mut reply = Vec::new();
                    reply
                        .try_reserve_exact(1 + reason.as_str().len())
                        .map_err(|_| Error::SystemLimit)?;
                    reply.push(0);
                    reply.extend_from_slice(reason.as_str().as_bytes());
                    return Ok(Some(PreparedLinkedInetControl::reply(reply, activity)));
                }
            }
        } else {
            None
        };
        if !accepts.io.is_empty() || (banked_request.is_some() && accepts.single_accept_pending()) {
            let mut reply = Vec::new();
            reply.try_reserve_exact(9).map_err(|_| Error::SystemLimit)?;
            reply.push(0);
            reply.extend_from_slice(b"ealready");
            return Ok(Some(PreparedLinkedInetControl::reply(reply, activity)));
        }
        accepts
            .io
            .try_reserve_exact(1)
            .map_err(|_| Error::SystemLimit)?;
        let reference = accepts.next_reference;
        let timeout = u32::from_be_bytes(data[..4].try_into().expect("timeout width"));
        let timeout = (timeout != u32::MAX).then_some(u64::from(timeout));
        let (registry, monitors, deliveries) = resource.io_reply_routes();
        let mut reply = Vec::new();
        reply
            .try_reserve_exact(32)
            .map_err(|_| Error::SystemLimit)?;
        let mut operation = self.prepare_classic_io_operation(
            port, caller, reference, directory, runtime, registry, monitors, deliveries,
        )?;
        let Some(ClassicPortSeat::Live { resource, .. }) = self.classic_ports.get_mut(&key) else {
            unreachable!("same admitted descriptor");
        };
        let future: Result<ClassicIoWait, erly_symbols::Atom> = match protocol {
            dreamvm_bif_inet::InetDriverProtocol::Tcp => {
                let request = banked_request.expect("same validated canonical receive");
                let deadline = match request.timeout() {
                    Some(ms) => accept::ClassicAcceptDeadline::Unarmed(ms),
                    None => accept::ClassicAcceptDeadline::Infinite,
                };
                Ok(ClassicIoWait::BankedTcpReceive { request, deadline })
            }
            dreamvm_bif_inet::InetDriverProtocol::Udp => {
                resource.prepare_datagram_receive(timeout).map(|prepared| {
                    ClassicIoWait::Receive(Box::pin(async move {
                        ClassicIoOutcome::DatagramReceive(prepared.start().await)
                    }))
                })
            }
        };
        operation.future = Some(match future {
            Ok(future) => future,
            Err(reason) => {
                reply.push(0);
                reply.extend_from_slice(reason.as_str().as_bytes());
                return Ok(Some(PreparedLinkedInetControl::reply(reply, activity)));
            }
        });
        Ok(Some(PreparedLinkedInetControl {
            key,
            reply,
            operation: Some(operation),
            action: LinkedInetControlAction::Receive,
            activity,
            resource: Some(original_resource),
        }))
    }

    /// Admit raw UDP BIND or CONNECT and retain its same-Port promotion.
    #[doc(hidden)]
    pub fn prepare_linked_udp_setup(
        &mut self,
        port: &DreamPort,
        caller: &DreamPid,
        data: &[u8],
        connecting: bool,
        directory: Arc<dreamvm_process::PidDirectory>,
        runtime: tokio::runtime::Handle,
    ) -> Result<Option<PreparedLinkedInetControl>, crate::ResidentPortControlError> {
        use crate::ResidentPortControlError as Error;
        let key = self.require_local_port(port).map_err(|_| Error::Badarg)?;
        if !directory.belongs_to_vm(&self.identity_domain)
            || caller.local_parts(&self.identity_domain).is_none()
        {
            return Err(Error::Badarg);
        }
        let Some((driver, actual, _, pending)) = self.inet_drivers.get(&key) else {
            return Ok(None);
        };
        if actual != port {
            return Err(Error::Badarg);
        }
        if driver.protocol() != dreamvm_bif_inet::InetDriverProtocol::Udp {
            return Ok(None);
        }
        let activity = driver
            .activity_source()
            .ok_or(Error::Badarg)?
            .reserve()
            .map_err(|()| Error::SystemLimit)?;
        if pending.is_some() {
            return Err(Error::SystemLimit);
        }
        let request = match if connecting {
            driver.prepare_datagram_connect_request(data)
        } else {
            driver.prepare_bind_request(data)
        } {
            Ok(request) => request,
            Err(error) => {
                return selected_inet_bind_reply(Err(error))
                    .map(|reply| Some(PreparedLinkedInetControl::reply(reply, activity)));
            }
        };
        let registry = dreamvm_bif_inet::snapshot_current_udp_registry().ok_or(Error::Badarg)?;
        let monitors =
            dreamvm_bif_inet::snapshot_current_monitor_registry().ok_or(Error::Badarg)?;
        let context =
            dreamvm_bif_inet::ClassicBirthContext::capture().map_err(|_| Error::Badarg)?;
        if !directory.belongs_to_vm(context.deliveries().identity_domain())
            || !directory.belongs_to_vm(monitors.identity_domain())
        {
            return Err(Error::Badarg);
        }
        let deliveries = Arc::clone(context.deliveries());
        let generation = directory
            .directory_generation(caller)
            .ok_or(Error::Badarg)?;
        let lifecycle = directory
            .try_admit_lifecycle()
            .map_err(|error| match error {
                dreamvm_process::PidReserveError::Lifecycle(
                    dreamvm_resources::trace_lifecycle::TraceLifecycleRefusal::Busy,
                ) => Error::SystemLimit,
                _ => Error::Badarg,
            })?;
        let mut reply = Vec::new();
        reply
            .try_reserve_exact(32)
            .map_err(|_| Error::SystemLimit)?;
        self.reserve_pending_port_delivery_capacity(1)
            .map_err(|_| Error::SystemLimit)?;
        self.pending_port_delivery_credits
            .fetch_add(1, Ordering::AcqRel);
        let operation = PendingClassicAsyncIo {
            port: port.clone(),
            caller: caller.clone(),
            reference: None,
            directory,
            generation,
            lifecycle,
            registry: dreamvm_bif_inet::ClassicBirthRegistry::Udp(registry),
            monitors,
            deliveries,
            future: None,
            outcome: None,
            status: None,
            delivery: None,
            prepared: None,
            output_completion: None,
            completion_credit: Some(PendingPortDeliveryCredit {
                reserved: Arc::clone(&self.pending_port_delivery_credits),
                armed: true,
            }),
            runtime,
            wake: Arc::new(ClassicAsyncAcceptWake {
                nominated: std::sync::atomic::AtomicBool::new(true),
                notify: Arc::clone(&self.data_notify),
            }),
        };
        Ok(Some(PreparedLinkedInetControl {
            key,
            reply,
            operation: Some(operation),
            action: if connecting {
                LinkedInetControlAction::DatagramConnect(request)
            } else {
                LinkedInetControlAction::Bind(request)
            },
            activity,
            resource: None,
        }))
    }

    /// Admit original TCP OPEN and retain its same-Port promotion.
    #[doc(hidden)]
    pub fn prepare_linked_tcp_open(
        &mut self,
        port: &DreamPort,
        caller: &DreamPid,
        data: &[u8],
        directory: Arc<dreamvm_process::PidDirectory>,
        runtime: tokio::runtime::Handle,
    ) -> Result<Option<PreparedLinkedInetControl>, crate::ResidentPortControlError> {
        use crate::ResidentPortControlError as Error;
        let key = self.require_local_port(port).map_err(|_| Error::Badarg)?;
        if !directory.belongs_to_vm(&self.identity_domain)
            || caller.local_parts(&self.identity_domain).is_none()
        {
            return Err(Error::Badarg);
        }
        let Some((driver, actual, _, pending)) = self.inet_drivers.get(&key) else {
            return Ok(None);
        };
        if actual != port {
            return Err(Error::Badarg);
        }
        if driver.protocol() != dreamvm_bif_inet::InetDriverProtocol::Tcp {
            return Ok(None);
        }
        let activity = driver
            .activity_source()
            .ok_or(Error::Badarg)?
            .reserve()
            .map_err(|()| Error::SystemLimit)?;
        if pending.is_some() {
            return Err(Error::SystemLimit);
        }
        let data: [u8; 3] = match data.try_into() {
            Ok(data) => data,
            Err(_) => {
                return selected_inet_control_reply(Some(InetDriverOpenError::Invalid))
                    .map(|reply| Some(PreparedLinkedInetControl::reply(reply, activity)));
            }
        };
        let registry = dreamvm_bif_inet::snapshot_current_tcp_registry().ok_or(Error::Badarg)?;
        let monitors =
            dreamvm_bif_inet::snapshot_current_monitor_registry().ok_or(Error::Badarg)?;
        let context =
            dreamvm_bif_inet::ClassicBirthContext::capture().map_err(|_| Error::Badarg)?;
        if !directory.belongs_to_vm(context.deliveries().identity_domain())
            || !directory.belongs_to_vm(monitors.identity_domain())
        {
            return Err(Error::Badarg);
        }
        let deliveries = Arc::clone(context.deliveries());
        let generation = directory
            .directory_generation(caller)
            .ok_or(Error::Badarg)?;
        let lifecycle = directory
            .try_admit_lifecycle()
            .map_err(|error| match error {
                dreamvm_process::PidReserveError::Lifecycle(
                    dreamvm_resources::trace_lifecycle::TraceLifecycleRefusal::Busy,
                ) => Error::SystemLimit,
                _ => Error::Badarg,
            })?;
        let mut reply = Vec::new();
        reply
            .try_reserve_exact(32)
            .map_err(|_| Error::SystemLimit)?;
        self.reserve_pending_port_delivery_capacity(1)
            .map_err(|_| Error::SystemLimit)?;
        self.pending_port_delivery_credits
            .fetch_add(1, Ordering::AcqRel);
        let operation = PendingClassicAsyncIo {
            port: port.clone(),
            caller: caller.clone(),
            reference: None,
            directory,
            generation,
            lifecycle,
            registry: dreamvm_bif_inet::ClassicBirthRegistry::Tcp(registry),
            monitors,
            deliveries,
            future: None,
            outcome: None,
            status: None,
            delivery: None,
            prepared: None,
            output_completion: None,
            completion_credit: Some(PendingPortDeliveryCredit {
                reserved: Arc::clone(&self.pending_port_delivery_credits),
                armed: true,
            }),
            runtime,
            wake: Arc::new(ClassicAsyncAcceptWake {
                nominated: std::sync::atomic::AtomicBool::new(true),
                notify: Arc::clone(&self.data_notify),
            }),
        };
        Ok(Some(PreparedLinkedInetControl {
            key,
            reply,
            operation: Some(operation),
            action: LinkedInetControlAction::Open(data),
            activity,
            resource: None,
        }))
    }

    /// Admit the original raw TCP LISTEN and retain its same-Port promotion.
    #[doc(hidden)]
    pub fn prepare_linked_tcp_listen(
        &mut self,
        port: &DreamPort,
        caller: &DreamPid,
        data: &[u8],
        directory: Arc<dreamvm_process::PidDirectory>,
        runtime: tokio::runtime::Handle,
    ) -> Result<Option<PreparedLinkedInetControl>, crate::ResidentPortControlError> {
        use crate::ResidentPortControlError as Error;
        let key = self.require_local_port(port).map_err(|_| Error::Badarg)?;
        if !directory.belongs_to_vm(&self.identity_domain)
            || caller.local_parts(&self.identity_domain).is_none()
        {
            return Err(Error::Badarg);
        }
        let Some((driver, actual, _, pending)) = self.inet_drivers.get(&key) else {
            return Ok(None);
        };
        if actual != port {
            return Err(Error::Badarg);
        }
        if driver.protocol() != dreamvm_bif_inet::InetDriverProtocol::Tcp {
            return Ok(None);
        }
        let activity = driver
            .activity_source()
            .ok_or(Error::Badarg)?
            .reserve()
            .map_err(|()| Error::SystemLimit)?;
        if pending.is_some() {
            return Err(Error::SystemLimit);
        }
        let request = match driver.prepare_listen_request(data) {
            Ok(request) => request,
            Err(error) => {
                return selected_inet_bind_reply(Err(linked_listen_error(error)))
                    .map(|reply| Some(PreparedLinkedInetControl::reply(reply, activity)));
            }
        };
        let registry = dreamvm_bif_inet::snapshot_current_tcp_registry().ok_or(Error::Badarg)?;
        let monitors =
            dreamvm_bif_inet::snapshot_current_monitor_registry().ok_or(Error::Badarg)?;
        let context =
            dreamvm_bif_inet::ClassicBirthContext::capture().map_err(|_| Error::Badarg)?;
        if !directory.belongs_to_vm(context.deliveries().identity_domain())
            || !directory.belongs_to_vm(monitors.identity_domain())
        {
            return Err(Error::Badarg);
        }
        let deliveries = Arc::clone(context.deliveries());
        let generation = directory
            .directory_generation(caller)
            .ok_or(Error::Badarg)?;
        let lifecycle = directory
            .try_admit_lifecycle()
            .map_err(|error| match error {
                dreamvm_process::PidReserveError::Lifecycle(
                    dreamvm_resources::trace_lifecycle::TraceLifecycleRefusal::Busy,
                ) => Error::SystemLimit,
                _ => Error::Badarg,
            })?;
        let mut reply = Vec::new();
        reply
            .try_reserve_exact(32)
            .map_err(|_| Error::SystemLimit)?;
        self.reserve_pending_port_delivery_capacity(1)
            .map_err(|_| Error::SystemLimit)?;
        self.pending_port_delivery_credits
            .fetch_add(1, Ordering::AcqRel);
        let operation = PendingClassicAsyncIo {
            port: port.clone(),
            caller: caller.clone(),
            reference: None,
            directory,
            generation,
            lifecycle,
            registry: dreamvm_bif_inet::ClassicBirthRegistry::Tcp(registry),
            monitors,
            deliveries,
            future: None,
            outcome: None,
            status: None,
            delivery: None,
            prepared: None,
            output_completion: None,
            completion_credit: Some(PendingPortDeliveryCredit {
                reserved: Arc::clone(&self.pending_port_delivery_credits),
                armed: true,
            }),
            runtime,
            wake: Arc::new(ClassicAsyncAcceptWake {
                nominated: std::sync::atomic::AtomicBool::new(true),
                notify: Arc::clone(&self.data_notify),
            }),
        };
        Ok(Some(PreparedLinkedInetControl {
            key,
            reply,
            operation: Some(operation),
            action: LinkedInetControlAction::Listen(request),
            activity,
            resource: None,
        }))
    }

    /// Admit an external descriptor on its original Port and reply owner.
    #[doc(hidden)]
    pub fn prepare_linked_fdopen(
        &mut self,
        port: &DreamPort,
        caller: &DreamPid,
        data: &[u8],
        directory: Arc<dreamvm_process::PidDirectory>,
        runtime: tokio::runtime::Handle,
    ) -> Result<Option<PreparedLinkedInetControl>, crate::ResidentPortControlError> {
        use crate::ResidentPortControlError as Error;
        let key = self.require_local_port(port).map_err(|_| Error::Badarg)?;
        if !directory.belongs_to_vm(&self.identity_domain)
            || caller.local_parts(&self.identity_domain).is_none()
        {
            return Err(Error::Badarg);
        }
        let Some((driver, actual, _, pending)) = self.inet_drivers.get(&key) else {
            return Ok(None);
        };
        if actual != port {
            return Err(Error::Badarg);
        }
        let activity = driver
            .activity_source()
            .ok_or(Error::Badarg)?
            .reserve()
            .map_err(|()| Error::SystemLimit)?;
        if pending.is_some() {
            return Err(Error::SystemLimit);
        }
        let request = match driver.prepare_fdopen_request(data) {
            Ok(request) => request,
            Err(error) => {
                return selected_inet_control_reply(Some(error))
                    .map(|reply| Some(PreparedLinkedInetControl::reply(reply, activity)));
            }
        };
        let registry = match driver.protocol() {
            dreamvm_bif_inet::InetDriverProtocol::Tcp => {
                dreamvm_bif_inet::ClassicBirthRegistry::Tcp(
                    dreamvm_bif_inet::snapshot_current_tcp_registry().ok_or(Error::Badarg)?,
                )
            }
            dreamvm_bif_inet::InetDriverProtocol::Udp => {
                dreamvm_bif_inet::ClassicBirthRegistry::Udp(
                    dreamvm_bif_inet::snapshot_current_udp_registry().ok_or(Error::Badarg)?,
                )
            }
        };
        let monitors =
            dreamvm_bif_inet::snapshot_current_monitor_registry().ok_or(Error::Badarg)?;
        let context =
            dreamvm_bif_inet::ClassicBirthContext::capture().map_err(|_| Error::Badarg)?;
        if !directory.belongs_to_vm(context.deliveries().identity_domain())
            || !directory.belongs_to_vm(monitors.identity_domain())
        {
            return Err(Error::Badarg);
        }
        let deliveries = Arc::clone(context.deliveries());
        let generation = directory
            .directory_generation(caller)
            .ok_or(Error::Badarg)?;
        let lifecycle = directory
            .try_admit_lifecycle()
            .map_err(|error| match error {
                dreamvm_process::PidReserveError::Lifecycle(
                    dreamvm_resources::trace_lifecycle::TraceLifecycleRefusal::Busy,
                ) => Error::SystemLimit,
                _ => Error::Badarg,
            })?;
        let mut reply = Vec::new();
        reply
            .try_reserve_exact(32)
            .map_err(|_| Error::SystemLimit)?;
        self.reserve_pending_port_delivery_capacity(1)
            .map_err(|_| Error::SystemLimit)?;
        self.pending_port_delivery_credits
            .fetch_add(1, Ordering::AcqRel);
        let operation = PendingClassicAsyncIo {
            port: port.clone(),
            caller: caller.clone(),
            reference: None,
            directory,
            generation,
            lifecycle,
            registry,
            monitors,
            deliveries,
            future: None,
            outcome: None,
            status: None,
            delivery: None,
            prepared: None,
            output_completion: None,
            completion_credit: Some(PendingPortDeliveryCredit {
                reserved: Arc::clone(&self.pending_port_delivery_credits),
                armed: true,
            }),
            runtime,
            wake: Arc::new(ClassicAsyncAcceptWake {
                nominated: std::sync::atomic::AtomicBool::new(true),
                notify: Arc::clone(&self.data_notify),
            }),
        };
        Ok(Some(PreparedLinkedInetControl {
            key,
            reply,
            operation: Some(operation),
            action: LinkedInetControlAction::Fdopen(request),
            activity,
            resource: None,
        }))
    }

    /// Observe a completed setup still waiting in its original descriptor seat.
    #[doc(hidden)]
    pub fn linked_setup_is_pending(&self, port: &DreamPort, operation: u32, reply: &[u8]) -> bool {
        let Ok(key) = self.require_local_port(port) else {
            return false;
        };
        if operation == 0x03f1_a307 && reply == [1] {
            return matches!(self.classic_ports.get(&key), Some(ClassicPortSeat::Live {
                port: actual, accepts: Some(bank), ..
            }) if actual == port && bank.setopts_input_pending());
        }
        if operation == 0x03f1_a31a {
            let [1, high, low] = reply else {
                return false;
            };
            let reference = u16::from_be_bytes([*high, *low]);
            return matches!(self.classic_ports.get(&key), Some(ClassicPortSeat::Live {
                port: actual, accepts: Some(bank), ..
            }) if actual == port
                && bank.operations.iter().any(|pending| pending.reference == reference && pending.ready().is_none())
                && bank.tcp_input.as_ref().is_some_and(|input| input.admission_pending()));
        }
        if operation == 0x03f1_a32a {
            let [1, high, low] = reply else {
                return false;
            };
            let reference = u16::from_be_bytes([*high, *low]);
            return matches!(self.classic_ports.get(&key), Some(ClassicPortSeat::Live { port: actual, resource, accepts: Some(accepts) })
                if actual == port && accepts.io.first().is_some_and(|pending|
                    &pending.port == port && pending.reference == Some(reference) && pending.future.is_some())
                && if accepts.io.first().is_some_and(PendingClassicAsyncIo::is_banked_tcp_receive) {
                    accepts.tcp_input.as_ref().is_some_and(|input| input.admission_pending())
                } else { resource.tcp_receive_admission_pending() });
        }
        matches!(self.inet_drivers.get(&key), Some((_, actual, _, Some(pending)))
            if actual == port && &pending.port == port && pending.reference.is_none()
                && matches!((operation, &pending.outcome),
                    (0x03f1_a301, Some(ClassicIoOutcome::TcpOpened))
                    | (0x03f1_a303 | 0x03f1_a30d, Some(ClassicIoOutcome::Connect(InetDriverConnectOutcome::Connected)))
                    | (0x03f1_a306 | 0x03f1_a303 | 0x03f1_a30d, Some(ClassicIoOutcome::DatagramBound))
                    | (0x03f1_a31b, Some(ClassicIoOutcome::ListenerBound))))
    }

    /// Keep the original Home reply behind its same-Port backing transition.
    /// Full Port identity includes its original VM generation. The retained
    /// Home head prevents another setup from replacing its descriptor first.
    #[doc(hidden)]
    pub fn linked_setup_is_ready(
        &self,
        port: &DreamPort,
        operation: u32,
        reply: &[u8],
    ) -> Result<bool, crate::ResidentPortControlError> {
        use crate::ResidentPortControlError as Error;
        let key = self.require_local_port(port).map_err(|_| Error::Badarg)?;
        if self.linked_setup_is_pending(port, operation, reply) {
            return Ok(false);
        }
        if operation == 0x03f1_a307 && reply == [1] {
            return match self.classic_ports.get(&key) {
                Some(ClassicPortSeat::Live {
                    port: actual,
                    accepts: Some(_),
                    ..
                }) if actual == port => Ok(true),
                _ if !self.port_exists(key) => Ok(true),
                _ => Err(Error::Badarg),
            };
        }
        if matches!(operation, 0x03f1_a31a | 0x03f1_a32a) {
            let [1, high, low] = reply else {
                return Err(Error::Badarg);
            };
            let reference = u16::from_be_bytes([*high, *low]);
            return match self.classic_ports.get(&key) {
                Some(ClassicPortSeat::Live {
                    port: actual,
                    accepts: Some(accepts),
                    ..
                }) if actual == port && accepts.next_reference == reference.wrapping_add(1) => {
                    Ok(true)
                }
                _ if !self.port_exists(key) => Ok(true),
                _ => Err(Error::Badarg),
            };
        }
        match self.classic_ports.get(&key) {
            Some(ClassicPortSeat::Live {
                port: actual,
                resource,
                ..
            }) if actual == port && resource.matches_linked_setup(operation) => Ok(true),
            _ if !self.port_exists(key) => {
                // Close after the committed host callback retires its original
                // descriptor operation; it cannot cause syscall replay.
                Ok(true)
            }
            _ => Err(Error::Badarg),
        }
    }

    /// Advance one nominated cohort in a single pass over the original seats.
    #[doc(hidden)]
    pub fn advance_linked_tcp_connect(&mut self) {
        if self.installed_classic_io == 0 {
            return;
        }
        let ready = PendingClassicAsyncIo::is_nominated;
        let nominated = self.inet_drivers.values().any(|(_, _, _, pending)| pending.as_ref().is_some_and(&ready))
            || self.classic_ports.values().any(|seat| {
                matches!(seat, ClassicPortSeat::Live { accepts: Some(accepts), .. } if accepts.io.first().is_some_and(&ready))
            });
        if !nominated {
            return;
        }
        let mut cohort = Vec::new();
        // Wakes may nominate more seats during extraction. Reserve against
        // the exact installed-seat bound, not a transient readiness census.
        if cohort.try_reserve_exact(self.installed_classic_io).is_err() {
            return;
        }
        // Capacity precedes withdrawal. No persistent cursor or second owner
        // is needed to poll each original nominated seat once.
        for (key, (_, _, _, pending)) in &mut self.inet_drivers {
            if pending.as_ref().is_some_and(&ready) {
                cohort.push((
                    *key,
                    false,
                    pending.take().expect("same nominated operation"),
                ));
            }
        }
        for (key, seat) in &mut self.classic_ports {
            if let ClassicPortSeat::Live {
                accepts: Some(accepts),
                ..
            } = seat
                && accepts.io.first().is_some_and(&ready)
            {
                cohort.push((
                    *key,
                    true,
                    accepts.io.pop().expect("same nominated operation"),
                ));
            }
        }
        self.installed_classic_io -= cohort.len();
        for (key, classic, operation) in cohort {
            self.advance_linked_tcp_connect_operation(key, classic, operation);
        }
    }

    fn advance_linked_tcp_connect_operation(
        &mut self,
        key: u64,
        classic: bool,
        mut operation: PendingClassicAsyncIo,
    ) {
        if operation.poll_host().is_pending() {
            self.restore_linked_async_io(key, classic, operation);
            return;
        }
        if matches!(
            operation.outcome,
            Some(
                ClassicIoOutcome::Connect(InetDriverConnectOutcome::Connected)
                    | ClassicIoOutcome::TcpOpened
                    | ClassicIoOutcome::DatagramBound
                    | ClassicIoOutcome::ListenerBound
            )
        ) {
            #[cfg(any(test, feature = "fault-inject"))]
            if std::mem::take(&mut self.fail_next_linked_backing_preparation) {
                self.restore_linked_async_io(key, false, operation);
                return;
            }
            if self.classic_ports.try_reserve(1).is_err() {
                self.restore_linked_async_io(key, false, operation);
                return;
            }
            let (driver, port, owner, _) =
                self.inet_drivers.get_mut(&key).expect("same original row");
            if let Some(ClassicIoOutcome::Connect(result)) = operation.outcome.as_ref() {
                // The completed original connect owns this transition. Publish
                // its current role before lending that source to the backing;
                // an allocation retry retains the same completed operation.
                driver.finish_connect(result);
            }
            let activity = driver
                .activity_source()
                .expect("linked Port birth source")
                .clone();
            let context = dreamvm_bif_inet::ClassicBirthContext::for_linked_port(
                owner.clone(),
                port.clone(),
                activity,
                Arc::clone(&self.io_accounting),
                Arc::clone(&operation.deliveries),
                operation.runtime.clone(),
            );
            let prepared_result = match operation.prepared.take() {
                Some(prepared) => Ok(prepared),
                None => {
                    let _runtime = operation.runtime.enter();
                    match &operation.registry {
                        dreamvm_bif_inet::ClassicBirthRegistry::Tcp(registry) => {
                            driver.prepare_stream_backing(context, Arc::clone(registry))
                        }
                        dreamvm_bif_inet::ClassicBirthRegistry::Udp(_) => {
                            driver.prepare_bound_datagram_backing(context)
                        }
                    }
                }
            };
            let prepared = match prepared_result {
                Ok(prepared) => prepared,
                Err(_) => {
                    self.restore_linked_async_io(key, false, operation);
                    return;
                }
            };
            let resource = dreamvm_bif_inet::ClassicPortResource::from_resource_ref(
                prepared.resource(),
                operation.registry.clone(),
                port.clone(),
                self.identity_domain.clone(),
                Arc::clone(&self.membership),
                Arc::clone(&operation.monitors),
                Arc::clone(&operation.deliveries),
            )
            .expect("prepared connected backing has original typed resource");
            let port = port.clone();
            let next_reference = driver.async_reference();
            let tcp_input =
                match resource.prepare_current_tcp_input(Some(operation.runtime.clone())) {
                    Ok(input) => input,
                    Err(_) => {
                        // The completed host source has already moved into this
                        // same unpublished Resource. Keep it across preparation
                        // refusal instead of constructing or connecting again.
                        operation.prepared = Some(prepared);
                        self.restore_linked_async_io(key, false, operation);
                        return;
                    }
                };
            let tcp_wake = tcp_input.as_ref().map(|_| {
                Arc::new(ClassicAsyncAcceptWake {
                    nominated: std::sync::atomic::AtomicBool::new(true),
                    notify: Arc::clone(&self.data_notify),
                })
            });
            // Replace only the backing. Canonical Port membership, owner links,
            // monitors and opaque port data remain at their original identity.
            let old = self.inet_drivers.remove(&key).expect("same original row");
            self.classic_ports.insert(
                key,
                ClassicPortSeat::Live {
                    port,
                    resource,
                    accepts: Some(ClassicPortOperations {
                        next_reference,
                        tcp_input,
                        tcp_wake,
                        ..Default::default()
                    }),
                },
            );
            drop(old);
            operation.prepared = Some(prepared);
        } else {
            let result = operation.outcome.as_ref().expect("completed original wait");
            if let ClassicIoOutcome::Connect(result) = result {
                self.inet_drivers
                    .get_mut(&key)
                    .expect("same original live descriptor")
                    .0
                    .finish_connect(result);
            }
        }
        let result = operation.outcome.as_ref().expect("completed original wait");
        operation.status = Some(match result {
            ClassicIoOutcome::Connect(InetDriverConnectOutcome::Connected)
            | ClassicIoOutcome::TcpReceive(_)
            | ClassicIoOutcome::TcpOpened
            | ClassicIoOutcome::DatagramBound
            | ClassicIoOutcome::ListenerBound
            | ClassicIoOutcome::DatagramReceive(_) => Ok(()),
            ClassicIoOutcome::Connect(InetDriverConnectOutcome::TimedOut) => {
                Err(erly_symbols::Atom::known("timeout"))
            }
            ClassicIoOutcome::Connect(InetDriverConnectOutcome::Failed(error)) => {
                Err(erly_symbols::Atom::known(
                    error
                        .raw_os_error()
                        .and_then(crate::errno::errno_name)
                        .unwrap_or("eio"),
                ))
            }
        });
        self.stage_classic_async_io_ready(operation);
    }

    fn restore_linked_async_io(
        &mut self,
        key: u64,
        classic: bool,
        operation: PendingClassicAsyncIo,
    ) {
        if classic {
            let Some(ClassicPortSeat::Live {
                accepts: Some(accepts),
                ..
            }) = self.classic_ports.get_mut(&key)
            else {
                unreachable!("poll cannot withdraw the original Port");
            };
            assert!(
                accepts.io.is_empty(),
                "original operation seat remains exclusive"
            );
            assert!(
                accepts.io.capacity() > 0,
                "original retry capacity remains admitted"
            );
            accepts.io.push(operation);
        } else {
            let seat = &mut self
                .inet_drivers
                .get_mut(&key)
                .expect("original descriptor remains live")
                .3;
            assert!(
                seat.replace(operation).is_none(),
                "original operation seat remains exclusive"
            );
        }
        self.installed_classic_io += 1;
    }

    pub(super) fn close_linked_async_io(
        &mut self,
        operation: Option<PendingClassicAsyncIo>,
    ) -> Option<ClassicIoWait> {
        let mut operation = operation?;
        self.installed_classic_io -= 1;
        let future = operation.future.take();
        operation.outcome = None;
        operation.status = Some(Err(erly_symbols::Atom::known("closed")));
        self.stage_classic_async_io_ready(operation);
        future
    }

    /// Stage one terminal under its original reserved delivery credit.
    ///
    /// # Panics
    /// Panics if input is still pending, no terminal status exists, or the
    /// original operation has already consumed its completion credit.
    #[doc(hidden)]
    pub fn stage_classic_async_io_ready(&mut self, mut operation: PendingClassicAsyncIo) {
        assert!(
            operation.future.is_none() && operation.status.is_some(),
            "only a terminal enters the original delivery FIFO"
        );
        operation
            .completion_credit
            .take()
            .expect("original completion credit")
            .consume(self);
        assert!(
            self.pending_port_deliveries.len() < self.pending_port_deliveries.capacity(),
            "original operation retains its admitted FIFO capacity"
        );
        self.pending_port_deliveries
            .push_back(SelectedPortDeliveryEntry::AsyncIo(operation));
        self.data_notify.notify_one();
    }

    /// Check original live backing immediately before activating its reader.
    #[doc(hidden)]
    pub fn classic_async_io_is_live(&self, operation: &PendingClassicAsyncIo) -> bool {
        let Ok(key) = self.require_local_port(&operation.port) else {
            return false;
        };
        matches!(self.classic_ports.get(&key), Some(ClassicPortSeat::Live {port, ..}) if port == &operation.port)
    }

    /// Observe only the existing ready FIFO's original async IO front.
    #[doc(hidden)]
    pub fn classic_async_io_front(&self) -> Option<&PendingClassicAsyncIo> {
        match self.pending_port_deliveries.front()? {
            SelectedPortDeliveryEntry::AsyncIo(operation) => Some(operation),
            _ => None,
        }
    }

    /// Withdraw that original front for recipient preparation.
    #[doc(hidden)]
    pub fn take_classic_async_io_front(&mut self) -> Option<PendingClassicAsyncIo> {
        self.classic_async_io_front()?;
        match self.pending_port_deliveries.pop_front()? {
            SelectedPortDeliveryEntry::AsyncIo(operation) => Some(operation),
            _ => unreachable!(),
        }
    }

    /// Restore the same prepared source on destination refusal.
    #[doc(hidden)]
    pub fn restore_classic_async_io_front(&mut self, operation: PendingClassicAsyncIo) {
        self.pending_port_deliveries
            .push_front(SelectedPortDeliveryEntry::AsyncIo(operation));
    }
}

// LISTEN and BIND share inet_drv's error encoding; only their success payloads
// differ. Keep the original fixed errno encoder after the admitted syscall.
fn linked_listen_error(error: InetDriverListenError) -> InetDriverBindError {
    match error {
        InetDriverListenError::BadPort => InetDriverBindError::BadPort,
        InetDriverListenError::Invalid => InetDriverBindError::Invalid,
        InetDriverListenError::Host(error) => InetDriverBindError::Host(error),
    }
}
