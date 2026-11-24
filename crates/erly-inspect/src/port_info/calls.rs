//! Typed [`crate::rpc_call::RpcCall`] descriptors for OTP port queries.

use erly_etf::Term;
use erly_symbols::Port;

use super::{
    PortInfo, PortInfoError, encode_port_info_call_all, encode_ports_call, parse_port_info_reply,
    parse_ports_reply,
};
use crate::rpc_call::{RpcCall, RpcEnvelope, from_wire_envelope};

/// Typed `erlang:ports()` call.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Ports;

impl RpcCall for Ports {
    type Output = Vec<Port>;
    type Error = PortInfoError;

    fn encode(&self) -> RpcEnvelope {
        from_wire_envelope(encode_ports_call())
    }

    fn decode(reply: Term) -> Result<Self::Output, Self::Error> {
        parse_ports_reply(reply, "erlang:ports")
    }
}

/// Typed `erlang:port_info(Port)` call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PortInfoQuery {
    /// Target port.
    pub port: Port,
}

impl RpcCall for PortInfoQuery {
    type Output = Option<PortInfo>;
    type Error = PortInfoError;

    fn encode(&self) -> RpcEnvelope {
        from_wire_envelope(encode_port_info_call_all(&self.port))
    }

    fn decode(reply: Term) -> Result<Self::Output, Self::Error> {
        parse_port_info_reply(reply, "erlang:port_info")
    }
}
