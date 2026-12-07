//! `tcp_inet`: connect, listen, accept, receive with packet framing, the output
//! queue with its watermarks, and `sendfile` (`tcp_inet_ctl`, `tcp_inet_commandv`,
//! `tcp_inet_input`, `tcp_inet_output`, `tcp_inet_sendfile`).

use std::collections::TryReserveError;
use std::io::IoSlice;
use std::os::fd::OwnedFd;
use std::time::Instant;

use dreamvm_core_word::RawWord;
use erly_etf::packet::{Options, PacketType, PacketValue, parse_packet};
use rustix::io::Errno;
use rustix::net::{RecvFlags, SendAncillaryBuffer, Shutdown};

use super::opts::{Opts, SetTail, pb};
use super::{
    AsyncOp, Caller, Ctx, Desc, F_ACC, F_BUSY, F_CON, F_MULTI_CLIENT, PendingAccepted, SEL_READ,
    SEL_WRITE, STATE_ACCEPTING, STATE_CLOSED, STATE_CONNECTED, STATE_CONNECTING, STATE_LISTENING,
    STATE_MULTI_ACCEPTING, STATE_OPEN, Term, addr, be32, deadline_after, errno_reply, error, ok,
    req, sys,
};
use crate::net::current_core_socket_registry;
use crate::port::inet::reactor::Ready;

/// How many waiting connections one readiness event takes off a listener. Each
/// is an open descriptor without a port until the listener is unlocked; the
/// rest are reported again.
const ACCEPTS_PER_EVENT: usize = 16;

/// How many reads one event makes with `{read_ahead, false}`, which takes a
/// header of unknown length one byte at a time. The rest is reported again.
const READS_PER_EVENT: usize = 64 * 1024;

/// `TCP_MAX_PACKET_SIZE`. Also how long a header of unknown length may get with
/// `{read_ahead, false}` and no `packet_size`.
const MAX_PACKET: usize = 64 * 1024 * 1024;

// Packet types beyond `pb` (`TCP_PB_*`).
const PB_ASN1: i32 = 4;
const PB_RM: i32 = 5;
const PB_CDR: i32 = 6;
const PB_FCGI: i32 = 7;
const PB_LINE: i32 = 8;
const PB_TPKT: i32 = 9;
const PB_HTTP: i32 = 10;
const PB_HTTPH: i32 = 11;
const PB_SSL_TLS: i32 = 12;
const PB_HTTP_BIN: i32 = 13;
const PB_HTTPH_BIN: i32 = 14;

/// What the head of the input buffer holds (`tcp_remain`).
#[derive(Debug, PartialEq)]
enum Framed {
    /// A whole packet.
    Packet(Packet),
    /// A packet this many bytes long, header included, of which only part has
    /// arrived.
    Partial(usize),
    /// Too little has arrived to tell how long the packet is.
    Unknown,
    /// A malformed packet, or one longer than `packet_size` allows (`emsgsize`).
    Invalid,
}

/// One framed packet at the head of the input buffer.
#[derive(Debug, PartialEq)]
struct Packet {
    /// Bytes it occupies, header included.
    len: usize,
    /// The bytes delivered as data (`packet_get_body`).
    body: Vec<u8>,
    /// The `decode_packet` value of an `http*` or `ssl_tls` packet. Its input
    /// ranges index the buffer the packet was framed from.
    parsed: Option<PacketValue>,
}

impl Packet {
    /// `http_state` after this packet: a request or status line starts the
    /// headers and `http_eoh` ends them.
    fn http_state(&self, before: bool) -> bool {
        match &self.parsed {
            Some(PacketValue::Tuple(items)) => {
                let starts = |tag: &str| matches!(items.first(), Some(PacketValue::Atom(a)) if a.as_str() == tag);
                before || starts("http_request") || starts("http_response")
            }
            Some(PacketValue::Atom(a)) if a.as_str() == "http_eoh" => false,
            _ => before,
        }
    }
}

/// The most one read zero-fills ahead of the received bytes beyond the size of
/// what the buffer already holds.
const READ_AHEAD: usize = 64 * 1024;

/// TCP bytes read and not yet delivered (`i_buf`). `bytes[start..filled]` is
/// the undelivered input; `bytes[filled..]` is zeroed space that a later read
/// fills, so each byte of the buffer is zero-filled once however many reads
/// fill it.
#[derive(Debug, Default)]
pub(super) struct RecvBuf {
    bytes: Vec<u8>,
    start: usize,
    filled: usize,
    /// How many bytes after the first are known to continue an ASN.1 tag.
    tag_run: usize,
}

impl RecvBuf {
    /// The undelivered input.
    fn data(&self) -> &[u8] {
        &self.bytes[self.start..self.filled]
    }

    pub(super) fn len(&self) -> usize {
        self.filled - self.start
    }

    fn is_empty(&self) -> bool {
        self.start == self.filled
    }

    pub(super) fn clear(&mut self) {
        self.start = 0;
        self.filled = 0;
        self.tag_run = 0;
    }

    /// Whether the input is the beginning of an ASN.1 tag in the long format.
    /// Each byte is looked at once, however many reads the tag takes.
    fn in_long_tag(&mut self) -> bool {
        let data = &self.bytes[self.start..self.filled];
        if data.first().is_none_or(|b| b & 0x1f != 0x1f) {
            return false;
        }
        let rest = &data[1 + self.tag_run..];
        let more = rest.iter().take_while(|&b| b & 0x80 != 0).count();
        self.tag_run += more;
        more == rest.len()
    }

    /// Drops `n` delivered bytes from the front. An emptied buffer larger than
    /// one read-ahead is released, as `tcp_deliver` frees one it has emptied
    /// (`tcp_clear_input`).
    fn consume(&mut self, n: usize) {
        self.start += n;
        self.tag_run = 0;
        if self.is_empty() {
            self.clear();
            if self.bytes.len() > READ_AHEAD {
                self.bytes = Vec::new();
            }
        }
    }

    /// `TCP_UNRECV`: puts `data` back in front of the undelivered input.
    fn unrecv(&mut self, data: &[u8]) {
        self.bytes = [data, self.data()].concat();
        self.start = 0;
        self.filled = self.bytes.len();
        self.tag_run = 0;
    }

    /// Moves the undelivered input to the front (`tcp_restart_input`).
    fn restart(&mut self) {
        if self.start > 0 {
            self.bytes.copy_within(self.start..self.filled, 0);
            self.filled -= self.start;
            self.start = 0;
        }
    }

    /// `tcp_expand_buffer`: makes room for `total` bytes of input without
    /// touching it, failing as `driver_realloc_binary` does when the memory
    /// cannot be had.
    fn reserve(&mut self, total: usize) -> Result<(), TryReserveError> {
        self.restart();
        self.bytes
            .try_reserve(total.saturating_sub(self.bytes.len()))
    }

    /// Space for the next read of at most `want` bytes, after the input. One
    /// read zero-fills at most `READ_AHEAD` bytes or as many as the buffer
    /// holds, whichever is more, so a packet's declared length commits no
    /// memory until its bytes arrive.
    fn read_space(&mut self, want: usize) -> Result<&mut [u8], TryReserveError> {
        self.restart();
        let end = self.filled + want.min(READ_AHEAD.max(self.filled));
        if self.bytes.len() < end {
            self.bytes.try_reserve(end - self.bytes.len())?;
            self.bytes.resize(end, 0);
        }
        Ok(&mut self.bytes[self.filled..end])
    }

    /// The last read filled `n` bytes of its space.
    fn filled(&mut self, n: usize) {
        self.filled += n;
    }
}

/// `SENDFILE_CHUNK_SIZE`: the most one `sendfile(2)` call is asked to send.
const SENDFILE_CHUNK: u64 = (1 << 30) - 1;

/// `desc->sendfile`: a file the port sends from a descriptor it was handed.
pub(super) struct Sendfile {
    /// The port's own duplicate of the descriptor; dropping it closes it.
    source: dreamvm_resources::SendfileSource,
    /// Bytes queued when the transfer began, which are written before the file.
    ioq_skip: usize,
    offset: u64,
    /// Bytes still to send; the transfer also ends at the end of the file.
    length: u64,
    sent: u64,
}

/// What a send did with its reply.
enum Sent {
    /// Reply `ok` now.
    Ok,
    /// The port went busy; the reply waits for the queue to drain.
    Blocked,
    /// The reply was already sent.
    Replied,
}

impl Desc {
    /// `sendfile_source` is what the immutable handle of a `TCP_SENDFILE`
    /// request resolved to, if it names one. One that is not used stays with
    /// the caller, which drops it without the port's lock.
    pub(super) fn tcp_ctl(
        &mut self,
        cx: &mut Ctx<'_>,
        cmd: u32,
        data: &[u8],
        sendfile_source: &mut Option<Option<dreamvm_resources::SendfileSource>>,
    ) -> Result<Vec<u8>, u32> {
        let out = match cmd {
            req::OPEN => self.open(cx, data),
            req::CLOSE => {
                self.tcp_close_check(cx);
                self.tcp_desc_close();
                ok(&[])
            }
            req::LISTEN => self.listen(cx, data),
            req::CONNECT => self.connect(cx, data),
            req::ACCEPT => self.accept(cx, data),
            req::TCP_RECV => self.recv_request(cx, data),
            req::TCP_UNRECV => {
                if !self.is_connected() {
                    return Ok(error("enotconn"));
                }
                self.input.unrecv(data);
                if self.opts.is_active() {
                    self.tcp_deliver(cx);
                }
                ok(&[])
            }
            req::TCP_SHUTDOWN => self.shutdown(data),
            req::TCP_SENDFILE => self.sendfile_request(cx, data, sendfile_source),
            _ => return self.inet_ctl(cx, cmd, data),
        };
        Ok(out)
    }

    fn listen(&mut self, cx: &mut Ctx<'_>, data: &[u8]) -> Vec<u8> {
        if self.state == STATE_CLOSED || !self.is_open() {
            return error("exbadport");
        }
        let [hi, lo] = *data else {
            return error("einval");
        };
        let Some(fd) = &self.socket else {
            return error("exbadport");
        };
        let registry = current_core_socket_registry();
        if !registry.is_net_unrestricted() {
            let bound_sa = super::socket_name(fd.as_ref())
                .ok()
                .and_then(|name| addr::from_sockaddr(&name))
                .and_then(|a| match a {
                    addr::Addr::Ip(sa) => Some(sa),
                    addr::Addr::Local(_) => None,
                });
            if !cx.permit(registry.net_listen_verdict(bound_sa)) {
                return error("eacces");
            }
        }
        match rustix::net::listen(fd.as_ref(), i32::from(u16::from_be_bytes([hi, lo]))) {
            Ok(()) => {
                self.state = STATE_LISTENING;
                ok(&[])
            }
            Err(e) => errno_reply(e),
        }
    }

    fn connect(&mut self, cx: &mut Ctx<'_>, data: &[u8]) -> Vec<u8> {
        if !self.is_open() {
            return error("exbadport");
        }
        if self.is_connected() {
            return error("eisconn");
        }
        if self.state & F_CON != 0 || data.len() < 6 {
            return error("einval");
        }
        let Some(tmo) = be32(data) else {
            return error("einval");
        };
        let decoded = match addr::decode(self.socket_family(), &data[4..]) {
            Ok((a, _)) => a,
            Err(e) => return error(e),
        };
        let ip_sock = match &decoded {
            addr::Addr::Ip(sa) => Some(*sa),
            addr::Addr::Local(_) => None,
        };
        if !cx.permit(current_core_socket_registry().net_egress_verdict("connect", ip_sock)) {
            return error("eacces");
        }
        let Some(target) = decoded.os() else {
            return error("einval");
        };
        let Some(fd) = self.socket.clone() else {
            return error("exbadport");
        };
        match rustix::net::connect(fd.as_ref(), &target) {
            Ok(()) => {
                self.state = STATE_CONNECTED;
                if self.opts.is_active() {
                    self.sock_select(SEL_READ, true);
                }
                ok(&[])
            }
            Err(Errno::INPROGRESS) => {
                self.sock_select(SEL_WRITE, true);
                self.state = STATE_CONNECTING;
                let id = self.next_id();
                // An operation queued before `FDOPEN` keeps its seat and hears
                // how the connect went instead.
                self.op.get_or_insert(AsyncOp {
                    id,
                    caller: cx.caller,
                    deadline: None,
                    len: 0,
                });
                if let Some(deadline) = deadline_after(tmo) {
                    self.timer = Some(deadline);
                }
                ok(&id.to_be_bytes())
            }
            Err(e) => errno_reply(e),
        }
    }

