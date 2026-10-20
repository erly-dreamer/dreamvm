//! Raw query preparation for the original canonical classic socket row.
use crate::classic_port::{ClassicPortResource, ClassicResource};
use std::os::fd::AsRawFd;

#[derive(Debug)]
pub(crate) enum ClassicControlFailure {
    Storage,
    Driver(&'static str),
}

/// An admitted reply and callback activity from the original socket source.
#[doc(hidden)]
pub struct PreparedClassicControlQuery {
    reply: Vec<u8>,
    activity: std::sync::Arc<dreamvm_resources::port_profile::PortActivityToken>,
}
impl PreparedClassicControlQuery {
    /// Transfer the prepared bytes and original activity for guard-free publication.
    #[must_use]
    pub fn into_parts(
        self,
    ) -> (
        Vec<u8>,
        std::sync::Arc<dreamvm_resources::port_profile::PortActivityToken>,
    ) {
        (self.reply, self.activity)
    }
}

pub(crate) fn query(
    resource: &crate::classic_port::ClassicPortResource,
    operation: u32,
    data: &[u8],
    active: dreamvm_resources::socket_delivery::ActiveMode,
) -> Result<Option<Vec<u8>>, ClassicControlFailure> {
    use ClassicControlFailure as Error;
    let command = operation.checked_sub(0x03f1_a300);
    let reply = match command {
        Some(4 | 5) => name(resource, command == Some(4)),
        Some(8) => crate::inet_getopts::classic_control_getopts(resource, data, active),
        Some(11) => stats(resource, data),
        Some(12) => hostname(data),
        Some(14) => descriptor_fd(resource),
        Some(15) => descriptor_type(resource),
        Some(17) => servbyname(data),
        Some(18) => servbyport(data),
        Some(19) => set_name(resource, data),
        Some(20) => set_peer(resource, data),
        Some(21) => getiflist(resource, data),
        Some(22) => ifget(resource, data),
        Some(23) => ifset(resource, data),
        Some(25) => ifaddrs(resource, data),
        Some(29) => addrs(resource, data, false),
        Some(30) => addrs(resource, data, true),
        Some(43) => unrecv(resource, data),
        _ => return Ok(None),
    };
    match reply {
        Ok(reply) => Ok(Some(reply)),
        Err(Error::Storage) => Err(Error::Storage),
        Err(Error::Driver(error)) => {
            let mut reply = Vec::new();
            reply
                .try_reserve_exact(1 + error.len())
                .map_err(|_| Error::Storage)?;
            reply.push(0);
            reply.extend_from_slice(error.as_bytes());
            Ok(Some(reply))
        }
    }
}
fn stats(resource: &ClassicPortResource, data: &[u8]) -> Result<Vec<u8>, ClassicControlFailure> {
    use ClassicControlFailure as Error;
    let values = match resource.original_resource() {
        ClassicResource::Connected(socket) => socket
            .with_value(|state| state.inner().stats.snapshot())
            .ok(),
        ClassicResource::Listener(_) => Some([0; 10]),
        ClassicResource::Datagram(socket) => socket
            .with_value(|state| state.inner().stats.snapshot())
            .ok(),
    }
    .ok_or(Error::Driver("einval"))?;
    getstat_bytes(data, &values).map_err(Error::Driver)
}

/// Encode `INET_REQ_GETSTAT` reply from a 10-element statistics snapshot.
///
/// # Errors
///
/// Returns `"einval"` if the requested statistics option list is invalid or
/// allocation fails.
pub fn getstat_bytes(data: &[u8], values: &[u64; 10]) -> Result<Vec<u8>, &'static str> {
    let size = data
        .iter()
        .try_fold(1_usize, |size, id| {
            size.checked_add(if matches!(id, 9 | 10) { 9 } else { 5 })
        })
        .ok_or("einval")?;
    let mut reply = Vec::new();
    if size > 64 * 1024 {
        return Ok(reply);
    }
    reply.try_reserve_exact(size).map_err(|_| "einval")?;
    reply.push(1);
    for &id in data {
        let index = match id {
            1 => 1,
            2 => 2,
            3 => 3,
            4 => 4,
            5 => 6,
            6 => 7,
            7 => 8,
            8 => 9,
            9 => 0,
            10 => 5,
            _ => return Err("einval"),
        };
        reply.push(id);
        if matches!(id, 9 | 10) {
            reply.extend_from_slice(&values[index].to_be_bytes());
        } else {
            reply.extend_from_slice(&(values[index] as u32).to_be_bytes());
        }
    }
    Ok(reply)
}

