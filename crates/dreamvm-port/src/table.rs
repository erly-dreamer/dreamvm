//! `PortTable`: per-scheduler registry of open ports.
//!
//! The table is a plain scheduler-owned `HashMap<u64, Port>` with no concurrent
//! access. The key is a compact numeric ID derived only after a [`DreamPort`]
//! has been validated against this table's [`VmIdentityDomain`]. Retained port,
//! owner, and monitor identities remain DREAM wrappers so they preserve their
//! VM provenance across distribution activation.
//!
//! ## Owner-exit handling
//!
//! When a process exits, `close_ports_for_owner(owner, handle, reason)` must be
//! called.
//! The method iterates the table, collects all ports owned by the given
//! process, closes their port-side streams, and returns the affected port and
//! owner identities so the scheduler can finish the protocol cleanup.
//!
//! The port owner is stored as a [`DreamPid`]. Its canonical BEAM projection
//! still comes from `erly-symbols`, but the retained wrapper carries the
//! authority needed for local routing and follows the VM's wire identity.
//!
//! ## Message delivery
//!
//! `PortTable::drain_port_messages` collects pending messages from all open
//! ports and returns them as `(DreamPort, DreamPid, PortMessage)` triples. The
//! caller (scheduler) converts each to a mailbox term and delivers to the owner.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use dreamvm_error::{Exception, NativeOutcome};
use dreamvm_resources::env_store::EnvStore;
use dreamvm_resources::io_accounting::IoAccounting;
use tokio::sync::Notify;

#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_term::OwnedTerm;
use dreamvm_term::{
    AtomIndex, OffHeapTerm, Pid as DreamPid, Port as DreamPort, Ref as DreamRef, Term,
    VmIdentityDomain,
};

use crate::ip_tracer::IpTracerPort;
use crate::port::{Port, PortConfig, PortDeliverySignals, PortMessage, PortWrite};
use crate::port_id::PortIdGenerator;
use crate::ram_file::RamFilePort;

/// A port-table operation received an identity without authority in this VM.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PortIdentityError {
    /// A process identity was External or belonged to another VM domain.
    NonLocalPid,
    /// A port identity was External or belonged to another VM domain.
    NonLocalPort,
    /// A reference was External or belonged to another VM domain.
    NonLocalRef,
}

impl fmt::Display for PortIdentityError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let identity = match self {
            Self::NonLocalPid => "pid",
            Self::NonLocalPort => "port",
            Self::NonLocalRef => "reference",
        };
        write!(f, "{identity} is not owned by this VM")
    }
}

impl std::error::Error for PortIdentityError {}

/// Current metadata shared by the public port-info and ownership operations.
#[derive(Clone, Debug)]
pub struct PortInfoSnapshot {
    /// VM-owned port identity.
    pub id: DreamPort,
    /// Process currently connected to the port.
    pub owner: DreamPid,
    /// Whether that owner is still linked to the port.
    ///
    /// `open_port` links them; `erlang:unlink(Port)` drops the link, and
    /// `port_info(Port, links)` then answers `[]` as OTP's does.
    pub owner_linked: bool,
    /// Driver or spawned-command name.
    pub name: String,
    /// Bytes delivered from the port to BEAM.
    pub input_bytes: u64,
    /// Bytes delivered from BEAM to the port.
    pub output_bytes: u64,
    /// Bytes waiting in the port's output queue.
    pub queue_bytes: u64,
    /// Child OS pid for spawned ports.
    pub os_pid: Option<u32>,
}

// ---------------------------------------------------------------------------
// PortTable
// ---------------------------------------------------------------------------

enum PortWriteData<'a> {
    Borrowed(&'a [u8]),
    Owned(Vec<u8>),
}

impl PortWriteData<'_> {
    fn as_slice(&self) -> &[u8] {
        match self {
            Self::Borrowed(data) => data,
            Self::Owned(data) => data,
        }
    }
}

/// Per-scheduler registry of all open ports.
///
/// The table maps each validated local port's compact numeric ID to the
/// [`Port`] struct. This allows O(1) lookup while retained identities keep
/// their DREAM wrapper provenance.
///
/// Each scheduler owns one table. Their [`PortIdGenerator`] clones share a
/// node-wide atomic sequence, keeping identities unique across the VM without
/// making port operations contend on a shared table.
///
/// ## Port-data wakeup notify
///
/// `data_notify` is a `tokio::sync::Notify` shared with every reader task
/// spawned by this table.  A reader task fires `notify_one()` after each
/// successful channel send. The scheduler's `park_until_next_timer` awaits
/// it (via `select!`) so the thread wakes immediately when port data arrives
/// rather than sleeping until the next timer deadline.
pub struct PortTable {
    /// VM identity shared with Store-backed scheduler siblings.
    identity_domain: VmIdentityDomain,
    /// Environment inherited by children spawned from this VM.
    environment: Arc<EnvStore>,
    /// VM-owned aggregate used by `statistics(io)`.
    io_accounting: Arc<IoAccounting>,
    ports: HashMap<u64, Port>,
    /// IP-tracer ports keyed by numeric port ID.
    ///
    /// These are `dbg:trace_port(ip, ...)` tracer ports: a process traced with
    /// `erlang:trace(Pid, true, [{tracer, Port}])` where `Port` is an
    /// IP-tracer routes its trace events here, where each is `term_to_binary`-
    /// framed (the OTP IP-tracer wire format) and written to the remote
    /// `dbg:trace_client(ip, ...)` socket. Held in a separate map from OS
    /// `Port`s because they have no child process or stdout reader: they are
    /// pure trace-event sinks.
    ///
    /// OTP: the IP tracer is an entry in the same port table as spawn ports;
    /// DREAM separates the two backing maps but shares the `PortIdGenerator`
    /// so the ID spaces do not collide.
    ip_tracers: HashMap<u64, (IpTracerPort, DreamPort, DreamPid, String)>,
    /// In-VM `ram_file_drv` ports keyed by numeric port ID.
    ///
    /// These back `file:open(Bin, [ram, ...])` and
    /// `erl_tar:extract({binary, _}, ...)`. Like IP tracers they have no child
    /// process; each holds an in-memory byte buffer driven by the binary
    /// `ram_file_drv` command protocol. `port_command/2` runs the command
    /// synchronously and queues a reply, which [`Self::drain_port_messages`]
    /// delivers to the owner as `{Port, {data, Reply}}`. Stored alongside the
    /// owner's [`DreamPort`] / [`DreamPid`] wrappers for drain and owner-exit
    /// cleanup.
    ///
    /// OTP: `ram_file_drv` is a linked-in driver in the same port table as
    /// spawn ports; DREAM separates the backing maps but shares the
    /// `PortIdGenerator` so the ID spaces do not collide.
    ram_files: HashMap<u64, (RamFilePort, DreamPort, DreamPid)>,
    /// Per-port opaque data slot (`erlang:port_set_data/2` /
    /// `erlang:port_get_data/1`).
    ///
    /// OTP gives every port one opaque term slot, initialised to `undefined`
    /// (`erts_init_port_data`). `inet_db` uses it to stamp a socket port with
    /// its inet module (`register_socket/2` / `lookup_socket/1`). DREAM stores
    /// the term off-heap (`OffHeapTerm`) so it outlives the setting process's
    /// heap and GC, exactly as `persistent_term` does; a key absent from this
    /// map means the port has its default `undefined` data. The map is keyed by
    /// the same numeric port ID as `ports` / `ip_tracers` / `ram_files`, and
    /// entries are dropped when the port is removed.
    ///
    /// OTP source: `erts_init_port_data` (init), `port_set_data_2`,
    /// `port_get_data_1`.
    port_data: HashMap<u64, OffHeapTerm>,

    /// Port keys whose owner has dropped the open-time link
    /// (`erlang:unlink(Port)`).
    ///
    /// Absence means linked: `open_port` links the owner to the port
    /// atomically (`erts/emulator/beam/erl_bif_port.c` lines 92-100 create both
    /// halves), so every port starts linked and only `unlink/1` can change
    /// that. The mark is keyed rather than stored on [`Port`] so that
    /// `ram_file` and IP-tracer ports -- which are not `Port` values -- answer
    /// the same question the same way.
    ///
    /// Every removal path that drops `port_data` drops this too, so a mark can
    /// never outlive the port it names.
    owner_unlinked: HashSet<u64>,
    id_gen: PortIdGenerator,
    /// Pending owner-delivery messages across OS and linked-in ports.
    ///
    /// Reader tasks increment this after queueing an OS-port message; ram-file
    /// commands increment it when they queue a reply. The scheduler slot uses a
    /// relaxed read as the default-empty fast gate before it scans port maps.
    pending_messages: Arc<AtomicUsize>,
    /// Shared wakeup notifier fired by port reader tasks on every data arrival.
    ///
    /// Exposed via [`Self::data_notify`] so the scheduler can await it when
    /// parked with no runnable processes but open ports exist.
    data_notify: Arc<Notify>,
    /// Maximum number of simultaneously open ports (`+Q`).
    ///
    /// OTP mirrors `sys_max_files()` (the process's `RLIMIT_NOFILE`, i.e.
    /// `ulimit -n`) when that exceeds `ERTS_DEFAULT_MAX_PORTS (1<<16 =
    /// 65536)`: `erts_init_io` starts at `ERTS_DEFAULT_MAX_PORTS` and raises to
    /// `sys_max_files()` when `port_tab_size_ignore_files` is false (the no-`+Q`
    /// default). On Linux with `ulimit -n = 524288`, OTP probes at 524288, so
    /// `DEFAULT_MAX_PORTS` mirrors that value.
    ///
    /// `system_info(port_limit)` reads this field directly, and the BEAM-facing
    /// open path consults [`Self::at_port_limit`] before opening, so `+Q`
    /// wiring, reporting, and the `system_limit` cap share a single source of
    /// truth.
    max_ports: u32,
    /// Busy-port suspend events pending delivery to `system_monitor`.
    ///
    /// Each entry is `(SusPid, Port)`: a process that called `port_command/2`
    /// on an already-busy port and therefore suspended. The scheduler drains
    /// this via [`Self::take_busy_suspends`] once per slot and, when
    /// `system_monitor` has the `busy_port` flag set, delivers
    /// `{monitor, SusPid, busy_port, Port}` to the monitor process.
    ///
    /// Recorded at the `port_command` chokepoint rather than inside the write
    /// future so the suspending pid is the running process
    /// (`async_bif::current_pid()` is valid on the scheduler thread, not on the
    /// tokio reactor thread the future runs on).
    ///
    /// OTP: `erts_suspend` fires `monitor_busy_port(c_p, prt->common.id)` at the
    /// suspend point; DREAM records the event here and emits the monitor
    /// message from the scheduler where the monitoring resident lives.
    busy_suspends: Vec<(DreamPid, DreamPort)>,
    /// Processes monitoring each port (`erlang:monitor(port, PortOrName)`),
    /// keyed by the port's numeric id. The target half of a port monitor; the
    /// origin half lives on the monitoring process
    /// (`dreamvm_process::ProcessRareState::port_monitors_out`).
    ///
    /// Drives `port_info(P, monitored_by)` (the observer pids) and the
    /// port-death DOWN: each port-removal path drains this set and hands the
    /// entries back so the caller delivers `{'DOWN', Ref, port, Object, Reason}`
    /// to every observer. Keyed by numeric id (not stored on the per-type port
    /// structs) so spawn, ram_file, and IP-tracer ports share one uniform set.
    ///
    /// OTP: the port's monitor tree (`ERTS_P_LT_MONITORS`), walked by
    /// `erts_bld_port_info` for `monitored_by` and by `terminate_port` to fire
    /// the DOWNs.
    monitored_by: HashMap<u64, Vec<PortMonitor>>,
    /// `port` monitor DOWNs produced this slot by a terminating monitored port,
    /// pending delivery to their observers.
    ///
    /// Every port-removal path ([`Self::close_port`], [`Self::remove_port`],
    /// [`Self::close_ports_for_owner`]) drains the dying port's
    /// [`Self::monitored_by`] set into this queue, tagging each entry with the
    /// death reason that path carries. The scheduler drains it via
    /// [`Self::take_monitor_downs`] and delivers
    /// `{'DOWN', Ref, port, Object, Reason}` to each observer: the single
    /// delivery site for all three death modes, mirroring the
    /// [`Self::busy_suspends`] hand-off.
    ///
    /// [`Self::discard_pending_monitor_down`] scavenges this queue for
    /// `demonitor(Ref, [flush])`: a DOWN that has been dequeued from
    /// [`Self::monitored_by`] but not yet delivered is neither in the observer's
    /// mailbox nor in the monitor set, so a flush that swept only those two
    /// would let a spurious DOWN land afterwards.
    pending_monitor_downs: Vec<PortMonitorDown>,
}

