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
/// Values from `erlang:port_info(Port, locking)`. The OTP type spec at
/// `erts/preloaded/src/erlang.erl:12284` (and
/// `erts/preloaded/src/erts_internal.erl:269`) declares
/// `Locking :: 'false' | 'port_level' | 'driver_level'`. All three are
/// typed here. The C emitter at `erts/emulator/beam/erl_bif_info.c:3863`
/// currently only branches on the two driver-locking modes; a future
/// driver-model change or a third-party port driver could still produce
/// `false` per the spec. The spec is the contract.
///
/// Reference: `erts/doc/references/erlang.md`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Locking {
    /// `false` -- no locking. Currently unreachable from the in-tree C
    /// emitter (`erl_bif_info.c:3863`); kept for spec completeness and
    /// future-proofing against driver-model changes or third-party
    /// drivers.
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
/// OTP guarantees the following items appear in the proplist:
/// `id`, `connected`, `links`, `name`, `input`, `output`.
/// The item `registered_name` only appears if the port has a name;
/// absent in the proplist when the port is anonymous.
///
/// `os_pid` is always emitted by OTP 26-29: `ERTS_PORT_INFO_1_ITEMS`
/// (`erl_port.h:100-108`) includes `am_os_pid` unconditionally, and
/// `erts_bld_port_info` (`erl_bif_info.c:3801-3804`) always returns a
/// value. The VALUE differs: `undefined` for non-spawned ports, a
/// non-negative integer for ports opened with `spawn` or
/// `spawn_executable`.
///
/// The decoder populates each field from the proplist; unknown keys are
/// silently ignored (forward-compatibility for newer OTP versions).
///
/// OTP spec: `erts/preloaded/src/erlang.erl:12248-12258`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PortInfo {
    /// `{id, non_neg_integer()}` -- internal port index.
    pub id: Option<u64>,
    /// `{connected, Pid}` -- the process connected to the port.
    pub connected: Option<Pid>,
    /// `{links, [Pid]}` -- processes linked to this port.
    pub links: Vec<Pid>,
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
    /// OTP always emits this key in the `port_info/1` proplist (OTP 26-29).
    /// The value is `None` when OTP returned `{os_pid, undefined}` (non-spawned
    /// ports such as `fd` or `spawn_fd` ports); `Some(n)` when OTP returned a
    /// non-negative integer (ports opened via `spawn` or `spawn_executable`).
    pub os_pid: Option<u64>,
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
