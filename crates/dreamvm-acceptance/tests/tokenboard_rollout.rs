//! Uninterrupted three-node Tokenboard native-component rollout.
//!
//! Three nodes start from the assembled rule-1.2 Tokenboard executable. An
//! active LiveView reserves capacity in the Rust pool manager on node 1, then
//! node 2 is killed abruptly. The surviving session and reservation remain
//! usable while node 2 is replaced with a separately assembled rule-1.3
//! executable. The replacement reports a different build manifest, executes
//! the changed tokenizer, serves ordinary `GenServer.call/2` into Rust and a
//! typed Rust-to-Elixir import, and rejoins the PubSub mesh without disturbing
//! node 1's work.
//!
//! This is a process rollout, not dynamic native-library loading. Both binaries
//! are produced by `dreamvm build`, and every assertion crosses public daemon,
//! HTTPS, LiveView, OTP, or native-component interfaces.
#![cfg(acceptance)]

use std::path::Path;
use std::time::{Duration, Instant};

mod harness;

use harness::epmd_names::{self, short_name};
use harness::tls_client::{self, WsClient};
use harness::{NODE_NAMES, start_tokenboard_cluster, updated_tokenboard_bin};

struct MountedLiveView {
    dead_render: String,
    ws: WsClient,
    join_ref: String,
    topic: String,
}

fn attr(html: &str, name: &str) -> Option<String> {
    let needle = format!("{name}=\"");
    let rest = &html[html.find(&needle)? + needle.len()..];
    Some(rest[..rest.find('"')?].to_string())
}

fn live_id(html: &str) -> Option<String> {
    let main = html.find("data-phx-main")?;
    let prefix = &html[..main];
    let rest = &prefix[prefix.rfind("id=\"phx-")? + 4..];
    Some(rest[..rest.find('"')?].to_string())
}

fn element_text(html: &str, id: &str) -> Option<String> {
    let needle = format!("id=\"{id}\">");
    let rest = &html[html.find(&needle)? + needle.len()..];
    Some(rest[..rest.find('<')?].to_string())
}

async fn mount(
    daemon: &harness::DaemonGuard,
    route: &str,
    ca_pem: &Path,
    cert: &Path,
    key: &Path,
    join_ref: &str,
) -> MountedLiveView {
    let port = daemon.endpoint_port.expect("Tokenboard endpoint port");
    assert!(
        harness::tcp_connectable(port, Duration::from_secs(30)),
        "{} endpoint did not become ready",
        daemon.node
    );
    let response = tls_client::https_get(port, route, ca_pem, cert, key)
        .await
        .unwrap_or_else(|error| panic!("{} GET {route} failed: {error}", daemon.node));
    assert_eq!(
        response.status,
        200,
        "{} GET {route} returned {}: {}",
        daemon.node,
        response.status,
        response.body_string()
    );
    let dead_render = response.body_string();
    let id = live_id(&dead_render)
        .unwrap_or_else(|| panic!("{} GET {route} had no LiveView id", daemon.node));
    let session = attr(&dead_render, "data-phx-session")
        .unwrap_or_else(|| panic!("{} GET {route} had no session", daemon.node));
    let static_token = attr(&dead_render, "data-phx-static")
        .unwrap_or_else(|| panic!("{} GET {route} had no static token", daemon.node));

    let mut ws = tls_client::ws_connect(port, "/live/websocket", "vsn=2.0.0", ca_pem, cert, key)
        .await
        .unwrap_or_else(|error| panic!("{} WebSocket upgrade failed: {error}", daemon.node));
    let topic = format!("lv:{id}");
    let url = format!("https://localhost:{port}{route}");
    ws.send_text(&format!(
        r#"["{join_ref}","1","{topic}","phx_join",{{"url":"{url}","params":{{"_csrf_token":"","_mounts":0}},"session":"{session}","static":"{static_token}"}}]"#
    ))
    .await
    .unwrap_or_else(|error| panic!("{} phx_join send failed: {error}", daemon.node));
    let reply = read_reply(&mut ws, "1", "phx_join").await;
    assert!(
        reply.contains("\"status\":\"ok\""),
        "{} phx_join failed: {reply}",
        daemon.node
    );

    MountedLiveView {
        dead_render,
        ws,
        join_ref: join_ref.to_string(),
        topic,
    }
}