/// The DOWN object of a `port` monitor: what appears in the fourth position of
/// `{'DOWN', Ref, port, Object, Reason}`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PortDownObject {
    /// A by-handle monitor: the object is the port itself.
    Handle(DreamPort),
    /// A by-name monitor: the object is `{Name, node()}`, not the bare port
    /// (mirroring a by-name process monitor). The node is the local node,
    /// supplied by the delivery site when it builds the term.
    Name(AtomIndex),
}

/// A pending `port` monitor DOWN queued when a monitored port terminates,
/// drained by the scheduler and delivered to `observer` as
/// `{'DOWN', mref, port, object, reason}`.
#[derive(Debug, Clone)]
#[cfg_attr(not(feature = "term-heap-kernel-migration"), derive(PartialEq, Eq))]
pub struct PortMonitorDown {
    /// The monitoring process to notify.
    pub observer: DreamPid,
    /// The monitor reference (the DOWN's `Ref`).
    pub mref: DreamRef,
    /// The DOWN object (port handle, or `{Name, Node}` for a by-name monitor).
    pub object: PortDownObject,
    /// The DOWN reason: `normal` for `port_close/1` and natural child EOF, and
    /// the owner's own exit reason when the port dies with its owner.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub reason: OffHeapTerm,
    /// Immutable reason retained independently of the exiting owner's heap.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub reason: OwnedTerm,
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
type RetainedPortMonitorReason = OffHeapTerm;
#[cfg(feature = "term-heap-kernel-migration")]
type RetainedPortMonitorReason = OwnedTerm;

/// One process's monitor of a port: the target half of an
/// `erlang:monitor(port, PortOrName)`, stored in the `PortTable`'s
/// `monitored_by` set under the port's numeric id.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PortMonitor {
    /// The monitor reference issued at `monitor/2` time (the DOWN's `Ref`).
    pub mref: DreamRef,
    /// The monitoring process (an entry of `port_info(monitored_by)`; the DOWN
    /// recipient).
    pub observer: DreamPid,
    /// `Some(Name)` when the monitor was created by a registered port name: the
    /// DOWN object is then `{Name, node()}` rather than the port handle
    /// (mirroring a by-name process monitor). The node is always the local node,
    /// supplied when the DOWN term is built. `None` for a by-handle monitor.
    pub name: Option<AtomIndex>,
}

/// A plain-data snapshot of one open port for the crash dump.
///
/// Mirrors the fields OTP's `dump_port` writes to a `=port:<Id>` block that
/// DREAM can report: the port id, its table slot, the connected (owner) pid,
/// the driver / program name it controls, its binary mode, and the I/O byte
/// counters. Identity fields are pre-formatted to their display strings so the
/// consumer (`dreamvm-logging`) need not depend on the port term types.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PortSnapshot {
    /// The port id in BEAM display form, `#Port<node.id>`.
    pub id: String,
    /// The port's numeric id (DREAM's port-table key; the analogue of OTP's
    /// `internal_port_index` "Slot").
    pub slot: u64,
    /// The owning process pid, display form `<n.n.n>` (OTP "Connected").
    pub connected_pid: String,
    /// The driver / program name the port controls (OTP
    /// `Port controls <desc>: <name>`).
    pub name: String,
    /// Whether the port delivers binary payloads (erly `BINARY_IO`).
    pub binary_mode: bool,
    /// Bytes delivered up to Erlang (OTP "Input"); `None` for driver ports that
    /// keep no byte counter.
    pub input_bytes: Option<u64>,
    /// Bytes written to the port (OTP "Output"); `None` for counter-less ports.
    pub output_bytes: Option<u64>,
    /// Bytes queued but not yet flushed (OTP "Queue"); `None` when not tracked.
    pub queue_bytes: Option<u64>,
}

impl PortTable {
    /// The default port limit: matches OTP's `sys_max_files()` baseline on
    /// Linux with `ulimit -n = 524288`.
    ///
    /// OTP source: `ERTS_DEFAULT_MAX_PORTS` (`1<<16 = 65536`), raised to
    /// `sys_max_files()` in `erts_init_io` when no `+Q` flag is given.
    ///
    /// OTP probe (29.0.5, `ulimit -n` = 524288):
    ///   `erlang:system_info(port_limit)` -> `524288`.
    pub const DEFAULT_MAX_PORTS: u32 = 524_288;

    /// Create an empty port table in the owning VM's identity domain.
    pub fn new(identity_domain: VmIdentityDomain) -> Self {
        Self::with_vm_resources(
            Arc::new(IoAccounting::new()),
            Arc::new(EnvStore::from_host()),
            identity_domain,
        )
    }

    /// Create an empty port table with its owning VM's resource handles.
    pub fn with_vm_resources(
        io_accounting: Arc<IoAccounting>,
        environment: Arc<EnvStore>,
        identity_domain: VmIdentityDomain,
    ) -> Self {
        Self::with_vm_resources_and_id_generator(
            io_accounting,
            environment,
            PortIdGenerator::new(),
            identity_domain,
        )
    }

    /// Create an empty port table using a VM's shared identity and port-ID sequence.
    pub fn with_vm_resources_and_id_generator(
        io_accounting: Arc<IoAccounting>,
        environment: Arc<EnvStore>,
        id_gen: PortIdGenerator,
        identity_domain: VmIdentityDomain,
    ) -> Self {
        Self {
            identity_domain,
            environment,
            io_accounting,
            ports: HashMap::new(),
            ip_tracers: HashMap::new(),
            ram_files: HashMap::new(),
            port_data: HashMap::new(),
            owner_unlinked: HashSet::new(),
            id_gen,
            pending_messages: Arc::new(AtomicUsize::new(0)),
            data_notify: Arc::new(Notify::new()),
            max_ports: Self::DEFAULT_MAX_PORTS,
            busy_suspends: Vec::new(),
            monitored_by: HashMap::new(),
            pending_monitor_downs: Vec::new(),
        }
    }

    /// Return the VM identity shared with this table's runtime siblings.
    #[doc(hidden)]
    #[must_use]
    pub fn identity_domain(&self) -> &VmIdentityDomain {
        &self.identity_domain
    }

    fn require_local_pid(&self, pid: &DreamPid) -> Result<(), PortIdentityError> {
        pid.local_parts(&self.identity_domain)
            .ok_or(PortIdentityError::NonLocalPid)?;
        Ok(())
    }

    fn require_local_port(&self, port: &DreamPort) -> Result<u64, PortIdentityError> {
        port.local_parts(&self.identity_domain)
            .ok_or(PortIdentityError::NonLocalPort)
    }

    fn require_local_ref(&self, reference: &DreamRef) -> Result<(), PortIdentityError> {
        reference
            .local_parts(&self.identity_domain)
            .ok_or(PortIdentityError::NonLocalRef)?;
        Ok(())
    }

    fn invalid_owner(error: PortIdentityError) -> std::io::Error {
        std::io::Error::new(std::io::ErrorKind::InvalidInput, error)
    }

    /// Clone the node-wide port-ID sequence used by this table.
    pub fn id_generator(&self) -> PortIdGenerator {
        self.id_gen.clone()
    }

    /// Drain the pending busy-port suspend events.
    ///
    /// Returns `(SusPid, Port)` pairs, one per `port_command/2` sender that
    /// suspended on a busy port since the last drain, and clears the queue.
    /// The scheduler calls this once per slot and, when `system_monitor` has the
    /// `busy_port` flag, delivers `{monitor, SusPid, busy_port, Port}` to the
    /// monitor process.
    ///
    /// OTP: `monitor_busy_port`.
    pub fn take_busy_suspends(&mut self) -> Vec<(DreamPid, DreamPort)> {
        std::mem::take(&mut self.busy_suspends)
    }

    /// The configured port limit (reported by `system_info(port_limit)`).
    pub fn max_ports(&self) -> u32 {
        self.max_ports
    }

    /// Snapshot every occupied port slot for the crash dump (`=port:<Id>`).
    ///
    /// Covers all port kinds:
    /// - OS spawn / `fd` ports (`self.ports`): full fidelity: owner, program
    ///   name, binary mode, and the live `Input`/`Output`/`Queue` byte
    ///   counters.
    /// - In-VM `ram_file_drv` ports (`self.ram_files`): id + owner + the
    ///   `ram_file_drv` driver name. These hold an in-memory buffer, not a
    ///   host stream, so they keep no `Input`/`Output`/`Queue` byte counters;
    ///   those fields are `None` rather than a fabricated zero.
    ///
    /// - IP-tracer ports (`self.ip_tracers`): id + owner + driver name. They
    ///   retain the owner assigned by `open_port/2`, just like OTP driver ports.
    ///
    /// Read-only over the in-memory maps; safe to call from the fault path.
    pub fn port_snapshot(&self) -> Vec<PortSnapshot> {
        use std::sync::atomic::Ordering::Relaxed;

        let mut out = Vec::with_capacity(self.occupied_slots());

        for (slot, port) in &self.ports {
            out.push(PortSnapshot {
                id: port.id.to_string(),
                slot: *slot,
                connected_pid: port.owner_pid.to_string(),
                name: port.name.clone(),
                binary_mode: port.binary_mode,
                input_bytes: Some(port.bytes_in.load(Relaxed)),
                output_bytes: Some(port.bytes_out.load(Relaxed)),
                queue_bytes: Some(port.out_queue_bytes.load(Relaxed)),
            });
        }

        for (slot, (_ram, id, owner)) in &self.ram_files {
            out.push(PortSnapshot {
                id: id.to_string(),
                slot: *slot,
                connected_pid: owner.to_string(),
                // OTP: `ram_file_drv` is a linked-in driver; the port controls
                // that driver, not an external process.
                name: "ram_file_drv".to_string(),
                // ram_file replies are byte lists or binaries per the caller's
                // open mode; the port itself has no fixed binary flag, so it is
                // reported as a non-binary linked-in driver port.
                binary_mode: false,
                input_bytes: None,
                output_bytes: None,
                queue_bytes: None,
            });
        }

        for (slot, (_tracer, id, owner, name)) in &self.ip_tracers {
            out.push(PortSnapshot {
                id: id.to_string(),
                slot: *slot,
                connected_pid: owner.to_string(),
                name: name.clone(),
                binary_mode: true,
                input_bytes: None,
                output_bytes: None,
                queue_bytes: None,
            });
        }

        out
    }

