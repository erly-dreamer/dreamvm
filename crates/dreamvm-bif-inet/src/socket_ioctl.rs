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
use std::os::fd::{AsFd, AsRawFd};

use dreamvm_bif_traits::{NativeBuild, NativeBuilt};

use dreamvm_term::RegionSetTermBuildRejection;

use erly_symbols::Atom;

/// Host-only result of one device-control read. No process term leaves the
/// descriptor lock; the caller builds this value in its selected destination.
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

fn selected_integer<'build>(
    builder: &mut NativeBuild<'_, 'build>,
    value: i64,
) -> Result<NativeBuilt<'build>, RegionSetTermBuildRejection> {
    if (dreamvm_term::fixnum::FIXNUM_MIN..=dreamvm_term::fixnum::FIXNUM_MAX).contains(&value) {
        builder.small(value)
    } else {
        builder.bigint(num_bigint::BigInt::from(value))
    }
}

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

fn selected_hardware_family(family: u16) -> Option<&'static str> {
    #[cfg(target_os = "linux")]
    {
        match family {
            libc::ARPHRD_NETROM => Some("netrom"),
            libc::ARPHRD_ETHER => Some("ether"),
            libc::ARPHRD_IEEE802 => Some("ieee802"),
            libc::ARPHRD_DLCI => Some("dlci"),
            libc::ARPHRD_IEEE1394 => Some("ieee1394"),
            libc::ARPHRD_LOOPBACK => Some("loopback"),
            519 => Some("rawip"),
            libc::ARPHRD_NONE => Some("none"),
            _ => None,
        }
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = family;
        None
    }
}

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

/// Read a nullary ioctl through a live borrowed descriptor.
pub(crate) fn selected_ioctl_nullary(
    fd: impl AsFd,
    name: &str,
    request: libc::c_ulong,
) -> io::Result<SelectedIoctlRead> {
    selected_ioctl_nullary_ordinal(fd.as_fd().as_raw_fd(), name, request)
}

pub(crate) fn selected_ioctl_by_index(
    fd: impl AsFd,
    request: libc::c_ulong,
    index: i32,
) -> io::Result<SelectedIoctlRead> {
    selected_ioctl_by_index_ordinal(fd.as_fd().as_raw_fd(), request, index)
}

pub(crate) fn selected_ioctl_by_name(
    fd: impl AsFd,
    name: &str,
    request: libc::c_ulong,
    interface: &[u8],
) -> io::Result<SelectedIoctlRead> {
    selected_ioctl_by_name_ordinal(fd.as_fd().as_raw_fd(), name, request, interface)
}

pub(crate) fn selected_ioctl_set(
    fd: impl AsFd,
    request: libc::c_ulong,
    interface: &[u8],
    value: SelectedIoctlWrite,
) -> io::Result<()> {
    selected_ioctl_set_ordinal(fd.as_fd().as_raw_fd(), request, interface, value)
}

pub(crate) fn selected_ioctl_set_flags<E>(
    fd: impl AsFd,
    request: libc::c_ulong,
    interface: &[u8],
    decode: impl FnOnce() -> Result<Vec<(i32, bool)>, E>,
) -> io::Result<Result<(), E>> {
    selected_ioctl_set_flags_ordinal(fd.as_fd().as_raw_fd(), request, interface, decode)
}

