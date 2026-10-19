//! Current-role input lent to the original classic Port operation bank.

use crate::classic_port::{ClassicPortResource, ClassicResource};
use crate::resource::{OwnedReadHalf, PreparedSocketOutputClear, SocketInner};
use crate::socket_descriptor::{ClassicConnectSelection, ClassicReadSelection};
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::Ordering;
use std::task::{Context, Poll};
use tokio::sync::{OwnedMutexGuard, futures::OwnedNotified};

type HalfLoan = Pin<Box<dyn Future<Output = OwnedMutexGuard<Option<OwnedReadHalf>>> + Send>>;
type Notification = Pin<Box<OwnedNotified>>;
type PassiveFraming = Pin<Box<dyn Future<Output = OwnedMutexGuard<Vec<u8>>> + Send>>;
type ActivePublication = Pin<Box<dyn Future<Output = (Vec<u8>, bool)> + Send>>;

/// A short loan of the original input buffer, not a selected timeout effect.
#[doc(hidden)]
pub struct ClassicTcpTimeoutBuffer(OwnedMutexGuard<Vec<u8>>);

/// Validated CONNECT operands for the original single-token bank.
#[doc(hidden)]
pub struct ClassicTcpConnectRequest {
    address: socket2::SockAddr,
    timeout: Option<u64>,
}

impl ClassicTcpConnectRequest {
    pub(crate) fn prepare(
        resource: &dreamvm_resources::Resource<crate::resource::SocketState>,
        data: &[u8],
    ) -> Result<Self, erly_symbols::Atom> {
        resource
            .with_value(|state| {
                let inner = state.inner();
                let role = inner.role.lock().expect("TCP role mutex poisoned");
                if inner.closed.load(Ordering::Acquire) {
                    return Err(erly_symbols::Atom::known("exbadport"));
                }
                match *role {
                    crate::TcpRole::Connected => return Err(erly_symbols::Atom::known("eisconn")),
                    crate::TcpRole::Connecting => return Err(erly_symbols::Atom::known("einval")),
                    _ => {}
                }
                if data.len() < 6 {
                    return Err(erly_symbols::Atom::known("einval"));
                }
                let timeout = u32::from_be_bytes([data[0], data[1], data[2], data[3]]);
                let (address, _) = crate::inet_driver_selected::linked_address(
                    &data[4..],
                    inner.socket_fd.address_family(),
                )
                .map_err(|error| {
                    erly_symbols::Atom::known(crate::classic_descriptor_control::bind_error_name(
                        error,
                    ))
                })?;
                Ok(Self {
                    address,
                    timeout: (timeout != u32::MAX).then_some(u64::from(timeout)),
                })
            })
            .map_err(|_| erly_symbols::Atom::known("closed"))?
    }

    /// The original CONNECT timer begins after its first pending syscall.
    #[must_use]
    pub fn timeout(&self) -> Option<u64> {
        self.timeout
    }
}

/// Output dispatch through the current role, independently of token origin.
#[doc(hidden)]
pub enum ClassicTcpOutputEvent {
    /// Current Connecting callback reads SO_ERROR on the current descriptor.
    Connect {
        result: std::io::Result<()>,
        completion: ClassicTcpOutputCompletion,
    },
    /// Another current role releases the original output writer.
    Writer,
}

/// Original selected-output return held through recipient publication.
#[doc(hidden)]
pub struct ClassicTcpOutputCompletion {
    selection: Option<ClassicConnectSelection>,
    clear: Option<PreparedSocketOutputClear>,
    closed: std::sync::Arc<std::sync::atomic::AtomicBool>,
    input_wake: Option<std::task::Waker>,
    read_wake: Option<std::task::Waker>,
    disposition: ClassicTcpOutputDisposition,
}

enum ClassicTcpOutputDisposition {
    Unpublished,
    Published { live: bool },
}

impl ClassicTcpOutputCompletion {
    /// Mark the original publication frontier without invoking return effects.
    /// The original IO carrier retires this receipt under its existing catch.
    ///
    /// # Panics
    /// Panics if the same publication is marked more than once.
    pub fn mark_published(&mut self, live: bool) {
        assert!(
            matches!(self.disposition, ClassicTcpOutputDisposition::Unpublished),
            "original output publication settles once"
        );
        self.disposition = ClassicTcpOutputDisposition::Published { live };
    }

    /// Settle an absent token in its original contained callback.
    pub fn activate(mut self, live: bool) {
        self.mark_published(live);
        drop(self);
    }
}

impl Drop for ClassicTcpOutputCompletion {
    fn drop(&mut self) {
        let live = matches!(
            self.disposition,
            ClassicTcpOutputDisposition::Published { live: true }
        ) && !self.closed.load(Ordering::Acquire);
        if live {
            drop(self.clear.take());
        } else if let Some(clear) = self.clear.take() {
            // An abandoned publication cannot resume its ordinary queue.
            clear.clear();
        }
        if let Some(selection) = self.selection.take() {
            // Callback withdrawal never applies to a later FDOPEN source.
            selection.release(false);
        }
        if live {
            if let Some(wake) = self.read_wake.take() {
                wake.wake();
            }
            if let Some(wake) = self.input_wake.take() {
                wake.wake();
            }
        }
    }
}

enum InputHalf {
    Acquiring {
        loan: HalfLoan,
        changed: Notification,
    },
    Waiting(Notification),
    Borrowed(OwnedMutexGuard<Option<OwnedReadHalf>>),
}

impl InputHalf {
    fn acquire(inner: &SocketInner) -> Self {
        Self::Acquiring {
            loan: Box::pin(inner.read_half.clone().lock_owned()),
            changed: Box::pin(inner.read_handoff.clone().notified_owned()),
        }
    }
}

