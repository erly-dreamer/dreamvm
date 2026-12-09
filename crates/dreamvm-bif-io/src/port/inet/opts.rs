//! `INET_REQ_SETOPTS` / `INET_REQ_GETOPTS` (`inet_set_opts`, `inet_fill_opts`).
//!
//! `prim_inet` sends options as `<<Opt:8, Value:32, Extra/binary>>` records. Socket
//! options go to `setsockopt(2)`; a failure is ignored unless the option propagates
//! errors (priority, tos, tclass, ttl, recv*, ipv6_v6only, bind_to_device). The rest
//! are descriptor fields.

use std::os::fd::OwnedFd;

use crate::net::{raw_getsockopt_into, raw_setsockopt};

use super::{Ctx, Desc, INET_MAX_OPT_BUFFER, InetProto, REP_OK, Term};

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
#[cfg(target_os = "linux")]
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

/// Wire values for `ACTIVE` (`INET_PASSIVE` .. `INET_MULTI`).
pub(super) mod active {
    pub(in super::super) const PASSIVE: i32 = 0;
    pub(in super::super) const TRUE: i32 = 1;
    pub(in super::super) const ONCE: i32 = 2;
    pub(in super::super) const MULTI: i32 = 3;
}

/// Active delivery mode of an inet descriptor.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ActiveMode {
    Passive,
    True,
    Once,
    Multi(i16),
}

impl ActiveMode {
    pub(super) const fn is_active(self) -> bool {
        !matches!(self, Self::Passive)
    }

    const fn wire_code(self) -> i32 {
        match self {
            Self::Passive => active::PASSIVE,
            Self::True => active::TRUE,
            Self::Once => active::ONCE,
            Self::Multi(_) => active::MULTI,
        }
    }
}

/// `INET_MODE_LIST`: `0` delivers lists, nonzero delivers binaries.
const MODE_LIST: i32 = 0;
const MODE_BINARY: i32 = 1;
/// `INET_DELIVER_PORT`: `0` delivers `{S, {data, D}}`, nonzero delivers `{tcp, S, Data}`.
const DELIVER_PORT: i32 = 0;
const DELIVER_TERM: i32 = 1;

