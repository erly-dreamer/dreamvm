//! ETF encoding for `erlang:process_info/1,2`, `erlang:processes/0`, and
//! `erlang:process_flag/3` RPC envelopes.
//!
//! Four entry points:
//! - [`encode_process_info_call`]: `erlang:process_info(Pid)`, no item list
//!   (returns the proplist for the BIF's default item selectors).
//! - [`encode_process_info_items_call`]: `erlang:process_info(Pid, [Items])`,
//!   explicit item list.
//! - [`encode_processes_call`]: `erlang:processes()`, enumerate all pids.
//! - [`encode_process_flag_save_calls_call`]: `erlang:process_flag(Pid,
//!   save_calls, N)`, the one mutation BIF in the `process_flag` family
//!   that targets an explicit (rather than the calling) process.
//!
//! All four return an [`RpcEnvelope`] ready to feed to `Rpc::call`.

use erly_etf::Term;
use erly_symbols::{Atom, Pid};

use crate::process_info::Item;

pub use crate::deps::erly_rpc::RpcEnvelope;

// ---------------------------------------------------------------------------
// Public entry points
// ---------------------------------------------------------------------------

/// Encode an `erlang:process_info(Pid)` envelope (no item list).
///
/// The BIF returns its default proplist. The decoder reads the
/// atom keys from each `{Key, Value}` entry and dispatches to per-item
/// decoders; no client-side knowledge of the default-item set is required.
///
/// The encoder takes ownership so callers sweeping a pid list can move each
/// identity directly into its request envelope without cloning.
pub fn encode_process_info_call(pid: Pid) -> RpcEnvelope {
    RpcEnvelope {
        module: Atom::known("erlang"),
        function: Atom::known("process_info"),
        args: list(vec![Term::Pid(pid)]),
        label: "erlang:process_info",
    }
}

/// Encode an `erlang:process_info(Pid, [Items])` envelope.
///
/// Each `Item` is converted to its wire form (bare atom or
/// `{dictionary, Key}` tuple). The items list is always sent as a list,
/// even when it has a single element. This avoids the single-item
/// `registered_name` quirk where the BIF returns a bare atom or `[]`
/// instead of `{registered_name, Value}`.
///
/// The encoder takes ownership so callers sweeping a pid list can move each
/// identity directly into its request envelope without cloning.
pub fn encode_process_info_items_call(pid: Pid, items: &[Item]) -> RpcEnvelope {
    let item_terms: Vec<Term> = items.iter().map(Item::to_term).collect();
    let item_list = list(item_terms);
    RpcEnvelope {
        module: Atom::known("erlang"),
        function: Atom::known("process_info"),
        args: list(vec![Term::Pid(pid), item_list]),
        label: "erlang:process_info",
    }
}

/// Encode an `erlang:processes()` envelope.
///
/// Returns a list of all live process pids on the remote node.
pub fn encode_processes_call() -> RpcEnvelope {
    RpcEnvelope {
        module: Atom::known("erlang"),
        function: Atom::known("processes"),
        args: Term::Nil,
        label: "erlang:processes",
    }
}

/// Encode an `erlang:process_flag(Pid, save_calls, N)` envelope.
///
/// `process_flag/3` (distinct from the two-argument `process_flag/2`,
/// which always mutates the *calling* process -- see the crate's
/// out-of-domain notes) accepts an explicit target `Pid` but supports
/// only a single flag: `save_calls`
/// (`erts/preloaded/src/erlang.erl::process_flag/3` spec, lines
/// 5517-5521). `N` must be an integer in `0..=10000`; `N` = `0`
/// disables call saving (the default). The BIF returns the flag's
/// previous value.
///
/// The encoder takes ownership so a pid obtained from [`encode_processes_call`]
/// can move directly into the request envelope without cloning.
///
/// `N` is typed `u16` (max 65535) rather than a wider integer: OTP's
/// documented valid range tops out at 10000 (`erlang.erl` line 8259's
/// prose, not the `-spec`'s unbounded `non_neg_integer()`; the BIF itself
/// rejects `N > 10000` with `badarg`, `erts/emulator/beam/bif.c:1910-1911`),
/// and `u16` covers that range with margin while staying infallible to
/// encode (no `BigInt` fallback needed, unlike `erly-system-info`'s `u32`
/// flag values which can legitimately exceed `i32::MAX`). A value above
/// `10000` encodes fine but always fails on the peer: it surfaces as a
/// `{badrpc, {'EXIT', {badarg, _}}}` envelope, decoded as
/// [`crate::process_info::ProcessInfoError::BadRpc`].
///
/// **`Pid` must be local to the node executing the call.** OTP's
/// `process_flag/3` doc states "Failure: `badarg` if `Pid` is not a
/// local process" (`erlang.erl` line 5514); the check runs on whichever
/// node executes the BIF. Driven over `rpc:call/4`, that means `Pid`
/// must live on the *peer* node -- the same shape as `erly-pg`'s
/// `ensure_local` requirement. A non-local pid surfaces as a
/// `{badrpc, {'EXIT', {badarg, _}}}` envelope, decoded as
/// [`crate::process_info::ProcessInfoError::BadRpc`].
///
/// Reference: `erts/preloaded/src/erlang.erl::process_flag/3` spec,
/// lines 5517-5521.
pub fn encode_process_flag_save_calls_call(pid: Pid, n: u16) -> RpcEnvelope {
    RpcEnvelope {
        module: Atom::known("erlang"),
        function: Atom::known("process_flag"),
        args: list(vec![
            Term::Pid(pid),
            Term::Atom(Atom::known("save_calls")),
            Term::Integer(i32::from(n)),
        ]),
        label: "erlang:process_flag/3",
    }
}

// ---------------------------------------------------------------------------
// Internal helpers
// ---------------------------------------------------------------------------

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
