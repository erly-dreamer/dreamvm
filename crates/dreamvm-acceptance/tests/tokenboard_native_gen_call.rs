//! Tokenboard -- acceptance ELEMENT 4(b): a native gen_call round trip over the
//! NATIVE AWAIT seam (`docs/rust-interop/09-acceptance.md`, `04-messaging.md`).
//!
//! This is the seam's v0.8-GATING consumer. `NativeOutcome::AwaitMailbox` (A5) is
//! the ONE new VM seam of the milestone, and 09's critical path says it gates
//! because of THIS consumer -- the in-scheduler specialist -- not because of the
//! (non-gating, experimental) fiber tier that also uses it. So this test is the
//! seam doing real work, in a real daemon, driven from a real LiveView.
//!
//! ## The round trip, and what each leg proves
//!
//! `ExTokenize.config_fetch/2` (`dreamvm-tokenboard::config_cache`) is a
//! `#[bif(wants_env = true)]` body running ON the scheduler thread:
//!
//! 1. It resolves `:config_server` through the `Env` and calls
//!    `dreamvm_messaging::gen_call_send`, which monitors the server and emits
//!    OTP's local-infinity plain-ref envelope
//!    `{'$gen_call', {self(), Mref}, {:get, Key}}`.
//! 2. It returns `NativeOutcome::AwaitMailbox`, parking the CALLING process
//!    (the LiveView) `TrapWaiting` on a ref-match with a deadline.
//! 3. `DreamAcceptance.ConfigServer` -- a plain Elixir `GenServer` with no idea
//!    its caller is Rust -- replies `{:reply, 8_388_608, state}`. OTP's `gen`
//!    sends `{Mref, 8388608}`.
//! 4. The slot-entry scan matches the ref and resumes the process with
//!    `{ok, {Mref, 8388608}}`.
//!
//! The value assertion is the whole chain in one number: 8388608 exists ONLY in
//! the Elixir config server's map. Reading it back through a native call proves
//! the envelope was well-formed enough for OTP's own `gen_server` to accept
//! (a malformed From is silently dropped, and the caller would hang), that the
//! reply reached the parked process, and that the ref-match scan found it.
//!
//! ## The deadline arm
//!
//! The second beat asks for `"black_hole"` -- a key the config server ACCEPTS
//! and never answers (`{:noreply, state}`, a legal OTP deferred reply that is
//! simply never completed). The native's deadline must resolve it as `timeout`.
//!
//! That the server stays ALIVE while ignoring the call is the point: a timeout
//! proven by killing the server would actually be proving the monitor's `DOWN`
//! arm, not the deadline. Here nothing dies, nothing replies, and the wheel is
//! the only thing that can un-park the process.
//!
//! ## What this test would catch
//!
//! A LiveView that never gets its reply frame -- i.e. a HANG, not a wrong value
//! -- is the shape of every failure mode here (a dropped envelope, an unmatched
//! ref, a deadline that never armed). That is why both beats assert on a
//! RECEIVED reply frame with a specific payload, and why the black-hole beat has
//! a bounded deadline: a seam that never resolved would fail as a timeout in the
//! frame reader, which is exactly the honest signal.
//!
//! ## Gating
//!
//! `#![cfg(acceptance)]`. Run via `just acceptance`.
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
        .unwrap_or_else(|e| panic!("gen_call: `{event}` send failed: {e}"));

    let reply = read_until(ws, 32, &format!("gen_call-{event}#{ev_ref}"), |t| {
        t.contains("\"phx_reply\"") && t.contains(&format!("\"{ev_ref}\""))
    })
    .await;
    assert!(
        reply.contains("\"status\":\"ok\""),
        "gen_call: `{event}` must reply ok. The interesting failures here are (a) the \
         LiveView never getting a frame at all -- the native parked on a ref that never \
         matched, so the process is still TrapWaiting -- and (b) a MatchError, meaning \
         the await resolved to a shape the seam does not document. got: {reply}"
    );
    reply
}

/// Pull `"key":<int>` out of a reply payload.
fn scrape_int(reply: &str, key: &str) -> i64 {
    let needle = format!("\"{key}\":");
    let start = reply
        .find(&needle)
        .unwrap_or_else(|| panic!("gen_call: no `{key}` key in reply: {reply}"))
        + needle.len();
    let rest = &reply[start..];
    let end = rest
        .find(|c: char| !c.is_ascii_digit() && c != '-')
        .unwrap_or(rest.len());
    rest[..end]
        .parse()
        .unwrap_or_else(|_| panic!("gen_call: unparseable `{key}` in: {reply}"))
}

