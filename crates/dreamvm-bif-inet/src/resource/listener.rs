//! Listener cells, accept membership and listener state.

use super::*;

// ---------------------------------------------------------------------------
// ListenerState
// ---------------------------------------------------------------------------

/// The live-listener cell: a [`ListenerKind`] behind a `std::sync::Mutex`
/// so that `listener_close` can take it synchronously (no `.await`) while
/// `listener_accept` can clone the inner `Arc` under a brief lock, drop the
/// lock, and then await `accept()` on the cloned reference.
///
/// Wrapping an `Arc<...Listener>` (rather than the listener directly) means
/// `listener_accept` never has to hold the std mutex across an async call:
/// it clones the `Arc`, releases the mutex, and drives `accept` on the clone.
///
/// That clone is also why the cell carries `closed`. An accept parked on the
/// cloned `Arc` keeps the listening descriptor open on its own, so emptying the
/// cell does not end it: without a wakeup, `gen_tcp:close/1` on a listen socket
/// leaves every `gen_tcp:accept/1` blocked in another process parked forever,
/// where OTP returns `{error, closed}` to each of them. [`SocketInner`] carries
/// the same signal for the connected-socket read path and for the same reason.
pub(crate) struct ListenerShared {
    /// The live descriptor; `None` once the listener has been closed.
    state: std::sync::Mutex<ListenerDescriptorState>,
    /// Wakes every accept parked on this listener when it is closed.
    closed: tokio::sync::Notify,
}

pub(super) struct ListenerDescriptorState {
    kind: Option<ListenerKind>,
    pending_accepts: usize,
    multi_accepting: bool,
}

pub(super) struct ListenerAcceptMembership<'a> {
    cell: &'a ListenerShared,
    admitted: bool,
}

impl ListenerAcceptMembership<'_> {
    fn admit(&mut self) {
        if self.admitted {
            return;
        }
        let mut state = self
            .cell
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if state.kind.is_none() {
            return;
        }
        state.pending_accepts = state
            .pending_accepts
            .checked_add(1)
            .expect("pending accepts are bounded by admitted operations");
        if state.pending_accepts > 1 {
            state.multi_accepting = true;
        }
        self.admitted = true;
    }
}

impl Drop for ListenerAcceptMembership<'_> {
    fn drop(&mut self) {
        if !self.admitted {
            return;
        }
        let mut state = self
            .cell
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.pending_accepts -= 1;
        if state.pending_accepts == 0 {
            state.multi_accepting = false;
        }
    }
}

impl ListenerShared {
    /// Clone the live descriptor out from under the mutex, or `None` if the
    /// listener has been closed. Never held across an `.await`.
    pub(crate) fn kind(&self) -> Option<ListenerKind> {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .kind
            .clone()
    }
}

impl ListenerShared {
    pub(crate) fn descriptor_status(&self) -> u32 {
        let state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if state.kind.is_none() {
            return 0;
        }
        1 | 8
            | if state.pending_accepts == 0 {
                0
            } else if state.multi_accepting {
                32 | 256
            } else {
                32
            }
    }
}

pub(crate) type ListenerCell = Arc<ListenerShared>;

