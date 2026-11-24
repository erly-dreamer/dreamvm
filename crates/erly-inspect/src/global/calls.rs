//! Typed [`RpcCall`] descriptors for OTP `global` operations.

use crate::deps::erly_rpc::{RpcCall, RpcEnvelope};
use erly_etf::Term;
use erly_symbols::{NodeName, Pid};

use crate::global::{
    GlobalError, LockId, LockRetries, encode_del_lock_call, encode_del_lock_nodes_call,
    encode_disconnect_call, encode_info_call, encode_re_register_name_call,
    encode_register_name_call, encode_registered_names_call, encode_set_lock_call,
    encode_set_lock_nodes_call, encode_set_lock_retries_call, encode_sync_call,
    encode_sync_nodes_call, encode_unregister_name_call, encode_whereis_name_call,
    parse_del_lock_reply, parse_disconnect_reply, parse_info_reply, parse_re_register_name_reply,
    parse_register_name_reply, parse_registered_names_reply, parse_set_lock_reply,
    parse_sync_reply, parse_unregister_name_reply, parse_whereis_name_reply,
};

/// Typed `global:registered_names()` call.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RegisteredNames;

impl RpcCall for RegisteredNames {
    type Output = Vec<Term>;
    type Error = GlobalError;

    fn into_envelope(self) -> RpcEnvelope {
        encode_registered_names_call()
    }

    fn decode_reply(reply: Term, label: &'static str) -> Result<Self::Output, Self::Error> {
        parse_registered_names_reply(reply, label)
    }
}

/// Typed `global:whereis_name(Name)` call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WhereisName {
    /// Global name term.
    pub name: Term,
}

impl RpcCall for WhereisName {
    type Output = Option<Pid>;
    type Error = GlobalError;

    fn into_envelope(self) -> RpcEnvelope {
        encode_whereis_name_call(self.name)
    }

    fn decode_reply(reply: Term, label: &'static str) -> Result<Self::Output, Self::Error> {
        parse_whereis_name_reply(reply, label)
    }
}

/// Typed `global:register_name(Name, Pid)` call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RegisterName {
    /// Global name term.
    pub name: Term,
    /// Target pid.
    pub pid: Pid,
}

impl RpcCall for RegisterName {
    type Output = bool;
    type Error = GlobalError;

    fn into_envelope(self) -> RpcEnvelope {
        encode_register_name_call(self.name, self.pid)
    }

    fn decode_reply(reply: Term, label: &'static str) -> Result<Self::Output, Self::Error> {
        parse_register_name_reply(reply, label)
    }
}

/// Typed `global:unregister_name(Name)` call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnregisterName {
    /// Global name term.
    pub name: Term,
}

impl RpcCall for UnregisterName {
    type Output = ();
    type Error = GlobalError;

    fn into_envelope(self) -> RpcEnvelope {
        encode_unregister_name_call(self.name)
    }

    fn decode_reply(reply: Term, label: &'static str) -> Result<Self::Output, Self::Error> {
        parse_unregister_name_reply(reply, label)
    }
}

/// Typed `global:re_register_name(Name, Pid)` call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReRegisterName {
    /// Global name term.
    pub name: Term,
    /// Replacement pid.
    pub pid: Pid,
}

impl RpcCall for ReRegisterName {
    type Output = ();
    type Error = GlobalError;

    fn into_envelope(self) -> RpcEnvelope {
        encode_re_register_name_call(self.name, self.pid)
    }

    fn decode_reply(reply: Term, label: &'static str) -> Result<Self::Output, Self::Error> {
        parse_re_register_name_reply(reply, label)
    }
}

/// Typed `global:set_lock(Id)` call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SetLock {
    /// Lock identity.
    pub id: LockId,
}

impl RpcCall for SetLock {
    type Output = bool;
    type Error = GlobalError;

    fn into_envelope(self) -> RpcEnvelope {
        encode_set_lock_call(self.id)
    }

    fn decode_reply(reply: Term, label: &'static str) -> Result<Self::Output, Self::Error> {
        parse_set_lock_reply(reply, label)
    }
}

/// Typed `global:set_lock(Id, Nodes)` call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SetLockNodes {
    /// Lock identity.
    pub id: LockId,
    /// Target nodes.
    pub nodes: Vec<NodeName>,
}

impl RpcCall for SetLockNodes {
    type Output = bool;
    type Error = GlobalError;

    fn into_envelope(self) -> RpcEnvelope {
        encode_set_lock_nodes_call(self.id, self.nodes)
    }

    fn decode_reply(reply: Term, label: &'static str) -> Result<Self::Output, Self::Error> {
        parse_set_lock_reply(reply, label)
    }
}

/// Typed `global:set_lock(Id, Nodes, Retries)` call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SetLockRetries {
    /// Lock identity.
    pub id: LockId,
    /// Target nodes.
    pub nodes: Vec<NodeName>,
    /// Retry count policy.
    pub retries: LockRetries,
}

impl RpcCall for SetLockRetries {
    type Output = bool;
    type Error = GlobalError;

    fn into_envelope(self) -> RpcEnvelope {
        encode_set_lock_retries_call(self.id, self.nodes, self.retries)
    }

