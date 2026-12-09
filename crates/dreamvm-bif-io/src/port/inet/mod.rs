//! OTP's linked-in `tcp_inet` and `udp_inet` drivers, the classic backend of
//! `gen_tcp`, `gen_udp` and `inet`.
//!
//! `prim_inet` opens the port with `open_port({spawn_driver, "tcp_inet"}, [binary])`
//! and drives it with `port_control(Port, Request + 16#03f1a300, Data)`, which
//! answers `[1 | Reply]` or `[0 | ErrnoName]`. Connect, accept and receive answer
//! `[1, Ref:16]` and complete later with `{inet_async, S, Ref, Status}` to the
//! caller. Data is sent with `port_command/2,3` behind a caller tag, an external
//! term (a reference from `prim_inet`) that the driver echoes in
//! `{inet_reply, S, Status, Tag}`.
//!
//! Each port keeps its descriptor (`Desc`) under one lock. Work that must not run
//! under that lock (messages, closing the port, clearing the busy state, audit
//! callbacks) is collected in a [`Ctx`] and applied after it is released. The
//! port table holds a port's slot while it runs a command, so what a command
//! must not do under that lock either goes through [`CommandScope`]. One thread
//! ([`reactor`]) reports readiness and timeouts to every port. Which port reads
//! or writes a descriptor is kept in the [`FdCustodyTable`].
//!
//! `inet_drv.c` and `prim_inet.erl` of the pinned OTP are the authority for every
//! byte and message shape here.

mod addr;
mod opts;
mod reactor;
mod sys;
mod tcp;
mod term;
#[cfg(test)]
mod testing;
mod udp;

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::os::fd::{AsFd, AsRawFd, OwnedFd};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError, Weak};
use std::time::{Duration, Instant};

use crate::net::core_inet::NetDenied;
use crate::net::fd_custody::{
    ClassicWatches, DonorRefused, FdCustodyTable, FdHandle, FdIdentity, PendingWakes, PollTargetFd,
    WatchId,
};
use crate::net::raw_sockopt::fd_inode_identity;
use crate::net::{
    current_core_socket_registry, in_network_namespace, inet_drv_ctl, peer_name, socket_name,
};
use dreamvm_core_actor::io_port_driver::{
    DirectoryIoTrapHost, DriverControl, DriverExit, IoTrapHost, LastWords, PortConfig, PortDriver,
    PortDriverKind, PortError, PortTable, SyncWriteOutcome,
};
use dreamvm_core_actor::kernel::{DetachedTerm, SignalEnvelope};
use dreamvm_core_actor::port_trace::PortTracer;
use dreamvm_core_code::CodeServer;
use dreamvm_core_word::{ATOM_BADARG, AtomTable, RawWord};
use dreamvm_nif::typed_bif::{DirtyHostJob, has_registered_vm, try_submit_dirty_io_host_job};

use addr::{Addr, Family};
use opts::Opts;
use reactor::{Fired, Reactor, Ready, WatchSlot};
use term::Term;

/// `ERTS_INET_DRV_CONTROL_MAGIC_NUMBER`, added to every request code.
const CONTROL_MAGIC: u32 = 0x03f1_a300;

/// Request codes (`inet_int.hrl`).
mod req {
    pub(super) const OPEN: u32 = 1;
    pub(super) const CLOSE: u32 = 2;
    pub(super) const CONNECT: u32 = 3;
    pub(super) const PEER: u32 = 4;
    pub(super) const NAME: u32 = 5;
    pub(super) const BIND: u32 = 6;
    pub(super) const SETOPTS: u32 = 7;
    pub(super) const GETOPTS: u32 = 8;
    pub(super) const GETSTAT: u32 = 11;
    pub(super) const GETHOSTNAME: u32 = 12;
    pub(super) const FDOPEN: u32 = 13;
    pub(super) const GETFD: u32 = 14;
    pub(super) const GETTYPE: u32 = 15;
    pub(super) const GETSTATUS: u32 = 16;
    pub(super) const GETSERVBYNAME: u32 = 17;
    pub(super) const GETSERVBYPORT: u32 = 18;
    pub(super) const SETNAME: u32 = 19;
    pub(super) const SETPEER: u32 = 20;
    pub(super) const GETIFLIST: u32 = 21;
    pub(super) const IFGET: u32 = 22;
    pub(super) const IFSET: u32 = 23;
    pub(super) const SUBSCRIBE: u32 = 24;
    pub(super) const GETIFADDRS: u32 = 25;
    pub(super) const ACCEPT: u32 = 26;
    pub(super) const LISTEN: u32 = 27;
    pub(super) const IGNOREFD: u32 = 28;
    pub(super) const GETLADDRS: u32 = 29;
    pub(super) const GETPADDRS: u32 = 30;
    pub(super) const TCP_RECV: u32 = 42;
    pub(super) const TCP_UNRECV: u32 = 43;
    pub(super) const TCP_SHUTDOWN: u32 = 44;
    pub(super) const TCP_SENDFILE: u32 = 45;
    pub(super) const PACKET_RECV: u32 = 60;
}

// Descriptor state bits and states (`inet_drv.c`).
const F_OPEN: u32 = 0x0001;
const F_ACTIVE: u32 = 0x0004;
const F_LISTEN: u32 = 0x0008;
const F_CON: u32 = 0x0010;
const F_ACC: u32 = 0x0020;
const F_BUSY: u32 = 0x0080;
const F_MULTI_CLIENT: u32 = 0x0100;
const STATE_CLOSED: u32 = 0;
const STATE_OPEN: u32 = F_OPEN;
const STATE_CONNECTED: u32 = F_ACTIVE | F_OPEN;
const STATE_LISTENING: u32 = F_LISTEN | F_OPEN;
const STATE_CONNECTING: u32 = F_CON | F_OPEN;
const STATE_ACCEPTING: u32 = F_ACC | STATE_LISTENING;
const STATE_MULTI_ACCEPTING: u32 = STATE_ACCEPTING | F_MULTI_CLIENT;

/// `INET_INFINITY`: a request timeout that never fires.
const INFINITY: u32 = u32::MAX;

/// `INET_MAX_OPT_BUFFER`: maximum reply size for `GETSTAT` and `SUBSCRIBE`
/// (`inet_drv.c`), including the leading `REP_OK` byte.
const INET_MAX_OPT_BUFFER: usize = 65_536;

/// Which driver a port runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InetProto {
    /// `tcp_inet`.
    Tcp,
    /// `udp_inet`.
    Udp,
}

impl InetProto {
    /// The driver name `open_port` resolves.
    #[must_use]
    pub const fn driver_name(self) -> &'static str {
        match self {
            Self::Tcp => "tcp_inet",
            Self::Udp => "udp_inet",
        }
    }
}

/// Atoms the driver's messages use on every path.
struct Atoms {
    ok: u32,
    error: u32,
    inet_async: u32,
    inet_reply: u32,
    tcp: u32,
    tcp_closed: u32,
    tcp_error: u32,
    tcp_passive: u32,
    udp: u32,
    udp_error: u32,
    udp_passive: u32,
    data: u32,
    closed: u32,
    timeout: u32,
    empty_out_q: u32,
    local: u32,
    normal: u32,
}

/// The VM's current code server, whose node table, identity and resources a
/// caller tag decodes against, as `binary_to_term/1` decodes.
pub type CodeServerSource = Arc<dyn Fn() -> Arc<CodeServer> + Send + Sync>;

thread_local! {
    /// The scope of the port command this thread is running.
    static COMMAND: RefCell<Option<CommandScope>> = const { RefCell::new(None) };
}

/// What a port command needs from host callbacks. They may call back into the
/// port, whose slot the port table locks for the command, so they run before
/// and after it ([`InetHost::around_command`]).
struct CommandScope {
    code: Arc<CodeServer>,
    /// Reactors the command is to wake.
    wakes: PendingWakes,
    /// Audits of what the network policy denied the command.
    denied: Vec<NetDenied>,
}

/// Bidirectional ref-counted watch table for `driver_monitor_process` accept
/// waiters so watches stay O(1) on admission/expiry and retire cleanly on
/// request completion, timeout, process exit, and listener close.
#[derive(Default)]
struct AcceptMonitors {
    by_pid: HashMap<u64, HashMap<u64, usize>>,
    by_port: HashMap<u64, HashMap<u64, usize>>,
}

impl AcceptMonitors {
    fn insert(&mut self, pid: u64, port: u64) {
        *self.by_pid.entry(pid).or_default().entry(port).or_insert(0) += 1;
        *self
            .by_port
            .entry(port)
            .or_default()
            .entry(pid)
            .or_insert(0) += 1;
    }

    fn remove(&mut self, pid: u64, port: u64) {
        if let Some(ports) = self.by_pid.get_mut(&pid) {
            if let Some(count) = ports.get_mut(&port) {
                if *count > 1 {
                    *count -= 1;
                } else {
                    ports.remove(&port);
                }
            }
            if ports.is_empty() {
                self.by_pid.remove(&pid);
            }
        }
        if let Some(pids) = self.by_port.get_mut(&port) {
            if let Some(count) = pids.get_mut(&pid) {
                if *count > 1 {
                    *count -= 1;
                } else {
                    pids.remove(&pid);
                }
            }
            if pids.is_empty() {
                self.by_port.remove(&port);
            }
        }
    }

    fn remove_port(&mut self, port: u64) {
        if let Some(pids) = self.by_port.remove(&port) {
            for pid in pids.into_keys() {
                if let Some(ports) = self.by_pid.get_mut(&pid) {
                    ports.remove(&port);
                    if ports.is_empty() {
                        self.by_pid.remove(&pid);
                    }
                }
            }
        }
    }

    /// The processes watched for `port`, one entry for each watch.
    fn of_port(&self, port: u64) -> Vec<RawWord> {
        let pids = self.by_port.get(&port).into_iter().flatten();
        pids.flat_map(|(&pid, &count)| std::iter::repeat_n(RawWord(pid), count))
            .collect()
    }

    fn remove_pid(&mut self, pid: u64) -> Option<Vec<u64>> {
        let ports: Vec<u64> = self.by_pid.remove(&pid)?.into_keys().collect();
        for &port in &ports {
            if let Some(pids) = self.by_port.get_mut(&port) {
                pids.remove(&pid);
                if pids.is_empty() {
                    self.by_port.remove(&port);
                }
            }
        }
        Some(ports)
    }
}

/// What every inet port shares: the port table it lives in, the process directory
/// its messages go to, the atom table, the code server and the readiness thread.
pub struct InetHost {
    table: Arc<PortTable>,
    trap: Arc<DirectoryIoTrapHost>,
    atom_table: Arc<AtomTable>,
    code: CodeServerSource,
    atoms: Atoms,
    /// Who selects each descriptor.
    custody: Arc<FdCustodyTable>,
    reactor: Arc<Reactor>,
    /// `driver_monitor_process`: active accept caller/listener watches, retired
    /// on accept completion, timeout, caller exit, or listener retirement.
    monitors: Mutex<AcceptMonitors>,
    /// The port each deferred `netns` request runs for, by its caller and
    /// request id. These are not driver monitors.
    netns_waiters: Mutex<BTreeMap<(u64, u64), u64>>,
    /// Lookup for immutable bundled `prim_file` handles passed to `TCP_REQ_SENDFILE`.
    sendfile_sources: std::sync::RwLock<Option<dreamvm_resources::SendfileSourceLookup>>,
    /// Optional host callback run once `InetDriver::close` finishes retiring a port.
    on_close: OnceLock<Box<dyn Fn(RawWord) + Send + Sync>>,
}

impl Drop for InetHost {
    fn drop(&mut self) {
        self.reactor.stop();
    }
}

impl InetHost {
    /// Creates the host for ports in `table` that deliver through `trap`.
    #[must_use]
    pub fn new(
        table: Arc<PortTable>,
        trap: Arc<DirectoryIoTrapHost>,
        atom_table: Arc<AtomTable>,
        code: CodeServerSource,
    ) -> Self {
        Self::with_fd_custody(table, trap, atom_table, code, Arc::default())
    }

    /// [`Self::new`] with the descriptor select state the VM's `socket` NIF
    /// also uses.
    #[must_use]
    pub fn with_fd_custody(
        table: Arc<PortTable>,
        trap: Arc<DirectoryIoTrapHost>,
        atom_table: Arc<AtomTable>,
        code: CodeServerSource,
        custody: Arc<FdCustodyTable>,
    ) -> Self {
        let a = |name: &str| atom_table.intern(name);
        let atoms = Atoms {
            ok: a("ok"),
            error: a("error"),
            inet_async: a("inet_async"),
            inet_reply: a("inet_reply"),
            tcp: a("tcp"),
            tcp_closed: a("tcp_closed"),
            tcp_error: a("tcp_error"),
            tcp_passive: a("tcp_passive"),
            udp: a("udp"),
            udp_error: a("udp_error"),
            udp_passive: a("udp_passive"),
            data: a("data"),
            closed: a("closed"),
            timeout: a("timeout"),
            empty_out_q: a("empty_out_q"),
            local: a("local"),
            normal: a("normal"),
        };
        Self {
            table,
            trap,
            atom_table,
            code,
            atoms,
            reactor: Arc::new(Reactor::new(Arc::clone(&custody))),
            custody,
            monitors: Mutex::new(AcceptMonitors::default()),
            netns_waiters: Mutex::default(),
            sendfile_sources: std::sync::RwLock::new(None),
            on_close: OnceLock::new(),
        }
    }

    /// Runs `command`, a [`PortTable::port_command`] call, with the host
    /// callbacks it needs made outside the port table's locks. A command run
    /// without this decodes tags with the code server the port opened with,
    /// and leaves its audits to the reactor.
    pub(crate) fn around_command<R>(&self, command: impl FnOnce() -> R) -> R {
        struct Restore(Option<CommandScope>);
        impl Drop for Restore {
            fn drop(&mut self) {
                COMMAND.set(self.0.take());
            }
        }
        let scope = CommandScope {
            code: (self.code)(),
            wakes: PendingWakes::default(),
            denied: Vec::new(),
        };
        let outer = Restore(COMMAND.replace(Some(scope)));
        let result = command();
        let scope = COMMAND.take();
        drop(outer);
        if let Some(CommandScope { wakes, denied, .. }) = scope {
            drop(wakes);
            denied.into_iter().for_each(NetDenied::report);
        }
        result
    }

    /// Ends the readiness thread and closes every inet port. Later opens fail.
    ///
    /// An open port keeps this host alive, so an owner stops the host instead
    /// of only dropping it. Call it without any port's lock held.
    pub fn stop(&self) {
        self.reactor.stop();
        let normal = DetachedTerm::immediate(RawWord::atom(self.atoms.normal));
        let trap = self.trap.as_ref();
        for port in self.reactor.port_keys().into_iter().map(RawWord) {
            if self.table.close_port_now(port, &normal, trap).is_err() {
                // Already closing, behind output nobody will write now.
                self.table.finish_close(port, trap);
            }
        }
    }

    pub(crate) fn set_on_close(&self, cb: impl Fn(RawWord) + Send + Sync + 'static) {
        let _ = self.on_close.set(Box::new(cb));
    }

    /// Installs the `SendfileSource` lookup used by `TCP_REQ_SENDFILE` for
    /// immutable bundled archive handles.
    pub fn set_sendfile_source_lookup(
        &self,
        lookup: Option<dreamvm_resources::SendfileSourceLookup>,
    ) {
        *self
            .sendfile_sources
            .write()
            .unwrap_or_else(PoisonError::into_inner) = lookup;
    }

    fn dup_sendfile_handle(
        &self,
        id: dreamvm_core_heap::cold_resources::ColdHandleId,
    ) -> Option<dreamvm_resources::SendfileSource> {
        let lookup = self
            .sendfile_sources
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        lookup.and_then(|lookup| lookup(id))
    }

    /// Watches `pid` for `port` (`driver_monitor_process`).
    fn monitor(&self, pid: RawWord, port: RawWord) {
        self.monitors
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(pid.0, port.0);
    }

    /// Stops watching `pid` for `port` (`driver_demonitor_process`).
    fn demonitor(&self, pid: RawWord, port: RawWord) {
        self.monitors
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(pid.0, port.0);
    }

    /// Drops every accept watch targeting `port` when the listener retires.
    fn demonitor_port(&self, port: RawWord) {
        self.monitors
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove_port(port.0);
    }

    fn netns_waiters(&self) -> MutexGuard<'_, BTreeMap<(u64, u64), u64>> {
        self.netns_waiters
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// The exited `pid` waits for no `netns` request anymore.
    fn cancel_netns_of(&self, pid: RawWord) {
        let waits: Vec<(u64, u64)> = {
            let mut waiters = self.netns_waiters();
            let ids: Vec<u64> = waiters
                .range((pid.0, 0)..=(pid.0, u64::MAX))
                .map(|(&(_, request_id), _)| request_id)
                .collect();
            ids.into_iter()
                .filter_map(|id| Some((id, waiters.remove(&(pid.0, id))?)))
                .collect()
        };
        for (request_id, port) in waits {
            let cancelled = self.reactor.port(port).and_then(|port| {
                let mut desc = port.lock();
                let at = desc.netns_at(request_id)?;
                Some(desc.take_netns(at))
            });
            if let Some(request) = cancelled {
                request.job.cancel();
            }
        }
    }

    /// A process exited: the ports it waited on drop its waits
    /// (`tcp_inet_process_exit`).
    pub fn on_process_exit(&self, pid: RawWord) {
        self.cancel_netns_of(pid);
        let Some(ports) = self
            .monitors
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove_pid(pid.0)
        else {
            return;
        };
        if ports.is_empty() {
            return;
        }
        let mut touched = false;
        for port in ports.into_iter().filter_map(|key| self.reactor.port(key)) {
            touched = true;
            port.with(RawWord::NIL, |desc, _| {
                desc.port_rev = desc.port_rev.wrapping_add(1);
                desc.process_exit(pid);
            });
        }
        if touched {
            self.reactor.wake();
        }
    }

    /// Duplicates this process's descriptor `raw` (`fcntl(F_DUPFD_CLOEXEC, 0)`).
    fn dup_own_fd(&self, raw: i32) -> rustix::io::Result<OwnedFd> {
        crate::net::duplicate_descriptor(raw)
            .map_err(|e| rustix::io::Errno::from_io_error(&e).unwrap_or(rustix::io::Errno::BADF))
    }

    fn atom(&self, name: &str) -> u32 {
        self.atom_table.intern(name)
    }

    /// Opens a `tcp_inet` or `udp_inet` port owned by `owner`. `binary_io` is the
    /// port's own `binary` flag, which only `{deliver, port}` output observes.
    ///
    /// # Errors
    /// Returns the [`PortTable`] error when no port slot is free, and
    /// [`PortError::SystemLimit`] when the readiness thread cannot run.
    pub fn open(
        self: &Arc<Self>,
        proto: InetProto,
        sched_home: u16,
        owner: RawWord,
        binary_io: bool,
        config: PortConfig,
    ) -> Result<RawWord, PortError> {
        self.open_with(proto, sched_home, owner, binary_io, config, |_| {})
    }

    /// Opens a port whose descriptor `init` sets up. The port is complete and
    /// known to the reactor before the table shows it to anyone; a failure
    /// leaves nothing behind.
    fn open_with(
        self: &Arc<Self>,
        proto: InetProto,
        sched_home: u16,
        owner: RawWord,
        binary_io: bool,
        config: PortConfig,
        init: impl FnOnce(&mut Desc),
    ) -> Result<RawWord, PortError> {
        self.reactor.ensure_started()?;
        let reservation = self.table.reserve_port(sched_home, owner)?;
        let port = reservation.port();
        let mut desc = Desc::for_port(proto, Arc::clone(&self.custody), port.0);
        init(&mut desc);
        let inet = Arc::new(InetPort {
            netns_publish: Mutex::default(),
            proto,
            host: Arc::clone(self),
            port,
            published: AtomicBool::new(false),
            binary_io,
            code: (self.code)(),
            desc: Mutex::new(desc),
        });
        self.reactor.register(port.0, &inet)?;
        let driver = PortDriverKind::Custom(Box::new(InetDriver(Arc::clone(&inet))));
        if let Err(e) = reservation.publish(driver, config, self.trap.as_ref()) {
            self.reactor.deregister(port.0);
            return Err(e);
        }
        inet.published.store(true, Ordering::SeqCst);
        self.reactor.wake();
        if self.reactor.is_stopped() {
            // `stop` may have looked before the port was there to close.
            let normal = DetachedTerm::immediate(RawWord::atom(self.atoms.normal));
            let _ = self.table.close_port_now(port, &normal, self.trap.as_ref());
            return Err(PortError::SystemLimit);
        }
        Ok(port)
    }
}

/// One inet port: its descriptor and the context to deliver from it.
pub(crate) struct InetPort {
    /// Held while the replies to `netns` requests go out, which keeps them in
    /// order with each other and with the port's close. Taken before `desc`.
    netns_publish: Mutex<()>,
    proto: InetProto,
    host: Arc<InetHost>,
    port: RawWord,
    /// The port table shows the port. Until then the reactor leaves it alone.
    published: AtomicBool,
    binary_io: bool,
    /// The code server when the port opened, for a command outside
    /// [`InetHost::around_command`]: the host cannot be asked under the port
    /// table's lock.
    code: Arc<CodeServer>,
    desc: Mutex<Desc>,
}

/// A `port_control/3` request whose `netns` work a dirty worker runs, while its
/// caller is parked.
struct PendingNetns {
    request_id: u64,
    caller: RawWord,
    /// For `OPEN`; `GETIFADDRS` changes nothing on the port.
    open: Option<PendingOpen>,
    /// The sessions that traced the port when the request started.
    tracers: Vec<PortTracer>,
    job: DirtyHostJob,
}

/// The `netns` path to enter, and the socket to open there for `OPEN`.
type NetnsWork = (Vec<u8>, Option<SocketSpec>);

/// What a deferred request needs besides its `port_control/3` arguments.
struct NetnsDeferral<'a> {
    resources_key: usize,
    request_id: u64,
    tracers: &'a [PortTracer],
    job: DirtyHostJob,
}

#[derive(Clone, Copy)]
struct PendingOpen {
    family: Family,
    /// `fd_epoch` when the request started: the socket is installed only if no
    /// other was meanwhile.
    netns_gen: u64,
}

/// What a dirty worker did for a [`PendingNetns`].
enum NetnsDone {
    Open(std::io::Result<OwnedFd>),
    /// The finished reply.
    Ifaddrs(Vec<u8>),
}

/// Answers a [`PendingNetns`], also when its job panics or never runs.
struct NetnsCompletionGuard {
    /// Weak: a job can wait in `open(2)` for longer than its host lives.
    port: Weak<InetPort>,
    request_id: u64,
    started: bool,
}

impl NetnsCompletionGuard {
    fn run(mut self, work: impl FnOnce() -> NetnsDone) {
        self.started = true;
        let done = work();
        if let Some(port) = self.port.upgrade() {
            port.finish_netns(self.request_id, done);
        }
    }
}

impl Drop for NetnsCompletionGuard {
    fn drop(&mut self) {
        let Some(port) = self.port.upgrade() else {
            return;
        };
        {
            let mut desc = port.lock();
            // Settled already if the work is done or the port gave it up.
            if let Some(at) = desc.netns_at(self.request_id) {
                let outcome = if self.started {
                    Err(ATOM_BADARG)
                } else {
                    // The dirty queue is full. `erlang:port_control/3` would
                    // return the atom `system_limit` as a reply, so the driver
                    // reports it.
                    Ok(error("system_limit"))
                };
                desc.settle_netns(at, outcome);
            }
        }
        port.publish_netns(None);
    }
}

/// The socket an `OPEN` request asks for.
#[derive(Clone, Copy)]
struct SocketSpec {
    family: Family,
    kind: rustix::net::SocketType,
    protocol: Option<rustix::net::Protocol>,
}

impl SocketSpec {
    fn create(self) -> std::io::Result<OwnedFd> {
        Ok(sys::socket(self.family.os(), self.kind, self.protocol)?)
    }
}

/// The `PortDriver` the port table holds for an inet port.
struct InetDriver(Arc<InetPort>);

impl InetDriver {
    /// Runs the control request `cmd`. One that enters the port's `netns` is
    /// deferred if `deferral` allows it, which is decided under the same lock
    /// as the request is admitted and its path read: a concurrent `SETOPTS`
    /// comes before or after all of that. `None` means it was deferred.
    fn control_request(
        &self,
        caller: RawWord,
        cmd: u32,
        data: &[u8],
        deferral: Option<&NetnsDeferral<'_>>,
    ) -> Option<Result<Vec<u8>, u32>> {
        // Resolve immutable sendfile handles before locking the per-port
        // descriptor mutex so a provider callback that re-enters this port
        // (for example via GETSTAT) cannot deadlock.
        let mut sendfile_source = if self.0.proto == InetProto::Tcp && cmd == req::TCP_SENDFILE {
            data.len()
                .checked_sub(16)
                .and_then(|handle_len| {
                    dreamvm_resources::decode_immutable_sendfile_handle(&data[..handle_len])
                })
                .map(|id| self.0.host.dup_sendfile_handle(id))
        } else {
            None
        };
        let ((result, settled), mut cx, _) = self.0.run(caller, None, |desc, cx| {
            desc.port_rev = desc.port_rev.wrapping_add(1);
            let result = match deferral.filter(|_| desc.opts.netns.is_some()) {
                Some(deferral) => desc.defer_netns(cx, cmd, data, deferral),
                None => Err(match desc.proto {
                    InetProto::Tcp => desc.tcp_ctl(cx, cmd, data, &mut sendfile_source),
                    InetProto::Udp => desc.udp_ctl(cx, cmd, data),
                }),
            };
            desc.supersede_netns_open(cmd);
            (result, !desc.settled_netns.is_empty())
        });
        let refused = self.0.open_accepted(&mut cx);
        self.0.apply(cx);
        if settled {
            self.0.publish_netns(None);
        }
        self.0.host.reactor.wake();
        match (result, deferral) {
            (Ok(work), Some(deferral)) => {
                self.0.start_netns(deferral, work);
                None
            }
            _ if refused => Some(Ok(error("system_limit"))),
            (Err(reply), _) => Some(reply),
            (Ok(_), None) => None,
        }
    }
}

/// A process waiting for an `inet_async` reply.
#[derive(Clone, Copy, Debug)]
struct AsyncOp {
    id: u16,
    caller: RawWord,
    deadline: Option<Instant>,
    /// For a receive: the byte count asked for (`0` = one packet).
    len: usize,
}

/// The sender a pending `inet_reply` goes to, and the external term of the tag it
/// echoes, which is decoded when the reply is sent (`inet_reply_finish`).
#[derive(Clone, Debug)]
struct Caller {
    pid: RawWord,
    tag: Option<Vec<u8>>,
}

/// `inet_input_count` / `inet_output_count` statistics.
#[derive(Clone, Copy, Debug, Default)]
struct Stats {
    recv_cnt: u64,
    recv_max: u64,
    recv_avg: f64,
    recv_dvi: f64,
    recv_oct: u64,
    send_cnt: u64,
    send_max: u64,
    send_avg: f64,
    send_oct: u64,
}

impl Stats {
    fn input(&mut self, len: usize) {
        let len = len as u64;
        let n = self.recv_cnt.wrapping_add(1).max(1);
        self.recv_oct = self.recv_oct.wrapping_add(len);
        let avg = self.recv_avg + (len as f64 - self.recv_avg) / n as f64;
        self.recv_avg = avg;
        self.recv_max = self.recv_max.max(len);
        self.recv_dvi += ((len as f64 - avg) - self.recv_dvi) / n as f64;
        self.recv_cnt = n;
    }

    fn output(&mut self, len: usize) {
        let len = len as u64;
        let n = self.send_cnt.wrapping_add(1).max(1);
        self.send_oct = self.send_oct.wrapping_add(len);
        self.send_avg += (len as f64 - self.send_avg) / n as f64;
        self.send_max = self.send_max.max(len);
        self.send_cnt = n;
    }
}

/// `tcp_add_flags` that remember a close for the next operation.
#[derive(Clone, Copy, Debug, Default)]
struct CloseFlags {
    /// `{tcp_closed, S}` was sent (it is sent once).
    close_sent: bool,
    delayed_close_recv: bool,
    delayed_close_send: bool,
    delayed_econnreset: bool,
    shutdown_wr_done: bool,
    /// A `shutdown(write | read_write)` waiting for the output queue to drain.
    pending_shutdown: Option<rustix::net::Shutdown>,
}

/// `sock_select` modes: `FD_READ` (and `FD_ACCEPT`), `FD_WRITE` (and `FD_CONNECT`).
const SEL_READ: u8 = 1;
const SEL_WRITE: u8 = 2;

/// `desc->event`: the descriptor the driver selects on.
#[derive(Clone)]
struct EventFd {
    /// Its registration, given up before `target` can close the descriptor.
    handle: Arc<FdHandle>,
    /// The port's own socket, or the donor's number after `FDOPEN`, so that a
    /// superseded donor is not kept open.
    target: PollTargetFd,
}

