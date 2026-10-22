//! The modern socket registry: slots, socket states, counters and the per-VM registry.

use super::*;

// ---------------------------------------------------------------------------
// Async select-protocol delivery (nowait / select mode)
// ---------------------------------------------------------------------------
//
// OTP's modern `socket` API exposes an asynchronous mode: a wait-bearing op
// (`send`/`recv`/`accept`/`connect`/...) called with `Timeout` set to the
// atom `nowait` or a `reference()` returns `{select, SelectInfo}` *immediately*
// when it would block, then later delivers a `{'$socket', Socket, select,
// Handle}` message to the caller when the fd is ready (the caller retries).
//
// Crucially, `socket.erl` cannot be told apart at the `prim_socket` boundary:
// both the `nowait` path (`recv_nowait`) and the blocking path (`recv_deadline`)
// call `prim_socket:recv(SockRef, Length, Flags, Handle)` with a *plain
// reference* handle. The NIF therefore always operates in "select" mode -- it
// never blocks; it returns `select` on would-block and sends the select message
// when ready. `socket.erl` then either returns `{select, SelectInfo}` (nowait)
// or does `receive ... after Timeout` and retries (deadline). Only the poll-only
// `zero` atom handle (Timeout == 0) is non-select.
//
// So DREAM's wait-bearing `prim_socket` ops do a *non-blocking* attempt on the
// scheduler thread and, on would-block, arm an off-scheduler readiness future
// that delivers the select (or `abort`) message when the fd is ready. The
// blocking (`deadline`) path stays observably correct because `socket.erl`'s
// own `receive`-loop drives it off those same messages.
//
// OTP sources: `lib/kernel/src/socket.erl` (`recv_nowait`/`recv_deadline`,
// `accept_nowait`/`accept_deadline`, `connect_nowait`/`connect_deadline`, the
// `?socket_msg`/`?SELECT_INFO` macros); `erts/emulator/nifs/common/
// prim_socket_nif.c` (`esock_mk_socket_msg` -> `{'$socket', Socket, Tag, Info}`,
// `esock_mk_socket` -> `{'$socket', SockRef}`).

/// Queue a registry transition from cleanup without a selected calling process.
///
/// OTP sends `{'$socket', add|del, {'$socket', SockRef}}` through enif_send
/// (`prim_socket_nif.c::esock_send_reg_add_msg` and `esock_send_reg_del_msg`). Selected
/// callbacks use the prepared Arrival producer below so later caller sends
/// cannot overtake the notification. Cleanup and direct off-slot tests retain
/// the per-VM destination-owned inbox.
pub(super) fn notify_socket_registry(
    inbox: &NativeMessageInbox,
    tag: &str,
    sref: &dreamvm_term::Ref,
) {
    let registry = Atom::from_utf8(b"socket_registry").expect("valid registry atom");

    {
        // OTP's enif_send records the current NIF process as FROM, or
        // undefined when socket cleanup runs without a calling process
        // (erl_nif.c::enif_send). Resolve it at the actual send site: a
        // socket's owner may differ from the process closing it.
        let from = async_bif::owning_pid_attribution().map_or_else(
            || dreamvm_resources::SelectedMessageFrom::Atom(Atom::known("undefined")),
            dreamvm_resources::SelectedMessageFrom::Process,
        );
        let action = match tag {
            "add" => SocketRegistryAction::Add,
            "del" => SocketRegistryAction::Delete,
            _ => panic!("socket registry transition must be add or del"),
        };
        inbox.push_registered(
            registry,
            OwnedMessageEnvelope::from_recipe(
                OwnedMessageBuildRecipe::SocketRegistry {
                    action,
                    socket: sref.clone(),
                },
                StagedToken::Preserve,
                false,
                from,
            ),
        );
    }
}

/// One notification prepared before a selected callback mutates its socket.
/// Off-slot unit consumers keep their original per-VM inbox owner.
pub(super) enum PreparedSocketRegistryNotification {
    Selected,
    OffSlot {
        inbox: Arc<NativeMessageInbox>,
        add: bool,
        socket: dreamvm_term::Ref,
    },
}

pub(super) fn prepare_socket_registry_notification(
    call: &mut NativeCall<'_>,
    inbox: &Arc<NativeMessageInbox>,
    add: bool,
    socket: &dreamvm_term::Ref,
) -> Result<PreparedSocketRegistryNotification, ExceptionSpec> {
    if let Some(sender) = call.socket_registry_sender() {
        sender
            .prepare(add, socket.clone())
            .map_err(|failure| match failure {
                dreamvm_bif_traits::NativeCallBackendRejection::Allocation => {
                    ExceptionSpec::SystemLimit
                }
                dreamvm_bif_traits::NativeCallBackendRejection::Invariant => {
                    ExceptionSpec::RustPanic
                }
            })?;
        Ok(PreparedSocketRegistryNotification::Selected)
    } else {
        Ok(PreparedSocketRegistryNotification::OffSlot {
            inbox: Arc::clone(inbox),
            add,
            socket: socket.clone(),
        })
    }
}

