//! Blocking TCP client for the Erlang Port Mapper Daemon (EPMD).
//!
//! Drives the sans-io [`crate`] codec over `std::net::TcpStream` for
//! each of the four EPMD transactions: register a node, look up a peer's
//! distribution port, list registered nodes, and shut the daemon down.
//! Owns socket lifetime, DNS resolution, address-family selection, and
//! per-transaction timeouts.
//!
//! ## Quick start
//!
//! ```no_run
//! use erly_epmd::blocking::{
//!     names, port_please, register, ConnectOptions, PortResponse,
//!     RegisterRequest,
//! };
//!
//! let opts = ConnectOptions::default();
//!
//! // Register this node with the local EPMD and keep it alive.
//! let request = RegisterRequest::new("mynode", 12345);
//! let registration = register(&request, &opts).unwrap();
//! eprintln!("registered with creation {}", registration.creation());
//!
//! // Ask the daemon where a peer node is listening.
//! match port_please("peer", "127.0.0.1", &opts).unwrap() {
//!     PortResponse::Found(node) => eprintln!("peer dist port: {}", node.port),
//!     PortResponse::NotFound { .. } => eprintln!("peer not registered"),
//! }
//!
//! // List every node the daemon knows about.
//! let nodes = names("127.0.0.1", &opts).unwrap();
//! for entry in &nodes.entries {
//!     eprintln!("{} at port {}", entry.name, entry.port);
//! }
//!
//! // Dropping the handle closes the socket, which unregisters the node.
//! drop(registration);
//! ```
//!
//! ## Background
//!
//! EPMD is the Erlang Port Mapper Daemon: a small name service every BEAM
//! node registers with on startup. Peers consult it to discover another
//! node's distribution port by name. This module is the blocking Rust
//! equivalent of OTP's `erl_epmd` client functions, returning typed
//! replies ([`NamesResponse`], [`PortResponse`], an [`EpmdRegistration`]
//! handle) rather than raw bytes.
//!
//! If you need async, use [`crate::tokio`] (`feature = "tokio"`). If
//! you want to drive the wire shapes yourself over a custom transport,
//! use the [`crate`] codec directly.
//!
//! ## Main entry points
//!
//! - [`register`] - register a node and receive an [`EpmdRegistration`]
//!   handle that keeps the registration alive.
//! - [`port_please`] - look up a named node's distribution port.
//! - [`names`] - list all nodes registered with a daemon.
//! - [`kill`] - ask the daemon to shut down (it refuses while any node
//!   is registered).
//! - [`ConnectOptions`] - port, address override, address-family filter,
//!   and per-stage timeouts; [`ConnectOptions::from_env`] honours
//!   `ERL_EPMD_PORT` and `ERL_EPMD_ADDRESS`.
//! - [`EpmdRegistration`] - the live registration handle; dropping it
//!   unregisters the node.
//!
//! ## Related crates
//!
//! - [`crate`] - the sans-io codec this module drives. Use it directly
//!   if you own the transport.
//! - [`crate::tokio`] (`feature = "tokio"`) - async sibling with the same
//!   API shape.
//!
//! ## Runtime stance
//!
//! Blocking, `std::net` only. No tokio, no mio, no third-party socket
//! abstraction. Each public function opens its own TCP connection and
//! blocks until the transaction completes or a configured timeout fires;
//! only [`register`] returns a handle ([`EpmdRegistration`]) that holds a
//! socket open between calls.

use std::fmt;
use std::io::{self, Read, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, Shutdown, SocketAddr, TcpStream, ToSocketAddrs};
use std::str::FromStr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use crate::decode::{decode_names_body, register_reply_len};
use crate::{
    MAX_NAMES_BODY, MAX_PORT_REPLY, append_reply_bytes, decode_kill_response, decode_port_response,
    decode_register_response, encode_kill, encode_names, encode_port_please, encode_register,
};

// Re-export wire types so callers do not need to reach back to crate root
// just to work with the typed responses.
pub use crate::{
    EpmdError, KillResponse, NameLimitKind, NamesEntry, NamesResponse, NodeRegistration, NodeType,
    OUR_DIST_HIGH, OUR_DIST_LOW, PortResponse, Protocol, RegisterRequest, RegisterResponse,
};

// ---------------------------------------------------------------------------
// Address-family selection
// ---------------------------------------------------------------------------

/// Address-family preference for TCP connections.
///
/// Controls which resolved addresses are tried when `ConnectOptions::address`
/// is `None`; mirrors OTP's address-family selection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AddressFamily {
    /// Prefer IPv4 only. Filters out all IPv6 candidates.
    V4,
    /// Prefer IPv6 only. Filters out all IPv4 candidates.
    V6,
    /// Try IPv4 first; fall back to IPv6 if no IPv4 address is available.
    Auto,
}

impl fmt::Display for AddressFamily {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::V4 => write!(f, "V4"),
            Self::V6 => write!(f, "V6"),
            Self::Auto => write!(f, "Auto"),
        }
    }
}

// ---------------------------------------------------------------------------
// ConnectOptions
// ---------------------------------------------------------------------------

