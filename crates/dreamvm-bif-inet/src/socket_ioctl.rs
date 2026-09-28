//! `ioctl(2)` device control for the modern `socket` host.
//!
//! OTP exposes `socket:ioctl/2,3,4`: a small, fixed set of named requests that
//! read or write interface state through the socket descriptor. The names are
//! not socket options, so neither `socket2` nor `rustix` wraps them, and `nix`
//! only offers macros that expand to `unsafe fn`s of their own. This module
//! therefore issues `ioctl(2)` directly and owns the `struct ifreq` and
//! `struct ifconf` layouts. Selected reads return detached host data for the
//! caller's destination build.
//!
//! The `#[allow(unsafe_code)]` attribute below covers only this module. The
//! crate's other necessary-FFI seams are isolated independently in
//! `raw_sockopt.rs`, `getifaddrs.rs`, `net_nif.rs`, and `sctp_sys.rs`; all
//! remaining modules are safe Rust.
//!
//! OTP: `essio_ioctl_*` in `erts/emulator/nifs/unix/unix_socket_syncio.c`,
//! reached through `prim_socket:ioctl/2,3,4`.
#![allow(unsafe_code)]

use std::io;
#[cfg(not(feature = "term-heap-kernel-migration"))]
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV4, SocketAddrV6};
use std::os::fd::{AsFd, AsRawFd};

#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_bif_traits::{NativeBuild, NativeBuilt};
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_term::RegionSetTermBuildRejection;
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_term::Term;
#[cfg(feature = "term-heap-kernel-migration")]
use erly_symbols::Atom;

