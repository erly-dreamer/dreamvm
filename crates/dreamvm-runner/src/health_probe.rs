//! HTTP health probe server: `/healthz` (liveness) + `/readyz` (readiness).
//!
//! Spawned as a tokio task by the daemon when `[health] enabled = true` (or
//! `DREAMVM_HEALTH_BIND` is set). Uses a hand-rolled HTTP/1.1 request parser
//! and response writer on top of a tokio `TcpListener` -- two routes, no
//! need to pull in hyper or axum.
//!
//! # Endpoints
//!
//! - `GET /healthz` -> 200 OK + body `"ok"`. Liveness: the daemon is up and
//!   the listener is bound. Always 200 while the probe task is running.
//!
//! - `GET /readyz`  -> 200 OK + body `"ok"` when the VM is ready; 503
//!   Service Unavailable + body `"not ready"` when it is not. Readiness is
//!   signalled by the daemon calling [`ReadyFlag::set_ready`] after all
//!   `start_apps` have been started (or after boot completes when no
//!   `start_apps` are configured), and cleared with [`ReadyFlag::set_not_ready`]
//!   when explicit daemon shutdown begins. The probe stays at 503 before boot
//!   completes and again during shutdown.
//!
//! # Design
//!
//! The server reads just enough of the request to identify the method and
//! path. It does not parse headers, query strings, or request bodies -- this
//! is a k8s probe target, not a general HTTP server. A request that does not
//! fit the two-route model gets a 404. The parser is intentionally minimal:
//! it reads up to 4 KiB once, finds the first line, splits on spaces, and
//! matches the exact path. A connection that closes or errors before a
//! readable first line arrives is dropped without a response; anything
//! readable is answered (invalid UTF-8 simply fails the route match and gets
//! a 404). Each accepted connection is handled on its own task so a slow probe
//! (e.g. a stuck curl) does not block the listener loop. The listener owns
//! those tasks: at most [`MAX_CONNECTIONS`] run at once (further clients wait
//! in the kernel backlog), a client that sends nothing is dropped after
//! [`REQUEST_READ_TIMEOUT`], and cancelling the listener aborts every task
//! still running.
//!
//! # Readiness contract
//!
//! The daemon calls [`ReadyFlag::set_ready`] once boot completes and
//! [`ReadyFlag::set_not_ready`] when shutdown starts. The flag is a
//! `std::sync::Arc<AtomicBool>` so it crosses async task boundaries without
//! requiring a lock.

use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use dreamvm_alloc::AccountingContext;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinSet;

use crate::accounted_future::AccountedFuture;

// ---------------------------------------------------------------------------
// ReadyFlag
// ---------------------------------------------------------------------------

/// A readiness flag shared between the daemon and the probe server.
///
/// The daemon calls [`ReadyFlag::set_ready`] once all applications have
/// started, and [`ReadyFlag::set_not_ready`] when explicit shutdown begins.
/// The probe server polls [`ReadyFlag::is_ready`] on each incoming request.
#[derive(Clone)]
pub struct ReadyFlag(Arc<AtomicBool>);

impl ReadyFlag {
    /// Create a new flag in the "not ready" state.
    pub fn new() -> Self {
        Self(Arc::new(AtomicBool::new(false)))
    }

    /// Mark the VM as ready. Subsequent `/readyz` requests will return 200.
    ///
    /// Idempotent: calling more than once is safe (the flag is already set).
    pub fn set_ready(&self) {
        self.0.store(true, Ordering::Release);
    }

    /// Mark the VM as not ready (for example during shutdown). Subsequent
    /// `/readyz` requests will return 503.
    pub fn set_not_ready(&self) {
        self.0.store(false, Ordering::Release);
    }

    /// Returns `true` when the VM has been marked ready.
    pub fn is_ready(&self) -> bool {
        self.0.load(Ordering::Acquire)
    }
}

impl Default for ReadyFlag {
    fn default() -> Self {
        Self::new()
    }
}