/// Connection options for EPMD adapter entry points.
///
/// Use `ConnectOptions::default()` for OTP-compatible defaults (port 4369,
/// family `Auto`, all timeouts 10 s), or `ConnectOptions::from_env()` to
/// honour `ERL_EPMD_PORT` and `ERL_EPMD_ADDRESS`.
///
/// The `address` field is ignored by `register` (which always dials
/// loopback). For one-shot transactions it skips DNS when set.
///
/// **DNS note:** host-name resolution is bounded by `connect_timeout` (the
/// lookup runs on a worker thread; exceeding the budget yields
/// `Timeout { Resolve }`), mirroring OTP threading the caller's `Timeout`
/// through `inet:gethostbyname/3`. Pass `address: Some(ip)` to bypass DNS
/// entirely.
#[derive(Debug, Clone)]
pub struct ConnectOptions {
    /// EPMD port. Default: 4369 (Erlang's daemon port).
    pub port: u16,
    /// Override address; skips DNS when `Some`. Ignored by `register`.
    pub address: Option<IpAddr>,
    /// Address-family filter applied to resolved candidates.
    pub address_family: AddressFamily,
    /// Timeout for TCP connect. Applied via `TcpStream::connect_timeout`.
    pub connect_timeout: Duration,
    /// Timeout for socket reads. Applied via `TcpStream::set_read_timeout`.
    pub read_timeout: Duration,
    /// Timeout for socket writes. Applied via `TcpStream::set_write_timeout`.
    pub write_timeout: Duration,
}

impl Default for ConnectOptions {
    fn default() -> Self {
        Self {
            port: 4369,
            address: None,
            address_family: AddressFamily::Auto,
            connect_timeout: Duration::from_secs(10),
            read_timeout: Duration::from_secs(10),
            write_timeout: Duration::from_secs(10),
        }
    }
}

impl ConnectOptions {
    /// Build `ConnectOptions` from environment variables.
    ///
    /// - `ERL_EPMD_PORT`: overrides `port`. Empty / unset -> default 4369.
    ///   Parse failure -> `EpmdBlockingError::InvalidEnv`.
    /// - `ERL_EPMD_ADDRESS`: overrides `address`. Empty / unset -> `None`.
    ///   Comma-separated list -> first non-empty entry wins. Parse failure
    ///   on the chosen entry -> `EpmdBlockingError::InvalidEnv`.
    ///
    /// All other fields take their `Default` values.
    pub fn from_env() -> Result<Self, EpmdBlockingError> {
        Self::from_env_vars(
            std::env::var("ERL_EPMD_PORT").ok().as_deref(),
            std::env::var("ERL_EPMD_ADDRESS").ok().as_deref(),
        )
    }

    fn from_env_vars(
        epmd_port: Option<&str>,
        epmd_address: Option<&str>,
    ) -> Result<Self, EpmdBlockingError> {
        let mut opts = ConnectOptions::default();

        if let Some(val) = epmd_port
            && !val.is_empty()
        {
            opts.port = val
                .parse::<u16>()
                .map_err(|_| EpmdBlockingError::InvalidEnv {
                    var: "ERL_EPMD_PORT",
                    value: val.to_owned(),
                })?;
        }

        if let Some(val) = epmd_address
            && !val.is_empty()
        {
            // Comma-separated list; first non-empty entry wins.
            let entry = val
                .split(',')
                .map(str::trim)
                .find(|s| !s.is_empty())
                .unwrap_or("");
            if !entry.is_empty() {
                let ip = IpAddr::from_str(entry).map_err(|_| EpmdBlockingError::InvalidEnv {
                    var: "ERL_EPMD_ADDRESS",
                    value: val.to_owned(),
                })?;
                opts.address = Some(ip);
            }
        }

        Ok(opts)
    }
}

#[cfg(test)]
mod env_tests {
    use super::*;

    #[test]
    fn error_invalid_env_port() {
        let err = ConnectOptions::from_env_vars(Some("not_a_number"), None)
            .expect_err("should fail to parse port");
        assert!(
            matches!(
                err,
                EpmdBlockingError::InvalidEnv {
                    var: "ERL_EPMD_PORT",
                    ..
                }
            ),
            "expected InvalidEnv for ERL_EPMD_PORT, got: {err}"
        );
    }

    #[test]
    fn from_env_defaults_when_unset() {
        let opts = ConnectOptions::from_env_vars(None, None).expect("from_env");
        assert_eq!(opts.port, 4369);
        assert!(opts.address.is_none());
    }

    #[test]
    fn from_env_valid_port() {
        let opts = ConnectOptions::from_env_vars(Some("9999"), None).expect("from_env");
        assert_eq!(opts.port, 9999);
    }

    #[test]
    fn from_env_invalid_port() {
        let err = ConnectOptions::from_env_vars(Some("99999"), None).expect_err("should fail");
        assert!(
            matches!(
                err,
                EpmdBlockingError::InvalidEnv {
                    var: "ERL_EPMD_PORT",
                    ..
                }
            ),
            "got: {err}"
        );
    }

    #[test]
    fn from_env_valid_ipv4_address() {
        let opts = ConnectOptions::from_env_vars(None, Some("10.0.0.1")).expect("from_env");
        assert_eq!(opts.address, Some(IpAddr::V4(Ipv4Addr::new(10, 0, 0, 1))));
    }

    #[test]
    fn from_env_valid_ipv6_address() {
        let opts = ConnectOptions::from_env_vars(None, Some("::1")).expect("from_env");
        assert!(opts.address.unwrap().is_ipv6());
    }

    #[test]
    fn from_env_invalid_address() {
        let err = ConnectOptions::from_env_vars(None, Some("not.an.ip")).expect_err("should fail");
        assert!(
            matches!(
                err,
                EpmdBlockingError::InvalidEnv {
                    var: "ERL_EPMD_ADDRESS",
                    ..
                }
            ),
            "got: {err}"
        );
    }

