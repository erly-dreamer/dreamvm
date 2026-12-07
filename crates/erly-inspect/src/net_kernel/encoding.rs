//! ETF encoding for `net_kernel` BIF RPC envelopes.
//!
//! One entry point per queried BIF:
//!
//! - [`encode_nodename_call`] -- `net_kernel:nodename/0`
//! - [`encode_get_state_call`] -- `net_kernel:get_state/0`
//! - [`encode_get_net_ticktime_call`] -- `net_kernel:get_net_ticktime/0`
//! - [`encode_allowed_call`] -- `net_kernel:allowed/0`
//!
//! All four query BIFs take no arguments; each encoder produces an
//! `RpcEnvelope` with an empty argument list (`Term::Nil`).
//!
//! One entry point per pid-argument query BIF:
//!
//! - [`encode_dflag_unicode_io_call`] -- `net_kernel:dflag_unicode_io/1`
//!
//! One entry point per mutation BIF:
//!
//! - [`encode_set_net_ticktime_call`] -- `net_kernel:set_net_ticktime/2`
//! - [`encode_allow_call`] -- `net_kernel:allow/1`
//! - [`encode_setopts_call`] -- `net_kernel:setopts/2`
//!
//! Reference: `lib/kernel/src/net_kernel.erl`.
//! - `nodename/0` lines 281-282 (calls `request(nodename)` -> `gen_server:call`)
//! - `get_state/0` lines 328-339 (spec lines 324-327)
//! - `get_net_ticktime/0` lines 465-466 (spec lines 462-464)
//! - `allowed/0` line 276 (spec lines 274-275; `handle_call(allowed)` lines 1222-1223)
//! - `dflag_unicode_io/1` spec line 233; C BIF in `erts/emulator/beam/dist.c`
//!   lines 6669-6685 (the Erlang stub at lines 235-236 raises `undef`; the
//!   real implementation is the C BIF).
//! - `set_net_ticktime/1,2` lines 434-445 (spec lines 427-433, 438-443)
//! - `allow/1` line 266 (spec lines 264-265)
//! - `setopts/2` lines 3006-3007 (spec lines 3001-3004)

use crate::deps::erly_inet_opts::{InetOpt, opts_to_term};
use erly_etf::{BigInt, Sign, Term};
use erly_symbols::{Atom, Pid};

pub use crate::deps::erly_rpc::RpcEnvelope;

// ---------------------------------------------------------------------------
// Public entry points
// ---------------------------------------------------------------------------

/// Encode a `net_kernel:nodename/0` envelope.
///
/// Returns the peer's own node name as a bare atom, read from
/// `State#state.node` on the remote `net_kernel` gen_server. The
/// function is undocumented in OTP (`-doc false`).
///
/// Reference: `lib/kernel/src/net_kernel.erl::nodename/0` line 282;
/// `handle_call(nodename, ...)` lines 1242-1243.
pub fn encode_nodename_call() -> RpcEnvelope {
    RpcEnvelope {
        module: Atom::known("net_kernel"),
        function: Atom::known("nodename"),
        args: Term::Nil,
        label: "net_kernel:nodename",
    }
}

/// Encode a `net_kernel:get_state/0` envelope.
///
/// On success returns a map `#{started => ..., name => ..., name_type => ...,
/// name_domain => ...}`. Available since OTP 25.0. When the `net_kernel`
/// server is unavailable the reply can instead be the singleton map
/// `#{started => no}`, or the bare atom `ignored` on the transient
/// race path; [`crate::net_kernel::decoding::parse_get_state_reply`]
/// documents and folds both absent shapes.
///
/// Reference: `lib/kernel/src/net_kernel.erl::get_state/0` lines 328-339;
/// spec lines 324-327; handler lines 1322-1343.
pub fn encode_get_state_call() -> RpcEnvelope {
    RpcEnvelope {
        module: Atom::known("net_kernel"),
        function: Atom::known("get_state"),
        args: Term::Nil,
        label: "net_kernel:get_state",
    }
}

/// Encode a `net_kernel:get_net_ticktime/0` envelope.
///
/// Returns one of: `pos_integer()` (seconds), `{ongoing_change_to,
/// pos_integer()}` (seconds), or `ignored`. The raw `handle_call(ticktime,
/// ...)` reply is in milliseconds; `get_net_ticktime/0` passes it through
/// `ticktime_res/1` (which applies `div 1000`) before returning, so the
/// wire reply is already in seconds.
///
/// Reference: `lib/kernel/src/net_kernel.erl::get_net_ticktime/0`
/// lines 465-466; spec lines 462-464; `ticktime_res/1` lines 680-682;
/// `handle_call(ticktime, ...)` lines 1256-1259.
pub fn encode_get_net_ticktime_call() -> RpcEnvelope {
    RpcEnvelope {
        module: Atom::known("net_kernel"),
        function: Atom::known("get_net_ticktime"),
        args: Term::Nil,
        label: "net_kernel:get_net_ticktime",
    }
}

