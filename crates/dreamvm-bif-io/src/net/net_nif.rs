//! POSIX network-information FFI helpers for `prim_net` and `inet` (`core_inet`).
#![allow(unsafe_code)]

use std::ffi::{CStr, CString};
#[cfg(not(target_os = "linux"))]
use std::sync::{Mutex, OnceLock};

fn last_errno_name() -> &'static str {
    std::io::Error::last_os_error()
        .raw_os_error()
        .and_then(crate::errno::errno_name)
        .unwrap_or("einval")
}

/// Read the full OS hostname using `gethostname(2)`.
pub(crate) fn hostname_bytes() -> Result<([u8; 256], usize), &'static str> {
    let mut buf = [0u8; 256];
    // SAFETY: `gethostname` writes at most `buf.len()` bytes into `buf` and
    // NUL-terminates when there is room. The buffer outlives the call.
    let rc = unsafe { libc::gethostname(buf.as_mut_ptr() as *mut libc::c_char, buf.len()) };
    if rc != 0 {
        return Err(last_errno_name());
    }
    let nul = buf.iter().position(|&byte| byte == 0).unwrap_or(buf.len());
    Ok((buf, nul))
}

/// One resolved `addrinfo` node, copied out of the C list.
pub(crate) struct AddrInfoOwned {
    pub(crate) family: i32,
    pub(crate) socktype: i32,
    pub(crate) protocol: i32,
    pub(crate) addr: SockAddrOwned,
}

/// A copied-out socket address.
pub(crate) enum SockAddrOwned {
    V4 {
        port: u16,
        octets: [u8; 4],
    },
    V6 {
        port: u16,
        segs: [u16; 8],
        flowinfo: u32,
        scope_id: u32,
    },
    Other,
}

/// Drive `getaddrinfo(3)` and copy every node out into owned Rust values.
pub(crate) fn getaddrinfo_blocking(
    host: Option<CString>,
    service: Option<CString>,
) -> Result<Vec<AddrInfoOwned>, i32> {
    let host_ptr = host.as_ref().map_or(std::ptr::null(), |c| c.as_ptr());
    let serv_ptr = service.as_ref().map_or(std::ptr::null(), |c| c.as_ptr());
    let mut res: *mut libc::addrinfo = std::ptr::null_mut();
    // SAFETY: `host_ptr`/`serv_ptr` are either NULL or valid NUL-terminated C
    // strings that outlive the call. `getaddrinfo` allocates a list into `res`
    // which we free with `freeaddrinfo` before returning; no pointer escapes.
    let rc = unsafe { libc::getaddrinfo(host_ptr, serv_ptr, std::ptr::null(), &mut res) };
    if rc != 0 {
        return Err(rc);
    }
    let mut out = Vec::new();
    let mut cur = res;
    while !cur.is_null() {
        // SAFETY: `cur` is a non-null node in the list `getaddrinfo` returned.
        let node = unsafe { &*cur };
        let addr = if node.ai_addr.is_null() {
            SockAddrOwned::Other
        } else {
            unsafe { read_sockaddr(node.ai_addr) }
        };
        if out.try_reserve(1).is_err() {
            // SAFETY: `res` still owns the complete libc list.
            unsafe { libc::freeaddrinfo(res) };
            return Err(libc::EAI_MEMORY);
        }
        out.push(AddrInfoOwned {
            family: node.ai_family,
            socktype: node.ai_socktype,
            protocol: node.ai_protocol,
            addr,
        });
        cur = node.ai_next;
    }
    // SAFETY: `res` is the head `getaddrinfo` returned and has not been freed.
    unsafe { libc::freeaddrinfo(res) };
    Ok(out)
}

