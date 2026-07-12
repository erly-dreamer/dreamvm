//! Tokenboard -- acceptance ELEMENT 5: timers both ways, one wheel underneath
//! (`docs/rust-interop/09-acceptance.md`).
//!
//! Drives the real `/tokenboard` LiveView over the real wire against a real
//! `dreamvm` daemon, exactly as `tokenboard_native_gen_server.rs` does.
//!
//! ## What is proven
//!
//! Element 5 asks for a timer armed from EACH side of the boundary, both landing
//! on the same wheel. The demo chains them so that neither can be faked:
//!
//! **1. `Env`-armed `send_after` on the Rust side.** `ExTokenize.arm_reap/2` is a
//! `#[bif(wants_env = true)]` body: it holds an `Env` and calls the VM's own
//! `send_after` verb (`crates/dreamvm-tokenboard/src/timers.rs`). No Rust thread
//! sleeps; no `tokio::time` is involved; the message is a wheel entry like every
//! `erlang:send_after/3`. When it fires, `:reap` lands in the (also Rust) pool
//! manager's mailbox and the manager reclaims the admission slot the dashboard
//! never gave back.
//!
//! **2. `{noreply, State, Timeout}` on the erly-core side.** Handling that reap,
//! the manager returns `InfoReply::ContinueTimeout` -- OTP's receive-timeout. If
//! no other message reaches the service within 100 ms, the gen_server home
//! synthesises the atom `timeout` into `handle_info`, and the manager counts it.
//!
//! ## Why the assertions are load-bearing
//!
//! Both counters move ONLY when a timer FIRES. `reaped` is incremented inside
//! the manager's `handle_info(:reap, ..)`, which cannot run unless the Rust-armed
//! `send_after` actually delivered into a BEAM mailbox; `idle_timeouts` is
//! incremented inside `handle_info(:timeout, ..)`, which cannot run unless the
//! erly-core receive-timeout actually fired. A test asserting that `arm_reap`
//! *returned a reference* would prove only that a timer was armed -- which is the
//! easy half.
//!
//! The slot going back to `in_use = 0` is the third assertion, and it is the one
//! that makes the timer load-bearing rather than instrumented: the pool manager
//! is an admission gate, so a slot that leaked is a job the dashboard can never
//! start again. The reap timer is what stops the demo wedging.
//!
//! ## The quiet window
//!
//! Between arming the reap and reading the counters the test sends NOTHING. That
//! is not politeness -- OTP's receive-timeout is cancelled by ANY message, so a
//! test that polled the manager while waiting would cancel the very timeout it
//! was waiting for and never see it fire.
//!
//! ## Gating
//!
//! `#![cfg(acceptance)]`, like every other test in this crate. Run via
//! `just acceptance`.
#![cfg(acceptance)]

use std::time::Duration;

mod harness;

use harness::start_single_daemon_no_dist_with_acceptance_app;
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
        .unwrap_or_else(|e| panic!("timers: `{event}` send failed: {e}"));

    let reply = read_until(ws, 32, &format!("timers-{event}#{ev_ref}"), |t| {
        t.contains("\"phx_reply\"") && t.contains(&format!("\"{ev_ref}\""))
    })
    .await;
    assert!(
        reply.contains("\"status\":\"ok\""),
        "timers: `{event}` must reply ok. A LiveView crash here is the interesting \
         failure -- e.g. `ExTokenize.arm_reap/2` raising `undef` would mean the \
         wants_env BIF is not in this binary's dispatch table. got: {reply}"
    );
    reply
}

/// A plain `phx-click` with no `phx-value-*` attributes.
async fn click(
    ws: &mut WsClient,
    join_ref: &str,
    topic: &str,
    ev_ref: &str,
    event: &str,
) -> String {
    click_with(ws, join_ref, topic, ev_ref, event, "{}").await
}

/// Pull `"key":<int>` out of a reply payload.
fn scrape_int(reply: &str, key: &str) -> i64 {
    let needle = format!("\"{key}\":");
    let start = reply
        .find(&needle)
        .unwrap_or_else(|| panic!("timers: no `{key}` key in reply: {reply}"))
        + needle.len();
    let rest = &reply[start..];
    let end = rest
        .find(|c: char| !c.is_ascii_digit() && c != '-')
        .unwrap_or(rest.len());
    rest[..end]
        .parse()
        .unwrap_or_else(|_| panic!("timers: unparseable `{key}` in: {reply}"))
}

/// Pull `"key":true|false` out of a reply payload.
fn scrape_bool(reply: &str, key: &str) -> bool {
    let needle = format!("\"{key}\":");
    let start = reply
        .find(&needle)
        .unwrap_or_else(|| panic!("timers: no `{key}` key in reply: {reply}"))
        + needle.len();
    reply[start..].starts_with("true")
}

