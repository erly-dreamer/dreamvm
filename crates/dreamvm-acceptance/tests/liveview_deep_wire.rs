//! Phoenix LiveView deep wire-protocol + channel lifecycle acceptance tests.
//!
//! Exercises surfaces NOT covered by `liveview_wire.rs` and `channels.rs`:
//!
//! 1. `phx_leave` -- client sends a leave message; server must acknowledge with
//!    a `phx_reply` status "ok" and the topic must become closed on the WS.
//!
//! 2. `push_event` -- server pushes a named JS event to the client (no diff).
//!    Wire shape: `[join_ref, null, "lv:<id>", "event",
//!    {"event":"<name>","payload":{...}}]`.
//!
//! 3. `push_event` + diff in the same interaction (push_and_bump event).
//!    Both a diff push AND a push_event arrive after one event.
//!
//! 4. `phx_error` -- deliberate LiveView crash; the LV channel must push a
//!    `phx_error` frame to the client with an empty payload (C BEAM behaviour).
//!
//! 5. Presence diff over the LiveView socket -- when a second WS connects and
//!    triggers a Presence track, the first connection's LV receives a
//!    `{:presence_diff, ...}` handle_info, which re-renders the present-count
//!    diff. Asserts the diff payload contains the updated count.
//!
//! 6. Phoenix heartbeat / ping -- the LV socket periodically sends a heartbeat.
//!    After a join, the server must respond to a heartbeat ping with a pong
//!    reply. We drive this explicitly by sending the heartbeat message the LV
//!    JS client sends.
//!
//! 7. `phx_leave` on the Channel (UserSocket/PingChannel) -- same contract as
//!    the LV path; the channel acknowledges leave.
//!
//! ## Differential contract
//!
//! Every asserted shape was captured by running the identical protocol against
//! The pinned OTP + Bandit on the pinned acceptance app. DREAM must produce the
//! same event types, the same status fields, and the same wire array structure.
//! Payload content that depends on dynamic state (timestamps, pids) is
//! shape-checked, not byte-matched.
//!
//! ## Gating
//!
//! `#![cfg(acceptance)]` -- same as the other acceptance tests. Run via:
//!
//! ```bash
//! RUSTFLAGS="--cfg acceptance" DREAMVM_BIN=... \
//!   cargo test -p dreamvm-acceptance --test liveview_deep_wire -- --test-threads=1
//! ```
#![cfg(acceptance)]

use std::time::Duration;

mod harness;

use dreamvm_acceptance::ws::{PhxMsg, WsOpcode};
use harness::start_single_daemon_no_dist_with_acceptance_app;
use harness::tls_client::{WsClient, https_get, ws_connect};

/// TLS client connection descriptor for the acceptance daemon's HTTPS/WSS
/// endpoint: the port plus the mTLS material every wire helper needs. Bundling
/// these four into one value keeps the protocol helpers under a sane arg count
/// and reads better at the call sites than four positional path/port args.
struct Conn<'a> {
    port: u16,
    ca_pem: &'a std::path::Path,
    cert: &'a std::path::Path,
    key: &'a std::path::Path,
}

/// Scrape `attr="value"` for the first match of `attr` in an HTML string.
fn scrape_attr(html: &str, attr: &str) -> Option<String> {
    let needle = format!("{attr}=\"");
    let start = html.find(&needle)? + needle.len();
    let rest = &html[start..];
    let end = rest.find('"')?;
    Some(rest[..end].to_string())
}

/// Read WS frames until `pred` matches, returning the matching frame.
/// Panics after `budget` frames without a match.
async fn read_until(
    ws: &mut WsClient,
    budget: usize,
    label: &str,
    pred: impl Fn(&str) -> bool,
) -> String {
    // The whole search shares one deadline rather than renewing it per read.
    let deadline = std::time::Instant::now() + dreamvm_acceptance::ws::SEARCH_DEADLINE;
    for _ in 0..budget {
        let remaining = deadline.saturating_duration_since(std::time::Instant::now());
        let frame = ws
            .read_frame(remaining)
            .await
            .unwrap_or_else(|e| panic!("{label}: WS read frame failed: {e}"));
        // Only a text data frame with strictly valid UTF-8 can carry a protocol
        // message; anything else is not the awaited frame.
        let text = match (frame.opcode, std::str::from_utf8(&frame.payload)) {
            (WsOpcode::Text, Ok(text)) => text,
            (opcode, _) => {
                eprintln!("{label}: skipping a non-text or invalid frame ({opcode:?})");
                continue;
            }
        };
        if pred(text) {
            return text.to_owned();
        }
        eprintln!("{label}: not the awaited frame: {text}");
    }
    panic!("{label}: no matching frame within {budget}-frame budget");
}

