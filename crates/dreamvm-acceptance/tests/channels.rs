//! Phoenix Channel raw-WS acceptance test.
//!
//! Exercises the bandit/cowboy HTTP-1.1 -> WebSocket upgrade path and the
//! `Phoenix.Channel` dispatch substrate -- independent of the LiveView
//! session machinery that `g1b_liveview_mounts_over_https` targets.
//!
//! ## What is proven
//!
//! Against a single dist-less daemon serving the acceptance Phoenix app:
//!
//! 1. `GET /socket/websocket?vsn=2.0.0` returns HTTP 101 -- the bandit
//!    WebSocket upgrade path handles the `Upgrade: websocket` request.
//! 2. Phoenix V2 channel join on topic `ping:test` returns a `phx_reply`
//!    with `status: "ok"` and `{"joined": true}` in the response payload.
//! 3. A `"ping"` `phx_event` returns a `phx_reply` with `{"pong": true}`.
//!
//! ## Gating
//!
//! Gated behind `#![cfg(acceptance)]` -- the same mechanism as `cluster.rs`.
//! Run via `just acceptance` (builds the release binary, sets
//! `RUSTFLAGS=--cfg acceptance`).
//!
//! ## Socket / channel pair
//!
//! `DreamAcceptanceWeb.UserSocket` is mounted on `/socket` in the endpoint.
//! It routes `ping:*` to `DreamAcceptanceWeb.PingChannel`. Both modules live
//! in `acceptance/phoenix_app/lib/dream_acceptance_web/`.
//!
//! ## Gap documentation
//!
//! If the WS upgrade to `/socket/websocket` fails, likely causes are:
//!
//! - Missing HTTP-upgrade BIFs: `erlang:decode_packet/3` (used by bandit's
//!   HTTP/1.1 parser), `crypto:hash/2` for the `Sec-WebSocket-Accept` SHA1
//!   digest, or `base64:encode/1` for the response key.
//! - `Phoenix.Transports.WebSocket` GenServer failing to start (OTP
//!   supervisor gap) or raising on `Phoenix.Socket.connect/2` dispatch.
//! - Bandit's `websock_adapter` not finding a matching socket handler.
//!
//! The test prints the concrete failure (HTTP status + body, or error
//! reason) so these gaps are visible in CI without manual bisection.
#![cfg(acceptance)]

use std::time::Duration;

mod harness;

use harness::{NO_DIST_LABEL, start_single_daemon_no_dist_with_acceptance_app};

