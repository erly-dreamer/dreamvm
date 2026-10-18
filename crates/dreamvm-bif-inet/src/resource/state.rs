//! Packet mode, soft options and per-port socket state.

use super::*;

/// Packet-framing mode for the `packet` inet option.
///
/// `getopts` round-trips every stored value. On the passive `recv` path,
/// DREAM applies framing on both passive receive and active delivery. Supported
/// modes include line, length-prefixed, HTTP, Sun RPC, TPKT, ASN.1, CDR, and
/// FastCGI. `raw`/`0` is unframed.
///
/// OTP: `prim_inet:type_opt_1(packet)` enum. DREAM stores
/// the named atom (`raw`, `line`, `http`, ...) or the integer length-prefix
/// width (`0`/`1`/`2`/`4`) verbatim.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PacketMode {
    /// An unrecognized raw inet-driver packet enum word.
    DriverWord(i32),
    /// `{packet, N}` -- N-byte length prefix (N in {0,1,2,4}); 0 == raw.
    Size(u8),
    /// `{packet, Atom}` -- a named framing mode (`raw`, `line`, `http`, ...).
    Named(String),
}

/// Soft inet-driver options stored on a [`SocketState`].
///
/// These are the `INET_LOPT_*` driver-local flags. DREAM stores them so
/// `getopts` round-trips what a consumer set, even where the option has no
/// behavioural effect on a tokio stream. Defaults match OTP's inet driver
/// initial state for a `gen_tcp` socket.
#[derive(Clone, Debug)]
pub struct SoftOpts {
    /// Original driver network namespace bytes, including any embedded NUL.
    pub(crate) namespace: Option<std::sync::Arc<[u8]>>,
    /// Raw inet driver mode word, also set by `binary` / `list` aliases.
    /// Zero selects list output; any nonzero raw driver word selects binary.
    /// Typed option setters publish only zero or one. Default binary for `gen_tcp` (`inet:translate` adds
    /// `{mode, binary}` from a bare `binary`, `inet.erl:3130`). Honoured on both
    /// the active-mode reader path (mirrored to `SocketInner::binary_mode`) and
    /// the passive `recv` path: `list` delivers the payload -- of `{tcp, S, Data}`
    /// in active mode, of `{ok, Data}` from `gen_tcp:recv` in passive mode -- as
    /// an Erlang string of byte integers (raw and line/length framings alike),
    /// matching OTP and required by `ssh`'s line-mode version-exchange banner
    /// read. OTP delivers list-mode bytes identically for active and passive recv
    /// (`inet_drv.c` builds a list payload when `INET_MODE_LIST` is set).
    ///
    /// OTP: `prim_inet:type_opt_1(mode)` enum (`prim_inet.erl:1765`).
    pub binary_mode: i32,
    /// `{packet, _}` framing mode. Default `Size(0)` (raw).
    ///
    /// OTP: `prim_inet:type_opt_1(packet)` (`prim_inet.erl:1746`).
    pub packet: PacketMode,
    /// `{buffer, N}` -- the inet driver's userspace read-buffer size. cowboy's
    /// dynamic-buffer logic resizes this at runtime via `setopts`. DREAM reads
    /// into tokio's own buffers, so this is store-only. Default 9216 matches the
    /// inet driver's `INET_BUFFER_TCP_DEFAULT` / `INET_BUFFER_UDP_DEFAULT`
    /// (`inet_drv.c:1050,1053`).
    ///
    /// The driver auto-tracks this off `recbuf`: setting `{recbuf, N}` bumps
    /// `buffer` to `N` when `buffer` was *not* explicitly set and `N > buffer`
    /// (`inet_drv.c:7325` -- `desc->bufsz = ival` under `!INET_FLG_BUFFER_SET`).
    /// `buffer_explicit` records whether the user pinned it, mirroring
    /// `INET_FLG_BUFFER_SET`.
    ///
    /// OTP: `prim_inet:type_opt_1(buffer)` -> `int` (`prim_inet.erl:1740`).
    pub buffer: u32,
    /// Whether `{buffer, N}` was set explicitly (mirrors `INET_FLG_BUFFER_SET`).
    /// While `false`, a `{recbuf, N}` set may auto-bump `buffer` to track it.
    pub buffer_explicit: bool,
    /// `{priority, N}` -- `SO_PRIORITY`. The value is applied to the live host
    /// descriptor through the crate's existing raw-sockopt seam. Keeping the
    /// requested value here lets connect-time and accepted-socket construction
    /// carry the option before a descriptor is available. `getopts` reads the
    /// live kernel value instead. Default 0.
    ///
    /// OTP: `prim_inet:type_opt_1(priority)` -> `int` (`prim_inet.erl:1721`).
    pub priority: i32,
    /// Whether the user supplied `{priority, N}`. A connected socket should not
    /// write the default zero merely because `SoftOpts` has a default value: a
    /// host may assign a non-zero default that the caller did not request.
    pub priority_explicit: bool,
    /// `{delay_send, Bool}` -- queue-then-send hint. A driver-local flag with no
    /// kernel syscall; store-only against a tokio stream. Default false.
    ///
    /// OTP: `prim_inet:type_opt_1(delay_send)` -> `bool` (`prim_inet.erl:1778`).
    pub delay_send: bool,
    /// `{packet_size, N}` -- maximum packet body size for framed TCP receives.
    /// A non-zero limit is checked as soon as the framing header reveals the
    /// body length; line-oriented modes check the full line. Oversized packets
    /// fail with `emsgsize`. The default `exit_on_close` policy closes the
    /// descriptor; when it is false, further reads stay pending and writes
    /// remain live. Default 0 (unlimited).
    ///
    /// OTP: `prim_inet:type_opt_1(packet_size)` -> `uint` (`prim_inet.erl:1779`).
    pub packet_size: u32,
    /// `{header, N}` -- in *binary* mode, deliver the first `N` bytes of each
    /// payload as a leading byte-integer list and the remainder as a binary
    /// tail (`[B0, B1, .. | <<Rest>>]`). Applied on both the passive `recv`
    /// path and the active-mode reader, to the de-framed payload. A no-op in
    /// list mode (the whole payload is already a list) and when `N == 0`.
    ///
    /// OTP: `INET_LOPT_HEADER` (`inet_drv.c:896`); the split is implemented in
    /// `tcp_reply_binary_data` / `tcp_reply_data` / `inet_async_binary_data`
    /// (`inet_drv.c:2755`, `2774`, `3182`): `(mode == LIST || hsz > len)`
    /// delivers the whole payload as a list, else the first `hsz` bytes become a
    /// `STRING_CONS` prefix and `len-hsz` bytes the binary tail.
    pub header: u32,
    /// `{deliver, port | term}` -- message-shape selector. `term` (the default)
    /// delivers `{tcp, S, Data}`; `port` delivers `{S, {data, Data}}`.
    ///
    /// OTP: `INET_LOPT_DELIVER` (`prim_inet:enc_opt(deliver)`, `prim_inet.erl`);
    /// Zero selects port output; any nonzero raw word selects term output.
    /// Typed option setters publish only zero or one. Default `term`.
    pub deliver_term: i32,
    /// `{high_watermark, N}` -- send-queue high watermark. Store-only against a
    /// tokio stream (DREAM does not model the driver's busy-port flow control).
    /// Default 8192, matching the inet driver.
    ///
    /// OTP: `INET_LOPT_TCP_HIWTRMRK` (`inet_drv.c`); default `INET_HIGH_WATERMARK`.
    pub high_watermark: u32,
    /// `{low_watermark, N}` -- send-queue low watermark. Store-only; default
    /// 4096, matching the inet driver.
    ///
    /// OTP: `INET_LOPT_TCP_LOWTRMRK` (`inet_drv.c`); default `INET_LOW_WATERMARK`.
    pub low_watermark: u32,
    /// `{line_delimiter, Byte}` -- the byte character that terminates a
    /// `{packet, line}` frame. Default `\n` (0x0a), matching OTP's
    /// `TCP_PB_LINE` initial state (`inet_drv.c` `INET_LOPT_LINE_DELIM`
    /// default 0x0a). Updated by `setopts({line_delimiter, C})`.
    ///
    /// OTP: `erts/preloaded/src/prim_inet.erl:1776`
    /// `type_opt_1(line_delimiter) -> byte`.
    pub line_delimiter: u8,
    /// Original driver word for `{exit_on_close, Bool}`, with nonzero true.
    ///
    /// A connected TCP socket keeps the *live* value in
    /// [`SocketInner::exit_on_close`], where the read-half FIN handler consults
    /// it; this copy is the store for the socket kinds that have no read half
    /// (a datagram descriptor, a listener), which is where OTP still answers
    /// the option from its stored driver flag.
    ///
    /// OTP: `INET_LOPT_EXITONCLOSE`; default `true`.
    pub exit_on_close: i32,
    /// `{high_msgq_watermark, N}` -- the driver's *message-queue* high
    /// watermark, distinct from the send-queue `high_watermark`. Store-only:
    /// DREAM does not model the driver's busy-port flow control. Default 8192.
    ///
    /// OTP: `INET_LOPT_MSGQ_HIWTRMRK`.
    pub high_msgq_watermark: usize,
    /// `{low_msgq_watermark, N}` -- the message-queue low watermark.
    /// Store-only; default 4096.
    ///
    /// OTP: `INET_LOPT_MSGQ_LOWTRMRK`.
    pub low_msgq_watermark: usize,
    /// `{read_packets, N}` -- how many datagrams the driver reads per
    /// readiness event on a UDP descriptor. Store-only against the reader
    /// task's own loop. Default 5, matching the inet driver; answered only on
    /// a datagram descriptor, as OTP does.
    ///
    /// OTP: `INET_LOPT_READ_PACKETS`.
    pub read_packets: u32,
    /// `{show_econnreset, Bool}` -- whether an RST surfaces as
    /// `{error, econnreset}` rather than a plain close. Default false.
    ///
    /// OTP: `INET_LOPT_TCP_SHOW_ECONNRESET`; TCP-only.
    pub show_econnreset: bool,
    /// `{read_ahead, Bool}` -- whether the driver may read past the current
    /// packet. Store-only: DREAM's reader frames from its own buffer. Default
    /// true.
    ///
    /// OTP: `INET_LOPT_TCP_READ_AHEAD`; TCP-only.
    pub read_ahead: bool,
    /// `{user_timeout, N}` -- `TCP_USER_TIMEOUT` in milliseconds. Default 0
    /// (the host default, "use the system setting").
    ///
    /// OTP: `prim_inet:type_opt_1(user_timeout)`; TCP-only.
    pub user_timeout: u32,
    /// `{debug, Bool}` -- the driver's own trace flag, not `SO_DEBUG`.
    /// Store-only. Default false.
    ///
    /// OTP: `INET_LOPT_DEBUG`.
    pub debug: bool,
    /// `{nopush, Bool}` -- `TCP_NOPUSH` / `TCP_CORK`. Store-only against a
    /// tokio stream; default false.
    ///
    /// OTP: `prim_inet:type_opt_1(nopush)`; TCP-only.
    pub nopush: bool,
    /// `{send_timeout, N | infinity}` -- `None` is infinity. A connected socket
    /// keeps the live value in [`SocketState`], where the send path consults
    /// it; this copy is the listen-time store each accepted socket inherits,
    /// and the value a listener's own `getopts` answers.
    pub send_timeout_ms: Option<u64>,
    /// Original driver word for `{send_timeout_close, Bool}`, with nonzero true.
    pub send_timeout_close: i32,
}

