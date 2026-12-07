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
#[cfg(unix)]
use std::io::Write;
use std::net::{SocketAddr, TcpListener, ToSocketAddrs};
#[cfg(unix)]
use std::os::fd::AsFd;
use std::sync::{Condvar, LazyLock, Mutex, MutexGuard, PoisonError};
#[cfg(unix)]
use std::time::{Duration, Instant};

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
#[derive(Default)]
struct HandoffState {
    sock_path: Option<String>,
    stream: Option<std::os::unix::net::UnixStream>,
    listeners: HashMap<String, TcpListener>,
    /// A thread is receiving from the supervisor with the state lock released.
    loading: bool,
    /// `mark_ready` arrived during that receive; the loading thread applies it
    /// once its own use of the cache is done.
    ready_pending: bool,
}

#[cfg(unix)]
static HANDOFF_STATE: LazyLock<Mutex<HandoffState>> =
    LazyLock::new(|| Mutex::new(HandoffState::default()));

/// Wakes threads waiting for a load to finish.
#[cfg(unix)]
static HANDOFF_LOADED: Condvar = Condvar::new();

/// What the previous generation handed over on one connection.
#[cfg(unix)]
struct ReceivedHandoff {
    stream: std::os::unix::net::UnixStream,
    listeners: HashMap<String, TcpListener>,
}

/// The one deadline for connecting to the supervisor and receiving everything
/// it offers, however slowly it sends.
#[cfg(unix)]
const HANDOFF_RECEIVE_DEADLINE: Duration = Duration::from_secs(2);

/// Connects to the supervisor and receives the listeners it offers until it
/// finishes, or until `limit` has passed since the call began.
///
/// Callers must not hold [`HANDOFF_STATE`] across this. `None` means the
/// supervisor was not reachable (a retryable startup race) or the receive could
/// not be bounded. A supervisor still sending at the deadline leaves the
/// listeners received so far; a claim for the rest binds fresh.
#[cfg(unix)]
fn receive_handoff(sock_path: &str, limit: Duration) -> Option<ReceivedHandoff> {
    let deadline = Instant::now() + limit;
    let stream = std::os::unix::net::UnixStream::connect(sock_path).ok()?;
    stream.set_write_timeout(Some(limit)).ok()?;
    let mut listeners = HashMap::new();
    // Each read gets only what is left, so a trickle cannot extend the wait.
    while let Some(remaining) = deadline
        .checked_duration_since(Instant::now())
        .filter(|remaining| !remaining.is_zero())
    {
        // An unbounded read would hang the caller on a stalled supervisor.
        stream.set_read_timeout(Some(remaining)).ok()?;
        let Ok((label, listener)) = recv_listener_scm_rights(&stream) else {
            break;
        };
        listeners.insert(label, listener);
    }
    Some(ReceivedHandoff { stream, listeners })
}

#[cfg(unix)]
impl HandoffState {
    /// Replaces the cache with `received`. `sock_path` is remembered only for
    /// a reachable supervisor, so transient startup races stay retryable.
    fn install(&mut self, sock_path: &str, received: Option<ReceivedHandoff>) {
        self.listeners.clear();
        self.stream = None;
        let Some(received) = received else {
            return;
        };
        self.sock_path = Some(sock_path.to_owned());
        if !received.listeners.is_empty() {
            self.listeners = received.listeners;
            self.stream = Some(received.stream);
        }
    }
}

#[cfg(unix)]
fn lock_handoff_state() -> MutexGuard<'static, HandoffState> {
    HANDOFF_STATE.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Locks [`HANDOFF_STATE`] with the cache loaded from `handoff_sock`.
