//! Classic gen_tcp-style async accept: pending accept state, listener accept slots, and classic port admission.

use super::*;

/// The original listener accept source before its canonical result is published.
/// This holder owns no mailbox terms; its pending child seat remains unpublished.
#[doc(hidden)]
#[must_use = "an async accept must publish or roll back its original admission"]
pub struct PendingClassicAsyncAccept {
    pub(super) listener: DreamPort,
    pub(super) reference: u16,
    caller: DreamPid,
    directory: Arc<dreamvm_process::PidDirectory>,
    generation: dreamvm_process::DirectoryGeneration,
    admission: PreparedClassicPortAdmission,
    route: dreamvm_bif_inet::ClassicBirthRegistry,
    lifecycle: Option<dreamvm_resources::trace_lifecycle::TraceLifecyclePermit>,
    delivery: Option<dreamvm_process::PreparedResidentSignalDelivery>,
    runtime: tokio::runtime::Handle,
    pub(super) state: ClassicAsyncAcceptState,
    deadline: ClassicAcceptDeadline,
    queue: ClassicAcceptQueue,
    prepared_input: Option<dreamvm_bif_inet::ClassicTcpInput>,
    pub(super) completion_credit: Option<PendingPortDeliveryCredit>,
    wake: Arc<ClassicAsyncAcceptWake>,
}

pub(super) enum ClassicAsyncAcceptState {
    Pending(dreamvm_bif_inet::ClassicTcpAcceptRequest),
    Ready(Result<dreamvm_bif_inet::PreparedClassicBirth, dreamvm_bif_inet::ClassicBirthFailure>),
    TcpReceive(dreamvm_bif_inet::ClassicTcpRecvResult),
}

// An unarmed deadline stays with its original request. Admission moves that
// deadline into the same callback owner; the request retains its unique receipt.
// A role change does not create another timer.
pub(super) enum ClassicAcceptDeadline {
    Infinite,
    Unarmed(u64),
    Armed(tokio::time::Instant),
    Timer(dreamvm_bif_inet::ClassicTcpTimer),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ClassicAcceptQueue {
    Unadmitted,
    Single,
    Multi,
}

impl ClassicAcceptDeadline {
    pub(super) fn arm(&mut self, now: tokio::time::Instant) {
        if let Self::Unarmed(milliseconds) = self {
            *self = Self::Armed(now + std::time::Duration::from_millis(*milliseconds));
        }
    }

    fn cancel(&mut self) {
        *self = Self::Infinite;
    }

    pub(super) fn bind_single(&mut self, callback: &Arc<dreamvm_bif_inet::ClassicTcpCallback>) {
        if let Self::Armed(deadline) = self {
            let deadline = *deadline;
            *self = Self::Timer(callback.single_timer(deadline));
            callback.reset_alarm(Some(deadline));
        }
    }

    pub(super) fn bind_multi(&mut self, callback: &Arc<dreamvm_bif_inet::ClassicTcpCallback>) {
        if let Self::Armed(deadline) = self {
            *self = Self::Timer(callback.multi_timer(*deadline));
        }
    }

    fn convert_multi(
        &mut self,
        callback: &Arc<dreamvm_bif_inet::ClassicTcpCallback>,
        now: tokio::time::Instant,
    ) {
        if matches!(self, Self::Infinite) {
            return;
        }
        let remaining = callback.alarm_deadline().unwrap_or(now);
        self.cancel();
        *self = Self::Armed(remaining.max(now + std::time::Duration::from_millis(1)));
        self.bind_multi(callback);
    }

    fn matches(&self, key: &dreamvm_bif_inet::ClassicTcpTimerKey) -> bool {
        matches!(self, Self::Timer(timer) if timer.matches(key))
    }

    pub(super) fn instant(&self) -> Option<tokio::time::Instant> {
        match self {
            Self::Armed(instant) => Some(*instant),
            Self::Timer(timer) => Some(timer.deadline()),
            Self::Infinite | Self::Unarmed(_) => None,
        }
    }
}

// The wake carries readiness only. The operation retains the sole socket and
// admission sources, even when several host wakes coalesce.
pub(super) struct ClassicAsyncAcceptWake {
    pub(super) nominated: std::sync::atomic::AtomicBool,
    pub(super) notify: Arc<Notify>,
}

impl std::task::Wake for ClassicAsyncAcceptWake {
    fn wake(self: Arc<Self>) {
        self.wake_by_ref();
    }

    fn wake_by_ref(self: &Arc<Self>) {
        self.nominated.store(true, Ordering::Release);
        self.notify.notify_one();
    }
}

impl PendingClassicAsyncAccept {
    // Qualification and caller generation precede source withdrawal. A later
    // Closing transition cancels this same accepted operation in the Home drive.
    #[allow(
        clippy::too_many_arguments,
        reason = "one admitted accept keeps its identity, generation, plan, and credits together"
    )]
    pub(super) fn bind(
        listener: DreamPort,
        reference: u16,
        directory: Arc<dreamvm_process::PidDirectory>,
        generation: dreamvm_process::DirectoryGeneration,
        admission: PreparedClassicPortAdmission,
        mut plan: dreamvm_bif_inet::ClassicTcpAcceptRequest,
        prepared_input: Option<dreamvm_bif_inet::ClassicTcpInput>,
        notify: Arc<Notify>,
        lifecycle: Option<dreamvm_resources::trace_lifecycle::TraceLifecyclePermit>,
        completion_credit: PendingPortDeliveryCredit,
    ) -> Self {
        let deadline = match plan.take_timeout() {
            Some(milliseconds) => ClassicAcceptDeadline::Unarmed(milliseconds),
            None => ClassicAcceptDeadline::Infinite,
        };
        let caller = admission.owner.clone();
        let route = plan.registry().clone();
        let runtime = plan.context().runtime_handle().clone();
        Self {
            listener,
            reference,
            caller,
            directory,
            generation,
            admission,
            route,
            lifecycle,
            delivery: None,
            runtime,
            state: ClassicAsyncAcceptState::Pending(plan),
            deadline,
            queue: ClassicAcceptQueue::Unadmitted,
            prepared_input,
            completion_credit: Some(completion_credit),
            wake: Arc::new(ClassicAsyncAcceptWake {
                nominated: std::sync::atomic::AtomicBool::new(true),
                notify,
            }),
        }
    }

    /// Observe the original caller generation without local residency guesses.
    /// Closing and Dead do not publish a live generation; Moving retains it.
    /// This read grants no publication authority for a completed child.
    #[doc(hidden)]
    #[must_use]
    pub fn caller_is_live(&self) -> bool {
        self.directory.directory_generation(&self.caller) == Some(self.generation)
    }

    /// Observe whether the exact pending source has an unconsumed host wake.
    #[doc(hidden)]
    #[must_use]
    pub fn is_nominated(&self) -> bool {
        self.is_complete() || self.wake.nominated.load(Ordering::Acquire)
    }

    fn is_complete(&self) -> bool {
        !matches!(self.state, ClassicAsyncAcceptState::Pending(_))
    }

    /// Borrow the original reference and listener for inet_async publication.
    #[doc(hidden)]
    #[must_use]
    pub fn destination(&self) -> (&DreamPid, &DreamPort, u16) {
        (&self.caller, &self.listener, self.reference)
    }

    /// Borrow the dormant host completion without withdrawing its admission.
    #[doc(hidden)]
    #[must_use]
    pub fn ready(
        &self,
    ) -> Option<
        &Result<dreamvm_bif_inet::PreparedClassicBirth, dreamvm_bif_inet::ClassicBirthFailure>,
    > {
        match &self.state {
            ClassicAsyncAcceptState::Pending(_) | ClassicAsyncAcceptState::TcpReceive(_) => None,
            ClassicAsyncAcceptState::Ready(result) => Some(result),
        }
    }

    /// Prepare dormant backing qualification before original arrival admission.
    #[doc(hidden)]
    pub fn prepare_ready(&mut self, table: &PortTable) -> Result<(), PortIdentityError> {
        if let Some(Ok(prepared)) = self.ready() {
            let resource = prepared.resource().clone();
            let backend = prepared.backend_override();
            table.prepare_classic_port_resource(
                &mut self.admission,
                &resource,
                &self.route,
                backend,
                Some(&self.runtime),
            )?;
        }
        Ok(())
    }

    /// Borrow the exact completed inet_async scalar result.
    #[doc(hidden)]
    pub fn result_identity(&self) -> Option<Result<&DreamPort, erly_symbols::Atom>> {
        match self.ready()? {
            Ok(_) => Some(Ok(self.admission.port())),
            Err(dreamvm_bif_inet::ClassicBirthFailure::Error(reason)) => Some(Err(reason.clone())),
            Err(dreamvm_bif_inet::ClassicBirthFailure::Raise(_)) => {
                unreachable!(
                    "an admitted listener accept has only socket success or errno completion"
                )
            }
        }
    }

    /// Keep one exact prepared arrival through capacity and lifecycle refusal.
    #[doc(hidden)]
    pub fn delivery_mut(&mut self) -> &mut Option<dreamvm_process::PreparedResidentSignalDelivery> {
        &mut self.delivery
    }

    /// Commit the original Live Port and locator before its message becomes visible.
    /// Caller generation is rechecked inside the original arrival acceptance guard.
    #[doc(hidden)]
    pub fn commit_ready_with(
        &mut self,
        table: &mut PortTable,
        mut trace: Option<(
            &mut dreamvm_trace::registry::SessionMap,
            &mut dreamvm_trace::registry::PreparedSelectedPortTraceBirth,
        )>,
        accept: impl FnOnce(&mut dyn FnMut() -> bool) -> bool,
    ) -> bool {
        if !self.caller_is_live() {
            return false;
        }
        if matches!(self.ready(), Some(Err(_))) {
            let directory = &self.directory;
            let caller = &self.caller;
            let generation = self.generation;
            let mut commit = || directory.directory_generation(caller) == Some(generation);
            return match self.lifecycle.as_ref() {
                Some(permit) => permit
                    .with_publication(|| accept(&mut commit))
                    .unwrap_or(false),
                None => accept(&mut commit),
            };
        }
        let locator = match table.prepared_classic_port_locator(&self.admission) {
            Ok(locator) => locator,
            Err(_) => return false,
        };
        let port = self.admission.port().clone();
        let domain = self.admission.identity_domain().clone();
        let route = self.route.clone();
        route
            .with_prepared_classic_locator_publication(&port, &domain, |weak| {
                let mut weak = Some(weak);
                let mut locator = Some(locator);
                let directory = &self.directory;
                let caller = &self.caller;
                let generation = self.generation;
                let admission = &mut self.admission;
                let mut commit = || {
                    if directory.directory_generation(caller) != Some(generation) {
                        return false;
                    }
                    let published = match trace.as_mut() {
                        Some((sessions, birth)) => table
                            .commit_prepared_classic_port_admission_with_trace(
                                admission, sessions, birth,
                            ),
                        None => table.commit_prepared_classic_port_admission(admission),
                    };
                    if published.is_err() {
                        return false;
                    }
                    weak.take()
                        .expect("original empty locator credit")
                        .commit(locator.take().expect("original staged locator"));
                    true
                };
                match self.lifecycle.as_ref() {
                    Some(permit) => permit
                        .with_publication(|| accept(&mut commit))
                        .unwrap_or(false),
                    None => accept(&mut commit),
                }
            })
            .unwrap_or(false)
    }

    /// Activate the accepted original reader after every publication guard is released.
    #[doc(hidden)]
    pub fn activate_ready(&mut self) {
        if matches!(&self.state, ClassicAsyncAcceptState::Ready(Ok(_))) {
            let state = std::mem::replace(
                &mut self.state,
                ClassicAsyncAcceptState::Ready(Err(dreamvm_bif_inet::ClassicBirthFailure::Error(
                    erly_symbols::Atom::known("closed"),
                ))),
            );
            if let ClassicAsyncAcceptState::Ready(Ok(prepared)) = state {
                prepared.activate();
            }
        }
    }

    /// Roll back at the original Home before independently retiring sources.
    /// The consumer must retain this same holder when rollback is refused.
    ///
    /// # Errors
    /// Returns the existing exact-table qualification failure unchanged.
    #[doc(hidden)]
    pub fn rollback(&mut self, table: &mut PortTable) -> Result<(), PortIdentityError> {
        if self.admission.is_pending() {
            table.rollback_classic_port_admission(&mut self.admission)?;
            match &self.route {
                dreamvm_bif_inet::ClassicBirthRegistry::Tcp(route) => {
                    let empty = route.remove_classic_locator(
                        self.admission.port(),
                        self.admission.identity_domain(),
                    );
                    assert!(
                        empty.is_none(),
                        "an unpublished accept locator has no Live source"
                    );
                }
                _ => unreachable!("listener accepts retain TCP registry"),
            }
        }
        Ok(())
    }

    /// Transfer a passive current-role result under the original token.
    ///
    /// The input bank must first select this exact token and roll back its
    /// unused child admission. This method admits no receive, input future or
    /// replacement completion credit. The caller retires this original holder
    /// outside all loans before publishing the returned terminal carrier.
    ///
    /// # Panics
    /// Panics if child rollback is incomplete, recipient publication has begun,
    /// or this token's original completion credit has already moved.
    #[doc(hidden)]
    pub fn take_tcp_receive_completion(
        &mut self,
        result: dreamvm_bif_inet::ClassicTcpRecvResult,
    ) -> PendingClassicAsyncIo {
        assert!(
            !self.admission.is_pending(),
            "passive bytes do not publish an accepted child"
        );
        assert!(
            self.delivery.is_none(),
            "original token is not already publishing a child"
        );
        let credit = self
            .completion_credit
            .take()
            .expect("original token transfers once");
        PendingClassicAsyncIo::completed_tcp_receive(
            self.listener.clone(),
            self.caller.clone(),
            self.reference,
            Arc::clone(&self.directory),
            self.generation,
            self.lifecycle.take(),
            credit,
            self.runtime.clone(),
            Arc::clone(&self.wake),
            self.route.clone(),
            Arc::clone(&self.admission.monitors),
            Arc::clone(&self.admission.deliveries),
            result,
        )
    }

    /// Retire the rolled-back host source and admission outside all loans.
    ///
    /// # Errors
    /// Returns the first independently contained source retirement incident.
    ///
    /// # Panics
    /// Panics if the original child seat has not been rolled back or published.
    #[doc(hidden)]
    pub fn retire(self) -> std::thread::Result<()> {
        assert!(
            !self.admission.is_pending(),
            "async accept retains exact rollback custody"
        );
        let Self {
            admission,
            route,
            lifecycle,
            delivery,
            runtime,
            state,
            deadline,
            queue: _,
            prepared_input,
            completion_credit,
            listener,
            caller,
            directory,
            generation: _,
            reference: _,
            wake,
        } = self;
        let mut first = None;
        PortTable::retain_first_incident(
            &mut first,
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(deadline))),
        );
        PortTable::retain_first_incident(
            &mut first,
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(completion_credit))),
        );
        PortTable::retain_first_incident(
            &mut first,
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(delivery))),
        );
        PortTable::retain_first_incident(
            &mut first,
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(runtime))),
        );
        PortTable::retain_first_incident(
            &mut first,
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(lifecycle))),
        );
        PortTable::retain_first_incident(
            &mut first,
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(route))),
        );
        PortTable::retain_first_incident(
            &mut first,
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(state))),
        );
        PortTable::retain_first_incident(
            &mut first,
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(prepared_input))),
        );
        // The admission owns independent observer and backing sources. Use
        // its original contained retirement instead of composite field Drop.
        PortTable::retain_first_incident(&mut first, admission.retire());
        PortTable::retain_first_incident(
            &mut first,
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(listener))),
        );
        PortTable::retain_first_incident(
            &mut first,
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(caller))),
        );
        PortTable::retain_first_incident(
            &mut first,
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(directory))),
        );
        PortTable::retain_first_incident(
            &mut first,
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(wake))),
        );
        first.map_or(Ok(()), Err)
    }
}

