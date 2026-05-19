//! ETF encoding for `erlang:ports/0`, `erlang:port_info/1`, and
//! `erlang:port_info/2` RPC envelopes.
//!
//! Three entry points:
//! - [`encode_ports_call`]: `erlang:ports()` -- list all ports on the node.
//! - [`encode_port_info_call_all`]: `erlang:port_info(Port)` -- full proplist
//!   for a single port.
//! - [`encode_port_info_call_item`]: `erlang:port_info(Port, Item)` -- single
//!   key query for a port.
//!
//! All three return an [`RpcEnvelope`] ready to feed to `Rpc::call`.

use rizer_etf::Term;
use rizer_symbols::{Atom, Port};

use crate::item::Item;

pub use rizer_rpc::RpcEnvelope;

// ---------------------------------------------------------------------------
// Public entry points
// ---------------------------------------------------------------------------

/// Encode an `erlang:ports()` envelope.
///
/// Returns a list of all live port identifiers on the remote node.
///
/// Reference: `erts/preloaded/src/erlang.erl:5085-5087`.
pub fn encode_ports_call() -> RpcEnvelope {
    RpcEnvelope {
        module: known_atom("erlang"),
        function: known_atom("ports"),
        args: Term::Nil,
        label: "erlang:ports",
    }
}

/// Encode an `erlang:port_info(Port)` envelope.
///
/// Returns the full proplist for the given port. OTP returns `undefined` when
/// the port is not open; the decoder surfaces this as `Ok(None)`.
///
/// Reference: `erts/preloaded/src/erlang.erl:12248-12267`.
pub fn encode_port_info_call_all(port: &Port) -> RpcEnvelope {
    RpcEnvelope {
        module: known_atom("erlang"),
        function: known_atom("port_info"),
        args: list1(Term::Port(port.clone())),
        label: "erlang:port_info/1",
    }
}

/// Encode an `erlang:port_info(Port, Item)` envelope.
///
/// Returns `{Item, Value}` when the port is alive, or `undefined` when the
/// port is not open. The `registered_name` key additionally returns `[]`
/// (rather than `{registered_name, ...}`) when the port has no name -- see
/// `parse_port_info_item_reply` for the decoder's handling.
///
/// Reference: `erts/preloaded/src/erlang.erl:12269-12322`.
pub fn encode_port_info_call_item(port: &Port, item: &Item) -> RpcEnvelope {
    RpcEnvelope {
        module: known_atom("erlang"),
        function: known_atom("port_info"),
        args: list2(Term::Port(port.clone()), item.to_term()),
        label: "erlang:port_info/2",
    }
}

// ---------------------------------------------------------------------------
// Internal helpers
// ---------------------------------------------------------------------------

fn list1(elem: Term) -> Term {
    Term::List {
        elements: vec![elem],
        tail: Box::new(Term::Nil),
    }
}

fn list2(a: Term, b: Term) -> Term {
    Term::List {
        elements: vec![a, b],
        tail: Box::new(Term::Nil),
    }
}

pub(crate) fn known_atom(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).expect("statically-known atom fits the OTP cap")
}
