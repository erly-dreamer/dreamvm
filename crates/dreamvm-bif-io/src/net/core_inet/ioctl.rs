//! `prim_socket:nif_ioctl/2,3,4`: device control on a socket's descriptor.
//!
//! `prim_socket.erl` has already mapped the public request name to its
//! number. OTP: `prim_socket_nif.c` `nif_ioctl` and the `essio_ioctl_*`
//! request handlers.

use super::*;
use crate::net::socket_ioctl::{
    IOCTL_FLAGS, IOCTL_REQUESTS, IoctlRead, IoctlShape, IoctlWrite, hardware_family,
    ioctl_by_index, ioctl_by_name, ioctl_nullary, ioctl_set, ioctl_set_flags,
};
use dreamvm_core_bif::BIF_RAW;

/// The request named by argument 1 among `shapes`: `Ok(None)` for a number
/// this host does not serve, `Err` (badarg) for anything that is not an
/// unsigned long (`GET_ULONG`).
fn request(
    env: &CoreBifEnv<'_, '_, '_>,
    w: RawWord,
    shapes: &[IoctlShape],
) -> Result<Option<(&'static str, libc::c_ulong)>, BifErr> {
    let number = to_u64_in_heap(&env.ctx.heap, w)
        .and_then(|v| libc::c_ulong::try_from(v).ok())
        .ok_or(BifErr::BadArg)?;
    Ok(IOCTL_REQUESTS
        .iter()
        .find(|(_, code, shape)| *code == number && shapes.contains(shape))
        .map(|(name, code, _)| (*name, *code)))
}

/// Run `op` on the socket's descriptor, or name why it cannot run.
fn with_fd<T>(
    res: &CoreSocketResource,
    op: impl FnOnce(i32) -> io::Result<T>,
) -> Result<T, &'static str> {
    let guard = res
        .inner
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let Some(sock) = guard.as_ref() else {
        return Err("closed");
    };
    op(sock.as_raw_fd()).map_err(|e| io_reason(&e))
}

/// An interface name: a proper list of bytes.
fn interface_name(env: &CoreBifEnv<'_, '_, '_>, w: RawWord) -> Result<Vec<u8>, BifErr> {
    let mut bytes = Vec::new();
    let mut cur = w;
    while let Some((hd, tl)) = env.ctx.as_cons(env.ctx.brand_raw(cur)) {
        if bytes.len() >= 65_536 {
            return Err(BifErr::SystemLimit);
        }
        let byte = hd
            .raw(BIF_RAW)
            .as_small()
            .and_then(|v| u8::try_from(v).ok())
            .ok_or(BifErr::BadArg)?;
        bytes.push(byte);
        cur = tl.raw(BIF_RAW);
    }
    if cur != RawWord::NIL {
        return Err(BifErr::BadArg);
    }
    Ok(bytes)
}

fn charlist(env: &mut CoreBifEnv<'_, '_, '_>, bytes: &[u8]) -> RawWord {
    env.ctx.heap.alloc_byte_list(bytes)
}

fn atom(env: &CoreBifEnv<'_, '_, '_>, name: &str) -> RawWord {
    RawWord::atom(env.meta.atoms.intern(name))
}

fn map(env: &mut CoreBifEnv<'_, '_, '_>, pairs: &[(&str, RawWord)]) -> RawWord {
    let pairs: Vec<(RawWord, RawWord)> = pairs.iter().map(|(k, v)| (atom(env, k), *v)).collect();
    alloc_map_from_raw_pairs(env.ctx, &pairs)
}

/// An `ifreq` `struct sockaddr`, as `esock_encode_sockaddr` renders it.
fn sockaddr(env: &mut CoreBifEnv<'_, '_, '_>, raw: [u8; 16]) -> RawWord {
    let family = u16::from_ne_bytes([raw[0], raw[1]]);
    let port = RawWord::small(i64::from(u16::from_be_bytes([raw[2], raw[3]])));
    match i32::from(family) {
        libc::AF_INET => {
            let [a, b, c, d] =
                [raw[4], raw[5], raw[6], raw[7]].map(|b| RawWord::small(i64::from(b)));
            let addr = alloc_tuple4_raw(env.ctx, a, b, c, d);
            let family = atom(env, "inet");
            map(env, &[("addr", addr), ("family", family), ("port", port)])
        }
        libc::AF_INET6 => {
            // The 16-byte ifreq field holds only the first half of the address.
            let mut octets = [0u8; 16];
            octets[..8].copy_from_slice(&raw[8..16]);
            let segments: Vec<BifVal<'_>> = octets
                .as_chunks::<2>()
                .0
                .iter()
                .map(|pair| {
                    env.ctx
                        .brand_raw(RawWord::small(i64::from(u16::from_be_bytes(*pair))))
                })
                .collect();
            let addr = env.ctx.tuple(&segments).raw(BIF_RAW);
            let family = atom(env, "inet6");
            let zero = RawWord::small(0);
            map(
                env,
                &[
                    ("addr", addr),
                    ("family", family),
                    ("flowinfo", zero),
                    ("port", port),
                    ("scope_id", zero),
                ],
            )
        }
        other => {
            let addr = alloc_binary_raw(&mut env.ctx.heap, &raw[2..]);
            map(
                env,
                &[("addr", addr), ("family", RawWord::small(i64::from(other)))],
            )
        }
    }
}