/// Why `getnameinfo(3)` found no names: OTP's reason atom, or for
/// `EAI_SYSTEM` the errno.
pub(crate) enum NameInfoError {
    Reason(&'static str),
    Errno(std::io::Error),
}

/// The bytes of `addr`'s sockaddr, which [`getnameinfo_blocking`] takes back
/// on another thread.
pub(crate) fn sockaddr_bytes(addr: &socket2::SockAddr) -> Vec<u8> {
    // SAFETY: `as_ptr` points at the address's storage, of which the first
    // `len()` bytes are the initialized sockaddr; the slice is copied out
    // while `addr` is borrowed.
    unsafe { std::slice::from_raw_parts(addr.as_ptr().cast::<u8>(), addr.len() as usize) }.to_vec()
}

/// `getnameinfo(3)` for the sockaddr bytes `addr` (from [`sockaddr_bytes`])
/// with `NI_*` `flags`, returning the host and service names. It blocks on
/// the host resolver. Reasons follow OTP's `enet_getnameinfo`.
pub(crate) fn getnameinfo_blocking(
    addr: &[u8],
    flags: i32,
) -> Result<(Vec<u8>, Vec<u8>), NameInfoError> {
    let mut storage: libc::sockaddr_storage =
        // SAFETY: `sockaddr_storage` is plain data for which all zero bytes
        // are a valid value.
        unsafe { std::mem::zeroed() };
    let len = addr.len().min(std::mem::size_of_val(&storage));
    // SAFETY: `storage` is writable for its whole size and `len` never
    // exceeds it or `addr`'s length.
    unsafe {
        std::ptr::copy_nonoverlapping(addr.as_ptr(), (&raw mut storage).cast::<u8>(), len);
    }
    // OTP: `HOSTNAME_LEN` and `SERVICE_LEN` in `prim_net_nif.c`.
    let mut host = [0u8; 256];
    let mut serv = [0u8; 256];
    // SAFETY: `storage` holds `len` initialized sockaddr bytes, and each
    // output buffer is writable for the length passed with it.
    // `getnameinfo` NUL-terminates what it writes within those lengths.
    let rc = unsafe {
        libc::getnameinfo(
            (&raw const storage).cast(),
            len as libc::socklen_t,
            host.as_mut_ptr().cast(),
            host.len() as libc::socklen_t,
            serv.as_mut_ptr().cast(),
            serv.len() as libc::socklen_t,
            flags,
        )
    };
    let reason = match rc {
        0 => {
            let text = |buf: &[u8]| {
                let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
                buf[..end].to_vec()
            };
            return Ok((text(&host), text(&serv)));
        }
        libc::EAI_AGAIN => "eagain",
        libc::EAI_BADFLAGS => "ebadflags",
        libc::EAI_FAIL => "efail",
        libc::EAI_FAMILY => "efamily",
        libc::EAI_MEMORY => "emem",
        libc::EAI_NONAME => "enoname",
        libc::EAI_OVERFLOW => "eoverflow",
        libc::EAI_SYSTEM => return Err(NameInfoError::Errno(std::io::Error::last_os_error())),
        _ => "einval",
    };
    Err(NameInfoError::Reason(reason))
}

unsafe fn read_sockaddr(sa: *const libc::sockaddr) -> SockAddrOwned {
    let family = unsafe { (*sa).sa_family } as i32;
    match family {
        libc::AF_INET => {
            let s = sa as *const libc::sockaddr_in;
            let sin = unsafe { &*s };
            SockAddrOwned::V4 {
                port: u16::from_be(sin.sin_port),
                octets: sin.sin_addr.s_addr.to_ne_bytes(),
            }
        }
        libc::AF_INET6 => {
            let s = sa as *const libc::sockaddr_in6;
            let sin6 = unsafe { &*s };
            SockAddrOwned::V6 {
                port: u16::from_be(sin6.sin6_port),
                segs: segments(sin6.sin6_addr.s6_addr),
                flowinfo: sin6.sin6_flowinfo,
                scope_id: sin6.sin6_scope_id,
            }
        }
        _ => SockAddrOwned::Other,
    }
}

fn segments(bytes: [u8; 16]) -> [u16; 8] {
    let mut segs = [0u16; 8];
    for (i, seg) in segs.iter_mut().enumerate() {
        *seg = (u16::from(bytes[2 * i]) << 8) | u16::from(bytes[2 * i + 1]);
    }
    segs
}

/// Map an `EAI_*` return code to OTP's `prim_net_nif.c` atom name.
pub(crate) fn eai_reason(code: i32) -> &'static str {
    #[cfg(any(target_os = "linux", target_os = "hurd", target_os = "redox"))]
    if code == -9 {
        return "eaddrfamily";
    }
    #[cfg(target_os = "android")]
    if code == 1 {
        return "eaddrfamily";
    }
    match code {
        libc::EAI_AGAIN => "eagain",
        libc::EAI_BADFLAGS => "ebadflags",
        libc::EAI_FAIL => "efail",
        libc::EAI_FAMILY => "efamily",
        libc::EAI_MEMORY => "emem",
        libc::EAI_NODATA => "enodata",
        libc::EAI_NONAME => "enoname",
        libc::EAI_SERVICE => "eservice",
        libc::EAI_SOCKTYPE => "esocktype",
        libc::EAI_SYSTEM => "esystem",
        _ => "einval",
    }
}