impl Default for SoftOpts {
    fn default() -> Self {
        SoftOpts {
            namespace: None,
            // OTP's `gen_tcp` default is *list* mode: a socket opened without an
            // explicit `binary` / `{mode, binary}` option delivers byte-list
            // payloads. (`inet:getopts(L, [mode])` on a bare
            // `gen_tcp:listen(0, [])` returns `{mode, list}`.) Consumers that
            // want binaries pass `binary` explicitly (cowboy/ranch/Bandit all
            // do). ssh leaves the default and relies on list-mode for its
            // version-exchange banner read, so the default must be list to match.
            binary_mode: 0,
            packet: PacketMode::Size(0),
            buffer: 9216,
            buffer_explicit: false,
            priority: 0,
            priority_explicit: false,
            delay_send: false,
            packet_size: 0,
            header: 0,
            deliver_term: 1,
            high_watermark: 8192,
            low_watermark: 4096,
            // OTP inet_drv.c `INET_LOPT_LINE_DELIM` default is 0x0a (`\n`).
            line_delimiter: b'\n',
            exit_on_close: 1,
            high_msgq_watermark: 8192,
            low_msgq_watermark: 4096,
            read_packets: 5,
            show_econnreset: false,
            read_ahead: true,
            user_timeout: 0,
            debug: false,
            nopush: false,
            send_timeout_ms: None,
            send_timeout_close: 0,
        }
    }
}

