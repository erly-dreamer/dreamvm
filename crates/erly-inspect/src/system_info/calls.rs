//! Typed [`crate::rpc_call::RpcCall`] descriptors for OTP system-info queries.

use erly_etf::Term;
use erly_symbols::NodeName;

use super::{
    MemorySnapshot, SystemInfoError, encode_memory_call, encode_nodes_call, parse_memory_reply,
    parse_nodes_reply,
};
use crate::rpc_call::{RpcCall, RpcEnvelope, from_wire_envelope};

/// Typed `erlang:memory()` call.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Memory;

impl RpcCall for Memory {
    type Output = MemorySnapshot;
    type Error = SystemInfoError;

    fn encode(&self) -> RpcEnvelope {
        from_wire_envelope(encode_memory_call())
    }

    fn decode(reply: Term) -> Result<Self::Output, Self::Error> {
        parse_memory_reply(reply, "erlang:memory")
    }
}

/// Typed `erlang:nodes()` call.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Nodes;

impl RpcCall for Nodes {
    type Output = Vec<NodeName>;
    type Error = SystemInfoError;

    fn encode(&self) -> RpcEnvelope {
        from_wire_envelope(encode_nodes_call())
    }

    fn decode(reply: Term) -> Result<Self::Output, Self::Error> {
        parse_nodes_reply(reply, "erlang:nodes")
    }
}
