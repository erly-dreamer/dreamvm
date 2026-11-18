//! Erlang ports: child processes, inherited descriptors, and built-in port
//! drivers for DREAM.
//!
//! A *port* is the BEAM abstraction for an external resource, usually an OS
//! process or open file descriptor, that an Erlang process owns and
//! communicates with by sending and receiving messages. This crate owns the
//! scheduler-side state for that abstraction: the port table, child-process
//! I/O, port option parsing, the port-message protocol, and built-in linked-in
//! drivers.
//!
//! Most application authors do not interact with this crate directly. The
//! public API for opening ports is the `erlang:open_port/2` BIF, dispatched by
//! the interpreter through its scheduler-aware port intercept. `dreamvm-port`
//! is for runtime integrations that own the scheduler drive loop and the port
//! table it polls. OTP's linked-in `trace_ip_drv` is implemented directly in
//! the ordinary port table.
//!
//! # Example
//!
//! Constructing a port table performs no I/O. Opening a port needs a Tokio
//! runtime handle so child-process stdout can be read asynchronously.
//!
//! ```
//! use dreamvm_port::PortTable;
//! use dreamvm_term::VmIdentityDomain;
//!
//! let table = PortTable::new(VmIdentityDomain::new());
//! assert_eq!(table.max_ports(), PortTable::DEFAULT_MAX_PORTS);
//! ```
//!
//! # Background: what a BEAM port is
//!
//! On the BEAM, a port is a VM-owned handle to an external resource. The
//! owning Erlang process sends data to the port with `port_command/2` and
//! receives data back as `{Port, {data, Bytes}}` mailbox messages. When the
//! child exits, the owner receives an exit signal, or `{Port, {exit_status,
//! N}}` when the `exit_status` option is set. Ports are scheduled like
//! processes: the VM's `+Q` flag bounds how many can be open at once, and the
//! scheduler drains pending port messages each reduction slice.
//!
//! DREAM implements the port abstraction in safe Rust on top of Tokio. Child
//! stdout is read by a background task that frames data (raw, length-prefixed,
//! or line-buffered) and delivers it through a channel the scheduler drains.
//! The in-memory `ram_file_drv` linked-in driver is available. DREAM also
//! implements `trace_ip_drv` for
//! the `dbg` IP tracer directly in this crate rather than loading it as a
//! shared library.
//!
//! # Main entry points
//!
//! - [`PortTable`]: per-scheduler registry of open ports. Owns the port-ID
//!   generator, the `+Q` limit, port data slots, and message drainage.
//! - [`Port`]: one OS-backed port (spawned child or `{fd, In, Out}`).
//! - [`PortConfig`]: the parsed `open_port/2` option set.
//! - [`RamFilePort`]: the in-VM `ram_file_drv` driver backing
//!   `file:open(Bin, [ram, ...])`.
//! - `IpTracerPort`: the in-VM `trace_ip_drv` driver backing
//!   `dbg:trace_port(ip, ...)`.
//! - [`ops`]: the BIF body implementations for `open_port/2`,
//!   `port_command/2`, `port_close/1`, `port_info/1,2`, and the `Port !
//!   Message` operation.
//!
//! Erlang `port_get_data/1` raises `badarg` for a closed Port. The loaded
//! `inet_db:lookup_socket/1` wrapper translates that exception to
//! `{error, closed}` for classic sockets.
//!
//! # Related crates
//!
//! `dreamvm-bif-inet` owns classic and modern network socket ports.
//! `dreamvm-process` owns the link and monitor tables that port exit signals
//! propagate through. The interpreter wires the BIF bodies in [`ops`] into its
//! scheduler-aware port intercept.
//!
//! # Runtime stance
//!
//! This crate is runtime-bound: it uses Tokio for asynchronous child I/O and
//! TCP (for the IP tracer). Runtime handles and VM resources are supplied by
//! the caller; the crate does not choose a global executor. The crate is
//! `forbid(unsafe_code)`: inherited-descriptor wrapping is limited to the
//! process's standard trio (stdin, stdout, stderr), the only descriptors with
//! safe std/tokio wrappers.
//!
//! Port-table operations that route or mutate runtime state accept
//! `dreamvm_term` identity wrappers. A port, owner pid, or monitor reference
//! must belong to the table's [`dreamvm_term::VmIdentityDomain`]; external
//! identities and identities minted by another VM are rejected with
//! [`PortIdentityError`], even when their visible numeric fields match. The
//! table derives compact integer keys only after that check and retains the
//! wrappers so their canonical BEAM projection follows distribution
//! activation.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

