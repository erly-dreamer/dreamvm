//! Typed [`RpcCall`] descriptors for OTP `global` operations.

use crate::deps::erly_rpc::{RpcCall, RpcEnvelope};
use erly_etf::Term;
use erly_symbols::{NodeName, Pid};

use crate::global::{
    GlobalError, LockId, LockRetries, encode_del_lock_call, encode_del_lock_nodes_call,
    encode_disconnect_call, encode_info_call, encode_re_register_name_call,
    encode_register_name_call, encode_registered_names_call, encode_set_lock_call,
    encode_set_lock_nodes_call, encode_set_lock_retries_call, encode_sync_call,
    encode_sync_nodes_call, encode_unregister_name_call, encode_whereis_name_call, labels,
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
///
/// The `bool` output is the peer's operation result. When it is `true`
/// for a nonempty target node set, the executing BEAM process (the RPC
/// worker that delivered this call) is the recorded lock holder: the
/// lock's lifetime is that worker's, not the Rust caller's. An empty
/// target node set returns `true` immediately without recording any
/// lock.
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
///
/// The `bool` output is the peer's operation result (an empty `nodes`
/// list is an immediate peer-side success with no lock operation). Lock
/// custody matches [`SetLock`]: the executing BEAM process is the
/// recorded holder when acquisition occurs.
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
///
/// The `bool` output is the peer's operation result. Lock custody
/// matches [`SetLock`]: the executing BEAM process is the recorded
/// holder when acquisition occurs.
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

// The borrowed-route decode labels are the same single-source constants
// the owned wire envelopes use (see `encoding::labels`), so reply
// diagnostics agree across both codec routes.
impl_inspect_rpc_call!(
    RegisteredNames,
    Vec<Term>,
    labels::REGISTERED_NAMES,
    parse_registered_names_reply
);
impl_inspect_rpc_call!(
    WhereisName,
    Option<Pid>,
    labels::WHEREIS_NAME,
    parse_whereis_name_reply
);
impl_inspect_rpc_call!(
    RegisterName,
    bool,
    labels::REGISTER_NAME,
    parse_register_name_reply
);
impl_inspect_rpc_call!(
    UnregisterName,
    (),
    labels::UNREGISTER_NAME,
    parse_unregister_name_reply
);
impl_inspect_rpc_call!(
    ReRegisterName,
    (),
    labels::RE_REGISTER_NAME,
    parse_re_register_name_reply
);
impl_inspect_rpc_call!(SetLock, bool, labels::SET_LOCK_1, parse_set_lock_reply);
impl_inspect_rpc_call!(SetLockNodes, bool, labels::SET_LOCK_2, parse_set_lock_reply);
impl_inspect_rpc_call!(
    SetLockRetries,
    bool,
    labels::SET_LOCK_3,
    parse_set_lock_reply
);
impl_inspect_rpc_call!(DelLock, (), labels::DEL_LOCK_1, parse_del_lock_reply);
impl_inspect_rpc_call!(DelLockNodes, (), labels::DEL_LOCK_2, parse_del_lock_reply);
impl_inspect_rpc_call!(Sync, (), labels::SYNC_0, parse_sync_reply);
impl_inspect_rpc_call!(SyncNodes, (), labels::SYNC_1, parse_sync_reply);
impl_inspect_rpc_call!(
    Disconnect,
    Vec<NodeName>,
    labels::DISCONNECT_0,
    parse_disconnect_reply
);
impl_inspect_rpc_call!(Info, Term, labels::INFO_0, parse_info_reply);

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rpc_call::RpcCall as BorrowedRpcCall;
    use erly_symbols::Atom;

    /// A borrowed lock descriptor's `UnexpectedReply` names the same
    /// arity-qualified call as the owned wire envelope's label, so reply
    /// diagnostics agree across the two codec routes.
    #[test]
    fn borrowed_set_lock_replies_carry_arity_qualified_label() {
        let reply = Term::Atom(Atom::known("maybe"));
        let err = <SetLockRetries as BorrowedRpcCall>::decode(reply).unwrap_err();
        match err {
            GlobalError::UnexpectedReply {
                call: "global:set_lock/3",
                ..
            } => {}
            other => panic!("expected UnexpectedReply with /3 label, got {other:?}"),
        }
    }
}
