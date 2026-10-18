//! Socket endpoints and sockaddr encoding and decoding.

use super::*;

// ---------------------------------------------------------------------------
// Map / sockaddr parsing
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
pub(crate) enum SocketEndpoint {
    Inet(SocketAddr),
    /// Public path bytes. A leading NUL is Linux's abstract namespace; an
    /// empty binary is the unnamed endpoint.
    Local(Vec<u8>),
}

// ---------------------------------------------------------------------------
// socket2 helpers
// ---------------------------------------------------------------------------

pub(super) fn s2_domain(d: SockDomain) -> socket2::Domain {
    match d {
        SockDomain::Inet => socket2::Domain::IPV4,
        SockDomain::Inet6 => socket2::Domain::IPV6,
        SockDomain::Local => socket2::Domain::UNIX,
    }
}

/// The modern host's `sockaddr_un` builder.
///
/// Shared with the classic entry points, minus the classic driver's own
/// length rule: `prim_socket` validates a local address in Erlang and reports
/// `{error, {invalid, {sockaddr, _}}}` rather than the driver's `einval`, so
/// the two do not share a length policy.
pub(super) fn local_rustix_addr(path: &[u8]) -> io::Result<rustix::net::SocketAddrUnix> {
    crate::resource::unix_sockaddr(path)
}

pub(super) fn bind_endpoint(socket: &socket2::Socket, endpoint: &SocketEndpoint) -> io::Result<()> {
    match endpoint {
        SocketEndpoint::Inet(address) => socket.bind(&(*address).into()),
        SocketEndpoint::Local(path) if path.first() == Some(&0) || path.is_empty() => {
            let address = local_rustix_addr(path)?;
            rustix::net::bind(socket, &address).map_err(Into::into)
        }
        SocketEndpoint::Local(path) => {
            use std::os::unix::ffi::OsStrExt;
            socket.bind(&socket2::SockAddr::unix(std::ffi::OsStr::from_bytes(path))?)
        }
    }
}

pub(super) fn connect_endpoint(
    socket: &socket2::Socket,
    endpoint: &SocketEndpoint,
) -> io::Result<()> {
    match endpoint {
        SocketEndpoint::Inet(address) => socket.connect(&(*address).into()),
        SocketEndpoint::Local(path) if path.first() == Some(&0) || path.is_empty() => {
            let address = local_rustix_addr(path)?;
            rustix::net::connect(socket, &address).map_err(Into::into)
        }
        SocketEndpoint::Local(path) => {
            use std::os::unix::ffi::OsStrExt;
            socket.connect(&socket2::SockAddr::unix(std::ffi::OsStr::from_bytes(path))?)
        }
    }
}

pub(super) fn ordinal_endpoint(endpoint: &SocketEndpoint) -> io::Result<socket2::SockAddr> {
    match endpoint {
        SocketEndpoint::Inet(address) => Ok((*address).into()),
        SocketEndpoint::Local(path) => {
            use std::os::unix::ffi::OsStrExt;
            socket2::SockAddr::unix(std::ffi::OsStr::from_bytes(path))
        }
    }
}

pub(super) fn endpoint_from_sockaddr(address: &socket2::SockAddr) -> Option<SocketEndpoint> {
    if let Some(address) = address.as_socket() {
        return Some(SocketEndpoint::Inet(address));
    }
    if address.family() as i32 != libc::AF_UNIX {
        return None;
    }
    if let Some(name) = address.as_abstract_namespace() {
        let mut path = Vec::with_capacity(name.len() + 1);
        path.push(0);
        path.extend_from_slice(name);
        return Some(SocketEndpoint::Local(path));
    }
    if let Some(path) = address.as_pathname() {
        use std::os::unix::ffi::OsStrExt;
        return Some(SocketEndpoint::Local(path.as_os_str().as_bytes().to_vec()));
    }
    Some(SocketEndpoint::Local(Vec::new()))
}

pub(super) fn connect_in_progress(e: &io::Error) -> bool {
    e.kind() == io::ErrorKind::WouldBlock
        || matches!(
            e.raw_os_error(),
            Some(libc::EINPROGRESS) | Some(libc::EALREADY)
        )
}

pub(super) fn stream_addrs(stream: &ModernStream) -> (SocketEndpoint, SocketEndpoint) {
    let unspec = SocketEndpoint::Inet(SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, 0)));
    let socket = socket2::SockRef::from(stream);
    let local = socket
        .local_addr()
        .ok()
        .as_ref()
        .and_then(endpoint_from_sockaddr)
        .unwrap_or_else(|| unspec.clone());
    let peer = socket
        .peer_addr()
        .ok()
        .as_ref()
        .and_then(endpoint_from_sockaddr)
        .unwrap_or(unspec);
    (local, peer)
}

