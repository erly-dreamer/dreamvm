//! Port tracing (`erlang:trace(Port, ...)`): the tracer a port carries for each
//! trace session, and the events a traced port reports. OTP: `start_trace` in
//! `erts/emulator/beam/erl_bif_trace.c`; `trace_port`, `trace_port_open`,
//! `trace_port_send` and `trace_port_receive` in `erl_trace.c`.
//!
//! A port's tracer entries hold OTP's own `F_TRACE_*` bits, which
//! `trace_info(Port, flags)` reports as they are. An untraced port has no
//! entries, and every emit site tests that under a lock it already holds.

use std::sync::Mutex;

use dreamvm_core_heap::binary::ON_HEAP_BIN_LIMIT;
use dreamvm_core_heap::{OriginAlloc, RegionOwner};
use dreamvm_core_word::{RawWord, SPACE_DETACHED, SPACE_YOUNG, TAG_TUPLE, static_atom};

use crate::io_port_driver::{
    DirectoryIoTrapHost, IoTrapHost, IoTrapTicket, PortPacketFormat, build_bytes_into_slab,
};
use crate::kernel::{DetachedTerm, PidSlotDirectory, ProcessSlab, SlabCustody};
use crate::{TraceTs, alloc_trace_ts};

/// The `F_TRACE_*` bits a port's tracer entry tests (OTP `erl_process.h`), the
/// same values the trace BIFs parse.
pub mod flags {
    pub const TS_NOW: u32 = 1 << 0;
    pub const TS_STRICT_MONOTONIC: u32 = 1 << 1;
    pub const TS_MONOTONIC: u32 = 1 << 2;
    pub const SEND: u32 = 1 << 4;
    pub const RECEIVE: u32 = 1 << 5;
    pub const SCHED_PORTS: u32 = 1 << 20;
    /// `scheduler_id` (`F_TRACE_SCHED_NO`).
    pub const SCHED_NO: u32 = 1 << 23;
    pub const PORTS: u32 = 1 << 22;
}

pub const ATOM_TRACE: u32 = static_atom("trace");
pub const ATOM_OPEN: u32 = static_atom("open");
pub const ATOM_CLOSED: u32 = static_atom("closed");
pub const ATOM_CLOSE: u32 = static_atom("close");
pub const ATOM_COMMAND: u32 = static_atom("command");
pub const ATOM_CONNECT: u32 = static_atom("connect");
pub const ATOM_CONNECTED: u32 = static_atom("connected");
pub const ATOM_DATA: u32 = static_atom("data");
pub const ATOM_TCP: u32 = static_atom("tcp");
pub const ATOM_SEND: u32 = static_atom("send");
pub const ATOM_RECEIVE: u32 = static_atom("receive");
pub const ATOM_IN: u32 = static_atom("in");
pub const ATOM_OUT: u32 = static_atom("out");
pub const ATOM_GETTING_LINKED: u32 = static_atom("getting_linked");
pub const ATOM_GETTING_UNLINKED: u32 = static_atom("getting_unlinked");

/// One trace session's flags and tracer on a port (OTP's `ErtsTracerRef`); the
/// legacy session is `None`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PortTracer {
    pub session: Option<i64>,
    pub flags: u32,
    pub tracer: RawWord,
}

/// `trace(Port, true, ...)` while another tracer that is still alive traces the
/// port in the same session.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AlreadyTraced;

/// OTP's `start_trace` on a port for one session: `on` adds `mask` and makes
/// `tracer` the session's tracer, otherwise `mask` is cleared, and an entry left
/// with no flags is removed.
pub fn set_tracing(
    tracers: &mut Vec<PortTracer>,
    session: Option<i64>,
    on: bool,
    mask: u32,
    tracer: RawWord,
    tracer_alive: impl Fn(RawWord) -> bool,
) -> Result<(), AlreadyTraced> {
    let i = match tracers.iter().position(|t| t.session == session) {
        Some(i) => i,
        None if on => {
            tracers.push(PortTracer {
                session,
                flags: 0,
                tracer,
            });
            tracers.len() - 1
        }
        None => return Ok(()),
    };
    let entry = &mut tracers[i];
    if on {
        if entry.flags != 0 && entry.tracer != tracer && tracer_alive(entry.tracer) {
            return Err(AlreadyTraced);
        }
        entry.flags |= mask;
        entry.tracer = tracer;
    } else {
        entry.flags &= !mask;
    }
    if entry.flags == 0 {
        tracers.remove(i);
    }
    Ok(())
}

/// The union of every session's flags on a port.
pub fn all_flags(tracers: &[PortTracer]) -> u32 {
    tracers.iter().fold(0, |acc, t| acc | t.flags)
}