async fn read_reply(ws: &mut WsClient, event_ref: &str, label: &str) -> String {
    for _ in 0..32 {
        let frame = ws
            .read_frame(Duration::from_secs(15))
            .await
            .unwrap_or_else(|error| panic!("{label}: WebSocket read failed: {error}"));
        let text = frame.text();
        if text.contains("\"phx_reply\"") && text.contains(&format!("\"{event_ref}\"")) {
            return text;
        }
    }
    panic!("{label}: no reply for event ref {event_ref}");
}

async fn event(live: &mut MountedLiveView, event_ref: &str, name: &str) -> String {
    live.ws
        .send_text(&format!(
            r#"["{}","{event_ref}","{}","event",{{"type":"click","event":"{name}","value":{{}}}}]"#,
            live.join_ref, live.topic
        ))
        .await
        .unwrap_or_else(|error| panic!("{name}: send failed: {error}"));
    let reply = read_reply(&mut live.ws, event_ref, name).await;
    assert!(
        reply.contains("\"status\":\"ok\""),
        "{name} returned an error: {reply}"
    );
    reply
}

fn integer(reply: &str, key: &str) -> i64 {
    let needle = format!("\"{key}\":");
    let rest = &reply[reply
        .find(&needle)
        .unwrap_or_else(|| panic!("missing {key} in {reply}"))
        + needle.len()..];
    let end = rest
        .find(|ch: char| !ch.is_ascii_digit() && ch != '-')
        .unwrap_or(rest.len());
    rest[..end]
        .parse()
        .unwrap_or_else(|_| panic!("invalid {key} in {reply}"))
}

async fn await_diff(live: &mut MountedLiveView, needle: &str, budget: Duration) -> bool {
    let deadline = Instant::now() + budget;
    while Instant::now() < deadline {
        if let Ok(frame) = live.ws.read_frame(Duration::from_secs(5)).await {
            let text = frame.text();
            if text.contains(&live.topic) && text.contains("\"diff\"") && text.contains(needle) {
                return true;
            }
        }
    }
    false
}

async fn await_frame(live: &mut MountedLiveView, needle: &str, budget: Duration) -> bool {
    let deadline = Instant::now() + budget;
    while Instant::now() < deadline {
        if let Ok(frame) = live.ws.read_frame(Duration::from_secs(5)).await {
            let text = frame.text();
            if text.contains(&live.topic) && text.contains(needle) {
                return true;
            }
        }
    }
    false
}

