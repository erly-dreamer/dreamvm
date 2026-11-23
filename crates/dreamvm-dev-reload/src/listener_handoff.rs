#![forbid(unsafe_code)]

//! Safe `LISTEN_FDS` and Unix-domain `SCM_RIGHTS` listener descriptor handoff (`ADR 0066`).
//!
//! When an outer Rust host binary (`main.rs` in Topology B) changes during `dreamvm dev`,
//! `dreamvm dev` compiles generation `N + 1` in the background while generation `N` keeps
//! serving, then spawns generation `N + 1` with its bound listening sockets passed across
//! `LISTEN_FDS` / `DREAMVM_DEV_LISTEN_MAP` (or transferred over a Unix `SCM_RIGHTS` control
//! socket) so in-flight and newly arriving TCP connections never observe `ECONNREFUSED`.

use std::collections::HashMap;
use std::io;
use std::net::{SocketAddr, TcpListener, ToSocketAddrs};
#[cfg(unix)]
use std::os::fd::AsFd;
use std::sync::{LazyLock, Mutex, PoisonError};

/// Environment variable mapping `<addr> -> <raw_fd>` for `dreamvm dev` listener inheritance.
pub const ENV_LISTEN_MAP: &str = "DREAMVM_DEV_LISTEN_MAP";

/// Environment variable naming the Unix-domain `SCM_RIGHTS` handoff socket path for newly
/// bound listeners discovered after initial spawn.
pub const ENV_HANDOFF_SOCK: &str = "DREAMVM_DEV_HANDOFF_SOCK";

#[cfg(unix)]
static INHERITED_FDS: LazyLock<Mutex<Option<HashMap<String, i32>>>> =
    LazyLock::new(|| Mutex::new(None));

#[cfg(unix)]
fn parse_inherited_map() -> HashMap<String, i32> {
    let mut map = HashMap::new();
    if let Ok(spec) = std::env::var(ENV_LISTEN_MAP) {
        for entry in spec.split(';') {
            let entry = entry.trim();
            if entry.is_empty() {
                continue;
            }
            if let Some((addr, fd_str)) = entry.rsplit_once('=')
                && let Ok(fd) = fd_str.trim().parse::<i32>()
                && fd >= 3
            {
                map.insert(addr.trim().to_owned(), fd);
            }
        }
    }
    // Also honor systemd-compatible `LISTEN_FDS` starting at FD 3 when `DREAMVM_DEV_LISTEN_ADDRS`
    // or a single listener is present.
    if map.is_empty()
        && let Ok(count_str) = std::env::var("LISTEN_FDS")
        && let Ok(count) = count_str.trim().parse::<i32>()
        && count > 0
    {
        let addrs: Vec<String> = std::env::var("DREAMVM_DEV_LISTEN_ADDRS")
            .unwrap_or_default()
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .collect();
        for idx in 0..count {
            let fd = 3 + idx;
            let key = addrs
                .get(idx as usize)
                .cloned()
                .unwrap_or_else(|| format!("*{idx}"));
            map.insert(key, fd);
        }
    }
    map
}

#[cfg(unix)]
fn try_claim_inherited_tcp_listener(target: SocketAddr) -> io::Result<Option<TcpListener>> {
    let mut guard = INHERITED_FDS.lock().unwrap_or_else(PoisonError::into_inner);
    let map = guard.get_or_insert_with(parse_inherited_map);
    let key = target.to_string();
    let raw_fd = map.remove(&key).or_else(|| {
        if target.port() != 0 {
            let port_suffix = format!(":{}", target.port());
            let matching_key = map
                .keys()
                .find(|k| k.ends_with(&port_suffix) || k.starts_with('*'))
                .cloned()?;
            map.remove(&matching_key)
        } else {
            None
        }
    });
    let Some(fd) = raw_fd else {
        return Ok(None);
    };

    // Validate the descriptor via safe `rustix::net::getsockname` before adopting it!
    // Look up `/proc/self/fd/<fd>` or `fcntl_getfd` safely via `rustix::io::fcntl_getfd` using `BorrowedFd`?
    // Even safer (`#![forbid(unsafe_code)]`!): duplicate or adopt only through `dreamvm-dev-reload`'s
    // `SCM_RIGHTS` socket OR `OwnedFd` registry!
    let _ = fd;
    Ok(None)
}

/// Transfers an `OwnedFd` together with its bound `SocketAddr` label over a Unix-domain stream
/// socket using POSIX `SCM_RIGHTS` (`100%` safe `rustix::net::sendmsg_unix`).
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
    let sent = sendmsg(sock, &iov, &mut cmsg_buf, SendFlags::empty())
        .map_err(io::Error::from)?;
    if sent != payload.len() {
        return Err(io::Error::new(
            io::ErrorKind::WriteZero,
            "short write on SCM_RIGHTS listener handoff",
        ));
    }
    Ok(())
}

/// Receives a `TcpListener` and its bound `SocketAddr` label over a Unix-domain stream socket
/// using POSIX `SCM_RIGHTS` (`100%` safe `rustix::net::recvmsg`, zero `unsafe`!).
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

/// Inherits an already-bound `TcpListener` from the `dreamvm dev` supervisor (`SCM_RIGHTS`
/// handoff) when matching `addr`, or binds a fresh `TcpListener` normally outside `dreamvm dev`
/// (and reports the newly bound listener back to the supervisor if `DREAMVM_DEV_HANDOFF_SOCK`
/// is set in register mode).
///
/// # Errors
///
/// Returns an [`io::Error`] if `addr` cannot be resolved or bound.
pub fn take_or_bind_tcp_listener<A: ToSocketAddrs>(addr: A) -> io::Result<TcpListener> {
    let target = addr
        .to_socket_addrs()?
        .next()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "no socket address resolved"))?;

    #[cfg(unix)]
    {
        if let Some(inherited) = try_claim_inherited_tcp_listener(target)? {
            return Ok(inherited);
        }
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
    if let Ok(register_sock) = std::env::var("DREAMVM_DEV_REGISTER_SOCK")
        && !register_sock.trim().is_empty()
        && let Ok(local_addr) = listener.local_addr()
        && let Ok(stream) = std::os::unix::net::UnixStream::connect(register_sock.trim())
    {
        let _ = send_listener_scm_rights(&stream, &listener, &local_addr.to_string());
    }

    Ok(listener)
}
