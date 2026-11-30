//! Phoenix LiveView wire-protocol acceptance test.
//!
//! `channels.rs` proves the bandit WS-upgrade + `Phoenix.Channel` join/ping
//! path. `phase6_3_liveview_mount.rs` proves the LiveView *dead render* (an
//! HTTPS GET of `/` returns the mounted markup). This test closes the gap
//! between them: the LiveView **live socket** wire protocol -- the WebSocket
//! session that a real browser opens after the dead render.
//!
//! ## What is proven
//!
//! Against a single dist-less daemon serving the acceptance Phoenix app:
//!
//! 1. GET `/` returns the LiveView dead render, from which the client scrapes
//!    the container `id`, the signed `data-phx-session`, and the
//!    `data-phx-static` tokens (exactly as the LiveView JS client does).
//! 2. The WebSocket upgrade to `/live/websocket?vsn=2.0.0` returns HTTP 101 --
//!    the LiveView socket (distinct from the `/socket` UserSocket) accepts the
//!    upgrade.
//! 3. A `phx_join` on topic `lv:<id>` carrying the scraped session/static
//!    tokens returns a `phx_reply` with `status: "ok"` and a `rendered`
//!    payload. The counter's dynamic part renders `"0"` (the mount default).
//! 4. A `phx-click` `event` ("increment") returns a `phx_reply` with an empty
//!    `response`, then the LiveView pushes a `diff` message whose dynamic part
//!    `0` becomes `"1"` -- the counter increment propagated through PubSub back
//!    into the LiveView's `handle_info` re-render.
//!
//! ## Differential oracle
//!
//! The asserted shapes were captured from driving the *same* protocol against
//! the `mise`-pinned OTP 29 + Bandit on the acceptance app. The join
//! reply is `{"status":"ok","response":{"liveview_version":"<version>",
//! "rendered":{"0":"0","1":"1","2":{...},"p":{...},"s":1}}}`; the event reply
//! is `{"status":"ok","response":{}}` followed by a `diff` push `{"0":"1"}`.
//! The assertions below decode the messages and check only the fields named
//! there (not the version), so DREAM must produce the same `rendered` dynamic
//! for the counter and the same diff shape.
//!
//! ## Gating
//!
//! Gated behind `#![cfg(acceptance)]` -- the same mechanism as `channels.rs`
//! and `cluster.rs`. Run via `just acceptance` (builds the release binary,
//! sets `RUSTFLAGS=--cfg acceptance`).
//!
//! ## Gap documentation
//!
//! If the LiveView socket will not join, likely causes are distinct from the
//! channel path:
//!
//! - `Phoenix.LiveView.Static` token signing/verification (Plug.Crypto
//!   `MessageVerifier` over the `secret_key_base` + `signing_salt`): the
//!   session token in the dead render must verify on the join, so any
//!   divergence in `:erlang.term_to_binary` / `crypto:mac(hmac, ...)` /
//!   `base64url` surfaces as a join error rather than a `phx_reply`.
//! - `Phoenix.LiveView.Diff` rendering (the `rendered` static/dynamic split):
//!   a divergence here produces a malformed `rendered` payload.
//! - The PubSub round-trip on the increment (the `{:bump, 1}` broadcast feeding
//!   `handle_info`): a gap here yields the empty event reply but no `diff`.
//!
//! Each assertion prints the concrete frame so a gap is visible in CI without
//! manual bisection.
#![cfg(acceptance)]

mod harness;

use dreamvm_acceptance::ws::scrape_lv_tokens_from_html;
use harness::tls_client::ws_connect;
use harness::{NO_DIST_LABEL, start_single_daemon_no_dist_with_acceptance_app};

