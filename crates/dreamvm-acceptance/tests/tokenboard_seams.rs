//! Exercises NIF-shaped dispatch, dirty CPU work, and cancellation through the
//! Tokenboard LiveView.
//!
//! The test starts a real DREAM daemon, performs the disconnected render,
//! upgrades to a LiveView WebSocket, joins the view, and drives click events.
//! `ExTokenize` has an ordinary `load_nif/2` wrapper whose callable bodies come
//! from the linked `dreamvm-tokenboard` crate. A successful tokenization checks
//! both module loading and native dispatch.
//!
//! The large-document path checks that work appears in the blocking-pool count
//! while the LiveView remains responsive. Killing the worker must return the
//! count to its baseline and increment the native cancellation counter. Native
//! cancellation is cooperative and is observed at 64 KiB chunk boundaries.
//!
//! Run with `just acceptance-test tokenboard_seams`.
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
        .unwrap_or_else(|e| panic!("tokenboard: `{event}` send failed: {e}"));

    let reply = read_until(ws, 32, &format!("tokenboard-{event}#{ev_ref}"), |t| {
        t.contains("\"phx_reply\"") && t.contains(&format!("\"{ev_ref}\""))
    })
    .await;
    assert!(
        reply.contains("\"status\":\"ok\""),
        "tokenboard: `{event}` must reply ok; got: {reply}"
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

/// Pull `"in_flight":<n>` out of a `poll_pool` reply.
fn scrape_in_flight(reply: &str) -> i64 {
    let needle = "\"in_flight\":";
    let start = reply
        .find(needle)
        .unwrap_or_else(|| panic!("tokenboard: no in_flight key in poll reply: {reply}"))
        + needle.len();
    let rest = &reply[start..];
    let end = rest
        .find(|c: char| !c.is_ascii_digit() && c != '-')
        .unwrap_or(rest.len());
    rest[..end]
        .parse()
        .unwrap_or_else(|_| panic!("tokenboard: unparseable in_flight in: {reply}"))
}

#[test]
fn tokenboard_ported_nif_package_and_dirty_offload_with_cancellation() {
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
        // Dead render: GET /tokenboard and scrape the LiveView tokens.
        //
        // Reaching a 200 already proves the `ex_tokenize` @on_load committed:
        // TokenboardLive calls `ExTokenize.version/0` in `mount/3`, which runs
        // on the dead render too. A rolled-back module would `undef` here.
        // ------------------------------------------------------------------
        let resp = harness::tls_client::https_get(port, "/tokenboard", &ca_pem, &cert, &key)
            .await
            .unwrap_or_else(|e| panic!("tokenboard: dead-render GET /tokenboard failed: {e}"));
        assert_eq!(
            resp.status, 200,
            "tokenboard: dead render must return 200 -- a non-200 most likely means \
             ExTokenize's @on_load rolled the module back (`undef` in mount), i.e. the \
             load_nif interception entry is missing; got {}",
            resp.status
        );
        let html = resp.body_string();
        assert!(
            html.contains("id=\"tb-version\""),
            "tokenboard: dead render must contain the version marker; body: {html}"
        );
        // The native `ExTokenize.version/0` rendered its answer into the dead
        // render. The Elixir stub for that MFA raises `nif_error`, so this
        // string can only have come from the Rust body.
        assert!(
            html.contains("1.2.0"),
            "tokenboard: dead render must carry the native ExTokenize.version/0 answer \
             (1.2.0); body: {html}"
        );

        let id = scrape_attr(&html, "id")
            .filter(|v| v.starts_with("phx-"))
            .unwrap_or_else(|| panic!("tokenboard: no phx-* container id: {html}"));
        let session = scrape_attr(&html, "data-phx-session")
            .unwrap_or_else(|| panic!("tokenboard: no data-phx-session: {html}"));
        let static_tok = scrape_attr(&html, "data-phx-static")
            .unwrap_or_else(|| panic!("tokenboard: no data-phx-static: {html}"));

        // ------------------------------------------------------------------
        // Live socket: upgrade + phx_join on lv:<id>.
        // ------------------------------------------------------------------
        let mut ws = ws_connect(port, "/live/websocket", "vsn=2.0.0", &ca_pem, &cert, &key)
            .await
            .unwrap_or_else(|e| panic!("tokenboard: WS upgrade failed: {e}"));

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
        .expect("tokenboard: phx_join send must succeed");

        let join_reply = read_until(&mut ws, 16, "tokenboard-join", |t| {
            t.contains("\"phx_reply\"") && t.contains("\"4\"")
        })
        .await;
        assert!(
            join_reply.contains("\"status\":\"ok\""),
            "tokenboard: phx_join must be ok; got: {join_reply}"
        );

        // ==================================================================
        // The NIF-shaped package tokenizes through its linked Rust body.
        // ==================================================================
        let reply = click(&mut ws, join_ref, &topic, "5", "tokenize_sample").await;
        eprintln!("tokenboard: tokenize reply = {reply}");

        // The 1.2 rule: whitespace is the only separator.
        for token in [
            "the",
            "quick",
            "brown",
            "fox",
            "jumps",
            "over",
            "lazy",
            "dog",
        ] {
            assert!(
                reply.contains(&format!("\"{token}\"")),
                "tokenboard: native tokenize must yield `{token}`; got: {reply}"
            );
        }

        // THE version-sensitive assertion. Under 1.2 a camelCase identifier is
        // one token under the whitespace-only rule:
        // `parseHTTPResponse` becomes `parse` / `HTTP` / `Response`.
        assert!(
            reply.contains("\"parseHTTPResponse\""),
            "tokenboard: the 1.2 rule must leave camelCase as ONE token \
             (this is the assertion the 1.3 roll flips); got: {reply}"
        );
        assert!(
            reply.contains("\"version\":\"1.2.0\""),
            "tokenboard: the tokenizing node must report the 1.2 rule; got: {reply}"
        );

        // ==================================================================
        // Dirty CPU offload and cooperative cancellation.
        // ==================================================================

        // Take a baseline rather than assuming the whole node is otherwise idle.
        // Async socket/TLS traps no longer inflate this gauge, but another genuine
        // blocking closure may overlap the sample.
        let baseline = scrape_in_flight(&click(&mut ws, join_ref, &topic, "6", "poll_pool").await);
        eprintln!("tokenboard: in_flight baseline (idle daemon) = {baseline}");

        // Start a 48 MB tokenization. It runs in a spawned worker, which parks
        // on a trap while the blocking pool chews through the document. The
        // value object is what a browser builds from the button's
        // `phx-value-mb` attribute.
        let started = click_with(
            &mut ws,
            join_ref,
            &topic,
            "7",
            "start_job",
            r#"{"mb":"48"}"#,
        )
        .await;
        assert!(
            started.contains("\"started\":true"),
            "tokenboard: start_job must confirm; got: {started}"
        );

        // Poll until the offload is observable. Each poll is a full round trip
        // over the LiveView socket -- SERVICED WHILE THE TOKENIZER RUNS. If the
        // native body were on a scheduler thread, these clicks would stall
        // behind it and this loop would exhaust its budget instead of seeing a
        // parked trap.
        let mut peak = baseline;
        for n in 0..40 {
            let reply = click(&mut ws, join_ref, &topic, &format!("8-{n}"), "poll_pool").await;
            peak = peak.max(scrape_in_flight(&reply));
            if peak > baseline {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert!(
            peak > baseline,
            "tokenboard: dreamvm:blocking_pool_info/0 must show an ADDITIONAL blocking closure \
             while the 48MB tokenization runs (baseline {baseline}, peak {peak}). It did \
             not, which means the dirty-CPU body never offloaded -- it ran inline on the \
             scheduler thread. The offload gate needs BOTH the multi-thread daemon runtime \
             and scheduler attribution."
        );
        eprintln!("tokenboard: in_flight peaked at {peak} during the offload (baseline {baseline})");

        // Kill the worker mid-offload. This drops the trap future, dropping the
        // CancelOnDrop guard, flipping the native's cancel token.
        let cancelled = click(&mut ws, join_ref, &topic, "9", "cancel_job").await;
        assert!(
            cancelled.contains("\"cancelled\":true"),
            "tokenboard: cancel_job must confirm the kill; got: {cancelled}"
        );

        // The pool thread must come back. The native bails at its next 64 KiB
        // chunk boundary -- cooperatively, which is why this is a bounded poll
        // and not an instantaneous assertion.
        let mut freed = false;
        for n in 0..60 {
            let reply = click(&mut ws, join_ref, &topic, &format!("10-{n}"), "poll_pool").await;
            if scrape_in_flight(&reply) <= baseline {
                freed = true;
                eprintln!("tokenboard: pool thread freed after {n} poll(s)");
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        assert!(
            freed,
            "tokenboard: killing the request must free the blocking-pool thread -- \
             in_flight never fell back to its {baseline} baseline. Cancellation is \
             cooperative: the kill drops the trap future, dropping the CancelOnDrop guard, \
             flipping the token; ex_tokenize checks it every 64 KiB. A stuck in_flight \
             means either the token never flipped or the native stopped checkpointing."
        );

        // ---- The anti-vacuity check -------------------------------------
        // A pool thread that frees itself because the job FINISHED proves
        // nothing about cancellation. So assert on what the native actually
        // handed back: `term_frequency/1` returns a MAP when it tokenizes a
        // whole document, and the atom `:cancelled` only when it observed its
        // cancel token flip at a 64 KiB chunk boundary. Nothing else in the
        // system produces that atom.
        //
        // `last_result == "cancelled"` is therefore direct, positive evidence
        // that the kill propagated all the way into the running native body:
        // trap future dropped -> CancelOnDrop dropped -> token flipped ->
        // ex_tokenize checkpointed and abandoned the document. A `"map"` here
        // would mean the job simply completed before cancellation was observed.
        let status = click(&mut ws, join_ref, &topic, "11", "job_status").await;
        eprintln!("tokenboard: post-cancel job status = {status}");
        assert!(
            status.contains("\"cancelled_jobs\":1"),
            "tokenboard: ExTokenize.cancelled_jobs/0 must report exactly one tokenization \
             that ABANDONED its document on a flipped cancel token. The counter is bumped \
             inside the native body itself, so it is the only signal that survives the \
             caller being killed -- and without it, `in_flight` returning to baseline is \
             equally consistent with the job having simply FINISHED, which would make the \
             cancellation check inconclusive. A 0 here means the kill never reached the \
             running native. got: {status}"
        );
        assert!(
            status.contains("\"distinct\":0"),
            "tokenboard: a cancelled tokenization must yield no term counts; got: {status}"
        );

        let _ = ws.close().await;
    });
}