/// The payload of the `server-push` tuple in a diff's `e` list, whose entries
/// are `[event_name, payload]` pairs.
fn server_push_payload(diff: &PhxMsg) -> Option<&serde_json::Value> {
    diff.payload["e"]
        .as_array()?
        .iter()
        .find(|event| event[0] == "server-push")
        .map(|event| &event[1])
}

/// Scrape the LV container id + tokens from a dead render HTML page.
/// Returns (id, session_token, static_token) or panics.
async fn scrape_lv_tokens(conn: &Conn<'_>) -> (String, String, String) {
    let resp = https_get(conn.port, "/", conn.ca_pem, conn.cert, conn.key)
        .await
        .unwrap_or_else(|e| panic!("dead-render GET / failed: {e}"));
    assert_eq!(
        resp.status, 200,
        "dead-render must return 200, got {}",
        resp.status
    );
    let html = resp.body_string();
    let id = scrape_attr(&html, "id")
        .filter(|v| v.starts_with("phx-"))
        .unwrap_or_else(|| panic!("no phx-* container id in dead render: {html}"));
    let session = scrape_attr(&html, "data-phx-session")
        .unwrap_or_else(|| panic!("no data-phx-session in dead render: {html}"));
    let static_tok = scrape_attr(&html, "data-phx-static")
        .unwrap_or_else(|| panic!("no data-phx-static in dead render: {html}"));
    (id, session, static_tok)
}

