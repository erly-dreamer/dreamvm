//! `INET_REQ_SETOPTS` / `INET_REQ_GETOPTS` (`inet_set_opts`, `inet_fill_opts`).
//!
//! `prim_inet` sends options as `<<Opt:8, Value:32, Extra/binary>>` records. Socket
//! options go to `setsockopt(2)`; a failure is ignored unless the option propagates
//! errors (priority, tos, tclass, ttl, recv*, ipv6_v6only, bind_to_device). The rest
//! are descriptor fields.

use std::os::fd::OwnedFd;

use dreamvm_bif_inet::{raw_getsockopt_into, raw_setsockopt};

use super::{Ctx, Desc, InetProto, REP_OK, Term};

// Option codes (`inet_int.hrl`).
const REUSEADDR: u8 = 0;
const KEEPALIVE: u8 = 1;
const DONTROUTE: u8 = 2;
const LINGER: u8 = 3;
const BROADCAST: u8 = 4;
const OOBINLINE: u8 = 5;
const SNDBUF: u8 = 6;
const RCVBUF: u8 = 7;
const PRIORITY: u8 = 8;
pub(super) const TOS: u8 = 9;
const NODELAY: u8 = 10;
const MULTICAST_IF: u8 = 11;
const MULTICAST_TTL: u8 = 12;
const MULTICAST_LOOP: u8 = 13;
const ADD_MEMBERSHIP: u8 = 14;
const DROP_MEMBERSHIP: u8 = 15;
const V6ONLY: u8 = 16;
const REUSEPORT: u8 = 17;
const REUSEPORT_LB: u8 = 18;
const EXCLUSIVEADDRUSE: u8 = 19;
const BUFFER: u8 = 20;
const HEADER: u8 = 21;
const ACTIVE: u8 = 22;
const PACKET: u8 = 23;
const MODE: u8 = 24;
const DELIVER: u8 = 25;
const EXITONCLOSE: u8 = 26;
const HIWTRMRK: u8 = 27;
const LOWTRMRK: u8 = 28;
const SEND_TIMEOUT: u8 = 30;
const DELAY_SEND: u8 = 31;
const PACKET_SIZE: u8 = 32;
const READ_PACKETS: u8 = 33;
const RAW: u8 = 34;
const SEND_TIMEOUT_CLOSE: u8 = 35;
const MSGQ_HIWTRMRK: u8 = 36;
const MSGQ_LOWTRMRK: u8 = 37;
const NETNS: u8 = 38;
const SHOW_ECONNRESET: u8 = 39;
const LINE_DELIM: u8 = 40;
pub(super) const TCLASS: u8 = 41;
const BIND_TO_DEVICE: u8 = 42;
const RECVTOS: u8 = 43;
const RECVTCLASS: u8 = 44;
const PKTOPTIONS: u8 = 45;
pub(super) const TTL: u8 = 46;
const RECVTTL: u8 = 47;
const NOPUSH: u8 = 48;
const READ_AHEAD: u8 = 49;
const NON_BLOCK_SEND: u8 = 50;
const KEEPCNT: u8 = 51;
const KEEPIDLE: u8 = 52;
const KEEPINTVL: u8 = 53;
const USER_TIMEOUT: u8 = 54;
const DEBUG: u8 = 99;

/// Packet types (`TCP_PB_*`).
pub(super) mod pb {
    pub(in super::super) const RAW: i32 = 0;
    pub(in super::super) const ONE: i32 = 1;
    pub(in super::super) const TWO: i32 = 2;
    pub(in super::super) const FOUR: i32 = 3;
}

/// `recv_cmsgflags` bits.
pub(super) const CMSG_RECVTOS: u8 = 1;
pub(super) const CMSG_RECVTCLASS: u8 = 2;
pub(super) const CMSG_RECVTTL: u8 = 4;

/// `desc->active` values with a meaning of their own (`INET_PASSIVE` ..
/// `INET_MULTI`). The driver stores any other word too, and it counts as active.
pub(super) mod active {
    pub(in super::super) const PASSIVE: i32 = 0;
    pub(in super::super) const ONCE: i32 = 2;
    pub(in super::super) const MULTI: i32 = 3;
}

/// `INET_MODE_LIST`: any other `desc->mode` delivers binaries.
const MODE_LIST: i32 = 0;
/// `INET_DELIVER_PORT`: any other `desc->deliver` delivers `{tcp, S, Data}` terms.
const DELIVER_PORT: i32 = 0;
const DELIVER_TERM: i32 = 1;
/// `ERL_DRV_BUSY_MSGQ_LIM_MAX`.
const BUSY_MSGQ_LIM_MAX: usize = usize::MAX - 1;