/// One host input event; token selection and framing stay with its caller.
#[doc(hidden)]
pub enum ClassicTcpInputEvent {
    /// A newly owned accepted socket, not yet a child Port.
    Accepted(socket2::Socket),
    /// Initialized bytes in the retained input buffer, or zero for EOF.
    Bytes(usize),
    /// The current input operation failed or the original Port closed.
    Error(std::io::Error),
    /// The original active consumer processed this event, without a token.
    Active { alive: bool },
}

/// The original read half and selected event remain behind this same lender.
/// No callback, token, deadline or delivery mode is copied into it.
#[doc(hidden)]
pub struct ClassicTcpInput {
    resource: dreamvm_resources::Resource<crate::resource::SocketState>,
    runtime: tokio::runtime::Handle,
    inner: SocketInner,
    // Withdraw the selection before lending the actual half to another owner.
    selection: Option<ClassicReadSelection>,
    output_selection: Option<(ClassicConnectSelection, Option<PreparedSocketOutputClear>)>,
    half: Option<InputHalf>,
    stopped: Notification,
    rearmed: Notification,
    buffer: Vec<u8>,
    active_publication: Option<ActivePublication>,
    passive_framing: Option<PassiveFraming>,
}

impl ClassicTcpInput {
    /// Retain the same descriptor callback owner in the original operation bank.
    #[must_use]
    pub fn callback(&self) -> std::sync::Arc<crate::ClassicTcpCallback> {
        std::sync::Arc::clone(&self.inner.tcp_callback)
    }

    pub(crate) fn prepare(
        resource: dreamvm_resources::Resource<crate::resource::SocketState>,
        runtime: tokio::runtime::Handle,
    ) -> Result<Self, crate::ClassicBirthFailure> {
        let inner = resource
            .with_value(crate::resource::SocketState::clone_inner)
            .map_err(|_| crate::ClassicBirthFailure::Error(erly_symbols::Atom::known("closed")))?;
        inner.tcp_callback.bind_runtime(&runtime);
        let mut buffer = Vec::new();
        buffer.try_reserve_exact(4096).map_err(|_| {
            crate::ClassicBirthFailure::Raise(dreamvm_bif_traits::ExceptionSpec::SystemLimit)
        })?;
        let half = Some(InputHalf::acquire(&inner));
        let stopped = Box::pin(inner.shutdown.clone().notified_owned());
        let rearmed = Box::pin(inner.rearm.clone().notified_owned());
        Ok(Self {
            resource,
            runtime,
            inner,
            selection: None,
            output_selection: None,
            half,
            stopped,
            rearmed,
            buffer,
            active_publication: None,
            passive_framing: None,
        })
    }

    /// Borrow the actual runtime admitted with this original input source.
    pub fn runtime(&self) -> &tokio::runtime::Handle {
        &self.runtime
    }

    /// Read the current role from the same descriptor owner used by input.
    ///
    /// # Panics
    /// Panics if the framework role mutex is poisoned.
    #[must_use]
    pub fn current_role(&self) -> crate::TcpRole {
        *self.inner.role.lock().expect("TCP role mutex poisoned")
    }

    /// Execute the admitted CONNECT through the same descriptor selection.
    /// Returns true for an immediate success, without an asynchronous token.
    ///
    /// # Errors
    /// Retains the current-role refusal or the original connect syscall errno.
    ///
    /// # Panics
    /// Panics if the framework role or selection mutex is poisoned.
    pub fn admit_connect(
        &mut self,
        request: &ClassicTcpConnectRequest,
    ) -> Result<bool, erly_symbols::Atom> {
        let mut role = self.inner.role.lock().expect("TCP role mutex poisoned");
        if self.inner.closed.load(Ordering::Acquire) {
            return Err(erly_symbols::Atom::known("exbadport"));
        }
        if self.output_selection.is_some() {
            return Err(erly_symbols::Atom::known("einval"));
        }
        match *role {
            crate::TcpRole::Connected => return Err(erly_symbols::Atom::known("eisconn")),
            crate::TcpRole::Connecting => return Err(erly_symbols::Atom::known("einval")),
            _ => {}
        }
        let clear = PreparedSocketOutputClear::prepare(&self.inner);
        let output = self
            .inner
            .socket_fd
            .start_connect(&request.address)
            .map_err(|error| {
                erly_symbols::Atom::known(crate::classic_error::classic_error_name(&error))
            })?;
        let immediate = output.is_none();
        self.output_selection = output.map(|output| (output, Some(clear)));
        *role = if immediate {
            crate::TcpRole::Connected
        } else {
            crate::TcpRole::Connecting
        };
        let wake = if immediate && !self.is_passive() {
            self.inner.socket_fd.set_read_interest(true, false)
        } else {
            None
        };
        drop(role);
        if let Some(wake) = wake {
            wake.wake();
        }
        Ok(immediate)
    }