fn endpoint(
    resource: &ClassicPortResource,
    peer: bool,
) -> Result<crate::resource::Endpoint, ClassicControlFailure> {
    use ClassicControlFailure as Error;
    if peer {
        if !resource.is_connected() {
            return Err(Error::Driver("enotconn"));
        }
        if let Some(endpoint) = resource.peer_override() {
            return Ok(endpoint);
        }
    } else if let Some(endpoint) = resource.name_override() {
        return Ok(endpoint);
    }
    match resource.original_resource() {
        ClassicResource::Connected(socket) => socket
            .with_value(|state| {
                if peer {
                    crate::resource::socket_peer_addr(state.inner())
                } else {
                    crate::resource::socket_local_addr(state.inner())
                }
            })
            .ok()
            .flatten(),
        ClassicResource::Listener(listener) => {
            if peer {
                None
            } else {
                listener.with_value(|state| state.local_addr()).ok()
            }
        }
        ClassicResource::Datagram(socket) => socket
            .with_value(|state| {
                if peer {
                    state.connected_peer()
                } else {
                    state.clone_inner().observed_local_endpoint()
                }
            })
            .ok()
            .flatten(),
    }
    .ok_or(Error::Driver(if peer { "enotconn" } else { "einval" }))
}

fn descriptor_family(resource: &ClassicPortResource) -> Option<u8> {
    let supplied = match resource.original_resource() {
        ClassicResource::Connected(socket) => socket
            .with_value(|state| state.inner().socket_fd.address_family())
            .ok()
            .flatten(),
        ClassicResource::Datagram(socket) => socket
            .with_value(|state| match state.inner().sock_handle.as_ref() {
                crate::resource::DatagramSocket::External(socket) => socket.address_family(),
                _ => None,
            })
            .ok()
            .flatten(),
        ClassicResource::Listener(_) => None,
    };
    if let Some(family) = supplied {
        return Some(family);
    }
    if let Some(fd) = resource.control_raw_fd()
        && let Ok(addr) = crate::socket_descriptor::Nonowning(fd).address(false)
    {
        if addr.is_ipv4() {
            return Some(1);
        } else if addr.is_ipv6() {
            return Some(2);
        } else if addr.is_unix() {
            return Some(5);
        }
    }
    None
}

fn set_name(resource: &ClassicPortResource, data: &[u8]) -> Result<Vec<u8>, ClassicControlFailure> {
    use ClassicControlFailure as Error;
    let sfamily = descriptor_family(resource);
    let endpoint = parse_endpoint_wire(data, sfamily).map_err(Error::Driver)?;
    resource.set_name_override(endpoint);
    let mut reply = Vec::new();
    reply.try_reserve_exact(1).map_err(|_| Error::Storage)?;
    reply.push(1);
    Ok(reply)
}

fn set_peer(resource: &ClassicPortResource, data: &[u8]) -> Result<Vec<u8>, ClassicControlFailure> {
    use ClassicControlFailure as Error;
    let sfamily = descriptor_family(resource);
    let endpoint = parse_endpoint_wire(data, sfamily).map_err(Error::Driver)?;
    resource.set_peer_override(endpoint);
    let mut reply = Vec::new();
    reply.try_reserve_exact(1).map_err(|_| Error::Storage)?;
    reply.push(1);
    Ok(reply)
}