/// `IfReq` has the platform ifreq layout; its mutable borrow spans the syscall.
/// The kernel validates the descriptor ordinal and bounds writes by the
/// request-specific initialized structure, whether the caller owns the fd or
/// supplies a nonowning ordinal.
fn ioctl_ifreq(fd: std::os::fd::RawFd, request: libc::c_ulong, req: &mut IfReq) -> io::Result<()> {
    // SAFETY: matching initialized layout and live output pointer. The kernel
    // validates the descriptor ordinal, without a fabricated fd borrow.
    let ret = unsafe { libc::ioctl(fd, request as _, req as *mut IfReq) };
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
fn ioctl_int(fd: std::os::fd::RawFd, request: libc::c_ulong) -> io::Result<libc::c_int> {
    let mut value: libc::c_int = 0;
    // SAFETY: `value` is a live, initialised `c_int` the kernel overwrites.
    let ret = unsafe { libc::ioctl(fd, request as _, &mut value as *mut libc::c_int) };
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
fn ioctl_ifconf(fd: std::os::fd::RawFd) -> io::Result<Vec<(Vec<u8>, [u8; 16])>> {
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
        let ret = unsafe { libc::ioctl(fd, libc::SIOCGIFCONF as _, &mut conf as *mut IfConf) };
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
    let mut out = Vec::new();
    out.try_reserve_exact(filled / record)
        .map_err(|_| io::Error::from(io::ErrorKind::OutOfMemory))?;
    for chunk in buffer[..filled.min(buffer.len())].chunks_exact(record) {
        let name_bytes = &chunk[..IF_NAME_SIZE];
        let end = name_bytes
            .iter()
            .position(|byte| *byte == 0)
            .unwrap_or(IF_NAME_SIZE);
        let name = name_bytes[..end].to_vec();
        let mut sockaddr = [0u8; 16];
        sockaddr.copy_from_slice(&chunk[IF_NAME_SIZE..IF_NAME_SIZE + 16]);
        out.push((name, sockaddr));
    }
    Ok(out)
}

pub(crate) fn selected_ioctl_nullary_ordinal(
    fd: std::os::fd::RawFd,
    name: &str,
    request: libc::c_ulong,
) -> io::Result<SelectedIoctlRead> {
    if name == "gifconf" {
        let entries = ioctl_ifconf(fd)?;
        return Ok(SelectedIoctlRead::Interfaces(entries));
    }
    let value = ioctl_int(fd, request)?;
    if name == "atmark" {
        Ok(SelectedIoctlRead::Boolean(value != 0))
    } else {
        Ok(SelectedIoctlRead::Integer(value))
    }
}

pub(crate) fn selected_ioctl_by_index_ordinal(
    fd: std::os::fd::RawFd,
    request: libc::c_ulong,
    index: i32,
) -> io::Result<SelectedIoctlRead> {
    let mut req = IfReq::indexed(index);
    ioctl_ifreq(fd, request, &mut req)?;
    Ok(SelectedIoctlRead::InterfaceName(req.name_string()))
}

pub(crate) fn selected_ioctl_by_name_ordinal(
    fd: std::os::fd::RawFd,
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

#[derive(Clone, Copy)]
pub(crate) enum SelectedIoctlWrite {
    Integer(i32),
    Sockaddr([u8; 16]),
}

pub(crate) fn selected_ioctl_set_ordinal(
    fd: std::os::fd::RawFd,
    request: libc::c_ulong,
    interface: &[u8],
    value: SelectedIoctlWrite,
) -> io::Result<()> {
    let mut req = IfReq::named(interface);
    match value {
        SelectedIoctlWrite::Integer(value) => req.set_int(value),
        SelectedIoctlWrite::Sockaddr(value) => req.set_sockaddr(value),
    }
    ioctl_ifreq(fd, request, &mut req)
}

/// Keep OTP's GET-before-flag-map-validation order within one descriptor lock.
/// The caller's decoder borrows the lexical process argument only after the
/// host has returned the current flags, and no process term enters this owner.
pub(crate) fn selected_ioctl_set_flags_ordinal<E>(
    fd: std::os::fd::RawFd,
    request: libc::c_ulong,
    interface: &[u8],
    decode: impl FnOnce() -> Result<Vec<(i32, bool)>, E>,
) -> io::Result<Result<(), E>> {
    let mut req = IfReq::named(interface);
    ioctl_ifreq(fd, libc::SIOCGIFFLAGS as libc::c_ulong, &mut req)?;
    let changes = match decode() {
        Ok(changes) => changes,
        Err(error) => return Ok(Err(error)),
    };
    let mut flags = i32::from(req.short()) & 0xffff;
    for (bit, set) in changes {
        if set {
            flags |= bit;
        } else {
            flags &= !bit;
        }
    }
    req.set_short(flags as i16);
    ioctl_ifreq(fd, request, &mut req)?;
    Ok(Ok(()))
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

pub(crate) const fn ifget_flags(cflags: i32) -> u32 {
    let mut flags = 0u32;
    if (cflags & libc::IFF_UP) != 0 {
        flags |= 0x0001; // INET_IFF_UP
        flags |= 0x0010; // INET_IFF_RUNNING
    }
    if (cflags & libc::IFF_BROADCAST) != 0 {
        flags |= 0x0002; // INET_IFF_BROADCAST
    }
    if (cflags & libc::IFF_LOOPBACK) != 0 {
        flags |= 0x0004; // INET_IFF_LOOPBACK
    }
    if (cflags & libc::IFF_POINTOPOINT) != 0 {
        flags |= 0x0008; // INET_IFF_POINTTOPOINT
    }
    if (cflags & libc::IFF_MULTICAST) != 0 {
        flags |= 0x0020; // INET_IFF_MULTICAST
    }
    flags
}

fn sockaddr_to_buf_slice(data: &[u8; IF_REQ_UNION_SIZE]) -> Option<Vec<u8>> {
    let family = u16::from_ne_bytes([data[0], data[1]]) as i32;
    if family == libc::AF_INET || family == 0 {
        let mut out = Vec::with_capacity(5);
        out.push(1u8); // INET_AF_INET
        out.extend_from_slice(&data[4..8]);
        Some(out)
    } else if family == libc::AF_INET6 {
        let mut out = Vec::with_capacity(17);
        out.push(2u8); // INET_AF_INET6
        out.extend_from_slice(&data[8..24]);
        Some(out)
    } else {
        None
    }
}

pub(crate) fn inet_drv_getiflist(fd: std::os::fd::RawFd) -> Result<Vec<u8>, i32> {
    let entries = ioctl_ifconf(fd).map_err(|e| e.raw_os_error().unwrap_or(libc::EINVAL))?;
    let mut out = Vec::new();
    out.push(1u8); // INET_REP_OK
    for (name, sockaddr) in entries {
        let family = u16::from_ne_bytes([sockaddr[0], sockaddr[1]]) as i32;
        if family == libc::AF_INET || family == libc::AF_INET6 {
            out.extend_from_slice(&name);
            out.push(0u8);
        }
    }
    Ok(out)
}

pub(crate) fn inet_drv_ifget(
    fd: std::os::fd::RawFd,
    name: &[u8],
    opts: &[u8],
) -> Result<Vec<u8>, ()> {
    let mut req = IfReq::named(name);
    let mut out = Vec::new();
    out.push(1u8); // INET_REP_OK
    for &opt in opts {
        match opt {
            1 => {
                // INET_IFOPT_ADDR
                if ioctl_ifreq(fd, libc::SIOCGIFADDR as _, &mut req).is_ok()
                    && let Some(encoded) = sockaddr_to_buf_slice(&req.data)
                {
                    out.push(1);
                    out.extend_from_slice(&encoded);
                }
            }
            2 => {
                // INET_IFOPT_BROADADDR
                if ioctl_ifreq(fd, libc::SIOCGIFBRDADDR as _, &mut req).is_ok()
                    && let Some(encoded) = sockaddr_to_buf_slice(&req.data)
                {
                    out.push(2);
                    out.extend_from_slice(&encoded);
                }
            }
            3 => {
                // INET_IFOPT_DSTADDR
                if ioctl_ifreq(fd, libc::SIOCGIFDSTADDR as _, &mut req).is_ok()
                    && let Some(encoded) = sockaddr_to_buf_slice(&req.data)
                {
                    out.push(3);
                    out.extend_from_slice(&encoded);
                }
            }
            5 => {
                // INET_IFOPT_NETMASK
                if ioctl_ifreq(fd, libc::SIOCGIFNETMASK as _, &mut req).is_ok()
                    && let Some(encoded) = sockaddr_to_buf_slice(&req.data)
                {
                    out.push(5);
                    out.extend_from_slice(&encoded);
                }
            }
            4 => {
                // INET_IFOPT_MTU
                if ioctl_ifreq(fd, libc::SIOCGIFMTU as _, &mut req).is_ok() {
                    out.push(4);
                    out.extend_from_slice(&(req.int() as u32).to_be_bytes());
                }
            }
            6 => {
                // INET_IFOPT_FLAGS
                let flags = if ioctl_ifreq(fd, libc::SIOCGIFFLAGS as _, &mut req).is_ok() {
                    i32::from(req.short())
                } else {
                    0
                };
                let mapped = ifget_flags(flags);
                out.push(6);
                out.extend_from_slice(&mapped.to_be_bytes());
            }
            7 => {
                // INET_IFOPT_HWADDR
                if ioctl_ifreq(fd, libc::SIOCGIFHWADDR as _, &mut req).is_ok() {
                    out.push(7);
                    out.extend_from_slice(&6u16.to_be_bytes());
                    out.extend_from_slice(&req.data[2..8]);
                }
            }
            _ => return Err(()),
        }
    }
    Ok(out)
}

pub(crate) fn inet_drv_ifset(
    fd: std::os::fd::RawFd,
    name: &[u8],
    mut data: &[u8],
) -> Result<Vec<u8>, ()> {
    let mut req = IfReq::named(name);
    while !data.is_empty() {
        let opt = data[0];
        data = &data[1..];
        match opt {
            1 => {
                // INET_IFOPT_ADDR
                if data.is_empty() {
                    return Err(());
                }
                let family = data[0];
                data = &data[1..];
                if family == 1 {
                    if data.len() < 4 {
                        return Err(());
                    }
                    req.data = [0; IF_REQ_UNION_SIZE];
                    req.data[..2].copy_from_slice(&(libc::AF_INET as u16).to_ne_bytes());
                    req.data[4..8].copy_from_slice(&data[..4]);
                    data = &data[4..];
                    let _ = ioctl_ifreq(fd, libc::SIOCSIFADDR as _, &mut req);
                } else if family == 2 {
                    if data.len() < 16 {
                        return Err(());
                    }
                    req.data = [0; IF_REQ_UNION_SIZE];
                    req.data[..2].copy_from_slice(&(libc::AF_INET6 as u16).to_ne_bytes());
                    req.data[8..24].copy_from_slice(&data[..16]);
                    data = &data[16..];
                    let _ = ioctl_ifreq(fd, libc::SIOCSIFADDR as _, &mut req);
                } else {
                    return Err(());
                }
            }
            2 => {
                // INET_IFOPT_BROADADDR
                if data.is_empty() {
                    return Err(());
                }
                let family = data[0];
                data = &data[1..];
                if family == 1 {
                    if data.len() < 4 {
                        return Err(());
                    }
                    req.data = [0; IF_REQ_UNION_SIZE];
                    req.data[..2].copy_from_slice(&(libc::AF_INET as u16).to_ne_bytes());
                    req.data[4..8].copy_from_slice(&data[..4]);
                    data = &data[4..];
                    let _ = ioctl_ifreq(fd, libc::SIOCSIFBRDADDR as _, &mut req);
                } else if family == 2 {
                    if data.len() < 16 {
                        return Err(());
                    }
                    req.data = [0; IF_REQ_UNION_SIZE];
                    req.data[..2].copy_from_slice(&(libc::AF_INET6 as u16).to_ne_bytes());
                    req.data[8..24].copy_from_slice(&data[..16]);
                    data = &data[16..];
                    let _ = ioctl_ifreq(fd, libc::SIOCSIFBRDADDR as _, &mut req);
                } else {
                    return Err(());
                }
            }
            3 => {
                // INET_IFOPT_DSTADDR
                if data.is_empty() {
                    return Err(());
                }
                let family = data[0];
                data = &data[1..];
                if family == 1 {
                    if data.len() < 4 {
                        return Err(());
                    }
                    req.data = [0; IF_REQ_UNION_SIZE];
                    req.data[..2].copy_from_slice(&(libc::AF_INET as u16).to_ne_bytes());
                    req.data[4..8].copy_from_slice(&data[..4]);
                    data = &data[4..];
                    let _ = ioctl_ifreq(fd, libc::SIOCSIFDSTADDR as _, &mut req);
                } else if family == 2 {
                    if data.len() < 16 {
                        return Err(());
                    }
                    req.data = [0; IF_REQ_UNION_SIZE];
                    req.data[..2].copy_from_slice(&(libc::AF_INET6 as u16).to_ne_bytes());
                    req.data[8..24].copy_from_slice(&data[..16]);
                    data = &data[16..];
                    let _ = ioctl_ifreq(fd, libc::SIOCSIFDSTADDR as _, &mut req);
                } else {
                    return Err(());
                }
            }
            5 => {
                // INET_IFOPT_NETMASK
                if data.is_empty() {
                    return Err(());
                }
                let family = data[0];
                data = &data[1..];
                if family == 1 {
                    if data.len() < 4 {
                        return Err(());
                    }
                    req.data = [0; IF_REQ_UNION_SIZE];
                    req.data[..2].copy_from_slice(&(libc::AF_INET as u16).to_ne_bytes());
                    req.data[4..8].copy_from_slice(&data[..4]);
                    data = &data[4..];
                    let _ = ioctl_ifreq(fd, libc::SIOCSIFNETMASK as _, &mut req);
                } else if family == 2 {
                    if data.len() < 16 {
                        return Err(());
                    }
                    req.data = [0; IF_REQ_UNION_SIZE];
                    req.data[..2].copy_from_slice(&(libc::AF_INET6 as u16).to_ne_bytes());
                    req.data[8..24].copy_from_slice(&data[..16]);
                    data = &data[16..];
                    let _ = ioctl_ifreq(fd, libc::SIOCSIFNETMASK as _, &mut req);
                } else {
                    return Err(());
                }
            }
            4 => {
                // INET_IFOPT_MTU
                if data.len() < 4 {
                    return Err(());
                }
                let mtu = i32::from_be_bytes([data[0], data[1], data[2], data[3]]);
                data = &data[4..];
                req.set_int(mtu);
                let _ = ioctl_ifreq(fd, libc::SIOCSIFMTU as _, &mut req);
            }
            6 => {
                // INET_IFOPT_FLAGS
                if data.len() < 4 {
                    return Err(());
                }
                let eflags = u32::from_be_bytes([data[0], data[1], data[2], data[3]]);
                data = &data[4..];
                let flags0 = if ioctl_ifreq(fd, libc::SIOCGIFFLAGS as _, &mut req).is_ok() {
                    i32::from(req.short())
                } else {
                    0
                };
                let mut flags = flags0;
                if (eflags & 0x0001) != 0 {
                    flags |= libc::IFF_UP;
                }
                if (eflags & 0x0100) != 0 {
                    flags &= !libc::IFF_UP;
                }
                if (eflags & 0x0002) != 0 {
                    flags |= libc::IFF_BROADCAST;
                }
                if (eflags & 0x0200) != 0 {
                    flags &= !libc::IFF_BROADCAST;
                }
                if (eflags & 0x0008) != 0 {
                    flags |= libc::IFF_POINTOPOINT;
                }
                if (eflags & 0x0800) != 0 {
                    flags &= !libc::IFF_POINTOPOINT;
                }
                if flags != flags0 {
                    req.set_short(flags as i16);
                    let _ = ioctl_ifreq(fd, libc::SIOCSIFFLAGS as _, &mut req);
                }
            }
            7 => {
                // INET_IFOPT_HWADDR
                if data.len() < 2 {
                    return Err(());
                }
                let hwalen = u16::from_be_bytes([data[0], data[1]]) as usize;
                data = &data[2..];
                if data.len() < hwalen {
                    return Err(());
                }
                req.data = [0; IF_REQ_UNION_SIZE];
                let copy_len = hwalen.min(IF_REQ_UNION_SIZE - 2);
                req.data[2..2 + copy_len].copy_from_slice(&data[..copy_len]);
                data = &data[hwalen..];
                let _ = ioctl_ifreq(fd, libc::SIOCSIFHWADDR as _, &mut req);
            }
            _ => return Err(()),
        }
    }
    Ok(vec![1u8])
}

pub(crate) fn inet_drv_ctl_ifget(
    fd: std::os::fd::RawFd,
    data: &[u8],
) -> Result<Vec<u8>, &'static str> {
    if data.is_empty() {
        return Err("einval");
    }
    let namlen = data[0] as usize;
    if namlen + 1 > data.len() {
        return Err("einval");
    }
    let name = &data[1..=namlen];
    let opts = &data[namlen + 1..];
    inet_drv_ifget(fd, name, opts).map_err(|()| "einval")
}

pub(crate) fn inet_drv_ctl_ifset(
    fd: std::os::fd::RawFd,
    data: &[u8],
) -> Result<Vec<u8>, &'static str> {
    if data.is_empty() {
        return Err("einval");
    }
    let namlen = data[0] as usize;
    if namlen + 1 > data.len() {
        return Err("einval");
    }
    let name = &data[1..=namlen];
    let opts = &data[namlen + 1..];
    inet_drv_ifset(fd, name, opts).map_err(|()| "einval")
}
