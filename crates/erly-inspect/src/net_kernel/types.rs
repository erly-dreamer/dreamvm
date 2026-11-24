//! Typed reply shapes for the `net_kernel` BIF family.
//!
//! - [`NodenameOutcome`] -- the reply from `net_kernel:nodename/0`.
//! - [`AllowedNodes`] -- the reply from `net_kernel:allowed/0`.
//! - [`DistState`] -- the structured reply from `net_kernel:get_state/0`.
//! - [`StartedKind`] -- the `started` field of a `DistState`.
//! - [`NameType`] -- the `name_type` field of a `DistState`.
//! - [`NameDomain`] -- the `name_domain` field of a `DistState`.
//! - [`NetTicktime`] -- the reply from `net_kernel:get_net_ticktime/0`.
//! - [`NetTicktimeChange`] -- the reply from `net_kernel:set_net_ticktime/1,2`.
//! - [`AllowOutcome`] -- the reply from `net_kernel:allow/1`.
//! - [`SetoptsOutcome`] -- the reply from `net_kernel:setopts/2`.
//!
//! These types live in their own module so the codec (encoding.rs) and
//! decoder (decoding.rs) can both import them without a circular dependency.

use erly_symbols::Atom;

// ---------------------------------------------------------------------------
// NodenameOutcome
// ---------------------------------------------------------------------------

/// The reply from `net_kernel:nodename/0`.
///
/// OTP's `nodename/0` calls `request(nodename)`, which in turn calls
/// `gen_server:call(net_kernel, nodename, infinity)`. When the gen_server
/// is unavailable (crashed or restarting under `net_sup`) and the node uses
/// a static name, `retry_request_maybe/1` returns the bare atom `ignored`
/// (`net_kernel.erl` lines 760-771). This passes through `request/1` and
/// becomes the reply to `nodename/0`.
///
/// The wire ambiguity mirrors OTP's own behavior: a real Erlang node
/// literally named `ignored` is indistinguishable from the sentinel at this
/// layer, and OTP itself collapses both cases. Callers that need to
/// distinguish should treat `NodenameOutcome::Ignored` as a transient
/// condition and retry.
///
/// Reference: `lib/kernel/src/net_kernel.erl`:
/// - `nodename/0` line 282
/// - `request/1` lines 745-758
/// - `retry_request_maybe/1` lines 760-771
/// - `handle_call(nodename, ...)` lines 1242-1243
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NodenameOutcome {
    /// The peer returned a node name atom.
    Named(Atom),
    /// The `net_kernel` gen_server was unavailable; `request/1` fell through
    /// to `retry_request_maybe/1`, which returned the atom `ignored` for
    /// static-name nodes.
    Ignored,
}

// ---------------------------------------------------------------------------
// AllowedNodes
// ---------------------------------------------------------------------------

/// The reply from `net_kernel:allowed/0`.
///
/// OTP's `allowed/0` calls `request(allowed)`, which calls
/// `gen_server:call(net_kernel, allowed, infinity)`. The handler returns
/// `{ok, State#state.allowed}` where `Allowed` is the allowed-nodes list
/// (`net_kernel.erl` lines 1222-1223). When the list is empty, any node
/// with the matching cookie may connect.
///
/// When the gen_server is unavailable and the node uses a static name,
/// `retry_request_maybe/1` returns the bare atom `ignored`
/// (`net_kernel.erl` lines 760-771), which passes through `request/1`
/// and `allowed/0` without mapping to `{ok, []}`.
///
/// OTP spec (`net_kernel.erl` lines 274-275):
/// `-spec allowed() -> {ok, Nodes} | ignored when Nodes :: [node()].`
///
/// Reference: `lib/kernel/src/net_kernel.erl`:
/// - `allowed/0` line 276
/// - spec lines 274-275
/// - `handle_call(allowed, ...)` lines 1222-1223
/// - `request/1` lines 745-758
/// - `retry_request_maybe/1` lines 760-771
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AllowedNodes {
    /// The allowed list is empty: any node with the matching cookie may connect.
    ///
    /// Per OTP doc: "If empty list is returned, it means that any node
    /// using the same cookie will be able to connect."
    /// (`net_kernel.erl` lines 270-271).
    Open,
    /// An explicit allow-list is set; only these nodes may connect.
    Restricted(Vec<Atom>),
    /// The `net_kernel` gen_server was unavailable; `request/1` fell through
    /// to `retry_request_maybe/1`, which returned the atom `ignored` for
    /// static-name nodes.
    Ignored,
}

// ---------------------------------------------------------------------------
// DistState
// ---------------------------------------------------------------------------