    /// Poll current-role output without borrowing the parked writer's half.
    /// The bank still owns the original single token and its deadline.
    ///
    /// # Panics
    /// Panics if the framework role mutex or original output receipt is invalid.
    pub fn poll_output(&mut self, cx: &mut Context<'_>) -> Poll<ClassicTcpOutputEvent> {
        let Some((output, _)) = self.output_selection.as_ref() else {
            return Poll::Pending;
        };
        let mut role = self.inner.role.lock().expect("TCP role mutex poisoned");
        if self.inner.closed.load(Ordering::Acquire) {
            return Poll::Pending;
        }
        let connecting = *role == crate::TcpRole::Connecting;
        let result = std::task::ready!(output.poll_output(cx, connecting));
        let mut wake = None;
        if connecting {
            *role = if result.is_ok() {
                crate::TcpRole::Connected
            } else {
                crate::TcpRole::Open
            };
            if result.is_ok() && !self.is_passive() {
                wake = self.inner.socket_fd.set_read_interest(true, false);
            }
        }
        let (mut output, clear) = self.output_selection.take().expect("same selected output");
        if connecting || *role != crate::TcpRole::Connected {
            output.withdraw_current();
        }
        drop(role);
        if connecting {
            // The same output borrow stays parked through the existing FIFO
            // refusal path. Only its current-FD withdrawal happens here.
            let completion = ClassicTcpOutputCompletion {
                selection: Some(output),
                clear,
                closed: self.inner.closed.clone(),
                input_wake: Some(cx.waker().clone()),
                read_wake: wake,
                disposition: ClassicTcpOutputDisposition::Unpublished,
            };
            Poll::Ready(ClassicTcpOutputEvent::Connect { result, completion })
        } else {
            drop(clear);
            output.release(false);
            Poll::Ready(ClassicTcpOutputEvent::Writer)
        }
    }

    /// Clear a prebound Connecting driver without closing its donor or role.
    /// The same alarm remains pending while the original buffer loan settles.
    /// Owned descriptor retirement remains a distinct current-owner transition.
    ///
    /// # Panics
    /// Panics if the original retained framing receipt is internally incomplete.
    pub fn poll_prebound_connect_timeout(&mut self, cx: &mut Context<'_>) -> Poll<bool> {
        if !self.inner.socket_fd.prebound() {
            return Poll::Ready(false);
        }
        if self.active_publication.is_some() {
            let _ = std::task::ready!(self.poll_active_publication(cx));
        }
        if self.passive_framing.is_none() {
            self.passive_framing = Some(Box::pin(self.inner.recv_buf.clone().lock_owned()));
        }
        let mut buffered = std::task::ready!(
            self.passive_framing
                .as_mut()
                .expect("original input buffer loan")
                .as_mut()
                .poll(cx)
        );
        self.passive_framing = None;
        buffered.clear();
        drop(buffered);
        let role = self.inner.role.lock().expect("TCP role mutex poisoned");
        if *role != crate::TcpRole::Connecting {
            return Poll::Ready(false);
        }
        let read_wake = self.inner.socket_fd.set_read_interest(false, false);
        let clear = if let Some((output, clear)) = self.output_selection.as_mut() {
            output.withdraw_current();
            clear.take()
        } else {
            None
        };
        drop(role);
        // History precedes role/selection at ordinary output admission. Never
        // reverse that order while clearing the accepted queue.
        if let Some(clear) = clear {
            clear.clear();
        }
        if let Some(wake) = read_wake {
            wake.wake();
        }
        Poll::Ready(true)
    }

    /// Lend current input before selecting a potentially closing send timer.
    /// Pending publication and the original buffer loan keep the same wake.
    ///
    /// # Panics
    /// Panics if the original framing loan is internally missing after admission.
    pub fn poll_send_timeout_buffer(
        &mut self,
        cx: &mut Context<'_>,
    ) -> Poll<Option<ClassicTcpTimeoutBuffer>> {
        if !self.inner.tcp_callback.send_timer_at_head()
            || !crate::resource::send_timeout_closes(&self.inner)
        {
            return Poll::Ready(None);
        }
        if self.active_publication.is_some() {
            return Poll::Pending;
        }
        if self.passive_framing.is_none() {
            self.passive_framing = Some(Box::pin(self.inner.recv_buf.clone().lock_owned()));
        }
        let buffered = std::task::ready!(
            self.passive_framing
                .as_mut()
                .expect("original timeout input loan")
                .as_mut()
                .poll(cx)
        );
        self.passive_framing = None;
        Poll::Ready(Some(ClassicTcpTimeoutBuffer(buffered)))
    }

    /// Select a multi callback only with its current required input loan.
    /// Offruntime head retirement cannot consume a newly revealed closing Send.
    ///
    /// # Panics
    /// Panics if the original role or callback mutex is poisoned.
    pub fn poll_multi_timeout(
        &self,
        cx: &mut Context<'_>,
        buffered: Option<&ClassicTcpTimeoutBuffer>,
    ) -> Poll<Option<crate::ClassicTcpTimeout>> {
        let send_ready = buffered.is_some() || !crate::resource::send_timeout_closes(&self.inner);
        let role = self.inner.role.lock().expect("TCP role mutex poisoned");
        if !matches!(
            *role,
            crate::TcpRole::Connected | crate::TcpRole::MultiAccepting
        ) {
            return Poll::Pending;
        }
        let selected = self.inner.tcp_callback.poll_multi(cx, send_ready);
        drop(role);
        match selected {
            Poll::Ready(crate::classic_tcp_callback::ClassicTcpMultiPoll::Expired(timeout)) => {
                Poll::Ready(timeout)
            }
            Poll::Ready(crate::classic_tcp_callback::ClassicTcpMultiPoll::InputRequired(wake)) => {
                if let Some(wake) = wake {
                    wake.wake();
                }
                Poll::Pending
            }
            Poll::Pending => Poll::Pending,
        }
    }

    /// Commit the actual selected busy-send timeout before publishing effects.
    ///
    /// # Panics
    /// Panics if current timeout-close has no original prepared buffer loan.
    pub fn prepare_send_timeout(
        &mut self,
        timeout: crate::ClassicTcpSendTimeout,
        buffered: Option<ClassicTcpTimeoutBuffer>,
    ) -> crate::ClassicTcpSendTimeoutCompletion {
        let completion = crate::resource::prepare_send_timeout(
            &self.inner,
            timeout,
            buffered.map(|buffer| buffer.0),
        );
        if completion.cleared_input() {
            self.buffer.clear();
        }
        completion
    }