fn alloc_read(env: &mut CoreBifEnv<'_, '_, '_>, read: IoctlRead) -> RawWord {
    match read {
        IoctlRead::Integer(value) => RawWord::small(i64::from(value)),
        IoctlRead::Boolean(value) => RawWord::atom(if value { ATOM_TRUE } else { ATOM_FALSE }),
        IoctlRead::InterfaceName(bytes) => charlist(env, &bytes),
        IoctlRead::Flags(flags) => {
            let mut remaining = i32::from(flags) & 0xffff;
            let mut values = Vec::new();
            for (name, bit) in IOCTL_FLAGS {
                if *bit != 0 && remaining & *bit == *bit {
                    remaining &= !*bit;
                    values.push(atom(env, name));
                }
            }
            if remaining != 0 {
                values.push(RawWord::small(i64::from(remaining as i16)));
            }
            alloc_list_words(env.ctx, &values)
        }
        IoctlRead::Sockaddr(raw) => sockaddr(env, raw),
        IoctlRead::HardwareAddress(raw) => {
            let number = u16::from_ne_bytes([raw[0], raw[1]]);
            let family = match hardware_family(number) {
                Some(name) => atom(env, name),
                None => RawWord::small(i64::from(number)),
            };
            let addr = alloc_binary_raw(&mut env.ctx.heap, &raw[2..]);
            map(env, &[("addr", addr), ("family", family)])
        }
        IoctlRead::DeviceMap(data) => {
            let word = |at: usize| {
                let mut buf = [0u8; 8];
                buf.copy_from_slice(&data[at..at + 8]);
                u64::from_ne_bytes(buf)
            };
            let base_addr = RawWord::small(i64::from(u16::from_ne_bytes([data[16], data[17]])));
            let dma = RawWord::small(i64::from(data[19]));
            let irq = RawWord::small(i64::from(data[18]));
            let mem_end = alloc_u64_word(&mut env.ctx.heap, word(8));
            let mem_start = alloc_u64_word(&mut env.ctx.heap, word(0));
            let port = RawWord::small(i64::from(data[20]));
            map(
                env,
                &[
                    ("base_addr", base_addr),
                    ("dma", dma),
                    ("irq", irq),
                    ("mem_end", mem_end),
                    ("mem_start", mem_start),
                    ("port", port),
                ],
            )
        }
        IoctlRead::Interfaces(entries) => {
            let mut items = Vec::with_capacity(entries.len());
            for (name, raw) in entries {
                let addr = sockaddr(env, raw);
                let name = charlist(env, &name);
                items.push(map(env, &[("addr", addr), ("name", name)]));
            }
            alloc_list_words(env.ctx, &items)
        }
    }
}

fn read_result<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    result: Result<IoctlRead, &'static str>,
) -> BifRet<'call> {
    match result {
        Ok(read) => {
            let value = alloc_read(env, read);
            alloc_ok_tuple(env.ctx, value)
        }
        Err(reason) => alloc_error_atom(env.ctx, env.meta.atoms, reason),
    }
}

/// `prim_socket:nif_ioctl/2` (`(SRef, Request)`): `nread`, `atmark`, `gifconf`.
pub fn cbif_prim_socket_nif_ioctl_2<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [sock_v, req_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let request = match request(env, req_v.raw(BIF_RAW), &[IoctlShape::Nullary]) {
        Ok(request) => request,
        Err(e) => return BifRet::err(e),
    };
    let (_id, res) = match resolve_socket_resource(env.ctx, env.meta.atoms, sock_v.raw(BIF_RAW)) {
        Ok(p) => p,
        Err(ret) => return ret,
    };
    let Some((name, code)) = request else {
        return alloc_error_atom(env.ctx, env.meta.atoms, "enotsup");
    };
    let result = with_fd(&res, |fd| ioctl_nullary(fd, name, code));
    read_result(env, result)
}

