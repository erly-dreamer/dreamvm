//! Raw socket operations with no safe standard-library equivalent.
//!
//! OTP exposes `{raw, Proto, OptNum, ValBin}` as a pass-through to the kernel
//! `setsockopt(2)` / `getsockopt(2)` syscalls with an arbitrary byte payload.
//! No safe Rust abstraction exists for this (socket2 and rustix only expose
//! typed options). This module wraps the two syscalls with a narrow unsafe
//! surface: `AsFd` in, `Result<(), io::Error>` / `Result<Vec<u8>, io::Error>`
//! out.
//!
//! The `#[allow(unsafe_code)]` attribute below covers only this module. The
//! crate's other necessary-FFI seams are isolated independently in
//! `getifaddrs.rs`, `net_nif.rs`, and `sctp_sys.rs`; all remaining modules are
//! safe Rust.
//!
//! OTP exposes `{raw, Proto, OptNum, ValBin}` as a pass-through to the kernel
//! `setsockopt(2)` / `getsockopt(2)` syscalls, implemented in OTP's inet
//! driver as `INET_REQ_SETOPTS`.
#![allow(unsafe_code)]

use std::io;
use std::os::fd::AsFd;
use std::os::unix::io::AsRawFd;

/// Decode OTP's native sockaddr suffix without retaining an Erlang value.
/// The capacity and transmitted length match `esock_decode_sockaddr_native`.
pub(crate) fn sendto_native_address(family: i32, bytes: &[u8]) -> Option<socket2::SockAddr> {
    let offset = std::mem::offset_of!(libc::sockaddr, sa_data);
    if bytes.len() > std::mem::size_of::<libc::sockaddr_storage>() - offset {
        return None;
    }
    // SAFETY: socket2 supplies initialized and aligned sockaddr storage. The
    // checked suffix fits wholly inside it, and the initialized family plus
    // suffix are exactly the bytes exposed by the returned address length.
    unsafe {
        socket2::SockAddr::try_init(|storage, length| {
            let address = storage.cast::<libc::sockaddr>();
            (*address).sa_family = family as libc::sa_family_t;
            std::ptr::copy_nonoverlapping(
                bytes.as_ptr(),
                storage.cast::<u8>().add(offset),
                bytes.len(),
            );
            *length = (offset + bytes.len()) as libc::socklen_t;
            #[cfg(any(
                target_os = "macos",
                target_os = "ios",
                target_os = "freebsd",
                target_os = "openbsd",
                target_os = "netbsd",
                target_os = "dragonfly"
            ))]
            {
                (*address).sa_len = *length as u8;
            }
            Ok(())
        })
        .ok()
        .map(|(_, address)| address)
    }
}

/// Preserve OTP's Unix path length, which excludes the terminating zero.
pub(crate) fn sendto_local_address(path: &[u8]) -> Option<socket2::SockAddr> {
    let offset = std::mem::offset_of!(libc::sockaddr_un, sun_path);
    let capacity = std::mem::size_of::<libc::sockaddr_un>() - offset;
    let termination = if cfg!(target_os = "linux") && path.first() == Some(&0) {
        0
    } else {
        1
    };
    if path.len().checked_add(termination)? > capacity {
        return None;
    }
    // SAFETY: socket2 supplies zeroed aligned storage large enough for
    // sockaddr_un. The checked path fits, and its initialized prefix defines
    // the exact OTP sockaddr length, including an abstract leading zero.
    unsafe {
        socket2::SockAddr::try_init(|storage, length| {
            let address = storage.cast::<libc::sockaddr_un>();
            (*address).sun_family = libc::AF_UNIX as libc::sa_family_t;
            std::ptr::copy_nonoverlapping(
                path.as_ptr(),
                (*address).sun_path.as_mut_ptr().cast(),
                path.len(),
            );
            *length = (offset + path.len()) as libc::socklen_t;
            #[cfg(any(
                target_os = "macos",
                target_os = "ios",
                target_os = "freebsd",
                target_os = "openbsd",
                target_os = "netbsd",
                target_os = "dragonfly"
            ))]
            {
                (*address).sun_len = *length as u8;
            }
            Ok(())
        })
        .ok()
        .map(|(_, address)| address)
    }
}

/// Send once on a kernel-validated ordinal, without claiming descriptor
/// ownership or a Rust borrow for an Erlang-supplied integer.
pub(crate) fn sendto_ordinal(
    fd: i32,
    data: &[u8],
    flags: i32,
    address: &socket2::SockAddr,
) -> io::Result<usize> {
    // SAFETY: data and the initialized sockaddr remain readable for this
    // synchronous syscall. The kernel validates fd; no pointer escapes.
    let written = unsafe {
        libc::sendto(
            fd,
            data.as_ptr().cast(),
            data.len(),
            flags,
            address.as_ptr().cast(),
            address.len(),
        )
    };
    if written < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(written as usize)
    }
}

/// Initialized control-message facts, without an Erlang backing owner.
pub(crate) struct SendControl {
    pub level: i32,
    pub kind: i32,
    pub data: Vec<u8>,
}

/// Initialized source-address bytes reported by one receive syscall.
pub(crate) struct ReceivedAddress {
    pub family: i32,
    pub reported_len: usize,
    pub bytes: Vec<u8>,
}