/// One descriptor the port selects (`driver_select`), until dropped.
struct Selection {
    fd: EventFd,
    /// The socket installation (`OPEN` / `FDOPEN`) on this port it belongs to.
    epoch: u64,
    /// The directions selected. Another selector may have taken one since: the
    /// [`FdCustodyTable`] knows.
    watches: ClassicWatches,
}

impl Selection {
    /// The descriptor number.
    fn event(&self) -> i32 {
        self.fd.handle.key().fd
    }

    /// Selects the directions asked for. The reactor they were taken from is
    /// woken once the port's lock is released.
    #[must_use]
    fn select(&mut self, port_key: u64, read: bool, write: bool) -> PendingWakes {
        let mut custody = self.fd.handle.custody();
        let claimed =
            custody.claim_classic(self.fd.handle.key(), port_key, self.epoch, read, write);
        let wakes = custody.release();
        self.watches.read = claimed.read.or(self.watches.read);
        self.watches.write = claimed.write.or(self.watches.write);
        wakes
    }

    fn deselect(&mut self, read: bool, write: bool) {
        let gone = ClassicWatches {
            read: self.watches.read.take_if(|_| read),
            write: self.watches.write.take_if(|_| write),
        };
        if !gone.is_empty() {
            let key = self.fd.handle.key();
            self.fd.handle.custody().release_classic(key, gone);
        }
    }

    /// Moves the select to the socket now installed under the same number.
    /// Returns whether it was on another. It takes nothing from anyone, so no
    /// reactor needs waking.
    fn rebind(&mut self, fd: &EventFd, port_key: u64, epoch: u64) -> bool {
        if self.epoch == epoch {
            return false;
        }
        let (from, to) = (self.fd.handle.key(), fd.handle.key());
        self.watches = fd
            .handle
            .custody()
            .rebind_classic(from, to, port_key, epoch, self.watches);
        self.fd = fd.clone();
        self.epoch = epoch;
        true
    }
}

impl Drop for Selection {
    fn drop(&mut self) {
        self.deselect(true, true);
    }
}

/// How far a port that closes behind queued output has come.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Closing {
    /// The port is not closing.
    No,
    /// It writes out its queue.
    Flushing,
    /// The queue is gone; the port table is still to end the port.
    Drained,
    /// The port table was told to end the port.
    Ending,
}

/// Snapshot of port activity state used to lift dormant superseded-watch mutes
/// as soon as any control, command, selection, or role transition mutates `Desc`.
type ActivitySig = (u64, u64, u64, u32, u8, bool, bool);

/// Reactor-only spin suppression for a superseded watch that fired without
/// progress on the current socket. Keeps `Desc.selections` intact so OTP
/// `driver_select` subscriptions survive `FDOPEN` role switches.
struct SupersededMute {
    watch: WatchId,
    until_sig: ActivitySig,
    until_time: Option<Instant>,
}

/// The driver descriptor (`inet_descriptor` + `tcp_descriptor` / `udp_descriptor`).
struct Desc {
    proto: InetProto,
    custody: Arc<FdCustodyTable>,
    /// The port word, which names the port in `custody`.
    port_key: u64,
    /// What `socket` is selected through. Declared first: the registration ends
    /// before the socket closes.
    event_fd: Option<EventFd>,
    socket: Option<Arc<OwnedFd>>,
    family: Option<Family>,
    state: u32,
    opts: Opts,
    op_ref: u16,
    /// The one queued connect / receive (`INET_MAX_ASYNC = 1`).
    op: Option<AsyncOp>,
    /// Waiting accepts, in arrival order.
    accepts: VecDeque<AsyncOp>,
    /// TCP bytes read and not yet delivered.
    input: tcp::RecvBuf,
    /// `i_bufsz`: how much input the receive buffer holds. It starts at `buffer`
    /// (or a receive's length) when the buffer is empty, grows to fit a packet
    /// whose length is known, and grows to `packet_size` once when one packet
    /// of unknown length fills it.
    input_cap: usize,
    /// `http_state`: inside an HTTP header block.
    http_state: bool,
    /// TCP output not yet written; the front chunk may be partly written.
    output: VecDeque<Vec<u8>>,
    output_offset: usize,
    output_len: usize,
    /// The sender of the command being handled, or of the blocked one.
    caller: Option<Caller>,
    /// The port is busy because output crossed the high watermark.
    busy: bool,
    send_deadline: Option<Instant>,
    /// Processes waiting for `{empty_out_q, S}`.
    subscribers: Vec<RawWord>,
    stats: Stats,
    close: CloseFlags,
    fake_name: Option<Addr>,
    fake_peer: Option<Addr>,
    /// `event_mask`: the modes last selected, whatever descriptor they went to.
    event_mask: u8,
    /// What the poller watches for this port (`driver_select`).
    selections: Vec<Selection>,
    /// Incremented whenever `selections` changes so the reactor knows when to rebuild.
    selections_rev: u64,
    /// Reactor-only temporary mutes for non-progressing superseded watches.
    superseded_mutes: Vec<SupersededMute>,
    /// Incremented whenever `superseded_mutes` changes so the reactor rebuilds.
    mute_rev: u64,
    /// Incremented on host `control`, `command`, `flush`, and `process_exit`.
    port_rev: u64,
    /// Monotonic counter incremented when `OPEN` or `FDOPEN` installs a socket.
    fd_epoch: u64,
    /// Original driver-allocated socket (`OPEN`) retained until the port drops
    /// so in-port descriptor role switches (`GETFD` + `FDOPEN`) never close `F0`.
    original_socket: Option<Arc<OwnedFd>>,
    /// Requests a dirty worker runs in the `netns` namespace: at most one
    /// `OPEN`, and any number of `GETIFADDRS`. A request leaves this list once,
    /// when its work is done, when another request supersedes it, when the
    /// port starts to close, or when its caller exits.
    pending_netns: Vec<PendingNetns>,
    /// How requests that left ended, until [`InetPort::publish_netns`] tells
    /// their callers.
    settled_netns: Vec<(PendingNetns, Result<Vec<u8>, u32>)>,
    /// The descriptor number `FDOPEN` was given, which `GETFD` reports.
    donor_fd: Option<i32>,
    /// `IGNOREFD`: readiness is not watched and sends only queue.
    ignored: bool,
    /// A port that closes behind queued output reads nothing more, until it is
    /// gone.
    closing: Closing,
    /// TCP: the file being sent (`TCP_ADDF_SENDFILE`); ordinary sends only queue
    /// meanwhile. As in OTP, an abort leaves it in place until the port stops.
    sendfile: Option<tcp::Sendfile>,
    /// UDP: the connected peer.
    remote: Option<Addr>,
    /// UDP: the port timer a receive arms (`driver_set_timer`).
    timer: Option<Instant>,
    /// A port command left the busy state while the port table held the port;
    /// the reactor tells the table.
    deferred_unbusy: bool,
    /// Audits of a command outside [`InetHost::around_command`], which the
    /// reactor makes.
    deferred_denied: Vec<NetDenied>,
    /// Reactors to wake once the port's lock is released.
    wakes: PendingWakes,
}

/// How the driver ends its port.
#[derive(Clone, Debug)]
struct Exit {
    reason: Term,
    /// `driver_exit` unlinks the connected process first; `driver_failure` does not.
    unlink_owner: bool,
}

impl Desc {
    /// A descriptor outside any port.
    #[cfg(test)]
    fn new(proto: InetProto) -> Self {
        Self::for_port(proto, Arc::default(), testing::PORT.0)
    }

    fn for_port(proto: InetProto, custody: Arc<FdCustodyTable>, port_key: u64) -> Self {
        Self {
            proto,
            custody,
            port_key,
            event_fd: None,
            socket: None,
            family: None,
            state: STATE_CLOSED,
            opts: Opts::new(proto),
            op_ref: 0,
            op: None,
            accepts: VecDeque::new(),
            input: tcp::RecvBuf::default(),
            input_cap: 0,
            http_state: false,
            output: VecDeque::new(),
            output_offset: 0,
            output_len: 0,
            caller: None,
            busy: false,
            send_deadline: None,
            subscribers: Vec::new(),
            stats: Stats::default(),
            close: CloseFlags::default(),
            fake_name: None,
            fake_peer: None,
            event_mask: 0,
            selections: Vec::new(),
            selections_rev: 0,
            superseded_mutes: Vec::new(),
            mute_rev: 0,
            port_rev: 0,
            fd_epoch: 0,
            original_socket: None,
            pending_netns: Vec::new(),
            settled_netns: Vec::new(),
            donor_fd: None,
            ignored: false,
            closing: Closing::No,
            sendfile: None,
            remote: None,
            timer: None,
            deferred_unbusy: false,
            deferred_denied: Vec::new(),
            wakes: PendingWakes::default(),
        }
    }

    fn is_open(&self) -> bool {
        self.state & F_OPEN != 0
    }

    fn is_connected(&self) -> bool {
        self.state & STATE_CONNECTED == STATE_CONNECTED
    }

    fn next_id(&mut self) -> u16 {
        let id = self.op_ref;
        self.op_ref = self.op_ref.wrapping_add(1);
        id
    }

    /// `erl_inet_close`: drops the descriptor and its subscribers. A descriptor
    /// from `FDOPEN` (`prebound`) is not closed: it keeps its socket and state.
    fn close_socket(&mut self) {
        self.subscribers.clear();
        self.deselect();
        if self.donor_fd.is_none() {
            self.event_fd = None;
            self.socket = None;
            self.state = STATE_CLOSED;
        }
    }

    /// Makes `fd`, a socket the port created or accepted, its socket.
    fn install_socket(&mut self, fd: OwnedFd) {
        let fd = Arc::new(fd);
        let raw = fd.as_raw_fd();
        self.fd_epoch = self.fd_epoch.wrapping_add(1);
        self.donor_fd = None;
        // A new descriptor is never refused.
        self.event_fd =
            FdHandle::open_fresh(&self.custody, raw, fd_inode_identity(raw).ok()).map(|handle| {
                EventFd {
                    handle: Arc::new(handle),
                    target: PollTargetFd::Owned(Arc::clone(&fd)),
                }
            });
        self.socket = Some(fd);
    }

    /// `sock_select`: sets or clears `mode` in the event mask and in the current
    /// socket's registration. Without a socket only the mask changes.
    fn sock_select(&mut self, mode: u8, on: bool) {
        if on {
            self.event_mask |= mode;
        } else {
            self.event_mask &= !mode;
        }
        let Some(fd) = &self.event_fd else {
            return;
        };
        let event = fd.handle.key().fd;
        let at = match self.selections.iter().position(|s| s.event() == event) {
            Some(at) => at,
            None if on => {
                self.selections.push(Selection {
                    fd: fd.clone(),
                    epoch: self.fd_epoch,
                    watches: ClassicWatches::default(),
                });
                self.selections.len() - 1
            }
            None => return,
        };
        let selection = &mut self.selections[at];
        let before = selection.watches;
        let mut changed = selection.rebind(fd, self.port_key, self.fd_epoch);
        let (read, write) = (mode & SEL_READ != 0, mode & SEL_WRITE != 0);
        if on {
            self.wakes
                .merge(selection.select(self.port_key, read, write));
        } else {
            selection.deselect(read, write);
        }
        changed |= selection.watches != before;
        if selection.watches.is_empty() {
            self.selections.swap_remove(at);
            changed = true;
        }
        if changed {
            self.selections_rev = self.selections_rev.wrapping_add(1);
        }
    }

    /// The selection of the current socket.
    fn current_selection(&self) -> Option<&Selection> {
        let event = self.event_fd.as_ref()?.handle.key().fd;
        self.selections
            .iter()
            .find(|s| s.event() == event && s.epoch == self.fd_epoch)
    }

    fn clear_selections(&mut self) {
        if !self.selections.is_empty() {
            self.selections.clear();
            self.selections_rev = self.selections_rev.wrapping_add(1);
        }
        self.superseded_mutes.clear();
    }

    /// `desc_close` / a prebound `erl_inet_close`: the current socket is no longer
    /// watched and the event mask is cleared.
    fn deselect(&mut self) {
        self.sock_select(SEL_READ | SEL_WRITE, false);
        self.event_mask = 0;
    }

    fn socket_family(&self) -> Option<Family> {
        self.family
    }

    /// The requests both drivers share (`inet_ctl`).
    fn inet_ctl(&mut self, cx: &mut Ctx<'_>, cmd: u32, data: &[u8]) -> Result<Vec<u8>, u32> {
        match cmd {
            req::SUBSCRIBE => return self.subscribe(cx, data),
            req::GETSTAT => return self.getstat(data),
            _ => {}
        }
        let out = match cmd {
            req::GETOPTS => match opts::get(self, data) {
                Some(reply) => reply,
                None => error("einval"),
            },
            req::SETOPTS => match opts::set(self, cx, data) {
                Some(tail) => {
                    if self.proto == InetProto::Tcp {
                        self.after_setopts(cx, tail);
                    }
                    ok(&[])
                }
                None => error("einval"),
            },
            req::GETSTATUS => ok(&self.state.to_be_bytes()),
            req::GETTYPE => self.gettype(),
            req::GETFD => match &self.socket {
                Some(fd) if self.is_open() => {
                    let raw = self.donor_fd.unwrap_or_else(|| fd.as_raw_fd());
                    ok(&raw.to_be_bytes())
                }
                _ => error("einval"),
            },
            req::FDOPEN => self.fdopen(cx, data),
            req::IGNOREFD => {
                if !self.is_connected() {
                    return Ok(error("enotconn"));
                }
                match (self.proto, data, self.ignored) {
                    (InetProto::Tcp, [1], false) => {
                        self.sock_select(SEL_READ | SEL_WRITE, false);
                        self.ignored = true;
                    }
                    (InetProto::Tcp, [0], true) => {
                        self.ignored = false;
                        let mode = (u8::from(self.wants_input()) * SEL_READ)
                            | (u8::from(self.output_len > 0 || self.sendfile.is_some())
                                * SEL_WRITE);
                        if mode != 0 {
                            self.sock_select(mode, true);
                        }
                    }
                    _ => return Ok(error("einval")),
                }
                ok(&[])
            }
            req::GETHOSTNAME => {
                if data.is_empty() {
                    ok(rustix::system::uname().nodename().to_bytes())
                } else {
                    error("einval")
                }
            }
            req::GETSERVBYNAME => reply(inet_drv_ctl::getservbyname(data)),
            req::GETSERVBYPORT => reply(inet_drv_ctl::getservbyport(data)),
            req::GETIFLIST | req::GETIFADDRS | req::IFGET | req::IFSET => {
                let Some(fd) = self.socket.as_ref().filter(|_| self.is_open()) else {
                    return Ok(error("exbadport"));
                };
                let fd = fd.as_fd();
                match cmd {
                    req::GETIFLIST => reply(inet_drv_ctl::getiflist(fd)),
                    req::GETIFADDRS => reply(self.in_netns(inet_drv_ctl::getifaddrs)),
                    req::IFGET => reply(inet_drv_ctl::ifget(fd, data)),
                    _ => reply(inet_drv_ctl::ifset(fd, data).map(|()| Vec::new())),
                }
            }
            req::PEER => self.peer(),
            req::NAME => self.name(),
            req::SETPEER | req::SETNAME => {
                let fake = if data.is_empty() {
                    None
                } else if data.len() < 2 {
                    return Ok(error("einval"));
                } else {
                    match addr::decode(self.socket_family(), data) {
                        Ok((addr, _)) => Some(addr),
                        Err(e) => return Ok(error(e)),
                    }
                };
                if cmd == req::SETPEER {
                    self.fake_peer = fake;
                } else {
                    self.fake_name = fake;
                }
                ok(&[])
            }
            req::GETLADDRS | req::GETPADDRS => self.local_or_peer_addrs(cmd, data),
            req::BIND => self.bind(cx, data),
            _ => error("exbadport"),
        };
        Ok(out)
    }

    fn getstat(&self, data: &[u8]) -> Result<Vec<u8>, u32> {
        let mut total = 1usize;
        for &code in data {
            total = total.saturating_add(match code {
                9 | 10 => 9,
                _ => 5,
            });
        }
        if total > INET_MAX_OPT_BUFFER {
            return Ok(Vec::new());
        }
        let s = &self.stats;
        let mut out = Vec::with_capacity(total);
        out.push(REP_OK);
        for &code in data {
            out.push(code);
            let value: u64 = match code {
                1 => s.recv_cnt,
                2 => s.recv_max,
                3 => s.recv_avg as u64,
                4 => s.recv_dvi.abs() as u64,
                5 => s.send_cnt,
                6 => s.send_max,
                7 => s.send_avg as u64,
                8 => self.output_len as u64,
                9 | 10 => {
                    let oct = if code == 9 { s.recv_oct } else { s.send_oct };
                    out.extend_from_slice(&oct.to_be_bytes());
                    continue;
                }
                _ => return Err(dreamvm_core_word::ATOM_BADARG),
            };
            out.extend_from_slice(&(value as u32).to_be_bytes());
        }
        Ok(out)
    }

    fn subscribe(&mut self, cx: &Ctx<'_>, data: &[u8]) -> Result<Vec<u8>, u32> {
        let total = 1usize.saturating_add(data.len().saturating_mul(5));
        if total > INET_MAX_OPT_BUFFER {
            return Ok(Vec::new());
        }
        let mut out = Vec::with_capacity(total);
        out.push(REP_OK);
        for &code in data {
            if code != 1 {
                return Err(dreamvm_core_word::ATOM_BADARG);
            }
            out.push(1);
            out.extend_from_slice(&(self.output_len as u32).to_be_bytes());
            if self.output_len > 0 && cx.caller.as_pid().is_some() {
                self.subscribers.push(cx.caller);
            }
        }
        Ok(out)
    }

    fn gettype(&self) -> Vec<u8> {
        let (Some(family), true) = (self.family, self.is_open()) else {
            return error("einval");
        };
        let kind: u32 = match self.proto {
            InetProto::Tcp => 1,
            InetProto::Udp => 2,
        };
        let mut out = vec![REP_OK];
        out.extend_from_slice(&u32::from(family.code()).to_be_bytes());
        out.extend_from_slice(&kind.to_be_bytes());
        out
    }

    fn peer(&self) -> Vec<u8> {
        if self.state & F_ACTIVE == 0 {
            return error("enotconn");
        }
        if let Some(fake) = &self.fake_peer {
            return addr_reply(fake);
        }
        let Some(fd) = &self.socket else {
            return error("ebadf");
        };
        kernel_addr_reply(peer_name(fd.as_ref()))
    }

    fn name(&self) -> Vec<u8> {
        if let Some(fake) = &self.fake_name {
            return addr_reply(fake);
        }
        let Some(fd) = &self.socket else {
            return error("ebadf");
        };
        kernel_addr_reply(socket_name(fd.as_ref()))
    }

    fn local_or_peer_addrs(&self, cmd: u32, data: &[u8]) -> Vec<u8> {
        if data.len() != 4 {
            return error("einval");
        }
        let (Some(fd), true) = (&self.socket, self.is_open()) else {
            return error("exbadport");
        };
        let found = if cmd == req::GETLADDRS {
            socket_name(fd.as_ref())
        } else {
            peer_name(fd.as_ref())
        };
        match found {
            Ok(bytes) if bytes.is_empty() => ok(&[]),
            found => kernel_addr_reply(found),
        }
    }

    fn bind(&mut self, cx: &mut Ctx<'_>, data: &[u8]) -> Vec<u8> {
        if data.len() < 2 {
            return error("einval");
        }
        if self.state != STATE_OPEN {
            return error("exbadport");
        }
        let Some(fd) = self.socket.clone() else {
            return error("exbadport");
        };
        let addr = match addr::decode(self.socket_family(), data) {
            Ok((addr, _)) => addr,
            Err(e) => return error(e),
        };
        let ip_sock = match &addr {
            Addr::Ip(sa) => Some(*sa),
            Addr::Local(_) => None,
        };
        if !cx.permit(current_core_socket_registry().net_bind_verdict(ip_sock)) {
            return error("eacces");
        }
        let req_port = addr.port();
        let is_local = matches!(addr, Addr::Local(_));
        let Some(addr) = addr.os() else {
            return error("einval");
        };
        if let Err(e) = rustix::net::bind(fd.as_ref(), &addr) {
            return errno_reply(e);
        }
        // Only query the kernel when binding an ephemeral IP port; once `bind`
        // succeeded, a `getsockname` failure never turns a committed bind into
        // an error (matching OTP `inet_drv.c`).
        let port = if req_port != 0 || is_local {
            req_port
        } else {
            socket_name(fd.as_ref())
                .ok()
                .and_then(|name| addr::from_sockaddr(&name))
                .map_or(0, |a| a.port())
        };
        ok(&port.to_be_bytes())
    }

    /// `OPEN`: `[Family, Type, Protocol]`.
    fn open(&mut self, cx: &mut Ctx<'_>, data: &[u8]) -> Vec<u8> {
        match self.check_open(cx, data) {
            Ok(spec) => {
                let created = self.in_netns(|| spec.create());
                self.finish_open(spec.family, created)
            }
            Err(reply) => reply,
        }
    }

    /// The socket `OPEN` is to create, or the reply that refuses the request.
    fn check_open(&self, cx: &mut Ctx<'_>, data: &[u8]) -> Result<SocketSpec, Vec<u8>> {
        let [af, kind, proto] = *data else {
            return Err(error("einval"));
        };
        let Some(family) = Family::from_code(af) else {
            return Err(error("eafnosupport"));
        };
        let is_ip = matches!(family, Family::Inet | Family::Inet6);
        if !cx.permit(current_core_socket_registry().net_open_verdict(is_ip, false)) {
            return Err(error("eacces"));
        }
        let (want_kind, sock_type, protocols): (u8, _, &[u8]) = match self.proto {
            InetProto::Tcp => (1, rustix::net::SocketType::STREAM, &[0, 1, 4]),
            InetProto::Udp => (2, rustix::net::SocketType::DGRAM, &[0, 2]),
        };
        if kind != want_kind {
            return Err(error("einval"));
        }
        if !protocols.contains(&proto) {
            return Err(error("eprotonosupport"));
        }
        if self.state != STATE_CLOSED {
            return Err(error("exbadseq"));
        }
        if self.pending_netns.iter().any(|p| p.open.is_some()) {
            return Err(error("ealready"));
        }
        let protocol = match (family, proto) {
            (Family::Local, _) | (_, 0) => None,
            (_, 1) => Some(rustix::net::ipproto::TCP),
            (_, 2) => Some(rustix::net::ipproto::UDP),
            _ => rustix::net::Protocol::from_raw(
                std::num::NonZeroU32::new(262).unwrap_or(std::num::NonZeroU32::MIN),
            )
            .into(),
        };
        Ok(SocketSpec {
            family,
            kind: sock_type,
            protocol,
        })
    }

    /// Installs the socket created for `OPEN`.
    fn finish_open(&mut self, family: Family, created: std::io::Result<OwnedFd>) -> Vec<u8> {
        match created {
            Ok(fd) => {
                self.install_socket(fd);
                self.family = Some(family);
                self.state = STATE_OPEN;
                self.select_active_datagrams();
                ok(&[])
            }
            Err(e) => io_error_reply(&e),
        }
    }

    /// The `netns` option's network namespace file, if one is set and the
    /// network policy lets the port use it.
    fn netns(&self) -> std::io::Result<Option<&[u8]>> {
        match &self.opts.netns {
            Some(_) if !current_core_socket_registry().is_net_unrestricted() => {
                Err(std::io::Error::from_raw_os_error(libc::EACCES))
            }
            netns => Ok(netns.as_deref()),
        }
    }

    /// Runs `f` in the `netns` option's network namespace, if one is set.
    fn in_netns<T: Send>(
        &self,
        f: impl FnOnce() -> std::io::Result<T> + Send,
    ) -> std::io::Result<T> {
        match self.netns()? {
            Some(path) => in_network_namespace(path, f),
            None => f(),
        }
    }

    /// Checks an `OPEN` or `GETIFADDRS` request and leaves its `netns` work to
    /// the caller, as a [`PendingNetns`]. `Err` is the request's result.
    fn defer_netns(
        &mut self,
        cx: &mut Ctx<'_>,
        cmd: u32,
        data: &[u8],
        deferral: &NetnsDeferral<'_>,
    ) -> Result<NetnsWork, Result<Vec<u8>, u32>> {
        if self.closing != Closing::No {
            return Err(Err(ATOM_BADARG));
        }
        let spec = if cmd == req::OPEN {
            Some(self.check_open(cx, data).map_err(Ok)?)
        } else if self.is_open() && self.socket.is_some() {
            None
        } else {
            return Err(Ok(error("exbadport")));
        };
        let path = self.netns().map_err(|e| Ok(io_error_reply(&e)))?;
        let path = path.unwrap_or_default().to_vec();
        let request_id = deferral.request_id;
        self.pending_netns.push(PendingNetns {
            request_id,
            caller: cx.caller,
            open: spec.map(|spec| PendingOpen {
                family: spec.family,
                netns_gen: self.fd_epoch,
            }),
            tracers: deferral.tracers.to_vec(),
            job: deferral.job.clone(),
        });
        cx.host
            .netns_waiters()
            .insert((cx.caller.0, request_id), self.port_key);
        Ok((path, spec))
    }

    /// Where the pending request `request_id` is.
    fn netns_at(&self, request_id: u64) -> Option<usize> {
        self.pending_netns
            .iter()
            .position(|p| p.request_id == request_id)
    }

    /// Removes the pending request at `at`, whose job cannot start from here
    /// on: no worker begins work for a request that is gone.
    fn take_netns(&mut self, at: usize) -> PendingNetns {
        self.pending_netns[at].job.revoke();
        self.pending_netns.swap_remove(at)
    }

    /// Ends the pending request at `at`.
    fn settle_netns(&mut self, at: usize, outcome: Result<Vec<u8>, u32>) {
        let request = self.take_netns(at);
        self.settled_netns.push((request, outcome));
    }

    /// The port starts to close: no pending request succeeds anymore.
    fn abort_netns(&mut self) {
        while !self.pending_netns.is_empty() {
            self.settle_netns(0, Err(ATOM_BADARG));
        }
    }

    /// Ends the pending `OPEN` after `cmd`, if that closed the port's socket or
    /// installed another.
    fn supersede_netns_open(&mut self, cmd: u32) {
        let superseded = self.pending_netns.iter().position(|p| {
            p.open
                .is_some_and(|open| cmd == req::CLOSE || open.netns_gen != self.fd_epoch)
        });
        if let Some(at) = superseded {
            self.settle_netns(at, Ok(error("exbadseq")));
        }
    }

    /// Duplicates the donor `raw` and registers the number for the duplicate's
    /// socket, if `check` accepts it. The number may be closed and reused
    /// meanwhile: a duplicate of the earlier socket is then given up and the
    /// donor examined again, so that it never ends the registration of the
    /// socket that has the number by now.
    fn open_donor(
        &self,
        cx: &Ctx<'_>,
        raw: i32,
        check: impl Fn(&OwnedFd) -> Result<(), Vec<u8>>,
    ) -> Result<(OwnedFd, FdHandle, Option<FdIdentity>), Vec<u8>> {
        const MAX_TRIES: usize = 8;
        for _ in 0..MAX_TRIES {
            let seen = self.custody.lock().lifetime_generation(raw);
            let fd = cx.host.dup_own_fd(raw).map_err(errno_reply)?;
            #[cfg(test)]
            {
                let race = self.custody.after_donor_dup.lock().expect("hook").take();
                race.into_iter().for_each(|race| race());
            }
            let identity = fd_inode_identity(fd.as_raw_fd()).ok();
            if fd_inode_identity(raw).ok() != identity {
                continue;
            }
            check(&fd)?;
            match FdHandle::open_donor(&self.custody, raw, seen, identity) {
                Ok(handle) => return Ok((fd, handle, identity)),
                Err(DonorRefused::Changed) => {}
                Err(DonorRefused::Ambiguous) => {
                    return Err(errno_reply(rustix::io::Errno::BUSY));
                }
            }
        }
        Err(errno_reply(rustix::io::Errno::AGAIN))
    }