#[derive(Clone, Copy)]
pub(super) enum ClassicTcpSetoptsPhase {
    Buffered,
    BufferedThenRead,
    Read,
}

#[derive(Default)]
pub(super) struct ClassicPortOperations {
    // Fallibly admitted storage for the sole passive IO operation, never a
    // second queue. Length is at most one; pop preserves retry capacity.
    pub(super) io: Vec<PendingClassicAsyncIo>,
    pub(super) retired_io: Option<inet_async::ClassicIoWait>,
    pub(super) next_reference: u16,
    pub(super) operations: Vec<PendingClassicAsyncAccept>,
    pub(super) reserved: Arc<AtomicUsize>,
    pub(super) tcp_input: Option<dreamvm_bif_inet::ClassicTcpInput>,
    pub(super) tcp_wake: Option<Arc<ClassicAsyncAcceptWake>>,
    pub(super) tcp_callback: Arc<dreamvm_bif_inet::ClassicTcpCallback>,
    // A completed input stays here until the same bank selects its original
    // active delivery or passive token. It must never be read a second time.
    pub(super) tcp_input_event: Option<dreamvm_bif_inet::ClassicTcpInputEvent>,
    pub(super) tcp_setopts: Option<ClassicTcpSetoptsPhase>,
}

impl ClassicPortOperations {
    pub(super) fn setopts_input_pending(&self) -> bool {
        self.tcp_setopts.is_some()
    }

    pub(super) fn single_accept_pending(&self) -> bool {
        self.operations.iter().any(|operation| {
            operation.queue == ClassicAcceptQueue::Single && !operation.is_complete()
        })
    }

    fn accept_caller_cancelled(&self, operation: &PendingClassicAsyncAccept) -> bool {
        !operation.caller_is_live()
            && (operation.is_complete()
                || self.tcp_input.as_ref().is_some_and(|input| {
                    matches!(
                        input.current_role(),
                        dreamvm_bif_inet::TcpRole::Accepting
                            | dreamvm_bif_inet::TcpRole::MultiAccepting
                    )
                }))
    }

    fn settle_tcp_timers(
        operations: &mut [PendingClassicAsyncAccept],
        io: &mut [PendingClassicAsyncIo],
        callback: &Arc<dreamvm_bif_inet::ClassicTcpCallback>,
    ) {
        for operation in operations.iter_mut() {
            if operation.is_complete() {
                operation.deadline.cancel();
            } else if operation.queue == ClassicAcceptQueue::Multi {
                operation.deadline.bind_multi(callback);
            } else {
                operation.deadline.bind_single(callback);
            }
        }
        for operation in io {
            operation.bind_banked_tcp_timer(callback);
        }
        if let Some(pending) = operations
            .iter()
            .find(|operation| operation.ready().is_none())
        {
            // A fresh/reset Sleep must be polled to register its waker. Ready
            // input also leaves level-triggered work for the next bounded
            // turn. A table notification alone cannot nominate this cohort.
            pending.wake.nominated.store(true, Ordering::Release);
            pending.wake.notify.notify_one();
        }
    }
}

/// The original operation cohort lent outside its Home table loan.
/// Tokens, completion credits and request deadlines move together; the Live
/// Port keeps only the vacant seat until this exact cohort is restored.
#[doc(hidden)]
#[must_use = "restore the original cohort or retire it after Port withdrawal"]
pub struct PreparedClassicOperationWork {
    table: Arc<Notify>,
    port: DreamPort,
    operations: ClassicPortOperations,
}

impl PreparedClassicOperationWork {
    /// Withdraw the first selected ACCEPT only when its caller is terminal.
    /// Rollback and retirement stay with the Home after this borrow ends.
    #[doc(hidden)]
    pub fn take_cancelled_accept(&mut self) -> Option<PendingClassicAsyncAccept> {
        let index = self.operations.operations.iter().position(|operation| {
            operation.is_nominated() || self.operations.accept_caller_cancelled(operation)
        })?;
        if !self
            .operations
            .accept_caller_cancelled(&self.operations.operations[index])
        {
            return None;
        }
        // Cancellation consumes this same nominated bank turn just as a host
        // poll does. Rearming remaining work below nominates it again; an empty
        // bank must not retain the cancelled request's structural wake.
        if let Some(wake) = self.operations.tcp_wake.as_ref() {
            wake.nominated.swap(false, Ordering::AcqRel);
        }
        let mut cancelled = self.operations.operations.remove(index);
        cancelled.deadline.cancel();
        let runtime = cancelled.runtime.clone();
        let _runtime = runtime.enter();
        if let Some(input) = self.operations.tcp_input.as_mut() {
            let remaining_multi = self.operations.operations.iter().any(|operation| {
                operation.queue == ClassicAcceptQueue::Multi && operation.ready().is_none()
            });
            input.finish_accept(remaining_multi);
        }
        ClassicPortOperations::settle_tcp_timers(
            &mut self.operations.operations,
            &mut self.operations.io,
            &self.operations.tcp_callback,
        );
        if self.operations.tcp_setopts.is_some()
            && let Some(wake) = self.operations.tcp_wake.as_ref()
        {
            wake.nominated.store(true, Ordering::Release);
            wake.notify.notify_one();
        }
        Some(cancelled)
    }