/// Receive one message on an owned or nonowning descriptor ordinal.
/// Address scratch is reserved before consuming data. The returned facts
/// contain no descriptor or Erlang owner and require no further syscall.
pub(crate) fn recvfrom_ordinal(
    fd: i32,
    data: &mut [u8],
    flags: i32,
) -> io::Result<(usize, ReceivedAddress)> {
    let capacity = std::mem::size_of::<libc::sockaddr_storage>();
    let mut bytes = Vec::new();
    bytes
        .try_reserve_exact(capacity)
        .map_err(|_| io::Error::from(io::ErrorKind::OutOfMemory))?;
    bytes.resize(capacity, 0);
    // Keep the aligned ABI storage as MaybeUninit so reading initialized
    // bytes never moves a Rust struct whose padding could become uninitialized.
    let mut address = std::mem::MaybeUninit::<libc::sockaddr_storage>::zeroed();
    let mut length = libc::socklen_t::try_from(capacity)
        .map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
    // SAFETY: data is exclusive initialized output storage. The aligned
    // address allocation is completely initialized, with an exclusive length
    // pointer describing its capacity. The kernel validates fd and retains
    // no pointer after this synchronous call.
    let received = unsafe {
        libc::recvfrom(
            fd,
            data.as_mut_ptr().cast(),
            data.len(),
            flags,
            address.as_mut_ptr().cast(),
            &mut length,
        )
    };
    if received < 0 {
        return Err(io::Error::last_os_error());
    }
    let reported_len = length as usize;
    // SAFETY: every source byte was initialized before the syscall, including
    // bytes the kernel left untouched. Both allocations cover capacity bytes.
    unsafe {
        std::ptr::copy_nonoverlapping(address.as_ptr().cast::<u8>(), bytes.as_mut_ptr(), capacity);
    }
    let family_offset = std::mem::offset_of!(libc::sockaddr, sa_family);
    // SAFETY: the entire address allocation remains initialized. Reading one
    // integer at its ABI field offset is in bounds, even for a zero-length
    // source address, for which the initial family remains AF_UNSPEC.
    let family = unsafe {
        std::ptr::read_unaligned(
            bytes
                .as_ptr()
                .add(family_offset)
                .cast::<libc::sa_family_t>(),
        )
    };
    bytes.truncate(reported_len.min(capacity));
    Ok((
        received as usize,
        ReceivedAddress {
            family: i32::from(family),
            reported_len,
            bytes,
        },
    ))
}

/// One initialized ancillary header and its platform-qualified byte ranges.
pub(crate) struct ReceivedControlHeader {
    pub level: i32,
    pub kind: i32,
    pub data: std::ops::Range<usize>,
    pub next: usize,
}

/// Decode only complete headers, using the host CMSG data and padding ABI.
/// An absent header ends iteration; malformed bounds are an explicit refusal.
pub(crate) fn received_control_header(
    bytes: &[u8],
    offset: usize,
) -> Option<Result<ReceivedControlHeader, ()>> {
    let header = bytes.get(offset..)?;
    if header.len() < std::mem::size_of::<libc::cmsghdr>() {
        return None;
    }
    // SAFETY: every integer field lies in the complete initialized header.
    // Field pointers create no references and unaligned reads permit byte
    // storage. This also preserves the actual platform cmsg_len field width.
    // BSD uses a narrower cmsg_len than Linux's size_t.
    #[allow(clippy::unnecessary_cast)]
    let (length, level, kind) = unsafe {
        let pointer = header.as_ptr().cast::<libc::cmsghdr>();
        (
            std::ptr::addr_of!((*pointer).cmsg_len).read_unaligned() as usize,
            std::ptr::addr_of!((*pointer).cmsg_level).read_unaligned(),
            std::ptr::addr_of!((*pointer).cmsg_type).read_unaligned(),
        )
    };
    // SAFETY: these macros compute initialized integer layout facts only.
    let data_offset = unsafe { libc::CMSG_LEN(0) } as usize;
    let Some(end) = offset.checked_add(length) else {
        return Some(Err(()));
    };
    if length < data_offset || end > bytes.len() {
        return Some(Err(()));
    }
    let Ok(payload) = u32::try_from(length - data_offset) else {
        return Some(Err(()));
    };
    let space = unsafe { libc::CMSG_SPACE(payload) } as usize;
    let Some(next) = offset.checked_add(space).filter(|next| *next > offset) else {
        return Some(Err(()));
    };
    Some(Ok(ReceivedControlHeader {
        level,
        kind,
        data: offset + data_offset..end,
        next,
    }))
}

/// A consumed message retains freshly received descriptor ownership until
/// its destination result is accepted. Dropping it closes untransferred rights.
pub(crate) struct ReceivedMessage {
    pub count: usize,
    pub address: ReceivedAddress,
    pub control: Vec<u8>,
    pub flags: i32,
    pub rights: Vec<std::os::fd::OwnedFd>,
}

/// Receive initialized message facts once. Every buffer and descriptor slot
/// is reserved before the syscall, so allocation refusal cannot strand rights.
pub(crate) fn recvmsg_ordinal(
    fd: i32,
    data: &mut [u8],
    control_capacity: usize,
    flags: i32,
) -> io::Result<ReceivedMessage> {
    use std::os::fd::FromRawFd;
    let allocation = || io::Error::from(io::ErrorKind::OutOfMemory);
    let address_capacity = std::mem::size_of::<libc::sockaddr_storage>();
    let mut address_bytes = Vec::new();
    address_bytes
        .try_reserve_exact(address_capacity)
        .map_err(|_| allocation())?;
    address_bytes.resize(address_capacity, 0);
    let mut control = Vec::new();
    control
        .try_reserve_exact(control_capacity)
        .map_err(|_| allocation())?;
    control.resize(control_capacity, 0);
    let mut rights = Vec::new();
    rights
        .try_reserve_exact(control_capacity / std::mem::size_of::<i32>())
        .map_err(|_| allocation())?;
    let mut address = std::mem::MaybeUninit::<libc::sockaddr_storage>::zeroed();
    let mut vector = libc::iovec {
        iov_base: data.as_mut_ptr().cast(),
        iov_len: data.len(),
    };
    // SAFETY: zero is a valid initial msghdr, including all platform padding.
    let mut message: libc::msghdr = unsafe { std::mem::zeroed() };
    message.msg_name = address.as_mut_ptr().cast();
    message.msg_namelen = address_capacity as libc::socklen_t;
    message.msg_iov = &mut vector;
    message.msg_iovlen = 1;
    message.msg_control = control.as_mut_ptr().cast();
    // BSD msg_controllen is narrower than Linux's size_t.
    #[allow(clippy::useless_conversion)]
    let control_length = control_capacity
        .try_into()
        .map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
    message.msg_controllen = control_length;
    // SAFETY: all output buffers are exclusive, initialized, and live through
    // this synchronous call. The kernel validates fd and retains no pointers.
    let count = unsafe { libc::recvmsg(fd, &mut message, flags) };
    if count < 0 {
        return Err(io::Error::last_os_error());
    }
    control.truncate((message.msg_controllen as usize).min(control_capacity));
    // SAFETY: initialized ABI storage and destination both cover this copy.
    unsafe {
        std::ptr::copy_nonoverlapping(
            address.as_ptr().cast::<u8>(),
            address_bytes.as_mut_ptr(),
            address_capacity,
        );
    }
    let family_offset = std::mem::offset_of!(libc::sockaddr, sa_family);
    // SAFETY: the family field is in the completely initialized allocation.
    let family = unsafe {
        std::ptr::read_unaligned(
            address_bytes
                .as_ptr()
                .add(family_offset)
                .cast::<libc::sa_family_t>(),
        )
    };
    let reported_len = message.msg_namelen as usize;
    address_bytes.truncate(reported_len.min(address_capacity));
    let mut offset = 0usize;
    while let Some(Ok(header)) = received_control_header(&control, offset) {
        if header.level == libc::SOL_SOCKET && header.kind == libc::SCM_RIGHTS {
            for bytes in control[header.data].chunks_exact(std::mem::size_of::<i32>()) {
                let ordinal = i32::from_ne_bytes(bytes.try_into().expect("descriptor width"));
                if ordinal >= 0 {
                    // SAFETY: SCM_RIGHTS contains new descriptors installed by
                    // this successful recvmsg. Each is adopted exactly once.
                    rights.push(unsafe { std::os::fd::OwnedFd::from_raw_fd(ordinal) });
                }
            }
        }
        offset = header.next;
    }
    Ok(ReceivedMessage {
        count: count as usize,
        address: ReceivedAddress {
            family: i32::from(family),
            reported_len,
            bytes: address_bytes,
        },
        control,
        flags: message.msg_flags,
        rights,
    })
}

