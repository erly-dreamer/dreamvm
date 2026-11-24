//! Raw `setsockopt(2)`, `getsockopt(2)`, `SO_LINGER`, socket address reads,
//! Unix `sendto` address and network namespace helpers.
#![allow(unsafe_code)]

use std::io;
use std::os::fd::{AsFd, AsRawFd};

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

/// A native address: `family`, then `addr` as the bytes after the family
/// field, as `esock_decode_sockaddr_native` builds it.
pub(crate) fn native_sockaddr(family: i32, addr: &[u8]) -> Option<socket2::SockAddr> {
    let offset = std::mem::offset_of!(libc::sockaddr, sa_data);
    let family = libc::sa_family_t::try_from(family).ok()?;
    if offset + addr.len() > std::mem::size_of::<libc::sockaddr_storage>() {
        return None;
    }
    // SAFETY: socket2 supplies zeroed aligned `sockaddr_storage`, and the
    // checked address bytes fit after its family field.
    unsafe {
        socket2::SockAddr::try_init(|storage, length| {
            (*storage).ss_family = family;
            std::ptr::copy_nonoverlapping(
                addr.as_ptr(),
                storage.cast::<u8>().add(offset),
                addr.len(),
            );
            *length = (offset + addr.len()) as libc::socklen_t;
            #[cfg(any(
                target_os = "macos",
                target_os = "ios",
                target_os = "freebsd",
                target_os = "openbsd",
                target_os = "netbsd",
                target_os = "dragonfly"
            ))]
            {
                (*storage).ss_len = *length as u8;
            }
            Ok(())
        })
        .ok()
        .map(|(_, address)| address)
    }
}

/// The `sun_path` bytes an `AF_UNIX` address's reported length covers.
pub(crate) fn local_sun_path(address: &socket2::SockAddr) -> &[u8] {
    let offset = std::mem::offset_of!(libc::sockaddr_un, sun_path);
    let capacity = std::mem::size_of::<libc::sockaddr_un>() - offset;
    let length = (address.len() as usize)
        .saturating_sub(offset)
        .min(capacity);
    // SAFETY: the storage behind `as_ptr` is a full `sockaddr_un` for an
    // `AF_UNIX` address, and `length` is clamped to its `sun_path` field.
    unsafe { std::slice::from_raw_parts(address.as_ptr().cast::<u8>().add(offset), length) }
}

/// Runs `f` on the calling thread inside the network namespace the file at `path`
/// names, then moves the thread back to the namespace of `/proc/self/ns/net`.
/// This is how `inet_drv.c` brackets a socket's creation and `getifaddrs(3)`
/// (`setns(2)` with `CLONE_NEWNET`). Only the calling thread changes namespace,
/// and only `f` runs on it meanwhile.
///
/// # Errors
/// The error opening either namespace file or entering `path`'s, otherwise
/// `f`'s. When the thread cannot move back, a value `f` produced is dropped and
/// that failure is returned instead.
pub fn in_network_namespace<T>(path: &[u8], f: impl FnOnce() -> io::Result<T>) -> io::Result<T> {
    use std::os::unix::ffi::OsStrExt;

    use rustix::fs::{Mode, OFlags, open};
    use rustix::thread::{LinkNameSpaceType, move_into_link_name_space};

    let flags = OFlags::RDONLY | OFlags::CLOEXEC;
    let current = open("/proc/self/ns/net", flags, Mode::empty())?;
    let target = open(std::ffi::OsStr::from_bytes(path), flags, Mode::empty())?;
    move_into_link_name_space(target.as_fd(), Some(LinkNameSpaceType::Network))?;
    drop(target);
    let result = f();
    match move_into_link_name_space(current.as_fd(), Some(LinkNameSpaceType::Network)) {
        Ok(()) => result,
        Err(e) => result.and(Err(e.into())),
    }
}