/// Full LiveView wire-protocol round-trip: dead render -> WS upgrade ->
/// phx_join -> rendered diff -> increment event -> diff push.
#[test]
fn liveview_socket_join_render_and_event_diff() {
    let Some(single) = start_single_daemon_no_dist_with_acceptance_app() else {
        return;
    };

    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .unwrap();

    let (cert, key) = single.https_cert();
    let cert = cert.to_path_buf();
    let key = key.to_path_buf();
    let ca_pem = single.pki.ca_pem.clone();
    let port = single.endpoint();

    rt.block_on(async {
        // ------------------------------------------------------------------
        // Step 0: dead render -- GET / and scrape the LiveView tokens.
        // ------------------------------------------------------------------
        let resp = harness::tls_client::https_get(port, "/", &ca_pem, &cert, &key)
            .await
            .unwrap_or_else(|e| panic!("liveview: dead-render GET / failed: {e}"));
        assert_eq!(
            resp.status, 200,
            "liveview: dead-render GET / must return 200; got {} (node={NO_DIST_LABEL})",
            resp.status
        );
        let html = resp.body_string();
        assert!(
            html.contains("id=\"counter\""),
            "liveview: dead render must contain the counter marker; body: {html}"
        );
        let tokens = scrape_lv_tokens_from_html(&html)
            .unwrap_or_else(|| panic!("liveview: no LiveView tokens in dead render: {html}"));
        let id = tokens.id;
        let session = tokens.session;
        let static_tok = tokens.static_token;
        eprintln!("liveview: scraped container id={id}");

        // ------------------------------------------------------------------
        // Step 1: WebSocket upgrade to the LiveView socket.
        // ------------------------------------------------------------------
        let mut ws =
            match ws_connect(port, "/live/websocket", "vsn=2.0.0", &ca_pem, &cert, &key).await {
                Ok(ws) => ws,
                Err(e) => panic!(
                    "liveview: WS upgrade to /live/websocket on port {port} failed: {e}\n\
                     The LiveView socket is mounted at `socket \"/live\", \
                     Phoenix.LiveView.Socket` in the endpoint. A non-101 here means the \
                     bandit WS-upgrade path or the LiveView socket handler rejected the \
                     upgrade (distinct from the /socket UserSocket path in channels.rs)."
                ),
            };

        // ------------------------------------------------------------------
        // Step 2: phx_join on topic lv:<id> with the scraped tokens.
        // Phoenix V2 join: [join_ref, ref, topic, "phx_join", payload].
        // The LiveView join payload mirrors what the JS client sends:
        // {url, params:{_csrf_token, _mounts}, session, static}.
        // ------------------------------------------------------------------
        let join_ref = "4";
        let join_id = "4";
        let topic = format!("lv:{id}");
        let url = format!("https://localhost:{port}/");
        // Hand-roll the JSON to avoid pulling serde into the harness for a
        // single object. The session/static tokens are URL-safe base64
        // (no `"` to escape); the url has no `"` either.
        let join_payload = format!(
            r#"{{"url":"{url}","params":{{"_csrf_token":"","_mounts":0}},"session":"{session}","static":"{static_tok}"}}"#
        );
        let join_msg = format!(r#"["{join_ref}","{join_id}","{topic}","phx_join",{join_payload}]"#);
        ws.send_text(&join_msg)
            .await
            .expect("liveview: phx_join send must succeed");

        let join_reply = ws
            .read_reply(16, "liveview-join", &topic, join_id)
            .await
            .expect("liveview join reply");
        eprintln!("liveview: join reply = {join_reply:?}");
        assert_eq!(
            join_reply.join_ref.as_deref(),
            Some(join_ref),
            "liveview: join reply must echo the join ref; got: {join_reply:?}"
        );
        let response = join_reply
            .ok_response()
            .unwrap_or_else(|e| panic!("liveview: phx_join must be status ok: {e}"));
        // The counter's dynamic part 0 renders the mount default "0".
        // OTP oracle: {"rendered":{"0":"0","1":"1",...}}.
        assert_eq!(
            response["rendered"]["0"], "0",
            "liveview: rendered counter dynamic must be \"0\" at mount; got: {response}"
        );

        // ------------------------------------------------------------------
        // Step 3: phx-click "increment" event -> empty reply + diff push.
        // Phoenix V2 event: [join_ref, ref, topic, "event", payload] where
        // payload = {type:"click", event:"increment", value:{}}.
        // ------------------------------------------------------------------
        let ev_ref = "5";
        let ev_payload = r#"{"type":"click","event":"increment","value":{}}"#;
        let ev_msg = format!(r#"["{join_ref}","{ev_ref}","{topic}","event",{ev_payload}]"#);
        ws.send_text(&ev_msg)
            .await
            .expect("liveview: increment event send must succeed");

        // The event reply (status ok, empty response) and the diff push can
        // arrive in either order under the scheduler, so one receive phase
        // collects both before either is judged.
        let deadline = std::time::Instant::now() + dreamvm_acceptance::ws::SEARCH_DEADLINE;
        let (mut ev_reply, mut diff) = (None, None);
        for _ in 0..16 {
            if ev_reply.is_some() && diff.is_some() {
                break;
            }
            let remaining = deadline.saturating_duration_since(std::time::Instant::now());
            let frame = ws
                .read_frame(remaining)
                .await
                .unwrap_or_else(|e| panic!("liveview: event phase read failed: {e}"));
            let Ok(msg) = frame.phx() else { continue };
            if msg.is_reply_to(&topic, ev_ref) {
                ev_reply = Some(msg);
            } else if msg.topic == topic && msg.event == "diff" {
                diff = Some(msg);
            }
        }
        let ev_reply = ev_reply.expect("liveview: no event reply within the frame budget");
        eprintln!("liveview: event reply = {ev_reply:?}");
        let ev_response = ev_reply
            .ok_response()
            .unwrap_or_else(|e| panic!("liveview: increment event must be status ok: {e}"));
        assert_eq!(
            *ev_response,
            serde_json::json!({}),
            "liveview: increment event reply must carry an empty response"
        );

        // The increment broadcasts {:bump, 1} on PubSub; the LiveView's
        // handle_info re-renders and pushes a diff whose dynamic 0 is "1".
        let diff = diff.expect("liveview: no diff push for the increment within the frame budget");
        eprintln!("liveview: diff push = {diff:?}");
        assert_eq!(
            diff.payload["0"], "1",
            "liveview: counter diff on {topic} must set dynamic 0 to \"1\" after increment; got: {diff:?}"
        );

        let _ = ws.close().await;
    });
}
