//! HTTP/2-over-TLS acceptance test.
//!
//! Proves the ALPN -> HTTP/2 path end to end against the acceptance Phoenix
//! app served by Bandit on a single dist-less DREAM daemon:
//!
//! 1. **Server ALPN selection (`negotiated_alpn`).** A rustls client offers
//!    `["h2", "http/1.1"]`; DREAM's `ssl:listen` (fed
//!    `{alpn_preferred_protocols, [<<"h2">>, <<"http/1.1">>]}` by Bandit)
//!    selects `h2` and the client sees it on the established connection. This
//!    is the direct proof that DREAM's server-side ALPN negotiates HTTP/2.
//!
//! 2. **Real HTTP/2 request via `curl --http2` (external client).** curl
//!    (built against nghttp2) connects over TLS, negotiates `h2` via ALPN,
//!    and issues a real HTTP/2 `GET /`. The response is the Phoenix LiveView
//!    static render -- HTTP 200 with the `id="counter"` mount marker -- the
//!    same body the HTTP/1.1 path returns. This exercises Bandit's
//!    `Bandit.HTTP2.Handler` (HPACK + framing) under DREAM, end to end with a
//!    real third-party HTTP/2 client, not a hand-rolled framer.
//!
//! ## Why this is the HTTP/2 differential
//!
//! Bandit's `InitialHandler.alpn_protocol/1` dispatches on
//! `ThousandIsland.Socket.negotiated_protocol/1` (-> `ssl:negotiated_protocol/1`)
//! to choose `Bandit.HTTP2.Handler` vs `Bandit.HTTP1.Handler`. If DREAM's
//! `ssl:listen` did not honour `alpn_preferred_protocols`, or
//! `ssl:negotiated_protocol/1` returned the wrong shape, Bandit would fall
//! back to HTTP/1.1 (or fail the connection). Getting a real HTTP/2 200 here
//! means the whole chain works the same as C BEAM.
//!
//! On C BEAM (OTP 29.0.1) the identical app produces an HTTP/2 200 for the
//! same request; this test asserts DREAM matches.
//!
//! ## Gating
//!
//! Gated behind `#![cfg(acceptance)]` (same as `channels.rs` / `cluster.rs`).
//! Run via `RUSTFLAGS="--cfg acceptance" cargo test -p dreamvm-acceptance
//! --test http2`. Self-skips (green) when the OTP toolchain / ebins / release
//! binary / `curl` are absent.
#![cfg(acceptance)]

use std::process::Command;
use std::time::Duration;

mod harness;

use dreamvm_acceptance::prerequisite::unavailable;
use harness::start_single_daemon_no_dist_with_acceptance_app;

/// HTTP/2-over-TLS: ALPN negotiates `h2`, then a real `curl --http2` request
/// returns the Phoenix LiveView render with HTTP 200.
#[test]
fn http2_alpn_negotiate_and_get() {
    let Some(single) = start_single_daemon_no_dist_with_acceptance_app() else {
        return;
    };

    // curl is the external HTTP/2 client. Direct cargo runs may skip when it is
    // absent; `just acceptance` treats the same condition as a failure.
    if !curl_supports_http2() {
        unavailable("`curl` with HTTP/2 support is not available on PATH");
        return;
    }

    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .unwrap();

    let (cert, key) = single.https_cert();
    let ca_pem = single.pki.ca_pem.clone();
    let cert = cert.to_path_buf();
    let key = key.to_path_buf();
    let port = single
        .daemon
        .endpoint_port
        .expect("no-dist daemon allocates an endpoint port");

    // ------------------------------------------------------------------
    // Leg 1: ALPN negotiation. Offer h2 + http/1.1; the server must select
    // h2. This is the direct proof of DREAM's server-side ALPN.
    // ------------------------------------------------------------------
    rt.block_on(async {
        // Settle: let the Phoenix supervision tree finish starting.
        tokio::time::sleep(Duration::from_secs(8)).await;

        let alpn = harness::tls_client::negotiated_alpn(
            port,
            &[b"h2", b"http/1.1"],
            &ca_pem,
            &cert,
            &key,
        )
        .await
        .unwrap_or_else(|e| {
            panic!(
                "http2: ALPN negotiation against the HTTPS endpoint on port {port} failed: {e}\n\
                 \n\
                 Likely gap: DREAM's `ssl:listen` did not accept / honour\n\
                 `{{alpn_preferred_protocols, [<<\"h2\">>, ...]}}`, or the TLS\n\
                 handshake failed. See `dreamvm-bif-ssl/src/tls.rs`."
            )
        });

        assert_eq!(
            alpn.as_deref(),
            Some(b"h2".as_slice()),
            "http2: server must select ALPN protocol \"h2\" when the client offers \
             [h2, http/1.1]; got {alpn:?}. If this is Some(\"http/1.1\") the server \
             advertised an empty / http-1.1-only ALPN list (Bandit sets \
             [\"h2\", \"http/1.1\"] when http_2 is enabled -- check that DREAM's \
             ssl:listen forwarded alpn_preferred_protocols)."
        );
        eprintln!("http2: ALPN negotiated h2 (server-side selection OK)");
    });

    // ------------------------------------------------------------------
    // Leg 2: real HTTP/2 request via curl --http2 (external client).
    // Force HTTP/2 (`--http2-prior-knowledge` is NOT used -- we want ALPN
    // upgrade over TLS, the real Phoenix/Bandit path). `--http2` requests
    // h2 via ALPN and refuses to silently downgrade for our assertion: we
    // check the negotiated protocol in the verbose output AND the body.
    // ------------------------------------------------------------------
    let out = Command::new("curl")
        .arg("--http2")
        .arg("--silent")
        .arg("--show-error")
        // Print the HTTP version + status as the first output line, then the body.
        .arg("--write-out")
        .arg("DREAM_HTTP_VERSION=%{http_version} DREAM_HTTP_CODE=%{response_code}\n")
        .arg("--cacert")
        .arg(&ca_pem)
        // The endpoint is verify_none server-side, so no client cert is needed,
        // but the SNI/host must be "localhost" to match the leaf SAN.
        .arg("--resolve")
        .arg(format!("localhost:{port}:127.0.0.1"))
        .arg(format!("https://localhost:{port}/"))
        .output()
        .expect("spawn curl");

    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);

    let http2_ok = out.status.success()
        && stdout.contains("DREAM_HTTP_VERSION=2")
        && stdout.contains("DREAM_HTTP_CODE=200")
        && stdout.contains("id=\"counter\"");

    assert!(
        http2_ok,
        "curl did not receive the expected HTTP/2 LiveView response\n\
         status: {}\n\
         stdout: {}\n\
         stderr: {}",
        out.status,
        stdout.trim(),
        stderr.trim()
    );
    eprintln!("http2: curl --http2 GET / -> HTTP/2 200 with LiveView render (end-to-end OK)");
}

/// Whether a `curl` on PATH advertises HTTP/2 (nghttp2) in `curl --version`.
fn curl_supports_http2() -> bool {
    let Ok(out) = Command::new("curl").arg("--version").output() else {
        return false;
    };
    if !out.status.success() {
        return false;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    // The "Features:" line lists HTTP2 when nghttp2 is linked; nghttp2 also
    // shows in the first line's library list.
    text.contains("HTTP2") || text.contains("nghttp2")
}