    /// Set the maximum port count (from `+Q` / `configure_vm_flags`).
    ///
    /// Must be called before any `open_port`; changing it after ports exist
    /// is safe: the limit takes effect on the next open attempt.
    pub fn set_max_ports(&mut self, limit: u32) {
        self.max_ports = limit;
    }

    /// Total number of ports occupying a slot in the table: OS spawn ports plus
    /// IP-tracer ports. Both share the `PortIdGenerator` and both count against
    /// `max_ports`, mirroring OTP's single `erts_port` table that holds spawn
    /// drivers and the IP tracer alike.
    fn occupied_slots(&self) -> usize {
        self.ports.len() + self.ip_tracers.len() + self.ram_files.len()
    }

    /// `true` when a new port would exceed the configured `+Q` limit.
    ///
    /// The BEAM-facing open path (`ops::open_port`) consults this before
    /// spawning the OS child / binding the tracer listener and raises
    /// `error:system_limit` when it returns `true`.
    ///
    /// OTP: a full port table makes `create_port` return NULL, and
    /// `erts_open_driver` returns `SYSTEM_LIMIT`.
    pub fn at_port_limit(&self) -> bool {
        self.occupied_slots() >= self.max_ports as usize
    }

    /// Return the shared port-data wakeup notify.
    ///
    /// The scheduler awaits this (with a timeout) when it parks with an empty
    /// run queue but open ports are present, so port data wakes the scheduler
    /// immediately rather than waiting for the next 1 ms poll tick.
    pub fn data_notify(&self) -> &Arc<Notify> {
        &self.data_notify
    }

    /// Open a new port from the given config.
    ///
    /// Issues a fresh VM-owned port ID, spawns the OS process, and
    /// inserts the port into the table.  The port's reader task receives a
    /// clone of `self.data_notify` and fires it on each channel send, so the
    /// scheduler can wake immediately when port data arrives.
    ///
    /// Returns the VM-owned port identifier on success, or an `std::io::Error`
    /// if the OS process could not be spawned.
    ///
    /// # Errors
    ///
    /// Returns `std::io::Error` with `ErrorKind::InvalidInput` (wrapping
    /// `PortIdentityError::NonLocalPid`) if `owner_pid` is not local to this
    /// table's identity domain. Otherwise propagates the `std::io::Error`
    /// from `Port::spawn_with_pending_counter` unchanged when the OS process
    /// cannot be spawned (fork/exec failure).
    ///
    /// # Panics
    ///
    /// Panics if `self.id_gen.next()` has produced `2^60` or more port
    /// numbers (`mint_port` returns `PortNumberOutOfRange`) -- not reachable
    /// in practice, the ID space far exceeds any process's lifetime -- or if
    /// this table's identity domain terminalizes between the `mint_port`
    /// call and the immediately following `local_parts` lookup two lines
    /// later. The latter only happens when the last VM runtime owner is
    /// dropped mid-call (an internal shutdown race on the domain's lifecycle,
    /// not something triggered by this function's own arguments).
    ///
    /// OTP: `open_port({spawn_executable, Path}, Opts)` and the `open_driver`
    /// port-open path.
    pub fn open_port(
        &mut self,
        config: &PortConfig,
        owner_pid: DreamPid,
        handle: &tokio::runtime::Handle,
    ) -> Result<DreamPort, std::io::Error> {
        self.require_local_pid(&owner_pid)
            .map_err(Self::invalid_owner)?;
        let dream_id = self
            .identity_domain
            .mint_port(self.id_gen.next())
            .expect("port generator stays within OTP's numeric bound");
        let notify = Arc::clone(&self.data_notify);
        let pending = Arc::clone(&self.pending_messages);
        let signals = PortDeliverySignals::shared(notify, pending, Arc::clone(&self.io_accounting));
        let port = Port::spawn_with_pending_counter(
            config,
            dream_id.clone(),
            owner_pid,
            handle,
            signals,
            &self.environment,
        )?;
        let key = dream_id
            .local_parts(&self.identity_domain)
            .expect("newly minted port belongs to this table");
        self.ports.insert(key, port);
        Ok(dream_id)
    }

    /// Open a non-spawning `open_port({fd, In, Out}, Opts)` port.
    ///
    /// Issues a fresh port ID, resolves the inherited descriptors `in_fd` /
    /// `out_fd` to safe stdio handles (see [`Port::open_fd`]), and inserts the
    /// resulting port into the same map as spawn ports, so it reuses the
    /// reader-drain, write, close, and owner-exit machinery unchanged.
    ///
    /// Returns `std::io::Error` (`ErrorKind::Unsupported`) for any descriptor
    /// pair outside the safe standard set; the caller maps that to `badarg`.
    ///
    /// # Errors
    ///
    /// Returns `std::io::Error` if the OS descriptors cannot be wrapped or the
    /// port stream cannot be opened.
    ///
    /// # Panics
    ///
    /// Panics if `self.id_gen.next()` has produced `2^60` or more port
    /// numbers (`mint_port` returns `PortNumberOutOfRange`, not reachable in
    /// practice), or if this table's identity domain terminalizes between
    /// the `mint_port` call and the immediately following `local_parts`
    /// lookup two lines later -- an internal VM-shutdown race on the
    /// domain's lifecycle, not something triggered by this function's own
    /// arguments.
    ///
    /// OTP: the `fd` driver.
    pub fn open_fd_port(
        &mut self,
        in_fd: i64,
        out_fd: i64,
        config: &PortConfig,
        owner_pid: DreamPid,
        handle: &tokio::runtime::Handle,
    ) -> Result<DreamPort, std::io::Error> {
        self.require_local_pid(&owner_pid)
            .map_err(Self::invalid_owner)?;
        let dream_id = self
            .identity_domain
            .mint_port(self.id_gen.next())
            .expect("port generator stays within OTP's numeric bound");
        let notify = Arc::clone(&self.data_notify);
        let pending = Arc::clone(&self.pending_messages);
        let signals = PortDeliverySignals::shared(notify, pending, Arc::clone(&self.io_accounting));
        let port = Port::open_fd_with_pending_counter(
            in_fd,
            out_fd,
            config,
            dream_id.clone(),
            owner_pid,
            handle,
            signals,
        )?;
        let key = dream_id
            .local_parts(&self.identity_domain)
            .expect("newly minted port belongs to this table");
        self.ports.insert(key, port);
        Ok(dream_id)
    }

    /// Register an IP-tracer port and return its fresh VM-owned identifier.
    ///
    /// `tracer` is a connected [`IpTracerPort`] (the framing engine + socket to
    /// the remote `dbg:trace_client`). The returned port ID is the term a
    /// caller installs as a process's tracer via
    /// `erlang:trace(Pid, true, [{tracer, Port}])`.
    ///
    /// OTP: `dbg:trace_port(ip, {PortNo, QueueSize})` opens the IP tracer port
    /// (`lib/runtime_tools/src/dbg.erl` `trace_port_ip` -> `open_port`); the
    /// resulting port is used as the `{tracer, Port}` term.
    ///
    /// # Errors
    ///
    /// Returns `PortIdentityError::NonLocalPid` if `owner` is not local to
    /// this table's identity domain (an `External` pid, or a pid minted by a
    /// different `VmIdentityDomain`).
    ///
    /// # Panics
    ///
    /// Panics if `self.id_gen.next()` has produced `2^60` or more port
    /// numbers (`mint_port` returns `PortNumberOutOfRange`, not reachable in
    /// practice), or if this table's identity domain terminalizes between
    /// the `mint_port` call and the immediately following `local_parts`
    /// lookup two lines later -- an internal VM-shutdown race on the
    /// domain's lifecycle, not something triggered by this function's own
    /// arguments.
    pub fn register_ip_tracer(
        &mut self,
        tracer: IpTracerPort,
        owner: DreamPid,
        name: String,
    ) -> Result<DreamPort, PortIdentityError> {
        self.require_local_pid(&owner)?;
        let dream_id = self
            .identity_domain
            .mint_port(self.id_gen.next())
            .expect("port generator stays within OTP's numeric bound");
        self.ip_tracers.insert(
            dream_id
                .local_parts(&self.identity_domain)
                .expect("newly minted port belongs to this table"),
            (tracer, dream_id.clone(), owner, name),
        );
        Ok(dream_id)
    }

    /// Route a built trace term to the IP-tracer port with the given numeric
    /// ID, framing and queueing it for the remote `dbg:trace_client`.
    ///
    /// Returns `true` if the term was enqueued, `false` if it was dropped
    /// (queue full: a drop frame is coalesced) or the ID is not a registered
    /// IP tracer. The bytes are written on the next [`Self::flush_ip_tracers`].
    ///
    /// This is the port-tracer analogue of `ProcessTable::deliver_external`:
    /// the trace-emit path sends a trace term to its tracer; for a process
    /// tracer that is a mailbox enqueue, for a port tracer it is this framed
    /// socket queue.
    ///
    /// # Errors
    ///
    /// Returns `PortIdentityError::NonLocalPort` if `port` is not local to
    /// this table's identity domain.
    pub fn route_trace_to_ip_tracer(
        &mut self,
        port: &DreamPort,
        term: &Term,
    ) -> Result<bool, PortIdentityError> {
        let port_id = self.require_local_port(port)?;
        Ok(match self.ip_tracers.get_mut(&port_id) {
            Some((tracer, _, _, _)) => tracer.feed(term),
            None => false,
        })
    }

    /// `true` if the VM-owned identifier names a registered IP-tracer port.
    ///
    /// # Errors
    ///
    /// Returns `PortIdentityError::NonLocalPort` if `port` is not local to
    /// this table's identity domain.
    pub fn is_ip_tracer(&self, port: &DreamPort) -> Result<bool, PortIdentityError> {
        Ok(self
            .ip_tracers
            .contains_key(&self.require_local_port(port)?))
    }

    /// `true` if any IP-tracer port is registered in this table.
    pub fn has_ip_tracers(&self) -> bool {
        !self.ip_tracers.is_empty()
    }

    /// The TCP port an IP-tracer is listening on (or connected through), if the
    /// numeric ID names a registered IP tracer.
    ///
    /// For the ephemeral (`open_port({spawn, "trace_ip_drv 0 ..."})`) case this
    /// is the OS-assigned port the remote `dbg:trace_client(ip, Host, PortNo)`
    /// must connect to (the OTP `$p` get-listen-port control message).
    ///
    /// # Errors
    ///
    /// Returns `PortIdentityError::NonLocalPort` if `port` is not local to
    /// this table's identity domain.
    pub fn ip_tracer_local_port(&self, port: &DreamPort) -> Result<Option<u16>, PortIdentityError> {
        let port_id = self.require_local_port(port)?;
        Ok(self
            .ip_tracers
            .get(&port_id)
            .and_then(|(tracer, _, _, _)| tracer.local_port().ok()))
    }

    /// Flush every IP-tracer port's queued frames to its socket.
    ///
    /// Called by the scheduler after a dispatch slot (the same cadence as
    /// `drain_port_messages`) so trace frames reach the remote client promptly.
    /// A disconnected client returns a listener-backed tracer to its accept
    /// loop, matching OTP's `close_client`; a `WouldBlock` leaves frames queued
    /// for the next flush. The failed-id cleanup is defensive for a tracer
    /// constructed without a listener (the live `open_port` path always has
    /// one).
    pub fn flush_ip_tracers(&mut self) {
        let mut failed: Vec<u64> = Vec::new();
        for (id, (tracer, _, _, _)) in self.ip_tracers.iter_mut() {
            if tracer.flush().is_err() {
                failed.push(*id);
            }
        }
        for id in failed {
            self.ip_tracers.remove(&id);
        }
    }