    /// Poll one nominated original source outside table and resident loans.
    /// The Home retains its existing containment around this host poll.
    /// Returns true only when that selected record is complete.
    #[doc(hidden)]
    pub fn poll_host(&mut self) -> bool {
        use dreamvm_bif_inet::{ClassicBirthFailure, ClassicTcpInputEvent, TcpRole};
        use std::task::Poll;

        let selected = self
            .operations
            .operations
            .iter()
            .position(|op| op.is_nominated());
        if self
            .operations
            .io
            .first()
            .is_some_and(PendingClassicAsyncIo::banked_tcp_complete)
            || selected.is_some_and(|index| self.operations.operations[index].is_complete())
        {
            return true;
        }
        let wake = Arc::clone(
            self.operations
                .tcp_wake
                .as_ref()
                .expect("original input wake"),
        );
        if !wake.nominated.swap(false, Ordering::AcqRel) {
            return false;
        }
        let runtime = self
            .operations
            .tcp_input
            .as_ref()
            .expect("original input lender")
            .runtime()
            .clone();
        let _runtime = runtime.enter();
        let waker = std::task::Waker::from(wake);
        let mut context = std::task::Context::from_waker(&waker);
        let input = self
            .operations
            .tcp_input
            .as_mut()
            .expect("original input lender");
        if let Poll::Ready(dreamvm_bif_inet::ClassicTcpOutputEvent::Connect {
            result,
            completion,
        }) = input.poll_output(&mut context)
        {
            // tcp_inet_output cancels the actual driver alarm, including an
            // inherited multi alarm. It does not reconstruct pending deadlines.
            self.operations.tcp_callback.set_alarm(None);
            if let Some(operation) = self
                .operations
                .io
                .first_mut()
                .filter(|operation| operation.is_banked_tcp())
            {
                operation.complete_banked_tcp_connect(result, completion);
                return true;
            }
            // A previous current-role input or timeout may already consume the
            // single token. No recipient remains; settle that absent result in
            // this same callback before returning the original writer.
            completion.activate(true);
        }
        let receive_length = self
            .operations
            .io
            .first()
            .and_then(PendingClassicAsyncIo::banked_tcp_length);
        let single_accept = self.operations.operations.iter().position(|operation| {
            operation.queue == ClassicAcceptQueue::Single && !operation.is_complete()
        });
        let passive_length = receive_length.or(single_accept.map(|_| 0));
        let buffered_callback = matches!(
            self.operations.tcp_setopts,
            Some(ClassicTcpSetoptsPhase::Buffered | ClassicTcpSetoptsPhase::BufferedThenRead)
        );
        let mut framing_pending = false;
        if let Some(length) = passive_length
            && !input.active_publication_pending()
            && input.current_role() == TcpRole::Connected
            && input.is_passive()
        {
            let bytes = match self.operations.tcp_input_event.as_ref() {
                Some(ClassicTcpInputEvent::Bytes(bytes)) => Some(*bytes),
                None => None,
                _ => None,
            };
            if bytes.is_some() || self.operations.tcp_input_event.is_none() {
                match input.poll_passive_result(&mut context, bytes, Some(length)) {
                    Poll::Pending => framing_pending = true,
                    Poll::Ready(result) => {
                        if bytes.is_some() {
                            self.operations.tcp_input_event = None;
                        }
                        if let Some(result) = result {
                            if receive_length.is_some() {
                                self.operations
                                    .io
                                    .first_mut()
                                    .expect("original receive")
                                    .complete_banked_tcp_receive(result);
                            } else {
                                self.operations.operations
                                    [single_accept.expect("original single accept")]
                                .state = ClassicAsyncAcceptState::TcpReceive(result);
                            }
                            input.finish_receive();
                            ClassicPortOperations::settle_tcp_timers(
                                &mut self.operations.operations,
                                &mut self.operations.io,
                                &self.operations.tcp_callback,
                            );
                            return true;
                        }
                    }
                }
            }
        }
        let idle_passive = passive_length.is_none()
            && !buffered_callback
            && !input.active_publication_pending()
            && input.current_role() == TcpRole::Connected
            && input.is_passive();
        if !framing_pending && self.operations.tcp_input_event.is_none() {
            let polled = if buffered_callback {
                input.poll_buffered_input(&mut context)
            } else if idle_passive {
                input.poll_idle_input(&mut context)
            } else {
                input.poll_input(&mut context, passive_length)
            };
            if let Poll::Ready(event) = polled {
                self.operations.tcp_input_event = Some(event);
            }
        }
        let event = match self.operations.tcp_input_event.take() {
            Some(ClassicTcpInputEvent::Bytes(bytes))
                if input.active_publication_pending()
                    || (input.current_role() == TcpRole::Connected && !input.is_passive()) =>
            {
                match input.poll_retained_bytes(&mut context, bytes) {
                    Poll::Ready(event) => Some(event),
                    Poll::Pending => {
                        self.operations.tcp_input_event = Some(ClassicTcpInputEvent::Bytes(bytes));
                        None
                    }
                }
            }
            event => event,
        };
        if matches!(
            event,
            Some(ClassicTcpInputEvent::Active { .. } | ClassicTcpInputEvent::Error(_))
        ) {
            self.operations.tcp_setopts = match (self.operations.tcp_setopts, &event) {
                (
                    Some(ClassicTcpSetoptsPhase::BufferedThenRead),
                    Some(ClassicTcpInputEvent::Active { alive: true }),
                ) if !input.is_passive() && input.current_role() == TcpRole::Connected => {
                    Some(ClassicTcpSetoptsPhase::Read)
                }
                _ => None,
            };
        }
        match event {
            Some(ClassicTcpInputEvent::Accepted(socket)) => {
                let index = selected.expect("accepted input retains its original token");
                let operation = &mut self.operations.operations[index];
                let original = std::mem::replace(
                    &mut operation.state,
                    ClassicAsyncAcceptState::Ready(Err(ClassicBirthFailure::Error(
                        erly_symbols::Atom::known("closed"),
                    ))),
                );
                let ClassicAsyncAcceptState::Pending(request) = original else {
                    unreachable!("only the selected pending request consumes input");
                };
                operation.state = ClassicAsyncAcceptState::Ready(request.complete(
                    socket,
                    operation.admission.port.clone(),
                    operation.admission.activity_source.clone(),
                ));
                let remaining_multi = self.operations.operations.iter().any(|operation| {
                    operation.queue == ClassicAcceptQueue::Multi && operation.ready().is_none()
                });
                input.finish_accept(remaining_multi);
                ClassicPortOperations::settle_tcp_timers(
                    &mut self.operations.operations,
                    &mut self.operations.io,
                    &self.operations.tcp_callback,
                );
                return true;
            }
            Some(ClassicTcpInputEvent::Error(error)) => {
                if receive_length.is_some() {
                    let result = input.passive_error(error);
                    self.operations
                        .io
                        .first_mut()
                        .expect("original receive")
                        .complete_banked_tcp_receive(result);
                    input.finish_receive();
                    ClassicPortOperations::settle_tcp_timers(
                        &mut self.operations.operations,
                        &mut self.operations.io,
                        &self.operations.tcp_callback,
                    );
                    return true;
                }
                let Some(index) = selected else {
                    return false;
                };
                self.operations.operations[index].state = ClassicAsyncAcceptState::Ready(Err(
                    ClassicBirthFailure::Error(dreamvm_bif_inet::classic_error_atom(&error)),
                ));
                let remaining_multi = self.operations.operations.iter().any(|operation| {
                    operation.queue == ClassicAcceptQueue::Multi && operation.ready().is_none()
                });
                input.finish_accept(remaining_multi);
                ClassicPortOperations::settle_tcp_timers(
                    &mut self.operations.operations,
                    &mut self.operations.io,
                    &self.operations.tcp_callback,
                );
                return true;
            }
            // Active delivery does not consume a token. Its ready input
            // must not postpone the same descriptor's already-due alarm.
            Some(ClassicTcpInputEvent::Active { alive: true }) => {
                let wake = self
                    .operations
                    .tcp_wake
                    .as_ref()
                    .expect("original input wake");
                wake.nominated.store(true, Ordering::Release);
                wake.notify.notify_one();
            }
            Some(ClassicTcpInputEvent::Active { alive: false }) => {}
            Some(ClassicTcpInputEvent::Bytes(bytes)) => {
                // A complete frame wins over a due timeout in this same input
                // attempt. Pending buffer admission retains these exact bytes.
                let length = passive_length
                    .filter(|_| input.current_role() == TcpRole::Connected && input.is_passive());
                match input.poll_passive_result(&mut context, Some(bytes), length) {
                    Poll::Ready(Some(result)) => {
                        if receive_length.is_some() {
                            self.operations
                                .io
                                .first_mut()
                                .expect("original receive")
                                .complete_banked_tcp_receive(result);
                        } else {
                            self.operations.operations
                                [single_accept.expect("original single accept")]
                            .state = ClassicAsyncAcceptState::TcpReceive(result);
                        }
                        input.finish_receive();
                        ClassicPortOperations::settle_tcp_timers(
                            &mut self.operations.operations,
                            &mut self.operations.io,
                            &self.operations.tcp_callback,
                        );
                        return true;
                    }
                    Poll::Ready(None) => {}
                    Poll::Pending => {
                        self.operations.tcp_input_event = Some(ClassicTcpInputEvent::Bytes(bytes))
                    }
                }
                if passive_length.is_some() {
                    let wake = self
                        .operations
                        .tcp_wake
                        .as_ref()
                        .expect("original input wake");
                    wake.nominated.store(true, Ordering::Release);
                    wake.notify.notify_one();
                }
            }
            None => {}
        }
        if matches!(
            self.operations.tcp_setopts,
            Some(ClassicTcpSetoptsPhase::Read)
        ) && !input.active_publication_pending()
            && (!input.admission_pending()
                || input.is_passive()
                || input.current_role() != TcpRole::Connected)
        {
            self.operations.tcp_setopts = None;
        }
        if !input.admission_pending()
            && let Some(index) = selected
        {
            let now = tokio::time::Instant::now();
            let operation = &mut self.operations.operations[index];
            if matches!(operation.deadline, ClassicAcceptDeadline::Unarmed(_)) {
                operation.deadline.arm(now);
                ClassicPortOperations::settle_tcp_timers(
                    &mut self.operations.operations,
                    &mut self.operations.io,
                    &self.operations.tcp_callback,
                );
            }
        }
        if !input.admission_pending()
            && self.operations.io.first_mut().is_some_and(|operation| {
                operation.arm_banked_tcp_receive(tokio::time::Instant::now())
            })
        {
            ClassicPortOperations::settle_tcp_timers(
                &mut self.operations.operations,
                &mut self.operations.io,
                &self.operations.tcp_callback,
            );
        }
        let role = input.current_role();
        let multi = matches!(role, TcpRole::MultiAccepting | TcpRole::Connected);
        let timeout_buffer = if multi {
            if self
                .operations
                .tcp_callback
                .poll_alarm(&mut context)
                .is_pending()
            {
                return false;
            }
            match input.poll_send_timeout_buffer(&mut context) {
                Poll::Ready(buffered) => buffered,
                Poll::Pending => return false,
            }
        } else {
            None
        };
        let multi_timeout = if multi {
            match input.poll_multi_timeout(&mut context, timeout_buffer.as_ref()) {
                Poll::Ready(timeout) => timeout,
                Poll::Pending => return false,
            }
        } else {
            if self
                .operations
                .tcp_callback
                .poll_alarm(&mut context)
                .is_pending()
            {
                return false;
            }
            None
        };
        if role == TcpRole::Connecting {
            match input.poll_prebound_connect_timeout(&mut context) {
                Poll::Pending | Poll::Ready(false) => return false,
                Poll::Ready(true) => {}
            }
            self.operations.tcp_callback.set_alarm(None);
            self.operations.tcp_input_event = None;
            if let Some(operation) = self
                .operations
                .io
                .first_mut()
                .filter(|operation| operation.is_banked_tcp())
            {
                operation.complete_banked_tcp_connect_timeout();
                return true;
            }
            return false;
        }
        if !multi {
            self.operations.tcp_callback.set_alarm(None);
        }
        let key = if multi {
            match multi_timeout {
                Some(dreamvm_bif_inet::ClassicTcpTimeout::Send(timeout)) => {
                    let completion = input.prepare_send_timeout(timeout, timeout_buffer);
                    if completion.cleared_input() {
                        self.operations.tcp_input_event = None;
                    }
                    let mut incident = None;
                    PortTable::retain_first_incident(
                        &mut incident,
                        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                            completion.finish()
                        })),
                    );
                    PortTable::retain_first_incident(
                        &mut incident,
                        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                            self.operations.tcp_callback.finish_multi()
                        })),
                    );
                    if let Some(incident) = incident {
                        std::panic::resume_unwind(incident);
                    }
                    return true;
                }
                Some(dreamvm_bif_inet::ClassicTcpTimeout::Request(key)) => {
                    drop(timeout_buffer);
                    Some(key)
                }
                None => return false,
            }
        } else {
            None
        };
        let expired_request = self.operations.operations.iter().position(|operation| {
            operation.ready().is_none()
                && match &key {
                    Some(key) => operation.deadline.matches(key),
                    None => {
                        role == TcpRole::Accepting && operation.queue == ClassicAcceptQueue::Single
                    }
                }
        });
        if role == TcpRole::Connected
            && key.as_ref().is_some_and(|key| {
                self.operations
                    .io
                    .first()
                    .and_then(|operation| operation.banked_tcp_receive())
                    .is_some_and(|(_, deadline)| deadline.matches(key))
            })
        {
            let result =
                input.passive_error(std::io::Error::new(std::io::ErrorKind::TimedOut, "timeout"));
            self.operations
                .io
                .first_mut()
                .expect("original receive")
                .complete_banked_tcp_receive(result);
            input.finish_receive();
            ClassicPortOperations::settle_tcp_timers(
                &mut self.operations.operations,
                &mut self.operations.io,
                &self.operations.tcp_callback,
            );
            self.operations.tcp_callback.finish_multi();
            return true;
        }
        let Some(index) = expired_request else {
            if multi {
                self.operations.tcp_callback.finish_multi();
            }
            // tcp_inet_timeout consumes an alarm in Open/Listening without
            // fabricating a timeout for its retained original async token.
            return false;
        };
        self.operations.operations[index].state = ClassicAsyncAcceptState::Ready(Err(
            ClassicBirthFailure::Error(erly_symbols::Atom::known("timeout")),
        ));
        if self.operations.operations[index].queue == ClassicAcceptQueue::Single {
            input.finish_accept(false);
        } else if !self.operations.operations.iter().any(|operation| {
            operation.queue == ClassicAcceptQueue::Multi && operation.ready().is_none()
        }) {
            input.finish_last_multi_timeout();
        }
        ClassicPortOperations::settle_tcp_timers(
            &mut self.operations.operations,
            &mut self.operations.io,
            &self.operations.tcp_callback,
        );
        if multi {
            self.operations.tcp_callback.finish_multi();
        }
        true
    }

    /// Retire the original cohort after its exact Live Port is withdrawn.
    /// No accepted request is retried or assigned a replacement token.
    ///
    /// # Errors
    /// Returns the first independently contained retirement incident.
    ///
    /// # Panics
    /// Panics if the original Home still publishes this Port, or an original
    /// unpublished child admission cannot be rolled back in its owning table.
    #[doc(hidden)]
    pub fn retire_after_withdrawal(mut self, table: &mut PortTable) -> std::thread::Result<()> {
        assert!(
            Arc::ptr_eq(&self.table, &table.data_notify),
            "the cohort retires in its original Home"
        );
        assert!(
            self.port.local_parts(&table.identity_domain).is_some_and(|key| {
                !matches!(table.classic_ports.get(&key), Some(ClassicPortSeat::Live { port, .. }) if port == &self.port)
            }),
            "the original Port is withdrawn before cohort retirement"
        );
        let mut first = None;
        for mut operation in self.operations.operations.drain(..) {
            operation
                .rollback(table)
                .expect("original child rollback after Port withdrawal");
            PortTable::retain_first_incident(&mut first, operation.retire());
        }
        for operation in self.operations.io.drain(..) {
            PortTable::retain_first_incident(&mut first, operation.retire());
        }
        PortTable::retain_first_incident(
            &mut first,
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                drop(self.operations.retired_io.take());
            })),
        );
        for retirement in [
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                drop(self.operations.tcp_input.take())
            })),
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                self.operations.tcp_callback.retire()
            })),
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                drop(self.operations.tcp_input_event.take())
            })),
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                drop(self.operations.tcp_wake.take())
            })),
        ] {
            PortTable::retain_first_incident(&mut first, retirement);
        }
        first.map_or(Ok(()), Err)
    }
}