impl PreparedSocketRegistryNotification {
    pub(super) fn commit(self, call: &mut NativeCall<'_>) {
        match self {
            Self::Selected => {
                let published = call
                    .socket_registry_sender()
                    .expect("a selected notification retains its original sender")
                    .commit();
                if let Err(incident) = published {
                    match call.retain_retirement_incident(incident) {
                        Ok(()) => {}
                        Err(dreamvm_bif_traits::NativeCallRetirementIncidentRejection::Unsupported(incident)) => {
                            std::panic::resume_unwind(incident);
                        }
                        Err(dreamvm_bif_traits::NativeCallRetirementIncidentRejection::AlreadyRetained(incident)) => {
                            // Preserve the original first incident. A secondary
                            // payload finalizer never replaces it.
                            if let Err(replacement) = std::panic::catch_unwind(
                                std::panic::AssertUnwindSafe(|| drop(incident)),
                            ) { std::mem::forget(replacement); }
                        }
                    }
                }
            }
            Self::OffSlot { inbox, add, socket } => {
                notify_socket_registry(&inbox, if add { "add" } else { "del" }, &socket)
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Reference minting / keying
// ---------------------------------------------------------------------------

/// The identity key for a socket: all three words of its node-local reference.
///
/// Word two carries the counter's high 32 bits in OTP's reference layout, so
/// omitting it would allow key reuse after `2^32` issued references.
pub(super) type RefKey = [u32; 3];

// ---------------------------------------------------------------------------
// Socket table
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum SockDomain {
    Inet,
    Inet6,
    Local,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum SockType {
    Stream,
    Dgram,
    SeqPacket,
    Raw,
}

impl SockType {
    /// The public `socket:type()` atom name.
    pub(super) fn name(self) -> &'static str {
        match self {
            Self::Stream => "stream",
            Self::Dgram => "dgram",
            Self::SeqPacket => "seqpacket",
            Self::Raw => "raw",
        }
    }

    /// Whether the descriptor carries whole messages rather than a byte stream.
    ///
    /// These types share one host shape: `sendto`/`recvfrom`/`sendmsg`/`recvmsg`
    /// on a reactor-registered descriptor, no `accept(2)`, and an implicit bind
    /// on first use. SCTP one-to-many (`seqpacket`) sockets belong here even
    /// though they take associations -- `listen(2)` enables passive association
    /// setup, but peers stay addressed per message instead of being accepted
    /// onto separate descriptors.
    pub(super) fn is_message_oriented(self) -> bool {
        matches!(self, Self::Dgram | Self::SeqPacket | Self::Raw)
    }
}

/// A connected stream, split so a parked `recv` never blocks a concurrent
/// `send`. The local/peer addresses are captured at accept/connect time because
/// the split halves do not expose them.
pub(super) struct StreamState {
    /// The primary I/O descriptor, before splitting the stream. Control-plane
    /// duplicates must not change the descriptor exposed by OTP's fd option.
    pub(super) primary_fd: i32,
    pub(super) rd: Arc<tokio::sync::Mutex<ModernReadHalf>>,
    /// `Option` lets abortive close consume the write half through
    /// `OwnedWriteHalf::forget`, suppressing Tokio's implicit graceful
    /// `shutdown(SHUT_WR)` so `SO_LINGER {true, 0}` can send an RST.
    pub(super) wr: Arc<Mutex<Option<ModernWriteHalf>>>,
    /// A duplicated descriptor for synchronous control-plane operations.
    /// Socket options are shared by duplicated descriptors, and keeping this
    /// handle avoids contending with a receive that is awaiting readability.
    pub(super) control: Option<socket2::Socket>,
    pub(super) local: SocketEndpoint,
    pub(super) peer: SocketEndpoint,
}

pub(super) enum ModernReadHalf {
    Tcp(TcpOwnedReadHalf),
    Unix(UnixOwnedReadHalf),
}

impl AsFd for ModernReadHalf {
    fn as_fd(&self) -> BorrowedFd<'_> {
        match self {
            Self::Tcp(half) => half.as_ref().as_fd(),
            Self::Unix(half) => half.as_ref().as_fd(),
        }
    }
}

pub(super) enum ModernWriteHalf {
    Tcp(TcpOwnedWriteHalf),
    Unix(UnixOwnedWriteHalf),
}

impl AsFd for ModernWriteHalf {
    fn as_fd(&self) -> BorrowedFd<'_> {
        match self {
            Self::Tcp(half) => half.as_ref().as_fd(),
            Self::Unix(half) => half.as_ref().as_fd(),
        }
    }
}

impl ModernWriteHalf {
    pub(super) fn forget(self) {
        match self {
            Self::Tcp(half) => half.forget(),
            Self::Unix(half) => half.forget(),
        }
    }
}

pub(super) enum ModernListener {
    Tcp(TcpListener),
    Unix(UnixListener),
}

impl AsFd for ModernListener {
    fn as_fd(&self) -> BorrowedFd<'_> {
        match self {
            Self::Tcp(listener) => listener.as_fd(),
            Self::Unix(listener) => listener.as_fd(),
        }
    }
}

impl ModernListener {
    pub(super) fn poll_accept(&self, context: &mut Context<'_>) -> Poll<io::Result<ModernStream>> {
        match self {
            Self::Tcp(listener) => match listener.poll_accept(context) {
                Poll::Ready(Ok((stream, _))) => Poll::Ready(Ok(ModernStream::Tcp(stream))),
                Poll::Ready(Err(error)) => Poll::Ready(Err(error)),
                Poll::Pending => Poll::Pending,
            },
            Self::Unix(listener) => match listener.poll_accept(context) {
                Poll::Ready(Ok((stream, _))) => Poll::Ready(Ok(ModernStream::Unix(stream))),
                Poll::Ready(Err(error)) => Poll::Ready(Err(error)),
                Poll::Pending => Poll::Pending,
            },
        }
    }
}

pub(super) enum ModernStream {
    Tcp(TcpStream),
    Unix(UnixStream),
}

impl From<TcpStream> for ModernStream {
    fn from(stream: TcpStream) -> Self {
        Self::Tcp(stream)
    }
}

impl From<UnixStream> for ModernStream {
    fn from(stream: UnixStream) -> Self {
        Self::Unix(stream)
    }
}

impl AsFd for ModernStream {
    fn as_fd(&self) -> BorrowedFd<'_> {
        match self {
            Self::Tcp(stream) => stream.as_fd(),
            Self::Unix(stream) => stream.as_fd(),
        }
    }
}

