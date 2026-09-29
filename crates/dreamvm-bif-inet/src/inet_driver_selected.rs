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
    local_options: InetDriverLocalOptions,
}

/// Descriptor-local fields initialized by OTP's `inet_start`.
///
/// These fields retain the exact signed or wrapping C assignment made by
/// `inet_set_opts`. Later GETOPTS, framing, and delivery consumers must read
/// this single descriptor state rather than a second option registry.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct InetDriverLocalOptions {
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

/// Borrowing transaction for descriptor-local SETOPTS fields.
///
/// Parsing changes only this copied snapshot. `commit` publishes every field
/// together after the caller's `[INET_REP_OK]` result has been installed.
#[must_use = "commit options only after the control reply is installed"]
pub struct PreparedInetDriverSetopts<'driver> {
    driver: &'driver mut InetDriverPort,
    options: InetDriverLocalOptions,
    accepted: bool,
}

impl PreparedInetDriverSetopts<'_> {
    /// Whether OTP returns `[INET_REP_OK]` for the parsed option sequence.
    #[must_use]
    pub fn accepted(&self) -> bool {
        self.accepted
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
            local_options: InetDriverLocalOptions::default(),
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
    pub fn local_getopts(&self, ids: &[u8]) -> Result<Vec<u8>, InetDriverGetoptsError> {
        let reply_len = ids
            .len()
            .checked_mul(5)
            .and_then(|bytes| bytes.checked_add(1))
            .ok_or(InetDriverGetoptsError::Invalid)?;
        if reply_len > 64 * 1024 {
            return Err(InetDriverGetoptsError::Invalid);
        }
        let mut reply = Vec::new();
        reply
            .try_reserve_exact(reply_len)
            .map_err(|_| InetDriverGetoptsError::Storage)?;
        reply.push(1);
        for &id in ids {
            let value = match id {
                20 => self.local_options.buffer as u32,
                21 => self.local_options.header,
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
        }
        Ok(reply)
    }

    /// Prepare the fixed-width descriptor-local subset of `INET_REQ_SETOPTS`.
    ///
    /// `inet_set_opts` consumes whole five-byte records and ignores 1-4
    /// trailing bytes. Each record is an option byte followed by a big-endian
    /// signed 32-bit value. Options with socket, event, or message effects
    /// require separate complete transactions and are rejected here.
    pub fn prepare_local_setopts(
        &mut self,
        data: &[u8],
    ) -> Result<PreparedInetDriverSetopts<'_>, UnsupportedInetDriverOption> {
        let mut options = self.local_options;
        let mut accepted = true;
        for record in data.chunks_exact(5) {
            let value = i32::from_be_bytes([record[1], record[2], record[3], record[4]]);
            match record[0] {
                20 => options.buffer = value.max(1),
                21 => options.header = value as u32,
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
        Ok(PreparedInetDriverSetopts {
            driver: self,
            options,
            accepted,
        })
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
