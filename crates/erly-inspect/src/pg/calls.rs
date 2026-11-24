//! Typed [`RpcCall`] descriptors for OTP `pg` process-groups operations.

use crate::deps::erly_rpc::{RpcCall, RpcEnvelope};
use erly_etf::Term;
use erly_symbols::{Atom, Pid};

use crate::pg::{
    LeaveOutcome, PgError, encode_get_local_members_call, encode_get_members_call,
    encode_join_call, encode_leave_call, encode_which_groups_call, parse_get_local_members_reply,
    parse_get_members_reply, parse_join_reply, parse_leave_reply, parse_which_groups_reply,
};

/// Typed `pg:which_groups(Scope)` call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WhichGroups {
    /// Scope atom (e.g. [`crate::pg::default_scope`]).
    pub scope: Atom,
}

impl RpcCall for WhichGroups {
    type Output = Vec<Term>;
    type Error = PgError;

    fn into_envelope(self) -> RpcEnvelope {
        encode_which_groups_call(self.scope)
    }

    fn decode_reply(reply: Term, label: &'static str) -> Result<Self::Output, Self::Error> {
        parse_which_groups_reply(reply, label)
    }
}

/// Typed `pg:get_members(Scope, Group)` call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GetMembers {
    /// Scope atom.
    pub scope: Atom,
    /// Group term.
    pub group: Term,
}

impl RpcCall for GetMembers {
    type Output = Vec<Pid>;
    type Error = PgError;

    fn into_envelope(self) -> RpcEnvelope {
        encode_get_members_call(self.scope, self.group)
    }

    fn decode_reply(reply: Term, label: &'static str) -> Result<Self::Output, Self::Error> {
        parse_get_members_reply(reply, label)
    }
}

/// Typed `pg:get_local_members(Scope, Group)` call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GetLocalMembers {
    /// Scope atom.
    pub scope: Atom,
    /// Group term.
    pub group: Term,
}

impl RpcCall for GetLocalMembers {
    type Output = Vec<Pid>;
    type Error = PgError;

    fn into_envelope(self) -> RpcEnvelope {
        encode_get_local_members_call(self.scope, self.group)
    }

    fn decode_reply(reply: Term, label: &'static str) -> Result<Self::Output, Self::Error> {
        parse_get_local_members_reply(reply, label)
    }
}

/// Typed `pg:join(Scope, Group, Pids)` call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Join<I> {
    /// Scope atom.
    pub scope: Atom,
    /// Group term.
    pub group: Term,
    /// Peer-local pids to add to the group.
    pub pids: I,
}

impl<I: IntoIterator<Item = Pid>> RpcCall for Join<I> {
    type Output = ();
    type Error = PgError;

    fn into_envelope(self) -> RpcEnvelope {
        encode_join_call(self.scope, self.group, self.pids)
    }

    fn decode_reply(reply: Term, label: &'static str) -> Result<Self::Output, Self::Error> {
        parse_join_reply(reply, label)
    }
}

/// Typed `pg:leave(Scope, Group, Pids)` call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Leave<I> {
    /// Scope atom.
    pub scope: Atom,
    /// Group term.
    pub group: Term,
    /// Peer-local pids to remove from the group.
    pub pids: I,
}

impl<I: IntoIterator<Item = Pid>> RpcCall for Leave<I> {
    type Output = LeaveOutcome;
    type Error = PgError;

    fn into_envelope(self) -> RpcEnvelope {
        encode_leave_call(self.scope, self.group, self.pids)
    }

    fn decode_reply(reply: Term, label: &'static str) -> Result<Self::Output, Self::Error> {
        parse_leave_reply(reply, label)
    }
}

impl crate::rpc_call::RpcCall for WhichGroups {
    type Output = Vec<Term>;
    type Error = PgError;

    fn encode(&self) -> crate::rpc_call::RpcEnvelope {
        crate::rpc_call::from_wire_envelope(encode_which_groups_call(self.scope.clone()))
    }

    fn decode(reply: Term) -> Result<Self::Output, Self::Error> {
        parse_which_groups_reply(reply, "pg:which_groups")
    }
}

impl crate::rpc_call::RpcCall for GetMembers {
    type Output = Vec<Pid>;
    type Error = PgError;

    fn encode(&self) -> crate::rpc_call::RpcEnvelope {
        crate::rpc_call::from_wire_envelope(encode_get_members_call(
            self.scope.clone(),
            self.group.clone(),
        ))
    }

    fn decode(reply: Term) -> Result<Self::Output, Self::Error> {
        parse_get_members_reply(reply, "pg:get_members")
    }
}

impl crate::rpc_call::RpcCall for GetLocalMembers {
    type Output = Vec<Pid>;
    type Error = PgError;

    fn encode(&self) -> crate::rpc_call::RpcEnvelope {
        crate::rpc_call::from_wire_envelope(encode_get_local_members_call(
            self.scope.clone(),
            self.group.clone(),
        ))
    }

    fn decode(reply: Term) -> Result<Self::Output, Self::Error> {
        parse_get_local_members_reply(reply, "pg:get_local_members")
    }
}

impl<I: Clone + IntoIterator<Item = Pid>> crate::rpc_call::RpcCall for Join<I> {
    type Output = ();
    type Error = PgError;

    fn encode(&self) -> crate::rpc_call::RpcEnvelope {
        crate::rpc_call::from_wire_envelope(encode_join_call(
            self.scope.clone(),
            self.group.clone(),
            self.pids.clone(),
        ))
    }

    fn decode(reply: Term) -> Result<Self::Output, Self::Error> {
        parse_join_reply(reply, "pg:join")
    }
}

impl<I: Clone + IntoIterator<Item = Pid>> crate::rpc_call::RpcCall for Leave<I> {
    type Output = LeaveOutcome;
    type Error = PgError;

    fn encode(&self) -> crate::rpc_call::RpcEnvelope {
        crate::rpc_call::from_wire_envelope(encode_leave_call(
            self.scope.clone(),
            self.group.clone(),
            self.pids.clone(),
        ))
    }

    fn decode(reply: Term) -> Result<Self::Output, Self::Error> {
        parse_leave_reply(reply, "pg:leave")
    }
}