#[cfg(not(target_os = "linux"))]
fn servent_lock() -> &'static Mutex<()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
}

#[cfg(target_os = "linux")]
const SERVENT_MAX_BUF: usize = 64 * 1024;

#[cfg(target_os = "linux")]
unsafe extern "C" {
    fn getservbyname_r(
        name: *const libc::c_char,
        proto: *const libc::c_char,
        result_buf: *mut libc::servent,
        buf: *mut libc::c_char,
        buflen: libc::size_t,
        result: *mut *mut libc::servent,
    ) -> libc::c_int;

    fn getservbyport_r(
        port: libc::c_int,
        proto: *const libc::c_char,
        result_buf: *mut libc::servent,
        buf: *mut libc::c_char,
        buflen: libc::size_t,
        result: *mut *mut libc::servent,
    ) -> libc::c_int;
}

/// `getservbyname(3)` (reentrant `getservbyname_r` on Linux); a `None` protocol matches any.
#[cfg(target_os = "linux")]
pub(crate) fn getservbyname_lookup(name: &CStr, proto: Option<&CStr>) -> Option<u16> {
    let proto_ptr = proto.map_or(std::ptr::null(), CStr::as_ptr);
    let mut buf_len = 1024usize;
    loop {
        let mut buf = vec![0u8; buf_len];
        // SAFETY: `servent` is plain C data; zeroing initializes all fields.
        let mut result_buf: libc::servent = unsafe { std::mem::zeroed() };
        let mut result: *mut libc::servent = std::ptr::null_mut();
        // SAFETY: `name`/`proto_ptr` outlive the call; `result_buf` and `buf` are
        // writable for `buf.len()` bytes; no pointer into `buf` escapes.
        let rc = unsafe {
            getservbyname_r(
                name.as_ptr(),
                proto_ptr,
                &mut result_buf,
                buf.as_mut_ptr().cast(),
                buf.len(),
                &mut result,
            )
        };
        if rc == libc::ERANGE {
            if buf_len >= SERVENT_MAX_BUF {
                return None;
            }
            buf_len = (buf_len * 2).min(SERVENT_MAX_BUF);
            continue;
        }
        if rc != 0 || result.is_null() {
            return None;
        }
        // SAFETY: `result` points into `result_buf`, which is still live.
        let port = unsafe { (*result).s_port };
        return Some(u16::from_be(port as u16));
    }
}

/// `getservbyname(3)`; a `None` protocol matches any.
#[cfg(not(target_os = "linux"))]
pub(crate) fn getservbyname_lookup(name: &CStr, proto: Option<&CStr>) -> Option<u16> {
    let _guard = servent_lock().lock().expect("servent lock");
    // SAFETY: `name`/`proto` outlive the call; the lock serializes the shared
    // static `servent` buffer across threads.
    let srv =
        unsafe { libc::getservbyname(name.as_ptr(), proto.map_or(std::ptr::null(), CStr::as_ptr)) };
    if srv.is_null() {
        return None;
    }
    let port = unsafe { (*srv).s_port };
    Some(u16::from_be(port as u16))
}

