//! HTTP health probe server: `/healthz` (liveness) + `/readyz` (readiness).
//!
//! Spawned as a tokio task by the daemon when `[health] enabled = true` (or
//! `DREAM_HEALTH_BIND` is set). Uses a hand-rolled HTTP/1.1 request parser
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
//!   `start_apps` are configured). The probe stays at 503 until that call.
//!
//! # Design
//!
//! The server reads just enough of the request to identify the method and
//! path. It does not parse headers, query strings, or request bodies -- this
//! is a k8s probe target, not a general HTTP server. A request that does not
//! fit the two-route model gets a 404. The parser is intentionally minimal:
//! it reads up to 4 KiB, finds the first line, splits on space, and checks
//! the path prefix. Malformed requests are silently dropped (the connection
//! is closed without a response). Each accepted connection is handled on a
//! dedicated `tokio::spawn` task so a slow probe (e.g. a stuck curl) does not
//! block the listener loop.
//!
//! # Readiness contract
//!
//! The daemon calls [`ReadyFlag::set_ready`] once. The flag is a
//! `std::sync::Arc<AtomicBool>` so it crosses async task boundaries without
//! requiring a lock.

use std::future::Future;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::task::{Context, Poll};

use dreamvm_alloc::AccountingContext;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

/// Keep an original VM scope through future polling and cancellation.
///
/// The scope ends before a pending poll returns. A standalone probe retains
/// no VM allocation owner.
pub(crate) struct AccountedFuture<F> {
    future: Option<Pin<Box<F>>>,
    context: Option<AccountingContext>,
}

impl<F> AccountedFuture<F> {
    pub(crate) fn new(future: F, context: Option<AccountingContext>) -> Self {
        let future = match context.as_ref() {
            Some(context) => context.with_scope(|| Box::pin(future)),
            None => Box::pin(future),
        };
        Self {
            future: Some(future),
            context,
        }
    }
}

impl<F: Future> Future for AccountedFuture<F> {
    type Output = F::Output;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let this = self.get_mut();
        let _scope = this.context.as_ref().map(AccountingContext::enter);
        this.future
            .as_mut()
            .expect("an accounted future remains until retirement")
            .as_mut()
            .poll(cx)
    }
}

impl<F> Drop for AccountedFuture<F> {
    fn drop(&mut self) {
        let _scope = self.context.as_ref().map(AccountingContext::enter);
        drop(self.future.take());
    }
}

// ---------------------------------------------------------------------------
// ReadyFlag
// ---------------------------------------------------------------------------

/// A one-shot readiness flag shared between the daemon and the probe server.
///
/// The daemon calls [`ReadyFlag::set_ready`] once, after all applications
/// have started. The probe server polls [`ReadyFlag::is_ready`] on each
/// incoming request.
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
    let bound = listener.local_addr().unwrap_or(bind_addr);
    tracing::info!(
        bind = %bound,
        "health probe listening (GET /healthz, GET /readyz)"
    );
    loop {
        match listener.accept().await {
            Ok((stream, _peer)) => {
                let ready = ready.clone();
                tokio::spawn(AccountedFuture::new(
                    handle_connection(stream, ready),
                    context.clone(),
                ));
            }
            Err(e) => {
                // Accept errors on a live listener (e.g. EMFILE) are logged
                // and continued; the listener stays open.
                tracing::warn!(err = %e, "health probe: accept error");
            }
        }
    }
}

/// Handle a single probe connection: read the request line, route, and reply.
///
/// The read budget is 4 KiB -- more than enough for any probe request line
/// (e.g. `GET /readyz HTTP/1.1\r\nHost: ...\r\n\r\n` is under 100 bytes).
/// We only care about the first line (method + path); headers are ignored.
async fn handle_connection(mut stream: TcpStream, ready: ReadyFlag) {
    // Read up to 4 KiB; stop early once we see \n (end of the request line).
    let mut buf = [0u8; 4096];
    let n = match stream.read(&mut buf).await {
        Ok(n) if n > 0 => n,
        _ => return, // connection closed or error; drop silently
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

    #[test]
    fn accounted_future_restores_ambient_scope_after_pending_and_drop() {
        use dreamvm_alloc::{AllocationCategory, VmAccounting, capture_context};
        use std::sync::Mutex;
        use std::task::{Wake, Waker};

        struct NoopWake;
        impl Wake for NoopWake {
            fn wake(self: Arc<Self>) {}
        }

        struct ScopeProbe(Arc<Mutex<Vec<Option<AllocationCategory>>>>);
        impl Future for ScopeProbe {
            type Output = ();

            fn poll(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<()> {
                self.0
                    .lock()
                    .expect("scope observations")
                    .push(capture_context().map(|context| context.category()));
                Poll::Pending
            }
        }
        impl Drop for ScopeProbe {
            fn drop(&mut self) {
                self.0
                    .lock()
                    .expect("scope observations")
                    .push(capture_context().map(|context| context.category()));
            }
        }

        let owner = VmAccounting::new();
        let selected = owner.context(AllocationCategory::System);
        let ambient = owner.context(AllocationCategory::Processes);
        let _ambient = ambient.enter();
        let waker = Waker::from(Arc::new(NoopWake));
        let mut cx = Context::from_waker(&waker);

        let selected_observations = Arc::new(Mutex::new(Vec::new()));
        let mut selected_future = AccountedFuture::new(
            ScopeProbe(Arc::clone(&selected_observations)),
            Some(selected),
        );
        assert!(Pin::new(&mut selected_future).poll(&mut cx).is_pending());
        assert_eq!(
            capture_context().map(|context| context.category()),
            Some(AllocationCategory::Processes)
        );
        drop(selected_future);
        assert_eq!(
            capture_context().map(|context| context.category()),
            Some(AllocationCategory::Processes)
        );
        assert_eq!(
            *selected_observations.lock().expect("scope observations"),
            vec![
                Some(AllocationCategory::System),
                Some(AllocationCategory::System)
            ]
        );

        let ambient_observations = Arc::new(Mutex::new(Vec::new()));
        let mut standalone_future =
            AccountedFuture::new(ScopeProbe(Arc::clone(&ambient_observations)), None);
        assert!(Pin::new(&mut standalone_future).poll(&mut cx).is_pending());
        drop(standalone_future);
        assert_eq!(
            *ambient_observations.lock().expect("scope observations"),
            vec![
                Some(AllocationCategory::Processes),
                Some(AllocationCategory::Processes)
            ]
        );
    }

    /// Bind the probe on an ephemeral port, return the actual bound address
    /// and the ready flag.
    async fn start_probe() -> (SocketAddr, ReadyFlag) {
        let ready = ReadyFlag::new();
        let ready_clone = ready.clone();
        // Bind on port 0: OS picks an ephemeral port.
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("local_addr");

        // Spawn the serve loop but drive it from the already-bound listener
        // so the test controls the port.
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let r = ready_clone.clone();
                tokio::spawn(handle_connection(stream, r));
            }
        });

        (addr, ready)
    }

    async fn get(addr: SocketAddr, path: &str) -> (u16, String) {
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
    }
}