    /// Register an in-VM `ram_file_drv` port and return its fresh VM-owned
    /// identifier.
    ///
    /// `binary_mode` reflects the `binary` open-port option (it governs how the
    /// data-reply tail is delivered to the owner). The buffer is empty until the
    /// first `RAM_FILE_OPEN` command arrives via [`Self::write`].
    ///
    /// OTP: `erlang:open_port({spawn, "ram_file_drv"}, Opts)`; `ram_file.erl`
    /// `ll_open`.
    ///
    /// # Errors
    ///
    /// Returns `PortIdentityError::NonLocalPid` if `owner_pid` is not local
    /// to this table's identity domain (an `External` pid, or a pid minted
    /// by a different `VmIdentityDomain`).
    ///
    /// # Panics
    ///
    /// Panics if `self.id_gen.next()` has produced `2^60` or more port
    /// numbers (`mint_port` returns `PortNumberOutOfRange`, not reachable in
    /// practice), or if this table's identity domain terminalizes between
    /// the `mint_port` call and the immediately following `local_parts`
    /// lookup two lines later -- an internal VM-shutdown race on the
    /// domain's lifecycle, not something triggered by this function's own
    /// arguments.
    pub fn register_ram_file(
        &mut self,
        binary_mode: bool,
        owner_pid: DreamPid,
    ) -> Result<DreamPort, PortIdentityError> {
        self.require_local_pid(&owner_pid)?;
        let dream_id = self
            .identity_domain
            .mint_port(self.id_gen.next())
            .expect("port generator stays within OTP's numeric bound");
        self.ram_files.insert(
            dream_id
                .local_parts(&self.identity_domain)
                .expect("newly minted port belongs to this table"),
            (RamFilePort::new(binary_mode), dream_id.clone(), owner_pid),
        );
        Ok(dream_id)
    }

    /// `true` if the VM-owned identifier names a registered ram-file port.
    ///
    /// # Errors
    ///
    /// Returns `PortIdentityError::NonLocalPort` if `port` is not local to
    /// this table's identity domain.
    pub fn is_ram_file(&self, port: &DreamPort) -> Result<bool, PortIdentityError> {
        Ok(self.ram_files.contains_key(&self.require_local_port(port)?))
    }

    /// The binary-mode flag of a ram_file port, if the ID names one.
    ///
    /// Governs how the scheduler builds the `{Port, {data, Reply}}` term: in
    /// binary mode the data-reply tail is an improper binary list tail; in list
    /// mode it is appended as ordinary list elements.
    ///
    /// # Errors
    ///
    /// Returns `PortIdentityError::NonLocalPort` if `port` is not local to
    /// this table's identity domain.
    pub fn ram_file_binary_mode(
        &self,
        port: &DreamPort,
    ) -> Result<Option<bool>, PortIdentityError> {
        let port_id = self.require_local_port(port)?;
        Ok(self.ram_files.get(&port_id).map(|(r, _, _)| r.binary_mode))
    }

    /// Look up a port by a VM-owned identifier.
    ///
    /// # Errors
    ///
    /// Returns `PortIdentityError::NonLocalPort` if `port` is not local to
    /// this table's identity domain.
    pub fn get(&self, port: &DreamPort) -> Result<Option<&Port>, PortIdentityError> {
        Ok(self.ports.get(&self.require_local_port(port)?))
    }

    /// Snapshot the common metadata of any live port kind.
    ///
    /// # Errors
    ///
    /// Returns `PortIdentityError::NonLocalPort` if `port` is not local to
    /// this table's identity domain.
    pub fn info_snapshot(
        &self,
        port: &DreamPort,
    ) -> Result<Option<PortInfoSnapshot>, PortIdentityError> {
        let id = self.require_local_port(port)?;
        if let Some(port) = self.ports.get(&id) {
            return Ok(Some(PortInfoSnapshot {
                id: port.id.clone(),
                owner: port.owner_pid.clone(),
                owner_linked: !self.owner_unlinked.contains(&id),
                name: port.name.clone(),
                input_bytes: port.bytes_in.load(Ordering::Relaxed),
                output_bytes: port.bytes_out.load(Ordering::Relaxed),
                queue_bytes: port.queue_size(),
                os_pid: port.os_pid,
            }));
        }
        if let Some((_ram, port, owner)) = self.ram_files.get(&id) {
            return Ok(Some(PortInfoSnapshot {
                id: port.clone(),
                owner: owner.clone(),
                owner_linked: !self.owner_unlinked.contains(&id),
                name: "ram_file_drv".to_string(),
                input_bytes: 0,
                output_bytes: 0,
                queue_bytes: 0,
                os_pid: None,
            }));
        }
        Ok(self
            .ip_tracers
            .get(&id)
            .map(|(tracer, port, owner, name)| PortInfoSnapshot {
                id: port.clone(),
                owner: owner.clone(),
                owner_linked: !self.owner_unlinked.contains(&id),
                name: name.clone(),
                input_bytes: 0,
                output_bytes: 0,
                queue_bytes: tracer.queued_bytes() as u64,
                os_pid: None,
            }))
    }

    /// Look up a port by a VM-owned identifier (mutable).
    ///
    /// # Errors
    ///
    /// Returns `PortIdentityError::NonLocalPort` if `port` is not local to
    /// this table's identity domain.
    pub fn get_mut(&mut self, port: &DreamPort) -> Result<Option<&mut Port>, PortIdentityError> {
        let id = self.require_local_port(port)?;
        Ok(self.ports.get_mut(&id))
    }

    /// Write data to a port's stdin.
    ///
    /// Returns `Ok(NativeOutcome::Trap(future))` in a scheduler slot (parks the
    /// caller until the write completes) or `Ok(NativeOutcome::Return(true_atom))`
    /// off-slot (synchronous `block_on`). Returns `Err(badarg)` if the port is
    /// not open or if the write fails (pipe broken / stdin closed).
    ///
    /// Delegates to [`Port::write`] which uses `trap_io`.
    ///
    /// # Errors
    ///
    /// Returns `Exception::badarg` if `port` is foreign to this table's
    /// identity domain, names no open port, or is a ram-file/spawn port whose
    /// underlying write rejects the payload (e.g. the child's stdin pipe is
    /// closed).
    pub fn write(&mut self, port: &DreamPort, data: &[u8]) -> Result<PortWrite, Exception> {
        self.write_data(port, PortWriteData::Borrowed(data))
    }

    /// Write an owned payload without copying its flattened byte buffer.
    ///
    /// # Errors
    ///
    /// Returns `Exception::badarg` when the port is foreign, missing, closed,
    /// or rejects the payload or write.
    pub(crate) fn write_owned(
        &mut self,
        port: &DreamPort,
        data: Vec<u8>,
    ) -> Result<PortWrite, Exception> {
        self.write_data(port, PortWriteData::Owned(data))
    }

    fn write_data(
        &mut self,
        port: &DreamPort,
        data: PortWriteData<'_>,
    ) -> Result<PortWrite, Exception> {
        let port_id = self
            .require_local_port(port)
            .map_err(|_| Exception::badarg_no_interner())?;
        // ram_file_drv: run the binary command synchronously against the
        // in-memory buffer and queue its reply. `port_command/2` returns the
        // `true` atom; the reply is delivered to the owner's mailbox on the
        // next drain as `{Port, {data, Reply}}`.
        if let Some((ram, _, _)) = self.ram_files.get_mut(&port_id) {
            self.io_accounting.record_output(data.as_slice().len());
            if ram.command(data.as_slice()) {
                self.pending_messages.fetch_add(1, Ordering::Relaxed);
            }
            let true_atom =
                Term::atom(erly_symbols::Atom::from_utf8(b"true").expect("static atom"));
            // A ram_file command runs synchronously against the in-memory
            // buffer: there is no output queue and so never a busy port.
            return Ok(PortWrite {
                outcome: NativeOutcome::Return(true_atom),
                suspended: false,
            });
        }
        let port = self
            .ports
            .get_mut(&port_id)
            .ok_or_else(Exception::badarg_no_interner)?;
        // Node-wide `statistics(io)` output accounting: bytes leaving the VM
        // toward an external program. Counted at the chokepoint regardless of
        // the sync/trap path `Port::write` takes, before the (possibly broken)
        // pipe write resolves -- OTP counts the command bytes when accepted by
        // the port command queue, not on the OS write completion.
        // Chunk 3 -- record a busy-port suspend event. A sender that finds the
        // port already busy suspends on it (chunk 2); capture the running pid
        // here (valid on the scheduler thread) so the scheduler can emit
        // `{monitor, SusPid, busy_port, Port}` to `system_monitor`.
        //
        // The suspend answer comes from the write itself
        // ([`PortWrite::suspended`]) rather than from a second `port.is_busy()`
        // read taken here. OTP reads the port's scheduler flags exactly once per
        // command (`io.c:1753`); DREAM used to read the flag here AND again
        // inside `Port::write_framed`, with packet framing between the two, and
        // the flag is cleared from the write futures on the Tokio reactor, so
        // the monitor event and the actual park could disagree.
        //
        // OTP: `erts_suspend` -> `monitor_busy_port(c_p, prt->common.id)`
        // (`erl_process.c:9396`).
        let port_ident = port.id.clone();
        let write = match data {
            PortWriteData::Borrowed(data) => port.write(data),
            PortWriteData::Owned(data) => port.write_owned(data),
        }?;
        if write.suspended
            && let Some(pid) = dreamvm_resources::async_bif::current_pid()
        {
            self.busy_suspends.push((pid, port_ident));
        }
        Ok(write)
    }

    /// Whether the port's owner is still linked to it.
    ///
    /// `true` for every port `open_port` created and has not been unlinked
    /// from, including a port key this table does not know -- the question is
    /// about a link, and an absent port has none to have kept.
    ///
    /// A port exit propagates over this link and nowhere else, so a `false`
    /// answer means the port's death reaches no process.
    ///
    /// # Errors
    ///
    /// Returns `PortIdentityError::NonLocalPort` if `port` is not local to
    /// this table's identity domain.
    pub fn owner_linked(&self, port: &DreamPort) -> Result<bool, PortIdentityError> {
        Ok(!self
            .owner_unlinked
            .contains(&self.require_local_port(port)?))
    }

    /// Drop the open-time owner link, so the port's later exit reaches nobody.
    ///
    /// Idempotent, and defined for a port this table no longer holds: OTP's
    /// `bif.c::unlink_1` port arm returns `true` whether or not a link was
    /// there to remove.
    ///
    /// # Errors
    ///
    /// Returns `PortIdentityError::NonLocalPort` if `port` is not local to
    /// this table's identity domain.
    pub fn drop_owner_link(&mut self, port: &DreamPort) -> Result<(), PortIdentityError> {
        let id = self.require_local_port(port)?;
        // A port this table never held, or has already dropped, would leave a
        // mark behind that no removal path can reach.
        if self.contains_key(id) {
            self.owner_unlinked.insert(id);
        }
        Ok(())
    }

    /// Whether any port kind holds this key.
    fn contains_key(&self, id: u64) -> bool {
        self.ports.contains_key(&id)
            || self.ram_files.contains_key(&id)
            || self.ip_tracers.contains_key(&id)
    }