/// Encode a `net_kernel:allowed/0` envelope.
///
/// Returns the list of explicitly allowed nodes (or the atom `ignored` when
/// the gen_server is unavailable). The reply is either `{ok, [node()]}` or
/// the bare atom `ignored`.
///
/// Available since OTP 26.0 (exported). Documented with `since => OTP 28.0`.
/// The function is present and returns the same shape across OTP 26.0-29.0.
///
/// Reference: `lib/kernel/src/net_kernel.erl::allowed/0` line 276;
/// spec lines 274-275; `handle_call(allowed, ...)` lines 1222-1223.
pub fn encode_allowed_call() -> RpcEnvelope {
    RpcEnvelope {
        module: Atom::known("net_kernel"),
        function: Atom::known("allowed"),
        args: Term::Nil,
        label: "net_kernel:allowed",
    }
}

/// Encode a `net_kernel:dflag_unicode_io/1` envelope.
///
/// OTP's `dflag_unicode_io/1` is a C-implemented BIF (registered against
/// the `net_kernel` module in `erts/emulator/beam/bif.tab`; the Erlang
/// stub in `net_kernel.erl` lines 235-236 raises `undef`). The C
/// implementation in `erts/emulator/beam/dist.c` lines 6669-6685 looks
/// up the dist entry for the pid's originating node and returns whether
/// that connection negotiated `DFLAG_UNICODE_IO` (`0x1000`, defined in
/// `erts/emulator/beam/dist.h` line 42). A pid whose origin is the
/// local node returns `true` unconditionally (the local node always
/// carries the flag in `erts_this_dist_entry`).
///
/// Unlike the gen_server-backed queries, `dflag_unicode_io/1` does not
/// route through `request/1` / `retry_request_maybe/1`, so the bare
/// atom `ignored` is not part of its reply shape. A non-pid argument
/// raises `badarg`; that surfaces over RPC as a `{badrpc, {'EXIT',
/// badarg}}` envelope, which the decoder lifts into [`crate::net_kernel::error::
/// NetKernelError::BadRpc`] via the standard first-check.
///
/// `pid` is the typed `Pid` (from `erly-symbols`) the BIF inspects.
/// When the call is RPC'd to a peer, the peer executes the BIF against
/// its own connection state: a pid local to the peer returns `true`;
/// a pid whose origin node has a distribution entry on the peer returns
/// whether that entry's flags include `DFLAG_UNICODE_IO` (`dist.c`
/// `net_kernel_dflag_unicode_io_1` reads the pid's dist entry flags; it
/// defines no separate missing-entry branch).
///
/// Returns the bare atom `true` or the bare atom `false`.
///
/// Reference: `lib/kernel/src/net_kernel.erl::dflag_unicode_io/1` spec
/// line 233; C BIF in `erts/emulator/beam/dist.c` lines 6669-6685;
/// `DFLAG_UNICODE_IO` defined in `erts/emulator/beam/dist.h` line 42.
pub fn encode_dflag_unicode_io_call(pid: Pid) -> RpcEnvelope {
    RpcEnvelope {
        module: Atom::known("net_kernel"),
        function: Atom::known("dflag_unicode_io"),
        args: list1(Term::Pid(pid)),
        label: "net_kernel:dflag_unicode_io",
    }
}

/// Encode a `net_kernel:set_net_ticktime/2` envelope.
///
/// `seconds` is the new net tick time (OTP's `pos_integer()` `NetTicktime`);
/// `transition_period` is the transition window in seconds (OTP's
/// `non_neg_integer()` `TransitionPeriod`, default `60` when called via
/// `set_net_ticktime/1`). We always encode the explicit-arity-2 form over
/// RPC; a caller wanting `set_net_ticktime/1` semantics passes `60` for
/// `transition_period`.
///
/// Returns one of: `unchanged`, `change_initiated`,
/// `{ongoing_change_to, NewNetTicktime}`, or `ignored`.
///
/// Reference: `lib/kernel/src/net_kernel.erl::set_net_ticktime/1,2`
/// lines 434-445; spec lines 427-433, 438-443.
pub fn encode_set_net_ticktime_call(seconds: u64, transition_period: u64) -> RpcEnvelope {
    RpcEnvelope {
        module: Atom::known("net_kernel"),
        function: Atom::known("set_net_ticktime"),
        args: list2(
            u64_to_nonneg_integer_term(seconds),
            u64_to_nonneg_integer_term(transition_period),
        ),
        label: "net_kernel:set_net_ticktime",
    }
}