    #[test]
    fn from_env_comma_list_address_first_entry_wins() {
        let opts =
            ConnectOptions::from_env_vars(None, Some("192.168.1.1,10.0.0.2")).expect("from_env");
        assert_eq!(
            opts.address,
            Some(IpAddr::V4(Ipv4Addr::new(192, 168, 1, 1)))
        );
    }
}

// ---------------------------------------------------------------------------
// Error types
// ---------------------------------------------------------------------------

/// Stage at which a timeout occurred.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TimeoutStage {
    /// Timeout during DNS resolution of the host name. std's blocking
    /// resolver has no timeout, so resolution runs on a worker thread
    /// bounded by `connect_timeout`, mirroring OTP threading the caller's
    /// `Timeout` through `inet:gethostbyname/3`.
    Resolve,
    /// Timeout during TCP connect.
    Connect,
    /// Timeout during socket write.
    Write,
    /// Timeout during socket read.
    Read,
}

impl fmt::Display for TimeoutStage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Resolve => write!(f, "resolve"),
            Self::Connect => write!(f, "connect"),
            Self::Write => write!(f, "write"),
            Self::Read => write!(f, "read"),
        }
    }
}

/// Stage at which the connection was closed unexpectedly.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CloseStage {
    /// Connection closed before any reply bytes arrived.
    BeforeReply,
    /// Connection closed mid-reply (partial data received).
    MidReply,
}

impl fmt::Display for CloseStage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::BeforeReply => write!(f, "before reply"),
            Self::MidReply => write!(f, "mid-reply"),
        }
    }
}

/// Errors returned by the blocking adapter.
#[derive(Debug)]
pub enum EpmdBlockingError {
    /// DNS / address resolution failed for `host`.
    Resolve {
        /// The host that failed to resolve.
        host: String,
        /// The underlying I/O error from the OS resolver.
        source: io::Error,
    },
    /// DNS resolved successfully but no address matched the requested family.
    NoAddress {
        /// The host that was resolved.
        host: String,
        /// The address-family filter that was applied.
        family: AddressFamily,
    },
    /// TCP connect to `addr` failed.
    Connect {
        /// The address that was attempted.
        addr: SocketAddr,
        /// The underlying I/O error.
        source: io::Error,
    },
    /// Writing to the socket failed.
    Write {
        /// The underlying I/O error.
        source: io::Error,
    },
    /// Reading from the socket failed.
    Read {
        /// The underlying I/O error.
        source: io::Error,
    },
    /// A timeout occurred at `stage`.
    Timeout {
        /// Which stage timed out.
        stage: TimeoutStage,
    },
    /// The connection was closed unexpectedly at `stage`.
    Closed {
        /// When the closure was detected.
        stage: CloseStage,
    },
    /// The request could not be encoded; invalid caller input.
    ///
    /// This error is returned before any bytes are sent to the daemon.
    /// Common causes: empty node name, name too long, NUL in name, request
    /// body too large.
    Encode {
        /// The underlying encode error.
        source: crate::EpmdError,
    },
    /// The state machine rejected the reply bytes.
    Decode {
        /// The underlying state-machine error.
        source: crate::EpmdError,
    },
    /// EPMD rejected the registration (`raw_result != 0`).
    ///
    /// The client drops its socket when it returns this error.
    RegistrationRejected {
        /// The raw non-zero result byte from the registration response
        /// (`ALIVE2_X_RESP` tag 118 on OTP 23+; `ALIVE2_RESP` tag 121 on OTP 22
        /// and earlier).
        raw_result: u8,
    },
    /// `ConnectOptions::from_env()` read a malformed value for `var`.
    InvalidEnv {
        /// The environment variable name.
        var: &'static str,
        /// The value that failed to parse.
        value: String,
    },
    /// The NAMES_RESP port field does not match the port we connected to.
    ///
    /// OTP cross-checks the 4-byte EPMD port header in the NAMES_RESP
    /// against the expected port and returns `{error, address}` on
    /// mismatch.
    EpmdPortMismatch {
        /// The port value the daemon included in its NAMES_RESP header.
        got: u32,
        /// The port we connected to (from `ConnectOptions::port`).
        expected: u16,
    },
}

impl fmt::Display for EpmdBlockingError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Resolve { host, source } => {
                write!(f, "DNS resolution failed for {host:?}: {source}")
            }
            Self::NoAddress { host, family } => write!(
                f,
                "no {family} address found for {host:?} after DNS resolution"
            ),
            Self::Connect { addr, source } => {
                write!(f, "TCP connect to {addr} failed: {source}")
            }
            Self::Write { source } => write!(f, "socket write failed: {source}"),
            Self::Read { source } => write!(f, "socket read failed: {source}"),
            Self::Timeout { stage } => write!(f, "EPMD {stage} timed out"),
            Self::Closed { stage } => {
                write!(f, "EPMD connection closed {stage}")
            }
            Self::Encode { source } => write!(f, "EPMD request encode error: {source}"),
            Self::Decode { source } => write!(f, "EPMD reply decode error: {source}"),
            Self::RegistrationRejected { raw_result } => write!(
                f,
                "EPMD rejected registration (raw_result={raw_result}); \
                 likely a duplicate node name"
            ),
            Self::InvalidEnv { var, value } => write!(
                f,
                "environment variable {var} has an unparseable value: {value:?}"
            ),
            Self::EpmdPortMismatch { got, expected } => write!(
                f,
                "NAMES_RESP port field {got} does not match connected port {expected}; \
                 response may be from a different EPMD instance"
            ),
        }
    }
}