/// Encode the host control ABI inside OTP's configured write-control capacity.
/// Each header and padding byte is initialized before the synchronous syscall.
pub(crate) fn sendmsg_control(
    controls: &[SendControl],
    capacity: usize,
) -> io::Result<Option<Vec<u8>>> {
    // SAFETY: CMSG_LEN computes the platform header offset from zero data.
    let header = unsafe { libc::CMSG_LEN(0) } as usize;
    let mut bytes = Vec::new();
    for control in controls {
        let Ok(data_length) = u32::try_from(control.data.len()) else {
            return Ok(None);
        };
        let Some(length) = header.checked_add(control.data.len()) else {
            return Ok(None);
        };
        // SAFETY: the length is representable by the host CMSG macro input.
        let space = unsafe { libc::CMSG_SPACE(data_length) } as usize;
        if space < length {
            return Ok(None);
        }
        let Some(end) = bytes.len().checked_add(space) else {
            return Ok(None);
        };
        if end > capacity {
            return Ok(None);
        }
        let offset = bytes.len();
        bytes
            .try_reserve(space)
            .map_err(|_| io::Error::from(io::ErrorKind::OutOfMemory))?;
        bytes.resize(end, 0);
        let native_length: libc::size_t = length;
        #[cfg(any(
            target_os = "macos",
            target_os = "ios",
            target_os = "freebsd",
            target_os = "openbsd",
            target_os = "netbsd",
            target_os = "dragonfly"
        ))]
        let native_length = libc::socklen_t::try_from(length)
            .map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
        let mut copy_field = |field: usize, value: &[u8]| {
            bytes[offset + field..offset + field + value.len()].copy_from_slice(value);
        };
        copy_field(
            std::mem::offset_of!(libc::cmsghdr, cmsg_len),
            &native_length.to_ne_bytes(),
        );
        copy_field(
            std::mem::offset_of!(libc::cmsghdr, cmsg_level),
            &control.level.to_ne_bytes(),
        );
        copy_field(
            std::mem::offset_of!(libc::cmsghdr, cmsg_type),
            &control.kind.to_ne_bytes(),
        );
        bytes[offset + header..offset + length].copy_from_slice(&control.data);
    }
    Ok(Some(bytes))
}

/// Encode OTP's signed timestamp fields without copying Rust padding.
pub(crate) fn sendmsg_time_payload(
    seconds: i64,
    fraction: i64,
    nanoseconds: bool,
) -> io::Result<Option<Vec<u8>>> {
    let seconds = match libc::time_t::try_from(seconds) {
        Ok(value) => value,
        Err(_) => return Ok(None),
    };
    let mut bytes = Vec::new();
    if nanoseconds {
        let fraction = match libc::c_long::try_from(fraction) {
            Ok(value) => value,
            Err(_) => return Ok(None),
        };
        bytes
            .try_reserve_exact(std::mem::size_of::<libc::timespec>())
            .map_err(|_| io::Error::from(io::ErrorKind::OutOfMemory))?;
        bytes.resize(std::mem::size_of::<libc::timespec>(), 0);
        let offset = std::mem::offset_of!(libc::timespec, tv_sec);
        bytes[offset..offset + std::mem::size_of_val(&seconds)]
            .copy_from_slice(&seconds.to_ne_bytes());
        let offset = std::mem::offset_of!(libc::timespec, tv_nsec);
        bytes[offset..offset + std::mem::size_of_val(&fraction)]
            .copy_from_slice(&fraction.to_ne_bytes());
    } else {
        let fraction = match libc::suseconds_t::try_from(fraction) {
            Ok(value) => value,
            Err(_) => return Ok(None),
        };
        bytes
            .try_reserve_exact(std::mem::size_of::<libc::timeval>())
            .map_err(|_| io::Error::from(io::ErrorKind::OutOfMemory))?;
        bytes.resize(std::mem::size_of::<libc::timeval>(), 0);
        let offset = std::mem::offset_of!(libc::timeval, tv_sec);
        bytes[offset..offset + std::mem::size_of_val(&seconds)]
            .copy_from_slice(&seconds.to_ne_bytes());
        let offset = std::mem::offset_of!(libc::timeval, tv_usec);
        bytes[offset..offset + std::mem::size_of_val(&fraction)]
            .copy_from_slice(&fraction.to_ne_bytes());
    }
    Ok(Some(bytes))
}