/// Encode a `net_kernel:allow/1` envelope.
///
/// `nodes` is the list of node-name atoms to add to the allow-list. Passing
/// an empty list is a documented no-op on the OTP side ("\[p\]assing `Nodes`
/// as an empty list has never any affect at all", doc lines 259) and is the
/// safe way to observe the `ok` reply shape without mutating the peer's
/// allow-list.
///
/// Returns `ok` (all elements were atoms), `error` (at least one element
/// was not an atom), or `ignored` (gen_server unavailable).
///
/// **One-way mutation.** Per OTP doc lines 253-257: once the allow-list is
/// non-empty, it is not possible to remove nodes from it, and any node not
/// in the list will be rejected on future connection attempts. Callers
/// should treat a non-empty `nodes` argument as a permanent restriction for
/// the peer's lifetime.
///
/// Reference: `lib/kernel/src/net_kernel.erl::allow/1` line 266;
/// spec lines 264-265; `handle_call({allow, Nodes}, ...)` lines 1212-1220.
pub fn encode_allow_call(nodes: Vec<Atom>) -> RpcEnvelope {
    RpcEnvelope {
        module: Atom::known("net_kernel"),
        function: Atom::known("allow"),
        args: list1(atom_list(nodes)),
        label: "net_kernel:allow",
    }
}

/// Encode a `net_kernel:setopts/2` envelope.
///
/// `node` is the target: a connected node-name atom, or the atom `new`
/// (`Atom::known("new")`) to apply the options to the distribution sockets
/// of all *future* connected nodes (and add them to the
/// `inet_dist_listen_options` / `inet_dist_connect_options` kernel config
/// parameters -- `net_kernel.erl` `setopts_new_1/3` lines 3031-3049).
/// `opts` is the typed inet-option list; it is encoded via
/// [`erly_dist::inet_opts::opts_to_term`] into the `{Name, Value}` tuple list that
/// `inet:setopts/2` expects.
///
/// Returns `ok`, `{error, Reason}` (`Reason` an `inet:posix()` atom,
/// `noconnection`, or `enotsup`), or `ignored` (local node not alive).
///
/// Reference: `lib/kernel/src/net_kernel.erl::setopts/2` lines 3006-3007;
/// spec lines 3001-3004; `handle_call({setopts, new, Opts}, ...)` lines
/// 1312-1313; `handle_call({setopts, Node, Opts}, ...)` lines 1315-1316.
pub fn encode_setopts_call(node: Atom, opts: &[InetOpt]) -> RpcEnvelope {
    RpcEnvelope {
        module: Atom::known("net_kernel"),
        function: Atom::known("setopts"),
        args: list2(Term::Atom(node), opts_to_term(opts)),
        label: "net_kernel:setopts",
    }
}

// ---------------------------------------------------------------------------
// Internal helpers
// ---------------------------------------------------------------------------

/// Build a one-element proper list (for `allow([Nodes])`'s single argument).
fn list1(elem: Term) -> Term {
    Term::List {
        elements: vec![elem],
        tail: Box::new(Term::Nil),
    }
}

/// Build a two-element proper list (for `set_net_ticktime`'s two arguments).
fn list2(a: Term, b: Term) -> Term {
    Term::List {
        elements: vec![a, b],
        tail: Box::new(Term::Nil),
    }
}

/// Build a proper list of `Term::Atom` from a `Vec<Atom>`.
fn atom_list(atoms: Vec<Atom>) -> Term {
    if atoms.is_empty() {
        return Term::Nil;
    }
    Term::List {
        elements: atoms.into_iter().map(Term::Atom).collect(),
        tail: Box::new(Term::Nil),
    }
}

/// Encode a non-negative `u64` as the narrowest ETF integer term that holds
/// it: `SmallInteger` (0..=255), `Integer` (fits `i32`), or `BigInt`
/// (positive, trailing-zero-trimmed little-endian digits). Infallible --
/// mirrors `erly-system-info`'s `u32_to_nonneg_integer_term` pattern, widened
/// to `u64` for the `set_net_ticktime` arguments (whose `NetTicktime` field
/// must be positive and whose `TransitionPeriod` may be zero; field-specific
/// validation belongs at the call boundary).
fn u64_to_nonneg_integer_term(n: u64) -> Term {
    if let Ok(b) = u8::try_from(n) {
        return Term::SmallInteger(b);
    }
    if let Ok(i) = i32::try_from(n) {
        return Term::Integer(i);
    }
    let mut digits = n.to_le_bytes().to_vec();
    while digits.len() > 1 && digits.last() == Some(&0) {
        digits.pop();
    }
    Term::BigInt(BigInt {
        sign: Sign::Positive,
        digits,
    })
}