    fn accept(&mut self, cx: &mut Ctx<'_>, data: &[u8]) -> Vec<u8> {
        let listening = matches!(
            self.state,
            STATE_LISTENING | STATE_ACCEPTING | STATE_MULTI_ACCEPTING
        );
        let (Some(tmo), true, true) = (be32(data), data.len() == 4, listening) else {
            return error("einval");
        };
        let caller = cx.caller;
        if self.state == STATE_LISTENING {
            let Some(fd) = self.socket.clone() else {
                return error("einval");
            };
            match sys::accept(&fd) {
                Ok(conn) => {
                    let id = self.next_id();
                    let op = AsyncOp {
                        id,
                        caller,
                        deadline: None,
                        len: 0,
                    };
                    self.accepted(cx, conn, op, true);
                    ok(&id.to_be_bytes())
                }
                Err(Errno::AGAIN) => {
                    // One waiting accept takes the operation seat a receive uses.
                    let id = self.next_id();
                    self.op = Some(AsyncOp {
                        id,
                        caller,
                        deadline: None,
                        len: 0,
                    });
                    self.timer = deadline_after(tmo);
                    self.state = STATE_ACCEPTING;
                    self.sock_select(SEL_READ, true);
                    cx.monitor(caller);
                    ok(&id.to_be_bytes())
                }
                Err(e) => errno_reply(e),
            }
        } else {
            // The first accept's port timer becomes its own timer (at least 1 ms).
            if self.state == STATE_ACCEPTING
                && let Some(mut first) = self.op.take()
            {
                let soon = Instant::now() + std::time::Duration::from_millis(1);
                first.deadline = self.timer.take().map(|t| t.max(soon));
                self.accepts.push_back(first);
            }
            let id = self.next_id();
            self.accepts.push_back(AsyncOp {
                id,
                caller,
                deadline: deadline_after(tmo),
                len: 0,
            });
            cx.monitor(caller);
            self.state = STATE_MULTI_ACCEPTING;
            ok(&id.to_be_bytes())
        }
    }

    /// Queues the opening of `conn`'s port for `op`'s caller.
    fn accepted(&self, cx: &mut Ctx<'_>, conn: OwnedFd, op: AsyncOp, immediate: bool) {
        cx.pending_accepts.push(PendingAccepted {
            at: cx.sends.len(),
            immediate,
            op,
            conn,
            family: self.family,
            opts: self.opts.inherited(),
        });
    }

    fn recv_request(&mut self, cx: &mut Ctx<'_>, data: &[u8]) -> Vec<u8> {
        if !self.is_connected() {
            if self.close.delayed_close_recv {
                self.close.delayed_close_recv = false;
                self.close.delayed_close_send = false;
                if self.close.delayed_econnreset {
                    self.close.delayed_econnreset = false;
                    return error("econnreset");
                }
                return error("closed");
            }
            return error("enotconn");
        }
        if self.opts.is_active() || data.len() != 8 {
            return error("einval");
        }
        let (Some(tmo), Some(n)) = (be32(data), be32(&data[4..])) else {
            return error("einval");
        };
        let n = n as usize;
        if self.opts.htype != pb::RAW && n != 0 {
            return error("einval");
        }
        if n > MAX_PACKET {
            return error("enomem");
        }
        let id = self.next_id();
        if self.op.is_some() {
            return error("ealready");
        }
        self.op = Some(AsyncOp {
            id,
            caller: cx.caller,
            deadline: None,
            len: n,
        });
        let delivered = if self.ignored {
            Some(0)
        } else {
            self.tcp_recv(cx)
        };
        if delivered == Some(0)
            && let Some(op) = self.op.as_mut()
            && op.id == id
        {
            if tmo == 0 {
                let op = *op;
                self.op = None;
                cx.async_error(op, cx.atoms().timeout);
            } else {
                op.deadline = deadline_after(tmo);
                if !self.ignored {
                    self.sock_select(SEL_READ, true);
                }
            }
        }
        ok(&id.to_be_bytes())
    }

    fn shutdown(&mut self, data: &[u8]) -> Vec<u8> {
        if !self.is_connected() {
            return error("enotconn");
        }
        let how = match *data {
            [0] => Shutdown::Read,
            [1] => Shutdown::Write,
            [2] => Shutdown::Both,
            _ => return error("einval"),
        };
        if how != Shutdown::Read && self.output_len > 0 {
            self.close.pending_shutdown = Some(how);
            return ok(&[]);
        }
        let Some(fd) = &self.socket else {
            return error("enotconn");
        };
        match rustix::net::shutdown(fd.as_ref(), how) {
            Ok(()) => ok(&[]),
            Err(e) => {
                if how != Shutdown::Read {
                    self.close.shutdown_wr_done = true;
                }
                errno_reply(e)
            }
        }
    }

    /// `TCP_REQ_SENDFILE`: `<<FileHandle/binary, Offset:64, Length:64>>`, with
    /// `FileHandle` either a `4`-byte native descriptor of this OS process or a
    /// `12`-byte immutable archive handle token. The port retains its own
    /// duplicate or shared slice and reports `{sendfile, S, Result}`.
    /// `prim_inet:sendfile/4` admits `Offset` and `Length` to `0..2^63` and
    /// sends a `Length` of `0` as `2^63 - 1` (to the end of the source), so the
    /// extent arrives admitted for either source.
    fn sendfile_request(
        &mut self,
        cx: &mut Ctx<'_>,
        data: &[u8],
        sendfile_source: &mut Option<Option<dreamvm_resources::SendfileSource>>,
    ) -> Vec<u8> {
        let Some(handle_len) = data.len().checked_sub(16) else {
            return error("einval");
        };
        let (handle_bytes, tail) = data.split_at(handle_len);
        let Some((offset_bytes, length_bytes)) = tail.split_first_chunk::<8>() else {
            return error("einval");
        };
        let Ok(length_bytes): Result<&[u8; 8], _> = length_bytes.try_into() else {
            return error("einval");
        };
        let offset = u64::from_be_bytes(*offset_bytes);
        let length = u64::from_be_bytes(*length_bytes);
        if !self.is_connected() {
            return error("enotconn");
        }
        if self.sendfile.is_some() {
            return error("einval");
        }
        let source = if let Ok(raw_bytes) = <[u8; 4]>::try_from(handle_bytes) {
            let raw = i32::from_ne_bytes(raw_bytes);
            match cx.host.dup_own_fd(raw) {
                Ok(file) => dreamvm_resources::SendfileSource::OsFd(file),
                Err(e) => return errno_reply(e),
            }
        } else if let Some(resolved) = sendfile_source.take() {
            match resolved {
                Some(src) => src,
                None => return error("ebadf"),
            }
        } else {
            return error("einval");
        };
        self.sendfile = Some(Sendfile {
            source,
            ioq_skip: self.output_len,
            offset,
            length,
            sent: 0,
        });
        if !self.ignored && self.tcp_sendfile(cx) && self.sendfile.is_some() {
            self.sock_select(SEL_WRITE, true);
        }
        ok(&[])
    }

    /// Acts on what SETOPTS changed: start reading, or deliver what is buffered.
    pub(super) fn after_setopts(&mut self, cx: &mut Ctx<'_>, tail: SetTail) {
        // `stype` is unset until OPEN, so a port that never had a socket takes
        // active options silently.
        if self.opts.is_active() && self.state == STATE_CLOSED && self.family.is_some() {
            if self.close.delayed_econnreset {
                self.close.delayed_econnreset = false;
                self.tcp_error_message(cx, Errno::CONNRESET);
            }
            self.tcp_closed_message(cx);
            if self.opts.exit_on_close() {
                cx.exit_port(cx.atoms().normal);
            } else if self.socket.is_some() {
                self.sock_select(SEL_READ, false);
            }
            return;
        }
        match tail {
            SetTail::Recv => {
                if self.tcp_recv(cx).is_some() && self.opts.is_active() && !self.ignored {
                    self.sock_select(SEL_READ, true);
                }
            }
            SetTail::Deliver => {
                self.tcp_deliver(cx);
            }
            SetTail::Nothing => {}
        }
    }

    /// Readiness on any descriptor the port selected. Both handlers act on the
    /// current socket and state, whichever registration fired.
    pub(super) fn tcp_event(&mut self, cx: &mut Ctx<'_>, ready: Ready, now: Instant) {
        if ready.writable {
            self.tcp_inet_output(cx);
        }
        if ready.readable && cx.exit.is_none() {
            self.tcp_inet_input(cx);
        }
        self.tcp_timeouts(cx, now);
    }

    /// `tcp_inet_output`: completes a connect or writes queued output.
    fn tcp_inet_output(&mut self, cx: &mut Ctx<'_>) {
        if self.state == STATE_CONNECTING {
            self.connect_done(cx);
        } else if self.is_connected() {
            if self.sendfile.is_some() {
                self.tcp_sendfile(cx);
            } else {
                self.tcp_output(cx);
            }
        } else {
            self.sock_select(SEL_WRITE, false);
        }
    }

    /// `tcp_inet_input`: accepts or reads.
    fn tcp_inet_input(&mut self, cx: &mut Ctx<'_>) {
        if self.state & F_ACC != 0 {
            self.accept_event(cx);
        } else if self.is_connected() {
            self.tcp_recv(cx);
        } else {
            self.sock_select(SEL_READ, false);
        }
    }

    /// The port timer fired (`tcp_inet_timeout`). Its meaning depends on the state:
    /// connected and multi-accepting descriptors run their expired per-operation
    /// timers (receive, accept, send); a connecting one takes it as the connect
    /// timeout and an accepting one as the accept timeout, whichever timer it was.
    fn tcp_timeouts(&mut self, cx: &mut Ctx<'_>, now: Instant) {
        let expired = |deadline: Option<Instant>| deadline.is_some_and(|d| d <= now);
        let any_expired = expired(self.timer)
            || expired(self.op.and_then(|op| op.deadline))
            || self.accepts.iter().any(|op| expired(op.deadline))
            || expired(self.send_deadline);
        if !any_expired {
            return;
        }
        if self.state & F_MULTI_CLIENT != 0 || self.is_connected() {
            if let Some(op) = self.op
                && expired(op.deadline)
            {
                // `tcp_inet_recv_timeout`.
                self.sock_select(SEL_READ, false);
                self.op = None;
                cx.async_error(op, cx.atoms().timeout);
            }
            if self.accepts.iter().any(|op| expired(op.deadline)) {
                let mut gone = Vec::new();
                self.accepts.retain(|op| {
                    if expired(op.deadline) {
                        gone.push(*op);
                        false
                    } else {
                        true
                    }
                });
                for op in gone {
                    cx.demonitor(op.caller);
                    cx.async_error(op, cx.atoms().timeout);
                }
                if self.accepts.is_empty() {
                    self.sock_select(SEL_READ, false);
                    self.state = STATE_LISTENING;
                }
            }
            if expired(self.send_deadline) {
                self.send_timeout(cx);
            }
        } else if self.state == STATE_CONNECTING {
            let op = self.op.take();
            self.tcp_desc_close();
            if let Some(op) = op {
                cx.async_error(op, cx.atoms().timeout);
            }
        } else if self.state == STATE_ACCEPTING {
            self.sock_select(SEL_READ, false);
            self.state = STATE_LISTENING;
            if let Some(op) = self.op.take() {
                cx.demonitor(op.caller);
                cx.async_error(op, cx.atoms().timeout);
            }
        }
        // A timer that found nothing to act on is spent.
        if expired(self.timer) {
            self.timer = None;
        }
        if let Some(op) = self.op.as_mut()
            && expired(op.deadline)
        {
            op.deadline = None;
        }
        for op in &mut self.accepts {
            if expired(op.deadline) {
                op.deadline = None;
            }
        }
        if expired(self.send_deadline) {
            self.send_deadline = None;
        }
    }

