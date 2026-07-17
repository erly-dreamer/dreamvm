//! End-to-end acceptance for the Rust LiveView vertical (v0.8,
//! `docs/design/rust-liveview.md`): a LiveView whose application code is
//! 100% Rust, served through the DREAM-shipped adapter module.
//!
//! The pieces under test, all inside the assembled Tokenboard executable:
//!
//! - `dreamvm-tokenboard-liveview` registers the `"counter"` view
//!   (`register_live_view!`), compiled by `heex!` into the
//!   `Phoenix.LiveView.Rendered` static/dynamic split;
//! - the acceptance app loads `DreamVM.LiveView.Adapter` at application
//!   start from the `dreamvm_liveview:adapter_beam/0` BIF and routes
//!   `live "/counter"` to it with `session: %{"dreamvm_view" => "counter"}`;
//! - the adapter proxies mount/render/handle_event/handle_info to the
//!   `dreamvm_liveview` dispatch BIFs and mints the `Rendered.dynamic`
//!   closure;
//! - Phoenix's channel + diff engine (real BEAM bytecode) does the rest.
//!
//! ## What is proven
//!
//! 1. The dead render (GET `/counter`) returns the Rust template's markup
//!    with the mount assigns (`Count: 0`, `ticks: 0`).
//! 2. A LiveView WebSocket `phx_join` with the scraped session/static
//!    tokens answers `status: "ok"` with a `rendered` payload carrying the
//!    `heex!` statics and the initial dynamics (`"0":"Count"`, `"1":"0"`,
//!    `"2":"0"`).
//! 3. A `phx-click` `"inc"` event replies ok and produces a diff updating
//!    the count slot (`"1":"1"`) -- `__changed__`-driven: unchanged slots
//!    stay out of the diff.
//! 4. A server-push tick diff arrives with NO client event: `mount` armed
//!    `ctx.send_after(200ms)`, `handle_info` incremented `ticks` and
//!    re-armed, so a diff touching only slot 2 must show up by itself.
//!
//! Run with `just acceptance-test tokenboard_rust_liveview`.
#![cfg(acceptance)]

use std::time::Duration;

mod harness;

use harness::start_tokenboard_daemon;
use harness::tls_client::{WsClient, ws_connect};

/// Scrape `attr="value"` for the first match in the dead render.
fn scrape_attr(html: &str, attr: &str) -> Option<String> {
    let needle = format!("{attr}=\"");
    let start = html.find(&needle)? + needle.len();
    let rest = &html[start..];
    let end = rest.find('"')?;
    Some(rest[..end].to_string())
}

/// Read WS frames until one matches `pred`, or the budget is exhausted.
async fn read_until(
    ws: &mut WsClient,
    budget: usize,
    label: &str,
    pred: impl Fn(&str) -> bool,
) -> String {
    let mut seen = Vec::new();
    for _ in 0..budget {
        let frame = ws
            .read_frame(Duration::from_secs(15))
            .await
            .unwrap_or_else(|e| panic!("{label}: WS read frame failed: {e}\nseen: {seen:#?}"));
        let text = frame.text();
        if pred(&text) {
            return text;
        }
        seen.push(text);
    }
    panic!("{label}: no matching frame within {budget}-frame budget; seen: {seen:#?}");
}