/// `getservbyport(3)` (reentrant `getservbyport_r` on Linux) for a host-order
/// `port`; a `None` protocol matches any.
#[cfg(target_os = "linux")]
pub(crate) fn getservbyport_lookup(port: u16, proto: Option<&CStr>) -> Option<Vec<u8>> {
    let proto_ptr = proto.map_or(std::ptr::null(), CStr::as_ptr);
    let net_port = libc::c_int::from(port.to_be());
    let mut buf_len = 1024usize;
    loop {
        let mut buf = vec![0u8; buf_len];
        // SAFETY: `servent` is plain C data; zeroing initializes all fields.
        let mut result_buf: libc::servent = unsafe { std::mem::zeroed() };
        let mut result: *mut libc::servent = std::ptr::null_mut();
        // SAFETY: `proto_ptr` outlives the call; `result_buf` and `buf` are
        // writable for `buf.len()` bytes; the returned name is copied out before drop.
        let rc = unsafe {
            getservbyport_r(
                net_port,
                proto_ptr,
                &mut result_buf,
                buf.as_mut_ptr().cast(),
                buf.len(),
                &mut result,
            )
        };
        if rc == libc::ERANGE {
            if buf_len >= SERVENT_MAX_BUF {
                return None;
            }
            buf_len = (buf_len * 2).min(SERVENT_MAX_BUF);
            continue;
        }
        if rc != 0 || result.is_null() {
            return None;
        }
        // SAFETY: `result` points into `result_buf` and `s_name` points into `buf`.
        let name = unsafe { std::ffi::CStr::from_ptr((*result).s_name) }.to_bytes();
        let mut copied = Vec::new();
        copied.try_reserve_exact(name.len()).ok()?;
        copied.extend_from_slice(name);
        return Some(copied);
    }
}

/// `getservbyport(3)` for a host-order `port`; a `None` protocol matches any.
#[cfg(not(target_os = "linux"))]
pub(crate) fn getservbyport_lookup(port: u16, proto: Option<&CStr>) -> Option<Vec<u8>> {
    let _guard = servent_lock().lock().expect("servent lock");
    // SAFETY: `proto` outlives the call; the lock serializes the shared static
    // `servent` buffer while the returned name is copied out.
    let srv = unsafe {
        libc::getservbyport(
            libc::c_int::from(port.to_be()),
            proto.map_or(std::ptr::null(), CStr::as_ptr),
        )
    };
    if srv.is_null() {
        return None;
    }
    let name = unsafe { std::ffi::CStr::from_ptr((*srv).s_name) }.to_bytes();
    let mut copied = Vec::new();
    copied.try_reserve_exact(name.len()).ok()?;
    copied.extend_from_slice(name);
    Some(copied)
}

pub(crate) fn inet_drv_getservbyname(name: &[u8], proto: &[u8]) -> Option<u16> {
    if name.contains(&0) || proto.contains(&0) {
        return None;
    }
    let c_name = CString::new(name).ok()?;
    let c_proto = if proto == b"any" {
        None
    } else {
        Some(CString::new(proto).ok()?)
    };
    getservbyname_lookup(&c_name, c_proto.as_deref())
}

pub(crate) fn inet_drv_getservbyport(port: u16, proto: &[u8]) -> Option<Vec<u8>> {
    if proto.contains(&0) {
        return None;
    }
    let c_proto = if proto == b"any" {
        None
    } else {
        Some(CString::new(proto).ok()?)
    };
    getservbyport_lookup(port, c_proto.as_deref())
}

pub(crate) fn host_if_name2index(name: &std::ffi::CStr) -> Result<u32, &'static str> {
    // SAFETY: `name` is a valid NUL-terminated C string.
    let idx = unsafe { libc::if_nametoindex(name.as_ptr()) };
    if idx == 0 {
        Err(last_errno_name())
    } else {
        Ok(idx)
    }
}

pub(crate) fn host_if_index2name(
    idx: u32,
) -> Result<([u8; libc::IF_NAMESIZE + 1], usize), &'static str> {
    let mut buf = [0u8; libc::IF_NAMESIZE + 1];
    // SAFETY: `if_indextoname` writes at most IF_NAMESIZE bytes plus NUL into `buf`.
    let ret = unsafe { libc::if_indextoname(idx, buf.as_mut_ptr().cast()) };
    if ret.is_null() {
        Err("enxio")
    } else {
        let nul = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
        Ok((buf, nul))
    }
}

struct IfNameIndexArray(*mut libc::if_nameindex);

impl Drop for IfNameIndexArray {
    fn drop(&mut self) {
        // SAFETY: non-null array returned by `if_nameindex`, owned once.
        unsafe { libc::if_freenameindex(self.0) };
    }
}

