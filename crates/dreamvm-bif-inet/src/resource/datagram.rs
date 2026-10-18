//! Datagram sockets and ordinal datagram receive.

use super::*;

/// A live datagram socket, keyed by address family.
///
/// The datagram sibling of [`ListenerKind`] / [`AcceptedStream`]: `gen_udp`
/// addresses either an IP peer (`AF_INET`/`AF_INET6`) or a Unix-domain peer
/// (`AF_UNIX` `SOCK_DGRAM`, addressed with `{local, Path}`). The whole
/// `gen_udp` machinery -- passive `recv`, the active-mode reader task, the
/// soft-option store, the wire counters -- is written against this enum and the
/// [`Endpoint`] it reports, so only socket construction, the peer-address
/// rendering, and the inet-only kernel options differ per domain.
///
/// OTP routes the two families through separate backend modules
/// (`inet_udp` vs `local_udp`, selected by `inet:udp_module/1`) onto the *same*
/// `inet_drv` descriptor; DREAM keeps the same single-registry shape.
pub(crate) enum DatagramSocket {
    External(Arc<crate::socket_descriptor::ClassicExternalSocket>),
    Inet(UdpSocket),
    Registered(Arc<tokio::io::unix::AsyncFd<socket2::Socket>>),
    Unix(UnixDatagram),
    /// A classic `gen_sctp` descriptor.
    ///
    /// SCTP is message-oriented like UDP, so it shares the datagram registry,
    /// the soft-option store, the wire counters, and the owner-exit sweep. It
    /// does not share the *wire* path: an SCTP message carries per-association
    /// control data and may be a notification rather than data, which needs
    /// `sendmsg(2)` / `recvmsg(2)` directly (see `crate::sctp_sys`). Tokio has
    /// no type for a `SOCK_SEQPACKET` SCTP socket, so readiness comes from an
    /// `AsyncFd` over the `socket2` descriptor, as the modern `socket` host
    /// does for its non-stream descriptors.
    Sctp(SctpDescriptor),
}

impl std::os::fd::AsRawFd for DatagramSocket {
    fn as_raw_fd(&self) -> std::os::fd::RawFd {
        match self {
            Self::External(io) => io.as_raw_fd(),
            _ => self.owned_fd().expect("owned datagram variant").as_raw_fd(),
        }
    }
}

