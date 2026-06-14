//! Wire-typed values for EPMD request and response messages.

use crate::error::EpmdError;

/// Node type discriminator carried in `ALIVE2_REQ` and echoed in
/// `PORT2_RESP`.
///
/// Wire values from `dist.hrl`: `Normal` is `'M'` (77), `Hidden` is
/// `'H'` (72). Reference: `erl_dist_protocol.md` EPMD section and
/// `erl_epmd.erl:435-447`.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum NodeType {
    /// A normal (visible) Erlang node. Wire value: 77 (`'M'`).
    #[default]
    Normal = 77,
    /// A hidden node (does not proactively initiate connections; visibility
    /// in `NAMES_RESP` and to global is unaffected). Wire value: 72 (`'H'`).
    Hidden = 72,
}

impl TryFrom<u8> for NodeType {
    type Error = EpmdError;

    fn try_from(value: u8) -> Result<Self, Self::Error> {
        match value {
            77 => Ok(NodeType::Normal),
            72 => Ok(NodeType::Hidden),
            _ => Err(EpmdError::UnknownNodeType { value }),
        }
    }
}

/// Distribution protocol carried in `ALIVE2_REQ` and echoed in
/// `PORT2_RESP`.
///
/// Only `TcpIpv4` (0) is used. IPv6 is not a separate protocol value
/// at this layer -- it is an address-family concern for the adapter.
/// Reference: `erl_dist_protocol.md` EPMD section.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum Protocol {
    /// TCP/IPv4. Wire value: 0. IPv6 is carried by the socket address
    /// family at the adapter layer, not by this field.
    #[default]
    TcpIpv4 = 0,
}

impl TryFrom<u8> for Protocol {
    type Error = EpmdError;

    fn try_from(value: u8) -> Result<Self, Self::Error> {
        match value {
            0 => Ok(Protocol::TcpIpv4),
            _ => Err(EpmdError::UnknownProtocol { value }),
        }
    }
}

/// Request payload for an `ALIVE2_REQ` registration.
///
/// Build with [`RegisterRequest::new`] for default version fields, or
/// construct via struct literal to set `node_type`, `protocol`,
/// `highest_version`, `lowest_version`, or `extra`.
///
/// Reference: `erl_epmd.erl:438-447` for the OTP client encoder;
/// `epmd_srv.c:807-830` for the daemon-side decoder and validation.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct RegisterRequest {
    /// Short node name (the `name` part of `name@host`), UTF-8,
    /// 1..=1020 bytes (MAXSYMLEN) and 1..=255 characters (verify_utf8),
    /// no NUL characters.
    pub name: String,
    /// Distribution-protocol listen port for this node.
    pub port: u16,
    /// Node type: `Normal` or `Hidden`. Default: `Normal`.
    pub node_type: NodeType,
    /// Distribution protocol. Default: `TcpIpv4`.
    pub protocol: Protocol,
    /// Highest supported distribution protocol version. Default: 6
    /// (per `dist.hrl`'s `ERL_DIST_VER_HIGH` in OTP 25+).
    pub highest_version: u16,
    /// Lowest supported distribution protocol version. Default: 6
    /// (per `dist.hrl`'s `ERL_DIST_VER_LOW` in OTP 25+).
    pub lowest_version: u16,
    /// Free-form extra bytes. OTP's client always sends empty
    /// (`erl_epmd.erl:435`); exposed for completeness.
    pub extra: Vec<u8>,
}

impl RegisterRequest {
    /// Construct a `RegisterRequest` with all defaults:
    /// `node_type = Normal`, `protocol = TcpIpv4`,
    /// `highest_version = 6`, `lowest_version = 6`, `extra = []`.
    ///
    /// Consumers that need hidden-node registration or non-default
    /// version fields go through the struct-literal path.
    pub fn new(name: impl Into<String>, port: u16) -> Self {
        Self {
            name: name.into(),
            port,
            node_type: NodeType::default(),
            protocol: Protocol::default(),
            highest_version: 6,
            lowest_version: 6,
            extra: Vec::new(),
        }
    }
}

