//! Socket ancillary data: received control messages and message flags as
//! OTP terms, and `sendmsg` control lists as host control bytes.
//!
//! OTP: `prim_socket_nif.c` `esock_encode_cmsgs`, `esock_encode_msg_flags`,
//! and `esock_decode_cmsghdrs`; `prim_socket.erl` maps numeric levels.

use super::*;
use crate::net::raw_sockopt::{
    ReceivedMessage, SendControl, received_control_header, sockaddr_family,
};
use dreamvm_core_bif::BIF_RAW;

fn atom(env: &CoreBifEnv<'_, '_, '_>, name: &str) -> RawWord {
    RawWord::atom(env.meta.atoms.intern(name))
}

/// OTP's ancillary type name for a received `(level, type)` pair.
fn control_name(level: i32, kind: i32) -> Option<&'static str> {
    match level {
        libc::IPPROTO_IP => match kind {
            libc::IP_TOS => Some("tos"),
            libc::IP_TTL => Some("ttl"),
            libc::IP_RECVTTL => Some("recvttl"),
            libc::IP_PKTINFO => Some("pktinfo"),
            #[cfg(target_os = "linux")]
            libc::IP_ORIGDSTADDR => Some("origdstaddr"),
            libc::IP_RECVTOS => Some("recvtos"),
            #[cfg(target_os = "linux")]
            libc::IP_RECVERR => Some("recverr"),
            _ => None,
        },
        libc::IPPROTO_IPV6 => match kind {
            libc::IPV6_PKTINFO => Some("pktinfo"),
            libc::IPV6_HOPLIMIT => Some("hoplimit"),
            libc::IPV6_TCLASS => Some("tclass"),
            libc::IPV6_RECVTCLASS => Some("recvtclass"),
            #[cfg(target_os = "linux")]
            libc::IPV6_RECVERR => Some("recverr"),
            #[cfg(target_os = "linux")]
            libc::IPV6_FLOWINFO => Some("flowinfo"),
            _ => None,
        },
        libc::SOL_SOCKET => match kind {
            #[cfg(target_os = "linux")]
            libc::SCM_CREDENTIALS => Some("credentials"),
            libc::SCM_RIGHTS => Some("rights"),
            libc::SCM_TIMESTAMP => Some("timestamp"),
            #[cfg(target_os = "linux")]
            libc::SCM_TIMESTAMPNS => Some("timestampns"),
            _ => None,
        },
        _ => None,
    }
}

/// The control type a `sendmsg` names by atom at `level`.
fn control_kind(level: i32, name: &str) -> Option<i32> {
    let kinds: &[i32] = match level {
        libc::SOL_SOCKET => &[
            #[cfg(target_os = "linux")]
            libc::SCM_CREDENTIALS,
            libc::SCM_RIGHTS,
            libc::SCM_TIMESTAMP,
            #[cfg(target_os = "linux")]
            libc::SCM_TIMESTAMPNS,
        ],
        libc::IPPROTO_IP => &[
            libc::IP_TOS,
            libc::IP_TTL,
            libc::IP_RECVTTL,
            libc::IP_PKTINFO,
            #[cfg(target_os = "linux")]
            libc::IP_ORIGDSTADDR,
            libc::IP_RECVTOS,
            #[cfg(target_os = "linux")]
            libc::IP_RECVERR,
        ],
        libc::IPPROTO_IPV6 => &[
            libc::IPV6_PKTINFO,
            libc::IPV6_HOPLIMIT,
            libc::IPV6_TCLASS,
            libc::IPV6_RECVTCLASS,
            #[cfg(target_os = "linux")]
            libc::IPV6_RECVERR,
            #[cfg(target_os = "linux")]
            libc::IPV6_FLOWINFO,
        ],
        _ => &[],
    };
    kinds
        .iter()
        .copied()
        .find(|kind| control_name(level, *kind) == Some(name))
}