pub(crate) enum SelectedIfNamesHost {
    Names(Vec<(u32, Vec<u8>)>),
    Error(&'static str),
    SystemLimit,
    Corrupt,
}

pub(crate) fn selected_if_names_host() -> SelectedIfNamesHost {
    // SAFETY: `if_nameindex` allocates a NUL-sentinel-terminated array guarded by `IfNameIndexArray`.
    let head = unsafe { libc::if_nameindex() };
    if head.is_null() {
        return SelectedIfNamesHost::Error(last_errno_name());
    }
    let owner = IfNameIndexArray(head);
    let mut entries = Vec::new();
    let mut i = 0isize;
    loop {
        // SAFETY: `head` points at an array terminated by `{0, NULL}`.
        let e = unsafe { &*owner.0.offset(i) };
        if e.if_index == 0 && e.if_name.is_null() {
            break;
        }
        if e.if_name.is_null() {
            return SelectedIfNamesHost::Corrupt;
        }
        // SAFETY: non-sentinel `if_name` is a NUL-terminated C string.
        let name = unsafe { std::ffi::CStr::from_ptr(e.if_name) }.to_bytes();
        let mut copied_name = Vec::new();
        if copied_name.try_reserve_exact(name.len()).is_err() || entries.try_reserve(1).is_err() {
            return SelectedIfNamesHost::SystemLimit;
        }
        copied_name.extend_from_slice(name);
        entries.push((e.if_index, copied_name));
        let Some(next) = i.checked_add(1) else {
            return SelectedIfNamesHost::SystemLimit;
        };
        i = next;
    }
    drop(owner);
    SelectedIfNamesHost::Names(entries)
}

pub(crate) struct SelectedIfaddrEntry {
    pub(crate) name: Vec<u8>,
    pub(crate) flags: libc::c_uint,
    pub(crate) addr: Option<SelectedIfaddr>,
    pub(crate) netmask: Option<SelectedIfaddr>,
    pub(crate) peer: Option<(&'static str, SelectedIfaddr)>,
}

pub(crate) enum SelectedIfaddr {
    Inet(SockAddrOwned),
    // Only Linux reports `AF_PACKET` link-layer records.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    Packet {
        protocol: u16,
        ifindex: i32,
        hatype: u16,
        pkttype: u8,
        addr: Vec<u8>,
    },
    #[cfg(target_vendor = "apple")]
    Link {
        index: u16,
        kind: u8,
        nlen: u8,
        alen: u8,
        slen: u8,
        data: Vec<u8>,
    },
}

impl SelectedIfaddr {
    pub(crate) fn hardware_address(&self) -> Option<&[u8]> {
        match self {
            Self::Inet(_) => None,
            Self::Packet { addr, .. } => Some(addr),
            #[cfg(target_vendor = "apple")]
            Self::Link {
                nlen, alen, data, ..
            } => {
                let start = usize::from(*nlen);
                data.get(start..start + usize::from(*alen))
            }
        }
    }
}

pub(crate) enum SelectedIfaddrsHost {
    Entries(Vec<SelectedIfaddrEntry>),
    Error(std::io::Error),
    SystemLimit,
}

struct SelectedIfaddrsList(*mut libc::ifaddrs);

impl Drop for SelectedIfaddrsList {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: unique list returned by `getifaddrs`.
            unsafe { libc::freeifaddrs(self.0) };
        }
    }
}

fn selected_copy_ifaddr_bytes(bytes: &[u8]) -> Result<Vec<u8>, ()> {
    let mut copied = Vec::new();
    copied.try_reserve_exact(bytes.len()).map_err(|_| ())?;
    copied.extend_from_slice(bytes);
    Ok(copied)
}

#[cfg(target_vendor = "apple")]
fn selected_copy_link_addr(bytes: &[u8]) -> Result<Option<SelectedIfaddr>, ()> {
    let Some(&[len, _, index0, index1, kind, nlen, alen, slen]) = bytes.first_chunk() else {
        return Ok(None);
    };
    let offset = std::mem::offset_of!(libc::sockaddr_dl, sdl_data);
    let Some(data) = bytes.get(offset..usize::from(len)) else {
        return Ok(None);
    };
    if data.len() < usize::from(nlen) + usize::from(alen) {
        return Ok(None);
    }
    Ok(Some(SelectedIfaddr::Link {
        index: u16::from_ne_bytes([index0, index1]),
        kind,
        nlen,
        alen,
        slen,
        data: selected_copy_ifaddr_bytes(data)?,
    }))
}