/// Host-only result of one device-control read. No process term leaves the
/// descriptor lock; the caller builds this value in its selected destination.
#[cfg(feature = "term-heap-kernel-migration")]
pub(crate) enum SelectedIoctlRead {
    Integer(i32),
    Boolean(bool),
    InterfaceName(Vec<u8>),
    Flags(i16),
    Sockaddr([u8; 16]),
    HardwareAddress([u8; 16]),
    DeviceMap([u8; IF_REQ_UNION_SIZE]),
    Interfaces(Vec<(Vec<u8>, [u8; 16])>),
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_charlist<'build>(
    builder: &mut NativeBuild<'_, 'build>,
    bytes: &[u8],
) -> Result<NativeBuilt<'build>, RegionSetTermBuildRejection> {
    let mut list = builder.nil()?;
    for byte in bytes.iter().rev() {
        let value = builder.small(i64::from(*byte))?;
        list = builder.cons(value, list)?;
    }
    Ok(list)
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_integer<'build>(
    builder: &mut NativeBuild<'_, 'build>,
    value: i64,
) -> Result<NativeBuilt<'build>, RegionSetTermBuildRejection> {
    if (-(1_i64 << 60)..(1_i64 << 60)).contains(&value) {
        builder.small(value)
    } else {
        builder.bigint(num_bigint::BigInt::from(value))
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_sockaddr<'build>(
    builder: &mut NativeBuild<'_, 'build>,
    raw: [u8; 16],
) -> Result<NativeBuilt<'build>, RegionSetTermBuildRejection> {
    let family = u16::from_ne_bytes([raw[0], raw[1]]);
    let port = u16::from_be_bytes([raw[2], raw[3]]);
    match i32::from(family) {
        libc::AF_INET => {
            let mut octets = [builder.nil()?; 4];
            for (destination, byte) in octets.iter_mut().zip(raw[4..8].iter()) {
                *destination = builder.small(i64::from(*byte))?;
            }
            let addr = builder.tuple(&octets)?;
            let family = builder.atom(Atom::known("inet"))?;
            let port = builder.small(i64::from(port))?;
            builder.ordered_atom_map(&[
                (Atom::known("addr"), addr),
                (Atom::known("family"), family),
                (Atom::known("port"), port),
            ])
        }
        libc::AF_INET6 => {
            let mut octets = [0u8; 16];
            octets[..8].copy_from_slice(&raw[8..16]);
            let mut segments = [builder.nil()?; 8];
            for (index, destination) in segments.iter_mut().enumerate() {
                let segment = u16::from_be_bytes([octets[2 * index], octets[2 * index + 1]]);
                *destination = builder.small(i64::from(segment))?;
            }
            let addr = builder.tuple(&segments)?;
            let family = builder.atom(Atom::known("inet6"))?;
            let flowinfo = builder.small(0)?;
            let port = builder.small(i64::from(port))?;
            let scope_id = builder.small(0)?;
            builder.ordered_atom_map(&[
                (Atom::known("addr"), addr),
                (Atom::known("family"), family),
                (Atom::known("flowinfo"), flowinfo),
                (Atom::known("port"), port),
                (Atom::known("scope_id"), scope_id),
            ])
        }
        other => {
            let addr = builder.binary(raw[2..].to_vec())?;
            let family = builder.small(i64::from(other))?;
            builder
                .ordered_atom_map(&[(Atom::known("addr"), addr), (Atom::known("family"), family)])
        }
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_hardware_family(family: u16) -> Option<&'static str> {
    #[cfg(target_os = "linux")]
    {
        return match family {
            libc::ARPHRD_NETROM => Some("netrom"),
            libc::ARPHRD_ETHER => Some("ether"),
            libc::ARPHRD_IEEE802 => Some("ieee802"),
            libc::ARPHRD_DLCI => Some("dlci"),
            libc::ARPHRD_IEEE1394 => Some("ieee1394"),
            libc::ARPHRD_LOOPBACK => Some("loopback"),
            519 => Some("rawip"),
            libc::ARPHRD_NONE => Some("none"),
            _ => None,
        };
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = family;
        None
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
pub(crate) fn selected_build_ioctl_read<'build>(
    builder: &mut NativeBuild<'_, 'build>,
    read: SelectedIoctlRead,
) -> Result<NativeBuilt<'build>, RegionSetTermBuildRejection> {
    let value = match read {
        SelectedIoctlRead::Integer(value) => builder.small(i64::from(value))?,
        SelectedIoctlRead::Boolean(value) => {
            builder.atom(Atom::known(if value { "true" } else { "false" }))?
        }
        SelectedIoctlRead::InterfaceName(bytes) => selected_charlist(builder, &bytes)?,
        SelectedIoctlRead::Flags(flags) => {
            let mut remaining = i32::from(flags) & 0xffff;
            let mut values = Vec::new();
            for (name, bit) in IOCTL_FLAGS {
                if *bit != 0 && remaining & *bit == *bit {
                    remaining &= !*bit;
                    values.push(builder.atom(Atom::known(name))?);
                }
            }
            if remaining != 0 {
                values.push(builder.small(i64::from(remaining as i16))?);
            }
            let mut list = builder.nil()?;
            for value in values.into_iter().rev() {
                list = builder.cons(value, list)?;
            }
            list
        }
        SelectedIoctlRead::Sockaddr(raw) => selected_sockaddr(builder, raw)?,
        SelectedIoctlRead::HardwareAddress(raw) => {
            let family = u16::from_ne_bytes([raw[0], raw[1]]);
            let family = match selected_hardware_family(family) {
                Some(name) => builder.atom(Atom::known(name))?,
                None => builder.small(i64::from(family))?,
            };
            let addr = builder.binary(raw[2..].to_vec())?;
            builder
                .ordered_atom_map(&[(Atom::known("addr"), addr), (Atom::known("family"), family)])?
        }
        SelectedIoctlRead::DeviceMap(data) => {
            let word = |at: usize| {
                let mut buf = [0u8; 8];
                buf.copy_from_slice(&data[at..at + 8]);
                u64::from_ne_bytes(buf) as i64
            };
            let base_addr = builder.small(i64::from(u16::from_ne_bytes([data[16], data[17]])))?;
            let dma = builder.small(i64::from(data[19]))?;
            let irq = builder.small(i64::from(data[18]))?;
            let mem_end = selected_integer(builder, word(8))?;
            let mem_start = selected_integer(builder, word(0))?;
            let port = builder.small(i64::from(data[20]))?;
            builder.ordered_atom_map(&[
                (Atom::known("base_addr"), base_addr),
                (Atom::known("dma"), dma),
                (Atom::known("irq"), irq),
                (Atom::known("mem_end"), mem_end),
                (Atom::known("mem_start"), mem_start),
                (Atom::known("port"), port),
            ])?
        }
        SelectedIoctlRead::Interfaces(entries) => {
            let mut list = builder.nil()?;
            for (name, raw) in entries.into_iter().rev() {
                let addr = selected_sockaddr(builder, raw)?;
                let name = selected_charlist(builder, &name)?;
                let item = builder.ordered_atom_map(&[
                    (Atom::known("addr"), addr),
                    (Atom::known("name"), name),
                ])?;
                list = builder.cons(item, list)?;
            }
            list
        }
    };
    let ok = builder.atom(Atom::known("ok"))?;
    builder.tuple(&[ok, value])
}

/// `IFNAMSIZ`: the fixed interface-name field width in `struct ifreq`.
const IF_NAME_SIZE: usize = 16;

/// The `struct ifreq` union payload is 24 bytes wide (`struct ifmap` is its
/// largest member) and 8-byte aligned, giving `sizeof(struct ifreq) == 40`.
const IF_REQ_UNION_SIZE: usize = 24;