    fn connect_done(&mut self, cx: &mut Ctx<'_>) {
        self.sock_select(SEL_WRITE, false);
        self.timer = None;
        let Some(op) = self.op.take() else {
            return;
        };
        let result = self.socket.as_ref().map_or(Ok(Err(Errno::BADF)), |fd| {
            rustix::net::sockopt::socket_error(fd.as_ref())
        });
        match result {
            Ok(Ok(())) => {
                self.state = STATE_CONNECTED;
                if self.opts.is_active() {
                    self.sock_select(SEL_READ, true);
                }
                cx.async_reply(op, Term::Atom(cx.atoms().ok));
            }
            Ok(Err(e)) | Err(e) => {
                self.state = STATE_OPEN;
                let reason = cx.errno_atom(e);
                cx.async_error(op, reason);
            }
        }
    }

    /// The reactor cannot poll ([`Desc::poll_failed`]).
    pub(super) fn tcp_poll_failed(&mut self, cx: &mut Ctx<'_>, err: Errno) {
        let reason = cx.errno_atom(err);
        let waits = |mask: u8, desc: &Self| desc.event_mask & mask != 0;
        if self.state == STATE_CONNECTING {
            self.sock_select(SEL_WRITE, false);
            self.timer = None;
            self.state = STATE_OPEN;
            if let Some(op) = self.op.take() {
                cx.async_error(op, reason);
            }
        } else if self.state & F_ACC != 0 {
            self.sock_select(SEL_READ, false);
            self.timer = None;
            self.state = STATE_LISTENING;
            let waiting = self.op.take().into_iter();
            for op in waiting.chain(std::mem::take(&mut self.accepts)) {
                cx.demonitor(op.caller);
                cx.async_error(op, reason);
            }
        } else if self.is_connected() {
            if self.sendfile.is_some() && waits(SEL_WRITE, self) {
                sendfile_aborted(cx, err);
                self.send_error(cx, err);
                return;
            }
            if self.busy && waits(SEL_WRITE, self) {
                // As for a send timeout, what is queued stays queued.
                self.unbusy(cx);
                if let Some(caller) = self.caller.take() {
                    cx.inet_reply_error(caller, reason);
                }
            }
            if !self.opts.is_active()
                && waits(SEL_READ, self)
                && let Some(op) = self.op.take()
            {
                self.sock_select(SEL_READ, false);
                cx.async_error(op, reason);
            }
        }
    }

    /// `tcp_inet_process_exit`: the accepts a process waited in are dropped
    /// unanswered, and a listener nobody waits on any more stops selecting.
    pub(super) fn process_exit(&mut self, pid: RawWord) {
        if self.state == STATE_MULTI_ACCEPTING {
            self.accepts.retain(|op| op.caller != pid);
            if self.accepts.is_empty() {
                self.sock_select(SEL_READ, false);
                self.state = STATE_LISTENING;
            }
        } else if self.state == STATE_ACCEPTING && self.op.is_some_and(|op| op.caller == pid) {
            self.op = None;
            self.timer = None;
            self.sock_select(SEL_READ, false);
            self.state = STATE_LISTENING;
        }
    }

    fn accept_event(&mut self, cx: &mut Ctx<'_>) {
        if let Some(fd) = self.socket.clone() {
            while cx.pending_accepts.len() < ACCEPTS_PER_EVENT
                && let Some(op) = self.op.or_else(|| self.accepts.front().copied())
            {
                let result = match sys::accept(&fd) {
                    Err(Errno::AGAIN | Errno::INTR) => break,
                    result => result,
                };
                if self.op.take().is_some() {
                    self.timer = None;
                } else {
                    self.accepts.pop_front();
                }
                cx.demonitor(op.caller);
                match result {
                    Ok(conn) => self.accepted(cx, conn, op, false),
                    Err(e) => {
                        let reason = cx.errno_atom(e);
                        cx.async_error(op, reason);
                        break;
                    }
                }
            }
        }
        if self.op.is_none() && self.accepts.is_empty() {
            self.sock_select(SEL_READ, false);
            self.state = STATE_LISTENING;
        }
    }

    /// `tcp_recv`: reads if the buffer holds no complete packet, then delivers.
    /// It reads once, or with `{read_ahead, false}` until a packet is whole or
    /// the socket has no more.
    /// Returns the number of packets delivered, `None` when the read or a packet
    /// failed (OTP's `-1`).
    fn tcp_recv(&mut self, cx: &mut Ctx<'_>) -> Option<usize> {
        let delivered = self.tcp_deliver(cx)?;
        if delivered > 0 || !self.is_connected() || !self.wants_input() || self.ignored {
            return Some(delivered);
        }
        let Some(fd) = self.socket.clone() else {
            return Some(0);
        };
        for _ in 0..READS_PER_EVENT {
            let want = self.read_size();
            let Ok(space) = self.input.read_space(want) else {
                self.recv_error(cx, self.grow_error());
                return None;
            };
            let space_len = space.len();
            match rustix::net::recv(fd.as_ref(), space, RecvFlags::empty()) {
                Ok((0, _)) => {
                    self.recv_closed(cx);
                    return None;
                }
                Ok((n, _)) => {
                    self.input.filled(n);
                    let delivered = self.tcp_deliver(cx)?;
                    if delivered > 0 || self.opts.read_ahead || n < space_len {
                        return Some(delivered);
                    }
                }
                Err(Errno::AGAIN | Errno::INTR) => return Some(0),
                Err(Errno::CONNRESET) if !self.opts.show_econnreset => {
                    self.recv_closed(cx);
                    return None;
                }
                Err(e) => {
                    self.recv_error(cx, e);
                    return None;
                }
            }
        }
        Some(0)
    }

    /// The input framed as the `packet` option says, or as a receive of
    /// `request` bytes.
    fn framed(&mut self, request: usize) -> Framed {
        if request == 0 && self.opts.htype == PB_ASN1 && self.input.in_long_tag() {
            return Framed::Unknown;
        }
        frame(
            self.input.data(),
            &self.opts,
            self.input_cap,
            self.http_state,
            request,
        )
    }

    /// How much input may leave a packet's length unknown before the buffer
    /// has to grow to `packet_size` for it or the packet fails. Without
    /// read-ahead the buffer grows with the header (`packet_header_length`).
    fn unknown_limit(&self) -> usize {
        let header = match self.opts.psize as usize {
            _ if self.opts.read_ahead => 0,
            0 => MAX_PACKET,
            packet_size => packet_size,
        };
        self.input_cap.max(header)
    }

    /// The error a buffer that cannot grow fails the receive with: `enomem`
    /// for a receive of a length, `emsgsize` for a packet (`tcp_recv`).
    fn grow_error(&self) -> Errno {
        if self.op.is_some_and(|op| op.len > 0) {
            Errno::NOMEM
        } else {
            Errno::MSGSIZE
        }
    }

    /// Whether anyone takes delivered packets now.
    pub(super) fn wants_input(&self) -> bool {
        self.opts.is_active() || self.op.is_some()
    }

    /// How much one read asks for: what the receive buffer has room for. A
    /// buffer the port starts (`alloc_buffer`) is a receive's length or `buffer`
    /// bytes, and a receive's length grows it.
    fn read_size(&mut self) -> usize {
        let request = self.op.map_or(0, |op| op.len);
        if self.input.is_empty() {
            self.input_cap = if request > 0 {
                request
            } else {
                self.opts.bufsz
            };
        }
        self.input_cap = self.input_cap.max(request);
        let have = self.input.len();
        let want = if request > 0 {
            request.saturating_sub(have)
        } else if self.opts.read_ahead || self.opts.htype == pb::RAW {
            self.input_cap.saturating_sub(have)
        } else {
            // `packet_header_length`: enough to learn the packet's length, then
            // the rest of the packet. The next one stays in the kernel.
            match self.framed(0) {
                Framed::Partial(total) => total.saturating_sub(have),
                _ => header_len(self.opts.htype).saturating_sub(have),
            }
        };
        want.max(1)
    }

    /// `tcp_deliver`: delivers complete packets, one at a time while passive.
    /// `None` when a packet is malformed.
    fn tcp_deliver(&mut self, cx: &mut Ctx<'_>) -> Option<usize> {
        let mut count = 0;
        while self.wants_input() && !self.input.is_empty() {
            let request = if !self.opts.is_active() {
                self.op.map_or(0, |op| op.len)
            } else {
                0
            };
            let packet = match self.framed(request) {
                Framed::Packet(packet) => packet,
                // `tcp_expand_buffer`: the buffer grows to fit the packet. Framing
                // already bounded `total` by `packet_size` and `i32::MAX`, and
                // the reservation commits no memory until the bytes arrive.
                Framed::Partial(total) => {
                    self.input_cap = self.input_cap.max(total);
                    if self.input.reserve(self.input_cap).is_err() {
                        self.recv_error(cx, self.grow_error());
                        return None;
                    }
                    break;
                }
                Framed::Unknown if self.input.len() < self.unknown_limit() => break,
                // One packet of unknown length fills the buffer: it grows to
                // `packet_size` once, or the packet fails.
                Framed::Unknown if self.opts.psize as usize > self.input.len() => {
                    self.input_cap = self.opts.psize as usize;
                    if self.input.reserve(self.input_cap).is_err() {
                        self.recv_error(cx, Errno::MSGSIZE);
                        return None;
                    }
                    break;
                }
                Framed::Unknown | Framed::Invalid => {
                    self.recv_error(cx, Errno::MSGSIZE);
                    return None;
                }
            };
            self.http_state = packet.http_state(self.http_state);
            let parsed = if self.opts.deliver_port() {
                None
            } else {
                packet
                    .parsed
                    .map(|value| packet_term(cx, self.input.data(), value))
            };
            self.input.consume(packet.len);
            self.stats.input(packet.len);
            self.reply_data(cx, packet.body, parsed);
            count += 1;
            if !self.opts.is_active() {
                // The receive timer stops with reading, also for a receive that
                // `{deliver, port}` leaves pending.
                if let Some(op) = &mut self.op {
                    op.deadline = None;
                }
                self.sock_select(SEL_READ, false);
                break;
            }
        }
        Some(count)
    }

    /// `tcp_reply_data`: one packet to the owner or the receive caller. With
    /// `{deliver, port}` the packet always goes to the owner as port data, and
    /// a pending passive receive stays unanswered, as in OTP.
    fn reply_data(&mut self, cx: &mut Ctx<'_>, body: Vec<u8>, parsed: Option<Term>) {
        if self.opts.deliver_port() {
            self.port_data(cx, &body);
        } else if let Some(parsed) = parsed {
            let value = self.with_socket(cx, parsed);
            if !self.opts.is_active() {
                if let Some(op) = self.op.take() {
                    cx.async_ok(op, value);
                }
            } else if matches!(&value, Term::Tuple(items) if matches!(items.first(), Some(Term::Atom(a)) if *a == cx.atom("ssl_tls")))
            {
                cx.send_owner(value);
            } else {
                cx.tagged(cx.atom("http"), vec![value]);
            }
        } else if !self.opts.is_active() {
            if let Some(op) = self.op.take() {
                let data = self.data_term(&body);
                cx.async_ok(op, data);
            }
            return;
        } else {
            let data = self.data_term(&body);
            cx.tagged(cx.atoms().tcp, vec![data]);
        }
        self.check_active_to_passive(cx);
    }

    /// `{ssl_tls, S, Type, Vsn, Bin}` names the socket where `decode_packet` has `[]`.
    fn with_socket(&self, cx: &Ctx<'_>, value: Term) -> Term {
        match value {
            Term::Tuple(mut items) if matches!(items.first(), Some(Term::Atom(a)) if *a == cx.atom("ssl_tls")) =>
            {
                if let Some(slot) = items.get_mut(1) {
                    *slot = cx.port_term();
                }
                Term::Tuple(items)
            }
            other => other,
        }
    }