impl std::error::Error for EpmdBlockingError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Resolve { source, .. } => Some(source),
            Self::Connect { source, .. } => Some(source),
            Self::Write { source } => Some(source),
            Self::Read { source } => Some(source),
            Self::Encode { source } => Some(source),
            Self::Decode { source } => Some(source),
            _ => None,
        }
    }
}

// ---------------------------------------------------------------------------
// EpmdRegistration
// ---------------------------------------------------------------------------

/// A live EPMD registration handle.
///
/// Owns the TCP socket that keeps the node registered with the daemon. The
/// daemon unregisters the node as soon as this socket closes; `Drop` calls
/// `TcpStream::shutdown(Both)` to trigger that unregistration.
///
/// Two handles are equal when their `creation`, `name`, and `listen_port`
/// fields match. `TcpStream` is not comparable, so equality ignores the
/// socket itself.
#[derive(Debug)]
pub struct EpmdRegistration {
    // Option so `into_inner` can take ownership without `unsafe`.
    // Invariant: `Some` for the entire lifetime of a live registration;
    // `None` only after `into_inner` is called, at which point `Drop` is a
    // no-op (the caller owns the socket).
    socket: Option<TcpStream>,
    creation: u32,
    name: String,
    listen_port: u16,
}

impl EpmdRegistration {
    /// The creation value assigned by the daemon for this registration.
    pub fn creation(&self) -> u32 {
        self.creation
    }

    /// The short node name that was registered.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// The distribution listen port that was registered.
    pub fn listen_port(&self) -> u16 {
        self.listen_port
    }

    /// Peek to detect whether the daemon closed the registration
    /// socket.
    ///
    /// Returns `Ok(true)` if the socket is still alive, `Ok(false)` if the
    /// daemon closed it (node is no longer registered). Does **not**
    /// reconnect; reconnect policy is the caller's choice.
    ///
    /// Uses a 1-byte `peek` under a near-zero (1 ns) read timeout: a
    /// synchronous call whose wait the standard library rounds up to its
    /// platform's minimum timeout, so the bound is short but
    /// platform-dependent, never indefinite. Restores the original read
    /// timeout on exit.
    pub fn poll_alive(&mut self) -> Result<bool, EpmdBlockingError> {
        let stream = self
            .socket
            .as_mut()
            .expect("poll_alive called after into_inner");

        // Save current timeout, then set a near-zero value so an idle peer
        // returns from the peek promptly.
        let original_timeout = stream
            .read_timeout()
            .map_err(|source| EpmdBlockingError::Read { source })?;

        stream
            .set_read_timeout(Some(Duration::from_nanos(1)))
            .map_err(|source| EpmdBlockingError::Read { source })?;

        let mut buf = [0u8; 1];
        let result = stream.peek(&mut buf);

        // Restore the timeout regardless of outcome.
        let stream = self.socket.as_mut().expect("invariant: Some");
        let _ = stream.set_read_timeout(original_timeout);

        match result {
            // peek returning 0 bytes = peer closed the connection.
            Ok(0) => Ok(false),
            // Received at least one byte = still alive (EPMD should not send
            // anything on the registration socket after the initial reply,
            // but a non-zero peek means the fd is valid).
            Ok(_) => Ok(true),
            Err(ref e)
                if e.kind() == io::ErrorKind::WouldBlock || e.kind() == io::ErrorKind::TimedOut =>
            {
                // Timeout on a near-zero deadline means no data and no close:
                // the connection is still alive.
                Ok(true)
            }
            Err(source) => Err(EpmdBlockingError::Read { source }),
        }
    }

    /// Consume the handle, returning the raw `TcpStream`.
    ///
    /// Calling this disables `Drop`-based unregistration. The caller becomes
    /// responsible for closing the socket when done with the registration.
    pub fn into_inner(mut self) -> TcpStream {
        // Take the socket out; Drop will see None and skip shutdown.
        self.socket.take().expect("into_inner called twice")
    }
}

impl Drop for EpmdRegistration {
    fn drop(&mut self) {
        if let Some(ref socket) = self.socket {
            // Best-effort shutdown: the socket may already be closed if the
            // daemon restarted. Ignore the error per the scope doc.
            let _ = socket.shutdown(Shutdown::Both);
        }
        // If socket is None, into_inner was called; the caller owns the socket.
    }
}

impl PartialEq for EpmdRegistration {
    fn eq(&self, other: &Self) -> bool {
        self.creation == other.creation
            && self.name == other.name
            && self.listen_port == other.listen_port
    }
}

impl Eq for EpmdRegistration {}

// ---------------------------------------------------------------------------
// Internal helpers
// ---------------------------------------------------------------------------

/// Hard cap on in-flight resolver worker threads.
///
/// `to_socket_addrs` has no cancellation mechanism. When a call times out the
/// spawned worker keeps running until the OS resolver returns. Under a slow or
/// outage'd DNS server, many timed-out callers can pile up such abandoned
/// workers. This counter tracks every in-flight worker (still waited on or
/// abandoned past its caller's deadline); once `RESOLVER_THREAD_CAP` workers
/// are in flight, new resolve calls fail fast with `Timeout { Resolve }`
/// rather than spawning another thread that would never be reaped on time.
///
/// 64 is chosen as a generous upper bound that still prevents OS-level thread
/// exhaustion (typical OS limit is hundreds to thousands of threads).
static RESOLVER_THREADS: AtomicUsize = AtomicUsize::new(0);
const RESOLVER_THREAD_CAP: usize = 64;

