//! Selected linked inet driver state for a BEAM Port.
//!
//! `open_port({spawn_driver, Name}, Opts)` starts a linked driver descriptor.
//! The descriptor has no socket yet: pinned OTP's `tcp_inet_start` and
//! `udp_inet_start` allocate their descriptor, while `INET_REQ_OPEN` in the
//! later `port_control` call opens the host socket. The owning `PortTable`
//! retains this value under the exact BEAM Port identity and closes it with
//! the Port. No process term crosses this boundary.

/// Linked inet driver selected by the command's first space-delimited word.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum InetDriverProtocol {
    /// OTP's linked `tcp_inet` driver.
    Tcp,
    /// OTP's linked `udp_inet` driver.
    Udp,
}

/// One started, not-yet-opened linked inet port driver.
///
/// A future control transaction will transition this descriptor into a live
/// socket only after its reply has a committed caller destination. Until then,
/// dropping it has no host socket effect.
pub struct InetDriverPort {
    /// Shared runnable-task count for immediate controls on this descriptor.
    profile_active_workers: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    activity: Option<dreamvm_resources::port_profile::PortActivitySource>,
    tcp_callback: std::sync::Arc<crate::ClassicTcpCallback>,
    protocol: InetDriverProtocol,
    name: String,
    binary_mode: bool,
    socket: Option<InetDriverSocket>,
    opened_family: Option<u8>,
    opened_type: Option<u8>,
    socket_generation: u64,
    state: InetDriverState,
    local_options: InetDriverLocalOptions,
    next_reference: u16,
    name_override: Option<crate::resource::Endpoint>,
    peer_override: Option<crate::resource::Endpoint>,
}

/// Host socket state needed by linked-driver control and later accept.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum InetDriverState {
    Unopened,
    Open,
    Listening,
    Connecting,
    Connected,
}

// Registration retains the original descriptor; Arc clones never duplicate
// its OS handle. The accepted CONNECT future borrows this same allocation.
enum InetDriverSocket {
    Plain(socket2::Socket),
    External(std::sync::Arc<crate::socket_descriptor::ClassicSocket>),
    Registered(std::sync::Arc<tokio::io::unix::AsyncFd<socket2::Socket>>),
}

impl InetDriverSocket {
    fn local_addr(&self) -> std::io::Result<socket2::SockAddr> {
        match self {
            Self::Plain(s) => s.local_addr(),
            Self::Registered(s) => s.get_ref().local_addr(),
            Self::External(s) => s.with_descriptor(|descriptor| descriptor.address(false)),
        }
    }
    fn peer_addr(&self) -> std::io::Result<socket2::SockAddr> {
        match self {
            Self::Plain(s) => s.peer_addr(),
            Self::Registered(s) => s.get_ref().peer_addr(),
            Self::External(s) => s.with_descriptor(|descriptor| descriptor.address(true)),
        }
    }
    fn bind(&self, address: &socket2::SockAddr) -> std::io::Result<()> {
        match self {
            Self::Plain(s) => s.bind(address),
            Self::Registered(s) => s.get_ref().bind(address),
            Self::External(s) => s.with_descriptor(|descriptor| descriptor.bind(address)),
        }
    }
    fn listen(&self, backlog: i32) -> std::io::Result<()> {
        match self {
            Self::Plain(s) => s.listen(backlog),
            Self::Registered(s) => s.get_ref().listen(backlog),
            Self::External(s) => s.with_descriptor(|descriptor| descriptor.listen(backlog)),
        }
    }
    fn connect(&self, address: &socket2::SockAddr) -> std::io::Result<()> {
        match self {
            Self::Plain(s) => s.connect(address),
            Self::Registered(s) => s.get_ref().connect(address),
            Self::External(s) => s.with_descriptor(|descriptor| descriptor.connect(address)),
        }
    }
    fn apply_option(&self, option: &crate::tcp::ConnectKernelOpt) -> std::io::Result<()> {
        match self {
            Self::Plain(s) => option.apply(s),
            Self::Registered(s) => option.apply(s.get_ref()),
            Self::External(s) => s.with_descriptor(|descriptor| option.apply_external(descriptor)),
        }
    }
    fn kernel_opts(&self, request: &[u8]) -> crate::resource::KernelOptSnapshot {
        match self {
            Self::Plain(s) => crate::inet_getopts::read_linked_kernel_opts(s, request),
            Self::Registered(s) => {
                crate::inet_getopts::read_linked_kernel_opts(s.get_ref(), request)
            }
            Self::External(s) => s.with_descriptor(|descriptor| {
                crate::inet_getopts::read_linked_external_kernel_opts(descriptor, request)
            }),
        }
    }
}
impl std::os::fd::AsRawFd for InetDriverSocket {
    fn as_raw_fd(&self) -> std::os::fd::RawFd {
        match self {
            Self::Plain(s) => s.as_raw_fd(),
            Self::Registered(s) => s.get_ref().as_raw_fd(),
            Self::External(s) => s.as_raw_fd(),
        }
    }
}

/// One parsed FDOPEN callback before host admission.
#[doc(hidden)]
pub struct InetDriverFdopenRequest {
    descriptor: FdopenDescriptor,
    generation: u64,
    next_generation: u64,
    state: InetDriverState,
}

#[derive(Clone, Copy)]
pub(crate) struct FdopenDescriptor {
    pub(crate) fd: i32,
    pub(crate) bound: bool,
    pub(crate) family: u8,
    pub(crate) kind: u8,
}
impl FdopenDescriptor {
    pub(crate) fn parse(
        protocol: InetDriverProtocol,
        data: &[u8],
    ) -> Result<Self, InetDriverOpenError> {
        use InetDriverOpenError as Error;
        if !matches!(data.len(), 6 | 10) {
            return Err(Error::Invalid);
        }
        if !matches!(data[0], 1 | 2 | 5) {
            return Err(Error::UnsupportedFamily);
        }
        if (protocol == InetDriverProtocol::Tcp && data[1] != 1) || !matches!(data[1], 1 | 2) {
            return Err(Error::Invalid);
        }
        Ok(Self {
            fd: i32::from_be_bytes([data[2], data[3], data[4], data[5]]),
            bound: data.len() == 6 || data[6..10] != [0, 0, 0, 0],
            family: data[0],
            kind: data[1],
        })
    }
    pub(crate) fn inspect(self) -> Result<(bool, bool), InetDriverOpenError> {
        use InetDriverOpenError as Error;
        let descriptor = crate::socket_descriptor::Nonowning(self.fd);
        let local = if self.bound {
            let address = descriptor.address(false).map_err(Error::Host)?;
            if !match self.family {
                1 => address.is_ipv4(),
                2 => address.is_ipv6(),
                5 => address.is_unix(),
                _ => false,
            } {
                return Err(Error::Invalid);
            }
            Some(address)
        } else {
            descriptor.address(false).ok()
        };
        let has_peer = descriptor.address(true).is_ok();
        let datagram_ready = has_peer
            || local
                .and_then(crate::resource::socket2_endpoint)
                .is_some_and(|address| match address {
                    crate::resource::Endpoint::Inet(address) => address.port() != 0,
                    crate::resource::Endpoint::Unix(path) => !path.is_empty(),
                });
        Ok((self.kind == 1 && has_peer, datagram_ready))
    }
}

/// Backing required by the admitted original external descriptor.
#[doc(hidden)]
pub enum InetDriverFdopenResult {
    /// Unconnected stream or unbound datagram retains the OPEN control owner.
    Open,
    /// Connected stream uses the canonical TCP owner.
    Connected,
    /// Datagram uses the canonical UDP owner.
    Datagram,
}

/// Parsed CONNECT address and deadline, without a socket effect.
#[doc(hidden)]
pub struct InetDriverConnectRequest {
    address: socket2::SockAddr,
    generation: u64,
    timeout: Option<u32>,
    state: InetDriverState,
}

/// The original nonblocking connect's terminal disposition.
#[doc(hidden)]
#[derive(Debug)]
pub enum InetDriverConnectOutcome {
    /// The same descriptor is connected and can become canonical backing.
    Connected,
    /// The original descriptor remains open after a host refusal.
    Failed(std::io::Error),
    /// inet_drv closes an unusable connecting descriptor on its deadline.
    TimedOut,
}

/// An admitted CONNECT either completes synchronously or owns one readiness wait.
#[doc(hidden)]
pub enum InetDriverConnectStart {
    /// The host syscall produced an immediate result for port_control.
    Immediate(InetDriverConnectOutcome),
    /// The original descriptor and caller token remain in the Port operation.
    Pending(std::pin::Pin<Box<dyn std::future::Future<Output = InetDriverConnectOutcome> + Send>>),
}

/// Source-free address and socket identity for a later admitted bind effect.
///
/// Parsing this request has no socket effect. A scheduler-owned settlement
/// must validate `socket_generation` against the same live PortTable slot
/// immediately before binding the sole socket.
pub struct InetDriverBindRequest {
    address: Option<socket2::SockAddr>,
    requested_port: u16,
    socket_generation: u64,
    state: InetDriverState,
}

impl InetDriverBindRequest {
    /// Owned host address to pass to the admitted socket bind, or None if disconnecting.
    #[must_use]
    pub fn address(&self) -> Option<&socket2::SockAddr> {
        self.address.as_ref()
    }

    /// Whether this request represents a datagram disconnect.
    #[must_use]
    pub fn is_disconnect(&self) -> bool {
        self.address.is_none()
    }

    /// Requested network port, or zero for a local socket path.
    #[must_use]
    pub fn requested_port(&self) -> u16 {
        self.requested_port
    }

    /// Socket generation that must match before the effect begins.
    #[must_use]
    pub fn socket_generation(&self) -> u64 {
        self.socket_generation
    }
}