    /// Handles a `port_command`: `<<TagSize:16, Tag/binary, Data/binary>>`.
    pub(super) fn tcp_command(&mut self, cx: &mut Ctx<'_>, data: &[u8]) {
        let Some((caller, payload)) = split_reply_tag(cx, data) else {
            cx.fail_port(cx.atom("einval"));
            return;
        };
        if !self.is_connected() {
            // The reset flag stays for the next receive.
            let reason = if !std::mem::take(&mut self.close.delayed_close_send) {
                "enotconn"
            } else if self.close.delayed_econnreset {
                "econnreset"
            } else {
                "closed"
            };
            cx.inet_reply_error(caller, cx.atom(reason));
            return;
        }
        self.caller = Some(caller);
        if self.close.pending_shutdown.is_some() {
            self.send_error(cx, Errno::PIPE);
            return;
        }
        match self.tcp_sendv(cx, payload) {
            Sent::Ok => {
                if let Some(caller) = self.caller.take() {
                    cx.inet_reply_ok(caller);
                }
            }
            Sent::Blocked => {}
            Sent::Replied => self.caller = None,
        }
    }

    fn tcp_sendv(&mut self, cx: &mut Ctx<'_>, payload: &[u8]) -> Sent {
        let len = payload.len();
        // An over-long length wraps in its header, as OTP's `put_int8`,
        // `put_int16` and `put_int32` do.
        let (header, header_len) = match self.opts.htype {
            pb::ONE => ([len as u8, 0, 0, 0], 1),
            pb::TWO => {
                let [hi, lo] = (len as u16).to_be_bytes();
                ([hi, lo, 0, 0], 2)
            }
            pb::FOUR => ((len as u32).to_be_bytes(), 4),
            _ => ([0; 4], 0),
        };
        let header = &header[..header_len];
        self.stats.output(len + header.len());
        // Matching OTP `inet_drv.c` (`tcp_sendv`): the high-watermark busy
        // check applies only when output (or a sendfile) is already queued; an
        // initial write into an empty queue enqueues without tripping busy.
        if self.output_len > 0 || self.sendfile.is_some() {
            self.enqueue(unsent(header, payload, 0));
            if self.output_len >= self.opts.high {
                if self.opts.send_timeout == 0 {
                    if let Some(caller) = self.caller.take() {
                        cx.inet_reply_error(caller, cx.atoms().timeout);
                    }
                    return Sent::Replied;
                }
                self.busy = true;
                self.state |= F_BUSY;
                // The driver's timer takes the value as unsigned.
                self.send_deadline = deadline_after(self.opts.send_timeout as u32);
                return Sent::Blocked;
            }
            return Sent::Ok;
        }
        if header.is_empty() && payload.is_empty() {
            return Sent::Ok;
        }
        if self.ignored {
            self.enqueue(unsent(header, payload, 0));
            return Sent::Ok;
        }
        // OTP writes delayed output from a zero timer; selecting for writing
        // sends it as soon.
        if self.opts.delay_send {
            self.enqueue(unsent(header, payload, 0));
            self.sock_select(SEL_WRITE, true);
            return Sent::Ok;
        }
        let Some(fd) = self.socket.clone() else {
            return Sent::Ok;
        };
        // One vectored write straight from the caller's data; only what the
        // socket does not take is copied into the queue.
        let sent = rustix::net::sendmsg(
            fd.as_ref(),
            &[IoSlice::new(header), IoSlice::new(payload)],
            &mut SendAncillaryBuffer::default(),
            sys::SEND_FLAGS,
        );
        match sent {
            Ok(n) if n == header.len() + len => Sent::Ok,
            Ok(n) => {
                self.enqueue(unsent(header, payload, n));
                self.sock_select(SEL_WRITE, true);
                Sent::Ok
            }
            Err(Errno::AGAIN | Errno::INTR) => {
                self.enqueue(unsent(header, payload, 0));
                self.sock_select(SEL_WRITE, true);
                Sent::Ok
            }
            Err(e) => {
                self.send_error(cx, e);
                Sent::Replied
            }
        }
    }

    fn enqueue(&mut self, bytes: Vec<u8>) {
        self.output_len += bytes.len();
        self.output.push_back(bytes);
    }

    /// `tcp_inet_output`: writes queued bytes when the socket is writable.
    fn tcp_output(&mut self, cx: &mut Ctx<'_>) {
        let Some(fd) = self.socket.clone() else {
            return;
        };
        while let Some(front) = self.output.front() {
            let chunk_len = front.len() - self.output_offset;
            let sent =
                rustix::net::send(fd.as_ref(), &front[self.output_offset..], sys::SEND_FLAGS);
            match sent {
                Ok(n) => {
                    self.dequeue(n);
                    if self.busy && self.output_len <= self.opts.low {
                        self.unbusy(cx);
                        if let Some(caller) = self.caller.take() {
                            cx.inet_reply_ok(caller);
                        }
                    }
                    if n < chunk_len {
                        break;
                    }
                }
                Err(Errno::AGAIN | Errno::INTR) => break,
                Err(e) => {
                    self.send_error(cx, e);
                    return;
                }
            }
        }
        if self.output_len == 0 {
            self.output_drained(cx, &fd);
        }
    }

    /// `driver_deq`: drops `n` written bytes, at most the rest of the front chunk.
    fn dequeue(&mut self, n: usize) {
        self.output_len -= n;
        if let Some(front) = self.output.front() {
            if self.output_offset + n == front.len() {
                self.output.pop_front();
                self.output_offset = 0;
            } else {
                self.output_offset += n;
            }
        }
    }

    /// The queue is empty: writing is no longer selected, `{empty_out_q, S}`
    /// subscribers hear of it, and a shutdown waiting for it runs.
    fn output_drained(&mut self, cx: &mut Ctx<'_>, fd: &OwnedFd) {
        self.sock_select(SEL_WRITE, false);
        for pid in std::mem::take(&mut self.subscribers) {
            let msg = Term::Tuple(vec![Term::Atom(cx.atoms().empty_out_q), cx.port_term()]);
            cx.send_pid(pid, msg);
        }
        if let Some(how) = self.close.pending_shutdown.take()
            && let Err(e) = rustix::net::shutdown(fd, how)
        {
            self.close.shutdown_wr_done = true;
            self.send_error(cx, e);
        }
    }

    /// `tcp_inet_sendfile`: writes the bytes queued before the transfer, then the
    /// file. `false` when the socket failed (OTP's `-1`).
    fn tcp_sendfile(&mut self, cx: &mut Ctx<'_>) -> bool {
        let (Some(fd), Some(mut transfer)) = (self.socket.clone(), self.sendfile.take()) else {
            return true;
        };
        match self.write_sendfile(&fd, &mut transfer) {
            Ok(()) if transfer.length == 0 => {
                self.sendfile_completed(cx, &fd, transfer.sent);
                cx.released = Some(transfer);
                true
            }
            Ok(()) => {
                self.sendfile = Some(transfer);
                true
            }
            Err(e) => {
                self.sendfile = Some(transfer);
                sendfile_aborted(cx, e);
                self.send_error(cx, e);
                false
            }
        }
    }

    /// Writes until the socket would block or the transfer is done.
    fn write_sendfile(&mut self, fd: &OwnedFd, transfer: &mut Sendfile) -> rustix::io::Result<()> {
        // A queue cleared since the transfer began has nothing left to skip.
        transfer.ioq_skip = transfer.ioq_skip.min(self.output_len);
        while transfer.ioq_skip > 0
            && let Some(front) = self.output.front()
        {
            let chunk = &front[self.output_offset..];
            let len = transfer.ioq_skip.min(chunk.len());
            // A stream socket takes at least one byte of a non-empty write or
            // fails; an empty chunk sends `0` and `dequeue(0)` pops it.
            match rustix::net::send(fd, &chunk[..len], sys::SEND_FLAGS) {
                Ok(n) => {
                    transfer.ioq_skip -= n;
                    self.dequeue(n);
                }
                Err(Errno::INTR) => {}
                Err(Errno::AGAIN) => return Ok(()),
                Err(e) => return Err(e),
            }
        }
        match &transfer.source {
            dreamvm_resources::SendfileSource::OsFd(file) => {
                while transfer.length > 0 {
                    let count = transfer.length.min(SENDFILE_CHUNK) as usize;
                    match sys::sendfile(fd, file, transfer.offset, count) {
                        // The end of the file.
                        Ok(0) => transfer.length = 0,
                        Ok(n) => {
                            let n = n as u64;
                            transfer.sent += n;
                            transfer.offset += n;
                            transfer.length -= n;
                        }
                        Err(Errno::INTR) => {}
                        Err(Errno::AGAIN) => break,
                        Err(e) => return Err(e),
                    }
                }
            }
            dreamvm_resources::SendfileSource::ImmutableBytes(bytes) => {
                const IMMUTABLE_QUANTUM: usize = 64 * 1024;
                const IMMUTABLE_ATTEMPTS: usize = 4;
                let mut turn_sent = 0usize;
                let mut attempts = 0usize;
                while transfer.length > 0 {
                    let Some(start) = usize::try_from(transfer.offset).ok() else {
                        transfer.length = 0;
                        break;
                    };
                    let Some(avail) = bytes.get(start..) else {
                        transfer.length = 0;
                        break;
                    };
                    let want = avail
                        .len()
                        .min(transfer.length.min(usize::MAX as u64) as usize);
                    if want == 0 {
                        transfer.length = 0;
                        break;
                    }
                    if turn_sent >= IMMUTABLE_QUANTUM || attempts >= IMMUTABLE_ATTEMPTS {
                        break;
                    }
                    let step = want.min(IMMUTABLE_QUANTUM - turn_sent);
                    match rustix::net::send(fd, &avail[..step], sys::SEND_FLAGS) {
                        Ok(0) => {
                            transfer.length = 0;
                            break;
                        }
                        Ok(n) => {
                            attempts += 1;
                            turn_sent += n;
                            let n64 = n as u64;
                            transfer.sent += n64;
                            transfer.offset += n64;
                            transfer.length -= n64;
                        }
                        Err(Errno::INTR) => {}
                        Err(Errno::AGAIN) => break,
                        Err(e) => return Err(e),
                    }
                }
            }
        }
        Ok(())
    }

    /// `tcp_sendfile_completed`: the busy state the queued bytes caused ends only
    /// now, if what was queued meanwhile is at or below the low watermark.
    fn sendfile_completed(&mut self, cx: &mut Ctx<'_>, fd: &OwnedFd, sent: u64) {
        if self.output_len <= self.opts.low && self.busy {
            self.unbusy(cx);
            if let Some(caller) = self.caller.take() {
                cx.inet_reply_ok(caller);
            }
        }
        if self.output_len == 0 {
            self.output_drained(cx, fd);
        }
        let halves = [sent as u32, (sent >> 32) as u32].map(|half| Term::Int(i64::from(half)));
        let mut status = vec![Term::Atom(cx.atoms().ok)];
        status.extend(halves);
        cx.tagged(cx.atom("sendfile"), vec![Term::Tuple(status)]);
    }

    pub(super) fn unbusy(&mut self, cx: &mut Ctx<'_>) {
        self.busy = false;
        self.state &= !F_BUSY;
        self.send_deadline = None;
        cx.unbusy = true;
    }

    /// `tcp_inet_send_timeout`.
    fn send_timeout(&mut self, cx: &mut Ctx<'_>) {
        self.unbusy(cx);
        if let Some(caller) = self.caller.take() {
            cx.inet_reply_error(caller, cx.atoms().timeout);
        }
        if self.opts.send_timeout_close {
            let exit_port = self.opts.is_active() && self.opts.exit_on_close();
            if self.opts.is_active() {
                self.tcp_closed_message(cx);
            }
            self.tcp_desc_close();
            if exit_port {
                cx.exit_port(cx.atoms().normal);
            }
        }
    }