/// Parsed reply to an `ALIVE2_REQ` registration.
///
/// Accepts both `ALIVE2_X_RESP` (tag 118, 32-bit creation, OTP 23+)
/// and the legacy `ALIVE2_RESP` (tag 121, 16-bit creation); the 16-bit
/// creation is widened to `u32` so consumers do not branch on tag age.
///
/// A successful decode is **not** a successful registration -- check
/// [`accepted`](RegisterResponse::accepted). Reference:
/// `epmd_srv.c:817-830` (daemon-side selection) and
/// `erl_epmd.erl:489-510` (client-side parser).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct RegisterResponse {
    /// The raw `Result` byte from the wire. `0` means accepted;
    /// any other value means rejected. The daemon emits `1` for
    /// every rejection path (`epmd_srv.c:820`).
    pub raw_result: u8,
    /// The `Creation` value assigned by the daemon, widened from
    /// either 16 bits (legacy tag 121) or 32 bits (tag 118) to a
    /// uniform `u32`.
    pub creation: u32,
}

impl RegisterResponse {
    /// Returns `true` when the daemon accepted the registration
    /// (`raw_result == 0`).
    pub fn accepted(&self) -> bool {
        self.raw_result == 0
    }
}

/// Full registration record echoed by the daemon in a `PORT2_RESP`
/// when the queried node is present.
///
/// Field order mirrors `epmd_srv.c:875-891`'s emission order.
/// Consumers typically only need `port` and the version range;
/// remaining fields are exposed for parity with the wire.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct NodeRegistration {
    /// Distribution-protocol listen port.
    pub port: u16,
    /// Node type as registered.
    pub node_type: NodeType,
    /// Distribution protocol as registered.
    pub protocol: Protocol,
    /// Highest distribution protocol version as registered.
    pub highest_version: u16,
    /// Lowest distribution protocol version as registered.
    pub lowest_version: u16,
    /// Short node name, validated UTF-8.
    pub name: String,
    /// Extra bytes as registered.
    pub extra: Vec<u8>,
}

/// Parsed reply to a `PORT_PLEASE2_REQ` lookup.
///
/// Reference: `epmd_srv.c:875-907`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum PortResponse {
    /// The queried node is registered; carries the full registration
    /// record.
    Found(NodeRegistration),
    /// The queried node is not registered. `result` is the non-zero
    /// byte from the wire.
    NotFound {
        /// The raw non-zero `Result` byte from the wire.
        result: u8,
    },
}

/// One entry from a `NAMES_RESP` reply.
///
/// Parsed from a single `name <Name> at port <Port>\n` line.
/// Reference: `erl_epmd.erl:691-721`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct NamesEntry {
    /// Short node name as UTF-8 text.
    pub name: String,
    /// Registered port for this node.
    pub port: u16,
}

/// Parsed reply to a `NAMES_REQ`.
///
/// The leading 32-bit big-endian field is the EPMD daemon's own port
/// number (real EPMD always emits a value that fits `u16`, but
/// narrowing here would invent a typed error for an unrealistic input).
/// Reference: `erl_epmd.erl:691-721`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct NamesResponse {
    /// The EPMD daemon's own port number as a `u32` (wire width).
    pub epmd_port: u32,
    /// Registered node entries, in the order emitted by the daemon.
    pub entries: Vec<NamesEntry>,
}

/// Parsed reply to a `KILL_REQ`.
///
/// Reference: `epmd_srv.c:1018-1037`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum KillResponse {
    /// The daemon accepted the kill request (`b"OK"`). Only possible
    /// when no nodes are registered (daemon source:
    /// `epmd_srv.c:1025-1029`).
    Ok,
    /// The daemon refused the kill request (`b"NO"`). Emitted when
    /// registered nodes are present and `brutal_kill` is off.
    Refused,
}