    /// Observe the current framing budget under the original socket owner.
    #[must_use]
    pub fn is_passive(&self) -> bool {
        self.inner.active_budget.load(Ordering::SeqCst) == 0
    }

    /// Commit ACCEPT selection after its original request admission succeeds.
    /// The returned previous role determines the original single/multi timer
    /// transition; it is not a separate copy of the current role.
    ///
    /// # Errors
    /// Returns `einval` when the original descriptor no longer accepts.
    ///
    /// # Panics
    /// Panics if the framework role mutex is poisoned.
    pub fn admit_accept(&mut self) -> Result<crate::TcpRole, erly_symbols::Atom> {
        let mut role = self.inner.role.lock().expect("TCP role mutex poisoned");
        if self.inner.closed.load(Ordering::Acquire) {
            return Err(erly_symbols::Atom::known("einval"));
        }
        let previous = *role;
        *role = match previous {
            crate::TcpRole::Listening => crate::TcpRole::Accepting,
            crate::TcpRole::Accepting | crate::TcpRole::MultiAccepting => {
                crate::TcpRole::MultiAccepting
            }
            _ => return Err(erly_symbols::Atom::known("einval")),
        };
        if previous == crate::TcpRole::Listening {
            // A new Listening request performs its own synchronous first
            // attempt. It must not inherit an earlier retired input wait.
            self.selection = None;
            self.selection = Some(self.inner.socket_fd.begin_receive());
        }
        Ok(previous)
    }

    /// Retire successful listener input under its original request list.
    ///
    /// # Panics
    /// Panics if the framework role mutex is poisoned.
    pub fn finish_accept(&mut self, has_multi_accepts: bool) {
        let mut role = self.inner.role.lock().expect("TCP role mutex poisoned");
        if *role == crate::TcpRole::Accepting
            || *role == crate::TcpRole::MultiAccepting && !has_multi_accepts
        {
            *role = crate::TcpRole::Listening;
            self.selection = None;
        }
    }

    /// Admit the original RECV first attempt under this sole input owner.
    pub fn admit_receive(&mut self) {
        drop(self.selection.take());
        self.selection = Some(self.inner.socket_fd.begin_receive());
    }

    /// The last original multi timer restores LISTENING even after FDOPEN.
    ///
    /// # Panics
    /// Panics if the framework role mutex is poisoned.
    pub fn finish_last_multi_timeout(&mut self) {
        *self.inner.role.lock().expect("TCP role mutex poisoned") = crate::TcpRole::Listening;
        self.selection = None;
    }

    /// Poll the original read half once using its current descriptor role.
    /// Retain this same lender after a ready event if input remains selected.
    ///
    /// # Panics
    /// Panics if the original read-half loan is internally incomplete.
    pub fn poll_input(
        &mut self,
        cx: &mut Context<'_>,
        request_length: Option<usize>,
    ) -> Poll<ClassicTcpInputEvent> {
        self.poll_input_event(cx, None, request_length)
    }

    /// Watch the terminal state and selection wakes without reading.
    ///
    /// A passive connected socket reads only for an outstanding RECV, as in
    /// OTP. A read selection left on a replaced descriptor must not consume
    /// bytes the next receive, or a restored descriptor, still owns.
    pub fn poll_idle_input(&mut self, cx: &mut Context<'_>) -> Poll<ClassicTcpInputEvent> {
        self.poll_descriptor_input(cx, None, true)
    }

    /// Whether the original active publication still owns the input buffer.
    pub fn active_publication_pending(&self) -> bool {
        self.active_publication.is_some()
    }

    /// Finish the same physical bytes after a pending buffer loan changes mode.
    /// This does not perform another descriptor attempt or select another token.
    pub fn poll_retained_bytes(
        &mut self,
        cx: &mut Context<'_>,
        bytes: usize,
    ) -> Poll<ClassicTcpInputEvent> {
        drop(self.passive_framing.take());
        self.poll_input_event(cx, Some(ClassicTcpInputEvent::Bytes(bytes)), None)
    }

    fn poll_input_event(
        &mut self,
        cx: &mut Context<'_>,
        completed: Option<ClassicTcpInputEvent>,
        request_length: Option<usize>,
    ) -> Poll<ClassicTcpInputEvent> {
        if self.active_publication.is_none() {
            let event = match completed {
                Some(event) => event,
                None => std::task::ready!(self.poll_descriptor_input(cx, request_length, false)),
            };
            if self.current_role() != crate::TcpRole::Connected
                || self.inner.active_budget.load(Ordering::SeqCst) == 0
            {
                return Poll::Ready(event);
            }
            let result = match event {
                ClassicTcpInputEvent::Bytes(length) => Ok(length),
                ClassicTcpInputEvent::Error(error) => Err(error),
                event => return Poll::Ready(event),
            };
            let route = match self.resource.with_value(|state| state.classic_delivery()) {
                Ok(Some(route)) => route,
                _ => {
                    return Poll::Ready(ClassicTcpInputEvent::Error(std::io::Error::other(
                        "classic active input lacks its original delivery route",
                    )));
                }
            };
            let mut buffer = std::mem::take(&mut self.buffer);
            let inner = self.inner.clone();
            let had_bytes = result.as_ref().is_ok_and(|bytes| *bytes != 0);
            self.active_publication = Some(Box::pin(async move {
                let alive =
                    crate::resource::publish_classic_active_input(&inner, &buffer, result, &route)
                        .await;
                if had_bytes && inner.recv_buf.lock().await.is_empty() {
                    buffer.clear();
                }
                (buffer, alive)
            }));
        }
        self.poll_active_publication(cx)
    }