fn ipv4_tuple(env: &mut CoreBifEnv<'_, '_, '_>, bytes: &[u8]) -> RawWord {
    let [a, b, c, d] =
        [bytes[0], bytes[1], bytes[2], bytes[3]].map(|b| RawWord::small(i64::from(b)));
    alloc_tuple4_raw(env.ctx, a, b, c, d)
}

fn binary(env: &mut CoreBifEnv<'_, '_, '_>, bytes: &[u8]) -> RawWord {
    alloc_binary_raw(&mut env.ctx.heap, bytes)
}

fn map(env: &mut CoreBifEnv<'_, '_, '_>, pairs: &[(&str, RawWord)]) -> RawWord {
    let pairs: Vec<(RawWord, RawWord)> = pairs.iter().map(|(k, v)| (atom(env, k), *v)).collect();
    alloc_map_from_raw_pairs(env.ctx, &pairs)
}

fn ne_u32(bytes: &[u8]) -> u32 {
    u32::from_ne_bytes([bytes[0], bytes[1], bytes[2], bytes[3]])
}

/// A received native `sockaddr`, encoded as OTP's `esock_encode_sockaddr`.
pub(super) fn alloc_native_sockaddr(env: &mut CoreBifEnv<'_, '_, '_>, bytes: &[u8]) -> RawWord {
    let Some(header) = bytes.first_chunk() else {
        return binary(env, bytes);
    };
    let family = i32::from(sockaddr_family(*header));
    let address = match family {
        libc::AF_INET if bytes.len() >= 16 => Some(SockAddr::from(SocketAddrV4::new(
            Ipv4Addr::new(bytes[4], bytes[5], bytes[6], bytes[7]),
            u16::from_be_bytes([bytes[2], bytes[3]]),
        ))),
        libc::AF_INET6 if bytes.len() >= 28 => {
            let mut octets = [0u8; 16];
            octets.copy_from_slice(&bytes[8..24]);
            Some(SockAddr::from(SocketAddrV6::new(
                Ipv6Addr::from(octets),
                u16::from_be_bytes([bytes[2], bytes[3]]),
                ne_u32(&bytes[4..8]),
                ne_u32(&bytes[24..28]),
            )))
        }
        libc::AF_UNIX => return super::encode_local_sockaddr(env.ctx, env.meta.atoms, &bytes[2..]),
        _ => None,
    };
    if let Some(address) = address {
        return encode_sockaddr(env.ctx, env.meta.atoms, &address);
    }
    let family = match family {
        libc::AF_INET => atom(env, "inet"),
        libc::AF_INET6 => atom(env, "inet6"),
        libc::AF_UNSPEC => atom(env, "unspec"),
        other => RawWord::small(i64::from(other)),
    };
    let addr = binary(env, &bytes[2..]);
    map(env, &[("addr", addr), ("family", family)])
}

const TIMEVAL_SIZE: usize = std::mem::size_of::<libc::timeval>();
const TIMEVAL_SEC: usize = std::mem::offset_of!(libc::timeval, tv_sec);
const TIMEVAL_USEC: usize = std::mem::offset_of!(libc::timeval, tv_usec);

const fn field_size<T, F>(_: fn(&T) -> &F) -> usize {
    std::mem::size_of::<F>()
}

const TIMEVAL_SEC_SIZE: usize = field_size(|tv: &libc::timeval| &tv.tv_sec);
const TIMEVAL_USEC_SIZE: usize = field_size(|tv: &libc::timeval| &tv.tv_usec);

fn decode_timeval(data: &[u8]) -> Option<(i64, i64)> {
    let data = data.get(..TIMEVAL_SIZE)?;
    let signed = |field: &[u8]| match field.len() {
        4 => Some(i64::from(i32::from_ne_bytes(field.try_into().ok()?))),
        8 => Some(i64::from_ne_bytes(field.try_into().ok()?)),
        _ => None,
    };
    Some((
        signed(&data[TIMEVAL_SEC..TIMEVAL_SEC + TIMEVAL_SEC_SIZE])?,
        signed(&data[TIMEVAL_USEC..TIMEVAL_USEC + TIMEVAL_USEC_SIZE])?,
    ))
}

