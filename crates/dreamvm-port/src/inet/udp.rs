//! `udp_inet`: datagram connect, receive and send (`packet_inet_ctl`,
//! `packet_inet_command`, `packet_inet_input`).

use std::time::Instant;

use rustix::io::Errno;
use rustix::net::{RecvFlags, SendFlags};

use super::opts::Active;
use super::reactor::Ready;
use super::tcp::split_reply_tag;
use super::{
    AsyncOp, Ctx, Desc, F_ACTIVE, INFINITY, SEL_READ, Term, addr, be32, deadline_after,
    errno_reply, error, ok, req,
};

impl Desc {
    pub(super) fn udp_ctl(&mut self, cx: &mut Ctx<'_>, cmd: u32, data: &[u8]) -> Vec<u8> {
        match cmd {
            req::OPEN => self.open(data),
            req::CLOSE => {
                self.close_socket();
                ok(&[])
            }
            req::CONNECT => self.udp_connect(data),
            req::PACKET_RECV => self.udp_recv_request(cx, data),
            _ => self.inet_ctl(cx, cmd, data),
        }
    }

    /// Connect is synchronous for datagrams; empty data dissolves the association.
    fn udp_connect(&mut self, data: &[u8]) -> Vec<u8> {
        let Some(fd) = self.socket.clone().filter(|_| self.is_open()) else {
            return error("exbadport");
        };
        if data.is_empty() {
            let _ = rustix::net::connect_unspec(fd.as_ref());
            self.state &= !F_ACTIVE;
            self.remote = None;
            return ok(&[]);
        }
        if data.len() < 6 {
            return error("einval");
        }
        let target = match addr::decode(self.socket_family(), &data[4..]) {
            Ok((a, _)) => a,
            Err(e) => return error(e),
        };
        if self.state & F_ACTIVE != 0 {
            let _ = rustix::net::connect_unspec(fd.as_ref());
        }
        match rustix::net::connect(fd.as_ref(), &target) {
            Ok(()) => {
                self.state |= F_ACTIVE;
                self.remote = Some(target);
                ok(&[])
            }
            Err(e) => {
                let _ = rustix::net::connect_unspec(fd.as_ref());
                self.state &= !F_ACTIVE;
                self.remote = None;
                errno_reply(e)
            }
        }
    }

    fn udp_recv_request(&mut self, cx: &mut Ctx<'_>, data: &[u8]) -> Vec<u8> {
        if !self.is_open() {
            return error("exbadport");
        }
        if self.opts.active != Active::Passive || data.len() != 8 {
            return error("einval");
        }
        let Some(tmo) = be32(data) else {
            return error("einval");
        };
        let id = self.next_id();
        if self.op.is_some() {
            return error("ealready");
        }
        self.op = Some(AsyncOp {
            id,
            caller: cx.caller,
            deadline: None,
            len: 0,
        });
        // The driver arms its port timer whenever this pass delivered nothing,
        // including when it delivered an error.
        if self.udp_input(cx) == 0 && tmo != INFINITY {
            self.timer = deadline_after(tmo);
        }
        ok(&id.to_be_bytes())
    }

    /// Readiness on any descriptor the port selected; input is read from the
    /// current socket.
    pub(super) fn udp_event(&mut self, cx: &mut Ctx<'_>, ready: Ready, now: Instant) {
        if ready.readable {
            self.udp_input(cx);
        }
        if self.timer.is_some_and(|t| t <= now) {
            // `packet_inet_timeout`.
            self.timer = None;
            self.sock_select(SEL_READ, false);
            if let Some(op) = self.op.take() {
                cx.async_error(op, cx.atoms().timeout);
            }
        }
    }