/// `struct ifreq` as a name field plus its opaque union payload.
///
/// Modelling the union as bytes keeps every accessor safe: each request reads
/// or writes the prefix of `data` that its own `ifr_*` member occupies.
#[repr(C, align(8))]
#[derive(Clone, Copy)]
struct IfReq {
    name: [u8; IF_NAME_SIZE],
    data: [u8; IF_REQ_UNION_SIZE],
}

impl IfReq {
    /// A zeroed request whose name field holds `name`, truncated to
    /// `IFNAMSIZ - 1` bytes exactly as OTP's `IOCTL_GET_REQUEST3_DECL` does.
    fn named(name: &[u8]) -> Self {
        let mut req = IfReq {
            name: [0; IF_NAME_SIZE],
            data: [0; IF_REQ_UNION_SIZE],
        };
        let len = name.len().min(IF_NAME_SIZE - 1);
        req.name[..len].copy_from_slice(&name[..len]);
        req
    }

    /// A zeroed request carrying an interface index, for `SIOCGIFNAME`.
    fn indexed(index: i32) -> Self {
        let mut req = IfReq {
            name: [0; IF_NAME_SIZE],
            data: [0; IF_REQ_UNION_SIZE],
        };
        req.data[..4].copy_from_slice(&index.to_ne_bytes());
        req
    }

    fn int(&self) -> i32 {
        let mut buf = [0u8; 4];
        buf.copy_from_slice(&self.data[..4]);
        i32::from_ne_bytes(buf)
    }

    fn set_int(&mut self, value: i32) {
        self.data[..4].copy_from_slice(&value.to_ne_bytes());
    }

    fn short(&self) -> i16 {
        let mut buf = [0u8; 2];
        buf.copy_from_slice(&self.data[..2]);
        i16::from_ne_bytes(buf)
    }

    fn set_short(&mut self, value: i16) {
        self.data[..2].copy_from_slice(&value.to_ne_bytes());
    }

    /// The `struct sockaddr` occupying the first 16 bytes of the union.
    fn sockaddr(&self) -> [u8; 16] {
        let mut buf = [0u8; 16];
        buf.copy_from_slice(&self.data[..16]);
        buf
    }

    fn set_sockaddr(&mut self, addr: [u8; 16]) {
        self.data[..16].copy_from_slice(&addr);
    }

    /// The trailing name bytes up to the first NUL, as `SIOCGIFNAME` fills in.
    fn name_string(&self) -> Vec<u8> {
        let end = self
            .name
            .iter()
            .position(|byte| *byte == 0)
            .unwrap_or(IF_NAME_SIZE);
        self.name[..end].to_vec()
    }
}

/// `struct ifconf`: the interface-list buffer descriptor for `SIOCGIFCONF`.
#[repr(C)]
struct IfConf {
    len: libc::c_int,
    buf: *mut libc::c_char,
}