impl ModernStream {
    pub(super) fn take_error(&self) -> io::Result<Option<io::Error>> {
        match self {
            Self::Tcp(stream) => stream.take_error(),
            Self::Unix(stream) => stream.take_error(),
        }
    }

    pub(super) fn into_socket(self) -> io::Result<socket2::Socket> {
        match self {
            Self::Tcp(stream) => stream.into_std().map(Into::into),
            Self::Unix(stream) => stream.into_std().map(Into::into),
        }
    }
}

/// A message-oriented descriptor registered with the reactor.
///
/// The host does its own `sendto`/`recvfrom`/`sendmsg`/`recvmsg` syscalls
/// directly on the fd -- so that a real syscall, not tokio's cached readiness
/// edge, decides whether a datagram is there -- and uses the tokio type only
/// for the readiness future the select lifecycle parks on. That is family-
/// independent, so the two variants differ only in which tokio type owns the
/// registration and in how a local address reads back.
pub(super) enum ModernDatagram {
    /// An `AF_INET` / `AF_INET6` `dgram`, `seqpacket`, or `raw` descriptor.
    Inet(UdpSocket),
    /// An `AF_UNIX` `dgram`, `seqpacket`, or `raw` descriptor.
    Unix(UnixDatagram),
}

impl AsFd for ModernDatagram {
    fn as_fd(&self) -> BorrowedFd<'_> {
        match self {
            Self::Inet(socket) => socket.as_fd(),
            Self::Unix(socket) => socket.as_fd(),
        }
    }
}

impl ModernDatagram {
    /// Register `socket` with the reactor under the tokio type for `domain`.
    ///
    /// The descriptor must already be non-blocking: both tokio types require
    /// it, and neither sets it.
    pub(super) fn from_socket(domain: SockDomain, socket: socket2::Socket) -> io::Result<Self> {
        match domain {
            SockDomain::Inet | SockDomain::Inet6 => {
                let std_socket: std::net::UdpSocket = socket.into();
                UdpSocket::from_std(std_socket).map(Self::Inet)
            }
            SockDomain::Local => {
                let std_socket: std::os::unix::net::UnixDatagram = socket.into();
                UnixDatagram::from_std(std_socket).map(Self::Unix)
            }
        }
    }

    /// The bound local address, or `None` when the host has not assigned one.
    pub(super) fn local_endpoint(&self) -> Option<SocketEndpoint> {
        socket2::SockRef::from(self)
            .local_addr()
            .ok()
            .as_ref()
            .and_then(endpoint_from_sockaddr)
    }
}

pub(super) enum SockState {
    /// Caller-owned ordinal. Dropping this state never closes the descriptor.
    Nonowning {
        descriptor: socket_descriptor::Nonowning,
        connected: bool,
        connecting: bool,
        listening: bool,
    },
    /// Freshly `open`ed or `bind`ed: still owns the raw `socket2` handle, from
    /// which `listen` builds a `TcpListener` and `connect` builds a `TcpStream`.
    Raw(socket2::Socket),
    Listener(Arc<ModernListener>),
    Stream(StreamState),
    Udp(Arc<ModernDatagram>),
    /// A non-blocking connect awaiting writability and caller-side finalize.
    Connecting(ModernStream),
    Closed,
}

pub(super) struct SocketRegistryEntry {
    /// The bare reference used to reconstruct this socket's public handle for
    /// registry deletion during owner-exit cleanup.
    pub(super) socket_ref: dreamvm_term::Ref,
    /// Per-VM native ingress captured when the descriptor is created. Cleanup
    /// without a selected caller keeps this original VM ingress rather than
    /// rediscovering a thread-local fallback. Selected callbacks borrow their
    /// scheduler's prepared Arrival producer.
    pub(super) registry_inbox: Arc<NativeMessageInbox>,
    /// OTP's semantic registry option. It can transition only from false to
    /// true via `{otp,use_registry}` and remains observable after close. The
    /// existing closing flag separately owns the one-shot delete notice.
    pub(super) use_registry: AtomicBool,
}

