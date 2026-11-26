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
//! under that lock (messages, closing the port, clearing the busy state) is
//! collected in a [`Ctx`] and applied after it is released. One `poll(2)` thread
//! ([`reactor`]) reports readiness and timeouts to every port.
//!
//! `inet_drv.c` and `prim_inet.erl` of the pinned OTP are the authority for every
//! byte and message shape here.

mod addr;
mod opts;
mod reactor;
mod tcp;
mod term;
#[cfg(test)]
mod testing;
mod udp;

use std::collections::{HashMap, VecDeque};
use std::os::fd::{AsFd, OwnedFd};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use crate::net::{in_network_namespace, inet_drv_ctl, peer_name, socket_name};
use dreamvm_core_actor::io_port_driver::{
    DirectoryIoTrapHost, PortConfig, PortDriver, PortDriverKind, PortError, PortTable,
    SyncWriteOutcome,
};
use dreamvm_core_actor::kernel::{DetachedTerm, SignalEnvelope};
use dreamvm_core_actor::port_trace::PortTracer;
use dreamvm_core_code::CodeServer;
use dreamvm_core_word::{AtomTable, RawWord};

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
    reactor: Arc<Reactor>,
    /// `driver_monitor_process`: active accept caller/listener watches, retired
    /// on accept completion, timeout, caller exit, or listener retirement.
    monitors: Mutex<AcceptMonitors>,
    /// Lookup for immutable bundled `prim_file` handles passed to `TCP_REQ_SENDFILE`.
    sendfile_sources: std::sync::RwLock<Option<dreamvm_resources::SendfileSourceLookup>>,
    /// Optional host callback run once `InetDriver::close` finishes retiring a port.
    on_close: OnceLock<Box<dyn Fn(RawWord) + Send + Sync>>,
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
            reactor: Arc::new(Reactor::default()),
            monitors: Mutex::new(AcceptMonitors::default()),
            sendfile_sources: std::sync::RwLock::new(None),
            on_close: OnceLock::new(),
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

    /// A process exited: the ports it waited on drop its waits
    /// (`tcp_inet_process_exit`).
    pub fn on_process_exit(&self, pid: RawWord) {
        let ports = self
            .monitors
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove_pid(pid.0);
        for port in ports
            .into_iter()
            .flatten()
            .filter_map(|key| self.reactor.port(key))
        {
            port.with(RawWord::NIL, None, |desc, _| desc.process_exit(pid));
        }
        self.reactor.wake();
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
    /// Returns the [`PortTable`] error when no port slot is free.
    pub fn open(
        self: &Arc<Self>,
        proto: InetProto,
        sched_home: u16,
        owner: RawWord,
        binary_io: bool,
        config: PortConfig,
    ) -> Result<RawWord, PortError> {
        self.open_desc(Desc::new(proto), sched_home, owner, binary_io, config)
    }

    fn open_desc(
        self: &Arc<Self>,
        desc: Desc,
        sched_home: u16,
        owner: RawWord,
        binary_io: bool,
        config: PortConfig,
    ) -> Result<RawWord, PortError> {
        let inet = Arc::new(InetPort {
            proto: desc.proto,
            host: Arc::clone(self),
            port: OnceLock::new(),
            binary_io,
            desc: Mutex::new(desc),
        });
        let port = self.table.open_port(
            sched_home,
            owner,
            PortDriverKind::Custom(Box::new(InetDriver(Arc::clone(&inet)))),
            config,
            self.trap.as_ref(),
        )?;
        let _ = inet.port.set(port);
        self.reactor.register(port.0, &inet);
        Ok(port)
    }
}

/// One inet port: its descriptor and the context to deliver from it.
pub(crate) struct InetPort {
    proto: InetProto,
    host: Arc<InetHost>,
    port: OnceLock<RawWord>,
    binary_io: bool,
    desc: Mutex<Desc>,
}

/// The `PortDriver` the port table holds for an inet port.
struct InetDriver(Arc<InetPort>);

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

/// One descriptor the poller watches for the port, keyed by the descriptor
/// number the driver selects on (`desc->event`).
struct Selection {
    event: i32,
    fd: Arc<OwnedFd>,
    mode: u8,
    /// When a mode was last selected on. Of the ports selecting one descriptor
    /// number, only the latest is watched: `driver_select` steals it.
    stamp: u64,
}