/// Phoenix Channel round-trip: join + ping via a raw WebSocket.
///
/// Connects `/socket/websocket?vsn=2.0.0`, joins topic `ping:test`, sends
/// a `"ping"` event, and asserts a `phx_reply` with `{"pong": true}` is
/// returned. Exercises the full bandit WS-upgrade + Phoenix.Channel path
/// on a dist-less single daemon (the simplest shape that boots the
/// acceptance app without cluster contention).
#[test]
fn channel_join_and_ping_roundtrip() {
    let Some(single) = start_single_daemon_no_dist_with_acceptance_app() else {
        return;
    };

    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .unwrap();

    let (cert, key) = single.https_cert();
    let ca_pem = single.pki.ca_pem.clone();
    let port = single
        .daemon
        .endpoint_port
        .expect("no-dist daemon allocates an endpoint port");

    rt.block_on(async {
        // Settle: give the Phoenix supervision tree time to finish starting.
        // The no-dist daemon boots faster than the dist-enabled variant
        // (no net_kernel / EPMD registration), but Phoenix.PubSub + the
        // endpoint supervisor still need a beat.
        tokio::time::sleep(Duration::from_secs(8)).await;

        // Connect to `/socket/websocket?vsn=2.0.0`.
        // Phoenix V2 protocol: messages are JSON arrays
        // `[join_ref, ref, topic, event, payload]`.
        let mut ws = match harness::tls_client::ws_connect(
            port,
            "/socket/websocket",
            "vsn=2.0.0",
            &ca_pem,
            cert,
            key,
        )
        .await
        {
            Ok(ws) => ws,
            Err(e) => {
                // Concrete failure: the WS upgrade did not return 101.
                // Common causes are documented in the module header.
                panic!(
                    "channel_join_and_ping: WS upgrade to /socket/websocket \
                     on port {port} failed: {e}\n\
                     \n\
                     Likely gap: bandit HTTP-upgrade BIF (`erlang:decode_packet/3`),\n\
                     `crypto:hash/2` for Sec-WebSocket-Accept, or `base64:encode/1`.\n\
                     Also check that DreamAcceptanceWeb.UserSocket is mounted on\n\
                     /socket in the endpoint (see acceptance/phoenix_app)."
                );
            }
        };

        // ------------------------------------------------------------------
        // Step 1: phx_join topic "ping:test"
        // Phoenix V2 join: [join_ref, ref, topic, "phx_join", payload]
        // ------------------------------------------------------------------
        let join_ref = "jref1";
        let ref_id = "1";
        let topic = "ping:test";
        let join_msg = format!(r#"["{join_ref}","{ref_id}","{topic}","phx_join",{{}}]"#);
        ws.send_text(&join_msg)
            .await
            .expect("channel_join: phx_join send must succeed");

        // Read frames until phx_reply for ref_id arrives.
        let mut joined_ok = false;
        let mut saw_join_reply = false;
        for _ in 0..16 {
            let frame = ws
                .read_frame(Duration::from_secs(15))
                .await
                .unwrap_or_else(|e| {
                    panic!("channel_join: WS read frame failed waiting for phx_join reply: {e}")
                });
            let text = frame.text();
            // A phx_reply for our ref_id arrives as a JSON array containing
            // "phx_reply" and our ref_id string.
            if text.contains("\"phx_reply\"") && text.contains(&format!("\"{ref_id}\"")) {
                saw_join_reply = true;
                assert!(
                    text.contains("\"status\":\"ok\""),
                    "channel_join: phx_join reply must have status \"ok\"; got: {text}"
                );
                assert!(
                    text.contains("\"joined\":true"),
                    "channel_join: phx_join reply payload must contain joined=true; got: {text}"
                );
                joined_ok = true;
                break;
            }
        }
        assert!(
            saw_join_reply,
            "channel_join: no phx_reply arrived for the phx_join within the frame budget \
             (topic={topic}, node={NO_DIST_LABEL})"
        );
        assert!(joined_ok, "channel_join: phx_join did not return ok");

        // ------------------------------------------------------------------
        // Step 2: send "ping" event, expect phx_reply with {"pong": true}
        // Phoenix V2 event: [join_ref, ref, topic, "phx_event", payload]
        // where the outer "event" field is "event" and the channel dispatches
        // on the inner event name (here "ping").
        // ------------------------------------------------------------------
        let ping_ref = "2";
        // Phoenix channel events use event type "click" in the harness shape
        // for LV, but raw Phoenix.Channel events use the plain event name
        // directly (no wrapping envelope -- the channel receives the payload
        // as-is from `handle_in/3`). V2 wire format:
        // [join_ref, ref, topic, event_name, payload]
        let ping_msg = format!(r#"["{join_ref}","{ping_ref}","{topic}","ping",{{}}]"#);
        ws.send_text(&ping_msg)
            .await
            .expect("channel_ping: send must succeed");

        let mut saw_pong = false;
        for _ in 0..16 {
            let frame = ws
                .read_frame(Duration::from_secs(15))
                .await
                .unwrap_or_else(|e| {
                    panic!("channel_ping: WS read frame failed waiting for pong reply: {e}")
                });
            let text = frame.text();
            if text.contains("\"phx_reply\"") && text.contains(&format!("\"{ping_ref}\"")) {
                assert!(
                    text.contains("\"status\":\"ok\""),
                    "channel_ping: phx_reply must have status \"ok\"; got: {text}"
                );
                assert!(
                    text.contains("\"pong\":true"),
                    "channel_ping: phx_reply payload must contain pong=true; got: {text}"
                );
                saw_pong = true;
                break;
            }
        }
        assert!(
            saw_pong,
            "channel_ping: no phx_reply arrived for the ping event within the frame budget"
        );

        let _ = ws.close().await;
    });
}