/// Send one inspected IOV prefix through the exact descriptor ordinal.
/// All borrowed data and the optional initialized address live through this
/// call. The kernel validates the descriptor; no Rust fd owner is fabricated.
pub(crate) fn sendmsg_ordinal(
    fd: i32,
    chunks: &[Vec<u8>],
    flags: i32,
    address: Option<&socket2::SockAddr>,
    control: &[u8],
) -> io::Result<usize> {
    let mut vectors = Vec::new();
    vectors
        .try_reserve_exact(chunks.len())
        .map_err(|_| io::Error::from(io::ErrorKind::OutOfMemory))?;
    for chunk in chunks {
        vectors.push(libc::iovec {
            iov_base: chunk.as_ptr().cast_mut().cast(),
            iov_len: chunk.len(),
        });
    }
    // SAFETY: a zeroed msghdr represents absent optional fields. Every pointer
    // below names initialized storage retained throughout sendmsg, which only
    // reads that storage. No pointer is retained by the kernel after return.
    let mut message: libc::msghdr = unsafe { std::mem::zeroed() };
    if let Some(address) = address {
        message.msg_name = address.as_ptr().cast_mut().cast();
        message.msg_namelen = address.len();
    }
    message.msg_iov = vectors.as_mut_ptr();
    // BSD msg_iovlen is a signed C integer rather than Linux's size_t.
    #[allow(clippy::useless_conversion)]
    let vector_count = vectors
        .len()
        .try_into()
        .map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
    message.msg_iovlen = vector_count;
    if !control.is_empty() {
        message.msg_control = control.as_ptr().cast_mut().cast();
        // BSD msg_controllen can refuse a length representable by size_t.
        #[allow(clippy::useless_conversion)]
        let control_length = control
            .len()
            .try_into()
            .map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
        message.msg_controllen = control_length;
    }
    // SAFETY: all msghdr ranges were initialized and remain alive for this
    // synchronous read-only syscall. Descriptor validation belongs to kernel.
    let written = unsafe { libc::sendmsg(fd, &message, flags) };
    if written < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(written as usize)
    }
}

/// One fully projected message for the Linux `sendmmsg(2)` batch.
///
/// Every borrowed byte slice and address remains owned by the caller until
/// the synchronous syscall returns. Empty binary cells have already been
/// counted by the lexical reader and need no host vector entry.
#[cfg(target_os = "linux")]
pub(crate) struct SendMmsgMessage<'a> {
    pub chunks: &'a [Vec<u8>],
    pub address: Option<&'a socket2::SockAddr>,
    pub control: &'a [u8],
}

/// Distinguish pre-syscall storage refusal from an errno returned by the
/// kernel. Retrying a host `ENOMEM` as if no syscall had run would change the
/// private NIF result.
#[cfg(target_os = "linux")]
pub(crate) enum SendMmsgFailure {
    Allocation,
    Io(io::Error),
}