/// Descriptor-level options and their defaults (`inet_start`). The driver keeps
/// `mode`, `deliver`, `active`, `htype`, `exitf` and `send_timeout_close` as the
/// words SETOPTS sent and GETOPTS reports them back unchanged; the accessors
/// read them as `inet_drv.c` tests them.
#[derive(Clone, Debug)]
pub(super) struct Opts {
    pub(super) mode: i32,
    pub(super) deliver: i32,
    pub(super) active: i32,
    pub(super) active_count: i16,
    pub(super) htype: i32,
    pub(super) psize: u32,
    pub(super) hsz: u32,
    pub(super) bufsz: usize,
    pub(super) buffer_set: bool,
    pub(super) exitf: i32,
    pub(super) high: usize,
    pub(super) low: usize,
    pub(super) msgq_high: usize,
    pub(super) msgq_low: usize,
    /// `None` = infinity.
    pub(super) send_timeout: Option<u32>,
    pub(super) send_timeout_close: i32,
    pub(super) delay_send: bool,
    pub(super) show_econnreset: bool,
    pub(super) read_ahead: bool,
    pub(super) linger_zero: bool,
    pub(super) delimiter: u8,
    pub(super) read_packets: u32,
    pub(super) recv_cmsgflags: u8,
    pub(super) debug: bool,
    /// The network namespace file `OPEN` creates the socket in.
    pub(super) netns: Option<Vec<u8>>,
}

impl Opts {
    pub(super) fn new(proto: InetProto) -> Self {
        Self {
            mode: MODE_LIST,
            deliver: DELIVER_TERM,
            active: active::PASSIVE,
            active_count: 0,
            htype: pb::RAW,
            psize: 0,
            hsz: 0,
            bufsz: 9216,
            buffer_set: false,
            exitf: 1,
            high: 8192,
            low: 4096,
            msgq_high: 8192,
            msgq_low: 4096,
            send_timeout: None,
            send_timeout_close: 0,
            delay_send: false,
            show_econnreset: false,
            read_ahead: true,
            linger_zero: false,
            delimiter: b'\n',
            read_packets: if proto == InetProto::Udp { 5 } else { 0 },
            recv_cmsgflags: 0,
            debug: false,
            netns: None,
        }
    }

    /// The options an accepted socket inherits (`tcp_inet_copy`).
    pub(super) fn inherited(&self) -> Self {
        Self {
            active: active::PASSIVE,
            active_count: 0,
            delay_send: false,
            delimiter: b'\n',
            buffer_set: false,
            recv_cmsgflags: 0,
            debug: false,
            netns: None,
            ..self.clone()
        }
    }

    /// `desc->mode != INET_MODE_LIST`.
    pub(super) fn binary(&self) -> bool {
        self.mode != MODE_LIST
    }

    /// `desc->deliver == INET_DELIVER_PORT`: `{S, {data, D}}` messages.
    pub(super) fn deliver_port(&self) -> bool {
        self.deliver == DELIVER_PORT
    }

    /// `desc->active != INET_PASSIVE`.
    pub(super) fn is_active(&self) -> bool {
        self.active != active::PASSIVE
    }

    /// `desc->exitf`: the port exits when the peer closes.
    pub(super) fn exit_on_close(&self) -> bool {
        self.exitf != 0
    }
}

/// What `inet_set_opts` asks the caller to do once all options are applied.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SetTail {
    Nothing,
    /// Return 1: deliver buffered packets (`tcp_deliver(desc, 0)`).
    Deliver,
    /// Return 2: read and deliver (`tcp_recv(desc, 0)`).
    Recv,
}

/// How a socket option is reached.
struct SockOpt {
    level: i32,
    name: i32,
    propagate: bool,
}

const fn so(level: i32, name: i32, propagate: bool) -> SockOpt {
    SockOpt {
        level,
        name,
        propagate,
    }
}

/// The `setsockopt` level and name of a plain integer socket option, by family.
fn int_sockopt(code: u8, inet6: bool) -> Option<SockOpt> {
    use libc::*;
    Some(match code {
        REUSEADDR => so(SOL_SOCKET, SO_REUSEADDR, false),
        KEEPALIVE => so(SOL_SOCKET, SO_KEEPALIVE, false),
        DONTROUTE => so(SOL_SOCKET, SO_DONTROUTE, false),
        BROADCAST => so(SOL_SOCKET, SO_BROADCAST, false),
        OOBINLINE => so(SOL_SOCKET, SO_OOBINLINE, false),
        SNDBUF => so(SOL_SOCKET, SO_SNDBUF, false),
        RCVBUF => so(SOL_SOCKET, SO_RCVBUF, false),
        PRIORITY => so(SOL_SOCKET, SO_PRIORITY, true),
        TOS => so(IPPROTO_IP, IP_TOS, true),
        TCLASS => so(IPPROTO_IPV6, IPV6_TCLASS, true),
        TTL => so(IPPROTO_IP, IP_TTL, true),
        RECVTOS => so(IPPROTO_IP, IP_RECVTOS, true),
        RECVTCLASS => so(IPPROTO_IPV6, IPV6_RECVTCLASS, true),
        RECVTTL => so(IPPROTO_IP, IP_RECVTTL, true),
        NODELAY => so(IPPROTO_TCP, TCP_NODELAY, false),
        NOPUSH => so(IPPROTO_TCP, TCP_CORK, false),
        KEEPCNT => so(IPPROTO_TCP, TCP_KEEPCNT, false),
        KEEPIDLE => so(IPPROTO_TCP, TCP_KEEPIDLE, false),
        KEEPINTVL => so(IPPROTO_TCP, TCP_KEEPINTVL, false),
        USER_TIMEOUT => so(IPPROTO_TCP, TCP_USER_TIMEOUT, false),
        MULTICAST_TTL if inet6 => so(IPPROTO_IPV6, IPV6_MULTICAST_HOPS, false),
        MULTICAST_TTL => so(IPPROTO_IP, IP_MULTICAST_TTL, false),
        MULTICAST_LOOP if inet6 => so(IPPROTO_IPV6, IPV6_MULTICAST_LOOP, false),
        MULTICAST_LOOP => so(IPPROTO_IP, IP_MULTICAST_LOOP, false),
        V6ONLY => so(IPPROTO_IPV6, IPV6_V6ONLY, true),
        REUSEPORT | REUSEPORT_LB => so(SOL_SOCKET, SO_REUSEPORT, false),
        _ => return None,
    })
}

