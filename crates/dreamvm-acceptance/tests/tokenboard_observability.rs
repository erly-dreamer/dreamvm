//! Tokenboard -- acceptance ELEMENT 7: the observability panel
//! (`docs/rust-interop/09-acceptance.md`).
//!
//! > `dreamvm:native_info/0`, `resource_info/1`, `build_info/0` rendered LIVE in
//! > the dashboard: the VM introspecting its native tier IS a demo panel.
//!
//! Drives the real `/tokenboard` LiveView over the real wire (no browser)
//! against a real `dreamvm` daemon, exactly as `tokenboard_seams.rs` and
//! `tokenboard_native_gen_server.rs` do.
//!
//! ## Why a readout can still be a proof
//!
//! Element 7 is, by its nature, a panel: nothing downstream branches on it. So
//! the risk is not that it fails -- it is that it passes VACUOUSLY, by rendering
//! whatever the VM happened to say into a page nobody cross-checks. Three
//! properties are what stop that here, and each is asserted below.
//!
//! **1. The panel shows the SAME native tier the rest of the demo is built on.**
//! Not "some pids": the enumeration must contain the exact pid that
//! `Process.whereis(:pool_manager)` resolves to -- element 2's Rust gen_server,
//! identified independently of `native_info` -- typed as `gen_server`, homed on
//! `host_runtime`. And its lens's `nif_interceptions` must name `ex_tokenize`,
//! element 1's ported NIF package. A panel wired to a stub could not name either.
//!
//! **2. The lens DISCRIMINATES.** `native_info/1` on the LiveView's own pid --
//! an ordinary BEAM process -- must answer `undefined`, and the LiveView's pid
//! must NOT be in the enumeration. A `native_info` that simply listed the process
//! table would satisfy every other assertion in this file; this is the one it
//! would fail.
//!
//! **3. The panel is LIVE, not a boot-time snapshot.** After the supervisor
//! restarts the killed `:pool_manager`, the enumeration must carry the NEW pid
//! and must no longer carry the dead one. A panel rendered once at mount and
//! cached would show a pid that no longer exists.
//!
//! ## The honesty requirement (`08-observability.md`)
//!
//! Several of these fields are deliberate SENTINELS -- the VM does not track the
//! number, so it says `unknown` rather than inventing one:
//!
//!   * `rust_memory => unknown` -- no per-process system-heap attribution.
//!   * `resources => []` -- resource ownership is not attributed per-process
//!     (the node-wide counts live in `resource_info/0`, which the panel also
//!     shows, so the honest answer is available -- just not per-pid).
//!
//! `pool_size` USED to be on that list and no longer is (v0.8 F2): the daemon now
//! sets the blocking pool's ceiling deliberately and stamps the same value, so the
//! panel renders a real number. It is asserted here as one, because the honesty
//! law cuts both ways -- a sentinel standing where the VM DOES have an answer is
//! just as much a lie about what the VM knows.
//!   * `build_info` -> `generated => false`, `undefined` hashes -- this daemon is
//!     a plain `cargo build -p dreamvm-cli`, not a `dreamvm build` output, so
//!     there is genuinely no manifest provenance to report. (Stage 3's crate roll
//!     is what makes this field say something else, honestly.)
//!
//! A panel that rendered any of those as `0`, or as an empty cell, would be the
//! precise failure mode `08-observability.md` exists to forbid: a plausible-
//! looking number standing where the VM has no answer. So the sentinels are
//! asserted ON THE RENDERED PAGE, as the literal strings a human reading the
//! dashboard would see -- `unknown`, not a zero, not a blank.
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
fn the_observability_panel_renders_the_real_native_tier_and_its_honest_sentinels() {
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

        // ==================================================================
        // The DEAD render already carries the panel. No WebSocket, no JS: a
        // plain GET renders the VM's own account of its native tier, because
        // `mount/3` calls the `dreamvm:*` verbs.
        //
        // Reaching 200 is itself the first assertion: `native_info/0,1`,
        // `resource_info/0`, `build_info/0` and `blocking_pool_info/0` all ran
        // inside a LiveView process on a scheduler thread. A raise in any of
        // them is a 500 here.
        // ==================================================================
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

        // ---- THE HONEST SENTINELS, as a human would read them --------------
        //
        // These are the assertions element 7 exists for. Each cell below is a
        // field the VM does NOT track, and the panel is required to say so in
        // as many words. `0` here -- or an empty cell, which reads as zero to
        // anyone glancing at a dashboard -- is the exact fabrication
        // `08-observability.md` forbids: a plausible number standing where
        // there is no measurement.
        let rust_memory = scrape_div(&html, "tb-rust-memory");
        assert_eq!(
            rust_memory, "unknown",
            "panel: `rust_memory` must render as the SENTINEL `unknown`, not as a \
             number. DREAM performs no per-process system-heap attribution, so any \
             figure in this cell would be invented. This is the honesty law of \
             08-observability.md, and it is the one assertion in this file that a \
             prettier panel would have quietly broken. got: {rust_memory:?}"
        );

        let pool_size = scrape_div(&html, "tb-pool-size");
        assert_eq!(
            pool_size, "512",
            "panel: `blocking_pool_info`'s `pool_size` must render the daemon's REAL \
             offload-pool ceiling (v0.8 F2). The daemon sets `max_blocking_threads` \
             deliberately and stamps that same value, so this cell is no longer a \
             sentinel -- and it must not regress to one, because `in_flight` is only \
             actionable against a denominator. got: {pool_size:?}"
        );

        let native_resources = scrape_div(&html, "tb-native-resources");
        assert!(
            native_resources.starts_with("[]"),
            "panel: the per-pid `resources` field must render as the empty-list \
             sentinel it is. `[]` here does NOT mean `holds no resources` -- it means \
             resource ownership is not attributed PER PROCESS (the node-wide counts \
             are resource_info/0's, which this panel also shows). Rendering it as a \
             count of 0 would invent an attribution the VM never performs. \
             got: {native_resources:?}"
        );

        // The fourth sentinel, and the one Stage 3's crate roll will change: this
        // daemon is a plain `cargo build -p dreamvm-cli`, NOT a `dreamvm build`
        // output, so it never ran the generator that stamps build provenance. The
        // honest answer is `false` + `undefined` hashes -- not a fabricated hash,
        // and not a blank that implies "no natives".
        let generated = scrape_div(&html, "tb-build-generated");
        assert_eq!(
            generated, "false",
            "panel: `build_info`'s `generated` must be `false` on a plain cargo-built \
             daemon; got {generated:?}"
        );
        let manifest = scrape_div(&html, "tb-build-manifest");
        assert_eq!(
            manifest, "undefined",
            "panel: a non-generated binary must report an `undefined` manifest hash, \
             never a plausible-looking one; got {manifest:?}"
        );

        // ---- The panel shows the REAL native tier -------------------------
        //
        // First, the precondition the panel depends on -- and which the demo did
        // NOT satisfy until element 7 went looking for it.
        //
        // DREAM lowers a call to a BIF-backed MFA into a direct `BifRef` when it
        // loads the CALLER, so `ExTokenize.version()` reaches its Rust body
        // without ex_tokenize.beam ever being read. Nothing in the app therefore
        // loaded the wrapper module: its `@on_load` never ran, `:erlang.load_nif/2`
        // was never called, and the code server never observed the interception --
        // so this panel had nothing to report. `DreamAcceptance.Application` now
        // loads it deliberately at boot (`Code.ensure_loaded!/1`), which is what
        // makes the assertion below possible AND what finally exercises element 1's
        // second half. See docs/rust-interop/known-issues.md.
        let loaded = scrape_div(&html, "tb-ex-tokenize-loaded");
        assert_eq!(
            loaded, "true",
            "panel: the ex_tokenize WRAPPER MODULE must be loaded. It is not loaded by \
             being CALLED -- DREAM resolves the call to a BifRef in the caller -- so the \
             app loads it explicitly at boot. A `false` here means the `@on_load` never \
             ran, so the load_nif fake-ok was never exercised and the interception below \
             cannot have been observed. got: {loaded:?}"
        );

        // `nif_interceptions` names the packages whose `load_nif/2` the code
        // server faked-ok at load. `ex_tokenize` is element 1's ported NIF
        // package -- so this cell is the panel pointing at the demo's OWN
        // native, observed by the VM rather than configured into the page.
        let interceptions = scrape_div(&html, "tb-nif-interceptions");
        assert!(
            interceptions.contains("ex_tokenize"),
            "panel: the native lens must report the `ex_tokenize` NIF interception -- \
             element 1's ported package, whose @on_load this VM answered. Its absence \
             means the code server never observed the interception, i.e. the panel is \
             not reading the tier the demo actually runs on. got: {interceptions:?}"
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
        // The crate VERSION is read out of the running VM; it must be the workspace
        // version this test was compiled at. Comparing against `env!` rather than a
        // string literal is what keeps this honest across a version bump.
        let crate_version = scrape_div(&html, "tb-native-crate-version");
        assert_eq!(
            crate_version,
            env!("CARGO_PKG_VERSION"),
            "panel: the VM must report the workspace version it was built at"
        );

        // A healthy node has no dangling native imports. This is a real registry
        // read (it only becomes non-zero after a breaking reload leaves an
        // `#[import]` target absent), so `0` here is a MEASUREMENT, not a sentinel
        // -- which is exactly why it is asserted separately from the four above.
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

        // ==================================================================
        // Live socket: the panel is a LIVE read, and it DISCRIMINATES.
        // ==================================================================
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

        // The panel's enumeration contains the pid that `Process.whereis` resolves
        // `:pool_manager` to -- element 2's Rust gen_server, identified WITHOUT
        // native_info's help. This is the assertion that ties the panel to the tier
        // the rest of the demo actually runs on: a panel reading a stub, or a stale
        // registry, could not name this pid.
        let pool_pid = scrape_str(&panel, "pool_pid");
        assert!(
            pool_pid.starts_with("#PID<"),
            "panel: :pool_manager must be registered; got {pool_pid}"
        );
        assert!(
            panel.contains(&pool_pid),
            "panel: dreamvm:native_info/0's enumeration must CONTAIN the pid that \
             Process.whereis(:pool_manager) resolves to ({pool_pid}) -- element 2's \
             Rust gen_server. The panel exists to show the native tier the demo runs \
             on; an enumeration that omits the one native service on the node is \
             showing something else. got: {panel}"
        );

        // ...and it DISCRIMINATES. The LiveView process is ordinary BEAM, so
        // `native_info/1` on its own pid must answer `undefined`. A `native_info`
        // that simply enumerated the process table would pass every other
        // assertion in this file and fail this one -- which is what makes it the
        // anti-vacuity check for the whole panel.
        assert!(
            panel.contains("\"self_is_native\":false"),
            "panel: dreamvm:native_info/1 on the LIVEVIEW's own pid must answer \
             `undefined` -- it is an ordinary BEAM process. If it answered a lens, \
             `native_info` would be enumerating processes rather than identifying \
             NATIVE ones, and the panel's central claim would be empty. got: {panel}"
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

        // ==================================================================
        // THE PANEL IS LIVE, NOT A SNAPSHOT.
        //
        // Kill the native gen_server. The Elixir supervisor stands a fresh one
        // up (element 2's beat). The panel must then enumerate the NEW pid --
        // and must no longer enumerate the dead one. A panel that cached its
        // read at mount would still be showing a pid that no longer exists,
        // which is the most ordinary way an observability surface goes quietly
        // wrong.
        // ==================================================================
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
             the panel had nothing new to follow (element 2's beat, re-run here)."
        );

        let new_pid = scrape_str(&refreshed, "pool_pid");
        assert!(
            refreshed.contains(&new_pid),
            "panel: the enumeration must carry the RESTARTED native's pid ({new_pid}) \
             -- proof that native_info reads the live process table on every call. \
             got: {refreshed}"
        );
        assert!(
            !refreshed.contains(&pool_pid),
            "panel: the enumeration must NO LONGER carry the pid it just watched die \
             ({pool_pid}). A native_info that still lists a dead process is a stale \
             snapshot, and a stale observability panel is worse than none. \
             got: {refreshed}"
        );

        // The sentinels survive a restart: they are properties of what the VM
        // MEASURES, not of any one process's state.
        assert!(
            refreshed.contains("\"rust_memory\":\"unknown\""),
            "panel: the restarted native's lens must carry the same honest sentinel; \
             got: {refreshed}"
        );

        let _ = ws.close().await;
    });
}