/// The structured reply from `net_kernel:get_state/0`.
///
/// OTP returns a map `#{started => ..., name => ..., name_type => ...,
/// name_domain => ...}` when distribution is running (OTP-25.0+, per
/// `net_kernel.erl` lines 324-343). When distribution is fully off the
/// map contains only `#{started => no}` and the other keys are absent.
///
/// Reference: `lib/kernel/src/net_kernel.erl`, spec lines 324-327,
/// handler lines 1322-1343.
#[derive(Debug, Clone, PartialEq)]
pub struct DistState {
    /// Whether distribution was started and how.
    pub started: StartedKind,
    /// The current node name, when distribution is running.
    ///
    /// `None` only when `started = No` (the key is absent from the reply
    /// map). When `name_type = Dynamic` and no peer has assigned a name
    /// yet, OTP puts the atom `undefined` in the map; this surfaces as
    /// `Some(atom("undefined"))`, not `None`.
    pub name: Option<Atom>,
    /// Whether the node name is static or dynamic.
    ///
    /// `None` when `started = No`.
    pub name_type: Option<NameType>,
    /// Whether the distribution uses short or long names.
    ///
    /// `None` when `started = No`.
    pub name_domain: Option<NameDomain>,
}

// ---------------------------------------------------------------------------
// StartedKind
// ---------------------------------------------------------------------------

/// The `started` field in a `get_state` reply map.
///
/// Reference: `lib/kernel/src/net_kernel.erl` spec lines 324-325;
/// `handle_call(get_state, ...)` lines 1323-1343:
/// - `net_sup` supervisor -> `static`
/// - any other supervisor atom -> `dynamic`
/// - `net_kernel` not started -> `no`
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StartedKind {
    /// Distribution started with `-name` or `-sname` command-line flags.
    /// The `supervisor` field of the net_kernel gen_server state is
    /// `net_sup` (`net_kernel.erl` lines 1323-1325).
    Static,
    /// Distribution started dynamically via `net_kernel:start/1,2`.
    /// The `supervisor` field is some other atom (`net_kernel.erl`
    /// lines 1325-1326).
    Dynamic,
    /// Distribution is not running (`net_kernel.erl` lines 329-333;
    /// the `get_state/0` call short-circuits before reaching the
    /// gen_server and returns `#{started => no}`).
    No,
}

// ---------------------------------------------------------------------------
// NameType
// ---------------------------------------------------------------------------

/// The `name_type` field in a `get_state` reply map.
///
/// Reference: `lib/kernel/src/net_kernel.erl`, `handle_call(get_state, ...)`
/// lines 1327-1334:
/// - `erts_internal:dynamic_node_name()` returns `false` -> `static`
/// - returns `true` -> `dynamic`
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NameType {
    /// The node has a static node name set at startup.
    Static,
    /// The distribution was started in dynamic node name mode; the
    /// final name is assigned by the first connecting peer.
    Dynamic,
}

// ---------------------------------------------------------------------------
// NameDomain
// ---------------------------------------------------------------------------

/// The `name_domain` field in a `get_state` reply map.
///
/// Reference: `lib/kernel/src/net_kernel.erl`, `handle_call(get_state, ...)`
/// lines 1335-1338:
/// - `get(longnames)` returns `true` -> `longnames`
/// - returns `false` -> `shortnames`
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NameDomain {
    /// Node names use a short host portion (started with `-sname`).
    Shortnames,
    /// Node names use a fully-qualified host portion (started with `-name`).
    Longnames,
}

// ---------------------------------------------------------------------------
// NetTicktime
// ---------------------------------------------------------------------------

/// The reply from `net_kernel:get_net_ticktime/0`.
///
/// The OTP function returns one of three forms (already in seconds, since
/// the conversion from internal milliseconds happens inside `get_net_ticktime/0`
/// on the remote node via `ticktime_res/1` -- `net_kernel.erl` lines 465-466,
/// 680-682):
///
/// - `pos_integer()` -- the current net tick time in seconds.
/// - `{ongoing_change_to, pos_integer()}` -- a `set_net_ticktime` is in
///   progress; the value is the target tick time in seconds.
/// - `ignored` -- distribution is not running on the queried node.
///
/// Reference: `lib/kernel/src/net_kernel.erl`, spec lines 462-464,
/// `handle_call(ticktime, ...)` lines 1256-1259.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NetTicktime {
    /// Net tick time is stable at this many seconds.
    Seconds(u64),
    /// A `net_kernel:set_net_ticktime/1,2` is in progress; target is
    /// this many seconds.
    ChangingTo(u64),
    /// Distribution is not running on the remote node; the BIF returns
    /// the atom `ignored`.
    Ignored,
}

// ---------------------------------------------------------------------------
// NetTicktimeChange
// ---------------------------------------------------------------------------