/// Submit one nonblocking message batch on an existing descriptor ordinal.
///
/// The returned byte counts name only messages updated by this syscall. All
/// header, vector, and result storage is allocated before the host effect so
/// the caller can retain the exact outcome across destination retries.
#[cfg(target_os = "linux")]
pub(crate) fn sendmmsg_ordinal(
    fd: i32,
    messages: &[SendMmsgMessage<'_>],
    flags: i32,
) -> Result<Vec<usize>, SendMmsgFailure> {
    let count = u32::try_from(messages.len())
        .map_err(|_| SendMmsgFailure::Io(io::ErrorKind::InvalidInput.into()))?;
    let mut vectors = Vec::new();
    vectors
        .try_reserve_exact(messages.len())
        .map_err(|_| SendMmsgFailure::Allocation)?;
    for message in messages {
        let mut parts = Vec::new();
        parts
            .try_reserve_exact(message.chunks.len())
            .map_err(|_| SendMmsgFailure::Allocation)?;
        for chunk in message.chunks {
            parts.push(libc::iovec {
                iov_base: chunk.as_ptr().cast_mut().cast(),
                iov_len: chunk.len(),
            });
        }
        vectors.push(parts);
    }
    let mut headers = Vec::new();
    headers
        .try_reserve_exact(messages.len())
        .map_err(|_| SendMmsgFailure::Allocation)?;
    for (message, parts) in messages.iter().zip(&mut vectors) {
        // SAFETY: zero is the C ABI representation of absent msghdr optional
        // fields and a zero message length. Every populated pointer below
        // names initialized caller or local storage alive through the syscall.
        let mut header: libc::mmsghdr = unsafe { std::mem::zeroed() };
        if let Some(address) = message.address {
            header.msg_hdr.msg_name = address.as_ptr().cast_mut().cast();
            header.msg_hdr.msg_namelen = address.len();
        }
        header.msg_hdr.msg_iov = parts.as_mut_ptr();
        header.msg_hdr.msg_iovlen = parts.len();
        if !message.control.is_empty() {
            header.msg_hdr.msg_control = message.control.as_ptr().cast_mut().cast();
            header.msg_hdr.msg_controllen = message.control.len();
        }
        headers.push(header);
    }
    let mut written = Vec::new();
    written
        .try_reserve_exact(messages.len())
        .map_err(|_| SendMmsgFailure::Allocation)?;
    written.resize(messages.len(), 0);
    // SAFETY: each mmsghdr points only into initialized, stable caller or
    // local storage. The descriptor stays under the caller's socket-state
    // lock, and the kernel retains no pointer after this synchronous call.
    let updated = unsafe { libc::sendmmsg(fd, headers.as_mut_ptr(), count, flags) };
    if updated < 0 {
        return Err(SendMmsgFailure::Io(io::Error::last_os_error()));
    }
    let updated = usize::try_from(updated)
        .map_err(|_| SendMmsgFailure::Io(io::ErrorKind::InvalidData.into()))?;
    for (length, header) in written.iter_mut().zip(&headers).take(updated) {
        *length = header.msg_len as usize;
    }
    written.truncate(updated);
    Ok(written)
}

/// Apply the pinned modern IPv4 membership ABI to the current descriptor
/// ordinal. Only the kernel owns descriptor validation; no Rust borrow is
/// fabricated for a nonowning adopted descriptor.
#[cfg(target_os = "linux")]
pub(crate) fn write_ipv4_membership_ordinal(
    fd: i32,
    option: i32,
    multiaddr: [u8; 4],
    interface: [u8; 4],
    sourceaddr: Option<[u8; 4]>,
) -> io::Result<()> {
    let address = |bytes| libc::in_addr {
        s_addr: u32::from_ne_bytes(bytes),
    };
    let result = if let Some(sourceaddr) = sourceaddr {
        let request = libc::ip_mreq_source {
            imr_multiaddr: address(multiaddr),
            imr_interface: address(interface),
            imr_sourceaddr: address(sourceaddr),
        };
        // SAFETY: the initialized C membership structure lives throughout
        // this synchronous syscall. The kernel validates fd and copies the
        // exact structure size; neither pointer nor ownership escapes.
        unsafe {
            libc::setsockopt(
                fd,
                libc::IPPROTO_IP,
                option,
                (&request as *const libc::ip_mreq_source).cast(),
                std::mem::size_of_val(&request) as libc::socklen_t,
            )
        }
    } else {
        let request = libc::ip_mreq {
            imr_multiaddr: address(multiaddr),
            imr_interface: address(interface),
        };
        // SAFETY: the same initialized-structure syscall contract applies.
        unsafe {
            libc::setsockopt(
                fd,
                libc::IPPROTO_IP,
                option,
                (&request as *const libc::ip_mreq).cast(),
                std::mem::size_of_val(&request) as libc::socklen_t,
            )
        }
    };
    if result == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

/// Preserve OTP's distinct `null` filter as a null pointer and zero length.
/// Non-null filters carry their fully initialized Linux ABI bytes.
#[cfg(target_os = "linux")]
pub(crate) fn write_ipv4_filter_ordinal(fd: i32, payload: Option<&[u8]>) -> io::Result<()> {
    if let Some(payload) = payload {
        return raw_setsockopt_ordinal(fd, libc::IPPROTO_IP, libc::IP_MSFILTER, payload);
    }
    // SAFETY: a null pointer with zero length is OTP's explicit filter reset
    // request. The kernel validates the ordinal and never reads payload bytes.
    let result =
        unsafe { libc::setsockopt(fd, libc::IPPROTO_IP, libc::IP_MSFILTER, std::ptr::null(), 0) };
    if result == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

/// Dissolve a datagram socket's default peer with `connect(2)` to an
/// `AF_UNSPEC` address.
///
/// OTP uses the prefix ending immediately before `sockaddr::sa_data`, rather
/// than the full structure. Linux needs this before reconnecting an already
/// connected IP datagram socket so it will select a source address for the new
/// route. The inet driver also uses it after every failed UDP connect and
/// deliberately ignores the cleanup result.
///
/// # Safety contract (isolated here)
///
/// `address` is fully initialized and lives through the call. `length` covers
/// only its initialized `sa_family` prefix. `AsFd` keeps the descriptor open
/// for the call, and `connect(2)` does not retain the pointer.
pub fn disconnect_datagram_peer(fd: impl AsFd) -> io::Result<()> {
    disconnect_datagram_peer_ordinal(fd.as_fd().as_raw_fd())
}

/// Disassociate the kernel-validated external ordinal without acquiring it.
pub(crate) fn disconnect_datagram_peer_ordinal(fd: i32) -> io::Result<()> {
    // SAFETY: `sockaddr` is a plain C address container and its all-zero state
    // is the portable unspecified address. The family is set explicitly next.
    let mut address: libc::sockaddr = unsafe { std::mem::zeroed() };
    address.sa_family = libc::AF_UNSPEC as libc::sa_family_t;
    let length = std::mem::offset_of!(libc::sockaddr, sa_data) as libc::socklen_t;
    // SAFETY: the initialized address is readable for length bytes; the kernel
    // validates fd and retains no pointer or Rust descriptor borrow.
    let ret = unsafe { libc::connect(fd, &address as *const libc::sockaddr, length) };
    if ret == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

/// Apply an arbitrary `setsockopt(2)` call to `fd`.
///
/// `level` is the socket option level (e.g. `libc::SOL_SOCKET`),
/// `optname` is the option name (e.g. `libc::SO_RCVBUF`), and
/// `val` is the raw option payload bytes.
///
/// Returns `Ok(())` on success, `Err(io::Error::last_os_error())` on failure.
///
/// # Safety contract (isolated here)
///
/// `libc::setsockopt` takes a raw pointer to `val` and its length. The pointer
/// is valid for the duration of the call (stack-local slice borrow). The fd is
/// borrowed from `AsFd`, so it is valid and open for the call duration. The
/// only invariant callers must uphold is that `val` contains a well-formed
/// value for the given `(level, optname)` pair. An incorrect value is a
/// caller bug but not memory-unsafe (the kernel validates the payload and
/// returns `EINVAL`). DREAM passes the bytes directly from the Erlang binary
/// term without interpretation, matching OTP's pass-through semantics.
pub fn raw_setsockopt(fd: impl AsFd, level: i32, optname: i32, val: &[u8]) -> io::Result<()> {
    raw_setsockopt_ordinal(fd.as_fd().as_raw_fd(), level, optname, val)
}

/// Apply an option to an Erlang descriptor ordinal without claiming a Rust
/// borrow or ownership. The kernel validates the ordinal on every call.
pub(crate) fn raw_setsockopt_ordinal(
    fd: i32,
    level: i32,
    optname: i32,
    val: &[u8],
) -> io::Result<()> {
    let length = libc::socklen_t::try_from(val.len())
        .map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
    // `val.as_ptr()` is a valid pointer to `val.len()` initialised bytes.
    // SAFETY: the kernel validates fd and copies only the initialized slice;
    // no pointer or descriptor borrow escapes the syscall.
    let ret = unsafe {
        libc::setsockopt(
            fd,
            level,
            optname,
            val.as_ptr() as *const libc::c_void,
            length,
        )
    };
    if ret == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

/// Read an arbitrary `getsockopt(2)` value into a caller-supplied buffer,
/// returning how many bytes the kernel actually wrote.
///
/// Unlike [`raw_getsockopt`], the buffer's initial contents are handed to the
/// kernel as well. Association-scoped SCTP options are read that way: the
/// caller seeds the value with the `assoc_id` selecting which association to
/// report on, and the kernel overwrites the rest.
///
/// Returns `Err(io::Error::last_os_error())` on failure.
///
/// # Safety contract (isolated here)
///
/// Identical to [`raw_getsockopt`]; see its documentation.
pub fn raw_getsockopt_into(
    fd: impl AsFd,
    level: i32,
    optname: i32,
    buf: &mut [u8],
) -> io::Result<usize> {
    raw_getsockopt_into_ordinal(fd.as_fd().as_raw_fd(), level, optname, buf)
}

/// Read into a bounded initialized buffer while the kernel validates an
/// Erlang descriptor ordinal. This does not manufacture a BorrowedFd.
pub(crate) fn raw_getsockopt_into_ordinal(
    fd: i32,
    level: i32,
    optname: i32,
    buf: &mut [u8],
) -> io::Result<usize> {
    let mut optlen = libc::socklen_t::try_from(buf.len())
        .map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
    // SAFETY: same argument as `raw_setsockopt`. `buf` is a valid mutable
    // buffer of `buf.len()` bytes; the kernel writes at most `optlen` bytes and
    // updates `optlen` to the actual length written. No aliasing beyond call.
    let ret = unsafe {
        libc::getsockopt(
            fd,
            level,
            optname,
            buf.as_mut_ptr() as *mut libc::c_void,
            &mut optlen,
        )
    };
    // POSIX specifies 0 on success, but Linux's `SCTP_SOCKOPT_PEELOFF` returns
    // the *new descriptor* as the syscall result, so a positive return is a
    // success too. OTP's driver tests the same way (`IS_SOCKET_ERROR` is
    // `< 0`); treating anything non-zero as failure would read a stale `errno`.
    if ret >= 0 {
        Ok((optlen as usize).min(buf.len()))
    } else {
        Err(io::Error::last_os_error())
    }
}

/// Read the platform linger structure without inventing a descriptor borrow.
pub(crate) fn read_linger_ordinal(fd: i32) -> io::Result<(bool, i32)> {
    let mut value = libc::linger {
        l_onoff: 0,
        l_linger: 0,
    };
    let mut length = std::mem::size_of_val(&value) as libc::socklen_t;
    // SAFETY: value and length are initialized writable objects, and the
    // supplied length is exactly the platform linger structure size.
    let result = unsafe {
        libc::getsockopt(
            fd,
            libc::SOL_SOCKET,
            libc::SO_LINGER,
            (&mut value as *mut libc::linger).cast(),
            &mut length,
        )
    };
    if result < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok((value.l_onoff != 0, value.l_linger))
    }
}

/// Write the platform linger structure; the kernel validates the ordinal.
pub(crate) fn write_linger_ordinal(fd: i32, onoff: bool, seconds: i32) -> io::Result<()> {
    let value = libc::linger {
        l_onoff: i32::from(onoff),
        l_linger: seconds,
    };
    // SAFETY: value is a fully initialized platform linger structure, readable
    // for the syscall duration. Neither pointer nor fd ownership escapes.
    let result = unsafe {
        libc::setsockopt(
            fd,
            libc::SOL_SOCKET,
            libc::SO_LINGER,
            (&value as *const libc::linger).cast(),
            std::mem::size_of_val(&value) as libc::socklen_t,
        )
    };
    if result < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

/// Result of one sendfile syscall, including progress on an error return.
pub(crate) struct SendfileSyscall {
    /// Bytes transferred by this syscall, including a partial error result.
    pub bytes: usize,
    /// Errno from this same syscall, preserved independently of progress.
    pub error: Option<io::Error>,
}

/// Send one file range through an output descriptor ordinal.
///
/// The caller locks the sole socket state. The kernel validates the output
/// ordinal; no descriptor borrow or owner is manufactured for it. The input
/// is the admitted worker's actual owned duplicate. BSD progress and errno
/// remain together so the consumer can apply OTP's count-before-error rule.
pub(crate) fn sendfile_ordinal(
    output: i32,
    input: std::os::fd::BorrowedFd<'_>,
    offset: &mut i64,
    count: usize,
) -> SendfileSyscall {
    let failure = |error| SendfileSyscall {
        bytes: 0,
        error: Some(error),
    };
    let native_offset = *offset as libc::off_t;
    if native_offset as i64 != *offset {
        return failure(io::Error::from_raw_os_error(libc::EINVAL));
    }
    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        let mut native_offset = native_offset;
        let previous = native_offset;
        // SAFETY: initialized exclusive off_t storage. The kernel validates
        // both integers; no output descriptor owner or borrow is fabricated.
        let result =
            unsafe { libc::sendfile(output, input.as_raw_fd(), &mut native_offset, count) };
        let error = (result < 0).then(io::Error::last_os_error);
        let Some(bytes) = native_offset
            .checked_sub(previous)
            .and_then(|bytes| usize::try_from(bytes).ok())
            .filter(|bytes| *bytes <= count)
        else {
            return failure(io::Error::from(io::ErrorKind::InvalidData));
        };
        // off_t can be narrower than the public offset on 32-bit hosts.
        #[allow(clippy::unnecessary_cast)]
        let updated_offset = native_offset as i64;
        *offset = updated_offset;
        SendfileSyscall { bytes, error }
    }
    #[cfg(any(
        target_os = "macos",
        target_os = "ios",
        target_os = "freebsd",
        target_os = "dragonfly"
    ))]
    {
        #[cfg(any(target_os = "macos", target_os = "ios"))]
        let mut sent = match libc::off_t::try_from(count) {
            Ok(count) => count,
            Err(_) => return failure(io::Error::from_raw_os_error(libc::EINVAL)),
        };
        #[cfg(any(target_os = "freebsd", target_os = "dragonfly"))]
        let mut sent: libc::off_t = 0;
        #[cfg(any(target_os = "macos", target_os = "ios"))]
        // SAFETY: initialized exclusive byte-count storage, no optional
        // headers/trailers, and kernel-validated descriptor integers.
        let result = unsafe {
            libc::sendfile(
                input.as_raw_fd(),
                output,
                native_offset,
                &mut sent,
                std::ptr::null_mut(),
                0,
            )
        };
        #[cfg(any(target_os = "freebsd", target_os = "dragonfly"))]
        // SAFETY: initialized exclusive byte-count storage, no optional
        // headers/trailers, and kernel-validated descriptor integers.
        let result = unsafe {
            libc::sendfile(
                input.as_raw_fd(),
                output,
                native_offset,
                count,
                std::ptr::null_mut(),
                &mut sent,
                0,
            )
        };
        let error = (result < 0).then(io::Error::last_os_error);
        let Some(bytes) = usize::try_from(sent).ok().filter(|bytes| *bytes <= count) else {
            return failure(io::Error::from(io::ErrorKind::InvalidData));
        };
        let Some(next_offset) = offset.checked_add(sent as i64) else {
            return failure(io::Error::from_raw_os_error(libc::EOVERFLOW));
        };
        *offset = next_offset;
        SendfileSyscall { bytes, error }
    }
    #[cfg(not(any(
        target_os = "linux",
        target_os = "android",
        target_os = "macos",
        target_os = "ios",
        target_os = "freebsd",
        target_os = "dragonfly"
    )))]
    {
        let _ = (output, input, count, native_offset);
        failure(io::Error::from(io::ErrorKind::Unsupported))
    }
}