/// Orders select-ons across every inet port.
static SELECT_STAMP: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn next_stamp() -> u64 {
    SELECT_STAMP.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

/// The driver descriptor (`inet_descriptor` + `tcp_descriptor` / `udp_descriptor`).
struct Desc {
    proto: InetProto,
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
    /// The descriptor number `FDOPEN` was given, which `GETFD` reports.
    donor_fd: Option<i32>,
    /// `IGNOREFD`: readiness is not watched and sends only queue.
    ignored: bool,
    /// The port exited and is writing out its queue before it closes.
    flushing: bool,
    /// TCP: the file being sent (`TCP_ADDF_SENDFILE`); ordinary sends only queue
    /// meanwhile. As in OTP, an abort leaves it in place until the port stops.
    sendfile: Option<tcp::Sendfile>,
    /// UDP: the connected peer.
    remote: Option<Addr>,
    /// UDP: the port timer a receive arms (`driver_set_timer`).
    timer: Option<Instant>,
    /// Work a port command could not do while the port table held the port:
    /// closing the port, or leaving the busy state.
    deferred_exit: Option<Exit>,
    deferred_unbusy: bool,
}

/// How the driver ends its port.
#[derive(Clone, Debug)]
struct Exit {
    reason: Term,
    /// `driver_exit` unlinks the connected process first; `driver_failure` does not.
    unlink_owner: bool,
}

impl Desc {
    fn new(proto: InetProto) -> Self {
        Self {
            proto,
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
            donor_fd: None,
            ignored: false,
            flushing: false,
            sendfile: None,
            remote: None,
            timer: None,
            deferred_exit: None,
            deferred_unbusy: false,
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
            self.socket = None;
            self.state = STATE_CLOSED;
        }
    }

    /// `desc->event`: the number the driver selects on, the donor's for `FDOPEN`.
    fn event(&self) -> Option<i32> {
        let fd = self.socket.as_ref()?;
        Some(
            self.donor_fd
                .unwrap_or_else(|| std::os::fd::AsRawFd::as_raw_fd(fd.as_ref())),
        )
    }

    /// `sock_select`: sets or clears `mode` in the event mask and in the current
    /// socket's registration. Without a socket only the mask changes.
    fn sock_select(&mut self, mode: u8, on: bool) {
        let apply = |m: u8| if on { m | mode } else { m & !mode };
        self.event_mask = apply(self.event_mask);
        let (Some(event), Some(fd)) = (self.event(), self.socket.as_ref()) else {
            return;
        };
        match self.selections.iter().position(|s| s.event == event) {
            Some(at) => {
                let mode = apply(self.selections[at].mode);
                if mode == 0 {
                    self.selections.swap_remove(at);
                    self.selections_rev = self.selections_rev.wrapping_add(1);
                } else {
                    if !Arc::ptr_eq(&self.selections[at].fd, fd) {
                        self.selections[at].fd = Arc::clone(fd);
                        self.selections_rev = self.selections_rev.wrapping_add(1);
                    }
                    if self.selections[at].mode != mode {
                        self.selections[at].mode = mode;
                        self.selections_rev = self.selections_rev.wrapping_add(1);
                    }
                    if on {
                        self.selections[at].stamp = next_stamp();
                        self.selections_rev = self.selections_rev.wrapping_add(1);
                    }
                }
            }
            None if on => {
                self.selections.push(Selection {
                    event,
                    fd: Arc::clone(fd),
                    mode,
                    stamp: next_stamp(),
                });
                self.selections_rev = self.selections_rev.wrapping_add(1);
            }
            None => {}
        }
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
                    let raw = self
                        .donor_fd
                        .unwrap_or_else(|| std::os::fd::AsRawFd::as_raw_fd(fd.as_ref()));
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
            req::BIND => self.bind(data),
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

    fn bind(&mut self, data: &[u8]) -> Vec<u8> {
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
        if !crate::net::check_current_net_bind(ip_sock) {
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

    /// Creates the socket for `OPEN`: `[Family, Type, Protocol]`.
    fn open(&mut self, data: &[u8]) -> Vec<u8> {
        let [af, kind, proto] = *data else {
            return error("einval");
        };
        let Some(family) = Family::from_code(af) else {
            return error("eafnosupport");
        };
        if !crate::net::check_current_net_open(
            matches!(family, Family::Inet | Family::Inet6),
            false,
        ) {
            return error("eacces");
        }
        let (want_kind, sock_type, protocols): (u8, _, &[u8]) = match self.proto {
            InetProto::Tcp => (1, rustix::net::SocketType::STREAM, &[0, 1, 4]),
            InetProto::Udp => (2, rustix::net::SocketType::DGRAM, &[0, 2]),
        };
        if kind != want_kind {
            return error("einval");
        }
        if !protocols.contains(&proto) {
            return error("eprotonosupport");
        }
        if self.state != STATE_CLOSED {
            return error("exbadseq");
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
        let flags = rustix::net::SocketFlags::NONBLOCK | rustix::net::SocketFlags::CLOEXEC;
        let created = self.in_netns(|| {
            Ok(rustix::net::socket_with(
                family.os(),
                sock_type,
                flags,
                protocol,
            )?)
        });
        match created {
            Ok(fd) => {
                self.socket = Some(Arc::new(fd));
                self.family = Some(family);
                self.state = STATE_OPEN;
                self.select_active_datagrams();
                ok(&[])
            }
            Err(e) => io_error_reply(&e),
        }
    }

    /// Runs `f` in the `netns` option's network namespace, if one is set.
    fn in_netns<T>(&self, f: impl FnOnce() -> std::io::Result<T>) -> std::io::Result<T> {
        match &self.opts.netns {
            Some(path) => {
                if !crate::net::is_current_net_unrestricted() {
                    return Err(std::io::Error::from_raw_os_error(libc::EACCES));
                }
                in_network_namespace(path, f)
            }
            None => f(),
        }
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
        if !crate::net::check_current_net_open(is_ip, true) {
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
        let fd = match cx.host.dup_own_fd(raw) {
            Ok(fd) => fd,
            Err(e) => return errno_reply(e),
        };
        if bound {
            match socket_name(&fd) {
                Ok(name) if addr::from_sockaddr(&name).map(|a| a.family()) == Some(family) => {}
                Ok(_) => return error("einval"),
                Err(e) => return io_error_reply(&e),
            }
        }
        if let Err(e) = rustix::io::ioctl_fionbio(&fd, true) {
            return errno_reply(e);
        }
        // Retire the superseded socket's pending operations, accept monitors,
        // timers, buffers, and watches before publishing the replacement.
        if self.is_open() {
            if self.proto == InetProto::Tcp {
                self.tcp_close_check(cx);
                if let Some(op) = self.op.take() {
                    cx.async_error(op, cx.atoms().closed);
                }
                if self.busy {
                    self.unbusy(cx);
                }
                if let Some(caller) = self.caller.take() {
                    cx.inet_reply_error(caller, cx.atoms().closed);
                }
                if self.sendfile.take().is_some() {
                    tcp::sendfile_aborted(cx, rustix::io::Errno::NOTCONN);
                }
            } else if let Some(op) = self.op.take() {
                cx.async_error(op, cx.atoms().closed);
            }
            self.timer = None;
            self.send_deadline = None;
            self.input.clear();
            self.sendfile = None;
            self.clear_output();
            self.subscribers.clear();
            self.close = CloseFlags::default();
            self.http_state = false;
            self.deselect();
        }
        self.ignored = false;
        self.state = STATE_OPEN;
        if self.proto == InetProto::Tcp && peer_name(&fd).is_ok_and(|peer| !peer.is_empty()) {
            self.state = STATE_CONNECTED;
        }
        // Drop any previous driver-owned duplicate once in-flight watches retire;
        // the caller's donor descriptor remains untouched.
        self.socket = Some(Arc::new(fd));
        self.family = Some(family);
        self.donor_fd = Some(raw);
        self.select_active_datagrams();
        if self.proto == InetProto::Tcp && self.state == STATE_CONNECTED && self.opts.is_active() {
            self.sock_select(SEL_READ, true);
        }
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

    fn has_deferred(&self) -> bool {
        self.deferred_exit.is_some() || self.deferred_unbusy
    }

    /// Appends what the reactor should wait for into `out` and returns
    /// `(earliest_deadline, has_deferred)`. A port writing out its queue before
    /// it closes takes no more input.
    fn fill_interest(&self, port_idx: usize, out: &mut Vec<WatchSlot>) -> (Option<Instant>, bool) {
        for s in &self.selections {
            out.push(WatchSlot {
                port_idx,
                event: s.event,
                stamp: s.stamp,
                fd: Arc::clone(&s.fd),
                read: s.mode & SEL_READ != 0 && !self.flushing,
                write: s.mode & SEL_WRITE != 0,
            });
        }
        (self.earliest_deadline(), self.has_deferred())
    }

    /// Readiness and timeouts from the reactor.
    fn on_event(&mut self, cx: &mut Ctx<'_>, fired: &[Fired], now: Instant) {
        // The reactor polled without the descriptor: a mode deselected since
        // then reports nothing, as `driver_select` drops its pending events.
        let selected = |event: i32, mode: u8| {
            self.selections
                .iter()
                .any(|s| s.event == event && s.mode & mode != 0)
        };
        let ready = Ready {
            readable: fired
                .iter()
                .any(|f| f.readable && selected(f.event, SEL_READ)),
            writable: fired
                .iter()
                .any(|f| f.writable && selected(f.event, SEL_WRITE)),
        };
        match self.proto {
            InetProto::Tcp => self.tcp_event(cx, ready, now),
            InetProto::Udp => self.udp_event(cx, ready, now),
        }
    }

    /// `{inet_async, S, Ref, {error, closed}}` to every queued operation (port stop).
    fn stop(&mut self, cx: &mut Ctx<'_>) {
        if self.proto == InetProto::Tcp {
            self.tcp_close_check(cx);
        } else if let Some(op) = self.op.take() {
            cx.async_error(op, cx.atoms().closed);
        }
        self.input.clear();
        // Closes the duplicated file of a transfer still under way.
        self.sendfile = None;
        self.clear_output();
        self.close_socket();
        if !self.selections.is_empty() {
            self.selections.clear();
            self.selections_rev = self.selections_rev.wrapping_add(1);
        }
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
    /// The port's trace sessions when the port table holds the port (a command
    /// runs under it), so sends trace from the snapshot instead of re-entering
    /// the held slot; `None` looks the sessions up through the table.
    tracers: Option<&'a [PortTracer]>,
    exit: Option<Exit>,
    unbusy: bool,
    /// The flushing port's queue is empty: end it.
    finish_close: bool,
}

impl<'a> Ctx<'a> {
    fn atoms(&self) -> &'a Atoms {
        &self.host.atoms
    }

    fn atom(&self, name: &str) -> u32 {
        self.host.atom(name)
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
        let code = (self.host.code)();
        let msg = term::detach_with_tag(&tag, &self.host.atom_table, &code, |tag| {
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

impl InetPort {
    fn port(&self) -> RawWord {
        self.port.get().copied().unwrap_or(RawWord::NIL)
    }

    fn lock(&self) -> MutexGuard<'_, Desc> {
        self.desc
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Runs `f` on the descriptor, then applies its deferred work. `in_table` is set
    /// while the port table holds this port's slot (`port_command`), where closing
    /// the port or leaving the busy state must wait for the reactor. `tracers` is
    /// the slot's session snapshot taken under that hold, so reply sends trace
    /// without re-entering the held port.
    fn with<R>(
        &self,
        caller: RawWord,
        tracers: Option<&[PortTracer]>,
        f: impl FnOnce(&mut Desc, &mut Ctx<'_>) -> R,
    ) -> R {
        // A command the port table runs under its hold carries the sessions;
        // everything else may re-enter the table to read them.
        let in_table = tracers.is_some();
        let mut cx = Ctx {
            host: &self.host,
            port: self.port(),
            binary_io: self.binary_io,
            caller,
            sends: Vec::new(),
            tracers,
            exit: None,
            unbusy: false,
            finish_close: false,
        };
        let (result, deferred) = {
            let mut desc = self.lock();
            let result = f(&mut desc, &mut cx);
            if desc.flushing && desc.output_len == 0 {
                desc.flushing = false;
                cx.finish_close = true;
            }
            if in_table {
                if let Some(exit) = cx.exit.take() {
                    desc.deferred_exit = Some(exit);
                }
                desc.deferred_unbusy |= core::mem::take(&mut cx.unbusy);
            } else {
                let deferred_exit = desc.deferred_exit.take();
                cx.exit = cx.exit.take().or(deferred_exit);
                cx.unbusy |= core::mem::take(&mut desc.deferred_unbusy);
            }
            (
                result,
                in_table && (desc.deferred_exit.is_some() || desc.deferred_unbusy),
            )
        };
        self.apply(cx);
        if deferred {
            self.host.reactor.wake();
        }
        result
    }

    fn apply(&self, cx: Ctx<'_>) {
        let host = &self.host;
        let port = cx.port;
        let owner = RawWord(host.table.lookup_probe(port).connected_owner);
        let trace_one = |to: RawWord, msg: &DetachedTerm| match cx.tracers {
            // The port table holds the port (a command ran under it): trace
            // from the snapshot instead of re-entering the held slot.
            Some(tracers) => {
                host.table
                    .trace_send_snapshot(port, to, tracers, host.trap.as_ref(), || msg.clone())
            }
            None => host
                .table
                .trace_send(port, to, || msg.clone(), host.trap.as_ref()),
        };
        for (to, msg) in cx.sends {
            let to = to.unwrap_or(owner);
            trace_one(to, &msg);
            let _ = host.trap.dir.send_signal(
                to,
                SignalEnvelope::Message {
                    from: port,
                    payload: msg,
                },
            );
        }
        if cx.unbusy && cx.exit.is_none() {
            host.table.set_port_busy(port, false, host.trap.as_ref());
        }
        if cx.finish_close {
            host.table.finish_close(port, host.trap.as_ref());
        }
        if let Some(exit) = cx.exit {
            if exit.unlink_owner && owner.as_pid().is_some() {
                let _ = host.table.unlink_port(port, owner, host.trap.as_ref());
            }
            let reason = term::detach(&exit.reason);
            let _ = host.table.close_port_now(port, &reason, host.trap.as_ref());
        }
    }

    pub(crate) fn fill_interest(
        &self,
        port_idx: usize,
        out: &mut Vec<WatchSlot>,
    ) -> (Option<Instant>, bool) {
        self.lock().fill_interest(port_idx, out)
    }

    /// Runs the port for the readiness in `fired`, or for its timers/deferred
    /// work when nothing fired. Returns `true` if the port's watch set,
    /// flushing state, or deadlines changed and the reactor should rebuild.
    pub(crate) fn on_event(&self, fired: &[Fired], now: Instant) -> bool {
        let scheduled = !fired.is_empty();
        let (table, trap, port) = (&self.host.table, self.host.trap.as_ref(), self.port());
        if scheduled {
            table.trace_scheduled(port, true, trap);
        }
        let changed = self.with(RawWord::NIL, None, |desc, cx| {
            let before = (
                desc.selections_rev,
                desc.flushing,
                desc.earliest_deadline(),
                desc.has_deferred(),
            );
            desc.on_event(cx, fired, now);
            let after = (
                desc.selections_rev,
                desc.flushing,
                desc.earliest_deadline(),
                desc.has_deferred(),
            );
            before != after || before.3 || cx.exit.is_some() || cx.finish_close
        });
        if scheduled {
            table.trace_scheduled(port, false, trap);
        }
        changed
    }
}

impl PortDriver for InetDriver {
    fn driver_name(&self) -> &'static str {
        self.0.proto.driver_name()
    }

    fn try_write_now(&self, data: &[u8]) -> SyncWriteOutcome {
        self.command_from(RawWord::NIL, data, &[])
    }

    fn command_from(
        &self,
        caller: RawWord,
        data: &[u8],
        tracers: &[PortTracer],
    ) -> SyncWriteOutcome {
        self.0
            .with(caller, Some(tracers), |desc, cx| match desc.proto {
                InetProto::Tcp => desc.tcp_command(cx, data),
                InetProto::Udp => desc.udp_command(cx, data),
            });
        // Queued output or a send timeout changes what the reactor waits for.
        self.0.host.reactor.wake();
        SyncWriteOutcome::Completed
    }

    fn output_busy(&self) -> bool {
        self.0.lock().busy
    }

    fn queue_size(&self) -> Option<usize> {
        Some(self.0.lock().output_len)
    }

    /// `tcp_inet_flush`: queued output is written out before the port closes,
    /// unless nothing selects for writing, `{linger, {true, 0}}` discards it, or
    /// a `sendfile` is under way.
    fn flush(&self) -> bool {
        let mut desc = self.0.lock();
        // Output nobody selects for would never drain (OTP-7615).
        desc.flushing = desc.proto == InetProto::Tcp
            && desc.output_len > 0
            && desc.event_mask & SEL_WRITE != 0
            && !desc.opts.linger_zero
            && desc.sendfile.is_none();
        let flushing = desc.flushing;
        drop(desc);
        if flushing {
            self.0.host.reactor.wake();
        }
        flushing
    }

    fn control(&self, command: u32, data: &[u8]) -> Result<Vec<u8>, u32> {
        self.control_from(RawWord::NIL, command, data)
    }

    fn control_from(&self, caller: RawWord, command: u32, data: &[u8]) -> Result<Vec<u8>, u32> {
        let cmd = command.wrapping_sub(CONTROL_MAGIC);
        // Resolve immutable sendfile handles before locking the per-port
        // descriptor mutex so a provider callback that re-enters this port
        // (for example via GETSTAT) cannot deadlock.
        let pre_resolved_sendfile = if self.0.proto == InetProto::Tcp && cmd == req::TCP_SENDFILE {
            data.len()
                .checked_sub(16)
                .and_then(|handle_len| {
                    dreamvm_resources::decode_immutable_sendfile_handle(&data[..handle_len])
                })
                .map(|id| self.0.host.dup_sendfile_handle(id))
        } else {
            None
        };
        let reply = self.0.with(caller, None, |desc, cx| match desc.proto {
            InetProto::Tcp => desc.tcp_ctl_with_sendfile(cx, cmd, data, pre_resolved_sendfile),
            InetProto::Udp => desc.udp_ctl(cx, cmd, data),
        });
        self.0.host.reactor.wake();
        reply
    }

    fn call(&self, _command: u32, _data: &[u8]) -> Result<Vec<u8>, u32> {
        Err(dreamvm_core_word::ATOM_BADARG)
    }

    fn close(&self) {
        let port = self.0.port();
        self.0.with(RawWord::NIL, None, |desc, cx| {
            desc.stop(cx);
            // The port is gone: retire any deferred effects so `with` does not
            // reload and apply them against the closed port.
            desc.deferred_exit = None;
            desc.deferred_unbusy = false;
            desc.flushing = false;
            cx.exit = None;
            cx.unbusy = false;
            cx.finish_close = false;
        });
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

    use super::testing::{CALLER, Harness, connected};
    use super::*;
    use rustix::net::{AddressFamily, SocketFlags, SocketType};

    #[test]
    fn fdopen_replacement_releases_previous_owned_duplicate_without_closing_donor() {
        let harness = Harness::new();
        let mut cx = harness.ctx();
        let mut desc = Desc::new(InetProto::Udp);
        desc.opts.active = opts::ActiveMode::True;

        let first = rustix::net::socket_with(
            AddressFamily::INET,
            SocketType::DGRAM,
            SocketFlags::CLOEXEC,
            None,
        )
        .expect("first socket");
        let second = rustix::net::socket_with(
            AddressFamily::INET,
            SocketType::DGRAM,
            SocketFlags::CLOEXEC,
            None,
        )
        .expect("second socket");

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
        assert_eq!(desc.selections[0].event, first.as_raw_fd());
        let first_dup_weak = Arc::downgrade(desc.socket.as_ref().expect("first socket installed"));
        assert!(first_dup_weak.upgrade().is_some());

        // Replacing an `{active, true}` selected socket with a distinct donor fd
        // must deselect the previous event and release its owned duplicate.
        assert_eq!(
            desc.inet_ctl(&mut cx, req::FDOPEN, &make_fdopen(second.as_raw_fd())),
            Ok(ok(&[]))
        );
        assert!(
            first_dup_weak.upgrade().is_none(),
            "superseded owned socket duplicate must be released on distinct-fd replacement"
        );
        assert_eq!(desc.selections.len(), 1);
        assert_eq!(desc.selections[0].event, second.as_raw_fd());
        assert!(Arc::ptr_eq(
            &desc.selections[0].fd,
            desc.socket.as_ref().expect("second socket installed")
        ));

        // Replacing with the identical donor fd number must also drop the prior
        // duplicate and refresh the selection's `Arc<OwnedFd>`.
        let second_dup_weak = Arc::downgrade(desc.socket.as_ref().expect("second socket"));
        assert_eq!(
            desc.inet_ctl(&mut cx, req::FDOPEN, &make_fdopen(second.as_raw_fd())),
            Ok(ok(&[]))
        );
        assert!(
            second_dup_weak.upgrade().is_none(),
            "superseded owned socket duplicate must be released on same-fd replacement"
        );
        assert_eq!(desc.selections.len(), 1);
        assert_eq!(desc.selections[0].event, second.as_raw_fd());
        assert!(Arc::ptr_eq(
            &desc.selections[0].fd,
            desc.socket.as_ref().expect("reinstalled second socket")
        ));

        // Even if `self.socket` is replaced directly while a selection shares the
        // same event number, `sock_select`'s `Some(at)` branch refreshes `fd`.
        let third_dup = Arc::new(harness.host.dup_own_fd(second.as_raw_fd()).expect("dup"));
        let prev_rev = desc.selections_rev;
        desc.socket = Some(Arc::clone(&third_dup));
        desc.sock_select(SEL_WRITE, true);
        assert!(Arc::ptr_eq(&desc.selections[0].fd, &third_dup));
        assert_ne!(desc.selections_rev, prev_rev);

        // Donor descriptors must remain open and usable.
        assert!(rustix::fs::fcntl_getfl(&first).is_ok());
        assert!(rustix::fs::fcntl_getfl(&second).is_ok());

        // Active connected TCP `FDOPEN` must arm `SEL_READ` on the replacement
        // descriptor (matching UDP's `select_active_datagrams`) and drop any
        // prior owned duplicate.
        let (tcp_a1, _tcp_b1) = rustix::net::socketpair(
            AddressFamily::UNIX,
            SocketType::STREAM,
            SocketFlags::CLOEXEC,
            None,
        )
        .expect("tcp pair 1");
        let (tcp_a2, _tcp_b2) = rustix::net::socketpair(
            AddressFamily::UNIX,
            SocketType::STREAM,
            SocketFlags::CLOEXEC,
            None,
        )
        .expect("tcp pair 2");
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
        assert_eq!(tcp_desc.event_mask, SEL_READ);
        assert_eq!(tcp_desc.selections.len(), 1);
        assert_eq!(tcp_desc.selections[0].event, tcp_a1.as_raw_fd());
        assert_eq!(tcp_desc.selections[0].mode, SEL_READ);
        let tcp_first_weak = Arc::downgrade(tcp_desc.socket.as_ref().expect("first tcp dup"));
        assert_eq!(
            tcp_desc.inet_ctl(
                &mut cx,
                req::FDOPEN,
                &make_tcp_local_fdopen(tcp_a2.as_raw_fd())
            ),
            Ok(ok(&[]))
        );
        assert!(tcp_first_weak.upgrade().is_none());
        assert_eq!(tcp_desc.state, STATE_CONNECTED);
        assert_eq!(tcp_desc.event_mask, SEL_READ);
        assert_eq!(tcp_desc.selections.len(), 1);
        assert_eq!(tcp_desc.selections[0].event, tcp_a2.as_raw_fd());
        assert_eq!(tcp_desc.selections[0].mode, SEL_READ);
        assert!(Arc::ptr_eq(
            &tcp_desc.selections[0].fd,
            tcp_desc.socket.as_ref().expect("second tcp dup")
        ));
    }

    #[test]
    fn dup_own_fd_reports_ebadf_without_caching_failure_as_nosys() {
        let harness = Harness::new();
        assert_eq!(
            harness.host.dup_own_fd(-1).unwrap_err(),
            rustix::io::Errno::BADF
        );
        let sock = rustix::net::socket_with(
            AddressFamily::INET,
            SocketType::STREAM,
            SocketFlags::CLOEXEC,
            None,
        )
        .expect("socket");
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
        let port_arc = Arc::new(InetPort {
            proto: InetProto::Tcp,
            host: Arc::clone(&harness.host),
            port: OnceLock::new(),
            binary_io: true,
            desc: Mutex::new(desc),
        });
        let _ = port_arc.port.set(testing::PORT);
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
            desc.tcp_ctl(&mut cx, req::TCP_RECV, &recv_req).unwrap()[0],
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
    fn fdopen_retires_superseded_pending_accepts_and_timers() {
        let harness = Harness::new();
        let mut cx = harness.ctx();
        let dir = testing::LocalDir::new("fdopen-retire-accept");
        let listener = testing::bound_local(SocketType::STREAM, &dir.path("listen"));
        rustix::io::ioctl_fionbio(&listener, true).expect("nonblock listener");
        rustix::net::listen(&listener, 4).expect("listen");

        let mut desc = Desc::new(InetProto::Tcp);
        desc.socket = Some(Arc::new(listener));
        desc.family = Some(Family::Local);
        desc.state = STATE_LISTENING;

        // Queue two finite-timeout accepts so both `STATE_ACCEPTING` (`self.timer`)
        // and `STATE_MULTI_ACCEPTING` (`self.accepts` deadlines) are exercised.
        let tmo = 50u32.to_be_bytes();
        let r1 = desc.tcp_ctl(&mut cx, req::ACCEPT, &tmo).unwrap();
        assert_eq!(r1[0], REP_OK);
        assert_eq!(desc.state, STATE_ACCEPTING);
        assert!(desc.timer.is_some());

        let other_caller = RawWord::pid(11, 0);
        cx.caller = other_caller;
        let r2 = desc.tcp_ctl(&mut cx, req::ACCEPT, &tmo).unwrap();
        assert_eq!(r2[0], REP_OK);
        assert_eq!(desc.state, STATE_MULTI_ACCEPTING);
        assert_eq!(desc.accepts.len(), 2);
        assert!(desc.earliest_deadline().is_some());

        // Replace the listener with a fresh unconnected Unix stream socket via FDOPEN.
        let replacement = rustix::net::socket_with(
            AddressFamily::UNIX,
            SocketType::STREAM,
            SocketFlags::CLOEXEC,
            None,
        )
        .expect("replacement socket");
        let mut fdopen_data = Vec::with_capacity(10);
        fdopen_data.push(5); // INET_AF_LOCAL
        fdopen_data.push(1); // INET_TYPE_STREAM
        fdopen_data.extend_from_slice(&replacement.as_raw_fd().to_be_bytes());
        fdopen_data.extend_from_slice(&0u32.to_be_bytes()); // bound = false
        assert_eq!(
            desc.inet_ctl(&mut cx, req::FDOPEN, &fdopen_data),
            Ok(ok(&[]))
        );

        assert_eq!(desc.state, STATE_OPEN);
        assert!(desc.op.is_none());
        assert!(desc.accepts.is_empty());
        assert!(desc.timer.is_none());
        assert!(desc.send_deadline.is_none());
        assert!(
            desc.earliest_deadline().is_none(),
            "superseded accept deadlines must be cleared so STATE_OPEN does not busy-poll"
        );
        assert!(desc.selections.is_empty());
        {
            let m = harness.host.monitors.lock().unwrap();
            assert!(m.by_pid.is_empty());
            assert!(m.by_port.is_empty());
        }
        let msgs = harness.take_messages(&mut cx);
        assert_eq!(msgs.len(), 2);
        assert!(msgs.iter().all(|m| m.contains("{error,closed}")));

        // Also check single-accept (`STATE_ACCEPTING` with `self.op` + `self.timer`).
        let listener2 = testing::bound_local(SocketType::STREAM, &dir.path("listen2"));
        rustix::io::ioctl_fionbio(&listener2, true).expect("nonblock listener2");
        rustix::net::listen(&listener2, 4).expect("listen2");
        let mut desc2 = Desc::new(InetProto::Tcp);
        desc2.socket = Some(Arc::new(listener2));
        desc2.family = Some(Family::Local);
        desc2.state = STATE_LISTENING;
        cx.caller = CALLER;
        assert_eq!(
            desc2.tcp_ctl(&mut cx, req::ACCEPT, &tmo).unwrap()[0],
            REP_OK
        );
        assert_eq!(desc2.state, STATE_ACCEPTING);
        assert!(desc2.timer.is_some());
        assert_eq!(
            desc2.inet_ctl(&mut cx, req::FDOPEN, &fdopen_data),
            Ok(ok(&[]))
        );
        assert_eq!(desc2.state, STATE_OPEN);
        assert!(desc2.op.is_none());
        assert!(desc2.timer.is_none());
        assert!(desc2.earliest_deadline().is_none());
        let msgs2 = harness.take_messages(&mut cx);
        assert_eq!(msgs2.len(), 1);
        assert!(msgs2[0].contains("{error,closed}"));

        // Replacing a connected TCP socket with a queued sendfile must send
        // `{sendfile, Port, {error, closed}}` so `prim_inet:sendfile/4` never hangs.
        let (mut sf_desc, _sf_peer) = connected();
        sf_desc.ignored = true;
        let tmp_file = tempfile::tempfile().expect("temp sendfile source");
        let mut sf_req = Vec::with_capacity(20);
        sf_req.extend_from_slice(&tmp_file.as_raw_fd().to_ne_bytes());
        sf_req.extend_from_slice(&0u64.to_be_bytes());
        sf_req.extend_from_slice(&16u64.to_be_bytes());
        assert_eq!(
            sf_desc.tcp_ctl(&mut cx, req::TCP_SENDFILE, &sf_req),
            Ok(ok(&[]))
        );
        assert!(sf_desc.sendfile.is_some());
        assert_eq!(
            sf_desc.inet_ctl(&mut cx, req::FDOPEN, &fdopen_data),
            Ok(ok(&[]))
        );
        assert!(sf_desc.sendfile.is_none());
        let sf_msgs = harness.take_messages(&mut cx);
        assert_eq!(sf_msgs, vec!["owner ! {sendfile,Port,{error,closed}}"]);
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
        connected_desc.opts.send_timeout = Some(50);
        connected_desc.opts.send_timeout_close = true;
        connected_desc.opts.exit_on_close = true;
        *inet_port.lock() = connected_desc;

        inet_port.with(owner, None, |desc, cx| {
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
        let msgs: Vec<String> = drained
            .into_iter()
            .filter_map(|sig| match sig {
                SignalEnvelope::Message { payload, .. } => Some(harness.render(&payload)),
                _ => None,
            })
            .collect();
        assert_eq!(
            msgs.len(),
            2,
            "expected inet_reply timeout followed by tcp_closed, got {msgs:?}"
        );
        assert!(
            msgs[0].starts_with("{inet_reply,") && msgs[0].ends_with(",{error,timeout},7}"),
            "first message must be timeout inet_reply, got {:?}",
            msgs
        );
        assert!(
            msgs[1].starts_with("{tcp_closed,"),
            "second message must be tcp_closed, got {:?}",
            msgs
        );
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
        let port_arc = Arc::new(InetPort {
            proto: InetProto::Tcp,
            host: Arc::clone(&harness.host),
            port: OnceLock::new(),
            binary_io: true,
            desc: Mutex::new(desc),
        });
        let _ = port_arc.port.set(testing::PORT);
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
    fn deferred_exit_is_consumed_when_new_exit_supersedes_it_and_cleared_on_close() {
        let harness = Harness::new();
        let port_arc = Arc::new(InetPort {
            proto: InetProto::Tcp,
            host: Arc::clone(&harness.host),
            port: OnceLock::new(),
            binary_io: true,
            desc: Mutex::new(Desc::new(InetProto::Tcp)),
        });
        let _ = port_arc.port.set(testing::PORT);

        // Seed a deferred exit as if a table-held command deferred it.
        port_arc.lock().deferred_exit = Some(Exit {
            reason: Term::Atom(harness.host.atoms.normal),
            unlink_owner: true,
        });
        // A non-table call that sets its own exit must also consume the old deferred_exit.
        port_arc.with(RawWord::NIL, None, |_desc, cx| {
            cx.fail_port(cx.atoms().closed);
        });
        assert!(
            port_arc.lock().deferred_exit.is_none(),
            "superseded deferred_exit must be cleared"
        );

        // Driver close must clear deferred_exit and deferred_unbusy before `with` applies them.
        {
            let mut d = port_arc.lock();
            d.deferred_exit = Some(Exit {
                reason: Term::Atom(harness.host.atoms.normal),
                unlink_owner: true,
            });
            d.deferred_unbusy = true;
        }
        InetDriver(Arc::clone(&port_arc)).close();
        let d = port_arc.lock();
        assert!(d.deferred_exit.is_none());
        assert!(!d.deferred_unbusy);
    }
}