fn unrecv(resource: &ClassicPortResource, data: &[u8]) -> Result<Vec<u8>, ClassicControlFailure> {
    use ClassicControlFailure as Error;
    match resource.original_resource() {
        ClassicResource::Connected(socket) => socket
            .with_value(|state| {
                let inner = state.inner();
                if inner.closed.load(std::sync::atomic::Ordering::SeqCst)
                    || !inner.socket_fd.has_descriptor()
                    || !matches!(
                        *inner.role.lock().expect("TCP role mutex poisoned"),
                        crate::resource::TcpRole::Connected
                    )
                {
                    return Err(Error::Driver("enotconn"));
                }
                if !data.is_empty() {
                    let mut buf = match inner.recv_buf.try_lock() {
                        Ok(g) => g,
                        Err(_) => {
                            if tokio::runtime::Handle::try_current().is_ok() {
                                loop {
                                    if let Ok(g) = inner.recv_buf.try_lock() {
                                        break g;
                                    }
                                    std::thread::yield_now();
                                }
                            } else {
                                inner.recv_buf.blocking_lock()
                            }
                        }
                    };
                    buf.reserve(data.len());
                    buf.splice(0..0, data.iter().copied());
                }
                inner.rearm.notify_one();
                Ok(())
            })
            .map_err(|_| Error::Driver("enotconn"))??,
        ClassicResource::Listener(_) => return Err(Error::Driver("enotconn")),
        ClassicResource::Datagram(_) => return Err(Error::Driver("exbadport")),
    }
    let mut reply = Vec::new();
    reply.try_reserve_exact(1).map_err(|_| Error::Storage)?;
    reply.push(1);
    Ok(reply)
}

/// Parse an address buffer from SETNAME / SETPEER wire format.
///
/// # Errors
///
/// Returns `Err("einval")` on length or value error, or `Err("eafnosupport")`
/// on an unknown or unsupported family tag.
pub fn parse_endpoint_wire(
    data: &[u8],
    sfamily: Option<u8>,
) -> Result<Option<crate::resource::Endpoint>, &'static str> {
    if data.is_empty() {
        return Ok(None);
    }
    if data.len() < 2 {
        return Err("einval");
    }
    let family_tag = data[0];
    let rest = &data[1..];
    match family_tag {
        1 => {
            if rest.len() < 6 {
                return Err("einval");
            }
            let port = u16::from_be_bytes([rest[0], rest[1]]);
            let ip = std::net::Ipv4Addr::new(rest[2], rest[3], rest[4], rest[5]);
            Ok(Some(crate::resource::Endpoint::Inet(
                std::net::SocketAddr::V4(std::net::SocketAddrV4::new(ip, port)),
            )))
        }
        2 => {
            if rest.len() < 18 {
                return Err("einval");
            }
            let port = u16::from_be_bytes([rest[0], rest[1]]);
            let mut octets = [0u8; 16];
            octets.copy_from_slice(&rest[2..18]);
            let ip = std::net::Ipv6Addr::from(octets);
            Ok(Some(crate::resource::Endpoint::Inet(
                std::net::SocketAddr::V6(std::net::SocketAddrV6::new(ip, port, 0, 0)),
            )))
        }
        3 => {
            if rest.len() < 2 {
                return Err("einval");
            }
            let port = u16::from_be_bytes([rest[0], rest[1]]);
            match sfamily {
                Some(1) => Ok(Some(crate::resource::Endpoint::Inet(
                    std::net::SocketAddr::V4(std::net::SocketAddrV4::new(
                        std::net::Ipv4Addr::UNSPECIFIED,
                        port,
                    )),
                ))),
                Some(2) => Ok(Some(crate::resource::Endpoint::Inet(
                    std::net::SocketAddr::V6(std::net::SocketAddrV6::new(
                        std::net::Ipv6Addr::UNSPECIFIED,
                        port,
                        0,
                        0,
                    )),
                ))),
                _ => Err("einval"),
            }
        }
        4 => {
            if rest.len() < 2 {
                return Err("einval");
            }
            let port = u16::from_be_bytes([rest[0], rest[1]]);
            match sfamily {
                Some(1) => Ok(Some(crate::resource::Endpoint::Inet(
                    std::net::SocketAddr::V4(std::net::SocketAddrV4::new(
                        std::net::Ipv4Addr::LOCALHOST,
                        port,
                    )),
                ))),
                Some(2) => Ok(Some(crate::resource::Endpoint::Inet(
                    std::net::SocketAddr::V6(std::net::SocketAddrV6::new(
                        std::net::Ipv6Addr::LOCALHOST,
                        port,
                        0,
                        0,
                    )),
                ))),
                _ => Err("einval"),
            }
        }
        5 => {
            if rest.is_empty() {
                return Err("einval");
            }
            let len = rest[0] as usize;
            if rest.len() < 1 + len || len > 107 {
                return Err("einval");
            }
            let path = rest[1..1 + len].to_vec();
            Ok(Some(crate::resource::Endpoint::Unix(path)))
        }
        _ => Err("eafnosupport"),
    }
}

