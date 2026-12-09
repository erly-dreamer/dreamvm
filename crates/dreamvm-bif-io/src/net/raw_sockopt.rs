//! Raw `setsockopt(2)`, `getsockopt(2)`, `SO_LINGER`, socket address reads,
//! Unix `sendto` address and network namespace helpers.
#![allow(unsafe_code)]

use std::io;
use std::os::fd::{AsFd, AsRawFd};

/// Read the native sockaddr header. BSD puts its length before the family.
pub(crate) fn sockaddr_family(bytes: [u8; 2]) -> u16 {
    if cfg!(any(
        target_vendor = "apple",
        target_os = "freebsd",
        target_os = "netbsd",
        target_os = "openbsd",
        target_os = "dragonfly"
    )) {
        u16::from(bytes[1])
    } else {
        u16::from_ne_bytes(bytes)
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

/// Moves the calling thread back to the namespace it left. Dropping it
/// restores the namespace, so an unwinding closure cannot leave the thread
/// behind; the normal path calls [`NamespaceRestore::finish`] to see the error.
/// A dirty worker that cannot move back runs no further job.
#[cfg(target_os = "linux")]
struct NamespaceRestore(Option<std::os::fd::OwnedFd>);

#[cfg(target_os = "linux")]
impl NamespaceRestore {
    fn finish(mut self) -> io::Result<()> {
        self.0
            .take()
            .map_or(Ok(()), |original| restore_namespace(&original))
    }
}

#[cfg(target_os = "linux")]
impl Drop for NamespaceRestore {
    fn drop(&mut self) {
        if let Some(original) = self.0.take() {
            let _ = restore_namespace(&original);
        }
    }
}

#[cfg(target_os = "linux")]
fn restore_namespace(original: &std::os::fd::OwnedFd) -> io::Result<()> {
    use rustix::thread::{LinkNameSpaceType, move_into_link_name_space};
    move_into_link_name_space(original.as_fd(), Some(LinkNameSpaceType::Network))
        .inspect_err(|_| dreamvm_nif::typed_bif::mark_current_dirty_worker_tainted())
        .map_err(io::Error::from)
}

/// Runs `f` inside the network namespace the file at `path` names. This is
/// how `inet_drv.c` brackets a socket's creation and `getifaddrs(3)` (`setns(2)`
/// with `CLONE_NEWNET`). `path` is read as the C string OTP passes to `open(2)`:
/// bytes from the first NUL on are ignored.
///
/// `setns(2)` moves one thread. A dirty worker moves itself and then back. For
/// any other caller `f` runs on a thread of its own, so a scheduler never
/// leaves its namespace.
///
/// # Errors
/// The error starting the thread, opening either namespace file or entering
/// `path`'s, otherwise `f`'s. When the thread cannot move back, that failure is
/// returned instead, whatever `f` returned.
///
/// # Panics
/// If `f` panics.
#[cfg(target_os = "linux")]
pub fn in_network_namespace<T: Send>(
    path: &[u8],
    f: impl FnOnce() -> io::Result<T> + Send,
) -> io::Result<T> {
    if dreamvm_nif::typed_bif::dirty_worker_may_switch_namespace()? {
        return on_this_thread_in_namespace(path, f);
    }
    std::thread::scope(|scope| {
        std::thread::Builder::new()
            .name("dream-netns".to_owned())
            .spawn_scoped(scope, || on_this_thread_in_namespace(path, f))?
            .join()
            .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
    })
}

/// Runs a network namespace operation on hosts that support `setns(2)`.
///
/// # Errors
/// Returns `ENOSYS` when network namespaces are unavailable.
#[cfg(not(target_os = "linux"))]
pub fn in_network_namespace<T: Send>(
    _path: &[u8],
    _f: impl FnOnce() -> io::Result<T> + Send,
) -> io::Result<T> {
    Err(io::Error::from_raw_os_error(libc::ENOSYS))
}

#[cfg(target_os = "linux")]
fn on_this_thread_in_namespace<T>(path: &[u8], f: impl FnOnce() -> io::Result<T>) -> io::Result<T> {
    use std::os::unix::ffi::OsStrExt;

    use rustix::fs::{Mode, OFlags, open};
    use rustix::thread::{LinkNameSpaceType, move_into_link_name_space};

    let path = path.split(|&b| b == 0).next().unwrap_or_default();
    let flags = OFlags::RDONLY | OFlags::CLOEXEC;
    // `setns(2)` moves the calling thread, so the namespace to return to is the
    // thread's own, not the process's.
    let current = open("/proc/thread-self/ns/net", flags, Mode::empty())?;
    let target = open(std::ffi::OsStr::from_bytes(path), flags, Mode::empty())?;
    move_into_link_name_space(target.as_fd(), Some(LinkNameSpaceType::Network))?;
    drop(target);
    let back = NamespaceRestore(Some(current));
    let result = f();
    match back.finish() {
        Ok(()) => result,
        Err(e) => Err(e),
    }
}

/// Apply an arbitrary byte payload via `setsockopt(2)`.
///
/// # Errors
/// The `setsockopt(2)` error.
pub fn raw_setsockopt(fd: impl AsFd, level: i32, optname: i32, val: &[u8]) -> io::Result<()> {
    raw_setsockopt_ordinal(fd.as_fd().as_raw_fd(), level, optname, val)
}

pub(crate) fn raw_setsockopt_ordinal(
    fd: i32,
    level: i32,
    optname: i32,
    val: &[u8],
) -> io::Result<()> {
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

/// `getsockopt(2)` with null value and length pointers, which OTP's native
/// get issues for a zero size; the kernel answers success or an errno such
/// as `EFAULT`.
pub(crate) fn raw_getsockopt_probe_ordinal(fd: i32, level: i32, optname: i32) -> io::Result<()> {
    // SAFETY: null value and length pointers are passed to the kernel, which
    // validates user pointers itself and writes nothing through them.
    let ret = unsafe {
        libc::getsockopt(
            fd,
            level,
            optname,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    };
    if ret >= 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

pub(crate) fn raw_getsockopt_into_ordinal(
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
        // `CMSG_SPACE` is a `c_uint` and wraps for a near-4 GiB payload.
        if space < length {
            return None;
        }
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
#[cfg_attr(not(any(target_os = "linux", target_os = "android")), allow(dead_code))]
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
    // SAFETY: IfReq holds the platform's ifreq prefix and at least the storage
    // encoded by the request. The exclusive borrow covers the synchronous call.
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
#[cfg(target_os = "linux")]
struct IfConf {
    len: libc::c_int,
    buf: *mut libc::c_char,
}

/// The largest `SIOCGIFCONF` buffer requested, about 25,000 interfaces. A
/// request that would need more fails with `InvalidInput`.
#[cfg(target_os = "linux")]
const MAX_IFCONF_BYTES: usize = 1 << 20;

/// Calls `query` with a zeroed buffer, doubling it until the reported length
/// stops changing, as OTP's `essio_ioctl_gifconf` grows its buffer. An initial
/// `EINVAL` also grows it, as it does there. The buffer never exceeds
/// [`MAX_IFCONF_BYTES`], so a host that keeps refusing costs a handful of
/// requests. Returns the bytes the kernel reported.
#[cfg(target_os = "linux")]
fn grow_ifconf(
    record: usize,
    mut query: impl FnMut(&mut [u8]) -> io::Result<usize>,
) -> io::Result<Vec<u8>> {
    let mut buflen = 100 * record;
    let mut filled = 0usize;
    loop {
        if buflen > MAX_IFCONF_BYTES {
            return Err(io::Error::from(io::ErrorKind::InvalidInput));
        }
        let mut buffer = vec![0u8; buflen];
        match query(&mut buffer) {
            Ok(used) if used == filled => {
                buffer.truncate(used.min(buflen));
                return Ok(buffer);
            }
            Ok(used) => filled = used,
            Err(error) if error.raw_os_error() == Some(libc::EINVAL) && filled == 0 => {}
            Err(error) => return Err(error),
        }
        buflen *= 2;
    }
}

/// The kernel's interface list as `(name, sockaddr)` records.
#[cfg(target_os = "linux")]
pub(crate) fn ioctl_ifconf(fd: i32) -> io::Result<Vec<(Vec<u8>, [u8; 16])>> {
    let record = std::mem::size_of::<IfReq>();
    let buffer = grow_ifconf(record, |buffer| {
        let mut conf = IfConf {
            len: libc::c_int::try_from(buffer.len())
                .map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?,
            buf: buffer.as_mut_ptr().cast(),
        };
        // SAFETY: `IfConf` has `struct ifconf`'s layout and `buf` points to
        // `len` initialized bytes that outlive the call; the kernel writes
        // whole `struct ifreq` records into it and reports the bytes used.
        let ret = unsafe { libc::ioctl(fd, libc::SIOCGIFCONF as _, std::ptr::from_mut(&mut conf)) };
        if ret < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(usize::try_from(conf.len).unwrap_or(0))
    })?;
    Ok(buffer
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

#[cfg(not(target_os = "linux"))]
pub(crate) fn ioctl_ifconf(_fd: i32) -> io::Result<Vec<(Vec<u8>, [u8; 16])>> {
    Err(io::Error::from_raw_os_error(libc::ENOTSUP))
}

/// Read an `int` socket option from a caller-supplied descriptor number.
pub(crate) fn raw_getsockopt_int_ordinal(fd: i32, level: i32, optname: i32) -> io::Result<i32> {
    let mut bytes = [0u8; std::mem::size_of::<libc::c_int>()];
    let len = raw_getsockopt_into_ordinal(fd, level, optname, &mut bytes)?;
    if len != bytes.len() {
        return Err(io::Error::from(io::ErrorKind::InvalidData));
    }
    Ok(i32::from_ne_bytes(bytes))
}

/// Duplicate a caller-supplied descriptor number into an owned descriptor,
/// as OTP's default `socket:open(FD, #{dup => true})` does.
pub(crate) fn duplicate_descriptor(fd: i32) -> io::Result<std::os::fd::OwnedFd> {
    use std::os::fd::FromRawFd;
    if fd < 0 {
        return Err(io::Error::from_raw_os_error(libc::EBADF));
    }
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

/// Best-effort `O_NONBLOCK` enable on a caller-owned descriptor ordinal for
/// `socket:open(FD, #{dup => false})` (`OTP` `essio_open_with_fd`). Closed or
/// non-flag descriptors are left untouched without forming `OwnedFd` or
/// `BorrowedFd`.
pub(crate) fn set_nonblocking_best_effort_ordinal(fd: i32) {
    if fd < 0 {
        return;
    }
    // SAFETY: `fcntl(F_GETFL)` and `fcntl(F_SETFL)` operate solely on the
    // integer ordinal; the kernel validates `fd` at each call.
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    if flags >= 0 && (flags & libc::O_NONBLOCK) == 0 {
        let _ = unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) };
    }
}

/// Bind a raw descriptor ordinal to `sa` without forming `BorrowedFd`.
pub(crate) fn bind_ordinal(fd: i32, sa: &socket2::SockAddr) -> io::Result<()> {
    // SAFETY: `sa` points to `sa.len()` initialized sockaddr bytes; the kernel
    // validates `fd` and reads `sa` synchronously.
    let ret = unsafe { libc::bind(fd, sa.as_ptr().cast(), sa.len()) };
    if ret == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

/// Mark a raw descriptor ordinal passive (`listen(2)`) without `BorrowedFd`.
pub(crate) fn listen_ordinal(fd: i32, backlog: i32) -> io::Result<()> {
    // SAFETY: the kernel validates `fd` and `backlog`.
    let ret = unsafe { libc::listen(fd, backlog) };
    if ret == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

/// Accept a new client connection from a raw listener ordinal. Only the newly
/// created child descriptor returned by the kernel is wrapped in `Socket`.
pub(crate) fn accept_ordinal(fd: i32) -> io::Result<socket2::Socket> {
    use std::os::fd::FromRawFd;
    #[cfg(any(
        target_os = "linux",
        target_os = "android",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd",
        target_os = "dragonfly"
    ))]
    // SAFETY: null peer-address pointers request only the child descriptor;
    // the kernel validates `fd`.
    let accepted = unsafe {
        libc::accept4(
            fd,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            libc::SOCK_NONBLOCK | libc::SOCK_CLOEXEC,
        )
    };
    #[cfg(not(any(
        target_os = "linux",
        target_os = "android",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd",
        target_os = "dragonfly"
    )))]
    let accepted = unsafe {
        let child = libc::accept(fd, std::ptr::null_mut(), std::ptr::null_mut());
        if child >= 0 {
            let _ = libc::fcntl(child, libc::F_SETFD, libc::FD_CLOEXEC);
            set_nonblocking_best_effort_ordinal(child);
        }
        child
    };
    if accepted < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `accepted >= 0` was freshly allocated by `accept` for this
    // process and has no other owner.
    Ok(unsafe { socket2::Socket::from_raw_fd(accepted) })
}

/// Initiate a connection on a raw descriptor ordinal (`connect(2)`).
pub(crate) fn connect_ordinal(fd: i32, sa: &socket2::SockAddr) -> io::Result<()> {
    // SAFETY: `sa` points to `sa.len()` initialized sockaddr bytes; the kernel
    // validates `fd`.
    let ret = unsafe { libc::connect(fd, sa.as_ptr().cast(), sa.len()) };
    if ret == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

/// Read and clear `SO_ERROR` on a raw descriptor ordinal.
pub(crate) fn take_error_ordinal(fd: i32) -> io::Result<Option<io::Error>> {
    let err = raw_getsockopt_int_ordinal(fd, libc::SOL_SOCKET, libc::SO_ERROR)?;
    if err == 0 {
        Ok(None)
    } else {
        Ok(Some(io::Error::from_raw_os_error(err)))
    }
}

/// Send bytes on a raw descriptor ordinal (`send(2)` with `MSG_NOSIGNAL`).
pub(crate) fn send_ordinal(fd: i32, buf: &[u8], flags: i32) -> io::Result<usize> {
    // SAFETY: `buf` is an initialized slice of `buf.len()` bytes; the kernel
    // validates `fd` and reads `buf` synchronously.
    let n = unsafe {
        libc::send(
            fd,
            buf.as_ptr().cast(),
            buf.len(),
            flags | libc::MSG_NOSIGNAL,
        )
    };
    if n < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(n as usize)
    }
}

/// Vectored send on a raw descriptor ordinal (`sendmsg(2)` with `MSG_NOSIGNAL`).
pub(crate) fn send_vectored_ordinal(fd: i32, slices: &[io::IoSlice<'_>]) -> io::Result<usize> {
    if slices.is_empty() {
        return send_ordinal(fd, &[], 0);
    }
    // SAFETY: `IoSlice<'_>` is guaranteed ABI-compatible with `libc::iovec`,
    // and zeroing initializes `msghdr` including platform padding.
    let mut message: libc::msghdr = unsafe { std::mem::zeroed() };
    message.msg_iov = slices.as_ptr().cast_mut().cast();
    #[allow(clippy::useless_conversion)]
    let iovlen = slices
        .len()
        .try_into()
        .map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
    message.msg_iovlen = iovlen;
    // SAFETY: `slices` and `message` remain live for this synchronous call;
    // the kernel validates `fd` and retains no pointers.
    let n = unsafe { libc::sendmsg(fd, &message, libc::MSG_NOSIGNAL) };
    if n < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(n as usize)
    }
}

/// Send a datagram to `sa` on a raw descriptor ordinal (`sendto(2)`).
pub(crate) fn sendto_ordinal(
    fd: i32,
    buf: &[u8],
    sa: &socket2::SockAddr,
    flags: i32,
) -> io::Result<usize> {
    // SAFETY: `buf` and `sa` are initialized for their respective lengths;
    // the kernel validates `fd`.
    let n = unsafe {
        libc::sendto(
            fd,
            buf.as_ptr().cast(),
            buf.len(),
            flags | libc::MSG_NOSIGNAL,
            sa.as_ptr().cast(),
            sa.len(),
        )
    };
    if n < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(n as usize)
    }
}

/// Shut down read/write halves of a raw descriptor ordinal (`shutdown(2)`).
pub(crate) fn shutdown_ordinal(fd: i32, how: std::net::Shutdown) -> io::Result<()> {
    let how_c = match how {
        std::net::Shutdown::Read => libc::SHUT_RD,
        std::net::Shutdown::Write => libc::SHUT_WR,
        std::net::Shutdown::Both => libc::SHUT_RDWR,
    };
    // SAFETY: the kernel validates `fd` and `how_c`.
    let ret = unsafe { libc::shutdown(fd, how_c) };
    if ret == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

/// Read `getsockname(2)` on a raw descriptor ordinal into `socket2::SockAddr`.
pub(crate) fn local_sockaddr_ordinal(fd: i32) -> io::Result<socket2::SockAddr> {
    // SAFETY: `socket2` provides zeroed `sockaddr_storage` and capacity;
    // `getsockname` validates `fd` and writes at most `*length` bytes.
    unsafe {
        socket2::SockAddr::try_init(|storage, length| {
            if libc::getsockname(fd, storage.cast(), length) < 0 {
                Err(io::Error::last_os_error())
            } else {
                Ok(())
            }
        })
        .map(|(_, sa)| sa)
    }
}

/// Read `getpeername(2)` on a raw descriptor ordinal into `socket2::SockAddr`.
pub(crate) fn peer_sockaddr_ordinal(fd: i32) -> io::Result<socket2::SockAddr> {
    // SAFETY: `socket2` provides zeroed `sockaddr_storage` and capacity;
    // `getpeername` validates `fd` and writes at most `*length` bytes.
    unsafe {
        socket2::SockAddr::try_init(|storage, length| {
            if libc::getpeername(fd, storage.cast(), length) < 0 {
                Err(io::Error::last_os_error())
            } else {
                Ok(())
            }
        })
        .map(|(_, sa)| sa)
    }
}

/// Read the `(st_dev, st_ino)` identity via `fstat(2)` without forming a
/// `BorrowedFd` over a caller-owned descriptor. Some hosts report zero for
/// both fields on sockets, so reject that result with `ENOTSUP`.
#[cfg(unix)]
pub(crate) fn fd_inode_identity(fd: i32) -> io::Result<(u64, u64)> {
    if fd < 0 {
        return Err(io::Error::from_raw_os_error(libc::EBADF));
    }
    // SAFETY: zeroed `libc::stat` is valid output storage for `fstat(2)`, and
    // the kernel validates `fd`.
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    let rc = unsafe { libc::fstat(fd, &mut st) };
    if rc < 0 {
        return Err(io::Error::last_os_error());
    }
    #[allow(clippy::unnecessary_cast)]
    let identity = (st.st_dev as u64, st.st_ino as u64);
    if identity == (0, 0) {
        return Err(io::Error::from_raw_os_error(libc::ENOTSUP));
    }
    Ok(identity)
}

/// One readiness event returned by [`EpollPoller::wait`].
#[cfg(target_os = "linux")]
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct EpollReadyEvent {
    pub(crate) token: u64,
    pub(crate) events: u32,
}

/// Owned Linux `epoll(7)` instance (`EPOLL_CLOEXEC`) that watches open file
/// descriptions without holding an in-flight `poll(2)` `fdget` reference or
/// attaching recycled descriptor integers on unrelated rebuilds.
#[cfg(target_os = "linux")]
pub(crate) struct EpollPoller {
    epfd: std::os::fd::OwnedFd,
    buf: Vec<libc::epoll_event>,
    /// The errno the next `add` or `modify` fails with, if not 0.
    #[cfg(test)]
    pub(crate) fail_next_ctl: std::cell::Cell<i32>,
}

#[cfg(target_os = "linux")]
impl EpollPoller {
    pub(crate) fn new() -> io::Result<Self> {
        use std::os::fd::FromRawFd;
        // SAFETY: `epoll_create1(EPOLL_CLOEXEC)` takes only flags and returns a
        // fresh owned descriptor on non-negative return.
        let fd = unsafe { libc::epoll_create1(libc::EPOLL_CLOEXEC) };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Self {
            // SAFETY: `fd >= 0` was just created exclusively for this caller.
            epfd: unsafe { std::os::fd::OwnedFd::from_raw_fd(fd) },
            buf: vec![libc::epoll_event { events: 0, u64: 0 }; 64],
            #[cfg(test)]
            fail_next_ctl: std::cell::Cell::new(0),
        })
    }

    #[cfg(test)]
    fn injected_failure(&self) -> io::Result<()> {
        match self.fail_next_ctl.take() {
            0 => Ok(()),
            errno => Err(io::Error::from_raw_os_error(errno)),
        }
    }

    pub(crate) fn add(&self, fd: i32, events: u32, token: u64) -> io::Result<()> {
        #[cfg(test)]
        self.injected_failure()?;
        if fd < 0 {
            return Err(io::Error::from_raw_os_error(libc::EBADF));
        }
        let mut ev = libc::epoll_event { events, u64: token };
        // SAFETY: `self.epfd` is a valid epoll instance, `ev` is initialized for
        // the synchronous `epoll_ctl` call, and the kernel validates `fd`.
        let rc =
            unsafe { libc::epoll_ctl(self.epfd.as_raw_fd(), libc::EPOLL_CTL_ADD, fd, &mut ev) };
        if rc == 0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    }

    pub(crate) fn modify(&self, fd: i32, events: u32, token: u64) -> io::Result<()> {
        #[cfg(test)]
        self.injected_failure()?;
        if fd < 0 {
            return Err(io::Error::from_raw_os_error(libc::EBADF));
        }
        let mut ev = libc::epoll_event { events, u64: token };
        // SAFETY: `self.epfd` is a valid epoll instance, `ev` is initialized, and
        // `EPOLL_CTL_MOD` checks that `fd`'s open file description is registered.
        let rc =
            unsafe { libc::epoll_ctl(self.epfd.as_raw_fd(), libc::EPOLL_CTL_MOD, fd, &mut ev) };
        if rc == 0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    }

    pub(crate) fn delete(&self, fd: i32) -> io::Result<()> {
        if fd < 0 {
            return Err(io::Error::from_raw_os_error(libc::EBADF));
        }
        let mut dummy = libc::epoll_event { events: 0, u64: 0 };
        // SAFETY: `self.epfd` is valid and `dummy` is initialized.
        let rc =
            unsafe { libc::epoll_ctl(self.epfd.as_raw_fd(), libc::EPOLL_CTL_DEL, fd, &mut dummy) };
        if rc == 0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    }

    pub(crate) fn wait(
        &mut self,
        out: &mut Vec<EpollReadyEvent>,
        timeout_ms: libc::c_int,
    ) -> io::Result<usize> {
        out.clear();
        if self.buf.is_empty() {
            self.buf.resize(64, libc::epoll_event { events: 0, u64: 0 });
        }
        let max_events = libc::c_int::try_from(self.buf.len()).unwrap_or(64);
        // SAFETY: `self.epfd` is valid and `self.buf` holds `max_events`
        // writable `epoll_event` slots for the duration of `epoll_wait`.
        let n = unsafe {
            libc::epoll_wait(
                self.epfd.as_raw_fd(),
                self.buf.as_mut_ptr(),
                max_events,
                timeout_ms,
            )
        };
        if n < 0 {
            return Err(io::Error::last_os_error());
        }
        let count = n as usize;
        out.reserve(count);
        for ev in &self.buf[..count] {
            out.push(EpollReadyEvent {
                token: ev.u64,
                events: ev.events,
            });
        }
        if count == self.buf.len() && self.buf.len() < 1024 {
            self.buf
                .resize(self.buf.len() * 2, libc::epoll_event { events: 0, u64: 0 });
        }
        Ok(count)
    }
}

/// RAII guard for isolated subprocess tests that lowers soft `RLIMIT_NOFILE` to
/// `0` so new descriptor allocations (`epoll_create1`) fail with real `EMFILE`
/// while existing descriptors remain open, restoring `rlim_cur` on drop.
#[cfg(all(test, target_os = "linux"))]
pub(crate) struct ScopedSoftNofileClamp {
    orig: libc::rlimit,
}

#[cfg(all(test, target_os = "linux"))]
impl ScopedSoftNofileClamp {
    pub(crate) fn zero() -> io::Result<Self> {
        // SAFETY: `orig` is valid writable storage for `getrlimit`.
        let mut orig: libc::rlimit = unsafe { std::mem::zeroed() };
        let rc = unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut orig) };
        if rc != 0 {
            return Err(io::Error::last_os_error());
        }
        let clamped = libc::rlimit {
            rlim_cur: 0,
            rlim_max: orig.rlim_max,
        };
        // SAFETY: `clamped` lowers only `rlim_cur` while preserving `rlim_max`.
        let set_rc = unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &clamped) };
        if set_rc != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Self { orig })
    }
}

