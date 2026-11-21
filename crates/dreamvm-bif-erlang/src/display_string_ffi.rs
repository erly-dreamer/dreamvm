//! Exact terminal input injection for `erlang:display_string(stdin, String)`.
//!
//! std, socket2, rustix 1.1, and the existing nix dependency expose no safe
//! TIOCSTI operation. Generic ioctl wrappers themselves require unsafe calls.
//! ADR 0021 therefore permits this isolated necessary FFI. Opening and closing
//! the terminal remain safe `File` operations; this module only lends one byte
//! to the host kernel. This is an OTP compatibility operation, not a speed
//! optimization.
#![allow(unsafe_code)]

use std::fs::File;
use std::io;

// Match hosts where libc exposes the TIOCSTI request used by OTP's bif.c.
#[cfg(any(
    target_os = "linux",
    target_os = "android",
    target_os = "macos",
    target_os = "ios",
    target_os = "freebsd",
    target_os = "dragonfly",
    target_os = "solaris",
    target_os = "illumos",
    target_os = "aix",
    target_os = "nto"
))]
pub(crate) const SUPPORTED: bool = true;
#[cfg(not(any(
    target_os = "linux",
    target_os = "android",
    target_os = "macos",
    target_os = "ios",
    target_os = "freebsd",
    target_os = "dragonfly",
    target_os = "solaris",
    target_os = "illumos",
    target_os = "aix",
    target_os = "nto"
)))]
pub(crate) const SUPPORTED: bool = false;

#[cfg(any(
    target_os = "linux",
    target_os = "android",
    target_os = "macos",
    target_os = "ios",
    target_os = "freebsd",
    target_os = "dragonfly",
    target_os = "solaris",
    target_os = "illumos",
    target_os = "aix",
    target_os = "nto"
))]
pub(crate) fn inject(terminal: &File, bytes: &[u8]) -> io::Result<()> {
    use std::os::fd::AsRawFd;
    for byte in bytes {
        // SAFETY: terminal owns a live descriptor throughout this synchronous
        // call. TIOCSTI reads exactly one initialized byte. `byte` remains live
        // and immovable until ioctl returns, and the kernel retains no pointer.
        // Unsupported or forbidden requests fail with errno, not memory access
        // outside this one-byte loan. No algorithmic unsafe is used here.
        if unsafe { libc::ioctl(terminal.as_raw_fd(), libc::TIOCSTI, byte as *const u8) } < 0 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

#[cfg(not(any(
    target_os = "linux",
    target_os = "android",
    target_os = "macos",
    target_os = "ios",
    target_os = "freebsd",
    target_os = "dragonfly",
    target_os = "solaris",
    target_os = "illumos",
    target_os = "aix",
    target_os = "nto"
)))]
pub(crate) fn inject(_terminal: &File, _bytes: &[u8]) -> io::Result<()> {
    Err(io::ErrorKind::Unsupported.into())
}
