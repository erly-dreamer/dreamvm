//! Typed [`crate::rpc_call::RpcCall`] descriptors for OTP process queries.

use erly_etf::Term;
use erly_symbols::Pid;

use super::{
    Item, ProcessInfo, ProcessInfoError, QueryForm, encode_process_info_call,
    encode_process_info_items_call, encode_processes_call, parse_process_info_reply,
    parse_processes_reply,
};
use crate::rpc_call::{RpcCall, RpcEnvelope, from_wire_envelope};

/// Typed `erlang:processes()` call.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Processes;

impl RpcCall for Processes {
    type Output = Vec<Pid>;
    type Error = ProcessInfoError;

    fn encode(&self) -> RpcEnvelope {
        from_wire_envelope(encode_processes_call())
    }

    fn decode(reply: Term) -> Result<Self::Output, Self::Error> {
        parse_processes_reply(reply, "erlang:processes")
    }
}

/// Typed `erlang:process_info(Pid)` call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcessInfoAll {
    /// Target pid.
    pub pid: Pid,
}

impl RpcCall for ProcessInfoAll {
    type Output = Option<ProcessInfo>;
    type Error = ProcessInfoError;

    fn encode(&self) -> RpcEnvelope {
        from_wire_envelope(encode_process_info_call(self.pid.clone()))
    }

    fn decode(reply: Term) -> Result<Self::Output, Self::Error> {
        parse_process_info_reply(reply, "erlang:process_info", QueryForm::Default, &[])
    }
}

/// Typed `erlang:process_info(Pid, Items)` call.
///
/// Unlike [`Processes`] and [`ProcessInfoAll`], decoding an explicit item-list
/// reply depends on the requested [`Item`]s (both to validate returned entries
/// against the request and to match `{dictionary, Key}` replies), so this
/// descriptor exposes stateful [`Self::encode`] and [`Self::decode`] methods
/// rather than implementing the stateless [`RpcCall`] trait.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcessInfoItems {
    /// Target pid.
    pub pid: Pid,
    /// Items to request, including [`Item::DictionaryKey`] queries.
    pub items: Vec<Item>,
}

impl ProcessInfoItems {
    /// Encode this query into an outbound [`RpcEnvelope`].
    pub fn encode(&self) -> RpcEnvelope {
        from_wire_envelope(encode_process_info_items_call(
            self.pid.clone(),
            &self.items,
        ))
    }

    /// Decode a peer reply [`Term`] against [`Self::items`].
    pub fn decode(&self, reply: Term) -> Result<Option<ProcessInfo>, ProcessInfoError> {
        parse_process_info_reply(
            reply,
            "erlang:process_info",
            QueryForm::ItemList,
            &self.items,
        )
    }
}