pub(super) fn make_stream_state(stream: impl Into<ModernStream>) -> SockState {
    use std::os::fd::AsRawFd;
    let stream = stream.into();
    let primary_fd = stream.as_fd().as_raw_fd();
    let (local, peer) = stream_addrs(&stream);
    let control = socket2::SockRef::from(&stream).try_clone().ok();
    let (rd, wr) = match stream {
        ModernStream::Tcp(stream) => {
            let (read, write) = stream.into_split();
            (ModernReadHalf::Tcp(read), ModernWriteHalf::Tcp(write))
        }
        ModernStream::Unix(stream) => {
            let (read, write) = stream.into_split();
            (ModernReadHalf::Unix(read), ModernWriteHalf::Unix(write))
        }
    };
    SockState::Stream(StreamState {
        primary_fd,
        rd: Arc::new(tokio::sync::Mutex::new(rd)),
        wr: Arc::new(Mutex::new(Some(wr))),
        control,
        local,
        peer,
    })
}

/// Drop a socket state while preserving abortive-linger semantics.
///
/// Tokio's owned TCP write half normally calls `shutdown(SHUT_WR)` on drop,
/// which turns every close into a graceful FIN even when the descriptor has
/// `SO_LINGER {true, 0}`. `forget` disables only that implicit half-close; the
/// read half and duplicated control descriptor still close normally, and the
/// kernel applies the live linger setting when the last descriptor closes.
pub(super) fn drop_socket_state(state: SockState) {
    if let SockState::Stream(stream) = state {
        let mut write = stream
            .wr
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let abortive = stream
            .control
            .as_ref()
            .and_then(|socket| socket.linger().ok())
            .flatten()
            .is_some_and(|duration| duration.is_zero())
            || write
                .as_ref()
                .and_then(|half| socket2::SockRef::from(half).linger().ok())
                .flatten()
                .is_some_and(|duration| duration.is_zero());
        if abortive && let Some(write) = write.take() {
            write.forget();
        }
    }
}

pub(super) fn close_slot_state(slot: &Slot) {
    let (state, metadata) = {
        let mut state = slot.state.lock().expect("slot");
        let state = std::mem::replace(&mut *state, SockState::Closed);
        let metadata = slot
            .otp
            .lock()
            .expect("socket otp options poisoned")
            .meta
            .take();
        (state, metadata)
    };
    drop_socket_state(state);
    let _ = socket_meta_selected::retire(metadata);
}

/// Return a canceled asynchronous connect to an ordinary open descriptor.
///
/// POSIX cancellation stops the select registration, not the kernel's connect;
/// OTP therefore documents the socket's connection state as uncertain. Moving
/// the descriptor back to `Raw` clears DREAM's logical `connecting` state while
/// retaining the same host socket for close or a same-address retry.
pub(super) fn reset_cancelled_connect(slot: &Slot) {
    let _metadata_retirement = socket_meta_selected::ClosedMetadataRetirement(slot);
    let mut state = slot.state.lock().expect("slot");
    if let SockState::Nonowning { connecting, .. } = &mut *state {
        *connecting = false;
        return;
    }
    match std::mem::replace(&mut *state, SockState::Closed) {
        SockState::Connecting(stream) => match stream.into_socket() {
            Ok(stream) => *state = SockState::Raw(stream),
            Err(_) => *state = SockState::Closed,
        },
        other => *state = other,
    }
}