/// Resource state for a connected TCP socket.
///
/// The inner halves are wrapped in an `Arc<Mutex<...>>` for the same reason as
/// `ListenerState`: BIF callers clone the `Arc` to bridge the `with_value`
/// closure boundary.
///
/// `owner` is the controlling process pid -- the target of active-mode socket
/// messages. It is set at construction (the accepting/connecting process,
/// when known) and re-targeted by `gen_tcp:controlling_process/2`.
///
/// OTP: `gen_tcp:connect/3` and `gen_tcp:accept/1` both return an opaque
/// socket handle. `lib/kernel/src/gen_tcp.erl`.
pub struct SocketState {
    /// Shared, async-lockable socket halves. Cheap to clone (clones the inner
    /// `Arc`s); each half is reached and locked independently.
    inner: SocketInner,
    /// The controlling process pid (target of active-mode messages).
    ///
    /// `None` until a controlling process is assigned. `controlling_process/2`
    /// sets it. A `std::sync::Mutex` (not tokio's) so it is readable/writable
    /// synchronously from inside a `Resource::with_value` closure.
    owner: std::sync::Mutex<Option<Pid>>,
    /// The active-mode delivery registration id in
    /// `dreamvm_resources::socket_delivery`, once a reader task has been armed.
    ///
    /// `None` until the first `setopts({active, _})` with a known owner spawns
    /// the reader and registers the socket. Subsequent `setopts` re-arm by id;
    /// `controlling_process/2` re-targets the owner by id. A `std::sync::Mutex`
    /// so it is mutable from inside a `Resource::with_value` closure.
    delivery_id: std::sync::Mutex<Option<u64>>,
    /// Write timeout for `gen_tcp:send/2`, set by `inet:setopts({send_timeout, N})`.
    ///
    /// `None` means no timeout (indefinite, the default). `Some(ms)` races the
    /// write against a tokio timeout; on expiry the BIF returns `{error, timeout}`.
    /// If `send_timeout_close` is also set the socket is closed on timeout.
    ///
    /// OTP: `inet_drv.c` `tcp_inet_ctl(INET_REQ_SETOPTS)` stores `send_timeout`
    /// in `tcp_descriptor.send_timeout`; `tcp_send_or_shutdown` checks it before
    /// each write syscall.
    pub(crate) send_timeout_ms: std::sync::Mutex<Option<u64>>,
    /// Whether to close the socket on `send_timeout` expiry.
    ///
    /// OTP: `inet:setopts({send_timeout_close, true})`. When true, the socket
    /// is closed (not just the BIF returning `{error, timeout}`) so the
    /// connection is definitively torn down after a send stall.
    pub(crate) send_timeout_close: std::sync::Mutex<i32>,
    /// Inet-driver userspace options rather than kernel `setsockopt` values.
    /// DREAM applies framing, mode, header, line-delimiter, and packet-size
    /// behavior from this state. Options without a Tokio equivalent, such as
    /// `delay_send`, still retain their OTP round-trip value. Real consumers
    /// (ranch/cowboy/Thousand Island) both rely on the behavior and inspect the
    /// values through `getopts`.
    ///
    /// See [`SoftOpts`] for per-field OTP citations.
    pub(crate) soft_opts: std::sync::Mutex<SoftOpts>,
    // NOTE: `exit_on_close` lives in `SocketInner` (an `Arc<AtomicI32>`)
    // because `spawn_socket_reader` and `socket_recv` only receive a
    // `SocketInner` clone and need to check it at EOF time without a
    // separate channel back to `SocketState`.
}

