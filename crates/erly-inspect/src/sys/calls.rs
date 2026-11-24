//! Typed [`crate::rpc_call::RpcCall`] descriptors for OTP `sys` queries.

use erly_etf::Term;

use super::{
    SysError, SysStatus, encode_get_log_call, encode_get_state_call, encode_get_status_call,
    parse_get_log_reply, parse_get_state_reply, parse_get_status_reply,
};
use crate::rpc_call::{RpcCall, RpcEnvelope, from_wire_envelope};

/// Typed `sys:get_status(Name)` call.
#[derive(Debug, Clone, PartialEq)]
pub struct GetStatus {
    /// Target process name or pid term.
    pub target: Term,
}

impl RpcCall for GetStatus {
    type Output = SysStatus;
    type Error = SysError;

    fn encode(&self) -> RpcEnvelope {
        from_wire_envelope(encode_get_status_call(self.target.clone()))
    }

    fn decode(reply: Term) -> Result<Self::Output, Self::Error> {
        parse_get_status_reply(reply, "sys:get_status")
    }
}

/// Typed `sys:get_state(Name)` call.
#[derive(Debug, Clone, PartialEq)]
pub struct GetState {
    /// Target process name or pid term.
    pub target: Term,
}

impl RpcCall for GetState {
    type Output = Term;
    type Error = SysError;

    fn encode(&self) -> RpcEnvelope {
        from_wire_envelope(encode_get_state_call(self.target.clone()))
    }

    fn decode(reply: Term) -> Result<Self::Output, Self::Error> {
        parse_get_state_reply(reply, "sys:get_state")
    }
}

/// Typed `sys:get_log(Debug)` call.
#[derive(Debug, Clone, PartialEq)]
pub struct GetLog {
    /// Debug structure term.
    pub debug: Term,
}

impl RpcCall for GetLog {
    type Output = Vec<Term>;
    type Error = SysError;

    fn encode(&self) -> RpcEnvelope {
        from_wire_envelope(encode_get_log_call(self.debug.clone()))
    }

    fn decode(reply: Term) -> Result<Self::Output, Self::Error> {
        parse_get_log_reply(reply, "sys:get_log")
    }
}