/// Borrow the descriptor represented by any stable socket state.
///
/// Connected streams normally use their duplicated control descriptor so an
/// outstanding receive cannot block a synchronous control operation.
/// Descriptor duplication can fail under host resource pressure; only that
/// fallback may surface `eagain` when the read half is busy.
pub(super) fn with_host_socket<T>(
    state: &SockState,
    operation: impl FnOnce(&socket2::SockRef<'_>) -> io::Result<T>,
) -> io::Result<T> {
    match state {
        SockState::Raw(socket) => operation(&socket2::SockRef::from(socket)),
        SockState::Listener(listener) => operation(&socket2::SockRef::from(listener.as_ref())),
        SockState::Stream(stream) => {
            if let Some(control) = &stream.control {
                return operation(&socket2::SockRef::from(control));
            }
            let read = stream
                .rd
                .try_lock()
                .map_err(|_| io::ErrorKind::WouldBlock)?;
            operation(&socket2::SockRef::from(&*read))
        }
        SockState::Udp(socket) => operation(&socket2::SockRef::from(socket.as_ref())),
        SockState::Connecting(_) => Err(io::ErrorKind::WouldBlock.into()),
        SockState::Nonowning { .. } => Err(io::ErrorKind::Unsupported.into()),
        SockState::Closed => Err(io::ErrorKind::NotConnected.into()),
    }
}

// ---------------------------------------------------------------------------
// prim_socket:open/4
// ---------------------------------------------------------------------------

/// IANA protocol number for SCTP.
///
/// Named here rather than taken from `libc` because the constant is absent from
/// several of the targets this crate builds for, while the wire number is fixed
/// by IANA and identical everywhere.
pub(super) const IPPROTO_SCTP: i32 = 132;

/// Whether this host can actually create an SCTP socket.
///
/// OTP answers `socket:supports(sctp)` from a *build-time* `HAVE_SCTP`; DREAM
/// has no build step to record, so it asks the kernel once and caches the
/// answer. That is strictly more accurate: an OTP built with libsctp still
/// fails every SCTP open on a kernel without the module loaded, whereas this
/// probe reports the capability DREAM can really deliver. The probe runs once
/// per VM and closes its descriptor immediately.
pub(super) fn host_supports_sctp() -> bool {
    static SUPPORTED: OnceLock<bool> = OnceLock::new();
    *SUPPORTED.get_or_init(|| {
        socket2::Socket::new(
            socket2::Domain::IPV4,
            socket2::Type::SEQPACKET,
            Some(socket2::Protocol::from(IPPROTO_SCTP)),
        )
        .is_ok()
    })
}

/// Classify an adopted descriptor's live state so the ordinary operations work
/// on it.
///
/// OTP records only "connected or not" because its descriptor is one C struct.
/// DREAM's states are distinct types, so the same three facts the kernel
/// reports -- listening, connected, message-oriented -- have to pick the state
/// before the first `recv` or `accept` arrives.
pub(super) fn adopted_socket_state(
    socket: socket2::Socket,
    domain: SockDomain,
    typ: SockType,
    listening: bool,
) -> io::Result<SockState> {
    if typ.is_message_oriented() {
        // A message-oriented descriptor stays `Raw` until its first use, which
        // is where DREAM already promotes it to the reactor.
        return Ok(SockState::Raw(socket));
    }
    if listening {
        socket.set_nonblocking(true)?;
        let listener = match domain {
            SockDomain::Inet | SockDomain::Inet6 => {
                ModernListener::Tcp(TcpListener::from_std(socket.into())?)
            }
            SockDomain::Local => ModernListener::Unix(UnixListener::from_std(socket.into())?),
        };
        return Ok(SockState::Listener(Arc::new(listener)));
    }
    if socket.peer_addr().is_err() {
        return Ok(SockState::Raw(socket));
    }
    socket.set_nonblocking(true)?;
    Ok(match domain {
        SockDomain::Inet | SockDomain::Inet6 => {
            make_stream_state(TcpStream::from_std(socket.into())?)
        }
        SockDomain::Local => make_stream_state(UnixStream::from_std(socket.into())?),
    })
}

pub(super) fn selected_endpoint_map<'build>(
    builder: &mut NativeBuild<'_, 'build>,
    endpoint: SocketEndpoint,
) -> Result<NativeBuilt<'build>, RegionSetTermBuildRejection> {
    match endpoint {
        SocketEndpoint::Inet(SocketAddr::V4(address)) => {
            let mut octets = Vec::new();
            octets
                .try_reserve_exact(4)
                .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
            for octet in address.ip().octets() {
                octets.push(builder.small(i64::from(octet))?);
            }
            let addr = builder.tuple(&octets)?;
            let family = builder.atom(Atom::known("inet"))?;
            let port = builder.small(i64::from(address.port()))?;
            builder.ordered_atom_map(&[
                (Atom::known("addr"), addr),
                (Atom::known("family"), family),
                (Atom::known("port"), port),
            ])
        }
        SocketEndpoint::Inet(SocketAddr::V6(address)) => {
            let mut segments = Vec::new();
            segments
                .try_reserve_exact(8)
                .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
            for segment in address.ip().segments() {
                segments.push(builder.small(i64::from(segment))?);
            }
            let addr = builder.tuple(&segments)?;
            let family = builder.atom(Atom::known("inet6"))?;
            let flowinfo = builder.small(i64::from(address.flowinfo()))?;
            let port = builder.small(i64::from(address.port()))?;
            let scope_id = builder.small(i64::from(address.scope_id()))?;
            builder.ordered_atom_map(&[
                (Atom::known("addr"), addr),
                (Atom::known("family"), family),
                (Atom::known("flowinfo"), flowinfo),
                (Atom::known("port"), port),
                (Atom::known("scope_id"), scope_id),
            ])
        }
        SocketEndpoint::Local(path) => {
            let family = builder.atom(Atom::known("local"))?;
            let path = builder.binary(path)?;
            builder
                .ordered_atom_map(&[(Atom::known("family"), family), (Atom::known("path"), path)])
        }
    }
}

/// Project the map already encoded by `prim_socket:enc_sockaddr/1` before the
/// host call. The private NIF reports `invalid,sockaddr` for a failed decode;
/// the loaded wrapper attaches the caller's original address to that reason.
pub(super) fn selected_endpoint_ref(
    value: TermRef<'_>,
) -> Result<Option<SocketEndpoint>, ExceptionSpec> {
    selected_endpoint_ref_with_pair_limit(value, 32)
}