#[cfg(all(test, target_os = "linux"))]
impl Drop for ScopedSoftNofileClamp {
    fn drop(&mut self) {
        // SAFETY: restores the original `RLIMIT_NOFILE` captured in `zero()`.
        let _ = unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &self.orig) };
    }
}

/// Nonblocking zero-timeout readiness check for a pending `connect(2)` on a raw
/// descriptor ordinal (`POLLOUT | POLLERR | POLLHUP`), without forming `BorrowedFd`.
#[cfg(unix)]
pub(crate) fn poll_connect_ready_ordinal(fd: i32) -> io::Result<bool> {
    if fd < 0 {
        return Err(io::Error::from_raw_os_error(libc::EBADF));
    }
    let mut pfd = libc::pollfd {
        fd,
        events: libc::POLLOUT,
        revents: 0,
    };
    loop {
        // SAFETY: `pfd` is a valid initialized `pollfd` for the duration of `poll`.
        let n = unsafe { libc::poll(&mut pfd, 1, 0) };
        if n < 0 {
            let err = io::Error::last_os_error();
            if err.raw_os_error() == Some(libc::EINTR) {
                continue;
            }
            return Err(err);
        }
        if n == 0 {
            return Ok(false);
        }
        if (pfd.revents & libc::POLLNVAL) != 0 {
            return Err(io::Error::from_raw_os_error(libc::EBADF));
        }
        return Ok((pfd.revents & (libc::POLLOUT | libc::POLLERR | libc::POLLHUP)) != 0);
    }
}