/// Resolve `host:port` to a list of `SocketAddr`, filtered by `family`.
///
/// When `options.address` is `Some`, DNS is skipped. The explicit address is
/// still subject to `address_family` filtering (a V4 address with `family: V6`
/// yields `NoAddress`).
///
/// DNS resolution is bounded by `connect_timeout`: std's blocking resolver
/// has no timeout, so the lookup runs on a worker thread and the caller waits
/// at most `connect_timeout` for it, returning `Timeout { Resolve }` otherwise.
/// This mirrors OTP threading the caller's `Timeout` through
/// `inet:gethostbyname/3` (`erl_epmd.erl` `getepmdbyname/2`) instead of
/// blocking on the OS resolver's own (10-30s) deadline.
///
/// On timeout the worker thread is abandoned (std gives no way to cancel it),
/// but at most `RESOLVER_THREAD_CAP` such threads accumulate at once. Once the
/// cap is reached, new calls return `Timeout { Resolve }` immediately without
/// spawning. Slots are reclaimed when the OS resolver eventually returns.
fn resolve(host: &str, options: &ConnectOptions) -> Result<Vec<SocketAddr>, EpmdBlockingError> {
    if let Some(ip) = options.address {
        let addr = SocketAddr::new(ip, options.port);
        let passes = match options.address_family {
            AddressFamily::V4 => addr.is_ipv4(),
            AddressFamily::V6 => addr.is_ipv6(),
            AddressFamily::Auto => true,
        };
        if !passes {
            return Err(EpmdBlockingError::NoAddress {
                host: host.to_owned(),
                family: options.address_family,
            });
        }
        return Ok(vec![addr]);
    }

    // Run the blocking lookup on a worker thread, bounded by connect_timeout.
    //
    // Guard against unbounded thread accumulation: if the OS resolver is slow
    // and callers keep timing out, abandoned threads pile up. We reject new
    // spawns once RESOLVER_THREAD_CAP threads are in-flight. The compare-
    // exchange loop is a lock-free retry: a failed update re-reads the
    // current counter value and re-checks the cap until it either acquires
    // a slot or observes the cap is full.
    let mut cur = RESOLVER_THREADS.load(Ordering::Acquire);
    let acquired = loop {
        if cur >= RESOLVER_THREAD_CAP {
            break false;
        }
        match RESOLVER_THREADS.compare_exchange_weak(
            cur,
            cur + 1,
            Ordering::AcqRel,
            Ordering::Acquire,
        ) {
            Ok(_) => break true,
            Err(actual) => cur = actual,
        }
    };
    if !acquired {
        return Err(EpmdBlockingError::Timeout {
            stage: TimeoutStage::Resolve,
        });
    }
    let host_owned = host.to_owned();
    let port = options.port;
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let result = (host_owned.as_str(), port)
            .to_socket_addrs()
            .map(|iter| iter.collect::<Vec<SocketAddr>>());
        // Reclaim the slot before sending so the counter reflects reality even
        // if the receiver has already timed out and dropped rx.
        RESOLVER_THREADS.fetch_sub(1, Ordering::AcqRel);
        // The receiver may already be gone (we timed out); ignore send error.
        let _ = tx.send(result);
    });
    let addrs: Vec<SocketAddr> = match rx.recv_timeout(options.connect_timeout) {
        Ok(Ok(addrs)) => addrs,
        Ok(Err(source)) => {
            return Err(EpmdBlockingError::Resolve {
                host: host.to_owned(),
                source,
            });
        }
        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
            return Err(EpmdBlockingError::Timeout {
                stage: TimeoutStage::Resolve,
            });
        }
        Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
            // The worker thread panicked before sending (e.g. allocation
            // failure inside the resolver). Surface as a resolve failure
            // rather than silently treating it as no-address.
            return Err(EpmdBlockingError::Resolve {
                host: host.to_owned(),
                source: io::Error::other("DNS resolver thread terminated without a result"),
            });
        }
    };

    let filtered: Vec<SocketAddr> = match options.address_family {
        AddressFamily::V4 => addrs.into_iter().filter(|a| a.is_ipv4()).collect(),
        AddressFamily::V6 => addrs.into_iter().filter(|a| a.is_ipv6()).collect(),
        AddressFamily::Auto => {
            let v4: Vec<_> = addrs.iter().filter(|a| a.is_ipv4()).copied().collect();
            if !v4.is_empty() {
                v4
            } else {
                addrs.into_iter().filter(|a| a.is_ipv6()).collect()
            }
        }
    };

    if filtered.is_empty() {
        return Err(EpmdBlockingError::NoAddress {
            host: host.to_owned(),
            family: options.address_family,
        });
    }

    Ok(filtered)
}

