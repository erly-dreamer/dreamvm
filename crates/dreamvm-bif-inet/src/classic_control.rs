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
        Some(16) => status(resource),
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

fn status(resource: &ClassicPortResource) -> Result<Vec<u8>, ClassicControlFailure> {
    use ClassicControlFailure as Error;
    let status = resource
        .control_descriptor_status()
        .ok_or(Error::Driver("einval"))?;
    getstatus_bytes(status).map_err(Error::Driver)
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

/// Encode `INET_REQ_GETSTATUS` reply with the descriptor status.
///
/// # Errors
///
/// Returns `"einval"` if allocation fails.
pub fn getstatus_bytes(status: u32) -> Result<Vec<u8>, &'static str> {
    let mut reply = Vec::new();
    reply.try_reserve_exact(5).map_err(|_| "einval")?;
    reply.push(1);
    reply.extend_from_slice(&status.to_be_bytes());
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::classic_port::ClassicPortResource;
    use crate::resource::{AcceptedStream, ListenerState, SocketState};
    use crate::udp::UdpSocketState;
    use dreamvm_resources::Resource;
    use dreamvm_term::Pid;
    use std::sync::Arc;

    struct LiveIndexInput;
    impl dreamvm_resources::port_membership::SelectedPortMembership for LiveIndexInput {
        fn is_live(&self, id: u64) -> bool {
            id == 1 || id == 2
        }
        fn linked_ports(&self, _: &Pid) -> Result<Vec<dreamvm_term::Port>, ()> {
            Ok(Vec::new())
        }
    }

    #[test]
    fn getstatus_bytes_encoding() {
        assert_eq!(getstatus_bytes(0).unwrap(), vec![1, 0, 0, 0, 0]);
        assert_eq!(getstatus_bytes(1).unwrap(), vec![1, 0, 0, 0, 1]);
        assert_eq!(getstatus_bytes(5).unwrap(), vec![1, 0, 0, 0, 5]);
        assert_eq!(getstatus_bytes(9).unwrap(), vec![1, 0, 0, 0, 9]);
    }

    #[test]
    fn getstatus_listener_tcp() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_io()
            .build()
            .unwrap();
        let _entered = runtime.enter();
        let domain = dreamvm_term::VmIdentityDomain::new();
        let _identity = dreamvm_term::VmIdentityRuntimeOwner::new(domain.clone());
        let port = domain.mint_port(1).unwrap();
        let owner = domain.mint_pid(1, 0).unwrap();
        let route = Arc::new(crate::tcp::TcpRegistry::new());
        route
            .prepare_classic_locator(port.clone(), &domain)
            .unwrap();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let address = listener.local_addr().unwrap();
        let listener = tokio::net::TcpListener::from_std(listener).unwrap();
        let source = dreamvm_resources::port_profile::PortActivitySource::new(
            port.clone(),
            dreamvm_resources::port_profile::PortProfileJournal::new(Arc::new(
                tokio::sync::Notify::new(),
            )),
        );
        let resource = Resource::new_unregistered(
            ListenerState::new(
                crate::resource::ListenerKind::Tcp(Arc::new(listener)),
                crate::resource::Endpoint::Inet(address),
                Some(owner),
                crate::resource::SoftOpts::default(),
                Arc::new(dreamvm_resources::io_accounting::IoAccounting::new()),
            )
            .with_classic_activity(source),
        );
        let canonical = ClassicPortResource::from_resource_ref(
            &resource.as_resource_ref(),
            crate::ClassicBirthRegistry::Tcp(Arc::clone(&route)),
            port,
            domain.clone(),
            Arc::new(LiveIndexInput),
            Arc::new(crate::InetMonitorRegistry::new_in_domain(domain.clone())),
            Arc::new(dreamvm_resources::socket_delivery::SocketDeliveryRegistry::new(domain)),
        )
        .unwrap();

        let reply = query(
            &canonical,
            0x03f1_a310,
            &[],
            dreamvm_resources::socket_delivery::ActiveMode::Passive,
        )
        .unwrap();
        assert_eq!(reply, Some(vec![1, 0, 0, 0, 9]));

        let prepared = canonical.prepare_control_query(0x03f1_a310, &[]).unwrap();
        assert_eq!(prepared.unwrap().into_parts().0, vec![1, 0, 0, 0, 9]);

        let normal = dreamvm_term::OwnedTerm::portable_atom(erly_symbols::Atom::known("normal"));
        canonical.close_with_reason(&normal, &normal).unwrap();
        let reply_closed = query(
            &canonical,
            0x03f1_a310,
            &[],
            dreamvm_resources::socket_delivery::ActiveMode::Passive,
        )
        .unwrap();
        assert_eq!(reply_closed, Some(b"\0einval".to_vec()));
        assert!(canonical.prepare_control_query(0x03f1_a310, &[]).is_err());
    }

    #[test]
    fn getstatus_connected_tcp() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_io()
            .build()
            .unwrap();
        let _entered = runtime.enter();
        let domain = dreamvm_term::VmIdentityDomain::new();
        let _identity = dreamvm_term::VmIdentityRuntimeOwner::new(domain.clone());
        let port = domain.mint_port(1).unwrap();
        let owner = domain.mint_pid(1, 0).unwrap();
        let route = Arc::new(crate::tcp::TcpRegistry::new());
        route
            .prepare_classic_locator(port.clone(), &domain)
            .unwrap();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let client = std::net::TcpStream::connect(address).unwrap();
        let (server, _) = listener.accept().unwrap();
        client.set_nonblocking(true).unwrap();
        server.set_nonblocking(true).unwrap();
        let client_tokio = tokio::net::TcpStream::from_std(client).unwrap();
        let source = dreamvm_resources::port_profile::PortActivitySource::new(
            port.clone(),
            dreamvm_resources::port_profile::PortProfileJournal::new(Arc::new(
                tokio::sync::Notify::new(),
            )),
        );
        let state = SocketState::new(
            AcceptedStream::Tcp(client_tokio),
            Some(owner),
            Arc::new(dreamvm_resources::io_accounting::IoAccounting::new()),
        )
        .unwrap()
        .with_classic_activity(source);
        let resource = Resource::new_unregistered(state);
        let canonical = ClassicPortResource::from_resource_ref(
            &resource.as_resource_ref(),
            crate::ClassicBirthRegistry::Tcp(Arc::clone(&route)),
            port,
            domain.clone(),
            Arc::new(LiveIndexInput),
            Arc::new(crate::InetMonitorRegistry::new_in_domain(domain.clone())),
            Arc::new(dreamvm_resources::socket_delivery::SocketDeliveryRegistry::new(domain)),
        )
        .unwrap();

        let reply = query(
            &canonical,
            0x03f1_a310,
            &[],
            dreamvm_resources::socket_delivery::ActiveMode::Passive,
        )
        .unwrap();
        assert_eq!(reply, Some(vec![1, 0, 0, 0, 5]));

        let prepared = canonical.prepare_control_query(0x03f1_a310, &[]).unwrap();
        assert_eq!(prepared.unwrap().into_parts().0, vec![1, 0, 0, 0, 5]);

        resource
            .with_value(|state| {
                state
                    .inner()
                    .closed
                    .store(true, std::sync::atomic::Ordering::SeqCst);
            })
            .unwrap();
        let reply_descriptor_closed = query(
            &canonical,
            0x03f1_a310,
            &[],
            dreamvm_resources::socket_delivery::ActiveMode::Passive,
        )
        .unwrap();
        assert_eq!(reply_descriptor_closed, Some(vec![1, 0, 0, 0, 0]));

        let normal = dreamvm_term::OwnedTerm::portable_atom(erly_symbols::Atom::known("normal"));
        canonical.close_with_reason(&normal, &normal).unwrap();
        let reply_closed = query(
            &canonical,
            0x03f1_a310,
            &[],
            dreamvm_resources::socket_delivery::ActiveMode::Passive,
        )
        .unwrap();
        assert_eq!(reply_closed, Some(b"\0einval".to_vec()));
        assert!(canonical.prepare_control_query(0x03f1_a310, &[]).is_err());
    }

    #[test]
    fn getstatus_open_and_connected_udp() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_io()
            .build()
            .unwrap();
        let _entered = runtime.enter();
        let domain = dreamvm_term::VmIdentityDomain::new();
        let _identity = dreamvm_term::VmIdentityRuntimeOwner::new(domain.clone());
        let port1 = domain.mint_port(1).unwrap();
        let port2 = domain.mint_port(2).unwrap();

        // 1. Open unconnected UDP
        let descriptor1 = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        descriptor1.set_nonblocking(true).unwrap();
        let peer_addr = descriptor1.local_addr().unwrap();
        let source1 = dreamvm_resources::port_profile::PortActivitySource::new(
            port1.clone(),
            dreamvm_resources::port_profile::PortProfileJournal::new(Arc::new(
                tokio::sync::Notify::new(),
            )),
        );
        let resource1 = Resource::new_unregistered(
            UdpSocketState::with_mode(
                crate::resource::DatagramSocket::Inet(
                    tokio::net::UdpSocket::from_std(descriptor1).unwrap(),
                ),
                None,
                true,
                Arc::new(dreamvm_resources::io_accounting::IoAccounting::new()),
            )
            .with_classic_activity(source1),
        );
        let canonical1 = ClassicPortResource::from_resource_ref(
            &resource1.as_resource_ref(),
            crate::ClassicBirthRegistry::Udp(Arc::new(crate::udp::UdpRegistry::new())),
            port1,
            domain.clone(),
            Arc::new(LiveIndexInput),
            Arc::new(crate::InetMonitorRegistry::new_in_domain(domain.clone())),
            Arc::new(
                dreamvm_resources::socket_delivery::SocketDeliveryRegistry::new(domain.clone()),
            ),
        )
        .unwrap();

        let reply1 = query(
            &canonical1,
            0x03f1_a310,
            &[],
            dreamvm_resources::socket_delivery::ActiveMode::Passive,
        )
        .unwrap();
        assert_eq!(reply1, Some(vec![1, 0, 0, 0, 1]));

        let prepared1 = canonical1.prepare_control_query(0x03f1_a310, &[]).unwrap();
        assert_eq!(prepared1.unwrap().into_parts().0, vec![1, 0, 0, 0, 1]);

        // 2. Connected UDP
        let descriptor2 = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        descriptor2.connect(peer_addr).unwrap();
        descriptor2.set_nonblocking(true).unwrap();
        let source2 = dreamvm_resources::port_profile::PortActivitySource::new(
            port2.clone(),
            dreamvm_resources::port_profile::PortProfileJournal::new(Arc::new(
                tokio::sync::Notify::new(),
            )),
        );
        let resource2 = Resource::new_unregistered(
            UdpSocketState::with_mode(
                crate::resource::DatagramSocket::Inet(
                    tokio::net::UdpSocket::from_std(descriptor2).unwrap(),
                ),
                None,
                true,
                Arc::new(dreamvm_resources::io_accounting::IoAccounting::new()),
            )
            .with_classic_activity(source2),
        );
        let canonical2 = ClassicPortResource::from_resource_ref(
            &resource2.as_resource_ref(),
            crate::ClassicBirthRegistry::Udp(Arc::new(crate::udp::UdpRegistry::new())),
            port2,
            domain.clone(),
            Arc::new(LiveIndexInput),
            Arc::new(crate::InetMonitorRegistry::new_in_domain(domain.clone())),
            Arc::new(dreamvm_resources::socket_delivery::SocketDeliveryRegistry::new(domain)),
        )
        .unwrap();

        let reply2 = query(
            &canonical2,
            0x03f1_a310,
            &[],
            dreamvm_resources::socket_delivery::ActiveMode::Passive,
        )
        .unwrap();
        assert_eq!(reply2, Some(vec![1, 0, 0, 0, 5]));

        let prepared2 = canonical2.prepare_control_query(0x03f1_a310, &[]).unwrap();
        assert_eq!(prepared2.unwrap().into_parts().0, vec![1, 0, 0, 0, 5]);

        let normal = dreamvm_term::OwnedTerm::portable_atom(erly_symbols::Atom::known("normal"));
        canonical2.close_with_reason(&normal, &normal).unwrap();
        let reply_closed = query(
            &canonical2,
            0x03f1_a310,
            &[],
            dreamvm_resources::socket_delivery::ActiveMode::Passive,
        )
        .unwrap();
        assert_eq!(reply_closed, Some(b"\0einval".to_vec()));
        assert!(canonical2.prepare_control_query(0x03f1_a310, &[]).is_err());
    }

    #[test]
    fn getstatus_connected_tcp_busy_status_bit() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_io()
            .build()
            .unwrap();
        let _entered = runtime.enter();
        let domain = dreamvm_term::VmIdentityDomain::new();
        let _identity = dreamvm_term::VmIdentityRuntimeOwner::new(domain.clone());
        let owner = domain.mint_pid(1, 0).unwrap();
        let port = domain.mint_port(1).unwrap();
        let route = Arc::new(crate::tcp::TcpRegistry::new());
        route
            .prepare_classic_locator(port.clone(), &domain)
            .unwrap();

        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let client = std::net::TcpStream::connect(address).unwrap();
        let (server, _) = listener.accept().unwrap();
        client.set_nonblocking(true).unwrap();
        server.set_nonblocking(true).unwrap();
        let client_tokio = tokio::net::TcpStream::from_std(client).unwrap();
        let source = dreamvm_resources::port_profile::PortActivitySource::new(
            port.clone(),
            dreamvm_resources::port_profile::PortProfileJournal::new(Arc::new(
                tokio::sync::Notify::new(),
            )),
        );
        let state = SocketState::new(
            AcceptedStream::Tcp(client_tokio),
            Some(owner),
            Arc::new(dreamvm_resources::io_accounting::IoAccounting::new()),
        )
        .unwrap()
        .with_classic_activity(source);
        let resource = Resource::new_unregistered(state);
        let canonical = ClassicPortResource::from_resource_ref(
            &resource.as_resource_ref(),
            crate::ClassicBirthRegistry::Tcp(Arc::clone(&route)),
            port,
            domain.clone(),
            Arc::new(LiveIndexInput),
            Arc::new(crate::InetMonitorRegistry::new_in_domain(domain.clone())),
            Arc::new(dreamvm_resources::socket_delivery::SocketDeliveryRegistry::new(domain)),
        )
        .unwrap();

        // 1. Initially not busy: Connected role gives status 1 | 4 = 5
        let reply = query(
            &canonical,
            0x03f1_a310,
            &[],
            dreamvm_resources::socket_delivery::ActiveMode::Passive,
        )
        .unwrap();
        assert_eq!(reply, Some(vec![1, 0, 0, 0, 5]));

        // 2. Set status_busy to true: status includes 0x0080 -> status 1 | 4 | 128 = 133
        resource
            .with_value(|state| {
                state.inner().stats.history.lock().unwrap().status_busy = true;
            })
            .unwrap();

        assert_eq!(canonical.control_descriptor_status(), Some(133));
        let reply_busy = query(
            &canonical,
            0x03f1_a310,
            &[],
            dreamvm_resources::socket_delivery::ActiveMode::Passive,
        )
        .unwrap();
        assert_eq!(reply_busy, Some(vec![1, 0, 0, 0, 133]));

        // 3. Clear status_busy back to false
        resource
            .with_value(|state| {
                state.inner().stats.history.lock().unwrap().status_busy = false;
            })
            .unwrap();

        assert_eq!(canonical.control_descriptor_status(), Some(5));
        let reply_unbusy = query(
            &canonical,
            0x03f1_a310,
            &[],
            dreamvm_resources::socket_delivery::ActiveMode::Passive,
        )
        .unwrap();
        assert_eq!(reply_unbusy, Some(vec![1, 0, 0, 0, 5]));
    }
}