// ---------------------------------------------------------------------------
// Probe server
// ---------------------------------------------------------------------------

/// Connections served at once. A probe target needs a handful; the cap keeps a
/// flood of idle clients from growing the task set without bound.
const MAX_CONNECTIONS: usize = 64;

/// How long a connected client may take to send its request line.
const REQUEST_READ_TIMEOUT: Duration = Duration::from_secs(5);

/// Bind the health probe listener and serve requests until the task is
/// cancelled (the tokio runtime shuts down).
///
/// Spawns this function as a background task via `tokio::spawn`. The listener
/// runs independently of the main daemon loop; it does not block or interfere
/// with BEAM scheduling.
///
/// # Errors
///
/// Returns an error if `bind_addr` cannot be bound. The daemon logs the error
/// and continues without a health probe (non-fatal: the probe is a management
/// aid, not a correctness constraint).
pub async fn serve(
    bind_addr: SocketAddr,
    ready: ReadyFlag,
    context: Option<AccountingContext>,
) -> std::io::Result<()> {
    let listener = TcpListener::bind(bind_addr).await?;
    serve_on(listener, ready, context, MAX_CONNECTIONS, None).await
}

/// Serve the health probe on an already-bound listener until the task is
/// cancelled. Split from [`serve`] so tests can drive the production accept
/// loop on an ephemeral port they control.
///
/// `on_accept` receives one message for every connection the loop takes, so a
/// test can wait for the server side of a connection instead of guessing how
/// long it takes.
async fn serve_on(
    listener: TcpListener,
    ready: ReadyFlag,
    context: Option<AccountingContext>,
    max_connections: usize,
    on_accept: Option<tokio::sync::mpsc::UnboundedSender<()>>,
) -> std::io::Result<()> {
    let bound = listener.local_addr()?;
    tracing::info!(
        bind = %bound,
        "health probe listening (GET /healthz, GET /readyz)"
    );
    // Dropping the set, when this future is cancelled, aborts every handler.
    let mut connections = JoinSet::new();
    loop {
        tokio::select! {
            accepted = listener.accept(), if connections.len() < max_connections => match accepted {
                Ok((stream, _peer)) => {
                    let ready = ready.clone();
                    connections.spawn(AccountedFuture::new(
                        handle_connection(stream, ready),
                        context.clone(),
                    ));
                    if let Some(on_accept) = &on_accept {
                        let _ = on_accept.send(());
                    }
                }
                Err(e) => {
                    // Accept errors on a live listener (e.g. EMFILE) are logged
                    // and continued; the listener stays open.
                    tracing::warn!(err = %e, "health probe: accept error");
                }
            },
            // Reap finished handlers so their slots free up.
            Some(_) = connections.join_next() => {}
        }
    }
}

/// Handle a single probe connection: read the request line, route, and reply.
///
/// The read budget is 4 KiB -- more than enough for any probe request line
/// (e.g. `GET /readyz HTTP/1.1\r\nHost: ...\r\n\r\n` is under 100 bytes).
/// We only care about the first line (method + path); headers are ignored.
async fn handle_connection(mut stream: TcpStream, ready: ReadyFlag) {
    // One read of up to 4 KiB. Whatever arrives is the request head: the
    // request line ends at the first `\n` when one is present, and a read
    // that stops short of a newline (e.g. `GET /hea`) still parses as far as
    // it got.
    let mut buf = [0u8; 4096];
    let n = match tokio::time::timeout(REQUEST_READ_TIMEOUT, stream.read(&mut buf)).await {
        Ok(Ok(n)) if n > 0 => n,
        // Zero-byte read, read error, or a client that never sent a request.
        _ => return,
    };
    let raw = &buf[..n];

    // Parse the first line: "METHOD PATH HTTP/x.y\r\n" or "METHOD PATH HTTP/x.y\n"
    let first_line_end = raw.iter().position(|&b| b == b'\n').unwrap_or(n);
    let first_line = std::str::from_utf8(&raw[..first_line_end])
        .unwrap_or("")
        .trim_end_matches(['\r', '\n']);

    let mut parts = first_line.splitn(3, ' ');
    let method = parts.next().unwrap_or("");
    let path = parts.next().unwrap_or("");

    let response = if method == "GET" {
        match path {
            "/healthz" => {
                // Liveness: the listener is bound -> the daemon is alive.
                http_200("ok")
            }
            "/readyz" => {
                if ready.is_ready() {
                    http_200("ok")
                } else {
                    http_503("not ready")
                }
            }
            _ => http_404(),
        }
    } else {
        http_404()
    };

    // Best-effort write; ignore errors (the probe client may have gone away).
    let _ = stream.write_all(response.as_bytes()).await;
}

