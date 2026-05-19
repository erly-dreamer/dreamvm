//! The `Item` enum: well-known keys for `erlang:port_info/2`.
//!
//! Each variant corresponds to one of the documented `Item` atoms in the
//! `erlang:port_info/2` BIF specification. The list covers all atoms
//! accepted by OTP 26+.
//!
//! Reference: `erts/preloaded/src/erlang.erl:12269-12311` and
//! `erts/doc/src/erlang_port_info.md`.

use rizer_etf::Term;
use rizer_symbols::Atom;

// ---------------------------------------------------------------------------
// Item enum
// ---------------------------------------------------------------------------

/// A single `port_info/2` query key.
///
/// Covers the full set of documented keys for OTP 26+. Each variant is
/// encoded as a bare atom on the wire. The return shape for each key is
/// documented on the variant.
///
/// Reference: `erts/preloaded/src/erlang.erl:12269-12311` and
/// `erts/doc/src/erlang_port_info.md`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Item {
    /// `connected` -- `{connected, Pid}` -- the process connected to the port.
    Connected,
    /// `id` -- `{id, Index}` -- internal port index (non_neg_integer).
    Id,
    /// `input` -- `{input, Bytes}` -- total bytes read from the port.
    Input,
    /// `links` -- `{links, [Pid]}` -- linked processes.
    Links,
    /// `locking` -- `{locking, port_level | driver_level}` -- locking granularity.
    Locking,
    /// `memory` -- `{memory, Bytes}` -- bytes allocated by the runtime for this port.
    Memory,
    /// `monitors` -- `{monitors, [{process, Pid}]}` -- monitors held by this port.
    Monitors,
    /// `monitored_by` -- `{monitored_by, [Pid]}` -- pids monitoring this port.
    MonitoredBy,
    /// `name` -- `{name, String}` -- command name set by `open_port/2`.
    Name,
    /// `os_pid` -- `{os_pid, OsPid | undefined}` -- OS process id, if any.
    OsPid,
    /// `output` -- `{output, Bytes}` -- total bytes written to the port.
    Output,
    /// `parallelism` -- `{parallelism, boolean()}` -- parallelism hint.
    Parallelism,
    /// `queue_size` -- `{queue_size, Bytes}` -- bytes in the driver queue.
    QueueSize,
    /// `registered_name` -- `{registered_name, Atom} | []` -- registered name
    /// if any; `[]` when the port has no registered name.
    RegisteredName,
}

impl Item {
    /// Encode this item as the wire atom `Term` for `port_info/2`.
    pub(crate) fn to_term(&self) -> Term {
        let s = self.as_str();
        Term::Atom(Atom::from_utf8(s.as_bytes()).expect("statically-known atom"))
    }

    /// The wire atom string for this item.
    pub fn as_str(&self) -> &'static str {
        match self {
            Item::Connected => "connected",
            Item::Id => "id",
            Item::Input => "input",
            Item::Links => "links",
            Item::Locking => "locking",
            Item::Memory => "memory",
            Item::Monitors => "monitors",
            Item::MonitoredBy => "monitored_by",
            Item::Name => "name",
            Item::OsPid => "os_pid",
            Item::Output => "output",
            Item::Parallelism => "parallelism",
            Item::QueueSize => "queue_size",
            Item::RegisteredName => "registered_name",
        }
    }
}