/// Read an arbitrary `getsockopt(2)` value from `fd` into a `Vec<u8>` of
/// exactly `size` bytes.
///
/// `level` is the socket option level, `optname` is the option name, and
/// `size` is the requested buffer size. On success the vector contains the
/// bytes the kernel wrote (which may be shorter than `size` if the kernel
/// truncated).
///
/// Returns `Ok(Vec<u8>)` on success, `Err(io::Error::last_os_error())` on failure.
pub fn raw_getsockopt(fd: impl AsFd, level: i32, optname: i32, size: usize) -> io::Result<Vec<u8>> {
    let mut buf = Vec::new();
    buf.try_reserve_exact(size)
        .map_err(|_| io::Error::from(io::ErrorKind::OutOfMemory))?;
    buf.resize(size, 0);
    raw_getsockopt_buffer(fd, level, optname, buf)
}

/// Read a raw query using its supplied initialization bytes.
///
/// The caller retains the canonical descriptor and owns the initialized buffer.
/// # Errors
/// Returns the host query error or an invalid buffer length.
pub(crate) fn raw_getsockopt_buffer(
    fd: impl AsFd,
    level: i32,
    optname: i32,
    buf: Vec<u8>,
) -> io::Result<Vec<u8>> {
    raw_getsockopt_buffer_ordinal(fd.as_fd().as_raw_fd(), level, optname, buf)
}