/// Apply an arbitrary byte payload via `setsockopt(2)`.
///
/// # Errors
/// The `setsockopt(2)` error.
pub fn raw_setsockopt(fd: impl AsFd, level: i32, optname: i32, val: &[u8]) -> io::Result<()> {
    raw_setsockopt_ordinal(fd.as_fd().as_raw_fd(), level, optname, val)
}

fn raw_setsockopt_ordinal(fd: i32, level: i32, optname: i32, val: &[u8]) -> io::Result<()> {
    let length = libc::socklen_t::try_from(val.len())
        .map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
    // SAFETY: the kernel validates fd and copies only the initialized slice.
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

/// Read an arbitrary `getsockopt(2)` value into a caller-supplied buffer.
///
/// # Errors
/// The `getsockopt(2)` error.
pub fn raw_getsockopt_into(
    fd: impl AsFd,
    level: i32,
    optname: i32,
    buf: &mut [u8],
) -> io::Result<usize> {
    raw_getsockopt_into_ordinal(fd.as_fd().as_raw_fd(), level, optname, buf)
}

fn raw_getsockopt_into_ordinal(
    fd: i32,
    level: i32,
    optname: i32,
    buf: &mut [u8],
) -> io::Result<usize> {
    let mut optlen = libc::socklen_t::try_from(buf.len())
        .map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
    // SAFETY: `buf` is a valid mutable buffer of `buf.len()` bytes; the kernel
    // writes at most `optlen` bytes and updates `optlen`.
    let ret = unsafe {
        libc::getsockopt(
            fd,
            level,
            optname,
            buf.as_mut_ptr() as *mut libc::c_void,
            &mut optlen,
        )
    };
    if ret >= 0 {
        Ok((optlen as usize).min(buf.len()))
    } else {
        Err(io::Error::last_os_error())
    }
}

/// Write the platform `linger` structure; the kernel validates the ordinal.
pub(crate) fn write_linger_ordinal(fd: i32, onoff: bool, seconds: i32) -> io::Result<()> {
    let value = libc::linger {
        l_onoff: i32::from(onoff),
        l_linger: seconds,
    };
    // SAFETY: `value` is a fully initialized platform linger structure.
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
    // storage, preserving the platform's actual cmsg_len field width.
    #[allow(clippy::unnecessary_cast)]
    let (length, level, kind) = unsafe {
        let pointer = header.as_ptr().cast::<libc::cmsghdr>();
        (
            std::ptr::addr_of!((*pointer).cmsg_len).read_unaligned() as usize,
            std::ptr::addr_of!((*pointer).cmsg_level).read_unaligned(),
            std::ptr::addr_of!((*pointer).cmsg_type).read_unaligned(),
        )
    };
    // SAFETY: these macros compute integer layout facts only.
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
    // SAFETY: as above, a pure layout computation.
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

/// Initialized facts from one received message. Descriptors passed with
/// `SCM_RIGHTS` stay installed in this OS process and appear only as integers
/// in `control`, as in OTP.
pub(crate) struct ReceivedMessage {
    pub count: usize,
    /// The source address bytes, truncated to the reported length.
    pub address: Vec<u8>,
    pub control: Vec<u8>,
    pub flags: i32,
}

/// The bytes of a kernel-filled `struct sockaddr`, cut to the length the
/// kernel reported. That length may exceed the storage when the address was
/// truncated; the cut never does.
fn sockaddr_bytes(
    address: &std::mem::MaybeUninit<libc::sockaddr_storage>,
    address_len: libc::socklen_t,
) -> Vec<u8> {
    let capacity = std::mem::size_of::<libc::sockaddr_storage>();
    let mut bytes = vec![0u8; capacity];
    // SAFETY: the address storage was zero-initialized before the syscall and
    // both allocations cover `capacity` bytes.
    unsafe {
        std::ptr::copy_nonoverlapping(address.as_ptr().cast::<u8>(), bytes.as_mut_ptr(), capacity);
    }
    bytes.truncate((address_len as usize).min(capacity));
    bytes
}

/// The socket's own address (`getsockname(2)`): the `struct sockaddr` bytes
/// the kernel wrote, cut to its reported length.
///
/// These calls read the address without interpreting it, so an `AF_UNIX` name
/// that fills `sun_path` with no terminating NUL comes back intact.
///
/// # Errors
/// The `getsockname(2)` error.
pub fn socket_name(fd: impl AsFd) -> io::Result<Vec<u8>> {
    read_socket_address(fd.as_fd().as_raw_fd(), libc::getsockname)
}

/// The connected peer's address (`getpeername(2)`), as [`socket_name`]
/// reports the socket's own.
///
/// # Errors
/// The `getpeername(2)` error, such as `ENOTCONN`.
pub fn peer_name(fd: impl AsFd) -> io::Result<Vec<u8>> {
    read_socket_address(fd.as_fd().as_raw_fd(), libc::getpeername)
}

fn read_socket_address(
    fd: i32,
    call: unsafe extern "C" fn(i32, *mut libc::sockaddr, *mut libc::socklen_t) -> i32,
) -> io::Result<Vec<u8>> {
    let mut address = std::mem::MaybeUninit::<libc::sockaddr_storage>::zeroed();
    let mut length = std::mem::size_of::<libc::sockaddr_storage>() as libc::socklen_t;
    // SAFETY: `address` is exclusive, zero-initialized storage of `length`
    // bytes; the kernel validates fd, writes at most `length` bytes and
    // reports the address's full length.
    let ret = unsafe { call(fd, address.as_mut_ptr().cast(), &mut length) };
    if ret < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(sockaddr_bytes(&address, length))
}

fn received_message(
    address: &std::mem::MaybeUninit<libc::sockaddr_storage>,
    address_len: libc::socklen_t,
    mut control: Vec<u8>,
    control_len: usize,
    count: usize,
    flags: i32,
) -> ReceivedMessage {
    control.truncate(control_len.min(control.len()));
    ReceivedMessage {
        count,
        address: sockaddr_bytes(address, address_len),
        control,
        flags,
    }
}

/// Receive one message with its source address and ancillary data.
pub(crate) fn recvmsg_ordinal(
    fd: i32,
    data: &mut [u8],
    control_capacity: usize,
    flags: i32,
) -> io::Result<ReceivedMessage> {
    let mut control = vec![0u8; control_capacity];
    let mut address = std::mem::MaybeUninit::<libc::sockaddr_storage>::zeroed();
    let mut vector = libc::iovec {
        iov_base: data.as_mut_ptr().cast(),
        iov_len: data.len(),
    };
    // SAFETY: zero is a valid initial msghdr, including all platform padding.
    let mut message: libc::msghdr = unsafe { std::mem::zeroed() };
    message.msg_name = address.as_mut_ptr().cast();
    message.msg_namelen = std::mem::size_of::<libc::sockaddr_storage>() as libc::socklen_t;
    message.msg_iov = &mut vector;
    message.msg_iovlen = 1;
    message.msg_control = control.as_mut_ptr().cast();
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
    #[allow(clippy::unnecessary_cast)]
    let control_len = message.msg_controllen as usize;
    Ok(received_message(
        &address,
        message.msg_namelen,
        control,
        control_len,
        count as usize,
        message.msg_flags,
    ))
}

/// A datagram read with its ancillary data (`recvmsg(2)`).
pub struct ControlledDatagram {
    /// The bytes read into the buffer.
    pub len: usize,
    /// The source `struct sockaddr`, cut to its reported length.
    pub source: Vec<u8>,
    /// Each complete control message as `(level, type, data)`.
    pub controls: Vec<(i32, i32, Vec<u8>)>,
}

/// Reads one datagram into `buf` with up to `control_capacity` bytes of
/// ancillary data. A zero capacity reads it as `recvfrom(2)` would.
///
/// # Errors
/// The `recvmsg(2)` error.
pub fn recv_datagram_with_controls(
    fd: impl AsFd,
    buf: &mut [u8],
    control_capacity: usize,
) -> io::Result<ControlledDatagram> {
    let message = recvmsg_ordinal(fd.as_fd().as_raw_fd(), buf, control_capacity, 0)?;
    let mut controls = Vec::new();
    let mut offset = 0;
    while let Some(Ok(header)) = received_control_header(&message.control, offset) {
        controls.push((
            header.level,
            header.kind,
            message.control[header.data].to_vec(),
        ));
        offset = header.next;
    }
    Ok(ControlledDatagram {
        len: message.count,
        source: message.address,
        controls,
    })
}

/// Sends one datagram with integer control messages `(level, type, value)`,
/// to `dest` or to the connected peer (`sendmsg(2)`). At most two controls fit,
/// the room `inet_drv.c` gives them.
///
/// # Errors
/// `EINVAL` when the controls do not fit, otherwise the `sendmsg(2)` error.
pub fn send_datagram_with_controls(
    fd: impl AsFd,
    data: &[u8],
    dest: Option<std::net::SocketAddr>,
    controls: &[(i32, i32, i32)],
) -> io::Result<usize> {
    // SAFETY: a pure layout computation.
    let capacity = 2 * unsafe { libc::CMSG_SPACE(std::mem::size_of::<i32>() as u32) } as usize;
    let controls: Vec<SendControl> = controls
        .iter()
        .map(|&(level, kind, value)| SendControl {
            level,
            kind,
            data: value.to_ne_bytes().to_vec(),
        })
        .collect();
    let control = sendmsg_control(&controls, capacity)
        .ok_or_else(|| io::Error::from_raw_os_error(libc::EINVAL))?;
    let dest = dest.map(socket2::SockAddr::from);
    sendmsg_ordinal(
        fd.as_fd().as_raw_fd(),
        &[data.to_vec()],
        0,
        dest.as_ref(),
        &control,
    )
}

/// One received message of a `recvmmsg(2)` batch and its data bytes.
pub(crate) struct ReceivedBatchMessage {
    pub bytes: Vec<u8>,
    pub message: ReceivedMessage,
}

/// Receive up to `count` messages in one `recvmmsg(2)` call. Every buffer is
/// allocated before the syscall; no timeout is lent to the kernel.
#[cfg(any(target_os = "linux", target_os = "android"))]
pub(crate) fn recvmmsg_ordinal(
    fd: i32,
    count: usize,
    data_capacity: usize,
    control_capacity: usize,
    flags: i32,
) -> io::Result<Vec<ReceivedBatchMessage>> {
    let mut data: Vec<Vec<u8>> = (0..count).map(|_| vec![0u8; data_capacity]).collect();
    let mut controls: Vec<Vec<u8>> = (0..count).map(|_| vec![0u8; control_capacity]).collect();
    let mut addresses: Vec<std::mem::MaybeUninit<libc::sockaddr_storage>> = (0..count)
        .map(|_| std::mem::MaybeUninit::zeroed())
        .collect();
    let mut vectors: Vec<libc::iovec> = data
        .iter_mut()
        .map(|bytes| libc::iovec {
            iov_base: bytes.as_mut_ptr().cast(),
            iov_len: bytes.len(),
        })
        .collect();
    let mut headers = Vec::with_capacity(count);
    for ((vector, control), address) in vectors.iter_mut().zip(&mut controls).zip(&mut addresses) {
        // SAFETY: zero initializes every mmsghdr field and platform padding.
        let mut header: libc::mmsghdr = unsafe { std::mem::zeroed() };
        header.msg_hdr.msg_name = address.as_mut_ptr().cast();
        header.msg_hdr.msg_namelen =
            std::mem::size_of::<libc::sockaddr_storage>() as libc::socklen_t;
        header.msg_hdr.msg_iov = vector;
        header.msg_hdr.msg_iovlen = 1;
        header.msg_hdr.msg_control = control.as_mut_ptr().cast();
        header.msg_hdr.msg_controllen = control_capacity;
        headers.push(header);
    }
    let vlen =
        libc::c_uint::try_from(count).map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
    // SAFETY: headers, vectors and every output allocation are initialized and
    // stay in place until this synchronous syscall returns. The descriptor is
    // nonblocking and no timeout pointer is passed.
    let received =
        unsafe { libc::recvmmsg(fd, headers.as_mut_ptr(), vlen, flags, std::ptr::null_mut()) };
    if received < 0 {
        return Err(io::Error::last_os_error());
    }
    let received = received as usize;
    Ok(headers
        .into_iter()
        .zip(data)
        .zip(controls)
        .zip(&addresses)
        .take(received)
        .map(|(((header, mut bytes), control), address)| {
            let count = header.msg_len as usize;
            bytes.truncate(count.min(data_capacity));
            ReceivedBatchMessage {
                bytes,
                message: received_message(
                    address,
                    header.msg_hdr.msg_namelen,
                    control,
                    header.msg_hdr.msg_controllen,
                    count,
                    header.msg_hdr.msg_flags,
                ),
            }
        })
        .collect())
}

#[cfg(not(any(target_os = "linux", target_os = "android")))]
pub(crate) fn recvmmsg_ordinal(
    _fd: i32,
    _count: usize,
    _data_capacity: usize,
    _control_capacity: usize,
    _flags: i32,
) -> io::Result<Vec<ReceivedBatchMessage>> {
    Err(io::Error::from_raw_os_error(libc::ENOTSUP))
}

/// One control message to send: its level, type, and initialized payload.
pub(crate) struct SendControl {
    pub level: i32,
    pub kind: i32,
    pub data: Vec<u8>,
}

/// Encode the host control ABI within OTP's write-control capacity. `None`
/// when the encoded controls do not fit.
pub(crate) fn sendmsg_control(controls: &[SendControl], capacity: usize) -> Option<Vec<u8>> {
    // SAFETY: CMSG_LEN computes the platform header offset from zero data.
    let header = unsafe { libc::CMSG_LEN(0) } as usize;
    let mut bytes = Vec::new();
    for control in controls {
        let data_length = u32::try_from(control.data.len()).ok()?;
        let length = header.checked_add(control.data.len())?;
        // SAFETY: a pure layout computation on a representable length.
        let space = unsafe { libc::CMSG_SPACE(data_length) } as usize;
        let offset = bytes.len();
        let end = offset.checked_add(space).filter(|end| *end <= capacity)?;
        bytes.resize(end, 0);
        #[allow(clippy::useless_conversion)]
        let native_length: libc::size_t = length.try_into().ok()?;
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
    Some(bytes)
}

/// Send one message: its IOV chunks, optional destination, and encoded
/// control bytes.
pub(crate) fn sendmsg_ordinal(
    fd: i32,
    chunks: &[Vec<u8>],
    flags: i32,
    address: Option<&socket2::SockAddr>,
    control: &[u8],
) -> io::Result<usize> {
    let mut vectors: Vec<libc::iovec> = chunks
        .iter()
        .map(|chunk| libc::iovec {
            iov_base: chunk.as_ptr().cast_mut().cast(),
            iov_len: chunk.len(),
        })
        .collect();
    // SAFETY: a zeroed msghdr represents absent optional fields.
    let mut message: libc::msghdr = unsafe { std::mem::zeroed() };
    if let Some(address) = address {
        message.msg_name = address.as_ptr().cast_mut().cast();
        message.msg_namelen = address.len();
    }
    message.msg_iov = vectors.as_mut_ptr();
    #[allow(clippy::useless_conversion)]
    let vector_count = vectors
        .len()
        .try_into()
        .map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
    message.msg_iovlen = vector_count;
    if !control.is_empty() {
        message.msg_control = control.as_ptr().cast_mut().cast();
        #[allow(clippy::useless_conversion)]
        let control_length = control
            .len()
            .try_into()
            .map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
        message.msg_controllen = control_length;
    }
    // SAFETY: every msghdr range is initialized and alive for this synchronous
    // read-only syscall; the kernel retains no pointer after it returns.
    let written = unsafe { libc::sendmsg(fd, &message, flags) };
    if written < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(written as usize)
    }
}

/// One message of a `sendmmsg(2)` batch, borrowed for the synchronous call.
pub(crate) struct SendMmsgMessage<'a> {
    pub data: &'a [u8],
    pub address: Option<&'a socket2::SockAddr>,
    pub control: &'a [u8],
}

/// Submit one nonblocking batch; the result names the bytes written for each
/// message the kernel sent.
#[cfg(any(target_os = "linux", target_os = "android"))]
pub(crate) fn sendmmsg_ordinal(
    fd: i32,
    messages: &[SendMmsgMessage<'_>],
    flags: i32,
) -> io::Result<Vec<usize>> {
    let count = libc::c_uint::try_from(messages.len())
        .map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
    let mut vectors: Vec<libc::iovec> = messages
        .iter()
        .map(|message| libc::iovec {
            iov_base: message.data.as_ptr().cast_mut().cast(),
            iov_len: message.data.len(),
        })
        .collect();
    let mut headers = Vec::with_capacity(messages.len());
    for (message, vector) in messages.iter().zip(&mut vectors) {
        // SAFETY: zero is the C ABI representation of absent optional fields.
        let mut header: libc::mmsghdr = unsafe { std::mem::zeroed() };
        if let Some(address) = message.address {
            header.msg_hdr.msg_name = address.as_ptr().cast_mut().cast();
            header.msg_hdr.msg_namelen = address.len();
        }
        header.msg_hdr.msg_iov = vector;
        header.msg_hdr.msg_iovlen = 1;
        if !message.control.is_empty() {
            header.msg_hdr.msg_control = message.control.as_ptr().cast_mut().cast();
            header.msg_hdr.msg_controllen = message.control.len();
        }
        headers.push(header);
    }
    // SAFETY: each header points only into initialized storage that outlives
    // this synchronous call; the kernel retains no pointer afterwards.
    let updated = unsafe { libc::sendmmsg(fd, headers.as_mut_ptr(), count, flags) };
    if updated < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(headers
        .iter()
        .take(updated as usize)
        .map(|header| header.msg_len as usize)
        .collect())
}

#[cfg(not(any(target_os = "linux", target_os = "android")))]
pub(crate) fn sendmmsg_ordinal(
    _fd: i32,
    _messages: &[SendMmsgMessage<'_>],
    _flags: i32,
) -> io::Result<Vec<usize>> {
    Err(io::Error::from_raw_os_error(libc::ENOTSUP))
}

/// `IFNAMSIZ`: the fixed interface-name field width in `struct ifreq`.
pub(crate) const IF_NAME_SIZE: usize = 16;

/// The `struct ifreq` union is 24 bytes (`struct ifmap` is its widest member)
/// and 8-byte aligned, so `sizeof(struct ifreq) == 40`.
pub(crate) const IF_REQ_UNION_SIZE: usize = 24;

/// `struct ifreq` as its name field and opaque union bytes; each request reads
/// or writes the prefix of `data` its own `ifr_*` member occupies.
#[repr(C, align(8))]
#[derive(Clone, Copy)]
pub(crate) struct IfReq {
    pub name: [u8; IF_NAME_SIZE],
    pub data: [u8; IF_REQ_UNION_SIZE],
}

/// One `ioctl(2)` whose argument is a `struct ifreq`.
pub(crate) fn ioctl_ifreq(fd: i32, request: libc::c_ulong, req: &mut IfReq) -> io::Result<()> {
    // SAFETY: `IfReq` has the platform ifreq size and alignment, and the
    // exclusive borrow covers the whole synchronous call. The kernel validates
    // the descriptor and writes at most the structure.
    let ret = unsafe { libc::ioctl(fd, request as _, std::ptr::from_mut(req)) };
    if ret < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// One `ioctl(2)` whose argument is a single `int` the kernel fills in.
pub(crate) fn ioctl_int(fd: i32, request: libc::c_ulong) -> io::Result<libc::c_int> {
    let mut value: libc::c_int = 0;
    // SAFETY: `value` is a live, initialized `c_int` the kernel overwrites.
    let ret = unsafe { libc::ioctl(fd, request as _, std::ptr::from_mut(&mut value)) };
    if ret < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(value)
}

/// `struct ifconf`: the interface-list buffer descriptor for `SIOCGIFCONF`.
#[repr(C)]
struct IfConf {
    len: libc::c_int,
    buf: *mut libc::c_char,
}

/// The kernel's interface list as `(name, sockaddr)` records, growing the
/// buffer until it stops filling, as OTP's `essio_ioctl_gifconf` does.
pub(crate) fn ioctl_ifconf(fd: i32) -> io::Result<Vec<(Vec<u8>, [u8; 16])>> {
    let record = std::mem::size_of::<IfReq>();
    let mut buflen = 100 * record;
    let mut filled = 0usize;
    let mut buffer;
    loop {
        buffer = vec![0u8; buflen];
        let mut conf = IfConf {
            len: libc::c_int::try_from(buflen)
                .map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?,
            buf: buffer.as_mut_ptr().cast(),
        };
        // SAFETY: `IfConf` has `struct ifconf`'s layout and `buf` points to
        // `len` initialized bytes that outlive the call; the kernel writes
        // whole `struct ifreq` records into it and reports the bytes used.
        let ret = unsafe { libc::ioctl(fd, libc::SIOCGIFCONF as _, std::ptr::from_mut(&mut conf)) };
        if ret < 0 {
            let error = io::Error::last_os_error();
            if error.raw_os_error() != Some(libc::EINVAL) || filled != 0 {
                return Err(error);
            }
        } else {
            let used = usize::try_from(conf.len).unwrap_or(0);
            if used == filled {
                break;
            }
            filled = used;
        }
        buflen += 10 * record;
    }
    Ok(buffer[..filled.min(buffer.len())]
        .chunks_exact(record)
        .map(|chunk| {
            let name = &chunk[..IF_NAME_SIZE];
            let end = name.iter().position(|b| *b == 0).unwrap_or(IF_NAME_SIZE);
            let mut sockaddr = [0u8; 16];
            sockaddr.copy_from_slice(&chunk[IF_NAME_SIZE..IF_NAME_SIZE + 16]);
            (name[..end].to_vec(), sockaddr)
        })
        .collect())
}

/// Read an `int` socket option from a caller-supplied descriptor number.
pub(crate) fn raw_getsockopt_int_ordinal(fd: i32, level: i32, optname: i32) -> io::Result<i32> {
    let mut bytes = [0u8; std::mem::size_of::<libc::c_int>()];
    raw_getsockopt_into_ordinal(fd, level, optname, &mut bytes)?;
    Ok(i32::from_ne_bytes(bytes))
}

/// Duplicate a caller-supplied descriptor number into an owned descriptor,
/// as OTP's default `socket:open(FD, #{dup => true})` does.
pub(crate) fn duplicate_descriptor(fd: i32) -> io::Result<std::os::fd::OwnedFd> {
    use std::os::fd::FromRawFd;
    // SAFETY: `fcntl(F_DUPFD_CLOEXEC)` only reads the descriptor number; the
    // kernel validates it.
    let duplicate = unsafe { libc::fcntl(fd, libc::F_DUPFD_CLOEXEC, 0) };
    if duplicate < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: the successful fcntl installed `duplicate` for this process and
    // nothing else owns it.
    Ok(unsafe { std::os::fd::OwnedFd::from_raw_fd(duplicate) })
}

/// Wrap a caller-supplied descriptor number for `socket:open(FD, #{dup =>
/// false})`. The caller keeps ownership: the wrapper must be released with
/// `IntoRawFd::into_raw_fd`, never dropped, so the descriptor stays open.
pub(crate) fn adopt_borrowed_descriptor(fd: i32) -> socket2::Socket {
    use std::os::fd::FromRawFd;
    // SAFETY: the socket host never closes this wrapper's descriptor; it is
    // given back with `into_raw_fd` on close and drop. The kernel validates the
    // number on every use.
    unsafe { socket2::Socket::from_raw_fd(fd) }
}