/// One event a port reports to each of `tracers`: `{trace, Port, What, Args...}`.
#[derive(Clone, Debug)]
pub struct PortTraceEvent {
    pub port: RawWord,
    pub tracers: Vec<PortTracer>,
    pub what: u32,
    pub args: Vec<DetachedTerm>,
    /// Inbound data, which OTP traces only to a receiver that still exists
    /// (`deliver_read_message`, `io.c`).
    pub data_send: bool,
}

impl PortTraceEvent {
    /// The event for the sessions among `tracers` that trace `flag`, or `None`
    /// when none does; `args` is only built for a traced port.
    pub fn new(
        port: RawWord,
        tracers: &[PortTracer],
        flag: u32,
        what: u32,
        args: impl FnOnce() -> Vec<DetachedTerm>,
    ) -> Option<Self> {
        // `erl_tracer`'s `enabled` discards an event whose tracer is the tracee
        // itself (`erl_tracer_nif.c`), so a port that traces itself reports nothing.
        let tracers: Vec<PortTracer> = tracers
            .iter()
            .filter(|t| t.flags & flag != 0 && t.tracer != port)
            .copied()
            .collect();
        (!tracers.is_empty()).then(|| Self {
            port,
            tracers,
            what,
            args: args(),
            data_send: false,
        })
    }

    /// The scheduler running the port's work: this thread's, or for work a host
    /// thread does, that of the process the event names (the port's owner or
    /// the caller), where OTP runs it on the port's run queue.
    fn scheduler(&self) -> u32 {
        crate::kernel::scheduler_thread::current()
            .or_else(|| {
                self.args.iter().find_map(|a| match a {
                    DetachedTerm::Immediate(w) => w.as_pid().map(|(s, _, _)| u32::from(s) + 1),
                    _ => None,
                })
            })
            .unwrap_or(1)
    }

    /// Marks a `send` of inbound data, which is not traced once its receiver
    /// has exited.
    #[must_use]
    pub fn data_send(mut self) -> Self {
        self.data_send = true;
        self
    }

    /// The message for each tracer: `{trace, Port, What, Args...}`, or
    /// `{trace_ts, ..., Ts}` for a tracer with a timestamp flag. A port's other
    /// sends are traced as `send` even to a process that has exited
    /// (`trace_port_send(.., 1)`).
    pub fn messages<'a>(
        &'a self,
        dir: &'a PidSlotDirectory,
        trace_ts_atom: u32,
    ) -> impl Iterator<Item = PortTrace> + 'a {
        let receiver_gone = self.data_send
            && matches!(self.args.get(1), Some(DetachedTerm::Immediate(to)) if !dir.is_alive(*to));
        let tracers: Vec<PortTracer> = if receiver_gone {
            Vec::new()
        } else if self.what == ATOM_SEND {
            // `trace_port_send` skips a session whose `send` pattern is off.
            let registry = crate::io_port_driver::lock_mutex(&dir.trace_registry);
            self.tracers
                .iter()
                .filter(|t| registry.send_tracing_on(t.session))
                .copied()
                .collect()
        } else {
            self.tracers.clone()
        };
        tracers.into_iter().map(move |t| {
            let mut owner = RegionOwner::with_capacity(32, 0);
            // OTP's `ERTS_TFLGS2TSTYPE` takes the lowest timestamp bit.
            let ts = [
                (flags::TS_NOW, TraceTs::Now),
                (flags::TS_STRICT_MONOTONIC, TraceTs::StrictMonotonic),
                (flags::TS_MONOTONIC, TraceTs::Monotonic),
            ]
            .into_iter()
            .find(|&(bit, _)| t.flags & bit != 0)
            .map(|(_, kind)| kind);
            let head = if ts.is_some() {
                trace_ts_atom
            } else {
                ATOM_TRACE
            };
            let mut elems = vec![RawWord::atom(head), self.port, RawWord::atom(self.what)];
            elems.extend(self.args.iter().map(|a| a.materialize_into(&mut owner)));
            if t.flags & flags::SCHED_NO != 0 {
                elems.push(RawWord::small(i64::from(self.scheduler())));
            }
            if let Some(kind) = ts {
                elems.push(alloc_trace_ts(&mut owner, kind));
            }
            let tuple = push_tuple(&mut owner, &elems);
            PortTrace {
                port: self.port,
                tracer: t.tracer,
                payload: DetachedTerm::from_owner(&mut owner, tuple),
            }
        })
    }
}

/// A port trace message ready for its tracer.
#[derive(Clone, Debug)]
pub struct PortTrace {
    pub port: RawWord,
    pub tracer: RawWord,
    pub payload: DetachedTerm,
}