    fn decode_reply(reply: Term, label: &'static str) -> Result<Self::Output, Self::Error> {
        parse_set_lock_reply(reply, label)
    }
}

/// Typed `global:del_lock(Id)` call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DelLock {
    /// Lock identity.
    pub id: LockId,
}

impl RpcCall for DelLock {
    type Output = ();
    type Error = GlobalError;

    fn into_envelope(self) -> RpcEnvelope {
        encode_del_lock_call(self.id)
    }

    fn decode_reply(reply: Term, label: &'static str) -> Result<Self::Output, Self::Error> {
        parse_del_lock_reply(reply, label)
    }
}

/// Typed `global:del_lock(Id, Nodes)` call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DelLockNodes {
    /// Lock identity.
    pub id: LockId,
    /// Target nodes.
    pub nodes: Vec<NodeName>,
}

impl RpcCall for DelLockNodes {
    type Output = ();
    type Error = GlobalError;

    fn into_envelope(self) -> RpcEnvelope {
        encode_del_lock_nodes_call(self.id, self.nodes)
    }

    fn decode_reply(reply: Term, label: &'static str) -> Result<Self::Output, Self::Error> {
        parse_del_lock_reply(reply, label)
    }
}

/// Typed `global:sync()` call.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Sync;

impl RpcCall for Sync {
    type Output = ();
    type Error = GlobalError;

    fn into_envelope(self) -> RpcEnvelope {
        encode_sync_call()
    }

    fn decode_reply(reply: Term, label: &'static str) -> Result<Self::Output, Self::Error> {
        parse_sync_reply(reply, label)
    }
}

/// Typed `global:sync(Nodes)` call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncNodes {
    /// Target nodes.
    pub nodes: Vec<NodeName>,
}

impl RpcCall for SyncNodes {
    type Output = ();
    type Error = GlobalError;

    fn into_envelope(self) -> RpcEnvelope {
        encode_sync_nodes_call(self.nodes)
    }

    fn decode_reply(reply: Term, label: &'static str) -> Result<Self::Output, Self::Error> {
        parse_sync_reply(reply, label)
    }
}

/// Typed `global:disconnect()` call.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Disconnect;

impl RpcCall for Disconnect {
    type Output = Vec<NodeName>;
    type Error = GlobalError;

    fn into_envelope(self) -> RpcEnvelope {
        encode_disconnect_call()
    }

    fn decode_reply(reply: Term, label: &'static str) -> Result<Self::Output, Self::Error> {
        parse_disconnect_reply(reply, label)
    }
}

/// Typed `global:info()` call.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Info;

impl RpcCall for Info {
    type Output = Term;
    type Error = GlobalError;

    fn into_envelope(self) -> RpcEnvelope {
        encode_info_call()
    }

    fn decode_reply(reply: Term, label: &'static str) -> Result<Self::Output, Self::Error> {
        parse_info_reply(reply, label)
    }
}

macro_rules! impl_inspect_rpc_call {
    ($ty:ty, $out:ty, $label:expr, $decode:ident) => {
        impl crate::rpc_call::RpcCall for $ty {
            type Output = $out;
            type Error = GlobalError;

            fn encode(&self) -> crate::rpc_call::RpcEnvelope {
                crate::rpc_call::from_wire_envelope(<Self as RpcCall>::into_envelope(self.clone()))
            }

            fn decode(reply: Term) -> Result<Self::Output, Self::Error> {
                $decode(reply, $label)
            }
        }
    };
}

impl_inspect_rpc_call!(
    RegisteredNames,
    Vec<Term>,
    "global:registered_names",
    parse_registered_names_reply
);
impl_inspect_rpc_call!(
    WhereisName,
    Option<Pid>,
    "global:whereis_name",
    parse_whereis_name_reply
);
impl_inspect_rpc_call!(
    RegisterName,
    bool,
    "global:register_name",
    parse_register_name_reply
);
impl_inspect_rpc_call!(
    UnregisterName,
    (),
    "global:unregister_name",
    parse_unregister_name_reply
);
impl_inspect_rpc_call!(
    ReRegisterName,
    (),
    "global:re_register_name",
    parse_re_register_name_reply
);
impl_inspect_rpc_call!(SetLock, bool, "global:set_lock", parse_set_lock_reply);
impl_inspect_rpc_call!(SetLockNodes, bool, "global:set_lock", parse_set_lock_reply);
impl_inspect_rpc_call!(
    SetLockRetries,
    bool,
    "global:set_lock",
    parse_set_lock_reply
);
impl_inspect_rpc_call!(DelLock, (), "global:del_lock", parse_del_lock_reply);
impl_inspect_rpc_call!(DelLockNodes, (), "global:del_lock", parse_del_lock_reply);
impl_inspect_rpc_call!(Sync, (), "global:sync", parse_sync_reply);
impl_inspect_rpc_call!(SyncNodes, (), "global:sync", parse_sync_reply);
impl_inspect_rpc_call!(
    Disconnect,
    Vec<NodeName>,
    "global:disconnect",
    parse_disconnect_reply
);
impl_inspect_rpc_call!(Info, Term, "global:info", parse_info_reply);
