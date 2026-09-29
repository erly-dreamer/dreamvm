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
    protocol: InetDriverProtocol,
    name: String,
    binary_mode: bool,
    socket: Option<socket2::Socket>,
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
}

impl PreparedInetDriverOpen<'_> {
    /// Publish the exact prepared socket under its sole PortTable owner.
    pub fn commit(self) {
        debug_assert!(self.driver.socket.is_none());
        self.driver.socket = Some(self.socket);
    }
}

impl InetDriverPort {
    /// Build the source-free descriptor before publication in the port table.
    #[must_use]
    pub fn new(protocol: InetDriverProtocol, name: String, binary_mode: bool) -> Self {
        Self {
            protocol,
            name,
            binary_mode,
            socket: None,
        }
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

    /// Prepare OTP's `INET_REQ_OPEN` without changing the live driver.
    ///
    /// `data` is the three-byte `[Family, Type, Protocol]` request from
    /// `prim_inet:open/6`. Pinned `inet_drv.c` checks that shape before
    /// opening a nonblocking socket. An allocation or host failure leaves
    /// this driver unopened and returns the exact error class to the port
    /// layer for reply-byte construction.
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
        #[cfg(unix)]
        let protocol = if data[0] == 5 { None } else { protocol };
        let socket = socket2::Socket::new(family, socket_type, protocol).map_err(Error::Host)?;
        socket.set_nonblocking(true).map_err(Error::Host)?;
        Ok(PreparedInetDriverOpen {
            driver: self,
            socket,
        })
    }
}