#[cfg(all(test, target_vendor = "apple"))]
#[test]
fn link_address_uses_the_reported_length_and_skips_the_interface_name() {
    let mut bytes = [0; 24];
    bytes[..8].copy_from_slice(&[24, libc::AF_LINK as u8, 0, 0, 6, 8, 6, 0]);
    bytes[8..22].copy_from_slice(b"longname\x01\x02\x03\x04\x05\x06");
    let link = selected_copy_link_addr(&bytes).unwrap().unwrap();
    assert_eq!(link.hardware_address(), Some(&[1, 2, 3, 4, 5, 6][..]));
    bytes[0] = 21;
    assert!(selected_copy_link_addr(&bytes).unwrap().is_none());
}

unsafe fn selected_copy_if_sockaddr(
    sa: *const libc::sockaddr,
) -> Result<Option<SelectedIfaddr>, ()> {
    if sa.is_null() {
        return Ok(None);
    }
    // SAFETY: the live getifaddrs sockaddr has an initialized family tag.
    let family = unsafe { (*sa).sa_family };
    match i32::from(family) {
        libc::AF_INET | libc::AF_INET6 => {
            // SAFETY: the family tag identifies an IPv4 or IPv6 sockaddr.
            match unsafe { read_sockaddr(sa) } {
                SockAddrOwned::Other => Ok(None),
                address => Ok(Some(SelectedIfaddr::Inet(address))),
            }
        }
        #[cfg(target_os = "linux")]
        libc::AF_PACKET => {
            // SAFETY: AF_PACKET identifies an initialized sockaddr_ll.
            let packet = unsafe { &*sa.cast::<libc::sockaddr_ll>() };
            // glibc can allocate extra address storage for InfiniBand.
            // This typed read is limited to the array libc exposes.
            let length = usize::from(packet.sll_halen).min(packet.sll_addr.len());
            let addr = selected_copy_ifaddr_bytes(&packet.sll_addr[..length])?;
            Ok(Some(SelectedIfaddr::Packet {
                protocol: u16::from_be(packet.sll_protocol),
                ifindex: packet.sll_ifindex,
                hatype: packet.sll_hatype,
                pkttype: packet.sll_pkttype,
                addr,
            }))
        }
        #[cfg(target_vendor = "apple")]
        libc::AF_LINK => {
            // SAFETY: getifaddrs supplies sa_len initialized bytes for AF_LINK.
            let bytes =
                unsafe { std::slice::from_raw_parts(sa.cast::<u8>(), usize::from((*sa).sa_len)) };
            selected_copy_link_addr(bytes)
        }
        _ => Ok(None),
    }
}

/// Interface type atoms used by OTP's `esock_encode_if_type`. The pinned Rust
/// libc omits these Darwin <net/if_types.h> constants.
#[cfg(target_vendor = "apple")]
pub(crate) fn selected_link_type_name(kind: u8) -> Option<&'static str> {
    match kind {
        0x01 => Some("other"),
        0x03 => Some("hdh1822"),
        0x04 => Some("x25ddn"),
        0x05 => Some("x25"),
        0x06 => Some("ether"),
        0x17 => Some("ppp"),
        0x18 => Some("loop"),
        0x37 => Some("gif"),
        0x38 => Some("faith"),
        0x39 => Some("stf"),
        0xd1 => Some("bridge"),
        0xff => Some("cellular"),
        _ => None,
    }
}

/// The destination or broadcast address of `node`: Linux and Android name the union
/// `ifa_ifu`, the BSDs `ifa_dstaddr`.
#[cfg(any(target_os = "linux", target_os = "android"))]
fn selected_ifaddr_peer(node: &libc::ifaddrs) -> *mut libc::sockaddr {
    node.ifa_ifu
}

#[cfg(not(any(target_os = "linux", target_os = "android")))]
fn selected_ifaddr_peer(node: &libc::ifaddrs) -> *mut libc::sockaddr {
    node.ifa_dstaddr
}

