//! Raw `setsockopt(2)`, `getsockopt(2)`, `SO_LINGER`, and Unix `sendto` address helpers.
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

/// Apply an arbitrary byte payload via `setsockopt(2)`.
pub(crate) fn raw_setsockopt(
    fd: impl AsFd,
    level: i32,
    optname: i32,
    val: &[u8],
) -> io::Result<()> {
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
pub(crate) fn raw_getsockopt_into(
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
