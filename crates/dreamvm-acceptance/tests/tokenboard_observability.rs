//! Tokenboard observability-panel acceptance test.
//!
//! This drives the `/tokenboard` LiveView over TLS and a Phoenix LiveView socket
//! against a real `dreamvm` daemon. It checks three properties:
//!
//! - The native listing contains the registered `:pool_manager` service and
//!   excludes the ordinary BEAM LiveView process.
//! - The listing follows `:pool_manager` across a supervisor restart instead of
//!   showing a boot-time snapshot.
//! - Unavailable per-process measurements render as `unknown`, while known
//!   values such as the blocking-pool limit remain numeric.
//!
//! Run it with `just acceptance`.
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

/// The text content of `<div id="<id>">...</div>` in the dead render -- what a
/// human looking at the dashboard would actually read in that cell.
fn scrape_div(html: &str, id: &str) -> String {
    let needle = format!("id=\"{id}\">");
    let start = html
        .find(&needle)
        .unwrap_or_else(|| panic!("panel: no div with id `{id}` in the dead render; body: {html}"))
        + needle.len();
    let rest = &html[start..];
    let end = rest
        .find('<')
        .unwrap_or_else(|| panic!("panel: unterminated div `{id}`"));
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
        .unwrap_or_else(|e| panic!("panel: `{event}` send failed: {e}"));

    let reply = read_until(ws, 32, &format!("panel-{event}#{ev_ref}"), |t| {
        t.contains("\"phx_reply\"") && t.contains(&format!("\"{ev_ref}\""))
    })
    .await;
    assert!(
        reply.contains("\"status\":\"ok\""),
        "panel: `{event}` must reply ok. A crash here means a `dreamvm:*` \
         introspection verb raised in the LiveView -- which is the interesting \
         failure, not a flake. got: {reply}"
    );
    reply
}

/// Pull `"key":"<string>"` out of a reply payload.
fn scrape_str(reply: &str, key: &str) -> String {
    let needle = format!("\"{key}\":\"");
    let start = reply
        .find(&needle)
        .unwrap_or_else(|| panic!("panel: no `{key}` key in reply: {reply}"))
        + needle.len();
    let rest = &reply[start..];
    let end = rest
        .find('"')
        .unwrap_or_else(|| panic!("panel: unterminated `{key}` in: {reply}"));
    rest[..end].to_string()
}

