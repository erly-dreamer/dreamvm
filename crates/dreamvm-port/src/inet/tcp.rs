//! `tcp_inet`: connect, listen, accept, receive with packet framing, the output
//! queue with its watermarks, and `sendfile` (`tcp_inet_ctl`, `tcp_inet_commandv`,
//! `tcp_inet_input`, `tcp_inet_output`, `tcp_inet_sendfile`).

use std::os::fd::OwnedFd;
use std::sync::Arc;
use std::time::Instant;

use dreamvm_bif_erlang::decode_packet::{Options, PacketType, PacketValue, parse_packet};
use dreamvm_core_actor::io_port_driver::PortConfig;
use dreamvm_core_word::RawWord;
use rustix::io::Errno;
use rustix::net::{RecvFlags, SendFlags, Shutdown, SocketFlags};

use super::opts::{SetTail, pb};
use super::{
    AsyncOp, Caller, Ctx, Desc, F_ACC, F_BUSY, F_CON, F_MULTI_CLIENT, InetProto, SEL_READ,
    SEL_WRITE, STATE_ACCEPTING, STATE_CLOSED, STATE_CONNECTED, STATE_CONNECTING, STATE_LISTENING,
    STATE_MULTI_ACCEPTING, STATE_OPEN, Term, addr, be32, deadline_after, errno_reply, error, ok,
    req,
};
use crate::inet::reactor::Ready;

/// `TCP_MAX_PACKET_SIZE`.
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

/// One framed packet at the head of the input buffer.
struct Packet {
    /// Bytes it occupies, header included.
    len: usize,
    /// The bytes delivered as data (`packet_get_body`).
    body: Vec<u8>,
    /// The parsed term for `http*` and `ssl_tls` packets.
    parsed: Option<Term>,
}

/// `SENDFILE_CHUNK_SIZE`: the most one `sendfile(2)` call is asked to send.
const SENDFILE_CHUNK: u64 = (1 << 30) - 1;

/// `desc->sendfile`: a file the port sends from a descriptor it was handed.
pub(super) struct Sendfile {
    /// The port's own duplicate of the descriptor; dropping it closes it.
    file: OwnedFd,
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
    pub(super) fn tcp_ctl(&mut self, cx: &mut Ctx<'_>, cmd: u32, data: &[u8]) -> Vec<u8> {
        match cmd {
            req::OPEN => self.open(data),
            req::CLOSE => {
                self.tcp_close_check(cx);
                self.tcp_desc_close();
                ok(&[])
            }
            req::LISTEN => self.listen(data),
            req::CONNECT => self.connect(cx, data),
            req::ACCEPT => self.accept(cx, data),
            req::TCP_RECV => self.recv_request(cx, data),
            req::TCP_UNRECV => {
                if !self.is_connected() {
                    return error("enotconn");
                }
                let mut input = data.to_vec();
                input.append(&mut self.input);
                self.input = input;
                if self.opts.is_active() {
                    self.tcp_deliver(cx);
                }
                ok(&[])
            }
            req::TCP_SHUTDOWN => self.shutdown(cx, data),
            req::TCP_SENDFILE => self.sendfile_request(cx, data),
            _ => self.inet_ctl(cx, cmd, data),
        }
    }

    fn listen(&mut self, data: &[u8]) -> Vec<u8> {
        if self.state == STATE_CLOSED || !self.is_open() {
            return error("exbadport");
        }
        let [hi, lo] = *data else {
            return error("einval");
        };
        let Some(fd) = &self.socket else {
            return error("exbadport");
        };
        match rustix::net::listen(fd.as_ref(), i32::from(u16::from_be_bytes([hi, lo]))) {
            Ok(()) => {
                self.state = STATE_LISTENING;
                ok(&[])
            }
            Err(e) => errno_reply(e),
        }
    }