struct Reader<'a> {
    data: &'a [u8],
}

impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let (head, rest) = self.data.split_at_checked(n)?;
        self.data = rest;
        Some(head)
    }

    fn i32(&mut self) -> Option<i32> {
        self.take(4)
            .map(|b| i32::from_be_bytes([b[0], b[1], b[2], b[3]]))
    }

    fn u8(&mut self) -> Option<u8> {
        self.take(1).map(|b| b[0])
    }
}

fn setsockopt(fd: Option<&OwnedFd>, level: i32, name: i32, value: &[u8]) -> std::io::Result<()> {
    let fd = fd.ok_or_else(|| std::io::Error::from_raw_os_error(libc::EBADF))?;
    raw_setsockopt(fd, level, name, value)
}

fn getsockopt_int(fd: Option<&OwnedFd>, level: i32, name: i32) -> Option<i32> {
    let mut buf = [0u8; 4];
    let n = raw_getsockopt_into(fd?, level, name, &mut buf).ok()?;
    (n == 4).then(|| i32::from_ne_bytes(buf))
}

/// `setopt_prio_tos_trick`: Linux resets `SO_PRIORITY` when `IP_TOS` changes, and
/// some options reset both, so the driver restores them around every set.
fn set_with_prio_tos(fd: Option<&OwnedFd>, opt: &SockOpt, value: &[u8]) -> bool {
    use libc::{IP_TOS, IPPROTO_IP, SO_PRIORITY, SOL_SOCKET};
    let prio = getsockopt_int(fd, SOL_SOCKET, SO_PRIORITY);
    let tos = getsockopt_int(fd, IPPROTO_IP, IP_TOS);
    if setsockopt(fd, opt.level, opt.name, value).is_err() {
        return false;
    }
    let is_prio = opt.level == SOL_SOCKET && opt.name == SO_PRIORITY;
    if is_prio {
        return true;
    }
    let is_tos = opt.level == IPPROTO_IP && opt.name == IP_TOS;
    let mut restored = true;
    if !is_tos && let Some(tos) = tos {
        restored &= setsockopt(fd, IPPROTO_IP, IP_TOS, &tos.to_ne_bytes()).is_ok();
    }
    if let Some(prio) = prio
        && let Err(e) = setsockopt(fd, SOL_SOCKET, SO_PRIORITY, &prio.to_ne_bytes())
        && e.raw_os_error() != Some(libc::EPERM)
    {
        restored = false;
    }
    !opt.propagate || restored
}