    /// Sends one datagram: `<<Tag, Address, AncLen:32, Anc, Data>>`.
    pub(super) fn udp_command(&mut self, cx: &mut Ctx<'_>, data: &[u8]) {
        let Some((caller, rest)) = split_reply_tag(cx, data) else {
            cx.fail_port(cx.atom("einval"));
            return;
        };
        let einval = cx.atom("einval");
        let (Some(fd), true) = (self.socket.clone(), self.is_open()) else {
            cx.inet_reply_error(caller, einval);
            return;
        };
        let (target, used) = match addr::decode(self.socket_family(), rest) {
            Ok(found) => found,
            Err(e) => {
                cx.inet_reply_error(caller, cx.atom(e));
                return;
            }
        };
        let rest = &rest[used.min(rest.len())..];
        let Some(anc_len) = be32(rest).map(|n| n as usize) else {
            cx.inet_reply_error(caller, einval);
            return;
        };
        let Some((anc, payload)) = rest[4..].split_at_checked(anc_len) else {
            cx.inet_reply_error(caller, einval);
            return;
        };
        if !anc.is_empty() {
            // Ancillary send data (`tos`, `ttl`, `tclass` cmsgs) has no safe
            // `sendmsg` encoding here yet.
            cx.inet_reply_error(caller, cx.atom("enotsup"));
            return;
        }
        self.stats.output(payload.len());
        let sent = if self.state & F_ACTIVE != 0 {
            rustix::net::send(fd.as_ref(), payload, SendFlags::empty())
        } else {
            rustix::net::sendto(fd.as_ref(), payload, SendFlags::empty(), &target)
        };
        match sent {
            Ok(_) => cx.inet_reply_ok(caller),
            Err(e) => {
                let reason = cx.errno_atom(e);
                cx.inet_reply_error(caller, reason);
            }
        }
    }

    /// `packet_inet_input`: reads up to `read_packets` datagrams while active, or one
    /// for a pending receive. Returns how many were delivered.
    fn udp_input(&mut self, cx: &mut Ctx<'_>) -> usize {
        let Some(fd) = self.socket.clone() else {
            return 0;
        };
        let mut count = 0;
        for _ in 0..self.opts.read_packets.max(1) {
            let mut buf = vec![0u8; self.opts.bufsz];
            let received = if self.state & F_ACTIVE != 0 {
                rustix::net::recv(fd.as_ref(), &mut buf, RecvFlags::empty())
                    .map(|(n, _)| (n, self.remote.clone()))
            } else {
                rustix::net::recvfrom(fd.as_ref(), &mut buf, RecvFlags::empty())
                    .map(|(n, _, from)| (n, from))
            };
            let (n, from) = match received {
                Ok(got) => got,
                Err(Errno::AGAIN | Errno::INTR) => {
                    if self.opts.active == Active::Passive {
                        self.sock_select(SEL_READ, true);
                    }
                    return count;
                }
                Err(e) => {
                    let reason = cx.errno_atom(e);
                    if self.opts.active == Active::Passive {
                        if let Some(op) = self.op.take() {
                            cx.async_error(op, reason);
                        }
                        self.timer = None;
                        self.sock_select(SEL_READ, false);
                    } else {
                        cx.tagged(cx.atoms().udp_error, vec![Term::Atom(reason)]);
                    }
                    return count;
                }
            };
            buf.truncate(n);
            self.stats.input(n);
            let mut addr_bytes = Vec::new();
            if let Some(from) = &from {
                let _ = addr::encode(from, &mut addr_bytes);
            }
            if addr_bytes.is_empty() {
                addr_bytes.push(0);
            }
            self.deliver_datagram(cx, from.as_ref(), &addr_bytes, &buf);
            count += 1;
            if self.opts.active == Active::Passive {
                self.timer = None;
                self.sock_select(SEL_READ, false);
                return count;
            }
        }
        count
    }

    fn deliver_datagram(
        &mut self,
        cx: &mut Ctx<'_>,
        from: Option<&rustix::net::SocketAddrAny>,
        addr_bytes: &[u8],
        payload: &[u8],
    ) {
        if self.opts.active == Active::Passive {
            let Some(op) = self.op.take() else {
                return;
            };
            let hsz = self.opts.hsz as usize;
            let mut head = addr_bytes.to_vec();
            let data = if !self.opts.binary || hsz > payload.len() {
                head.extend_from_slice(payload);
                Term::string(&head)
            } else {
                head.extend_from_slice(&payload[..hsz]);
                Term::Bytes(head, Box::new(Term::Bin(payload[hsz..].to_vec())))
            };
            cx.async_ok(op, data);
            return;
        }
        if self.opts.deliver_term {
            let (ip, port) = from
                .and_then(|a| addr::terms(a, cx.atoms().local))
                .unwrap_or_else(|| {
                    let unspec = cx.atom("unspec");
                    (
                        Term::Tuple(vec![Term::Atom(unspec), Term::Bin(Vec::new())]),
                        Term::Int(0),
                    )
                });
            let data = self.data_term(payload);
            cx.tagged(cx.atoms().udp, vec![ip, port, data]);
        } else {
            let mut bytes = addr_bytes.to_vec();
            bytes.extend_from_slice(payload);
            self.port_data(cx, &bytes);
        }
        self.check_active_to_passive(cx);
    }
}