/// Private `INET_REQ_BIND` rejection before or after admitted host work.
#[derive(Debug)]
pub enum InetDriverBindError {
    /// Request data was too short or held a malformed address.
    Invalid,
    /// The descriptor has no socket opened by `INET_REQ_OPEN`.
    BadPort,
    /// The address tag is unsupported by the pinned driver or host.
    UnsupportedFamily,
    /// The host rejected the admitted bind or address conversion.
    Host(std::io::Error),
}

/// One admitted bind attempt on the exact saved linked-driver socket.
#[derive(Debug)]
pub enum InetDriverBindEffectResult {
    /// The port's socket changed after its address request was parsed.
    Stale,
    /// The single host bind finished with an OTP private reply disposition.
    Finished(Result<u16, InetDriverBindError>),
}

/// Source-free backlog and socket generation for an admitted LISTEN effect.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct InetDriverListenRequest {
    backlog: u16,
    socket_generation: u64,
    state: InetDriverState,
}

impl InetDriverListenRequest {
    /// Unsigned `get_int16` backlog passed to the host socket.
    #[must_use]
    pub fn backlog(&self) -> u16 {
        self.backlog
    }

    /// Generation of the exact opened socket that may be listened on.
    #[must_use]
    pub fn socket_generation(&self) -> u64 {
        self.socket_generation
    }
}

/// OTP private rejection for `INET_REQ_LISTEN`.
#[derive(Debug)]
pub enum InetDriverListenError {
    /// No TCP socket has been opened, or the driver is not TCP.
    BadPort,
    /// The request is not exactly two backlog bytes.
    Invalid,
    /// The host rejected `listen(2)` on the sole socket.
    Host(std::io::Error),
}

/// Result of one admitted LISTEN on the exact saved linked-driver socket.
#[derive(Debug)]
pub enum InetDriverListenEffectResult {
    /// The socket was replaced or closed before the effect began.
    Stale,
    /// The single host call completed with a private reply disposition.
    Finished(Result<(), InetDriverListenError>),
}

/// Descriptor-local fields initialized by OTP's `inet_start`.
///
/// These fields retain the exact signed or wrapping C assignment made by
/// `inet_set_opts`. Later GETOPTS, framing, and delivery consumers must read
/// this single descriptor state rather than a second option registry.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct InetDriverLocalOptions {
    /// Original passive, active or once delivery mode before socket promotion.
    pub active: i32,
    /// Remaining original numeric-active credit before socket promotion.
    pub active_count: i16,
    /// Number of packet bytes delivered as a list header.
    pub header: u32,
    /// `INET_MODE_LIST` or `INET_MODE_BINARY`, stored as its raw C integer.
    pub mode: i32,
    /// `INET_DELIVER_TERM` or `INET_DELIVER_PORT` raw C integer.
    pub deliver: i32,
    /// Driver receive buffer hint, clamped to at least one.
    pub buffer: i32,
    /// OTP packet parser selector.
    pub packet: i32,
    /// Maximum packet size, with OTP's unsigned assignment semantics.
    pub packet_size: u32,
    /// Whether active close exits the port, stored as the raw C integer.
    pub exit_on_close: i32,
    /// Byte delimiter used by line packet mode.
    pub line_delimiter: u8,
}

impl Default for InetDriverLocalOptions {
    fn default() -> Self {
        Self {
            active: 0,
            active_count: 0,
            header: 0,
            mode: 0,
            deliver: 1,
            buffer: 9216,
            packet: 0,
            packet_size: 0,
            exit_on_close: 1,
            line_delimiter: b'\n',
        }
    }
}

/// A SETOPTS record needs a control family not yet selected by this driver.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct UnsupportedInetDriverOption;

/// Failure while building a source-free linked-driver GETOPTS reply.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum InetDriverGetoptsError {
    /// A valid option needs a host, event, or message-aware read path.
    Unsupported,
    /// OTP rejects the option ID or reply exceeds its 64 KiB bound.
    Invalid,
    /// Reply storage could not be reserved before returning to the caller.
    Storage,
}

/// Failure while reading the linked driver's `INET_REQ_NAME` reply.
#[derive(Debug)]
pub enum InetDriverNameError {
    /// OTP's unopened descriptor produces the host bad-file-descriptor reply.
    Unopened,
    /// The host rejected `getsockname`.
    Host(std::io::Error),
    /// The returned family cannot be encoded in OTP's address grammar.
    Invalid,
    /// Reply storage could not be reserved before the caller result.
    Storage,
}

/// Borrowing transaction for descriptor-local SETOPTS fields.
///
/// Parsing changes only this copied snapshot. `commit` publishes every field
/// together after the caller's `[INET_REP_OK]` result has been installed.
#[must_use = "commit options only after the control reply is installed"]
pub struct PreparedInetDriverSetopts<'driver> {
    driver: &'driver mut InetDriverPort,
    options: InetDriverLocalOptions,
    accepted: bool,
    passive_notices: usize,
}

impl PreparedInetDriverSetopts<'_> {
    /// Whether OTP returns `[INET_REP_OK]` for the parsed option sequence.
    #[must_use]
    pub fn accepted(&self) -> bool {
        self.accepted
    }

    /// Original numeric-active transitions that require a passive notice.
    #[doc(hidden)]
    #[must_use]
    pub fn passive_notices(&self) -> usize {
        self.passive_notices
    }

    /// Publish the parsed descriptor-local options without allocation.
    pub fn commit(self) {
        self.driver.local_options = self.options;
    }
}

/// OTP control error selected before any driver-state mutation.
#[derive(Debug)]
pub enum InetDriverOpenError {
    /// `INET_REQ_OPEN` ran after a socket was already opened.
    BadSequence,
    /// Malformed family, type, protocol, or payload length.
    Invalid,
    /// The requested address family is not supported by this host build.
    UnsupportedFamily,
    /// The requested socket protocol is not supported by this driver.
    UnsupportedProtocol,
    /// The host rejected socket creation or nonblocking setup.
    Host(std::io::Error),
    /// The nonwrapping socket generation has been exhausted.
    ResourceLimit,
}

/// Unpublished socket owned by one borrowing driver-open transaction.
///
/// Dropping this value closes the candidate socket without changing the
/// driver. `commit` is allocation-free after the caller has installed the
/// exact `[INET_REP_OK]` destination and armed its continuation.
#[must_use = "commit the socket only after the control reply is installed"]
pub struct PreparedInetDriverOpen<'driver> {
    driver: &'driver mut InetDriverPort,
    socket: socket2::Socket,
    family_tag: u8,
    type_tag: u8,
    generation: u64,
}

impl PreparedInetDriverOpen<'_> {
    /// Publish the exact prepared socket under its sole PortTable owner.
    pub fn commit(self) {
        debug_assert!(self.driver.socket.is_none());
        self.driver.socket = Some(InetDriverSocket::Plain(self.socket));
        self.driver.opened_family = Some(self.family_tag);
        self.driver.opened_type = Some(self.type_tag);
        self.driver.socket_generation = self.generation;
        self.driver.state = InetDriverState::Open;
    }
}

fn encode_name_endpoint(
    endpoint: &crate::resource::Endpoint,
) -> Result<Vec<u8>, InetDriverNameError> {
    use InetDriverNameError as Error;
    let size = match endpoint {
        crate::resource::Endpoint::Inet(address) => {
            if address.is_ipv4() {
                8
            } else {
                20
            }
        }
        crate::resource::Endpoint::Unix(path) => 3 + path.len(),
    };
    let mut reply = Vec::new();
    reply.try_reserve_exact(size).map_err(|_| Error::Storage)?;
    reply.push(1);
    match endpoint {
        crate::resource::Endpoint::Inet(address) => {
            reply.push(if address.is_ipv4() { 1 } else { 2 });
            reply.extend_from_slice(&address.port().to_be_bytes());
            match address.ip() {
                std::net::IpAddr::V4(ip) => reply.extend_from_slice(&ip.octets()),
                std::net::IpAddr::V6(ip) => reply.extend_from_slice(&ip.octets()),
            }
        }
        crate::resource::Endpoint::Unix(path) => {
            let size = u8::try_from(path.len()).map_err(|_| Error::Invalid)?;
            reply.extend_from_slice(&[5, size]);
            reply.extend_from_slice(path);
        }
    }
    Ok(reply)
}

fn encode_name_sockaddr(address: &socket2::SockAddr) -> Result<Vec<u8>, InetDriverNameError> {
    use InetDriverNameError as Error;
    use std::net::SocketAddr;
    let mut reply = Vec::new();
    match address.as_socket() {
        Some(SocketAddr::V4(address)) => {
            reply.try_reserve_exact(8).map_err(|_| Error::Storage)?;
            reply.extend_from_slice(&[1, 1]);
            reply.extend_from_slice(&address.port().to_be_bytes());
            reply.extend_from_slice(&address.ip().octets());
        }
        Some(SocketAddr::V6(address)) => {
            reply.try_reserve_exact(20).map_err(|_| Error::Storage)?;
            reply.extend_from_slice(&[1, 2]);
            reply.extend_from_slice(&address.port().to_be_bytes());
            reply.extend_from_slice(&address.ip().octets());
        }
        #[cfg(not(target_os = "wasi"))]
        None if address.is_unix() => {
            #[cfg(unix)]
            {
                use std::os::unix::ffi::OsStrExt;
                let pathname = address
                    .as_pathname()
                    .map(|path| path.as_os_str().as_bytes());
                let abstract_name = address.as_abstract_namespace();
                let byte_len = if let Some(pathname) = pathname {
                    pathname.len()
                } else if let Some(abstract_name) = abstract_name {
                    1 + abstract_name.len()
                } else {
                    0
                };
                let byte_len = u8::try_from(byte_len).map_err(|_| Error::Invalid)?;
                reply
                    .try_reserve_exact(3 + usize::from(byte_len))
                    .map_err(|_| Error::Storage)?;
                reply.extend_from_slice(&[1, 5, byte_len]);
                if let Some(pathname) = pathname {
                    reply.extend_from_slice(pathname);
                } else if let Some(abstract_name) = abstract_name {
                    reply.push(0);
                    reply.extend_from_slice(abstract_name);
                }
            }
            #[cfg(not(unix))]
            return Err(Error::Invalid);
        }
        None => return Err(Error::Invalid),
    }
    Ok(reply)
}

