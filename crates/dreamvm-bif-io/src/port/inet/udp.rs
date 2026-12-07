//! `udp_inet`: datagram connect, receive and send (`packet_inet_ctl`,
//! `packet_inet_command`, `packet_inet_input`).

use std::time::Instant;

use rustix::io::Errno;
use rustix::net::{RecvFlags, SendFlags};

use super::opts;
use super::reactor::Ready;
use super::tcp::split_reply_tag;
use super::{
    AsyncOp, Ctx, Desc, F_ACTIVE, INFINITY, SEL_READ, Term, addr, be32, deadline_after,
    errno_reply, error, ok, req,
};
use crate::net::current_core_socket_registry;

impl Desc {
    pub(super) fn udp_ctl(
        &mut self,
        cx: &mut Ctx<'_>,
        cmd: u32,
        data: &[u8],
    ) -> Result<Vec<u8>, u32> {
        let out = match cmd {
            req::OPEN => self.open(cx, data),
            req::CLOSE => {
                self.close_socket();
                ok(&[])
            }
            req::CONNECT => self.udp_connect(cx, data),
            req::PACKET_RECV => self.udp_recv_request(cx, data),
            _ => return self.inet_ctl(cx, cmd, data),
        };
        Ok(out)
    }

    /// Connect is synchronous for datagrams; empty data dissolves the association.
    fn udp_connect(&mut self, cx: &mut Ctx<'_>, data: &[u8]) -> Vec<u8> {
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
        let ip_sock = match &target {
            addr::Addr::Ip(sa) => Some(*sa),
            addr::Addr::Local(_) => None,
        };
        if !cx.permit(current_core_socket_registry().net_egress_verdict("connect", ip_sock)) {
            return error("eacces");
        }
        let Some(os_target) = target.os() else {
            return error("einval");
        };
        if self.state & F_ACTIVE != 0 {
            let _ = rustix::net::connect_unspec(fd.as_ref());
        }
        match rustix::net::connect(fd.as_ref(), &os_target) {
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
        if self.opts.is_active() || data.len() != 8 {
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
        let connected = self.state & F_ACTIVE != 0;
        if !connected {
            let ip_sock = match &target {
                addr::Addr::Ip(sa) => Some(*sa),
                addr::Addr::Local(_) => None,
            };
            if !cx.permit(current_core_socket_registry().net_egress_verdict("sendto", ip_sock)) {
                cx.inet_reply_error(caller, cx.atom("eacces"));
                return;
            }
        }
        let sent = if anc.is_empty() {
            self.stats.output(payload.len());
            if connected {
                rustix::net::send(fd.as_ref(), payload, SendFlags::empty())
            } else if let Some(target) = target.os() {
                rustix::net::sendto(fd.as_ref(), payload, SendFlags::empty(), &target)
            } else {
                Err(Errno::INVAL)
            }
        } else {
            // `compile_ancillary_data`: the data goes out with `sendmsg`.
            let dest = match target {
                addr::Addr::Ip(dest) => Some(dest),
                addr::Addr::Local(_) => None,
            };
            let (Some(controls), true) = (send_controls(anc), connected || dest.is_some()) else {
                cx.inet_reply_error(caller, einval);
                return;
            };
            self.stats.output(payload.len());
            let dest = if connected { None } else { dest };
            crate::net::send_datagram_with_controls(fd.as_ref(), payload, dest, &controls)
                .map_err(|e| Errno::from_io_error(&e).unwrap_or(Errno::IO))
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
            // Ancillary data comes with `recvmsg`, which the driver asks for
            // only when the option wants it and the socket is not connected.
            // The source address is read as the kernel wrote it.
            let received = if self.state & F_ACTIVE != 0 {
                rustix::net::recv(fd.as_ref(), &mut buf, RecvFlags::empty())
                    .map(|(n, _)| (n, self.remote.clone(), None))
            } else {
                let wants_controls = self.opts.recv_cmsgflags != 0;
                let capacity = if wants_controls { ANC_BUFF_SIZE } else { 0 };
                crate::net::recv_datagram_with_controls(fd.as_ref(), &mut buf, capacity)
                    .map(|d| {
                        let anc = wants_controls.then(|| ancillary_terms(cx, &d.controls));
                        (d.len, addr::from_sockaddr(&d.source), anc)
                    })
                    .map_err(|e| Errno::from_io_error(&e).unwrap_or(Errno::IO))
            };
            let (n, from, anc) = match received {
                Ok(got) => got,
                Err(Errno::AGAIN | Errno::INTR) => {
                    if !self.opts.is_active() {
                        self.sock_select(SEL_READ, true);
                    }
                    return count;
                }
                Err(e) => {
                    if !self.opts.is_active() {
                        self.udp_recv_failed(cx, e);
                    } else {
                        let reason = cx.errno_atom(e);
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
            self.deliver_datagram(cx, from.as_ref(), &addr_bytes, &buf, anc);
            count += 1;
            if !self.opts.is_active() {
                self.timer = None;
                self.sock_select(SEL_READ, false);
                return count;
            }
        }
        count
    }

    /// A passive receive ends with `err`.
    pub(super) fn udp_recv_failed(&mut self, cx: &mut Ctx<'_>, err: Errno) {
        if let Some(op) = self.op.take() {
            let reason = cx.errno_atom(err);
            cx.async_error(op, reason);
        }
        self.timer = None;
        self.sock_select(SEL_READ, false);
    }

    fn deliver_datagram(
        &mut self,
        cx: &mut Ctx<'_>,
        from: Option<&addr::Addr>,
        addr_bytes: &[u8],
        payload: &[u8],
        anc: Option<Term>,
    ) {
        if !self.opts.is_active() {
            let Some(op) = self.op.take() else {
                return;
            };
            let hsz = self.opts.hsz as usize;
            let mut head = addr_bytes.to_vec();
            let data = if !self.opts.binary() || hsz > payload.len() {
                head.extend_from_slice(payload);
                Term::string(&head)
            } else {
                head.extend_from_slice(&payload[..hsz]);
                Term::Bytes(head, Box::new(Term::Bin(payload[hsz..].to_vec())))
            };
            // `{[F | AddrData], AncData}` when ancillary data was asked for.
            let data = match anc {
                Some(anc) => Term::Tuple(vec![data, anc]),
                None => data,
            };
            cx.async_ok(op, data);
            return;
        }
        if !self.opts.deliver_port() {
            let (ip, port) = from
                .map(|a| addr::terms(a, cx.atoms().local))
                .unwrap_or_else(|| {
                    let unspec = cx.atom("unspec");
                    (
                        Term::Tuple(vec![Term::Atom(unspec), Term::Bin(Vec::new())]),
                        Term::Int(0),
                    )
                });
            let data = self.data_term(payload);
            let fields = match anc {
                Some(anc) => vec![ip, port, anc, data],
                None => vec![ip, port, data],
            };
            cx.tagged(cx.atoms().udp, fields);
        } else {
            let mut bytes = addr_bytes.to_vec();
            bytes.extend_from_slice(payload);
            self.port_data(cx, &bytes);
        }
        self.check_active_to_passive(cx);
    }
}

/// `ANC_BUFF_SIZE`: room for received ancillary data.
const ANC_BUFF_SIZE: usize = 1024;

/// `udp_parse_ancillary_data`: `[{tos | tclass | ttl, N}]` from the controls the
/// driver knows; others are skipped. The value is read at its own width.
fn ancillary_terms(cx: &Ctx<'_>, controls: &[(i32, i32, Vec<u8>)]) -> Term {
    let items = controls
        .iter()
        .filter_map(|(level, kind, data)| {
            let name = match (*level, *kind) {
                (libc::IPPROTO_IP, libc::IP_TOS | libc::IP_RECVTOS) => "tos",
                (libc::IPPROTO_IPV6, libc::IPV6_TCLASS | libc::IPV6_RECVTCLASS) => "tclass",
                (libc::IPPROTO_IP, libc::IP_TTL | libc::IP_RECVTTL) => "ttl",
                _ => return None,
            };
            let value = match data.len() {
                1 => u64::from(data[0]),
                2 => u64::from(u16::from_ne_bytes([data[0], data[1]])),
                4 => u64::from(u32::from_ne_bytes(data[..4].try_into().ok()?)),
                8 => u64::from_ne_bytes(data[..8].try_into().ok()?),
                _ => 0,
            };
            Some(Term::Tuple(vec![
                Term::Atom(cx.atom(name)),
                Term::Uint(value),
            ]))
        })
        .collect();
    Term::List(items, Box::new(Term::Nil))
}

/// `compile_ancillary_data`: `<<Opt:8, Value:32>>` items as `(level, type, value)`
/// controls, `None` for an unknown option or a short item.
fn send_controls(mut anc: &[u8]) -> Option<Vec<(i32, i32, i32)>> {
    let mut controls = Vec::new();
    while let Some((&opt, rest)) = anc.split_first() {
        let (value, rest) = rest.split_first_chunk::<4>()?;
        let (level, kind) = match opt {
            opts::TOS => (libc::IPPROTO_IP, libc::IP_TOS),
            opts::TTL => (libc::IPPROTO_IP, libc::IP_TTL),
            opts::TCLASS => (libc::IPPROTO_IPV6, libc::IPV6_TCLASS),
            _ => return None,
        };
        controls.push((level, kind, i32::from_be_bytes(*value)));
        anc = rest;
    }
    Some(controls)
}

#[cfg(test)]
mod tests {
    use rustix::net::{SocketAddrUnix, SocketType};

    use super::*;
    use crate::port::inet::opts::ActiveMode;
    use crate::port::inet::testing::{Harness, LocalDir, binary, bound_local};
    use crate::port::inet::{InetProto, REP_OK};

    #[test]
    fn a_source_path_that_fills_sun_path_is_reported_whole() {
        let harness = Harness::new();
        let mut cx = harness.ctx();
        let dir = LocalDir::new("udp-full-source");
        let ours = dir.path("u");
        let source = dir.full_path(b's');
        let mut desc = Desc::new(InetProto::Udp);
        assert_eq!(
            desc.udp_ctl(&mut cx, req::OPEN, &[5, 2, 0]),
            Ok(vec![REP_OK])
        );
        let bind = [&[5, ours.len() as u8][..], &ours].concat();
        assert_eq!(
            desc.udp_ctl(&mut cx, req::BIND, &bind),
            Ok(vec![REP_OK, 0, 0])
        );
        let peer = bound_local(SocketType::DGRAM, &source);
        let ours = SocketAddrUnix::new(ours.as_slice()).expect("our address");
        let send = || {
            rustix::net::sendto(&peer, b"hi", SendFlags::empty(), &ours).expect("sendto");
        };

        // A passive receive replies with the address as the driver encodes it.
        send();
        let request = desc
            .udp_ctl(&mut cx, req::PACKET_RECV, &[0, 0, 0x03, 0xe8, 0, 0, 0, 0])
            .unwrap();
        assert_eq!(request, [REP_OK, 0, 0]);
        let head: Vec<String> = [&[5, 108][..], &source, b"hi"]
            .concat()
            .iter()
            .map(u8::to_string)
            .collect();
        assert_eq!(
            harness.take_messages(&mut cx),
            [format!(
                "Caller ! {{inet_async,Port,0,{{ok,[{}]}}}}",
                head.join(",")
            )]
        );

        // Active delivery names it `{local, Path}`, read with or without
        // ancillary data.
        let local = format!("{{local,{}}}", binary(&source));
        for recv_cmsgflags in [0, 1] {
            send();
            desc.opts.active = ActiveMode::Once;
            desc.opts.recv_cmsgflags = recv_cmsgflags;
            assert_eq!(desc.udp_input(&mut cx), 1);
            let anc = if recv_cmsgflags == 0 { "" } else { "[]," };
            assert_eq!(
                harness.take_messages(&mut cx),
                [format!("owner ! {{udp,Port,{local},0,{anc}[104,105]}}")]
            );
        }
    }

    #[test]
    fn ancillary_integers_keep_all_64_bits() {
        let harness = Harness::new();
        let cx = harness.ctx();
        let values = [1u64 << 59, (1 << 60) - 1, 1 << 60, 1 << 63, u64::MAX];
        let controls: Vec<_> = values
            .iter()
            .map(|v| (libc::IPPROTO_IP, libc::IP_TTL, v.to_ne_bytes().to_vec()))
            .collect();
        let expected: Vec<String> = values.iter().map(|v| format!("{{ttl,{v}}}")).collect();
        let message = crate::port::inet::term::detach(&ancillary_terms(&cx, &controls));
        assert_eq!(
            harness.render(&message),
            format!("[{}]", expected.join(","))
        );
    }

    /// `packet_inet_ctl` arms the port timer even when the receive was answered
    /// with an error, so the timer ends the next receive.
    #[test]
    fn the_timer_of_a_receive_answered_with_an_error_ends_the_next_one() {
        let harness = Harness::new();
        let mut cx = harness.ctx();
        let closed = std::net::UdpSocket::bind("127.0.0.1:0").expect("bind");
        let target = closed.local_addr().expect("addr");
        drop(closed);
        let sock = std::net::UdpSocket::bind("127.0.0.1:0").expect("bind");
        sock.set_nonblocking(true).expect("nonblocking");
        sock.connect(target).expect("connect");
        sock.send(b"x").expect("send");

        let mut desc = Desc::new(InetProto::Udp);
        desc.install_socket(sock.into());
        desc.state = crate::port::inet::STATE_CONNECTED;
        let request = |tmo: u32| [tmo.to_be_bytes(), [0; 4]].concat();
        assert_eq!(desc.udp_recv_request(&mut cx, &request(400))[0], REP_OK);
        let timer = desc.timer.expect("armed");
        assert_eq!(
            desc.udp_recv_request(&mut cx, &request(INFINITY))[0],
            REP_OK
        );
        assert_eq!(desc.timer, Some(timer));
        desc.on_event(&mut cx, &[], timer);
        assert_eq!(
            harness.take_messages(&mut cx),
            [
                "Caller ! {inet_async,Port,0,{error,econnrefused}}",
                "Caller ! {inet_async,Port,1,{error,timeout}}",
            ]
        );
    }
}