fn encode_timeval(seconds: i64, micros: i64) -> Option<Vec<u8>> {
    let mut data = vec![0; TIMEVAL_SIZE];
    let write = |field: &mut [u8], value: i64| {
        match field.len() {
            4 => field.copy_from_slice(&i32::try_from(value).ok()?.to_ne_bytes()),
            8 => field.copy_from_slice(&value.to_ne_bytes()),
            _ => return None,
        }
        Some(())
    };
    write(
        &mut data[TIMEVAL_SEC..TIMEVAL_SEC + TIMEVAL_SEC_SIZE],
        seconds,
    )?;
    write(
        &mut data[TIMEVAL_USEC..TIMEVAL_USEC + TIMEVAL_USEC_SIZE],
        micros,
    )?;
    Some(data)
}

fn alloc_recverr(env: &mut CoreBifEnv<'_, '_, '_>, data: &[u8]) -> RawWord {
    let errno = ne_u32(&data[..4]);
    let error = atom(env, io_reason(&io::Error::from_raw_os_error(errno as i32)));
    let (origin_number, type_number, code_number) = (data[4], data[5], data[6]);
    let origin = match origin_number {
        0 => Some("none"),
        1 => Some("local"),
        2 => Some("icmp"),
        3 => Some("icmp6"),
        4 => Some("txstatus"),
        5 => Some("zerocopy"),
        6 => Some("txtime"),
        _ => None,
    };
    let kind = match (origin_number, type_number) {
        (2, 3) | (3, 1) => Some("dest_unreach"),
        (2, 11) | (3, 3) => Some("time_exceeded"),
        (3, 2) => Some("pkt_toobig"),
        _ => None,
    };
    let code = match (origin_number, type_number, code_number) {
        (2, 3, 0) => Some("net_unreach"),
        (2, 3, 1) => Some("host_unreach"),
        (2, 3, 3) => Some("port_unreach"),
        (2, 3, 4) => Some("frag_needed"),
        (2, 3, 6) => Some("net_unknown"),
        (2, 3, 7) => Some("host_unknown"),
        (3, 1, 0) => Some("noroute"),
        (3, 1, 1) => Some("adm_prohibited"),
        (3, 1, 2) => Some("not_neighbour"),
        (3, 1, 3) => Some("addr_unreach"),
        (3, 1, 4) => Some("port_unreach"),
        (3, 1, 5) => Some("policy_fail"),
        (3, 1, 6) => Some("reject_route"),
        _ => None,
    };
    let name_or = |name: Option<&str>, number: u8| match name {
        Some(name) => atom(env, name),
        None => RawWord::small(i64::from(number)),
    };
    let origin = name_or(origin, origin_number);
    let kind = name_or(kind, type_number);
    let code = name_or(code, code_number);
    let info = alloc_u64_word(&mut env.ctx.heap, u64::from(ne_u32(&data[8..12])));
    let value = alloc_u64_word(&mut env.ctx.heap, u64::from(ne_u32(&data[12..16])));
    let mut pairs = vec![
        ("code", code),
        ("data", value),
        ("error", error),
        ("info", info),
        ("origin", origin),
        ("type", kind),
    ];
    if data.len() > 16 {
        let offender = alloc_native_sockaddr(env, &data[16..]);
        pairs.push(("offender", offender));
    }
    map(env, &pairs)
}