    /// `FDOPEN`: `[Family, Type, Fd:32]` or `[Family, Type, Fd:32, Bound:32]`. The port
    /// works on its own duplicate of the descriptor and never closes the donor's
    /// (`prebound`); `GETFD` keeps answering the donor's number.
    fn fdopen(&mut self, cx: &mut Ctx<'_>, data: &[u8]) -> Vec<u8> {
        if data.len() != 6 && data.len() != 10 {
            return error("einval");
        }
        let Some(family) = Family::from_code(data[0]) else {
            return error("eafnosupport");
        };
        let is_ip = matches!(family, Family::Inet | Family::Inet6);
        if !cx.permit(current_core_socket_registry().net_open_verdict(is_ip, true)) {
            return error("eacces");
        }
        let want_kind = match self.proto {
            InetProto::Tcp => 1,
            InetProto::Udp => 2,
        };
        if data[1] != want_kind {
            return error("einval");
        }
        let Some(raw) = be32(&data[2..]).map(|fd| fd as i32) else {
            return error("einval");
        };
        let bound = data.len() == 6 || be32(&data[6..]).is_some_and(|b| b != 0);
        let check = |fd: &OwnedFd| {
            if !bound {
                return Ok(());
            }
            match socket_name(fd) {
                Ok(name) if addr::from_sockaddr(&name).map(|a| a.family()) == Some(family) => {
                    Ok(())
                }
                Ok(_) => Err(error("einval")),
                Err(e) => Err(io_error_reply(&e)),
            }
        };
        let (fd, handle, identity) = match self.open_donor(cx, raw, check) {
            Ok(donor) => donor,
            Err(reply) => return reply,
        };
        if let Err(e) = rustix::io::ioctl_fionbio(&fd, true) {
            return errno_reply(e);
        }
        self.state = STATE_OPEN;
        if self.proto == InetProto::Tcp && peer_name(&fd).is_ok_and(|peer| !peer.is_empty()) {
            self.state = STATE_CONNECTED;
        }
        // `inet_ctl_fdopen` (`inet_drv.c`) overwrites `desc->s` and `desc->event`
        // without closing the original driver-allocated socket, cancelling queued
        // operations/timers, or arming TCP `SEL_READ`; only UDP arms
        // `select_active_datagrams`. Retain at most the original driver-allocated
        // socket (`OPEN`) for role switches, while polling `FDOPEN` donor ordinals
        // directly without holding extra `OwnedFd` duplicates across superseded donors.
        let new_sock = Arc::new(fd);
        self.fd_epoch = self.fd_epoch.wrapping_add(1);
        if let Some(old) = self.socket.replace(new_sock)
            && self.donor_fd.is_none()
            && self.original_socket.is_none()
        {
            self.original_socket = Some(old);
        }
        self.family = Some(family);
        self.donor_fd = Some(raw);
        let fd = self.event_fd.insert(EventFd {
            handle: Arc::new(handle),
            target: PollTargetFd::Unowned {
                fd: raw,
                origin_inode: identity,
            },
        });
        if let Some(at) = self.selections.iter().position(|s| s.event() == raw) {
            self.selections[at].rebind(fd, self.port_key, self.fd_epoch);
            if self.selections[at].watches.is_empty() {
                self.selections.swap_remove(at);
            }
            self.selections_rev = self.selections_rev.wrapping_add(1);
        }
        self.select_active_datagrams();
        ok(&[])
    }

    /// `packet_inet_ctl` OPEN and FDOPEN: an active `udp_inet` socket reads at once.
    fn select_active_datagrams(&mut self) {
        if self.proto == InetProto::Udp && self.opts.is_active() {
            self.sock_select(SEL_READ, true);
        }
    }

    fn earliest_deadline(&self) -> Option<Instant> {
        [
            self.timer,
            self.op.and_then(|op| op.deadline),
            self.accepts.iter().filter_map(|op| op.deadline).min(),
            self.send_deadline,
        ]
        .into_iter()
        .flatten()
        .min()
    }

    /// A port command left work, which the port table's locks kept it from
    /// doing, to the reactor.
    fn has_deferred(&self) -> bool {
        self.deferred_unbusy || !self.deferred_denied.is_empty() || self.closing == Closing::Drained
    }

    /// Whether some descriptor still reports to this port when it can write.
    fn write_is_watched(&self) -> bool {
        self.selections.iter().any(|s| {
            s.watches.write.is_some() && {
                let key = s.fd.handle.key();
                let owned = s.fd.handle.custody().owned_classic(key, s.watches);
                owned.write.is_some()
            }
        })
    }

    /// The port closes behind output that nothing will have it write: its
    /// write select was taken over, or its donor is gone.
    fn close_is_stranded(&self) -> bool {
        self.closing == Closing::Flushing && !self.write_is_watched()
    }

    /// Snapshot of all fields that alter what the reactor polls or wakes for.
    fn reactor_sig(&self) -> (u64, u64, Option<Instant>, bool, Closing) {
        (
            self.selections_rev,
            self.mute_rev,
            self.earliest_deadline(),
            self.has_deferred(),
            self.closing,
        )
    }

    fn activity_sig(&self) -> ActivitySig {
        (
            self.port_rev,
            self.selections_rev,
            self.fd_epoch,
            self.state,
            self.event_mask,
            self.ignored,
            self.closing != Closing::No,
        )
    }

    fn poll_deadline(&self, now: Option<Instant>) -> Option<Instant> {
        let mut dl = self.earliest_deadline();
        if !self.superseded_mutes.is_empty() {
            let now = now.unwrap_or_else(Instant::now);
            let sig = self.activity_sig();
            for m in &self.superseded_mutes {
                if m.until_sig == sig
                    && let Some(t) = m.until_time
                    && now < t
                {
                    dl = Some(dl.map_or(t, |cur| cur.min(t)));
                }
            }
        }
        dl
    }

    fn upsert_superseded_mute(
        &mut self,
        watch: WatchId,
        until_sig: ActivitySig,
        until_time: Option<Instant>,
    ) {
        let mute = SupersededMute {
            watch,
            until_sig,
            until_time,
        };
        match self.superseded_mutes.iter_mut().find(|m| m.watch == watch) {
            Some(m) if m.until_sig == until_sig && m.until_time == until_time => return,
            Some(m) => *m = mute,
            None => self.superseded_mutes.push(mute),
        }
        self.mute_rev = self.mute_rev.wrapping_add(1);
    }

    /// Lifts the mutes that ran out or that the port's activity since ended.
    fn expire_mutes(&mut self, now: Instant) {
        if self.superseded_mutes.is_empty() {
            return;
        }
        let sig = self.activity_sig();
        let before = self.superseded_mutes.len();
        self.superseded_mutes
            .retain(|m| m.until_sig == sig && m.until_time.is_none_or(|t| now < t));
        if self.superseded_mutes.len() != before {
            self.mute_rev = self.mute_rev.wrapping_add(1);
        }
    }

    /// Appends what the reactor should wait for into `out` and returns the
    /// earliest deadline, and whether the port has work for the reactor now. A
    /// closing port takes no more input.
    fn fill_interest(&self, port_idx: usize, out: &mut Vec<WatchSlot>) -> (Option<Instant>, bool) {
        let now = (!self.superseded_mutes.is_empty()).then(Instant::now);
        let sig = self.activity_sig();
        let muted = |watch: &WatchId| {
            now.is_some_and(|now| {
                self.superseded_mutes.iter().any(|m| {
                    m.watch == *watch && m.until_sig == sig && m.until_time.is_none_or(|t| now < t)
                })
            })
        };
        for s in &self.selections {
            let watches = ClassicWatches {
                read: s
                    .watches
                    .read
                    .filter(|w| self.closing == Closing::No && !muted(w)),
                write: s.watches.write.filter(|w| !muted(w)),
            };
            if !watches.is_empty() {
                out.push(WatchSlot {
                    port_idx,
                    key: s.fd.handle.key(),
                    watches,
                    target: s.fd.target.clone(),
                });
            }
        }
        let has_work = self.has_deferred() || self.close_is_stranded();
        (self.poll_deadline(now), has_work)
    }

    /// The fired watches that still select. The reactor polled without the
    /// descriptor: a direction deselected, taken over or superseded since then
    /// reports nothing, as `driver_select` drops its pending events.
    fn live_watches(&self, f: &Fired) -> ClassicWatches {
        let Some(s) = self.selections.iter().find(|s| s.fd.handle.key() == f.key) else {
            return ClassicWatches::default();
        };
        let selected = ClassicWatches {
            read: f.watches.read.filter(|&w| s.watches.read == Some(w)),
            write: f.watches.write.filter(|&w| s.watches.write == Some(w)),
        };
        if selected.is_empty() {
            return selected;
        }
        s.fd.handle.custody().owned_classic(f.key, selected)
    }

    /// Drops the selects on donors that the reactor found closed or reused.
    fn drop_invalid_donors(&mut self, fired: &[Fired]) {
        let before = self.selections.len();
        for f in fired.iter().filter(|f| f.nval) {
            if !self.live_watches(f).is_empty() {
                self.selections
                    .retain(|s| s.fd.handle.key() != f.key || s.fd.target.is_owned());
            }
        }
        if self.selections.len() != before {
            self.selections_rev = self.selections_rev.wrapping_add(1);
        }
    }

    /// Polling has kept failing with `err`: whoever waits for readiness hears
    /// of it. The socket stays open and selected, so active mode and queued
    /// output go on if polling recovers; only a `sendfile` ends its connection,
    /// and a closing port gives up its queue.
    fn poll_failed(&mut self, cx: &mut Ctx<'_>, err: rustix::io::Errno) {
        if self.closing != Closing::No {
            self.clear_output();
        } else if self.proto == InetProto::Tcp {
            self.tcp_poll_failed(cx, err);
        } else if !self.opts.is_active() && self.event_mask & SEL_READ != 0 {
            self.udp_recv_failed(cx, err);
        }
    }

    /// Readiness and timeouts from the reactor.
    fn on_event(&mut self, cx: &mut Ctx<'_>, fired: &[Fired], now: Instant) {
        self.expire_mutes(now);
        self.drop_invalid_donors(fired);
        if self.close_is_stranded() {
            self.clear_output();
        }
        let live: Vec<ClassicWatches> = fired
            .iter()
            .filter(|f| !f.nval)
            .map(|f| self.live_watches(f))
            .collect();
        let ready = Ready {
            readable: self.closing == Closing::No && live.iter().any(|w| w.read.is_some()),
            writable: live.iter().any(|w| w.write.is_some()),
        };
        let prev_state = self.state;
        let prev_recv_cnt = self.stats.recv_cnt;
        let prev_recv_oct = self.stats.recv_oct;
        let prev_input_len = self.input.len();
        let prev_output_len = self.output_len;
        let prev_send_oct = self.stats.send_oct;
        let prev_sendfile_active = self.sendfile.is_some();
        // An accepted connection's message is queued once its port is open.
        let queued = |cx: &Ctx<'_>| cx.sends.len() + cx.pending_accepts.len();
        let prev_queued = queued(cx);

        match self.proto {
            InetProto::Tcp => self.tcp_event(cx, ready, now),
            InetProto::Udp => self.udp_event(cx, ready, now),
        }

        self.expire_mutes(now);
        let sig_after = self.activity_sig();

        // Suppress level-triggered reactor spin on superseded watches without
        // mutating `self.selections` (preserving OTP `driver_select` state across
        // `FDOPEN` role switches). If `Desc` cannot act on that readiness until
        // mutated or `cur` already watches that mode directly, mute until
        // `activity_sig` changes; if only the superseded watch drives an active
        // wait on `cur` (`active_pending_accept`), back off briefly (`2ms`).
        if !live.is_empty() {
            let current = self.current_selection().map(|s| s.watches);
            let current = current.unwrap_or_default();
            let read_progressed = self.stats.recv_cnt != prev_recv_cnt
                || self.stats.recv_oct != prev_recv_oct
                || self.input.len() != prev_input_len
                || queued(cx) != prev_queued
                || self.state != prev_state
                || cx.exit.is_some();
            let write_progressed = self.output_len != prev_output_len
                || self.stats.send_oct != prev_send_oct
                || (self.sendfile.is_some() != prev_sendfile_active)
                || queued(cx) != prev_queued
                || self.state != prev_state
                || cx.exit.is_some();

            let can_act_read = self.closing == Closing::No
                && !self.ignored
                && match self.proto {
                    InetProto::Tcp => {
                        (self.state & F_ACC != 0) || (self.is_connected() && self.wants_input())
                    }
                    InetProto::Udp => self.is_open() && self.wants_input(),
                };
            let retry_read = can_act_read && current.read.is_none();

            let can_act_write = !self.ignored
                && self.proto == InetProto::Tcp
                && (self.state == STATE_CONNECTING
                    || (self.is_connected() && (self.output_len > 0 || self.sendfile.is_some())));
            let retry_write = can_act_write && current.write.is_none();

            let selects = |watch: WatchId, dir: fn(&ClassicWatches) -> Option<WatchId>| {
                self.selections
                    .iter()
                    .any(|s| dir(&s.watches) == Some(watch))
            };
            let mut mutes = Vec::new();
            for w in &live {
                if let Some(watch) = w.read
                    && !read_progressed
                    && current.read != w.read
                    && selects(watch, |w| w.read)
                {
                    mutes.push((watch, retry_read));
                }
                if let Some(watch) = w.write
                    && !write_progressed
                    && current.write != w.write
                    && selects(watch, |w| w.write)
                {
                    mutes.push((watch, retry_write));
                }
            }
            for (watch, retry) in mutes {
                let until_time = retry.then(|| now + Duration::from_millis(2));
                self.upsert_superseded_mute(watch, sig_after, until_time);
            }
        }
    }

    /// `{inet_async, S, Ref, {error, closed}}` to every queued operation (port stop),
    /// returning any owned/duplicated sockets so the caller drops them outside the lock.
    fn stop(&mut self, cx: &mut Ctx<'_>) -> (Option<Arc<OwnedFd>>, Option<Arc<OwnedFd>>) {
        self.abort_netns();
        if self.proto == InetProto::Tcp {
            self.tcp_close_check(cx);
        } else if let Some(op) = self.op.take() {
            cx.async_error(op, cx.atoms().closed);
        }
        self.input.clear();
        // Closes the duplicated file of a transfer still under way, once the
        // lock is released.
        if let Some(transfer) = self.sendfile.take() {
            cx.released = Some(transfer);
        }
        self.clear_output();
        self.close_socket();
        self.event_fd = None;
        let taken_socket = self.socket.take();
        let taken_original = self.original_socket.take();
        self.state = STATE_CLOSED;
        self.clear_selections();
        (taken_socket, taken_original)
    }

    /// The port is ending: it selects nothing and runs no timer from here on,
    /// while `stop` still has its socket and pending operations.
    fn exiting(&mut self) {
        self.abort_netns();
        self.clear_selections();
        self.event_mask = 0;
        self.timer = None;
        self.send_deadline = None;
        if let Some(op) = self.op.as_mut() {
            op.deadline = None;
        }
        for op in &mut self.accepts {
            op.deadline = None;
        }
    }

    /// The port table closes the port without waiting for its output: readiness
    /// and timers already on their way find nothing to do.
    fn end(&mut self) {
        self.exiting();
        self.closing = Closing::Ending;
    }

    fn clear_output(&mut self) {
        self.output.clear();
        self.output_offset = 0;
        self.output_len = 0;
    }
}

/// Deferred work collected under a port's lock.
struct Ctx<'a> {
    host: &'a Arc<InetHost>,
    port: RawWord,
    binary_io: bool,
    /// The process running the current control call or command.
    caller: RawWord,
    sends: Vec<(Option<RawWord>, DetachedTerm)>,
    /// Connections accepted for waiting callers, whose ports are still to open.
    pending_accepts: Vec<PendingAccepted>,
    /// Set while the port table holds the port (a command runs under it).
    held: Option<Held<'a>>,
    exit: Option<Exit>,
    unbusy: bool,
    /// The flushing port's queue is empty: end it.
    finish_close: bool,
    /// What caller tags decode against.
    code: Arc<CodeServer>,
    /// Audits of what the network policy denied.
    denied: Vec<NetDenied>,
    /// A `sendfile` that ended. Its source may run code of its own when dropped.
    released: Option<tcp::Sendfile>,
}

/// A connection taken off a listener. Its port opens once the listener's locks
/// are released, and then `op`'s caller hears of it.
struct PendingAccepted {
    /// How many of the context's `sends` go out before the caller's message.
    at: usize,
    /// The accept request found the connection waiting: its own reply reports
    /// that the port cannot open.
    immediate: bool,
    op: AsyncOp,
    conn: OwnedFd,
    family: Option<Family>,
    opts: Opts,
}

/// What a command the port table runs while it holds the port gets with it.
#[derive(Clone, Copy)]
struct Held<'a> {
    /// The port's trace sessions, so sends trace from the snapshot instead of
    /// re-entering the held slot.
    tracers: &'a [PortTracer],
    /// The table's host for the call: sends trace through it, after the
    /// `'receive'` event the table reported for the command.
    host: &'a dyn IoTrapHost,
}

impl<'a> Ctx<'a> {
    fn atoms(&self) -> &'a Atoms {
        &self.host.atoms
    }

    fn atom(&self, name: &str) -> u32 {
        self.host.atom(name)
    }

    /// Whether the network policy lets an operation go on. A denial is audited
    /// once the port's locks are released.
    fn permit(&mut self, verdict: Result<(), NetDenied>) -> bool {
        match verdict {
            Ok(()) => true,
            Err(denied) => {
                self.denied.push(denied);
                false
            }
        }
    }

    /// A message to the port's connected process.
    fn send_owner(&mut self, term: Term) {
        self.sends.push((None, term::detach(&term)));
    }

    fn send_pid(&mut self, pid: RawWord, term: Term) {
        self.sends.push((Some(pid), term::detach(&term)));
    }

    fn port_term(&self) -> Term {
        Term::Word(self.port)
    }

    fn tagged(&mut self, tag: u32, rest: Vec<Term>) {
        let mut items = vec![Term::Atom(tag), self.port_term()];
        items.extend(rest);
        self.send_owner(Term::Tuple(items));
    }

    fn error_term(&self, reason: u32) -> Term {
        Term::Tuple(vec![Term::Atom(self.atoms().error), Term::Atom(reason)])
    }

    fn errno_atom(&self, errno: rustix::io::Errno) -> u32 {
        self.atom(&errno_str(errno))
    }

    /// `{inet_async, S, Ref, Status}` to `op`'s caller.
    fn async_reply(&mut self, op: AsyncOp, status: Term) {
        let msg = Term::Tuple(vec![
            Term::Atom(self.atoms().inet_async),
            self.port_term(),
            Term::Int(i64::from(op.id)),
            status,
        ]);
        self.send_pid(op.caller, msg);
    }

    fn async_ok(&mut self, op: AsyncOp, value: Term) {
        let status = Term::Tuple(vec![Term::Atom(self.atoms().ok), value]);
        self.async_reply(op, status);
    }

    fn async_error(&mut self, op: AsyncOp, reason: u32) {
        let status = self.error_term(reason);
        self.async_reply(op, status);
    }

    /// `{inet_reply, S, Status, Tag}` to `caller`, if it sent a tag that decodes.
    fn inet_reply(&mut self, caller: Caller, status: Term) {
        let Some(tag) = caller.tag else {
            return;
        };
        let msg = term::detach_with_tag(&tag, &self.host.atom_table, &self.code, |tag| {
            Term::Tuple(vec![
                Term::Atom(self.atoms().inet_reply),
                self.port_term(),
                status,
                tag,
            ])
        });
        if let Some(msg) = msg {
            self.sends.push((Some(caller.pid), msg));
        }
    }

    fn inet_reply_ok(&mut self, caller: Caller) {
        self.inet_reply(caller, Term::Atom(self.atoms().ok));
    }

    fn inet_reply_error(&mut self, caller: Caller, reason: u32) {
        let status = self.error_term(reason);
        self.inet_reply(caller, status);
    }

    /// `driver_exit(Port, Reason)`: the connected process is unlinked first, so
    /// only other links see the exit.
    fn exit_port(&mut self, reason: u32) {
        self.exit = Some(Exit {
            reason: Term::Atom(reason),
            unlink_owner: true,
        });
    }

    /// `driver_failure_posix`: the port exits with `reason`, links included.
    fn fail_port(&mut self, reason: u32) {
        self.exit = Some(Exit {
            reason: Term::Atom(reason),
            unlink_owner: false,
        });
    }

    /// `driver_monitor_process` on `pid` for this port.
    fn monitor(&self, pid: RawWord) {
        self.host.monitor(pid, self.port);
    }

    /// `driver_demonitor_process` on `pid` for this port.
    fn demonitor(&self, pid: RawWord) {
        self.host.demonitor(pid, self.port);
    }

    /// Releases every accept watch associated with this port.
    fn demonitor_port(&self) {
        self.host.demonitor_port(self.port);
    }
}

/// A driver's last sends, through the [`LastWords`] of the port's end: traced
/// from the snapshot taken as it retired, through the host of whoever ended it.
fn last_sends(words: &LastWords<'_>, sends: Vec<(Option<RawWord>, DetachedTerm)>) {
    for (to, msg) in sends {
        words.send(to.unwrap_or(words.owner()), msg);
    }
}

/// Wakes reactors for a command the port table runs while it holds the port:
/// once the table let go of it, if [`InetHost::around_command`] runs the
/// command, and otherwise now.
fn wake_after_command(wakes: PendingWakes) {
    COMMAND.with_borrow_mut(|scope| {
        if let Some(scope) = scope {
            scope.wakes.merge(wakes);
        }
    });
}