    /// `tcp_send_error` / `tcp_send_or_shutdown_error`.
    fn send_error(&mut self, cx: &mut Ctx<'_>, err: Errno) {
        let err = if err == Errno::PIPE && !self.close.shutdown_wr_done {
            Errno::CONNRESET
        } else {
            err
        };
        let show = err == Errno::CONNRESET && self.opts.show_econnreset;
        if self.busy {
            self.unbusy(cx);
        }
        if self.opts.is_active() {
            let reason = if show {
                self.tcp_error_message(cx, err);
                cx.errno_atom(err)
            } else {
                cx.atoms().closed
            };
            self.tcp_closed_message(cx);
            // A transfer's failure is reported by `{sendfile, S, _}` instead.
            if let Some(caller) = self.caller.take()
                && self.sendfile.is_none()
            {
                cx.inet_reply_error(caller, reason);
            }
            if self.opts.exit_on_close() {
                cx.exit_port(cx.atoms().normal);
            } else {
                self.tcp_desc_close();
            }
        } else {
            self.tcp_close_check(cx);
            match self.caller.take() {
                Some(caller) if caller.pid.as_pid().is_some() => {
                    if self.sendfile.is_none() {
                        let reason = if show {
                            cx.errno_atom(err)
                        } else {
                            cx.atoms().closed
                        };
                        cx.inet_reply_error(caller, reason);
                    }
                }
                _ => self.close.delayed_close_send = true,
            }
            self.tcp_desc_close();
            self.close.delayed_close_recv = true;
            if show {
                self.close.delayed_econnreset = true;
            }
        }
    }

    /// `tcp_recv_closed`: the peer closed the connection.
    fn recv_closed(&mut self, cx: &mut Ctx<'_>) {
        self.recv_failed(cx, None);
    }

    /// `tcp_recv_error`.
    fn recv_error(&mut self, cx: &mut Ctx<'_>, err: Errno) {
        self.recv_failed(cx, Some(err));
    }

    fn recv_failed(&mut self, cx: &mut Ctx<'_>, err: Option<Errno>) {
        let blocked_send = self.busy || self.sendfile.is_some();
        if self.busy {
            self.clear_output();
            self.unbusy(cx);
            if let Some(caller) = self.caller.take() {
                cx.inet_reply_error(caller, cx.atoms().closed);
            }
        }
        if self.sendfile.is_some() {
            sendfile_aborted(cx, err.unwrap_or(Errno::NOTCONN));
        }
        if !blocked_send && err.is_none() {
            self.close.delayed_close_send = true;
        }
        self.input.clear();
        if !self.opts.is_active() {
            if self.opts.exit_on_close() {
                self.tcp_desc_close();
            } else {
                self.sock_select(SEL_READ, false);
            }
            if let Some(op) = self.op.take() {
                let reason = err.map_or(cx.atoms().closed, |e| cx.errno_atom(e));
                cx.async_error(op, reason);
            }
        } else {
            if let Some(e) = err {
                self.tcp_error_message(cx, e);
            }
            self.tcp_closed_message(cx);
            if self.opts.exit_on_close() {
                let reason = err.map_or(cx.atoms().normal, |e| cx.errno_atom(e));
                cx.exit_port(reason);
            } else {
                self.sock_select(SEL_READ, false);
            }
        }
    }

    fn tcp_closed_message(&mut self, cx: &mut Ctx<'_>) {
        if !self.close.close_sent {
            self.close.close_sent = true;
            cx.tagged(cx.atoms().tcp_closed, Vec::new());
        }
    }

    fn tcp_error_message(&self, cx: &mut Ctx<'_>, err: Errno) {
        let reason = cx.errno_atom(err);
        cx.tagged(cx.atoms().tcp_error, vec![Term::Atom(reason)]);
    }

    /// `tcp_close_check`: pending accepts, a connect or a receive get
    /// `{error, closed}`. A descriptor in any other state keeps its operation
    /// unanswered while still cancelling any armed timer (`inet_drv.c:11173-11202`).
    pub(super) fn tcp_close_check(&mut self, cx: &mut Ctx<'_>) {
        let closed = cx.atoms().closed;
        self.timer = None;
        self.send_deadline = None;
        if let Some(op) = self.op.as_mut() {
            op.deadline = None;
        }
        if self.state & F_ACC != 0 {
            self.sock_select(SEL_READ, false);
            self.state = STATE_LISTENING;
            for op in std::mem::take(&mut self.accepts) {
                cx.async_error(op, closed);
            }
            cx.demonitor_port();
        } else if self.state != STATE_CONNECTING && self.state != STATE_CONNECTED {
            return;
        }
        if let Some(op) = self.op.take() {
            cx.async_error(op, closed);
        }
    }

    /// `tcp_desc_close`.
    fn tcp_desc_close(&mut self) {
        self.input.clear();
        self.clear_output();
        self.close_socket();
    }
}

/// `tcp_sendfile_aborted`: `{sendfile, S, {error, Reason}}`. As in OTP, the
/// transfer itself stays in place until it completes or the port stops.
pub(super) fn sendfile_aborted(cx: &mut Ctx<'_>, err: Errno) {
    let reason = match err {
        Errno::CONNRESET | Errno::NOTCONN | Errno::PIPE => cx.atoms().closed,
        err => cx.errno_atom(err),
    };
    let status = cx.error_term(reason);
    cx.tagged(cx.atom("sendfile"), vec![status]);
}

/// The bytes of `header` then `payload` after the first `sent` of them, as one
/// queue chunk.
fn unsent(header: &[u8], payload: &[u8], sent: usize) -> Vec<u8> {
    let header_rest = header.get(sent..).unwrap_or_default();
    let payload_rest = &payload[sent.saturating_sub(header.len())..];
    [header_rest, payload_rest].concat()
}

/// Splits the caller tag `prim_inet` puts before the data of a local caller. `None`
/// when the tag is cut short, which fails the port with `einval`; a tag that does
/// not decode leaves the caller without a reply.
pub(super) fn split_reply_tag<'d>(cx: &Ctx<'_>, data: &'d [u8]) -> Option<(Caller, &'d [u8])> {
    if cx.caller.as_pid().is_none() {
        return Some((
            Caller {
                pid: cx.caller,
                tag: None,
            },
            data,
        ));
    }
    let (size, rest) = data.split_first_chunk::<2>()?;
    let (tag, payload) = rest.split_at_checked(usize::from(u16::from_be_bytes(*size)))?;
    Some((
        Caller {
            pid: cx.caller,
            tag: Some(tag.to_vec()),
        },
        payload,
    ))
}

/// The fewest bytes that can tell a packet's length (`packet_header_length`);
/// `0` for a type without a fixed header.
fn header_len(htype: i32) -> usize {
    match htype {
        pb::ONE => 1,
        pb::TWO | PB_ASN1 => 2,
        pb::FOUR | PB_RM | PB_TPKT => 4,
        PB_SSL_TLS => 5,
        PB_FCGI => 8,
        PB_CDR => 12,
        _ => 0,
    }
}

/// Frames the packet at the head of `input` (`tcp_remain`). `buffer` is the
/// receive buffer's size, which OTP passes as the truncation length: it ends an
/// over-long line, and limits an HTTP line when `packet_size` is unset. A
/// passive receive of `request` bytes takes exactly that many, whatever the
/// packet type.
fn frame(input: &[u8], opts: &Opts, buffer: usize, http_state: bool, request: usize) -> Framed {
    let htype = opts.htype;
    if request > 0 || htype == pb::RAW {
        let len = if request > 0 { request } else { input.len() };
        return match input.get(..len) {
            Some(body) if len > 0 => Framed::Packet(Packet {
                len,
                body: body.to_vec(),
                parsed: None,
            }),
            Some(_) => Framed::Unknown,
            None => Framed::Partial(len),
        };
    }
    let ptype = match (htype, http_state) {
        (pb::ONE, _) => PacketType::Sized1,
        (pb::TWO, _) => PacketType::Sized2,
        (pb::FOUR, _) => PacketType::Sized4,
        (PB_ASN1, _) => PacketType::Asn1,
        (PB_RM, _) => PacketType::SunRm,
        (PB_CDR, _) => PacketType::Cdr,
        (PB_FCGI, _) => PacketType::Fcgi,
        (PB_LINE, _) => PacketType::Line,
        (PB_TPKT, _) => PacketType::Tpkt,
        (PB_SSL_TLS, _) => PacketType::SslTls,
        (PB_HTTP, false) => PacketType::Http,
        (PB_HTTP | PB_HTTPH, _) => PacketType::Httph,
        (PB_HTTP_BIN, false) => PacketType::HttpBin,
        (PB_HTTP_BIN | PB_HTTPH_BIN, _) => PacketType::HttphBin,
        _ => return Framed::Invalid,
    };
    let options = Options {
        packet_size: (opts.psize != 0).then_some(opts.psize as usize),
        line_length: Some(buffer),
        delimiter: opts.delimiter,
    };
    let PacketValue::Tuple(parts) = parse_packet(ptype, input, &options) else {
        return Framed::Invalid;
    };
    let is = |v: &PacketValue, name: &str| matches!(v, PacketValue::Atom(a) if a.as_str() == name);
    let mut parts = parts.into_iter();
    match (parts.next(), parts.next(), parts.next()) {
        (Some(more), Some(PacketValue::Integer(total)), None) if is(&more, "more") => {
            Framed::Partial(total as usize)
        }
        (Some(more), Some(_), None) if is(&more, "more") => Framed::Unknown,
        (Some(ok), Some(value), Some(rest)) if is(&ok, "ok") => {
            let rest_len = match rest {
                PacketValue::InputRange { len, .. } => len,
                PacketValue::Binary(b) => b.len(),
                _ => return Framed::Invalid,
            };
            let len = input.len() - rest_len;
            let head = &input[..len];
            let body = match htype {
                pb::ONE => &head[1..],
                pb::TWO => &head[2..],
                pb::FOUR => &head[4..],
                PB_FCGI => &head[..len - usize::from(head[6])],
                _ => head,
            };
            let parsed = matches!(
                htype,
                PB_HTTP | PB_HTTPH | PB_HTTP_BIN | PB_HTTPH_BIN | PB_SSL_TLS
            )
            .then_some(value);
            Framed::Packet(Packet {
                len,
                body: body.to_vec(),
                parsed,
            })
        }
        _ => Framed::Invalid,
    }
}

/// A `decode_packet` value as a message term; ranges index `input`.
fn packet_term(cx: &Ctx<'_>, input: &[u8], value: PacketValue) -> Term {
    match value {
        PacketValue::Atom(a) => Term::Atom(cx.atom(a.as_str())),
        PacketValue::Integer(n) => Term::Int(n),
        PacketValue::Binary(b) => Term::Bin(b),
        PacketValue::InputRange { start, len } => {
            Term::Bin(input.get(start..start + len).unwrap_or_default().to_vec())
        }
        PacketValue::ByteList(b) => Term::string(&b),
        PacketValue::Tuple(items) => Term::Tuple(
            items
                .into_iter()
                .map(|v| packet_term(cx, input, v))
                .collect(),
        ),
        PacketValue::Nil => Term::Nil,
    }
}

#[cfg(test)]
mod tests {
    use std::os::fd::OwnedFd;
    use std::time::Duration;

    use super::*;
    use crate::port::inet::InetProto;
    use crate::port::inet::testing::{CALLER, Harness, command, connected};

    const OK_REPLY: &str = "Caller ! {inet_reply,Port,ok,7}";
    const TIMEOUT_REPLY: &str = "Caller ! {inet_reply,Port,{error,timeout},7}";

    fn opts(htype: i32) -> Opts {
        Opts {
            htype,
            ..Opts::new(InetProto::Tcp)
        }
    }

    /// The head of `input` with the default 9216-byte buffer, outside HTTP headers.
    fn head(input: &[u8], opts: &Opts) -> Framed {
        frame(input, opts, 9216, false, 0)
    }

    fn whole(len: usize, body: &[u8]) -> Framed {
        Framed::Packet(Packet {
            len,
            body: body.to_vec(),
            parsed: None,
        })
    }

    /// The tag of a parsed `http*` packet: the atom, or a tuple's first element.
    fn http_tag(framed: &Framed) -> String {
        let Framed::Packet(Packet {
            parsed: Some(value),
            ..
        }) = framed
        else {
            panic!("no parsed packet: {framed:?}");
        };
        match value {
            PacketValue::Atom(a) => a.as_str().to_owned(),
            PacketValue::Tuple(items) => match items.first() {
                Some(PacketValue::Atom(a)) => a.as_str().to_owned(),
                other => panic!("untagged tuple: {other:?}"),
            },
            other => panic!("not an HTTP packet: {other:?}"),
        }
    }