impl SocketState {
    pub(crate) fn classic_backend_module(&self) -> Option<&'static str> {
        match self.inner.local_addr.as_ref() {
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
            self.inner.port_activity.is_none(),
            "one classic socket receives its canonical activity source once"
        );
        self.inner.port_activity = Some(source);
        self
    }

    pub(crate) fn classic_activity(
        &self,
    ) -> Option<&dreamvm_resources::port_profile::PortActivitySource> {
        self.inner.port_activity.as_ref()
    }

    /// Wrap a connected stream ([`AcceptedStream`]) in `SocketState`, splitting
    /// it into read/write halves and recording the initial owning pid.
    ///
    /// `owner` is the process that created the socket (the `accept`ing or
    /// `connect`ing process), captured from the scheduler slot at BIF entry. It
    /// seeds the owner so the owner-EOL sweep can release the fd if that process
    /// exits before any `controlling_process/2` handoff. `controlling_process/2`
    /// later re-targets it through the internal owner update. `None` is used for
    /// off-slot construction (unit tests), which the sweep never runs against.
    ///
    /// Fails with the OS error (`EMFILE` at the descriptor limit) when the
    /// option-handle dup cannot be made, so accept and connect answer
    /// `{error, emfile}` as OTP does instead of panicking.
    pub(crate) fn new(
        stream: AcceptedStream,
        owner: Option<Pid>,
        io_accounting: Arc<dreamvm_resources::io_accounting::IoAccounting>,
    ) -> std::io::Result<Self> {
        let stream = match stream {
            AcceptedStream::External(io) => {
                return Ok(Self::from_external(io, owner, io_accounting));
            }
            stream => stream,
        };
        // Cache addresses before splitting the stream. Both calls are sync
        // (getsockname / getpeername on the fd) and succeed on a connected
        // socket. On rare OS error, store None; the BIF will return {error, closed}.
        // Dup the underlying fd before splitting so we retain a handle for
        // synchronous socket-option reads/writes via socket2::SockRef.
        let socket_fd = Arc::new(SocketDescriptor::Owned(
            stream
                .owned_fd()
                .expect("ordinary stream owns its descriptor")
                .try_clone_to_owned()?,
        ));
        Ok(Self::with_descriptor(
            stream,
            owner,
            io_accounting,
            socket_fd,
        ))
    }

    pub(crate) fn from_external(
        stream: Arc<crate::socket_descriptor::ClassicExternalSocket>,
        owner: Option<Pid>,
        io_accounting: Arc<dreamvm_resources::io_accounting::IoAccounting>,
    ) -> Self {
        let descriptor = Arc::new(SocketDescriptor::External(Arc::clone(&stream)));
        Self::with_descriptor(
            AcceptedStream::External(stream),
            owner,
            io_accounting,
            descriptor,
        )
    }

    pub(crate) fn from_registered(
        stream: Arc<tokio::io::unix::AsyncFd<socket2::Socket>>,
        owner: Option<Pid>,
        io_accounting: Arc<dreamvm_resources::io_accounting::IoAccounting>,
    ) -> Self {
        let descriptor = Arc::new(SocketDescriptor::Registered(Arc::clone(&stream)));
        Self::with_descriptor(
            AcceptedStream::Registered(stream),
            owner,
            io_accounting,
            descriptor,
        )
    }

    fn with_descriptor(
        stream: AcceptedStream,
        owner: Option<Pid>,
        io_accounting: Arc<dreamvm_resources::io_accounting::IoAccounting>,
        socket_fd: Arc<SocketDescriptor>,
    ) -> Self {
        let closed = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (read_half, write_half, peer_addr, local_addr) = match stream {
            AcceptedStream::Tcp(stream) => {
                let peer = stream.peer_addr().ok().map(Endpoint::Inet);
                let local = stream.local_addr().ok().map(Endpoint::Inet);
                let (r, w) = stream.into_split();
                (OwnedReadHalf::Tcp(r), OwnedWriteHalf::tcp(w), peer, local)
            }
            AcceptedStream::Unix(stream) => {
                let peer = stream
                    .peer_addr()
                    .ok()
                    .map(|a| Endpoint::Unix(unix_addr_path(&a)));
                let local = stream
                    .local_addr()
                    .ok()
                    .map(|a| Endpoint::Unix(unix_addr_path(&a)));
                let (r, w) = stream.into_split();
                (OwnedReadHalf::Unix(r), OwnedWriteHalf::unix(w), peer, local)
            }
            AcceptedStream::External(stream) => {
                let peer = stream
                    .descriptor()
                    .address(true)
                    .ok()
                    .and_then(socket2_endpoint);
                let local = stream
                    .descriptor()
                    .address(false)
                    .ok()
                    .and_then(socket2_endpoint);
                (
                    OwnedReadHalf::External(Arc::clone(&stream)),
                    OwnedWriteHalf(Some(WriteHalfKind::External(stream))),
                    peer,
                    local,
                )
            }
            AcceptedStream::Registered(stream) => {
                let peer = stream.get_ref().peer_addr().ok().and_then(socket2_endpoint);
                let local = stream
                    .get_ref()
                    .local_addr()
                    .ok()
                    .and_then(socket2_endpoint);
                (
                    OwnedReadHalf::Registered(Arc::clone(&stream)),
                    OwnedWriteHalf(Some(WriteHalfKind::Registered(stream, Arc::clone(&closed)))),
                    peer,
                    local,
                )
            }
        };
        Self {
            inner: SocketInner {
                passive_receive: Default::default(),
                option_callback: Arc::new(std::sync::Mutex::new(())),
                allocation_context: dreamvm_alloc::capture_context()
                    .map(|context| context.with_category(dreamvm_alloc::AllocationCategory::Other)),
                port_activity: None,
                read_half: Arc::new(TokioMutex::new(Some(read_half))),
                read_handoff: Arc::new(tokio::sync::Notify::new()),
                write_half: Arc::new(TokioMutex::new(Some(write_half))),
                shutdown: Arc::new(tokio::sync::Notify::new()),
                discard_output: Arc::new(std::sync::atomic::AtomicBool::new(false)),
                closed,
                socket_fd,
                peer_addr,
                local_addr,
                // Default true: on EOF close fully, matching OTP `exitf = 1`.
                // OTP: `inet_drv.c:10904` `desc->exitf = 1` in `tcp_inet_init`.
                exit_on_close: Arc::new(std::sync::atomic::AtomicI32::new(1)),
                show_econnreset: Arc::new(std::sync::atomic::AtomicBool::new(false)),
                io_terminal: Arc::new(std::sync::Mutex::new(IoTerminal::default())),
                recv_buf: Arc::new(TokioMutex::new(Vec::new())),
                active_transition: Arc::default(),
                // Start expecting a start-line (OTP statep == 0).
                http_state: Arc::new(std::sync::atomic::AtomicU8::new(0)),
                // Default raw, mirroring SoftOpts::default().packet.
                packet_mode: Arc::new(std::sync::Mutex::new(PacketMode::Size(0))),
                header: Arc::new(std::sync::atomic::AtomicU32::new(0)),
                deliver_term: Arc::new(std::sync::atomic::AtomicI32::new(1)),
                // Default list, mirroring SoftOpts::default().binary_mode (OTP
                // gen_tcp defaults to list mode; `binary` flips it true).
                binary_mode: Arc::new(std::sync::atomic::AtomicI32::new(0)),
                // Default '\n', mirroring SoftOpts::default().line_delimiter.
                line_delimiter: Arc::new(std::sync::atomic::AtomicU8::new(b'\n')),
                packet_size: Arc::new(std::sync::atomic::AtomicU32::new(0)),
                stats: Arc::new(SocketStats::new(io_accounting)),
                // Passive until the first active arm sets the budget from the
                // requested ActiveMode.
                active_budget: Arc::new(std::sync::atomic::AtomicI64::new(0)),
                rearm: Arc::new(tokio::sync::Notify::new()),
            },
            owner: std::sync::Mutex::new(owner),
            delivery_id: std::sync::Mutex::new(None),
            send_timeout_ms: std::sync::Mutex::new(None),
            send_timeout_close: std::sync::Mutex::new(0),
            soft_opts: std::sync::Mutex::new(SoftOpts::default()),
        }
    }

    /// Replace the whole soft-option set on a freshly-created socket, honouring
    /// the full open-time option list (`{mode, _}`, `{packet, _}`, `{header, _}`,
    /// ...) passed to `gen_tcp:connect/3,4` -- or inherited from the listen
    /// socket by `accept`.
    ///
    /// OTP applies the open-time option list to the new descriptor before any
    /// data flows; DREAM's `connect`/`accept` create the `SocketState` with the
    /// defaults (list mode, raw packet, matching `gen_tcp`) and then call this to
    /// seed the open-time set. Required for real consumers: `inets` opens its
    /// httpc client and httpd acceptor sockets with `binary` at connect/listen
    /// time (`http_transport:connect/4`, `lib/inets/.../http_transport.erl:70`)
    /// and `ranch`/`cowboy` open the listen socket with `{packet, _}`; neither
    /// re-sets those via a later `setopts`, so a dropped open-time option makes
    /// the socket misparse the stream.
    ///
    /// Routes through [`Self::update_soft_opts`] so the `soft_opts` store and the
    /// reader-visible mirrors (`packet_mode`, `binary_mode`, `header`) stay in
    /// lock-step.
    pub(crate) fn set_soft_opts(&self, opts: SoftOpts) {
        // Three of the stored options also drive live behaviour on a connected
        // socket -- the send path reads `send_timeout`, the FIN handler reads
        // `exit_on_close` -- so installing an inherited store must seed those
        // too. Without this an accepted socket answered the listener's stored
        // values but behaved as if they were the defaults.
        self.set_send_timeout_ms(opts.send_timeout_ms);
        self.set_send_timeout_close(opts.send_timeout_close);
        self.set_exit_on_close(opts.exit_on_close);
        self.update_soft_opts(|so| *so = opts);
    }

    /// Borrow the handles for synchronous observations inside the resource loan.
    pub(crate) fn inner(&self) -> &SocketInner {
        &self.inner
    }

    /// Clone the inner socket handles so the caller can drive async operations
    /// outside a `Resource::with_value` closure boundary. The clone shares the
    /// same underlying halves (clones the inner `Arc`s).
    pub(crate) fn clone_inner(&self) -> SocketInner {
        self.inner.clone()
    }

    /// Return the current controlling process pid, if one has been assigned.
    pub(crate) fn owner(&self) -> Option<Pid> {
        self.owner.lock().expect("owner mutex poisoned").clone()
    }

    /// Set the controlling process pid (the target of active-mode messages).
    ///
    /// Called by `gen_tcp:controlling_process/2` to re-target ownership.
    pub(crate) fn set_owner(&self, pid: Pid) {
        *self.owner.lock().expect("owner mutex poisoned") = Some(pid);
    }

    /// Return the active-mode delivery registration id, if a reader is armed.
    pub(crate) fn delivery_id(&self) -> Option<u64> {
        *self.delivery_id.lock().expect("delivery_id mutex poisoned")
    }

    /// Record the active-mode delivery registration id (first arming only).
    pub(crate) fn set_delivery_id(&self, id: u64) {
        *self.delivery_id.lock().expect("delivery_id mutex poisoned") = Some(id);
    }

    /// Return the send timeout in milliseconds, if set.
    pub(crate) fn send_timeout_ms(&self) -> Option<u64> {
        *self
            .send_timeout_ms
            .lock()
            .expect("send_timeout_ms mutex poisoned")
    }

    /// Set the send timeout in milliseconds. `None` clears it (no timeout).
    pub(crate) fn set_send_timeout_ms(&self, ms: Option<u64>) {
        *self
            .send_timeout_ms
            .lock()
            .expect("send_timeout_ms mutex poisoned") = ms;
    }

    /// Return whether the socket should be closed on send timeout.
    pub(crate) fn send_timeout_close(&self) -> bool {
        self.send_timeout_close_word() != 0
    }

    /// Read the original driver word without normalizing its boolean policy.
    pub(crate) fn send_timeout_close_word(&self) -> i32 {
        *self
            .send_timeout_close
            .lock()
            .expect("send_timeout_close mutex poisoned")
    }

    /// Set the send_timeout_close flag.
    pub(crate) fn set_send_timeout_close(&self, val: i32) {
        *self
            .send_timeout_close
            .lock()
            .expect("send_timeout_close mutex poisoned") = val;
    }

    /// Return a clone of the current soft inet-driver options.
    pub(crate) fn soft_opts(&self) -> SoftOpts {
        self.soft_opts
            .lock()
            .expect("soft_opts mutex poisoned")
            .clone()
    }

    /// Apply a mutation to the stored soft inet-driver options.
    ///
    /// Mirrors the resulting `packet` mode, `binary | list` mode,
    /// `{header, N}`, `{packet_size, N}`, and `{show_econnreset, Bool}` into the
    /// shared reader state so the active-mode
    /// reader task observes a mid-stream `setopts({packet, _})` /
    /// `setopts({mode, _})` / `setopts({header, _})` on its next frame. The
    /// copies are kept in lock-step here (the single write point), so the reader
    /// never sees a stale mode.
    pub(crate) fn update_soft_opts(&self, f: impl FnOnce(&mut SoftOpts)) {
        let mut opts = self.soft_opts.lock().expect("soft_opts mutex poisoned");
        f(&mut opts);
        *self
            .inner
            .packet_mode
            .lock()
            .expect("packet_mode mutex poisoned") = opts.packet.clone();
        self.inner
            .binary_mode
            .store(opts.binary_mode, std::sync::atomic::Ordering::Relaxed);
        self.inner
            .header
            .store(opts.header, std::sync::atomic::Ordering::Relaxed);
        self.inner
            .deliver_term
            .store(opts.deliver_term, std::sync::atomic::Ordering::Relaxed);
        self.inner
            .line_delimiter
            .store(opts.line_delimiter, std::sync::atomic::Ordering::Relaxed);
        self.inner
            .packet_size
            .store(opts.packet_size, std::sync::atomic::Ordering::Relaxed);
        self.inner
            .show_econnreset
            .store(opts.show_econnreset, std::sync::atomic::Ordering::Relaxed);
    }

    /// Set the `exit_on_close` flag.
    ///
    /// OTP: set via `INET_LOPT_EXITONCLOSE` in `inet_set_opts`
    /// (`erts/emulator/drivers/common/inet_drv.c:7009`).
    pub(crate) fn set_exit_on_close(&self, val: i32) {
        self.inner
            .exit_on_close
            .store(val, std::sync::atomic::Ordering::Relaxed);
    }
}