///
/// One thread at a time receives from the supervisor, with the state lock
/// released, so one process opens one connection. Another thread that needs the
/// cache waits for that load, bounded by [`HANDOFF_RECEIVE_DEADLINE`]. With
/// `defer_ready`, a thread that would wait records the `mark_ready` for the
/// loading thread to apply and gets `None`.
#[cfg(unix)]
fn lock_loaded_handoff_state(
    handoff_sock: Option<&str>,
    defer_ready: bool,
) -> Option<MutexGuard<'static, HandoffState>> {
    let mut state = lock_handoff_state();
    let Some(sock_path) = handoff_sock.map(str::trim).filter(|s| !s.is_empty()) else {
        return Some(state);
    };
    let wait_deadline = Instant::now() + HANDOFF_RECEIVE_DEADLINE;
    while state.sock_path.as_deref() != Some(sock_path) {
        if state.loading {
            if defer_ready {
                state.ready_pending = true;
                return None;
            }
            let Some(remaining) = wait_deadline
                .checked_duration_since(Instant::now())
                .filter(|remaining| !remaining.is_zero())
            else {
                break;
            };
            let (guard, timeout) = HANDOFF_LOADED
                .wait_timeout(state, remaining)
                .unwrap_or_else(PoisonError::into_inner);
            state = guard;
            if timeout.timed_out() {
                break;
            }
            continue;
        }
        state.loading = true;
        drop(state);
        let received = receive_handoff(sock_path, HANDOFF_RECEIVE_DEADLINE);
        state = lock_handoff_state();
        state.loading = false;
        state.install(sock_path, received);
        HANDOFF_LOADED.notify_all();
        break;
    }
    Some(state)
}

/// Runs `f` on the cache loaded from `handoff_sock`, then applies a
/// `mark_ready` that arrived during the load.
#[cfg(unix)]
fn with_loaded_handoff_state<R>(
    handoff_sock: Option<&str>,
    f: impl FnOnce(&mut HandoffState) -> R,
) -> R {
    let Some(mut state) = lock_loaded_handoff_state(handoff_sock, false) else {
        unreachable!("only mark_ready defers behind a load");
    };
    let result = f(&mut state);
    if state.ready_pending {
        mark_ready_in_state(&mut state);
    }
    result
}

/// `mark_ready` for the supervisor at `handoff_sock`. It does not wait for a
/// load another thread is running: that thread applies it after its own claim.
#[cfg(unix)]
fn mark_ready_for(handoff_sock: Option<&str>) {
    if let Some(mut state) = lock_loaded_handoff_state(handoff_sock, true) {
        mark_ready_in_state(&mut state);
    }
}

#[cfg(unix)]
fn acknowledge_claimed_listener(state: &mut HandoffState, label: &str) {
    if let Some(stream) = state.stream.as_mut() {
        let ack = format!("ACK {label}\n");
        let _ = stream.write_all(ack.as_bytes());
        let _ = stream.flush();
        if state.listeners.is_empty() {
            let _ = stream.shutdown(std::net::Shutdown::Write);
            state.stream = None;
        }
    }
}

#[cfg(unix)]
fn mark_ready_in_state(state: &mut HandoffState) {
    state.ready_pending = false;
    state.listeners.clear();
    if let Some(mut stream) = state.stream.take() {
        let _ = stream.write_all(b"READY\n");
        let _ = stream.flush();
        let _ = stream.shutdown(std::net::Shutdown::Write);
    }
}

/// Signals to `dreamvm dev` that this outer generation has finished binding all listeners it
/// intends to serve.
///
/// Any listeners held by the previous generation that were not claimed via
/// [`take_or_bind_listener`] before `mark_ready()` are explicitly released by the supervisor,
/// preventing reload deadlocks when a generation stops listening on a previously bound port.
/// Outside `dreamvm dev` (or when all inherited listeners were already claimed), this is a no-op.
pub fn mark_ready() {
    #[cfg(unix)]
    {
        mark_ready_for(std::env::var(ENV_HANDOFF_SOCK).ok().as_deref());
    }
}

#[cfg(unix)]
fn take_from_handoff_state(state: &mut HandoffState, target: SocketAddr) -> Option<TcpListener> {
    let key = target.to_string();
    if let Some(listener) = state.listeners.remove(&key) {
        acknowledge_claimed_listener(state, &key);
        return Some(listener);
    }
    None
}

