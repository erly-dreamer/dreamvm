//! Exercises a supervised Rust fiber through ordinary Elixir gen-server calls.
//!
//! Drives the real `/tokenboard` LiveView over the real wire against a real
//! `dreamvm` daemon, exactly as `tokenboard_native_gen_server.rs` does. The
//! fiber tier is experimental.
//!
//! `:doc_watcher` is a Rust fiber (`dreamvm-tokenboard`'s `DocWatcher`,
//! registered with `register_native_fiber!`). Its Elixir child spec is the same
//! MFA shape used by the Rust gen server:
//!
//! ```elixir
//! %{id: :doc_watcher,
//!   start: {:dreamvm, :spawn_native, [:doc_watcher, [], :doc_watcher]},
//!   restart: :permanent}
//! ```
//!
//! `TokenboardLive.mount/3` calls
//! `GenServer.call(:doc_watcher, :stats)`, so a 200 on the dead render already
//! requires the child to start and answer a plain Elixir call.
//!
//! The body blocks on `recv_timeout(250ms)` and bumps a `sweeps` counter on every
//! receive timeout, so `sweeps` climbs only while the scheduler keeps polling the
//! coroutine over wall-clock time. This test reads it twice, seconds apart, and
//! requires it to increase.
//!
//! A fiber is pinned to the OS thread of its first poll (ADR 0033). The daemon
//! moves the complete unclaimed scheduler to its final owner thread before
//! boot, then keeps boot, fiber polls, terminal close, and drop there. The sweep
//! count checks that a fiber started by the application continues to resume
//! after boot. Run this test against a debug daemon when changing fiber thread
//! ownership so debug-only checks are exercised as well.
//!
//! Calls use finite-timeout `GenServer.call/2`, including OTP's alias reply
//! form. Run with `just acceptance-test tokenboard_fiber_tier`.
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