/// Dead render -> WS join -> client event diff -> server-push tick diff.
#[test]
fn rust_counter_liveview_mounts_diffs_and_server_pushes() {
    let Some(single) = start_tokenboard_daemon() else {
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
        // The Phoenix supervision tree needs a beat after the daemon boots.
        tokio::time::sleep(Duration::from_secs(8)).await;

        // ------------------------------------------------------------------
        // Step 0: dead render. A 200 with the Rust template's markup proves
        // the adapter module loaded from the BIF at application start
        // (otherwise the route raises: the view module is not available) and
        // that mount + render_dynamics produced the full static/dynamic
        // interleave.
        // ------------------------------------------------------------------
        let resp = harness::tls_client::https_get(port, "/counter", &ca_pem, &cert, &key)
            .await
            .unwrap_or_else(|e| panic!("rust-liveview: dead-render GET /counter failed: {e}"));
        assert_eq!(
            resp.status, 200,
            "rust-liveview: dead-render GET /counter must return 200. A non-200 \
             most likely means DreamVM.LiveView.Adapter did not load at app start \
             (dreamvm_liveview:adapter_beam/0 undef or code:load_binary failed) or \
             the \"counter\" view is not registered in this executable; got {}",
            resp.status
        );
        let html = resp.body_string();
        assert!(
            html.contains("id=\"rust-counter\""),
            "rust-liveview: dead render must contain the Rust template root; body: {html}"
        );
        assert!(
            html.contains("Count: 0"),
            "rust-liveview: dead render must show the mount count; body: {html}"
        );
        assert!(
            html.contains("ticks: 0"),
            "rust-liveview: dead render must show the mount tick counter; body: {html}"
        );

        let id = scrape_attr(&html, "id")
            .filter(|v| v.starts_with("phx-"))
            .unwrap_or_else(|| {
                panic!("rust-liveview: no phx-* container id in dead render: {html}")
            });
        let session = scrape_attr(&html, "data-phx-session")
            .unwrap_or_else(|| panic!("rust-liveview: no data-phx-session in dead render: {html}"));
        let static_tok = scrape_attr(&html, "data-phx-static")
            .unwrap_or_else(|| panic!("rust-liveview: no data-phx-static in dead render: {html}"));
        eprintln!("rust-liveview: scraped container id={id}");

        // ------------------------------------------------------------------
        // Step 1: WebSocket upgrade + phx_join with the scraped tokens.
        // ------------------------------------------------------------------
        let mut ws = ws_connect(port, "/live/websocket", "vsn=2.0.0", &ca_pem, &cert, &key)
            .await
            .unwrap_or_else(|e| {
                panic!("rust-liveview: WS upgrade to /live/websocket on port {port} failed: {e}")
            });

        let join_ref = "4";
        let join_id = "4";
        let topic = format!("lv:{id}");
        let url = format!("https://localhost:{port}/counter");
        let join_payload = format!(
            r#"{{"url":"{url}","params":{{"_csrf_token":"","_mounts":0}},"session":"{session}","static":"{static_tok}"}}"#
        );
        let join_msg = format!(r#"["{join_ref}","{join_id}","{topic}","phx_join",{join_payload}]"#);
        ws.send_text(&join_msg)
            .await
            .expect("rust-liveview: phx_join send must succeed");

        let join_reply = read_until(&mut ws, 16, "rust-liveview-join", |t| {
            t.contains("\"phx_reply\"") && t.contains(&format!("\"{join_id}\""))
        })
        .await;
        eprintln!("rust-liveview: join reply = {join_reply}");
        assert!(
            join_reply.contains("\"status\":\"ok\""),
            "rust-liveview: phx_join reply must be status ok; got: {join_reply}"
        );
        // The rendered payload carries the heex! statics ("s") and the three
        // dynamics in template slot order: 0 = label, 1 = count, 2 = ticks.
        assert!(
            join_reply.contains("\"rendered\""),
            "rust-liveview: phx_join reply must carry a rendered payload; got: {join_reply}"
        );
        assert!(
            join_reply.contains("rust-counter") && join_reply.contains("rc-ticks"),
            "rust-liveview: rendered statics must contain the heex! template markers; \
             got: {join_reply}"
        );
        assert!(
            join_reply.contains("\"0\":\"Count\""),
            "rust-liveview: rendered label dynamic must be \"Count\"; got: {join_reply}"
        );
        assert!(
            join_reply.contains("\"1\":\"0\""),
            "rust-liveview: rendered count dynamic must be \"0\" at mount; got: {join_reply}"
        );
        assert!(
            join_reply.contains("\"2\":\"0\""),
            "rust-liveview: rendered ticks dynamic must be \"0\" at mount; got: {join_reply}"
        );

        // ------------------------------------------------------------------
        // Step 2: phx-click "inc". Phoenix embeds a handle_event render diff
        // in the phx_reply's `response.diff` (it is NOT a separate `diff`
        // push). The count slot (1) updates to "1"; __changed__ tracking
        // keeps the unchanged label (0) and the server-driven ticks (2) out
        // of this diff.
        // ------------------------------------------------------------------
        let ev_ref = "5";
        let ev_payload = r#"{"type":"click","event":"inc","value":{}}"#;
        let ev_msg = format!(r#"["{join_ref}","{ev_ref}","{topic}","event",{ev_payload}]"#);
        ws.send_text(&ev_msg)
            .await
            .expect("rust-liveview: inc event send must succeed");

        let ev_reply = read_until(&mut ws, 16, "rust-liveview-event", |t| {
            t.contains("\"phx_reply\"") && t.contains(&format!("\"{ev_ref}\""))
        })
        .await;
        eprintln!("rust-liveview: event reply = {ev_reply}");
        assert!(
            ev_reply.contains("\"status\":\"ok\""),
            "rust-liveview: inc event reply must be status ok; got: {ev_reply}"
        );
        assert!(
            ev_reply.contains("\"diff\":{\"1\":\"1\"}"),
            "rust-liveview: inc event reply must carry a diff setting the count slot \
             to \"1\" and nothing else (label unchanged, ticks server-driven); \
             got: {ev_reply}"
        );

        // ------------------------------------------------------------------
        // Step 3: server push. No further client event is sent; the 200ms
        // send_after tick armed in mount and re-armed from handle_info must
        // push standalone `diff` frames that touch ONLY the ticks slot (2) --
        // a pure server push, no client event render.
        // ------------------------------------------------------------------
        let tick_diff = read_until(&mut ws, 32, "rust-liveview-tick-diff", |t| {
            t.contains("\"diff\"") && t.contains("\"2\":\"") && !t.contains("\"1\":") && !t.contains("\"0\":")
        })
        .await;
        eprintln!("rust-liveview: server-push tick diff = {tick_diff}");

        let _ = ws.close().await;
    });
}
