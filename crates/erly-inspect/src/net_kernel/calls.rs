//! Typed [`crate::rpc_call::RpcCall`] descriptors for OTP `net_kernel` queries.

use erly_etf::Term;
use erly_symbols::Pid;

use super::{
    AllowedNodes, DistState, NetKernelError, NetTicktime, NodenameOutcome, encode_allowed_call,
    encode_dflag_unicode_io_call, encode_get_net_ticktime_call, encode_get_state_call,
    encode_nodename_call, parse_allowed_reply, parse_dflag_unicode_io_reply,
    parse_get_net_ticktime_reply, parse_get_state_reply, parse_nodename_reply,
};
use crate::rpc_call::{RpcCall, RpcEnvelope, from_wire_envelope};

/// Typed `net_kernel:nodename()` call.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Nodename;

impl RpcCall for Nodename {
    type Output = NodenameOutcome;
    type Error = NetKernelError;

    fn encode(&self) -> RpcEnvelope {
        from_wire_envelope(encode_nodename_call())
    }

    fn decode(reply: Term) -> Result<Self::Output, Self::Error> {
        parse_nodename_reply(reply, "net_kernel:nodename")
    }
}

/// Typed `net_kernel:get_state()` call.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct GetState;

impl RpcCall for GetState {
    type Output = DistState;
    type Error = NetKernelError;

    fn encode(&self) -> RpcEnvelope {
        from_wire_envelope(encode_get_state_call())
    }

    fn decode(reply: Term) -> Result<Self::Output, Self::Error> {
        parse_get_state_reply(reply, "net_kernel:get_state")
    }
}

/// Typed `net_kernel:get_net_ticktime()` call.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct GetNetTicktime;

impl RpcCall for GetNetTicktime {
    type Output = NetTicktime;
    type Error = NetKernelError;

    fn encode(&self) -> RpcEnvelope {
        from_wire_envelope(encode_get_net_ticktime_call())
    }

    fn decode(reply: Term) -> Result<Self::Output, Self::Error> {
        parse_get_net_ticktime_reply(reply, "net_kernel:get_net_ticktime")
    }
}

/// Typed `net_kernel:allowed()` call.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Allowed;

impl RpcCall for Allowed {
    type Output = AllowedNodes;
    type Error = NetKernelError;

    fn encode(&self) -> RpcEnvelope {
        from_wire_envelope(encode_allowed_call())
    }

    fn decode(reply: Term) -> Result<Self::Output, Self::Error> {
        parse_allowed_reply(reply, "net_kernel:allowed")
    }
}

/// Typed `net_kernel:dflag_unicode_io(Pid)` call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DflagUnicodeIo {
    /// Target pid.
    pub pid: Pid,
}

impl RpcCall for DflagUnicodeIo {
    type Output = bool;
    type Error = NetKernelError;

    fn encode(&self) -> RpcEnvelope {
        from_wire_envelope(encode_dflag_unicode_io_call(self.pid.clone()))
    }

    fn decode(reply: Term) -> Result<Self::Output, Self::Error> {
        parse_dflag_unicode_io_reply(reply, "net_kernel:dflag_unicode_io")
    }
}
