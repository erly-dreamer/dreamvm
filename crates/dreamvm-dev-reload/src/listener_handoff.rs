#![forbid(unsafe_code)]

//! Safe `LISTEN_FDS` and Unix-domain `SCM_RIGHTS` listener descriptor handoff (`ADR 0066`).
//!
//! When an outer Rust host binary (`main.rs` in Topology B) changes during `dreamvm dev`,
//! `dreamvm dev` compiles generation `N + 1` in the background while generation `N` keeps
//! serving, then spawns generation `N + 1` with its bound listening sockets transferred over
//! a Unix `SCM_RIGHTS` control socket so in-flight and newly arriving TCP connections never
//! observe `ECONNREFUSED`.

use std::collections::HashMap;
use std::io;
use std::net::{SocketAddr, TcpListener, ToSocketAddrs};
#[cfg(unix)]
use std::os::fd::AsFd;
use std::sync::{LazyLock, Mutex, PoisonError};

/// Environment variable mapping `<addr> -> <raw_fd>` for `dreamvm dev` listener inheritance.
pub const ENV_LISTEN_MAP: &str = "DREAMVM_DEV_LISTEN_MAP";

/// Environment variable naming the Unix-domain `SCM_RIGHTS` handoff socket path from which
/// generation `N + 1` claims already-bound listeners.
pub const ENV_HANDOFF_SOCK: &str = "DREAMVM_DEV_HANDOFF_SOCK";

/// Environment variable naming the Unix-domain `SCM_RIGHTS` registration socket path to which
/// generation `N` reports newly bound listeners so the supervisor retains them across rebuilds.
pub const ENV_REGISTER_SOCK: &str = "DREAMVM_DEV_REGISTER_SOCK";

/// Transfers a bound `TcpListener` together with its `SocketAddr` label over a Unix-domain
/// stream socket using POSIX `SCM_RIGHTS` (`100%` safe `rustix::net::sendmsg`).
///
/// # Errors
///
/// Returns an [`io::Error`] if the Unix socket send fails.
#[cfg(unix)]
pub fn send_listener_scm_rights(
    sock: &std::os::unix::net::UnixStream,
    listener: &TcpListener,
    label: &str,
) -> io::Result<()> {
    use rustix::net::{SendAncillaryBuffer, SendAncillaryMessage, SendFlags, sendmsg};

    let payload = label.as_bytes();
    let iov = [io::IoSlice::new(payload)];
    let borrowed = [listener.as_fd()];
    let mut space = [core::mem::MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(1))];
    let mut cmsg_buf = SendAncillaryBuffer::new(&mut space);
    let pushed = cmsg_buf.push(SendAncillaryMessage::ScmRights(&borrowed));
    if !pushed {
        return Err(io::Error::other("failed to push SCM_RIGHTS ancillary fd"));
    }
    let sent = sendmsg(sock, &iov, &mut cmsg_buf, SendFlags::empty()).map_err(io::Error::from)?;
    if sent != payload.len() {
        return Err(io::Error::new(
            io::ErrorKind::WriteZero,
            "short write on SCM_RIGHTS listener handoff",
        ));
    }
    Ok(())
}