pub(super) enum SelectRegistrationState {
    /// The operation is FIFO-queued behind the current requestor. Its
    /// readiness watcher may run, but notification is withheld until promotion.
    Waiting,
    /// Readiness arrived while the operation was waiting for promotion.
    WaitingReady(SelectQueuedMessage),
    Armed,
    NotificationQueued(SelectQueuedMessage),
    Cancelled,
}

/// One outstanding Unix-select-style readiness registration.
///
/// Readiness tasks never perform the operation itself. They only queue a
/// select notification; the caller's retry does the I/O. Keeping the task and
/// its ingress state here lets `socket:cancel/2` stop both sides of the race.
pub(super) struct SelectRegistration {
    pub(super) handle: dreamvm_term::Ref,
    pub(super) owner: Pid,
    pub(super) inbox: Arc<NativeMessageInbox>,
    // Readiness completes off-slot, where the scheduler's VM TLS is absent.
    pub(super) wake: socket_delivery::SocketDeliveryWaker,
    pub(super) state: Mutex<SelectRegistrationState>,
    pub(super) abort: Mutex<Option<AbortHandle>>,
}

pub(super) type SelectQueuedMessage = OwnedMessageEnvelope;

pub(super) enum SelectNotification {
    Select,
    Abort(Atom),
}

pub(super) fn select_abort_reason(error: &io::Error) -> SelectNotification {
    SelectNotification::Abort(
        Atom::from_utf8(io_reason(error).as_bytes()).expect("I/O reason is a valid atom"),
    )
}

pub(super) fn select_closed() -> SelectNotification {
    SelectNotification::Abort(Atom::from_utf8(b"closed").expect("valid closed atom"))
}

/// OTP permits one active requestor for each socket operation class. Further
/// requestors are FIFO-queued and may not touch the descriptor until the head
/// completes, cancels, or exits.
#[derive(Default)]
pub(super) struct OperationQueue {
    pub(super) current: Option<RefKey>,
    pub(super) waiting: VecDeque<RefKey>,
}

/// File state retained between the start and continuation calls of one public
/// `socket:sendfile` operation. OTP stores the duplicated input descriptor on
/// the socket descriptor because continuation `/4` intentionally omits it.
pub(super) struct ActiveSendfile {
    pub(super) file_fd: Arc<OwnedFd>,
    pub(super) owner: Option<Pid>,
    pub(super) key: RefKey,
    pub(super) registration: Arc<SelectRegistration>,
}

impl SocketRegistryEntry {
    pub(super) fn new(
        socket_ref: dreamvm_term::Ref,
        inbox: Arc<NativeMessageInbox>,
        enabled: bool,
    ) -> Self {
        Self {
            socket_ref,
            registry_inbox: inbox,
            use_registry: AtomicBool::new(enabled),
        }
    }
}

/// OTP's `recv(2)` buffer size for a `Length = 0` call, and the control-message
/// buffer sizes for `recvmsg` and `sendmsg`.
///
/// OTP: `ESOCK_RECV_BUFFER_SIZE_DEFAULT`, `ESOCK_RECV_CTRL_BUFFER_SIZE_DEFAULT`,
/// and `ESOCK_SEND_CTRL_BUFFER_SIZE_DEFAULT` in
/// `erts/emulator/nifs/common/prim_socket_nif.c`. The 8 KiB read default is the
/// non-Windows arm; this host is Unix-only.
pub(super) const OTP_RECV_BUFFER_SIZE_DEFAULT: usize = 8 * 1024;

pub(super) const OTP_RECV_CTRL_BUFFER_SIZE_DEFAULT: usize = 1024;

pub(super) const OTP_SEND_CTRL_BUFFER_SIZE_DEFAULT: usize = 1024;

/// The `otp` option level: descriptor-local state OTP keeps beside the socket
/// rather than in the kernel.
///
/// `socket:setopt(S, {otp, _}, _)` never reaches `setsockopt(2)`. OTP answers
/// these from the esock descriptor itself, which is why they survive on a
/// socket the kernel knows nothing about and why they are absent from
/// `socket:supports(options)`.
///
/// OTP: `esock_setopt_otp` and `esock_getopt_otp` in
/// `erts/emulator/nifs/common/prim_socket_nif.c`; the level is encoded by
/// `prim_socket.erl`'s `enc_sockopt({otp, Opt}, 0)`.
pub(super) struct OtpLevel {
    /// `descP->dbg`. Stored and reported; DREAM emits no esock debug trace.
    pub(super) debug: bool,
    /// `descP->iow`. Stored and reported; DREAM sends no inform-on-wrap
    /// counter messages.
    pub(super) iow: bool,
    /// `descP->selectRead`. A completed selected stream receive with a handle
    /// keeps that reader current, arms the next read select, and returns
    /// `{select_read, Data}` instead of `{ok, Data}`.
    pub(super) select_read: bool,