pub mod core_port_host;
mod errno;
mod file_tracer;
pub mod ip_tracer;
pub mod ops;
mod port;
mod port_id;
mod read_framing;

use dreamvm_resources::port_profile as profile_activity;

#[doc(hidden)]
pub use profile_activity::PortProfileEdge;
pub mod ram_file;

mod selected;
mod table;

#[doc(hidden)]
pub use ops::{
    PreparedOwnedPortExit, PreparedPortLinkExit, SelectedCommittedPortExit,
    SelectedPortExitPreparation, SelectedPortExitRejection, open_port_selected,
    port_command_owned_policy, port_unlink_identity, prepare_port_exit_owned,
};
pub use port::{
    BusyLimits, Direction, PacketMode, Port, PortConfig, PortMessage, PortWrite, SpawnIo,
};

#[doc(hidden)]
pub use port::{
    PortWriteCompletion, SelectedPortBusyDrain, SelectedPortWriteError, SelectedPortWriteOutcome,
    SelectedPortWriteReturn,
};
pub use port_id::PortIdGenerator;
pub use ram_file::{RamFilePort, RamReply, RamReplyHead};

#[doc(hidden)]
pub use selected::{
    DecodedPortOutputVector, ResidentPortBang, ResidentPortBuildPlan, ResidentPortCall,
    ResidentPortCallError, ResidentPortCommandAdmission, ResidentPortCommandError,
    ResidentPortCommandPolicy, ResidentPortControlError, ResidentPortDemonitorOptions,
    ResidentPortEffectPlan, ResidentPortInfoItem, ResidentPortInfoSnapshot, ResidentPortOpen,
    ResidentPortOpenError, ResidentPortReturnRole, ResidentPortSettlementPlan,
    decode_owned_port_command_policy, decode_owned_port_iodata, decode_owned_port_open,
    decode_owned_port_output_bytes, decode_owned_port_output_vector, invoke_resident_port_call,
    prepare_selected_busy_dist_port_plan, prepare_selected_busy_port_plan,
    prepare_selected_port_message_plan, prepare_selected_port_monitor_down_plan,
};

#[doc(hidden)]
pub use table::{
    ActiveInetPortActivity, ClassicAsyncIoDirectResult, DetachedPreparedPortOpenCommit,
    DetachedPreparedPortOpenIdentity, GuardedBusyPortSuspends, GuardedPortDeliveries,
    GuardedPortMonitorDowns, PendingClassicAsyncAccept, PendingClassicAsyncIo, PortInfoSnapshot,
    PreparedClassicAsyncAcceptSlot, PreparedClassicAsyncAcceptWork, PreparedClassicOperationWork,
    PreparedClassicPortAdmission, PreparedInetPortActivity, PreparedInetPortControl,
    PreparedLinkedDatagramConnect, PreparedLinkedInetControl, PreparedOwnedPortCommand,
    PreparedPortBusySuspend, PreparedPortCommand, PreparedPortConnect,
    PreparedPortConnectedDelivery, PreparedPortDataSet, PreparedPortDemonitor,
    PreparedPortInfoActivity, PreparedPortLink, PreparedPortMonitor, PreparedPortMonitorNoproc,
    PreparedPortOpenCommit, PreparedPortOpenIdentity, PreparedPortRamCallback,
    PreparedPortRamCommand, PreparedPortTracerCommand, PreparedPortUnlink, PreparedSelectedIpTrace,
    PreparedSelectedIpTraceBatch, PreparedSelectedTracePortBatch, PreparedTracerPortControl,
    SelectedClosedPort, SelectedFlatPortCommandDriver, SelectedPortCommandPreparation,
    SelectedPortConnectCommit, SelectedPortDataPreparation, SelectedPortDataSet,
    SelectedPortDataSnapshot, SelectedPortDataUpdate, SelectedPortDelivery, SelectedPortRemoval,
    SelectedPortRetirement, SelectedPortShutdown, SelectedTracePortBatchError,
    SelectedTracePortCommit, SelectedTracePortCommitOutcome,
};
pub use table::{
    PortDownObject, PortIdentityError, PortMonitor, PortMonitorDown, PortOwnerExitReceipt,
    PortSnapshot, PortTable, PreparedPortClosedDelivery, PreparedPortTraceMonitorDownRetention,
};

#[doc(hidden)]
pub use table::{SelectedInetBindReply, selected_inet_bind_reply};

#[doc(hidden)]
pub use port_id::SelectedPortLiveRetirement;

#[doc(hidden)]
pub use table::SelectedPortSendBusyAdmission;