    /// Close a specific port by ID.
    ///
    /// Returns the closed port and owner wrappers so the caller can
    /// deliver `{Port, closed}` to the owner mailbox.
    ///
    /// Returns `None` if the port was not found (already closed or unknown ID).
    ///
    /// # Errors
    ///
    /// Returns `PortIdentityError::NonLocalPort` if `port` is not local to
    /// this table's identity domain.
    ///
    /// OTP: `port_close/1` and `close_port`.
    pub fn close_port(
        &mut self,
        port: &DreamPort,
        handle: &tokio::runtime::Handle,
    ) -> Result<Option<(DreamPort, DreamPid)>, PortIdentityError> {
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        {
            self.close_port_with_reason(port, handle, &normal_down_reason())
        }
        #[cfg(feature = "term-heap-kernel-migration")]
        {
            self.close_port_with_owned_reason(port, handle, &normal_owned_down_reason())
        }
    }

    /// Close a port and give its monitors the reason it actually died of.
    ///
    /// [`Self::close_port`] is this with `normal`, which is what
    /// `erlang:port_close/1` sends (`erl_bif_port.c::erts_internal_port_close_1`
    /// calls `erts_port_exit(BIF_P, 0, prt, prt->common.id, am_normal, NULL)`).
    /// `erlang:exit(Port, Reason)` carries an arbitrary reason instead, and OTP
    /// hands the same `modified_reason` to the port's monitors that it hands to
    /// its links -- `pectxt.reason = modified_reason` before both
    /// `link_port_exit` and `monitor_port_exit` in
    /// `erts/emulator/beam/io.c::erts_deliver_port_exit` -- so
    /// `exit(Port, die)` answers a port monitor `{'DOWN', Ref, port, Port, die}`,
    /// not `normal`.
    ///
    /// # Errors
    ///
    /// Returns `PortIdentityError::NonLocalPort` if `port` is not local to
    /// this table's identity domain.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn close_port_with_reason(
        &mut self,
        port: &DreamPort,
        handle: &tokio::runtime::Handle,
        reason: &Term,
    ) -> Result<Option<(DreamPort, DreamPid)>, PortIdentityError> {
        let reason = OffHeapTerm::detach(reason);
        self.close_port_with_retained_reason(port, handle, &reason)
    }

    /// Close a selected port while retaining one immutable monitor reason.
    ///
    /// Every monitor receives a clone of the same immutable owner. No term is
    /// rebuilt or detached after the exiting process retires.
    ///
    /// # Errors
    ///
    /// Returns `PortIdentityError::NonLocalPort` if `port` is not local to
    /// this table's identity domain.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub fn close_port_with_owned_reason(
        &mut self,
        port: &DreamPort,
        handle: &tokio::runtime::Handle,
        reason: &OwnedTerm,
    ) -> Result<Option<(DreamPort, DreamPid)>, PortIdentityError> {
        self.close_port_with_retained_reason(port, handle, reason)
    }

    fn close_port_with_retained_reason(
        &mut self,
        port: &DreamPort,
        handle: &tokio::runtime::Handle,
        reason: &RetainedPortMonitorReason,
    ) -> Result<Option<(DreamPort, DreamPid)>, PortIdentityError> {
        let port_id = self.require_local_port(port)?;
        // ram_file ports have no child to reap: just drop the entry. OTP's
        // `ll_close` calls `port_close/1` then expects the owner to receive
        // `{Port, closed}` (caller-delivered, as for spawn ports).
        self.port_data.remove(&port_id);
        self.owner_unlinked.remove(&port_id);
        if let Some((_tracer, id, owner, _name)) = self.ip_tracers.remove(&port_id) {
            self.drain_monitors_to_downs(port_id, &id, reason);
            return Ok(Some((id, owner)));
        }
        if let Some((ram, id, owner)) = self.ram_files.remove(&port_id) {
            subtract_pending_messages(&self.pending_messages, ram.pending_len());
            self.drain_monitors_to_downs(port_id, &id, reason);
            return Ok(Some((id, owner)));
        }
        let Some(mut port) = self.ports.remove(&port_id) else {
            return Ok(None);
        };
        subtract_pending_messages(&self.pending_messages, port.pending_message_count());
        port.close(handle);
        self.drain_monitors_to_downs(port_id, &port.id, reason);
        Ok(Some((port.id, port.owner_pid)))
    }

    /// Close all ports owned by the given process (called on owner exit).
    ///
    /// Returns one VM-owned port and owner pair per closed port. The caller
    /// should deliver
    /// `{Port, closed}` to the owner's mailbox for each entry.
    ///
    /// This is the owner-EOL integration point. The scheduler (or
    /// `ProcessTable::exit_process`) calls this method when a process exits.
    /// No modification to `dreamvm-process` is required: the hook is entirely
    /// within `dreamvm-port`.
    ///
    /// `reason` is the exiting owner's own exit reason. It becomes the
    /// `{'DOWN', Ref, port, Object, Reason}` reason for every process monitoring
    /// one of these ports, matching OTP: a port dies with its owner, so its
    /// monitors observe the owner's reason (`boom` for `exit(boom)`, `killed`
    /// for `exit(Pid, kill)`, `normal` for a clean return).
    ///
    /// OTP: port cleanup in `erts_exit_process`.
    ///
    /// # Errors
    ///
    /// Returns `PortIdentityError::NonLocalPid` if `owner` is not local to
    /// this table's identity domain.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn close_ports_for_owner(
        &mut self,
        owner: &DreamPid,
        handle: &tokio::runtime::Handle,
        reason: &Term,
    ) -> Result<Vec<(DreamPort, DreamPid)>, PortIdentityError> {
        let reason = OffHeapTerm::detach(reason);
        self.close_ports_for_owner_retained_reason(owner, handle, &reason)
    }

    /// Close every selected port owned by `owner`, retaining an immutable exit
    /// reason for all queued monitor DOWNs.
    ///
    /// # Errors
    ///
    /// Returns `PortIdentityError::NonLocalPid` if `owner` is not local to
    /// this table's identity domain.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub fn close_ports_for_owner_owned_reason(
        &mut self,
        owner: &DreamPid,
        handle: &tokio::runtime::Handle,
        reason: &OwnedTerm,
    ) -> Result<Vec<(DreamPort, DreamPid)>, PortIdentityError> {
        self.close_ports_for_owner_retained_reason(owner, handle, reason)
    }

    fn close_ports_for_owner_retained_reason(
        &mut self,
        owner: &DreamPid,
        handle: &tokio::runtime::Handle,
        reason: &RetainedPortMonitorReason,
    ) -> Result<Vec<(DreamPort, DreamPid)>, PortIdentityError> {
        self.require_local_pid(owner)?;
        let owned: Vec<u64> = self
            .ports
            .iter()
            .filter(|(_, p)| &p.owner_pid == owner)
            .map(|(k, _)| *k)
            .collect();

        let mut closed = Vec::with_capacity(owned.len());
        for key in owned {
            self.port_data.remove(&key);
            self.owner_unlinked.remove(&key);
            if let Some(mut port) = self.ports.remove(&key) {
                subtract_pending_messages(&self.pending_messages, port.pending_message_count());
                port.close(handle);
                self.drain_monitors_to_downs(key, &port.id, reason);
                closed.push((port.id, port.owner_pid));
            }
        }
        // ram_file ports owned by the exiting process: drop them too (no child
        // to reap). The owner is gone, so the `{Port, closed}` delivery is a
        // best-effort no-op, matching the spawn-port path above.
        let ram_owned: Vec<u64> = self
            .ram_files
            .iter()
            .filter(|(_, (_, _, o))| o == owner)
            .map(|(k, _)| *k)
            .collect();
        for key in ram_owned {
            self.port_data.remove(&key);
            self.owner_unlinked.remove(&key);
            if let Some((ram, id, o)) = self.ram_files.remove(&key) {
                subtract_pending_messages(&self.pending_messages, ram.pending_len());
                self.drain_monitors_to_downs(key, &id, reason);
                closed.push((id, o));
            }
        }
        let tracer_owned: Vec<u64> = self
            .ip_tracers
            .iter()
            .filter(|(_, (_, _, tracer_owner, _))| tracer_owner == owner)
            .map(|(key, _)| *key)
            .collect();
        for key in tracer_owned {
            self.port_data.remove(&key);
            self.owner_unlinked.remove(&key);
            if let Some((_tracer, id, tracer_owner, _name)) = self.ip_tracers.remove(&key) {
                self.drain_monitors_to_downs(key, &id, reason);
                closed.push((id, tracer_owner));
            }
        }
        Ok(closed)
    }

    /// Transfer port ownership to a new process (`port_connect/2`).
    ///
    /// Returns `true` if the port was found; `false` if not found.
    ///
    /// OTP: `erlang:port_connect/2` and `erts_port_connect`.
    ///
    /// # Errors
    ///
    /// Returns `PortIdentityError::NonLocalPort` if `port` is not local to
    /// this table's identity domain, or `PortIdentityError::NonLocalPid` if
    /// `new_owner` is not.
    pub fn connect_port(
        &mut self,
        port: &DreamPort,
        new_owner: DreamPid,
    ) -> Result<bool, PortIdentityError> {
        let port_id = self.require_local_port(port)?;
        self.require_local_pid(&new_owner)?;
        if let Some(port) = self.ports.get_mut(&port_id) {
            port.connect(new_owner);
            return Ok(true);
        }
        if let Some((_, _, owner)) = self.ram_files.get_mut(&port_id) {
            *owner = new_owner;
            return Ok(true);
        }
        if let Some((_, _, owner, _)) = self.ip_tracers.get_mut(&port_id) {
            *owner = new_owner;
            return Ok(true);
        }
        Ok(false)
    }

    /// Drain pending messages from all open ports.
    ///
    /// Returns VM-owned port and pid wrappers with each message.
    /// the port identifier, the owner process's Pid, and the message.
    ///
    /// The caller (scheduler) converts each `PortMessage` to a mailbox `Term`
    /// and delivers it to the owner process.
    ///
    /// Called once per scheduler loop tick to flush buffered stdout data.
    pub fn drain_port_messages(&mut self) -> Vec<(DreamPort, DreamPid, PortMessage)> {
        if self.pending_messages.load(Ordering::Relaxed) == 0 {
            return Vec::new();
        }

        let mut out = Vec::new();
        for port in self.ports.values_mut() {
            let msgs = port.drain_messages();
            let msg_count = msgs.len();
            for msg in msgs {
                out.push((port.id.clone(), port.owner_pid.clone(), msg));
            }
            subtract_pending_messages(&self.pending_messages, msg_count);
        }
        // ram_file_drv replies: each queued reply is delivered to the owner as
        // `{Port, {data, Reply}}`. The reply payload byte count is the input
        // accounting (data entering the VM from the in-memory "device").
        for (ram, id, owner) in self.ram_files.values_mut() {
            let replies = ram.take_pending();
            let reply_count = replies.len();
            for reply in replies {
                let n = reply.head.len() + reply.binary_tail.as_ref().map_or(0, |t| t.len());
                self.io_accounting.record_input(n);
                out.push((id.clone(), owner.clone(), PortMessage::RamReply(reply)));
            }
            subtract_pending_messages(&self.pending_messages, reply_count);
        }
        out
    }

    /// Remove a terminated port's entry without running explicit child cleanup.
    ///
    /// Used by the scheduler when a port reports natural child EOF
    /// (`PortMessage::Exit`): the child was already reaped by the reader task,
    /// so the port entry is simply dropped. Unlike [`Self::close_port`], this
    /// does not call [`Port::close`] (no explicit cleanup, no `{Port, closed}`
    /// follow-up): the port is already dead.
    ///
    /// Returns `true` if a port was removed, `false` if the id was unknown
    /// (already removed, e.g. a concurrent `port_close/1`).
    ///
    /// OTP: the terminated port is removed from the port table in
    /// `erts_deliver_port_exit` to `terminate_port`.
    ///
    /// # Errors
    ///
    /// Returns `PortIdentityError::NonLocalPort` if `port` is not local to
    /// this table's identity domain.
    pub fn remove_port(&mut self, port: &DreamPort) -> Result<bool, PortIdentityError> {
        let port_id = self.require_local_port(port)?;
        self.port_data.remove(&port_id);
        self.owner_unlinked.remove(&port_id);
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        let reason = OffHeapTerm::detach(&normal_down_reason());
        #[cfg(feature = "term-heap-kernel-migration")]
        let reason = normal_owned_down_reason();
        if let Some(port) = self.ports.remove(&port_id) {
            subtract_pending_messages(&self.pending_messages, port.pending_message_count());
            self.drain_monitors_to_downs(port_id, &port.id, &reason);
            return Ok(true);
        }
        if let Some((ram, id, _)) = self.ram_files.remove(&port_id) {
            subtract_pending_messages(&self.pending_messages, ram.pending_len());
            self.drain_monitors_to_downs(port_id, &id, &reason);
            return Ok(true);
        }
        if let Some((_tracer, id, _owner, _name)) = self.ip_tracers.remove(&port_id) {
            self.drain_monitors_to_downs(port_id, &id, &reason);
            return Ok(true);
        }
        Ok(false)
    }

    /// `true` if the numeric ID names any live port (spawn, ram_file, or IP
    /// tracer): the set OTP's `data_lookup_port` resolves before reading or
    /// writing the per-port data slot. Used by [`Self::set_port_data`] /
    /// [`Self::get_port_data`] to distinguish "no data set" (return
    /// `undefined`) from "no such port" (`badarg`).
    fn port_exists(&self, port_id: u64) -> bool {
        self.ports.contains_key(&port_id)
            || self.ram_files.contains_key(&port_id)
            || self.ip_tracers.contains_key(&port_id)
    }

    /// `true` if the numeric ID names a live port. Public mirror of the
    /// private `port_exists` for the `erlang:monitor(port, _)` liveness check
    /// (a dead port handle takes the immediate-`noproc`-DOWN path).
    ///
    /// # Errors
    ///
    /// Returns `PortIdentityError::NonLocalPort` if `port` is not local to
    /// this table's identity domain.
    pub fn is_port_open(&self, port: &DreamPort) -> Result<bool, PortIdentityError> {
        Ok(self.port_exists(self.require_local_port(port)?))
    }

    /// Record a process's monitor on a live port (`erlang:monitor(port, _)`).
    ///
    /// Returns `true` if the port is open (the observer was recorded), `false`
    /// if the ID names no live port: the caller then delivers an immediate
    /// `noproc` DOWN instead of a lasting monitor, matching OTP's dead-target
    /// path (`erts_monitor` returning `am_noproc`).
    ///
    /// # Errors
    ///
    /// Returns `PortIdentityError::NonLocalPort` if `port` is not local to
    /// this table's identity domain, `PortIdentityError::NonLocalPid` if
    /// `monitor.observer` is not, or `PortIdentityError::NonLocalRef` if
    /// `monitor.mref` is not.
    pub fn add_port_monitor(
        &mut self,
        port: &DreamPort,
        monitor: PortMonitor,
    ) -> Result<bool, PortIdentityError> {
        let port_id = self.require_local_port(port)?;
        self.require_local_pid(&monitor.observer)?;
        self.require_local_ref(&monitor.mref)?;
        if !self.port_exists(port_id) {
            return Ok(false);
        }
        self.monitored_by.entry(port_id).or_default().push(monitor);
        Ok(true)
    }

    /// Remove one monitor ref from a port's observer set (`demonitor/1,2`).
    ///
    /// Returns the removed [`PortMonitor`] when the ref was an active monitor of
    /// that port, or `None` otherwise.
    ///
    /// # Errors
    ///
    /// Returns `PortIdentityError::NonLocalPort` if `port` is not local to
    /// this table's identity domain, or `PortIdentityError::NonLocalRef` if
    /// `mref` is not.
    pub fn remove_port_monitor(
        &mut self,
        port: &DreamPort,
        mref: &DreamRef,
    ) -> Result<Option<PortMonitor>, PortIdentityError> {
        let port_id = self.require_local_port(port)?;
        self.require_local_ref(mref)?;
        let Some(list) = self.monitored_by.get_mut(&port_id) else {
            return Ok(None);
        };
        let Some(pos) = list.iter().position(|m| &m.mref == mref) else {
            return Ok(None);
        };
        let removed = list.remove(pos);
        if list.is_empty() {
            self.monitored_by.remove(&port_id);
        }
        Ok(Some(removed))
    }

    /// The pids monitoring a port, in insertion order
    /// (`erlang:port_info(P, monitored_by)`).
    ///
    /// # Errors
    ///
    /// Returns `PortIdentityError::NonLocalPort` if `port` is not local to
    /// this table's identity domain.
    pub fn port_monitored_by(&self, port: &DreamPort) -> Result<Vec<DreamPid>, PortIdentityError> {
        let port_id = self.require_local_port(port)?;
        Ok(self
            .monitored_by
            .get(&port_id)
            .map(|v| v.iter().map(|m| m.observer.clone()).collect())
            .unwrap_or_default())
    }

    /// Move every monitor on a terminating port into the pending-DOWN queue.
    ///
    /// Called by each port-removal path as the port dies. `port` is the port's
    /// VM-owned handle, used as the DOWN object for by-handle monitors; by-name
    /// monitors carry their own `{Name, Node}`. `reason` is the death reason
    /// that removal path carries; it is retained independently because the
    /// owner-exit path's process heap is dropped before the scheduler delivers
    /// the DOWN. The scheduler later drains
    /// [`Self::pending_monitor_downs`] and delivers the DOWNs.
    fn drain_monitors_to_downs(
        &mut self,
        port_id: u64,
        port: &DreamPort,
        reason: &RetainedPortMonitorReason,
    ) {
        let Some(monitors) = self.monitored_by.remove(&port_id) else {
            return;
        };
        for m in monitors {
            let object = match m.name {
                Some(name) => PortDownObject::Name(name),
                None => PortDownObject::Handle(port.clone()),
            };
            self.pending_monitor_downs.push(PortMonitorDown {
                observer: m.observer,
                mref: m.mref,
                object,
                reason: reason.clone(),
            });
        }
    }

    /// Drain the `port` monitor DOWNs queued by ports that have terminated.
    ///
    /// The scheduler calls this and delivers
    /// `{'DOWN', Ref, port, Object, Reason}` to each observer: the single
    /// delivery site for every port-death mode (close, child EOF, owner exit).
    pub fn take_monitor_downs(&mut self) -> Vec<PortMonitorDown> {
        std::mem::take(&mut self.pending_monitor_downs)
    }

    /// Drop a queued-but-undelivered DOWN for `mref` (`demonitor(Ref, [flush])`).
    ///
    /// Returns `true` if an entry was removed. A monitored port that dies moves
    /// its DOWN out of the port's observer set and into the pending-delivery
    /// queue in one step, so between the death and the scheduler's delivery the
    /// DOWN is in neither the observer set ([`Self::remove_port_monitor`]) nor
    /// the observer's mailbox. `[flush]` sweeps all three places, so it discards
    /// the DOWN whichever window it lands in.
    ///
    /// # Errors
    ///
    /// Returns `PortIdentityError::NonLocalRef` if `mref` is not local to this
    /// table's identity domain.
    pub fn discard_pending_monitor_down(
        &mut self,
        mref: &DreamRef,
    ) -> Result<bool, PortIdentityError> {
        self.require_local_ref(mref)?;
        let before = self.pending_monitor_downs.len();
        self.pending_monitor_downs.retain(|down| &down.mref != mref);
        Ok(self.pending_monitor_downs.len() != before)
    }

    /// `erlang:port_set_data(Port, Data)`: store `data` in the port's opaque
    /// data slot.
    ///
    /// Returns `true` if the port exists (data stored), `false` if the ID names
    /// no live port (the caller raises `badarg`, matching OTP's
    /// `data_lookup_port` failure). The term is detached off-heap so it
    /// survives the setting process's heap and GC.
    ///
    /// OTP source: `port_set_data_2`.
    ///
    /// # Errors
    ///
    /// Returns `PortIdentityError::NonLocalPort` if `port` is not local to
    /// this table's identity domain.
    pub fn set_port_data(
        &mut self,
        port: &DreamPort,
        data: &Term,
    ) -> Result<bool, PortIdentityError> {
        let port_id = self.require_local_port(port)?;
        if !self.port_exists(port_id) {
            return Ok(false);
        }
        self.port_data.insert(port_id, OffHeapTerm::detach(data));
        Ok(true)
    }

    /// `erlang:port_get_data(Port)`: read the port's opaque data slot.
    ///
    /// Returns `Some(term)` for a live port: the stored term copied into the
    /// caller's arena, or `undefined` if nothing was ever set (OTP initialises
    /// every port's slot to `am_undefined`). Returns `None` if the ID names no
    /// live port (the caller raises `badarg`).
    ///
    /// OTP source: `port_get_data_1`; `erts_init_port_data` (default
    /// `am_undefined`).
    ///
    /// # Errors
    ///
    /// Returns `PortIdentityError::NonLocalPort` if `port` is not local to
    /// this table's identity domain.
    ///
    /// # Panics
    ///
    /// Never in practice: the `expect("undefined is a valid atom")` on
    /// `Atom::from_utf8(b"undefined")` only fires if that literal is not
    /// valid UTF-8, which it always is.
    pub fn get_port_data(&self, port: &DreamPort) -> Result<Option<Term>, PortIdentityError> {
        let port_id = self.require_local_port(port)?;
        if !self.port_exists(port_id) {
            return Ok(None);
        }
        let term = match self.port_data.get(&port_id) {
            Some(off) => off.as_term().copy_into(&mut dreamvm_term::Arena::current()),
            None => Term::atom(
                erly_symbols::Atom::from_utf8(b"undefined").expect("undefined is a valid atom"),
            ),
        };
        Ok(Some(term))
    }

    /// Iterate over the VM-owned identifiers of all open ports.
    ///
    /// Returns one [`DreamPort`] per open port, in unspecified order (matching
    /// OTP's `erlang:ports/0` which makes no ordering guarantee).
    ///
    /// Used by `erlang:ports/0` in `dreamvm-interp` to build the port-term list.
    ///
    /// OTP source: `ports_0` / `erts_ptab_list`.
    pub fn port_ids(&self) -> impl Iterator<Item = DreamPort> + '_ {
        self.ports
            .values()
            .map(|p| p.id.clone())
            .chain(self.ram_files.values().map(|(_, id, _)| id.clone()))
            .chain(self.ip_tracers.values().map(|(_, id, _, _)| id.clone()))
    }

    /// Number of currently open ports of every supported kind.
    pub fn len(&self) -> usize {
        self.occupied_slots()
    }

    /// Returns `true` if no ports are open.
    pub fn is_empty(&self) -> bool {
        self.occupied_slots() == 0
    }

    /// Whether any port message is queued for owner delivery.
    #[inline]
    pub fn has_pending_messages(&self) -> bool {
        self.pending_messages.load(Ordering::Relaxed) != 0
    }
}