fn push_tuple(owner: &mut RegionOwner, elems: &[RawWord]) -> RawWord {
    owner.reserve_young(1 + elems.len());
    let idx = owner.young_top;
    owner.young[idx] = RawWord::tuple_header(elems.len());
    owner.young[idx + 1..=idx + elems.len()].copy_from_slice(elems);
    owner.young_top = idx + 1 + elems.len();
    RawWord::direct(TAG_TUPLE, SPACE_YOUNG, idx)
}

/// The tuple of `parts`.
pub fn tuple_term(parts: &[DetachedTerm]) -> DetachedTerm {
    let mut owner = RegionOwner::with_capacity(32, 0);
    let elems: Vec<RawWord> = parts
        .iter()
        .map(|p| p.materialize_into(&mut owner))
        .collect();
    let tuple = push_tuple(&mut owner, &elems);
    DetachedTerm::from_owner(&mut owner, tuple)
}

/// The binary holding `bytes`.
pub fn binary_term(bytes: &[u8]) -> DetachedTerm {
    let word_count = if bytes.len() <= ON_HEAP_BIN_LIMIT {
        1 + bytes.len().div_ceil(8)
    } else {
        2
    };
    let mut words = Vec::with_capacity_in(word_count, OriginAlloc::new());
    let mut shared_bins = Vec::new_in(OriginAlloc::new());
    let root = build_bytes_into_slab(bytes, &mut words, &mut shared_bins);
    debug_assert_eq!(root.ptr_space(), SPACE_DETACHED);
    DetachedTerm::Slab(ProcessSlab {
        words,
        shared_bins,
        custody: SlabCustody::default(),
        root,
    })
}

/// The message a port delivers inbound data as: `{Port, {data, Bin}}`, or
/// `{tcp, Port, Bin}` (the shapes of `DirectoryIoTrapHost::deliver_port_data`).
pub fn data_message(port: RawWord, format: PortPacketFormat, bytes: &[u8]) -> DetachedTerm {
    match format {
        PortPacketFormat::PortData => tuple_term(&[
            word(port),
            tuple_term(&[word(RawWord::atom(ATOM_DATA)), binary_term(bytes)]),
        ]),
        PortPacketFormat::TcpPacket => tuple_term(&[
            word(RawWord::atom(ATOM_TCP)),
            word(port),
            binary_term(bytes),
        ]),
    }
}

/// A word that needs no heap.
pub const fn word(w: RawWord) -> DetachedTerm {
    DetachedTerm::immediate(w)
}

/// Where the trace messages go that a port reports during a process's call
/// into the port host. The caller decides their order against its own events:
/// OTP runs such a port signal in line, so the tracer sees
/// `{trace, Pid, link, Port}` before `{trace, Port, getting_linked, Pid}`.
///
/// A port may report while it holds its slot lock, so a sink must not do port
/// I/O or run tracer callbacks synchronously: it may only push to a process
/// mailbox or keep the message for later.
pub trait PortTraceSink: Send {
    fn port_trace(&mut self, trace: PortTrace);
}

/// Keeps the messages, for a caller that delivers them itself.
impl PortTraceSink for Vec<PortTrace> {
    fn port_trace(&mut self, trace: PortTrace) {
        self.push(trace);
    }
}

/// An [`IoTrapHost`] for a process's call into the port host. The trace
/// messages the port reports go to a [`PortTraceSink`] as they happen;
/// everything else goes straight to `inner`.
pub struct TraceCollector<'a> {
    inner: &'a DirectoryIoTrapHost,
    sink: Mutex<&'a mut dyn PortTraceSink>,
}

impl<'a> TraceCollector<'a> {
    pub fn new(inner: &'a DirectoryIoTrapHost, sink: &'a mut dyn PortTraceSink) -> Self {
        Self {
            inner,
            sink: Mutex::new(sink),
        }
    }
}