/// Applies a SETOPTS buffer. `None` answers `einval`; options applied before the
/// failing one stay applied, as in the driver.
pub(super) fn set(desc: &mut Desc, cx: &mut Ctx<'_>, data: &[u8]) -> Option<SetTail> {
    let old_htype = desc.opts.htype;
    let old_active = desc.opts.active;
    let stream = desc.proto == InetProto::Tcp;
    let inet6 = desc.family == Some(super::Family::Inet6);
    let fd = desc.socket.clone();
    let fd = fd.as_deref();
    let mut r = Reader { data };
    while r.data.len() >= 5 {
        let code = r.u8()?;
        let ival = r.i32()?;
        let o = &mut desc.opts;
        match code {
            HEADER => o.hsz = ival as u32,
            MODE => o.mode = ival,
            DELIVER => o.deliver = ival,
            BUFFER => {
                o.bufsz = usize::try_from(ival.max(1)).unwrap_or(1);
                o.buffer_set = true;
            }
            ACTIVE => set_active(desc, cx, ival, &mut r)?,
            PACKET => o.htype = ival,
            PACKET_SIZE => o.psize = ival as u32,
            EXITONCLOSE => o.exitf = ival,
            HIWTRMRK if stream => {
                o.high = usize::try_from(ival).unwrap_or(0);
                o.low = o.low.min(o.high);
            }
            LOWTRMRK if stream => {
                o.low = usize::try_from(ival).unwrap_or(0);
                o.high = o.high.max(o.low);
            }
            HIWTRMRK | LOWTRMRK => {}
            MSGQ_HIWTRMRK | MSGQ_LOWTRMRK => {
                // The limit is an `ErlDrvSizeT`: the word converts as C converts an
                // `int`, so -2 is `ERL_DRV_BUSY_MSGQ_LIM_MAX` and -1 is refused.
                let v = ival as isize as usize;
                if !(1..=BUSY_MSGQ_LIM_MAX).contains(&v) {
                    return None;
                }
                if code == MSGQ_HIWTRMRK {
                    o.msgq_high = v;
                    o.msgq_low = o.msgq_low.min(v);
                } else {
                    o.msgq_low = v;
                    o.msgq_high = o.msgq_high.max(v);
                }
            }
            NETNS => {
                // The driver keeps the path as a C string.
                let path = r.take(usize::try_from(ival).ok()?)?;
                let end = path.iter().position(|&b| b == 0).unwrap_or(path.len());
                o.netns = Some(path[..end].to_vec());
            }
            SEND_TIMEOUT if stream => o.send_timeout = u32::try_from(ival).ok(),
            SEND_TIMEOUT_CLOSE if stream => o.send_timeout_close = ival,
            DELAY_SEND if stream => o.delay_send = ival != 0,
            SEND_TIMEOUT | SEND_TIMEOUT_CLOSE | DELAY_SEND => {}
            SHOW_ECONNRESET if stream => o.show_econnreset = ival != 0,
            READ_AHEAD if stream => o.read_ahead = ival != 0,
            SHOW_ECONNRESET | READ_AHEAD => {}
            LINE_DELIM => o.delimiter = ival as u8,
            READ_PACKETS if !stream => {
                if ival <= 0 {
                    return None;
                }
                o.read_packets = ival as u32;
            }
            READ_PACKETS => {}
            EXCLUSIVEADDRUSE | NON_BLOCK_SEND => {}
            DEBUG => o.debug = ival != 0,
            LINGER => {
                let secs = r.i32()?;
                if stream {
                    o.linger_zero = ival != 0 && secs == 0;
                }
                let mut v = ival.to_ne_bytes().to_vec();
                v.extend_from_slice(&secs.to_ne_bytes());
                set_with_prio_tos(fd, &so(libc::SOL_SOCKET, libc::SO_LINGER, false), &v);
            }
            RCVBUF => {
                if !o.buffer_set {
                    let want = usize::try_from(ival).unwrap_or(0);
                    if want > 65536 && !stream {
                        o.bufsz = 65536;
                    } else if want > o.bufsz {
                        o.bufsz = want;
                    }
                }
                set_with_prio_tos(
                    fd,
                    &so(libc::SOL_SOCKET, libc::SO_RCVBUF, false),
                    &ival.to_ne_bytes(),
                );
            }
            MULTICAST_IF => {
                let (level, name, value) = match desc.family {
                    Some(super::Family::Inet) => (
                        libc::IPPROTO_IP,
                        libc::IP_MULTICAST_IF,
                        (ival as u32).to_be_bytes(),
                    ),
                    Some(super::Family::Inet6) => (
                        libc::IPPROTO_IPV6,
                        libc::IPV6_MULTICAST_IF,
                        (ival as u32).to_be_bytes(),
                    ),
                    _ => return None,
                };
                set_with_prio_tos(fd, &so(level, name, false), &value);
            }
            ADD_MEMBERSHIP | DROP_MEMBERSHIP => {
                if !set_membership(desc, fd, code == ADD_MEMBERSHIP, ival, &mut r)? {
                    // IPv6 membership consumes the rest of the buffer (`len -= len`).
                    break;
                }
            }
            RAW => {
                let level = ival;
                let name = r.i32()?;
                let len = usize::try_from(r.i32()?).ok()?;
                let value = r.take(len)?;
                let _ = setsockopt(fd, level, name, value);
            }
            BIND_TO_DEVICE => {
                let len = usize::try_from(ival).ok().filter(|&n| n <= 16)?;
                let name = r.take(len)?;
                let mut ifname = [0u8; 16];
                ifname[..len].copy_from_slice(name);
                let opt = so(libc::SOL_SOCKET, libc::SO_BINDTODEVICE, true);
                if !set_with_prio_tos(fd, &opt, &ifname) {
                    return None;
                }
            }
            _ => {
                let opt = int_sockopt(code, inet6)?;
                let ok = set_with_prio_tos(fd, &opt, &ival.to_ne_bytes());
                if !ok && opt.propagate {
                    return None;
                }
                if ok {
                    let bit = match code {
                        RECVTOS => CMSG_RECVTOS,
                        RECVTCLASS => CMSG_RECVTCLASS,
                        RECVTTL => CMSG_RECVTTL,
                        _ => 0,
                    };
                    if ival != 0 {
                        desc.opts.recv_cmsgflags |= bit;
                    } else {
                        desc.opts.recv_cmsgflags &= !bit;
                    }
                }
            }
        }
    }
    Some(set_tail(desc, old_active, old_htype))
}

/// `active`: any word, where `<<3:32, N:16>>` (`INET_MULTI`) adds `N` to the count.
fn set_active(desc: &mut Desc, cx: &mut Ctx<'_>, ival: i32, r: &mut Reader<'_>) -> Option<()> {
    let o = &mut desc.opts;
    o.active = ival;
    if o.active != active::MULTI {
        o.active_count = 0;
        return Some(());
    }
    let n = i32::from(i16::from_be_bytes(r.take(2)?.try_into().ok()?));
    let sum = i32::from(o.active_count) + n;
    let count = i16::try_from(sum).ok()?;
    o.active_count = count.max(0);
    if o.active_count == 0 {
        o.active = active::PASSIVE;
        desc.passive_message(cx);
    }
    Some(())
}