/// Spawn a tokio reader task that pumps the socket's read half into the
/// active-mode delivery channel.
///
/// ## No mutex held across `.await`
///
/// The read half lives behind `Arc<tokio::sync::Mutex<Option<OwnedReadHalf>>>`.
/// At task start the task acquires the tokio lock *once*, takes the read half
/// out of the `Option`, and then releases the lock. From that point on the task
/// owns the read half directly and loops with `tokio::select!` over
/// `shutdown.notified()` vs `read_half.read()` -- no mutex is held across any
/// `.await` in the loop. This avoids the blocking-inside-async antipattern that
/// the original `lock().await` held-across-`select!` posed.
///
/// `socket_close` signals `shutdown.notify_waiters()`. Terminal read transitions
/// share that wake after recording their durable I/O state. The active reader
/// exits through that state, while an explicit-close waiter re-arms after a
/// terminal-only wake. The reader drops the read half when it exits. The write
/// half drops when the last `Arc` clone of `SocketInner` releases after the
/// resource table entry is removed.
///
/// Using the read half (not a full duplex lock) means a concurrent `send` on
/// the write half is never blocked by this reader. In active mode
/// the reader has exclusive ownership of the read half; `socket_recv` is only
/// called in passive mode (mutually exclusive with the reader task).
///
/// OTP analogue: the inet driver's `tcp_inet_input` read callback that, in
/// active mode, posts `{tcp, S, Data}` / `{tcp_closed, S}` to the owner
/// (`erts/emulator/drivers/common/inet_drv.c`).
/// Translate an [`ActiveMode`] into the reader's framing-budget sentinel:
/// `Passive` -> `0` (buffer raw), `Once` -> `1`, `Multi(n)` -> `n`, `True` ->
/// `-1` (unlimited). See [`SocketInner::active_budget`].
pub(crate) fn active_budget_for(mode: dreamvm_resources::socket_delivery::ActiveMode) -> i64 {
    use dreamvm_resources::socket_delivery::ActiveMode;
    match mode {
        ActiveMode::Passive => 0,
        ActiveMode::Once => 1,
        ActiveMode::Multi(n) => i64::from(n),
        ActiveMode::True => -1,
        ActiveMode::DriverWord(word) => {
            if word == 0 {
                0
            } else {
                -1
            }
        }
    }
}