impl InetPort {
    fn lock(&self) -> MutexGuard<'_, Desc> {
        self.desc
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Runs `f` on the descriptor, then applies the work it collected.
    fn with<R>(&self, caller: RawWord, f: impl FnOnce(&mut Desc, &mut Ctx<'_>) -> R) -> R {
        let (result, cx, _wake) = self.run(caller, None, f);
        self.apply(cx);
        result
    }

    /// [`Self::with`] for a command the port table runs while it holds this
    /// port's slot (`port_command`). Leaving the busy state waits for the
    /// reactor, and an exit goes back to the table with the command's sends,
    /// which retires the port before it releases the slot
    /// ([`SyncWriteOutcome::Exited`]).
    fn with_held(
        &self,
        caller: RawWord,
        held: Held<'_>,
        f: impl FnOnce(&mut Desc, &mut Ctx<'_>),
    ) -> SyncWriteOutcome {
        let ((), mut cx, wake_reactor) = self.run(caller, Some(held), f);
        match cx.exit.take() {
            Some(exit) => {
                let sends = core::mem::take(&mut cx.sends);
                SyncWriteOutcome::Exited(DriverExit {
                    reason: term::detach(&exit.reason),
                    unlink_owner: exit.unlink_owner,
                    last: Box::new(move |words| last_sends(words, sends)),
                })
            }
            None => {
                self.apply(cx);
                // Only wake the reactor when selection, mute, deadline, flushing,
                // or deferred-unbusy state actually changed (skipping wakes on
                // immediate fast-path sends).
                if wake_reactor {
                    wake_after_command(self.host.reactor.pending_wake());
                }
                SyncWriteOutcome::Completed
            }
        }
    }

    fn run<'a, R>(
        &'a self,
        caller: RawWord,
        held: Option<Held<'a>>,
        f: impl FnOnce(&mut Desc, &mut Ctx<'_>) -> R,
    ) -> (R, Ctx<'a>, bool) {
        // Host callbacks run before the descriptor is locked, and a command's
        // before the port table locked the port.
        let code = match held {
            None => (self.host.code)(),
            Some(_) => COMMAND.with_borrow(|scope| {
                let code = scope.as_ref().map_or(&self.code, |scope| &scope.code);
                Arc::clone(code)
            }),
        };
        let mut cx = Ctx {
            host: &self.host,
            port: self.port,
            binary_io: self.binary_io,
            caller,
            sends: Vec::new(),
            pending_accepts: Vec::new(),
            held,
            exit: None,
            unbusy: false,
            finish_close: false,
            code,
            denied: Vec::new(),
            released: None,
        };
        let mut desc = self.lock();
        let before_reactor = desc.reactor_sig();
        let result = f(&mut desc, &mut cx);
        if desc.closing == Closing::Flushing && desc.output_len == 0 {
            desc.closing = Closing::Drained;
        }
        if cx.exit.is_some() {
            // OTP's port is `EXITING` from here: no readiness or timer reaches
            // it while the table retires it.
            // Ending a port that flushes its close finishes the close.
            desc.exiting();
            if desc.closing != Closing::No {
                desc.closing = Closing::Ending;
            }
        } else if held.is_some() {
            desc.deferred_unbusy |= core::mem::take(&mut cx.unbusy);
        } else {
            cx.unbusy |= core::mem::take(&mut desc.deferred_unbusy);
            if desc.closing == Closing::Drained {
                desc.closing = Closing::Ending;
                cx.finish_close = true;
            }
        }
        if held.is_none() {
            cx.denied.append(&mut desc.deferred_denied);
        } else if !cx.denied.is_empty() {
            COMMAND.with_borrow_mut(|scope| {
                let later = scope
                    .as_mut()
                    .map_or(&mut desc.deferred_denied, |scope| &mut scope.denied);
                later.append(&mut cx.denied);
            });
        }
        let wake_reactor =
            desc.reactor_sig() != before_reactor || !desc.superseded_mutes.is_empty();
        let wakes = std::mem::take(&mut desc.wakes);
        drop(desc);
        if held.is_some() {
            wake_after_command(wakes);
        }
        (result, cx, wake_reactor)
    }

    /// Sends `sends` as this port. A held command's sends trace from its
    /// snapshot through the table's host; others trace through the table.
    /// `None` addresses `owner`.
    fn send_all(
        &self,
        sends: Vec<(Option<RawWord>, DetachedTerm)>,
        held: Option<Held<'_>>,
        owner: RawWord,
    ) {
        let host = &self.host;
        let port = self.port;
        for (to, msg) in sends {
            let to = to.unwrap_or(owner);
            match held {
                Some(held) => {
                    host.table
                        .trace_send_snapshot(port, to, held.tracers, held.host, || msg.clone())
                }
                None => host
                    .table
                    .trace_send(port, to, || msg.clone(), host.trap.as_ref()),
            }
            let _ = host.trap.dir.send_signal(
                to,
                SignalEnvelope::Message {
                    from: port,
                    payload: msg,
                },
            );
        }
    }

    /// Opens the ports of accepted connections (`tcp_inet_copy`), each owned by
    /// and linked to the process that accepts it, and puts that process's
    /// `{inet_async, S, Ref, Status}` in its place among `cx`'s messages.
    /// Accepted sockets start passive and without `binary` port I/O.
    ///
    /// Returns whether an [immediate](PendingAccepted::immediate) accept found
    /// no port, which its caller gets no message for.
    fn open_accepted(&self, cx: &mut Ctx<'_>) -> bool {
        let mut replies = 0;
        let mut refused = false;
        for accepted in std::mem::take(&mut cx.pending_accepts) {
            let PendingAccepted {
                at,
                immediate,
                op,
                conn,
                family,
                opts,
            } = accepted;
            let home = op.caller.as_pid().map_or(0, |(home, _, _)| home);
            let port = self.host.open_with(
                InetProto::Tcp,
                home,
                op.caller,
                false,
                PortConfig::default(),
                |desc| {
                    desc.install_socket(conn);
                    desc.family = family;
                    desc.state = STATE_CONNECTED;
                    desc.opts = opts;
                },
            );
            if immediate && port.is_err() {
                refused = true;
                continue;
            }
            let later = cx.sends.split_off(at + replies);
            replies += 1;
            match port {
                Ok(port) => cx.async_ok(op, Term::Word(port)),
                Err(_) => cx.async_error(op, cx.atom("system_limit")),
            }
            cx.sends.extend(later);
        }
        refused
    }

    fn apply(&self, mut cx: Ctx<'_>) {
        for denied in cx.denied.drain(..) {
            denied.report();
        }
        self.open_accepted(&mut cx);
        let host = &self.host;
        let port = cx.port;
        match cx.exit {
            // `driver_exit` follows the driver's last messages, but OTP's port is
            // already `EXITING` when a process acts on one: a send after the
            // `{error, timeout}` of `send_timeout_close` finds the socket closed.
            // The table retires the port before these messages go out.
            Some(exit) => {
                let reason = term::detach(&exit.reason);
                let mut sends = Some(cx.sends);
                let _ = host.table.exit_port_after(
                    port,
                    &reason,
                    exit.unlink_owner,
                    host.trap.as_ref(),
                    |words| last_sends(words, sends.take().unwrap_or_default()),
                );
                // A port flushing its close ends now (`driver_failure_term` on a
                // `CLOSING` port), once its connected process has heard what the
                // driver sent.
                if let Some(sends) = sends
                    && let Some(info) = host.table.port_info(port)
                {
                    self.send_all(sends, None, info.connected_owner);
                    host.table.finish_close(port, host.trap.as_ref());
                }
            }
            None => {
                let owner = self.owner();
                self.send_all(cx.sends, cx.held, owner);
                if cx.unbusy {
                    host.table.set_port_busy(port, false, host.trap.as_ref());
                }
            }
        }
        if cx.finish_close {
            host.table.finish_close(port, host.trap.as_ref());
        }
    }

    /// Runs the `netns` work of an admitted request on the dirty I/O pool.
    fn start_netns(self: &Arc<Self>, deferral: &NetnsDeferral<'_>, (path, spec): NetnsWork) {
        let guard = NetnsCompletionGuard {
            port: Arc::downgrade(self),
            request_id: deferral.request_id,
            started: false,
        };
        // A refused job answers through the guard it drops.
        let _ = try_submit_dirty_io_host_job(deferral.resources_key, &deferral.job, move || {
            guard.run(|| match spec {
                Some(spec) => NetnsDone::Open(in_network_namespace(&path, || spec.create())),
                None => {
                    NetnsDone::Ifaddrs(reply(in_network_namespace(&path, inet_drv_ctl::getifaddrs)))
                }
            });
        });
    }

    /// Commits what a dirty worker did for `request_id`, unless the port has
    /// given the request up, as it does when the table retires it. The
    /// worker's guard then publishes it. The request stays pending until its
    /// work is committed, so a panic on the way still gets an answer.
    fn finish_netns(&self, request_id: u64, done: NetnsDone) {
        let ((), cx, _) = self.run(RawWord::NIL, None, |desc, _| {
            let Some(at) = desc.netns_at(request_id) else {
                return;
            };
            let reply = match (done, desc.pending_netns[at].open) {
                (NetnsDone::Open(created), Some(open)) if open.netns_gen == desc.fd_epoch => {
                    desc.finish_open(open.family, created)
                }
                (NetnsDone::Open(_), _) => error("exbadseq"),
                (NetnsDone::Ifaddrs(reply), _) => reply,
            };
            desc.settle_netns(at, Ok(reply));
        });
        self.apply(cx);
        self.host.reactor.wake();
    }

    /// Tells callers how their `netns` requests ended. `closed` are the
    /// sessions that traced the port until the table retired it. Without them
    /// the port is to be live: the thread that retired it publishes otherwise,
    /// before it reports the close. Call it without any port's lock held.
    fn publish_netns(&self, closed: Option<&[PortTracer]>) {
        let order = self
            .netns_publish
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if self.lock().settled_netns.is_empty() {
            return;
        }
        let live;
        let tracers = match closed {
            Some(tracers) => tracers,
            None => match self.host.table.tracing(self.port) {
                Some(tracers) => {
                    live = tracers;
                    &live
                }
                None => return,
            },
        };
        let settled = std::mem::take(&mut self.lock().settled_netns);
        let mut jobs = Vec::with_capacity(settled.len());
        for (request, outcome) in settled {
            let (caller, request_id) = (request.caller, request.request_id);
            self.host.netns_waiters().remove(&(caller.0, request_id));
            let traced = (request.tracers.as_slice(), tracers);
            let trap = &self.host.trap;
            trap.complete_port_control(self.port, caller, request_id, outcome, traced);
            jobs.push(request.job);
        }
        // A cancelled job's guard publishes too.
        drop(order);
        for job in jobs {
            job.cancel();
        }
    }

    /// The connected process, also of a port flushing its close. A held
    /// command's port is live, so this never takes the held slot's lock.
    fn owner(&self) -> RawWord {
        let table = &self.host.table;
        let probe = table.lookup_probe(self.port);
        if probe.is_alive() {
            RawWord(probe.connected_owner)
        } else {
            table
                .port_info(self.port)
                .map_or(RawWord::NIL, |info| info.connected_owner)
        }
    }

    pub(crate) fn fill_interest(
        &self,
        port_idx: usize,
        out: &mut Vec<WatchSlot>,
    ) -> (Option<Instant>, bool) {
        if !self.published.load(Ordering::SeqCst) {
            return (None, false);
        }
        self.lock().fill_interest(port_idx, out)
    }

    /// Runs the port for the readiness in `fired`, or for its timers/deferred
    /// work when nothing fired. Returns `true` if the port's watch set,
    /// flushing state, or deadlines changed and the reactor should rebuild.
    pub(crate) fn on_event(&self, fired: &[Fired], now: Instant) -> bool {
        if !self.published.load(Ordering::SeqCst) {
            return false;
        }
        let scheduled = !fired.is_empty();
        let (table, trap, port) = (&self.host.table, self.host.trap.as_ref(), self.port);
        if scheduled {
            table.trace_scheduled(port, true, trap);
        }
        let changed = self.with(RawWord::NIL, |desc, cx| {
            let before = (
                desc.selections_rev,
                desc.mute_rev,
                desc.closing,
                desc.poll_deadline(Some(now)),
                desc.has_deferred(),
            );
            desc.on_event(cx, fired, now);
            let after = (
                desc.selections_rev,
                desc.mute_rev,
                desc.closing,
                desc.poll_deadline(Some(now)),
                desc.has_deferred(),
            );
            before != after || before.4 || cx.exit.is_some() || cx.finish_close
        });
        if scheduled {
            table.trace_scheduled(port, false, trap);
        }
        changed
    }

    /// The reactor cannot poll, and has not been able to for a while.
    pub(crate) fn poll_failed(&self, err: rustix::io::Errno) {
        if self.published.load(Ordering::SeqCst) {
            self.with(RawWord::NIL, |desc, cx| desc.poll_failed(cx, err));
        }
    }
}

impl PortDriver for InetDriver {
    fn driver_name(&self) -> &'static str {
        self.0.proto.driver_name()
    }

    fn try_write_now(&self, data: &[u8]) -> SyncWriteOutcome {
        self.command_from(RawWord::NIL, data, &[], self.0.host.trap.as_ref())
    }

    fn command_from(
        &self,
        caller: RawWord,
        data: &[u8],
        tracers: &[PortTracer],
        host: &dyn IoTrapHost,
    ) -> SyncWriteOutcome {
        self.0
            .with_held(caller, Held { tracers, host }, |desc, cx| {
                desc.port_rev = desc.port_rev.wrapping_add(1);
                match desc.proto {
                    InetProto::Tcp => desc.tcp_command(cx, data),
                    InetProto::Udp => desc.udp_command(cx, data),
                }
            })
    }

    fn output_busy(&self) -> bool {
        self.0.lock().busy
    }

    fn queue_size(&self) -> Option<usize> {
        Some(self.0.lock().output_len)
    }

    /// `tcp_inet_flush`: queued output is written out before the port closes,
    /// unless nothing selects for writing, `{linger, {true, 0}}` discards it, or
    /// a `sendfile` is under way. Otherwise the port ends here, before the
    /// table gets to [`Self::close`] it.
    fn flush(&self) -> bool {
        let mut desc = self.0.lock();
        desc.port_rev = desc.port_rev.wrapping_add(1);
        // Output nobody selects for would never drain (OTP-7615), nor would
        // output whose select another port or a `socket` took over.
        let flushing = desc.proto == InetProto::Tcp
            && desc.output_len > 0
            && desc.event_mask & SEL_WRITE != 0
            && !desc.opts.linger_zero
            && desc.sendfile.is_none()
            && desc.write_is_watched();
        if flushing {
            desc.closing = Closing::Flushing;
            desc.abort_netns();
        } else {
            desc.end();
        }
        drop(desc);
        if flushing {
            self.0.host.reactor.wake();
        }
        flushing
    }

    fn retire(&self) {
        self.0.lock().end();
    }

    fn control(&self, command: u32, data: &[u8]) -> Result<Vec<u8>, u32> {
        self.control_from(RawWord::NIL, command, data)
    }

    fn control_from(&self, caller: RawWord, command: u32, data: &[u8]) -> Result<Vec<u8>, u32> {
        self.control_request(caller, command.wrapping_sub(CONTROL_MAGIC), data, None)
            .unwrap_or(Err(ATOM_BADARG))
    }

    fn control_or_defer(
        &self,
        caller: RawWord,
        command: u32,
        data: &[u8],
        tracers: &[PortTracer],
    ) -> DriverControl {
        static NEXT_REQUEST: AtomicU64 = AtomicU64::new(1);
        let cmd = command.wrapping_sub(CONTROL_MAGIC);
        let deferral = matches!(cmd, req::OPEN | req::GETIFADDRS)
            .then(|| (self.0.host.code)().resources.table_id())
            .filter(|&resources_key| has_registered_vm(resources_key))
            .map(|resources_key| NetnsDeferral {
                resources_key,
                request_id: NEXT_REQUEST.fetch_add(1, Ordering::Relaxed),
                tracers,
                job: DirtyHostJob::default(),
            });
        match self.control_request(caller, cmd, data, deferral.as_ref()) {
            Some(reply) => DriverControl::Ready(reply),
            None => DriverControl::Deferred {
                request_id: deferral.map_or(0, |deferral| deferral.request_id),
            },
        }
    }

    fn abort_pending_controls(&self, tracers: &[PortTracer]) {
        self.0.publish_netns(Some(tracers));
    }

    fn monitors(&self) -> Vec<RawWord> {
        self.0
            .host
            .monitors
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .of_port(self.0.port.0)
    }

    fn call(&self, _command: u32, _data: &[u8]) -> Result<Vec<u8>, u32> {
        Err(ATOM_BADARG)
    }

    fn close(&self) {
        let port = self.0.port;
        let taken_sockets = self.0.with(RawWord::NIL, |desc, cx| {
            let taken = desc.stop(cx);
            // The port is gone: a busy state a held command left must not reach
            // the table for it, nor anything else `with` would apply.
            desc.deferred_unbusy = false;
            desc.closing = Closing::Ending;
            cx.exit = None;
            cx.unbusy = false;
            taken
        });
        drop(taken_sockets);
        self.0.publish_netns(Some(&[]));
        self.0.host.demonitor_port(port);
        self.0.host.reactor.deregister(port.0);
        if let Some(cb) = self.0.host.on_close.get() {
            cb(port);
        }
    }

    fn soft_busy(&self) -> bool {
        true
    }
}

const REP_ERROR: u8 = 0;
const REP_OK: u8 = 1;

fn ok(payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(1 + payload.len());
    out.push(REP_OK);
    out.extend_from_slice(payload);
    out
}

/// A host request's reply: its payload, or the errno it failed with.
fn reply(result: std::io::Result<impl AsRef<[u8]>>) -> Vec<u8> {
    match result {
        Ok(payload) => ok(payload.as_ref()),
        Err(e) => io_error_reply(&e),
    }
}

fn io_error_reply(e: &std::io::Error) -> Vec<u8> {
    errno_reply(rustix::io::Errno::from_io_error(e).unwrap_or(rustix::io::Errno::IO))
}

fn error(name: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(1 + name.len());
    out.push(REP_ERROR);
    out.extend_from_slice(name.as_bytes());
    out
}

/// `erl_errno_id`: the lowercase errno name.
fn errno_str(errno: rustix::io::Errno) -> String {
    let code = errno.raw_os_error();
    crate::port::errno::errno_name(code).map_or_else(|| format!("errno_{code}"), str::to_owned)
}

fn errno_reply(errno: rustix::io::Errno) -> Vec<u8> {
    error(&errno_str(errno))
}

fn addr_reply(a: &Addr) -> Vec<u8> {
    let mut out = vec![REP_OK];
    match addr::encode(a, &mut out) {
        Some(()) => out,
        None => error("einval"),
    }
}

/// The reply for an address the kernel reported, as raw `struct sockaddr`
/// bytes; `einval` for a family `prim_inet` cannot name.
fn kernel_addr_reply(found: std::io::Result<Vec<u8>>) -> Vec<u8> {
    match found {
        Ok(bytes) => {
            addr::from_sockaddr(&bytes).map_or_else(|| error("einval"), |a| addr_reply(&a))
        }
        Err(e) => io_error_reply(&e),
    }
}

fn be32(data: &[u8]) -> Option<u32> {
    data.first_chunk::<4>().map(|b| u32::from_be_bytes(*b))
}

/// A request timeout in milliseconds as a deadline (`None` for infinity).
fn deadline_after(ms: u32) -> Option<Instant> {
    (ms != INFINITY).then(|| Instant::now() + Duration::from_millis(u64::from(ms)))
}

#[cfg(test)]
mod tests {
    use std::os::fd::AsRawFd;
    use std::sync::Arc;
    #[cfg(target_os = "linux")]
    use std::sync::atomic::AtomicUsize;

    use super::testing::{CALLER, Harness, connected};
    use super::*;
    use crate::net::fd_custody::ReactorWaker;
    #[cfg(target_os = "linux")]
    use dreamvm_core_actor::io_port_driver::PortControlStart;
    use rustix::net::{AddressFamily, SocketType};

    #[test]
    fn fdopen_replacement_retains_superseded_socket_until_drop_without_closing_donor() {
        let harness = Harness::new();
        let mut cx = harness.ctx();
        let mut desc = Desc::new(InetProto::Udp);
        desc.opts.active = opts::ActiveMode::True;

        let first = testing::socket(AddressFamily::INET, SocketType::DGRAM).expect("first socket");
        let second =
            testing::socket(AddressFamily::INET, SocketType::DGRAM).expect("second socket");

        let make_fdopen = |raw: i32| {
            let mut buf = Vec::with_capacity(10);
            buf.push(1); // INET_AF_INET
            buf.push(2); // INET_TYPE_DGRAM
            buf.extend_from_slice(&raw.to_be_bytes());
            buf.extend_from_slice(&0u32.to_be_bytes()); // bound = false
            buf
        };

        assert_eq!(
            desc.inet_ctl(&mut cx, req::FDOPEN, &make_fdopen(first.as_raw_fd())),
            Ok(ok(&[]))
        );
        assert_eq!(desc.selections.len(), 1);
        assert_eq!(desc.selections[0].event(), first.as_raw_fd());
        assert!(
            !desc.selections[0].fd.target.is_owned(),
            "FDOPEN donor watch must poll caller ordinal without holding an extra OwnedFd"
        );
        let first_dup_weak = Arc::downgrade(desc.socket.as_ref().expect("first socket installed"));
        assert!(first_dup_weak.upgrade().is_some());

        // Replacing an `{active, true}` UDP socket across distinct donors retains the
        // earlier donor ordinal in `selections` for readiness while dropping DREAM's
        // superseded `OwnedFd` duplicate immediately.
        assert_eq!(
            desc.inet_ctl(&mut cx, req::FDOPEN, &make_fdopen(second.as_raw_fd())),
            Ok(ok(&[]))
        );
        assert!(
            first_dup_weak.upgrade().is_none(),
            "superseded donor duplicate must drop immediately when self.socket is replaced"
        );
        assert_eq!(desc.selections.len(), 2);
        assert_eq!(desc.selections[1].event(), second.as_raw_fd());
        assert!(!desc.selections[0].fd.target.is_owned());
        assert!(!desc.selections[1].fd.target.is_owned());

        // Repeating FDOPEN with the same donor fd number also drops the superseded
        // duplicate immediately without growing `selections`.
        let second_dup_weak = Arc::downgrade(desc.socket.as_ref().expect("second socket"));
        assert_eq!(
            desc.inet_ctl(&mut cx, req::FDOPEN, &make_fdopen(second.as_raw_fd())),
            Ok(ok(&[]))
        );
        assert!(
            second_dup_weak.upgrade().is_none(),
            "superseded FDOPEN duplicate must be released rather than leaked"
        );
        assert_eq!(desc.selections.len(), 2);
        assert!(!desc.selections[1].fd.target.is_owned());

        let prev_rev = desc.selections_rev;
        desc.sock_select(SEL_WRITE, true);
        assert!(!desc.selections[1].fd.target.is_owned());
        assert_ne!(desc.selections_rev, prev_rev);

        // Dropping `Desc` releases DREAM's current duplicate while leaving donors open.
        let final_dup_weak = Arc::downgrade(desc.socket.as_ref().expect("current socket"));
        drop(desc);
        assert!(final_dup_weak.upgrade().is_none());
        assert!(rustix::fs::fcntl_getfl(&first).is_ok());
        assert!(rustix::fs::fcntl_getfl(&second).is_ok());

        // Active connected TCP `FDOPEN` enters `STATE_CONNECTED` without arming
        // `SEL_READ` until `SETOPTS` / `RECV`, matching OTP `inet_ctl_fdopen`.
        let (tcp_a1, _tcp_b1) =
            testing::socketpair(AddressFamily::UNIX, SocketType::STREAM).expect("tcp pair 1");
        let make_tcp_local_fdopen = |raw: i32| {
            let mut buf = Vec::with_capacity(10);
            buf.push(5); // INET_AF_LOCAL
            buf.push(1); // INET_TYPE_STREAM
            buf.extend_from_slice(&raw.to_be_bytes());
            buf.extend_from_slice(&0u32.to_be_bytes()); // bound = false
            buf
        };
        let mut tcp_desc = Desc::new(InetProto::Tcp);
        tcp_desc.opts.active = opts::ActiveMode::True;
        assert_eq!(
            tcp_desc.inet_ctl(
                &mut cx,
                req::FDOPEN,
                &make_tcp_local_fdopen(tcp_a1.as_raw_fd())
            ),
            Ok(ok(&[]))
        );
        assert_eq!(tcp_desc.state, STATE_CONNECTED);
        assert_eq!(tcp_desc.event_mask, 0);
        assert!(tcp_desc.selections.is_empty());
    }

    #[test]
    fn dup_own_fd_reports_ebadf_without_caching_failure_as_nosys() {
        let harness = Harness::new();
        assert_eq!(
            harness.host.dup_own_fd(-1).unwrap_err(),
            rustix::io::Errno::BADF
        );
        let sock = testing::socket(AddressFamily::INET, SocketType::STREAM).expect("socket");
        let dup = harness
            .host
            .dup_own_fd(sock.as_raw_fd())
            .expect("dup valid fd");
        assert_ne!(dup.as_raw_fd(), sock.as_raw_fd());
    }

    #[test]
    fn dup_sendfile_handle_releases_lookup_lock_before_invoking_provider() {
        let harness = Harness::new();
        let host_for_cb = Arc::clone(&harness.host);
        harness
            .host
            .set_sendfile_source_lookup(Some(Arc::new(move |_id| {
                // Attempting a write lock inside the callback proves the read guard
                // was dropped before invoking the provider (would deadlock otherwise).
                let write_guard = host_for_cb.sendfile_sources.try_write();
                assert!(
                    write_guard.is_ok(),
                    "sendfile_sources read lock must not be held across lookup callback"
                );
                None
            })));
        let id = dreamvm_core_heap::cold_resources::ColdHandleId {
            kind: dreamvm_core_heap::cold_resources::ColdKind::Resource,
            slot_idx: 0,
            generation: 0,
        };
        assert!(harness.host.dup_sendfile_handle(id).is_none());
    }

    #[test]
    fn sendfile_resolves_immutable_handle_outside_port_desc_lock() {
        let harness = Harness::new();
        let (mut desc, _peer) = connected();
        desc.ignored = true;
        let port_arc = bare_port(&harness, desc);
        let drv = InetDriver(Arc::clone(&port_arc));

        let reentered = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let reentered_cb = Arc::clone(&reentered);
        let drv_for_cb = InetDriver(Arc::clone(&port_arc));
        harness
            .host
            .set_sendfile_source_lookup(Some(Arc::new(move |_id| {
                // Re-entering the same port's descriptor lock via GETSTAT must
                // succeed rather than deadlocking on `InetPort::desc`.
                let stat = drv_for_cb
                    .control_from(CALLER, CONTROL_MAGIC + req::GETSTAT, &[1])
                    .expect("re-entrant GETSTAT must not deadlock");
                assert_eq!(stat.first().copied(), Some(REP_OK));
                reentered_cb.store(true, std::sync::atomic::Ordering::Release);
                Some(dreamvm_resources::SendfileSource::ImmutableBytes(
                    Arc::from(&b"reentrant-sendfile"[..]),
                ))
            })));

        let id = dreamvm_core_heap::cold_resources::ColdHandleId {
            kind: dreamvm_core_heap::cold_resources::ColdKind::Resource,
            slot_idx: 7,
            generation: 3,
        };
        let mut req_bytes = Vec::with_capacity(28);
        req_bytes.extend_from_slice(&dreamvm_resources::encode_immutable_sendfile_handle(id));
        req_bytes.extend_from_slice(&0u64.to_be_bytes());
        req_bytes.extend_from_slice(&18u64.to_be_bytes());

        assert_eq!(
            drv.control_from(CALLER, CONTROL_MAGIC + req::TCP_SENDFILE, &req_bytes),
            Ok(ok(&[]))
        );
        assert!(reentered.load(std::sync::atomic::Ordering::Acquire));
        assert!(port_arc.lock().sendfile.is_some());

        // Re-validation inside the lock still rejects a duplicate concurrent
        // sendfile or a port that closed while the provider ran.
        assert_eq!(
            drv.control_from(CALLER, CONTROL_MAGIC + req::TCP_SENDFILE, &req_bytes),
            Ok(error("einval"))
        );
        port_arc.lock().sendfile = None;
        port_arc.lock().state = STATE_CLOSED;
        assert_eq!(
            drv.control_from(CALLER, CONTROL_MAGIC + req::TCP_SENDFILE, &req_bytes),
            Ok(error("enotconn"))
        );
    }

    #[test]
    fn ignorefd_derives_selection_from_live_demand_and_handles_passive_timeout() {
        let harness = Harness::new();
        let mut cx = harness.ctx();
        let (mut desc, _peer) = connected();
        desc.opts.active = opts::ActiveMode::Passive;

        // Pending passive recv + queued output -> unignore restores SEL_READ | SEL_WRITE.
        let mut recv_req = Vec::with_capacity(8);
        recv_req.extend_from_slice(&50u32.to_be_bytes());
        recv_req.extend_from_slice(&0u32.to_be_bytes());
        assert_eq!(
            desc.tcp_ctl(&mut cx, req::TCP_RECV, &recv_req, &mut None)
                .unwrap()[0],
            REP_OK
        );
        assert_eq!(desc.event_mask, SEL_READ);

        assert_eq!(desc.inet_ctl(&mut cx, req::IGNOREFD, &[1]), Ok(ok(&[])));
        assert!(desc.ignored);
        assert_eq!(desc.event_mask, 0);
        assert!(desc.selections.is_empty());

        // Queue a send while ignored: must not select SEL_WRITE while ignored.
        desc.tcp_command(&mut cx, &testing::command(b"queued"));
        assert_eq!(desc.event_mask, 0);
        assert!(desc.selections.is_empty());

        // SETOPTS {active, true} then {active, false} while ignored must not re-select.
        assert_eq!(
            desc.inet_ctl(&mut cx, req::SETOPTS, &[22, 0, 0, 0, 1]),
            Ok(ok(&[]))
        );
        assert_eq!(desc.event_mask, 0);
        assert!(desc.selections.is_empty());
        assert_eq!(
            desc.inet_ctl(&mut cx, req::SETOPTS, &[22, 0, 0, 0, 0]),
            Ok(ok(&[]))
        );
        assert_eq!(desc.event_mask, 0);

        // Unignore restores both SEL_READ (live passive recv op) and SEL_WRITE (queued output).
        assert_eq!(desc.inet_ctl(&mut cx, req::IGNOREFD, &[0]), Ok(ok(&[])));
        assert!(!desc.ignored);
        assert_eq!(desc.event_mask, SEL_READ | SEL_WRITE);

        // Ignore again, let the passive recv time out while ignored, clear output,
        // then unignore: neither SEL_READ nor SEL_WRITE may be re-enabled.
        assert_eq!(desc.inet_ctl(&mut cx, req::IGNOREFD, &[1]), Ok(ok(&[])));
        let deadline = desc
            .op
            .expect("passive recv op")
            .deadline
            .expect("deadline");
        desc.on_event(&mut cx, &[], deadline);
        assert!(desc.op.is_none());
        desc.clear_output();

        assert_eq!(desc.inet_ctl(&mut cx, req::IGNOREFD, &[0]), Ok(ok(&[])));
        assert!(!desc.ignored);
        assert_eq!(
            desc.event_mask, 0,
            "unignoring after passive recv timed out must not re-enable SEL_READ"
        );
        assert!(desc.selections.is_empty());
    }

    #[test]
    fn send_timeout_close_delivers_timeout_reply_before_tcp_closed_and_closes_port() {
        let harness = Harness::new();
        let (_, owner, slot_idx) = harness.host.trap.dir.reserve_pid_on(0);
        let port = harness
            .host
            .open(InetProto::Tcp, 0, owner, true, PortConfig::default())
            .expect("open tcp port");
        let inet_port = harness
            .host
            .reactor
            .port(port.0)
            .expect("registered in reactor");
        let (mut connected_desc, _peer) = connected();
        connected_desc.ignored = true;
        connected_desc.opts.active = opts::ActiveMode::True;
        connected_desc.opts.high = 10;
        connected_desc.opts.low = 4;
        connected_desc.opts.send_timeout = 50;
        connected_desc.opts.send_timeout_close = true;
        connected_desc.opts.exit_on_close = true;
        *inet_port.lock() = connected_desc;

        inet_port.with(owner, |desc, cx| {
            desc.tcp_command(cx, &testing::command(b"1234"));
            desc.tcp_command(cx, &testing::command(b"567890"));
        });
        let deadline = inet_port.lock().send_deadline.expect("send timeout armed");
        assert!(harness.host.table.port_info(port).is_some());

        // Drain the initial link + first command's `{inet_reply, Port, ok, 7}`.
        let slot = harness.host.trap.dir.shards[0]
            .slot_arc(slot_idx)
            .expect("owner slot");
        let mut initial = Vec::new_in(dreamvm_core_heap::origin_alloc::OriginAlloc::new());
        slot.drain_into(&mut initial);

        inet_port.on_event(&[], deadline);

        assert!(
            harness.host.table.port_info(port).is_none(),
            "send_timeout_close must close the port in PortTable"
        );
        assert_eq!(inet_port.lock().state, STATE_CLOSED);

        let mut drained = Vec::new_in(dreamvm_core_heap::origin_alloc::OriginAlloc::new());
        slot.drain_into(&mut drained);
        // The owner hears both messages, then the unlink, and no exit.
        let signals: Vec<String> = drained
            .into_iter()
            .map(|sig| match sig {
                SignalEnvelope::Message { payload, .. } => harness.render(&payload),
                SignalEnvelope::Unlink { .. } => "unlink".into(),
                SignalEnvelope::Exit { .. } => "exit".into(),
                _ => "other".into(),
            })
            .collect();
        assert_eq!(
            signals.len(),
            3,
            "expected inet_reply timeout, tcp_closed, unlink, got {signals:?}"
        );
        assert_eq!(signals[2], "unlink", "got {signals:?}");
        assert!(
            signals[0].starts_with("{inet_reply,") && signals[0].ends_with(",{error,timeout},7}"),
            "first message must be timeout inet_reply, got {:?}",
            signals
        );
        assert!(
            signals[1].starts_with("{tcp_closed,"),
            "second message must be tcp_closed, got {:?}",
            signals
        );
    }

    /// A command that ends its active port (`tcp_send_error` with
    /// `exit_on_close`) runs while the port table holds the port. The port is
    /// retired before `port_command` returns, then its owner hears
    /// `{tcp_closed, S}`, the reply and the unlink; nothing reaches it after.
    #[test]
    fn a_command_that_exits_its_port_retires_it_before_port_command_returns() {
        let harness = Harness::new();
        let (desc, _peer) = failing_send_desc();
        let (port, _inet_port, owner, slot) = held_port(&harness, InetProto::Tcp, desc);
        let trap = harness.host.trap.as_ref();

        let sent =
            harness
                .host
                .table
                .port_command(port, owner, Some(&testing::command(b"x")), 0, 0, trap);
        assert_eq!(
            sent,
            Ok(dreamvm_core_actor::io_port_driver::PortCmdResult::SyncOk)
        );
        assert!(harness.host.table.port_info(port).is_none());
        let signals = signals_of(&harness, &slot);
        assert_eq!(signals.len(), 3, "got {signals:?}");
        assert!(signals[0].starts_with("{tcp_closed,"), "got {signals:?}");
        assert!(
            signals[1].starts_with("{inet_reply,") && signals[1].ends_with(",{error,closed},7}"),
            "got {signals:?}"
        );
        assert_eq!(signals[2], "unlink", "got {signals:?}");

        // A later send finds the port gone (`prim_inet:send/4` answers
        // `{error, einval}` past `inet_db:lookup_socket/1`).
        let again =
            harness
                .host
                .table
                .port_command(port, owner, Some(&testing::command(b"y")), 0, 0, trap);
        assert_eq!(again, Err(PortError::BadArg));
    }

    /// A port that is in no port table.
    fn bare_port(harness: &Harness, desc: Desc) -> Arc<InetPort> {
        Arc::new(InetPort {
            netns_publish: Mutex::default(),
            proto: desc.proto,
            host: Arc::clone(&harness.host),
            port: testing::PORT,
            published: AtomicBool::new(true),
            binary_io: true,
            code: (harness.host.code)(),
            desc: Mutex::new(desc),
        })
    }

    /// The readiness the reactor would report for `desc`'s only selection.
    fn fired(desc: &Desc) -> Fired {
        let [selection] = desc.selections.as_slice() else {
            panic!("{} selections", desc.selections.len());
        };
        Fired {
            key: selection.fd.handle.key(),
            watches: selection.watches,
            nval: false,
        }
    }

    /// A port opened in the harness table with `desc`, kept away from the
    /// reactor thread so a test decides when (and whether) the reactor runs.
    fn held_port(
        harness: &Harness,
        proto: InetProto,
        desc: Desc,
    ) -> (
        RawWord,
        Arc<InetPort>,
        RawWord,
        Arc<dreamvm_core_actor::PidSlot>,
    ) {
        let (_, owner, slot_idx) = harness.host.trap.dir.reserve_pid_on(0);
        let port = harness
            .host
            .open(proto, 0, owner, true, PortConfig::default())
            .expect("open port");
        let inet_port = harness.host.reactor.port(port.0).expect("registered");
        harness.host.reactor.deregister(port.0);
        *inet_port.lock() = desc;
        let slot = harness.host.trap.dir.shards[0]
            .slot_arc(slot_idx)
            .expect("owner slot");
        signals_of(harness, &slot);
        (port, inet_port, owner, slot)
    }