/// The decoded `value` of one received control message, when OTP decodes it.
fn control_value(
    env: &mut CoreBifEnv<'_, '_, '_>,
    level: i32,
    name: Option<&str>,
    data: &[u8],
) -> Option<RawWord> {
    Some(match (level, name?) {
        (libc::IPPROTO_IP, "tos" | "recvtos") if !data.is_empty() => {
            alloc_ip_tos_map(env.ctx, env.meta.atoms, i32::from(data[0]))
        }
        (libc::IPPROTO_IP, "recvttl") if !data.is_empty() => RawWord::small(i64::from(data[0])),
        (libc::IPPROTO_IP, "ttl")
        | (libc::IPPROTO_IPV6, "hoplimit" | "tclass" | "recvtclass" | "flowinfo")
            if data.len() >= 4 =>
        {
            RawWord::small(i64::from(i32::from_ne_bytes([
                data[0], data[1], data[2], data[3],
            ])))
        }
        (libc::IPPROTO_IP, "pktinfo") if data.len() >= 12 => {
            let ifindex = alloc_u64_word(&mut env.ctx.heap, u64::from(ne_u32(&data[..4])));
            let spec_dst = ipv4_tuple(env, &data[4..8]);
            let addr = ipv4_tuple(env, &data[8..12]);
            map(
                env,
                &[("addr", addr), ("ifindex", ifindex), ("spec_dst", spec_dst)],
            )
        }
        (libc::IPPROTO_IPV6, "pktinfo") if data.len() >= 20 => {
            let segments: Vec<BifVal<'_>> = data[..16]
                .as_chunks::<2>()
                .0
                .iter()
                .map(|pair| {
                    env.ctx
                        .brand_raw(RawWord::small(i64::from(u16::from_be_bytes([
                            pair[0], pair[1],
                        ]))))
                })
                .collect();
            let addr = env.ctx.tuple(&segments).raw(BIF_RAW);
            let ifindex = alloc_u64_word(&mut env.ctx.heap, u64::from(ne_u32(&data[16..20])));
            map(env, &[("addr", addr), ("ifindex", ifindex)])
        }
        (libc::IPPROTO_IP, "origdstaddr") => alloc_native_sockaddr(env, data),
        (libc::IPPROTO_IP | libc::IPPROTO_IPV6, "recverr") if data.len() >= 16 => {
            alloc_recverr(env, data)
        }
        (libc::SOL_SOCKET, "timestamp") => {
            let (seconds, micros) = decode_timeval(data)?;
            let seconds = alloc_i64_word(&mut env.ctx.heap, seconds);
            let micros = alloc_i64_word(&mut env.ctx.heap, micros);
            map(env, &[("sec", seconds), ("usec", micros)])
        }
        (libc::SOL_SOCKET, "timestampns")
            if data.len() >= 2 * std::mem::size_of::<libc::c_long>() =>
        {
            let width = std::mem::size_of::<libc::c_long>();
            // `c_long` is narrower than `i64` on 32-bit hosts.
            #[allow(clippy::useless_conversion)]
            let field = |at: usize| {
                let mut bytes = [0u8; std::mem::size_of::<libc::c_long>()];
                bytes.copy_from_slice(&data[at..at + width]);
                i64::from(libc::c_long::from_ne_bytes(bytes))
            };
            let seconds = alloc_i64_word(&mut env.ctx.heap, field(0));
            let fraction = alloc_i64_word(&mut env.ctx.heap, field(width));
            map(env, &[("sec", seconds), ("nsec", fraction)])
        }
        _ => return None,
    })
}

/// Where a control message buffer came from, which decides how OTP encodes
/// it.
#[derive(Clone, Copy, PartialEq, Eq)]
enum ControlSource {
    /// A `recvmsg` `ctrl` list: protocol levels are named, and a header that
    /// overruns the buffer ends the list with `bad_data`.
    Received,
    /// `{ip, pktoptions}` (`esock_getopt_pktoptions`): `esock_encode_level`
    /// names only `SOL_SOCKET`, and an overrunning header just ends the list.
    PktOptions,
}

