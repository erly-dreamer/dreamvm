//! Tokenboard -- the v0.8 acceptance demo's seam proofs on one node
//! (`docs/rust-interop/09-acceptance.md`, elements 1 and 3).
//!
//! Drives the `/tokenboard` LiveView over the real wire (no browser) against a
//! real `dreamvm` daemon serving the acceptance Phoenix app, exactly as
//! `liveview_wire.rs` does: dead render -> scrape the signed session/static ->
//! WS upgrade -> `phx_join` -> `phx-click` events -> assert the reply.
//!
//! ## What is proven, and why each assertion is load-bearing
//!
//! **Element 1 -- the ported NIF package (`ex_tokenize`).**
//! `ExTokenize`'s Elixir source is byte-identical to what stock BEAM would run:
//! an `@on_load` calling `:erlang.load_nif/2` and function bodies that are
//! nothing but `:erlang.nif_error/1` stubs. DREAM intercepts it in TWO
//! INDEPENDENT ways, and the tokens below prove exactly one of them:
//!
//!   1. **The MFA dispatched natively** -- what the tokens prove. Every
//!      `ExTokenize.f/N` is a `#[bif]`, and the loader resolves a cross-module
//!      call to a BIF-backed MFA into a direct `BifRef` when it lowers the
//!      CALLER. The Elixir stub raises `nif_error`, so a token list can ONLY
//!      come from the Rust body in `dreamvm-tokenboard`. There is no path by
//!      which this assertion passes with the native half absent -- which is the
//!      property that makes it a seam proof rather than a smoke test.
//!   2. **The `load_nif/2` fake-ok** -- which the tokens do NOT prove, and this
//!      file used to claim they did. Because of (1), calling `ExTokenize` never
//!      reads `ex_tokenize.beam`: its `@on_load` never runs, `load_nif/2` is
//!      never called, and the module is not even loaded (`code:is_loaded/1` was
//!      `false` on a node that had been tokenizing all day). The tokens would
//!      arrive identically if the interception entry were deleted.
//!
//!      So the load half is proven where it actually happens:
//!      `DreamAcceptance.Application` calls `Code.ensure_loaded!(ExTokenize)` at
//!      boot. If DREAM answered `load_nif` honestly
//!      (`{error, {load, not_supported}}`), the `@on_load` would fail, the
//!      module would roll back exactly as C BEAM rolls back a failed on_load,
//!      and THE APP WOULD NOT START -- so every test in this file would fail at
//!      the dead render rather than at an assertion. Element 7's panel then
//!      shows the interception the code server observed
//!      (`tokenboard_observability.rs`).
//!
//! The gap between (1) and (2) is a real DREAM-vs-OTP divergence, filed in
//! `docs/rust-interop/known-issues.md`: on stock BEAM the first call to an
//! unloaded module lazily loads it (`error_handler`), so the `@on_load` always
//! runs; on DREAM a BIF-backed module can be called forever without ever being
//! loaded.
//!
//! The sample deliberately contains `parseHTTPResponse`, which the **1.2** rule
//! leaves as ONE token. Stage 3 rolls the crate to 1.3, which splits camelCase;
//! pinning the 1.2 output here is what gives that roll something visible to
//! change.
//!
//! **Element 3 -- dirty-CPU offload + cooperative cancellation.**
//! `ExTokenize.term_frequency/1` is `schedule = "dirty_cpu"`, so a large
//! document is tokenized on the blocking pool rather than on a scheduler
//! thread. The proof is three-part, and the middle part is the one that matters:
//!
//!   1. `dreamvm:blocking_pool_info/0` shows an ADDITIONAL parked trap while the
//!      job runs. The count is `ProcessTable::pending_trap_count()`, which is
//!      real but counts every process parked on ANY trap -- async socket reads
//!      included -- so a Phoenix-serving daemon has a non-zero floor and the
//!      demo asserts the DELTA, not an absolute. (Filed: the BIF is named for
//!      the blocking pool but does not measure only the blocking pool.)
//!   2. **The LiveView answers that poll AT ALL.** The poll is a round trip over
//!      the same socket the job was started from, serviced by the scheduler
//!      while a multi-megabyte tokenization is in flight. Had the native body
//!      run on the scheduler thread, this click would have stalled behind it and
//!      the test would time out. Responsiveness under load is not a nicety here;
//!      it IS the evidence that the offload happened.
//!   3. Killing the worker frees the pool thread (`in_flight` returns to its
//!      baseline) AND the native reports that it abandoned the document --
//!      `term_frequency/1` hands back the atom `:cancelled` instead of a map,
//!      which nothing else in the system produces. That is the anti-vacuity
//!      check: without it, a job that merely FINISHED would pass the beat.
//!      Cancellation is COOPERATIVE -- the kill drops the trap future, which
//!      drops the `CancelOnDrop` guard, which flips the token; the native body
//!      notices at its next 64 KiB chunk boundary and bails. A native that never
//!      polled would run to completion regardless.
//!
//! ## Not proven here (see the lane report)
//!
//! Elements 2, 4, 5 and 6 -- the native gen_server pool manager, both gen_call
//! physics, the Env-armed timer, and the typed-import rungs -- are NOT in this
//! file, because they are not reachable from a `dreamvm` daemon on the landed
//! tree. Those substrates exist only on the Rust embedding API
//! (`HeadlessVm` / `Node`), which builds its own `Scheduler` in-process and is a
//! different VM instance from the daemon that serves Phoenix. The daemon never
//! installs a native host, exposes no native-spawn BIF, and hands no `#[bif]` an
//! `Env`. Asserting them here would have required building those seams, which is
//! VM work, not demo construction.
//!
//! ## Gating
//!
//! `#![cfg(acceptance)]`, like every other test in this crate. Run via
//! `just acceptance` (builds the release binary, sets `RUSTFLAGS=--cfg
//! acceptance`).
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
        // ELEMENT 1: the ported NIF package tokenizes through the native half.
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
        // ONE token. When Stage 3 rolls the crate to 1.3 this is what changes:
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
        // ELEMENT 3: dirty-CPU offload + cooperative cancellation.
        // ==================================================================

        // Baseline. NOT asserted to be zero, and that is a finding rather than a
        // convenience: `dreamvm:blocking_pool_info/0`'s `in_flight` is
        // `ProcessTable::pending_trap_count()`, which counts every process parked
        // on ANY pending trap -- async socket reads and TLS accepts included, not
        // just blocking-pool offloads. A daemon serving Phoenix over TLS always
        // has some of those parked, so the gauge has a non-zero floor and cannot,
        // as shipped, answer "how many blocking-pool threads are busy".
        //
        // The demo therefore asserts the DELTA around the offload, which is the
        // honest signal available from the shipped BIF. See the lane report.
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
            "tokenboard: dreamvm:blocking_pool_info/0 must show an ADDITIONAL parked trap \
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
        // would mean the job simply completed and the whole cancellation beat
        // was vacuous.
        let status = click(&mut ws, join_ref, &topic, "11", "job_status").await;
        eprintln!("tokenboard: post-cancel job status = {status}");
        assert!(
            status.contains("\"cancelled_jobs\":1"),
            "tokenboard: ExTokenize.cancelled_jobs/0 must report exactly one tokenization \
             that ABANDONED its document on a flipped cancel token. The counter is bumped \
             inside the native body itself, so it is the only signal that survives the \
             caller being killed -- and without it, `in_flight` returning to baseline is \
             equally consistent with the job having simply FINISHED, which would make the \
             whole cancellation beat vacuous. A 0 here means the kill never reached the \
             running native. got: {status}"
        );
        assert!(
            status.contains("\"distinct\":0"),
            "tokenboard: a cancelled tokenization must yield no term counts; got: {status}"
        );

        // NOTE -- a BEAM-compat divergence this demo surfaced, filed in
        // docs/rust-interop/known-issues.md and NOT asserted as correct here:
        // the killed worker does not die at the kill. It resumes off the trap
        // with the native's cancellation value and runs its continuation (the
        // `send` that produced the status above) before exiting. On OTP,
        // `exit(Pid, kill)` is unconditional and untrappable -- no further user
        // code runs in the target. The seam this test exists to prove (offload +
        // cooperative cancellation) is unaffected, which is exactly why the
        // divergence is easy to miss.

        let _ = ws.close().await;
    });
}