fn encode_sockaddr_addrs(address: &socket2::SockAddr) -> Result<Vec<u8>, &'static str> {
    use std::net::SocketAddr;
    let mut reply = Vec::new();
    match address.as_socket() {
        Some(SocketAddr::V4(addr)) => {
            reply.try_reserve_exact(8).map_err(|_| "einval")?;
            reply.push(1);
            reply.push(1);
            reply.extend_from_slice(&addr.port().to_be_bytes());
            reply.extend_from_slice(&addr.ip().octets());
            Ok(reply)
        }
        Some(SocketAddr::V6(addr)) => {
            reply.try_reserve_exact(20).map_err(|_| "einval")?;
            reply.push(1);
            reply.push(2);
            reply.extend_from_slice(&addr.port().to_be_bytes());
            reply.extend_from_slice(&addr.ip().octets());
            Ok(reply)
        }
        #[cfg(not(target_os = "wasi"))]
        None if address.is_unix() => {
            #[cfg(unix)]
            {
                use std::os::unix::ffi::OsStrExt;
                let pathname = address
                    .as_pathname()
                    .map(|path| path.as_os_str().as_bytes());
                let abstract_name = address.as_abstract_namespace();
                let byte_len = if let Some(pathname) = pathname {
                    pathname.len()
                } else if let Some(abstract_name) = abstract_name {
                    1 + abstract_name.len()
                } else {
                    0
                };
                let byte_len = u8::try_from(byte_len).map_err(|_| "einval")?;
                reply
                    .try_reserve_exact(3 + usize::from(byte_len))
                    .map_err(|_| "einval")?;
                reply.push(1);
                reply.push(5);
                reply.push(byte_len);
                if let Some(pathname) = pathname {
                    reply.extend_from_slice(pathname);
                } else if let Some(abstract_name) = abstract_name {
                    reply.push(0);
                    reply.extend_from_slice(abstract_name);
                }
                Ok(reply)
            }
            #[cfg(not(unix))]
            Err("einval")
        }
        _ => Err("einval"),
    }
}

impl InetDriverPort {
    /// Build the source-free descriptor before publication in the port table.
    #[must_use]
    pub fn new(protocol: InetDriverProtocol, name: String, binary_mode: bool) -> Self {
        Self {
            profile_active_workers: std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            activity: None,
            tcp_callback: crate::ClassicTcpCallback::new(),
            protocol,
            name,
            binary_mode,
            socket: None,
            opened_family: None,
            opened_type: None,
            socket_generation: 0,
            state: InetDriverState::Unopened,
            local_options: InetDriverLocalOptions::default(),
            next_reference: 0,
            name_override: None,
            peer_override: None,
        }
    }

    /// Active alias override for local sockname, if set via SETNAME.
    #[must_use]
    pub fn name_override(&self) -> Option<crate::resource::Endpoint> {
        self.name_override.clone()
    }

    /// Update the local sockname alias override.
    pub fn set_name_override(&mut self, endpoint: Option<crate::resource::Endpoint>) {
        self.name_override = endpoint;
    }

    /// Active alias override for peername, if set via SETPEER.
    #[must_use]
    pub fn peer_override(&self) -> Option<crate::resource::Endpoint> {
        self.peer_override.clone()
    }

    /// Update the peername alias override.
    pub fn set_peer_override(&mut self, endpoint: Option<crate::resource::Endpoint>) {
        self.peer_override = endpoint;
    }

    /// Address family tag selected by `INET_REQ_OPEN` or `INET_REQ_FDOPEN`, if open.
    #[must_use]
    pub fn opened_family(&self) -> Option<u8> {
        self.opened_family
    }

    /// Bind the original Port's callback and later stream accounting at birth.
    #[doc(hidden)]
    #[must_use]
    pub fn with_activity_source(
        mut self,
        source: dreamvm_resources::port_profile::PortActivitySource,
    ) -> Self {
        self.profile_active_workers = source.active_workers();
        self.activity = Some(source);
        self
    }

    /// Borrow the same original source for a connected backing transition.
    #[doc(hidden)]
    #[must_use]
    pub fn activity_source(&self) -> Option<&dreamvm_resources::port_profile::PortActivitySource> {
        self.activity.as_ref()
    }

    /// Share the exact port's immediate-control activity count with PortTable.
    #[doc(hidden)]
    #[must_use]
    pub fn profile_active_workers(&self) -> std::sync::Arc<std::sync::atomic::AtomicUsize> {
        std::sync::Arc::clone(&self.profile_active_workers)
    }

    /// Driver protocol selected by the OTP linked-driver lookup.
    #[must_use]
    pub fn protocol(&self) -> InetDriverProtocol {
        self.protocol
    }

    /// Exact command retained for `port_info(Port, name)`.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Port delivery mode selected by the `binary` open option.
    #[must_use]
    pub fn binary_mode(&self) -> bool {
        self.binary_mode
    }

    /// Whether `INET_REQ_OPEN` has committed a host socket.
    #[must_use]
    pub fn has_socket(&self) -> bool {
        self.socket.is_some()
    }

    /// OTP `erts_raw_port_command` sends profiler ETF bytes through the
    /// driver's ordinary output callback. Only a connected TCP descriptor can
    /// produce stream output. Keep the state match exhaustive so a connected
    /// descriptor cannot inherit the no-output disposition.
    #[must_use]
    pub fn selected_profile_output_is_unconnected(&self) -> bool {
        match self.state {
            InetDriverState::Unopened
            | InetDriverState::Open
            | InetDriverState::Listening
            | InetDriverState::Connecting => true,
            InetDriverState::Connected => false,
        }
    }

    /// Current descriptor-local options owned by this linked port.
    #[must_use]
    pub fn local_options(&self) -> InetDriverLocalOptions {
        self.local_options
    }

    /// Build `INET_REQ_GETOPTS` for descriptor-local option IDs.
    ///
    /// OTP emits one status byte followed by five bytes per supported ID in
    /// request order. Any invalid ID discards the partial reply. The host
    /// option family remains a separate selected producer and is explicitly
    /// rejected until its socket and error semantics are available.
    ///
    /// # Errors
    ///
    /// Returns `Invalid` for an unknown ID or a reply exceeding the bounded
    /// byte limit, `Unsupported` for a host option outside this local producer,
    /// or `Storage` if reply reservation fails. No partial reply is returned.
    pub fn local_getopts(&self, ids: &[u8]) -> Result<Vec<u8>, InetDriverGetoptsError> {
        let reply_len = ids
            .iter()
            .try_fold(1usize, |length, id| {
                length.checked_add(if *id == 3 {
                    9
                } else if *id == 22 && self.local_options.active == 3 {
                    7
                } else {
                    5
                })
            })
            .ok_or(InetDriverGetoptsError::Invalid)?;
        if reply_len > 64 * 1024 {
            return Err(InetDriverGetoptsError::Invalid);
        }
        let mut reply = Vec::new();
        reply
            .try_reserve_exact(reply_len)
            .map_err(|_| InetDriverGetoptsError::Storage)?;
        reply.push(1);
        let kernel = ids
            .iter()
            .any(|id| matches!(*id, 0..=4 | 6..=10 | 16..=18 | 41 | 43 | 44 | 46 | 47 | 51..=53))
            .then(|| self.socket.as_ref().map(|socket| socket.kernel_opts(ids)))
            .flatten();
        for &id in ids {
            if matches!(id, 0..=4 | 6..=10 | 16..=18 | 41 | 43 | 44 | 46 | 47 | 51..=53) {
                if let Some(kernel) = &kernel {
                    if id == 3 {
                        if let Some((enabled, seconds)) = kernel.linger {
                            reply.push(id);
                            reply.extend_from_slice(&u32::from(enabled).to_be_bytes());
                            reply.extend_from_slice(&seconds.to_be_bytes());
                        }
                        continue;
                    }
                    let value = match id {
                        0 => kernel.reuseaddr.map(u32::from),
                        1 => kernel.keepalive.map(u32::from),
                        2 => kernel.dontroute.map(u32::from),
                        4 => kernel.broadcast.map(u32::from),
                        6 => kernel.sndbuf.map(|value| value as u32),
                        7 => kernel.recbuf.map(|value| value as u32),
                        8 => kernel.priority.map(|value| value as u32),
                        9 => kernel.tos,
                        10 => kernel.nodelay.map(u32::from),
                        16 => kernel.only_v6.map(u32::from),
                        17 | 18 => kernel.reuseport.map(u32::from),
                        41 => kernel.tclass,
                        43 => kernel.recvtos.map(u32::from),
                        44 => kernel.recvtclass.map(u32::from),
                        46 => kernel.ttl,
                        47 => kernel.recvttl.map(u32::from),
                        51 => kernel.keepcnt,
                        52 => kernel.keepidle,
                        53 => kernel.keepintvl,
                        _ => None,
                    };
                    if let Some(value) = value {
                        reply.push(id);
                        reply.extend_from_slice(&value.to_be_bytes());
                    }
                }
                continue;
            }
            let value = match id {
                20 => self.local_options.buffer as u32,
                21 => self.local_options.header,
                22 => self.local_options.active as u32,
                23 => self.local_options.packet as u32,
                24 => self.local_options.mode as u32,
                25 => self.local_options.deliver as u32,
                26 => self.local_options.exit_on_close as u32,
                32 => self.local_options.packet_size,
                0..=28 | 30..=39 | 41..=54 | 99 => {
                    return Err(InetDriverGetoptsError::Unsupported);
                }
                _ => return Err(InetDriverGetoptsError::Invalid),
            };
            reply.push(id);
            reply.extend_from_slice(&value.to_be_bytes());
            if id == 22 && self.local_options.active == 3 {
                reply.extend_from_slice(&self.local_options.active_count.to_be_bytes());
            }
        }
        Ok(reply)
    }