/// The text content of `<div id="<id>">...</div>` in the dead render.
fn scrape_div(html: &str, id: &str) -> String {
    let needle = format!("id=\"{id}\">");
    let start = html
        .find(&needle)
        .unwrap_or_else(|| panic!("fiber: no div `{id}` in the dead render; body: {html}"))
        + needle.len();
    let rest = &html[start..];
    let end = rest
        .find('<')
        .unwrap_or_else(|| panic!("fiber: unterminated div `{id}`"));
    rest[..end].trim().to_string()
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

/// Send a `phx-click` event and return its `phx_reply` frame.
async fn click_with(
    ws: &mut WsClient,
    join_ref: &str,
    topic: &str,
    ev_ref: &str,
    event: &str,
    value: &str,
) -> String {
    let msg = format!(
        r#"["{join_ref}","{ev_ref}","{topic}","event",{{"type":"click","event":"{event}","value":{value}}}]"#
    );
    ws.send_text(&msg)
        .await
        .unwrap_or_else(|e| panic!("fiber: `{event}` send failed: {e}"));

    let reply = read_until(ws, 32, &format!("fiber-{event}#{ev_ref}"), |t| {
        t.contains("\"phx_reply\"") && t.contains(&format!("\"{ev_ref}\""))
    })
    .await;
    assert!(
        reply.contains("\"status\":\"ok\""),
        "fiber: `{event}` must reply ok. A LiveView crash here is the interesting \
         failure: `GenServer.call(:doc_watcher, ...)` raising means the Rust coroutine \
         did not answer a plain Elixir call. got: {reply}"
    );
    reply
}

/// Pull `"key":<int>` out of a reply payload.
fn scrape_int(reply: &str, key: &str) -> i64 {
    let needle = format!("\"{key}\":");
    let start = reply
        .find(&needle)
        .unwrap_or_else(|| panic!("fiber: no `{key}` key in reply: {reply}"))
        + needle.len();
    let rest = &reply[start..];
    let end = rest
        .find(|c: char| !c.is_ascii_digit() && c != '-')
        .unwrap_or(rest.len());
    rest[..end]
        .parse()
        .unwrap_or_else(|_| panic!("fiber: unparseable `{key}` in: {reply}"))
}

/// Pull `"key":"<string>"` out of a reply payload.
fn scrape_str(reply: &str, key: &str) -> String {
    let needle = format!("\"{key}\":\"");
    let start = reply
        .find(&needle)
        .unwrap_or_else(|| panic!("fiber: no `{key}` key in reply: {reply}"))
        + needle.len();
    let rest = &reply[start..];
    let end = rest
        .find('"')
        .unwrap_or_else(|| panic!("fiber: unterminated `{key}` in: {reply}"));
    rest[..end].to_string()
}

#[test]
fn rust_fiber_supervised_from_elixir_answers_gen_server_calls_and_keeps_being_resumed() {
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
        // ------------------------------------------------------------------
        // During the disconnected render, a 200 means `mount/3`'s
        // `GenServer.call(:doc_watcher, :stats)` was ANSWERED, which means the
        // `{:dreamvm, :spawn_native, [:doc_watcher, ...]}` child spec started a
        // coroutine under the Elixir supervisor. If the fiber had never been
        // polled -- the boot-pin bug's other face -- this call would time out and
        // the render would be a 500.
        // ------------------------------------------------------------------
        let resp = harness::tls_client::https_get(port, "/tokenboard", &ca_pem, &cert, &key)
            .await
            .unwrap_or_else(|e| panic!("fiber: dead-render GET /tokenboard failed: {e}"));
        assert_eq!(
            resp.status, 200,
            "fiber: dead render must return 200. A non-200 most likely means the \
             `:doc_watcher` child spec did not start (the fiber type is not registered \
             in this binary), or the coroutine never ran and the mount's GenServer.call \
             timed out. got {}",
            resp.status
        );
        let mut html = resp.body_string();
        let dead_sweeps: i64 = scrape_div(&html, "tb-watch-sweeps")
            .parse()
            .expect("fiber: tb-watch-sweeps must render an integer");
        if dead_sweeps == 0 {
            // Each render calls `GenServer.call(:doc_watcher, :stats)`. Polling
            // faster than SWEEP_MS would keep delivering messages and restart
            // the body's next receive timeout before it can fire. Leave the
            // mailbox quiet, then observe the result with one more render.
            tokio::time::sleep(Duration::from_millis(750)).await;
            let resp = harness::tls_client::https_get(port, "/tokenboard", &ca_pem, &cert, &key)
                .await
                .unwrap_or_else(|e| panic!("fiber: second dead-render GET failed: {e}"));
            assert_eq!(resp.status, 200, "fiber: second dead render must succeed");
            html = resp.body_string();
            let dead_sweeps: i64 = scrape_div(&html, "tb-watch-sweeps")
                .parse()
                .expect("fiber: tb-watch-sweeps must render an integer");
            assert!(
                dead_sweeps > 0,
                "fiber: the body's 250ms receive timeout did not fire during \
                 750ms of mailbox silence"
            );
        }
        let id = scrape_attr(&html, "id")
            .filter(|v| v.starts_with("phx-"))
            .unwrap_or_else(|| panic!("fiber: no phx-* container id: {html}"));
        let session = scrape_attr(&html, "data-phx-session")
            .unwrap_or_else(|| panic!("fiber: no data-phx-session: {html}"));
        let static_tok = scrape_attr(&html, "data-phx-static")
            .unwrap_or_else(|| panic!("fiber: no data-phx-static: {html}"));

        // ------------------------------------------------------------------
        // Live socket: upgrade + phx_join.
        // ------------------------------------------------------------------
        let mut ws = ws_connect(port, "/live/websocket", "vsn=2.0.0", &ca_pem, &cert, &key)
            .await
            .unwrap_or_else(|e| panic!("fiber: WS upgrade failed: {e}"));

        let join_ref = "4";
        let topic = format!("lv:{id}");
        let url = format!("https://localhost:{port}/tokenboard");
        let join_payload = format!(
            r#"{{"url":"{url}","params":{{"_csrf_token":"","_mounts":0}},"session":"{session}","static":"{static_tok}"}}"#
        );
        ws.send_text(&format!(
            r#"["{join_ref}","4","{topic}","phx_join",{join_payload}]"#
        ))
        .await
        .expect("fiber: phx_join send must succeed");

        let join_reply = read_until(&mut ws, 16, "fiber-join", |t| {
            t.contains("\"phx_reply\"") && t.contains("\"4\"")
        })
        .await;
        assert!(
            join_reply.contains("\"status\":\"ok\""),
            "fiber: phx_join must be ok; got: {join_reply}"
        );

        // ==================================================================
        // The coroutine must keep resuming, not merely remain reachable.
        //
        // Read the sweep counter twice, three seconds apart. The body's own
        // 250ms receive timeout drives it, so it climbs ONLY while the scheduler
        // keeps resuming the coroutine on its pinned thread. A fiber that is
        // reachable but never re-polled would answer both calls with the same
        // number.
        // ==================================================================
        let first = click_with(&mut ws, join_ref, &topic, "5", "watch_stats", "{}").await;
        let sweeps_1 = scrape_int(&first, "sweeps");
        let pid_1 = scrape_str(&first, "pid");
        assert_ne!(pid_1, "none", "fiber: :doc_watcher must be registered");

        tokio::time::sleep(Duration::from_secs(3)).await;

        let second = click_with(&mut ws, join_ref, &topic, "6", "watch_stats", "{}").await;
        let sweeps_2 = scrape_int(&second, "sweeps");
        assert!(
            sweeps_2 > sweeps_1,
            "fiber: the sweep count did not move ({sweeps_1} -> {sweeps_2}) across 3 \
             seconds. The coroutine's own receive timeout is not firing, i.e. the \
             scheduler has stopped resuming its body -- the fiber is a corpse that \
             still answers when poked."
        );
        assert_eq!(
            scrape_str(&second, "pid"),
            pid_1,
            "fiber: the watcher must be the SAME process across both calls -- a changed \
             pid means it crashed and was restarted between them"
        );

        // ==================================================================
        // State lives on the coroutine stack across a blocking receive.
        //
        // `docs_seen` is a plain `let mut` local in the Rust body, not a field in
        // a State struct handed back to the VM. Two `{:note, Bytes}` calls must
        // accumulate into it -- which is only possible if the same stack frame
        // survived the blocking receive between them. That is the ergonomic claim
        // the tier exists to make, asserted rather than described.
        // ==================================================================
        let noted_1 = click_with(
            &mut ws,
            join_ref,
            &topic,
            "7",
            "watch_stats",
            r#"{"note":"1200"}"#,
        )
        .await;
        assert_eq!(scrape_int(&noted_1, "docs"), 1, "fiber: first note -> 1 doc");

        let noted_2 = click_with(
            &mut ws,
            join_ref,
            &topic,
            "8",
            "watch_stats",
            r#"{"note":"800"}"#,
        )
        .await;
        assert_eq!(
            scrape_int(&noted_2, "docs"),
            2,
            "fiber: the doc count must ACCUMULATE across a blocking receive -- it is a \
             local on the coroutine stack, and the stack must survive the suspend"
        );
        assert_eq!(
            scrape_int(&noted_2, "bytes"),
            2000,
            "fiber: byte total must accumulate too (1200 + 800)"
        );
    });
}