/// Pull `"key":true|false` out of a reply payload.
fn scrape_bool(reply: &str, key: &str) -> bool {
    let needle = format!("\"{key}\":");
    let start = reply
        .find(&needle)
        .unwrap_or_else(|| panic!("gen_call: no `{key}` key in reply: {reply}"))
        + needle.len();
    reply[start..].starts_with("true")
}

#[test]
fn an_in_scheduler_native_parks_on_the_await_seam_and_an_elixir_gen_server_answers_it() {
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
            .unwrap_or_else(|e| panic!("gen_call: dead-render GET /tokenboard failed: {e}"));
        assert_eq!(resp.status, 200, "gen_call: dead render must return 200");
        let html = resp.body_string();

        let id = scrape_attr(&html, "id")
            .filter(|v| v.starts_with("phx-"))
            .unwrap_or_else(|| panic!("gen_call: no phx-* container id: {html}"));
        let session = scrape_attr(&html, "data-phx-session")
            .unwrap_or_else(|| panic!("gen_call: no data-phx-session: {html}"));
        let static_tok = scrape_attr(&html, "data-phx-static")
            .unwrap_or_else(|| panic!("gen_call: no data-phx-static: {html}"));

        let mut ws = ws_connect(port, "/live/websocket", "vsn=2.0.0", &ca_pem, &cert, &key)
            .await
            .unwrap_or_else(|e| panic!("gen_call: WS upgrade failed: {e}"));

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
        .expect("gen_call: phx_join send must succeed");

        let join_reply = read_until(&mut ws, 16, "gen_call-join", |t| {
            t.contains("\"phx_reply\"") && t.contains("\"4\"")
        })
        .await;
        assert!(
            join_reply.contains("\"status\":\"ok\""),
            "gen_call: phx_join must be ok; got: {join_reply}"
        );

        // ==================================================================
        // BEAT 1: the round trip. A native BIF sends `$gen_call` and parks on the
        // A5 await; an ordinary Elixir GenServer answers; the parked process
        // resumes with the reply.
        // ==================================================================
        let fetched = click_with(
            &mut ws,
            join_ref,
            &topic,
            "5",
            "config_fetch",
            r#"{"key":"max_doc_bytes","ms":"5000"}"#,
        )
        .await;
        eprintln!("gen_call: config_fetch = {fetched}");

        assert!(
            scrape_bool(&fetched, "awaited"),
            "gen_call: the await must resolve as `{{ok, {{Ref, Value}}}}` -- the shape \
             the A5 seam writes into the resumed process's X[0]. got: {fetched}"
        );
        assert_eq!(
            scrape_int(&fetched, "value"),
            8_388_608,
            "gen_call: the value must be the one that exists ONLY in the Elixir config \
             server's map. Reading it back through a native call is the whole round trip \
             in one number: the `$gen_call` envelope was well-formed enough for OTP's own \
             gen_server to accept it, the reply came back tagged with the correlation ref, \
             and the ref-match scan resumed the parked process with it. got: {fetched}"
        );

        // ==================================================================
        // BEAT 2: the DEADLINE arm, from a JOB PROCESS. The config server ACCEPTS
        // the black-hole call and never answers it -- it does not crash, it does
        // not exit, it simply says nothing. Only the wheel can un-park the caller.
        //
        // The call is made from a spawned process rather than from the LiveView's
        // own gen_server process, and that is NOT cosmetic: the same await, timed
        // out inside a `proc_lib` gen_server process, raises `badarg` instead of
        // resolving `timeout`. That is a VM defect, and the ignored regression
        // test below drives it rather than letting this beat quietly paper over
        // it.
        // ==================================================================
        let timed_out = click_with(
            &mut ws,
            join_ref,
            &topic,
            "6",
            "config_fetch_job",
            r#"{"key":"black_hole","ms":"300"}"#,
        )
        .await;
        eprintln!("gen_call: black-hole fetch = {timed_out}");

        assert!(
            scrape_bool(&timed_out, "timed_out"),
            "gen_call: an await whose reply never arrives must resolve as `timeout` when \
             its DEADLINE elapses. The server is still alive and still holding the call \
             (an OTP `{{:noreply, state}}` it never completes), so nothing but the \
             wheel-armed deadline can have woken this process. got: {timed_out}"
        );

        // ==================================================================
        // BEAT 3: the seam did not wedge anything. A second round trip after a
        // timed-out one must still work -- a stranded `mailbox_await` state, or a
        // wheel entry left armed, would show up here as a call that never
        // resolves.
        // ==================================================================
        let again = click_with(
            &mut ws,
            join_ref,
            &topic,
            "7",
            "config_fetch",
            r#"{"key":"chunk_bytes","ms":"5000"}"#,
        )
        .await;
        assert_eq!(
            scrape_int(&again, "value"),
            65_536,
            "gen_call: a fresh await after a timed-out one must still resolve. got: {again}"
        );
    });
}