/// Claim an inherited `TcpListener` matching `addr` from `dreamvm dev`, or bind a fresh socket.
///
/// Outside `dreamvm dev`, this behaves identically to [`TcpListener::bind`]. Under `dreamvm dev`,
/// registration is best effort: a freshly bound fixed-port listener is offered to the supervisor
/// over `SCM_RIGHTS`, the send result is not surfaced here, and a listener that was never
/// registered (or never claimed) requires a fresh bind in each generation. That bind can fail
/// while the previous generation still owns the port, so connected or newly arriving clients
/// may observe `ECONNREFUSED` across the swap. Sending a claim acknowledgment for an inherited
/// listener confirms its adoption to the supervisor; a handoff the supervisor rejects leaves
/// the previous generation serving.
///
/// Ephemeral binds requesting port `0` (such as `"127.0.0.1:0"`) are not registered for mandatory
/// handoff and rebind fresh on reload; their OS-assigned port may change across generations.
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
        if target.port() != 0 {
            let handoff_sock = std::env::var(ENV_HANDOFF_SOCK).ok();
            let claimed = with_loaded_handoff_state(handoff_sock.as_deref(), |state| {
                take_from_handoff_state(state, target)
            });
            if let Some(listener) = claimed {
                return Ok(listener);
            }
        }
        let register_sock = std::env::var(ENV_REGISTER_SOCK).ok();
        bind_and_register_listener(target, register_sock.as_deref())
    }

    #[cfg(not(unix))]
    {
        TcpListener::bind(target)
    }
}