/// IPv4 `<<1:32, Idx:32, Group:4, If:4>>` or IPv6 `<<2:32, Idx:32, Group:16>>` after
/// the domain. Returns `Some(false)` when the rest of the buffer is to be skipped.
fn set_membership(
    desc: &Desc,
    fd: Option<&OwnedFd>,
    add: bool,
    domain: i32,
    r: &mut Reader<'_>,
) -> Option<bool> {
    let family = desc.family.map(super::Family::code).map(i32::from);
    if family != Some(domain) {
        return None;
    }
    let index = r.i32()?;
    match domain {
        1 => {
            let group = r.take(4)?;
            let iface = r.take(4)?;
            let mut mreqn = Vec::with_capacity(12);
            mreqn.extend_from_slice(group);
            mreqn.extend_from_slice(iface);
            mreqn.extend_from_slice(&index.to_ne_bytes());
            let name = if add {
                libc::IP_ADD_MEMBERSHIP
            } else {
                libc::IP_DROP_MEMBERSHIP
            };
            set_with_prio_tos(fd, &so(libc::IPPROTO_IP, name, false), &mreqn);
            Some(true)
        }
        2 => {
            let group = r.take(16)?;
            let mut mreq = group.to_vec();
            mreq.extend_from_slice(&index.to_ne_bytes());
            let name = if add {
                libc::IPV6_ADD_MEMBERSHIP
            } else {
                libc::IPV6_DROP_MEMBERSHIP
            };
            set_with_prio_tos(fd, &so(libc::IPPROTO_IPV6, name, false), &mreq);
            Some(false)
        }
        _ => None,
    }
}

fn set_tail(desc: &mut Desc, old_active: i32, old_htype: i32) -> SetTail {
    let stream = desc.proto == InetProto::Tcp;
    let live = if stream {
        desc.is_connected()
    } else {
        desc.is_open()
    };
    if !live {
        return SetTail::Nothing;
    }
    let active = desc.opts.active;
    if stream
        && old_active == active::PASSIVE
        && matches!(active, active::ONCE | active::MULTI)
        && desc.opts.htype == old_htype
    {
        return SetTail::Recv;
    }
    if active != old_active {
        if active == active::PASSIVE && !stream {
            desc.timer = None;
        }
        // `desc->active > 0`: a negative word is active but selects nothing.
        desc.sock_select(super::SEL_READ, active > 0);
    }
    if stream && active != active::PASSIVE {
        if old_active == active::PASSIVE {
            return SetTail::Deliver;
        }
        if desc.opts.htype != old_htype {
            return SetTail::Deliver;
        }
    }
    SetTail::Nothing
}

