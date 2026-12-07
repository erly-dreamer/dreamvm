//! Custody of a descriptor known only by its number.
//!
//! OTP's `efile_from_fd` (`erts/emulator/nifs/unix/unix_prim_file.c`) creates
//! a file handle for a caller-named descriptor number, as
//! `application_controller` does when reading `-configfd`. The launcher reads
//! the same descriptors before boot.
//!
//! Rather than forming a Rust `BorrowedFd` over an unvalidated integer or
//! claiming sole close authority over a descriptor that another host owner may
//! still hold, this bridge duplicates `fd` with `fcntl(F_DUPFD_CLOEXEC, 0)` on
//! the raw integer and wraps only the freshly created descriptor in `OwnedFd`.
//! The kernel validates `fd`, returns `EBADF` for invalid or closed numbers,
//! and grants the new descriptor sole close authority while sharing the
//! underlying open file description.
#![allow(unsafe_code)]

use std::fs::File;
use std::os::fd::{FromRawFd, OwnedFd};

use rustix::io::Errno;

/// Runs an `fcntl` command that takes no argument or an integer one, as zero.
fn fcntl(fd: i32, command: i32) -> Result<i32, Errno> {
    // SAFETY: `F_DUPFD_CLOEXEC` and `F_GETFD`, the only commands used here,
    // operate on the raw descriptor number in the kernel and touch no memory.
    // No Rust `BorrowedFd` is formed over an unvalidated or unowned
    // descriptor. A failure returns `-1`, sets `errno` and opens nothing.
    let result = unsafe { libc::fcntl(fd, command, 0) };
    if result < 0 {
        let raw = std::io::Error::last_os_error()
            .raw_os_error()
            .unwrap_or(libc::EBADF);
        return Err(Errno::from_raw_os_error(raw));
    }
    Ok(result)
}

/// Whether the open descriptor `fd` can have come from the parent process.
///
/// A close-on-exec descriptor cannot: this process opened it.
///
/// # Errors
/// Returns `Errno::BADF` when `fd` is not an open descriptor.
pub fn is_inherited_descriptor(fd: i32) -> Result<bool, Errno> {
    Ok(fcntl(fd, libc::F_GETFD)? & libc::FD_CLOEXEC == 0)
}

/// Duplicates descriptor `fd` into an owned `File` sharing its open file
/// description.
///
/// # Errors
/// Returns `Errno::BADF` when `fd` is negative or not an open descriptor, or
/// the kernel `errno` returned by `fcntl(F_DUPFD_CLOEXEC)`.
pub fn adopt_descriptor(fd: i32) -> Result<File, Errno> {
    let dup = fcntl(fd, libc::F_DUPFD_CLOEXEC)?;
    // SAFETY: `fcntl(F_DUPFD_CLOEXEC)` just installed `dup` in this process's
    // descriptor table with `FD_CLOEXEC`, so `dup` is open and has no other
    // owner; `OwnedFd::from_raw_fd(dup)` holds sole close authority.
    Ok(File::from(unsafe { OwnedFd::from_raw_fd(dup) }))
}

#[cfg(test)]
mod tests {
    use std::io::{Read, Seek, SeekFrom, Write};
    use std::os::fd::AsRawFd;

    use super::*;

    #[test]
    fn negative_and_closed_descriptors_return_ebadf() {
        assert_eq!(adopt_descriptor(-1).unwrap_err(), Errno::BADF);
        assert_eq!(adopt_descriptor(-42).unwrap_err(), Errno::BADF);

        // Open and immediately close a descriptor to guarantee a closed number.
        let closed_fd = {
            let tmp = tempfile::tempfile().expect("tempfile");
            tmp.as_raw_fd()
        };
        assert_eq!(adopt_descriptor(closed_fd).unwrap_err(), Errno::BADF);
        assert_eq!(is_inherited_descriptor(closed_fd), Err(Errno::BADF));
    }

    #[test]
    fn a_close_on_exec_descriptor_is_not_inherited() {
        let own = tempfile::tempfile().expect("tempfile");
        assert_eq!(is_inherited_descriptor(own.as_raw_fd()), Ok(false));
        rustix::io::fcntl_setfd(&own, rustix::io::FdFlags::empty()).expect("clear FD_CLOEXEC");
        assert_eq!(is_inherited_descriptor(own.as_raw_fd()), Ok(true));
    }

    #[test]
    fn adopted_descriptor_shares_open_file_description_with_independent_close() {
        let mut orig = tempfile::tempfile().expect("tempfile");
        orig.write_all(b"configfd-payload").expect("write");
        orig.seek(SeekFrom::Start(0)).expect("rewind");

        let mut adopted = adopt_descriptor(orig.as_raw_fd()).expect("adopt open fd");
        assert_ne!(
            adopted.as_raw_fd(),
            orig.as_raw_fd(),
            "adopted file owns a distinct duplicated descriptor"
        );

        let mut buf = [0u8; 8];
        adopted.read_exact(&mut buf).expect("read from adopted");
        assert_eq!(&buf, b"configfd");

        // Closing the adopted handle must leave the caller's original OwnedFd open and intact.
        drop(adopted);
        let mut rest = String::new();
        orig.read_to_string(&mut rest)
            .expect("original fd stays valid after adopted drop");
        assert_eq!(rest, "-payload");
    }
}