/// Issue one `ioctl(2)` against `fd` with an `ifreq` argument.
///
/// # Safety contract (isolated here)
///
/// `libc::ioctl` is variadic; the third argument is the request-specific
/// pointer. `IfReq` is `repr(C)` with the same size and alignment as
/// `struct ifreq`, and the pointer is a live mutable borrow for the call. The
/// kernel writes at most `sizeof(struct ifreq)` bytes into it. The fd comes
/// from `AsFd`, so it is open for the call's duration.
fn ioctl_ifreq(fd: impl AsFd, request: libc::c_ulong, req: &mut IfReq) -> io::Result<()> {
    // SAFETY: see the contract above: matching layout, live borrow, live fd.
    let ret = unsafe { libc::ioctl(fd.as_fd().as_raw_fd(), request as _, req as *mut IfReq) };
    if ret < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// Issue one `ioctl(2)` against `fd` whose argument is a single `int`.
///
/// # Safety contract (isolated here)
///
/// Same as [`ioctl_ifreq`], with a `c_int` out-parameter in place of the
/// `ifreq`.
fn ioctl_int(fd: impl AsFd, request: libc::c_ulong) -> io::Result<libc::c_int> {
    let mut value: libc::c_int = 0;
    // SAFETY: `value` is a live, initialised `c_int` the kernel overwrites.
    let ret = unsafe {
        libc::ioctl(
            fd.as_fd().as_raw_fd(),
            request as _,
            &mut value as *mut libc::c_int,
        )
    };
    if ret < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(value)
}

/// Read the kernel's interface list, growing the buffer until it stops
/// filling, exactly as `essio_ioctl_gifconf` does.
///
/// # Safety contract (isolated here)
///
/// `IfConf` is `repr(C)` with `struct ifconf`'s layout. `buf` points into a
/// `Vec` that outlives the call and is at least `len` bytes long; the kernel
/// writes whole `struct ifreq` records into it and reports how many bytes it
/// used.
fn ioctl_ifconf(fd: impl AsFd) -> io::Result<Vec<IfReq>> {
    let record = size_of::<IfReq>();
    let mut buflen = 100 * record;
    let mut filled = 0usize;
    let mut buffer;
    loop {
        buffer = vec![0u8; buflen];
        let mut conf = IfConf {
            len: buflen as libc::c_int,
            buf: buffer.as_mut_ptr() as *mut libc::c_char,
        };
        // SAFETY: see the contract above.
        let ret = unsafe {
            libc::ioctl(
                fd.as_fd().as_raw_fd(),
                libc::SIOCGIFCONF as _,
                &mut conf as *mut IfConf,
            )
        };
        if ret < 0 {
            let error = io::Error::last_os_error();
            if error.raw_os_error() != Some(libc::EINVAL) || filled != 0 {
                return Err(error);
            }
        } else {
            let used = conf.len.max(0) as usize;
            if used == filled {
                filled = used;
                break;
            }
            filled = used;
        }
        buflen += 10 * record;
    }
    let mut out = Vec::with_capacity(filled / record);
    for chunk in buffer[..filled.min(buffer.len())].chunks_exact(record) {
        let mut req = IfReq {
            name: [0; IF_NAME_SIZE],
            data: [0; IF_REQ_UNION_SIZE],
        };
        req.name.copy_from_slice(&chunk[..IF_NAME_SIZE]);
        req.data
            .copy_from_slice(&chunk[IF_NAME_SIZE..IF_NAME_SIZE + IF_REQ_UNION_SIZE]);
        out.push(req);
    }
    Ok(out)
}

#[cfg(feature = "term-heap-kernel-migration")]
pub(crate) fn selected_ioctl_nullary(
    fd: impl AsFd,
    name: &str,
    request: libc::c_ulong,
) -> io::Result<SelectedIoctlRead> {
    if name == "gifconf" {
        let entries = ioctl_ifconf(fd)?;
        let mut copied = Vec::new();
        copied
            .try_reserve_exact(entries.len())
            .map_err(|_| io::Error::from(io::ErrorKind::OutOfMemory))?;
        for entry in entries {
            copied.push((entry.name_string(), entry.sockaddr()));
        }
        return Ok(SelectedIoctlRead::Interfaces(copied));
    }
    let value = ioctl_int(fd, request)?;
    if name == "atmark" {
        Ok(SelectedIoctlRead::Boolean(value != 0))
    } else {
        Ok(SelectedIoctlRead::Integer(value))
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
pub(crate) fn selected_ioctl_by_index(
    fd: impl AsFd,
    request: libc::c_ulong,
    index: i32,
) -> io::Result<SelectedIoctlRead> {
    let mut req = IfReq::indexed(index);
    ioctl_ifreq(fd, request, &mut req)?;
    Ok(SelectedIoctlRead::InterfaceName(req.name_string()))
}

#[cfg(feature = "term-heap-kernel-migration")]
pub(crate) fn selected_ioctl_by_name(
    fd: impl AsFd,
    name: &str,
    request: libc::c_ulong,
    interface: &[u8],
) -> io::Result<SelectedIoctlRead> {
    let mut req = IfReq::named(interface);
    ioctl_ifreq(fd, request, &mut req)?;
    Ok(match name {
        "gifindex" | "gifmtu" | "giftxqlen" => SelectedIoctlRead::Integer(req.int()),
        "gifflags" => SelectedIoctlRead::Flags(req.short()),
        "gifhwaddr" => SelectedIoctlRead::HardwareAddress(req.sockaddr()),
        "gifmap" => SelectedIoctlRead::DeviceMap(req.data),
        _ => SelectedIoctlRead::Sockaddr(req.sockaddr()),
    })
}

#[cfg(feature = "term-heap-kernel-migration")]
pub(crate) enum SelectedIoctlWrite {
    Integer(i32),
    Sockaddr([u8; 16]),
    Flags(Vec<(i32, bool)>),
}

#[cfg(feature = "term-heap-kernel-migration")]
pub(crate) fn selected_ioctl_set(
    fd: impl AsFd,
    request: libc::c_ulong,
    interface: &[u8],
    value: SelectedIoctlWrite,
) -> io::Result<()> {
    let mut req = IfReq::named(interface);
    match value {
        SelectedIoctlWrite::Integer(value) => req.set_int(value),
        SelectedIoctlWrite::Sockaddr(value) => req.set_sockaddr(value),
        SelectedIoctlWrite::Flags(changes) => {
            let mut current = IfReq::named(interface);
            ioctl_ifreq(
                fd.as_fd(),
                libc::SIOCGIFFLAGS as libc::c_ulong,
                &mut current,
            )?;
            let mut flags = i32::from(current.short()) & 0xffff;
            for (bit, set) in changes {
                if set {
                    flags |= bit;
                } else {
                    flags &= !bit;
                }
            }
            req.set_short(flags as i16);
        }
    }
    ioctl_ifreq(fd, request, &mut req)
}

// ---------------------------------------------------------------------------
// Request tables
// ---------------------------------------------------------------------------

/// Whether a named request reads (get) or writes (set) interface state, and
/// what argument shape `socket.erl` hands it.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum IoctlShape {
    /// `ioctl/2`: no argument beyond the request.
    Nullary,
    /// `ioctl/3` with an interface index.
    Index,
    /// `ioctl/3` with an interface name.
    Name,
    /// `ioctl/4` with an interface name and a value.
    Set,
}

/// Every request DREAM's modern host implements, with its Linux request code
/// and argument shape. `socket:supports(ioctl_requests)` reports exactly these
/// names, so a name that appears here has a working call behind it.
#[cfg(target_os = "linux")]
pub(crate) const IOCTL_REQUESTS: &[(&str, libc::c_ulong, IoctlShape)] = &[
    (
        "nread",
        libc::FIONREAD as libc::c_ulong,
        IoctlShape::Nullary,
    ),
    ("atmark", SIOCATMARK, IoctlShape::Nullary),
    (
        "gifconf",
        libc::SIOCGIFCONF as libc::c_ulong,
        IoctlShape::Nullary,
    ),
    (
        "gifname",
        libc::SIOCGIFNAME as libc::c_ulong,
        IoctlShape::Index,
    ),
    (
        "gifindex",
        libc::SIOCGIFINDEX as libc::c_ulong,
        IoctlShape::Name,
    ),
    (
        "gifflags",
        libc::SIOCGIFFLAGS as libc::c_ulong,
        IoctlShape::Name,
    ),
    (
        "gifaddr",
        libc::SIOCGIFADDR as libc::c_ulong,
        IoctlShape::Name,
    ),
    (
        "gifdstaddr",
        libc::SIOCGIFDSTADDR as libc::c_ulong,
        IoctlShape::Name,
    ),
    (
        "gifbrdaddr",
        libc::SIOCGIFBRDADDR as libc::c_ulong,
        IoctlShape::Name,
    ),
    (
        "gifnetmask",
        libc::SIOCGIFNETMASK as libc::c_ulong,
        IoctlShape::Name,
    ),
    (
        "gifmtu",
        libc::SIOCGIFMTU as libc::c_ulong,
        IoctlShape::Name,
    ),
    (
        "gifhwaddr",
        libc::SIOCGIFHWADDR as libc::c_ulong,
        IoctlShape::Name,
    ),
    (
        "gifmap",
        libc::SIOCGIFMAP as libc::c_ulong,
        IoctlShape::Name,
    ),
    (
        "giftxqlen",
        libc::SIOCGIFTXQLEN as libc::c_ulong,
        IoctlShape::Name,
    ),
    (
        "sifflags",
        libc::SIOCSIFFLAGS as libc::c_ulong,
        IoctlShape::Set,
    ),
    (
        "sifaddr",
        libc::SIOCSIFADDR as libc::c_ulong,
        IoctlShape::Set,
    ),
    (
        "sifdstaddr",
        libc::SIOCSIFDSTADDR as libc::c_ulong,
        IoctlShape::Set,
    ),
    (
        "sifbrdaddr",
        libc::SIOCSIFBRDADDR as libc::c_ulong,
        IoctlShape::Set,
    ),
    ("sifmtu", libc::SIOCSIFMTU as libc::c_ulong, IoctlShape::Set),
    (
        "siftxqlen",
        libc::SIOCSIFTXQLEN as libc::c_ulong,
        IoctlShape::Set,
    ),
    // `socket.erl` also has `ioctl/4` clauses for `sifnetmask` and
    // `sifhwaddr`, but `prim_socket_nif.c` never adds either to the request
    // table, so OTP rejects both as unknown requests. Listing them here would
    // make DREAM accept a call OTP refuses.
];

/// Hosts whose interface `ioctl` codes DREAM has not enumerated report no
/// requests, so every name is refused as unknown rather than guessed at.
#[cfg(not(target_os = "linux"))]
pub(crate) const IOCTL_REQUESTS: &[(&str, libc::c_ulong, IoctlShape)] = &[];

/// `SIOCATMARK`: read the out-of-band mark. The `libc` crate does not export
/// the Linux constant, so it is named here from `<asm-generic/sockios.h>`.
const SIOCATMARK: libc::c_ulong = 0x8905;

/// Look up a request name in [`IOCTL_REQUESTS`].
pub(crate) fn ioctl_request(name: &str) -> Option<(libc::c_ulong, IoctlShape)> {
    IOCTL_REQUESTS
        .iter()
        .find(|(candidate, _, _)| *candidate == name)
        .map(|(_, code, shape)| (*code, *shape))
}

/// OTP's `esock_ioctl_flags` table, in declaration order: the order decides
/// how `gifflags` lists the flags it decoded. Entries the platform does not
/// define carry `0` and are reported unsupported, exactly as the C table's
/// `#ifdef` fallback does.
#[cfg(target_os = "linux")]
pub(crate) const IOCTL_FLAGS: &[(&str, i32)] = &[
    ("up", libc::IFF_UP),
    ("broadcast", libc::IFF_BROADCAST),
    ("debug", libc::IFF_DEBUG),
    ("loopback", libc::IFF_LOOPBACK),
    ("pointopoint", libc::IFF_POINTOPOINT),
    ("notrailers", libc::IFF_NOTRAILERS),
    // BSD-only: no Linux IFF_KNOWSEPOCH.
    ("knowsepoch", 0),
    ("running", libc::IFF_RUNNING),
    ("noarp", libc::IFF_NOARP),
    ("promisc", libc::IFF_PROMISC),
    ("allmulti", libc::IFF_ALLMULTI),
    ("master", libc::IFF_MASTER),
    ("oactive", 0),
    ("slave", libc::IFF_SLAVE),
    ("simplex", 0),
    ("multicast", libc::IFF_MULTICAST),
    ("link0", 0),
    ("link1", 0),
    ("link2", 0),
    ("portsel", libc::IFF_PORTSEL),
    ("automedia", libc::IFF_AUTOMEDIA),
    ("dynamic", libc::IFF_DYNAMIC),
    ("cantconfig", 0),
    ("lower_up", libc::IFF_LOWER_UP),
    ("ppromisc", 0),
    ("dormant", libc::IFF_DORMANT),
    ("monitor", 0),
    ("echo", libc::IFF_ECHO),
    ("staticarp", 0),
    ("dying", 0),
    ("renaming", 0),
    ("nogroup", 0),
    ("dhcprunning", 0),
    ("private", 0),
];

/// OTP's flag names with no platform bit behind them on a host DREAM has not
/// enumerated.
#[cfg(not(target_os = "linux"))]
pub(crate) const IOCTL_FLAGS: &[(&str, i32)] = &[
    ("up", 0),
    ("broadcast", 0),
    ("debug", 0),
    ("loopback", 0),
    ("pointopoint", 0),
    ("notrailers", 0),
    ("knowsepoch", 0),
    ("running", 0),
    ("noarp", 0),
    ("promisc", 0),
    ("allmulti", 0),
    ("master", 0),
    ("oactive", 0),
    ("slave", 0),
    ("simplex", 0),
    ("multicast", 0),
    ("link0", 0),
    ("link1", 0),
    ("link2", 0),
    ("portsel", 0),
    ("automedia", 0),
    ("dynamic", 0),
    ("cantconfig", 0),
    ("lower_up", 0),
    ("ppromisc", 0),
    ("dormant", 0),
    ("monitor", 0),
    ("echo", 0),
    ("staticarp", 0),
    ("dying", 0),
    ("renaming", 0),
    ("nogroup", 0),
    ("dhcprunning", 0),
    ("private", 0),
];

/// `ARPHRD_*` values OTP names in `esock_encode_hwsockaddr`. Anything else is
/// reported as the bare integer.
#[cfg(all(not(feature = "term-heap-kernel-migration"), target_os = "linux"))]
fn hwaddr_family(family: u16) -> Term {
    match family {
        libc::ARPHRD_NETROM => atom("netrom"),
        libc::ARPHRD_ETHER => atom("ether"),
        libc::ARPHRD_IEEE802 => atom("ieee802"),
        libc::ARPHRD_DLCI => atom("dlci"),
        libc::ARPHRD_IEEE1394 => atom("ieee1394"),
        libc::ARPHRD_LOOPBACK => atom("loopback"),
        // `ARPHRD_RAWIP` is not exported by `libc`; named from
        // `<linux/if_arp.h>`.
        519 => atom("rawip"),
        libc::ARPHRD_NONE => atom("none"),
        other => Term::from(i64::from(other)),
    }
}

/// No named hardware families on a host whose `ARPHRD_*` set DREAM has not
/// enumerated; OTP's own fallback is the bare integer.
#[cfg(all(not(feature = "term-heap-kernel-migration"), not(target_os = "linux")))]
fn hwaddr_family(family: u16) -> Term {
    Term::from(i64::from(family))
}

// ---------------------------------------------------------------------------
// Term encoding
// ---------------------------------------------------------------------------

#[cfg(not(feature = "term-heap-kernel-migration"))]
use crate::socket_nif::{
    SocketEndpoint, atom, endpoint_term, err_invalid, io_err, ok_tuple, term_list,
};

/// An interface name as OTP's `esock_decode_string` produces it: a charlist.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn charlist(bytes: &[u8]) -> Term {
    term_list(bytes.iter().map(|byte| Term::from(i64::from(*byte))))
}

/// Decode a `struct sockaddr` prefix into OTP's `sockaddr()` map, as
/// `encode_ioctl_ifraddr` does through `esock_encode_sockaddr`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn sockaddr_map(raw: &[u8; 16]) -> Term {
    let family = u16::from_ne_bytes([raw[0], raw[1]]);
    let port = u16::from_be_bytes([raw[2], raw[3]]);
    match i32::from(family) {
        libc::AF_INET => {
            let addr = Ipv4Addr::new(raw[4], raw[5], raw[6], raw[7]);
            endpoint_term(&SocketEndpoint::Inet(SocketAddr::V4(SocketAddrV4::new(
                addr, port,
            ))))
        }
        libc::AF_INET6 => {
            // A `struct sockaddr` is only 16 bytes, so an AF_INET6 interface
            // address never fits; report what the kernel gave rather than
            // reading past the record.
            let mut octets = [0u8; 16];
            octets[..8].copy_from_slice(&raw[8..16]);
            endpoint_term(&SocketEndpoint::Inet(SocketAddr::V6(SocketAddrV6::new(
                Ipv6Addr::from(octets),
                port,
                0,
                0,
            ))))
        }
        other => Term::map_from_pairs(vec![
            (atom("family"), Term::from(i64::from(other))),
            (atom("addr"), Term::binary(raw[2..].to_vec())),
        ]),
    }
}