/// Connect to the first reachable address in `addrs` using `connect_timeout`.
///
/// Mirrors `erl_epmd.erl:open/1`: iterate all resolved addresses, return the
/// first successful connection. On total failure, surface the last error.
/// This matters on dual-stack hosts where IPv6 is resolved first but
/// unreachable; iterating lets us fall through to the IPv4 address.
///
/// `addrs` must be non-empty. Every caller (`port_please`, `names`,
/// `kill`) runs `resolve` first, which returns the typed
/// [`EpmdBlockingError::NoAddress`] for an empty filtered list, so an
/// empty slice here is a framework-level invariant violation; the
/// `expect` below fails fast and reads the contract back.
fn connect_first(
    addrs: &[SocketAddr],
    options: &ConnectOptions,
) -> Result<TcpStream, EpmdBlockingError> {
    let mut last_err = None;
    for &addr in addrs {
        match TcpStream::connect_timeout(&addr, options.connect_timeout) {
            Ok(stream) => return Ok(stream),
            Err(e) => {
                last_err = Some((addr, e));
            }
        }
    }

    // Every address failed; translate the last error.
    let (addr, e) = last_err.expect("addrs non-empty means at least one iteration");
    Err(if is_timeout_error(&e) {
        EpmdBlockingError::Timeout {
            stage: TimeoutStage::Connect,
        }
    } else {
        EpmdBlockingError::Connect { addr, source: e }
    })
}

/// Apply read and write timeouts to `stream`.
fn apply_timeouts(stream: &TcpStream, options: &ConnectOptions) -> Result<(), EpmdBlockingError> {
    stream
        .set_read_timeout(Some(options.read_timeout))
        .map_err(|source| EpmdBlockingError::Read { source })?;
    stream
        .set_write_timeout(Some(options.write_timeout))
        .map_err(|source| EpmdBlockingError::Write { source })?;
    Ok(())
}

/// Write all bytes in `buf` to `stream`, translating I/O errors.
fn write_all(stream: &mut TcpStream, buf: &[u8]) -> Result<(), EpmdBlockingError> {
    stream.write_all(buf).map_err(|e| {
        if is_timeout_error(&e) {
            EpmdBlockingError::Timeout {
                stage: TimeoutStage::Write,
            }
        } else {
            EpmdBlockingError::Write { source: e }
        }
    })
}

/// Fill the reply buffer. `stage` accounts for any prefix already read.
///
/// Returns `Closed { BeforeReply }` if EOF or connection reset arrives before
/// any bytes, `Closed { MidReply }` if it arrives after some bytes but before
/// the buffer is filled.
fn read_reply_exact(
    stream: &mut TcpStream,
    mut buf: &mut [u8],
    mut stage: CloseStage,
) -> Result<(), EpmdBlockingError> {
    while !buf.is_empty() {
        match stream.read(buf) {
            Ok(0) => return Err(EpmdBlockingError::Closed { stage }),
            Ok(k) => {
                buf = &mut buf[k..];
                stage = CloseStage::MidReply;
            }
            Err(e) if is_timeout_error(&e) => {
                return Err(EpmdBlockingError::Timeout {
                    stage: TimeoutStage::Read,
                });
            }
            Err(e) if e.kind() == io::ErrorKind::ConnectionReset => {
                return Err(EpmdBlockingError::Closed { stage });
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(source) => return Err(EpmdBlockingError::Read { source }),
        }
    }
    Ok(())
}

/// Read a bounded reply body to EOF. `stage` accounts for a fixed header.
fn read_to_eof(
    stream: &mut impl Read,
    limit: usize,
    mut stage: CloseStage,
) -> Result<Vec<u8>, EpmdBlockingError> {
    let mut buf = Vec::new();
    let mut tmp = [0u8; 4096];
    loop {
        match stream.read(&mut tmp) {
            Ok(0) if stage == CloseStage::BeforeReply => {
                return Err(EpmdBlockingError::Closed { stage });
            }
            Ok(0) => return Ok(buf),
            Ok(k) => {
                append_reply_bytes(&mut buf, &tmp[..k], limit)
                    .map_err(|source| EpmdBlockingError::Read { source })?;
                stage = CloseStage::MidReply;
            }
            Err(e) if is_timeout_error(&e) => {
                return Err(EpmdBlockingError::Timeout {
                    stage: TimeoutStage::Read,
                });
            }
            Err(e) if e.kind() == io::ErrorKind::ConnectionReset => {
                return Err(EpmdBlockingError::Closed { stage });
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(source) => return Err(EpmdBlockingError::Read { source }),
        }
    }
}

/// Return `true` for OS-level timeout errors (`TimedOut` or `WouldBlock`).
fn is_timeout_error(e: &io::Error) -> bool {
    matches!(
        e.kind(),
        io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
    )
}

/// Compute the loopback address for registration, respecting `address_family`.
///
/// Reference: `erl_epmd.erl:428-431` (`Localhost` selection in
/// `do_register_node`). V4 -> 127.0.0.1, V6 -> ::1, Auto -> V4 first.
fn loopback_addr(family: AddressFamily, port: u16) -> SocketAddr {
    match family {
        AddressFamily::V4 => SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port),
        AddressFamily::V6 => SocketAddr::new(IpAddr::V6(Ipv6Addr::LOCALHOST), port),
        // Auto: OTP's default is inet (IPv4); mirror that.
        AddressFamily::Auto => SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port),
    }
}

// ---------------------------------------------------------------------------
// Public entry points
// ---------------------------------------------------------------------------