/// The reply from `net_kernel:set_net_ticktime/1,2`.
///
/// OTP's `handle_call({new_ticktime, T, TP}, ...)` (`net_kernel.erl` lines
/// 1261-1312) returns one of three documented forms; `request/1` can also
/// fall through to `retry_request_maybe/1` and return the bare atom
/// `ignored`, same sentinel path as `nodename/0` and `allowed/0`
/// (`ticktime_res/1` passes any atom through unchanged -- `net_kernel.erl`
/// line 682).
///
/// Reference: `lib/kernel/src/net_kernel.erl`:
/// - `set_net_ticktime/1,2` lines 434-445; spec lines 427-433, 438-443
/// - `handle_call({new_ticktime,...})` lines 1261-1312
/// - `ticktime_res/1` lines 680-682
/// - `request/1` lines 745-758; `retry_request_maybe/1` lines 760-771
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NetTicktimeChange {
    /// The requested tick time already matches the current value; no
    /// change was made (`net_kernel.erl` lines 1261-1263).
    Unchanged,
    /// A transition to the new tick time has begun
    /// (`net_kernel.erl` lines 1264-1300).
    ChangeInitiated,
    /// A change is already in progress; this request was ignored and the
    /// in-progress target tick time (in seconds) is returned
    /// (`net_kernel.erl` lines 1306-1311). Note the *requested* value in
    /// this call is discarded by OTP -- the reply reflects the change
    /// already underway, not the newly requested target.
    OngoingChangeTo(u64),
    /// The `net_kernel` gen_server was unavailable; `request/1` fell
    /// through to `retry_request_maybe/1`, which returned the atom
    /// `ignored` for static-name nodes.
    Ignored,
}

// ---------------------------------------------------------------------------
// AllowOutcome
// ---------------------------------------------------------------------------

/// The reply from `net_kernel:allow/1`.
///
/// OTP's `handle_call({allow, Nodes}, ...)` (`net_kernel.erl` lines
/// 1212-1220) checks `all_atoms(Nodes)`: `ok` on success (the allow-list is
/// extended, or unchanged if `Nodes` is `[]` -- "\[p\]assing `Nodes` as an
/// empty list has never any affect at all", doc lines 259), `error` if any
/// element is not an atom. `request/1` can also fall through to
/// `retry_request_maybe/1` and return the bare atom `ignored`, same
/// sentinel path as `nodename/0` and `allowed/0`.
///
/// Reference: `lib/kernel/src/net_kernel.erl`:
/// - `allow/1` line 266; spec lines 264-265
/// - `handle_call({allow, Nodes}, ...)` lines 1212-1220
/// - `request/1` lines 745-758; `retry_request_maybe/1` lines 760-771
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AllowOutcome {
    /// `Nodes` were all atoms; the allow-list was extended (or left
    /// unchanged when `Nodes` was empty or already fully present).
    Allowed,
    /// At least one element of `Nodes` was not an atom; no change was made.
    Rejected,
    /// The `net_kernel` gen_server was unavailable; `request/1` fell
    /// through to `retry_request_maybe/1`, which returned the atom
    /// `ignored` for static-name nodes.
    Ignored,
}

// ---------------------------------------------------------------------------
// SetoptsOutcome
// ---------------------------------------------------------------------------

/// The reply from `net_kernel:setopts/2`.
///
/// OTP's `setopts(Node, Opts)` routes through `handle_call({setopts, new,
/// Opts}, ...)` -> `setopts_new/3` when `Node` is the atom `new`, or
/// `handle_call({setopts, Node, Opts}, ...)` -> `opts_node(setopts, ...)`
/// for a connected node atom. The documented return is
/// `ok | {error, Reason} | ignored` (spec `net_kernel.erl` lines
/// 3001-3004):
///
/// - `ok` -- the options were applied. For `new`, this is returned once all
///   listen sockets and pending connections accept the options
///   (`setopts_new/3` / `setopts_new_1/3` aggregate the per-owner replies
///   and reply `ok` when the last one lands -- `net_kernel.erl` lines
///   3009-3084, `handle_async_response/4` lines 2968-2980). For a connected
///   node it is the pass-through of `inet:setopts/2`'s `ok`.
/// - `{error, Reason}` -- `Reason` is an `inet:posix()` atom,
///   `noconnection` (the node was not connected -- `opts_node/5` lines
///   3113-3128), or `enotsup` (a listen-socket module lacked `setopts` --
///   `setopts_on_listen/2` lines 3021-3030).
/// - `ignored` -- the local node is not alive; `request/1` fell through to
///   `retry_request_maybe/1` (`net_kernel.erl` lines 745-771).
///
/// Reference: `lib/kernel/src/net_kernel.erl`:
/// - `setopts/2` lines 3001-3007; spec lines 3001-3004
/// - `handle_call({setopts, new, Opts}, ...)` lines 1312-1313
/// - `handle_call({setopts, Node, Opts}, ...)` lines 1315-1316
/// - `setopts_new/3` lines 3009-3019; `setopts_new_1/3` lines 3031-3084
/// - `opts_node/5` lines 3113-3128
/// - `handle_async_response/4` lines 2953-2980
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SetoptsOutcome {
    /// The options were applied successfully (`ok`).
    Ok,
    /// The peer returned `{error, Reason}`. `Reason` is an `inet:posix()`
    /// atom, `noconnection` (`Node` was not a connected node), or `enotsup`
    /// (a listen-socket module did not implement `setopts`). The atom is
    /// preserved so callers can distinguish the cases.
    Error(Atom),
    /// The local node is not alive; `request/1` fell through to
    /// `retry_request_maybe/1`, which returned the atom `ignored` for
    /// static-name nodes.
    Ignored,
}