/// Binds `target` and, for a fixed port, offers the listener to the supervisor.
#[cfg(unix)]
fn bind_and_register_listener(
    target: SocketAddr,
    register_sock: Option<&str>,
) -> io::Result<TcpListener> {
    let listener = TcpListener::bind(target)?;

    if target.port() != 0
        && let Some(sock_path) = register_sock.map(str::trim).filter(|s| !s.is_empty())
        && let Ok(local_addr) = listener.local_addr()
        && let Ok(stream) = std::os::unix::net::UnixStream::connect(sock_path)
    {
        let _ = send_listener_scm_rights(&stream, &listener, &local_addr.to_string());
    }

    Ok(listener)
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::io::Read;
    use std::os::unix::net::UnixListener;

    /// Loads `state` from `sock_path` when it is not loaded yet, then claims `target`.
    fn claim(state: &mut HandoffState, target: SocketAddr, sock_path: &str) -> Option<TcpListener> {
        if state.sock_path.as_deref() != Some(sock_path) {
            state.install(
                sock_path,
                receive_handoff(sock_path, HANDOFF_RECEIVE_DEADLINE),
            );
        }
        take_from_handoff_state(state, target)
    }

    #[test]
    fn handoff_state_sends_claim_ack_only_when_listeners_are_claimed() {
        let dir = std::env::temp_dir().join(format!(
            "dreamvm-dev-handoff-ack-test-{}",
            std::process::id()
        ));
        let _ = std::fs::create_dir_all(&dir);
        let sock_path = dir.join("handoff.sock");
        let _ = std::fs::remove_file(&sock_path);
        let handoff_listener = UnixListener::bind(&sock_path).expect("bind handoff socket");

        let tcp1 = TcpListener::bind("127.0.0.1:0").expect("bind tcp1");
        let addr1 = tcp1.local_addr().expect("addr1");
        let label1 = addr1.to_string();
        let tcp2 = TcpListener::bind("127.0.0.1:0").expect("bind tcp2");
        let addr2 = tcp2.local_addr().expect("addr2");
        let label2 = addr2.to_string();

        let sup_label1 = label1.clone();
        let sup_label2 = label2.clone();
        let sup = std::thread::spawn(move || {
            let (mut stream, _) = handoff_listener.accept().expect("accept");
            send_listener_scm_rights(&stream, &tcp1, &sup_label1).expect("send tcp1");
            send_listener_scm_rights(&stream, &tcp2, &sup_label2).expect("send tcp2");
            stream
                .shutdown(std::net::Shutdown::Write)
                .expect("shutdown write");
            stream
                .set_read_timeout(Some(Duration::from_secs(2)))
                .expect("read timeout");
            let mut acks = String::new();
            stream.read_to_string(&mut acks).expect("read acks");
            acks
        });

        let sock_str = sock_path.to_str().expect("utf8 sock path");
        let mut state = HandoffState::default();

        // Requesting an unrelated address loads the cache but sends no claim ACK.
        let unrelated: SocketAddr = "127.0.0.1:1".parse().unwrap();
        assert!(claim(&mut state, unrelated, sock_str).is_none());
        assert_eq!(state.listeners.len(), 2);
        assert!(state.stream.is_some());

        // Claim first listener -> stream stays open for the second listener.
        let claimed1 = claim(&mut state, addr1, sock_str).expect("claim tcp1");
        assert_eq!(claimed1.local_addr().unwrap(), addr1);
        assert_eq!(state.listeners.len(), 1);
        assert!(state.stream.is_some());

        // Claim second listener -> sends second ACK and closes write half.
        let claimed2 = claim(&mut state, addr2, sock_str).expect("claim tcp2");
        assert_eq!(claimed2.local_addr().unwrap(), addr2);
        assert!(state.listeners.is_empty());
        assert!(state.stream.is_none());

        let acks = sup.join().expect("join supervisor");
        assert_eq!(acks, format!("ACK {label1}\nACK {label2}\n"));

        let _ = std::fs::remove_file(&sock_path);
        let _ = std::fs::remove_dir(&dir);
    }

    #[test]
    fn ephemeral_port_zero_bind_skips_handoff_registration_while_fixed_port_registers() {
        let dir = std::env::temp_dir().join(format!(
            "dreamvm-dev-handoff-ephemeral-test-{}",
            std::process::id()
        ));
        let _ = std::fs::create_dir_all(&dir);
        let reg_path = dir.join("register.sock");
        let _ = std::fs::remove_file(&reg_path);
        let reg_listener = UnixListener::bind(&reg_path).expect("bind register socket");
        reg_listener
            .set_nonblocking(true)
            .expect("set register nonblocking");

        let reg_str = reg_path.to_str().expect("utf8 reg path");

        // Ephemeral `:0` bind succeeds and must NOT send a registration on `register.sock`.
        let ephemeral_target: SocketAddr = "127.0.0.1:0".parse().unwrap();
        let ephemeral = bind_and_register_listener(ephemeral_target, Some(reg_str))
            .expect("bind ephemeral listener");
        assert_ne!(ephemeral.local_addr().unwrap().port(), 0);
        let err = reg_listener
            .accept()
            .expect_err("ephemeral :0 bind must not register for mandatory handoff");
        assert_eq!(err.kind(), io::ErrorKind::WouldBlock);

        // Fixed-port bind MUST register on `register.sock`. Reserving a free port by
        // bind-then-drop can lose it to a concurrent process, so retry with a fresh
        // reserved port when the rebind reports `AddrInUse`.
        let (fixed, fixed_addr) = (0..8)
            .find_map(|_| {
                let probe = TcpListener::bind("127.0.0.1:0").expect("reserve free port");
                let addr = probe.local_addr().expect("fixed addr");
                drop(probe);
                match bind_and_register_listener(addr, Some(reg_str)) {
                    Ok(listener) => Some((listener, addr)),
                    Err(err) if err.kind() == io::ErrorKind::AddrInUse => None,
                    Err(err) => panic!("bind fixed listener: {err}"),
                }
            })
            .expect("bind fixed listener after retries");
        assert_eq!(fixed.local_addr().unwrap(), fixed_addr);
        let (stream, _) = reg_listener
            .accept()
            .expect("fixed-port bind must register on register.sock");
        let (label, _held) = recv_listener_scm_rights(&stream).expect("recv registered listener");
        assert_eq!(label, fixed_addr.to_string());

        let _ = std::fs::remove_file(&reg_path);
        let _ = std::fs::remove_dir(&dir);
    }

    #[test]
    fn wildcard_bind_does_not_claim_loopback_listener_on_same_port() {
        let dir = std::env::temp_dir().join(format!(
            "dreamvm-dev-handoff-exact-addr-test-{}",
            std::process::id()
        ));
        let _ = std::fs::create_dir_all(&dir);
        let sock_path = dir.join("handoff.sock");
        let _ = std::fs::remove_file(&sock_path);
        let handoff_listener = UnixListener::bind(&sock_path).expect("bind handoff socket");

        let loopback_tcp = TcpListener::bind("127.0.0.1:0").expect("bind loopback tcp");
        let loopback_addr = loopback_tcp.local_addr().expect("loopback addr");
        let loopback_label = loopback_addr.to_string();

        let sup_label = loopback_label.clone();
        let sup = std::thread::spawn(move || {
            let (mut stream, _) = handoff_listener.accept().expect("accept");
            send_listener_scm_rights(&stream, &loopback_tcp, &sup_label).expect("send loopback");
            stream
                .shutdown(std::net::Shutdown::Write)
                .expect("shutdown write");
            stream
                .set_read_timeout(Some(Duration::from_secs(2)))
                .expect("read timeout");
            let mut acks = String::new();
            stream.read_to_string(&mut acks).expect("read acks");
            acks
        });

        let sock_str = sock_path.to_str().expect("utf8 sock path");
        let mut state = HandoffState::default();

        // Requesting 0.0.0.0:<port> must NOT claim or ACK 127.0.0.1:<port>.
        let wildcard_addr = SocketAddr::from(([0, 0, 0, 0], loopback_addr.port()));
        assert!(
            claim(&mut state, wildcard_addr, sock_str).is_none(),
            "wildcard 0.0.0.0:<port> must not claim loopback 127.0.0.1:<port>"
        );
        assert_eq!(state.listeners.len(), 1);
        assert!(state.listeners.contains_key(&loopback_label));
        assert!(state.stream.is_some());

        // Dropping state without claiming exact loopback address sends zero ACKs.
        drop(state);
        let acks = sup.join().expect("join supervisor");
        assert!(
            acks.is_empty(),
            "unmatched wildcard claim must send zero ACKs, got {acks:?}"
        );

        let _ = std::fs::remove_file(&sock_path);
        let _ = std::fs::remove_dir(&dir);
    }

    #[test]
    fn transient_connect_failure_stays_retryable_until_handoff_socket_appears() {
        let dir = std::env::temp_dir().join(format!(
            "dreamvm-dev-handoff-retry-test-{}",
            std::process::id()
        ));
        let _ = std::fs::create_dir_all(&dir);
        let sock_path = dir.join("handoff.sock");
        let _ = std::fs::remove_file(&sock_path);

        let tcp = TcpListener::bind("127.0.0.1:0").expect("bind tcp");
        let addr = tcp.local_addr().expect("addr");
        let label = addr.to_string();
        let sock_str = sock_path.to_str().expect("utf8 sock path");
        let mut state = HandoffState::default();

        // First attempt before the socket is bound must fail without caching `sock_path`.
        assert!(claim(&mut state, addr, sock_str).is_none());
        assert!(
            state.sock_path.is_none(),
            "failed connect must not permanently cache sock_path"
        );

        let handoff_listener = UnixListener::bind(&sock_path).expect("bind handoff socket");
        let sup_label = label.clone();
        let sup = std::thread::spawn(move || {
            let (mut stream, _) = handoff_listener.accept().expect("accept");
            send_listener_scm_rights(&stream, &tcp, &sup_label).expect("send tcp");
            stream
                .shutdown(std::net::Shutdown::Write)
                .expect("shutdown write");
            let mut acks = String::new();
            stream.read_to_string(&mut acks).expect("read acks");
            acks
        });

        let claimed =
            claim(&mut state, addr, sock_str).expect("retry after socket bind must succeed");
        assert_eq!(claimed.local_addr().unwrap(), addr);
        assert_eq!(sup.join().expect("join"), format!("ACK {label}\n"));

        let _ = std::fs::remove_file(&sock_path);
        let _ = std::fs::remove_dir(&dir);
    }

    #[test]
    fn mark_ready_releases_unclaimed_listeners_and_notifies_supervisor() {
        let dir = std::env::temp_dir().join(format!(
            "dreamvm-dev-handoff-ready-test-{}",
            std::process::id()
        ));
        let _ = std::fs::create_dir_all(&dir);
        let sock_path = dir.join("handoff.sock");
        let _ = std::fs::remove_file(&sock_path);
        let handoff_listener = UnixListener::bind(&sock_path).expect("bind handoff socket");

        let tcp1 = TcpListener::bind("127.0.0.1:0").expect("bind tcp1");
        let addr1 = tcp1.local_addr().expect("addr1");
        let label1 = addr1.to_string();
        let tcp2 = TcpListener::bind("127.0.0.1:0").expect("bind tcp2");
        let addr2 = tcp2.local_addr().expect("addr2");
        let label2 = addr2.to_string();

        let sup_l1 = label1.clone();
        let sup_l2 = label2.clone();
        let sup = std::thread::spawn(move || {
            let (mut stream, _) = handoff_listener.accept().expect("accept");
            send_listener_scm_rights(&stream, &tcp1, &sup_l1).expect("send tcp1");
            send_listener_scm_rights(&stream, &tcp2, &sup_l2).expect("send tcp2");
            stream
                .shutdown(std::net::Shutdown::Write)
                .expect("shutdown write");
            let mut msg = String::new();
            stream.read_to_string(&mut msg).expect("read control msg");
            msg
        });

        let sock_str = sock_path.to_str().expect("utf8 sock path");
        let mut state = HandoffState::default();

        // Generation N+1 keeps tcp1 and drops tcp2, then calls `mark_ready`.
        let claimed1 = claim(&mut state, addr1, sock_str).expect("claim tcp1");
        assert_eq!(claimed1.local_addr().unwrap(), addr1);
        assert_eq!(state.listeners.len(), 1);
        mark_ready_in_state(&mut state);
        assert!(state.listeners.is_empty());
        assert!(state.stream.is_none());

        let msg = sup.join().expect("join");
        assert_eq!(msg, format!("ACK {label1}\nREADY\n"));

        let _ = std::fs::remove_file(&sock_path);
        let _ = std::fs::remove_dir(&dir);
    }

    /// A supervisor that accepts and then stalls delays the loader, but must
    /// hold neither the state lock nor up `mark_ready`: the loader applies it
    /// after its own use of the cache, so the supervisor still hears `READY`.
    #[test]
    fn a_stalled_supervisor_blocks_neither_the_state_lock_nor_mark_ready() {
        let dir = std::env::temp_dir().join(format!(
            "dreamvm-dev-handoff-stall-test-{}",
            std::process::id()
        ));
        let _ = std::fs::create_dir_all(&dir);
        let sock_path = dir.join("handoff.sock");
        let _ = std::fs::remove_file(&sock_path);
        let handoff_listener = UnixListener::bind(&sock_path).expect("bind handoff socket");
        let offered = TcpListener::bind("127.0.0.1:0").expect("bind offered listener");
        let (accepted_tx, accepted_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let sup = std::thread::spawn(move || {
            let (mut stream, _) = handoff_listener.accept().expect("accept");
            accepted_tx.send(()).expect("signal accept");
            // Offer nothing until released, then offer one listener and end
            // the offer, and report what the loader sends back.
            let _ = release_rx.recv();
            send_listener_scm_rights(&stream, &offered, "stalled-label").expect("offer");
            stream
                .shutdown(std::net::Shutdown::Write)
                .expect("shutdown write");
            let mut msg = String::new();
            stream.read_to_string(&mut msg).expect("read control msg");
            msg
        });

        let sock_str = sock_path.to_str().expect("utf8 sock path").to_owned();
        let loader_sock = sock_str.clone();
        let loader = std::thread::spawn(move || {
            with_loaded_handoff_state(Some(&loader_sock), |state| {
                (state.sock_path.clone(), state.listeners.len())
            })
        });
        accepted_rx.recv().expect("loader connected");
        // The loader is now receiving; its lock must be free.
        drop(
            HANDOFF_STATE
                .try_lock()
                .expect("the state lock is not held across the receive loop"),
        );
        // `mark_ready` returns while the transfer is still in flight. A blocked
        // call would wait out the receive deadline, far longer than this.
        let (ready_tx, ready_rx) = std::sync::mpsc::channel();
        let ready_sock = sock_str.clone();
        let ready = std::thread::spawn(move || {
            mark_ready_for(Some(&ready_sock));
            ready_tx.send(()).expect("signal mark_ready returned");
        });
        ready_rx
            .recv_timeout(Duration::from_millis(500))
            .expect("mark_ready must not wait for the in-flight transfer");
        ready.join().expect("join mark_ready");

        release_tx.send(()).expect("release supervisor");
        let (cached_path, listeners) = loader.join().expect("join loader");
        assert_eq!(cached_path.as_deref(), sock_path.to_str());
        assert_eq!(listeners, 1, "the loader's own use still saw the listener");
        assert_eq!(sup.join().expect("join supervisor"), "READY\n");
        assert!(
            lock_handoff_state().listeners.is_empty(),
            "the deferred mark_ready released what the loader left"
        );

        let _ = std::fs::remove_file(&sock_path);
        let _ = std::fs::remove_dir(&dir);
    }

    /// One deadline covers the whole receive: a supervisor that keeps offering
    /// listeners is cut off at it, with what had arrived by then.
    #[test]
    fn a_trickling_supervisor_hits_the_overall_receive_deadline() {
        let dir = std::env::temp_dir().join(format!(
            "dreamvm-dev-handoff-trickle-test-{}",
            std::process::id()
        ));
        let _ = std::fs::create_dir_all(&dir);
        let sock_path = dir.join("handoff.sock");
        let _ = std::fs::remove_file(&sock_path);
        let handoff_listener = UnixListener::bind(&sock_path).expect("bind handoff socket");
        let (stop_tx, stop_rx) = std::sync::mpsc::channel::<()>();
        // Each offer arrives well inside the per-read allowance, 40 of them
        // over far longer than the deadline.
        let gap = Duration::from_millis(100);
        let sup = std::thread::spawn(move || {
            let (stream, _) = handoff_listener.accept().expect("accept");
            let mut sent = 0;
            for n in 0..40 {
                let offered = TcpListener::bind("127.0.0.1:0").expect("bind offered listener");
                if send_listener_scm_rights(&stream, &offered, &format!("trickle-{n}")).is_err() {
                    break;
                }
                sent += 1;
                if stop_rx.recv_timeout(gap).is_ok() {
                    break;
                }
            }
            sent
        });

        let sock_str = sock_path.to_str().expect("utf8 sock path");
        let started = Instant::now();
        let received = receive_handoff(sock_str, Duration::from_millis(500)).expect("reachable");
        let elapsed = started.elapsed();
        stop_tx.send(()).expect("stop supervisor");
        let sent = sup.join().expect("join supervisor");

        assert!(
            elapsed < Duration::from_millis(1500),
            "the receive outlived its deadline: {elapsed:?}"
        );
        assert!(!received.listeners.is_empty(), "the early offers arrived");
        assert!(
            received.listeners.len() < 40 && sent < 40,
            "the supervisor was still offering when the receive ended"
        );

        let _ = std::fs::remove_file(&sock_path);
        let _ = std::fs::remove_dir(&dir);
    }
}