    /// Read and encode the socket's local address for `INET_REQ_NAME`.
    ///
    /// OTP ignores the request payload. This returns the full private byte
    /// reply, including status 1, without changing socket or descriptor state.
    ///
    /// # Errors
    ///
    /// Returns `Unopened` without a socket, `Host` if the local-address query
    /// fails, `Invalid` for an unrepresentable address, or `Storage` if reply
    /// reservation fails. Descriptor state remains unchanged.
    pub fn local_name_reply(&self) -> Result<Vec<u8>, InetDriverNameError> {
        use InetDriverNameError as Error;
        if let Some(endpoint) = &self.name_override {
            return encode_name_endpoint(endpoint);
        }
        let socket = self.socket.as_ref().ok_or(Error::Unopened)?;
        let address = socket.local_addr().map_err(Error::Host)?;
        encode_name_sockaddr(&address)
    }

    /// Read and encode the socket's peer address for `INET_REQ_PEER`.
    ///
    /// # Errors
    ///
    /// Returns [`InetDriverNameError::Unopened`] if the socket is unconnected or not
    /// yet opened, or [`InetDriverNameError::Host`] if the kernel query fails.
    pub fn local_peer_reply(&self) -> Result<Vec<u8>, InetDriverNameError> {
        use InetDriverNameError as Error;
        if !self.is_connected() {
            return Err(Error::Unopened);
        }
        if let Some(endpoint) = &self.peer_override {
            return encode_name_endpoint(endpoint);
        }
        let socket = self.socket.as_ref().ok_or(Error::Unopened)?;
        let address = socket.peer_addr().map_err(Error::Host)?;
        encode_name_sockaddr(&address)
    }