/// `prim_socket:nif_ioctl/3` (`(SRef, Request, IndexOrName)`): interface reads.
pub fn cbif_prim_socket_nif_ioctl_3<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [sock_v, req_v, arg_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let request = match request(
        env,
        req_v.raw(BIF_RAW),
        &[IoctlShape::Index, IoctlShape::Name],
    ) {
        Ok(request) => request,
        Err(e) => return BifRet::err(e),
    };
    let (_id, res) = match resolve_socket_resource(env.ctx, env.meta.atoms, sock_v.raw(BIF_RAW)) {
        Ok(p) => p,
        Err(ret) => return ret,
    };
    let Some((name, code)) = request else {
        return alloc_error_atom(env.ctx, env.meta.atoms, "enotsup");
    };
    let result = if name == "gifname" {
        let Some(index) = arg_v
            .raw(BIF_RAW)
            .as_small()
            .and_then(|v| i32::try_from(v).ok())
        else {
            return BifRet::err(BifErr::BadArg);
        };
        with_fd(&res, |fd| ioctl_by_index(fd, code, index))
    } else {
        let interface = match interface_name(env, arg_v.raw(BIF_RAW)) {
            Ok(interface) => interface,
            Err(e) => return BifRet::err(e),
        };
        with_fd(&res, |fd| ioctl_by_name(fd, name, code, &interface))
    };
    read_result(env, result)
}

/// The `ifreq` sockaddr an `ioctl/4` address request writes; OTP:
/// `esock_decode_sockaddr` into the 16-byte `ifr_addr` field.
fn decode_sockaddr_field(env: &CoreBifEnv<'_, '_, '_>, w: RawWord) -> Option<[u8; 16]> {
    let small = |key: &str| {
        map_field(env, w, key)
            .filter(|v| is_immediate_word(*v))
            .and_then(RawWord::as_small)
    };
    let family_w = map_field(env, w, "family")?;
    let (family, native) = match atom_name_owned(env.meta.atoms, family_w).as_deref() {
        Some("inet") => (libc::AF_INET, false),
        Some("inet6") => (libc::AF_INET6, false),
        Some("local") => (libc::AF_UNIX, false),
        Some("unspec") => (libc::AF_UNSPEC, true),
        Some(_) => return None,
        // An integer family takes the native path even when it names a known
        // atom-backed family (`esock_decode_domain`).
        None => (i32::try_from(small("family")?).ok()?, true),
    };
    let mut raw = [0u8; 16];
    raw[..2].copy_from_slice(&(family as u16).to_ne_bytes());
    match (native, family) {
        (false, libc::AF_INET) => {
            let port = i32::try_from(small("port")?).ok()? as u16;
            raw[2..4].copy_from_slice(&port.to_be_bytes());
            raw[4..8].copy_from_slice(&decode_ipv4_option_address(
                env,
                map_field(env, w, "addr")?,
            )?);
        }
        (false, libc::AF_INET6) => {
            let port = i32::try_from(small("port")?).ok()? as u16;
            raw[2..4].copy_from_slice(&port.to_be_bytes());
            raw[4..8].copy_from_slice(&u32::try_from(small("flowinfo")?).ok()?.to_ne_bytes());
            // `scope_id` is checked as OTP's decoder does, then dropped:
            // DREAM sends the request as a 16-byte `ifreq` address, which has
            // no room for it.
            u32::try_from(small("scope_id")?).ok()?;
            let addr = map_field(env, w, "addr")?;
            if !(atom_eq(env.meta.atoms, addr, "any") || atom_eq(env.meta.atoms, addr, "loopback"))
            {
                // Only the first half fits Linux's ifreq sockaddr field.
                let parts = read_tuple(&env.ctx.heap, addr)?;
                if parts.len() != 8 {
                    return None;
                }
                for (index, part) in parts.iter().enumerate() {
                    let part =
                        read_int_i64(&env.ctx.heap, *part).and_then(|v| u16::try_from(v).ok())?;
                    if index < 4 {
                        raw[8 + 2 * index..10 + 2 * index].copy_from_slice(&part.to_be_bytes());
                    }
                }
            }
        }
        (false, libc::AF_UNIX) => {
            let path = read_bin_bytes(&env.ctx.heap, map_field(env, w, "path")?)?;
            if path.is_empty() || path.len() > 108 {
                return None;
            }
            let len = path.len().min(14);
            raw[2..2 + len].copy_from_slice(&path[..len]);
        }
        _ => {
            let addr = read_bin_bytes(&env.ctx.heap, map_field(env, w, "addr")?)?;
            if addr.len() > 126 {
                return None;
            }
            let len = addr.len().min(14);
            raw[2..2 + len].copy_from_slice(&addr[..len]);
        }
    }
    Some(raw)
}