/// One reserved seat in the original listener operation cohort.
#[doc(hidden)]
#[must_use = "retain the original accept seat until install or cancellation"]
pub struct PreparedClassicAsyncAcceptSlot {
    pub(super) table: Arc<Notify>,
    pub(super) listener: DreamPort,
    pub(super) reference: u16,
    pub(super) reserved: Arc<AtomicUsize>,
}

impl Drop for PreparedClassicAsyncAcceptSlot {
    fn drop(&mut self) {
        let before = self.reserved.fetch_sub(1, Ordering::AcqRel);
        assert!(
            before != 0,
            "an async accept releases its original seat once"
        );
        // A completed FIFO seat can remain when the last unpublished request
        // seat retires. Every release may therefore make the same cohort
        // eligible; keep that wake in its original table Notify.
        self.table.notify_one();
    }
}

impl PreparedClassicAsyncAcceptSlot {
    /// The original descriptor-local unsigned 16-bit reference.
    #[doc(hidden)]
    #[must_use]
    pub const fn reference(&self) -> u16 {
        self.reference
    }
}

/// The same operation detached only for offloan host polling.
#[doc(hidden)]
#[must_use = "restore the original accept or roll back its child admission"]
pub struct PreparedClassicAsyncAcceptWork {
    pub(super) slot: PreparedClassicAsyncAcceptSlot,
    pub(super) operation: PendingClassicAsyncAccept,
}

impl PreparedClassicAsyncAcceptWork {
    /// Borrow the original operation without transferring its child seat.
    #[doc(hidden)]
    pub fn operation_mut(&mut self) -> &mut PendingClassicAsyncAccept {
        &mut self.operation
    }

    /// Retire the rolled-back original source outside table and resident loans.
    ///
    /// # Errors
    /// Returns the first independently contained source retirement incident.
    ///
    /// # Panics
    /// Panics if the exact child seat still needs rollback.
    #[doc(hidden)]
    pub fn retire(self) -> std::thread::Result<()> {
        let Self { slot, operation } = self;
        drop(slot);
        operation.retire()
    }
}

/// Reserved storage for a classic socket before its host effect.
/// This is not a live port until the exact caller publishes its result.
#[allow(
    clippy::large_enum_variant,
    reason = "the original Port seat retains its operation bank without another allocation"
)]
pub(super) enum ClassicPortSeat {
    Pending {
        port: DreamPort,
        owner: DreamPid,
    },
    Live {
        port: DreamPort,
        resource: dreamvm_bif_inet::ClassicPortResource,
        accepts: Option<ClassicPortOperations>,
    },
    Closing {
        port: DreamPort,
        resource: dreamvm_bif_inet::ClassicPortResource,
        retirement: crate::port_id::SelectedPortLiveRetirement,
    },
}

/// Detached admission for one exact unpublished canonical classic port seat.
///
/// The scheduler must return this owner to its original table for commit or
/// rollback. Dropping it releases the unpublished live-index reservation but
/// does not remove the table row; cancellation therefore retains this token
/// in its existing owner receipt until exact table rollback.
#[doc(hidden)]
#[must_use = "classic admission must commit or roll back at its exact table"]
pub struct PreparedClassicPortAdmission {
    pub(super) accepts: Option<ClassicPortOperations>,
    pub(super) table_identity: Arc<Notify>,
    pub(super) key: u64,
    pub(super) port: DreamPort,
    pub(super) owner: DreamPid,
    pub(super) live_reservation: Option<SelectedPortLiveReservation>,
    pub(super) staged_resource: Option<dreamvm_bif_inet::ClassicPortResource>,
    pub(super) staged_backend_data: Option<OwnedTerm>,
    pub(super) retired_backend_data: Option<OwnedTerm>,
    pub(super) membership: Arc<dyn dreamvm_resources::port_membership::SelectedPortMembership>,
    pub(super) monitors: Arc<dreamvm_bif_inet::InetMonitorRegistry>,
    pub(super) deliveries: Arc<dreamvm_resources::socket_delivery::SocketDeliveryRegistry>,
    pub(super) activity_source: dreamvm_resources::port_profile::PortActivitySource,
    pub(super) birth_activity: Arc<dreamvm_resources::port_profile::PortActivityToken>,
}

impl PreparedClassicPortAdmission {
    /// Borrow the original owner and staged driver metadata before publication.
    #[doc(hidden)]
    #[must_use]
    pub fn trace_open_metadata(&self) -> Option<(&DreamPid, &'static str)> {
        self.staged_resource
            .as_ref()?
            .driver_metadata()
            .map(|(driver, _)| (&self.owner, driver))
    }

    /// Whether the original unpublished reservation still requires rollback.
    #[doc(hidden)]
    #[must_use]
    pub fn is_pending(&self) -> bool {
        self.live_reservation.is_some()
    }