/// Answers a GETOPTS buffer, or `None` for `einval`.
pub(super) fn get(desc: &Desc, data: &[u8]) -> Option<Vec<u8>> {
    let stream = desc.proto == InetProto::Tcp;
    let inet6 = desc.family == Some(super::Family::Inet6);
    let fd = desc.socket.as_deref();
    let o = &desc.opts;
    let mut out = vec![REP_OK];
    let mut r = Reader { data };
    while let Some(code) = r.u8() {
        let value: i32 = match code {
            BUFFER => o.bufsz as i32,
            HEADER => o.hsz as i32,
            MODE => o.mode,
            DELIVER => o.deliver,
            ACTIVE => {
                out.push(code);
                out.extend_from_slice(&o.active.to_be_bytes());
                if o.active == active::MULTI {
                    out.extend_from_slice(&o.active_count.to_be_bytes());
                }
                continue;
            }
            PACKET => o.htype,
            PACKET_SIZE => o.psize as i32,
            EXITONCLOSE => o.exitf,
            HIWTRMRK | LOWTRMRK | SEND_TIMEOUT | SEND_TIMEOUT_CLOSE | DELAY_SEND if !stream => {
                continue;
            }
            HIWTRMRK => o.high as i32,
            LOWTRMRK => o.low as i32,
            SEND_TIMEOUT => o.send_timeout.map_or(-1, |t| t as i32),
            SEND_TIMEOUT_CLOSE => o.send_timeout_close,
            DELAY_SEND => i32::from(o.delay_send),
            MSGQ_HIWTRMRK => o.msgq_high.min(i32::MAX as usize) as i32,
            MSGQ_LOWTRMRK => o.msgq_low.min(i32::MAX as usize) as i32,
            NETNS => {
                let Some(path) = &o.netns else { continue };
                out.push(code);
                out.extend_from_slice(&(path.len() as u32).to_be_bytes());
                out.extend_from_slice(path);
                continue;
            }
            SHOW_ECONNRESET | READ_AHEAD if !stream => continue,
            SHOW_ECONNRESET => i32::from(o.show_econnreset),
            READ_AHEAD => i32::from(o.read_ahead),
            READ_PACKETS if stream => continue,
            READ_PACKETS => o.read_packets as i32,
            EXCLUSIVEADDRUSE | NON_BLOCK_SEND => 0,
            DEBUG => i32::from(o.debug),
            LINGER => {
                let mut buf = [0u8; 8];
                let Some(fd) = fd else { continue };
                if raw_getsockopt_into(fd, libc::SOL_SOCKET, libc::SO_LINGER, &mut buf).is_err() {
                    continue;
                }
                out.push(code);
                for half in [&buf[..4], &buf[4..]] {
                    let v = i32::from_ne_bytes([half[0], half[1], half[2], half[3]]);
                    out.extend_from_slice(&v.to_be_bytes());
                }
                continue;
            }
            MULTICAST_IF => {
                let family = desc.family.filter(|f| *f != super::Family::Local)?;
                let (level, name) = if inet6 {
                    (libc::IPPROTO_IPV6, libc::IPV6_MULTICAST_IF)
                } else {
                    (libc::IPPROTO_IP, libc::IP_MULTICAST_IF)
                };
                let mut buf = [0u8; 4];
                let Some(fd) = fd else { continue };
                if raw_getsockopt_into(fd, level, name, &mut buf).is_err() {
                    continue;
                }
                // OTP writes the family after a 4-byte gap and loses the value; DREAM
                // fills the gap with the interface the kernel reports.
                out.push(code);
                if inet6 {
                    out.extend_from_slice(&u32::from_ne_bytes(buf).to_be_bytes());
                } else {
                    out.extend_from_slice(&buf);
                }
                out.extend_from_slice(&u32::from(family.code()).to_be_bytes());
                continue;
            }
            RAW => {
                let level = r.i32()?;
                let name = r.i32()?;
                let has_data = r.u8()?;
                let len = usize::try_from(r.i32()?).ok().filter(|&n| n <= 65536)?;
                let mut buf = vec![0u8; len];
                if has_data == 1 {
                    buf.copy_from_slice(r.take(len)?);
                }
                let Some(fd) = fd else { continue };
                let Ok(n) = raw_getsockopt_into(fd, level, name, &mut buf) else {
                    continue;
                };
                out.push(code);
                out.extend_from_slice(&level.to_be_bytes());
                out.extend_from_slice(&name.to_be_bytes());
                out.extend_from_slice(&(n as u32).to_be_bytes());
                out.extend_from_slice(&buf[..n.min(len)]);
                continue;
            }
            BIND_TO_DEVICE => {
                let mut buf = [0u8; 16];
                let Some(fd) = fd else { continue };
                if raw_getsockopt_into(fd, libc::SOL_SOCKET, libc::SO_BINDTODEVICE, &mut buf)
                    .is_err()
                {
                    continue;
                }
                let n = buf.iter().position(|&b| b == 0).unwrap_or(16);
                out.push(code);
                out.extend_from_slice(&(n as u32).to_be_bytes());
                out.extend_from_slice(&buf[..n]);
                continue;
            }
            PKTOPTIONS => continue,
            _ => {
                let opt = int_sockopt(code, inet6)?;
                if matches!(
                    code,
                    NODELAY | NOPUSH | KEEPCNT | KEEPIDLE | KEEPINTVL | USER_TIMEOUT
                ) && !stream
                {
                    continue;
                }
                match getsockopt_int(fd, opt.level, opt.name) {
                    Some(v) => v,
                    None => continue,
                }
            }
        };
        out.push(code);
        out.extend_from_slice(&value.to_be_bytes());
    }
    (out.len() <= 65536).then_some(out)
}

impl Desc {
    /// `{tcp_passive, S}` / `{udp_passive, S}`.
    pub(super) fn passive_message(&self, cx: &mut Ctx<'_>) {
        let tag = match self.proto {
            InetProto::Tcp => cx.atoms().tcp_passive,
            InetProto::Udp => cx.atoms().udp_passive,
        };
        cx.tagged(tag, Vec::new());
    }

    /// `INET_CHECK_ACTIVE_TO_PASSIVE`, after each active delivery.
    pub(super) fn check_active_to_passive(&mut self, cx: &mut Ctx<'_>) {
        match self.opts.active {
            active::ONCE => self.opts.active = active::PASSIVE,
            active::MULTI => {
                self.opts.active_count -= 1;
                if self.opts.active_count == 0 {
                    self.opts.active = active::PASSIVE;
                    self.passive_message(cx);
                }
            }
            _ => {}
        }
    }

    /// Data as the socket delivers it: a list in list mode (or when the header is
    /// longer than the data), otherwise `[H1..Hn | Binary]` for `header = n`.
    pub(super) fn data_term(&self, bytes: &[u8]) -> Term {
        let hsz = self.opts.hsz as usize;
        if !self.opts.binary() || hsz > bytes.len() {
            return Term::string(bytes);
        }
        if hsz == 0 {
            return Term::Bin(bytes.to_vec());
        }
        Term::Bytes(
            bytes[..hsz].to_vec(),
            Box::new(Term::Bin(bytes[hsz..].to_vec())),
        )
    }