/// Receives a `TcpListener` and its bound `SocketAddr` label over a Unix-domain stream socket
/// using POSIX `SCM_RIGHTS` (`100%` safe `rustix::net::recvmsg`, marking `FD_CLOEXEC`).
///
/// # Errors
///
/// Returns an [`io::Error`] if the Unix socket receive fails or carries no file descriptor.
#[cfg(unix)]
pub fn recv_listener_scm_rights(
    sock: &std::os::unix::net::UnixStream,
) -> io::Result<(String, TcpListener)> {
    use rustix::net::{RecvAncillaryBuffer, RecvAncillaryMessage, RecvFlags, recvmsg};

    let mut label_buf = [0u8; 256];
    let mut iov = [io::IoSliceMut::new(&mut label_buf)];
    let mut space = [core::mem::MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(1))];
    let mut cmsg_buf = RecvAncillaryBuffer::new(&mut space);

    let result =
        recvmsg(sock, &mut iov, &mut cmsg_buf, RecvFlags::empty()).map_err(io::Error::from)?;
    let label = String::from_utf8_lossy(&label_buf[..result.bytes]).into_owned();

    for msg in cmsg_buf.drain() {
        if let RecvAncillaryMessage::ScmRights(mut fds) = msg
            && let Some(owned_fd) = fds.next()
        {
            let _ = rustix::io::ioctl_fioclex(&owned_fd);
            let listener = TcpListener::from(owned_fd);
            return Ok((label, listener));
        }
    }
    Err(io::Error::new(
        io::ErrorKind::UnexpectedEof,
        "SCM_RIGHTS handoff message carried no file descriptor",
    ))
}

#[cfg(unix)]
static HANDOFF_CACHE: LazyLock<Mutex<HashMap<String, TcpListener>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

#[cfg(unix)]
fn poll_handoff_socket_into_cache() {
    let Ok(sock_path) = std::env::var(ENV_HANDOFF_SOCK) else {
        return;
    };
    if sock_path.trim().is_empty() {
        return;
    }
    let Ok(stream) = std::os::unix::net::UnixStream::connect(sock_path.trim()) else {
        return;
    };
    let _ = stream.set_read_timeout(Some(std::time::Duration::from_millis(250)));
    let mut cache = HANDOFF_CACHE.lock().unwrap_or_else(PoisonError::into_inner);
    while let Ok((label, listener)) = recv_listener_scm_rights(&stream) {
        cache.insert(label, listener);
    }
}

/// Claim an inherited `TcpListener` matching `addr` from `dreamvm dev`, or bind a fresh socket.
///
/// Outside `dreamvm dev`, this behaves identically to [`TcpListener::bind`]. Under `dreamvm dev`,
/// the supervisor keeps listening sockets open across outer-binary rebuilds and hands them to the
/// replacement process over `SCM_RIGHTS` so connected and newly arriving clients never observe
/// `ECONNREFUSED`.
///
/// # Errors
///
/// Returns an [`io::Error`] if `addr` cannot be resolved or bound.
pub fn take_or_bind_listener<A: ToSocketAddrs>(addr: A) -> io::Result<TcpListener> {
    let target: SocketAddr = addr
        .to_socket_addrs()?
        .next()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "no socket address resolved"))?;

    #[cfg(unix)]
    {
        poll_handoff_socket_into_cache();
        let key = target.to_string();
        let mut cache = HANDOFF_CACHE.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(listener) = cache.remove(&key) {
            return Ok(listener);
        }
        if target.port() != 0 {
            let suffix = format!(":{}", target.port());
            if let Some(found_key) = cache.keys().find(|k| k.ends_with(&suffix)).cloned()
                && let Some(listener) = cache.remove(&found_key)
            {
                return Ok(listener);
            }
        }
        drop(cache);
    }

    let listener = TcpListener::bind(target)?;

    #[cfg(unix)]
    if let Ok(register_sock) = std::env::var(ENV_REGISTER_SOCK)
        && !register_sock.trim().is_empty()
        && let Ok(local_addr) = listener.local_addr()
        && let Ok(stream) = std::os::unix::net::UnixStream::connect(register_sock.trim())
    {
        let _ = send_listener_scm_rights(&stream, &listener, &local_addr.to_string());
    }

    Ok(listener)
}

/// Alias of [`take_or_bind_listener`].
///
/// # Errors
///
/// Returns an [`io::Error`] if `addr` cannot be resolved or bound.
pub fn take_or_bind_tcp_listener<A: ToSocketAddrs>(addr: A) -> io::Result<TcpListener> {
    take_or_bind_listener(addr)
}