/// Register a node with the local EPMD daemon and return a live handle.
///
/// Always connects to loopback (`127.0.0.1` for V4/Auto, `::1` for V6)
/// regardless of `options.address`. This matches OTP's `do_register_node`,
/// which unconditionally dials `127.0.0.1` (or `::1` for inet6).
///
/// The returned `EpmdRegistration` keeps the TCP socket open. The daemon
/// unregisters the node when the socket closes; `Drop` triggers that by
/// calling `shutdown(Both)`.
///
/// Returns `EpmdBlockingError::RegistrationRejected` if the daemon refuses
/// the name (typically a duplicate node name).
pub fn register(
    request: &RegisterRequest,
    options: &ConnectOptions,
) -> Result<EpmdRegistration, EpmdBlockingError> {
    let addr = loopback_addr(options.address_family, options.port);

    let mut stream = TcpStream::connect_timeout(&addr, options.connect_timeout).map_err(|e| {
        if is_timeout_error(&e) {
            EpmdBlockingError::Timeout {
                stage: TimeoutStage::Connect,
            }
        } else {
            EpmdBlockingError::Connect { addr, source: e }
        }
    })?;

    apply_timeouts(&stream, options)?;

    let frame = encode_register(request).map_err(|source| EpmdBlockingError::Encode { source })?;
    write_all(&mut stream, &frame)?;

    // Read the fixed-size reply. `decode_register_response` handles both
    // ALIVE2_X_RESP (6 bytes, tag 118) and ALIVE2_RESP (4 bytes, tag 121).
    // Peek at the first byte to determine which variant to expect.
    let mut reply = [0; 6];
    read_reply_exact(&mut stream, &mut reply[..1], CloseStage::BeforeReply)?;
    let len =
        register_reply_len(reply[0]).map_err(|source| EpmdBlockingError::Decode { source })?;
    read_reply_exact(&mut stream, &mut reply[1..len], CloseStage::MidReply)?;
    let resp = decode_register_response(&reply[..len])
        .map_err(|source| EpmdBlockingError::Decode { source })?;

    finish_register(stream, resp, request)
}

/// Complete a register call once the `RegisterResponse` is decoded.
fn finish_register(
    stream: TcpStream,
    resp: RegisterResponse,
    request: &RegisterRequest,
) -> Result<EpmdRegistration, EpmdBlockingError> {
    if !resp.accepted() {
        return Err(EpmdBlockingError::RegistrationRejected {
            raw_result: resp.raw_result,
        });
    }
    Ok(EpmdRegistration {
        socket: Some(stream),
        creation: resp.creation,
        name: request.name.clone(),
        listen_port: request.port,
    })
}

/// Look up a node's distribution port by name.
///
/// Opens a fresh connection to `host`, sends `PORT_PLEASE2_REQ`, reads until
/// EOF (the daemon closes after replying), and decodes the response.
/// Replies larger than the maximum PORT2 wire extent fail with an
/// `InvalidData` read error.
///
/// DNS resolution is bounded by `connect_timeout` (see [`ConnectOptions`]).
pub fn port_please(
    name: &str,
    host: &str,
    options: &ConnectOptions,
) -> Result<PortResponse, EpmdBlockingError> {
    let addrs = resolve(host, options)?;
    let mut stream = connect_first(&addrs, options)?;
    apply_timeouts(&stream, options)?;

    let frame = encode_port_please(name).map_err(|source| EpmdBlockingError::Encode { source })?;
    write_all(&mut stream, &frame)?;

    let reply = read_to_eof(&mut stream, MAX_PORT_REPLY, CloseStage::BeforeReply)?;
    decode_port_response(&reply).map_err(|source| EpmdBlockingError::Decode { source })
}

/// List all nodes registered with the EPMD daemon at `host`.
///
/// Opens a fresh connection, sends `NAMES_REQ`, reads until EOF, and
/// decodes the response. A body larger than 2 MiB fails with an
/// `InvalidData` read error.
///
/// DNS resolution is bounded by `connect_timeout` (see [`ConnectOptions`]).
pub fn names(host: &str, options: &ConnectOptions) -> Result<NamesResponse, EpmdBlockingError> {
    let addrs = resolve(host, options)?;
    let mut stream = connect_first(&addrs, options)?;
    apply_timeouts(&stream, options)?;

    let frame = encode_names();
    write_all(&mut stream, &frame)?;

    // Read only the 4-byte EPMD port header first and cross-check it against
    // the port we actually connected to. OTP does the same in
    // erl_epmd.erl:660-671 (get_epmd_port() comparison) and closes the socket
    // immediately on mismatch, never reading the body. Matching that shape
    // avoids draining a potentially large body from a wrong-instance reply.
    let mut header = [0; 4];
    read_reply_exact(&mut stream, &mut header, CloseStage::BeforeReply)?;
    let epmd_port = u32::from_be_bytes(header);
    if epmd_port != u32::from(options.port) {
        // Drop the stream: closes the socket without reading the body.
        drop(stream);
        return Err(EpmdBlockingError::EpmdPortMismatch {
            got: epmd_port,
            expected: options.port,
        });
    }

    let body = read_to_eof(&mut stream, MAX_NAMES_BODY, CloseStage::MidReply)?;
    decode_names_body(epmd_port, &body).map_err(|source| EpmdBlockingError::Decode { source })
}

/// Send a `KILL_REQ` to the EPMD daemon at `host`.
///
/// Opens a fresh connection, writes the kill request, reads exactly 2 bytes,
/// and decodes the response. The daemon replies `b"OK"` when it accepts the
/// kill (no nodes registered) or `b"NO"` otherwise.
///
/// DNS resolution is bounded by `connect_timeout` (see [`ConnectOptions`]).
pub fn kill(host: &str, options: &ConnectOptions) -> Result<KillResponse, EpmdBlockingError> {
    let addrs = resolve(host, options)?;
    let mut stream = connect_first(&addrs, options)?;
    apply_timeouts(&stream, options)?;

    let frame = encode_kill();
    write_all(&mut stream, &frame)?;

    let mut reply = [0; 2];
    read_reply_exact(&mut stream, &mut reply, CloseStage::BeforeReply)?;
    decode_kill_response(&reply).map_err(|source| EpmdBlockingError::Decode { source })
}