pub(crate) fn selected_getifaddrs_host() -> SelectedIfaddrsHost {
    let mut head: *mut libc::ifaddrs = std::ptr::null_mut();
    // SAFETY: getifaddrs fills one owned list, guarded by SelectedIfaddrsList.
    if unsafe { libc::getifaddrs(&mut head) } != 0 {
        return SelectedIfaddrsHost::Error(std::io::Error::last_os_error());
    }
    let list = SelectedIfaddrsList(head);
    let mut entries = Vec::new();
    let mut current = list.0;
    while !current.is_null() {
        // SAFETY: current is a node of the live getifaddrs list.
        let node = unsafe { &*current };
        let name = if node.ifa_name.is_null() {
            Vec::new()
        } else {
            // SAFETY: ifa_name is a NUL-terminated string owned by this node.
            let bytes = unsafe { std::ffi::CStr::from_ptr(node.ifa_name) }.to_bytes();
            match selected_copy_ifaddr_bytes(bytes) {
                Ok(bytes) => bytes,
                Err(()) => return SelectedIfaddrsHost::SystemLimit,
            }
        };
        // SAFETY: every address passed here is null or belongs to the live node.
        let copy_sockaddr = |sa| unsafe { selected_copy_if_sockaddr(sa) };
        let addr = match copy_sockaddr(node.ifa_addr) {
            Ok(addr) => addr,
            Err(()) => return SelectedIfaddrsHost::SystemLimit,
        };
        let netmask = match copy_sockaddr(node.ifa_netmask) {
            Ok(mask) => mask,
            Err(()) => return SelectedIfaddrsHost::SystemLimit,
        };
        let peer_sa = selected_ifaddr_peer(node);
        let peer = if !peer_sa.is_null() && (node.ifa_flags as i32 & libc::IFF_POINTOPOINT) != 0 {
            match copy_sockaddr(peer_sa) {
                Ok(Some(addr)) => Some(("dstaddr", addr)),
                Ok(None) => None,
                Err(()) => return SelectedIfaddrsHost::SystemLimit,
            }
        } else if !peer_sa.is_null() && (node.ifa_flags as i32 & libc::IFF_BROADCAST) != 0 {
            match copy_sockaddr(peer_sa) {
                Ok(Some(addr)) => Some(("broadaddr", addr)),
                Ok(None) => None,
                Err(()) => return SelectedIfaddrsHost::SystemLimit,
            }
        } else {
            None
        };
        if entries.try_reserve(1).is_err() {
            return SelectedIfaddrsHost::SystemLimit;
        }
        entries.push(SelectedIfaddrEntry {
            name,
            flags: node.ifa_flags,
            addr,
            netmask,
            peer,
        });
        current = node.ifa_next;
    }
    drop(list);
    SelectedIfaddrsHost::Entries(entries)
}

pub(crate) fn selected_hatype_name(value: u16) -> Option<&'static str> {
    match value {
        #[cfg(target_os = "linux")]
        libc::ARPHRD_NETROM => Some("netrom"),
        #[cfg(target_os = "linux")]
        libc::ARPHRD_ETHER => Some("ether"),
        #[cfg(target_os = "linux")]
        libc::ARPHRD_EETHER => Some("eether"),
        #[cfg(target_os = "linux")]
        libc::ARPHRD_AX25 => Some("ax25"),
        #[cfg(target_os = "linux")]
        libc::ARPHRD_PRONET => Some("pronet"),
        #[cfg(target_os = "linux")]
        libc::ARPHRD_CHAOS => Some("chaos"),
        #[cfg(target_os = "linux")]
        libc::ARPHRD_IEEE802 => Some("ieee802"),
        #[cfg(target_os = "linux")]
        libc::ARPHRD_ARCNET => Some("arcnet"),
        #[cfg(target_os = "linux")]
        libc::ARPHRD_APPLETLK => Some("appletlk"),
        #[cfg(target_os = "linux")]
        libc::ARPHRD_DLCI => Some("dlci"),
        #[cfg(target_os = "linux")]
        libc::ARPHRD_ATM => Some("atm"),
        #[cfg(target_os = "linux")]
        libc::ARPHRD_METRICOM => Some("metricom"),
        #[cfg(target_os = "linux")]
        libc::ARPHRD_IEEE1394 => Some("ieee1394"),
        #[cfg(target_os = "linux")]
        libc::ARPHRD_EUI64 => Some("eui64"),
        #[cfg(target_os = "linux")]
        libc::ARPHRD_INFINIBAND => Some("infiniband"),
        #[cfg(target_os = "linux")]
        libc::ARPHRD_TUNNEL => Some("tunnel"),
        #[cfg(target_os = "linux")]
        libc::ARPHRD_TUNNEL6 => Some("tunnel6"),
        #[cfg(target_os = "linux")]
        libc::ARPHRD_LOOPBACK => Some("loopback"),
        #[cfg(target_os = "linux")]
        libc::ARPHRD_LOCALTLK => Some("localtlk"),
        #[cfg(target_os = "linux")]
        libc::ARPHRD_NONE => Some("none"),
        #[cfg(target_os = "linux")]
        libc::ARPHRD_VOID => Some("void"),
        _ => None,
    }
}