    /// Read addresses for `INET_REQ_GETLADDRS` or `INET_REQ_GETPADDRS`.
    /// OTP inspects the host socket directly, ignoring SETNAME/SETPEER overrides.
    ///
    /// # Errors
    ///
    /// Returns `"einval"` on malformed input, `"exbadport"` if the socket is
    /// unopened, or `"enotconn"` if a peer address is requested on an unconnected socket.
    pub fn local_addrs_reply(&self, data: &[u8], peer: bool) -> Result<Vec<u8>, &'static str> {
        if data.len() != 4 {
            return Err("einval");
        }
        if self.socket.is_none() {
            return Err("exbadport");
        }
        let socket = self.socket.as_ref().ok_or("exbadport")?;
        if peer {
            if !self.is_connected() {
                return Err("enotconn");
            }
            let address = socket.peer_addr().map_err(|_| "enotconn")?;
            encode_sockaddr_addrs(&address)
        } else {
            let address = socket.local_addr().map_err(|_| "einval")?;
            encode_sockaddr_addrs(&address)
        }
    }

    /// Encode interface names for `INET_REQ_GETIFLIST`.
    ///
    /// # Errors
    ///
    /// Returns `"exbadport"` if the socket is unopened or `"einval"` if the
    /// kernel `SIOCGIFCONF` ioctl fails.
    pub fn local_getiflist_reply(&self, _data: &[u8]) -> Result<Vec<u8>, &'static str> {
        let fd = self.raw_fd().ok_or("exbadport")?;
        crate::socket_ioctl::inet_drv_getiflist(fd).map_err(|_| "einval")
    }

    /// Query interface configuration for `INET_REQ_IFGET`.
    ///
    /// # Errors
    ///
    /// Returns `"exbadport"` if the socket is unopened or an error atom string if
    /// the payload or ioctl fails.
    pub fn local_ifget_reply(&self, data: &[u8]) -> Result<Vec<u8>, &'static str> {
        let fd = self.raw_fd().ok_or("exbadport")?;
        crate::socket_ioctl::inet_drv_ctl_ifget(fd, data)
    }

    /// Set interface configuration for `INET_REQ_IFSET`.
    ///
    /// # Errors
    ///
    /// Returns `"exbadport"` if the socket is unopened or an error atom string if
    /// the payload or ioctl fails.
    pub fn local_ifset_reply(&self, data: &[u8]) -> Result<Vec<u8>, &'static str> {
        let fd = self.raw_fd().ok_or("exbadport")?;
        crate::socket_ioctl::inet_drv_ctl_ifset(fd, data)
    }

    /// Enumerate network interfaces for `INET_REQ_GETIFADDRS`.
    ///
    /// # Errors
    ///
    /// Returns `"exbadport"` if the socket is unopened or `"einval"` if interface
    /// enumeration fails.
    pub fn local_ifaddrs_reply(&self, _data: &[u8]) -> Result<Vec<u8>, &'static str> {
        let _fd = self.raw_fd().ok_or("exbadport")?;
        crate::getifaddrs::encode_inet_drv_getifaddrs().map_err(|_| "einval")
    }

    /// Raw file descriptor of the opened socket, if any.
    #[must_use]
    pub fn raw_fd(&self) -> Option<std::os::fd::RawFd> {
        use std::os::fd::AsRawFd;
        self.socket.as_ref().map(|s| s.as_raw_fd())
    }

    /// Whether this driver is in connected state.
    #[must_use]
    pub fn is_connected(&self) -> bool {
        self.state == InetDriverState::Connected
    }

    /// Read OTP's status, family, and socket type for `INET_REQ_GETTYPE`.
    ///
    /// Before OPEN, the descriptor has no family or type and the driver
    /// replies `einval`. The request payload is ignored by pinned OTP.
    #[must_use]
    pub fn local_type_reply(&self) -> Option<[u8; 9]> {
        let family = self.opened_family?;
        let kind = self.opened_type?;
        let mut reply = [0; 9];
        reply[0] = 1;
        reply[4] = family;
        reply[8] = kind;
        Some(reply)
    }

    /// Read the original opened descriptor for GETFD, without duplicating it.
    /// The request payload is ignored; an unopened descriptor has no fd.
    #[must_use]
    pub fn local_fd_reply(&self) -> Option<[u8; 5]> {
        use std::os::fd::AsRawFd;
        let socket = self.socket.as_ref()?;
        let mut reply = [1, 0, 0, 0, 0];
        reply[1..].copy_from_slice(&socket.as_raw_fd().to_be_bytes());
        Some(reply)
    }

    /// Read OTP's current four-byte descriptor state for GETSTATUS.
    ///
    /// OPEN sets `INET_F_OPEN` (1), and successful LISTEN sets
    /// `INET_F_OPEN | INET_F_LISTEN` (9). Request data is ignored.
    #[must_use]
    pub fn local_status_reply(&self) -> [u8; 5] {
        let state = match self.state {
            InetDriverState::Unopened => 0u32,
            InetDriverState::Open => 1,
            InetDriverState::Listening => 9,
            InetDriverState::Connecting => 17,
            InetDriverState::Connected => 5,
        };
        let mut reply = [0; 5];
        reply[0] = 1;
        reply[1..].copy_from_slice(&state.to_be_bytes());
        reply
    }

    /// Parse TCP LISTEN after checking OTP's unopened-state precedence.
    ///
    /// A UDP driver answers `exbadport` even when it owns an opened socket.
    /// This method does not call the host or change descriptor state.
    ///
    /// # Errors
    ///
    /// Returns `BadPort` for UDP or an unopened driver, before validating the
    /// payload, or `Invalid` unless the backlog occupies exactly two bytes.
    pub fn prepare_listen_request(
        &self,
        data: &[u8],
    ) -> Result<InetDriverListenRequest, InetDriverListenError> {
        if self.protocol != InetDriverProtocol::Tcp || self.state == InetDriverState::Unopened {
            return Err(InetDriverListenError::BadPort);
        }
        if data.len() != 2 {
            return Err(InetDriverListenError::Invalid);
        }
        Ok(InetDriverListenRequest {
            backlog: u16::from_be_bytes([data[0], data[1]]),
            socket_generation: self.socket_generation,
            state: self.state,
        })
    }

    /// Invoke LISTEN once on the same PortTable-owned socket after admission.
    ///
    /// The caller must retain `Finished` across destination retries. A stale
    /// request does not call the host or change the descriptor state.
    pub fn listen_after_admission(
        &mut self,
        request: &InetDriverListenRequest,
    ) -> InetDriverListenEffectResult {
        let Some(socket) = self.socket.as_ref() else {
            return InetDriverListenEffectResult::Stale;
        };
        if request.state != self.state
            || request.socket_generation != self.socket_generation
            || self.protocol != InetDriverProtocol::Tcp
        {
            return InetDriverListenEffectResult::Stale;
        }
        if let Err(error) = socket.listen(i32::from(request.backlog)) {
            return InetDriverListenEffectResult::Finished(Err(InetDriverListenError::Host(error)));
        }
        self.state = InetDriverState::Listening;
        InetDriverListenEffectResult::Finished(Ok(()))
    }

    /// Prepare the fixed-width descriptor-local subset of `INET_REQ_SETOPTS`.
    ///
    /// `inet_set_opts` consumes whole five-byte records and ignores 1-4
    /// trailing bytes. Each record is an option byte followed by a big-endian
    /// signed 32-bit value. Options with socket, event, or message effects
    /// require separate complete transactions and are rejected here.
    ///
    /// # Errors
    ///
    /// Returns [`UnsupportedInetDriverOption`] for an option requiring a
    /// separate host, event, or message transaction. The live descriptor's
    /// options remain unchanged until the prepared result commits.
    pub fn prepare_local_setopts(
        &mut self,
        data: &[u8],
    ) -> Result<PreparedInetDriverSetopts<'_>, UnsupportedInetDriverOption> {
        let (options, accepted, passive_notices) = parse_local_options(self.local_options, data)?;
        Ok(PreparedInetDriverSetopts {
            driver: self,
            options,
            accepted,
            passive_notices,
        })
    }

    /// Prepare OTP's `INET_REQ_OPEN` without changing the live driver.
    ///
    /// `data` is the three-byte `[Family, Type, Protocol]` request from
    /// `prim_inet:open/6`. Pinned `inet_drv.c` checks that shape before
    /// opening a nonblocking socket. An allocation or host failure leaves
    /// this driver unopened and returns the exact error class to the port
    /// layer for reply-byte construction.
    ///
    /// # Errors
    ///
    /// Returns `Invalid` for a malformed request or socket type,
    /// `UnsupportedFamily` or `UnsupportedProtocol` for unsupported selectors,
    /// `BadSequence` if already opened, `ResourceLimit` if the generation is
    /// exhausted, or `Host` if socket creation or nonblocking setup fails.
    /// No candidate socket is installed on rejection.
    pub fn prepare_open(
        &mut self,
        data: &[u8],
    ) -> Result<PreparedInetDriverOpen<'_>, InetDriverOpenError> {
        use InetDriverOpenError as Error;

        if data.len() != 3 {
            return Err(Error::Invalid);
        }
        let family = match data[0] {
            1 => socket2::Domain::IPV4,
            2 => socket2::Domain::IPV6,
            #[cfg(unix)]
            5 => socket2::Domain::UNIX,
            _ => return Err(Error::UnsupportedFamily),
        };
        let (socket_type, protocol) = match self.protocol {
            InetDriverProtocol::Tcp => {
                if data[1] != 1 {
                    return Err(Error::Invalid);
                }
                match data[2] {
                    0 => (socket2::Type::STREAM, None),
                    1 => (socket2::Type::STREAM, Some(socket2::Protocol::TCP)),
                    #[cfg(target_os = "linux")]
                    4 => (socket2::Type::STREAM, Some(socket2::Protocol::from(262))),
                    _ => return Err(Error::UnsupportedProtocol),
                }
            }
            InetDriverProtocol::Udp => {
                let socket_type = match data[1] {
                    1 => socket2::Type::STREAM,
                    2 => socket2::Type::DGRAM,
                    _ => return Err(Error::Invalid),
                };
                let protocol = match data[2] {
                    0 => None,
                    2 => Some(socket2::Protocol::UDP),
                    _ => return Err(Error::UnsupportedProtocol),
                };
                (socket_type, protocol)
            }
        };
        if self.socket.is_some() {
            return Err(Error::BadSequence);
        }
        let generation = self
            .socket_generation
            .checked_add(1)
            .ok_or(Error::ResourceLimit)?;
        #[cfg(unix)]
        let protocol = if data[0] == 5 { None } else { protocol };
        let socket = socket2::Socket::new(family, socket_type, protocol).map_err(Error::Host)?;
        socket.set_nonblocking(true).map_err(Error::Host)?;
        Ok(PreparedInetDriverOpen {
            driver: self,
            socket,
            family_tag: data[0],
            type_tag: data[1],
            generation,
        })
    }

    /// Parse external descriptor attachment before original callback admission.
    ///
    /// # Errors
    /// Returns the pinned byte/family/type or original descriptor-state refusal.
    pub fn prepare_fdopen_request(
        &self,
        data: &[u8],
    ) -> Result<InetDriverFdopenRequest, InetDriverOpenError> {
        use InetDriverOpenError as Error;
        let descriptor = FdopenDescriptor::parse(self.protocol, data)?;
        // Registered backing belongs to the original CONNECT or datagram
        // handoff, including retained failed/finished setup operations.
        if matches!(self.socket, Some(InetDriverSocket::Registered(_))) {
            return Err(Error::BadSequence);
        }
        Ok(InetDriverFdopenRequest {
            descriptor,
            generation: self.socket_generation,
            next_generation: self
                .socket_generation
                .checked_add(1)
                .ok_or(Error::ResourceLimit)?,
            state: self.state,
        })
    }

    /// Attach the original external descriptor after activity and reply admission.
    ///
    /// # Errors
    /// Stale coordinates perform no host call. Host refusal retains the same
    /// original socket; accepted replacement leaves its old descriptor open.
    pub fn fdopen_after_admission(
        &mut self,
        request: InetDriverFdopenRequest,
    ) -> Result<InetDriverFdopenResult, InetDriverOpenError> {
        use InetDriverOpenError as Error;
        if self.socket_generation != request.generation
            || self.state != request.state
            || matches!(self.socket, Some(InetDriverSocket::Registered(_)))
        {
            return Err(Error::BadSequence);
        }
        let descriptor = request.descriptor;
        let (connected, datagram_ready) = descriptor.inspect()?;
        match &self.socket {
            Some(InetDriverSocket::External(io)) => {
                // Keep the same readiness owner and every admitted old event.
                io.replace(descriptor.fd, (descriptor.family, descriptor.kind))
                    .map_err(Error::Host)?;
            }
            None | Some(InetDriverSocket::Plain(_)) => {
                let io = crate::socket_descriptor::ClassicSocket::new(
                    descriptor.fd,
                    (descriptor.family, descriptor.kind),
                )
                .map_err(Error::Host)?;
                // inet_ctl_fdopen overwrites s/event without closing the old
                // descriptor. Prepare all new readiness before surrendering
                // the original owned ordinal, including self-FDOPEN.
                if let Some(InetDriverSocket::Plain(original)) =
                    self.socket.replace(InetDriverSocket::External(io))
                {
                    use std::os::fd::IntoRawFd;
                    let _ = original.into_raw_fd();
                }
            }
            Some(InetDriverSocket::Registered(_)) => return Err(Error::BadSequence),
        }
        self.opened_family = Some(descriptor.family);
        self.opened_type = Some(descriptor.kind);
        self.socket_generation = request.next_generation;
        self.state = if connected {
            InetDriverState::Connected
        } else {
            InetDriverState::Open
        };
        Ok(
            if self.protocol == InetDriverProtocol::Udp && datagram_ready {
                InetDriverFdopenResult::Datagram
            } else if connected {
                InetDriverFdopenResult::Connected
            } else {
                InetDriverFdopenResult::Open
            },
        )
    }

    /// Prepare canonical TCP backing from the same registered descriptor.
    /// Refusal retains the original descriptor allocation in this row.
    ///
    /// # Errors
    /// Returns the existing backing-preparation refusal without closing the Port.
    #[doc(hidden)]
    pub fn prepare_stream_backing(
        &mut self,
        mut context: crate::ClassicBirthContext,
        registry: std::sync::Arc<crate::TcpRegistry>,
    ) -> Result<crate::PreparedClassicBirth, crate::ClassicBirthFailure> {
        use std::sync::Arc;
        context.tcp_callback = Arc::clone(&self.tcp_callback);
        let role = match self.state {
            InetDriverState::Open => crate::resource::TcpRole::Open,
            InetDriverState::Listening => crate::resource::TcpRole::Listening,
            InetDriverState::Connecting => crate::resource::TcpRole::Connecting,
            InetDriverState::Connected => crate::resource::TcpRole::Connected,
            InetDriverState::Unopened => {
                return Err(crate::ClassicBirthFailure::Error(
                    erly_symbols::Atom::known("einval"),
                ));
            }
        };
        if let Some(InetDriverSocket::External(io)) = &self.socket {
            return crate::PreparedClassicBirth::linked_stream(
                crate::resource::AcceptedStream::External(Arc::clone(io)),
                context,
                registry,
                self.backing_soft_options(),
                self.backing_active_mode(),
                role,
            );
        }

        let socket = match self.socket.take() {
            Some(InetDriverSocket::Registered(io)) => match Arc::try_unwrap(io) {
                Ok(io) => io.into_inner(),
                Err(io) => {
                    self.socket = Some(InetDriverSocket::Registered(io));
                    return Err(crate::ClassicBirthFailure::Error(
                        erly_symbols::Atom::known("system_limit"),
                    ));
                }
            },
            Some(InetDriverSocket::External(_)) => {
                unreachable!("external source handled before withdrawal")
            }
            Some(InetDriverSocket::Plain(socket)) => socket,
            None => {
                return Err(crate::ClassicBirthFailure::Error(
                    erly_symbols::Atom::known("closed"),
                ));
            }
        };
        // An unconnected TCP descriptor can publish HUP before CONNECT. Tokio
        // treats those closed readiness bits as permanent, even after the same
        // socket connects. The accepted CONNECT future has retired its borrow;
        // refresh only the registration while keeping the original socket.
        let registered = if role == crate::resource::TcpRole::Open {
            crate::socket_descriptor::ClassicSocket::try_owned_open(socket)
        } else {
            crate::socket_descriptor::ClassicSocket::try_owned(socket)
        };
        let io = match registered {
            Ok(io) => io,
            Err((socket, _)) => {
                self.socket = Some(InetDriverSocket::Plain(socket));
                return Err(crate::ClassicBirthFailure::Error(
                    erly_symbols::Atom::known("system_limit"),
                ));
            }
        };
        self.socket = Some(InetDriverSocket::External(Arc::clone(&io)));
        crate::PreparedClassicBirth::linked_stream(
            crate::resource::AcceptedStream::External(io),
            context,
            registry,
            self.backing_soft_options(),
            self.backing_active_mode(),
            role,
        )
    }

    fn backing_soft_options(&self) -> crate::resource::SoftOpts {
        crate::resource::SoftOpts {
            binary_mode: self.local_options.mode,
            header: self.local_options.header,
            deliver_term: self.local_options.deliver,
            buffer: self.local_options.buffer as u32,
            packet: crate::classic_setopts::packet_mode(self.local_options.packet),
            packet_size: self.local_options.packet_size,
            exit_on_close: self.local_options.exit_on_close,
            line_delimiter: self.local_options.line_delimiter,
            ..Default::default()
        }
    }

    fn backing_active_mode(&self) -> dreamvm_resources::socket_delivery::ActiveMode {
        match self.local_options.active {
            1 => dreamvm_resources::socket_delivery::ActiveMode::True,
            2 => dreamvm_resources::socket_delivery::ActiveMode::Once,
            0 => dreamvm_resources::socket_delivery::ActiveMode::Passive,
            3 => dreamvm_resources::socket_delivery::ActiveMode::Multi(
                self.local_options.active_count as u32,
            ),
            word => dreamvm_resources::socket_delivery::ActiveMode::DriverWord(word),
        }
    }

    fn register_original_descriptor(
        &mut self,
    ) -> Result<std::sync::Arc<tokio::io::unix::AsyncFd<socket2::Socket>>, InetDriverBindError>
    {
        use std::sync::Arc;
        let socket = self.socket.take().ok_or(InetDriverBindError::BadPort)?;
        let io = match socket {
            source @ InetDriverSocket::External(_) => {
                self.socket = Some(source);
                return Err(InetDriverBindError::BadPort);
            }
            InetDriverSocket::Registered(io) => io,
            InetDriverSocket::Plain(socket) => match tokio::io::unix::AsyncFd::try_new(socket) {
                Ok(io) => Arc::new(io),
                Err(error) => {
                    let (socket, error) = error.into_parts();
                    self.socket = Some(InetDriverSocket::Plain(socket));
                    return Err(InetDriverBindError::Host(error));
                }
            },
        };
        self.socket = Some(InetDriverSocket::Registered(Arc::clone(&io)));
        Ok(io)
    }

    /// Prepare datagram backing after the original descriptor's bind succeeds.
    /// Registration refusal restores the same original host socket.
    #[doc(hidden)]
    pub fn prepare_bound_datagram_backing(
        &mut self,
        context: crate::ClassicBirthContext,
    ) -> Result<crate::PreparedClassicBirth, crate::ClassicBirthFailure> {
        if let Some(InetDriverSocket::External(io)) = &self.socket {
            return crate::PreparedClassicBirth::linked_datagram(
                crate::resource::DatagramSocket::External(std::sync::Arc::clone(io)),
                context,
                self.backing_soft_options(),
                self.backing_active_mode(),
            );
        }
        let socket = self.socket.take().ok_or_else(|| {
            crate::ClassicBirthFailure::Error(erly_symbols::Atom::known("einval"))
        })?;
        let io = match socket {
            InetDriverSocket::Plain(socket) => {
                match crate::socket_descriptor::ClassicSocket::try_owned(socket) {
                    Ok(io) => io,
                    Err((socket, error)) => {
                        self.socket = Some(InetDriverSocket::Plain(socket));
                        return Err(crate::ClassicBirthFailure::Error(
                            crate::classic_error::classic_error_atom(&error),
                        ));
                    }
                }
            }
            original @ InetDriverSocket::Registered(_) => {
                self.socket = Some(original);
                return Err(crate::ClassicBirthFailure::Error(
                    erly_symbols::Atom::known("einval"),
                ));
            }
            InetDriverSocket::External(_) => unreachable!("existing shared source returned above"),
        };
        self.socket = Some(InetDriverSocket::External(std::sync::Arc::clone(&io)));
        crate::PreparedClassicBirth::linked_datagram(
            crate::resource::DatagramSocket::External(io),
            context,
            self.backing_soft_options(),
            self.backing_active_mode(),
        )
    }

    /// Candidate original asynchronous operation token, before host admission.
    #[doc(hidden)]
    #[must_use]
    pub fn async_reference(&self) -> u16 {
        self.next_reference
    }

    /// Commit the token only when inet_drv would enqueue an async operation.
    #[doc(hidden)]
    pub fn commit_async_reference(&mut self) {
        self.next_reference = self.next_reference.wrapping_add(1);
    }

    /// Apply the accepted wait's terminal to the same original descriptor.
    /// Timeout closes its unusable descriptor; host refusal preserves OPEN.
    #[doc(hidden)]
    pub fn finish_connect(&mut self, result: &InetDriverConnectOutcome) {
        match result {
            InetDriverConnectOutcome::Connected => self.state = InetDriverState::Connected,
            InetDriverConnectOutcome::Failed(_) => self.state = InetDriverState::Open,
            InetDriverConnectOutcome::TimedOut => {
                self.state = InetDriverState::Unopened;
                self.socket = None;
            }
        }
    }

    /// Parse the original CONNECT request before destination admission.
    ///
    /// # Errors
    /// Preserves inet_drv's opened-state and byte-shape rejection order.
    pub fn prepare_connect_request(
        &self,
        data: &[u8],
    ) -> Result<InetDriverConnectRequest, InetDriverBindError> {
        if self.protocol != InetDriverProtocol::Tcp || self.state == InetDriverState::Unopened {
            return Err(InetDriverBindError::BadPort);
        }
        if self.state == InetDriverState::Connected {
            return Err(InetDriverBindError::Host(
                std::io::Error::from_raw_os_error(libc::EISCONN),
            ));
        }
        if self.state == InetDriverState::Connecting || data.len() < 6 {
            return Err(InetDriverBindError::Invalid);
        }
        let timeout = u32::from_be_bytes([data[0], data[1], data[2], data[3]]);
        let bind_request = self.prepare_bind_request(&data[4..])?;
        let address = bind_request.address.ok_or(InetDriverBindError::Invalid)?;
        Ok(InetDriverConnectRequest {
            address,
            generation: self.socket_generation,
            state: self.state,
            timeout: (timeout != u32::MAX).then_some(timeout),
        })
    }

    /// Start CONNECT only after its original token and reply storage exist.
    ///
    /// # Errors
    /// Registration refusal returns the original descriptor unchanged; a stale
    /// request performs no connect syscall.
    pub fn connect_after_admission(
        &mut self,
        request: InetDriverConnectRequest,
    ) -> Result<InetDriverConnectStart, InetDriverBindError> {
        use std::sync::Arc;
        if request.generation != self.socket_generation
            || request.state != self.state
            || matches!(
                self.state,
                InetDriverState::Connecting | InetDriverState::Connected
            )
        {
            return Err(InetDriverBindError::BadPort);
        }
        if let Some(InetDriverSocket::External(io)) = &self.socket {
            let io = Arc::clone(io);
            let waiting = Arc::clone(&io);
            let deadline = request.timeout.map(|milliseconds| {
                tokio::time::Instant::now()
                    + std::time::Duration::from_millis(u64::from(milliseconds))
            });
            let wait = Box::pin(async move {
                let ready = waiting.async_io(tokio::io::Interest::WRITABLE, |descriptor| {
                    let error = descriptor.read_integer_option(libc::SOL_SOCKET, libc::SO_ERROR)?;
                    if error != 0 {
                        return Err(std::io::Error::from_raw_os_error(error));
                    }
                    match descriptor.address(true) {
                        Ok(_) => Ok(()),
                        Err(error)
                            if matches!(
                                error.raw_os_error(),
                                Some(libc::ENOTCONN) | Some(libc::EINVAL)
                            ) =>
                        {
                            Err(std::io::ErrorKind::WouldBlock.into())
                        }
                        Err(error) => Err(error),
                    }
                });
                let result = match deadline {
                    None => ready.await,
                    Some(deadline) => match tokio::time::timeout_at(deadline, ready).await {
                        Ok(result) => result,
                        Err(_) => return InetDriverConnectOutcome::TimedOut,
                    },
                };
                match result {
                    Ok(()) => InetDriverConnectOutcome::Connected,
                    Err(error) => InetDriverConnectOutcome::Failed(error),
                }
            });
            return match io.with_descriptor(|descriptor| descriptor.connect(&request.address)) {
                Ok(()) => {
                    self.state = InetDriverState::Connected;
                    Ok(InetDriverConnectStart::Immediate(
                        InetDriverConnectOutcome::Connected,
                    ))
                }
                Err(error)
                    if error.kind() == std::io::ErrorKind::WouldBlock
                        || error.raw_os_error() == Some(libc::EINPROGRESS) =>
                {
                    self.state = InetDriverState::Connecting;
                    Ok(InetDriverConnectStart::Pending(wait))
                }
                Err(error) => Ok(InetDriverConnectStart::Immediate(
                    InetDriverConnectOutcome::Failed(error),
                )),
            };
        }
        let io = self.register_original_descriptor()?;
        // Allocate the sole wait before the connect syscall. Its captured
        // allocation has no future, Port row, or process-term backpointer.
        let waiting_io = Arc::clone(&io);
        let deadline = request.timeout.map(|milliseconds| {
            tokio::time::Instant::now() + std::time::Duration::from_millis(u64::from(milliseconds))
        });
        let wait = Box::pin(async move {
            let ready = async {
                loop {
                    let mut readiness = match waiting_io.writable().await {
                        Ok(ready) => ready,
                        Err(error) => return InetDriverConnectOutcome::Failed(error),
                    };
                    match waiting_io.get_ref().take_error() {
                        Ok(None) => {}
                        Ok(Some(error)) | Err(error) => {
                            return InetDriverConnectOutcome::Failed(error);
                        }
                    }
                    match waiting_io.get_ref().peer_addr() {
                        Ok(_) => return InetDriverConnectOutcome::Connected,
                        Err(error)
                            if error.kind() == std::io::ErrorKind::WouldBlock
                                || matches!(
                                    error.raw_os_error(),
                                    Some(libc::ENOTCONN) | Some(libc::EINVAL)
                                ) =>
                        {
                            // Registration or an earlier refused attempt can leave
                            // cached writability. Only the connected descriptor
                            // grants promotion; otherwise await a fresh event.
                            readiness.clear_ready();
                        }
                        Err(error) => return InetDriverConnectOutcome::Failed(error),
                    }
                }
            };
            match deadline {
                None => ready.await,
                Some(deadline) => match tokio::time::timeout_at(deadline, ready).await {
                    Ok(result) => result,
                    Err(_) => InetDriverConnectOutcome::TimedOut,
                },
            }
        });
        match io.get_ref().connect(&request.address) {
            Ok(()) => {
                self.state = InetDriverState::Connected;
                Ok(InetDriverConnectStart::Immediate(
                    InetDriverConnectOutcome::Connected,
                ))
            }
            Err(error)
                if error.kind() == std::io::ErrorKind::WouldBlock
                    || error.raw_os_error() == Some(libc::EINPROGRESS) =>
            {
                self.state = InetDriverState::Connecting;
                Ok(InetDriverConnectStart::Pending(wait))
            }
            Err(error) => Ok(InetDriverConnectStart::Immediate(
                InetDriverConnectOutcome::Failed(error),
            )),
        }
    }

    /// Parse `INET_REQ_BIND` into an owned address without calling `bind(2)`.
    ///
    /// Pinned `inet_drv.c` checks the two-byte minimum before the opened
    /// descriptor state, then lets `inet_set_faddress` choose a concrete
    /// family from the tag. ANY and LOOPBACK use the opened socket family.
    /// Extra bytes after one complete address are ignored by that parser.
    ///
    /// # Errors
    ///
    /// Returns `Invalid` for an incomplete or unrepresentable address,
    /// `BadPort` if no socket is open, `UnsupportedFamily` for an unknown
    /// family tag, or `Host` for another Unix-address construction failure.
    /// The host socket remains unbound.
    pub fn prepare_bind_request(
        &self,
        data: &[u8],
    ) -> Result<InetDriverBindRequest, InetDriverBindError> {
        use InetDriverBindError as Error;
        if data.len() < 2 {
            return Err(Error::Invalid);
        }
        if self.socket.is_none() {
            return Err(Error::BadPort);
        }
        let (address, requested_port) = linked_address(data, self.opened_family)?;
        Ok(InetDriverBindRequest {
            address: Some(address),
            requested_port,
            socket_generation: self.socket_generation,
            state: self.state,
        })
    }

    /// Parse synchronous UDP CONNECT against the original opened descriptor.
    ///
    /// # Errors
    /// Rejects a closed descriptor or malformed address before any host effect.
    #[doc(hidden)]
    pub fn prepare_datagram_connect_request(
        &self,
        data: &[u8],
    ) -> Result<InetDriverBindRequest, InetDriverBindError> {
        if self.protocol != InetDriverProtocol::Udp || self.state == InetDriverState::Unopened {
            return Err(InetDriverBindError::BadPort);
        }
        if data.is_empty() {
            return Ok(InetDriverBindRequest {
                address: None,
                requested_port: 0,
                socket_generation: self.socket_generation,
                state: self.state,
            });
        }
        if data.len() < 6 {
            return Err(InetDriverBindError::Invalid);
        }
        // packet_inet_ctl ignores the UDP CONNECT timeout prefix.
        self.prepare_bind_request(&data[4..])
    }

    /// Connect the same UDP socket after original Home admission.
    ///
    /// # Errors
    /// Returns the host error without replacing the original opened socket.
    #[doc(hidden)]
    pub fn datagram_connect_after_admission(
        &mut self,
        request: &InetDriverBindRequest,
    ) -> InetDriverBindEffectResult {
        use std::os::fd::AsRawFd;
        let Some(socket) = self.socket.as_ref() else {
            return InetDriverBindEffectResult::Stale;
        };
        if self.protocol != InetDriverProtocol::Udp
            || request.state != self.state
            || request.socket_generation != self.socket_generation
        {
            return InetDriverBindEffectResult::Stale;
        }
        if request.is_disconnect() {
            let _ = crate::raw_sockopt::disconnect_datagram_peer_ordinal(socket.as_raw_fd());
            self.peer_override = None;
            return InetDriverBindEffectResult::Finished(Ok(0));
        }
        let Some(addr) = request.address() else {
            return InetDriverBindEffectResult::Stale;
        };
        InetDriverBindEffectResult::Finished(
            socket
                .connect(addr)
                .map(|()| 0)
                .map_err(InetDriverBindError::Host),
        )
    }

    /// Bind the sole PortTable-owned socket after scheduler trap admission.
    ///
    /// The request's generation must still name this exact opened socket.
    /// A stale request never runs `bind(2)`; the scheduler may reparse its
    /// saved source against the current slot or complete a closed-port error.
    /// The returned result must be retained for destination-build retries,
    /// since calling this method twice would replay a host effect.
    pub fn bind_after_admission(
        &mut self,
        request: &InetDriverBindRequest,
    ) -> InetDriverBindEffectResult {
        let Some(socket) = self.socket.as_ref() else {
            return InetDriverBindEffectResult::Stale;
        };
        if request.state != self.state || request.socket_generation != self.socket_generation {
            return InetDriverBindEffectResult::Stale;
        }
        let Some(addr) = request.address() else {
            return InetDriverBindEffectResult::Stale;
        };
        if let Err(error) = socket.bind(addr) {
            return InetDriverBindEffectResult::Finished(Err(InetDriverBindError::Host(error)));
        }
        let port = if request.requested_port() == 0 {
            // OTP ignores `sock_name` failure here and returns zero after a
            // successful bind. Unix paths also have no network port number.
            socket
                .local_addr()
                .ok()
                .and_then(|address| address.as_socket().map(|address| address.port()))
                .unwrap_or(0)
        } else {
            request.requested_port()
        };
        InetDriverBindEffectResult::Finished(Ok(port))
    }
}