    /// The signals in `slot`'s mailbox: messages as terms, others by kind.
    fn signals_of(harness: &Harness, slot: &dreamvm_core_actor::PidSlot) -> Vec<String> {
        let mut drained = Vec::new_in(dreamvm_core_heap::origin_alloc::OriginAlloc::new());
        slot.drain_into(&mut drained);
        drained
            .into_iter()
            .map(|sig| match sig {
                SignalEnvelope::Message { payload, .. } => harness.render(&payload),
                SignalEnvelope::Unlink { .. } => "unlink".into(),
                SignalEnvelope::Exit { .. } => "exit".into(),
                SignalEnvelope::Down { .. } => "down".into(),
                _ => "other".into(),
            })
            .collect()
    }

    /// An active, `exit_on_close` socket whose write side shut down behind
    /// queued output: its next send fails at once (`tcp_shutdown_error`).
    fn failing_send_desc() -> (Desc, OwnedFd) {
        let (mut desc, peer) = connected();
        desc.ignored = true;
        desc.opts.active = opts::ActiveMode::True;
        desc.opts.exit_on_close = true;
        desc.close.pending_shutdown = Some(rustix::net::Shutdown::Write);
        (desc, peer)
    }

    /// A command that ends its port leaves no window: a third party's
    /// `exit(S, kill)` right after it finds the port gone, and the owner keeps
    /// `{tcp_closed, S}` and the reply, unlinked before any exit.
    #[test]
    fn a_port_a_command_ended_cannot_be_killed_before_its_last_messages() {
        let harness = Harness::new();
        let (desc, _peer) = failing_send_desc();
        let (port, inet_port, owner, slot) = held_port(&harness, InetProto::Tcp, desc);
        let trap = harness.host.trap.as_ref();

        let _ =
            harness
                .host
                .table
                .port_command(port, owner, Some(&testing::command(b"x")), 0, 0, trap);
        let kill = DetachedTerm::immediate(RawWord::atom(harness.host.atom("kill")));
        let _ = harness.host.table.close_port_now(port, &kill, trap);
        inet_port.on_event(&[], Instant::now());

        let signals = signals_of(&harness, &slot);
        assert_eq!(signals.len(), 3, "got {signals:?}");
        assert!(signals[0].starts_with("{tcp_closed,"), "got {signals:?}");
        assert!(
            signals[1].starts_with("{inet_reply,") && signals[1].ends_with(",{error,closed},7}"),
            "got {signals:?}"
        );
        assert_eq!(signals[2], "unlink", "got {signals:?}");
    }

    /// The failed send's reply reaches its caller before the port's `'DOWN'`,
    /// which `prim_inet:send/4` would otherwise take first, and an ended port
    /// does not stay to flush its queue for a later close.
    #[test]
    fn a_command_that_ends_its_port_replies_before_the_down() {
        let harness = Harness::new();
        let (mut desc, _peer) = failing_send_desc();
        desc.output.push_back(b"queued".to_vec());
        desc.output_len = 6;
        desc.event_mask |= SEL_WRITE;
        let (port, inet_port, _owner, _) = held_port(&harness, InetProto::Tcp, desc);
        let trap = harness.host.trap.as_ref();
        let (_, caller, caller_idx) = harness.host.trap.dir.reserve_pid_on(0);
        let caller_slot = harness.host.trap.dir.shards[0]
            .slot_arc(caller_idx)
            .expect("caller slot");
        assert!(harness.host.table.monitor_port(port, caller, 42, 0, trap));

        let _ = harness.host.table.port_command(
            port,
            caller,
            Some(&testing::command(b"x")),
            0,
            0,
            trap,
        );
        let normal = harness.host.atoms.normal;
        let _ = harness.host.table.close_port(port, normal, trap);
        inet_port.on_event(&[], Instant::now());

        let signals = signals_of(&harness, &caller_slot);
        assert_eq!(signals.len(), 2, "got {signals:?}");
        assert!(
            signals[0].ends_with(",{error,closed},7}"),
            "got {signals:?}"
        );
        assert_eq!(signals[1], "down", "got {signals:?}");
        assert!(harness.host.table.port_info(port).is_none());
    }

    /// The table retires a port a command ended only after the driver lets go
    /// of the descriptor: a reactor pass that already holds readiness for the
    /// socket must not deliver `{tcp, S, Data}` behind `{tcp_closed, S}`.
    #[test]
    fn a_port_a_command_ended_reads_nothing_more() {
        let harness = Harness::new();
        let (mut desc, peer) = failing_send_desc();
        desc.ignored = false;
        desc.sock_select(SEL_READ, true);
        let (port, inet_port, owner, slot) = held_port(&harness, InetProto::Tcp, desc);
        let readable = fired(&inet_port.lock());
        assert!(readable.watches.read.is_some() && readable.watches.write.is_none());
        rustix::io::write(&peer, b"late").expect("peer writes");

        // The driver's half of the held command, before the table retires it.
        let outcome = InetDriver(Arc::clone(&inet_port)).command_from(
            owner,
            &testing::command(b"x"),
            &[],
            harness.host.trap.as_ref(),
        );
        assert!(
            matches!(outcome, SyncWriteOutcome::Exited(_)),
            "{outcome:?}"
        );
        inet_port.on_event(&[readable], Instant::now());
        assert!(signals_of(&harness, &slot).is_empty());
        assert!(harness.host.table.port_info(port).is_some());
    }

    /// A held command's sends trace through the table's host for the call, so a
    /// tracer sees the command's `'receive'` before the sends it caused, then
    /// the port's end.
    #[test]
    fn a_command_traces_its_sends_after_its_receive() {
        let harness = Harness::new();
        let (desc, _peer) = failing_send_desc();
        let (port, _inet_port, owner, _) = held_port(&harness, InetProto::Tcp, desc);
        let (_, tracer, tracer_idx) = harness.host.trap.dir.reserve_pid_on(0);
        let tracer_slot = harness.host.trap.dir.shards[0]
            .slot_arc(tracer_idx)
            .expect("tracer slot");
        let flags = dreamvm_core_actor::port_trace::flags::SEND
            | dreamvm_core_actor::port_trace::flags::RECEIVE
            | dreamvm_core_actor::port_trace::flags::PORTS;
        assert_eq!(
            harness
                .host
                .table
                .set_tracing(port, None, true, flags, tracer, |_| true),
            Some(Ok(()))
        );

        let mut sink: Vec<dreamvm_core_actor::port_trace::PortTrace> = Vec::new();
        {
            let host =
                dreamvm_core_actor::port_trace::TraceCollector::new(&harness.host.trap, &mut sink);
            let _ = harness.host.table.port_command(
                port,
                owner,
                Some(&testing::command(b"x")),
                0,
                0,
                &host,
            );
        }
        assert!(
            signals_of(&harness, &tracer_slot).is_empty(),
            "nothing traced around the call's host"
        );
        let whats: Vec<String> = sink
            .iter()
            .map(|t| {
                let event = harness.render(&t.payload);
                event.split(',').nth(2).unwrap_or_default().to_owned()
            })
            .collect();
        assert_eq!(
            whats,
            ["receive", "send", "send", "getting_unlinked", "closed"],
            "got {whats:?}"
        );
    }

    /// A write failing while the port flushes its close ends the port, and the
    /// connected process still hears `{tcp_closed, S}` (an active socket with
    /// `exit_on_close`).
    #[test]
    fn a_write_failing_while_the_port_flushes_its_close_reaches_the_owner() {
        let harness = Harness::new();
        let (mut desc, _peer) = connected();
        desc.opts.active = opts::ActiveMode::True;
        desc.opts.exit_on_close = true;
        desc.output.push_back(b"queued".to_vec());
        desc.output_len = 6;
        desc.sock_select(SEL_WRITE, true);
        let fd = desc.socket.clone().expect("socket");
        rustix::net::shutdown(fd.as_ref(), rustix::net::Shutdown::Write).expect("shutdown");
        let (port, inet_port, _owner, slot) = held_port(&harness, InetProto::Tcp, desc);
        let trap = harness.host.trap.as_ref();

        let normal = harness.host.atoms.normal;
        harness
            .host
            .table
            .close_port(port, normal, trap)
            .expect("close");
        assert!(
            harness.host.table.port_info(port).is_some(),
            "flushing its close"
        );
        let writable = fired(&inet_port.lock());
        assert!(writable.watches.write.is_some() && writable.watches.read.is_none());
        inet_port.on_event(&[writable], Instant::now());

        let signals = signals_of(&harness, &slot);
        assert!(
            signals.iter().any(|s| s.starts_with("{tcp_closed,")),
            "got {signals:?}"
        );
        assert!(harness.host.table.port_info(port).is_none());
    }

    /// A UDP command that fails its port (`driver_failure_posix`) ends it at
    /// once: a `gen_udp:send/4` from another process, which waits for its reply
    /// without a monitor, is refused instead of left unanswered.
    #[test]
    fn a_send_after_a_command_failed_a_udp_port_is_not_left_unanswered() {
        let harness = Harness::new();
        let (port, inet_port, owner, _) =
            held_port(&harness, InetProto::Udp, Desc::new(InetProto::Udp));
        let trap = harness.host.trap.as_ref();
        let (_, sender, sender_idx) = harness.host.trap.dir.reserve_pid_on(0);
        let sender_slot = harness.host.trap.dir.shards[0]
            .slot_arc(sender_idx)
            .expect("sender slot");

        // No reply tag: the driver fails the port with `einval`.
        let _ = harness
            .host
            .table
            .port_command(port, owner, Some(&[0]), 0, 0, trap);
        let sent = harness.host.table.port_command(
            port,
            sender,
            Some(&testing::command(b"x")),
            0,
            0,
            trap,
        );
        inet_port.on_event(&[], Instant::now());

        assert_eq!(sent, Err(PortError::BadArg));
        assert!(signals_of(&harness, &sender_slot).is_empty());
        assert!(harness.host.table.port_info(port).is_none());
    }

    #[test]
    fn getstat_and_subscribe_enforce_max_opt_buffer_and_otp_badarg_semantics() {
        let harness = Harness::new();
        let cx = harness.ctx();
        let (mut desc, _peer) = connected();
        desc.output_len = 8;

        // 1 + 13107 * 5 = 65536 (exact limit fits); 13108 exceeds limit -> empty reply.
        assert_eq!(
            desc.getstat(&vec![1u8; 13_107]).unwrap().len(),
            INET_MAX_OPT_BUFFER
        );
        assert_eq!(desc.getstat(&vec![1u8; 13_108]), Ok(Vec::new()));
        // 1 + 7281 * 9 = 65530 fits; 7282 * 9 + 1 = 65539 exceeds limit.
        assert_eq!(desc.getstat(&vec![9u8; 7_281]).unwrap().len(), 65_530);
        assert_eq!(desc.getstat(&vec![9u8; 7_282]), Ok(Vec::new()));
        // Unknown GETSTAT opcode raises badarg on OTP 29.1.2.
        assert_eq!(desc.getstat(&[99]), Err(dreamvm_core_word::ATOM_BADARG));
        assert_eq!(desc.getstat(&[1, 99]), Err(dreamvm_core_word::ATOM_BADARG));

        // Subscribe over limit returns empty reply and does not record subscribers.
        assert_eq!(desc.subscribe(&cx, &vec![1u8; 13_108]), Ok(Vec::new()));
        assert!(desc.subscribers.is_empty());

        // Subscribe with trailing invalid opcode applies the valid prefix and raises badarg
        // (`inet_drv.c:10204-10227`).
        assert_eq!(
            desc.subscribe(&cx, &[1, 99]),
            Err(dreamvm_core_word::ATOM_BADARG)
        );
        assert_eq!(desc.subscribers, vec![CALLER]);

        // Also verify `InetDriver::control_from` propagates `Err(ATOM_BADARG)` directly
        // for both GETSTAT and SUBSCRIBE.
        let port_arc = bare_port(&harness, desc);
        let drv = InetDriver(Arc::clone(&port_arc));
        assert_eq!(
            drv.control_from(CALLER, CONTROL_MAGIC + req::GETSTAT, &[99]),
            Err(dreamvm_core_word::ATOM_BADARG)
        );
        assert_eq!(
            drv.control_from(CALLER, CONTROL_MAGIC + req::SUBSCRIBE, &[1, 99]),
            Err(dreamvm_core_word::ATOM_BADARG)
        );
        assert_eq!(port_arc.lock().subscribers, vec![CALLER, CALLER]);
        assert_eq!(
            drv.control_from(CALLER, CONTROL_MAGIC + req::SUBSCRIBE, &[1])
                .expect("valid subscribe")
                .len(),
            6
        );
        assert_eq!(port_arc.lock().subscribers, vec![CALLER, CALLER, CALLER]);
    }