    /// Arbitrary same-VM metadata retained by this exact socket owner.
    pub(super) meta: Option<dreamvm_term::OwnedTerm>,
    /// `descP->rNum`: how many `rbufsz`-sized reads a zero-length *stream*
    /// receive may make. Zero means one read, and makes `getopt` report a bare
    /// size instead of `{N, Size}`.
    pub(super) rnum: u32,
    /// `descP->rBufSz`.
    pub(super) rbufsz: usize,
    /// `descP->rCtrlSz`.
    pub(super) rctrlsz: usize,
    /// `descP->wCtrlSz`. Stored and reported; DREAM sizes an outbound control
    /// buffer from the control messages it was handed.
    pub(super) wctrlsz: usize,
}

impl Default for OtpLevel {
    fn default() -> Self {
        OtpLevel {
            debug: false,
            iow: false,
            select_read: false,
            meta: None,
            rnum: 0,
            rbufsz: OTP_RECV_BUFFER_SIZE_DEFAULT,
            rctrlsz: OTP_RECV_CTRL_BUFFER_SIZE_DEFAULT,
            wctrlsz: OTP_SEND_CTRL_BUFFER_SIZE_DEFAULT,
        }
    }
}

/// How a descriptor came into existence, which `socket:info/1` reports as
/// `ctype`.
///
/// OTP: `esock_socket_info_ctype`. `descP->origFD` is `INVALID_SOCKET` for a
/// socket the emulator created; otherwise `descP->closeOnClose` says whether
/// the adoption duplicated the caller's descriptor, and `socket:open/1,2`
/// duplicates unless told `#{dup => false}` (`open_todup`, whose default is
/// `TRUE`).
#[derive(Clone, Copy)]
pub(super) enum SocketOrigin {
    /// `socket(2)`, or an `accept(2)` on one: `ctype => normal`. An accepted
    /// descriptor is normal even when its listener was adopted, because
    /// `esock_alloc_descriptor` gives it a fresh `origFD`.
    Created,
    /// `socket:open(FD)`: a `dup(2)` of the caller's descriptor. `ctype` still
    /// names the original number, `{fromfd, FD}`.
    Duplicated(i32),
    /// `socket:open(FD, #{dup => false})`: the caller's own descriptor, in use
    /// directly. `ctype => fromfd`, with no number, and `{otp, fd}` keeps
    /// reporting that same number because it is the one being used.
    Adopted(i32),
}

impl SocketOrigin {
    /// The descriptor number `{otp, fd}` reports, when it is not the live one.
    pub(super) fn reported_fd(self) -> Option<i32> {
        match self {
            SocketOrigin::Adopted(fd) => Some(fd),
            SocketOrigin::Created | SocketOrigin::Duplicated(_) => None,
        }
    }
}

pub(super) struct Slot {
    pub(super) registry: SocketRegistryEntry,
    pub(super) primary_fd: i32,
    /// How this descriptor was created, which drives `ctype` and the `{otp, fd}`
    /// answer for an adoption that kept the caller's own number.
    pub(super) origin: SocketOrigin,
    pub(super) domain: SockDomain,
    pub(super) typ: SockType,
    /// Effective host protocol (`IPPROTO_TCP`, `IPPROTO_UDP`, ...). A default
    /// protocol is resolved by socket type when the slot is created, as the
    /// OTP socket descriptor does after `socket(2)` succeeds.
    pub(super) protocol: i32,
    /// The controlling process. `{otp, controlling_process}` moves it, so it
    /// is not fixed at open time: a descriptor outlives the process that
    /// created it and dies with whoever holds it now.
    pub(super) owner: Mutex<Option<Pid>>,
    /// The `otp` option level's descriptor-local state.
    pub(super) otp: Mutex<OtpLevel>,
    pub(super) state: Mutex<SockState>,
    pub(super) bound: AtomicBool,
    pub(super) read_selected: AtomicBool,
    pub(super) write_selected: AtomicBool,
    pub(super) closing: AtomicBool,
    /// Set by a successful `listen` on a message-oriented descriptor, whose
    /// state stays `Udp` because there is nothing to accept. Stream listeners
    /// carry the same fact in `SockState::Listener` instead.
    pub(super) listening: AtomicBool,
    pub(super) counters: Mutex<SocketCounters>,
    /// Listener-accept readiness registrations keyed by their select handle.
    pub(super) pending_accept: Mutex<HashMap<RefKey, Arc<SelectRegistration>>>,
    pub(super) accept_queue: Mutex<OperationQueue>,
    /// Stream-connect writability registrations keyed by their select handle.
    pub(super) pending_connect: Mutex<HashMap<RefKey, Arc<SelectRegistration>>>,
    /// Stream-receive readiness registrations keyed by their select handle.
    pub(super) pending_recv: Mutex<HashMap<RefKey, Arc<SelectRegistration>>>,
    pub(super) read_queue: Mutex<OperationQueue>,
    /// UDP `recvfrom` readiness registrations keyed by their select handle.
    pub(super) pending_recvfrom: Mutex<HashMap<RefKey, Arc<SelectRegistration>>>,
    /// UDP `recvmsg` readiness registrations keyed by their select handle.
    pub(super) pending_recvmsg: Mutex<HashMap<RefKey, Arc<SelectRegistration>>>,
    /// Stream and datagram send writability registrations by select handle.
    pub(super) pending_send: Mutex<HashMap<RefKey, Arc<SelectRegistration>>>,
    pub(super) write_queue: Mutex<OperationQueue>,
    /// Input descriptor retained while sendfile awaits writable readiness.
    pub(super) active_sendfile: Mutex<Option<ActiveSendfile>>,
}

