//! Typed [`crate::rpc_call::RpcCall`] descriptors for OTP `supervisor` queries.

use erly_etf::Term;
use erly_symbols::Atom;

use super::{
    ChildCounts, ChildInfo, SupervisorError, encode_count_children_call,
    encode_get_callback_module_call, encode_get_childspec_call, encode_which_child_call,
    encode_which_children_call, parse_count_children_reply, parse_get_callback_module_reply,
    parse_get_childspec_reply, parse_which_child_reply, parse_which_children_reply,
};
use crate::rpc_call::{RpcCall, RpcEnvelope, from_wire_envelope};
use erly_symbols::Pid;

/// Typed `supervisor:which_children(SupRef)` call.
#[derive(Debug, Clone, PartialEq)]
pub struct WhichChildren {
    /// Supervisor reference term (`Name`, `{Name, Node}`, `{global, Name}`, etc.).
    pub supervisor: Term,
}

impl RpcCall for WhichChildren {
    type Output = Vec<ChildInfo>;
    type Error = SupervisorError;

    fn encode(&self) -> RpcEnvelope {
        from_wire_envelope(encode_which_children_call(self.supervisor.clone()))
    }

    fn decode(reply: Term) -> Result<Self::Output, Self::Error> {
        parse_which_children_reply(reply, "supervisor:which_children")
    }
}

/// Typed `supervisor:which_child(SupRef, Id)` call.
#[derive(Debug, Clone, PartialEq)]
pub struct WhichChild {
    /// Supervisor reference term.
    pub supervisor: Term,
    /// Child id term.
    pub id: Term,
}

impl RpcCall for WhichChild {
    type Output = Option<ChildInfo>;
    type Error = SupervisorError;

    fn encode(&self) -> RpcEnvelope {
        from_wire_envelope(encode_which_child_call(
            self.supervisor.clone(),
            self.id.clone(),
        ))
    }

    fn decode(reply: Term) -> Result<Self::Output, Self::Error> {
        parse_which_child_reply(reply, "supervisor:which_child")
    }
}

/// Typed `supervisor:count_children(SupRef)` call.
#[derive(Debug, Clone, PartialEq)]
pub struct CountChildren {
    /// Supervisor reference term.
    pub supervisor: Term,
}

impl RpcCall for CountChildren {
    type Output = ChildCounts;
    type Error = SupervisorError;

    fn encode(&self) -> RpcEnvelope {
        from_wire_envelope(encode_count_children_call(self.supervisor.clone()))
    }

    fn decode(reply: Term) -> Result<Self::Output, Self::Error> {
        parse_count_children_reply(reply, "supervisor:count_children")
    }
}

/// Typed `supervisor:get_childspec(SupRef, Id)` call.
#[derive(Debug, Clone, PartialEq)]
pub struct GetChildspec {
    /// Supervisor reference term.
    pub supervisor: Term,
    /// Child id or pid term.
    pub id: Term,
}

impl RpcCall for GetChildspec {
    type Output = Option<Term>;
    type Error = SupervisorError;

    fn encode(&self) -> RpcEnvelope {
        from_wire_envelope(encode_get_childspec_call(
            self.supervisor.clone(),
            self.id.clone(),
        ))
    }

    fn decode(reply: Term) -> Result<Self::Output, Self::Error> {
        parse_get_childspec_reply(reply, "supervisor:get_childspec")
    }
}

/// Typed `supervisor:get_callback_module(Pid)` call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GetCallbackModule {
    /// Target supervisor pid.
    pub pid: Pid,
}

impl RpcCall for GetCallbackModule {
    type Output = Atom;
    type Error = SupervisorError;

    fn encode(&self) -> RpcEnvelope {
        from_wire_envelope(encode_get_callback_module_call(self.pid.clone()))
    }

    fn decode(reply: Term) -> Result<Self::Output, Self::Error> {
        parse_get_callback_module_reply(reply, "supervisor:get_callback_module")
    }
}
