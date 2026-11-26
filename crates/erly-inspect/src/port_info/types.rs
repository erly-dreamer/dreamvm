//! Typed reply shapes for the `erlang:port_info` BIF family.
//!
//! `PortInfo` holds the proplist returned by `port_info/1`. The fields
//! closely follow the OTP-documented shapes; optional fields use `Option`.
//!
//! `PortInfoItem` represents a single key's value from `port_info/2`. It is
//! returned as `Option<PortInfoItem>` at the parse level: `None` means the
//! port is dead (OTP returned `undefined`).
//!
//! `Locking` is the typed representation of the `locking` item's value.
//!
//! Reference: `erts/preloaded/src/erlang.erl:12248-12321` and
//! `erts/doc/src/erlang_port_info.md`.

use erly_symbols::{Atom, Pid};

// ---------------------------------------------------------------------------
// Locking
// ---------------------------------------------------------------------------

/// Locking granularity for a port driver.
///
/// Values from `erlang:port_info(Port, locking)`. The OTP type spec
/// (`erts/preloaded/src/erlang.erl:12284`) declares
/// `Locking :: 'false' | 'port_level' | 'driver_level'`; all three are
/// typed here. In practice the in-tree drivers emit `port_level` or
/// `driver_level`; `false` is kept for spec completeness and for
/// third-party drivers that may produce it.
///
/// Reference: `erts/doc/references/erlang.md`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Locking {
    /// `false` -- no locking. Not emitted by the in-tree drivers in
    /// practice; kept for spec completeness and for third-party drivers
    /// that may produce it.
    None,
    /// `port_level` -- port-specific locking.
    PortLevel,
    /// `driver_level` -- driver-specific locking.
    DriverLevel,
}

// ---------------------------------------------------------------------------
// PortInfo
// ---------------------------------------------------------------------------

/// Typed result of `erlang:port_info/1`.
///
/// OTP normally emits `id`, `connected`, `links`, `name`, `input`, `output`,
/// and `os_pid` (with `registered_name` included only when the port is
/// registered). Every field is wrapped in `Option` so partial replies remain
/// distinguishable from explicit empty or `undefined` values:
///
/// - `None` means the key was absent from the returned proplist.
/// - `links`: `Some(vec![])` means `{links, []}` was present; `None` means
///   `links` was omitted.
/// - `os_pid`: `Some(None)` means `{os_pid, undefined}` was present (e.g. an
///   `fd` or `spawn_fd` port); `Some(Some(n))` means `{os_pid, n}` was
///   present (e.g. a `spawn` or `spawn_executable` port); `None` means
///   `os_pid` was omitted.
///
/// Unknown keys are silently ignored for forward-compatibility with newer OTP
/// versions; duplicate recognized keys are rejected as malformed.
///
/// OTP spec: `erts/preloaded/src/erlang.erl:12248-12258`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PortInfo {
    /// `{id, non_neg_integer()}` -- internal port index.
    pub id: Option<u64>,
    /// `{connected, Pid}` -- the process connected to the port.
    pub connected: Option<Pid>,
    /// `{links, [Pid]}` -- processes linked to this port.
    ///
    /// `None` when the `links` key was absent from the proplist; `Some(vec![])`
    /// when `{links, []}` was returned.
    pub links: Option<Vec<Pid>>,
    /// `{name, String}` -- command name from `open_port/2`.
    pub name: Option<String>,
    /// `{input, non_neg_integer()}` -- bytes read from the port.
    pub input: Option<u64>,
    /// `{output, non_neg_integer()}` -- bytes written to the port.
    pub output: Option<u64>,
    /// `{registered_name, Atom}` -- registered name; absent when anonymous.
    /// OTP omits this tuple entirely from the proplist when the port has no
    /// registered name.
    pub registered_name: Option<Atom>,
    /// `{os_pid, non_neg_integer() | undefined}` -- OS-level process id.
    ///
    /// `None` when the `os_pid` key was absent from the proplist;
    /// `Some(None)` when OTP returned `{os_pid, undefined}` (non-spawned ports
    /// such as `fd` or `spawn_fd`); `Some(Some(n))` when OTP returned a
    /// non-negative integer (ports opened via `spawn` or `spawn_executable`).
    pub os_pid: Option<Option<u64>>,
}

// ---------------------------------------------------------------------------
// PortInfoItem
// ---------------------------------------------------------------------------

/// Value returned by `erlang:port_info/2` for a single item key.
///
/// The outer `Option` at the parse level indicates whether the port is alive:
/// `None` means the port is dead (OTP returned atom `undefined`).
/// When the port is alive this enum carries the decoded value for the
/// requested key.
///
/// Reference: `erts/preloaded/src/erlang.erl:12269-12311`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PortInfoItem {
    /// `{connected, Pid}` from `port_info(P, connected)`.
    Connected(Pid),
    /// `{id, non_neg_integer()}` from `port_info(P, id)`.
    Id(u64),
    /// `{input, non_neg_integer()}` from `port_info(P, input)`.
    Input(u64),
    /// `{links, [Pid]}` from `port_info(P, links)`.
    Links(Vec<Pid>),
    /// `{locking, Locking}` from `port_info(P, locking)`.
    Locking(Locking),
    /// `{memory, non_neg_integer()}` from `port_info(P, memory)`.
    Memory(u64),
    /// `{monitors, [{process, Pid}]}` from `port_info(P, monitors)`.
    Monitors(Vec<Pid>),
    /// `{monitored_by, [Pid]}` from `port_info(P, monitored_by)`.
    MonitoredBy(Vec<Pid>),
    /// `{name, String}` from `port_info(P, name)`.
    Name(String),
    /// `{os_pid, non_neg_integer() | undefined}` from `port_info(P, os_pid)`.
    /// Inner `Option` is `None` when OTP returns `{os_pid, undefined}`.
    OsPid(Option<u64>),
    /// `{output, non_neg_integer()}` from `port_info(P, output)`.
    Output(u64),
    /// `{parallelism, boolean()}` from `port_info(P, parallelism)`.
    Parallelism(bool),
    /// `{queue_size, non_neg_integer()}` from `port_info(P, queue_size)`.
    QueueSize(u64),
    /// `{registered_name, Atom} | []` from `port_info(P, registered_name)`.
    ///
    /// OTP returns `{registered_name, Atom}` when the port has a name, or
    /// the bare atom `[]` when it does not. This variant carries `None`
    /// for the unregistered case, `Some(Atom)` when named.
    RegisteredName(Option<Atom>),
}