fn name(resource: &ClassicPortResource, peer: bool) -> Result<Vec<u8>, ClassicControlFailure> {
    use crate::resource::Endpoint;
    use ClassicControlFailure as Error;
    let endpoint = endpoint(resource, peer)?;
    let size = match &endpoint {
        Endpoint::Inet(address) => {
            if address.is_ipv4() {
                8
            } else {
                20
            }
        }
        Endpoint::Unix(path) => 3 + path.len(),
    };
    let mut reply = Vec::new();
    reply.try_reserve_exact(size).map_err(|_| Error::Storage)?;
    reply.push(1);
    match endpoint {
        Endpoint::Inet(address) => {
            reply.push(if address.is_ipv4() { 1 } else { 2 });
            reply.extend_from_slice(&address.port().to_be_bytes());
            match address.ip() {
                std::net::IpAddr::V4(ip) => reply.extend_from_slice(&ip.octets()),
                std::net::IpAddr::V6(ip) => reply.extend_from_slice(&ip.octets()),
            }
        }
        Endpoint::Unix(path) => {
            let size = u8::try_from(path.len()).map_err(|_| Error::Driver("einval"))?;
            reply.extend_from_slice(&[5, size]);
            reply.extend_from_slice(&path);
        }
    }
    Ok(reply)
}

// GETFD observes the same original socket owner, never a fresh fd duplicate.
fn descriptor_fd(resource: &ClassicPortResource) -> Result<Vec<u8>, ClassicControlFailure> {
    use ClassicControlFailure as Error;
    let fd = resource.control_raw_fd().ok_or(Error::Driver("einval"))?;
    let mut reply = Vec::new();
    reply.try_reserve_exact(5).map_err(|_| Error::Storage)?;
    reply.push(1);
    reply.extend_from_slice(&fd.to_be_bytes());
    Ok(reply)
}

// GETTYPE ignores the request payload, as in inet_drv.c. Promotion keeps
// the original allocation, so read its current family and actual socket type.
fn descriptor_type(resource: &ClassicPortResource) -> Result<Vec<u8>, ClassicControlFailure> {
    use crate::resource::Endpoint;
    use ClassicControlFailure as Error;
    // FDOPEN with bound=false records these exact bytes without checking
    // the donor's actual domain/type. GETTYPE reports that admitted header.
    let supplied = match resource.original_resource() {
        ClassicResource::Connected(socket) => socket
            .with_value(|state| state.inner().socket_fd.supplied_type())
            .ok()
            .flatten(),
        ClassicResource::Datagram(socket) => socket
            .with_value(|state| match state.inner().sock_handle.as_ref() {
                crate::resource::DatagramSocket::External(socket) => socket.supplied_type(),
                _ => None,
            })
            .ok()
            .flatten(),
        ClassicResource::Listener(_) => None,
    };
    let (family, kind) = if let Some((family, kind)) = supplied {
        (u32::from(family), u32::from(kind))
    } else {
        let family = match endpoint(resource, false)? {
            Endpoint::Inet(address) if address.is_ipv4() => 1_u32,
            Endpoint::Inet(_) => 2,
            Endpoint::Unix(_) => 5,
        };
        let kind = match resource.original_resource() {
            ClassicResource::Connected(_) | ClassicResource::Listener(_) => socket2::Type::STREAM,
            ClassicResource::Datagram(socket) => socket
                .with_value(|state| {
                    crate::socket_descriptor::integer_option(
                        state.clone_inner().sock_handle.as_raw_fd(),
                        libc::SO_TYPE,
                    )
                    .map(socket2::Type::from)
                })
                .map_err(|_| Error::Driver("einval"))?
                .map_err(|_| Error::Driver("einval"))?,
        };
        let kind = match kind {
            socket2::Type::STREAM => 1_u32,
            socket2::Type::DGRAM => 2,
            socket2::Type::SEQPACKET => 3,
            _ => 0,
        };
        (family, kind)
    };
    let mut reply = Vec::new();
    reply.try_reserve_exact(9).map_err(|_| Error::Storage)?;
    reply.push(1);
    reply.extend_from_slice(&family.to_be_bytes());
    reply.extend_from_slice(&kind.to_be_bytes());
    Ok(reply)
}