#[test]
fn the_observability_panel_reports_live_native_state() {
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

        // The initial render calls `native_info/0,1`,
        // `resource_info/0`, `build_info/0` and `blocking_pool_info/0` all ran
        // inside a LiveView process. A raise in any of them produces a 500.
        let resp = harness::tls_client::https_get(port, "/tokenboard", &ca_pem, &cert, &key)
            .await
            .unwrap_or_else(|e| panic!("panel: dead-render GET /tokenboard failed: {e}"));
        assert_eq!(
            resp.status, 200,
            "panel: dead render must return 200 -- a non-200 means one of the four \
             `dreamvm:*` introspection verbs raised inside mount/3; got {}",
            resp.status
        );
        let html = resp.body_string();

        // Missing measurements must not look like measured zeroes.
        let rust_memory = scrape_div(&html, "tb-rust-memory");
        assert_eq!(
            rust_memory, "unknown",
            "panel: DREAM does not measure per-process system-heap memory, so \
             `rust_memory` must be `unknown`; got {rust_memory:?}"
        );

        let pool_size = scrape_div(&html, "tb-pool-size");
        assert_eq!(
            pool_size, "512",
            "panel: `pool_size` must report the daemon's configured \
             `max_blocking_threads`; got {pool_size:?}"
        );

        let native_resources = scrape_div(&html, "tb-native-resources");
        assert_eq!(
            native_resources, "unknown",
            "panel: per-process resource ownership is not measured, so the \
             field must remain `unknown`; got {native_resources:?}"
        );

        // Acceptance runs the Tokenboard binary produced by `dreamvm build`, so
        // the generator flag and manifest hash must be present. This catches a
        // test accidentally pointed at the stock CLI as well as missing build
        // provenance in the assembled artifact.
        let generated = scrape_div(&html, "tb-build-generated");
        assert_eq!(
            generated, "true",
            "panel: the assembled Tokenboard binary must report generated=true; \
             got {generated:?}"
        );
        let manifest = scrape_div(&html, "tb-build-manifest");
        assert!(
            manifest.len() == 64 && manifest.bytes().all(|byte| byte.is_ascii_hexdigit()),
            "panel: the assembled binary must report its SHA-256 build-manifest hash; \
             got {manifest:?}"
        );

        // `ExTokenize.version/0` is lowered to a direct native BifRef, but the
        // dispatch path must still load ex_tokenize.beam first. That runs the
        // wrapper's `@on_load`, exercises the registered `load_nif/2`
        // interception, and makes both observations below true. The application
        // does not call `Code.ensure_loaded!/1`; the ordinary first call loads it.
        let loaded = scrape_div(&html, "tb-ex-tokenize-loaded");
        assert_eq!(
            loaded, "true",
            "panel: the ex_tokenize wrapper module must be loaded by its first \
             native-backed call; got {loaded:?}"
        );

        // `nif_interceptions` names the packages whose `load_nif/2` the code
        // server accepted at load. `ex_tokenize` is observed by the VM rather
        // than configured into the page.
        let interceptions = scrape_div(&html, "tb-nif-interceptions");
        assert!(
            interceptions.contains("ex_tokenize"),
            "panel: the native lens must report the observed `ex_tokenize` NIF \
             interception; got {interceptions:?}"
        );

        // The pool manager's tier, straight off the lens: a Rust gen_server whose
        // body runs in the host-runtime layer. Both are structural facts about the
        // native tier, and both are wrong for every other kind of process.
        let home = scrape_div(&html, "tb-native-home");
        assert_eq!(
            home, "host_runtime",
            "panel: the :pool_manager lens must report its body's real home; got {home:?}"
        );
        let crate_name = scrape_div(&html, "tb-native-crate");
        assert_eq!(
            crate_name, "dreamvm-host-runtime",
            "panel: the lens must name the crate the native tier's code lives in; \
             got {crate_name:?}"
        );
        // Compare with the workspace version instead of pinning a version here.
        let crate_version = scrape_div(&html, "tb-native-crate-version");
        assert_eq!(
            crate_version,
            env!("CARGO_PKG_VERSION"),
            "panel: the VM must report the workspace version it was built at"
        );

        // A healthy node has no dangling native imports.
        let dangling = scrape_div(&html, "tb-dangling-imports");
        assert_eq!(
            dangling, "0",
            "panel: a healthy node has no dangling native imports; got {dangling:?}"
        );

        // `resource_info/0`: live instance counts per registered NIF resource type,
        // node-wide. The zstd streaming contexts are `#[resource]` types linked into
        // every dreamvm binary, so the panel must know them by name -- a registry
        // read, not a hardcoded list on the page.
        let resource_types = scrape_div(&html, "tb-resource-types");
        assert!(
            resource_types.contains("zstd_compress_context="),
            "panel: resource_info/0 must enumerate the link-time registered resource \
             types with their live counts; got {resource_types:?}"
        );

        eprintln!("panel (dead render): natives={} types={:?} interceptions={interceptions:?} resources={resource_types:?}",
            scrape_div(&html, "tb-native-count"),
            scrape_div(&html, "tb-native-types"));

        // The live socket exercises refresh and restart behavior.
        let id = scrape_attr(&html, "id")
            .filter(|v| v.starts_with("phx-"))
            .unwrap_or_else(|| panic!("panel: no phx-* container id: {html}"));
        let session = scrape_attr(&html, "data-phx-session")
            .unwrap_or_else(|| panic!("panel: no data-phx-session: {html}"));
        let static_tok = scrape_attr(&html, "data-phx-static")
            .unwrap_or_else(|| panic!("panel: no data-phx-static: {html}"));

        let mut ws = ws_connect(port, "/live/websocket", "vsn=2.0.0", &ca_pem, &cert, &key)
            .await
            .unwrap_or_else(|e| panic!("panel: WS upgrade failed: {e}"));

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
        .expect("panel: phx_join send must succeed");

        let join_reply = read_until(&mut ws, 16, "panel-join", |t| {
            t.contains("\"phx_reply\"") && t.contains("\"4\"")
        })
        .await;
        assert!(
            join_reply.contains("\"status\":\"ok\""),
            "panel: phx_join must be ok; got: {join_reply}"
        );

        let panel = click(&mut ws, join_ref, &topic, "5", "native_panel").await;
        eprintln!("panel: native_panel reply = {panel}");

        // Resolve `:pool_manager` independently, then require the native listing
        // to contain that exact pid.
        let pool_pid = scrape_str(&panel, "pool_pid");
        assert!(
            pool_pid.starts_with("#PID<"),
            "panel: :pool_manager must be registered; got {pool_pid}"
        );
        assert!(
            panel.contains(&pool_pid),
            "panel: native_info/0 must contain the registered :pool_manager pid \
             ({pool_pid}); got {panel}"
        );

        // The LiveView process is ordinary BEAM, so it must not have a native
        // process lens.
        assert!(
            panel.contains("\"self_is_native\":false"),
            "panel: native_info/1 must return `undefined` for the BEAM LiveView \
             process; got {panel}"
        );

        // The whole native tier fit in one page. Asserted rather than assumed:
        // `native_info/0` is a PAGED verb (the `ets:select/1` continuation idiom),
        // and a panel that silently rendered only the first page of a larger tier
        // would be lying by omission.
        assert!(
            panel.contains("\"page_complete\":true"),
            "panel: the demo's native tier must fit in one native_info/0 page \
             (continuation `$end_of_natives`); got: {panel}"
        );

        // Kill the native gen server and follow the supervisor restart. The
        // refreshed listing must replace the old pid with the new one.
        let killed = click(&mut ws, join_ref, &topic, "6", "pool_kill").await;
        assert!(
            killed.contains("\"killed\":true"),
            "panel: the kill must land on a live pid; got: {killed}"
        );

        let mut refreshed = String::new();
        for n in 0..60 {
            let p = click(&mut ws, join_ref, &topic, &format!("7-{n}"), "native_panel").await;
            let now = scrape_str(&p, "pool_pid");
            if now != pool_pid && now != "none" {
                refreshed = p;
                eprintln!("panel: followed the restart to {now} after {n} refresh(es)");
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        assert!(
            !refreshed.is_empty(),
            "panel: the Elixir supervisor never restarted the killed Rust child, so \
             the panel had nothing new to follow."
        );

        let new_pid = scrape_str(&refreshed, "pool_pid");
        assert!(
            refreshed.contains(&new_pid),
            "panel: the refreshed enumeration must contain the restarted native \
             pid ({new_pid}); got {refreshed}"
        );
        assert!(
            !refreshed.contains(&pool_pid),
            "panel: the refreshed enumeration must not contain the dead pid \
             ({pool_pid}); got {refreshed}"
        );

        // Measurement availability does not change when the process restarts.
        assert!(
            refreshed.contains("\"rust_memory\":\"unknown\""),
            "panel: the restarted native's lens must retain the `unknown` value; \
             got: {refreshed}"
        );

        let _ = ws.close().await;
    });
}