impl DatagramSocket {
    pub(crate) fn owned_fd(&self) -> Option<BorrowedFd<'_>> {
        match self {
            Self::External(_) => None,
            Self::Inet(s) => Some(s.as_fd()),
            Self::Registered(s) => Some(s.get_ref().as_fd()),
            Self::Unix(s) => Some(s.as_fd()),
            Self::Sctp(s) => Some(s.socket().as_fd()),
        }
    }

    pub(crate) fn apply_option(
        &self,
        option: &crate::tcp::ConnectKernelOpt,
    ) -> std::io::Result<()> {
        match self {
            Self::External(io) => option.apply_external(io.descriptor()),
            _ => option.apply(self.owned_fd().expect("owned datagram variant")),
        }
    }

    pub(crate) fn raw_getopt_buffer(
        &self,
        level: i32,
        name: i32,
        bytes: Vec<u8>,
    ) -> std::io::Result<Vec<u8>> {
        crate::raw_sockopt::raw_getsockopt_buffer_ordinal(self.as_raw_fd(), level, name, bytes)
    }

    #[cfg(any(test, not(feature = "getopts-requested-kernel")))]
    pub(crate) fn kernel_opts(&self) -> KernelOptSnapshot {
        match self {
            Self::External(io) => read_external_kernel_opts(
                io.descriptor(),
                #[cfg(feature = "getopts-requested-kernel")]
                KernelOptMask(u32::MAX),
            ),
            _ => read_kernel_opts(self.owned_fd().expect("owned datagram variant")),
        }
    }

    #[cfg(feature = "getopts-requested-kernel")]
    pub(crate) fn requested_kernel_opts(&self, mask: KernelOptMask) -> KernelOptSnapshot {
        match self {
            Self::External(io) => read_external_kernel_opts(io.descriptor(), mask),
            _ => read_requested_kernel_opts(self.owned_fd().expect("owned datagram variant"), mask),
        }
    }

    pub(crate) fn is_inet(&self) -> bool {
        match self {
            Self::External(io) => io
                .descriptor()
                .address(false)
                .is_ok_and(|address| address.as_socket().is_some()),
            Self::Inet(_) => true,
            Self::Registered(io) => io
                .get_ref()
                .local_addr()
                .is_ok_and(|address| address.as_socket().is_some()),
            Self::Unix(_) | Self::Sctp(_) => false,
        }
    }

    pub(crate) async fn async_io<T>(
        &self,
        interest: tokio::io::Interest,
        mut operation: impl FnMut() -> std::io::Result<T>,
    ) -> std::io::Result<T> {
        match self {
            Self::External(io) => io.async_io(interest, operation).await,
            Self::Inet(io) => io.async_io(interest, operation).await,
            Self::Unix(io) => io.async_io(interest, operation).await,
            Self::Registered(io) => io.async_io(interest, |_| operation()).await,
            Self::Sctp(_) => Err(unsupported_for_sctp()),
        }
    }

    /// One non-blocking send on the connected peer. OTP's inet driver never
    /// parks a datagram send: a full send buffer answers `{error, eagain}`
    /// (`packet_inet_command`), so there is no writability wait to outlive a
    /// close or a killed caller. `EINTR` is reported too, as OTP's UDP branch
    /// replies with the errno unretried.
    pub(crate) fn send(&self, bytes: &[u8]) -> std::io::Result<usize> {
        if matches!(self, Self::Sctp(_)) {
            return Err(unsupported_for_sctp());
        }
        nix::sys::socket::send(self.as_raw_fd(), bytes, nix::sys::socket::MsgFlags::empty())
            .map_err(std::io::Error::from)
    }

    /// The bound local address, in `inet:sockname` shape. `None` when the
    /// kernel read fails.
    pub(crate) fn local_endpoint(&self) -> Option<Endpoint> {
        match self {
            DatagramSocket::External(s) => s
                .descriptor()
                .address(false)
                .ok()
                .and_then(socket2_endpoint),
            DatagramSocket::Inet(s) => s.local_addr().ok().map(Endpoint::Inet),
            DatagramSocket::Registered(s) => {
                s.get_ref().local_addr().ok().and_then(socket2_endpoint)
            }
            DatagramSocket::Unix(s) => s
                .local_addr()
                .ok()
                .map(|a| Endpoint::Unix(unix_addr_path(&a))),
            DatagramSocket::Sctp(s) => s
                .socket()
                .local_addr()
                .ok()
                .and_then(|a| a.as_socket())
                .map(Endpoint::Inet),
        }
    }

    /// The connected peer address, or `None` when the socket has no peer
    /// (`getpeername` -> `ENOTCONN`).
    pub(crate) fn peer_endpoint(&self) -> Option<Endpoint> {
        match self {
            DatagramSocket::External(s) => {
                s.descriptor().address(true).ok().and_then(socket2_endpoint)
            }
            DatagramSocket::Inet(s) => s.peer_addr().ok().map(Endpoint::Inet),
            DatagramSocket::Registered(s) => {
                s.get_ref().peer_addr().ok().and_then(socket2_endpoint)
            }
            DatagramSocket::Unix(s) => s
                .peer_addr()
                .ok()
                .map(|a| Endpoint::Unix(unix_addr_path(&a))),
            DatagramSocket::Sctp(s) => s
                .socket()
                .peer_addr()
                .ok()
                .and_then(|a| a.as_socket())
                .map(Endpoint::Inet),
        }
    }

    /// Receive one datagram on a *connected* socket, discarding the (fixed)
    /// source address.
    pub(crate) async fn recv(&self, buf: &mut [u8]) -> std::io::Result<usize> {
        match self {
            DatagramSocket::External(s) => {
                s.async_io(tokio::io::Interest::READABLE, || {
                    nix::sys::socket::recv(s.as_raw_fd(), buf, nix::sys::socket::MsgFlags::empty())
                        .map_err(std::io::Error::from)
                })
                .await
            }
            DatagramSocket::Inet(s) => s.recv(buf).await,
            DatagramSocket::Registered(s) => {
                s.async_io(tokio::io::Interest::READABLE, |socket| {
                    nix::sys::socket::recv(
                        socket.as_raw_fd(),
                        buf,
                        nix::sys::socket::MsgFlags::empty(),
                    )
                    .map_err(std::io::Error::from)
                })
                .await
            }
            DatagramSocket::Unix(s) => s.recv(buf).await,
            // `gen_sctp` never takes the shared datagram receive path: an SCTP
            // message needs `recvmsg(2)` for its control data and notification
            // flag. Reaching here means a `gen_udp` entry point was handed an
            // SCTP socket, which the kernel would refuse just as loudly.
            DatagramSocket::Sctp(_) => Err(unsupported_for_sctp()),
        }
    }

    /// Receive one datagram and report its sender as an [`Endpoint`].
    pub(crate) async fn recv_from(&self, buf: &mut [u8]) -> std::io::Result<(usize, Endpoint)> {
        match self {
            DatagramSocket::External(s) => {
                s.async_io(tokio::io::Interest::READABLE, || {
                    recv_datagram_ordinal(s.as_raw_fd(), buf)
                })
                .await
            }
            DatagramSocket::Registered(s) => {
                s.async_io(tokio::io::Interest::READABLE, |socket| {
                    recv_datagram_ordinal(socket.as_raw_fd(), buf)
                })
                .await
            }
            DatagramSocket::Inet(s) => {
                let (n, peer) = s.recv_from(buf).await?;
                Ok((n, Endpoint::Inet(peer)))
            }
            DatagramSocket::Unix(s) => {
                let (n, peer) = s.recv_from(buf).await?;
                Ok((n, Endpoint::Unix(unix_addr_path(&peer))))
            }
            DatagramSocket::Sctp(_) => Err(unsupported_for_sctp()),
        }
    }

    /// Send one datagram to `dest` with a single non-blocking attempt (see
    /// [`DatagramSocket::send`]; `EINTR` is reported, as OTP does for UDP). A family mismatch between the socket and
    /// the destination is `EAFNOSUPPORT`, exactly as the kernel reports for a
    /// `sendto(2)` with the wrong `sockaddr` family.
    pub(crate) fn send_to(&self, data: &[u8], dest: &Endpoint) -> std::io::Result<usize> {
        match (self, dest) {
            (DatagramSocket::External(s), endpoint) => {
                let address = match endpoint {
                    Endpoint::Inet(address) => socket2::SockAddr::from(*address),
                    Endpoint::Unix(path) => crate::raw_sockopt::sendto_local_address(path)
                        .ok_or_else(|| std::io::Error::from_raw_os_error(libc::EINVAL))?,
                };
                crate::raw_sockopt::sendto_ordinal(s.as_raw_fd(), data, 0, &address)
            }
            // The syscalls bypass Tokio's readiness cache on purpose: a
            // cleared writable edge would otherwise answer `eagain` for a
            // socket the kernel would accept.
            (DatagramSocket::Inet(s), Endpoint::Inet(addr)) => {
                rustix::net::sendto(s, data, rustix::net::SendFlags::empty(), addr)
                    .map_err(std::io::Error::from)
            }
            (DatagramSocket::Registered(s), Endpoint::Inet(addr)) => {
                let address = socket2::SockAddr::from(*addr);
                s.get_ref().send_to(data, &address)
            }
            (DatagramSocket::Registered(s), Endpoint::Unix(path)) => {
                let address = classic_unix_sockaddr(path)?;
                rustix::net::sendto(s.get_ref(), data, rustix::net::SendFlags::empty(), &address)
                    .map_err(std::io::Error::from)
            }
            // Not `UnixDatagram::send_to`: its destination goes through `Path`,
            // which cannot express a Linux abstract address.
            (DatagramSocket::Unix(s), Endpoint::Unix(path)) => {
                let address = classic_unix_sockaddr(path)?;
                rustix::net::sendto(s, data, rustix::net::SendFlags::empty(), &address)
                    .map_err(std::io::Error::from)
            }
            (DatagramSocket::Sctp(_), _) => Err(unsupported_for_sctp()),
            _ => Err(std::io::Error::from_raw_os_error(libc::EAFNOSUPPORT)),
        }
    }

    /// Fix the socket's default peer (`connect(2)` on a datagram socket sets an
    /// address filter; there is no handshake).
    pub(crate) async fn connect(&self, dest: &Endpoint) -> std::io::Result<()> {
        match (self, dest) {
            (DatagramSocket::External(s), endpoint) => {
                let address = match endpoint {
                    Endpoint::Inet(address) => socket2::SockAddr::from(*address),
                    Endpoint::Unix(path) => crate::raw_sockopt::sendto_local_address(path)
                        .ok_or_else(|| std::io::Error::from_raw_os_error(libc::EINVAL))?,
                };
                s.descriptor().connect(&address)
            }

            (DatagramSocket::Inet(s), Endpoint::Inet(addr)) => s.connect(*addr).await,
            (DatagramSocket::Registered(s), Endpoint::Inet(addr)) => {
                s.get_ref().connect(&(*addr).into())
            }
            (DatagramSocket::Registered(s), Endpoint::Unix(path)) => {
                rustix::net::connect(s.get_ref(), &classic_unix_sockaddr(path)?).map_err(Into::into)
            }
            // `connect(2)` on a datagram socket only records the default peer,
            // so this stays synchronous; it goes through the shared address
            // builder so an abstract peer is expressible.
            (DatagramSocket::Unix(s), Endpoint::Unix(path)) => {
                let address = classic_unix_sockaddr(path)?;
                rustix::net::connect(s, &address).map_err(Into::into)
            }
            (DatagramSocket::Sctp(_), _) => Err(unsupported_for_sctp()),
            _ => Err(std::io::Error::from_raw_os_error(libc::EAFNOSUPPORT)),
        }
    }
}