/// Decode `ifr_hwaddr` into OTP's hardware `#{family, addr}` map: the family
/// atom plus the 14 raw `sa_data` bytes.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn hwaddr_map(raw: &[u8; 16]) -> Term {
    let family = u16::from_ne_bytes([raw[0], raw[1]]);
    Term::map_from_pairs(vec![
        (atom("family"), hwaddr_family(family)),
        (atom("addr"), Term::binary(raw[2..].to_vec())),
    ])
}

/// Decode `ifr_flags` into OTP's flag-atom list, in `esock_ioctl_flags` order,
/// with any bits the table does not name appended as a trailing integer.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn flags_list(flags: i16) -> Term {
    let mut remaining = i32::from(flags) & 0xffff;
    if remaining == 0 {
        return Term::nil();
    }
    let mut out = Vec::new();
    for (name, bit) in IOCTL_FLAGS {
        if *bit != 0 && remaining & *bit == *bit {
            remaining &= !*bit;
            out.push(atom(name));
        }
    }
    if remaining != 0 {
        out.push(Term::from(i64::from(remaining as i16)));
    }
    term_list(out)
}

/// Decode `ifr_map` into OTP's `ioctl_device_map()`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn device_map(data: &[u8; IF_REQ_UNION_SIZE]) -> Term {
    let word = |at: usize| {
        let mut buf = [0u8; 8];
        buf.copy_from_slice(&data[at..at + 8]);
        Term::from(u64::from_ne_bytes(buf) as i64)
    };
    let short = |at: usize| Term::from(i64::from(u16::from_ne_bytes([data[at], data[at + 1]])));
    Term::map_from_pairs(vec![
        (atom("mem_start"), word(0)),
        (atom("mem_end"), word(8)),
        (atom("base_addr"), short(16)),
        (atom("irq"), Term::from(i64::from(data[18]))),
        (atom("dma"), Term::from(i64::from(data[19]))),
        (atom("port"), Term::from(i64::from(data[20]))),
    ])
}