/// Descriptor-level options and their defaults.
#[derive(Clone, Debug)]
pub(super) struct Opts {
    pub(super) binary: bool,
    pub(super) deliver_port: bool,
    pub(super) active: ActiveMode,
    pub(super) htype: i32,
    pub(super) psize: u32,
    pub(super) hsz: u32,
    pub(super) bufsz: usize,
    pub(super) buffer_set: bool,
    pub(super) exit_on_close: bool,
    pub(super) high: usize,
    pub(super) low: usize,
    pub(super) msgq_high: usize,
    pub(super) msgq_low: usize,
    /// As set: `-1` is infinity, and other negative values are very long.
    pub(super) send_timeout: i32,
    pub(super) send_timeout_close: bool,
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
            binary: false,
            deliver_port: false,
            active: ActiveMode::Passive,
            htype: pb::RAW,
            psize: 0,
            hsz: 0,
            bufsz: 9216,
            buffer_set: false,
            exit_on_close: true,
            high: 8192,
            low: 4096,
            msgq_high: 8192,
            msgq_low: 4096,
            send_timeout: -1,
            send_timeout_close: false,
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
            active: ActiveMode::Passive,
            delay_send: false,
            delimiter: b'\n',
            buffer_set: false,
            recv_cmsgflags: 0,
            debug: false,
            netns: None,
            ..self.clone()
        }
    }

    /// Whether data is delivered as binaries rather than byte lists.
    pub(super) const fn binary(&self) -> bool {
        self.binary
    }

    /// Whether data is delivered as `{S, {data, D}}` port messages.
    pub(super) const fn deliver_port(&self) -> bool {
        self.deliver_port
    }

    /// Whether the socket is in an active receive mode.
    pub(super) const fn is_active(&self) -> bool {
        self.active.is_active()
    }

    /// Whether the port exits when the peer closes.
    pub(super) const fn exit_on_close(&self) -> bool {
        self.exit_on_close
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

/// Options of other hosts that this one has not got: the driver ignores a set
/// and reads them as 0.
fn is_ignored(code: u8) -> bool {
    match code {
        PRIORITY => !cfg!(any(target_os = "linux", target_os = "android")),
        NOPUSH | REUSEPORT_LB => cfg!(target_vendor = "apple"),
        _ => false,
    }
}

/// The `setsockopt` level and name of a plain integer socket option, by family.
/// `None` for one this host has not got.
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
        #[cfg(any(target_os = "linux", target_os = "android"))]
        PRIORITY => so(SOL_SOCKET, SO_PRIORITY, true),
        TOS => so(IPPROTO_IP, IP_TOS, true),
        TCLASS => so(IPPROTO_IPV6, IPV6_TCLASS, true),
        TTL => so(IPPROTO_IP, IP_TTL, true),
        RECVTOS => so(IPPROTO_IP, IP_RECVTOS, true),
        RECVTCLASS => so(IPPROTO_IPV6, IPV6_RECVTCLASS, true),
        RECVTTL => so(IPPROTO_IP, IP_RECVTTL, true),
        NODELAY => so(IPPROTO_TCP, TCP_NODELAY, false),
        #[cfg(any(target_os = "linux", target_os = "android"))]
        NOPUSH => so(IPPROTO_TCP, TCP_CORK, false),
        #[cfg(target_os = "freebsd")]
        NOPUSH => so(IPPROTO_TCP, TCP_NOPUSH, false),
        KEEPCNT => so(IPPROTO_TCP, TCP_KEEPCNT, false),
        #[cfg(not(target_vendor = "apple"))]
        KEEPIDLE => so(IPPROTO_TCP, TCP_KEEPIDLE, false),
        KEEPINTVL => so(IPPROTO_TCP, TCP_KEEPINTVL, false),
        #[cfg(any(target_os = "linux", target_os = "android"))]
        USER_TIMEOUT => so(IPPROTO_TCP, TCP_USER_TIMEOUT, false),
        MULTICAST_TTL if inet6 => so(IPPROTO_IPV6, IPV6_MULTICAST_HOPS, false),
        MULTICAST_TTL => so(IPPROTO_IP, IP_MULTICAST_TTL, false),
        MULTICAST_LOOP if inet6 => so(IPPROTO_IPV6, IPV6_MULTICAST_LOOP, false),
        MULTICAST_LOOP => so(IPPROTO_IP, IP_MULTICAST_LOOP, false),
        V6ONLY => so(IPPROTO_IPV6, IPV6_V6ONLY, true),
        REUSEPORT => so(SOL_SOCKET, SO_REUSEPORT, false),
        // `SO_REUSEPORT` balances load on Linux.
        #[cfg(any(target_os = "linux", target_os = "android"))]
        REUSEPORT_LB => so(SOL_SOCKET, SO_REUSEPORT, false),
        #[cfg(target_os = "freebsd")]
        REUSEPORT_LB => so(SOL_SOCKET, SO_REUSEPORT_LB, false),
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
#[cfg(any(target_os = "linux", target_os = "android"))]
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

/// Hosts without `SO_PRIORITY` have nothing to restore.
#[cfg(not(any(target_os = "linux", target_os = "android")))]
fn set_with_prio_tos(fd: Option<&OwnedFd>, opt: &SockOpt, value: &[u8]) -> bool {
    setsockopt(fd, opt.level, opt.name, value).is_ok()
}

#[cfg(any(target_os = "linux", target_os = "android"))]
const IPV6_MEMBERSHIP: (i32, i32) = (libc::IPV6_ADD_MEMBERSHIP, libc::IPV6_DROP_MEMBERSHIP);
#[cfg(not(any(target_os = "linux", target_os = "android")))]
const IPV6_MEMBERSHIP: (i32, i32) = (libc::IPV6_JOIN_GROUP, libc::IPV6_LEAVE_GROUP);

/// Applies a SETOPTS buffer. `None` answers `einval`; options applied before the
/// failing one stay applied, as in the driver.
pub(super) fn set(desc: &mut Desc, cx: &mut Ctx<'_>, data: &[u8]) -> Option<SetTail> {
    let old_htype = desc.opts.htype;
    let old_active = desc.opts.active;
    let stream = desc.proto == InetProto::Tcp;
    // The driver learns its socket type (`stype`) when a socket is opened;
    // until then the options that depend on it are ignored.
    let typed = desc.family.is_some();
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
            MODE => o.binary = ival != MODE_LIST,
            DELIVER => o.deliver_port = ival == DELIVER_PORT,
            BUFFER => {
                o.bufsz = usize::try_from(ival.max(1)).unwrap_or(1);
                o.buffer_set = true;
            }
            ACTIVE => set_active(desc, cx, ival, &mut r)?,
            PACKET => o.htype = ival,
            PACKET_SIZE => o.psize = ival as u32,
            EXITONCLOSE => o.exit_on_close = ival != 0,
            HIWTRMRK | LOWTRMRK | SEND_TIMEOUT | SEND_TIMEOUT_CLOSE | DELAY_SEND
                if !(stream && typed) => {}
            HIWTRMRK => {
                o.high = usize::try_from(ival).unwrap_or(0);
                o.low = o.low.min(o.high);
            }
            LOWTRMRK => {
                o.low = usize::try_from(ival).unwrap_or(0);
                o.high = o.high.max(o.low);
            }
            MSGQ_HIWTRMRK | MSGQ_LOWTRMRK => {
                let v = usize::try_from(ival).ok().filter(|&v| v > 0)?;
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
            SEND_TIMEOUT => o.send_timeout = ival,
            SEND_TIMEOUT_CLOSE => o.send_timeout_close = ival != 0,
            DELAY_SEND => o.delay_send = ival != 0,
            SHOW_ECONNRESET if stream => o.show_econnreset = ival != 0,
            READ_AHEAD if stream => o.read_ahead = ival != 0,
            SHOW_ECONNRESET | READ_AHEAD => {}
            LINE_DELIM => o.delimiter = ival as u8,
            READ_PACKETS if !stream && typed => {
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
            // Elsewhere the option is unknown, as in OTP.
            #[cfg(any(target_os = "linux", target_os = "android"))]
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
            _ if is_ignored(code) => {}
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

/// `active`: `0` (false), `1` (true), `2` (once), or `<<3:32, N:16>>` (adds `N` to count).
fn set_active(desc: &mut Desc, cx: &mut Ctx<'_>, ival: i32, r: &mut Reader<'_>) -> Option<()> {
    let o = &mut desc.opts;
    match ival {
        active::PASSIVE => {
            o.active = ActiveMode::Passive;
            Some(())
        }
        active::TRUE => {
            o.active = ActiveMode::True;
            Some(())
        }
        active::ONCE => {
            o.active = ActiveMode::Once;
            Some(())
        }
        active::MULTI => {
            let n = i32::from(i16::from_be_bytes(r.take(2)?.try_into().ok()?));
            let cur = match o.active {
                ActiveMode::Multi(c) => i32::from(c),
                _ => 0,
            };
            let count = i16::try_from(cur + n).ok()?.max(0);
            if count == 0 {
                o.active = ActiveMode::Passive;
                desc.passive_message(cx);
            } else {
                o.active = ActiveMode::Multi(count);
            }
            Some(())
        }
        _ => None,
    }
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
            let (join, leave) = IPV6_MEMBERSHIP;
            let name = if add { join } else { leave };
            set_with_prio_tos(fd, &so(libc::IPPROTO_IPV6, name, false), &mreq);
            Some(false)
        }
        _ => None,
    }
}

fn set_tail(desc: &mut Desc, old_active: ActiveMode, old_htype: i32) -> SetTail {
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
        && old_active == ActiveMode::Passive
        && matches!(active, ActiveMode::Once | ActiveMode::Multi(_))
        && desc.opts.htype == old_htype
    {
        return SetTail::Recv;
    }
    if active.wire_code() != old_active.wire_code() {
        if active == ActiveMode::Passive && !stream {
            desc.timer = None;
        }
        if !desc.ignored {
            desc.sock_select(super::SEL_READ, active.is_active());
        }
    }
    if stream && active.is_active() {
        if old_active == ActiveMode::Passive {
            return SetTail::Deliver;
        }
        if desc.opts.htype != old_htype {
            return SetTail::Deliver;
        }
    }
    SetTail::Nothing
}

/// `PLACE_FOR`: whether `n` more bytes fit in a GETOPTS reply. Checked before
/// anything of that size is allocated.
fn place_for(out: &[u8], n: usize) -> Option<()> {
    (n <= INET_MAX_OPT_BUFFER - out.len()).then_some(())
}

/// Answers a GETOPTS buffer, or `None` for `einval`. Every option asked for
/// needs room for its code and value, also one that is then left out.
pub(super) fn get(desc: &Desc, data: &[u8]) -> Option<Vec<u8>> {
    let stream = desc.proto == InetProto::Tcp;
    // The driver learns its socket type (`stype`) when a socket is opened;
    // until then the options that depend on it are ignored.
    let typed = desc.family.is_some();
    let inet6 = desc.family == Some(super::Family::Inet6);
    let fd = desc.socket.as_deref();
    let o = &desc.opts;
    let mut out = vec![REP_OK];
    let mut r = Reader { data };
    while let Some(code) = r.u8() {
        place_for(&out, 5)?;
        let value: i32 = match code {
            BUFFER => o.bufsz as i32,
            HEADER => o.hsz as i32,
            MODE => {
                if o.binary {
                    MODE_BINARY
                } else {
                    MODE_LIST
                }
            }
            DELIVER => {
                if o.deliver_port {
                    DELIVER_PORT
                } else {
                    DELIVER_TERM
                }
            }
            ACTIVE => {
                out.push(code);
                out.extend_from_slice(&o.active.wire_code().to_be_bytes());
                if let ActiveMode::Multi(count) = o.active {
                    place_for(&out, 2)?;
                    out.extend_from_slice(&count.to_be_bytes());
                }
                continue;
            }
            PACKET => o.htype,
            PACKET_SIZE => o.psize as i32,
            EXITONCLOSE => i32::from(o.exit_on_close),
            HIWTRMRK | LOWTRMRK | SEND_TIMEOUT | SEND_TIMEOUT_CLOSE | DELAY_SEND
                if !(stream && typed) =>
            {
                continue;
            }
            HIWTRMRK => o.high as i32,
            LOWTRMRK => o.low as i32,
            SEND_TIMEOUT => o.send_timeout,
            SEND_TIMEOUT_CLOSE => i32::from(o.send_timeout_close),
            DELAY_SEND => i32::from(o.delay_send),
            MSGQ_HIWTRMRK => o.msgq_high.min(i32::MAX as usize) as i32,
            MSGQ_LOWTRMRK => o.msgq_low.min(i32::MAX as usize) as i32,
            NETNS => {
                let Some(path) = &o.netns else { continue };
                place_for(&out, 5 + path.len())?;
                out.push(code);
                out.extend_from_slice(&(path.len() as u32).to_be_bytes());
                out.extend_from_slice(path);
                continue;
            }
            SHOW_ECONNRESET | READ_AHEAD if !stream => continue,
            SHOW_ECONNRESET => i32::from(o.show_econnreset),
            READ_AHEAD => i32::from(o.read_ahead),
            READ_PACKETS if stream || !typed => continue,
            READ_PACKETS => o.read_packets as i32,
            EXCLUSIVEADDRUSE | NON_BLOCK_SEND => 0,
            DEBUG => i32::from(o.debug),
            LINGER => {
                let mut buf = [0u8; 8];
                let Some(fd) = fd else { continue };
                if raw_getsockopt_into(fd, libc::SOL_SOCKET, libc::SO_LINGER, &mut buf).is_err() {
                    continue;
                }
                place_for(&out, 5 + 4)?;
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
                place_for(&out, 5 + 4)?;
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
                let len = usize::try_from(r.i32()?).ok()?;
                let data = if has_data != 0 { r.take(len)? } else { &[] };
                place_for(&out, 13 + len)?;
                let mut buf = vec![0u8; len];
                buf[..data.len()].copy_from_slice(data);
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
            #[cfg(any(target_os = "linux", target_os = "android"))]
            BIND_TO_DEVICE => {
                let mut buf = [0u8; 16];
                place_for(&out, 5 + 16)?;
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
            _ if is_ignored(code) => 0,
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
    Some(out)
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
            ActiveMode::Once => self.opts.active = ActiveMode::Passive,
            ActiveMode::Multi(count) => {
                let next = count - 1;
                if next == 0 {
                    self.opts.active = ActiveMode::Passive;
                    self.passive_message(cx);
                } else {
                    self.opts.active = ActiveMode::Multi(next);
                }
            }
            ActiveMode::Passive | ActiveMode::True => {}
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
    use crate::port::inet::STATE_CONNECTED;
    use crate::port::inet::testing::Harness;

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
    fn documented_descriptor_options_round_trip_cleanly() {
        let harness = Harness::new();
        let mut cx = harness.ctx();
        let mut desc = Desc::new(InetProto::Tcp);
        let words = [
            (MODE, MODE_BINARY),
            (DELIVER, DELIVER_TERM),
            (PACKET, pb::FOUR),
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
        // Switching to `once` resets the multi counter.
        set(&mut desc, &mut cx, &rec(ACTIVE, active::ONCE));
        assert_eq!(desc.opts.active, ActiveMode::Once);
        // Unknown active codes are rejected with `einval`.
        assert_eq!(set(&mut desc, &mut cx, &rec(ACTIVE, -7)), None);
    }

    #[test]
    fn each_watermark_pushes_the_other_and_udp_has_none() {
        let harness = Harness::new();
        let mut cx = harness.ctx();
        let mut desc = Desc::new(InetProto::Tcp);
        desc.family = Some(crate::port::inet::Family::Inet);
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
    fn message_queue_watermarks_require_positive_integers() {
        let harness = Harness::new();
        let mut cx = harness.ctx();
        let mut desc = Desc::new(InetProto::Tcp);
        assert_eq!(set(&mut desc, &mut cx, &rec(MSGQ_HIWTRMRK, 0)), None);
        assert_eq!(set(&mut desc, &mut cx, &rec(MSGQ_HIWTRMRK, -1)), None);
        assert_eq!(set(&mut desc, &mut cx, &rec(MSGQ_HIWTRMRK, -2)), None);
        set(&mut desc, &mut cx, &rec(MSGQ_LOWTRMRK, 10));
        set(&mut desc, &mut cx, &rec(MSGQ_HIWTRMRK, 5));
        assert_eq!((desc.opts.msgq_high, desc.opts.msgq_low), (5, 5));
        assert_eq!(
            get_all(&desc, &[MSGQ_HIWTRMRK, MSGQ_LOWTRMRK]),
            Some([rec(MSGQ_HIWTRMRK, 5), rec(MSGQ_LOWTRMRK, 5)].concat())
        );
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
        desc.family = Some(crate::port::inet::Family::Inet);
        set(&mut desc, &mut cx, &rec(SEND_TIMEOUT, 250));
        assert_eq!(desc.opts.send_timeout, 250);
        set(&mut desc, &mut cx, &rec(SEND_TIMEOUT, -1));
        assert_eq!(desc.opts.send_timeout, -1);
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

    #[test]
    fn a_negative_send_timeout_is_kept_as_set() {
        let harness = Harness::new();
        let mut cx = harness.ctx();
        let mut desc = Desc::new(InetProto::Tcp);
        desc.family = Some(crate::port::inet::Family::Inet);
        for raw in [-2, i32::MIN] {
            set(&mut desc, &mut cx, &rec(SEND_TIMEOUT, raw));
            assert_eq!(
                get_all(&desc, &[SEND_TIMEOUT]),
                Some(rec(SEND_TIMEOUT, raw))
            );
        }
    }

    #[test]
    fn a_failed_setopts_keeps_the_options_before_the_failure() {
        let harness = Harness::new();
        let mut cx = harness.ctx();
        let mut desc = Desc::new(InetProto::Tcp);
        let data = [rec(BUFFER, 1234), rec(200, 1), rec(PACKET, pb::FOUR)].concat();
        assert_eq!(set(&mut desc, &mut cx, &data), None);
        assert_eq!((desc.opts.bufsz, desc.opts.htype), (1234, pb::RAW));
    }

    /// A GETOPTS `raw` record asking for `len` bytes.
    fn raw(has_data: u8, len: i32) -> Vec<u8> {
        let mut out = rec(RAW, libc::SOL_SOCKET);
        out.extend_from_slice(&libc::SO_KEEPALIVE.to_be_bytes());
        out.push(has_data);
        out.extend_from_slice(&len.to_be_bytes());
        out
    }

    #[test]
    fn getopts_refuses_a_reply_over_its_limit_before_building_it() {
        let mut desc = Desc::new(InetProto::Tcp);
        // Without a socket the option is left out, but its size still counts.
        assert_eq!(get_all(&desc, &raw(0, 65_522)), Some(Vec::new()));
        for len in [65_523, 65_536, i32::MAX, -1] {
            assert_eq!(get(&desc, &raw(0, len)), None, "{len}");
        }
        // What the reply already holds counts too.
        let after = |len| get_all(&desc, &[&[MODE][..], &raw(0, len)].concat());
        assert_eq!(after(65_517), Some(rec(MODE, MODE_LIST)));
        assert_eq!(after(65_518), None);
        // 13107 five-byte options fill the reply exactly.
        assert_eq!(get(&desc, &[MODE; 13_107]).map(|r| r.len()), Some(65_536));
        assert_eq!(get(&desc, &[MODE; 13_108]), None);

        // Any nonzero flag announces input data, which must be there.
        assert_eq!(desc.open(&mut Harness::new().ctx(), &[1, 1, 1]), [REP_OK]);
        assert_eq!(get(&desc, &raw(2, 4)), None);
        let reply = get_all(&desc, &[raw(2, 4), vec![0; 4]].concat()).expect("reply");
        assert_eq!(reply.len(), 13 + 4);
    }

    #[test]
    fn an_ipv6_multicast_interface_is_set_byte_swapped_as_in_otp() {
        let harness = Harness::new();
        let mut cx = harness.ctx();
        let mut desc = Desc::new(InetProto::Udp);
        if desc.open(&mut cx, &[2, 2, 2]) != [REP_OK] {
            return; // No IPv6 on this host.
        }
        let reply = |index: u32| {
            let gap = [&[MULTICAST_IF][..], &index.to_be_bytes()].concat();
            [gap, 2u32.to_be_bytes().to_vec(), rec(MODE, MODE_LIST)].concat()
        };
        // The value's network-order bytes are the index the kernel gets. This
        // one is no interface, and the failure is ignored.
        let none = i32::MAX.to_be();
        set(&mut desc, &mut cx, &rec(MULTICAST_IF, none)).expect("ok");
        assert_eq!(get_all(&desc, &[MULTICAST_IF, MODE]), Some(reply(0)));
        // Interface 1 is the loopback.
        set(&mut desc, &mut cx, &rec(MULTICAST_IF, 1u32.to_be() as i32)).expect("ok");
        assert_eq!(get_all(&desc, &[MULTICAST_IF, MODE]), Some(reply(1)));
    }
}