impl crate::classic_port::ClassicPortResource {
    /// Prepare raw query bytes from this original canonical socket allocation.
    /// Unsupported control commands remain outside this query-only boundary.
    ///
    /// # Errors
    /// Storage refusal leaves the original Home request and socket unchanged.
    #[doc(hidden)]
    #[allow(
        clippy::result_unit_err,
        reason = "internal admission refusal retains the original Home request"
    )]
    pub fn prepare_control_query(
        &self,
        operation: u32,
        data: &[u8],
    ) -> Result<Option<PreparedClassicControlQuery>, ()> {
        if operation == 0x03f1_a300 + 16 {
            // inet_drv.c GETSTATUS ignores request data and returns the
            // original descriptor state as four big-endian bytes.
            let status = self.control_descriptor_status().ok_or(())?;
            let mut reply = Vec::new();
            reply.try_reserve_exact(5).map_err(|_| ())?;
            reply.push(1);
            reply.extend_from_slice(&status.to_be_bytes());
            let activity = self.activity_source().ok_or(())?.reserve()?;
            return Ok(Some(PreparedClassicControlQuery { reply, activity }));
        }
        let reply = match query(self, operation, data, self.control_active_mode().ok_or(())?) {
            Ok(Some(reply)) => reply,
            Ok(None) => return Ok(None),
            Err(_) => return Err(()),
        };
        let activity = self.activity_source().ok_or(())?.reserve()?;
        Ok(Some(PreparedClassicControlQuery { reply, activity }))
    }
}

/// Encode `INET_REQ_GETHOSTNAME` reply with the system hostname.
///
/// # Errors
///
/// Returns `"einval"` if `data` is non-empty or reading the system hostname fails.
pub fn gethostname_bytes(data: &[u8]) -> Result<Vec<u8>, &'static str> {
    if !data.is_empty() {
        return Err("einval");
    }
    let mut reply = Vec::new();
    reply.try_reserve_exact(257).map_err(|_| "einval")?;
    let (bytes, length) = crate::net_nif::hostname_bytes().map_err(|_| "einval")?;
    reply.push(1);
    reply.extend_from_slice(&bytes[..length]);
    Ok(reply)
}

/// Encode `INET_REQ_GETSERVBYNAME` reply.
///
/// # Errors
///
/// Returns `"einval"` if `data` is malformed or the service lookup fails.
pub fn servbyname_bytes(data: &[u8]) -> Result<Vec<u8>, &'static str> {
    if data.len() < 2 {
        return Err("einval");
    }
    let l1 = data[0] as usize;
    let rest = &data[1..];
    if l1 >= rest.len() {
        return Err("einval");
    }
    let name = &rest[..l1];
    let rest2 = &rest[l1..];
    let l2 = rest2[0] as usize;
    let rest3 = &rest2[1..];
    if l2 > rest3.len() || l2 == 0 {
        return Err("einval");
    }
    let proto = &rest3[..l2];
    let port = crate::net_nif::inet_drv_getservbyname(name, proto).ok_or("einval")?;
    let mut reply = Vec::new();
    reply.try_reserve_exact(3).map_err(|_| "einval")?;
    reply.push(1);
    reply.extend_from_slice(&port.to_be_bytes());
    Ok(reply)
}

/// Encode `INET_REQ_GETSERVBYPORT` reply.
///
/// # Errors
///
/// Returns `"einval"` if `data` is malformed or the service lookup fails.
pub fn servbyport_bytes(data: &[u8]) -> Result<Vec<u8>, &'static str> {
    if data.len() < 3 {
        return Err("einval");
    }
    let port = u16::from_be_bytes([data[0], data[1]]);
    let l1 = data[2] as usize;
    let rest = &data[3..];
    if l1 > rest.len() || l1 == 0 {
        return Err("einval");
    }
    let proto = &rest[..l1];
    let name = crate::net_nif::inet_drv_getservbyport(port, proto).ok_or("einval")?;
    let mut reply = Vec::new();
    reply
        .try_reserve_exact(1 + name.len())
        .map_err(|_| "einval")?;
    reply.push(1);
    reply.extend_from_slice(&name);
    Ok(reply)
}

fn hostname(data: &[u8]) -> Result<Vec<u8>, ClassicControlFailure> {
    gethostname_bytes(data).map_err(ClassicControlFailure::Driver)
}