/// `{error, {invalid, {ioctl_flag, Flag}}}` -- `prim_socket.erl`'s
/// `invalid_ioctl_flag`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn invalid_ioctl_flag(flag: Term) -> Term {
    err_invalid(Term::tuple(vec![atom("ioctl_flag"), flag]))
}

/// `ioctl/2`: a request taking no argument.
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub(crate) fn ioctl_nullary(fd: impl AsFd, name: &str, request: libc::c_ulong) -> Term {
    if name == "gifconf" {
        return match ioctl_ifconf(fd) {
            Ok(entries) => ok_tuple(term_list(entries.iter().map(|req| {
                Term::map_from_pairs(vec![
                    (atom("name"), charlist(&req.name_string())),
                    (atom("addr"), sockaddr_map(&req.sockaddr())),
                ])
            }))),
            Err(error) => io_err(&error),
        };
    }
    match ioctl_int(fd, request) {
        // `atmark` is OTP's one boolean-valued nullary request
        // (`encode_ioctl_bvalue`); the rest report the integer.
        Ok(value) if name == "atmark" => ok_tuple(atom(if value != 0 { "true" } else { "false" })),
        Ok(value) => ok_tuple(Term::from(i64::from(value))),
        Err(error) => io_err(&error),
    }
}

/// `ioctl/3` with an interface index: `gifname`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub(crate) fn ioctl_by_index(fd: impl AsFd, request: libc::c_ulong, index: i32) -> Term {
    let mut req = IfReq::indexed(index);
    match ioctl_ifreq(fd, request, &mut req) {
        Ok(()) => ok_tuple(charlist(&req.name_string())),
        Err(error) => io_err(&error),
    }
}