impl Drop for Slot {
    fn drop(&mut self) {
        let metadata = self
            .otp
            .get_mut()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .meta
            .take();
        let _ = socket_meta_selected::retire(metadata);
    }
}

impl Slot {
    pub(super) fn new(
        registry: SocketRegistryEntry,
        domain: SockDomain,
        typ: SockType,
        protocol: i32,
        owner: Option<Pid>,
        state: SockState,
    ) -> Self {
        use std::os::fd::AsRawFd;
        let primary_fd = match &state {
            SockState::Nonowning { descriptor, .. } => descriptor.0,
            SockState::Raw(socket) => socket.as_raw_fd(),
            SockState::Listener(listener) => listener.as_fd().as_raw_fd(),
            SockState::Stream(stream) => stream.primary_fd,
            SockState::Udp(socket) => socket.as_fd().as_raw_fd(),
            SockState::Connecting(stream) => stream.as_fd().as_raw_fd(),
            SockState::Closed => -1,
        };
        Slot {
            registry,
            primary_fd,
            origin: SocketOrigin::Created,
            domain,
            typ,
            protocol,
            owner: Mutex::new(owner),
            otp: Mutex::new(OtpLevel::default()),
            state: Mutex::new(state),
            bound: AtomicBool::new(false),
            read_selected: AtomicBool::new(false),
            write_selected: AtomicBool::new(false),
            closing: AtomicBool::new(false),
            listening: AtomicBool::new(false),
            counters: Mutex::new(SocketCounters::default()),
            pending_accept: Mutex::new(HashMap::new()),
            accept_queue: Mutex::new(OperationQueue::default()),
            pending_connect: Mutex::new(HashMap::new()),
            pending_recv: Mutex::new(HashMap::new()),
            read_queue: Mutex::new(OperationQueue::default()),
            pending_recvfrom: Mutex::new(HashMap::new()),
            pending_recvmsg: Mutex::new(HashMap::new()),
            pending_send: Mutex::new(HashMap::new()),
            write_queue: Mutex::new(OperationQueue::default()),
            active_sendfile: Mutex::new(None),
        }
    }

    /// The process that currently controls this descriptor.
    pub(super) fn owner(&self) -> Option<Pid> {
        self.owner.lock().expect("socket owner poisoned").clone()
    }

    /// Buffer plan for a `Length = 0` receive: how many reads, and how large.
    ///
    /// One read of `rBufSz` for a datagram; up to `rNum` of them for a stream,
    /// which is the only shape `recv_check_full_maybe_done` continues.
    pub(super) fn zero_length_read_plan(&self) -> (u32, usize) {
        let otp = self.otp.lock().expect("socket otp options poisoned");
        (otp.rnum.max(1), otp.rbufsz)
    }
}

/// Counters exposed by OTP's `socket:info/1`. DREAM updates these at the
/// `prim_socket` operation boundary. That preserves the observable successful
/// byte/package/accept counts without coupling the API to Tokio's internal
/// syscall batching.
#[derive(Clone, Default)]
pub(super) struct SocketCounters {
    pub(super) sendfile: Option<socket_sendfile_selected::SendfileCounters>,
    pub(super) read_byte: u64,
    pub(super) read_fails: u64,
    pub(super) read_pkg: u64,
    pub(super) read_pkg_max: u64,
    pub(super) read_tries: u64,
    pub(super) read_waits: u64,
    pub(super) write_byte: u64,
    pub(super) write_fails: u64,
    pub(super) write_pkg: u64,
    pub(super) write_pkg_max: u64,
    pub(super) write_tries: u64,
    pub(super) write_waits: u64,
    pub(super) acc_success: u64,
    pub(super) acc_fails: u64,
    pub(super) acc_tries: u64,
    pub(super) acc_waits: u64,
}

impl SocketCounters {
    pub(super) fn read_success(&mut self, bytes: usize) {
        let bytes = bytes as u64;
        self.read_byte += bytes;
        self.read_pkg += 1;
        self.read_pkg_max = self.read_pkg_max.max(bytes);
    }

    pub(super) fn write_success(&mut self, bytes: usize) {
        let bytes = bytes as u64;
        self.write_byte += bytes;
        self.write_pkg += 1;
        self.write_pkg_max = self.write_pkg_max.max(bytes);
    }
}

