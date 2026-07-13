//! Exercises an Elixir-supervised Rust gen server through the Tokenboard
//! LiveView.
//!
//! `:pool_manager` is a Rust `TypedGenServer` registered by the linked
//! `dreamvm-tokenboard` crate. The Elixir application starts it with an ordinary
//! MFA child spec:
//!
//! ```elixir
//! %{id: :pool_manager,
//!   start: {:dreamvm, :spawn_native, [:pool_manager, 2, :pool_manager]},
//!   restart: :permanent}
//! ```
//!
//! Calls use `GenServer.call/2`, including its finite-timeout alias reply form.
//! A default `GenServer.call/2` does not send a bare monitor ref.
//! OTP's `gen:do_call/4` reserves that for the local-`infinity` clause; with a
//! finite timeout it resolves the name to a pid and takes the ALIAS clause,
//! sending `{'$gen_call', {self(), [alias|Mref]}, Request}` and expecting a
//! reply tagged `{[alias|Mref], Reply}` (`lib/stdlib/src/gen.erl:233-281`).
//!
//! The assertions cover the Elixir-provided capacity, admission and refusal,
//! and supervisor restart. After the process is killed, both its registered pid
//! and its Rust-side incarnation counter must change.
//!
//! Run with `just acceptance-test tokenboard_native_gen_server`.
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
///
/// `value` is the JSON object a real browser would build from the button's
/// `phx-value-*` attributes -- `{}` for a plain button.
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
        .unwrap_or_else(|e| panic!("pool: `{event}` send failed: {e}"));

    let reply = read_until(ws, 32, &format!("pool-{event}#{ev_ref}"), |t| {
        t.contains("\"phx_reply\"") && t.contains(&format!("\"{ev_ref}\""))
    })
    .await;
    assert!(
        reply.contains("\"status\":\"ok\""),
        "pool: `{event}` must reply ok. A LiveView crash here is the interesting \
         failure: `GenServer.call(:pool_manager, ...)` raising means the Rust service \
         did not answer a plain Elixir call. got: {reply}"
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
        .unwrap_or_else(|| panic!("pool: no `{key}` key in reply: {reply}"))
        + needle.len();
    let rest = &reply[start..];
    let end = rest
        .find(|c: char| !c.is_ascii_digit() && c != '-')
        .unwrap_or(rest.len());
    rest[..end]
        .parse()
        .unwrap_or_else(|_| panic!("pool: unparseable `{key}` in: {reply}"))
}

/// Pull `"key":"<string>"` out of a reply payload.
fn scrape_str(reply: &str, key: &str) -> String {
    let needle = format!("\"{key}\":\"");
    let start = reply
        .find(&needle)
        .unwrap_or_else(|| panic!("pool: no `{key}` key in reply: {reply}"))
        + needle.len();
    let rest = &reply[start..];
    let end = rest
        .find('"')
        .unwrap_or_else(|| panic!("pool: unterminated `{key}` in: {reply}"));
    rest[..end].to_string()
}

/// Pull `"key":true|false` out of a reply payload.
fn scrape_bool(reply: &str, key: &str) -> bool {
    let needle = format!("\"{key}\":");
    let start = reply
        .find(&needle)
        .unwrap_or_else(|| panic!("pool: no `{key}` key in reply: {reply}"))
        + needle.len();
    reply[start..].starts_with("true")
}