    /// Settle a successful callback's buffered trigger without reading the fd.
    pub fn poll_buffered_input(&mut self, cx: &mut Context<'_>) -> Poll<ClassicTcpInputEvent> {
        drop(self.passive_framing.take());
        if self.active_publication.is_none() {
            let route = match self.resource.with_value(|state| state.classic_delivery()) {
                Ok(Some(route)) => route,
                _ => {
                    return Poll::Ready(ClassicTcpInputEvent::Error(std::io::Error::other(
                        "classic buffered input lacks its original delivery route",
                    )));
                }
            };
            let inner = self.inner.clone();
            let mut buffer = std::mem::take(&mut self.buffer);
            self.active_publication = Some(Box::pin(async move {
                let had_bytes = !inner.recv_buf.lock().await.is_empty();
                let alive = crate::resource::publish_classic_buffered_input(&inner, &route).await;
                if had_bytes && inner.recv_buf.lock().await.is_empty() {
                    buffer.clear();
                }
                (buffer, alive)
            }));
        }
        self.poll_active_publication(cx)
    }

    fn poll_active_publication(&mut self, cx: &mut Context<'_>) -> Poll<ClassicTcpInputEvent> {
        let (buffer, alive) = std::task::ready!(
            self.active_publication
                .as_mut()
                .expect("original active publication")
                .as_mut()
                .poll(cx)
        );
        self.buffer = buffer;
        self.active_publication = None;
        if self.inner.active_budget.load(Ordering::SeqCst) == 0
            && let Some(wake) = self.inner.socket_fd.set_read_interest(false, false)
        {
            wake.wake();
        }
        Poll::Ready(ClassicTcpInputEvent::Active { alive })
    }

    fn poll_descriptor_input(
        &mut self,
        cx: &mut Context<'_>,
        request_length: Option<usize>,
        observe_only: bool,
    ) -> Poll<ClassicTcpInputEvent> {
        loop {
            // Register before checking durable terminal state. A close between
            // polls cannot strand a read-half handoff or a selected input wait.
            let stopped = self.stopped.as_mut().poll(cx);
            let terminal = if request_length.is_some() {
                self.inner.preflight_current_input()
            } else {
                self.inner.peek_current_input()
            };
            if let Err(error) = terminal {
                return Poll::Ready(ClassicTcpInputEvent::Error(error));
            }
            if stopped.is_ready() {
                self.stopped = Box::pin(self.inner.shutdown.clone().notified_owned());
                continue;
            }
            break;
        }
        if self.rearmed.as_mut().poll(cx).is_ready() {
            self.rearmed = Box::pin(self.inner.rearm.clone().notified_owned());
            // A replacement notification is registered before inspecting the
            // same durable selection. No idle/Open poll selects a descriptor.
            let _ = self.rearmed.as_mut().poll(cx);
        }
        if observe_only || !self.inner.socket_fd.has_selected_read() {
            return Poll::Pending;
        }
        loop {
            match self.half.take().expect("original read-half loan") {
                InputHalf::Acquiring {
                    mut loan,
                    mut changed,
                } => {
                    let handed_off = changed.as_mut().poll(cx);
                    match loan.as_mut().poll(cx) {
                        Poll::Pending => {
                            self.half = Some(InputHalf::Acquiring { loan, changed });
                            return Poll::Pending;
                        }
                        Poll::Ready(guard) if guard.is_some() => {
                            self.half = Some(InputHalf::Borrowed(guard));
                        }
                        Poll::Ready(guard) => {
                            drop(guard);
                            self.half = Some(if handed_off.is_ready() {
                                InputHalf::acquire(&self.inner)
                            } else {
                                InputHalf::Waiting(changed)
                            });
                        }
                    }
                }
                InputHalf::Waiting(mut changed) => match changed.as_mut().poll(cx) {
                    Poll::Pending => {
                        self.half = Some(InputHalf::Waiting(changed));
                        return Poll::Pending;
                    }
                    Poll::Ready(()) => self.half = Some(InputHalf::acquire(&self.inner)),
                },
                InputHalf::Borrowed(guard) => {
                    self.half = Some(InputHalf::Borrowed(guard));
                    if self.selection.is_none() {
                        self.selection = Some(self.inner.socket_fd.retain_current_input());
                    }
                    let extent = match std::task::ready!(self.poll_read_extent(cx, request_length))
                    {
                        Ok(extent) => extent,
                        Err(error) => return Poll::Ready(ClassicTcpInputEvent::Error(error)),
                    };
                    let Some(InputHalf::Borrowed(guard)) = self.half.as_mut() else {
                        unreachable!("same original read-half loan");
                    };
                    let half = guard.as_mut().expect("qualified original read half");
                    let result = half.poll_current_input(cx, &mut self.buffer[..extent]);
                    return result.map(|result| match result {
                        Ok(ClassicTcpInputEvent::Bytes(0)) if self.is_passive() => {
                            ClassicTcpInputEvent::Error(crate::resource::finish_classic_input_eof(
                                &self.inner,
                            ))
                        }
                        Ok(event) => event,
                        Err(error) => {
                            // An active socket's error settles once, with active
                            // delivery, in `publish_active_input`.
                            let error = if self.current_role() == crate::TcpRole::Connected
                                && self.is_passive()
                            {
                                crate::resource::finish_classic_input_error(&self.inner, error)
                            } else {
                                error
                            };
                            ClassicTcpInputEvent::Error(error)
                        }
                    });
                }
            }
        }
    }