/// Snapshot of a closed modern socket, retained so `socket:info/1` still reports
/// OTP's closed-state map after `close` instead of raising `badarg`.
///
/// OTP keeps the socket's NIF resource and thus its final metadata until
/// the `{'$socket', Ref}` term is garbage-collected. DREAM's ref-keyed registry
/// has no term-GC hook, so scalar closed snapshots remain until the VM registry
/// is dropped. Controller exit cannot reclaim them because another process may
/// retain the socket reference. No descriptor or resource metadata is retained.
///
/// The snapshot is dropped from the live `slots` map, so every other operation
/// still sees the handle as closed (`get_slot` misses -> `{error, closed}`) and
/// `socket:info/0`'s live-descriptor counts are unaffected.
#[derive(Clone)]
pub(super) struct ClosedInfo {
    pub(super) domain: SockDomain,
    pub(super) typ: SockType,
    pub(super) protocol: i32,
    pub(super) counters: SocketCounters,
    pub(super) read_state: u8,
    pub(super) write_state: u8,
    /// The registry toggle at close time. `esock_getopt_otp_use_registry` is
    /// the one `otp`-level read with no open check, so it still answers after
    /// `close`.
    pub(super) use_registry: bool,
    /// How the descriptor was created. `esock_socket_info_ctype` reads
    /// `origFD` and `closeOnClose`, neither of which `close` clears, so a
    /// closed adopted socket still reports `fromfd`.
    pub(super) origin: SocketOrigin,
}

pub(super) type ProcessLiveness = Arc<dyn Fn(&Pid) -> bool + Send + Sync>;

/// Live modern `socket` resources owned by one VM.
pub struct PrimSocketRegistry {
    pub(super) identity_domain: dreamvm_term::VmIdentityDomain,
    pub(super) slots: Mutex<HashMap<RefKey, Arc<Slot>>>,
    /// VM-local PID liveness, bound before selected socket dispatch. A
    /// controller transfer checks this under `slots`, the same lock used by
    /// owner-exit reclamation after the live set begins closing a PID.
    pub(super) process_liveness: OnceLock<ProcessLiveness>,
    /// Closed-socket snapshots retained for `socket:info/1` after `close`, keyed
    /// by the same ref. Held out of `slots` so no other operation or count sees
    /// them; reclaimed when the owning process exits (`close_owned_by`).
    pub(super) closed: Mutex<HashMap<RefKey, ClosedInfo>>,
    pub(super) default_use_registry: AtomicBool,
}

#[derive(Default)]
pub(super) struct GlobalSocketCounters {
    pub(super) num_sockets: u64,
    pub(super) num_tdgrams: u64,
    pub(super) num_tstreams: u64,
    pub(super) num_tseqpkgs: u64,
    pub(super) num_dinet: u64,
    pub(super) num_dinet6: u64,
    pub(super) num_dlocal: u64,
    pub(super) num_pip: u64,
    pub(super) num_ptcp: u64,
    pub(super) num_pudp: u64,
    pub(super) num_psctp: u64,
}

impl PrimSocketRegistry {
    /// Create an empty registry in an established VM identity domain.
    ///
    /// Use the same domain as the VM's process table. Requiring it here keeps
    /// socket ownership and handle lookup scoped to that exact VM.
    #[must_use]
    pub fn new(identity_domain: dreamvm_term::VmIdentityDomain) -> Self {
        Self {
            identity_domain,
            slots: Mutex::new(HashMap::new()),
            process_liveness: OnceLock::new(),
            closed: Mutex::new(HashMap::new()),
            default_use_registry: AtomicBool::new(true),
        }
    }

    /// Bind the VM's exact local-process liveness view before selected socket
    /// operations begin. The view must use the same PID identity domain as
    /// this registry; the scheduler owns that construction invariant.
    #[doc(hidden)]
    pub fn bind_process_liveness(&self, probe: Arc<dyn Fn(&Pid) -> bool + Send + Sync>) {
        if let Some(bound) = self.process_liveness.get() {
            assert!(
                Arc::ptr_eq(bound, &probe),
                "prim_socket registry cannot replace its process-liveness view"
            );
        } else {
            assert!(
                self.process_liveness.set(probe).is_ok(),
                "prim_socket registry process-liveness bind raced another binder"
            );
        }
    }

    pub(super) fn insert(&self, key: RefKey, slot: Arc<Slot>) {
        self.slots
            .lock()
            .expect("prim_socket registry poisoned")
            .insert(key, slot);
    }

    /// Retain a closed-socket snapshot for `socket:info/1`.
    fn insert_closed(&self, key: RefKey, info: ClosedInfo) {
        self.closed
            .lock()
            .expect("prim_socket registry poisoned")
            .insert(key, info);
    }

    /// The retained closed-socket snapshot for `key`, if any.
    pub(super) fn closed_info(&self, key: &RefKey) -> Option<ClosedInfo> {
        self.closed
            .lock()
            .expect("prim_socket registry poisoned")
            .get(key)
            .cloned()
    }

    pub(super) fn get(&self, key: &RefKey) -> Option<Arc<Slot>> {
        self.slots
            .lock()
            .expect("prim_socket registry poisoned")
            .get(key)
            .cloned()
    }

    pub(super) fn remove(&self, key: &RefKey) -> Option<Arc<Slot>> {
        let mut slots = self.slots.lock().expect("prim_socket registry poisoned");
        let slot = slots.get(key)?;
        self.retain_closed_slot(*key, slot);
        slots.remove(key)
    }