    /// Retire each source after exact table commit or rollback and all loans.
    ///
    /// # Errors
    /// Returns the first incident after attempting every source retirement.
    ///
    /// # Panics
    /// Panics if a still-pending table reservation was not rolled back.
    pub fn retire(self) -> std::thread::Result<()> {
        assert!(
            self.live_reservation.is_none(),
            "classic source retirement follows exact commit or rollback"
        );
        let Self {
            accepts,
            table_identity,
            key: _,
            port,
            owner,
            live_reservation,
            monitors,
            deliveries,
            activity_source,
            birth_activity,
            staged_resource,
            staged_backend_data,
            retired_backend_data,
            membership,
        } = self;
        let mut first = None;
        macro_rules! retire {
            ($source:expr) => {
                if let Err(incident) =
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop($source)))
                {
                    if first.is_none() {
                        first = Some(incident);
                    } else if let Err(secondary) =
                        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(incident)))
                    {
                        std::mem::forget(secondary);
                    }
                }
            };
        }
        retire!(accepts);
        retire!(staged_resource);
        retire!(staged_backend_data);
        retire!(retired_backend_data);
        retire!(membership);
        retire!(birth_activity);
        retire!(activity_source);
        retire!(monitors);
        retire!(deliveries);
        retire!(live_reservation);
        retire!(table_identity);
        retire!(port);
        retire!(owner);
        match first {
            Some(incident) => Err(incident),
            None => Ok(()),
        }
    }

    /// Borrow the original VM qualification retained for exact cancellation.
    #[must_use]
    pub fn identity_domain(&self) -> &VmIdentityDomain {
        self.monitors.identity_domain()
    }

    /// Borrow the same source admitted before the original host effect.
    #[must_use]
    pub fn activity_source(&self) -> &dreamvm_resources::port_profile::PortActivitySource {
        &self.activity_source
    }

    /// Retain the original birth callback token through effect and publication.
    /// Activation belongs to the existing issuing operation exactly once.
    #[must_use]
    pub fn birth_activity(&self) -> Arc<dreamvm_resources::port_profile::PortActivityToken> {
        Arc::clone(&self.birth_activity)
    }

    /// Exact unpublished identity to admit into the caller destination.
    #[must_use]
    pub fn port(&self) -> &DreamPort {
        &self.port
    }
}

// Only displaced driver owners enter this existing cold retirement carrier.
// The original OS close remains a callback in SelectedClosedPort; a natural
// Failed ACCEPT preparation retains its original sources in the existing
// selected retirement carrier. No future, lifecycle credit or admission drops
// while the Port table is borrowed.
#[derive(Default)]
pub(super) struct ClassicAcceptPreparation {
    pub(super) plan: Option<dreamvm_bif_inet::ClassicTcpAcceptRequest>,
    input: Option<dreamvm_bif_inet::ClassicTcpInput>,
    pub(super) lifecycle: Option<dreamvm_resources::trace_lifecycle::TraceLifecyclePermit>,
    pub(super) slot: Option<PreparedClassicAsyncAcceptSlot>,
    pub(super) admission: Option<PreparedClassicPortAdmission>,
    pub(super) operation: Option<PendingClassicAsyncAccept>,
    pub(super) directory: Option<Arc<dreamvm_process::PidDirectory>>,
    pub(super) handle: Option<tokio::runtime::Handle>,
    pub(super) completion_credit: Option<PendingPortDeliveryCredit>,
}

impl ClassicAcceptPreparation {
    pub(super) fn retire(self) -> std::thread::Result<()> {
        let Self {
            plan,
            input,
            lifecycle,
            slot,
            admission,
            operation,
            directory,
            handle,
            completion_credit,
        } = self;
        let mut first = None;
        if let Some(operation) = operation {
            PortTable::retain_first_incident(&mut first, operation.retire());
        }
        if let Some(admission) = admission {
            PortTable::retain_first_incident(&mut first, admission.retire());
        }
        macro_rules! retire {
            ($source:expr) => {
                PortTable::retain_first_incident(
                    &mut first,
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop($source))),
                );
            };
        }
        retire!(plan);
        retire!(input);
        retire!(lifecycle);
        retire!(slot);
        retire!(directory);
        retire!(handle);
        retire!(completion_credit);
        first.map_or(Ok(()), Err)
    }
}

impl PortTable {
    /// Reserve one actual classic socket row before any host effect.
    /// Pending rows consume capacity and the existing VM port reservation,
    /// but do not enter live port membership.
    ///
    /// # Errors
    /// Returns a typed identity or storage refusal before inserting a row.
    #[doc(hidden)]
    pub fn prepare_classic_port_admission(
        &mut self,
        owner: DreamPid,
        monitors: Arc<dreamvm_bif_inet::InetMonitorRegistry>,
        deliveries: Arc<dreamvm_resources::socket_delivery::SocketDeliveryRegistry>,
    ) -> Result<PreparedClassicPortAdmission, crate::ResidentPortOpenError> {
        if owner.local_parts(monitors.identity_domain()).is_none()
            || !deliveries.accepts_owner(&owner)
        {
            return Err(crate::ResidentPortOpenError::Badarg);
        }
        self.require_local_pid(&owner)
            .map_err(|_| crate::ResidentPortOpenError::Badarg)?;
        self.classic_ports
            .try_reserve(1)
            .map_err(|_| crate::ResidentPortOpenError::SystemLimit)?;
        #[cfg(test)]
        if std::mem::take(&mut self.fail_next_port_data_reservation) {
            return Err(crate::ResidentPortOpenError::SystemLimit);
        }
        self.port_data
            .try_reserve(1)
            .map_err(|_| crate::ResidentPortOpenError::SystemLimit)?;
        let live_reservation = self.id_gen.reserve_selected_port_live(self.home)?;
        let port = self
            .identity_domain
            .mint_port(self.id_gen.next())
            .map_err(|_| crate::ResidentPortOpenError::SystemLimit)?;
        let key = port
            .local_parts(&self.identity_domain)
            .ok_or(crate::ResidentPortOpenError::Badarg)?;
        let activity_source = dreamvm_resources::port_profile::PortActivitySource::new(
            port.clone(),
            Arc::clone(&self.profile_activity),
        );
        let birth_activity = activity_source
            .reserve()
            .map_err(|()| crate::ResidentPortOpenError::SystemLimit)?;
        // An actual hidden row conserves this capacity across overlapping
        // detached admissions and ordinary live port-data writes.
        self.port_data.insert(
            key,
            OwnedTerm::portable_atom(erly_symbols::Atom::known("undefined")),
        );
        self.classic_ports.insert(
            key,
            ClassicPortSeat::Pending {
                port: port.clone(),
                owner: owner.clone(),
            },
        );
        Ok(PreparedClassicPortAdmission {
            accepts: Some(ClassicPortOperations::default()),
            activity_source,
            birth_activity,
            table_identity: Arc::clone(&self.data_notify),
            key,
            port,
            owner,
            live_reservation: Some(live_reservation),
            staged_resource: None,
            staged_backend_data: None,
            retired_backend_data: None,
            membership: Arc::clone(&self.membership),
            monitors,
            deliveries,
        })
    }

    pub(super) fn classic_admission_key(
        &self,
        admission: &PreparedClassicPortAdmission,
    ) -> Result<u64, PortIdentityError> {
        if !Arc::ptr_eq(&self.data_notify, &admission.table_identity) {
            return Err(PortIdentityError::NonLocalPort);
        }
        self.require_local_port(&admission.port)?;
        self.original_classic_admission_key(admission)
    }

    // Original cancellation remains valid after runtime identity sealing.
    // This private key is qualified by the issuing table and exact pending row.
    fn original_classic_admission_key(
        &self,
        admission: &PreparedClassicPortAdmission,
    ) -> Result<u64, PortIdentityError> {
        if !Arc::ptr_eq(&self.data_notify, &admission.table_identity) {
            return Err(PortIdentityError::NonLocalPort);
        }
        let key = admission.key;
        match self.classic_ports.get(&key) {
            Some(ClassicPortSeat::Pending { port, owner })
                if port == &admission.port && owner == &admission.owner =>
            {
                Ok(key)
            }
            _ => Err(PortIdentityError::NonLocalPort),
        }
    }

    /// Qualify and stage the same dormant backing before publication loans.
    /// Retrying the same resource preserves this original admission owner.
    ///
    /// # Errors
    /// Returns typed refusal without consuming the token or original resource.
    #[doc(hidden)]
    pub fn prepare_classic_port_resource(
        &self,
        admission: &mut PreparedClassicPortAdmission,
        resource: &dreamvm_term::ResourceRef,
        route: &dreamvm_bif_inet::ClassicBirthRegistry,
        backend_override: Option<dreamvm_bif_inet::ClassicTcpFamily>,
        runtime: Option<&tokio::runtime::Handle>,
    ) -> Result<(), PortIdentityError> {
        self.classic_admission_key(admission)?;
        if let Some(staged) = &admission.staged_resource {
            return if staged.as_resource_ref().ptr_eq(resource) {
                Ok(())
            } else {
                Err(PortIdentityError::NonLocalPort)
            };
        }
        let classic = dreamvm_bif_inet::ClassicPortResource::from_resource_ref(
            resource,
            route.clone(),
            admission.port.clone(),
            admission.identity_domain().clone(),
            Arc::clone(&admission.membership),
            Arc::clone(&admission.monitors),
            Arc::clone(&admission.deliveries),
        )
        .ok_or(PortIdentityError::NonLocalPort)?;
        if classic.owner().as_ref() != Some(&admission.owner) {
            return Err(PortIdentityError::NonLocalPid);
        }
        if !classic
            .activity_source()
            .is_some_and(|source| source.same_source(&admission.activity_source))
        {
            return Err(PortIdentityError::NonLocalPort);
        }
        let backend = backend_override
            .map_or_else(
                || classic.backend_module(),
                |family| Some(family.backend_module()),
            )
            .ok_or(PortIdentityError::NonLocalPort)?;
        let input = classic
            .prepare_current_tcp_input(runtime.cloned())
            .map_err(|failure| match failure {
                // This input preparation raises only for its buffer capacity.
                dreamvm_bif_inet::ClassicBirthFailure::Raise(_) => PortIdentityError::Storage,
                dreamvm_bif_inet::ClassicBirthFailure::Error(_) => PortIdentityError::NonLocalPort,
            })?;
        if let Some(input) = input {
            let operations = admission.accepts.as_mut().expect("original dormant bank");
            assert!(
                operations.tcp_input.is_none(),
                "one original input before publication"
            );
            operations.tcp_callback = input.callback();
            operations.tcp_input = Some(input);
            let wake = Arc::new(ClassicAsyncAcceptWake {
                nominated: std::sync::atomic::AtomicBool::new(true),
                notify: Arc::clone(&self.data_notify),
            });
            operations
                .tcp_callback
                .bind_wake(std::task::Waker::from(Arc::clone(&wake)));
            operations.tcp_wake = Some(wake);
        }
        admission.staged_backend_data =
            Some(OwnedTerm::portable_atom(erly_symbols::Atom::known(backend)));
        admission.staged_resource = Some(classic);
        Ok(())
    }