fn parse_local_options(
    initial: InetDriverLocalOptions,
    data: &[u8],
) -> Result<(InetDriverLocalOptions, bool, usize), UnsupportedInetDriverOption> {
    let mut options = initial;
    let mut accepted = true;
    let mut passive_notices = 0;
    let mut cursor = data;
    while cursor.len() >= 5 {
        let record = &cursor[..5];
        cursor = &cursor[5..];
        let value = i32::from_be_bytes([record[1], record[2], record[3], record[4]]);
        match record[0] {
            20 => options.buffer = value.max(1),
            21 => options.header = value as u32,
            22 => {
                // inet_set_opts assigns mode before validating a numeric
                // delta; a later error preserves this original prefix.
                options.active = value;
                if value == 3 {
                    let Some(delta) = cursor.get(..2) else {
                        accepted = false;
                        break;
                    };
                    let delta = i16::from_be_bytes(delta.try_into().expect("active delta width"));
                    cursor = &cursor[2..];
                    let Some(count) = options.active_count.checked_add(delta) else {
                        accepted = false;
                        break;
                    };
                    options.active_count = count.max(0);
                    if options.active_count == 0 {
                        options.active = 0;
                        passive_notices += 1;
                    }
                } else {
                    options.active_count = 0;
                }
            }
            23 => options.packet = value,
            24 => options.mode = value,
            25 => options.deliver = value,
            26 => options.exit_on_close = value,
            32 => options.packet_size = value as u32,
            40 => options.line_delimiter = value as u8,
            0..=28 | 30..=54 | 99 => return Err(UnsupportedInetDriverOption),
            _ => {
                accepted = false;
                break;
            }
        }
    }
    Ok((options, accepted, passive_notices))
}