fn http_200(body: &str) -> String {
    format!(
        "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        body.len(),
        body
    )
}

fn http_503(body: &str) -> String {
    format!(
        "HTTP/1.1 503 Service Unavailable\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        body.len(),
        body
    )
}

fn http_404() -> String {
    let body = "not found";
    format!(
        "HTTP/1.1 404 Not Found\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        body.len(),
        body
    )
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::SocketAddr;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpStream;

    /// Bind the probe on an ephemeral port, return the actual bound address
    /// and the ready flag. Drives the production accept loop via
    /// [`serve_on`], so the tests exercise the listener path they assert on.
    async fn start_probe() -> (SocketAddr, ReadyFlag) {
        let ready = ReadyFlag::new();
        let ready_clone = ready.clone();
        // Bind on port 0: OS picks an ephemeral port.
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("local_addr");

        tokio::spawn(serve_on(listener, ready_clone, None, MAX_CONNECTIONS, None));

        (addr, ready)
    }

    /// One probe exchange, bounded so a stalled leg fails this test with a
    /// name instead of hanging until the test-runner cap.
    async fn get(addr: SocketAddr, path: &str) -> (u16, String) {
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            let mut stream = TcpStream::connect(addr).await.expect("connect");
            let request = format!("GET {} HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n", path);
            stream
                .write_all(request.as_bytes())
                .await
                .expect("write request");
            stream.shutdown().await.ok();

            let mut response = String::new();
            stream
                .read_to_string(&mut response)
                .await
                .expect("read response");

            // Parse the status code from the first line.
            let status: u16 = response
                .lines()
                .next()
                .and_then(|l| l.split_whitespace().nth(1))
                .and_then(|s| s.parse().ok())
                .unwrap_or(0);
            (status, response)
        })
        .await
        .expect("probe exchange timed out")
    }

    #[tokio::test]
    async fn healthz_returns_200_while_probe_is_up() {
        // /healthz is always 200 as long as the listener is running.
        let (addr, _ready) = start_probe().await;
        let (status, _) = get(addr, "/healthz").await;
        assert_eq!(status, 200, "/healthz must return 200 while probe is up");
    }

    #[tokio::test]
    async fn readyz_returns_503_before_set_ready() {
        // Before set_ready() is called, /readyz returns 503.
        let (addr, _ready) = start_probe().await;
        let (status, body) = get(addr, "/readyz").await;
        assert_eq!(status, 503, "/readyz must return 503 before set_ready");
        assert!(body.contains("not ready"), "body must contain 'not ready'");
    }

    #[tokio::test]
    async fn readyz_returns_200_after_set_ready() {
        // After set_ready() is called, /readyz returns 200.
        let (addr, ready) = start_probe().await;
        ready.set_ready();
        let (status, body) = get(addr, "/readyz").await;
        assert_eq!(status, 200, "/readyz must return 200 after set_ready");
        assert!(body.contains("ok"), "body must contain 'ok'");
    }

    #[tokio::test]
    async fn unknown_path_returns_404() {
        let (addr, _ready) = start_probe().await;
        let (status, _) = get(addr, "/nosuchroute").await;
        assert_eq!(status, 404, "unknown path must return 404");
    }

    #[tokio::test]
    async fn ready_flag_is_false_by_default() {
        let flag = ReadyFlag::new();
        assert!(!flag.is_ready());
    }

    #[tokio::test]
    async fn ready_flag_set_ready_is_idempotent() {
        let flag = ReadyFlag::new();
        flag.set_ready();
        flag.set_ready(); // second call must not panic or toggle back
        assert!(flag.is_ready());
    }

    #[tokio::test]
    async fn ready_flag_clone_shares_state() {
        let flag = ReadyFlag::new();
        let clone = flag.clone();
        assert!(!clone.is_ready());
        flag.set_ready();
        assert!(clone.is_ready(), "cloned flag must see the state change");
        flag.set_not_ready();
        assert!(!clone.is_ready(), "cloned flag must observe clearing");
    }

    #[tokio::test]
    async fn readyz_returns_503_after_set_not_ready() {
        let (addr, ready) = start_probe().await;
        ready.set_ready();
        let (status, _) = get(addr, "/readyz").await;
        assert_eq!(status, 200);

        ready.set_not_ready();
        let (status, body) = get(addr, "/readyz").await;
        assert_eq!(status, 503, "/readyz must return 503 once cleared");
        assert!(body.contains("not ready"));
    }

    /// A bound listener handed to `serve_on` with a small connection cap. The
    /// receiver yields once for each connection the server has accepted.
    async fn start_capped_probe(
        max: usize,
    ) -> (
        SocketAddr,
        tokio::task::JoinHandle<()>,
        tokio::sync::mpsc::UnboundedReceiver<()>,
    ) {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("local_addr");
        let (accepted, accepts) = tokio::sync::mpsc::unbounded_channel();
        let server = tokio::spawn(async move {
            let _ = serve_on(listener, ReadyFlag::new(), None, max, Some(accepted)).await;
        });
        (addr, server, accepts)
    }

    /// Wait until the server has accepted one more connection.
    async fn accepted_one(accepts: &mut tokio::sync::mpsc::UnboundedReceiver<()>) {
        tokio::time::timeout(Duration::from_secs(5), accepts.recv())
            .await
            .expect("the server never accepted the connection")
            .expect("the server ended");
    }

    #[tokio::test]
    async fn connections_beyond_the_cap_wait_until_a_slot_frees() {
        let (addr, _server, mut accepts) = start_capped_probe(2).await;
        // Two idle clients hold both slots.
        let idle_a = TcpStream::connect(addr).await.expect("connect");
        let _idle_b = TcpStream::connect(addr).await.expect("connect");
        // The third arrives only once the listener has taken both.
        accepted_one(&mut accepts).await;
        accepted_one(&mut accepts).await;

        let mut third = TcpStream::connect(addr).await.expect("connect");
        third
            .write_all(b"GET /healthz HTTP/1.1\r\n\r\n")
            .await
            .expect("write request");
        let mut reply = Vec::new();
        let early =
            tokio::time::timeout(Duration::from_millis(300), third.read_to_end(&mut reply)).await;
        assert!(early.is_err(), "a request over the cap was served early");

        // A slot frees when an idle client leaves.
        drop(idle_a);
        tokio::time::timeout(Duration::from_secs(5), third.read_to_end(&mut reply))
            .await
            .expect("the queued request is served once a slot frees")
            .expect("read response");
        assert!(reply.starts_with(b"HTTP/1.1 200 OK"));
    }

    #[tokio::test]
    async fn cancelling_the_listener_ends_its_open_connections() {
        let (addr, server, mut accepts) = start_capped_probe(4).await;
        let mut idle = TcpStream::connect(addr).await.expect("connect");
        accepted_one(&mut accepts).await;

        server.abort();
        let _ = server.await;

        let mut sink = Vec::new();
        // Well under REQUEST_READ_TIMEOUT: only the abort can have closed it.
        let closed = tokio::time::timeout(Duration::from_secs(2), idle.read_to_end(&mut sink))
            .await
            .expect("the handler outlived its cancelled listener");
        assert!(matches!(closed, Ok(0)), "{closed:?}");
    }
}