pub(crate) fn selected_pkttype_name(value: u8) -> Option<&'static str> {
    match value {
        #[cfg(target_os = "linux")]
        libc::PACKET_HOST => Some("host"),
        #[cfg(target_os = "linux")]
        libc::PACKET_BROADCAST => Some("broadcast"),
        #[cfg(target_os = "linux")]
        libc::PACKET_MULTICAST => Some("multicast"),
        #[cfg(target_os = "linux")]
        libc::PACKET_OTHERHOST => Some("otherhost"),
        #[cfg(target_os = "linux")]
        libc::PACKET_OUTGOING => Some("outgoing"),
        #[cfg(target_os = "linux")]
        libc::PACKET_LOOPBACK => Some("loopback"),
        #[cfg(target_os = "linux")]
        libc::PACKET_USER => Some("user"),
        #[cfg(target_os = "linux")]
        libc::PACKET_KERNEL => Some("kernel"),
        _ => None,
    }
}

/// The canonical name `getaddrinfo(3)` reports for `host` (`AI_CANONNAME`).
pub(crate) fn canonical_hostname(host: &str) -> Option<String> {
    let host_c = CString::new(host).ok()?;
    let mut hints: libc::addrinfo = unsafe { std::mem::zeroed() };
    hints.ai_flags = libc::AI_CANONNAME;
    hints.ai_family = libc::AF_UNSPEC;
    hints.ai_socktype = libc::SOCK_STREAM;
    let mut res: *mut libc::addrinfo = std::ptr::null_mut();
    // SAFETY: `host_c` and `hints` outlive `getaddrinfo`; `res` is freed below.
    let rc = unsafe { libc::getaddrinfo(host_c.as_ptr(), std::ptr::null(), &hints, &mut res) };
    if rc != 0 || res.is_null() {
        return None;
    }
    // SAFETY: `res` is valid until `freeaddrinfo`.
    let canonical = unsafe {
        let node = &*res;
        if node.ai_canonname.is_null() {
            None
        } else {
            std::ffi::CStr::from_ptr(node.ai_canonname)
                .to_str()
                .ok()
                .map(str::to_owned)
        }
    };
    // SAFETY: `res` has not been freed.
    unsafe { libc::freeaddrinfo(res) };
    canonical.filter(|name| !name.is_empty())
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::selected_hatype_name;

    #[test]
    fn selected_hatype_name_matches_all_21_otp_hardware_types() {
        let cases = [
            (libc::ARPHRD_NETROM, "netrom"),
            (libc::ARPHRD_ETHER, "ether"),
            (libc::ARPHRD_EETHER, "eether"),
            (libc::ARPHRD_AX25, "ax25"),
            (libc::ARPHRD_PRONET, "pronet"),
            (libc::ARPHRD_CHAOS, "chaos"),
            (libc::ARPHRD_IEEE802, "ieee802"),
            (libc::ARPHRD_ARCNET, "arcnet"),
            (libc::ARPHRD_APPLETLK, "appletlk"),
            (libc::ARPHRD_DLCI, "dlci"),
            (libc::ARPHRD_ATM, "atm"),
            (libc::ARPHRD_METRICOM, "metricom"),
            (libc::ARPHRD_IEEE1394, "ieee1394"),
            (libc::ARPHRD_EUI64, "eui64"),
            (libc::ARPHRD_INFINIBAND, "infiniband"),
            (libc::ARPHRD_TUNNEL, "tunnel"),
            (libc::ARPHRD_TUNNEL6, "tunnel6"),
            (libc::ARPHRD_LOOPBACK, "loopback"),
            (libc::ARPHRD_LOCALTLK, "localtlk"),
            (libc::ARPHRD_NONE, "none"),
            (libc::ARPHRD_VOID, "void"),
        ];
        for (code, expected) in cases {
            assert_eq!(selected_hatype_name(code), Some(expected), "{expected}");
        }
        assert_eq!(selected_hatype_name(519), None);
        assert_eq!(selected_hatype_name(0x9999), None);
    }
}