    /// Publish the already qualified resource without borrowing its state.
    /// Original routes and callback token remain in the original admission
    /// for its existing guard-free retirement after this publication loan.
    ///
    /// # Errors
    /// Returns a typed refusal for a foreign or no longer pending admission.
    ///
    /// # Panics
    /// Panics when the owning caller omitted prepublication resource staging.
    #[doc(hidden)]
    pub fn commit_prepared_classic_port_admission(
        &mut self,
        admission: &mut PreparedClassicPortAdmission,
    ) -> Result<DreamPort, PortIdentityError> {
        self.commit_classic_port_admission_with_inheritance(admission, || {})
    }

    /// Publish original trace inheritance before the same classic Port is Live.
    /// The upper frame retains the original trace guard through this commit.
    ///
    /// # Errors
    /// Returns the original table qualification refusal before any mutation.
    #[doc(hidden)]
    pub fn commit_prepared_classic_port_admission_with_trace(
        &mut self,
        admission: &mut PreparedClassicPortAdmission,
        sessions: &mut dreamvm_trace::registry::SessionMap,
        birth: &mut dreamvm_trace::registry::PreparedSelectedPortTraceBirth,
    ) -> Result<DreamPort, PortIdentityError> {
        let domain = self.identity_domain.clone();
        self.commit_classic_port_admission_with_inheritance(admission, || {
            sessions.commit_selected_port_trace_birth(birth, &domain);
        })
    }

    fn commit_classic_port_admission_with_inheritance(
        &mut self,
        admission: &mut PreparedClassicPortAdmission,
        inherit: impl FnOnce(),
    ) -> Result<DreamPort, PortIdentityError> {
        let key = self.classic_admission_key(admission)?;
        assert!(
            admission.staged_resource.is_some(),
            "classic publication retains its staged resource"
        );
        assert!(
            admission.live_reservation.is_some(),
            "classic publication retains its exact live reservation"
        );
        // The same table row is already admitted and still unpublished.
        // Swapping retains the old scalar source for postlease retirement.
        let data_slot = self
            .port_data
            .get_mut(&key)
            .expect("classic admission retains its original port-data seat");
        let backend = admission
            .staged_backend_data
            .as_mut()
            .expect("classic publication retains its staged backend data");
        std::mem::swap(data_slot, backend);
        let resource = admission
            .staged_resource
            .take()
            .expect("validated staged classic resource");
        let live_reservation = admission
            .live_reservation
            .take()
            .expect("validated classic reservation");
        let port = admission.port.clone();
        self.classic_ports.insert(
            key,
            ClassicPortSeat::Live {
                port: port.clone(),
                resource,
                accepts: Some(
                    admission
                        .accepts
                        .take()
                        .expect("classic publication retains its admitted accept seat"),
                ),
            },
        );
        inherit();
        live_reservation.commit(key, &port, &admission.owner);
        Ok(port)
    }

    /// Prepare exact canonical classic output subscriptions for op24.
    /// Pending rows and other driver families do not match this operation.
    ///
    /// # Errors
    /// Foreign or dead identities refuse as badarg; capacity refusal preserves
    /// the original request without driver effects.
    #[doc(hidden)]
    pub fn prepare_classic_output_subscriptions(
        &self,
        port: &DreamPort,
        caller: &DreamPid,
        data: &[u8],
    ) -> Result<
        Option<dreamvm_bif_inet::PreparedClassicOutputSubscriptions>,
        crate::ResidentPortControlError,
    > {
        let key = self
            .require_local_port(port)
            .map_err(|_| crate::ResidentPortControlError::Badarg)?;
        if !self.port_exists(key) {
            return Err(crate::ResidentPortControlError::Badarg);
        }
        match self.classic_ports.get(&key) {
            Some(ClassicPortSeat::Live {
                port: current,
                resource,
                ..
            }) if current == port => resource
                .prepare_output_subscriptions(caller, data)
                .map(Some)
                .map_err(|_| crate::ResidentPortControlError::SystemLimit),
            _ => Ok(None),
        }
    }

    /// Borrow a weak provider locator from an exact canonical live seat.
    /// Pending rows are never observable through this lookup.
    ///
    /// # Errors
    /// Returns a typed refusal for a foreign port identity.
    #[doc(hidden)]
    pub fn classic_port_locator(
        &self,
        port: &DreamPort,
    ) -> Result<Option<dreamvm_bif_inet::ClassicPortLocator>, PortIdentityError> {
        let key = self.require_local_port(port)?;
        Ok(match self.classic_ports.get(&key) {
            Some(ClassicPortSeat::Live {
                port: current,
                resource,
                ..
            }) if current == port => {
                Some(resource.downgrade(current.clone(), self.identity_domain.clone()))
            }
            _ => None,
        })
    }

    /// Borrow the staged allocation's weak locator before scalar publication.
    ///
    /// # Errors
    /// Returns a typed refusal for an unqualified or unstaged admission.
    #[doc(hidden)]
    pub fn prepared_classic_port_locator(
        &self,
        admission: &PreparedClassicPortAdmission,
    ) -> Result<dreamvm_bif_inet::ClassicPortLocator, PortIdentityError> {
        self.classic_admission_key(admission)?;
        let resource = admission
            .staged_resource
            .as_ref()
            .ok_or(PortIdentityError::NonLocalPort)?;
        Ok(resource.downgrade(admission.port.clone(), self.identity_domain.clone()))
    }

    /// Remove only the original unpublished seat at its owning scheduler.
    /// Staged host backing and captured routes stay in the original token
    /// for its existing postlease retirement, rather than dropping here.
    ///
    /// # Errors
    /// Returns a typed refusal without changing a foreign or stale token.
    #[doc(hidden)]
    pub fn rollback_classic_port_admission(
        &mut self,
        admission: &mut PreparedClassicPortAdmission,
    ) -> Result<(), PortIdentityError> {
        let key = self.original_classic_admission_key(admission)?;
        assert!(
            admission.retired_backend_data.is_none(),
            "one original pending data seat retires once"
        );
        admission.retired_backend_data = self.port_data.remove(&key);
        self.classic_ports.remove(&key);
        drop(admission.live_reservation.take());
        Ok(())
    }

    pub(super) fn prepare_classic_accept_close_sources(
        &self,
        key: u64,
    ) -> Result<Vec<ClassicAsyncAcceptState>, PortIdentityError> {
        let mut sources = Vec::new();
        if let Some(ClassicPortSeat::Live {
            accepts: Some(accepts),
            ..
        }) = self.classic_ports.get(&key)
        {
            sources
                .try_reserve_exact(accepts.operations.len())
                .map_err(|_| PortIdentityError::Storage)?;
        }
        Ok(sources)
    }

    /// Retain the successful callback's input work in its original Port bank.
    /// The original Home head prevents another control from overtaking it.
    ///
    /// # Panics
    /// Panics if the already-qualified callback has lost its canonical bank.
    #[doc(hidden)]
    pub fn admit_classic_tcp_setopts_input(
        &mut self,
        port: &DreamPort,
        trigger: dreamvm_bif_inet::ClassicTcpSetoptsInput,
    ) {
        let key = self
            .require_local_port(port)
            .expect("accepted SETOPTS keeps its original Port");
        let Some(ClassicPortSeat::Live {
            port: actual,
            accepts: Some(bank),
            ..
        }) = self.classic_ports.get_mut(&key)
        else {
            panic!("accepted TCP SETOPTS keeps its original input bank");
        };
        assert_eq!(
            actual, port,
            "accepted SETOPTS keeps its full Port identity"
        );
        assert!(
            bank.tcp_setopts.is_none(),
            "one original Home callback input receipt"
        );
        bank.tcp_setopts = Some(match trigger {
            dreamvm_bif_inet::ClassicTcpSetoptsInput::Buffered => ClassicTcpSetoptsPhase::Buffered,
            dreamvm_bif_inet::ClassicTcpSetoptsInput::Read => {
                ClassicTcpSetoptsPhase::BufferedThenRead
            }
        });
        let wake = bank.tcp_wake.as_ref().expect("canonical TCP input wake");
        wake.nominated.store(true, Ordering::Release);
        wake.notify.notify_one();
    }

    /// Wake the TCP input reader task and scheduler notification after UNRECV.
    #[doc(hidden)]
    pub fn notify_classic_tcp_wake(&mut self, port: &DreamPort) {
        let Ok(key) = self.require_local_port(port) else {
            return;
        };
        if let Some(ClassicPortSeat::Live {
            port: actual,
            accepts: Some(bank),
            ..
        }) = self.classic_ports.get_mut(&key)
            && actual == port
        {
            if bank
                .tcp_input
                .as_ref()
                .is_some_and(|input| !input.is_passive())
            {
                bank.tcp_setopts = Some(ClassicTcpSetoptsPhase::BufferedThenRead);
            }
            if let Some(wake) = bank.tcp_wake.as_ref() {
                wake.nominated.store(true, Ordering::Release);
                wake.notify.notify_one();
            }
        }
        self.data_notify.notify_one();
    }