    // Called only after acquiring the original half. The existing framing
    // loan supplies remaining request bytes without reversing half->buffer.
    fn poll_read_extent(
        &mut self,
        cx: &mut Context<'_>,
        request_length: Option<usize>,
    ) -> Poll<std::io::Result<usize>> {
        if self.current_role() != crate::TcpRole::Connected {
            return Poll::Ready(Ok(self.buffer.len()));
        }
        let request = request_length.filter(|length| self.is_passive() && *length != 0);
        if request.is_none() {
            // A mode change must release an unconsumed passive lock waiter
            // before the same active publication borrows the buffer.
            drop(self.passive_framing.take());
        }
        let remaining = if let Some(length) = request {
            if self.passive_framing.is_none() {
                self.passive_framing = Some(Box::pin(self.inner.recv_buf.clone().lock_owned()));
            }
            let buffered = std::task::ready!(
                self.passive_framing
                    .as_mut()
                    .expect("original buffer loan")
                    .as_mut()
                    .poll(cx)
            );
            self.passive_framing = None;
            let remaining = length.saturating_sub(buffered.len());
            drop(buffered);
            if remaining == 0 {
                // Existing buffered data became complete before this syscall.
                // Revisit the same bank framing pass without inventing EOF.
                cx.waker().wake_by_ref();
                return Poll::Pending;
            }
            Some(remaining)
        } else {
            None
        };
        let size = if self.buffer.is_empty() {
            match request {
                Some(length) => length,
                None => match self.resource.with_value(|state| {
                    state
                        .soft_opts
                        .lock()
                        .expect("soft_opts mutex poisoned")
                        .buffer as usize
                }) {
                    Ok(size) => size.max(1),
                    Err(_) => return Poll::Ready(Err(crate::resource::socket_closed_error())),
                },
            }
        } else {
            // tcp_recv retains its original allocation through EAGAIN and
            // incomplete frames. Only a positive RECV may expand that extent.
            self.buffer.len().max(request.unwrap_or(0))
        };
        if size > self.buffer.len() {
            if self
                .buffer
                .try_reserve_exact(size - self.buffer.len())
                .is_err()
            {
                return Poll::Ready(Err(std::io::Error::from_raw_os_error(libc::ENOMEM)));
            }
            self.buffer.resize(size, 0);
        }
        Poll::Ready(Ok(remaining.unwrap_or(self.buffer.len())))
    }

    /// Whether the original operation still awaits its first descriptor attempt.
    #[must_use]
    pub fn admission_pending(&self) -> bool {
        self.selection.is_none() || self.inner.socket_fd.read_admission_pending()
    }

    /// Frame the same completed bytes, or inspect its original buffered tail.
    /// Pending framing retains the exact input buffer and never rereads it.
    ///
    /// # Panics
    /// Panics if the original retained framing receipt is internally incomplete.
    pub fn poll_passive_result(
        &mut self,
        cx: &mut Context<'_>,
        bytes: Option<usize>,
        length: Option<usize>,
    ) -> Poll<Option<crate::ClassicTcpRecvResult>> {
        if length.is_some()
            && (self.inner.closed.load(Ordering::Acquire) || self.inner.read_is_terminal())
            && let Err(error) = self.inner.preflight_current_input()
        {
            return Poll::Ready(Some(self.passive_error(error)));
        }
        if self.passive_framing.is_none() {
            self.passive_framing = Some(Box::pin(self.inner.recv_buf.clone().lock_owned()));
        }
        let mut buffered = std::task::ready!(
            self.passive_framing
                .as_mut()
                .expect("same passive framing")
                .as_mut()
                .poll(cx)
        );
        self.passive_framing = None;
        let result = crate::tcp::classic_tcp_passive_input(
            &self.inner,
            &mut buffered,
            &self.buffer[..bytes.unwrap_or(0)],
            length,
        );
        if result.is_some() && buffered.is_empty() {
            self.buffer.clear();
        }
        Poll::Ready(result)
    }

    /// Finish the original passive input without changing exception identity.
    pub fn passive_error(&mut self, error: std::io::Error) -> crate::ClassicTcpRecvResult {
        crate::ClassicTcpRecvResult::input_error(&self.inner, error)
    }

    /// Withdraw this original receive selection after its terminal is chosen.
    pub fn finish_receive(&mut self) {
        drop(self.passive_framing.take());
        drop(self.selection.take());
    }

    /// Borrow only initialized bytes reported by this owner's last input.
    ///
    /// # Panics
    /// Panics if `length` exceeds the retained input buffer.
    #[must_use]
    pub fn bytes(&self, length: usize) -> &[u8] {
        &self.buffer[..length]
    }
}