    #[test]
    fn raw_delivers_what_has_arrived_and_a_receive_takes_its_length() {
        assert_eq!(head(b"", &opts(pb::RAW)), Framed::Unknown);
        assert_eq!(head(b"abc", &opts(pb::RAW)), whole(3, b"abc"));
        // A receive's length frames raw bytes in every packet mode.
        assert_eq!(
            frame(b"a", &opts(PB_LINE), 9216, false, 2),
            Framed::Partial(2)
        );
        assert_eq!(
            frame(b"abc", &opts(PB_LINE), 9216, false, 2),
            whole(2, b"ab")
        );
    }

    #[test]
    fn length_headers_frame_split_and_coalesced_input() {
        let two = opts(pb::TWO);
        assert_eq!(head(b"\x00", &two), Framed::Unknown);
        assert_eq!(head(b"\x00\x03ab", &two), Framed::Partial(5));
        let both = b"\x00\x03abc\x00\x01z";
        assert_eq!(head(both, &two), whole(5, b"abc"));
        assert_eq!(head(&both[5..], &two), whole(3, b"z"));
        assert_eq!(head(b"\x02hi", &opts(pb::ONE)), whole(3, b"hi"));
        assert_eq!(head(b"\x00\x00\x00\x00", &opts(pb::FOUR)), whole(4, b""));
    }

    #[test]
    fn packet_size_rejects_a_declared_length_before_the_body_arrives() {
        let two = Opts {
            psize: 2,
            ..opts(pb::TWO)
        };
        assert_eq!(head(b"\x00\x02ab", &two), whole(4, b"ab"));
        assert_eq!(head(b"\x00\x03", &two), Framed::Invalid);
    }

    #[test]
    fn header_formats_deliver_the_whole_packet_and_fcgi_drops_its_padding() {
        let asn1 = b"\x30\x02hi";
        assert_eq!(head(asn1, &opts(PB_ASN1)), whole(4, asn1));
        let sunrm = b"\x80\x00\x00\x02hi";
        assert_eq!(head(sunrm, &opts(PB_RM)), whole(6, sunrm));
        let cdr = b"GIOP\x01\x02\x01\x00\x02\x00\x00\x00hi";
        assert_eq!(head(&cdr[..13], &opts(PB_CDR)), Framed::Partial(14));
        assert_eq!(head(cdr, &opts(PB_CDR)), whole(14, cdr));
        let tpkt = b"\x03\x00\x00\x06hi";
        assert_eq!(head(tpkt, &opts(PB_TPKT)), whole(6, tpkt));
        let fcgi = b"\x01\x01\x00\x01\x00\x02\x03\x00hippp";
        assert_eq!(head(fcgi, &opts(PB_FCGI)), whole(13, &fcgi[..10]));
        assert_eq!(
            head(b"GIOX\x01\x02\x01\x00\x02\x00\x00\x00hi", &opts(PB_CDR)),
            Framed::Invalid
        );
    }

    #[test]
    fn a_line_longer_than_the_buffer_is_cut_at_the_buffer() {
        let line = opts(PB_LINE);
        assert_eq!(head(b"ab\ncd", &line), whole(3, b"ab\n"));
        assert_eq!(head(b"abc", &line), Framed::Unknown);
        assert_eq!(frame(b"abcdef\n", &line, 4, false, 0), whole(4, b"abcd"));
        assert_eq!(frame(b"abcd", &line, 4, false, 0), whole(4, b"abcd"));
        let pipe = Opts {
            delimiter: b'|',
            ..line
        };
        assert_eq!(head(b"a|b\n", &pipe), whole(2, b"a|"));
    }

    #[test]
    fn http_packets_move_between_the_request_line_and_the_headers() {
        let http = opts(PB_HTTP_BIN);
        let input = b"GET / HTTP/1.1\r\nHost: a\r\n\r\n";
        let request = head(input, &http);
        assert_eq!(http_tag(&request), "http_request");
        let Framed::Packet(request) = request else {
            unreachable!()
        };
        assert!(request.http_state(false));
        let rest = &input[request.len..];
        let header = frame(rest, &http, 9216, true, 0);
        assert_eq!(http_tag(&header), "http_header");
        let Framed::Packet(header) = header else {
            unreachable!()
        };
        assert!(header.http_state(true));
        let eoh = frame(&rest[header.len..], &http, 9216, true, 0);
        assert_eq!(http_tag(&eoh), "http_eoh");
        let Framed::Packet(eoh) = eoh else {
            unreachable!()
        };
        assert!(!eoh.http_state(true));
        // An `http_error` leaves the state as it was.
        let error = head(b"\x01\r\n", &http);
        assert_eq!(http_tag(&error), "http_error");
        let Framed::Packet(error) = error else {
            unreachable!()
        };
        assert!(!error.http_state(false));
    }

    #[test]
    fn an_http_line_must_fit_the_buffer_unless_packet_size_allows_more() {
        let line = [&b"X-Long: "[..], &[b'v'; 90], b"\r\n\r\n"].concat();
        let httph = opts(PB_HTTPH_BIN);
        assert_eq!(frame(&line, &httph, 64, true, 0), Framed::Invalid);
        assert_eq!(frame(&line, &httph, 128, true, 0).len(), Some(100));
        let sized = Opts {
            psize: 200,
            ..httph
        };
        assert_eq!(frame(&line, &sized, 64, true, 0).len(), Some(100));
    }

    #[test]
    fn an_unknown_packet_type_is_invalid() {
        assert_eq!(head(b"abc", &opts(99)), Framed::Invalid);
    }

    impl Framed {
        fn len(&self) -> Option<usize> {
            match self {
                Self::Packet(packet) => Some(packet.len),
                _ => None,
            }
        }
    }

    /// A passive descriptor in `htype` with a receive waiting.
    fn receiving(htype: i32) -> Desc {
        let mut desc = Desc::new(InetProto::Tcp);
        desc.state = STATE_CONNECTED;
        desc.opts.htype = htype;
        desc.op = Some(AsyncOp {
            id: 1,
            caller: CALLER,
            deadline: None,
            len: 0,
        });
        desc
    }

    #[test]
    fn a_full_buffer_of_unknown_length_grows_to_packet_size_or_fails() {
        let harness = Harness::new();
        let mut cx = harness.ctx();
        let start = [&b"GET /"[..], &[b'a'; 59]].concat();

        let mut desc = receiving(PB_HTTP_BIN);
        desc.input.unrecv(&start);
        desc.input_cap = 64;
        desc.opts.psize = 200;
        assert_eq!(desc.tcp_deliver(&mut cx), Some(0));
        assert_eq!(desc.input_cap, 200);
        assert_eq!(desc.read_size(), 136);
        assert!(harness.take_messages(&mut cx).is_empty());

        let mut desc = receiving(PB_HTTP_BIN);
        desc.input.unrecv(&start);
        desc.input_cap = 64;
        assert_eq!(desc.tcp_deliver(&mut cx), None);
        assert_eq!(
            harness.take_messages(&mut cx),
            ["Caller ! {inet_async,Port,1,{error,emsgsize}}"]
        );
    }

    #[test]
    fn the_buffer_grows_to_a_known_length_and_starts_over_when_empty() {
        let harness = Harness::new();
        let mut cx = harness.ctx();
        let mut desc = receiving(pb::FOUR);
        desc.opts.bufsz = 64;
        assert_eq!(desc.read_size(), 64);
        desc.input
            .unrecv(&[&[0, 0, 0, 100][..], &[b'x'; 10]].concat());
        assert_eq!(desc.tcp_deliver(&mut cx), Some(0));
        assert_eq!(desc.input_cap, 104);
        assert_eq!(desc.read_size(), 90);
        desc.input.clear();
        assert_eq!(desc.read_size(), 64);
        // A raw receive of a length starts the buffer at that length.
        let mut desc = receiving(pb::RAW);
        desc.op = desc.op.map(|op| AsyncOp { len: 5, ..op });
        assert_eq!(desc.read_size(), 5);
    }

    /// Bytes of `RecvBuf` that have been zero-filled, at most twice what it
    /// holds plus one read-ahead.
    fn assert_committed_tracks_input(desc: &Desc) {
        let zeroed = desc.input.bytes.len();
        assert!(
            zeroed <= 2 * desc.input.filled + READ_AHEAD,
            "{zeroed} bytes zero-filled for {} received",
            desc.input.filled
        );
    }

    /// Writes `bytes` from `peer` in `piece`-sized writes while the port reads,
    /// until the receive is answered. Returns the messages the port sent.
    fn feed(
        harness: &Harness,
        cx: &mut Ctx<'_>,
        desc: &mut Desc,
        peer: &OwnedFd,
        bytes: &[u8],
        piece: usize,
    ) -> Vec<String> {
        let mut sent = 0;
        loop {
            if sent < bytes.len() {
                let end = (sent + piece).min(bytes.len());
                if let Ok(n) = rustix::io::write(peer, &bytes[sent..end]) {
                    sent += n;
                }
            }
            let before = desc.input.filled;
            assert!(desc.tcp_recv(cx).is_some(), "the receive failed");
            assert_committed_tracks_input(desc);
            let messages = harness.take_messages(cx);
            if !messages.is_empty() {
                return messages;
            }
            assert!(
                sent < bytes.len() || desc.input.filled > before,
                "all {} bytes were written but the receive was not answered",
                bytes.len()
            );
        }
    }

    #[test]
    fn a_large_packet_arriving_in_pieces_is_received_intact() {
        let harness = Harness::new();
        let mut cx = harness.ctx();
        let (mut desc, peer) = connected();
        desc.opts.htype = pb::FOUR;
        desc.opts.binary = true;
        desc.op = receiving(pb::FOUR).op;
        let body: Vec<u8> = (0..3 << 20).map(|i| (i % 251) as u8).collect();
        let wire = [&(body.len() as u32).to_be_bytes()[..], &body].concat();

        let messages = feed(&harness, &mut cx, &mut desc, &peer, &wire, 100_000);
        let expected = format!(
            "Caller ! {{inet_async,Port,1,{{ok,{}}}}}",
            crate::port::inet::testing::binary(&body)
        );
        assert!(messages == [expected], "the packet arrived damaged");
        assert!(desc.input.is_empty());
    }

    #[test]
    fn a_raw_receive_of_a_length_arriving_in_pieces_is_received_intact() {
        let harness = Harness::new();
        let mut cx = harness.ctx();
        let (mut desc, peer) = connected();
        desc.opts.binary = true;
        let body: Vec<u8> = (0..3 << 20).map(|i| (i % 249) as u8).collect();
        desc.op = receiving(pb::RAW).op.map(|op| AsyncOp {
            len: body.len(),
            ..op
        });

        let messages = feed(&harness, &mut cx, &mut desc, &peer, &body, 100_000);
        let expected = format!(
            "Caller ! {{inet_async,Port,1,{{ok,{}}}}}",
            crate::port::inet::testing::binary(&body)
        );
        assert!(messages == [expected], "the data arrived damaged");
    }

    /// A packet header claims close to 2 GiB. `tcp_expand_buffer` reallocates
    /// for it without touching the memory, and fails the receive with
    /// `emsgsize` when the allocation fails; the bytes that arrive are buffered
    /// without committing the rest.
    #[test]
    fn a_huge_declared_packet_length_commits_only_what_arrives() {
        let harness = Harness::new();
        let mut cx = harness.ctx();
        let (mut desc, peer) = connected();
        desc.opts.htype = pb::FOUR;
        desc.op = receiving(pb::FOUR).op;
        let start = [&[0x7f, 0xff, 0xff, 0xf0][..], &[7; 10]].concat();
        rustix::io::write(&peer, &start).expect("header");

        match desc.tcp_recv(&mut cx) {
            Some(0) => {
                assert_eq!(desc.input_cap, 0x7fff_fff4);
                assert_committed_tracks_input(&desc);
                // More of the packet arrives; only it is committed.
                let more = vec![9u8; 1 << 20];
                let mut sent = 0;
                while sent < more.len() {
                    if let Ok(n) = rustix::io::write(&peer, &more[sent..]) {
                        sent += n;
                    }
                    assert_eq!(desc.tcp_recv(&mut cx), Some(0));
                    assert_committed_tracks_input(&desc);
                }
                assert!(harness.take_messages(&mut cx).is_empty());
            }
            None => assert_eq!(
                harness.take_messages(&mut cx),
                ["Caller ! {inet_async,Port,1,{error,emsgsize}}"]
            ),
            other => panic!("{other:?}"),
        }
    }