    /// `{S, {data, D}}` (`deliver = port`), shaped by the port's own `binary` flag.
    pub(super) fn port_data(&self, cx: &mut Ctx<'_>, bytes: &[u8]) {
        let hsz = self.opts.hsz as usize;
        let data = if !self.opts.binary() || hsz > bytes.len() || !cx.binary_io {
            Term::string(bytes)
        } else if hsz == 0 {
            Term::Bin(bytes.to_vec())
        } else {
            Term::Bytes(
                bytes[..hsz].to_vec(),
                Box::new(Term::Bin(bytes[hsz..].to_vec())),
            )
        };
        let msg = Term::Tuple(vec![
            cx.port_term(),
            Term::Tuple(vec![Term::Atom(cx.atoms().data), data]),
        ]);
        cx.send_owner(msg);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::inet::STATE_CONNECTED;
    use crate::inet::testing::Harness;

    /// A SETOPTS or GETOPTS record: `<<Opt:8, Value:32>>`.
    fn rec(code: u8, value: i32) -> Vec<u8> {
        let mut out = vec![code];
        out.extend_from_slice(&value.to_be_bytes());
        out
    }

    /// GETOPTS for `codes`, without the leading `REP_OK`.
    fn get_all(desc: &Desc, codes: &[u8]) -> Option<Vec<u8>> {
        get(desc, codes).map(|reply| reply[1..].to_vec())
    }

    fn active_n(n: i16) -> Vec<u8> {
        let mut out = rec(ACTIVE, active::MULTI);
        out.extend_from_slice(&n.to_be_bytes());
        out
    }

    #[test]
    fn descriptor_words_are_kept_as_sent() {
        let harness = Harness::new();
        let mut cx = harness.ctx();
        let mut desc = Desc::new(InetProto::Tcp);
        let words = [
            (MODE, 7),
            (DELIVER, 5),
            (PACKET, 13),
            (HEADER, 2),
            (EXITONCLOSE, 0),
        ];
        let data: Vec<u8> = words.iter().flat_map(|&(c, v)| rec(c, v)).collect();
        assert_eq!(set(&mut desc, &mut cx, &data), Some(SetTail::Nothing));
        let codes: Vec<u8> = words.iter().map(|&(c, _)| c).collect();
        assert_eq!(get_all(&desc, &codes), Some(data));
        assert!(desc.opts.binary() && !desc.opts.deliver_port() && !desc.opts.exit_on_close());
    }

    #[test]
    fn a_short_trailing_record_is_ignored_and_an_unknown_one_is_einval() {
        let harness = Harness::new();
        let mut cx = harness.ctx();
        let mut desc = Desc::new(InetProto::Tcp);
        let mut data = rec(PACKET, 2);
        data.extend_from_slice(&[MODE, 0, 0]);
        assert_eq!(set(&mut desc, &mut cx, &data), Some(SetTail::Nothing));
        assert_eq!(desc.opts.htype, 2);
        assert_eq!(set(&mut desc, &mut cx, &rec(200, 1)), None);
        assert_eq!(get(&desc, &[200]), None);
    }

    #[test]
    fn active_n_adds_to_the_count_and_turns_passive_at_zero() {
        let harness = Harness::new();
        let mut cx = harness.ctx();
        let mut desc = Desc::new(InetProto::Tcp);
        set(&mut desc, &mut cx, &active_n(5));
        set(&mut desc, &mut cx, &active_n(-2));
        assert_eq!(get_all(&desc, &[ACTIVE]), Some(active_n(3)));
        assert!(harness.take_messages(&mut cx).is_empty());
        // The count does not go below zero; reaching it sends `{tcp_passive, S}`.
        set(&mut desc, &mut cx, &active_n(-10));
        assert_eq!(
            harness.take_messages(&mut cx),
            ["owner ! {tcp_passive,Port}"]
        );
        assert_eq!(
            get_all(&desc, &[ACTIVE]),
            Some(rec(ACTIVE, active::PASSIVE))
        );
        // A sum past `INT16_MAX` is refused after the word was taken.
        set(&mut desc, &mut cx, &active_n(i16::MAX));
        assert_eq!(set(&mut desc, &mut cx, &active_n(1)), None);
        assert_eq!(get_all(&desc, &[ACTIVE]), Some(active_n(i16::MAX)));
        // Any other word resets the count.
        set(&mut desc, &mut cx, &rec(ACTIVE, active::ONCE));
        assert_eq!(desc.opts.active_count, 0);
        // A word with no meaning of its own counts as active.
        set(&mut desc, &mut cx, &rec(ACTIVE, -7));
        assert!(desc.opts.is_active());
        assert_eq!(get_all(&desc, &[ACTIVE]), Some(rec(ACTIVE, -7)));
    }

    #[test]
    fn each_watermark_pushes_the_other_and_udp_has_none() {
        let harness = Harness::new();
        let mut cx = harness.ctx();
        let mut desc = Desc::new(InetProto::Tcp);
        set(&mut desc, &mut cx, &rec(HIWTRMRK, 100));
        assert_eq!((desc.opts.high, desc.opts.low), (100, 100));
        set(&mut desc, &mut cx, &rec(LOWTRMRK, 200));
        assert_eq!((desc.opts.high, desc.opts.low), (200, 200));
        set(&mut desc, &mut cx, &rec(LOWTRMRK, 50));
        assert_eq!((desc.opts.high, desc.opts.low), (200, 50));
        set(&mut desc, &mut cx, &rec(HIWTRMRK, -1));
        assert_eq!((desc.opts.high, desc.opts.low), (0, 0));
        let both = [rec(HIWTRMRK, 0), rec(LOWTRMRK, 0)].concat();
        assert_eq!(get_all(&desc, &[HIWTRMRK, LOWTRMRK]), Some(both));

        let mut udp = Desc::new(InetProto::Udp);
        set(&mut udp, &mut cx, &rec(HIWTRMRK, 1));
        assert_eq!(udp.opts.high, 8192);
        assert_eq!(
            get_all(&udp, &[HIWTRMRK, LOWTRMRK, SEND_TIMEOUT]),
            Some(Vec::new())
        );
    }

    #[test]
    fn message_queue_watermarks_are_c_sizes() {
        let harness = Harness::new();
        let mut cx = harness.ctx();
        let mut desc = Desc::new(InetProto::Tcp);
        assert_eq!(set(&mut desc, &mut cx, &rec(MSGQ_HIWTRMRK, 0)), None);
        assert_eq!(set(&mut desc, &mut cx, &rec(MSGQ_HIWTRMRK, -1)), None);
        // -2 converts to `ERL_DRV_BUSY_MSGQ_LIM_MAX`; GETOPTS reports it as an int.
        set(&mut desc, &mut cx, &rec(MSGQ_HIWTRMRK, -2));
        assert_eq!(desc.opts.msgq_high, BUSY_MSGQ_LIM_MAX);
        assert_eq!(
            get_all(&desc, &[MSGQ_HIWTRMRK]),
            Some(rec(MSGQ_HIWTRMRK, i32::MAX))
        );
        set(&mut desc, &mut cx, &rec(MSGQ_LOWTRMRK, 10));
        set(&mut desc, &mut cx, &rec(MSGQ_HIWTRMRK, 5));
        assert_eq!((desc.opts.msgq_high, desc.opts.msgq_low), (5, 5));
    }

    #[test]
    fn buffer_and_rcvbuf_sizes() {
        let harness = Harness::new();
        let mut cx = harness.ctx();
        let mut desc = Desc::new(InetProto::Tcp);
        // Without `buffer`, `recbuf` raises the buffer to match.
        set(&mut desc, &mut cx, &rec(RCVBUF, 100_000));
        assert_eq!(desc.opts.bufsz, 100_000);
        set(&mut desc, &mut cx, &rec(BUFFER, 0));
        assert_eq!(desc.opts.bufsz, 1);
        set(&mut desc, &mut cx, &rec(RCVBUF, 200_000));
        assert_eq!(desc.opts.bufsz, 1);
        // UDP stops at the largest datagram.
        let mut udp = Desc::new(InetProto::Udp);
        set(&mut udp, &mut cx, &rec(RCVBUF, 100_000));
        assert_eq!(udp.opts.bufsz, 65_536);
    }

    #[test]
    fn send_timeout_minus_one_is_infinity() {
        let harness = Harness::new();
        let mut cx = harness.ctx();
        let mut desc = Desc::new(InetProto::Tcp);
        set(&mut desc, &mut cx, &rec(SEND_TIMEOUT, 250));
        assert_eq!(desc.opts.send_timeout, Some(250));
        set(&mut desc, &mut cx, &rec(SEND_TIMEOUT, -1));
        assert_eq!(desc.opts.send_timeout, None);
        assert_eq!(get_all(&desc, &[SEND_TIMEOUT]), Some(rec(SEND_TIMEOUT, -1)));
    }

    #[test]
    fn going_active_on_a_connected_socket_reads_or_delivers() {
        let harness = Harness::new();
        let mut cx = harness.ctx();
        let connected = || {
            let mut desc = Desc::new(InetProto::Tcp);
            desc.state = STATE_CONNECTED;
            desc
        };
        // Passive to once or N reads at once, unless the packet type changed too.
        let mut desc = connected();
        assert_eq!(
            set(&mut desc, &mut cx, &rec(ACTIVE, active::ONCE)),
            Some(SetTail::Recv)
        );
        let mut desc = connected();
        assert_eq!(set(&mut desc, &mut cx, &active_n(2)), Some(SetTail::Recv));
        let mut desc = connected();
        let both = [rec(ACTIVE, active::ONCE), rec(PACKET, 2)].concat();
        assert_eq!(set(&mut desc, &mut cx, &both), Some(SetTail::Deliver));
        // Passive to `true` delivers what is buffered.
        let mut desc = connected();
        assert_eq!(
            set(&mut desc, &mut cx, &rec(ACTIVE, 1)),
            Some(SetTail::Deliver)
        );
        // An active socket that changes its packet type delivers again.
        assert_eq!(
            set(&mut desc, &mut cx, &rec(PACKET, 4)),
            Some(SetTail::Deliver)
        );
        assert_eq!(
            set(&mut desc, &mut cx, &rec(PACKET, 4)),
            Some(SetTail::Nothing)
        );
        // A socket that is not connected does nothing more.
        let mut desc = Desc::new(InetProto::Tcp);
        assert_eq!(
            set(&mut desc, &mut cx, &rec(ACTIVE, active::ONCE)),
            Some(SetTail::Nothing)
        );
    }
}