    pub(super) fn global_counters(&self) -> GlobalSocketCounters {
        let slots = self.slots.lock().expect("prim_socket registry poisoned");
        let mut counters = GlobalSocketCounters {
            num_sockets: slots.len() as u64,
            ..GlobalSocketCounters::default()
        };
        for slot in slots.values() {
            match slot.typ {
                SockType::Stream => counters.num_tstreams += 1,
                SockType::Dgram => counters.num_tdgrams += 1,
                SockType::SeqPacket => counters.num_tseqpkgs += 1,
                // esock counts only the three types OTP names here; a raw
                // descriptor still lands in `num_sockets` and its domain and
                // protocol tallies.
                SockType::Raw => {}
            }
            match slot.domain {
                SockDomain::Inet => counters.num_dinet += 1,
                SockDomain::Inet6 => counters.num_dinet6 += 1,
                // OTP 29.0.5 increments its AF_LOCAL descriptors under the
                // IPv6 counter and leaves `num_dlocal` at zero. This is an
                // upstream typo, but these counters are observable and the
                // pinned behavior is the compatibility contract.
                SockDomain::Local => counters.num_dinet6 += 1,
            }
            match slot.protocol {
                libc::IPPROTO_IP => counters.num_pip += 1,
                libc::IPPROTO_TCP => counters.num_ptcp += 1,
                libc::IPPROTO_UDP => counters.num_pudp += 1,
                IPPROTO_SCTP => counters.num_psctp += 1,
                _ => {}
            }
        }
        counters
    }

    /// Close every socket initially owned or accepted by `owner`.
    ///
    /// # Panics
    ///
    /// Panics if the socket-slot registry mutex is poisoned, which only
    /// happens if a prior holder of that lock panicked while it was held.
    pub fn close_owned_by(&self, owner: &Pid) -> usize {
        if owner.local_parts(&self.identity_domain).is_none() {
            return 0;
        }
        // A process may issue socket operations without controlling the
        // descriptor. OTP removes it from every operation queue on exit and
        // promotes a surviving FIFO successor.
        let live_slots: Vec<Arc<Slot>> = self
            .slots
            .lock()
            .expect("prim_socket registry poisoned")
            .values()
            .cloned()
            .collect();
        for slot in &live_slots {
            retire_owner_operation(&slot.accept_queue, &slot.pending_accept, owner);
            retire_owner_operation(&slot.read_queue, &slot.pending_recv, owner);
            retire_writer_for_owner(slot, owner);
            retire_owner_select(&slot.pending_connect, Some(owner));
            retire_owner_select(&slot.pending_recvfrom, Some(owner));
            retire_owner_select(&slot.pending_recvmsg, Some(owner));
        }
        // Select and remove victims under one registry lock. A successful
        // selected controlling-process transfer holds this same lock through
        // owner publication, so an exiting old controller cannot reclaim a
        // socket after it has moved to its new controller.
        let victims: Vec<(RefKey, Arc<Slot>)> = {
            let mut slots = self.slots.lock().expect("prim_socket registry poisoned");
            let keys: Vec<RefKey> = slots
                .iter()
                .filter_map(|(key, slot)| (slot.owner().as_ref() == Some(owner)).then_some(*key))
                .collect();
            keys.into_iter()
                .filter_map(|key| {
                    let slot = slots.get(&key)?;
                    self.retain_closed_slot(key, slot);
                    slots.remove(&key).map(|slot| (key, slot))
                })
                .collect()
        };
        let mut closed = 0;
        for (_, slot) in victims {
            close_slot_after_controller_exit(&slot);
            closed += 1;
        }
        closed
    }

    /// Preserve the closed identity before descriptor retirement clears state.
    pub(super) fn retain_closed_slot(&self, key: RefKey, slot: &Slot) {
        let (read_state, write_state) = selected_info_states(slot);
        self.insert_closed(
            key,
            ClosedInfo {
                domain: slot.domain,
                typ: slot.typ,
                protocol: slot.protocol,
                use_registry: slot.registry.use_registry.load(Ordering::Acquire),
                origin: slot.origin,
                counters: slot
                    .counters
                    .lock()
                    .expect("socket counters poisoned")
                    .clone(),
                read_state: read_state | 64,
                write_state: write_state | 64,
            },
        );
    }
}

thread_local! {
    pub(super) static CURRENT_PRIM_SOCKET_REGISTRY: RefCell<Option<Arc<PrimSocketRegistry>>> = const { RefCell::new(None) };
}

/// Install the modern socket registry for this scheduler thread.
pub fn set_current_prim_socket_registry(registry: Arc<PrimSocketRegistry>) {
    CURRENT_PRIM_SOCKET_REGISTRY.with(|current| *current.borrow_mut() = Some(registry));
}

/// Clear the scheduler thread's modern socket registry.
pub fn clear_current_prim_socket_registry() {
    CURRENT_PRIM_SOCKET_REGISTRY.with(|current| *current.borrow_mut() = None);
}

/// Snapshot the installed registry before a nested scheduler entry.
#[doc(hidden)]
pub fn snapshot_current_prim_socket_registry() -> Option<Arc<PrimSocketRegistry>> {
    CURRENT_PRIM_SOCKET_REGISTRY.with(|current| current.borrow().clone())
}

pub(super) fn current_prim_socket_registry() -> Option<Arc<PrimSocketRegistry>> {
    CURRENT_PRIM_SOCKET_REGISTRY.with(|current| current.borrow().clone())
}