    /// A length that overflows the packet's `int` total fails at once
    /// (`packet_get_length`'s wrap-around protection).
    #[test]
    fn a_packet_length_past_the_int_range_fails_with_emsgsize() {
        let harness = Harness::new();
        let mut cx = harness.ctx();
        let mut desc = receiving(pb::FOUR);
        desc.input.unrecv(&[0x7f, 0xff, 0xff, 0xfc, 1]);
        assert_eq!(desc.tcp_deliver(&mut cx), None);
        assert_eq!(
            harness.take_messages(&mut cx),
            ["Caller ! {inet_async,Port,1,{error,emsgsize}}"]
        );
        assert!(desc.input.bytes.capacity() < 64);
    }

    fn read_available(peer: &OwnedFd, into: &mut Vec<u8>) {
        let mut buf = [0u8; 65_536];
        while let Ok(n) = rustix::io::read(peer, &mut buf) {
            if n == 0 {
                break;
            }
            into.extend_from_slice(&buf[..n]);
        }
    }

    #[test]
    fn output_the_socket_cannot_take_is_queued_and_written_in_order() {
        let harness = Harness::new();
        let mut cx = harness.ctx();
        let (mut desc, peer) = connected();
        desc.opts.htype = pb::FOUR;
        let ours = desc.socket.clone().expect("socket");
        rustix::net::sockopt::set_socket_send_buffer_size(&ours, 4096).expect("sndbuf");
        let first: Vec<u8> = (0..1 << 20).map(|i| (i % 251) as u8).collect();

        // The socket takes part of the first packet; the caller is answered at
        // once and the rest waits for the socket to become writable.
        desc.tcp_command(&mut cx, &command(&first));
        assert_eq!(harness.take_messages(&mut cx), [OK_REPLY]);
        assert!(desc.output_len > 0 && desc.output_len < first.len());
        assert_ne!(desc.event_mask & SEL_WRITE, 0);

        // A send onto a queue past the high watermark blocks its caller.
        desc.tcp_command(&mut cx, &command(b"tail"));
        assert!(harness.take_messages(&mut cx).is_empty());
        assert!(desc.busy && desc.state & F_BUSY != 0);

        let mut received = Vec::new();
        let mut answered_at = None;
        for _ in 0..1_000_000 {
            if desc.output_len == 0 {
                break;
            }
            read_available(&peer, &mut received);
            desc.tcp_output(&mut cx);
            let replies = harness.take_messages(&mut cx);
            if answered_at.is_none() && !replies.is_empty() {
                assert_eq!(replies, [OK_REPLY]);
                answered_at = Some(desc.output_len);
            } else {
                assert!(replies.is_empty());
            }
            // Busy exactly until the queue first drains to the low watermark.
            assert_eq!(desc.busy, answered_at.is_none());
        }
        assert_eq!(desc.output_len, 0);
        assert!(answered_at.is_some_and(|left| left <= desc.opts.low));
        assert!(cx.unbusy);
        assert_eq!(desc.event_mask & SEL_WRITE, 0);
        read_available(&peer, &mut received);
        let expected = [&(1u32 << 20).to_be_bytes()[..], &first, b"\0\0\0\x04tail"].concat();
        assert!(received == expected, "the packets arrived damaged");
    }

    #[test]
    fn the_unsent_rest_of_a_send_continues_mid_header_or_mid_payload() {
        let header = [0, 0, 0, 3];
        assert_eq!(unsent(&header, b"abc", 0), b"\0\0\0\x03abc");
        assert_eq!(unsent(&header, b"abc", 2), b"\0\x03abc");
        assert_eq!(unsent(&header, b"abc", 4), b"abc");
        assert_eq!(unsent(&header, b"abc", 6), b"c");
        assert_eq!(unsent(&[], b"abc", 1), b"bc");
    }

    #[test]
    fn length_headers_are_written_before_the_data() {
        let harness = Harness::new();
        let mut cx = harness.ctx();
        let (mut desc, peer) = connected();
        desc.opts.htype = pb::TWO;
        desc.tcp_command(&mut cx, &command(b"abc"));
        assert_eq!(harness.take_messages(&mut cx), [OK_REPLY]);
        let mut received = Vec::new();
        read_available(&peer, &mut received);
        assert_eq!(received, b"\x00\x03abc");
        // An empty raw send writes nothing and is answered.
        desc.opts.htype = pb::RAW;
        desc.tcp_command(&mut cx, &command(b""));
        assert_eq!(harness.take_messages(&mut cx), [OK_REPLY]);
        assert_eq!(desc.output_len, 0);
    }

    /// A connected descriptor whose sends only queue (`IGNOREFD`), with the
    /// watermarks at 10 and 4 bytes.
    fn queueing() -> (Desc, OwnedFd) {
        let (mut desc, peer) = connected();
        desc.ignored = true;
        desc.opts.high = 10;
        desc.opts.low = 4;
        (desc, peer)
    }

    #[test]
    fn a_send_that_brings_the_queue_to_the_high_watermark_blocks() {
        let harness = Harness::new();
        let mut cx = harness.ctx();
        let (mut desc, _peer) = queueing();
        desc.tcp_command(&mut cx, &command(b"1234"));
        desc.tcp_command(&mut cx, &command(b"56789"));
        assert_eq!(harness.take_messages(&mut cx), [OK_REPLY, OK_REPLY]);
        assert!(!desc.busy);
        desc.tcp_command(&mut cx, &command(b"0"));
        assert!(harness.take_messages(&mut cx).is_empty());
        assert_eq!(desc.output_len, 10);
        assert!(desc.busy && desc.state & F_BUSY != 0);
        // With the default infinite send_timeout no timer runs.
        assert_eq!(desc.send_deadline, None);
    }

    #[test]
    fn a_zero_send_timeout_answers_timeout_and_keeps_the_data() {
        let harness = Harness::new();
        let mut cx = harness.ctx();
        let (mut desc, _peer) = queueing();
        desc.opts.send_timeout = 0;
        desc.tcp_command(&mut cx, &command(b"1234"));
        desc.tcp_command(&mut cx, &command(b"567890"));
        assert_eq!(harness.take_messages(&mut cx), [OK_REPLY, TIMEOUT_REPLY]);
        assert!(!desc.busy);
        assert_eq!(desc.output_len, 10);
    }

    /// Blocks a send behind a 50 ms `send_timeout`, then lets the timer fire.
    fn time_out(desc: &mut Desc, cx: &mut Ctx<'_>) {
        desc.opts.send_timeout = 50;
        desc.tcp_command(cx, &command(b"1234"));
        desc.tcp_command(cx, &command(b"567890"));
        let deadline = desc.send_deadline.expect("a send timer");
        // The timer has not fired just before its deadline.
        desc.tcp_timeouts(cx, deadline - Duration::from_millis(1));
        assert!(desc.busy);
        desc.tcp_timeouts(cx, deadline);
    }

    #[test]
    fn a_send_timeout_answers_the_blocked_sender_and_keeps_the_queue() {
        let harness = Harness::new();
        let mut cx = harness.ctx();
        let (mut desc, _peer) = queueing();
        time_out(&mut desc, &mut cx);
        assert_eq!(harness.take_messages(&mut cx), [OK_REPLY, TIMEOUT_REPLY]);
        assert!(!desc.busy && desc.state & F_BUSY == 0 && cx.unbusy);
        assert_eq!(desc.send_deadline, None);
        assert!(desc.is_connected());
        assert_eq!(desc.output_len, 10);
    }

    #[test]
    fn send_timeout_close_closes_a_passive_socket_quietly() {
        let harness = Harness::new();
        let mut cx = harness.ctx();
        let (mut desc, _peer) = queueing();
        desc.opts.send_timeout_close = true;
        time_out(&mut desc, &mut cx);
        assert_eq!(harness.take_messages(&mut cx), [OK_REPLY, TIMEOUT_REPLY]);
        assert_eq!(desc.state, STATE_CLOSED);
        assert_eq!(desc.output_len, 0);
        assert!(cx.exit.is_none());
    }

    #[test]
    fn send_timeout_close_tells_an_active_owner_and_exits_the_port() {
        let harness = Harness::new();
        let mut cx = harness.ctx();
        let (mut desc, _peer) = queueing();
        desc.opts.send_timeout_close = true;
        desc.opts.active = super::super::opts::ActiveMode::Once;
        time_out(&mut desc, &mut cx);
        assert_eq!(desc.state, STATE_CLOSED);
        assert!(cx.exit.as_ref().is_some_and(|exit| exit.unlink_owner));
        assert_eq!(
            harness.take_messages(&mut cx),
            [OK_REPLY, TIMEOUT_REPLY, "owner ! {tcp_closed,Port}"]
        );

        // With exit_on_close false the port stays, its socket closed.
        let mut cx = harness.ctx();
        let (mut desc, _peer) = queueing();
        desc.opts.send_timeout_close = true;
        desc.opts.active = super::super::opts::ActiveMode::Once;
        desc.opts.exit_on_close = false;
        time_out(&mut desc, &mut cx);
        assert_eq!(
            harness.take_messages(&mut cx),
            [OK_REPLY, TIMEOUT_REPLY, "owner ! {tcp_closed,Port}"]
        );
        assert!(cx.exit.is_none());
        assert_eq!(desc.state, STATE_CLOSED);
    }

    #[test]
    fn a_reset_reported_to_one_send_leaves_later_sends_not_connected() {
        let harness = Harness::new();
        let mut cx = harness.ctx();
        // What a passive socket keeps after a write failed with a reset that
        // `show_econnreset` reports, while no send was blocked.
        let mut desc = Desc::new(InetProto::Tcp);
        desc.close.delayed_close_send = true;
        desc.close.delayed_close_recv = true;
        desc.close.delayed_econnreset = true;
        desc.tcp_command(&mut cx, &command(b"x"));
        desc.tcp_command(&mut cx, &command(b"x"));
        assert_eq!(
            harness.take_messages(&mut cx),
            [
                "Caller ! {inet_reply,Port,{error,econnreset},7}",
                "Caller ! {inet_reply,Port,{error,enotconn},7}",
            ]
        );
        // The next receive still reports the reset.
        assert_eq!(desc.recv_request(&mut cx, &[0; 8]), error("econnreset"));
    }

    #[test]
    fn a_closed_send_is_reported_once() {
        let harness = Harness::new();
        let mut cx = harness.ctx();
        let mut desc = Desc::new(InetProto::Tcp);
        desc.close.delayed_close_send = true;
        desc.tcp_command(&mut cx, &command(b"x"));
        desc.tcp_command(&mut cx, &command(b"x"));
        assert_eq!(
            harness.take_messages(&mut cx),
            [
                "Caller ! {inet_reply,Port,{error,closed},7}",
                "Caller ! {inet_reply,Port,{error,enotconn},7}",
            ]
        );
    }

    #[test]
    fn a_peer_path_that_fills_sun_path_is_reported_whole() {
        use crate::port::inet::REP_OK;
        use crate::port::inet::addr::Family;
        use crate::port::inet::testing::{LocalDir, bound_local};
        use rustix::net::{SocketAddrUnix, SocketType};

        let harness = Harness::new();
        let mut cx = harness.ctx();
        let dir = LocalDir::new("tcp-full-peer");
        let listen_path = dir.path("l");
        let peer_path = dir.full_path(b'p');
        let listener = bound_local(SocketType::STREAM, &listen_path);
        rustix::net::listen(&listener, 1).expect("listen");
        let peer = bound_local(SocketType::STREAM, &peer_path);
        let listen_addr = SocketAddrUnix::new(listen_path.as_slice()).expect("listen address");
        rustix::net::connect(&peer, &listen_addr).expect("connect");
        let conn = sys::accept(&listener).expect("accept");

        let mut desc = Desc::new(InetProto::Tcp);
        desc.install_socket(conn);
        desc.family = Some(Family::Local);
        desc.state = STATE_CONNECTED;
        // `inet_get_address`: no NUL ends the path, so all 108 bytes are it.
        let reply = [&[REP_OK, 5, 108][..], &peer_path].concat();
        assert_eq!(
            desc.tcp_ctl(&mut cx, req::PEER, &[], &mut None),
            Ok(reply.clone())
        );
        assert_eq!(
            desc.tcp_ctl(&mut cx, req::GETPADDRS, &[0; 4], &mut None),
            Ok(reply)
        );
        let name = [&[REP_OK, 5, listen_path.len() as u8][..], &listen_path].concat();
        assert_eq!(desc.tcp_ctl(&mut cx, req::NAME, &[], &mut None), Ok(name));
        assert!(harness.take_messages(&mut cx).is_empty());
    }