#[test]
fn node_loss_and_native_rollout_preserve_unrelated_work() {
    let Some(mut cluster) = start_tokenboard_cluster() else {
        return;
    };
    let Some(updated_binary) = updated_tokenboard_bin() else {
        return;
    };
    let registered =
        epmd_names::wait_all_registered(&NODE_NAMES, cluster.epmd_port, Duration::from_secs(30));
    for node in NODE_NAMES {
        assert!(
            registered.contains(short_name(node)),
            "initial Tokenboard node {node} was not registered: {registered:?}"
        );
    }

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("Tokenboard rollout runtime");
    let (cert, key) = cluster.https_cert();
    let cert = cert.to_path_buf();
    let key = key.to_path_buf();
    let ca_pem = cluster.pki.ca_pem.clone();

    let (mut old_tokenboard, mut survivor_page) = runtime.block_on(async {
        let tokenboard = mount(
            &cluster.daemons[0],
            "/tokenboard",
            &ca_pem,
            &cert,
            &key,
            "old-tokenboard",
        )
        .await;
        let page = mount(
            &cluster.daemons[0],
            "/",
            &ca_pem,
            &cert,
            &key,
            "survivor-page",
        )
        .await;
        (tokenboard, page)
    });
    assert_eq!(
        element_text(&old_tokenboard.dead_render, "tb-version").as_deref(),
        Some("1.2.0")
    );
    assert_eq!(
        element_text(&old_tokenboard.dead_render, "tb-build-generated").as_deref(),
        Some("true"),
        "the initial node must run an assembled artifact"
    );
    let old_manifest = element_text(&old_tokenboard.dead_render, "tb-build-manifest")
        .expect("initial manifest digest");
    let reserved = runtime.block_on(event(&mut old_tokenboard, "reserve", "pool_reserve"));
    assert!(reserved.contains("\"admitted\":true"), "{reserved}");
    assert_eq!(integer(&reserved, "in_use"), 1);

    let victim = cluster.daemons[1].node.clone();
    cluster.daemons[1].kill9();
    let after_loss =
        epmd_names::wait_unregistered(&victim, cluster.epmd_port, Duration::from_secs(20));
    assert!(!after_loss.contains(short_name(&victim)));
    for index in [0_usize, 2_usize] {
        assert!(cluster.daemons[index].pid().is_some());
        assert!(after_loss.contains(short_name(&cluster.daemons[index].node)));
        assert!(harness::tcp_connectable(
            cluster.daemons[index].endpoint_port.expect("endpoint"),
            Duration::from_secs(5)
        ));
    }
    let during_loss = runtime.block_on(event(&mut old_tokenboard, "during-loss", "pool_stats"));
    assert_eq!(
        integer(&during_loss, "in_use"),
        1,
        "node 1's unrelated Rust-service state must survive node 2 loss"
    );

    cluster.daemons[1]
        .restart_with(&updated_binary)
        .unwrap_or_else(|error| panic!("updated node restart failed: {error}"));
    let registered =
        epmd_names::wait_all_registered(&NODE_NAMES, cluster.epmd_port, Duration::from_secs(30));
    assert!(registered.contains(short_name(&victim)), "{registered:?}");

    let (mut updated_tokenboard, mut updated_page) = runtime.block_on(async {
        let tokenboard = mount(
            &cluster.daemons[1],
            "/tokenboard",
            &ca_pem,
            &cert,
            &key,
            "updated-tokenboard",
        )
        .await;
        let page = mount(
            &cluster.daemons[1],
            "/",
            &ca_pem,
            &cert,
            &key,
            "updated-page",
        )
        .await;
        (tokenboard, page)
    });
    assert_eq!(
        element_text(&updated_tokenboard.dead_render, "tb-version").as_deref(),
        Some("1.3.0")
    );
    assert_eq!(
        element_text(&updated_tokenboard.dead_render, "tb-build-generated").as_deref(),
        Some("true")
    );
    let updated_manifest = element_text(&updated_tokenboard.dead_render, "tb-build-manifest")
        .expect("updated manifest digest");
    assert_ne!(
        updated_manifest, old_manifest,
        "the replacement must be a separately assembled native artifact"
    );

    let tokenized = runtime.block_on(event(
        &mut updated_tokenboard,
        "tokenize-v2",
        "tokenize_sample",
    ));
    assert!(tokenized.contains("\"version\":\"1.3.0\""), "{tokenized}");
    for token in ["parse", "HTTP", "Response"] {
        assert!(tokenized.contains(&format!("\"{token}\"")), "{tokenized}");
    }
    assert!(
        !tokenized.contains("\"parseHTTPResponse\""),
        "the replacement must execute the changed native rule: {tokenized}"
    );

    let pool = runtime.block_on(event(&mut updated_tokenboard, "updated-pool", "pool_stats"));
    assert_eq!(integer(&pool, "capacity"), 2);
    let score = runtime.block_on(event(&mut updated_tokenboard, "updated-score", "score"));
    assert!(
        score.contains("\"score\":"),
        "the replacement's typed Rust-to-Elixir import must answer: {score}"
    );
    let panel = runtime.block_on(event(
        &mut updated_tokenboard,
        "updated-panel",
        "native_panel",
    ));
    assert!(
        panel.contains("\"generated\":true") && panel.contains("dreamvm-tokenboard"),
        "updated node observability must describe its assembled native component: {panel}"
    );

    // EPMD registration proves that the replacement is discoverable, but a
    // one-shot PubSub broadcast can still race pg membership convergence. The
    // replacement's mount-time Presence track uses the same PubSub mesh and is
    // CRDT-synchronised, so seeing its node-qualified user id on the survivor
    // is an active readiness gate for the n2 -> n1 path.
    assert!(
        runtime.block_on(await_frame(
            &mut survivor_page,
            "n2@",
            Duration::from_secs(45)
        )),
        "the replacement's Presence state must reach node 1 before the one-shot PubSub assertion"
    );
    let increment = runtime.block_on(event(&mut updated_page, "rejoin-increment", "increment"));
    assert!(increment.contains("\"status\":\"ok\""), "{increment}");
    assert!(
        runtime.block_on(await_diff(&mut survivor_page, "1", Duration::from_secs(45))),
        "the replacement must rejoin the cluster and reach node 1's existing PubSub session"
    );

    let final_state = runtime.block_on(event(&mut old_tokenboard, "after-rollout", "pool_stats"));
    assert_eq!(
        integer(&final_state, "in_use"),
        1,
        "node 1's unrelated reservation must survive the complete replacement"
    );
    let old_rule = runtime.block_on(event(
        &mut old_tokenboard,
        "old-rule-still-live",
        "tokenize_sample",
    ));
    assert!(old_rule.contains("\"version\":\"1.2.0\""), "{old_rule}");
    assert!(old_rule.contains("\"parseHTTPResponse\""), "{old_rule}");
}
