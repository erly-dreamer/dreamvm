//! Typed reply shapes for the `net_kernel` BIF family.
//!
//! - [`DistState`] -- the structured reply from `net_kernel:get_state/0`.
//! - [`StartedKind`] -- the `started` field of a `DistState`.
//! - [`NameType`] -- the `name_type` field of a `DistState`.
//! - [`NameDomain`] -- the `name_domain` field of a `DistState`.
//! - [`NetTicktime`] -- the reply from `net_kernel:get_net_ticktime/0`.
//!
//! These types live in their own module so the codec (encoding.rs) and
//! decoder (decoding.rs) can both import them without a circular dependency.

use rizer_symbols::Atom;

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
    /// `Some(atom("undefined"))`, not `None`. Behavioural guarantee #4 in
    /// the scope doc.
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