pub(super) fn selected_endpoint_ref_with_pair_limit(
    value: TermRef<'_>,
    pair_limit: usize,
) -> Result<Option<SocketEndpoint>, ExceptionSpec> {
    let map = match value.bounded_map_pairs(pair_limit, 8) {
        Ok(map) => map,
        Err(RegionSetTermProjectionRejection::Allocation) => {
            return Err(ExceptionSpec::SystemLimit);
        }
        Err(_) => return Err(ExceptionSpec::RustPanic),
    };
    let pairs = match map {
        RegionSetBoundedMapProjection::Pairs(pairs) => pairs,
        RegionSetBoundedMapProjection::NotMap => return Ok(None),
        RegionSetBoundedMapProjection::Limit { .. } => return Err(ExceptionSpec::SystemLimit),
    };
    selected_endpoint_pairs(&pairs)
}

pub(super) fn selected_endpoint_pairs(
    pairs: &[(LexicalBoundedMapField, LexicalBoundedMapField)],
) -> Result<Option<SocketEndpoint>, ExceptionSpec> {
    let field = |name| selected_ioctl_map_value(pairs, name);
    let Some(LexicalBoundedMapField::Atom(family)) = field("family") else {
        return Ok(None);
    };
    let endpoint = match family.as_str() {
        "inet" | "inet6" => {
            let Some(LexicalBoundedMapField::Small(port)) = field("port") else {
                return Ok(None);
            };
            let Ok(port) = u16::try_from(*port) else {
                return Ok(None);
            };
            let address = match (family.as_str(), field("addr")) {
                ("inet", Some(LexicalBoundedMapField::Atom(atom))) => match atom.as_str() {
                    "any" => SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, port)),
                    "loopback" => SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::LOCALHOST, port)),
                    "broadcast" => SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::BROADCAST, port)),
                    _ => return Ok(None),
                },
                ("inet", Some(LexicalBoundedMapField::SmallTuple(parts))) if parts.len() == 4 => {
                    let mut octets = [0_u8; 4];
                    for (octet, part) in octets.iter_mut().zip(parts.iter()) {
                        let Ok(value) = u8::try_from(*part) else {
                            return Ok(None);
                        };
                        *octet = value;
                    }
                    SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::from(octets), port))
                }
                ("inet6", value) => {
                    let address = match value {
                        Some(LexicalBoundedMapField::Atom(atom)) if atom.as_str() == "any" => {
                            Ipv6Addr::UNSPECIFIED
                        }
                        Some(LexicalBoundedMapField::Atom(atom)) if atom.as_str() == "loopback" => {
                            Ipv6Addr::LOCALHOST
                        }
                        Some(LexicalBoundedMapField::SmallTuple(parts)) if parts.len() == 8 => {
                            let mut segments = [0_u16; 8];
                            for (segment, part) in segments.iter_mut().zip(parts.iter()) {
                                let Ok(value) = u16::try_from(*part) else {
                                    return Ok(None);
                                };
                                *segment = value;
                            }
                            Ipv6Addr::from(segments)
                        }
                        _ => return Ok(None),
                    };
                    let scalar = |name| match field(name) {
                        Some(LexicalBoundedMapField::Small(value)) => u32::try_from(*value).ok(),
                        _ => None,
                    };
                    let (Some(flowinfo), Some(scope_id)) = (scalar("flowinfo"), scalar("scope_id"))
                    else {
                        return Ok(None);
                    };
                    SocketAddr::V6(SocketAddrV6::new(address, port, flowinfo, scope_id))
                }
                _ => return Ok(None),
            };
            SocketEndpoint::Inet(address)
        }
        "local" => match field("path") {
            Some(LexicalBoundedMapField::Binary(path)) => {
                let mut bytes = Vec::new();
                bytes
                    .try_reserve_exact(path.len())
                    .map_err(|_| ExceptionSpec::SystemLimit)?;
                bytes.extend_from_slice(path);
                SocketEndpoint::Local(bytes)
            }
            _ => return Ok(None),
        },
        _ => return Ok(None),
    };
    Ok(Some(endpoint))
}

pub(super) fn selected_endpoint_arg(
    args: BifArgs<'_>,
    index: usize,
) -> Result<Option<SocketEndpoint>, ExceptionSpec> {
    match args.with_term_ref(index, selected_endpoint_ref) {
        Ok(result) => result,
        Err(BifArgAccessRejection::Projection(RegionSetTermProjectionRejection::Allocation)) => {
            Err(ExceptionSpec::SystemLimit)
        }
        Err(_) => Err(ExceptionSpec::RustPanic),
    }
}