#[cfg(test)]
mod reply_tests {
    use super::*;

    #[test]
    fn eof_reply_enforces_extent_and_distinguishes_reset() {
        struct Reset;
        impl Read for Reset {
            fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
                Err(io::ErrorKind::ConnectionReset.into())
            }
        }

        for prefix in [b"".as_slice(), b"name x at port 123\n"] {
            let mut complete = prefix;
            assert_eq!(
                read_to_eof(&mut complete, MAX_NAMES_BODY, CloseStage::MidReply).unwrap(),
                prefix,
            );
            let mut stream = prefix.chain(Reset);
            assert!(matches!(
                read_to_eof(&mut stream, MAX_NAMES_BODY, CloseStage::MidReply),
                Err(EpmdBlockingError::Closed {
                    stage: CloseStage::MidReply
                })
            ));
        }

        let mut stream = io::repeat(0).take(MAX_PORT_REPLY as u64);
        let reply = read_to_eof(&mut stream, MAX_PORT_REPLY, CloseStage::BeforeReply).unwrap();
        assert_eq!(reply.len(), MAX_PORT_REPLY);
        let mut stream = io::repeat(0).take(MAX_PORT_REPLY as u64 + 1);
        assert!(matches!(
            read_to_eof(&mut stream, MAX_PORT_REPLY, CloseStage::BeforeReply),
            Err(EpmdBlockingError::Read { source }) if source.kind() == io::ErrorKind::InvalidData
        ));
    }
}

#[cfg(test)]
mod resolve_tests {
    use super::*;
    use std::net::{IpAddr, Ipv4Addr};

    #[test]
    fn ip_override_skips_dns() {
        // address = Some(ip) bypasses resolution entirely.
        let opts = ConnectOptions {
            address: Some(IpAddr::V4(Ipv4Addr::LOCALHOST)),
            ..ConnectOptions::default()
        };
        let addrs = resolve("ignored.invalid", &opts).expect("ip override resolves");
        assert_eq!(
            addrs,
            vec![SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), opts.port)]
        );
    }

    #[test]
    fn localhost_resolves_through_bounded_worker() {
        // The worker-thread path (no IP override) still resolves a normal
        // host within the generous default timeout -- a regression guard for
        // the bounded-DNS change.
        let opts = ConnectOptions::default();
        let addrs = resolve("localhost", &opts).expect("localhost resolves");
        assert!(
            addrs.iter().any(|a| a.ip().is_loopback()),
            "expected a loopback address, got {addrs:?}"
        );
    }

    #[test]
    fn one_ns_dns_budget_yields_timeout_or_resolver_error() {
        // With a 1 ns budget the bounded worker path accepts exactly two
        // outcomes: `Timeout { Resolve }` when the worker outlives the
        // budget, or `Resolve(err)` when the OS resolver answers with an
        // error sooner (e.g. NXDOMAIN for `.invalid`). Either way the call
        // never blocks past the deadline; an `Ok` would mean a real lookup
        // completed in 1 ns, which cannot happen. (Loopback names in
        // /etc/hosts can succeed too fast to test the bound; use a name
        // that requires the resolver.)
        let opts = ConnectOptions {
            connect_timeout: Duration::from_nanos(1),
            ..ConnectOptions::default()
        };
        match resolve("a-host-that-requires-the-resolver.invalid", &opts) {
            Err(EpmdBlockingError::Timeout {
                stage: TimeoutStage::Resolve,
            }) => {}
            Err(EpmdBlockingError::Resolve { .. }) => {}
            other => panic!("expected Timeout {{ Resolve }} or Resolve error, got {other:?}"),
        }
    }

    #[test]
    fn resolver_thread_cap_rejects_at_limit() {
        // When RESOLVER_THREADS is already at the cap, resolve() must return
        // Timeout { Resolve } immediately without spawning a new thread. We
        // test this by driving the counter to the cap directly -- no need to
        // actually exhaust OS threads or do real DNS. The test restores the
        // counter on exit so parallel tests are unaffected.
        //
        // NOTE: this test manipulates a process-global atomic. It is
        // structurally correct (the read-modify loop in resolve() is
        // sequentially consistent), but running it under heavy parallelism
        // alongside other resolve tests may observe interference on the
        // counter. `cargo test` serialises tests within a module by default;
        // the effect is bounded and the counter is restored.
        let opts = ConnectOptions {
            connect_timeout: Duration::from_millis(50),
            ..ConnectOptions::default()
        };

        // Pin the counter at the cap.
        RESOLVER_THREADS.store(RESOLVER_THREAD_CAP, Ordering::SeqCst);

        let result = resolve("a-host-that-requires-the-resolver.invalid", &opts);

        // Restore immediately so other tests are not affected.
        RESOLVER_THREADS.store(0, Ordering::SeqCst);

        match result {
            Err(EpmdBlockingError::Timeout {
                stage: TimeoutStage::Resolve,
            }) => {}
            other => panic!("expected Timeout {{ Resolve }} when cap is saturated, got {other:?}"),
        }
    }
}