impl ClassicPortResource {
    /// Lend one input source from this exact original TCP allocation.
    /// Its bank must exclude a second input lender before construction.
    ///
    /// Returns None for a non-TCP original resource.
    ///
    /// # Errors
    /// Returns Error(closed) for inaccessible backing and raises SystemLimit
    /// only when the original input buffer cannot be reserved.
    ///
    /// # Panics
    /// Panics if a TCP caller omits its original admitted host runtime.
    #[doc(hidden)]
    pub fn prepare_current_tcp_input(
        &self,
        runtime: Option<tokio::runtime::Handle>,
    ) -> Result<Option<ClassicTcpInput>, crate::ClassicBirthFailure> {
        let ClassicResource::Connected(resource) = self.original_resource() else {
            return Ok(None);
        };
        let inner = resource
            .with_value(|state| state.clone_inner())
            .map_err(|_| crate::ClassicBirthFailure::Error(erly_symbols::Atom::known("closed")))?;
        if inner.closed.load(Ordering::Acquire) {
            return Err(crate::ClassicBirthFailure::Error(
                erly_symbols::Atom::known("closed"),
            ));
        }
        let runtime = runtime.expect("original TCP preparation retains its admitted runtime");
        ClassicTcpInput::prepare(resource.clone(), runtime).map(Some)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::resource::{AcceptedStream, SocketState, TcpRole};
    use crate::socket_descriptor::{ClassicSocket, Nonowning};
    use std::io::Write;
    use std::os::fd::AsRawFd;
    use std::sync::Arc;
    use std::time::Duration;

    async fn input(source: &mut ClassicTcpInput) -> ClassicTcpInputEvent {
        tokio::time::timeout(
            Duration::from_secs(3),
            std::future::poll_fn(|cx| source.poll_input(cx, None)),
        )
        .await
        .unwrap()
    }

    fn receive_source(
        buffer: u32,
    ) -> (
        dreamvm_resources::Resource<SocketState>,
        ClassicTcpInput,
        tokio::net::UnixStream,
    ) {
        let (socket, peer) = tokio::net::UnixStream::pair().unwrap();
        let state = SocketState::new(
            AcceptedStream::Unix(socket),
            None,
            Arc::new(dreamvm_resources::io_accounting::IoAccounting::new()),
        )
        .unwrap();
        state.update_soft_opts(|options| options.buffer = buffer);
        let resource = dreamvm_resources::Resource::new_unregistered(state);
        let source =
            ClassicTcpInput::prepare(resource.clone(), tokio::runtime::Handle::current()).unwrap();
        (resource, source, peer)
    }

    async fn consume(source: &mut ClassicTcpInput, count: usize, length: usize) {
        tokio::time::timeout(
            Duration::from_secs(3),
            std::future::poll_fn(|cx| source.poll_passive_result(cx, Some(count), Some(length))),
        )
        .await
        .unwrap()
        .expect("original frame completes");
        assert!(
            source.buffer.is_empty(),
            "completed frame retires effective allocation"
        );
        source.finish_receive();
    }

    #[tokio::test]
    async fn configured_buffer_is_captured_per_input_allocation() {
        use tokio::io::AsyncWriteExt;
        let (resource, mut source, mut peer) = receive_source(16384);
        source.admit_receive();
        assert!(
            std::future::poll_fn(|cx| Poll::Ready(source.poll_input(cx, None).is_pending())).await
        );
        assert_eq!(source.buffer.len(), 16384);
        resource
            .with_value(|state| state.update_soft_opts(|options| options.buffer = 1024))
            .unwrap();
        tokio::time::timeout(Duration::from_secs(3), peer.write_all(&[7; 8192]))
            .await
            .unwrap()
            .unwrap();
        let ClassicTcpInputEvent::Bytes(count) = input(&mut source).await else {
            panic!("original physical input");
        };
        assert_eq!(count, 8192, "EAGAIN retains the original buffer extent");
        assert!(source.bytes(count).iter().all(|byte| *byte == 7));
        consume(&mut source, count, 0).await;
        source.admit_receive();
        tokio::time::timeout(Duration::from_secs(3), peer.write_all(&[8; 2048]))
            .await
            .unwrap()
            .unwrap();
        let ClassicTcpInputEvent::Bytes(count) = input(&mut source).await else {
            panic!("next physical input");
        };
        assert_eq!(count, 1024, "next allocation uses the current option");
        consume(&mut source, count, 0).await;
    }

    #[tokio::test]
    async fn positive_request_extent_overrides_buffer_without_reading_ahead() {
        use tokio::io::AsyncWriteExt;
        let (_, mut source, mut peer) = receive_source(1024);
        source.admit_receive();
        tokio::time::timeout(Duration::from_secs(3), peer.write_all(&[9; 8704]))
            .await
            .unwrap()
            .unwrap();
        let ClassicTcpInputEvent::Bytes(count) = tokio::time::timeout(
            Duration::from_secs(3),
            std::future::poll_fn(|cx| source.poll_input(cx, Some(8192))),
        )
        .await
        .unwrap() else {
            panic!("requested physical input");
        };
        assert_eq!(count, 8192, "request length takes precedence over buffer");
        consume(&mut source, count, 8192).await;
        source.admit_receive();
        let ClassicTcpInputEvent::Bytes(count) = input(&mut source).await else {
            panic!("remaining physical input");
        };
        assert_eq!(
            count, 512,
            "the original request leaves later bytes in the kernel"
        );
        assert!(source.bytes(count).iter().all(|byte| *byte == 9));
        consume(&mut source, count, 0).await;
    }

    #[tokio::test]
    async fn connect_uses_original_selection_while_writer_half_remains_borrowed() {
        use tokio::io::AsyncWrite;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let opened = socket2::Socket::new(
            socket2::Domain::IPV4,
            socket2::Type::STREAM,
            Some(socket2::Protocol::TCP),
        )
        .unwrap();
        let descriptor = opened.as_raw_fd();
        let socket = ClassicSocket::try_owned_open(opened)
            .map_err(|(_, error)| error)
            .unwrap();
        let state = SocketState::new_with_role(
            AcceptedStream::External(socket),
            None,
            Arc::new(dreamvm_resources::io_accounting::IoAccounting::new()),
            TcpRole::Open,
        )
        .unwrap();
        let inner = state.clone_inner();
        let resource = dreamvm_resources::Resource::new_unregistered(state);
        let mut source =
            ClassicTcpInput::prepare(resource.clone(), tokio::runtime::Handle::current()).unwrap();
        let mut original_writer = inner.write_half.lock().await;
        let mut data = 1000u32.to_be_bytes().to_vec();
        data.push(1);
        data.extend_from_slice(&listener.local_addr().unwrap().port().to_be_bytes());
        data.extend_from_slice(&[127, 0, 0, 1]);
        let request = ClassicTcpConnectRequest::prepare(&resource, &data).unwrap();
        assert_eq!(request.timeout(), Some(1000));
        let immediate = source.admit_connect(&request).unwrap();
        let (mut peer, _) = tokio::time::timeout(Duration::from_secs(3), listener.accept())
            .await
            .unwrap()
            .unwrap();
        if !immediate {
            let event = tokio::time::timeout(
                Duration::from_secs(3),
                std::future::poll_fn(|cx| source.poll_output(cx)),
            )
            .await
            .unwrap();
            let ClassicTcpOutputEvent::Connect { result, completion } = event else {
                panic!("original CONNECT callback")
            };
            result.unwrap();
            let half = original_writer.as_mut().unwrap();
            assert!(
                std::future::poll_fn(|cx| Poll::Ready(
                    Pin::new(&mut *half).poll_write(cx, b"x").is_pending(),
                ))
                .await,
                "logical success must retain the original parked writer until publication"
            );
            completion.activate(true);
            assert_eq!(
                tokio::time::timeout(
                    Duration::from_secs(3),
                    std::future::poll_fn(|cx| Pin::new(&mut *half).poll_write(cx, b"x"))
                )
                .await
                .unwrap()
                .unwrap(),
                1
            );
            use tokio::io::AsyncReadExt;
            let mut byte = [0];
            tokio::time::timeout(Duration::from_secs(3), peer.read_exact(&mut byte))
                .await
                .unwrap()
                .unwrap();
            assert_eq!(&byte, b"x");
        }
        assert_eq!(source.current_role(), TcpRole::Connected);
        assert_eq!(inner.socket_fd.as_raw_fd(), descriptor);
    }

    #[tokio::test]
    async fn original_selection_survives_role_change_and_ready_input() {
        let old = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let destination = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let donor = std::net::TcpStream::connect(destination.local_addr().unwrap()).unwrap();
        let (mut peer, _) = destination.accept().unwrap();
        let socket = ClassicSocket::new(old.as_raw_fd(), (1, 1)).unwrap();
        let state = SocketState::new_with_role(
            AcceptedStream::External(socket.clone()),
            None,
            Arc::new(dreamvm_resources::io_accounting::IoAccounting::new()),
            TcpRole::Listening,
        )
        .unwrap();
        let inner = state.clone_inner();
        let mut source = ClassicTcpInput::prepare(
            dreamvm_resources::Resource::new_unregistered(state),
            tokio::runtime::Handle::current(),
        )
        .unwrap();
        assert_eq!(source.admit_accept().unwrap(), TcpRole::Listening);
        assert_eq!(source.current_role(), TcpRole::Accepting);
        assert!(source.admission_pending());
        assert!(
            std::future::poll_fn(|cx| Poll::Ready(source.poll_input(cx, None).is_pending())).await
        );
        assert!(!source.admission_pending());
        {
            let mut role = inner.role.lock().unwrap();
            socket.replace(donor.as_raw_fd(), (1, 1)).unwrap();
            *role = TcpRole::Connected;
        }
        let observation = tokio::io::unix::AsyncFd::with_interest(
            Nonowning(donor.as_raw_fd()),
            tokio::io::Interest::READABLE,
        )
        .unwrap();
        peer.write_all(b"first").unwrap();
        let mut readable = tokio::time::timeout(Duration::from_secs(3), observation.readable())
            .await
            .unwrap()
            .unwrap();
        assert!(
            tokio::time::timeout(
                Duration::from_millis(100),
                std::future::poll_fn(|cx| source.poll_input(cx, None))
            )
            .await
            .is_err()
        );
        let first_client = std::net::TcpStream::connect(old.local_addr().unwrap()).unwrap();
        let ClassicTcpInputEvent::Bytes(length) = input(&mut source).await else {
            panic!("old readiness must read the current connected descriptor");
        };
        assert_eq!(source.bytes(length), b"first");
        // Drain the original listener's readiness without consuming donor data.
        let (first_child, _) = old.accept().unwrap();
        readable.clear_ready();
        drop(readable);
        peer.write_all(b"second").unwrap();
        let _readable = tokio::time::timeout(Duration::from_secs(3), observation.readable())
            .await
            .unwrap()
            .unwrap();
        assert!(
            tokio::time::timeout(
                Duration::from_millis(100),
                std::future::poll_fn(|cx| source.poll_input(cx, None))
            )
            .await
            .is_err()
        );
        let second_client = std::net::TcpStream::connect(old.local_addr().unwrap()).unwrap();
        let ClassicTcpInputEvent::Bytes(length) = input(&mut source).await else {
            panic!("successful input must retain its original selected event");
        };
        assert_eq!(source.bytes(length), b"second");
        drop(source);
        drop((second_client, first_child, first_client));
    }

    #[tokio::test]
    async fn close_releases_original_input_before_and_after_selection() {
        for phase in 0..3 {
            let old = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let socket = ClassicSocket::new(old.as_raw_fd(), (1, 1)).unwrap();
            let state = SocketState::new_with_role(
                AcceptedStream::External(socket),
                None,
                Arc::new(dreamvm_resources::io_accounting::IoAccounting::new()),
                TcpRole::Listening,
            )
            .unwrap();
            let inner = state.clone_inner();
            let loan = if phase == 1 {
                Some(inner.read_half.clone().lock_owned().await)
            } else {
                None
            };
            let mut source = ClassicTcpInput::prepare(
                dreamvm_resources::Resource::new_unregistered(state),
                tokio::runtime::Handle::current(),
            )
            .unwrap();
            assert_eq!(source.admit_accept().unwrap(), TcpRole::Listening);
            if phase != 0 {
                assert!(
                    std::future::poll_fn(|cx| {
                        Poll::Ready(source.poll_input(cx, None).is_pending())
                    })
                    .await
                );
                assert_eq!(source.admission_pending(), phase == 1);
            }
            crate::resource::socket_close(&inner);
            let ClassicTcpInputEvent::Error(error) = input(&mut source).await else {
                panic!("close must complete the original input in phase {phase}");
            };
            assert_eq!(error.kind(), std::io::ErrorKind::UnexpectedEof);
            drop(source);
            drop(loan);
        }
    }
}