/// Resource state for a bound-and-listening TCP socket.
///
/// The inner `TcpListener` is wrapped in a `ListenerCell` so that BIF callers
/// can clone the cell from within `Resource::with_value` and then drive async
/// or sync operations outside the closure boundary.
///
/// Closing a `ListenerState` resource drops the `Arc<TcpListener>` in the
/// cell, which closes the OS file descriptor when the last clone releases.
///
/// OTP: `gen_tcp:listen/2` returns an opaque socket handle.
/// `lib/kernel/src/gen_tcp.erl:listen/2`
pub struct ListenerState {
    port_activity: Option<dreamvm_resources::port_profile::PortActivitySource>,
    /// Shared, synchronously-lockable listener cell.
    inner: ListenerCell,
    /// The local address the listener is bound to, captured at construction.
    local_addr: Endpoint,
    /// The owning process pid -- initially the process that called
    /// `gen_tcp:listen/2`, updated by `controlling_process/2`.
    ///
    /// Recorded so the owner-EOL sweep (`close_owned_sockets_for_owner`) can
    /// release the listen fd if the owning process exits without
    /// `gen_tcp:close/1`. A listen socket *is* handed off via
    /// `controlling_process/2` in practice -- OTP `ssh` opens its listen socket
    /// in a short-lived `ssh_lsocket` provider process, transfers control to the
    /// acceptor supervisor, then lets the provider exit. If the owner stayed
    /// fixed at creation, the provider's exit would reap the live listen socket
    /// out from under the acceptor (the acceptor's next `accept` sees
    /// `{error, closed}`). So the owner must move with `controlling_process/2`.
    /// Interior-mutable (mirrors `SocketState::owner`). `None` only for listeners
    /// created off a scheduler slot (unit tests), which the sweep never runs
    /// against.
    owner: std::sync::Mutex<Option<Pid>>,
    /// The `{mode, binary | list}` the listen socket was opened with.
    ///
    /// `true` == binary. OTP's `gen_tcp` default is list; a listener opened with
    /// an explicit `binary` / `{mode, binary}` records `true` here so the
    /// sockets it `accept`s inherit binary mode -- exactly as OTP does (the
    /// accepted descriptor inherits the listen socket's options). `inets`'
    /// httpd acceptor relies on this: it opens its listen socket with `binary`
    /// and reads each accepted connection as a binary without re-setting mode.
    ///
    /// The full open-time soft-option set the listen socket was created with.
    /// Every socket this listener `accept`s inherits the whole set (`{mode, _}`,
    /// `{packet, _}`, `{header, _}`, `{buffer, _}`, ...), matching OTP's
    /// accepted-descriptor option inheritance: `ranch`/`cowboy` and `inets`
    /// httpd open the listen socket with `{packet, _}` / `binary` and read each
    /// accepted connection without re-setting those options. DREAM previously
    /// inherited only `{mode, _}`, so an accepted socket under a `{packet, N}`
    /// listener stayed raw and never reassembled framed messages.
    ///
    /// Interior-mutable: `inet:setopts` on the listen socket mutates the
    /// inherited set (a later `accept` then carries the updated options), and the
    /// `buffer` recbuf-tracking is updated here on a `{recbuf, _}` setopts.
    soft_opts: std::sync::Mutex<SoftOpts>,
    /// The `{active, _}` mode accepted sockets inherit from this listen socket.
    ///
    /// `SoftOpts` deliberately does NOT carry `active` (it is not a store-only
    /// soft flag -- it drives the reader-task lifecycle), so accepted-socket
    /// active-mode inheritance is recorded here separately. Every `listen`
    /// overwrites this via `active_mode_from_listen_opts`, whose
    /// seed is `True` -- the OTP `inet` default -- so a listener opened
    /// without `{active, _}` inherits ACTIVE accepted sockets exactly like
    /// OTP, and an explicit listen-opt `{active, _}` (last one wins)
    /// overrides. The `Passive` initializer below is only the pre-listen
    /// placeholder for off-slot construction (unit tests).
    ///
    /// Interior-mutable to mirror `soft_opts`: an `inet:setopts` on the listen
    /// socket may change the active mode later `accept`s inherit.
    listen_active: std::sync::Mutex<dreamvm_resources::socket_delivery::ActiveMode>,
    /// VM-owned wire counters inherited by every accepted socket.
    io_accounting: Arc<dreamvm_resources::io_accounting::IoAccounting>,
}

