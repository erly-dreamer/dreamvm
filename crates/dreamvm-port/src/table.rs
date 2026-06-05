//! `PortTable` -- per-scheduler registry of open ports.
//!
//! At v0.3 the table is a plain `HashMap<u64, Port>` (single-scheduler;
//! no concurrent access). The key is the port's numeric `id` field from
//! `erly_symbols::Port` (`Port::id() -> u64`). This matches the shape of
//! `ProcessTable` -- a local ID space, no distribution at v0.3.
//!
//! ## Owner-exit handling
//!
//! When a process exits, `close_ports_for_owner(owner_id)` must be called.
//! The method iterates the table, collects all ports owned by the given
//! process, closes them (killing the OS child if still running), and returns
//! a list of `(ErlPort, closed_message)` pairs for the caller to deposit in
//! the owner's mailbox -- which the owner can no longer receive, but the
//! protocol requires the delivery attempt per OTP semantics.
//!
//! At v0.3 the `owner_id` is the raw `u64` numeric PID value from
//! `erly_symbols::Pid::id()`.  Keying by `u64` is simpler than carrying the
//! full `Pid` everywhere in the table and is sufficient for single-node v0.3.
//!
//! ## Message delivery
//!
//! `PortTable::drain_port_messages` collects pending messages from all open
//! ports and returns them as `(PortId, PortMessage)` pairs.  The caller
//! (scheduler) converts each to a mailbox term and delivers to the owner.

use std::collections::HashMap;

use dreamvm_error::{BifReturn, Exception};
use erly_symbols::Port as ErlPort;

use crate::port::{Port, PortConfig, PortMessage};
use crate::port_id::PortIdGenerator;

// ---------------------------------------------------------------------------
// PortTable
// ---------------------------------------------------------------------------

/// Per-scheduler registry of all open ports.
///
/// The table maps `port.id.id()` (the u64 numeric ID) to the [`Port`] struct.
/// This allows O(1) lookup by the numeric ID that is embedded in the
/// `Repr::Port(dreamvm_term::Port)` term.
///
/// At v0.3 there is one `PortTable` per scheduler (single-scheduler VM).
/// Multi-scheduler support is deferred to v0.4+ when `dreamvm-sched` grows
/// multi-pool scheduling.
pub struct PortTable {
    ports: HashMap<u64, Port>,
    id_gen: PortIdGenerator,
}

impl PortTable {
    /// Create an empty port table with a fresh ID generator.
    pub fn new() -> Self {
        Self {
            ports: HashMap::new(),
            id_gen: PortIdGenerator::local(),
        }
    }

    /// Open a new port from the given config.
    ///
    /// Issues a fresh `erly_symbols::Port` ID, spawns the OS process, and
    /// inserts the port into the table.
    ///
    /// Returns the `ErlPort` identifier on success, or an `std::io::Error`
    /// if the OS process could not be spawned.
    ///
    /// OTP: `open_port({spawn_executable, Path}, Opts)` --
    /// `erts/emulator/beam/io.c` `open_driver`.
    pub fn open_port(
        &mut self,
        config: &PortConfig,
        owner_id: u64,
        handle: &tokio::runtime::Handle,
    ) -> Result<ErlPort, std::io::Error> {
        let id = self.id_gen.next();
        let port = Port::spawn(config, id.clone(), owner_id, handle)?;
        let key = id.id();
        self.ports.insert(key, port);
        Ok(id)
    }

    /// Look up a port by its numeric ID.
    pub fn get(&self, id: u64) -> Option<&Port> {
        self.ports.get(&id)
    }

    /// Look up a port by its numeric ID (mutable).
    pub fn get_mut(&mut self, id: u64) -> Option<&mut Port> {
        self.ports.get_mut(&id)
    }

    /// Write data to a port's stdin.
    ///
    /// Returns `Ok(BifReturn::Trap(future))` in a scheduler slot (parks the
    /// caller until the write completes) or `Ok(BifReturn::Term(true_atom))`
    /// off-slot (synchronous `block_on`). Returns `Err(badarg)` if the port is
    /// not open or if the write fails (pipe broken / stdin closed).
    ///
    /// Delegates to [`Port::write`] which uses `trap_io` (chunk 5 path).
    pub fn write(&mut self, port_id: u64, data: &[u8]) -> Result<BifReturn, Exception> {
        let port = self
            .ports
            .get_mut(&port_id)
            .ok_or_else(Exception::badarg_no_interner)?;
        port.write(data)
    }

    /// Close a specific port by ID.
    ///
    /// Returns the closed port's `ErlPort` and `owner_id` so the caller can
    /// deliver `{Port, closed}` to the owner mailbox.
    ///
    /// Returns `None` if the port was not found (already closed or unknown ID).
    ///
    /// OTP: `port_close/1` -- `erl_port.c` `close_port`.
    pub fn close_port(
        &mut self,
        port_id: u64,
        handle: &tokio::runtime::Handle,
    ) -> Option<(ErlPort, u64)> {
        let mut port = self.ports.remove(&port_id)?;
        port.close(handle);
        Some((port.id, port.owner_id))
    }