impl IoTrapHost for TraceCollector<'_> {
    fn register_io_trap(&self, ticket: IoTrapTicket) {
        self.inner.register_io_trap(ticket);
    }
    fn complete_io_trap(
        &self,
        ticket_id: u64,
        port_word: RawWord,
        owner_pid: RawWord,
        sched_home: u16,
    ) {
        self.inner
            .complete_io_trap(ticket_id, port_word, owner_pid, sched_home);
    }
    fn wake_home(&self, sched_home: u16) {
        self.inner.wake_home(sched_home);
    }
    fn deliver_inet_reply(
        &self,
        target_pid: RawWord,
        port_word: RawWord,
        ok: bool,
        err_atom: Option<u32>,
    ) {
        self.inner
            .deliver_inet_reply(target_pid, port_word, ok, err_atom);
    }
    fn deliver_port_data(
        &self,
        target_pid: RawWord,
        port_word: RawWord,
        format: PortPacketFormat,
        data: &[u8],
    ) {
        self.inner
            .deliver_port_data(target_pid, port_word, format, data);
    }
    fn deliver_port_message(&self, target_pid: RawWord, port_word: RawWord, payload: DetachedTerm) {
        self.inner
            .deliver_port_message(target_pid, port_word, payload);
    }
    fn deliver_port_down(
        &self,
        watcher_pid: RawWord,
        mon_ref_id: u64,
        port_word: RawWord,
        name: u32,
        reason: &DetachedTerm,
    ) {
        self.inner
            .deliver_port_down(watcher_pid, mon_ref_id, port_word, name, reason);
    }
    fn deliver_port_exit(&self, linked_pid: RawWord, port_word: RawWord, reason_atom: u32) {
        self.inner
            .deliver_port_exit(linked_pid, port_word, reason_atom);
    }
    fn deliver_port_exit_term(
        &self,
        linked_pid: RawWord,
        port_word: RawWord,
        reason: &DetachedTerm,
    ) {
        self.inner
            .deliver_port_exit_term(linked_pid, port_word, reason);
    }
    fn deliver_port_link(&self, linked_pid: RawWord, port_word: RawWord) -> bool {
        self.inner.deliver_port_link(linked_pid, port_word)
    }
    fn deliver_port_unlink(&self, linked_pid: RawWord, port_word: RawWord) {
        self.inner.deliver_port_unlink(linked_pid, port_word);
    }
    fn deliver_port_status(&self, target_pid: RawWord, port_word: RawWord, status_atom: u32) {
        self.inner
            .deliver_port_status(target_pid, port_word, status_atom);
    }
    fn resume_busy_waiter(&self, waiter_pid: RawWord, port_word: RawWord) {
        self.inner.resume_busy_waiter(waiter_pid, port_word);
    }
    fn deliver_port_trace(&self, event: PortTraceEvent) {
        let mut sink = crate::io_port_driver::lock_mutex(&self.sink);
        for trace in event.messages(&self.inner.dir, self.inner.atoms.trace_ts) {
            sink.port_trace(trace);
        }
    }
    fn new_port_tracers(&self) -> Vec<PortTracer> {
        self.inner.new_port_tracers()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TRACER_A: RawWord = RawWord::pid(10, 0);
    const TRACER_B: RawWord = RawWord::pid(11, 0);

    #[test]
    fn port_trace_binary_reserves_only_the_selected_word_extent() {
        for len in [0, 1, ON_HEAP_BIN_LIMIT, ON_HEAP_BIN_LIMIT + 1, 4096] {
            let bytes = vec![42; len];
            let DetachedTerm::Slab(slab) = binary_term(&bytes) else {
                panic!("expected a binary slab");
            };
            assert_eq!(slab.words.capacity(), slab.words.len());
            assert_eq!(slab.shared_bins.len(), usize::from(len > ON_HEAP_BIN_LIMIT));
        }
    }

    #[test]
    fn set_tracing_follows_start_trace() {
        let mut t = Vec::new();
        set_tracing(&mut t, None, true, flags::PORTS, TRACER_A, |_| true).unwrap();
        assert_eq!(all_flags(&t), flags::PORTS);
        // A live tracer keeps the port; a dead one is replaced.
        assert_eq!(
            set_tracing(&mut t, None, true, flags::SEND, TRACER_B, |_| true),
            Err(AlreadyTraced)
        );
        set_tracing(&mut t, None, true, flags::SEND, TRACER_B, |_| false).unwrap();
        assert_eq!(t[0].tracer, TRACER_B);
        assert_eq!(t[0].flags, flags::PORTS | flags::SEND);
        // Another session has an entry of its own.
        set_tracing(&mut t, Some(3), true, flags::PORTS, TRACER_A, |_| true).unwrap();
        assert_eq!(t.len(), 2);
        // Clearing every flag removes the entry; clearing an absent one is a no-op.
        set_tracing(&mut t, None, false, u32::MAX, RawWord::nil(), |_| true).unwrap();
        set_tracing(&mut t, Some(9), false, u32::MAX, RawWord::nil(), |_| true).unwrap();
        assert_eq!(t.len(), 1);
        assert_eq!(t[0].session, Some(3));
    }

    #[test]
    fn events_skip_untraced_ports() {
        let t = [PortTracer {
            session: None,
            flags: flags::PORTS,
            tracer: TRACER_A,
        }];
        let port = RawWord::port(1, 1);
        assert!(PortTraceEvent::new(port, &t, flags::SEND, ATOM_SEND, || unreachable!()).is_none());
        let ev = PortTraceEvent::new(port, &t, flags::PORTS, ATOM_GETTING_LINKED, || {
            vec![word(TRACER_B)]
        })
        .unwrap();
        assert_eq!(ev.tracers.len(), 1);
        assert_eq!(ev.args.len(), 1);
    }
}
