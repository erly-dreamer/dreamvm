//! Typed [`crate::rpc_call::RpcCall`] descriptors for OTP `persistent_term` queries.

use erly_etf::Term;

use super::{
    PersistentTermError, PersistentTermInfo, encode_get_all_call, encode_get_call,
    encode_get_default_call, encode_info_call, parse_get_all_reply, parse_get_default_reply,
    parse_get_reply, parse_info_reply,
};
use crate::rpc_call::{RpcCall, RpcEnvelope, from_wire_envelope};

/// Typed `persistent_term:get()` call.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct GetAll;

impl RpcCall for GetAll {
    type Output = Vec<(Term, Term)>;
    type Error = PersistentTermError;

    fn encode(&self) -> RpcEnvelope {
        from_wire_envelope(encode_get_all_call())
    }

    fn decode(reply: Term) -> Result<Self::Output, Self::Error> {
        parse_get_all_reply(reply, "persistent_term:get")
    }
}

/// Typed `persistent_term:get(Key)` call.
#[derive(Debug, Clone, PartialEq)]
pub struct Get {
    /// Key term.
    pub key: Term,
}

impl RpcCall for Get {
    type Output = Option<Term>;
    type Error = PersistentTermError;

    fn encode(&self) -> RpcEnvelope {
        from_wire_envelope(encode_get_call(self.key.clone()))
    }

    fn decode(reply: Term) -> Result<Self::Output, Self::Error> {
        parse_get_reply(reply, "persistent_term:get")
    }
}

/// Typed `persistent_term:get(Key, Default)` call.
#[derive(Debug, Clone, PartialEq)]
pub struct GetDefault {
    /// Key term.
    pub key: Term,
    /// Fallback value if absent.
    pub default: Term,
}

impl RpcCall for GetDefault {
    type Output = Term;
    type Error = PersistentTermError;

    fn encode(&self) -> RpcEnvelope {
        from_wire_envelope(encode_get_default_call(
            self.key.clone(),
            self.default.clone(),
        ))
    }

    fn decode(reply: Term) -> Result<Self::Output, Self::Error> {
        parse_get_default_reply(reply, "persistent_term:get")
    }
}

/// Typed `persistent_term:info()` call.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Info;

impl RpcCall for Info {
    type Output = PersistentTermInfo;
    type Error = PersistentTermError;

    fn encode(&self) -> RpcEnvelope {
        from_wire_envelope(encode_info_call())
    }

    fn decode(reply: Term) -> Result<Self::Output, Self::Error> {
        parse_info_reply(reply, "persistent_term:info")
    }
}