    // OTP tcp_close_check dispatches pending replies by the current role.
    // Completed sources keep their original result and FIFO position.
    pub(super) fn close_classic_accept_operations(
        &mut self,
        listener: &DreamPort,
        accepts: &mut ClassicPortOperations,
        sources: &mut Vec<ClassicAsyncAcceptState>,
    ) {
        use dreamvm_bif_inet::TcpRole;
        let role = accepts.tcp_input.as_ref().map(|input| input.current_role());
        if role.is_none_or(|role| matches!(role, TcpRole::Connecting | TcpRole::Connected)) {
            accepts.retired_io = self.close_linked_async_io(accepts.io.pop());
        } else {
            // The original token is not answered in Open/Listening. Leave its
            // receipt in this withdrawn cohort for off-loan retirement.
            self.installed_classic_io -= accepts.io.len();
        }
        let mut index = 0;
        while index < accepts.operations.len() {
            if !accepts.operations[index].caller_is_live() {
                accepts.operations[index]
                    .rollback(self)
                    .expect("closing caller cancels original child");
                index += 1;
                continue;
            }
            let operation = &mut accepts.operations[index];
            let replies = role.is_none_or(|role| match role {
                TcpRole::Accepting | TcpRole::Connecting | TcpRole::Connected => {
                    operation.queue == ClassicAcceptQueue::Single
                }
                TcpRole::MultiAccepting => operation.queue == ClassicAcceptQueue::Multi,
                TcpRole::Open | TcpRole::Listening => false,
            });
            if !operation.is_complete() && !replies {
                operation
                    .rollback(self)
                    .expect("unanswered close retires original child admission");
                index += 1;
                continue;
            }
            let mut operation = accepts.operations.remove(index);
            if matches!(&operation.state, ClassicAsyncAcceptState::Pending(_)) {
                assert!(
                    sources.len() < sources.capacity(),
                    "original close source capacity"
                );
                sources.push(std::mem::replace(
                    &mut operation.state,
                    ClassicAsyncAcceptState::Ready(Err(
                        dreamvm_bif_inet::ClassicBirthFailure::Error(erly_symbols::Atom::known(
                            "closed",
                        )),
                    )),
                ));
            }
            if matches!(operation.ready(), Some(Err(_))) {
                operation
                    .rollback(self)
                    .expect("closed accept rolls back original child");
            }
            accepts.reserved.fetch_add(1, Ordering::AcqRel);
            let work = PreparedClassicAsyncAcceptWork {
                slot: PreparedClassicAsyncAcceptSlot {
                    table: Arc::clone(&self.data_notify),
                    listener: listener.clone(),
                    reference: operation.reference,
                    reserved: Arc::clone(&accepts.reserved),
                },
                operation,
            };
            self.stage_classic_async_accept_ready(work);
        }
    }