    #[test]
    fn accept_watches_retire_on_timeout_and_close() {
        let harness = Harness::new();
        let mut cx = harness.ctx();
        let dir = crate::port::inet::testing::LocalDir::new("tcp-accept-watch");
        let listener = crate::port::inet::testing::bound_local(
            rustix::net::SocketType::STREAM,
            &dir.path("l"),
        );
        rustix::net::listen(&listener, 4).expect("listen");
        rustix::io::ioctl_fionbio(&listener, true).expect("nonblock");

        let mut desc = Desc::new(InetProto::Tcp);
        desc.install_socket(listener);
        desc.family = Some(crate::port::inet::addr::Family::Local);
        desc.state = STATE_LISTENING;

        // First accept enters STATE_ACCEPTING and installs a watch with count 1.
        assert_eq!(desc.accept(&mut cx, &50u32.to_be_bytes()).len(), 3);
        {
            let m = harness.host.monitors.lock().unwrap();
            assert_eq!(m.by_pid[&CALLER.0][&cx.port.0], 1);
            assert_eq!(m.by_port[&cx.port.0][&CALLER.0], 1);
        }

        // Expiring the single accept retires the watch.
        let past = Instant::now() + Duration::from_secs(1);
        desc.tcp_timeouts(&mut cx, past);
        assert_eq!(
            harness.take_messages(&mut cx),
            ["Caller ! {inet_async,Port,0,{error,timeout}}"]
        );
        {
            let m = harness.host.monitors.lock().unwrap();
            assert!(m.by_pid.is_empty());
            assert!(m.by_port.is_empty());
        }

        // Same caller queuing two accepts ref-counts to 2; expiring one drops to 1
        // while preserving the watch for the caller's remaining accept.
        let other = RawWord::pid(12, 0);
        assert_eq!(desc.accept(&mut cx, &50u32.to_be_bytes()).len(), 3);
        assert_eq!(desc.accept(&mut cx, &u32::MAX.to_be_bytes()).len(), 3);
        cx.caller = other;
        assert_eq!(desc.accept(&mut cx, &u32::MAX.to_be_bytes()).len(), 3);
        {
            let m = harness.host.monitors.lock().unwrap();
            assert_eq!(m.by_pid[&CALLER.0][&cx.port.0], 2);
            assert_eq!(m.by_pid[&other.0][&cx.port.0], 1);
        }
        desc.tcp_timeouts(&mut cx, Instant::now() + Duration::from_secs(1));
        assert_eq!(desc.accepts.len(), 2);
        {
            let m = harness.host.monitors.lock().unwrap();
            assert_eq!(m.by_pid[&CALLER.0][&cx.port.0], 1);
            assert_eq!(m.by_port[&cx.port.0][&CALLER.0], 1);
            assert_eq!(m.by_pid[&other.0][&cx.port.0], 1);
        }

        // Closing the listener notifies all remaining waiters and clears all watches.
        desc.tcp_close_check(&mut cx);
        let msgs = harness.take_messages(&mut cx);
        assert_eq!(
            msgs.iter().filter(|m| m.contains("{error,closed}")).count(),
            2
        );
        let m = harness.host.monitors.lock().unwrap();
        assert!(m.by_pid.is_empty());
        assert!(m.by_port.is_empty());
    }

    #[test]
    fn busy_direct_close_leaves_pending_recv_unanswered_and_cancels_timer() {
        let harness = Harness::new();
        let mut cx = harness.ctx();
        let (mut desc, _peer) = connected();
        let deadline = Instant::now() + Duration::from_millis(50);
        desc.state = STATE_CONNECTED | F_BUSY;
        desc.busy = true;
        desc.timer = Some(deadline);
        desc.send_deadline = Some(deadline);
        desc.op = Some(AsyncOp {
            id: 42,
            caller: CALLER,
            deadline: Some(deadline),
            len: 0,
        });

        desc.tcp_close_check(&mut cx);
        assert!(desc.op.is_some());
        assert!(
            desc.op.unwrap().deadline.is_none(),
            "busy direct CLOSE must cancel the pending recv deadline"
        );
        assert!(desc.timer.is_none());
        assert!(desc.send_deadline.is_none());
        assert!(desc.earliest_deadline().is_none());
        assert!(harness.take_messages(&mut cx).is_empty());

        // Reconnecting before the old deadline must not fire a stale recv timeout.
        desc.state = STATE_CONNECTED;
        desc.busy = false;
        desc.tcp_timeouts(&mut cx, deadline + Duration::from_millis(1));
        assert!(harness.take_messages(&mut cx).is_empty());
    }

    #[test]
    fn deliver_port_http_packet_frames_and_delivers_port_data_tuple() {
        let harness = Harness::new();
        let mut cx = harness.ctx();
        let (mut desc, _peer) = connected();
        desc.opts.htype = PB_HTTP;
        desc.opts.deliver_port = true;
        desc.opts.active = super::super::opts::ActiveMode::True;
        desc.input_cap = desc.opts.bufsz;
        desc.input.unrecv(b"GET / HTTP/1.1\r\n");

        assert_eq!(desc.tcp_deliver(&mut cx), Some(1));
        assert!(desc.http_state, "http_state must advance to header mode");
        assert!(desc.input.is_empty());
        let msgs = harness.take_messages(&mut cx);
        assert_eq!(msgs.len(), 1);
        assert!(msgs[0].starts_with("owner ! {Port,{data,"));
    }

    #[test]
    fn a_send_timeout_below_minus_one_blocks_for_weeks() {
        let harness = Harness::new();
        let mut cx = harness.ctx();
        let (mut desc, _peer) = connected();
        desc.ignored = true;
        desc.opts.high = 1;
        desc.opts.send_timeout = -2;
        desc.tcp_command(&mut cx, &command(b"1"));
        desc.tcp_command(&mut cx, &command(b"2"));
        let deadline = desc.send_deadline.expect("a timer, unlike infinity");
        assert!(deadline > Instant::now() + Duration::from_secs(49 * 24 * 3600));
    }

    /// What is left in the kernel for the next read of `desc`'s socket.
    fn unread(desc: &Desc) -> u64 {
        rustix::io::ioctl_fionread(desc.socket.as_ref().expect("socket")).expect("FIONREAD")
    }

    #[test]
    fn without_read_ahead_the_next_packet_stays_in_the_kernel() {
        let harness = Harness::new();
        for (htype, packet, body) in [
            (pb::FOUR, &b"\0\0\0\x03abc"[..], &b"abc"[..]),
            (pb::ONE, b"\x03abc", b"abc"),
            (PB_TPKT, b"\x03\0\0\x07abc", b"\x03\0\0\x07abc"),
            (PB_LINE, b"abc\n", b"abc\n"),
            // A length or tag of several bytes: the header names its own size.
            (PB_ASN1, b"\x30\x82\0\x03abc", b"\x30\x82\0\x03abc"),
            (PB_ASN1, b"\x3f\x81\x01\x03abc", b"\x3f\x81\x01\x03abc"),
        ] {
            let mut cx = harness.ctx();
            let (mut desc, peer) = connected();
            desc.opts.binary = true;
            desc.opts.htype = htype;
            desc.opts.read_ahead = false;
            // A buffer shorter than the header does not fail the receive.
            desc.opts.bufsz = if htype == PB_LINE { 100 } else { 1 };
            rustix::io::write(&peer, &[packet, packet].concat()).expect("write");
            // A receive that does not wait still takes header and body.
            assert_eq!(desc.recv_request(&mut cx, &[0; 8]).len(), 3);
            let data = crate::port::inet::testing::binary(body);
            assert_eq!(
                harness.take_messages(&mut cx),
                [format!("Caller ! {{inet_async,Port,0,{{ok,{data}}}}}")]
            );
            assert_eq!(unread(&desc), packet.len() as u64, "packet type {htype}");
        }
    }

    /// An ASN.1 tag may be longer than the receive buffer: the buffer grows
    /// with it, up to `packet_size`.
    #[test]
    fn without_read_ahead_a_long_asn1_tag_outgrows_the_buffer() {
        let harness = Harness::new();
        let tag = [&[0x3f][..], &[0x81; 1000], &[0x01]].concat();
        let packet = [&tag[..], b"\x03abc"].concat();
        let start = |psize| {
            let (mut desc, peer) = connected();
            desc.opts.binary = true;
            desc.opts.htype = PB_ASN1;
            desc.opts.read_ahead = false;
            desc.opts.bufsz = 1;
            desc.opts.psize = psize;
            (desc, peer)
        };
        for psize in [0, 2000] {
            let mut cx = harness.ctx();
            let (mut desc, peer) = start(psize);
            // The tag arrives in two parts, and another packet follows.
            rustix::io::write(&peer, &packet[..600]).expect("write");
            assert_eq!(
                desc.recv_request(&mut cx, &[0xff, 0xff, 0xff, 0xff, 0, 0, 0, 0])
                    .len(),
                3
            );
            assert_eq!((desc.input.len(), cx.sends.len()), (600, 0));
            rustix::io::write(&peer, &[&packet[600..], &packet].concat()).expect("write");
            let data = crate::port::inet::testing::binary(&packet);
            assert_eq!(desc.tcp_recv(&mut cx), Some(1));
            assert_eq!(
                harness.take_messages(&mut cx),
                [format!("Caller ! {{inet_async,Port,0,{{ok,{data}}}}}")]
            );
            assert_eq!(unread(&desc), packet.len() as u64);
            assert_eq!(desc.recv_request(&mut cx, &[0; 8]).len(), 3);
            assert_eq!(
                harness.take_messages(&mut cx),
                [format!("Caller ! {{inet_async,Port,1,{{ok,{data}}}}}")]
            );
        }

        let mut cx = harness.ctx();
        let (mut desc, peer) = start(500);
        rustix::io::write(&peer, &packet).expect("write");
        desc.recv_request(&mut cx, &[0; 8]);
        assert_eq!(
            harness.take_messages(&mut cx),
            ["Caller ! {inet_async,Port,0,{error,emsgsize}}"]
        );
    }

    #[test]
    fn a_connect_over_a_queued_operation_answers_that_operation() {
        let harness = Harness::new();
        let mut cx = harness.ctx();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("listen");
        let port = listener.local_addr().expect("addr").port();
        let mut desc = Desc::new(InetProto::Tcp);
        assert_eq!(desc.open(&mut cx, &[1, 1, 1]), ok(&[]));
        // What an accept leaves behind when `FDOPEN` replaces its listener.
        let queued = RawWord::pid(11, 0);
        desc.op = Some(AsyncOp {
            id: 40,
            caller: queued,
            deadline: None,
            len: 0,
        });
        let timer = Some(Instant::now() + Duration::from_secs(60));
        desc.timer = timer;
        let [hi, lo] = port.to_be_bytes();
        let request = [&u32::MAX.to_be_bytes()[..], &[1, hi, lo, 127, 0, 0, 1]].concat();
        assert_eq!(desc.connect(&mut cx, &request).len(), 3);
        assert_eq!(desc.state, STATE_CONNECTING);
        // An infinite connect sets no timer, and stops none.
        assert_eq!(desc.timer, timer);
        listener.accept().expect("accept");
        desc.tcp_inet_output(&mut cx);
        assert_eq!(desc.state, STATE_CONNECTED);
        let messages = std::mem::take(&mut cx.sends);
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0].0, Some(queued));
        assert_eq!(harness.render(&messages[0].1), "{inet_async,Port,40,ok}");
    }
}