/// Construct an `AF_INET6` `SockAddr` storing `sin6_flowinfo` verbatim without
/// host/network byte-swapping, matching OTP `socket_util.c` (`esock_decode_sockaddr_in6`).
pub(crate) fn sockaddr_v6_raw(
    ip: std::net::Ipv6Addr,
    port: u16,
    flowinfo: u32,
    scope_id: u32,
) -> socket2::SockAddr {
    // SAFETY: `SockAddr::try_init` supplies zeroed `sockaddr_storage` with at least
    // `size_of::<libc::sockaddr_in6>()` bytes.
    unsafe {
        let (_, sa) = socket2::SockAddr::try_init(|storage, length| {
            let sin6 = &mut *storage.cast::<libc::sockaddr_in6>();
            sin6.sin6_family = libc::AF_INET6 as libc::sa_family_t;
            sin6.sin6_port = port.to_be();
            sin6.sin6_flowinfo = flowinfo;
            sin6.sin6_addr.s6_addr = ip.octets();
            sin6.sin6_scope_id = scope_id;
            *length = std::mem::size_of::<libc::sockaddr_in6>() as libc::socklen_t;
            Ok(())
        })
        .expect("sockaddr_in6 fits in sockaddr_storage");
        sa
    }
}

/// Read `(segments, host_port, raw_flowinfo, scope_id)` from an `AF_INET6` `SockAddr`
/// without byte-swapping `sin6_flowinfo`, matching OTP `socket_util.c`
/// (`esock_encode_sockaddr_in6`) and `net_nif::read_sockaddr`.
pub(crate) fn sockaddr_v6_raw_fields(sa: &socket2::SockAddr) -> Option<([u16; 8], u16, u32, u32)> {
    if i32::from(sa.family()) != libc::AF_INET6
        || (sa.len() as usize) < std::mem::size_of::<libc::sockaddr_in6>()
    {
        return None;
    }
    // SAFETY: `sa` has family `AF_INET6` and at least `size_of::<sockaddr_in6>()` initialized bytes.
    let sin6 = unsafe { &*(sa.as_ptr().cast::<libc::sockaddr_in6>()) };
    let segs = std::net::Ipv6Addr::from(sin6.sin6_addr.s6_addr).segments();
    Some((
        segs,
        u16::from_be(sin6.sin6_port),
        sin6.sin6_flowinfo,
        sin6.sin6_scope_id,
    ))
}