impl ListenerState {
    pub(crate) fn classic_backend_module(&self) -> Option<&'static str> {
        match Some(&self.local_addr) {
            Some(Endpoint::Inet(std::net::SocketAddr::V4(_))) => Some("inet_tcp"),
            Some(Endpoint::Inet(std::net::SocketAddr::V6(_))) => Some("inet6_tcp"),
            Some(Endpoint::Unix(_)) => Some("local_tcp"),
            None => None,
        }
    }

    pub(crate) fn with_classic_activity(
        mut self,
        source: dreamvm_resources::port_profile::PortActivitySource,
    ) -> Self {
        assert!(
            self.port_activity.is_none(),
            "one classic listener receives its canonical activity source once"
        );
        self.port_activity = Some(source);
        self
    }

    pub(crate) fn classic_activity(
        &self,
    ) -> Option<&dreamvm_resources::port_profile::PortActivitySource> {
        self.port_activity.as_ref()
    }

    /// Wrap a live listen socket in `ListenerState`, recording the owning pid
    /// and the full open-time soft-option set the listen socket was created with
    /// (inherited by every socket this listener `accept`s).
    ///
    /// `local_addr` is the listener's bound endpoint (an IP `{Addr, Port}` for
    /// the inet families, or a `{local, Path}` for a Unix-domain listener),
    /// computed by the caller because a Unix listener's path is not recoverable
    /// from a `SocketAddr`. `owner` is the process that called `gen_tcp:listen/2`
    /// (captured from the scheduler slot via `async_bif::current_pid()`); `None`
    /// for off-slot construction (unit tests).
    pub(crate) fn new(
        listener: ListenerKind,
        local_addr: Endpoint,
        owner: Option<Pid>,
        soft_opts: SoftOpts,
        io_accounting: Arc<dreamvm_resources::io_accounting::IoAccounting>,
    ) -> Self {
        Self {
            port_activity: None,
            inner: Arc::new(ListenerShared {
                state: std::sync::Mutex::new(ListenerDescriptorState {
                    kind: Some(listener),
                    pending_accepts: 0,
                    multi_accepting: false,
                }),
                closed: tokio::sync::Notify::new(),
            }),
            local_addr,
            owner: std::sync::Mutex::new(owner),
            soft_opts: std::sync::Mutex::new(soft_opts),
            listen_active: std::sync::Mutex::new(
                dreamvm_resources::socket_delivery::ActiveMode::Passive,
            ),
            io_accounting,
        }
    }

    /// The `{active, _}` mode every accepted socket inherits (set at listen
    /// time via [`Self::set_listen_active`] from `active_mode_from_listen_opts`,
    /// whose seed is the OTP default `True`).
    pub(crate) fn listen_active(&self) -> dreamvm_resources::socket_delivery::ActiveMode {
        *self
            .listen_active
            .lock()
            .expect("listener listen_active mutex poisoned")
    }

    /// Record the `{active, _}` mode accepted sockets inherit (from the listen
    /// opts, or a later `inet:setopts` on the listen socket).
    pub(crate) fn set_listen_active(&self, mode: dreamvm_resources::socket_delivery::ActiveMode) {
        *self
            .listen_active
            .lock()
            .expect("listener listen_active mutex poisoned") = mode;
    }

    /// The current soft-option set every accepted socket inherits.
    pub(crate) fn soft_opts(&self) -> SoftOpts {
        self.soft_opts
            .lock()
            .expect("listener soft_opts mutex poisoned")
            .clone()
    }

    pub(crate) fn io_accounting(&self) -> Arc<dreamvm_resources::io_accounting::IoAccounting> {
        Arc::clone(&self.io_accounting)
    }

    /// Mutate the inherited soft-option set under the lock (a `setopts` on the
    /// listen socket; the change is carried by every later `accept`).
    pub(crate) fn update_soft_opts(&self, f: impl FnOnce(&mut SoftOpts)) {
        f(&mut self
            .soft_opts
            .lock()
            .expect("listener soft_opts mutex poisoned"))
    }

    /// Return the local address (bound address) of this listener.
    pub(crate) fn local_addr(&self) -> Endpoint {
        self.local_addr.clone()
    }

    /// Return the current owning process pid, if one is recorded.
    pub(crate) fn owner(&self) -> Option<Pid> {
        self.owner
            .lock()
            .expect("listener owner mutex poisoned")
            .clone()
    }

    /// Re-home the listener to a new owning process. Called by
    /// `gen_tcp:controlling_process/2` so the owner-EOL sweep follows the live
    /// controlling process rather than the original `gen_tcp:listen/2` caller.
    pub(crate) fn set_owner(&self, pid: Pid) {
        *self.owner.lock().expect("listener owner mutex poisoned") = Some(pid);
    }

    /// Read the same live descriptor used by accept and socket options.
    #[cfg(not(feature = "getopts-requested-kernel"))]
    pub(crate) fn kernel_opts(&self) -> Option<KernelOptSnapshot> {
        self.inner.kind().map(|kind| kind.kernel_opts())
    }

    #[cfg(feature = "getopts-requested-kernel")]
    pub(crate) fn requested_kernel_opts(&self, mask: KernelOptMask) -> Option<KernelOptSnapshot> {
        self.inner
            .kind()
            .map(|kind| kind.requested_kernel_opts(mask))
    }

    /// Read a raw option while retaining the exact current listener descriptor.
    pub(crate) fn raw_getopt_buffer(
        &self,
        level: i32,
        name: i32,
        bytes: Vec<u8>,
    ) -> Option<std::io::Result<Vec<u8>>> {
        self.inner.kind().map(|kind| {
            crate::raw_sockopt::raw_getsockopt_buffer_ordinal(kind.as_raw_fd(), level, name, bytes)
        })
    }

    /// Clone the inner `ListenerCell` so the caller can drive accept or close
    /// outside a `Resource::with_value` closure boundary.
    pub(crate) fn clone_inner(&self) -> ListenerCell {
        Arc::clone(&self.inner)
    }
}