/// The error a `gen_udp` data-path call gets when handed an SCTP descriptor.
pub(super) fn recv_datagram_ordinal(fd: i32, buf: &mut [u8]) -> std::io::Result<(usize, Endpoint)> {
    use nix::sys::socket::{SockaddrStorage, recvfrom};
    let (length, address) = recvfrom::<SockaddrStorage>(fd, buf).map_err(std::io::Error::from)?;
    let address = match address {
        Some(address) => address,
        None if crate::socket_descriptor::Nonowning(fd)
            .address(false)
            .is_ok_and(|address| address.is_unix()) =>
        {
            return Ok((length, Endpoint::Unix(Vec::new())));
        }
        None => {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "datagram omitted sender",
            ));
        }
    };
    let endpoint = if let Some(address) = address.as_sockaddr_in() {
        Endpoint::Inet(std::net::SocketAddr::from(*address))
    } else if let Some(address) = address.as_sockaddr_in6() {
        Endpoint::Inet(std::net::SocketAddr::from(*address))
    } else if let Some(address) = address.as_unix_addr() {
        use std::os::unix::ffi::OsStrExt;
        #[cfg(any(target_os = "linux", target_os = "android"))]
        if let Some(name) = address.as_abstract() {
            let mut bytes = Vec::with_capacity(name.len() + 1);
            bytes.push(0);
            bytes.extend_from_slice(name);
            return Ok((length, Endpoint::Unix(bytes)));
        }
        Endpoint::Unix(
            address
                .path()
                .map(|path| path.as_os_str().as_bytes().to_vec())
                .unwrap_or_default(),
        )
    } else {
        return Err(std::io::Error::from_raw_os_error(libc::EAFNOSUPPORT));
    };
    Ok((length, endpoint))
}