/// `sifflags` `(mask, set)` changes in key order; OTP's map iterator visits
/// the integer keys in term order, and overlapping masks depend on it.
fn flag_changes(env: &CoreBifEnv<'_, '_, '_>, w: RawWord) -> Result<Vec<(i32, bool)>, BifErr> {
    if !is_map_word(env, w) {
        return Err(BifErr::BadArg);
    }
    let read = turn_read_for(&env.ctx.heap);
    let mut changes = Vec::new();
    for (k, v) in collect_map_pairs(&read, w) {
        let mask = (is_immediate_word(k))
            .then(|| k.as_small())
            .flatten()
            .and_then(|v| i32::try_from(v).ok())
            .ok_or(BifErr::BadArg)?;
        changes.push((mask, read_bool(v) == Some(true)));
    }
    changes.sort_by_key(|(mask, _)| *mask);
    Ok(changes)
}

/// Whether `w` is the `{error, {invalid, {ioctl_flag, _}}}` that the loaded
/// OTP encoder forwards as the flags argument; OTP returns it unchanged.
fn encoded_flag_error(env: &CoreBifEnv<'_, '_, '_>, w: RawWord) -> bool {
    let tagged = |w: RawWord, tag: &str| -> Option<RawWord> {
        match read_tuple(&env.ctx.heap, w)? {
            [t, inner] if atom_eq(env.meta.atoms, *t, tag) => Some(*inner),
            _ => None,
        }
    };
    tagged(w, "error")
        .and_then(|w| tagged(w, "invalid"))
        .and_then(|w| tagged(w, "ioctl_flag"))
        .is_some()
}

/// `prim_socket:nif_ioctl/4` (`(SRef, Request, Name, Value)`): interface writes.
pub fn cbif_prim_socket_nif_ioctl_4<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [sock_v, req_v, name_v, value_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let request = match request(env, req_v.raw(BIF_RAW), &[IoctlShape::Set]) {
        Ok(request) => request,
        Err(e) => return BifRet::err(e),
    };
    let (_id, res) = match resolve_socket_resource(env.ctx, env.meta.atoms, sock_v.raw(BIF_RAW)) {
        Ok(p) => p,
        Err(ret) => return ret,
    };
    let Some((name, code)) = request else {
        return alloc_error_atom(env.ctx, env.meta.atoms, "enotsup");
    };
    let interface = match interface_name(env, name_v.raw(BIF_RAW)) {
        Ok(interface) => interface,
        Err(e) => return BifRet::err(e),
    };
    let value_w = value_v.raw(BIF_RAW);
    if name == "sifflags" {
        if encoded_flag_error(env, value_w) {
            return BifRet::ok(*value_v);
        }
        // OTP reads the current flags before it inspects the flag map.
        let result = with_fd(&res, |fd| {
            ioctl_set_flags(fd, code, &interface, || flag_changes(env, value_w))
        });
        return match result {
            Ok(Ok(())) => BifRet::ok(env.ctx.brand_raw(RawWord::atom(ATOM_OK))),
            Ok(Err(e)) => BifRet::err(e),
            Err(reason) => alloc_error_atom(env.ctx, env.meta.atoms, reason),
        };
    }
    let value = match name {
        "sifmtu" | "siftxqlen" => {
            let integer = is_immediate_word(value_w)
                .then(|| value_w.as_small())
                .flatten()
                .and_then(|v| i32::try_from(v).ok());
            let Some(integer) = integer else {
                return alloc_error_invalid(env, if name == "sifmtu" { "mtu" } else { "txqlen" });
            };
            IoctlWrite::Integer(integer)
        }
        _ => {
            let Some(address) = decode_sockaddr_field(env, value_w) else {
                return alloc_error_invalid(env, "sockaddr");
            };
            IoctlWrite::Sockaddr(address)
        }
    };
    match with_fd(&res, |fd| ioctl_set(fd, code, &interface, value)) {
        Ok(()) => BifRet::ok(env.ctx.brand_raw(RawWord::atom(ATOM_OK))),
        Err(reason) => alloc_error_atom(env.ctx, env.meta.atoms, reason),
    }
}