/// The error a closed listener reports to an accept, in flight or not.
///
/// `UnexpectedEof` is what [`crate::classic_error::classic_error_name`] maps to the atom
/// `closed`, which is what OTP's `gen_tcp:accept/1,2` answers on a listen
/// socket that was closed under it (`prim_inet:accept` over a dead port).
pub(super) fn listener_closed_error() -> std::io::Error {
    std::io::Error::new(std::io::ErrorKind::UnexpectedEof, "listener is closed")
}

/// Drive an accept on a cloned `ListenerCell`.
///
/// Clones the inner listener `Arc` under the std mutex (brief lock), drops the
/// mutex, then awaits `accept()` on the cloned reference. The std mutex is never
/// held across an `.await`. The accepted connection is returned as an
/// [`AcceptedStream`] tagged by address family; the peer address is discarded
/// (a connected socket recovers it via `getpeername` in [`SocketState::new`]).
///
/// Races [`listener_close`] against the accept: the cloned `Arc` holds the
/// listening descriptor open independently of the cell, so emptying the cell
/// would otherwise leave this accept parked on a live fd that no BEAM process
/// can ever reach. OTP wakes every blocked acceptor with `{error, closed}`
/// instead, and `Mix.Sync.Lock` depends on exactly that: its lock holder's
/// `accept_loop` process exits when the listen socket closes, and *that exit*
/// is what closes the accepted sockets a waiting process is blocked reading.
///
/// The close signal is armed before the cell is read, so a close landing
/// between the read and the `select!` is still observed rather than missed.
///
/// OTP: `gen_tcp:accept/1,2`.
pub async fn listener_accept(cell: &ListenerCell) -> Result<AcceptedStream, std::io::Error> {
    let closed = cell.closed.notified();
    tokio::pin!(closed);
    // Register interest first: `notify_waiters` only reaches waiters already
    // registered when it runs.
    closed.as_mut().enable();

    // Briefly lock to clone the Arc; drop the guard before any await.
    let Some(kind) = cell.kind() else {
        return Err(listener_closed_error());
    };
    let mut membership = ListenerAcceptMembership {
        cell,
        admitted: false,
    };
    let already_accepting = cell
        .state
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .pending_accepts
        != 0;
    if already_accepting {
        membership.admit();
    }
    let operation = async {
        match &kind {
            ListenerKind::External(listener) => {
                let socket = listener
                    .async_io(tokio::io::Interest::READABLE, || {
                        listener.descriptor().accept()
                    })
                    .await?;
                let socket = socket2::Socket::from(socket);
                tokio::io::unix::AsyncFd::new(socket)
                    .map(|socket| AcceptedStream::Registered(Arc::new(socket)))
            }
            ListenerKind::Tcp(l) => l.accept().await.map(|(s, _)| AcceptedStream::Tcp(s)),
            ListenerKind::Registered(listener) => {
                let (socket, _) = listener
                    .async_io(tokio::io::Interest::READABLE, |listener| listener.accept())
                    .await?;
                socket.set_nonblocking(true)?;
                tokio::io::unix::AsyncFd::new(socket)
                    .map(|socket| AcceptedStream::Registered(Arc::new(socket)))
            }
            ListenerKind::Unix(l) => l.accept().await.map(|(s, _)| AcceptedStream::Unix(s)),
        }
    };
    tokio::pin!(operation);
    // Like inet_drv ACCEPT, an immediately completed first accept never
    // installs pending membership. Multi-accept mode persists until empty.
    let accepted = std::future::poll_fn(|cx| {
        let result = std::future::Future::poll(operation.as_mut(), cx);
        if result.is_pending() {
            membership.admit();
        }
        result
    });
    tokio::select! {
        accepted = accepted => accepted,
        () = &mut closed => Err(listener_closed_error()),
    }
}

/// Close a listener synchronously via a cloned `ListenerCell`.
///
/// Takes the `Arc<TcpListener>` out of the cell and wakes every accept parked
/// on it; when the last `Arc` clone releases, the OS listening fd is closed.
/// This is synchronous (no `.await`). Idempotent: closing twice empties an
/// already-empty cell and wakes nobody.
///
/// OTP: `gen_tcp:close/1`.
pub fn listener_close(cell: &ListenerCell) {
    let _ = cell
        .state
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .kind
        .take();
    cell.closed.notify_waiters();
}