    /// Admit INET_REQ_ACCEPT on the exact original listener before any host poll.
    /// The complete byte response, operation seat and child admission precede effect.
    #[doc(hidden)]
    #[allow(
        clippy::type_complexity,
        reason = "the original response and accepted operation remain separate sources"
    )]
    pub fn prepare_classic_async_accept(
        &mut self,
        listener: &DreamPort,
        caller: &DreamPid,
        data: &[u8],
        directory: Arc<dreamvm_process::PidDirectory>,
        handle: tokio::runtime::Handle,
    ) -> (
        Result<Option<Vec<u8>>, crate::ResidentPortControlError>,
        SelectedPortRetirement,
    ) {
        use crate::ResidentPortControlError as Error;
        let mut sources = ClassicAcceptPreparation {
            directory: Some(directory),
            handle: Some(handle),
            ..Default::default()
        };
        let outcome = (|| {
            let key = self
                .require_local_port(listener)
                .map_err(|_| Error::Badarg)?;
            let Some(ClassicPortSeat::Live { port, resource, .. }) = self.classic_ports.get(&key)
            else {
                return Ok(None);
            };
            if port != listener {
                return Err(Error::Badarg);
            }
            let mut reply = Vec::new();
            reply.try_reserve_exact(7).map_err(|_| Error::SystemLimit)?;
            // inet_drv ACCEPT rejects invalid request length with the original
            // driver error response, not an erlang:port_control exception.
            if data.len() != 4 {
                reply.push(0);
                reply.extend_from_slice(b"einval");
                return Ok(Some(reply));
            }
            let raw_timeout = u32::from_be_bytes(data.try_into().expect("validated timeout bytes"));
            let timeout = (raw_timeout != u32::MAX).then_some(u64::from(raw_timeout));
            let (plan, monitors) = match resource.prepare_async_accept(
                caller,
                timeout,
                sources.handle.as_ref().expect("original runtime").clone(),
            ) {
                Ok(prepared) => prepared,
                Err(dreamvm_bif_inet::ClassicBirthFailure::Error(reason)) => {
                    let name = reason.as_str();
                    reply
                        .try_reserve(name.len().saturating_add(1))
                        .map_err(|_| Error::SystemLimit)?;
                    reply.push(0);
                    reply.extend_from_slice(name.as_bytes());
                    return Ok(Some(reply));
                }
                Err(_) => return Err(Error::Badarg),
            };
            sources.plan = Some(plan);
            let plan = sources.plan.as_ref().expect("original accept plan");
            let directory = sources.directory.as_ref().expect("original directory");
            if !directory.belongs_to_vm(plan.context().deliveries().identity_domain())
                || plan.context().owner() != Some(caller)
                || listener
                    .local_parts(plan.context().deliveries().identity_domain())
                    .is_none()
            {
                return Err(Error::Badarg);
            }
            let generation = directory
                .directory_generation(caller)
                .ok_or(Error::Badarg)?;
            sources.lifecycle = directory
                .try_admit_lifecycle()
                .map_err(|error| match error {
                    dreamvm_process::PidReserveError::Lifecycle(
                        dreamvm_resources::trace_lifecycle::TraceLifecycleRefusal::Busy,
                    ) => Error::SystemLimit,
                    _ => Error::Badarg,
                })?;
            sources.slot = Some(
                self.reserve_classic_async_accept_slot(listener)
                    .map_err(|error| match error {
                        PortIdentityError::Storage => Error::SystemLimit,
                        _ => Error::Badarg,
                    })?
                    .ok_or(Error::Badarg)?,
            );
            self.reserve_pending_port_delivery_capacity(1)
                .map_err(|_| Error::SystemLimit)?;
            self.pending_port_delivery_credits
                .fetch_add(1, Ordering::AcqRel);
            sources.completion_credit = Some(PendingPortDeliveryCredit {
                reserved: Arc::clone(&self.pending_port_delivery_credits),
                armed: true,
            });
            sources.admission = Some(
                self.prepare_classic_port_admission(
                    caller.clone(),
                    monitors,
                    Arc::clone(
                        sources
                            .plan
                            .as_ref()
                            .expect("original plan")
                            .context()
                            .deliveries(),
                    ),
                )
                .map_err(|error| match error {
                    crate::ResidentPortOpenError::SystemLimit => Error::SystemLimit,
                    _ => Error::Badarg,
                })?,
            );
            let plan = sources.plan.as_ref().expect("original plan");
            let admission = sources.admission.as_ref().expect("original child");
            let weak = match plan.registry() {
                dreamvm_bif_inet::ClassicBirthRegistry::Tcp(route) => route
                    .prepare_classic_locator(admission.port().clone(), admission.identity_domain()),
                _ => unreachable!("original listener TCP route"),
            };
            if weak.is_err() {
                self.rollback_classic_port_admission(
                    sources.admission.as_mut().expect("original child"),
                )
                .expect("original child rollback");
                return Err(Error::SystemLimit);
            }
            let needs_input = matches!(
                self.classic_ports.get(&key),
                Some(ClassicPortSeat::Live { accepts: Some(bank), .. })
                    if bank.tcp_input.is_none()
            );
            if needs_input {
                sources.input = Some(
                    sources
                        .plan
                        .as_ref()
                        .expect("original request")
                        .prepare_input()
                        .map_err(|failure| match failure {
                            dreamvm_bif_inet::ClassicBirthFailure::Raise(_) => Error::SystemLimit,
                            dreamvm_bif_inet::ClassicBirthFailure::Error(_) => Error::Badarg,
                        })?,
                );
            }
            let reference = sources.slot.as_ref().expect("original slot").reference;
            let operation = PendingClassicAsyncAccept::bind(
                listener.clone(),
                reference,
                sources.directory.take().expect("original directory"),
                generation,
                sources.admission.take().expect("original child"),
                sources.plan.take().expect("original plan"),
                sources.input.take(),
                Arc::clone(&self.data_notify),
                sources.lifecycle.take(),
                sources
                    .completion_credit
                    .take()
                    .expect("original completion credit"),
            );
            match self.install_classic_async_accept(
                sources.slot.take().expect("original slot"),
                operation,
            ) {
                Ok(()) => {}
                Err((slot, mut operation)) => {
                    operation
                        .rollback(self)
                        .expect("same original child admission");
                    sources.slot = Some(slot);
                    sources.operation = Some(operation);
                    return Err(Error::Badarg);
                }
            }
            reply.push(1);
            reply.extend_from_slice(&reference.to_be_bytes());
            Ok(Some(reply))
        })();
        (
            outcome,
            SelectedPortRetirement::classic_accept_preparation(sources),
        )
    }

    /// Reserve operation storage before the child admission or host accept.
    ///
    /// # Errors
    /// Returns identity or storage refusal without a host effect.
    #[doc(hidden)]
    pub fn reserve_classic_async_accept_slot(
        &mut self,
        listener: &DreamPort,
    ) -> Result<Option<PreparedClassicAsyncAcceptSlot>, PortIdentityError> {
        let key = self.require_local_port(listener)?;
        let Some(ClassicPortSeat::Live {
            port,
            accepts: Some(accepts),
            ..
        }) = self.classic_ports.get_mut(&key)
        else {
            return Ok(None);
        };
        if port != listener {
            return Ok(None);
        }
        let additional = accepts
            .reserved
            .load(Ordering::Acquire)
            .checked_add(1)
            .ok_or(PortIdentityError::Storage)?;
        accepts
            .operations
            .try_reserve(additional)
            .map_err(|_| PortIdentityError::Storage)?;
        accepts
            .tcp_callback
            .reserve_timers(
                additional
                    .checked_add(1)
                    .ok_or(PortIdentityError::Storage)?,
            )
            .map_err(|_| PortIdentityError::Storage)?;
        let reference = accepts.next_reference;
        // OTP inet_drv.c NEW_ASYNC_ID is descriptor-local op_ref++ & 0xffff.
        accepts.next_reference = accepts.next_reference.wrapping_add(1);
        accepts.reserved.fetch_add(1, Ordering::AcqRel);
        Ok(Some(PreparedClassicAsyncAcceptSlot {
            table: Arc::clone(&self.data_notify),
            listener: listener.clone(),
            reference,
            reserved: Arc::clone(&accepts.reserved),
        }))
    }

    /// Install an unpolled original accept only after its control return commits.
    /// Refusal returns both original sources; the child admission still needs rollback.
    ///
    /// # Errors
    /// Returns original custody when the exact listener reservation no longer qualifies.
    ///
    /// # Panics
    /// Panics if original reserved operation capacity has disappeared.
    #[doc(hidden)]
    #[allow(
        clippy::result_large_err,
        reason = "refusal returns the original move-only accept custody without allocation"
    )]
    pub fn install_classic_async_accept(
        &mut self,
        slot: PreparedClassicAsyncAcceptSlot,
        mut operation: PendingClassicAsyncAccept,
    ) -> Result<(), (PreparedClassicAsyncAcceptSlot, PendingClassicAsyncAccept)> {
        if !Arc::ptr_eq(&slot.table, &self.data_notify)
            || slot.listener != operation.listener
            || slot.reference != operation.reference
        {
            return Err((slot, operation));
        }
        let Some(key) = slot.listener.local_parts(&self.identity_domain) else {
            return Err((slot, operation));
        };
        let Some(ClassicPortSeat::Live {
            port,
            accepts: Some(accepts),
            ..
        }) = self.classic_ports.get_mut(&key)
        else {
            return Err((slot, operation));
        };
        if port != &slot.listener || !Arc::ptr_eq(&accepts.reserved, &slot.reserved) {
            return Err((slot, operation));
        }
        assert!(
            accepts.operations.len() < accepts.operations.capacity(),
            "accept retains its original operation capacity"
        );
        let runtime = operation.runtime.clone();
        let _runtime = runtime.enter();
        if operation.queue == ClassicAcceptQueue::Unadmitted {
            let input = accepts
                .tcp_input
                .as_mut()
                .or(operation.prepared_input.as_mut())
                .expect("first ACCEPT retains the original prepared input");
            let previous = match input.admit_accept() {
                Ok(previous) => previous,
                Err(_) => return Err((slot, operation)),
            };
            if let Some(input) = operation.prepared_input.take() {
                assert!(accepts.tcp_input.is_none(), "one original input lender");
                accepts.tcp_callback = input.callback();
                accepts.tcp_input = Some(input);
            }
            if let Some(wake) = &accepts.tcp_wake {
                operation.wake = Arc::clone(wake);
            } else {
                accepts.tcp_wake = Some(Arc::clone(&operation.wake));
            }
            accepts
                .tcp_callback
                .bind_wake(std::task::Waker::from(Arc::clone(
                    accepts.tcp_wake.as_ref().expect("original TCP wake"),
                )));
            if previous == dreamvm_bif_inet::TcpRole::Listening {
                operation.queue = ClassicAcceptQueue::Single;
            } else {
                let now = tokio::time::Instant::now();
                for original in &mut accepts.operations {
                    if original.queue == ClassicAcceptQueue::Single {
                        original.queue = ClassicAcceptQueue::Multi;
                        // driver_read_timer followed by add_multi_timer keeps
                        // the admitted remaining deadline, with a 1ms floor.
                        original.deadline.convert_multi(&accepts.tcp_callback, now);
                    }
                }
                operation.queue = ClassicAcceptQueue::Multi;
                operation.deadline.arm(now);
            }
        }
        let nominated = operation.is_nominated();
        accepts.operations.push(operation);
        ClassicPortOperations::settle_tcp_timers(
            &mut accepts.operations,
            &mut accepts.io,
            &accepts.tcp_callback,
        );
        {
            self.installed_classic_accepts += 1;
        }
        drop(slot);
        if nominated {
            self.data_notify.notify_one();
        }
        Ok(())
    }

    // Completed FIFO seats retain their own original work and never return to
    // the operation vector. Only an unpublished request reservation fences a
    // cohort loan. Read that distinction from the existing FIFO, not a ledger.
    fn classic_cohort_can_be_lent(
        &self,
        port: &DreamPort,
        operations: &ClassicPortOperations,
    ) -> bool {
        let reserved = operations.reserved.load(Ordering::Acquire);
        reserved == 0 || reserved == self.pending_port_deliveries.iter().filter(|entry| {
            matches!(entry, SelectedPortDeliveryEntry::AsyncAccept(work)
                if &work.slot.listener == port && Arc::ptr_eq(&work.slot.reserved, &operations.reserved))
        }).count()
    }

    /// Lend the complete original operation cohort without lending the table.
    /// Existing detached request reservations must finish before this handoff.
    #[doc(hidden)]
    pub fn take_classic_operation_cohort(
        &mut self,
        port: &DreamPort,
    ) -> Option<PreparedClassicOperationWork> {
        let key = port.local_parts(&self.identity_domain)?;
        let ClassicPortSeat::Live {
            port: actual,
            accepts: Some(operations),
            ..
        } = self.classic_ports.get(&key)?
        else {
            return None;
        };
        if actual != port || !self.classic_cohort_can_be_lent(port, operations) {
            return None;
        }
        let ClassicPortSeat::Live { accepts, .. } = self.classic_ports.get_mut(&key)? else {
            unreachable!("same qualified original Port");
        };
        let operations = accepts.take().expect("qualified original operation cohort");
        self.installed_classic_accepts -= operations.operations.len();
        self.installed_classic_io -= operations.io.len();
        Some(PreparedClassicOperationWork {
            table: Arc::clone(&self.data_notify),
            port: port.clone(),
            operations,
        })
    }

    /// Lend one original cohort nominated by ACCEPT readiness or caller exit.
    /// No independently detached request reservation may overlap this loan.
    #[doc(hidden)]
    pub fn take_nominated_classic_operation_cohort(
        &mut self,
    ) -> Option<PreparedClassicOperationWork> {
        let port = self.classic_ports.values().find_map(|seat| {
            let ClassicPortSeat::Live {
                port,
                accepts: Some(operations),
                ..
            } = seat
            else {
                return None;
            };
            (self.classic_cohort_can_be_lent(port, operations)
                && (operations
                    .tcp_wake
                    .as_ref()
                    .is_some_and(|wake| wake.nominated.load(Ordering::Acquire))
                    || operations.operations.iter().any(|operation| {
                        operation.is_nominated() || operations.accept_caller_cancelled(operation)
                    })))
            .then(|| port.clone())
        })?;
        self.take_classic_operation_cohort(&port)
    }

    /// Move one completed original ACCEPT into its admitted reply FIFO.
    /// The remaining records and capacities stay in this same lent cohort.
    ///
    /// # Panics
    /// Panics if the cohort belongs to another Home.
    #[doc(hidden)]
    pub fn stage_classic_operation_accept(
        &mut self,
        work: &mut PreparedClassicOperationWork,
    ) -> Option<PendingClassicAsyncAccept> {
        assert!(
            Arc::ptr_eq(&self.data_notify, &work.table),
            "the original cohort stages in its admitted Home"
        );
        if work
            .operations
            .io
            .first()
            .is_some_and(PendingClassicAsyncIo::banked_tcp_complete)
        {
            let operation = work.operations.io.pop().expect("same original receive");
            self.stage_classic_async_io_ready(operation);
            return None;
        }
        if let Some(index) = work
            .operations
            .operations
            .iter()
            .position(PendingClassicAsyncAccept::is_complete)
        {
            let mut operation = work.operations.operations.remove(index);
            if matches!(operation.state, ClassicAsyncAcceptState::TcpReceive(_)) {
                let state = std::mem::replace(
                    &mut operation.state,
                    ClassicAsyncAcceptState::Ready(Err(
                        dreamvm_bif_inet::ClassicBirthFailure::Error(erly_symbols::Atom::known(
                            "closed",
                        )),
                    )),
                );
                let ClassicAsyncAcceptState::TcpReceive(result) = state else {
                    unreachable!("same passive terminal")
                };
                operation
                    .rollback(self)
                    .expect("passive completion rolls back original unused child");
                let terminal = operation.take_tcp_receive_completion(result);
                self.stage_classic_async_io_ready(terminal);
                return Some(operation);
            }
            work.operations.reserved.fetch_add(1, Ordering::AcqRel);
            self.stage_classic_async_accept_ready(PreparedClassicAsyncAcceptWork {
                slot: PreparedClassicAsyncAcceptSlot {
                    table: Arc::clone(&work.table),
                    listener: work.port.clone(),
                    reference: operation.reference,
                    reserved: Arc::clone(&work.operations.reserved),
                },
                operation,
            });
        }
        None
    }

    /// Restore the same cohort, including its reserved capacities and timers.
    ///
    /// # Errors
    /// Returns all original custody if the Home or Live Port no longer matches.
    #[doc(hidden)]
    #[allow(
        clippy::result_large_err,
        reason = "refusal returns the same move-only cohort inline"
    )]
    pub fn restore_classic_operation_cohort(
        &mut self,
        work: PreparedClassicOperationWork,
    ) -> Result<(), PreparedClassicOperationWork> {
        if !Arc::ptr_eq(&self.data_notify, &work.table) {
            return Err(work);
        }
        let Some(key) = work.port.local_parts(&self.identity_domain) else {
            return Err(work);
        };
        let Some(ClassicPortSeat::Live { port, accepts, .. }) = self.classic_ports.get_mut(&key)
        else {
            return Err(work);
        };
        if port != &work.port || accepts.is_some() {
            return Err(work);
        }
        let nominated = work
            .operations
            .io
            .iter()
            .any(PendingClassicAsyncIo::is_nominated)
            || work
                .operations
                .operations
                .iter()
                .any(PendingClassicAsyncAccept::is_nominated);
        self.installed_classic_accepts += work.operations.operations.len();
        self.installed_classic_io += work.operations.io.len();
        *accepts = Some(work.operations);
        if nominated {
            self.data_notify.notify_one();
        }
        Ok(())
    }

    /// Stage only a completed original accept in the existing delivery FIFO.
    /// The original completion credit admits publication without allocation.
    ///
    /// # Panics
    /// Panics if the operation is not Ready or lacks its original FIFO credit.
    #[doc(hidden)]
    pub fn stage_classic_async_accept_ready(&mut self, mut work: PreparedClassicAsyncAcceptWork) {
        assert!(
            work.operation.ready().is_some(),
            "only completed accepts enter delivery FIFO"
        );
        let credit = work
            .operation
            .completion_credit
            .take()
            .expect("accepted operation retains original completion credit");
        credit.consume(self);
        assert!(
            self.pending_port_deliveries.len() < self.pending_port_deliveries.capacity(),
            "accept completion uses original FIFO capacity"
        );
        self.pending_port_deliveries
            .push_back(SelectedPortDeliveryEntry::AsyncAccept(work));
        self.data_notify.notify_one();
    }

    /// Borrow the same completed source at the original delivery FIFO front.
    #[doc(hidden)]
    pub fn classic_async_accept_front(&self) -> Option<&PendingClassicAsyncAccept> {
        match self.pending_port_deliveries.front()? {
            SelectedPortDeliveryEntry::AsyncAccept(work) => Some(&work.operation),
            _ => None,
        }
    }

    /// Withdraw the completed source only for its guarded publication attempt.
    #[doc(hidden)]
    pub fn take_classic_async_accept_front(&mut self) -> Option<PreparedClassicAsyncAcceptWork> {
        self.classic_async_accept_front()?;
        match self.pending_port_deliveries.pop_front()? {
            SelectedPortDeliveryEntry::AsyncAccept(work) => Some(work),
            _ => unreachable!(),
        }
    }

    /// Restore exact completed front after prepublication refusal.
    #[doc(hidden)]
    pub fn restore_classic_async_accept_front(&mut self, work: PreparedClassicAsyncAcceptWork) {
        assert!(self.pending_port_deliveries.len() < self.pending_port_deliveries.capacity());
        self.pending_port_deliveries
            .push_front(SelectedPortDeliveryEntry::AsyncAccept(work));
    }
}