/// Read a supplied raw query buffer without borrowing or adopting an external
/// descriptor. The kernel validates the ordinal and retains no pointer.
pub(crate) fn raw_getsockopt_buffer_ordinal(
    fd: i32,
    level: i32,
    optname: i32,
    mut buf: Vec<u8>,
) -> io::Result<Vec<u8>> {
    let size = buf.len();
    let mut optlen = libc::socklen_t::try_from(size)
        .map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
    // SAFETY: `buf` is exclusive initialized storage of `size` bytes and
    // optlen is an exclusive initialized length. The kernel validates the
    // ordinal, writes at most optlen bytes, and retains no pointer or fd borrow.
    let ret = unsafe {
        libc::getsockopt(
            fd,
            level,
            optname,
            buf.as_mut_ptr() as *mut libc::c_void,
            &mut optlen,
        )
    };
    if ret == 0 {
        // Truncate to the actual length reported by the kernel.
        let actual = (optlen as usize).min(size);
        buf.truncate(actual);
        Ok(buf)
    } else {
        Err(io::Error::last_os_error())
    }
}

/// One original message in a consumed kernel batch.
pub(crate) struct ReceivedBatchMessage {
    pub bytes: Vec<u8>,
    pub message: ReceivedMessage,
}

/// Preserve original opaque addresses, controls and received rights across one
/// actual recvmmsg. nix MultiHeaders hides those raw buffers and uses infallible
/// preallocation, so it cannot supply this existing recvmsg result contract.
#[cfg(any(
    target_os = "linux",
    target_os = "android",
    target_os = "freebsd",
    target_os = "netbsd"
))]
pub(crate) fn recvmmsg_ordinal(
    fd: i32,
    count: usize,
    data_capacity: usize,
    control_capacity: usize,
    flags: i32,
) -> io::Result<Vec<ReceivedBatchMessage>> {
    use std::os::fd::FromRawFd;
    let allocation = || io::Error::from(io::ErrorKind::OutOfMemory);
    let mut values = Vec::new();
    let mut vectors = Vec::new();
    let mut headers = Vec::new();
    values.try_reserve_exact(count).map_err(|_| allocation())?;
    vectors.try_reserve_exact(count).map_err(|_| allocation())?;
    headers.try_reserve_exact(count).map_err(|_| allocation())?;
    let address_capacity = std::mem::size_of::<libc::sockaddr_storage>();
    for _ in 0..count {
        let mut bytes = Vec::new();
        bytes
            .try_reserve_exact(data_capacity)
            .map_err(|_| allocation())?;
        bytes.resize(data_capacity, 0);
        let mut address = Vec::new();
        address
            .try_reserve_exact(address_capacity)
            .map_err(|_| allocation())?;
        address.resize(address_capacity, 0);
        let mut control = Vec::new();
        control
            .try_reserve_exact(control_capacity)
            .map_err(|_| allocation())?;
        control.resize(control_capacity, 0);
        let mut rights = Vec::new();
        rights
            .try_reserve_exact(control_capacity / std::mem::size_of::<i32>())
            .map_err(|_| allocation())?;
        values.push(ReceivedBatchMessage {
            bytes,
            message: ReceivedMessage {
                count: 0,
                address: ReceivedAddress {
                    family: 0,
                    reported_len: 0,
                    bytes: address,
                },
                control,
                flags: 0,
                rights,
            },
        });
    }
    for value in &mut values {
        vectors.push(libc::iovec {
            iov_base: value.bytes.as_mut_ptr().cast(),
            iov_len: value.bytes.len(),
        });
    }
    for (value, vector) in values.iter_mut().zip(&mut vectors) {
        // SAFETY: zero initializes every msghdr field and platform padding.
        let mut header: libc::mmsghdr = unsafe { std::mem::zeroed() };
        header.msg_hdr.msg_name = value.message.address.bytes.as_mut_ptr().cast();
        header.msg_hdr.msg_namelen = address_capacity as libc::socklen_t;
        header.msg_hdr.msg_iov = vector;
        header.msg_hdr.msg_iovlen = 1;
        header.msg_hdr.msg_control = value.message.control.as_mut_ptr().cast();
        #[allow(clippy::useless_conversion)]
        let length = control_capacity
            .try_into()
            .map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
        header.msg_hdr.msg_controllen = length;
        headers.push(header);
    }
    // SAFETY: count is bounded by the original validated VLen (at most 1024).
    // Headers, vectors and all exclusive initialized output allocations are
    // preadmitted and remain stable until this synchronous syscall returns.
    // The nonblocking socket retains no userspace pointers; no timeout is lent.
    let received = unsafe {
        libc::recvmmsg(
            fd,
            headers.as_mut_ptr(),
            count as _,
            flags,
            std::ptr::null_mut(),
        )
    };
    if received < 0 {
        return Err(io::Error::last_os_error());
    }
    values.truncate(received as usize);
    for (value, header) in values.iter_mut().zip(headers) {
        let message = &mut value.message;
        message.count = header.msg_len as usize;
        value.bytes.truncate(message.count.min(data_capacity));
        message.flags = header.msg_hdr.msg_flags;
        // libc uses size_t on Linux/Android and socklen_t on BSD targets.
        #[allow(
            clippy::unnecessary_cast,
            reason = "msg_controllen has a platform-specific integer type"
        )]
        let control_len = header.msg_hdr.msg_controllen as usize;
        message.control.truncate(control_len.min(control_capacity));
        let family_offset = std::mem::offset_of!(libc::sockaddr, sa_family);
        // SAFETY: address storage was completely initialized before the call;
        // the bounded sockaddr family field is read without alignment assumptions.
        message.address.family = i32::from(unsafe {
            std::ptr::read_unaligned(
                message
                    .address
                    .bytes
                    .as_ptr()
                    .add(family_offset)
                    .cast::<libc::sa_family_t>(),
            )
        });
        message.address.reported_len = header.msg_hdr.msg_namelen as usize;
        message
            .address
            .bytes
            .truncate(message.address.reported_len.min(address_capacity));
        let mut offset = 0;
        while let Some(Ok(control)) = received_control_header(&message.control, offset) {
            if control.level == libc::SOL_SOCKET && control.kind == libc::SCM_RIGHTS {
                for bytes in message.control[control.data].chunks_exact(std::mem::size_of::<i32>())
                {
                    let ordinal = i32::from_ne_bytes(bytes.try_into().expect("descriptor width"));
                    if ordinal >= 0 {
                        // SAFETY: each SCM_RIGHTS ordinal is a newly installed
                        // descriptor from this message, adopted exactly once.
                        message
                            .rights
                            .push(unsafe { std::os::fd::OwnedFd::from_raw_fd(ordinal) });
                    }
                }
            }
            offset = control.next;
        }
    }
    Ok(values)
}

