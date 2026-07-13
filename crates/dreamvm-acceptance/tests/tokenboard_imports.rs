//! Exercises typed inline imports from a native hot path into live Elixir code.
//!
//! `ExTokenize.score/1` calls `DreamAcceptance.Rules.weight/1` once per token.
//! The scoring policy is imported into Rust as a typed
//! `#[import(inline)]` (`dreamvm-tokenboard::rules`): the callee runs on the
//! caller's process, on the caller's reductions, with no process hop and no
//! message round trip.
//!
//! The expected score is computed from the Elixir policy. The
//! stopword list, the length thresholds, and the camelCase token's weight all
//! live in `rules.ex`, so the assertion also checks target resolution and
//! argument conversion.
//!
//! `ExTokenize.score_suspending/1` imports an Elixir function that blocks in a
//! `receive`. An inline callee runs on the caller's own stack, so it has nowhere
//! to park. The VM must raise the catchable
//! `error:{inline_apply_suspended, {M, F, A}}`, which the import host types as
//! `ImportError::InlineSuspended` and the native body reports as
//! `{:error, :inline_apply_suspended}`.
//!
//! The final call checks that the daemon still serves ordinary imports after
//! that error. Run with `just acceptance-test tokenboard_imports`.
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
async fn click(
    ws: &mut WsClient,
    join_ref: &str,
    topic: &str,
    ev_ref: &str,
    event: &str,
) -> String {
    let msg = format!(
        r#"["{join_ref}","{ev_ref}","{topic}","event",{{"type":"click","event":"{event}","value":{{}}}}]"#
    );
    ws.send_text(&msg)
        .await
        .unwrap_or_else(|e| panic!("imports: `{event}` send failed: {e}"));

    let reply = read_until(ws, 32, &format!("imports-{event}#{ev_ref}"), |t| {
        t.contains("\"phx_reply\"") && t.contains(&format!("\"{ev_ref}\""))
    })
    .await;
    assert!(
        reply.contains("\"status\":\"ok\""),
        "imports: `{event}` must reply ok. An `undef` here would mean the import's \
         target is not exported (a boot-validation miss); a hang would mean an inline \
         callee suspended without the inline-suspension error, which would deadlock the \
         contract exists to prevent. got: {reply}"
    );
    reply
}

/// Pull `"key":<int>` out of a reply payload.
fn scrape_int(reply: &str, key: &str) -> i64 {
    let needle = format!("\"{key}\":");
    let start = reply
        .find(&needle)
        .unwrap_or_else(|| panic!("imports: no `{key}` key in reply: {reply}"))
        + needle.len();
    let rest = &reply[start..];
    let end = rest
        .find(|c: char| !c.is_ascii_digit() && c != '-')
        .unwrap_or(rest.len());
    rest[..end]
        .parse()
        .unwrap_or_else(|_| panic!("imports: unparseable `{key}` in: {reply}"))
}

/// Pull `"key":true|false` out of a reply payload.
fn scrape_bool(reply: &str, key: &str) -> bool {
    let needle = format!("\"{key}\":");
    let start = reply
        .find(&needle)
        .unwrap_or_else(|| panic!("imports: no `{key}` key in reply: {reply}"))
        + needle.len();
    reply[start..].starts_with("true")
}

/// The score the ELIXIR policy assigns to the sample document.
///
/// `"the quick brown fox parseHTTPResponse jumps over the lazy dog"` under the
/// 1.2 tokenizer is: the(0) quick(2) brown(2) fox(1) parseHTTPResponse(3)
/// jumps(2) over(1) the(0) lazy(1) dog(1) = 13. Every one of those numbers comes
/// out of `rules.ex`, which is why a wrong total means the import did not reach
/// the policy it claims to.
const EXPECTED_SCORE: i64 = 13;

#[test]
fn a_native_hot_path_calls_live_elixir_policy_and_rejects_inline_suspension() {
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
        tokio::time::sleep(Duration::from_secs(8)).await;

        let resp = harness::tls_client::https_get(port, "/tokenboard", &ca_pem, &cert, &key)
            .await
            .unwrap_or_else(|e| panic!("imports: dead-render GET /tokenboard failed: {e}"));
        assert_eq!(resp.status, 200, "imports: dead render must return 200");
        let html = resp.body_string();

        let id = scrape_attr(&html, "id")
            .filter(|v| v.starts_with("phx-"))
            .unwrap_or_else(|| panic!("imports: no phx-* container id: {html}"));
        let session = scrape_attr(&html, "data-phx-session").expect("session token");
        let static_tok = scrape_attr(&html, "data-phx-static").expect("static token");

        let mut ws = ws_connect(port, "/live/websocket", "vsn=2.0.0", &ca_pem, &cert, &key)
            .await
            .unwrap_or_else(|e| panic!("imports: WS upgrade failed: {e}"));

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
        .expect("imports: phx_join send must succeed");

        let join_reply = read_until(&mut ws, 16, "imports-join", |t| {
            t.contains("\"phx_reply\"") && t.contains("\"4\"")
        })
        .await;
        assert!(
            join_reply.contains("\"status\":\"ok\""),
            "imports: phx_join must be ok; got: {join_reply}"
        );

        // ==================================================================
        // A native loop calls an Elixir policy function
        // once per token, on the caller's own reductions.
        // ==================================================================
        let scored = click(&mut ws, join_ref, &topic, "5", "score").await;
        eprintln!("imports: score = {scored}");

        assert_eq!(
            scrape_int(&scored, "score"),
            EXPECTED_SCORE,
            "imports: the score must be the one the ELIXIR policy produces. Every term \
             in it (the stopword list, the length thresholds, the camelCase token's \
             weight) lives in rules.ex, so this number cannot come back unless a native \
             hot loop really did call live Elixir code, once per token, with a correctly \
             encoded binary argument. got: {scored}"
        );

        // ==================================================================
        // The imported Elixir body blocks in a `receive`,
        // and an inline callee has nowhere to park -- so the VM must raise the
        // catchable, NAMED `inline_apply_suspended` rather than deadlocking a
        // scheduler thread or killing the caller with an opaque reason.
        // ==================================================================
        let faulted = click(&mut ws, join_ref, &topic, "6", "score_suspending").await;
        eprintln!("imports: inline-suspension probe = {faulted}");

        assert!(
            scrape_bool(&faulted, "faulted"),
            "imports: an inline callee that SUSPENDS must raise the catchable, named \
             inline-suspension error. Reaching this assertion at all means the VM did not \
             deadlock; the flag proves the reason that came back was \
             `inline_apply_suspended` and not something the author cannot act on. \
             got: {faulted}"
        );

        // ==================================================================
        // The scheduler that ran the suspending callee is still serving, and
        // the ordinary import still works after the error. One invalid inline
        // call must not leave the node unusable.
        // ==================================================================
        let again = click(&mut ws, join_ref, &topic, "7", "score").await;
        assert_eq!(
            scrape_int(&again, "score"),
            EXPECTED_SCORE,
            "imports: after the inline-suspension error, the ordinary inline import must still work. \
             A scheduler left wedged by the suspended callee would show up here. \
             got: {again}"
        );
    });
}