    /// Close all ports owned by the given process (called on owner exit).
    ///
    /// Returns a `Vec<(ErlPort, u64)>` -- one entry per closed port with the
    /// port's canonical ID and owner ID.  The caller should deliver
    /// `{Port, closed}` to the owner's mailbox for each entry.
    ///
    /// This is the owner-EOL integration point.  The scheduler (or
    /// `ProcessTable::exit_process`) calls this method when a process exits.
    /// No modification to `dreamvm-process` is required: the hook is entirely
    /// within `dreamvm-port`.
    ///
    /// OTP: `erts/emulator/beam/io.c` -- port cleanup in `erts_exit_process`.
    pub fn close_ports_for_owner(
        &mut self,
        owner_id: u64,
        handle: &tokio::runtime::Handle,
    ) -> Vec<(ErlPort, u64)> {
        let owned: Vec<u64> = self
            .ports
            .iter()
            .filter(|(_, p)| p.owner_id == owner_id)
            .map(|(k, _)| *k)
            .collect();

        let mut closed = Vec::with_capacity(owned.len());
        for key in owned {
            if let Some(mut port) = self.ports.remove(&key) {
                port.close(handle);
                closed.push((port.id, port.owner_id));
            }
        }
        closed
    }

    /// Drain pending messages from all open ports.
    ///
    /// Returns a `Vec<(ErlPort, u64, PortMessage)>` -- each element carries
    /// the port identifier, the owner process's numeric ID, and the message.
    ///
    /// The caller (scheduler) converts each `PortMessage` to a mailbox `Term`
    /// and delivers it to the owner process.
    ///
    /// Called once per scheduler loop tick to flush buffered stdout data.
    pub fn drain_port_messages(&mut self) -> Vec<(ErlPort, u64, PortMessage)> {
        let mut out = Vec::new();
        for port in self.ports.values_mut() {
            let msgs = port.drain_messages();
            for msg in msgs {
                out.push((port.id.clone(), port.owner_id, msg));
            }
        }
        out
    }

    /// Number of currently open ports.
    pub fn len(&self) -> usize {
        self.ports.len()
    }

    /// Returns `true` if no ports are open.
    pub fn is_empty(&self) -> bool {
        self.ports.is_empty()
    }
}

impl Default for PortTable {
    fn default() -> Self {
        Self::new()
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    fn local_handle() -> tokio::runtime::Handle {
        use std::sync::OnceLock;
        static RT: OnceLock<tokio::runtime::Runtime> = OnceLock::new();
        let rt = RT.get_or_init(|| tokio::runtime::Runtime::new().expect("test tokio runtime"));
        rt.handle().clone()
    }

    fn echo_config() -> PortConfig {
        PortConfig {
            program: "/bin/echo".to_string(),
            args: vec!["hello".to_string()],
            cd: None,
            binary_mode: true,
            eof: false,
            exit_status: false,
        }
    }

    fn cat_config() -> PortConfig {
        PortConfig {
            program: "/bin/cat".to_string(),
            args: vec![],
            cd: None,
            binary_mode: true,
            eof: false,
            exit_status: false,
        }
    }

    #[test]
    fn open_and_close_port() {
        let handle = local_handle();
        let mut table = PortTable::new();
        assert!(table.is_empty());

        let port_id = table
            .open_port(&cat_config(), 1, &handle)
            .expect("open_port");
        assert_eq!(table.len(), 1);

        let result = table.close_port(port_id.id(), &handle);
        assert!(result.is_some(), "close_port must return Some");
        let (returned_id, owner) = result.unwrap();
        assert_eq!(returned_id, port_id);
        assert_eq!(owner, 1);
        assert!(table.is_empty());
    }

    #[test]
    fn close_port_unknown_id_returns_none() {
        let handle = local_handle();
        let mut table = PortTable::new();
        let result = table.close_port(9999, &handle);
        assert!(result.is_none());
    }

    #[test]
    fn close_ports_for_owner_removes_owned_ports() {
        let handle = local_handle();
        let mut table = PortTable::new();
        let _p1 = table.open_port(&cat_config(), 10, &handle).expect("open 1");
        let _p2 = table.open_port(&cat_config(), 10, &handle).expect("open 2");
        let _p3 = table.open_port(&cat_config(), 99, &handle).expect("open 3");

        assert_eq!(table.len(), 3);

        let closed = table.close_ports_for_owner(10, &handle);
        assert_eq!(closed.len(), 2, "owner 10 has 2 ports");
        assert_eq!(table.len(), 1, "owner 99 port remains");
    }

    #[test]
    fn echo_port_drains_data() {
        let handle = local_handle();
        let mut table = PortTable::new();
        let port_id = table
            .open_port(&echo_config(), 1, &handle)
            .expect("open_port");

        // Give the reader task time to receive output.
        handle.block_on(async { tokio::time::sleep(std::time::Duration::from_millis(150)).await });

        let msgs = table.drain_port_messages();
        let data_msgs: Vec<_> = msgs
            .iter()
            .filter(|(id, _, _)| *id == port_id)
            .filter(|(_, _, m)| matches!(m, PortMessage::Data(_)))
            .collect();
        assert!(
            !data_msgs.is_empty(),
            "/bin/echo must deliver at least one Data message"
        );

        table.close_port(port_id.id(), &handle);
    }
}
