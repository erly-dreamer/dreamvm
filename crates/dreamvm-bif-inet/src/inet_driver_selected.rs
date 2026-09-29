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
}

impl InetDriverPort {
    /// Build the source-free descriptor before publication in the port table.
    #[must_use]
    pub fn new(protocol: InetDriverProtocol, name: String, binary_mode: bool) -> Self {
        Self {
            protocol,
            name,
            binary_mode,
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
}