/// KNOWN DEFECT (ignored, and it FAILS today): the A5 deadline arm is unsound
/// when the awaiting process is a `proc_lib` gen_server.
///
/// `ExTokenize.config_fetch("black_hole", 300)` called from the LiveView's OWN
/// process -- an ordinary `proc_lib`-spawned gen_server -- resumes from its
/// timed-out await by raising a catchable `error:badarg` instead of resolving
/// with the atom `timeout`. The IDENTICAL call from a freshly spawned plain
/// process (beat 2 above) resolves correctly, and the sched-level unit test
/// (`dreamvm-sched/tests/mailbox_await.rs::await_timeout_resolves_with_timeout`)
/// is green -- so the seam's timeout machinery is not broken in general; it is
/// broken for a process in this state.
///
/// Not a race: 300 ms and 3000 ms deadlines both fail, and the MATCH resolution
/// in the same process (beat 1) is fine. Before the demo wrapped the call in a
/// `try`, the crash's stacktrace carried `{proc_lib, wake_up, 3}` as its TOP
/// frame -- a frame that cannot legitimately sit above `view_handle_event`, which
/// says the process resumed at the WRONG IP.
///
/// Where to look: the wakeup drain (`dreamvm-sched/src/run_loop/drain.rs`) calls
/// `resume_after_timeout(&pid)` on EVERY wakeup, which overwrites
/// `task.interp.ip` with the process's recorded `receive_timed_out` (the
/// `receive ... after` resume IP). The `AwaitTimeout` arm of `expire_timers`
/// (`dreamvm-process/src/table.rs`) pushes the awaiting pid onto that same
/// `pending_wakeups` path -- so an await-timeout wake runs through the drain that
/// applies a RECEIVE-after resume IP. A gen_server has a `receive ... after`
/// loop; a freshly spawned process does not. That is the shape of the bug, and
/// it matches every observation above.
///
/// This test asserts the CORRECT behaviour, so it will go green when the defect
/// is fixed. Un-`#[ignore]` it then.
#[test]
#[ignore = "known defect: an A5 deadline resolved inside a proc_lib gen_server \
            process raises badarg instead of `timeout` (see the doc comment)"]
fn a_timed_out_await_inside_a_gen_server_process_must_resolve_timeout_not_badarg() {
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
            .unwrap_or_else(|e| panic!("gen_call: dead-render GET /tokenboard failed: {e}"));
        let html = resp.body_string();

        let id = scrape_attr(&html, "id")
            .filter(|v| v.starts_with("phx-"))
            .unwrap_or_else(|| panic!("gen_call: no phx-* container id"));
        let session = scrape_attr(&html, "data-phx-session").expect("session");
        let static_tok = scrape_attr(&html, "data-phx-static").expect("static");

        let mut ws = ws_connect(port, "/live/websocket", "vsn=2.0.0", &ca_pem, &cert, &key)
            .await
            .unwrap_or_else(|e| panic!("gen_call: WS upgrade failed: {e}"));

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
        .expect("gen_call: phx_join send must succeed");
        let _ = read_until(&mut ws, 16, "gen_call-join", |t| {
            t.contains("\"phx_reply\"") && t.contains("\"4\"")
        })
        .await;

        // `config_fetch` (NOT `config_fetch_job`): the await runs in the
        // LiveView's own proc_lib gen_server process. Today this raises badarg,
        // which crashes the LiveView -- so the reply frame never arrives and this
        // fails as a frame timeout.
        let timed_out = click_with(
            &mut ws,
            join_ref,
            &topic,
            "5",
            "config_fetch",
            r#"{"key":"black_hole","ms":"300"}"#,
        )
        .await;

        assert!(
            scrape_bool(&timed_out, "timed_out"),
            "gen_call: a timed-out await inside a gen_server process must resolve as \
             `timeout`, exactly as it does in a plain process. got: {timed_out}"
        );
    });
}