/// The `ctrl` list of a received message, or the value of `{ip, pktoptions}`.
fn alloc_controls(
    env: &mut CoreBifEnv<'_, '_, '_>,
    bytes: &[u8],
    source: ControlSource,
) -> RawWord {
    let mut values = Vec::new();
    let mut offset = 0usize;
    while let Some(header) = received_control_header(bytes, offset) {
        let Ok(header) = header else {
            if source == ControlSource::Received {
                values.push(atom(env, "bad_data"));
            }
            break;
        };
        let level = match (header.level, source) {
            (libc::SOL_SOCKET, _) => atom(env, "socket"),
            (libc::IPPROTO_IP, ControlSource::Received) => atom(env, "ip"),
            (libc::IPPROTO_IPV6, ControlSource::Received) => atom(env, "ipv6"),
            (other, _) => RawWord::small(i64::from(other)),
        };
        let name = control_name(header.level, header.kind);
        let kind = match name {
            Some(name) => atom(env, name),
            None => RawWord::small(i64::from(header.kind)),
        };
        let data = &bytes[header.data];
        let value = control_value(env, header.level, name, data);
        let data = binary(env, data);
        let mut pairs = vec![("data", data), ("level", level), ("type", kind)];
        if let Some(value) = value {
            pairs.push(("value", value));
        }
        values.push(map(env, &pairs));
        offset = header.next;
    }
    alloc_list_words(env.ctx, &values)
}

/// The `{ip, pktoptions}` value: the control messages the kernel reported.
pub(super) fn alloc_pktoptions(env: &mut CoreBifEnv<'_, '_, '_>, bytes: &[u8]) -> RawWord {
    alloc_controls(env, bytes, ControlSource::PktOptions)
}

/// Received message flags: known names, then any remaining bits as an integer.
fn alloc_msg_flags(env: &mut CoreBifEnv<'_, '_, '_>, mut flags: i32) -> RawWord {
    let mut values = Vec::new();
    for (name, mask) in MSG_FLAG_TABLE {
        if *mask != 0 && flags & mask == *mask {
            flags &= !mask;
            values.push(atom(env, name));
        }
    }
    if flags != 0 {
        values.push(RawWord::small(i64::from(flags)));
    }
    alloc_list_words(env.ctx, &values)
}

/// OTP's `msg_recv()` map; `addr` is present only when the kernel reported one.
pub(super) fn alloc_received_message(
    env: &mut CoreBifEnv<'_, '_, '_>,
    bytes: &[u8],
    message: &ReceivedMessage,
) -> RawWord {
    let data = binary(env, bytes);
    let iov = alloc_list_words(env.ctx, &[data]);
    let ctrl = alloc_controls(env, &message.control, ControlSource::Received);
    let flags = alloc_msg_flags(env, message.flags);
    let mut pairs = Vec::with_capacity(4);
    if !message.address.is_empty() {
        pairs.push(("addr", alloc_native_sockaddr(env, &message.address)));
    }
    pairs.extend([("ctrl", ctrl), ("flags", flags), ("iov", iov)]);
    map(env, &pairs)
}

fn scalar_int(env: &CoreBifEnv<'_, '_, '_>, w: RawWord) -> Option<i32> {
    read_int_i64(&env.ctx.heap, w).and_then(|v| i32::try_from(v).ok())
}

fn send_tos(env: &CoreBifEnv<'_, '_, '_>, w: RawWord) -> Option<i32> {
    if let Some(value) = scalar_int(env, w) {
        return Some(value);
    }
    decode_structured_int(env, ("ip", "tos"), w)
}

/// The payload of one `sendmsg` control map; OTP: `esock_cmsg_encode_*`.
fn send_payload(
    env: &CoreBifEnv<'_, '_, '_>,
    level: i32,
    kind_w: RawWord,
    control_w: RawWord,
) -> Option<Vec<u8>> {
    match (
        map_field(env, control_w, "data"),
        map_field(env, control_w, "value"),
    ) {
        (Some(data), None) => {
            // `decode_cmsghdr_data` takes iodata first (`GET_BIN`).
            if let Ok(bytes) = read_iodata(env.ctx, data, MAX_INET_IO_BYTES) {
                return Some(bytes);
            }
            let number = read_bool(data)
                .map(i32::from)
                .or_else(|| scalar_int(env, data))?;
            Some(number.to_ne_bytes().to_vec())
        }
        (None, Some(value)) => {
            let name = atom_name_owned(env.meta.atoms, kind_w)?;
            match (level, name.as_str()) {
                (libc::IPPROTO_IP, "ttl") | (libc::IPPROTO_IPV6, "hoplimit" | "tclass") => {
                    Some(scalar_int(env, value)?.to_ne_bytes().to_vec())
                }
                (libc::IPPROTO_IP, "tos") => Some(send_tos(env, value)?.to_ne_bytes().to_vec()),
                (libc::SOL_SOCKET, name @ ("timestamp" | "timestampns")) => {
                    let fraction_key = if name == "timestamp" { "usec" } else { "nsec" };
                    let seconds = read_int_i64(&env.ctx.heap, map_field(env, value, "sec")?)?;
                    let fraction =
                        read_int_i64(&env.ctx.heap, map_field(env, value, fraction_key)?)?;
                    if name == "timestamp" {
                        return encode_timeval(seconds, fraction);
                    }
                    // SCM_TIMESTAMPNS uses Linux's timespec layout.
                    let seconds = libc::time_t::try_from(seconds).ok()?;
                    let fraction = libc::c_long::try_from(fraction).ok()?;
                    let mut bytes = seconds.to_ne_bytes().to_vec();
                    bytes.extend_from_slice(&fraction.to_ne_bytes());
                    Some(bytes)
                }
                _ => None,
            }
        }
        _ => None,
    }
}