#[test]
fn a_rust_armed_send_after_and_an_erly_core_receive_timeout_both_fire_on_one_wheel() {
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
        // The Phoenix supervision tree needs a beat after the daemon boots.
        tokio::time::sleep(Duration::from_secs(8)).await;

        let resp = harness::tls_client::https_get(port, "/tokenboard", &ca_pem, &cert, &key)
            .await
            .unwrap_or_else(|e| panic!("timers: dead-render GET /tokenboard failed: {e}"));
        assert_eq!(resp.status, 200, "timers: dead render must return 200");
        let html = resp.body_string();

        let id = scrape_attr(&html, "id")
            .filter(|v| v.starts_with("phx-"))
            .unwrap_or_else(|| panic!("timers: no phx-* container id: {html}"));
        let session = scrape_attr(&html, "data-phx-session")
            .unwrap_or_else(|| panic!("timers: no data-phx-session: {html}"));
        let static_tok = scrape_attr(&html, "data-phx-static")
            .unwrap_or_else(|| panic!("timers: no data-phx-static: {html}"));

        let mut ws = ws_connect(port, "/live/websocket", "vsn=2.0.0", &ca_pem, &cert, &key)
            .await
            .unwrap_or_else(|e| panic!("timers: WS upgrade failed: {e}"));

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
        .expect("timers: phx_join send must succeed");

        let join_reply = read_until(&mut ws, 16, "timers-join", |t| {
            t.contains("\"phx_reply\"") && t.contains("\"4\"")
        })
        .await;
        assert!(
            join_reply.contains("\"status\":\"ok\""),
            "timers: phx_join must be ok; got: {join_reply}"
        );

        // ==================================================================
        // BASELINE. Both counters start at zero on a fresh service: whatever
        // moves them below was moved by a timer THIS TEST armed.
        // ==================================================================
        let before = click(&mut ws, join_ref, &topic, "5", "pool_timers").await;
        eprintln!("timers: baseline = {before}");
        assert_eq!(
            scrape_int(&before, "reaped"),
            0,
            "timers: a freshly started manager has reaped nothing; got: {before}"
        );
        assert_eq!(
            scrape_int(&before, "idle_timeouts"),
            0,
            "timers: a freshly started manager has fired no receive-timeout; got: {before}"
        );

        // ==================================================================
        // LEAK A SLOT. `pool_reserve` takes an admission slot and never gives it
        // back -- exactly what a tokenizer that died mid-job would do. Without a
        // reap, this slot is gone for the life of the service.
        // ==================================================================
        let reserved = click(&mut ws, join_ref, &topic, "6", "pool_reserve").await;
        assert!(
            scrape_bool(&reserved, "admitted"),
            "timers: the first reserve must be admitted; got: {reserved}"
        );
        let stats = click(&mut ws, join_ref, &topic, "7", "pool_stats").await;
        assert_eq!(
            scrape_int(&stats, "in_use"),
            1,
            "timers: the leaked slot must be held before the reap; got: {stats}"
        );

        // ==================================================================
        // ARM THE RUST TIMER. `ExTokenize.arm_reap/2` -- a native body holding an
        // `Env` -- arms `send_after` on the VM's wheel against the Rust service.
        // The reference it hands back is a real wheel entry, which is why the
        // LiveView can assert `is_reference/1` on it.
        // ==================================================================
        let armed = click_with(
            &mut ws,
            join_ref,
            &topic,
            "8",
            "arm_reap",
            r#"{"ms":"50"}"#,
        )
        .await;
        assert!(
            scrape_bool(&armed, "armed"),
            "timers: arm_reap must return a real timer REFERENCE (the Env verb's \
             own return), not a token the demo minted; got: {armed}"
        );

        // ==================================================================
        // THE QUIET WINDOW. Send nothing: OTP's receive-timeout is cancelled by
        // any message, so polling here would cancel the very timeout under test.
        //
        //   t+50ms  the Rust-armed `send_after` delivers `:reap`
        //           -> the manager reclaims the slot and returns
        //              `{noreply, State, 100}`
        //   t+150ms no other message arrived, so the erly-core home synthesises
        //           `timeout` into handle_info -> idle_timeouts += 1
        //
        // A full second of slack covers a loaded CI box without making the
        // assertions any weaker: both counters are monotonic.
        // ==================================================================
        tokio::time::sleep(Duration::from_millis(1000)).await;

        let after = click(&mut ws, join_ref, &topic, "9", "pool_timers").await;
        eprintln!("timers: after the quiet window = {after}");

        assert!(
            scrape_int(&after, "reaped") >= 1,
            "timers: the RUST-armed send_after must have DELIVERED -- `reaped` is \
             bumped inside the manager's handle_info(:reap), which cannot run \
             unless the Env-armed wheel entry actually fired into a BEAM mailbox. \
             got: {after}"
        );
        assert!(
            scrape_int(&after, "idle_timeouts") >= 1,
            "timers: the erly-core receive-timeout must have FIRED -- `idle_timeouts` \
             is bumped inside handle_info(:timeout), which only runs if the \
             `{{noreply, State, Timeout}}` the reap returned actually armed and \
             elapsed on the same wheel. got: {after}"
        );

        // ==================================================================
        // AND THE TIMER WAS LOAD-BEARING: the leaked slot is back, so the gate
        // can admit another job. This is the assertion that would fail if the
        // reap were decoration.
        // ==================================================================
        let stats = click(&mut ws, join_ref, &topic, "10", "pool_stats").await;
        assert_eq!(
            scrape_int(&stats, "in_use"),
            0,
            "timers: the reap must RECLAIM the leaked admission slot -- otherwise the \
             dashboard's gate stays closed forever. got: {stats}"
        );
    });
}