/// Poll raw file descriptor ordinals (`poll(2)`) on non-Linux Unix targets
/// without forming `BorrowedFd` over caller-owned descriptors.
#[cfg(not(target_os = "linux"))]
pub(crate) fn poll_ordinals(
    fds: &mut [libc::pollfd],
    timeout_ms: libc::c_int,
) -> io::Result<usize> {
    let nfds = libc::nfds_t::try_from(fds.len())
        .map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
    // SAFETY: `fds` is a valid mutable slice of `nfds` `pollfd` entries for the
    // duration of this synchronous call; the kernel validates each ordinal and
    // marks closed ordinals with `POLLNVAL`.
    let n = unsafe { libc::poll(fds.as_mut_ptr(), nfds, timeout_ms) };
    if n < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(n as usize)
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    #[test]
    fn a_host_that_keeps_refusing_is_given_up_on_within_the_cap() {
        let mut requests = Vec::new();
        let result = grow_ifconf(40, |buffer| {
            requests.push(buffer.len());
            Err(io::Error::from_raw_os_error(libc::EINVAL))
        });
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::InvalidInput);
        assert!(requests.len() <= 12, "{} requests", requests.len());
        assert!(requests.iter().all(|len| *len <= MAX_IFCONF_BYTES));
        assert!(requests.windows(2).all(|pair| pair[1] == 2 * pair[0]));
    }

    #[test]
    fn the_buffer_grows_until_the_reported_length_settles() {
        let mut requests = Vec::new();
        let list = grow_ifconf(40, |buffer| {
            requests.push(buffer.len());
            Ok(buffer.len().min(6_000))
        })
        .unwrap();
        assert_eq!(list.len(), 6_000);
        assert_eq!(requests, [4_000, 8_000, 16_000]);
    }

    #[test]
    fn a_later_einval_is_an_error() {
        let mut calls = 0;
        let result = grow_ifconf(40, |_| {
            calls += 1;
            if calls == 1 {
                Ok(40)
            } else {
                Err(io::Error::from_raw_os_error(libc::EINVAL))
            }
        });
        assert_eq!(result.unwrap_err().raw_os_error(), Some(libc::EINVAL));
    }

    #[test]
    fn a_short_integer_option_is_invalid_data() {
        let socket = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        let fd = socket.as_raw_fd();
        // An unset `IP_OPTIONS` succeeds with a zero-length value.
        let error = raw_getsockopt_int_ordinal(fd, libc::IPPROTO_IP, libc::IP_OPTIONS).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        assert_eq!(
            raw_getsockopt_int_ordinal(fd, libc::SOL_SOCKET, libc::SO_TYPE).unwrap(),
            libc::SOCK_DGRAM
        );
    }

    /// Entering a namespace needs `CAP_SYS_ADMIN`, even the thread's own.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_thread_that_is_no_dirty_worker_never_enters_a_namespace_itself() {
        let own = std::fs::read_link("/proc/thread-self/ns/net").expect("own namespace");
        let name = || Ok(std::thread::current().name().map(str::to_owned));
        match in_network_namespace(b"/proc/self/ns/net", name) {
            Ok(name) => assert_eq!(name.as_deref(), Some("dream-netns")),
            Err(e) => assert_eq!(e.raw_os_error(), Some(libc::EPERM)),
        }
        let after = std::fs::read_link("/proc/thread-self/ns/net").expect("own namespace");
        assert_eq!(after, own);
    }
}
