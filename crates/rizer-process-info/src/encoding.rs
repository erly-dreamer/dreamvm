//! ETF encoding for `erlang:process_info/1,2` and `erlang:processes/0`
//! RPC envelopes.
//!
//! Three entry points:
//! - [`encode_process_info_call`]: `erlang:process_info(Pid)` -- no item list
//!   (returns the BIF's default 17-item proplist).
//! - [`encode_process_info_items_call`]: `erlang:process_info(Pid, [Items])`
//!   -- explicit item list.
//! - [`encode_processes_call`]: `erlang:processes()` -- enumerate all pids.
//!
//! All three return an [`RpcEnvelope`] ready to feed to `Rpc::call`.

use rizer_etf::Term;
use rizer_symbols::{Atom, Pid};

use crate::Item;

// ---------------------------------------------------------------------------
// RpcEnvelope
// ---------------------------------------------------------------------------

/// Per-call envelope ready to feed to `rizer_rpc::Rpc::call`.
#[derive(Debug, Clone)]
pub struct RpcEnvelope {
    /// Module name (`erlang`).
    pub module: Atom,
    /// Function name (`process_info` or `processes`).
    pub function: Atom,
    /// Call arguments as a proper Erlang list (or `Term::Nil` for no args).
    pub args: Term,
    /// A short label used in error messages.
    pub label: &'static str,
}

// ---------------------------------------------------------------------------
// Public entry points
// ---------------------------------------------------------------------------

/// Encode an `erlang:process_info(Pid)` envelope (no item list).
///
/// The BIF returns its default 17-item proplist. The decoder reads the
/// atom keys from each `{Key, Value}` entry and dispatches to per-item
/// decoders -- no client-side knowledge of the 17-item set is required.
pub fn encode_process_info_call(pid: &Pid) -> RpcEnvelope {
    RpcEnvelope {
        module: atom("erlang"),
        function: atom("process_info"),
        args: list(vec![Term::Pid(pid.clone())]),
        label: "erlang:process_info",
    }
}

/// Encode an `erlang:process_info(Pid, [Items])` envelope.
///
/// Each `Item` is converted to its wire form (bare atom or
/// `{dictionary, Key}` tuple). The items list is always sent as a list,
/// even when it has a single element -- this avoids the
/// single-item `registered_name` quirk where the BIF returns a bare atom
/// or `[]` instead of `{registered_name, Value}`.
pub fn encode_process_info_items_call(pid: &Pid, items: &[Item]) -> RpcEnvelope {
    let item_terms: Vec<Term> = items.iter().map(Item::to_term).collect();
    let item_list = list(item_terms);
    RpcEnvelope {
        module: atom("erlang"),
        function: atom("process_info"),
        args: list(vec![Term::Pid(pid.clone()), item_list]),
        label: "erlang:process_info",
    }
}

/// Encode an `erlang:processes()` envelope.
///
/// Returns a list of all live process pids on the remote node.
pub fn encode_processes_call() -> RpcEnvelope {
    RpcEnvelope {
        module: atom("erlang"),
        function: atom("processes"),
        args: Term::Nil,
        label: "erlang:processes",
    }
}

// ---------------------------------------------------------------------------
// Internal helpers
// ---------------------------------------------------------------------------

fn atom(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).expect("statically-known atom fits the OTP cap")
}

fn list(elements: Vec<Term>) -> Term {
    if elements.is_empty() {
        Term::Nil
    } else {
        Term::List {
            elements,
            tail: Box::new(Term::Nil),
        }
    }
}