/// The `normal` DOWN reason carried by the two port deaths that are clean by
/// construction: an explicit `port_close/1` and a natural child EOF.
///
/// OTP terminates both through `erts_deliver_port_exit(..., am_normal, ...)`,
/// so every monitor fires `{'DOWN', Ref, port, Object, normal}`. A child's
/// nonzero exit status does NOT become the monitor reason: it rides a separate
/// `{Port, {exit_status, N}}` message to the owner. The owner-exit path is the
/// one that carries a real reason, and it supplies its own.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn normal_down_reason() -> Term {
    Term::atom(erly_symbols::Atom::from_utf8(b"normal").expect("normal is a valid atom"))
}

#[cfg(feature = "term-heap-kernel-migration")]
fn normal_owned_down_reason() -> OwnedTerm {
    OwnedTerm::portable_atom(erly_symbols::Atom::known("normal"))
}

fn subtract_pending_messages(pending_messages: &AtomicUsize, count: usize) {
    if count == 0 {
        return;
    }
    let _ = pending_messages.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |current| {
        Some(current.saturating_sub(count))
    });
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

    fn make_pid(table: &PortTable, n: u32) -> DreamPid {
        table
            .identity_domain()
            .mint_pid(n, 0)
            .expect("valid test pid")
    }

    fn echo_config() -> PortConfig {
        PortConfig {
            program: "/bin/echo".to_string(),
            args: vec!["hello".to_string()],
            binary_mode: true,
            ..Default::default()
        }
    }

    fn cat_config() -> PortConfig {
        PortConfig {
            program: "/bin/cat".to_string(),
            binary_mode: true,
            ..Default::default()
        }
    }

    fn make_ref(table: &PortTable, n: u32) -> DreamRef {
        table
            .identity_domain()
            .mint_ref([n, 0, 0])
            .expect("valid test ref")
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn make_atom(name: &str) -> AtomIndex {
        dreamvm_term::atom_registry::intern(name)
    }

    fn close_for_owner_normal(
        table: &mut PortTable,
        owner: &DreamPid,
        handle: &tokio::runtime::Handle,
    ) -> Result<Vec<(DreamPort, DreamPid)>, PortIdentityError> {
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        {
            table.close_ports_for_owner(owner, handle, &normal_down_reason())
        }
        #[cfg(feature = "term-heap-kernel-migration")]
        {
            table.close_ports_for_owner_owned_reason(owner, handle, &normal_owned_down_reason())
        }
    }

    /// `add_port_monitor` records observers a live port; `port_monitored_by`
    /// lists them in insertion order; `remove_port_monitor` drops one.
    #[test]
    fn port_monitor_add_readback_remove() {
        let handle = local_handle();
        let mut table = PortTable::new(VmIdentityDomain::new());
        let owner = make_pid(&table, 1);
        let port_id = table
            .open_port(&cat_config(), owner, &handle)
            .expect("open_port");
        let (a, b) = (make_pid(&table, 2), make_pid(&table, 3));
        assert!(
            table
                .add_port_monitor(
                    &port_id,
                    PortMonitor {
                        mref: make_ref(&table, 1),
                        observer: a.clone(),
                        name: None
                    }
                )
                .expect("local monitor")
        );
        assert!(
            table
                .add_port_monitor(
                    &port_id,
                    PortMonitor {
                        mref: make_ref(&table, 2),
                        observer: b.clone(),
                        name: None
                    }
                )
                .expect("local monitor")
        );
        assert_eq!(
            table.port_monitored_by(&port_id).expect("local port"),
            vec![a.clone(), b.clone()]
        );

        assert!(
            table
                .remove_port_monitor(&port_id, &make_ref(&table, 1))
                .expect("local identities")
                .is_some()
        );
        assert_eq!(
            table.port_monitored_by(&port_id).expect("local port"),
            vec![b]
        );
        // Removing an unknown ref is a no-op.
        assert!(
            table
                .remove_port_monitor(&port_id, &make_ref(&table, 999))
                .expect("local identities")
                .is_none()
        );

        // Monitoring a dead port id is refused (caller then delivers noproc).
        let dead = table
            .identity_domain()
            .mint_port(9_999)
            .expect("valid test port");
        assert!(
            !table
                .add_port_monitor(
                    &dead,
                    PortMonitor {
                        mref: make_ref(&table, 5),
                        observer: a,
                        name: None
                    }
                )
                .expect("local identities")
        );
        let _ = table.close_port(&port_id, &handle);
    }

    /// Each port-death path drains the port's monitors into the pending-DOWN
    /// queue: explicit `close_port`, child-EOF `remove_port`, and owner-exit
    /// `close_ports_for_owner`. A by-handle monitor's object is the port; a
    /// by-name monitor carries its name for the `{Name, node()}` object.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    #[test]
    fn port_death_paths_drain_monitors_to_downs() {
        let handle = local_handle();

        // close_port -- by-handle object.
        let mut table = PortTable::new(VmIdentityDomain::new());
        let observer = make_pid(&table, 2);
        let p = table
            .open_port(&cat_config(), make_pid(&table, 1), &handle)
            .expect("open");
        table
            .add_port_monitor(
                &p,
                PortMonitor {
                    mref: make_ref(&table, 1),
                    observer: observer.clone(),
                    name: None,
                },
            )
            .expect("local identities");
        let _ = table.close_port(&p, &handle);
        let downs = table.take_monitor_downs();
        assert_eq!(downs.len(), 1);
        assert_eq!(downs[0].observer, observer);
        assert_eq!(downs[0].object, PortDownObject::Handle(p));
        assert_eq!(
            downs[0].reason.as_term(),
            &normal_down_reason(),
            "an explicit close is a clean port death"
        );
        assert!(table.take_monitor_downs().is_empty(), "queue must clear");

        // remove_port (child EOF) -- by-name object.
        let p = table
            .open_port(&cat_config(), make_pid(&table, 1), &handle)
            .expect("open");
        let name = make_atom("myport");
        table
            .add_port_monitor(
                &p,
                PortMonitor {
                    mref: make_ref(&table, 1),
                    observer: observer.clone(),
                    name: Some(name.clone()),
                },
            )
            .expect("local identities");
        assert!(table.remove_port(&p).expect("local port"));
        let downs = table.take_monitor_downs();
        assert_eq!(downs.len(), 1);
        assert_eq!(downs[0].object, PortDownObject::Name(name));
        assert_eq!(
            downs[0].reason.as_term(),
            &normal_down_reason(),
            "a natural child EOF is a clean port death"
        );

        // close_ports_for_owner (owner exit).
        let owner = make_pid(&table, 1);
        let p = table
            .open_port(&cat_config(), owner.clone(), &handle)
            .expect("open");
        table
            .add_port_monitor(
                &p,
                PortMonitor {
                    mref: make_ref(&table, 1),
                    observer: observer.clone(),
                    name: None,
                },
            )
            .expect("local identities");
        let boom = Term::atom(make_atom("boom").atom().clone());
        let _ = table.close_ports_for_owner(&owner, &handle, &boom);
        let downs = table.take_monitor_downs();
        assert_eq!(downs.len(), 1);
        assert_eq!(downs[0].observer, observer);
        assert_eq!(
            downs[0].reason.as_term(),
            &boom,
            "a port dying with its owner reports the owner's exit reason"
        );
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    #[test]
    fn selected_owner_close_retains_one_reason_for_fifo_monitor_downs() {
        let handle = local_handle();
        let mut table = PortTable::new(VmIdentityDomain::new());
        let owner = make_pid(&table, 1);
        let observer = make_pid(&table, 2);
        let port = table
            .open_port(&cat_config(), owner.clone(), &handle)
            .expect("open selected port");
        for ordinal in [7, 8] {
            table
                .add_port_monitor(
                    &port,
                    PortMonitor {
                        mref: make_ref(&table, ordinal),
                        observer: observer.clone(),
                        name: None,
                    },
                )
                .expect("local monitor identities");
        }
        let reason = OwnedTerm::portable_atom(erly_symbols::Atom::known("boom"));

        assert_eq!(
            table
                .close_ports_for_owner_owned_reason(&owner, &handle, &reason)
                .expect("local owner")
                .len(),
            1
        );
        drop(reason);
        let downs = table.take_monitor_downs();
        assert_eq!(downs.len(), 2);
        assert_eq!(downs[0].mref, make_ref(&table, 7));
        assert_eq!(downs[1].mref, make_ref(&table, 8));
        for down in downs {
            assert_eq!(
                down.reason
                    .as_portable_atom()
                    .map(erly_symbols::Atom::as_str),
                Some("boom")
            );
        }
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    #[test]
    fn selected_monitor_reason_path_has_no_legacy_detach_bridge() {
        let source = include_str!("table.rs");
        let selected_close = source
            .split_once("pub fn close_ports_for_owner_owned_reason")
            .expect("selected owner-close API")
            .1
            .split_once("fn close_ports_for_owner_retained_reason")
            .expect("shared retained-reason core")
            .0;
        assert!(selected_close.contains("reason: &OwnedTerm"));
        assert!(!selected_close.contains("reason: &Term"));
        assert!(!selected_close.contains("OffHeapTerm"));
        assert!(!selected_close.contains("detach"));

        let drain = source
            .split_once("fn drain_monitors_to_downs")
            .expect("monitor drain")
            .1
            .split_once("pub fn take_monitor_downs")
            .expect("pending-DOWN drain API")
            .0;
        assert!(drain.contains("reason: reason.clone()"));
        assert!(!drain.contains("OffHeapTerm"));
        assert!(!drain.contains("detach"));
    }

    /// `demonitor(Ref, [flush])` must reach a DOWN that has already left the
    /// monitor set but has not yet been delivered: the window between the port's
    /// death and the scheduler's drain, where the DOWN is in neither the monitor
    /// set nor the observer's mailbox.
    #[test]
    fn flush_discards_a_queued_but_undelivered_down() {
        let handle = local_handle();
        let mut table = PortTable::new(VmIdentityDomain::new());
        let owner = make_pid(&table, 1);
        let observer = make_pid(&table, 2);
        let mref = make_ref(&table, 1);
        let p = table
            .open_port(&cat_config(), owner.clone(), &handle)
            .expect("open");
        table
            .add_port_monitor(
                &p,
                PortMonitor {
                    mref: mref.clone(),
                    observer,
                    name: None,
                },
            )
            .expect("local identities");
        let _ = table.close_port(&p, &handle);

        // The monitor set is already empty, so the live-monitor teardown is a
        // no-op -- only the pending-queue sweep can catch this DOWN.
        assert!(
            table
                .remove_port_monitor(&p, &mref)
                .expect("local identities")
                .is_none()
        );
        assert!(
            table
                .discard_pending_monitor_down(&mref)
                .expect("local ref")
        );
        assert!(table.take_monitor_downs().is_empty());
        assert!(
            !table
                .discard_pending_monitor_down(&mref)
                .expect("local ref"),
            "a second flush finds nothing left to discard"
        );
    }

    /// A demonitored observer is not drained on the subsequent port death.
    #[test]
    fn demonitored_observer_fires_no_down() {
        let handle = local_handle();
        let mut table = PortTable::new(VmIdentityDomain::new());
        let p = table
            .open_port(&cat_config(), make_pid(&table, 1), &handle)
            .expect("open");
        table
            .add_port_monitor(
                &p,
                PortMonitor {
                    mref: make_ref(&table, 1),
                    observer: make_pid(&table, 2),
                    name: None,
                },
            )
            .expect("local identities");
        assert!(
            table
                .remove_port_monitor(&p, &make_ref(&table, 1))
                .expect("local identities")
                .is_some()
        );
        assert!(table.take_monitor_downs().is_empty());
    }

    #[test]
    fn open_and_close_port() {
        let handle = local_handle();
        let mut table = PortTable::new(VmIdentityDomain::new());
        let owner = make_pid(&table, 1);
        assert!(table.is_empty());

        let port_id = table
            .open_port(&cat_config(), owner.clone(), &handle)
            .expect("open_port");
        assert_eq!(table.len(), 1);

        let result = table.close_port(&port_id, &handle);
        let result = result.expect("local port");
        assert!(result.is_some(), "close_port must return Some");
        let (returned_id, returned_owner) = result.unwrap();
        assert_eq!(returned_id, port_id);
        assert_eq!(returned_owner, owner);
        assert!(table.is_empty());
    }

    #[test]
    fn close_port_unknown_id_returns_none() {
        let handle = local_handle();
        let mut table = PortTable::new(VmIdentityDomain::new());
        let unknown = table
            .identity_domain()
            .mint_port(9999)
            .expect("valid test port");
        let result = table.close_port(&unknown, &handle).expect("local port");
        assert!(result.is_none());
    }

    #[test]
    fn opening_rejects_nonlocal_owner_without_allocating_a_port() {
        let handle = local_handle();
        let mut table = PortTable::new(VmIdentityDomain::new());
        let local = make_pid(&table, 1);
        let external = DreamPid::external(local.to_erly());
        let other_domain = VmIdentityDomain::new();
        let wrong_domain = other_domain.mint_pid(1, 0).expect("valid test pid");

        for owner in [external, wrong_domain] {
            let error = table
                .open_port(&cat_config(), owner, &handle)
                .expect_err("nonlocal owner must be rejected before spawn");
            assert_eq!(error.kind(), std::io::ErrorKind::InvalidInput);
            assert!(table.is_empty(), "rejection must not allocate a port slot");
        }
    }

    #[test]
    fn rights_bearing_operations_reject_same_number_nonlocal_identities() {
        let handle = local_handle();
        let mut table = PortTable::new(VmIdentityDomain::new());
        let owner = make_pid(&table, 1);
        let port = table
            .open_port(&cat_config(), owner.clone(), &handle)
            .expect("open local port");
        let local_ref = make_ref(&table, 7);
        table
            .add_port_monitor(
                &port,
                PortMonitor {
                    mref: local_ref.clone(),
                    observer: owner.clone(),
                    name: None,
                },
            )
            .expect("local monitor");

        let other_domain = VmIdentityDomain::new();
        let wrong_port = other_domain
            .mint_port(port.id())
            .expect("valid same-number port");
        let wrong_pid = other_domain
            .mint_pid(owner.id(), owner.serial())
            .expect("valid same-number pid");
        let ids = local_ref.ids();
        let wrong_ref = other_domain
            .mint_ref([ids[0], ids[1], ids[2]])
            .expect("valid same-number ref");
        let external_port = DreamPort::external(port.to_erly());
        let external_ref = DreamRef::external(local_ref.to_erly());

        assert_eq!(
            table.is_port_open(&wrong_port),
            Err(PortIdentityError::NonLocalPort)
        );
        assert_eq!(
            table.is_port_open(&external_port),
            Err(PortIdentityError::NonLocalPort)
        );
        assert_eq!(
            table.connect_port(&port, wrong_pid),
            Err(PortIdentityError::NonLocalPid)
        );
        assert_eq!(
            table.remove_port_monitor(&port, &wrong_ref),
            Err(PortIdentityError::NonLocalRef)
        );
        assert_eq!(
            table.remove_port_monitor(&port, &external_ref),
            Err(PortIdentityError::NonLocalRef)
        );
        assert_eq!(
            table
                .info_snapshot(&port)
                .expect("local port")
                .expect("port remains open")
                .owner,
            owner
        );
        assert_eq!(
            table.port_monitored_by(&port).expect("local port").len(),
            1,
            "rejected monitor removals must not mutate the monitor set"
        );

        let _ = table.close_port(&port, &handle);
    }

    /// `port_snapshot` captures the crash-dump fields for a real spawn port and
    /// an in-VM ram_file port, and omits the ownerless IP tracers.
    #[test]
    fn port_snapshot_captures_spawn_and_ram_file() {
        let handle = local_handle();
        let mut table = PortTable::new(VmIdentityDomain::new());

        let spawn_owner = make_pid(&table, 1);
        let spawn_id = table
            .open_port(&cat_config(), spawn_owner.clone(), &handle)
            .expect("open spawn port");

        let ram_owner = make_pid(&table, 2);
        let ram_id = table
            .register_ram_file(false, ram_owner.clone())
            .expect("local owner");

        let snap = table.port_snapshot();
        assert_eq!(snap.len(), 2, "both owned ports must be snapshotted");

        let spawn = snap
            .iter()
            .find(|s| s.id == spawn_id.to_string())
            .expect("spawn port in snapshot");
        assert_eq!(spawn.slot, spawn_id.id());
        assert_eq!(spawn.connected_pid, spawn_owner.to_string());
        assert_eq!(spawn.name, "/bin/cat", "spawn port name is the program");
        assert!(spawn.binary_mode, "cat_config opens in binary mode");
        // The byte counters are present (Some) even at zero: a live host-driven
        // port always tracks them.
        assert!(spawn.input_bytes.is_some(), "spawn port tracks Input");
        assert!(spawn.output_bytes.is_some(), "spawn port tracks Output");
        assert!(spawn.queue_bytes.is_some(), "spawn port tracks Queue");

        let ram = snap
            .iter()
            .find(|s| s.id == ram_id.to_string())
            .expect("ram_file port in snapshot");
        assert_eq!(ram.connected_pid, ram_owner.to_string());
        assert_eq!(ram.name, "ram_file_drv", "ram_file driver name");
        // A ram_file port keeps an in-memory buffer, not a host byte stream, so
        // it reports no Input/Output/Queue counters (honest absence).
        assert_eq!(ram.input_bytes, None);
        assert_eq!(ram.output_bytes, None);
        assert_eq!(ram.queue_bytes, None);

        let _ = table.close_port(&spawn_id, &handle);
    }

    #[test]
    fn close_ports_for_owner_removes_owned_ports() {
        let handle = local_handle();
        let mut table = PortTable::new(VmIdentityDomain::new());
        let owner_a = make_pid(&table, 10);
        let owner_b = make_pid(&table, 99);
        let _p1 = table
            .open_port(&cat_config(), owner_a.clone(), &handle)
            .expect("open 1");
        let _p2 = table
            .open_port(&cat_config(), owner_a.clone(), &handle)
            .expect("open 2");
        let _p3 = table
            .open_port(&cat_config(), owner_b.clone(), &handle)
            .expect("open 3");

        assert_eq!(table.len(), 3);

        let closed = close_for_owner_normal(&mut table, &owner_a, &handle).expect("local owner");
        assert_eq!(closed.len(), 2, "owner_a has 2 ports");
        assert_eq!(table.len(), 1, "owner_b port remains");
    }

    #[test]
    fn echo_port_drains_data() {
        let handle = local_handle();
        let mut table = PortTable::new(VmIdentityDomain::new());
        let port_id = table
            .open_port(&echo_config(), make_pid(&table, 1), &handle)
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

        let _ = table.close_port(&port_id, &handle);
    }

    #[test]
    fn connect_port_changes_owner() {
        let handle = local_handle();
        let mut table = PortTable::new(VmIdentityDomain::new());
        let owner_a = make_pid(&table, 1);
        let owner_b = make_pid(&table, 2);
        let port_id = table
            .open_port(&cat_config(), owner_a.clone(), &handle)
            .expect("open_port");

        assert!(
            table
                .connect_port(&port_id, owner_b.clone())
                .expect("local identities")
        );
        let port = table
            .get(&port_id)
            .expect("local port")
            .expect("port must exist");
        assert_eq!(
            port.owner_pid, owner_b,
            "owner must have changed to owner_b"
        );

        // Closing for owner_b should now find the port; owner_a should find none.
        let closed_a = close_for_owner_normal(&mut table, &owner_a, &handle).expect("local owner");
        assert!(closed_a.is_empty(), "owner_a no longer owns any ports");
    }

    #[test]
    fn port_ids_returns_all_open_port_ids() {
        // Unit test for `PortTable::port_ids` -- the backing helper for
        // `erlang:ports/0` in `dreamvm-interp::try_intercept_port`.
        let handle = local_handle();
        let mut table = PortTable::new(VmIdentityDomain::new());
        assert_eq!(table.port_ids().count(), 0, "empty table must yield no IDs");

        let p1 = table
            .open_port(&cat_config(), make_pid(&table, 1), &handle)
            .expect("open port 1");
        let p2 = table
            .open_port(&cat_config(), make_pid(&table, 2), &handle)
            .expect("open port 2");

        let ids: Vec<_> = table.port_ids().collect();
        assert_eq!(ids.len(), 2, "two open ports must yield two IDs");
        assert!(ids.contains(&p1), "port_ids must include port 1 ID");
        assert!(ids.contains(&p2), "port_ids must include port 2 ID");

        let _ = table.close_port(&p1, &handle);
        assert_eq!(
            table.port_ids().count(),
            1,
            "after closing one port, one ID remains"
        );
    }

    // -----------------------------------------------------------------------
    // Busy-port suspend event recording for system_monitor (chunk 3)
    // -----------------------------------------------------------------------

    #[test]
    fn busy_port_command_records_suspend_event() {
        use std::sync::atomic::Ordering;
        let handle = local_handle();
        let mut table = PortTable::new(VmIdentityDomain::new());
        let owner = make_pid(&table, 7);
        let port_id = table
            .open_port(&cat_config(), owner, &handle)
            .expect("open cat");

        // Force the port busy (simulate a full output queue from a prior sender).
        table
            .get_mut(&port_id)
            .expect("local port")
            .expect("port present")
            .busy
            .store(true, Ordering::Release);

        // A `port_command` on the busy port records the suspending sender so the
        // scheduler can emit `{monitor, SusPid, busy_port, Port}`.
        let sender = make_pid(&table, 8);
        dreamvm_resources::async_bif::set_current_pid(sender.clone());
        let write = {
            let _g = handle.enter();
            table.write(&port_id, b"x")
        };
        dreamvm_resources::async_bif::clear_current_pid();

        // The monitor record and the sender's suspend answer come from the SAME
        // busy read: the write reports it, and the table records from that
        // report rather than from a second `port.is_busy()` of its own.
        assert!(
            write.expect("busy write must not fail").suspended,
            "a write to a busy port must report OTP's ERTS_PORT_OP_BUSY"
        );
        assert_eq!(
            table.take_busy_suspends(),
            vec![(sender, port_id)],
            "a busy port_command must record (SusPid, Port)"
        );
        // The drain is one-shot.
        assert!(
            table.take_busy_suspends().is_empty(),
            "take_busy_suspends must clear the queue"
        );
    }

    #[test]
    fn non_busy_port_command_records_no_suspend_event() {
        let handle = local_handle();
        let mut table = PortTable::new(VmIdentityDomain::new());
        let owner = make_pid(&table, 9);
        let port_id = table
            .open_port(&cat_config(), owner, &handle)
            .expect("open cat");

        let sender = make_pid(&table, 10);
        dreamvm_resources::async_bif::set_current_pid(sender);
        let write = {
            let _g = handle.enter();
            table.write(&port_id, b"x")
        };
        dreamvm_resources::async_bif::clear_current_pid();

        assert!(
            !write.expect("write must not fail").suspended,
            "a write to a non-busy port must report OTP's ERTS_PORT_OP_DONE"
        );
        assert!(
            table.take_busy_suspends().is_empty(),
            "a non-busy port_command must not record a suspend event"
        );
    }
}