#[test]
fn rust_gen_server_supervised_from_elixir_answers_plain_gen_server_calls_and_restarts() {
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

        // ------------------------------------------------------------------
        // Dead render. Reaching 200 already proves a great deal: TokenboardLive's
        // `mount/3` issues `GenServer.call(:pool_manager, :stats)`, so a 200 means
        //
        //   (a) the `{:dreamvm, :spawn_native, ...}` child spec STARTED -- if the
        //       BIF had raised or answered `{:error, _}`, the Elixir supervisor
        //       would have failed to boot the app, and
        //   (b) the Rust service ANSWERED a plain Elixir GenServer.call.
        //
        // A crash in either is a 500 here, not a subtle wrong value.
        // ------------------------------------------------------------------
        let resp = harness::tls_client::https_get(port, "/tokenboard", &ca_pem, &cert, &key)
            .await
            .unwrap_or_else(|e| panic!("pool: dead-render GET /tokenboard failed: {e}"));
        assert_eq!(
            resp.status, 200,
            "pool: dead render must return 200. A non-200 most likely means the \
             `:pool_manager` child spec did not start (dreamvm:spawn_native/3 failed, \
             e.g. the native child type is not registered in this binary) or the Rust \
             service did not answer `mount`'s GenServer.call. got {}",
            resp.status
        );
        let html = resp.body_string();

        let id = scrape_attr(&html, "id")
            .filter(|v| v.starts_with("phx-"))
            .unwrap_or_else(|| panic!("pool: no phx-* container id: {html}"));
        let session = scrape_attr(&html, "data-phx-session")
            .unwrap_or_else(|| panic!("pool: no data-phx-session: {html}"));
        let static_tok = scrape_attr(&html, "data-phx-static")
            .unwrap_or_else(|| panic!("pool: no data-phx-static: {html}"));

        // ------------------------------------------------------------------
        // Live socket: upgrade + phx_join.
        // ------------------------------------------------------------------
        let mut ws = ws_connect(port, "/live/websocket", "vsn=2.0.0", &ca_pem, &cert, &key)
            .await
            .unwrap_or_else(|e| panic!("pool: WS upgrade failed: {e}"));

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
        .expect("pool: phx_join send must succeed");

        let join_reply = read_until(&mut ws, 16, "pool-join", |t| {
            t.contains("\"phx_reply\"") && t.contains("\"4\"")
        })
        .await;
        assert!(
            join_reply.contains("\"status\":\"ok\""),
            "pool: phx_join must be ok; got: {join_reply}"
        );

        // ==================================================================
        // A plain GenServer.call reaches the Rust service, and the
        // Elixir child spec's init argument reached its `init/1`.
        // ==================================================================
        let stats = click(&mut ws, join_ref, &topic, "5", "pool_stats").await;
        eprintln!("pool: initial stats = {stats}");

        assert_eq!(
            scrape_int(&stats, "capacity"),
            2,
            "pool: the capacity must be the `2` the ELIXIR child spec passed as \
             spawn_native's init argument, showing that a value configured in Elixir \
             crossed start_link into a Rust init/1. got: {stats}"
        );
        assert_eq!(
            scrape_int(&stats, "in_use"),
            0,
            "pool: a freshly started manager holds no slots; got: {stats}"
        );
        let first_incarnation = scrape_int(&stats, "incarnation");
        assert_eq!(
            first_incarnation, 1,
            "pool: the first start of the service is incarnation 1; got: {stats}"
        );

        let first_pid = scrape_str(&stats, "pid");
        assert!(
            first_pid.starts_with("#PID<"),
            "pool: :pool_manager must be a registered process; got {first_pid}"
        );
        eprintln!("pool: the Rust gen_server is registered as {first_pid}");

        // ==================================================================
        // The service is an admission gate. Rust decides whether the
        // Elixir side gets to run.
        // ==================================================================
        let r1 = click(&mut ws, join_ref, &topic, "6", "pool_reserve").await;
        assert!(
            scrape_bool(&r1, "admitted"),
            "pool: slot 1 of 2 must be admitted; got: {r1}"
        );
        assert_eq!(scrape_int(&r1, "in_use"), 1);

        let r2 = click(&mut ws, join_ref, &topic, "7", "pool_reserve").await;
        assert!(
            scrape_bool(&r2, "admitted"),
            "pool: slot 2 of 2 must be admitted; got: {r2}"
        );
        assert_eq!(scrape_int(&r2, "in_use"), 2);

        // THE gate. The Rust service refuses, and the LiveView obeys.
        let r3 = click(&mut ws, join_ref, &topic, "8", "pool_reserve").await;
        assert!(
            !scrape_bool(&r3, "admitted"),
            "pool: the THIRD reservation must be REFUSED -- the Rust service is at its \
             capacity of 2. Elixir must honor the Rust service's refusal: \
             the Elixir side's control flow is decided by a Rust reply, so a stubbed-out \
             or absent service cannot pass it. got: {r3}"
        );

        // ...and the refusal is enforced where it counts: `start_job` will not
        // spawn a tokenizer while the manager is full.
        let refused = click_with(
            &mut ws,
            join_ref,
            &topic,
            "9",
            "start_job",
            r#"{"mb":"48"}"#,
        )
        .await;
        assert!(
            !scrape_bool(&refused, "started"),
            "pool: start_job must NOT start a tokenization while the Rust manager is at \
             capacity -- the gate has to actually gate, not just report. got: {refused}"
        );

        // ==================================================================
        // Kill the native process and wait for the
        // ELIXIR supervisor stand a fresh one back up.
        // ==================================================================
        let killed = click(&mut ws, join_ref, &topic, "10", "pool_kill").await;
        assert!(
            scrape_bool(&killed, "killed"),
            "pool: the kill must land on a live pid; got: {killed}"
        );
        eprintln!("pool: killed {}", scrape_str(&killed, "was"));

        // The exit has to cross from the Rust process to the BEAM supervisor over
        // the ordinary link fabric (spawn_native is start_link-shaped), and the
        // supervisor has to run its restart. Poll for the NEW pid.
        let mut second_pid = String::new();
        for n in 0..60 {
            let reply = click(&mut ws, join_ref, &topic, &format!("11-{n}"), "pool_pid").await;
            let pid = scrape_str(&reply, "pid");
            if pid != first_pid && pid != "none" {
                second_pid = pid;
                eprintln!("pool: supervisor restarted the native child after {n} poll(s)");
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        assert!(
            !second_pid.is_empty(),
            "pool: the Elixir supervisor never restarted the killed Rust child. \
             :pool_manager is still {first_pid} (or unregistered). This means the exit \
             signal did not reach the BEAM supervisor over the link that \
             dreamvm:spawn_native/3 establishes -- the supervision is decorative, not real."
        );

        // ==================================================================
        // The restart must run `init` again on a fresh service.
        //
        // A changed pid alone is weak evidence (it is also what a re-registration
        // would look like). The incarnation counter is bumped INSIDE the Rust
        // `init`, so 1 -> 2 shows that the supervisor constructed a new
        // native service rather than handing back a survivor, and that its state
        // is fresh rather than carried over.
        // ==================================================================
        let after = click(&mut ws, join_ref, &topic, "12", "pool_stats").await;
        eprintln!("pool: post-restart stats = {after}");

        assert_eq!(
            scrape_int(&after, "incarnation"),
            first_incarnation + 1,
            "pool: the restarted service must report a FRESH incarnation. The counter is \
             bumped inside the Rust init/1, so this is what distinguishes a real \
             supervisor restart (init ran again) from the name merely resolving to some \
             surviving process. got: {after}"
        );
        assert_eq!(
            scrape_int(&after, "in_use"),
            0,
            "pool: a restarted service starts with fresh state -- the two slots the old \
             incarnation held are gone with it, exactly as a restarted Elixir gen_server's \
             state would be. got: {after}"
        );
        assert_eq!(
            scrape_int(&after, "capacity"),
            2,
            "pool: the restarted child was started from the SAME child spec, so its init \
             argument is the same 2; got: {after}"
        );

        // And it is a working service, not just a registered name: the gate is open
        // again because the restart cleared the slots.
        let after_reserve = click(&mut ws, join_ref, &topic, "13", "pool_reserve").await;
        assert!(
            scrape_bool(&after_reserve, "admitted"),
            "pool: the restarted Rust service must answer calls and admit again; got: {after_reserve}"
        );

        let _ = ws.close().await;
    });
}