    fn connect(&mut self, cx: &Ctx<'_>, data: &[u8]) -> Vec<u8> {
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
        let target = match addr::decode(self.socket_family(), &data[4..]) {
            Ok((a, _)) => a,
            Err(e) => return error(e),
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
                self.op = Some(AsyncOp {
                    id,
                    caller: cx.caller,
                    deadline: None,
                    len: 0,
                });
                self.timer = deadline_after(tmo);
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
            match rustix::net::accept_with(
                fd.as_ref(),
                SocketFlags::NONBLOCK | SocketFlags::CLOEXEC,
            ) {
                Ok(conn) => {
                    let id = self.next_id();
                    let op = AsyncOp {
                        id,
                        caller,
                        deadline: None,
                        len: 0,
                    };
                    match self.spawn_accepted(cx, conn, caller) {
                        Some(port) => cx.async_ok(op, Term::Word(port)),
                        None => return error("system_limit"),
                    }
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
            let id = self.queue_accept(caller, tmo);
            cx.monitor(caller);
            self.state = STATE_MULTI_ACCEPTING;
            ok(&id.to_be_bytes())
        }
    }

    fn queue_accept(&mut self, caller: RawWord, tmo: u32) -> u16 {
        let id = self.next_id();
        self.accepts.push_back(AsyncOp {
            id,
            caller,
            deadline: deadline_after(tmo),
            len: 0,
        });
        id
    }

    /// Opens the port for an accepted connection, owned by and linked to `owner`
    /// (`tcp_inet_copy`). Accepted sockets start passive.
    fn spawn_accepted(&self, cx: &Ctx<'_>, conn: OwnedFd, owner: RawWord) -> Option<RawWord> {
        let mut desc = Desc::new(InetProto::Tcp);
        desc.socket = Some(Arc::new(conn));
        desc.family = self.family;
        desc.state = STATE_CONNECTED;
        desc.opts = self.opts.inherited();
        let home = owner.as_pid().map_or(0, |(home, _, _)| home);
        // Accepted ports are not opened with `binary` port I/O.
        cx.host
            .open_desc(desc, home, owner, false, PortConfig::default())
            .ok()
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
        let delivered = if self.ignored.is_some() {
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
                match self.ignored.as_mut() {
                    Some(ignored) => ignored.read = true,
                    None => self.sock_select(SEL_READ, true),
                }
            }
        }
        ok(&id.to_be_bytes())
    }

    fn shutdown(&mut self, cx: &mut Ctx<'_>, data: &[u8]) -> Vec<u8> {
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
        let _ = cx;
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

    /// `TCP_REQ_SENDFILE`: `<<Fd:32/native, Offset:64, Length:64>>`, with `Fd` a
    /// descriptor of this OS process. The port sends from its own duplicate and
    /// reports to the connected process with `{sendfile, S, Result}`.
    fn sendfile_request(&mut self, cx: &mut Ctx<'_>, data: &[u8]) -> Vec<u8> {
        let request = data.split_first_chunk::<4>().and_then(|(fd, rest)| {
            let (offset, length) = rest.split_first_chunk::<8>()?;
            let length: &[u8; 8] = length.try_into().ok()?;
            Some((
                i32::from_ne_bytes(*fd),
                u64::from_be_bytes(*offset),
                u64::from_be_bytes(*length),
            ))
        });
        let Some((raw, offset, length)) = request else {
            return error("einval");
        };
        if !self.is_connected() {
            return error("enotconn");
        }
        if self.sendfile.is_some() {
            return error("einval");
        }
        let file = match cx.host.dup_own_fd(raw) {
            Ok(file) => file,
            Err(e) => return errno_reply(e),
        };
        self.sendfile = Some(Sendfile {
            file,
            ioq_skip: self.output_len,
            offset,
            length,
            sent: 0,
        });
        if self.tcp_sendfile(cx) && self.sendfile.is_some() {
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
                if self.tcp_recv(cx).is_some() && self.opts.is_active() {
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
                let (gone, kept) = std::mem::take(&mut self.accepts)
                    .into_iter()
                    .partition(|op| expired(op.deadline));
                self.accepts = kept;
                for op in gone {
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
            while let Some(op) = self.op.or_else(|| self.accepts.front().copied()) {
                let flags = SocketFlags::NONBLOCK | SocketFlags::CLOEXEC;
                let result = match rustix::net::accept_with(fd.as_ref(), flags) {
                    Err(Errno::AGAIN | Errno::INTR) => break,
                    result => result,
                };
                if self.op.take().is_some() {
                    self.timer = None;
                } else {
                    self.accepts.pop_front();
                }
                match result {
                    Ok(conn) => match self.spawn_accepted(cx, conn, op.caller) {
                        Some(port) => cx.async_ok(op, Term::Word(port)),
                        None => cx.async_error(op, cx.atom("system_limit")),
                    },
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

    /// `tcp_recv`: reads once if the buffer holds no complete packet, then delivers.
    /// Returns the number of packets delivered, `None` when the read or a packet
    /// failed (OTP's `-1`).
    fn tcp_recv(&mut self, cx: &mut Ctx<'_>) -> Option<usize> {
        let delivered = self.tcp_deliver(cx)?;
        if delivered > 0 || !self.is_connected() || !self.wants_input() || self.ignored.is_some() {
            return Some(delivered);
        }
        let Some(fd) = self.socket.clone() else {
            return Some(0);
        };
        let want = self.read_size();
        let start = self.input.len();
        self.input.resize(start + want, 0);
        let result = rustix::net::recv(fd.as_ref(), &mut self.input[start..], RecvFlags::empty());
        match result {
            Ok((0, _)) => {
                self.input.truncate(start);
                self.recv_closed(cx);
                None
            }
            Ok((n, _)) => {
                self.input.truncate(start + n);
                self.tcp_deliver(cx)
            }
            Err(e) => {
                self.input.truncate(start);
                match e {
                    Errno::AGAIN | Errno::INTR => Some(0),
                    Errno::CONNRESET if !self.opts.show_econnreset => {
                        self.recv_closed(cx);
                        None
                    }
                    e => {
                        self.recv_error(cx, e);
                        None
                    }
                }
            }
        }
    }

    /// Whether anyone takes delivered packets now.
    fn wants_input(&self) -> bool {
        self.opts.is_active() || self.op.is_some()
    }

    fn read_size(&self) -> usize {
        let request = self.op.map_or(0, |op| op.len);
        let missing = request.saturating_sub(self.input.len());
        self.opts.bufsz.max(missing).max(1)
    }

    /// `tcp_deliver`: delivers complete packets, one at a time while passive.
    /// `None` when a packet is malformed.
    fn tcp_deliver(&mut self, cx: &mut Ctx<'_>) -> Option<usize> {
        let mut count = 0;
        while self.wants_input() {
            let request = if !self.opts.is_active() {
                self.op.map_or(0, |op| op.len)
            } else {
                0
            };
            let packet = match self.next_packet(cx, request) {
                Ok(Some(packet)) => packet,
                Ok(None) => break,
                Err(()) => {
                    self.recv_error(cx, Errno::MSGSIZE);
                    return None;
                }
            };
            self.input.drain(..packet.len);
            self.stats.input(packet.len);
            self.reply_data(cx, packet);
            count += 1;
            if !self.opts.is_active() {
                self.sock_select(SEL_READ, false);
                break;
            }
        }
        Some(count)
    }

    /// The packet at the head of the buffer, `None` if it is incomplete.
    fn next_packet(&mut self, cx: &Ctx<'_>, request: usize) -> Result<Option<Packet>, ()> {
        if self.input.is_empty() {
            return Ok(None);
        }
        let htype = self.opts.htype;
        if request > 0 || htype == pb::RAW {
            let len = if request > 0 {
                request
            } else {
                self.input.len()
            };
            if self.input.len() < len {
                return Ok(None);
            }
            let body = self.input[..len].to_vec();
            return Ok(Some(Packet {
                len,
                body,
                parsed: None,
            }));
        }
        let ptype = match (htype, self.http_state) {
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
            _ => return Err(()),
        };
        let opts = Options {
            packet_size: (self.opts.psize != 0).then_some(self.opts.psize as usize),
            line_length: (htype == PB_LINE).then_some(self.opts.bufsz),
            delimiter: self.opts.delimiter,
        };
        let input = &self.input;
        let PacketValue::Tuple(parts) = parse_packet(ptype, input, &opts) else {
            return Err(());
        };
        let mut parts = parts.into_iter();
        let tag = parts.next();
        let is = |v: &Option<PacketValue>, name: &str| matches!(v, Some(PacketValue::Atom(a)) if a.as_str() == name);
        if is(&tag, "more") {
            let cap = self.opts.bufsz.max(self.opts.psize as usize);
            let unknown = !matches!(parts.next(), Some(PacketValue::Integer(_)));
            return if unknown && self.input.len() >= cap {
                Err(())
            } else {
                Ok(None)
            };
        }
        if !is(&tag, "ok") {
            return Err(());
        }
        let (Some(value), Some(rest)) = (parts.next(), parts.next()) else {
            return Err(());
        };
        let rest_len = match rest {
            PacketValue::InputRange { len, .. } => len,
            PacketValue::Binary(b) => b.len(),
            _ => return Err(()),
        };
        let len = input.len() - rest_len;
        let head = &input[..len];
        let body = match htype {
            pb::ONE => head[1..].to_vec(),
            pb::TWO => head[2..].to_vec(),
            pb::FOUR => head[4..].to_vec(),
            PB_FCGI => head[..len - usize::from(head[6])].to_vec(),
            _ => head.to_vec(),
        };
        let parsed = match htype {
            PB_HTTP | PB_HTTPH | PB_HTTP_BIN | PB_HTTPH_BIN | PB_SSL_TLS => {
                Some(packet_term(cx, input, value))
            }
            _ => None,
        };
        if let Some(Term::Tuple(items)) = &parsed
            && matches!(items.first(), Some(Term::Atom(a)) if *a == cx.atom("http_request") || *a == cx.atom("http_response"))
        {
            self.http_state = true;
        }
        if parsed == Some(Term::Atom(cx.atom("http_eoh"))) {
            self.http_state = false;
        }
        Ok(Some(Packet { len, body, parsed }))
    }

    /// `tcp_reply_data`: one packet to the owner or the receive caller.
    fn reply_data(&mut self, cx: &mut Ctx<'_>, packet: Packet) {
        if self.opts.deliver_port() {
            self.port_data(cx, &packet.body);
        } else if let Some(parsed) = packet.parsed {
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
                let data = self.data_term(&packet.body);
                cx.async_ok(op, data);
            }
            return;
        } else {
            let data = self.data_term(&packet.body);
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
            let reason = if self.close.delayed_close_send && self.close.delayed_econnreset {
                "econnreset"
            } else if self.close.delayed_close_send {
                self.close.delayed_close_send = false;
                "closed"
            } else {
                "enotconn"
            };
            cx.inet_reply_error(caller, cx.atom(reason));
            return;
        }
        self.caller = Some(caller.clone());
        if self.close.pending_shutdown.is_some() {
            self.send_error(cx, Errno::PIPE);
            return;
        }
        match self.tcp_sendv(cx, payload) {
            Sent::Ok => {
                self.caller = None;
                cx.inet_reply_ok(caller);
            }
            Sent::Blocked => {}
            Sent::Replied => self.caller = None,
        }
    }

    fn tcp_sendv(&mut self, cx: &mut Ctx<'_>, payload: &[u8]) -> Sent {
        let len = payload.len();
        let header: Vec<u8> = match self.opts.htype {
            pb::ONE => vec![len as u8],
            pb::TWO => (len as u16).to_be_bytes().to_vec(),
            pb::FOUR => (len as u32).to_be_bytes().to_vec(),
            _ => Vec::new(),
        };
        self.stats.output(len + header.len());
        let mut bytes = header;
        bytes.extend_from_slice(payload);
        if self.output_len > 0 || self.sendfile.is_some() {
            self.enqueue(bytes);
            if self.output_len >= self.opts.high {
                if self.opts.send_timeout == Some(0) {
                    if let Some(caller) = self.caller.clone() {
                        cx.inet_reply_error(caller, cx.atoms().timeout);
                    }
                    return Sent::Replied;
                }
                self.busy = true;
                self.state |= F_BUSY;
                self.send_deadline = self.opts.send_timeout.and_then(deadline_after);
                return Sent::Blocked;
            }
            return Sent::Ok;
        }
        if bytes.is_empty() {
            return Sent::Ok;
        }
        if let Some(ignored) = self.ignored.as_mut() {
            ignored.write = true;
            self.enqueue(bytes);
            return Sent::Ok;
        }
        // OTP writes delayed output from a zero timer; selecting for writing
        // sends it as soon.
        if self.opts.delay_send {
            self.enqueue(bytes);
            self.sock_select(SEL_WRITE, true);
            return Sent::Ok;
        }
        let Some(fd) = self.socket.clone() else {
            return Sent::Ok;
        };
        match rustix::net::send(fd.as_ref(), &bytes, SendFlags::NOSIGNAL) {
            Ok(n) if n == bytes.len() => Sent::Ok,
            Ok(n) => {
                bytes.drain(..n);
                self.enqueue(bytes);
                self.sock_select(SEL_WRITE, true);
                Sent::Ok
            }
            Err(Errno::AGAIN | Errno::INTR) => {
                self.enqueue(bytes);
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
            let sent = rustix::net::send(
                fd.as_ref(),
                &front[self.output_offset..],
                SendFlags::NOSIGNAL,
            );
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
            match rustix::net::send(fd, &chunk[..len], SendFlags::NOSIGNAL) {
                Ok(n) => {
                    transfer.ioq_skip -= n;
                    self.dequeue(n);
                }
                Err(Errno::INTR) => {}
                Err(Errno::AGAIN) => return Ok(()),
                Err(e) => return Err(e),
            }
        }
        while transfer.length > 0 {
            let count = transfer.length.min(SENDFILE_CHUNK) as usize;
            let mut offset = transfer.offset;
            match rustix::fs::sendfile(fd, &transfer.file, Some(&mut offset), count) {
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

    fn unbusy(&mut self, cx: &mut Ctx<'_>) {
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
        if self.opts.send_timeout_close != 0 {
            if self.opts.is_active() {
                self.tcp_closed_message(cx);
                if self.opts.exit_on_close() {
                    cx.exit_port(cx.atoms().normal);
                    return;
                }
            }
            self.tcp_desc_close();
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
    /// unanswered.
    pub(super) fn tcp_close_check(&mut self, cx: &mut Ctx<'_>) {
        let closed = cx.atoms().closed;
        if self.state & F_ACC != 0 {
            self.sock_select(SEL_READ, false);
            self.state = STATE_LISTENING;
            for op in std::mem::take(&mut self.accepts) {
                cx.async_error(op, closed);
            }
        } else if !matches!(self.state, STATE_CONNECTING | STATE_CONNECTED) {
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
fn sendfile_aborted(cx: &mut Ctx<'_>, err: Errno) {
    let reason = match err {
        Errno::CONNRESET | Errno::NOTCONN | Errno::PIPE => cx.atoms().closed,
        err => cx.errno_atom(err),
    };
    let status = cx.error_term(reason);
    cx.tagged(cx.atom("sendfile"), vec![status]);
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
            tag: super::term::decode_tag(
                tag,
                &cx.host.atom_table,
                cx.host.trap.dir.local_node_atom(),
            ),
        },
        payload,
    ))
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