/// Parsed original-descriptor options, admitted before callback activity.
#[doc(hidden)]
pub struct InetDriverSetoptsRequest {
    generation: u64,
    state: InetDriverState,
    steps: Vec<InetDriverSetoptsStep>,
    malformed: bool,
    passive_notices: usize,
}

enum InetDriverSetoptsStep {
    Local { bytes: [u8; 7], len: usize },
    Kernel(crate::tcp::ConnectKernelOpt),
}

impl InetDriverSetoptsRequest {
    /// Passive notices reserved before this original option callback runs.
    #[must_use]
    pub fn passive_notices(&self) -> usize {
        self.passive_notices
    }
}

impl InetDriverPort {
    /// Parse the original wire prefix without socket effects.
    ///
    /// # Errors
    /// Returns storage refusal without changing the original descriptor.
    #[doc(hidden)]
    #[allow(
        clippy::result_unit_err,
        reason = "private allocation refusal retains original Home source"
    )]
    pub fn prepare_setopts_request(&self, data: &[u8]) -> Result<InetDriverSetoptsRequest, ()> {
        let mut steps = Vec::new();
        steps.try_reserve_exact(data.len() / 5).map_err(|_| ())?;
        let mut cursor = data;
        let mut malformed = false;
        let mut passive_notices = 0;
        while cursor.len() >= 5 {
            let id = cursor[0];
            let value = i32::from_be_bytes(cursor[1..5].try_into().expect("option width"));
            if matches!(id, 20..=26 | 32 | 40) {
                let size = if id == 22 && value == 3 {
                    cursor.len().min(7)
                } else {
                    5
                };
                let mut bytes = [0; 7];
                bytes[..size].copy_from_slice(&cursor[..size]);
                steps.push(InetDriverSetoptsStep::Local { bytes, len: size });
                // Each delta can emit at most one notice. Its actual numeric
                // update follows the live original descriptor at execution.
                passive_notices += usize::from(id == 22 && value == 3 && size == 7);
                cursor = &cursor[size..];
                if id == 22 && value == 3 && size != 7 {
                    malformed = true;
                    break;
                }
            } else {
                cursor = &cursor[5..];
                match crate::classic_setopts::parse(id, value, &mut cursor)? {
                    Some(crate::tcp::SelectedInetSetOpt::Kernel(option, _)) => {
                        steps.push(InetDriverSetoptsStep::Kernel(option));
                    }
                    _ => {
                        malformed = true;
                        break;
                    }
                }
            }
        }
        Ok(InetDriverSetoptsRequest {
            generation: self.socket_generation,
            state: self.state,
            steps,
            malformed,
            passive_notices,
        })
    }

    /// Apply the admitted prefix once on the same original descriptor.
    /// Kernel options before OPEN are accepted without a host socket effect.
    #[doc(hidden)]
    pub fn setopts_after_admission(
        &mut self,
        request: InetDriverSetoptsRequest,
        mut passive: impl FnMut(),
    ) -> InetDriverBindEffectResult {
        if request.generation != self.socket_generation || request.state != self.state {
            return InetDriverBindEffectResult::Stale;
        }
        for step in request.steps {
            match step {
                InetDriverSetoptsStep::Local { bytes, len } => {
                    let (options, accepted, notices) =
                        parse_local_options(self.local_options, &bytes[..len])
                            .expect("admitted descriptor-local option grammar");
                    self.local_options = options;
                    for _ in 0..notices {
                        passive();
                    }
                    if !accepted {
                        return InetDriverBindEffectResult::Finished(Err(
                            InetDriverBindError::Invalid,
                        ));
                    }
                }
                InetDriverSetoptsStep::Kernel(option) => {
                    if self.protocol == InetDriverProtocol::Tcp
                        && let crate::tcp::ConnectKernelOpt::Linger(on, seconds) = &option
                    {
                        self.tcp_callback.set_linger_zero(*on && *seconds == 0);
                    }
                    if let Some(socket) = self.socket.as_ref()
                        && socket.apply_option(&option).is_err()
                        && option.propagates_setopt_error()
                    {
                        // inet_set_opts propagates callback failure as
                        // EINVAL, preserving the already applied prefix.
                        return InetDriverBindEffectResult::Finished(Err(
                            InetDriverBindError::Invalid,
                        ));
                    }
                }
            }
        }
        InetDriverBindEffectResult::Finished(if request.malformed {
            Err(InetDriverBindError::Invalid)
        } else {
            Ok(0)
        })
    }
}