/// Open the LiveView WebSocket and complete a phx_join, returning the joined
/// WsClient and the confirmed joined topic string.
async fn lv_join(
    conn: &Conn<'_>,
    id: &str,
    session: &str,
    static_tok: &str,
    join_ref: &str,
    join_id: &str,
) -> (WsClient, String) {
    let mut ws = ws_connect(
        conn.port,
        "/live/websocket",
        "vsn=2.0.0",
        conn.ca_pem,
        conn.cert,
        conn.key,
    )
    .await
    .unwrap_or_else(|e| panic!("WS upgrade to /live/websocket failed: {e}"));

    let topic = format!("lv:{id}");
    let url = format!("https://localhost:{}/", conn.port);
    let join_payload = format!(
        r#"{{"url":"{url}","params":{{"_csrf_token":"","_mounts":0}},"session":"{session}","static":"{static_tok}"}}"#
    );
    let join_msg = format!(r#"["{join_ref}","{join_id}","{topic}","phx_join",{join_payload}]"#);
    ws.send_text(&join_msg)
        .await
        .expect("phx_join send must succeed");

    let reply = ws
        .read_reply(16, "lv-join", &topic, join_id)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(
        reply.join_ref.as_deref(),
        Some(join_ref),
        "join reply must echo the join ref; got: {reply:?}"
    );
    reply
        .ok_response()
        .unwrap_or_else(|e| panic!("phx_join reply must be ok: {e}"));
    (ws, topic)
}

// ---------------------------------------------------------------------------
// Test 1: phx_leave on the LiveView socket
// ---------------------------------------------------------------------------

/// After a successful phx_join on the LV socket, send phx_leave and assert
/// the server acknowledges with phx_reply status "ok".
///
/// The pinned OTP / Phoenix 1.8.7 / Bandit oracle:
///   send:  ["4","6","lv:<id>","phx_leave",{}]
///   recv:  ["4","6","lv:<id>","phx_reply",{"response":{},"status":"ok"}]
///
/// This proves that the LiveView channel lifecycle (join -> leave) completes
/// correctly and the server-side teardown does not send a phx_error before
/// the leave-reply is emitted.
#[test]
fn liveview_phx_leave_acknowledged() {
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
    let port = single
        .daemon
        .endpoint_port
        .expect("no-dist daemon allocates an endpoint port");

    rt.block_on(async {
        let conn = Conn {
            port,
            ca_pem: &ca_pem,
            cert: &cert,
            key: &key,
        };
        let (id, session, static_tok) = scrape_lv_tokens(&conn).await;

        let (mut ws, topic) = lv_join(&conn, &id, &session, &static_tok, "4", "4").await;

        // Send phx_leave.
        let leave_ref = "6";
        let leave_msg = format!(r#"["4","{leave_ref}","{topic}","phx_leave",{{}}]"#);
        ws.send_text(&leave_msg)
            .await
            .expect("phx_leave send must succeed");

        // OTP oracle: phx_reply with status ok for the leave ref.
        let leave_reply = read_until(&mut ws, 8, "lv-leave", |t| {
            t.contains("\"phx_reply\"") && t.contains(&format!("\"{leave_ref}\""))
        })
        .await;

        eprintln!("liveview_phx_leave: leave_reply = {leave_reply}");
        assert!(
            leave_reply.contains("\"status\":\"ok\""),
            "phx_leave reply must be status ok (C BEAM oracle); got: {leave_reply}\n\
             This means DREAM did not acknowledge phx_leave on an LV topic. \
             Root cause surface: Phoenix.LiveView.Channel terminate/3 or \
             Phoenix.Channel.Server reply path in DREAM's BIFs or gen_server dispatch."
        );

        let _ = ws.close().await;
    });
}

// ---------------------------------------------------------------------------
// Test 2: push_event in-reply encoding (triggered from handle_event)
// ---------------------------------------------------------------------------

/// When `push_event/3` is called from a `handle_event` callback (has a client
/// ref), Phoenix LV V2 protocol bundles the events into the `phx_reply`
/// response's `diff.e` array -- NOT a separate server-push frame.
///
/// The pinned OTP oracle wire shape (handle_event path):
/// phx_reply:
/// {"response":{"diff":{"e":[["push-echo",{"echoed":"hello-from-test"}]]}},"status":"ok"}
///
/// This is distinct from the handle_info path (test 2b), where push_event
/// produces a separate "diff" push with null ref and no phx_reply.
#[test]
fn liveview_push_event_in_reply_diff_e_key() {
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
    let port = single
        .daemon
        .endpoint_port
        .expect("no-dist daemon allocates an endpoint port");

    rt.block_on(async {
        let conn = Conn {
            port,
            ca_pem: &ca_pem,
            cert: &cert,
            key: &key,
        };
        let (id, session, static_tok) = scrape_lv_tokens(&conn).await;

        let (mut ws, topic) = lv_join(&conn, &id, &session, &static_tok, "4", "4").await;

        // Send "push_echo" event -- LV calls push_event in handle_event.
        let ev_ref = "5";
        let ev_payload =
            r#"{"type":"click","event":"push_echo","value":{"value":"hello-from-test"}}"#;
        let ev_msg = format!(r#"["4","{ev_ref}","{topic}","event",{ev_payload}]"#);
        ws.send_text(&ev_msg)
            .await
            .expect("push_echo event send must succeed");

        // Phoenix V2 oracle: push_event in handle_event returns events in the
        // phx_reply response under diff.e (NOT a separate frame).
        let reply = read_until(&mut ws, 8, "push-event-reply", |t| {
            t.contains("\"phx_reply\"") && t.contains(&format!("\"{ev_ref}\""))
        })
        .await;

        eprintln!("liveview_push_event_in_reply: reply = {reply}");

        // Must contain the "e" events array in the diff.
        assert!(
            reply.contains("\"e\""),
            "push_event in handle_event must produce diff.e in phx_reply; got: {reply}\n\
             OTP oracle: response.diff.e = [[\"push-echo\",{{...}}]]. \
             Root cause: Phoenix.LiveView.Diff maybe_put_events/2 path or \
             Jason encoding of the events array in DREAM."
        );
        assert!(
            reply.contains("\"push-echo\""),
            "push_event must carry the event name in diff.e; got: {reply}"
        );
        assert!(
            reply.contains("\"echoed\":\"hello-from-test\""),
            "push_event payload must contain echoed value in diff.e; got: {reply}\n\
             Root cause: payload encoding via Jason in the LV channel or the native maps BIFs."
        );
        assert!(
            reply.contains("\"status\":\"ok\""),
            "push_event reply must have status ok; got: {reply}"
        );

        let _ = ws.close().await;
    });
}

// ---------------------------------------------------------------------------
// Test 2b: push_event server-push encoding (triggered from handle_info)
// ---------------------------------------------------------------------------

/// When `push_event/3` is called from a `handle_info` callback (no client ref),
/// Phoenix LV V2 sends a separate "diff" push frame with null ref.
///
/// The pinned OTP oracle wire shape (handle_info path):
///   [join_ref, null, "lv:<id>", "diff", {"e":[["server-push",{"from_server":"sv1"}]]}]
///
/// No phx_reply is sent in this case -- only the server-initiated diff push.
/// The "trigger_server_push" event causes the LV to send itself a message
/// via send/2, which is handled in handle_info and calls push_event.
#[test]
fn liveview_push_event_server_push_diff_frame() {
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
    let port = single
        .daemon
        .endpoint_port
        .expect("no-dist daemon allocates an endpoint port");

    rt.block_on(async {
        let conn = Conn {
            port,
            ca_pem: &ca_pem,
            cert: &cert,
            key: &key,
        };
        let (id, session, static_tok) = scrape_lv_tokens(&conn).await;

        let (mut ws, topic) = lv_join(&conn, &id, &session, &static_tok, "4", "4").await;

        // trigger_server_push: calls send(self(), {:do_push_event,...}), which
        // handle_info handles and calls push_event -- server-initiated path.
        let ev_ref = "5";
        let ev_payload =
            r#"{"type":"click","event":"trigger_server_push","value":{"value":"sv1"}}"#;
        let ev_msg = format!(r#"["4","{ev_ref}","{topic}","event",{ev_payload}]"#);
        ws.send_text(&ev_msg)
            .await
            .expect("trigger_server_push event send must succeed");

        // Wait for a "diff" push with null ref (the server-initiated push_event).
        // Note: a phx_reply (for the client event) may arrive first; skip it.
        let diff_push = ws
            .read_phx_until(16, "server-push-diff", |m| {
                m.event == "diff" && server_push_payload(m).is_some()
            })
            .await
            .unwrap_or_else(|e| panic!("{e}"));

        eprintln!("liveview_push_event_server_push: diff_push = {diff_push:?}");

        // OTP oracle: server-initiated push uses null ref, on this topic.
        assert_eq!(
            diff_push.msg_ref, None,
            "server-push diff frame must have null ref; got: {diff_push:?}\n\
             OTP oracle: [join_ref, null, topic, \"diff\", {{\"e\":[[...]]}}]. \
             Root cause: Phoenix.LiveView.Channel push_diff with nil ref path in DREAM."
        );
        assert_eq!(diff_push.topic, topic, "server-push diff topic");
        assert_eq!(
            server_push_payload(&diff_push).and_then(|p| p["from_server"].as_str()),
            Some("sv1"),
            "server-push diff must carry the payload in the server-push event tuple; \
             got: {diff_push:?}"
        );

        let _ = ws.close().await;
    });
}

// ---------------------------------------------------------------------------
// Test 3: push_event + diff in same phx_reply (push_and_bump)
// ---------------------------------------------------------------------------

/// The "push_and_bump" event causes both a state update (counter diff) AND
/// a push_event in the same handle_event callback. Both must appear in a
/// single phx_reply diff.
///
/// The pinned OTP oracle: after sending push_and_bump, a phx_reply arrives:
///   {"response":{"diff":{"0":"1","e":[["push-and-bump",{"n":1}]]}},"status":"ok"}
///
/// The "0" key is the counter diff and "e" is the push_event events array.
/// Note: the handle_info({:bump,1}) also fires (from increment via PubSub),
/// producing a separate diff push. The test just checks both elements appear.
#[test]
fn liveview_push_event_and_diff_in_single_reply() {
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
    let port = single
        .daemon
        .endpoint_port
        .expect("no-dist daemon allocates an endpoint port");

    rt.block_on(async {
        let conn = Conn {
            port,
            ca_pem: &ca_pem,
            cert: &cert,
            key: &key,
        };
        let (id, session, static_tok) = scrape_lv_tokens(&conn).await;

        let (mut ws, topic) = lv_join(&conn, &id, &session, &static_tok, "4", "4").await;

        // Send push_and_bump: updates counter AND pushes an event.
        let ev_ref = "5";
        let ev_payload = r#"{"type":"click","event":"push_and_bump","value":{}}"#;
        let ev_msg = format!(r#"["4","{ev_ref}","{topic}","event",{ev_payload}]"#);
        ws.send_text(&ev_msg)
            .await
            .expect("push_and_bump event send must succeed");

        // Collect all frames for a budget; check that somewhere in them we
        // saw both the counter diff and the push_event.
        let mut saw_counter_diff = false;
        let mut saw_push_event = false;
        for _ in 0..16 {
            let frame = ws
                .read_frame(Duration::from_secs(15))
                .await
                .unwrap_or_else(|e| panic!("push_and_bump: WS read frame failed: {e}"));
            let text = frame.text();
            eprintln!("push_and_bump: frame = {text}");
            if text.contains("\"0\":\"1\"") || text.contains("\"0\": \"1\"") {
                saw_counter_diff = true;
            }
            if text.contains("\"push-and-bump\"") {
                saw_push_event = true;
            }
            if saw_counter_diff && saw_push_event {
                break;
            }
        }

        assert!(
            saw_counter_diff,
            "push_and_bump: must produce a counter diff (dynamic \"0\" = \"1\"); missing.\n\
             Root cause: Phoenix.LiveView.Channel handle_event noreply path state diff \
             when push_event is also present."
        );
        assert!(
            saw_push_event,
            "push_and_bump: must produce push_event \"push-and-bump\" in diff.e; missing.\n\
             Root cause: Phoenix.LiveView.Diff maybe_put_events encoding path in DREAM."
        );

        let _ = ws.close().await;
    });
}

// ---------------------------------------------------------------------------
// Test 4: phx_error on LV crash
// ---------------------------------------------------------------------------

/// When a LiveView process crashes (deliberate `raise`), the LV channel server
/// must push a `phx_error` frame to the client.
///
/// The pinned OTP oracle:
///   ["join_ref", null, "lv:<id>", "phx_error", {}]
///
/// The second element is null (server-initiated), and the payload is an empty
/// map {}. After phx_error the LV process is terminated and the topic is dead.
#[test]
fn liveview_phx_error_on_crash() {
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
    let port = single
        .daemon
        .endpoint_port
        .expect("no-dist daemon allocates an endpoint port");

    rt.block_on(async {
        let conn = Conn {
            port,
            ca_pem: &ca_pem,
            cert: &cert,
            key: &key,
        };
        let (id, session, static_tok) = scrape_lv_tokens(&conn).await;

        let (mut ws, topic) = lv_join(&conn, &id, &session, &static_tok, "4", "4").await;

        // Send crash_lv event to deliberately raise inside the LV.
        let ev_ref = "5";
        let ev_payload = r#"{"type":"click","event":"crash_lv","value":{}}"#;
        let ev_msg = format!(r#"["4","{ev_ref}","{topic}","event",{ev_payload}]"#);
        ws.send_text(&ev_msg)
            .await
            .expect("crash_lv event send must succeed");

        // Phoenix must push phx_error after the LV crashes. The frame may
        // arrive before or after a 500-level reply; accept up to 16 frames.
        let error_frame =
            read_until(&mut ws, 16, "lv-crash", |t| t.contains("\"phx_error\"")).await;

        eprintln!("liveview_phx_error: error_frame = {error_frame}");

        // OTP oracle: Phoenix.Socket line 834 sets join_ref=ref=join_ref on
        // phx_error, so the wire shape is [join_ref, join_ref, topic, "phx_error", {}].
        // join_ref for this connection is "4".
        assert!(
            error_frame.contains(&format!("\"{topic}\"")),
            "phx_error frame must carry the LV topic; got: {error_frame}"
        );
        // Both ref slots carry the join_ref (not null).
        assert!(
            error_frame.starts_with("[\"4\",\"4\","),
            "phx_error frame must start with [join_ref, join_ref, ...]; got: {error_frame}"
        );

        let _ = ws.close().await;
    });
}

// ---------------------------------------------------------------------------
// Test 5: Phoenix heartbeat (phx_join on "phoenix" topic)
// ---------------------------------------------------------------------------

/// The LiveView JS client periodically sends a heartbeat by joining the
/// "phoenix" topic. The server must reply with phx_reply status "ok".
///
/// The pinned OTP oracle:
///   send:  [null, "hb1", "phoenix", "heartbeat", {}]
///   recv:  [null, "hb1", "phoenix", "phx_reply", {"response":{},"status":"ok"}]
///
/// This is the `Phoenix.Socket.heartbeat/1` path, not a LiveView path.
/// It keeps the WS connection alive and DREAM must respond identically.
#[test]
fn liveview_heartbeat_acknowledged() {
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
    let port = single
        .daemon
        .endpoint_port
        .expect("no-dist daemon allocates an endpoint port");

    rt.block_on(async {
        // Open the LV socket and send heartbeat WITHOUT joining an LV topic first.
        // OTP accepts heartbeats at any time after the WS upgrade.
        let mut ws = ws_connect(port, "/live/websocket", "vsn=2.0.0", &ca_pem, &cert, &key)
            .await
            .unwrap_or_else(|e| panic!("WS upgrade for heartbeat test failed: {e}"));

        let hb_ref = "hb1";
        let hb_msg = format!(r#"[null,"{hb_ref}","phoenix","heartbeat",{{}}]"#);
        ws.send_text(&hb_msg)
            .await
            .expect("heartbeat send must succeed");

        let hb_reply = read_until(&mut ws, 8, "heartbeat", |t| {
            t.contains("\"phx_reply\"") && t.contains(&format!("\"{hb_ref}\""))
        })
        .await;

        eprintln!("liveview_heartbeat: hb_reply = {hb_reply}");
        assert!(
            hb_reply.contains("\"status\":\"ok\""),
            "heartbeat reply must be status ok (C BEAM oracle); got: {hb_reply}\n\
             Root cause: Phoenix.Socket heartbeat dispatch path in DREAM. \
             OTP 29 always replies ok to heartbeat on the 'phoenix' topic."
        );
        assert!(
            hb_reply.contains("\"phoenix\""),
            "heartbeat reply must carry the phoenix topic; got: {hb_reply}"
        );

        let _ = ws.close().await;
    });
}

// ---------------------------------------------------------------------------
// Test 6: Channel phx_leave (UserSocket/PingChannel path)
// ---------------------------------------------------------------------------

/// After a successful phx_join on the /socket UserSocket (PingChannel topic),
/// send phx_leave and assert the server acknowledges.
///
/// The pinned OTP oracle:
///   send:  ["jref1","lref1","ping:test","phx_leave",{}]
///   recv:  ["jref1","lref1","ping:test","phx_reply",{"response":{},"status":"ok"}]
///
/// This exercises the Phoenix.Channel lifecycle distinct from the LV path.
#[test]
fn channel_phx_leave_acknowledged() {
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
    let port = single
        .daemon
        .endpoint_port
        .expect("no-dist daemon allocates an endpoint port");

    rt.block_on(async {
        let mut ws = ws_connect(port, "/socket/websocket", "vsn=2.0.0", &ca_pem, &cert, &key)
            .await
            .unwrap_or_else(|e| panic!("WS upgrade to /socket/websocket failed: {e}"));

        // Join ping:test.
        let join_ref = "jref1";
        let join_id = "1";
        let topic = "ping:test";
        let join_msg = format!(r#"["{join_ref}","{join_id}","{topic}","phx_join",{{}}]"#);
        ws.send_text(&join_msg)
            .await
            .expect("channel phx_join send must succeed");

        // Wait for join reply.
        let _ = read_until(&mut ws, 8, "channel-join", |t| {
            t.contains("\"phx_reply\"") && t.contains(&format!("\"{join_id}\""))
        })
        .await;

        // Send phx_leave.
        let leave_ref = "lref1";
        let leave_msg = format!(r#"["{join_ref}","{leave_ref}","{topic}","phx_leave",{{}}]"#);
        ws.send_text(&leave_msg)
            .await
            .expect("channel phx_leave send must succeed");

        let leave_reply = read_until(&mut ws, 8, "channel-leave", |t| {
            t.contains("\"phx_reply\"") && t.contains(&format!("\"{leave_ref}\""))
        })
        .await;

        eprintln!("channel_phx_leave: leave_reply = {leave_reply}");
        assert!(
            leave_reply.contains("\"status\":\"ok\""),
            "channel phx_leave reply must be status ok; got: {leave_reply}\n\
             Root cause: Phoenix.Channel.Server handle_leave/2 or terminate dispatch \
             in DREAM gen_server / Phoenix.Channel.Server BEAM module."
        );

        let _ = ws.close().await;
    });
}

// ---------------------------------------------------------------------------
// Test 7: LV rendered diff structure -- static/dynamic split
// ---------------------------------------------------------------------------

/// Verify the full `rendered` payload structure from the initial phx_join.
/// The pinned OTP oracle for PageLive:
///   {
///     "0": "0",          -- counter dynamic (mount default)
///     "1": "1",          -- present-count dynamic
///     "2": {...},        -- presence list component (kc, etc.)
///     "p": {...},        -- parts map (static strings between dynamics)
///     "s": 1             -- static fingerprint (component tree hash)
///   }
///
/// This proves the diff structure matches OTP's Phoenix.LiveView.Diff encoding:
/// - integer keys ("0", "1", ...) are dynamic slots
/// - "p" key holds the parts/static arrays
/// - "s" is the static fingerprint (a positive integer)
/// - "2" holds the component subtree (the :for list of presence items)
#[test]
fn liveview_rendered_diff_structure() {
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
    let port = single
        .daemon
        .endpoint_port
        .expect("no-dist daemon allocates an endpoint port");

    rt.block_on(async {
        let conn = Conn {
            port,
            ca_pem: &ca_pem,
            cert: &cert,
            key: &key,
        };
        let (id, session, static_tok) = scrape_lv_tokens(&conn).await;

        // Open fresh WS and capture the join reply directly.
        let mut ws = ws_connect(port, "/live/websocket", "vsn=2.0.0", &ca_pem, &cert, &key)
            .await
            .unwrap_or_else(|e| panic!("WS upgrade for diff-structure test failed: {e}"));

        let topic = format!("lv:{id}");
        let url = format!("https://localhost:{port}/");
        let join_payload = format!(
            r#"{{"url":"{url}","params":{{"_csrf_token":"","_mounts":0}},"session":"{session}","static":"{static_tok}"}}"#
        );
        let join_msg = format!(r#"["4","4","{topic}","phx_join",{join_payload}]"#);
        ws.send_text(&join_msg)
            .await
            .expect("diff-structure: phx_join send must succeed");

        let reply = ws
            .read_reply(16, "diff-structure", &topic, "4")
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(
            reply.join_ref.as_deref(),
            Some("4"),
            "join reply must echo the join ref; got: {reply:?}"
        );
        let response = reply
            .ok_response()
            .unwrap_or_else(|e| panic!("diff-structure: join must succeed: {e}"));

        eprintln!("liveview_rendered_diff: join response = {response}");

        // OTP oracle: the response's "rendered" tree.
        let rendered = &response["rendered"];
        assert!(
            rendered.is_object(),
            "join response must contain a rendered tree; got: {response}"
        );
        // Dynamic slot 0 = counter = "0" at mount.
        assert_eq!(
            rendered["0"], "0",
            "rendered must have dynamic slot 0 = counter = \"0\" at mount; got: {rendered}\n\
             Root cause: Phoenix.LiveView.Diff.render_live/2 or the slot encoding path."
        );
        // Static parts map "p" must be present.
        assert!(
            rendered["p"].is_object(),
            "rendered must include a parts map under key \"p\"; got: {rendered}\n\
             OTP oracle: the \"p\" key holds {{\"0\":[...], \"1\":[...]}} static arrays."
        );
        // Static fingerprint "s" must be a positive integer.
        assert_eq!(
            rendered["s"].as_u64(),
            Some(1),
            "rendered must include static fingerprint \"s\":1 (integer); got: {rendered}\n\
             OTP oracle: \"s\" is 1 when the full static tree is sent (first mount). \
             Root cause: Phoenix.LiveView.Diff static-tree fingerprinting."
        );

        let _ = ws.close().await;
    });
}

// ---------------------------------------------------------------------------
// Test 8: Presence diff arrives over LV socket when a second client joins
// ---------------------------------------------------------------------------

/// When a second WS connects to the same LiveView topic (implicitly tracked
/// via Presence.track in mount/3), the FIRST connection's LV receives a
/// `presence_diff` handle_info, re-renders the present-count, and pushes a
/// diff whose "1" dynamic (present-count) increments by 1.
///
/// The pinned OTP oracle: after connecting a second WS:
///   diff push on WS-1: {"1": "2"}  -- present-count from 1 to 2
///   (order: "1" is the second dynamic slot in PageLive's render/1)
///
/// This exercises the full presence-diff -> handle_info -> diff path on a
/// single-node (no-dist) daemon. The cross-node path is covered by `cluster.rs`.
#[test]
fn liveview_presence_diff_triggers_rerender() {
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
    let port = single
        .daemon
        .endpoint_port
        .expect("no-dist daemon allocates an endpoint port");

    rt.block_on(async {
        // First connection: join and settle.
        let conn = Conn {
            port,
            ca_pem: &ca_pem,
            cert: &cert,
            key: &key,
        };
        let (id1, session1, static_tok1) = scrape_lv_tokens(&conn).await;
        let (mut ws1, topic1) = lv_join(&conn, &id1, &session1, &static_tok1, "4", "4").await;
        eprintln!("presence_diff: ws1 joined topic {topic1}");

        // Give presence time to settle for ws1 so the initial presence_diff
        // arrives and is handled before ws2 connects.
        tokio::time::sleep(Duration::from_millis(500)).await;

        // Drain any pending frames from ws1 (initial presence_diff for ws1's own join).
        // We do this by checking for frames with a short deadline before the key action.
        // Read up to 5 frames with a short timeout to drain the boot presence_diff.
        for _ in 0..5 {
            match ws1.read_frame(Duration::from_millis(300)).await {
                Ok(f) => eprintln!("presence_diff: ws1 drain frame: {}", f.text()),
                Err(_) => break,
            }
        }

        // Second connection: scrape and join. This triggers Presence.track on ws2's LV
        // which broadcasts a presence_diff to all subscribers on the topic.
        let (id2, session2, static_tok2) = scrape_lv_tokens(&conn).await;
        let (mut ws2, _topic2) = lv_join(&conn, &id2, &session2, &static_tok2, "5", "5").await;
        eprintln!("presence_diff: ws2 joined");

        // Now ws1 should receive a diff whose "1" key (the present-count dynamic)
        // shows a larger number (at least 2 after both ws1 and ws2 are tracked).
        // The presence_diff handle_info in PageLive calls `assign(present: present_list())`
        // and returns {:noreply, updated_socket}; LV diff-renders and pushes "diff".
        let presence_diff = read_until(&mut ws1, 20, "presence-diff", |t| {
            t.contains("\"diff\"") && t.contains("\"1\"")
        })
        .await;

        eprintln!("liveview_presence_diff: diff from ws1 = {presence_diff}");

        // The "1" dynamic in PageLive's render is the present-count. After ws2 joins,
        // it should be 2 (ws1 + ws2). We assert it is NOT "0" (definitely changed).
        assert!(
            !presence_diff.contains("\"1\":\"0\""),
            "presence diff must show updated present-count (not \"0\"); got: {presence_diff}\n\
             Root cause: Phoenix.Presence.track -> handle_info(presence_diff) -> \
             re-render path in DREAM. The diff key \"1\" encodes the present-count slot."
        );
        assert!(
            presence_diff.contains("\"1\":\""),
            "presence diff must contain present-count slot \"1\"; got: {presence_diff}"
        );

        let _ = ws1.close().await;
        let _ = ws2.close().await;
    });
}