#[cfg(not(any(
    target_os = "linux",
    target_os = "android",
    target_os = "freebsd",
    target_os = "netbsd"
)))]
pub(crate) fn recvmmsg_ordinal(
    _fd: i32,
    _count: usize,
    _data_capacity: usize,
    _control_capacity: usize,
    _flags: i32,
) -> io::Result<Vec<ReceivedBatchMessage>> {
    Err(io::Error::from_raw_os_error(libc::ENOTSUP))
}

#[cfg(all(test, any(target_os = "linux", target_os = "android")))]
mod recvmmsg_tests {
    use super::*;
    use std::io::{IoSlice, Write};
    use std::os::fd::AsRawFd;
    use std::os::unix::net::{UnixDatagram, UnixStream};

    #[test]
    fn batch_admission_preserves_input_and_unpublished_rights_close() {
        let (sender, receiver) = UnixDatagram::pair().expect("datagram pair");
        receiver
            .set_nonblocking(true)
            .expect("nonblocking receiver");
        let (mut first_peer, first_right) = UnixStream::pair().expect("first right");
        let (mut second_peer, second_right) = UnixStream::pair().expect("second right");
        for (bytes, right) in [
            (b"ab".as_slice(), &first_right),
            (b"xyz".as_slice(), &second_right),
        ] {
            nix::sys::socket::sendmsg::<()>(
                sender.as_raw_fd(),
                &[IoSlice::new(bytes)],
                &[nix::sys::socket::ControlMessage::ScmRights(&[
                    right.as_raw_fd()
                ])],
                nix::sys::socket::MsgFlags::empty(),
                None,
            )
            .expect("send original right");
        }
        drop(first_right);
        drop(second_right);
        let control = nix::cmsg_space!([i32; 1]).capacity();
        let refusal = recvmmsg_ordinal(receiver.as_raw_fd(), 3, usize::MAX, control, 0);
        assert!(matches!(refusal, Err(error) if error.kind() == io::ErrorKind::OutOfMemory));
        let batch = recvmmsg_ordinal(receiver.as_raw_fd(), 3, 2, control, 0)
            .expect("receive original batch");
        assert_eq!(batch.len(), 2);
        assert_eq!(batch[0].bytes, b"ab");
        assert_eq!(batch[1].bytes, b"xy");
        assert_eq!(batch[0].message.rights.len(), 1);
        assert_eq!(batch[1].message.rights.len(), 1);
        assert_eq!(batch[0].message.flags & libc::MSG_TRUNC, 0);
        assert_ne!(batch[1].message.flags & libc::MSG_TRUNC, 0);
        first_peer
            .write_all(b"a")
            .expect("first right remains owned");
        second_peer
            .write_all(b"b")
            .expect("second right remains owned");
        // No destination accepted this original batch, so both exact received
        // descriptor owners close when its source retires.
        drop(batch);
        assert!(first_peer.write_all(b"a").is_err());
        assert!(second_peer.write_all(b"b").is_err());
    }
}