// Shared byte grammar for BIND and already-resolved linked CONNECT addresses.
pub(crate) fn linked_address(
    data: &[u8],
    family: Option<u8>,
) -> Result<(socket2::SockAddr, u16), InetDriverBindError> {
    use InetDriverBindError as Error;
    use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV4, SocketAddrV6};
    if data.len() < 2 {
        return Err(Error::Invalid);
    }
    let (address, requested_port) = match data[0] {
        3 | 4 => {
            if data.len() < 3 {
                return Err(Error::Invalid);
            }
            let port = u16::from_be_bytes([data[1], data[2]]);
            let address = match family {
                Some(1) => {
                    let ip = if data[0] == 3 {
                        Ipv4Addr::UNSPECIFIED
                    } else {
                        Ipv4Addr::LOCALHOST
                    };
                    SocketAddr::V4(SocketAddrV4::new(ip, port))
                }
                Some(2) => {
                    let ip = if data[0] == 3 {
                        Ipv6Addr::UNSPECIFIED
                    } else {
                        Ipv6Addr::LOCALHOST
                    };
                    SocketAddr::V6(SocketAddrV6::new(ip, port, 0, 0))
                }
                _ => return Err(Error::Invalid),
            };
            (socket2::SockAddr::from(address), port)
        }
        1 => {
            if data.len() < 7 {
                return Err(Error::Invalid);
            }
            let port = u16::from_be_bytes([data[1], data[2]]);
            let ip = Ipv4Addr::new(data[3], data[4], data[5], data[6]);
            (
                socket2::SockAddr::from(SocketAddr::V4(SocketAddrV4::new(ip, port))),
                port,
            )
        }
        2 => {
            if data.len() < 27 {
                return Err(Error::Invalid);
            }
            let port = u16::from_be_bytes([data[1], data[2]]);
            let mut octets = [0u8; 16];
            octets.copy_from_slice(&data[3..19]);
            let ip = Ipv6Addr::from(octets);
            let flowinfo = u32::from_be_bytes([data[19], data[20], data[21], data[22]]);
            let scope_id = u32::from_be_bytes([data[23], data[24], data[25], data[26]]);
            (
                socket2::SockAddr::from(SocketAddr::V6(SocketAddrV6::new(
                    ip, port, flowinfo, scope_id,
                ))),
                port,
            )
        }
        #[cfg(unix)]
        5 => {
            use std::os::unix::ffi::OsStrExt;
            if data.len() < 2 {
                return Err(Error::Invalid);
            }
            let length = usize::from(data[1]);
            if data.len() < 2 + length {
                return Err(Error::Invalid);
            }
            let path = std::ffi::OsStr::from_bytes(&data[2..2 + length]);
            let address = socket2::SockAddr::unix(path).map_err(|error| {
                if error.kind() == std::io::ErrorKind::InvalidInput {
                    Error::Invalid
                } else {
                    Error::Host(error)
                }
            })?;
            (address, 0)
        }
        _ => return Err(Error::UnsupportedFamily),
    };
    Ok((address, requested_port))
}

#[cfg(test)]
mod linked_setopts_tests {
    use super::*;

    #[test]
    fn admitted_local_options_preserve_unrelated_live_descriptor_fields() {
        let mut driver = InetDriverPort::new(InetDriverProtocol::Tcp, "tcp_inet".to_owned(), true);
        let request = driver.prepare_setopts_request(&[21, 0, 0, 0, 4]).unwrap();
        // Callback activity occurs without the table loan. An intervening
        // local update must not be overwritten by a copied option snapshot.
        driver
            .prepare_local_setopts(&[23, 0, 0, 0, 2])
            .unwrap()
            .commit();
        assert!(matches!(
            driver.setopts_after_admission(request, || panic!("no numeric notice")),
            InetDriverBindEffectResult::Finished(Ok(_))
        ));
        assert_eq!(driver.local_options.header, 4);
        assert_eq!(driver.local_options.packet, 2);

        let stale = driver.prepare_setopts_request(&[21, 0, 0, 0, 7]).unwrap();
        driver.prepare_open(&[1, 1, 1]).unwrap().commit();
        assert!(matches!(
            driver.setopts_after_admission(stale, || panic!("stale source has no effect")),
            InetDriverBindEffectResult::Stale
        ));
        assert_eq!(driver.local_options.header, 4);

        // The original driver flag is authored before a later invalid option
        // rejects the callback; it is not reconstructed from current SO_LINGER.
        let rejected = driver
            .prepare_setopts_request(&[3, 0, 0, 0, 1, 0, 0, 0, 0, 255, 0, 0, 0, 0])
            .unwrap();
        assert!(matches!(
            driver.setopts_after_admission(rejected, || panic!("no numeric notice")),
            InetDriverBindEffectResult::Finished(Err(InetDriverBindError::Invalid))
        ));
        assert!(driver.tcp_callback.linger_zero());
        let reset = driver
            .prepare_setopts_request(&[3, 0, 0, 0, 0, 0, 0, 0, 0])
            .unwrap();
        assert!(matches!(
            driver.setopts_after_admission(reset, || panic!("no numeric notice")),
            InetDriverBindEffectResult::Finished(Ok(_))
        ));
        assert!(!driver.tcp_callback.linger_zero());
    }
}

#[cfg(test)]
mod linked_fdopen_tests {
    use super::*;
    use std::os::fd::AsRawFd;

    fn request(fd: i32) -> Vec<u8> {
        let mut bytes = vec![1, 1];
        bytes.extend_from_slice(&fd.to_be_bytes());
        bytes.extend_from_slice(&1u32.to_be_bytes());
        bytes
    }

    fn donor() -> socket2::Socket {
        let socket = socket2::Socket::new(
            socket2::Domain::IPV4,
            socket2::Type::STREAM,
            Some(socket2::Protocol::TCP),
        )
        .unwrap();
        socket
            .bind(
                &"127.0.0.1:0"
                    .parse::<std::net::SocketAddr>()
                    .unwrap()
                    .into(),
            )
            .unwrap();
        socket
    }

    #[tokio::test]
    async fn owned_setup_fdopen_preserves_refusal_and_releases_original_ordinal() {
        let mut driver = InetDriverPort::new(InetDriverProtocol::Tcp, "tcp_inet".to_owned(), true);
        driver.prepare_open(&[1, 1, 1]).unwrap().commit();
        let original = driver.socket.as_ref().unwrap().as_raw_fd();
        let generation = driver.socket_generation;
        let invalid = driver.prepare_fdopen_request(&request(-1)).unwrap();
        assert!(matches!(
            driver.fdopen_after_admission(invalid),
            Err(InetDriverOpenError::Host(_))
        ));
        assert_eq!(driver.socket_generation, generation);
        assert_eq!(driver.socket.as_ref().unwrap().as_raw_fd(), original);
        assert!(matches!(driver.socket, Some(InetDriverSocket::Plain(_))));

        let first = donor();
        let accepted = driver
            .prepare_fdopen_request(&request(first.as_raw_fd()))
            .unwrap();
        assert!(matches!(
            driver.fdopen_after_admission(accepted),
            Ok(InetDriverFdopenResult::Open)
        ));
        assert_eq!(
            driver.socket.as_ref().unwrap().as_raw_fd(),
            first.as_raw_fd()
        );
        drop(driver);
        // No owner remains for the overwritten ordinal. OTP leaves that exact
        // fd open; close this actual test-origin ordinal explicitly afterward.
        assert!(
            crate::socket_descriptor::Nonowning(original)
                .address(false)
                .is_ok()
        );
        nix::unistd::close(original).unwrap();
        assert!(first.local_addr().is_ok());
    }

    #[tokio::test]
    async fn repeated_setup_fdopen_keeps_the_original_selection_owner() {
        let mut driver = InetDriverPort::new(InetDriverProtocol::Tcp, "tcp_inet".to_owned(), true);
        let first = donor();
        let second = donor();
        let accepted = driver
            .prepare_fdopen_request(&request(first.as_raw_fd()))
            .unwrap();
        driver.fdopen_after_admission(accepted).unwrap();
        let Some(InetDriverSocket::External(original)) = &driver.socket else {
            panic!("accepted borrowed source");
        };
        let original = original.clone();
        let accepted = driver
            .prepare_fdopen_request(&request(second.as_raw_fd()))
            .unwrap();
        driver.fdopen_after_admission(accepted).unwrap();
        let Some(InetDriverSocket::External(current)) = &driver.socket else {
            panic!("same borrowed source");
        };
        assert!(std::sync::Arc::ptr_eq(&original, current));
        assert_eq!(original.as_raw_fd(), second.as_raw_fd());
        drop(driver);
        drop(original);
        assert!(first.local_addr().is_ok());
        assert!(second.local_addr().is_ok());
    }
}