fn servbyname(data: &[u8]) -> Result<Vec<u8>, ClassicControlFailure> {
    servbyname_bytes(data).map_err(ClassicControlFailure::Driver)
}

fn servbyport(data: &[u8]) -> Result<Vec<u8>, ClassicControlFailure> {
    servbyport_bytes(data).map_err(ClassicControlFailure::Driver)
}

fn getiflist(
    resource: &ClassicPortResource,
    _data: &[u8],
) -> Result<Vec<u8>, ClassicControlFailure> {
    use ClassicControlFailure as Error;
    let fd = resource
        .control_raw_fd()
        .ok_or(Error::Driver("exbadport"))?;
    crate::socket_ioctl::inet_drv_getiflist(fd).map_err(|_| Error::Driver("einval"))
}

fn ifget(resource: &ClassicPortResource, data: &[u8]) -> Result<Vec<u8>, ClassicControlFailure> {
    use ClassicControlFailure as Error;
    let fd = resource
        .control_raw_fd()
        .ok_or(Error::Driver("exbadport"))?;
    crate::socket_ioctl::inet_drv_ctl_ifget(fd, data).map_err(Error::Driver)
}

fn ifset(resource: &ClassicPortResource, data: &[u8]) -> Result<Vec<u8>, ClassicControlFailure> {
    use ClassicControlFailure as Error;
    let fd = resource
        .control_raw_fd()
        .ok_or(Error::Driver("exbadport"))?;
    crate::socket_ioctl::inet_drv_ctl_ifset(fd, data).map_err(Error::Driver)
}

fn ifaddrs(resource: &ClassicPortResource, _data: &[u8]) -> Result<Vec<u8>, ClassicControlFailure> {
    use ClassicControlFailure as Error;
    let _fd = resource
        .control_raw_fd()
        .ok_or(Error::Driver("exbadport"))?;
    crate::getifaddrs::encode_inet_drv_getifaddrs().map_err(|_| Error::Driver("einval"))
}

fn addrs(
    resource: &ClassicPortResource,
    data: &[u8],
    peer: bool,
) -> Result<Vec<u8>, ClassicControlFailure> {
    use ClassicControlFailure as Error;
    if data.len() != 4 {
        return Err(Error::Driver("einval"));
    }
    let _fd = resource
        .control_raw_fd()
        .ok_or(Error::Driver("exbadport"))?;
    if peer && !resource.is_connected() {
        return Err(Error::Driver("enotconn"));
    }
    let endpoint = match resource.original_resource() {
        ClassicResource::Connected(socket) => socket
            .with_value(|state| {
                if peer {
                    crate::resource::socket_peer_addr(state.inner())
                } else {
                    crate::resource::socket_local_addr(state.inner())
                }
            })
            .ok()
            .flatten(),
        ClassicResource::Listener(listener) => {
            if peer {
                None
            } else {
                listener.with_value(|state| state.local_addr()).ok()
            }
        }
        ClassicResource::Datagram(socket) => socket
            .with_value(|state| {
                if peer {
                    state.connected_peer()
                } else {
                    state.clone_inner().observed_local_endpoint()
                }
            })
            .ok()
            .flatten(),
    }
    .ok_or(Error::Driver(if peer { "enotconn" } else { "einval" }))?;
    match endpoint {
        crate::resource::Endpoint::Inet(addr) => {
            let mut reply = Vec::new();
            let size = if addr.is_ipv4() { 8 } else { 20 };
            reply.try_reserve_exact(size).map_err(|_| Error::Storage)?;
            reply.push(1);
            reply.push(if addr.is_ipv4() { 1 } else { 2 });
            reply.extend_from_slice(&addr.port().to_be_bytes());
            match addr.ip() {
                std::net::IpAddr::V4(ip) => reply.extend_from_slice(&ip.octets()),
                std::net::IpAddr::V6(ip) => reply.extend_from_slice(&ip.octets()),
            }
            Ok(reply)
        }
        crate::resource::Endpoint::Unix(path) => {
            let len = u8::try_from(path.len()).map_err(|_| Error::Driver("einval"))?;
            let mut reply = Vec::new();
            reply
                .try_reserve_exact(3 + usize::from(len))
                .map_err(|_| Error::Storage)?;
            reply.push(1);
            reply.push(5);
            reply.push(len);
            reply.extend_from_slice(&path);
            Ok(reply)
        }
    }
}