    #[test]
    fn driver_close_drops_a_deferred_unbusy() {
        let harness = Harness::new();
        let port_arc = bare_port(&harness, Desc::new(InetProto::Tcp));
        port_arc.lock().deferred_unbusy = true;
        InetDriver(Arc::clone(&port_arc)).close();
        assert!(!port_arc.lock().deferred_unbusy);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn repeated_fdopen_32_times_does_not_grow_proc_self_fd_and_retains_original_open_fd() {
        fn count_proc_self_fds() -> usize {
            std::fs::read_dir("/proc/self/fd")
                .expect("/proc/self/fd")
                .count()
        }

        let harness = Harness::new();
        let mut cx = harness.ctx();
        let (donor, _peer) =
            testing::socketpair(AddressFamily::UNIX, SocketType::DGRAM).expect("unix dgram pair");
        let mut fdopen_req = Vec::with_capacity(10);
        fdopen_req.push(5); // INET_AF_LOCAL
        fdopen_req.push(2); // INET_TYPE_DGRAM
        fdopen_req.extend_from_slice(&donor.as_raw_fd().to_be_bytes());
        fdopen_req.extend_from_slice(&0u32.to_be_bytes());

        // 1. Port starting from `FDOPEN`: 32 repeated `FDOPEN` calls must not grow `/proc/self/fd`.
        let mut desc = Desc::new(InetProto::Udp);
        desc.opts.active = opts::ActiveMode::True;
        assert_eq!(
            desc.inet_ctl(&mut cx, req::FDOPEN, &fdopen_req),
            Ok(ok(&[]))
        );
        let baseline = count_proc_self_fds();
        for _ in 0..32 {
            assert_eq!(
                desc.inet_ctl(&mut cx, req::FDOPEN, &fdopen_req),
                Ok(ok(&[]))
            );
        }
        assert_eq!(
            count_proc_self_fds(),
            baseline,
            "repeating FDOPEN 32 times must not accumulate duplicate descriptors"
        );

        // 2. Port starting from `OPEN`: retains only the single original driver-owned
        //    socket across 32 `FDOPEN` calls so role switches back to `F0` still succeed.
        let mut open_desc = Desc::new(InetProto::Udp);
        assert_eq!(open_desc.open(&mut cx, &[1, 2, 2]), ok(&[]));
        let orig_fd = std::os::fd::AsRawFd::as_raw_fd(open_desc.socket.as_ref().unwrap().as_ref());
        assert_eq!(
            open_desc.inet_ctl(&mut cx, req::FDOPEN, &fdopen_req),
            Ok(ok(&[]))
        );
        let open_baseline = count_proc_self_fds();
        for _ in 0..32 {
            assert_eq!(
                open_desc.inet_ctl(&mut cx, req::FDOPEN, &fdopen_req),
                Ok(ok(&[]))
            );
        }
        assert_eq!(
            count_proc_self_fds(),
            open_baseline,
            "repeating FDOPEN 32 times on an OPEN port must retain at most original_socket"
        );
        assert!(rustix::fs::fcntl_getfl(open_desc.original_socket.as_ref().unwrap()).is_ok());
        let mut restore_req = Vec::with_capacity(10);
        restore_req.push(1); // INET_AF_INET
        restore_req.push(2); // INET_TYPE_DGRAM
        restore_req.extend_from_slice(&orig_fd.to_be_bytes());
        restore_req.extend_from_slice(&0u32.to_be_bytes());
        assert_eq!(
            open_desc.inet_ctl(&mut cx, req::FDOPEN, &restore_req),
            Ok(ok(&[]))
        );

        // 3. 32 distinct `{active, true}` UDP donors: `/proc/self/fd` does not grow,
        //    live superseded donor readiness continues waking the reactor, and closing
        //    superseded donors immediately releases their kernel sockets and prunes
        //    their `POLLNVAL` watches without spinning.
        let mut donors: Vec<std::net::UdpSocket> = (0..32)
            .map(|_| std::net::UdpSocket::bind("127.0.0.1:0").expect("bind donor udp"))
            .collect();
        let make_inet_udp_fdopen = |raw: i32| {
            let mut buf = Vec::with_capacity(10);
            buf.push(1); // INET_AF_INET
            buf.push(2); // INET_TYPE_DGRAM
            buf.extend_from_slice(&raw.to_be_bytes());
            buf.extend_from_slice(&1u32.to_be_bytes()); // bound = true
            buf
        };

        let (_, owner_pid, _) = harness.host.trap.dir.reserve_pid_on(0);
        let port_word = harness
            .host
            .open_with(
                InetProto::Udp,
                0,
                owner_pid,
                true,
                PortConfig::default(),
                |desc| desc.opts.active = opts::ActiveMode::True,
            )
            .expect("open udp_inet port");
        let inet_port = harness.host.reactor.port(port_word.0).expect("registered");
        let driver = InetDriver(Arc::clone(&inet_port));

        assert_eq!(
            driver.control(
                CONTROL_MAGIC + req::FDOPEN,
                &make_inet_udp_fdopen(donors[0].as_raw_fd()),
            ),
            Ok(ok(&[]))
        );
        // Ensure the reactor thread has started and allocated its wakeup pipe before
        // snapshotting `/proc/self/fd`.
        let distinct_baseline = count_proc_self_fds();
        for donor in &donors[1..] {
            assert_eq!(
                driver.control(
                    CONTROL_MAGIC + req::FDOPEN,
                    &make_inet_udp_fdopen(donor.as_raw_fd()),
                ),
                Ok(ok(&[]))
            );
        }
        assert_eq!(
            count_proc_self_fds(),
            distinct_baseline,
            "FDOPEN across 32 distinct active UDP donors must not leak duplicate fds"
        );
        assert_eq!(inet_port.lock().selections.len(), 32);

        // Verify live superseded donor readiness: keep `opts.active = Once`, clear
        // `SEL_READ` on the current donor (`donors[31]`) so ONLY superseded donors
        // (`donors[0..31]`) remain watched by the reactor, pre-stage a datagram on
        // `donors[31]`, then trigger readiness on superseded `donors[0]`.
        let donor0_addr = donors[0].local_addr().expect("donor0 addr");
        let donor1_addr = donors[1].local_addr().expect("donor1 addr");
        let donor31_addr = donors[31].local_addr().expect("donor31 addr");
        {
            let mut d = inet_port.lock();
            d.opts.active = opts::ActiveMode::Once;
            d.sock_select(SEL_READ, false);
            assert_eq!(d.selections.len(), 31);
            assert!(
                d.selections
                    .iter()
                    .any(|s| s.event() == donors[0].as_raw_fd())
            );
            assert!(
                !d.selections
                    .iter()
                    .any(|s| s.event() == donors[31].as_raw_fd())
            );
        }
        harness.host.reactor.wake();
        std::thread::sleep(Duration::from_millis(15));

        let sender = std::net::UdpSocket::bind("127.0.0.1:0").expect("sender");
        sender.send_to(b"via-donor31", donor31_addr).expect("stage");
        sender.send_to(b"wake-donor0", donor0_addr).expect("wake");
        let wait_until = Instant::now() + Duration::from_secs(2);
        while inet_port.lock().stats.recv_cnt == 0 && Instant::now() < wait_until {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(
            inet_port.lock().stats.recv_cnt,
            1,
            "readiness on live superseded donor must still trigger UDP input on current socket"
        );
        // Leave `"wake-donor0"` unread on `donors[0]`: once `{active, once}` cleared
        // `SEL_READ` on `event_mask`, `Desc.selections` still retains `donors[0]` while
        // `superseded_mutes` suppresses `donors[0]` in `epfd` so it never spins.

        // Re-arm `{active, true}` on `donors[31]` so all 32 donor ordinals remain in `selections`.
        {
            let mut d = inet_port.lock();
            d.opts.active = opts::ActiveMode::True;
            d.sock_select(SEL_READ, true);
            assert_eq!(d.selections.len(), 32);
        }
        harness.host.reactor.wake();

        // Closing superseded `donors[0..31]` while the reactor sleeps inside `epoll_wait`
        // (with NO manual `reactor.wake()`) must immediately release all 31 donor fd slots
        // and immediately release watched `donor1_addr` in the kernel because `epoll` holds
        // no in-flight `fdget` reference on watched open file descriptions.
        std::thread::sleep(Duration::from_millis(20));
        let last_donor = donors.pop().expect("last donor");
        assert!(
            std::net::UdpSocket::bind(donor1_addr).is_err(),
            "donor1 port is bound before drop"
        );
        let before_drop_fds = count_proc_self_fds();
        drop(donors);
        assert_eq!(
            count_proc_self_fds(),
            before_drop_fds - 31,
            "dropping 31 superseded donors must immediately free 31 fd slots in /proc/self/fd"
        );
        let rebound = std::net::UdpSocket::bind(donor1_addr).expect(
            "closing superseded donor while reactor is idle must immediately release kernel socket",
        );
        drop(rebound);

        // Modifying watch interest (`EPOLL_CTL_MOD`) on a closed donor ordinal detects
        // `ENOENT`/`EBADF` and prunes the closed watch without spinning or re-adding.
        {
            let mut d = inet_port.lock();
            for s in &mut d.selections {
                if s.event() != last_donor.as_raw_fd() {
                    drop(s.select(port_word.0, false, true));
                }
            }
            d.selections_rev = d.selections_rev.wrapping_add(1);
        }
        harness.host.reactor.wake();
        let prune_deadline = Instant::now() + Duration::from_secs(2);
        while inet_port.lock().selections.len() != 1 && Instant::now() < prune_deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        {
            let d = inet_port.lock();
            assert_eq!(
                d.selections.len(),
                1,
                "reactor must prune closed donor ordinals when EPOLL_CTL_MOD reports ENOENT/EBADF"
            );
            assert_eq!(d.selections[0].event(), last_donor.as_raw_fd());
        }

        // Confirm no busy-spin (`selections_rev` stays stable while idle) and
        // `last_donor` still delivers datagrams normally.
        let stable_rev = inet_port.lock().selections_rev;
        std::thread::sleep(Duration::from_millis(20));
        assert_eq!(inet_port.lock().selections_rev, stable_rev);
        sender.send_to(b"still-live", donor31_addr).expect("send");
        let live_deadline = Instant::now() + Duration::from_secs(2);
        while inet_port.lock().stats.recv_cnt < 2 && Instant::now() < live_deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(inet_port.lock().stats.recv_cnt, 2);

        driver.close();
        drop(last_donor);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn fdopen_superseded_stream_donor_closes_idle_and_ignores_recycled_pipe_fd() {
        let harness = Harness::new();
        let (_, owner_pid, _) = harness.host.trap.dir.reserve_pid_on(0);
        let port_word = harness
            .host
            .open(
                InetProto::Tcp,
                0,
                owner_pid,
                true,
                dreamvm_core_actor::io_port_driver::PortConfig::default(),
            )
            .expect("open tcp_inet port");
        let inet_port = harness.host.reactor.port(port_word.0).expect("registered");
        let driver = InetDriver(Arc::clone(&inet_port));

        let (donor1, peer1) =
            testing::socketpair(AddressFamily::UNIX, SocketType::STREAM).expect("stream pair 1");
        let (donor2, _peer2) =
            testing::socketpair(AddressFamily::UNIX, SocketType::STREAM).expect("stream pair 2");
        let donor1_raw = donor1.as_raw_fd();

        let make_tcp_local_fdopen = |raw: i32| {
            let mut buf = Vec::with_capacity(10);
            buf.push(5); // INET_AF_LOCAL
            buf.push(1); // INET_TYPE_STREAM
            buf.extend_from_slice(&raw.to_be_bytes());
            buf.extend_from_slice(&0u32.to_be_bytes());
            buf
        };

        // Install `donor1` and arm `SEL_READ` (`{active, true}`), then supersede with `donor2`
        // so DREAM's duplicate of `donor1` drops while `(donor1_raw, SEL_READ)` stays watched.
        assert_eq!(
            driver.control(
                CONTROL_MAGIC + req::FDOPEN,
                &make_tcp_local_fdopen(donor1_raw),
            ),
            Ok(ok(&[]))
        );
        {
            let mut d = inet_port.lock();
            d.opts.active = opts::ActiveMode::True;
            d.sock_select(SEL_READ, true);
        }
        harness.host.reactor.wake();
        std::thread::sleep(Duration::from_millis(20));

        assert_eq!(
            driver.control(
                CONTROL_MAGIC + req::FDOPEN,
                &make_tcp_local_fdopen(donor2.as_raw_fd()),
            ),
            Ok(ok(&[]))
        );
        // Let the reactor process the `FDOPEN(donor2)` wakeup and settle back into `epoll_wait`.
        std::thread::sleep(Duration::from_millis(25));

        // 1. Drop `donor1` WITHOUT calling `reactor.wake()`! `peer1` must observe `EOF` (`Ok(0)`)
        //    within 200ms while the reactor sleeps inside `epoll_wait`.
        rustix::io::ioctl_fionbio(&peer1, true).expect("peer1 nonblock");
        let mut eof_buf = [0u8; 16];
        assert_eq!(
            rustix::io::read(&peer1, &mut eof_buf),
            Err(rustix::io::Errno::AGAIN)
        );
        drop(donor1);

        let eof_deadline = Instant::now() + Duration::from_millis(200);
        let saw_eof = loop {
            match rustix::io::read(&peer1, &mut eof_buf) {
                Ok(0) => break true,
                Err(rustix::io::Errno::AGAIN) if Instant::now() < eof_deadline => {
                    std::thread::sleep(Duration::from_millis(2));
                }
                other => panic!("expected immediate EOF on peer1 without wake(), got {other:?}"),
            }
        };
        assert!(saw_eof);

        // 2. Immediately open pipes until a pipe descriptor reuses `donor1_raw`, ensure the
        //    readable end sits at `donor1_raw` with queued bytes (`POLLIN`), then wake the
        //    reactor on an unrelated event and verify zero bogus readiness on the port.
        let mut pipes: Vec<(OwnedFd, OwnedFd)> = Vec::new();
        let mut recycled: Option<(OwnedFd, OwnedFd)> = None;
        for _ in 0..64 {
            let (rx, tx) = rustix::pipe::pipe_with(
                rustix::pipe::PipeFlags::CLOEXEC | rustix::pipe::PipeFlags::NONBLOCK,
            )
            .expect("pipe");
            if rx.as_raw_fd() == donor1_raw {
                recycled = Some((rx, tx));
                break;
            }
            if tx.as_raw_fd() == donor1_raw {
                let tx_dup = rustix::io::fcntl_dupfd_cloexec(&tx, 0).expect("dup tx");
                let mut target = tx;
                rustix::io::dup2(&rx, &mut target).expect("dup2 rx onto donor1_raw");
                drop(rx);
                recycled = Some((target, tx_dup));
                break;
            }
            pipes.push((rx, tx));
        }
        drop(pipes);
        let (recycled_rx, recycled_tx) =
            recycled.expect("pipe allocation must reuse closed donor1_raw ordinal");
        assert_eq!(recycled_rx.as_raw_fd(), donor1_raw);
        assert_eq!(rustix::io::write(&recycled_tx, b"recycled-pipe"), Ok(13));

        // Unrelated reactor wakeup must NOT call `EPOLL_CTL_ADD` on `donor1_raw` or fire
        // bogus TCP input/close events on `inet_port`.
        harness.host.reactor.wake();
        std::thread::sleep(Duration::from_millis(30));
        {
            let d = inet_port.lock();
            assert_eq!(d.stats.recv_cnt, 0);
            assert!(!d.close.close_sent);
        }

        // Changing interest on `donor1_raw` uses `EPOLL_CTL_MOD`, which fails with `ENOENT`
        // on the recycled pipe's `struct file` and prunes `donor1_raw` instead of adding it.
        {
            let mut d = inet_port.lock();
            if let Some(sel) = d.selections.iter_mut().find(|s| s.event() == donor1_raw) {
                drop(sel.select(port_word.0, false, true));
                d.selections_rev = d.selections_rev.wrapping_add(1);
            }
        }
        harness.host.reactor.wake();
        let prune_deadline = Instant::now() + Duration::from_secs(2);
        while inet_port
            .lock()
            .selections
            .iter()
            .any(|s| s.event() == donor1_raw)
            && Instant::now() < prune_deadline
        {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(
            !inet_port
                .lock()
                .selections
                .iter()
                .any(|s| s.event() == donor1_raw),
            "EPOLL_CTL_MOD ENOENT on recycled pipe fd must prune stale donor watch"
        );
        assert_eq!(inet_port.lock().stats.recv_cnt, 0);

        driver.close();
        drop((recycled_rx, recycled_tx, donor2));
    }

    #[test]
    fn state_open_after_fdopen_consumes_expired_accept_deadlines_without_spinning() {
        let harness = Harness::new();
        let mut cx = harness.ctx();
        let dir = testing::LocalDir::new("fdopen-open-accept-deadline");
        let listener = testing::bound_local(SocketType::STREAM, &dir.path("listen"));
        rustix::io::ioctl_fionbio(&listener, true).expect("nonblock listener");
        rustix::net::listen(&listener, 4).expect("listen");

        let mut desc = Desc::new(InetProto::Tcp);
        desc.install_socket(listener);
        desc.family = Some(Family::Local);
        desc.state = STATE_LISTENING;

        // Queue two finite-timeout accepts (`STATE_MULTI_ACCEPTING`).
        assert_eq!(
            desc.tcp_ctl(&mut cx, req::ACCEPT, &20u32.to_be_bytes(), &mut None)
                .unwrap()[0],
            REP_OK
        );
        cx.caller = RawWord::pid(11, 0);
        assert_eq!(
            desc.tcp_ctl(&mut cx, req::ACCEPT, &40u32.to_be_bytes(), &mut None)
                .unwrap()[0],
            REP_OK
        );
        assert_eq!(desc.state, STATE_MULTI_ACCEPTING);
        assert_eq!(desc.accepts.len(), 2);
        let first_dl = desc.accepts[0].deadline.expect("first accept deadline");
        let second_dl = desc.accepts[1].deadline.expect("second accept deadline");

        // Replace listener with an unconnected stream socket -> `STATE_OPEN`.
        let replacement =
            testing::socket(AddressFamily::UNIX, SocketType::STREAM).expect("unconnected stream");
        let mut fdopen_data = Vec::with_capacity(10);
        fdopen_data.push(5); // INET_AF_LOCAL
        fdopen_data.push(1); // INET_TYPE_STREAM
        fdopen_data.extend_from_slice(&replacement.as_raw_fd().to_be_bytes());
        fdopen_data.extend_from_slice(&0u32.to_be_bytes());
        assert_eq!(
            desc.inet_ctl(&mut cx, req::FDOPEN, &fdopen_data),
            Ok(ok(&[]))
        );
        assert_eq!(desc.state, STATE_OPEN);
        assert_eq!(desc.accepts.len(), 2);
        assert_eq!(desc.earliest_deadline(), Some(first_dl));

        // Advancing past both deadlines in `STATE_OPEN` preserves both pending
        // accept operations untouched while consuming their expired deadlines so
        // `earliest_deadline()` becomes `None` (zero reactor busy-spin).
        desc.on_event(&mut cx, &[], first_dl);
        assert_eq!(desc.accepts.len(), 2);
        assert!(desc.accepts[0].deadline.is_none());
        assert_eq!(desc.earliest_deadline(), Some(second_dl));
        assert!(harness.take_messages(&mut cx).is_empty());

        desc.on_event(&mut cx, &[], second_dl);
        assert_eq!(desc.state, STATE_OPEN);
        assert_eq!(desc.accepts.len(), 2);
        assert!(desc.accepts.iter().all(|op| op.deadline.is_none()));
        assert!(
            desc.earliest_deadline().is_none(),
            "expired accept deadlines in STATE_OPEN must be consumed so the reactor does not spin"
        );
        assert!(harness.take_messages(&mut cx).is_empty());
    }

    #[cfg(target_os = "linux")]
    fn occupy_fd_with_pipe(target_fd: i32) -> (OwnedFd, OwnedFd) {
        let mut pipes: Vec<(OwnedFd, OwnedFd)> = Vec::new();
        let mut recycled: Option<(OwnedFd, OwnedFd)> = None;
        for _ in 0..64 {
            let (rx, tx) = rustix::pipe::pipe_with(
                rustix::pipe::PipeFlags::CLOEXEC | rustix::pipe::PipeFlags::NONBLOCK,
            )
            .expect("pipe");
            if rx.as_raw_fd() == target_fd {
                recycled = Some((rx, tx));
                break;
            }
            if tx.as_raw_fd() == target_fd {
                let tx_dup = rustix::io::fcntl_dupfd_cloexec(&tx, 0).expect("dup tx");
                let mut target = tx;
                rustix::io::dup2(&rx, &mut target).expect("dup2 rx onto target_fd");
                drop(rx);
                recycled = Some((target, tx_dup));
                break;
            }
            pipes.push((rx, tx));
        }
        drop(pipes);
        let pair = recycled.expect("pipe allocation must reuse closed target_fd ordinal");
        assert_eq!(pair.0.as_raw_fd(), target_fd);
        pair
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn fdopen_epoll_del_enoent_with_kept_dup_rebuilds_epfd_without_spinning() {
        let harness = Harness::new();
        let (_, owner_pid, _) = harness.host.trap.dir.reserve_pid_on(0);
        let port_word = harness
            .host
            .open(
                InetProto::Tcp,
                0,
                owner_pid,
                true,
                dreamvm_core_actor::io_port_driver::PortConfig::default(),
            )
            .expect("open tcp_inet port");
        let inet_port = harness.host.reactor.port(port_word.0).expect("registered");
        let driver = InetDriver(Arc::clone(&inet_port));

        let (donor, peer) =
            testing::socketpair(AddressFamily::UNIX, SocketType::STREAM).expect("stream pair");
        let kept_dup =
            rustix::io::fcntl_dupfd_cloexec(&donor, 0).expect("dup donor keeping file_A");
        let donor_raw = donor.as_raw_fd();

        let mut fdopen_buf = Vec::with_capacity(10);
        fdopen_buf.push(5); // INET_AF_LOCAL
        fdopen_buf.push(1); // INET_TYPE_STREAM
        fdopen_buf.extend_from_slice(&donor_raw.to_be_bytes());
        fdopen_buf.extend_from_slice(&0u32.to_be_bytes());
        assert_eq!(
            driver.control(CONTROL_MAGIC + req::FDOPEN, &fdopen_buf),
            Ok(ok(&[]))
        );
        {
            let mut d = inet_port.lock();
            d.opts.active = opts::ActiveMode::True;
            d.sock_select(SEL_READ, true);
        }
        harness.host.reactor.wake();
        std::thread::sleep(Duration::from_millis(25));

        // Close `donor` while `kept_dup` (and `d.socket`) keeps `file_A` open, occupy
        // `donor_raw` with a `pipe()`, then deselect `(donor_raw, SEL_READ)` so
        // `EPOLL_CTL_DEL` returns `ENOENT` and triggers an `epfd` rebuild.
        drop(donor);
        let (pipe_rx, pipe_tx) = occupy_fd_with_pipe(donor_raw);
        {
            let mut d = inet_port.lock();
            d.opts.active = opts::ActiveMode::Passive;
            d.sock_select(SEL_READ, false);
        }
        harness.host.reactor.wake();
        std::thread::sleep(Duration::from_millis(25));

        // Make `file_A` readable via `peer`; without `epfd` rebuild, `epoll_wait` would
        // spin continuously on the orphaned `epitem` whose token was deleted.
        assert_eq!(rustix::io::write(&peer, b"trigger-file-a"), Ok(14));
        std::thread::sleep(Duration::from_millis(20));
        let wakeups_before = harness
            .host
            .reactor
            .poll_wakeups
            .load(std::sync::atomic::Ordering::Acquire);
        std::thread::sleep(Duration::from_millis(100));
        let wakeups_after = harness
            .host
            .reactor
            .poll_wakeups
            .load(std::sync::atomic::Ordering::Acquire);
        assert_eq!(
            wakeups_after, wakeups_before,
            "rebuilt inet reactor epfd must stay idle (0 spurious wakeups over 100ms)"
        );

        driver.close();
        drop((pipe_rx, pipe_tx, kept_dup, peer));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn fdopen_inode_check_rejects_recycled_pipe_before_first_add_and_between_deselect_and_rearm() {
        let harness = Harness::new();
        let (_, owner_pid, _) = harness.host.trap.dir.reserve_pid_on(0);
        let port_word = harness
            .host
            .open(
                InetProto::Tcp,
                0,
                owner_pid,
                true,
                dreamvm_core_actor::io_port_driver::PortConfig::default(),
            )
            .expect("open tcp_inet port");
        let inet_port = harness.host.reactor.port(port_word.0).expect("registered");
        let driver = InetDriver(Arc::clone(&inet_port));

        let make_tcp_local_fdopen = |raw: i32| {
            let mut buf = Vec::with_capacity(10);
            buf.push(5); // INET_AF_LOCAL
            buf.push(1); // INET_TYPE_STREAM
            buf.extend_from_slice(&raw.to_be_bytes());
            buf.extend_from_slice(&0u32.to_be_bytes());
            buf
        };

        // Case A: close + `pipe()` reuse BEFORE first reactor `EPOLL_CTL_ADD`.
        let (donor1, _peer1) =
            testing::socketpair(AddressFamily::UNIX, SocketType::STREAM).expect("pair 1");
        let donor1_raw = donor1.as_raw_fd();
        assert_eq!(
            driver.control(
                CONTROL_MAGIC + req::FDOPEN,
                &make_tcp_local_fdopen(donor1_raw),
            ),
            Ok(ok(&[]))
        );
        std::thread::sleep(Duration::from_millis(20));

        // Arm `SEL_READ` under the port lock, then close `donor1` and replace `donor1_raw`
        // with a readable `pipe()` BEFORE waking the reactor for the first `EPOLL_CTL_ADD`.
        {
            let mut d = inet_port.lock();
            d.opts.active = opts::ActiveMode::True;
            d.sock_select(SEL_READ, true);
        }
        drop(donor1);
        let (p1_rx, p1_tx) = occupy_fd_with_pipe(donor1_raw);
        assert_eq!(rustix::io::write(&p1_tx, b"pipe-before-first-add"), Ok(21));

        harness.host.reactor.wake();
        let dl1 = Instant::now() + Duration::from_secs(2);
        while inet_port
            .lock()
            .selections
            .iter()
            .any(|s| s.event() == donor1_raw)
            && Instant::now() < dl1
        {
            std::thread::sleep(Duration::from_millis(5));
        }
        {
            let d = inet_port.lock();
            assert!(!d.selections.iter().any(|s| s.event() == donor1_raw));
            assert_eq!(d.stats.recv_cnt, 0);
            assert!(!d.close.close_sent);
        }
        std::thread::sleep(Duration::from_millis(20));
        let w1_before = harness
            .host
            .reactor
            .poll_wakeups
            .load(std::sync::atomic::Ordering::Acquire);
        std::thread::sleep(Duration::from_millis(60));
        assert_eq!(
            harness
                .host
                .reactor
                .poll_wakeups
                .load(std::sync::atomic::Ordering::Acquire),
            w1_before
        );
        drop((p1_rx, p1_tx));

        // Case B: close + `pipe()` reuse BETWEEN deselection and rearming.
        let (donor2, _peer2) =
            testing::socketpair(AddressFamily::UNIX, SocketType::STREAM).expect("pair 2");
        let donor2_raw = donor2.as_raw_fd();
        assert_eq!(
            driver.control(
                CONTROL_MAGIC + req::FDOPEN,
                &make_tcp_local_fdopen(donor2_raw),
            ),
            Ok(ok(&[]))
        );
        {
            let mut d = inet_port.lock();
            d.opts.active = opts::ActiveMode::True;
            d.sock_select(SEL_READ, true);
        }
        harness.host.reactor.wake();
        std::thread::sleep(Duration::from_millis(25));

        // Deselect `donor2_raw` and let the reactor remove it from `epfd`.
        {
            let mut d = inet_port.lock();
            d.opts.active = opts::ActiveMode::Passive;
            d.sock_select(SEL_READ, false);
        }
        harness.host.reactor.wake();
        std::thread::sleep(Duration::from_millis(25));

        // Rearm `SEL_READ` while `donor2` is open, then close `donor2` and reuse
        // `donor2_raw` for a readable `pipe()` BEFORE waking the reactor.
        {
            let mut d = inet_port.lock();
            d.opts.active = opts::ActiveMode::True;
            d.sock_select(SEL_READ, true);
        }
        drop(donor2);
        let (p2_rx, p2_tx) = occupy_fd_with_pipe(donor2_raw);
        assert_eq!(rustix::io::write(&p2_tx, b"pipe-between-rearm"), Ok(18));

        harness.host.reactor.wake();
        let dl2 = Instant::now() + Duration::from_secs(2);
        while inet_port
            .lock()
            .selections
            .iter()
            .any(|s| s.event() == donor2_raw)
            && Instant::now() < dl2
        {
            std::thread::sleep(Duration::from_millis(5));
        }
        {
            let d = inet_port.lock();
            assert!(!d.selections.iter().any(|s| s.event() == donor2_raw));
            assert_eq!(d.stats.recv_cnt, 0);
            assert!(!d.close.close_sent);
        }
        std::thread::sleep(Duration::from_millis(20));
        let w2_before = harness
            .host
            .reactor
            .poll_wakeups
            .load(std::sync::atomic::Ordering::Acquire);
        std::thread::sleep(Duration::from_millis(60));
        assert_eq!(
            harness
                .host
                .reactor
                .poll_wakeups
                .load(std::sync::atomic::Ordering::Acquire),
            w2_before
        );

        driver.close();
        drop((p2_rx, p2_tx));
    }

    #[test]
    fn fdopen_stale_epoch_fired_event_does_not_prune_or_trigger_reinstalled_selection() {
        let harness = Harness::new();
        let mut cx = harness.ctx();
        let (donor1, peer1) =
            testing::socketpair(AddressFamily::UNIX, SocketType::STREAM).expect("pair");
        let donor_raw = donor1.as_raw_fd();
        assert_eq!(rustix::io::write(&peer1, b"hello"), Ok(5));

        let mut fdopen_buf = Vec::with_capacity(10);
        fdopen_buf.push(5); // INET_AF_LOCAL
        fdopen_buf.push(1); // INET_TYPE_STREAM
        fdopen_buf.extend_from_slice(&donor_raw.to_be_bytes());
        fdopen_buf.extend_from_slice(&0u32.to_be_bytes());

        let mut desc = Desc::new(InetProto::Tcp);
        assert_eq!(
            desc.inet_ctl(&mut cx, req::FDOPEN, &fdopen_buf),
            Ok(ok(&[]))
        );
        desc.opts.active = opts::ActiveMode::True;
        desc.sock_select(SEL_READ, true);
        let old_epoch = desc.fd_epoch;
        let stale = fired(&desc);

        // Reinstall `donor_raw` via a second `FDOPEN`, advancing `fd_epoch`.
        assert_eq!(
            desc.inet_ctl(&mut cx, req::FDOPEN, &fdopen_buf),
            Ok(ok(&[]))
        );
        let new_epoch = desc.fd_epoch;
        assert_ne!(new_epoch, old_epoch);
        assert_eq!(desc.selections.len(), 1);
        assert_eq!(desc.selections[0].epoch, new_epoch);

        // Neither a stale `nval` nor a stale `readable` event carrying `old_epoch`
        // may prune or trigger the newly installed `(donor_raw, new_epoch)` selection.
        let now = Instant::now();
        desc.on_event(
            &mut cx,
            &[
                Fired {
                    nval: true,
                    ..stale
                },
                stale,
            ],
            now,
        );
        assert_eq!(desc.selections.len(), 1);
        assert_eq!(desc.selections[0].epoch, new_epoch);
        assert_eq!(desc.stats.recv_cnt, 0);
        assert!(harness.take_messages(&mut cx).is_empty());

        // Matching `new_epoch` delivers normally.
        let current = fired(&desc);
        desc.on_event(&mut cx, &[current], now);
        assert_eq!(desc.stats.recv_cnt, 1);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn fdopen_continuously_readable_superseded_donor_disarms_after_nonprogress_without_spinning() {
        let harness = Harness::new();
        let (_, owner_pid, _) = harness.host.trap.dir.reserve_pid_on(0);
        let port_word = harness
            .host
            .open(
                InetProto::Tcp,
                0,
                owner_pid,
                true,
                dreamvm_core_actor::io_port_driver::PortConfig::default(),
            )
            .expect("open tcp_inet port");
        let inet_port = harness.host.reactor.port(port_word.0).expect("registered");
        let driver = InetDriver(Arc::clone(&inet_port));

        let (donor1, peer1) =
            testing::socketpair(AddressFamily::UNIX, SocketType::STREAM).expect("pair 1");
        let (donor2, peer2) =
            testing::socketpair(AddressFamily::UNIX, SocketType::STREAM).expect("pair 2");

        let make_tcp_local_fdopen = |raw: i32| {
            let mut buf = Vec::with_capacity(10);
            buf.push(5); // INET_AF_LOCAL
            buf.push(1); // INET_TYPE_STREAM
            buf.extend_from_slice(&raw.to_be_bytes());
            buf.extend_from_slice(&0u32.to_be_bytes());
            buf
        };

        // Install `donor1` (`{active, true}`), then supersede with idle `donor2` (`{active, true}`)
        // while `donor1` stays open with unread bytes queued on `peer1`.
        assert_eq!(
            driver.control(
                CONTROL_MAGIC + req::FDOPEN,
                &make_tcp_local_fdopen(donor1.as_raw_fd()),
            ),
            Ok(ok(&[]))
        );
        {
            let mut d = inet_port.lock();
            d.opts.active = opts::ActiveMode::True;
            d.sock_select(SEL_READ, true);
        }
        assert_eq!(
            driver.control(
                CONTROL_MAGIC + req::FDOPEN,
                &make_tcp_local_fdopen(donor2.as_raw_fd()),
            ),
            Ok(ok(&[]))
        );
        {
            let mut d = inet_port.lock();
            d.opts.active = opts::ActiveMode::True;
            d.sock_select(SEL_READ, true);
            assert_eq!(d.selections.len(), 2);
        }
        harness.host.reactor.wake();
        std::thread::sleep(Duration::from_millis(25));

        // Queue unread bytes on superseded `donor1` while current `donor2` is idle (`EAGAIN`)
        // and already watches `SEL_READ` directly: `donor1` wakes the port once, preserves
        // `donor1`'s OTP `driver_select` entry intact in `d.selections`, and mutes `donor1`
        // in `epfd` until the port is mutated so `epoll_wait` stays completely idle.
        assert_eq!(rustix::io::write(&peer1, b"stays-unread"), Ok(12));
        let mute_dl = Instant::now() + Duration::from_secs(2);
        while inet_port.lock().mute_rev == 0 && Instant::now() < mute_dl {
            std::thread::sleep(Duration::from_millis(5));
        }
        {
            let d = inet_port.lock();
            assert_eq!(
                d.selections.len(),
                2,
                "Desc.selections must preserve superseded driver_select entries across FDOPEN"
            );
            assert!(
                d.selections
                    .iter()
                    .any(|s| s.event() == donor1.as_raw_fd() && s.watches.read.is_some())
            );
        }
        std::thread::sleep(Duration::from_millis(20));
        let w_before = harness
            .host
            .reactor
            .poll_wakeups
            .load(std::sync::atomic::Ordering::Acquire);
        std::thread::sleep(Duration::from_millis(100));
        assert_eq!(
            harness
                .host
                .reactor
                .poll_wakeups
                .load(std::sync::atomic::Ordering::Acquire),
            w_before,
            "superseded readable donor must not spin reactor when current socket is idle"
        );

        // Current `donor2` remains selected and delivers data normally when `peer2` writes.
        assert_eq!(rustix::io::write(&peer2, b"for-donor2"), Ok(10));
        let recv_dl = Instant::now() + Duration::from_secs(2);
        while inet_port.lock().stats.recv_cnt == 0 && Instant::now() < recv_dl {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(inet_port.lock().stats.recv_cnt, 1);

        // Switching `FDOPEN` back to `donor1` re-activates its preserved `SEL_READ`
        // selection and delivers `"stays-unread"` immediately (matching `active_open_role`).
        assert_eq!(
            driver.control(
                CONTROL_MAGIC + req::FDOPEN,
                &make_tcp_local_fdopen(donor1.as_raw_fd()),
            ),
            Ok(ok(&[]))
        );
        let switch_dl = Instant::now() + Duration::from_secs(2);
        while inet_port.lock().stats.recv_cnt < 2 && Instant::now() < switch_dl {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(inet_port.lock().stats.recv_cnt, 2);

        driver.close();
        drop((donor1, peer1, donor2, peer2));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn inet_reactor_survives_emfile_poller_rebuild_and_recovers_once_fd_freed() {
        if std::env::var_os("DREAMVM_EMFILE_ISOLATED").is_none() {
            let out = std::process::Command::new(std::env::current_exe().expect("current_exe"))
                .arg("--exact")
                .arg("port::inet::tests::inet_reactor_survives_emfile_poller_rebuild_and_recovers_once_fd_freed")
                .arg("--nocapture")
                .env("DREAMVM_EMFILE_ISOLATED", "1")
                .output()
                .expect("spawn isolated EMFILE subprocess");
            assert!(
                out.status.success(),
                "isolated inet EMFILE test failed:\nstdout:\n{}\nstderr:\n{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            );
            return;
        }

        let harness = Harness::new();
        let (_, owner_pid, _) = harness.host.trap.dir.reserve_pid_on(0);
        let port_word = harness
            .host
            .open(
                InetProto::Tcp,
                0,
                owner_pid,
                true,
                dreamvm_core_actor::io_port_driver::PortConfig::default(),
            )
            .expect("open tcp_inet port");
        let inet_port = harness.host.reactor.port(port_word.0).expect("registered");
        let driver = InetDriver(Arc::clone(&inet_port));

        let (donor, peer) =
            testing::socketpair(AddressFamily::UNIX, SocketType::STREAM).expect("donor pair");
        let kept_dup =
            rustix::io::fcntl_dupfd_cloexec(&donor, 0).expect("dup donor keeping file_A");
        let (live_donor, live_peer) =
            testing::socketpair(AddressFamily::UNIX, SocketType::STREAM).expect("live pair");
        let donor_raw = donor.as_raw_fd();

        let make_tcp_local_fdopen = |raw: i32| {
            let mut buf = Vec::with_capacity(10);
            buf.push(5); // INET_AF_LOCAL
            buf.push(1); // INET_TYPE_STREAM
            buf.extend_from_slice(&raw.to_be_bytes());
            buf.extend_from_slice(&0u32.to_be_bytes());
            buf
        };

        assert_eq!(
            driver.control(
                CONTROL_MAGIC + req::FDOPEN,
                &make_tcp_local_fdopen(donor_raw)
            ),
            Ok(ok(&[]))
        );
        {
            let mut d = inet_port.lock();
            d.opts.active = opts::ActiveMode::True;
            d.sock_select(SEL_READ, true);
        }
        harness.host.reactor.wake();
        std::thread::sleep(Duration::from_millis(25));

        // Drop `donor` (`d.socket` still keeps `file_A` open!), reuse `donor_raw` for a
        // `pipe()`, and pre-install `live_donor` while descriptors are still available,
        // keeping `donor_raw` in `selections` until `RLIMIT_NOFILE` is clamped.
        drop(donor);
        let (pipe_rx, pipe_tx) = occupy_fd_with_pipe(donor_raw);
        assert_eq!(
            driver.control(
                CONTROL_MAGIC + req::FDOPEN,
                &make_tcp_local_fdopen(live_donor.as_raw_fd()),
            ),
            Ok(ok(&[]))
        );
        std::thread::sleep(Duration::from_millis(20));
        assert_eq!(rustix::io::write(&peer, b"orphan-ready"), Ok(12));

        // Clamp soft `RLIMIT_NOFILE` to `0` so `EpollPoller::new()` fails with `EMFILE`,
        // then remove `(donor_raw)` from `selections` (`EPOLL_CTL_DEL` -> `ENOENT` -> rebuild).
        let clamp = crate::net::raw_sockopt::ScopedSoftNofileClamp::zero().expect("clamp nofile");
        {
            let mut d = inet_port.lock();
            d.selections.retain(|s| s.event() != donor_raw);
            d.selections_rev = d.selections_rev.wrapping_add(1);
        }
        harness.host.reactor.wake();
        let w_start = harness
            .host
            .reactor
            .poll_wakeups
            .load(std::sync::atomic::Ordering::Acquire);
        std::thread::sleep(Duration::from_millis(25));
        let w_end = harness
            .host
            .reactor
            .poll_wakeups
            .load(std::sync::atomic::Ordering::Acquire);
        assert!(
            w_end.saturating_sub(w_start) < 60,
            "inet reactor orphan backoff must bound wakeups during EMFILE"
        );

        // Restore `RLIMIT_NOFILE` WITHOUT calling `reactor.wake()`: the reactor thread
        // must remain alive, finish rebuilding `epfd` automatically, go idle, and serve
        // `live_donor` readiness afterward.
        drop(clamp);
        std::thread::sleep(Duration::from_millis(35));
        let w_idle = harness
            .host
            .reactor
            .poll_wakeups
            .load(std::sync::atomic::Ordering::Acquire);
        std::thread::sleep(Duration::from_millis(60));
        assert_eq!(
            harness
                .host
                .reactor
                .poll_wakeups
                .load(std::sync::atomic::Ordering::Acquire),
            w_idle,
            "inet reactor must finish epfd rebuild after EMFILE clears and stay idle"
        );

        {
            let mut d = inet_port.lock();
            d.opts.active = opts::ActiveMode::True;
            d.sock_select(SEL_READ, true);
        }
        harness.host.reactor.wake();
        assert_eq!(rustix::io::write(&live_peer, b"alive"), Ok(5));
        let dl = Instant::now() + Duration::from_secs(2);
        while inet_port.lock().stats.recv_cnt == 0 && Instant::now() < dl {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(inet_port.lock().stats.recv_cnt, 1);

        driver.close();
        drop((pipe_rx, pipe_tx, kept_dup, peer, live_donor, live_peer));
    }

    #[test]
    fn port_close_after_open_and_fdopen_releases_original_and_duplicate_sockets_immediately() {
        let harness = Harness::new();
        let (_, owner_pid, _) = harness.host.trap.dir.reserve_pid_on(0);
        let port_word = harness
            .host
            .open(
                InetProto::Tcp,
                0,
                owner_pid,
                true,
                dreamvm_core_actor::io_port_driver::PortConfig::default(),
            )
            .expect("open tcp_inet port");
        let inet_port = harness.host.reactor.port(port_word.0).expect("registered");
        let driver = InetDriver(Arc::clone(&inet_port));

        // 1. `OPEN` + `BIND` on `127.0.0.1:0` allocates `F0`, which moves to
        //    `Desc.original_socket` on the subsequent `FDOPEN`.
        assert_eq!(
            driver.control(CONTROL_MAGIC + req::OPEN, &[1, 1, 1]),
            Ok(ok(&[]))
        );
        let bind_reply = driver
            .control(CONTROL_MAGIC + req::BIND, &[1, 0, 0, 127, 0, 0, 1])
            .expect("bind F0");
        assert_eq!(bind_reply[0], REP_OK);
        let orig_port = u16::from_be_bytes([bind_reply[1], bind_reply[2]]);
        let orig_addr = std::net::SocketAddr::from(([127, 0, 0, 1], orig_port));

        // 2. `FDOPEN` a connected stream donor `(donor, peer)`, plus a separate
        //    `kept_donor` pair to confirm caller-owned descriptors are never closed.
        let (donor, peer) =
            testing::socketpair(AddressFamily::UNIX, SocketType::STREAM).expect("donor pair");
        rustix::io::ioctl_fionbio(&peer, true).expect("peer nonblock");
        let mut fdopen_buf = Vec::with_capacity(10);
        fdopen_buf.push(5); // INET_AF_LOCAL
        fdopen_buf.push(1); // INET_TYPE_STREAM
        fdopen_buf.extend_from_slice(&donor.as_raw_fd().to_be_bytes());
        fdopen_buf.extend_from_slice(&0u32.to_be_bytes());
        assert_eq!(
            driver.control(CONTROL_MAGIC + req::FDOPEN, &fdopen_buf),
            Ok(ok(&[]))
        );

        // Drop the caller's `donor` handle so ONLY DREAM's `FDOPEN` duplicate keeps
        // `peer` open, and confirm both `orig_addr` and `peer` are still held open.
        drop(donor);
        assert!(
            std::net::TcpListener::bind(orig_addr).is_err(),
            "original_socket must still hold orig_addr before port close"
        );
        let mut eof_buf = [0u8; 8];
        assert_eq!(
            rustix::io::read(&peer, &mut eof_buf),
            Err(rustix::io::Errno::AGAIN),
            "FDOPEN duplicate must still keep peer connected before port close"
        );

        // 3. `driver.close()` (`erlang:port_close`) must synchronously drop both
        //    `self.socket` (FDOPEN duplicate) and `self.original_socket` (`F0`)
        //    before returning, with zero sleep or reactor refresh race.
        driver.close();
        let rebound = std::net::TcpListener::bind(orig_addr)
            .expect("orig_addr must be immediately rebindable upon port close");
        drop(rebound);
        assert_eq!(
            rustix::io::read(&peer, &mut eof_buf),
            Ok(0),
            "peer must observe immediate EOF upon port close"
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn inet_host_open_under_emfile_fails_before_port_slot_and_recovers_after_rlimit_restored() {
        if std::env::var_os("DREAMVM_EMFILE_ISOLATED").is_none() {
            let out = std::process::Command::new(std::env::current_exe().expect("current_exe"))
                .arg("--exact")
                .arg("port::inet::tests::inet_host_open_under_emfile_fails_before_port_slot_and_recovers_after_rlimit_restored")
                .arg("--nocapture")
                .env("DREAMVM_EMFILE_ISOLATED", "1")
                .output()
                .expect("spawn isolated EMFILE subprocess");
            assert!(
                out.status.success(),
                "isolated inet EMFILE open test failed:\nstdout:\n{}\nstderr:\n{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            );
            return;
        }

        let harness = Harness::new();
        let (_, owner_pid, _) = harness.host.trap.dir.reserve_pid_on(0);

        // Clamp soft RLIMIT_NOFILE to 0 BEFORE the reactor has started: `open`
        // must fail cleanly with `SystemLimit` BEFORE allocating any port slot,
        // and must NOT permanently poison the reactor.
        let clamp = crate::net::raw_sockopt::ScopedSoftNofileClamp::zero().expect("clamp nofile");
        let err = harness
            .host
            .open(
                InetProto::Tcp,
                0,
                owner_pid,
                true,
                dreamvm_core_actor::io_port_driver::PortConfig::default(),
            )
            .unwrap_err();
        assert_eq!(err, PortError::SystemLimit);
        assert_eq!(
            harness.host.table.live_port_count(),
            0,
            "failed reactor startup must not allocate or leak a port slot"
        );
        drop(clamp);

        // Restoring RLIMIT_NOFILE lets a subsequent `open` start the reactor cleanly.
        let port_word = harness
            .host
            .open(
                InetProto::Tcp,
                0,
                owner_pid,
                true,
                dreamvm_core_actor::io_port_driver::PortConfig::default(),
            )
            .expect("open must recover once RLIMIT_NOFILE is restored");
        let inet_port = harness.host.reactor.port(port_word.0).expect("registered");
        InetDriver(inet_port).close();
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn inet_host_unrelated_exit_and_fast_path_send_trigger_zero_reactor_wakeups() {
        let harness = Harness::new();
        let (_, owner_pid, _) = harness.host.trap.dir.reserve_pid_on(0);
        let (_, unrelated_pid, _) = harness.host.trap.dir.reserve_pid_on(0);
        let port_word = harness
            .host
            .open(
                InetProto::Tcp,
                0,
                owner_pid,
                true,
                dreamvm_core_actor::io_port_driver::PortConfig::default(),
            )
            .expect("open tcp_inet port");
        let inet_port = harness.host.reactor.port(port_word.0).expect("registered");
        let driver = InetDriver(Arc::clone(&inet_port));

        let (donor, peer) =
            testing::socketpair(AddressFamily::UNIX, SocketType::STREAM).expect("socketpair");
        let mut fdopen_buf = Vec::with_capacity(10);
        fdopen_buf.push(5); // INET_AF_LOCAL
        fdopen_buf.push(1); // INET_TYPE_STREAM
        fdopen_buf.extend_from_slice(&donor.as_raw_fd().to_be_bytes());
        fdopen_buf.extend_from_slice(&0u32.to_be_bytes());
        assert_eq!(
            driver.control(CONTROL_MAGIC + req::FDOPEN, &fdopen_buf),
            Ok(ok(&[]))
        );
        // Set passive mode so no read select churns.
        assert_eq!(
            driver.control(CONTROL_MAGIC + req::SETOPTS, &[22, 0, 0, 0, 0]),
            Ok(ok(&[]))
        );
        // Let the reactor process the initial registration and go idle.
        std::thread::sleep(Duration::from_millis(25));

        let w0 = harness
            .host
            .reactor
            .poll_wakeups
            .load(std::sync::atomic::Ordering::Acquire);

        // 1. Exiting an unrelated process that owns no inet ports causes 0 reactor wakeups.
        for _ in 0..32 {
            harness.host.on_process_exit(unrelated_pid);
        }
        std::thread::sleep(Duration::from_millis(20));
        assert_eq!(
            harness
                .host
                .reactor
                .poll_wakeups
                .load(std::sync::atomic::Ordering::Acquire),
            w0,
            "unrelated process exit must not wake the inet reactor"
        );

        // 2. Fast-path immediate sends (`<<0:16, Payload/binary>>`) that write straight
        //    to the kernel without queuing or changing reactor state cause 0 reactor wakeups.
        for _ in 0..8 {
            assert!(matches!(
                driver.command_from(
                    owner_pid,
                    b"\x00\x00fast-path",
                    &[],
                    harness.host.trap.as_ref()
                ),
                SyncWriteOutcome::Completed
            ));
        }
        std::thread::sleep(Duration::from_millis(20));
        assert_eq!(
            harness
                .host
                .reactor
                .poll_wakeups
                .load(std::sync::atomic::Ordering::Acquire),
            w0,
            "fast-path non-queued sends must not wake the inet reactor"
        );

        let mut buf = [0u8; 72];
        let mut got = 0usize;
        while got < buf.len() {
            got += rustix::io::read(&peer, &mut buf[got..]).expect("read peer");
        }
        assert_eq!(&buf[..9], b"fast-path");

        driver.close();
        drop((donor, peer));
    }

    fn wait_until(what: &str, cond: impl Fn() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while !cond() {
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    fn open_tcp(harness: &Harness) -> (RawWord, Arc<InetPort>) {
        let (_, owner, _) = harness.host.trap.dir.reserve_pid_on(0);
        let port = harness
            .host
            .open(InetProto::Tcp, 0, owner, true, PortConfig::default())
            .expect("open port");
        (port, harness.host.reactor.port(port.0).expect("registered"))
    }

    fn fdopen_local_stream(raw: i32) -> Vec<u8> {
        [&[5, 1][..], &raw.to_be_bytes(), &0u32.to_be_bytes()].concat()
    }

    fn stream_pair() -> (OwnedFd, OwnedFd) {
        testing::nonblocking_stream_pair()
    }

    /// Two ports on one donor: one reads it while the other waits to write.
    #[test]
    fn two_ports_split_the_directions_of_one_descriptor() {
        let harness = Harness::new();
        let (donor, peer) = stream_pair();
        let (_, reader) = open_tcp(&harness);
        let (_, writer) = open_tcp(&harness);
        for port in [&reader, &writer] {
            let reply = InetDriver(Arc::clone(port)).control(
                CONTROL_MAGIC + req::FDOPEN,
                &fdopen_local_stream(donor.as_raw_fd()),
            );
            assert_eq!(reply, Ok(ok(&[])));
        }
        {
            let mut desc = reader.lock();
            desc.opts.active = opts::ActiveMode::True;
            desc.sock_select(SEL_READ, true);
        }
        let big = vec![7u8; 4 << 20];
        writer.with(CALLER, |desc, cx| {
            desc.tcp_command(cx, &testing::command(&big));
            assert!(desc.output_len > 0 && desc.event_mask == SEL_WRITE);
        });
        harness.host.reactor.wake();

        rustix::io::write(&peer, b"in").expect("peer writes");
        wait_until("the reader", || reader.lock().stats.recv_oct == 2);
        assert!(writer.lock().output_len > 0);
        let (mut got, mut buf) = (0, vec![0u8; 1 << 16]);
        wait_until("the writer", || writer.lock().output_len < big.len());
        let deadline = Instant::now() + Duration::from_secs(5);
        while got < big.len() && Instant::now() < deadline {
            match rustix::io::read(&peer, &mut buf) {
                Ok(n) => got += n,
                Err(_) => std::thread::sleep(Duration::from_millis(1)),
            }
        }
        assert_eq!(got, big.len());
        wait_until("the queue to drain", || writer.lock().output_len == 0);
        assert_eq!(writer.lock().stats.recv_oct, 0);
        harness.host.stop();
    }

    /// The `socket` NIF selecting a port's descriptor ends the port's select,
    /// and a sample from before that stays dead when the port selects again.
    #[test]
    fn a_nif_select_invalidates_a_ports_earlier_readiness() {
        let harness = Harness::new();
        let mut cx = harness.ctx();
        let (mut desc, peer) = connected();
        desc.opts.active = opts::ActiveMode::True;
        desc.sock_select(SEL_READ, true);
        rustix::io::write(&peer, b"data").expect("peer writes");
        let sampled = fired(&desc);

        let sock = dreamvm_core_heap::cold_resources::ColdHandleId {
            kind: dreamvm_core_heap::cold_resources::ColdKind::Resource,
            slot_idx: 1,
            generation: 1,
        };
        desc.custody.lock().claim_nif(sock, sampled.key);
        desc.on_event(&mut cx, &[sampled], Instant::now());
        assert_eq!(desc.stats.recv_cnt, 0);

        desc.sock_select(SEL_READ, true);
        assert!(desc.custody.lock().nif_owner(sampled.key).is_none());
        let invalid = Fired {
            nval: true,
            ..sampled
        };
        desc.on_event(&mut cx, &[sampled, invalid], Instant::now());
        assert_eq!((desc.stats.recv_cnt, desc.selections.len()), (0, 1));
        let current = fired(&desc);
        desc.on_event(&mut cx, &[current], Instant::now());
        assert_eq!(desc.stats.recv_cnt, 1);
    }

    #[test]
    fn fdopen_refuses_a_donor_it_cannot_tell_from_the_numbers_holder() {
        let harness = Harness::new();
        let mut cx = harness.ctx();
        let (donor, _peer) = stream_pair();
        let request = fdopen_local_stream(donor.as_raw_fd());
        let custody = Arc::new(FdCustodyTable::new());
        custody.lock().ambiguous_identity = true;
        let mut first = Desc::for_port(InetProto::Tcp, Arc::clone(&custody), 1);
        let mut second = Desc::for_port(InetProto::Tcp, custody, 2);
        assert_eq!(first.inet_ctl(&mut cx, req::FDOPEN, &request), Ok(ok(&[])));
        assert_eq!(
            second.inet_ctl(&mut cx, req::FDOPEN, &request),
            Ok(error("ebusy"))
        );
        assert!(second.socket.is_none() && second.state == STATE_CLOSED);
        drop(first);
        assert_eq!(second.inet_ctl(&mut cx, req::FDOPEN, &request), Ok(ok(&[])));
    }

    #[test]
    fn a_reactor_that_cannot_run_registers_and_opens_nothing() {
        let harness = Harness::new();
        let reactor = &harness.host.reactor;
        reactor.stop();
        let port = bare_port(&harness, Desc::new(InetProto::Tcp));
        assert_eq!(
            reactor.register(testing::PORT.0, &port),
            Err(PortError::SystemLimit)
        );
        assert!(reactor.port_keys().is_empty());
        let (_, owner, _) = harness.host.trap.dir.reserve_pid_on(0);
        assert_eq!(
            harness
                .host
                .open(InetProto::Tcp, 0, owner, true, PortConfig::default()),
            Err(PortError::SystemLimit)
        );
        assert_eq!(harness.host.table.live_port_count(), 0);
    }

    #[test]
    fn a_port_is_complete_before_it_is_published_and_undone_when_it_cannot_be() {
        let harness = Harness::new();
        let host = &harness.host;
        let (ours, peer) = stream_pair();
        // No such process to link to.
        let opened = host.open_with(
            InetProto::Tcp,
            0,
            CALLER,
            true,
            PortConfig::default(),
            |desc| {
                assert!(host.table.port_info(RawWord(desc.port_key)).is_none());
                desc.install_socket(ours);
                desc.state = STATE_CONNECTED;
                desc.sock_select(SEL_READ, true);
            },
        );
        assert_eq!(opened, Err(PortError::NoProc));
        assert_eq!(host.table.live_port_count(), 0);
        assert!(host.reactor.port_keys().is_empty());
        // The reactor may have seen the port, but holds nothing of it.
        wait_until("the socket to close", || {
            rustix::io::read(&peer, &mut [0u8; 1]) == Ok(0)
        });

        let (mut desc, peer) = connected();
        desc.opts.active = opts::ActiveMode::True;
        desc.sock_select(SEL_READ, true);
        rustix::io::write(&peer, b"early").expect("peer writes");
        let readable = fired(&desc);
        let port = bare_port(&harness, desc);
        port.published.store(false, Ordering::SeqCst);
        let mut interest = Vec::new();
        assert_eq!(port.fill_interest(0, &mut interest), (None, false));
        assert!(interest.is_empty());
        assert!(!port.on_event(&[readable], Instant::now()));
        assert_eq!(port.lock().stats.recv_cnt, 0);
    }

    #[test]
    fn stopping_the_host_closes_its_ports_and_lets_it_go() {
        let harness = Harness::new();
        let (_, selecting) = open_tcp(&harness);
        let (closing, flushing) = open_tcp(&harness);
        open_tcp(&harness);
        let (donor, _peer) = stream_pair();
        for port in [&selecting, &flushing] {
            let reply = InetDriver(Arc::clone(port)).control(
                CONTROL_MAGIC + req::FDOPEN,
                &fdopen_local_stream(donor.as_raw_fd()),
            );
            assert_eq!(reply, Ok(ok(&[])));
        }
        selecting.lock().sock_select(SEL_READ, true);
        // A close waiting behind output the peer does not read.
        flushing.with(CALLER, |desc, cx| {
            desc.tcp_command(cx, &testing::command(&vec![0; 4 << 20]));
        });
        let host = &harness.host;
        let normal = host.atoms.normal;
        host.table
            .close_port(closing, normal, host.trap.as_ref())
            .expect("close");
        assert!(host.table.port_info(closing).is_some(), "flushing");

        host.stop();
        assert_eq!(host.table.live_port_count(), 0);
        assert!(host.table.port_info(closing).is_none());
        assert!(host.reactor.port_keys().is_empty());
        host.stop();
        drop((selecting, flushing));
        let host = Arc::downgrade(&harness.host);
        drop(harness);
        assert!(host.upgrade().is_none(), "a port still holds the host");
    }

    /// A port with queued output and its write select on a donor.
    fn queued_port(harness: &Harness) -> (RawWord, Arc<InetPort>, OwnedFd, OwnedFd) {
        let (donor, peer) = stream_pair();
        let mut desc = Desc::new(InetProto::Tcp);
        let request = fdopen_local_stream(donor.as_raw_fd());
        assert_eq!(
            desc.inet_ctl(&mut harness.ctx(), req::FDOPEN, &request),
            Ok(ok(&[]))
        );
        desc.output.push_back(b"queued".to_vec());
        desc.output_len = 6;
        desc.sock_select(SEL_WRITE, true);
        let (port, inet_port, _, _) = held_port(harness, InetProto::Tcp, desc);
        (port, inet_port, donor, peer)
    }

    fn close(harness: &Harness, port: RawWord) {
        let host = &harness.host;
        host.table
            .close_port(port, host.atoms.normal, host.trap.as_ref())
            .expect("close");
    }

    /// [`queued_port`], closing.
    fn closing_port(harness: &Harness) -> (RawWord, Arc<InetPort>, OwnedFd, OwnedFd) {
        let queued = queued_port(harness);
        close(harness, queued.0);
        let info = harness.host.table.port_info(queued.0);
        assert!(info.is_some(), "flushing its close");
        queued
    }

    #[test]
    fn a_closing_port_reads_nothing_and_ends_when_its_donor_is_gone() {
        let harness = Harness::new();
        let (port, inet_port, _donor, peer) = closing_port(&harness);
        let invalid = {
            let mut desc = inet_port.lock();
            desc.opts.active = opts::ActiveMode::True;
            desc.sock_select(SEL_READ, true);
            rustix::io::write(&peer, b"late").expect("peer writes");
            let mut interest = Vec::new();
            desc.fill_interest(0, &mut interest);
            assert!(interest.iter().all(|w| w.watches.read.is_none()));
            let mut readable = fired(&desc);
            readable.watches.write = None;
            desc.on_event(&mut harness.ctx(), &[readable], Instant::now());
            assert_eq!(desc.stats.recv_cnt, 0);
            Fired {
                nval: true,
                ..fired(&desc)
            }
        };
        inet_port.on_event(&[invalid], Instant::now());
        assert!(harness.host.table.port_info(port).is_none());
    }

    /// A command runs while the port table holds the port, so a close it
    /// completes waits for the reactor.
    #[test]
    fn a_close_completed_by_a_held_command_is_finished_by_the_reactor() {
        let harness = Harness::new();
        let (port, inet_port, _donor, peer) = closing_port(&harness);
        rustix::io::write(&peer, b"late").expect("peer writes");
        let readable = {
            let mut desc = inet_port.lock();
            desc.opts.active = opts::ActiveMode::True;
            desc.sock_select(SEL_READ, true);
            let mut readable = fired(&desc);
            readable.watches.write = None;
            readable
        };
        let held = Held {
            tracers: &[],
            host: harness.host.trap.as_ref(),
        };
        inet_port.with_held(CALLER, held, |desc, _| desc.clear_output());
        assert!(harness.host.table.port_info(port).is_some());
        assert!(inet_port.lock().has_deferred());
        // What the reactor sampled before the command is read no more: neither
        // by the pass that ends the port nor by one after it.
        for _ in 0..2 {
            inet_port.on_event(&[readable], Instant::now());
            assert!(harness.host.table.port_info(port).is_none());
            assert_eq!(inet_port.lock().stats.recv_cnt, 0);
            assert!(!inet_port.lock().has_deferred());
        }
    }

    #[test]
    fn accepted_ports_open_in_order_and_report_a_full_port_table() {
        let harness = Harness::new();
        let dir = testing::LocalDir::new("accept-order");
        let path = dir.path("l");
        let listener = testing::bound_local(SocketType::STREAM, &path);
        rustix::io::ioctl_fionbio(&listener, true).expect("nonblock");
        rustix::net::listen(&listener, 8).expect("listen");
        let mut desc = Desc::new(InetProto::Tcp);
        desc.install_socket(listener);
        desc.family = Some(Family::Local);
        desc.state = STATE_LISTENING;
        let (_, inet_port, owner, slot) = held_port(&harness, InetProto::Tcp, desc);
        // Leave room for two more ports.
        for _ in 0..13 {
            open_tcp(&harness);
        }
        let driver = InetDriver(Arc::clone(&inet_port));
        let accept =
            || driver.control_from(owner, CONTROL_MAGIC + req::ACCEPT, &INFINITY.to_be_bytes());
        let connect = || {
            let client = std::os::unix::net::UnixStream::connect(
                std::str::from_utf8(&path).expect("a UTF-8 path"),
            );
            client.expect("connect")
        };
        for id in [0, 1, 2] {
            assert_eq!(accept(), Ok(ok(&[0, id])));
        }
        let _clients = [connect(), connect(), connect()];
        let readable = fired(&inet_port.lock());
        inet_port.on_event(&[readable], Instant::now());
        let messages: Vec<String> = signals_of(&harness, &slot)
            .into_iter()
            .filter(|s| s.starts_with("{inet_async"))
            .collect();
        assert_eq!(messages.len(), 3, "got {messages:?}");
        assert!(messages[0].contains(",0,{ok,"), "got {messages:?}");
        assert!(messages[1].contains(",1,{ok,"), "got {messages:?}");
        assert!(
            messages[2].ends_with(",2,{error,system_limit}}"),
            "got {messages:?}"
        );

        // An accept that finds a connection waiting fails in its own reply.
        let _client = connect();
        assert_eq!(accept(), Ok(error("system_limit")));
        assert_eq!(signals_of(&harness, &slot), Vec::<String>::new());
        assert_eq!(inet_port.lock().state, STATE_LISTENING);
        harness.host.stop();
    }

    #[test]
    fn one_event_accepts_a_bounded_number_of_connections() {
        let harness = Harness::new();
        let dir = testing::LocalDir::new("accept-batch");
        let path = dir.path("l");
        let listener = testing::bound_local(SocketType::STREAM, &path);
        rustix::io::ioctl_fionbio(&listener, true).expect("nonblock");
        rustix::net::listen(&listener, 32).expect("listen");
        let mut desc = Desc::new(InetProto::Tcp);
        desc.install_socket(listener);
        desc.family = Some(Family::Local);
        desc.state = STATE_LISTENING;
        let (_, inet_port, owner, slot) = held_port(&harness, InetProto::Tcp, desc);
        let driver = InetDriver(Arc::clone(&inet_port));
        for _ in 0..20 {
            let reply =
                driver.control_from(owner, CONTROL_MAGIC + req::ACCEPT, &INFINITY.to_be_bytes());
            assert_eq!(reply.map(|r| r[0]), Ok(REP_OK));
        }
        let path = std::str::from_utf8(&path).expect("a UTF-8 path");
        let _clients: Vec<_> = (0..20)
            .map(|_| std::os::unix::net::UnixStream::connect(path).expect("connect"))
            .collect();
        for expected in [16, 4] {
            let readable = fired(&inet_port.lock());
            inet_port.on_event(&[readable], Instant::now());
            let messages = signals_of(&harness, &slot);
            let answers = messages.iter().filter(|m| m.starts_with("{inet_async"));
            assert_eq!(answers.count(), expected, "got {messages:?}");
        }
        assert_eq!(inet_port.lock().state, STATE_LISTENING);
        harness.host.stop();
    }

    const NIF_SOCKET: dreamvm_core_heap::cold_resources::ColdHandleId =
        dreamvm_core_heap::cold_resources::ColdHandleId {
            kind: dreamvm_core_heap::cold_resources::ColdKind::Resource,
            slot_idx: 1,
            generation: 1,
        };

    #[test]
    fn a_close_ends_when_another_selector_has_its_write_watch() {
        let take_over = |inet_port: &InetPort| {
            let desc = inet_port.lock();
            let key = fired(&desc).key;
            desc.custody.lock().claim_nif(NIF_SOCKET, key);
        };
        // Before the close: there is nothing to wait for.
        let harness = Harness::new();
        let (port, inet_port, _donor, _peer) = queued_port(&harness);
        take_over(&inet_port);
        close(&harness, port);
        assert!(harness.host.table.port_info(port).is_none());

        // During it: the reactor's next pass ends the port.
        let (port, inet_port, _donor, _peer) = closing_port(&harness);
        assert!(!inet_port.lock().fill_interest(0, &mut Vec::new()).1);
        take_over(&inet_port);
        assert!(inet_port.lock().fill_interest(0, &mut Vec::new()).1);
        inet_port.on_event(&[], Instant::now());
        assert!(harness.host.table.port_info(port).is_none());
    }

    /// A readable active port whose queue the close does not wait for reads
    /// nothing once the table has retired it.
    #[test]
    fn readiness_sampled_before_a_close_without_a_flush_reads_nothing() {
        #[derive(Clone, Copy, Debug)]
        enum Case {
            NothingQueued,
            WriteWatchTaken,
            LingerZero,
            Killed,
        }
        for case in [
            Case::NothingQueued,
            Case::WriteWatchTaken,
            Case::LingerZero,
            Case::Killed,
        ] {
            let harness = Harness::new();
            let (port, inet_port, _donor, peer) = queued_port(&harness);
            let sampled = {
                let mut desc = inet_port.lock();
                desc.state = STATE_CONNECTED;
                desc.opts.active = opts::ActiveMode::True;
                desc.sock_select(SEL_READ, true);
                let sampled = fired(&desc);
                match case {
                    Case::NothingQueued => desc.clear_output(),
                    Case::WriteWatchTaken => {
                        let watches =
                            desc.custody
                                .lock()
                                .claim_classic(sampled.key, 99, 1, false, true);
                        assert!(watches.write.is_some());
                        // The port still has the read side.
                        assert!(desc.live_watches(&sampled).read.is_some());
                    }
                    Case::LingerZero => desc.opts.linger_zero = true,
                    Case::Killed => {}
                }
                sampled
            };
            rustix::io::write(&peer, b"late").expect("peer writes");
            let driver = InetDriver(Arc::clone(&inet_port));
            if matches!(case, Case::Killed) {
                // The table drops the port it retired, then closes its driver.
                let (host, event) = (&harness.host, Arc::clone(&inet_port));
                let mut ran = false;
                host.table
                    .exit_port_after(
                        port,
                        &DetachedTerm::immediate(RawWord::atom(host.atoms.normal)),
                        false,
                        host.trap.as_ref(),
                        |_| {
                            event.on_event(&[sampled], Instant::now());
                            ran = true;
                        },
                    )
                    .expect("exit");
                assert!(ran);
            } else {
                assert!(!driver.flush(), "{case:?}");
                assert_eq!(inet_port.lock().closing, Closing::Ending);
                inet_port.on_event(&[sampled], Instant::now());
            }
            let desc = inet_port.lock();
            assert_eq!(desc.stats.recv_cnt, 0, "{case:?}");
            let nothing = rustix::io::read(&peer, &mut [0u8; 8]);
            assert_eq!(nothing, Err(rustix::io::Errno::AGAIN), "{case:?}");
        }
    }

    /// Selecting a descriptor a `socket` had wakes that reactor, but only once
    /// the port's lock is released, and a command's once the port table's is.
    #[test]
    fn a_takeovers_wake_waits_for_the_ports_lock() {
        let harness = Harness::new();
        let (desc, _peer) = connected();
        let nif = Arc::new(ReactorWaker::default());
        let (tx, rx) = std::sync::mpsc::channel();
        nif.start(|rx_fd| {
            tx.send(rx_fd).expect("send");
            Ok(())
        })
        .expect("start");
        let woken_fd = rx.recv().expect("the channel");
        let woken = || {
            let mut byte = [0u8; 1];
            let woken = rustix::io::read(&woken_fd, &mut byte) == Ok(1);
            nif.drain(&woken_fd);
            woken
        };
        desc.custody.lock().set_nif_waker(&nif);
        let key = desc.event_fd.as_ref().expect("an event fd").handle.key();
        let (_, inet_port, _, _) = held_port(&harness, InetProto::Tcp, desc);
        let take_over = |desc: &mut Desc| {
            desc.custody.lock().claim_nif(NIF_SOCKET, key);
            desc.sock_select(SEL_READ, true);
            assert!(!desc.wakes.is_empty());
            assert!(!woken(), "woken under the port's lock");
        };
        inet_port.with(RawWord::NIL, |desc, _| take_over(desc));
        assert!(woken());

        let trap = harness.host.trap.as_ref();
        let command = || {
            let held = Held {
                tracers: &[],
                host: trap,
            };
            inet_port.with_held(CALLER, held, |desc, _| take_over(desc));
        };
        harness.host.around_command(|| {
            command();
            assert!(!woken(), "woken under the port table's lock");
        });
        assert!(woken());
        command();
        assert!(woken());
    }

    #[test]
    fn a_late_fdopen_leaves_the_descriptors_new_socket_to_its_selector() {
        for selected in [true, false] {
            let harness = Harness::new();
            let custody = Arc::new(FdCustodyTable::new());
            let (donor, _old_peer) = stream_pair();
            let (new, _new_peer) = stream_pair();
            let new_identity = fd_inode_identity(new.as_raw_fd()).expect("fstat");
            let raw = donor.as_raw_fd();
            let request = fdopen_local_stream(raw);

            // Once the late port holds a duplicate of the old socket, the
            // number comes to name the new one, and another port opens that.
            let (tx, rx) = std::sync::mpsc::channel();
            let (table, again) = (Arc::clone(&custody), request.clone());
            *custody.after_donor_dup.lock().expect("hook") = Some(Box::new(move || {
                let mut number = donor;
                rustix::io::dup2(&new, &mut number).expect("dup2");
                let mut other = Desc::for_port(InetProto::Tcp, table, 2);
                if selected {
                    let harness = Harness::new();
                    let reply = other.inet_ctl(&mut harness.ctx(), req::FDOPEN, &again);
                    assert_eq!(reply, Ok(ok(&[])));
                    other.sock_select(SEL_READ, true);
                }
                tx.send((number, other)).expect("send");
            }));
            let mut late = Desc::for_port(InetProto::Tcp, Arc::clone(&custody), 1);
            let reply = late.inet_ctl(&mut harness.ctx(), req::FDOPEN, &request);
            assert_eq!(reply, Ok(ok(&[])));
            let (_number, other) = rx.recv().expect("the race ran");

            // The late port opened what the number names now.
            let socket = late.socket.as_ref().expect("a socket");
            assert_eq!(
                fd_inode_identity(socket.as_raw_fd()).ok(),
                Some(new_identity)
            );
            let key = late.event_fd.as_ref().expect("an event fd").handle.key();
            assert!(custody.lock().is_current(key));
            if selected {
                let sample = fired(&other);
                assert_eq!(sample.key, key);
                assert_eq!(
                    custody.lock().owned_classic(key, sample.watches),
                    sample.watches
                );
            }
        }
    }

    /// Runs `f` on a thread of its own with network access denied, and returns
    /// what the audits said. `audit` runs in each of them.
    fn audited(audit: impl Fn() + Send + Sync + 'static, f: impl FnOnce()) -> Vec<String> {
        let log = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&log);
        let registry = Arc::new(crate::net::CoreSocketRegistry::new());
        registry.set_net_policy(crate::net::CoreNetPolicy::DenyAll {
            audit: Some(Arc::new(move |op: &str, _: &str| {
                audit();
                seen.lock().expect("log").push(op.to_owned());
            })),
        });
        crate::net::with_core_socket_registry(registry, f);
        std::mem::take(&mut *log.lock().expect("log"))
    }

    #[test]
    fn a_policy_audit_may_call_the_port_it_is_about() {
        let harness = Harness::new();
        let mut desc = Desc::new(InetProto::Udp);
        assert_eq!(desc.open(&mut harness.ctx(), &[1, 2, 2]), ok(&[]));
        let (port, inet_port, owner, slot) = held_port(&harness, InetProto::Udp, desc);
        let host = Arc::clone(&harness.host);
        let stat = move || {
            let trap = host.trap.as_ref();
            let cmd = CONTROL_MAGIC + req::GETSTAT;
            let reply = host.table.port_control(port, owner, cmd, &[1], trap);
            assert_eq!(reply.map(|r| r[0]), Ok(REP_OK));
        };
        let host = &harness.host;
        let trap = host.trap.as_ref();
        let ops = audited(stat, || {
            let bind = [1, 0, 0, 127, 0, 0, 1];
            let cmd = CONTROL_MAGIC + req::BIND;
            let reply = host.table.port_control(port, owner, cmd, &bind, trap);
            assert_eq!(reply, Ok(error("eacces")));

            // The port table holds the port while it runs a command.
            let mut send = testing::command(&[]);
            send.extend_from_slice(&[1, 0, 9, 127, 0, 0, 1]);
            send.extend_from_slice(&[0, 0, 0, 0, b'x']);
            let sent = host.around_command(|| {
                host.table
                    .port_command(port, owner, Some(&send), 0, 0, trap)
            });
            assert!(sent.is_ok());

            // Without the scope the audit waits for the reactor.
            let sent = host
                .table
                .port_command(port, owner, Some(&send), 0, 0, trap);
            assert!(sent.is_ok());
            assert!(inet_port.lock().has_deferred());
            assert!(inet_port.on_event(&[], Instant::now()));
            assert!(!inet_port.lock().has_deferred());
        });
        assert_eq!(ops, ["bind", "sendto", "sendto"]);
        let replies = signals_of(&harness, &slot);
        assert!(
            replies.iter().any(|m| m.contains("{error,eacces}")),
            "got {replies:?}"
        );
        assert!(COMMAND.take().is_none());
    }

    #[test]
    fn the_code_server_source_may_call_the_port_it_is_asked_for() {
        type Reenter = Box<dyn Fn() + Send + Sync>;
        let reenter: Arc<std::sync::OnceLock<Reenter>> = Arc::default();
        let calls = Arc::new(std::sync::atomic::AtomicU64::new(0));
        let (hook, count) = (Arc::clone(&reenter), Arc::clone(&calls));
        let harness = Harness::with_code(move || {
            // The port asks again when it is called from here.
            thread_local!(static INSIDE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) });
            if let Some(reenter) = hook.get()
                && !INSIDE.replace(true)
            {
                reenter();
                count.fetch_add(1, Ordering::SeqCst);
                INSIDE.set(false);
            }
        });
        let (mut desc, _peer) = connected();
        desc.ignored = true;
        let (port, _, owner, slot) = held_port(&harness, InetProto::Tcp, desc);
        let host = Arc::clone(&harness.host);
        let stat = move || {
            let trap = host.trap.as_ref();
            let cmd = CONTROL_MAGIC + req::GETSTAT;
            let reply = host.table.port_control(port, owner, cmd, &[1], trap);
            assert_eq!(reply.map(|r| r[0]), Ok(REP_OK));
        };
        assert!(reenter.set(Box::new(stat)).is_ok());
        let host = &harness.host;
        let sent = host.around_command(|| {
            let send = testing::command(b"x");
            let trap = host.trap.as_ref();
            host.table
                .port_command(port, owner, Some(&send), 0, 0, trap)
        });
        assert!(sent.is_ok());
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert_eq!(signals_of(&harness, &slot).len(), 1);

        // A command run without the scope does not ask it.
        let send = testing::command(b"x");
        let trap = host.trap.as_ref();
        let sent = host
            .table
            .port_command(port, owner, Some(&send), 0, 0, trap);
        assert!(sent.is_ok());
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert_eq!(signals_of(&harness, &slot).len(), 1);
    }

    #[test]
    fn a_sendfile_source_outlives_the_descriptor_lock() {
        let harness = Harness::new();
        let bytes: Arc<[u8]> = Arc::from(&b"file"[..]);
        let source = |bytes: &Arc<[u8]>| {
            Some(Some(dreamvm_resources::SendfileSource::ImmutableBytes(
                Arc::clone(bytes),
            )))
        };
        let id = dreamvm_resources::encode_immutable_sendfile_handle(NIF_SOCKET);
        let request = [&id[..], &0u64.to_be_bytes(), &4u64.to_be_bytes()].concat();
        let mut cx = harness.ctx();
        let (mut desc, _peer) = connected();
        desc.ignored = true;
        let mut first = source(&bytes);
        let reply = desc.tcp_ctl(&mut cx, req::TCP_SENDFILE, &request, &mut first);
        assert_eq!(reply, Ok(ok(&[])));
        assert!(first.is_none() && desc.sendfile.is_some());
        // One that is refused stays with the caller.
        let mut second = source(&bytes);
        let reply = desc.tcp_ctl(&mut cx, req::TCP_SENDFILE, &request, &mut second);
        assert_eq!(reply, Ok(error("einval")));
        assert!(second.is_some());
        drop(second);

        desc.stop(&mut cx);
        assert!(desc.sendfile.is_none() && cx.released.is_some());
        assert_eq!(Arc::strong_count(&bytes), 2);
        drop(cx);
        assert_eq!(Arc::strong_count(&bytes), 1);
    }

    /// A connected port in passive mode, polled by the host's reactor.
    #[cfg(target_os = "linux")]
    fn polled_port(
        harness: &Harness,
    ) -> (
        InetDriver,
        RawWord,
        Arc<dreamvm_core_actor::PidSlot>,
        [OwnedFd; 2],
    ) {
        let (donor, peer) = stream_pair();
        let (_, owner, slot_idx) = harness.host.trap.dir.reserve_pid_on(0);
        let port = harness
            .host
            .open(InetProto::Tcp, 0, owner, true, PortConfig::default())
            .expect("open port");
        let driver = InetDriver(harness.host.reactor.port(port.0).expect("registered"));
        let request = fdopen_local_stream(donor.as_raw_fd());
        let reply = driver.control_from(owner, CONTROL_MAGIC + req::FDOPEN, &request);
        assert_eq!(reply, Ok(ok(&[])));
        driver.0.lock().opts.active = opts::ActiveMode::Passive;
        let slot = harness.host.trap.dir.shards[0]
            .slot_arc(slot_idx)
            .expect("owner slot");
        signals_of(harness, &slot);
        (driver, owner, slot, [donor, peer])
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn failing_waits_expire_deadlines_and_then_fail_what_waits() {
        for (timeout, reason) in [(20, "timeout"), (INFINITY, "einval")] {
            let harness = Harness::new();
            let (driver, owner, slot, [_donor, peer]) = polled_port(&harness);
            let waits = &harness.host.reactor.faults.waits;
            waits.store(u32::MAX, Ordering::SeqCst);
            let recv = |timeout: u32| {
                let request = [timeout.to_be_bytes(), [0; 4]].concat();
                let reply = driver.control_from(owner, CONTROL_MAGIC + req::TCP_RECV, &request);
                assert_eq!(reply.map(|r| r[0]), Ok(REP_OK));
            };
            let answer = || {
                let messages = std::cell::RefCell::new(Vec::new());
                wait_until("an answer", || {
                    messages.borrow_mut().extend(signals_of(&harness, &slot));
                    !messages.borrow().is_empty()
                });
                messages.into_inner().concat()
            };
            recv(timeout);
            let failed = answer();
            assert!(
                failed.ends_with(&format!("{{error,{reason}}}}}")),
                "got {failed}"
            );

            // The connection outlives the failure. The last failed wait is
            // dealt with once another has succeeded.
            waits.store(0, Ordering::SeqCst);
            let wakeups = || harness.host.reactor.poll_wakeups.load(Ordering::SeqCst);
            let before = wakeups();
            wait_until("a wait to succeed", || {
                harness.host.reactor.wake();
                wakeups() > before
            });
            recv(INFINITY);
            rustix::io::write(&peer, b"x").expect("write");
            let received = answer();
            assert!(received.ends_with("{ok,[120]}}"), "got {received}");
            harness.host.stop();
        }
    }

    #[test]
    fn an_open_fails_cleanly_when_the_reactor_thread_cannot_start() {
        let harness = Harness::new();
        let host = &harness.host;
        let (_, owner, _) = host.trap.dir.reserve_pid_on(0);
        let open = || host.open(InetProto::Tcp, 0, owner, true, PortConfig::default());
        host.reactor.faults.spawn.store(true, Ordering::SeqCst);
        assert_eq!(open(), Err(PortError::SystemLimit));
        assert_eq!(host.table.live_port_count(), 0);
        assert!(host.reactor.port_keys().is_empty());
        assert!(open().is_ok());
        host.stop();
    }

    /// A VM that can park callers, with a `netns` path that is a FIFO: a dirty
    /// worker opening it waits until [`Self::release`].
    #[cfg(target_os = "linux")]
    struct Netns {
        harness: Harness,
        _realtime: dreamvm_nif::typed_bif::DirtyBifWakerGuard,
        /// The VM's dirty jobs that wait or run.
        jobs: Arc<AtomicUsize>,
        _dir: testing::LocalDir,
        fifo: Vec<u8>,
        caller: RawWord,
        slot: Arc<dreamvm_core_actor::PidSlot>,
    }

    #[cfg(target_os = "linux")]
    impl Netns {
        fn new() -> Self {
            let harness = Harness::new();
            let jobs = Arc::default();
            let realtime = dreamvm_nif::typed_bif::register_dirty_bif_waker(
                (harness.host.code)().resources.table_id(),
                Arc::new(AtomTable::with_bootstrap()),
                Arc::default(),
                Arc::new(|_| true),
                Arc::clone(&jobs),
            );
            let dir = testing::LocalDir::new("netns");
            let fifo = dir.path("ns");
            let (kind, mode) = (
                rustix::fs::FileType::Fifo,
                rustix::fs::Mode::from_raw_mode(0o600),
            );
            rustix::fs::mknodat(rustix::fs::CWD, fifo.as_slice(), kind, mode, 0).expect("mkfifo");
            let (_, caller, idx) = harness.host.trap.dir.reserve_pid_on(0);
            let slot = harness.host.trap.dir.shards[0].slot_arc(idx);
            Self {
                harness,
                _realtime: realtime,
                jobs,
                _dir: dir,
                fifo,
                caller,
                slot: slot.expect("caller slot"),
            }
        }

        /// An unopened TCP port with `netns` as its option.
        fn port(&self, netns: &[u8]) -> (RawWord, Arc<InetPort>) {
            let (port, inet) = open_tcp(&self.harness);
            inet.lock().opts.netns = Some(netns.to_vec());
            (port, inet)
        }

        fn start(&self, port: RawWord, cmd: u32, data: &[u8]) -> PortControlStart {
            let (table, trap) = (&self.harness.host.table, self.harness.host.trap.as_ref());
            table
                .port_control_start(port, self.caller, CONTROL_MAGIC + cmd, data, trap)
                .expect("an open port")
        }

        fn park(&self, port: RawWord, cmd: u32, data: &[u8]) -> u64 {
            match self.start(port, cmd, data) {
                PortControlStart::Parked(ticket) => {
                    assert!(!ticket.return_binary);
                    ticket.request_id
                }
                ready => panic!("did not park: {ready:?}"),
            }
        }

        /// The replies that reached the caller since the last call.
        fn replies(&self) -> Vec<(u64, Result<Vec<u8>, u32>)> {
            let mut drained = Vec::new_in(dreamvm_core_heap::origin_alloc::OriginAlloc::new());
            self.slot.drain_into(&mut drained);
            drained
                .into_iter()
                .filter_map(|sig| match sig {
                    SignalEnvelope::PortControlComplete { request_id, reply } => {
                        Some((request_id, reply.outcome))
                    }
                    _ => None,
                })
                .collect()
        }

        /// The next reply, from a worker.
        fn await_reply(&self) -> (u64, Result<Vec<u8>, u32>) {
            let deadline = Instant::now() + Duration::from_secs(20);
            loop {
                if let Some(reply) = self.replies().pop() {
                    return reply;
                }
                assert!(Instant::now() < deadline, "no reply from the worker");
                std::thread::sleep(Duration::from_millis(1));
            }
        }

        /// Keeps the FIFO from blocking a worker, for requests that are given
        /// up: their jobs may have started or not.
        #[must_use]
        fn unblock(&self) -> OwnedFd {
            let flags = rustix::fs::OFlags::RDWR;
            let mode = rustix::fs::Mode::empty();
            rustix::fs::open(self.fifo.as_slice(), flags, mode).expect("open the FIFO")
        }

        /// Lets a worker's `open(2)` return. `setns(2)` then refuses the FIFO.
        fn release(&self) {
            let flags = rustix::fs::OFlags::WRONLY;
            let mode = rustix::fs::Mode::empty();
            drop(rustix::fs::open(self.fifo.as_slice(), flags, mode).expect("open the FIFO"));
        }

        /// Occupies every worker, so that later jobs wait, until the caller
        /// passes the barrier.
        fn hold_workers(&self) -> Arc<std::sync::Barrier> {
            let workers = dreamvm_nif::typed_bif::DIRTY_IO_WORKERS;
            let gate = Arc::new(std::sync::Barrier::new(workers + 1));
            let key = (self.harness.host.code)().resources.table_id();
            for _ in 0..workers {
                let gate = Arc::clone(&gate);
                let hold = move || {
                    gate.wait();
                    gate.wait();
                };
                try_submit_dirty_io_host_job(key, &DirtyHostJob::default(), hold)
                    .expect("a free place in the queue");
            }
            gate.wait();
            gate
        }

        /// A job that had started would stay in `open(2)` of the FIFO.
        fn await_no_jobs(&self) {
            let deadline = Instant::now() + Duration::from_secs(20);
            while self.jobs.load(Ordering::Relaxed) > 0 {
                assert!(Instant::now() < deadline, "the cancelled job started");
                std::thread::sleep(Duration::from_millis(1));
            }
        }

        fn assert_idle(&self, inet: &InetPort) {
            assert!(inet.lock().pending_netns.is_empty());
            assert!(inet.lock().settled_netns.is_empty());
            assert!(self.harness.host.netns_waiters().is_empty());
        }
    }

    #[cfg(target_os = "linux")]
    const OPEN_TCP: &[u8] = &[1, 1, 0];

    #[cfg(target_os = "linux")]
    #[test]
    fn a_netns_open_runs_on_a_dirty_worker() {
        let vm = Netns::new();
        let (port, inet) = vm.port(&vm.fifo);
        let id = vm.park(port, req::OPEN, OPEN_TCP);
        // The port answers others meanwhile, and the wait is not a monitor.
        let second = vm.start(port, req::OPEN, OPEN_TCP);
        assert!(
            matches!(&second, PortControlStart::Ready { reply, .. } if *reply == error("ealready")),
            "got {second:?}"
        );
        let info = vm.harness.host.table.port_info(port).expect("open");
        assert_eq!(info.monitors, []);
        assert_eq!(vm.replies(), []);
        vm.release();
        assert_eq!(vm.await_reply(), (id, Ok(error("einval"))));
        vm.assert_idle(&inet);
        vm.harness.host.stop();
        assert_eq!(vm.replies(), []);
    }

    /// `setns(2)` needs `CAP_SYS_ADMIN` even for the namespace the thread is
    /// in, so without it both ways to open fail alike.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_netns_open_answers_as_the_inline_one_does() {
        let vm = Netns::new();
        let own = b"/proc/self/ns/net";
        let (_, inline) = vm.port(own);
        let expected = InetDriver(Arc::clone(&inline)).control(CONTROL_MAGIC + req::OPEN, OPEN_TCP);
        let (port, inet) = vm.port(own);
        let id = vm.park(port, req::OPEN, OPEN_TCP);
        assert_eq!(vm.await_reply(), (id, expected.clone()));
        assert_eq!(inet.lock().state, inline.lock().state);
        assert_eq!(inet.lock().socket.is_some(), expected == Ok(ok(&[])));
        vm.assert_idle(&inet);
        vm.harness.host.stop();
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn closing_a_port_fails_its_netns_request_at_once() {
        let vm = Netns::new();
        let (port, inet) = vm.port(&vm.fifo);
        let id = vm.park(port, req::OPEN, OPEN_TCP);
        close(&vm.harness, port);
        assert_eq!(vm.replies(), [(id, Err(ATOM_BADARG))]);
        vm.assert_idle(&inet);
        let _writer = vm.unblock();
        vm.harness.host.stop();
        assert_eq!(vm.replies(), []);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_flushing_close_fails_a_netns_request_at_once() {
        let vm = Netns::new();
        let (port, inet, _donor, _peer) = queued_port(&vm.harness);
        inet.lock().opts.netns = Some(vm.fifo.clone());
        let id = vm.park(port, req::GETIFADDRS, &[]);
        close(&vm.harness, port);
        assert_eq!(inet.lock().closing, Closing::Flushing);
        assert_eq!(vm.replies(), [(id, Err(ATOM_BADARG))]);
        vm.assert_idle(&inet);
        // A request that reaches the closing driver does not start.
        let late = InetDriver(Arc::clone(&inet)).control_or_defer(
            vm.caller,
            CONTROL_MAGIC + req::GETIFADDRS,
            &[],
            &[],
        );
        assert!(matches!(late, DriverControl::Ready(Err(ATOM_BADARG))));
        let _writer = vm.unblock();
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn fdopen_supersedes_a_netns_open() {
        let vm = Netns::new();
        let (port, inet) = vm.port(&vm.fifo);
        let id = vm.park(port, req::OPEN, OPEN_TCP);
        let donor = testing::socket(AddressFamily::INET, SocketType::STREAM).expect("donor");
        let mut request = vec![1, 1];
        request.extend_from_slice(&donor.as_raw_fd().to_be_bytes());
        request.extend_from_slice(&0u32.to_be_bytes());
        let fdopen = vm.start(port, req::FDOPEN, &request);
        assert!(
            matches!(&fdopen, PortControlStart::Ready { reply, .. } if *reply == ok(&[])),
            "got {fdopen:?}"
        );
        assert_eq!(vm.replies(), [(id, Ok(error("exbadseq")))]);
        vm.assert_idle(&inet);
        // What the worker still brings is dropped.
        let late = testing::socket(AddressFamily::INET, SocketType::STREAM).expect("late");
        inet.finish_netns(id, NetnsDone::Open(Ok(late)));
        assert_eq!(inet.lock().donor_fd, Some(donor.as_raw_fd()));
        assert_eq!(vm.replies(), []);
        let _writer = vm.unblock();
        vm.harness.host.stop();
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn an_exited_caller_cancels_only_its_own_netns_requests() {
        let vm = Netns::new();
        let (port, inet) = vm.port(&vm.fifo);
        let (_, other, _) = vm.harness.host.trap.dir.reserve_pid_on(0);
        let id = vm.park(port, req::OPEN, OPEN_TCP);
        vm.harness.host.on_process_exit(other);
        assert!(inet.lock().pending_netns.iter().any(|p| p.request_id == id));
        vm.harness.host.on_process_exit(vm.caller);
        vm.assert_idle(&inet);
        let _writer = vm.unblock();
        vm.harness.host.stop();
        assert_eq!(vm.replies(), []);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_cancelled_netns_request_never_starts() {
        type Cancel = fn(&Netns, RawWord);
        type Reply = Option<Result<Vec<u8>, u32>>;
        let cancels: [(Cancel, Reply); 3] = [
            (|vm, _| vm.harness.host.on_process_exit(vm.caller), None),
            (|vm, port| close(&vm.harness, port), Some(Err(ATOM_BADARG))),
            (
                |vm, port| drop(vm.start(port, req::CLOSE, &[])),
                Some(Ok(error("exbadseq"))),
            ),
        ];
        let workers = dreamvm_nif::typed_bif::DIRTY_IO_WORKERS;
        for (cancel, outcome) in cancels {
            let vm = Netns::new();
            let (port, inet) = vm.port(&vm.fifo);
            let gate = vm.hold_workers();
            let id = vm.park(port, req::OPEN, OPEN_TCP);
            assert_eq!(vm.jobs.load(Ordering::Relaxed), workers + 1);
            cancel(&vm, port);
            assert_eq!(vm.jobs.load(Ordering::Relaxed), workers);
            let expected: Vec<_> = outcome.map(|reply| (id, reply)).into_iter().collect();
            assert_eq!(vm.replies(), expected);
            vm.assert_idle(&inet);
            gate.wait();
            vm.await_no_jobs();
            assert_eq!(vm.replies(), []);
            vm.harness.host.stop();
        }
    }

    /// The job stays queued until the replies are out, where a worker finds it.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_retired_netns_request_never_starts_before_its_reply() {
        type Retire = fn(&Arc<InetPort>);
        let retires: [(Retire, Result<Vec<u8>, u32>); 4] = [
            (
                |inet| InetDriver(Arc::clone(inet)).retire(),
                Err(ATOM_BADARG),
            ),
            (
                |inet| assert!(!InetDriver(Arc::clone(inet)).flush()),
                Err(ATOM_BADARG),
            ),
            (
                |inet| inet.lock().supersede_netns_open(req::CLOSE),
                Ok(error("exbadseq")),
            ),
            // As for an exited caller, whose request goes without a reply.
            (
                |inet| {
                    let mut desc = inet.lock();
                    let request = desc.take_netns(0);
                    desc.settled_netns.push((request, Ok(ok(b"taken"))));
                },
                Ok(ok(b"taken")),
            ),
        ];
        for (retire, outcome) in retires {
            let vm = Netns::new();
            let (port, inet) = vm.port(&vm.fifo);
            let gate = vm.hold_workers();
            let id = vm.park(port, req::OPEN, OPEN_TCP);
            retire(&inet);
            assert_eq!(vm.replies(), []);
            gate.wait();
            vm.await_no_jobs();
            assert_eq!(vm.replies(), [(id, outcome)]);
            vm.assert_idle(&inet);
            vm.harness.host.stop();
            assert_eq!(vm.replies(), []);
        }
    }

    /// What a worker brings after the port started to close is dropped, also
    /// before the table gets to tell the callers.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_netns_worker_commits_nothing_to_a_closing_port() {
        let vm = Netns::new();
        let (port, inet, _donor, _peer) = queued_port(&vm.harness);
        inet.lock().opts.netns = Some(vm.fifo.clone());
        let id = vm.park(port, req::GETIFADDRS, &[]);
        assert!(InetDriver(Arc::clone(&inet)).flush());
        inet.finish_netns(id, NetnsDone::Ifaddrs(ok(b"late")));
        close(&vm.harness, port);
        assert_eq!(vm.replies(), [(id, Err(ATOM_BADARG))]);
        let _writer = vm.unblock();

        let vm = Netns::new();
        let (port, inet) = vm.port(&vm.fifo);
        let id = vm.park(port, req::OPEN, OPEN_TCP);
        assert!(!InetDriver(Arc::clone(&inet)).flush());
        let late = testing::socket(AddressFamily::INET, SocketType::STREAM).expect("late");
        inet.finish_netns(id, NetnsDone::Open(Ok(late)));
        assert!(inet.lock().socket.is_none());
        close(&vm.harness, port);
        assert_eq!(vm.replies(), [(id, Err(ATOM_BADARG))]);
        vm.assert_idle(&inet);
        let _writer = vm.unblock();
        vm.harness.host.stop();
        assert_eq!(vm.replies(), []);
    }

    #[cfg(target_os = "linux")]
    fn kill(harness: &Harness, port: RawWord) {
        let (table, trap) = (&harness.host.table, harness.host.trap.as_ref());
        let killed = DetachedTerm::immediate(RawWord::atom(harness.host.atom("killed")));
        let closed = table.close_port_now(port, &killed, trap);
        assert_eq!(closed, Ok(()));
    }

    /// `exit(Port, kill)` and a stopping VM do not flush. The table retires the
    /// driver before its slot, so nothing is committed in between.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_netns_request_commits_nothing_to_a_killed_port() {
        type Late = fn(&Arc<InetPort>, u64);
        let finished: Late = |inet, id| {
            let late = testing::socket(AddressFamily::INET, SocketType::STREAM).expect("late");
            inet.finish_netns(id, NetnsDone::Open(Ok(late)));
        };
        let refused: Late = |inet, request_id| {
            drop(NetnsCompletionGuard {
                port: Arc::downgrade(inet),
                request_id,
                started: false,
            });
        };
        for late in [finished, refused] {
            let vm = Netns::new();
            let (port, inet) = vm.port(&vm.fifo);
            let id = vm.park(port, req::OPEN, OPEN_TCP);
            InetDriver(Arc::clone(&inet)).retire();
            late(&inet, id);
            assert!(inet.lock().socket.is_none());
            kill(&vm.harness, port);
            assert_eq!(vm.replies(), [(id, Err(ATOM_BADARG))]);

            // The same after the table has closed the port.
            let (port, inet) = vm.port(&vm.fifo);
            let id = vm.park(port, req::OPEN, OPEN_TCP);
            kill(&vm.harness, port);
            late(&inet, id);
            assert!(inet.lock().socket.is_none());
            assert_eq!(vm.replies(), [(id, Err(ATOM_BADARG))]);
            vm.assert_idle(&inet);
            let _writer = vm.unblock();
            vm.harness.host.stop();
            assert_eq!(vm.replies(), []);
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_netns_reply_committed_before_the_close_arrives_once() {
        let vm = Netns::new();
        let (port, inet) = vm.port(&vm.fifo);
        let id = vm.park(port, req::OPEN, OPEN_TCP);
        let socket = testing::socket(AddressFamily::INET, SocketType::STREAM).expect("socket");
        inet.finish_netns(id, NetnsDone::Open(Ok(socket)));
        assert_eq!(vm.replies(), []);
        close(&vm.harness, port);
        assert_eq!(vm.replies(), [(id, Ok(ok(&[])))]);
        vm.assert_idle(&inet);
        let _writer = vm.unblock();
        vm.harness.host.stop();
        assert_eq!(vm.replies(), []);
    }

    /// The FIFO would block an `OPEN` that enters it on this thread.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_netns_set_during_an_open_never_blocks_the_caller() {
        let vm = Netns::new();
        for _ in 0..200 {
            let (port, inet) = open_tcp(&vm.harness);
            let start = std::sync::Barrier::new(2);
            let opened = std::thread::scope(|scope| {
                scope.spawn(|| {
                    start.wait();
                    inet.lock().opts.netns = Some(vm.fifo.clone());
                });
                start.wait();
                vm.start(port, req::OPEN, OPEN_TCP)
            });
            match opened {
                PortControlStart::Ready { reply, .. } => assert_eq!(reply, ok(&[])),
                PortControlStart::Parked(ticket) => {
                    vm.release();
                    let reply = (ticket.request_id, Ok(error("einval")));
                    assert_eq!(vm.await_reply(), reply);
                }
            }
            close(&vm.harness, port);
        }
        vm.harness.host.stop();
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_netns_job_that_never_ran_or_panicked_still_answers() {
        for (started, outcome) in [(false, Ok(error("system_limit"))), (true, Err(ATOM_BADARG))] {
            let vm = Netns::new();
            let (port, inet) = vm.port(&vm.fifo);
            let id = vm.park(port, req::OPEN, OPEN_TCP);
            drop(NetnsCompletionGuard {
                port: Arc::downgrade(&inet),
                request_id: id,
                started,
            });
            assert_eq!(vm.replies(), [(id, outcome)]);
            vm.assert_idle(&inet);
            let _writer = vm.unblock();
            vm.harness.host.stop();
        }
    }

    /// Without a waker for parked callers the request is answered in place.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_stepped_vm_answers_a_netns_open_in_place() {
        let harness = Harness::new();
        let (_, inet) = open_tcp(&harness);
        inet.lock().opts.netns = Some(b"/nonexistent/ns".to_vec());
        let control =
            InetDriver(inet).control_or_defer(CALLER, CONTROL_MAGIC + req::OPEN, OPEN_TCP, &[]);
        assert!(
            matches!(&control, DriverControl::Ready(Ok(reply)) if *reply == error("enoent")),
            "got {control:?}"
        );
        harness.host.stop();
    }

    #[test]
    fn port_info_lists_one_monitor_for_each_waiting_accept() {
        let harness = Harness::new();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("listen");
        let mut desc = Desc::new(InetProto::Tcp);
        desc.install_socket(listener.into());
        desc.family = Some(Family::Inet);
        desc.state = STATE_LISTENING;
        let (port, inet, owner, _slot) = held_port(&harness, InetProto::Tcp, desc);
        rustix::io::ioctl_fionbio(inet.lock().socket.as_ref().expect("socket"), true)
            .expect("nonblock");
        let monitors = || harness.host.table.port_info(port).map(|info| info.monitors);
        assert_eq!(monitors(), Some(vec![]));
        let driver = InetDriver(inet);
        for _ in 0..2 {
            let accept = CONTROL_MAGIC + req::ACCEPT;
            let reply = driver.control_from(owner, accept, &INFINITY.to_be_bytes());
            assert_eq!(reply.map(|r| r[0]), Ok(REP_OK));
        }
        assert_eq!(monitors(), Some(vec![owner, owner]));
        harness.host.on_process_exit(owner);
        assert_eq!(monitors(), Some(vec![]));
        harness.host.stop();
    }
}