/// Encode a `sendmsg` `ctrl` list within `capacity` bytes. `None` is OTP's
/// `{invalid, ctrl}`.
pub(super) fn encode_send_controls(
    env: &CoreBifEnv<'_, '_, '_>,
    list_w: RawWord,
    capacity: usize,
) -> Option<Vec<u8>> {
    let mut controls = Vec::new();
    let mut cur = list_w;
    while let Some((hd, tl)) = env.ctx.as_cons(env.ctx.brand_raw(cur)) {
        let control_w = hd.raw(BIF_RAW);
        let level_w = map_field(env, control_w, "level")?;
        let level = match atom_name_owned(env.meta.atoms, level_w).as_deref() {
            Some("socket") => libc::SOL_SOCKET,
            Some("ip") => libc::IPPROTO_IP,
            Some("ipv6") => libc::IPPROTO_IPV6,
            Some(_) => return None,
            None => scalar_int(env, level_w)?,
        };
        let kind_w = map_field(env, control_w, "type")?;
        let kind = match atom_name_owned(env.meta.atoms, kind_w) {
            Some(name) => control_kind(level, &name)?,
            None => scalar_int(env, kind_w)?,
        };
        let data = send_payload(env, level, kind_w, control_w)?;
        controls.push(SendControl { level, kind, data });
        cur = tl.raw(BIF_RAW);
    }
    if cur != RawWord::NIL {
        return None;
    }
    crate::net::raw_sockopt::sendmsg_control(&controls, capacity)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(any(
        target_vendor = "apple",
        target_os = "freebsd",
        target_os = "netbsd",
        target_os = "openbsd",
        target_os = "dragonfly"
    ))]
    #[test]
    fn sockaddr_family_uses_the_bsd_family_byte() {
        assert_eq!(sockaddr_family([16, 2]), libc::AF_INET as u16);
        assert_eq!(
            sockaddr_family([28, libc::AF_INET6 as u8]),
            libc::AF_INET6 as u16
        );
    }

    #[test]
    fn timeval_uses_native_field_widths_and_ignores_padding() {
        let original = libc::timeval {
            tv_sec: 123,
            tv_usec: 456_789,
        };
        let seconds = original.tv_sec.to_ne_bytes();
        let micros = original.tv_usec.to_ne_bytes();
        let end = TIMEVAL_USEC + micros.len();
        let mut data = vec![0xa5; TIMEVAL_SIZE];
        data[TIMEVAL_SEC..TIMEVAL_SEC + seconds.len()].copy_from_slice(&seconds);
        data[TIMEVAL_USEC..end].copy_from_slice(&micros);
        assert_eq!(decode_timeval(&data), Some((123, 456_789)));
        assert_eq!(decode_timeval(&data[..TIMEVAL_SIZE - 1]), None);

        data[seconds.len()..TIMEVAL_USEC].fill(0);
        data[end..].fill(0);
        assert_eq!(encode_timeval(123, 456_789), Some(data));
    }
}