/// `ioctl/3` with an interface name: every remaining get request.
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub(crate) fn ioctl_by_name(
    fd: impl AsFd,
    name: &str,
    request: libc::c_ulong,
    interface: &[u8],
) -> Term {
    let mut req = IfReq::named(interface);
    if let Err(error) = ioctl_ifreq(fd, request, &mut req) {
        return io_err(&error);
    }
    match name {
        "gifindex" | "gifmtu" | "giftxqlen" => ok_tuple(Term::from(i64::from(req.int()))),
        "gifflags" => ok_tuple(flags_list(req.short())),
        "gifhwaddr" => ok_tuple(hwaddr_map(&req.sockaddr())),
        "gifmap" => ok_tuple(device_map(&req.data)),
        _ => ok_tuple(sockaddr_map(&req.sockaddr())),
    }
}

/// `ioctl/4`: the set requests. `value` is the already-decoded argument
/// `socket.erl` passed through (a flag map, a `sockaddr()` map, or an integer).
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub(crate) fn ioctl_set(
    fd: impl AsFd,
    name: &str,
    request: libc::c_ulong,
    interface: &[u8],
    value: &Term,
    decode_sockaddr: impl FnOnce(&Term) -> Option<[u8; 16]>,
    flag_pairs: impl FnOnce(&Term) -> Option<Vec<(String, Option<bool>, Term)>>,
) -> Term {
    let mut req = IfReq::named(interface);
    match name {
        "sifmtu" | "siftxqlen" => {
            let Some(int) = term_i32(value) else {
                return err_invalid(Term::tuple(vec![atom("ioctl_value"), value.clone()]));
            };
            req.set_int(int);
        }
        "sifflags" => {
            let Some(pairs) = flag_pairs(value) else {
                return invalid_ioctl_flag(value.clone());
            };
            // OTP reads the live flags, applies the requested set/reset bits,
            // and writes them back.
            let mut current = IfReq::named(interface);
            if let Err(error) = ioctl_ifreq(
                fd.as_fd(),
                libc::SIOCGIFFLAGS as libc::c_ulong,
                &mut current,
            ) {
                return io_err(&error);
            }
            let mut flags = i32::from(current.short()) & 0xffff;
            for (flag, set, raw) in pairs {
                let Some(set) = set else {
                    return invalid_ioctl_flag(Term::tuple(vec![atom(&flag), raw]));
                };
                let Some((_, bit)) = IOCTL_FLAGS
                    .iter()
                    .find(|(candidate, bit)| *candidate == flag && *bit != 0)
                else {
                    return invalid_ioctl_flag(atom(&flag));
                };
                if set {
                    flags |= *bit;
                } else {
                    flags &= !*bit;
                }
            }
            req.set_short(flags as i16);
        }
        _ => {
            let Some(addr) = decode_sockaddr(value) else {
                return err_invalid(Term::tuple(vec![atom("ioctl_value"), value.clone()]));
            };
            req.set_sockaddr(addr);
        }
    }
    match ioctl_ifreq(fd, request, &mut req) {
        Ok(()) => atom("ok"),
        Err(error) => io_err(&error),
    }
}

/// Read a plain `int` argument from an Erlang term.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn term_i32(value: &Term) -> Option<i32> {
    use dreamvm_term::ReprView;
    match value.view() {
        ReprView::Int(n) => i32::try_from(n).ok(),
        _ => None,
    }
}
