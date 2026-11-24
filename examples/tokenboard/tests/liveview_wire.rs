//! One real Phoenix wire transaction, independently driven on stock and Rust.
#![forbid(unsafe_code)]

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use dreamvm_acceptance::https as tls_client;
use dreamvm_acceptance::pki::ClusterPki;
use dreamvm_acceptance::ws::{WsClient, WsOpcode, open_tls};
use dreamvm_test::toolchain::{ElixirInstallation, OtpInstallation};
use serde_json::{Value, json};

mod host_contract;

pub(crate) fn decode_base64(input: &str) -> Vec<u8> {
    fn sextet(byte: u8) -> Option<u8> {
        match byte {
            b'A'..=b'Z' => Some(byte - b'A'),
            b'a'..=b'z' => Some(byte - b'a' + 26),
            b'0'..=b'9' => Some(byte - b'0' + 52),
            b'+' => Some(62),
            b'/' => Some(63),
            _ => None,
        }
    }
    let clean: Vec<u8> = input
        .bytes()
        .filter(|byte| !byte.is_ascii_whitespace())
        .collect();
    assert_eq!(clean.len() % 4, 0, "invalid Base64 length");
    let mut out = Vec::with_capacity((clean.len() / 4) * 3);
    for chunk in clean.as_chunks::<4>().0 {
        let a = sextet(chunk[0]).expect("valid Base64 byte 0");
        let b = sextet(chunk[1]).expect("valid Base64 byte 1");
        out.push((a << 2) | (b >> 4));
        if chunk[2] != b'=' {
            let c = sextet(chunk[2]).expect("valid Base64 byte 2");
            out.push((b << 4) | (c >> 2));
            if chunk[3] != b'=' {
                let d = sextet(chunk[3]).expect("valid Base64 byte 3");
                out.push((c << 6) | d);
            }
        }
    }
    out
}

struct Server {
    child: Child,
    input: ChildStdin,
    lines: mpsc::Receiver<String>,
}
impl Server {
    fn start(mut command: Command) -> Self {
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .unwrap();
        let input = child.stdin.take().unwrap();
        let stdout = child.stdout.take().unwrap();
        let (send, lines) = mpsc::channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let Ok(line) = line else {
                    break;
                };
                if send.send(line).is_err() {
                    break;
                }
            }
        });
        Self {
            child,
            input,
            lines,
        }
    }
    fn line(&mut self, prefix: &str, deadline: Instant) -> String {
        loop {
            let line = self
                .lines
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .unwrap_or_else(|e| {
                    panic!("missing {prefix}: {e}; child={:?}", self.child.try_wait())
                });
            if line.starts_with(prefix) {
                return line;
            }
            eprintln!("server: {line}");
        }
    }
    fn command(&mut self, line: &str) {
        writeln!(self.input, "{line}").unwrap();
        self.input.flush().unwrap();
    }
    fn wait(&mut self, deadline: Instant) {
        loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                assert!(status.success(), "server exit: {status}");
                return;
            }
            assert!(Instant::now() < deadline, "server did not stop");
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}
impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
fn attribute(html: &str, key: &str) -> String {
    let start = html.find(&format!("{key}=\"")).unwrap() + key.len() + 2;
    html[start..].split('"').next().unwrap().into()
}
fn unescape(text: &str) -> String {
    text.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&")
}
async fn frame(
    ws: &mut WsClient,
    reference: Option<&str>,
    event: &str,
    deadline: Instant,
) -> Value {
    for _ in 0..8 {
        let remaining = deadline
            .saturating_duration_since(Instant::now())
            .min(Duration::from_secs(5));
        let received = ws.read_frame(remaining).await.unwrap();
        let text = received.text();
        let value: Value = serde_json::from_str(&text).unwrap();
        if value[3] == event
            && match reference {
                Some(r) => value[1] == r,
                None => value[1].is_null(),
            }
        {
            return value;
        }
        eprintln!("other frame: {value}");
    }
    panic!("missing {event} for {reference:?}")
}
async fn event(
    ws: &mut WsClient,
    topic: &str,
    r: &str,
    name: &str,
    payload: Value,
    deadline: Instant,
) -> Value {
    ws.send_text(
        &json!(["1",r,topic,"event",{"type":"click","event":name,"value":payload}]).to_string(),
    )
    .await
    .unwrap();
    let reply = frame(ws, Some(r), "phx_reply", deadline).await;
    assert_eq!(reply[0], "1");
    assert_eq!(reply[2], topic);
    assert_eq!(reply[4]["status"], "ok");
    reply[4]["response"]["diff"].clone()
}
async fn exercise(
    server: &mut Server,
    stock: bool,
    port: u16,
    pki: &ClusterPki,
    deadline: Instant,
) {
    server.line("READY", deadline);
    let path = if stock { "/stock" } else { "/" };
    for (asset, global) in [
        ("/phoenix/phoenix.js", "var Phoenix"),
        ("/liveview/phoenix_live_view.js", "var LiveView"),
    ] {
        let response = tls_client::https_get(
            port,
            asset,
            &pki.ca_pem,
            &pki.https.cert_pem,
            &pki.https.key_pem,
        )
        .await
        .unwrap();
        assert_eq!(response.status, 200, "browser asset {asset}");
        assert!(
            response.body_string().contains(global),
            "missing browser global in {asset}"
        );
    }
    let response = tls_client::https_get(
        port,
        path,
        &pki.ca_pem,
        &pki.https.cert_pem,
        &pki.https.key_pem,
    )
    .await
    .unwrap();
    assert_eq!(response.status, 200);
    let html = response.body_string();
    assert!(html.contains("<div id=\"counter\">0</div>"), "{html}");
    assert!(html.contains("&lt;Rust &amp; Phoenix&gt;"), "{html}");
    assert!(!html.contains("<Rust & Phoenix>"));
    let id = attribute(&html, "id");
    assert!(id.starts_with("phx-"));
    let topic = format!("lv:{id}");
    let session = attribute(&html, "data-phx-session");
    let static_token = attribute(&html, "data-phx-static");
    let mut ws = tls_client::ws_connect(
        port,
        "/live/websocket",
        "vsn=2.0.0",
        &pki.ca_pem,
        &pki.https.cert_pem,
        &pki.https.key_pem,
    )
    .await
    .unwrap();
    ws.send_text(
        &json!(["1","1",topic,"phx_join",{
            "url":format!("https://localhost:{port}{path}"),
            "params":{"_csrf_token":"","_mounts":0},"session":session,"static":static_token
        }])
        .to_string(),
    )
    .await
    .unwrap();
    let join = frame(&mut ws, Some("1"), "phx_reply", deadline).await;
    assert_eq!(join[0], "1");
    assert_eq!(join[2], topic);
    assert_eq!(join[4]["status"], "ok", "{join}");
    eprintln!("join stock={stock}: {join}");
    let rendered = &join[4]["response"]["rendered"];
    assert!(
        rendered.get("r").is_none(),
        "multi-root template advertised one root: {join}"
    );
    let statics = rendered["s"].as_array().unwrap_or_else(|| {
        rendered["p"][rendered["s"]
            .as_u64()
            .expect("static reference")
            .to_string()]
        .as_array()
        .expect("referenced static segments")
    });
    assert_eq!(statics.len(), 4);
    assert_eq!(rendered["0"], "0", "{join}");
    assert_eq!(rendered["1"], "&lt;Rust &amp; Phoenix&gt;", "{join}");
    let owner = unescape(rendered["2"].as_str().unwrap());
    if stock {
        server.command(&format!("pid {owner}"));
    } else {
        server.command("pid");
    }
    assert_eq!(
        server.line("CHANNEL_PID=", deadline),
        format!("CHANNEL_PID={owner}")
    );
    let increment = event(&mut ws, &topic, "2", "increment", json!({}), deadline).await;
    assert_eq!(increment["0"], "1");
    assert!(
        increment.get("1").is_none() && increment.get("2").is_none(),
        "unchanged fields rerendered: {increment}"
    );
    let rename = event(
        &mut ws,
        &topic,
        "3",
        "rename",
        json!({"label":"<renamed & safe>"}),
        deadline,
    )
    .await;
    assert_eq!(rename["1"], "&lt;renamed &amp; safe&gt;");
    assert!(rename.get("0").is_none() && rename.get("2").is_none());
    let push = event(&mut ws, &topic, "4", "push", json!({}), deadline).await;
    assert_eq!(push["e"], json!([["counter-push",{"count":1}]]));
    server.command("tick");
    assert_eq!(
        server.line("TICK_SENT=", deadline),
        format!("TICK_SENT={owner}")
    );
    let info = frame(&mut ws, None, "diff", deadline).await;
    assert_eq!(info[0], "1");
    assert_eq!(info[2], topic);
    assert_eq!(info[4]["0"], "2", "{info}");
    assert_eq!(info[4]["e"], json!([["server-push",{"count":2}]]));
    assert!(info[4].get("1").is_none() && info[4].get("2").is_none());
    ws.send_text(&json!(["1", "5", topic, "phx_leave", {}]).to_string())
        .await
        .unwrap();
    let left = frame(&mut ws, Some("5"), "phx_reply", deadline).await;
    assert_eq!(left[0], "1");
    assert_eq!(left[2], topic);
    assert_eq!(left[4]["status"], "ok");
    server.command("retired");
    assert_eq!(
        server.line("CHANNEL_RETIRED=", deadline),
        format!("CHANNEL_RETIRED={owner}")
    );
    // The channel must already be gone before transport cleanup can stop it.
    ws.send_frame(WsOpcode::Close, &[]).await.unwrap();
    let closed = ws.read_frame(Duration::from_secs(5)).await.unwrap();
    assert_eq!(closed.opcode, WsOpcode::Close);
    drop(ws);
    server.command("quit");
    server.line(
        if stock {
            "STOPPED"
        } else {
            "shutdown: Drained"
        },
        deadline,
    );
    server.wait(deadline);
}
fn ebins(root: &Path) -> Vec<PathBuf> {
    let mut paths = std::fs::read_dir(root.join("lib"))
        .unwrap()
        .map(|p| p.unwrap().path().join("ebin"))
        .filter(|p| p.is_dir())
        .collect::<Vec<_>>();
    paths.sort();
    paths
}
#[test]
fn rust_counter_matches_stock_phoenix_http_websocket_and_channel_lifecycle() {
    let root = PathBuf::from(
        std::env::var_os("TOKENBOARD_BEAM_ROOT")
            .expect("prepare Tokenboard with MIX_ENV=test and set TOKENBOARD_BEAM_ROOT"),
    );
    let otp = OtpInstallation::discover().unwrap();
    let elixir = ElixirInstallation::discover().unwrap();
    let pki = ClusterPki::generate("tokenboard", 0);
    let deadline = Instant::now() + Duration::from_secs(120);
    let runtime = tokio::runtime::Runtime::new().unwrap();
    // Exercise the independent stock view first, then the actual Rust route.
    for stock in [true, false] {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let mut command = if stock {
            let mut command = Command::new(elixir.executable("elixir").unwrap());
            for path in ebins(&root) {
                command.arg("-pa").arg(path);
            }
            command
                .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("beam/test_support/run_stock.exs"));
            command
        } else {
            Command::new(env!("CARGO_BIN_EXE_dreamvm-tokenboard-example"))
        };
        command
            .env("TOKENBOARD_PORT", port.to_string())
            .env("TOKENBOARD_CERT", &pki.https.cert_pem)
            .env("TOKENBOARD_KEY", &pki.https.key_pem)
            .env("TOKENBOARD_BEAM_ROOT", &root)
            .env("DREAM_OTP_ROOT", otp.root())
            .env("DREAM_ELIXIR_ROOT", elixir.root())
            .env("ERL_FLAGS", "+S 2:2");
        drop(listener);
        let mut server = Server::start(command);
        runtime.block_on(exercise(&mut server, stock, port, &pki, deadline));
    }
}

// A second journey compares independently authored ordinary HEEx with the
// structural Rust producer. Snapshots are materialized by Phoenix itself.
async fn structure_join(
    server: &mut Server,
    stock: bool,
    port: u16,
    path: &str,
    pki: &ClusterPki,
    deadline: Instant,
) -> (WsClient, String, String) {
    let response = tls_client::https_get(
        port,
        path,
        &pki.ca_pem,
        &pki.https.cert_pem,
        &pki.https.key_pem,
    )
    .await
    .unwrap();
    assert_eq!(response.status, 200);
    let html = response.body_string();
    assert!(html.contains("id=\"structure\""), "{html}");
    let id = attribute(&html, "id");
    let topic = format!("lv:{id}");
    let mut ws = tls_client::ws_connect(
        port,
        "/live/websocket",
        "vsn=2.0.0",
        &pki.ca_pem,
        &pki.https.cert_pem,
        &pki.https.key_pem,
    )
    .await
    .unwrap();
    ws.send_text(&json!(["1","1",topic,"phx_join",{"url":format!("https://localhost:{port}{path}"),"params":{"_csrf_token":"","_mounts":0,"replay":"public-wire-identity"},"session":attribute(&html,"data-phx-session"),"static":attribute(&html,"data-phx-static")}]).to_string()).await.unwrap();
    let joined = frame(&mut ws, Some("1"), "phx_reply", deadline).await;
    assert_eq!(joined[4]["status"], "ok", "{joined}");
    let owner = joined[4]["response"]["rendered"]["0"]
        .as_str()
        .expect("owner text dynamic")
        .to_owned();
    if stock {
        server.command(&format!("pid {}", unescape(&owner)));
    } else {
        server.command("pid");
    }
    assert_eq!(
        server.line("CHANNEL_PID=", deadline),
        format!("CHANNEL_PID={}", unescape(&owner))
    );
    (ws, topic, owner)
}
fn structure_snapshot(server: &mut Server, owner: &str, deadline: Instant) -> String {
    server.command("snapshot");
    let line = server.line("HTML=", deadline);
    let bytes = decode_base64(line.strip_prefix("HTML=").unwrap());
    String::from_utf8(bytes).unwrap().replace(owner, "OWNER")
}
// Explicit wire identity, event payload/context and deadline stay visible here.
#[allow(clippy::too_many_arguments)]
async fn structure_event(
    ws: &mut WsClient,
    topic: &str,
    r: &str,
    name: &str,
    value: Value,
    form: bool,
    patch: bool,
    deadline: Instant,
) -> Value {
    ws.send_text(&json!(["1",r,topic,"event",{"type":if form{"form"}else{"click"},"event":name,"value":value}]).to_string()).await.unwrap();
    let mut response = None;
    let mut patched = !patch;
    for _ in 0..8 {
        let incoming = ws
            .read_frame(
                deadline
                    .saturating_duration_since(Instant::now())
                    .min(Duration::from_secs(10)),
            )
            .await
            .unwrap();
        let message: Value = serde_json::from_str(&incoming.text()).unwrap();
        if message[3] == "phx_reply" && message[1] == r {
            assert_eq!(message[4]["status"], "ok", "{message}");
            response = Some(message[4]["response"].clone());
        } else if message[3] == "live_patch" {
            assert!(
                message[4]["to"].as_str().unwrap().ends_with("?tab=details"),
                "{message}"
            );
            patched = true;
        } else {
            eprintln!("structural frame: {message}");
        }
        if patched && let Some(response) = response.take() {
            return response;
        }
    }
    panic!("missing event reply/navigation for {name}")
}
async fn close_structure_transport(ws: &mut WsClient, deadline: Instant) {
    ws.send_frame(WsOpcode::Close, &[]).await.unwrap();
    for _ in 0..8 {
        let frame = ws
            .read_frame(
                deadline
                    .saturating_duration_since(Instant::now())
                    .min(Duration::from_secs(5)),
            )
            .await
            .unwrap();
        if frame.opcode == WsOpcode::Close {
            return;
        }
    }
    panic!("transport did not complete WebSocket close")
}
async fn structure_exercise(
    server: &mut Server,
    stock: bool,
    port: u16,
    pki: &ClusterPki,
    deadline: Instant,
) -> Vec<String> {
    server.line("READY", deadline);
    let path = if stock {
        "/stock-structure"
    } else {
        "/structure"
    };
    let (mut ws, topic, owner) = structure_join(server, stock, port, path, pki, deadline).await;
    let mut snapshots = vec![structure_snapshot(server, &owner, deadline)];
    assert!(snapshots[0].contains("&lt;Rust &amp; Phoenix&gt;"));
    for (r, name) in [
        ("2", "toggle"),
        ("3", "detail"),
        ("4", "reorder"),
        ("5", "insert"),
        ("6", "delete"),
    ] {
        let response =
            structure_event(&mut ws, &topic, r, name, json!({}), false, false, deadline).await;
        assert!(response["diff"].is_object(), "{response}");
        snapshots.push(structure_snapshot(server, &owner, deadline));
    }
    assert!(snapshots[1].contains("disabled"));
    assert!(!snapshots[2].contains("<aside id=\"detail\">"));
    assert!(
        snapshots[3].find("id=\"row-2\"").unwrap() < snapshots[3].find("id=\"row-1\"").unwrap()
    );
    assert!(!snapshots[5].contains("id=\"row-1\""));
    structure_event(
        &mut ws,
        &topic,
        "7",
        "edit",
        json!("value=dirty+%3C%26%3E%22%27&_target=value"),
        true,
        false,
        deadline,
    )
    .await;
    snapshots.push(structure_snapshot(server, &owner, deadline));
    assert!(
        snapshots[6].contains("value=\"dirty &lt;&amp;&gt;&quot;&#39;\""),
        "{}",
        snapshots[6]
    );
    let reply = structure_event(
        &mut ws,
        &topic,
        "8",
        "host",
        json!("value=%3Chost+%26+safe%3E"),
        true,
        false,
        deadline,
    )
    .await;
    assert_eq!(reply["diff"]["r"], json!({"accepted":true}), "{reply}");
    snapshots.push(structure_snapshot(server, &owner, deadline));
    assert!(snapshots[7].contains("host: &lt;host &amp; safe&gt;"));
    server.command("tick");
    server.line("TICK_SENT=", deadline);
    frame(&mut ws, None, "diff", deadline).await;
    snapshots.push(structure_snapshot(server, &owner, deadline));
    structure_event(
        &mut ws,
        &topic,
        "9",
        "patch",
        json!({}),
        false,
        true,
        deadline,
    )
    .await;
    snapshots.push(structure_snapshot(server, &owner, deadline));
    assert!(snapshots[9].contains("id=\"route\">details</div>"));
    let response = structure_event(
        &mut ws,
        &topic,
        "10",
        "navigate",
        json!({}),
        false,
        false,
        deadline,
    )
    .await;
    let destination = response["live_redirect"]["to"]
        .as_str()
        .expect("ordinary Phoenix live navigation");
    assert_eq!(
        destination,
        if stock {
            "/stock-structure-next"
        } else {
            "/structure-next"
        }
    );
    server.command("retired");
    server.line("CHANNEL_RETIRED=", deadline);
    close_structure_transport(&mut ws, deadline).await;
    drop(ws);
    let (mut next, topic, next_owner) =
        structure_join(server, stock, port, destination, pki, deadline).await;
    assert_ne!(
        owner, next_owner,
        "live navigation must replace the channel"
    );
    snapshots.push(structure_snapshot(server, &next_owner, deadline));
    next.send_text(&json!(["1", "11", topic, "phx_leave", {}]).to_string())
        .await
        .unwrap();
    frame(&mut next, Some("11"), "phx_reply", deadline).await;
    close_structure_transport(&mut next, deadline).await;
    drop(next);
    server.command("retired");
    server.line("CHANNEL_RETIRED=", deadline);
    server.command("quit");
    server.line(
        if stock {
            "STOPPED"
        } else {
            "shutdown: Drained"
        },
        deadline,
    );
    server.wait(deadline);
    snapshots
}
#[test]
fn structural_rust_matches_independent_heex_attrs_rows_forms_host_and_navigation() {
    let root = PathBuf::from(
        std::env::var_os("TOKENBOARD_BEAM_ROOT")
            .expect("prepare locked Tokenboard MIX_ENV=test fixture"),
    );
    let otp = OtpInstallation::discover().unwrap();
    let elixir = ElixirInstallation::discover().unwrap();
    let pki = ClusterPki::generate("tokenboard-structural", 0);
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let deadline = Instant::now() + Duration::from_secs(180);
    let mut oracle: Option<Vec<String>> = None;
    for stock in [true, false] {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let mut command = if stock {
            let mut command = Command::new(elixir.executable("elixir").unwrap());
            for path in ebins(&root) {
                command.arg("-pa").arg(path);
            }
            command
                .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("beam/test_support/run_stock.exs"));
            command
        } else {
            Command::new(env!("CARGO_BIN_EXE_dreamvm-tokenboard-example"))
        };
        command
            .env("TOKENBOARD_PORT", port.to_string())
            .env("TOKENBOARD_CERT", &pki.https.cert_pem)
            .env("TOKENBOARD_KEY", &pki.https.key_pem)
            .env("TOKENBOARD_BEAM_ROOT", &root)
            .env("DREAM_OTP_ROOT", otp.root())
            .env("DREAM_ELIXIR_ROOT", elixir.root())
            .env("ERL_FLAGS", "+S 2:2");
        drop(listener);
        let mut server = Server::start(command);
        let snapshots =
            runtime.block_on(structure_exercise(&mut server, stock, port, &pki, deadline));
        if let Some(expected) = oracle.as_ref() {
            assert_eq!(snapshots.len(), expected.len());
            for (index, (actual, expected)) in snapshots.iter().zip(expected).enumerate() {
                assert_eq!(
                    actual, expected,
                    "Rust structural HTML differs from ordinary stock HEEx at stage {index}"
                );
            }
        } else {
            oracle = Some(snapshots);
        }
    }
}

#[test]
fn structural_browser_preserves_keyed_focus_dirty_forms_and_real_navigation() {
    let root = PathBuf::from(
        std::env::var_os("TOKENBOARD_BEAM_ROOT")
            .expect("prepare locked Tokenboard MIX_ENV=test fixture"),
    );
    let _ = std::env::var_os("TOKENBOARD_PLAYWRIGHT_MODULE")
        .expect("set TOKENBOARD_PLAYWRIGHT_MODULE to the installed Playwright module");
    let _ = std::env::var_os("TOKENBOARD_CHROMIUM")
        .expect("set TOKENBOARD_CHROMIUM to an installed Chromium executable");
    let otp = OtpInstallation::discover().unwrap();
    let elixir = ElixirInstallation::discover().unwrap();
    let pki = ClusterPki::generate("tokenboard-browser", 0);
    let deadline = Instant::now() + Duration::from_secs(240);
    for (stock, mode) in [
        (true, "websocket"),
        (false, "websocket"),
        (true, "longpoll"),
        (false, "longpoll"),
    ] {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let mut command = if stock {
            let mut command = Command::new(elixir.executable("elixir").unwrap());
            for path in ebins(&root) {
                command.arg("-pa").arg(path);
            }
            command
                .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("beam/test_support/run_stock.exs"));
            command
        } else {
            Command::new(env!("CARGO_BIN_EXE_dreamvm-tokenboard-example"))
        };
        command
            .env("TOKENBOARD_PORT", port.to_string())
            .env("TOKENBOARD_CERT", &pki.https.cert_pem)
            .env("TOKENBOARD_KEY", &pki.https.key_pem)
            .env("TOKENBOARD_BEAM_ROOT", &root)
            .env("DREAM_OTP_ROOT", otp.root())
            .env("DREAM_ELIXIR_ROOT", elixir.root())
            .env("ERL_FLAGS", "+S 2:2");
        drop(listener);
        let mut server = Server::start(command);
        server.line("READY", deadline);
        let path = if stock {
            "/stock-structure"
        } else {
            "/structure"
        };
        let output = Command::new("mise")
            .args(["exec", "--", "node"])
            .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/structural_browser.cjs"))
            .arg(format!("https://localhost:{port}{path}"))
            .arg(mode)
            .output()
            .expect("run actual browser fixture");
        assert!(
            output.status.success(),
            "browser failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let stdout = String::from_utf8(output.stdout).unwrap();
        assert!(stdout.lines().any(|line| line == "BROWSER_OK"), "{stdout}");
        assert!(
            stdout
                .lines()
                .any(|line| line == format!("OPAQUE_ROUTE_OK {mode}")),
            "{stdout}"
        );
        let owner = stdout
            .lines()
            .find_map(|line| line.strip_prefix("OWNER="))
            .expect("browser observed its actual channel");
        if stock {
            server.command(&format!("observe {owner}"));
        } else {
            server.command("pid");
        }
        assert_eq!(
            server.line("CHANNEL_PID=", deadline),
            format!("CHANNEL_PID={owner}")
        );
        server.command("retired");
        server.line("CHANNEL_RETIRED=", deadline);
        let stopped_by = Instant::now() + Duration::from_secs(5);
        server.command("quit");
        let outcome = server.line(if stock { "STOPPED" } else { "shutdown:" }, deadline);
        assert_eq!(
            outcome,
            if stock {
                "STOPPED"
            } else {
                "shutdown: Drained"
            },
        );
        server.wait(deadline);
        assert!(std::net::TcpStream::connect(("127.0.0.1", port)).is_err());
        assert!(
            Instant::now() < stopped_by,
            "normal Quit exceeded five seconds"
        );
    }
}

#[test]
fn stalled_tls_quit_preserves_stock_close_allowance_and_vm_deadline() {
    let root = PathBuf::from(
        std::env::var_os("TOKENBOARD_BEAM_ROOT")
            .expect("prepare locked Tokenboard MIX_ENV=test fixture"),
    );
    let otp = OtpInstallation::discover().unwrap();
    let elixir = ElixirInstallation::discover().unwrap();
    let pki = ClusterPki::generate("tokenboard-tls-close", 0);
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let deadline = Instant::now() + Duration::from_secs(120);
    for stock in [true, false] {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let mut command = if stock {
            let mut command = Command::new(elixir.executable("elixir").unwrap());
            for path in ebins(&root) {
                command.arg("-pa").arg(path);
            }
            command
                .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("beam/test_support/run_stock.exs"));
            command.env("TOKENBOARD_STOP_SSL", "true");
            command
        } else {
            Command::new(env!("CARGO_BIN_EXE_dreamvm-tokenboard-example"))
        };
        command
            .env("TOKENBOARD_PORT", port.to_string())
            .env("TOKENBOARD_CERT", &pki.https.cert_pem)
            .env("TOKENBOARD_KEY", &pki.https.key_pem)
            .env("TOKENBOARD_BEAM_ROOT", &root)
            .env("DREAM_OTP_ROOT", otp.root())
            .env("DREAM_ELIXIR_ROOT", elixir.root())
            .env("ERL_FLAGS", "+S 2:2");
        drop(listener);
        let mut server = Server::start(command);
        server.line("READY", deadline);
        let path = if stock {
            "/stock-structure"
        } else {
            "/structure"
        };
        runtime.block_on(quit_with_stalled_tls_transports(
            &mut server,
            stock,
            port,
            path,
            &pki,
            deadline,
        ));
    }
}

// Retain every transport through Quit without replying to close frames. OTP's
// SSL application can spend its five-second allowance awaiting peer closure,
// independently of the HTTP handler's shorter application shutdown grace.
async fn quit_with_stalled_tls_transports(
    server: &mut Server,
    stock: bool,
    port: u16,
    path: &str,
    pki: &ClusterPki,
    deadline: Instant,
) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let (mut ws, _, _) = structure_join(server, stock, port, path, pki, deadline).await;
    let response = tls_client::https_get(
        port,
        "/live/longpoll?vsn=2.0.0",
        &pki.ca_pem,
        &pki.https.cert_pem,
        &pki.https.key_pem,
    )
    .await
    .unwrap();
    let session: Value = serde_json::from_str(&response.body_string()).unwrap();
    assert_eq!(
        session["status"], 410,
        "new real longpoll session: {session}"
    );
    let token = session["token"].as_str().expect("Phoenix longpoll token");
    let mut poll = open_tls(port, &pki.ca_pem, &pki.https.cert_pem, &pki.https.key_pem)
        .await
        .unwrap();
    poll.write_all(format!("GET /live/longpoll?vsn=2.0.0&token={token} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n").as_bytes()).await.unwrap();
    poll.flush().await.unwrap();
    let mut byte = [0];
    assert!(
        tokio::time::timeout(Duration::from_millis(250), poll.read(&mut byte))
            .await
            .is_err(),
        "longpoll must be parked before Quit"
    );
    let mut incomplete = open_tls(port, &pki.ca_pem, &pki.https.cert_pem, &pki.https.key_pem)
        .await
        .unwrap();
    incomplete
        .write_all(b"GET /structure HTTP/1.1\r\nHost: localhost\r\n")
        .await
        .unwrap();
    incomplete.flush().await.unwrap();

    let started = Instant::now();
    let observation_deadline = started + Duration::from_secs(10);
    server.command("quit");
    // Read the server's TLS close_notify while retaining this client's write
    // direction. No client shutdown/close response completes the server's recv.
    assert_eq!(
        tokio::time::timeout(
            observation_deadline.saturating_duration_since(Instant::now()),
            incomplete.read(&mut byte),
        )
        .await
        .expect("server must begin TLS close")
        .expect("server must send TLS close_notify"),
        0,
    );
    assert!(
        incomplete
            .get_mut()
            .1
            .process_new_packets()
            .expect("valid TLS closure")
            .peer_has_closed(),
        "server close_notify must precede the shutdown outcome"
    );
    if stock {
        let receipt = server.line("SSL_STOPPED_MS=", observation_deadline);
        let ssl_ms: u64 = receipt
            .trim_start_matches("SSL_STOPPED_MS=")
            .parse()
            .unwrap();
        assert!(ssl_ms > 0, "stock must actually wait for SSL shutdown");
        // The pinned allowance is five seconds. Permit timer/observation
        // granularity around that boundary; the SDK outcome below is exact.
        assert!(started.elapsed() >= Duration::from_millis(4800));
        eprintln!(
            "stock complete TLS Quit: {:?}; {receipt}",
            started.elapsed()
        );
    }
    let outcome = server.line(
        if stock { "STOPPED" } else { "shutdown:" },
        observation_deadline,
    );
    assert_eq!(
        outcome,
        if stock {
            "STOPPED"
        } else {
            "shutdown: TimedOut"
        }
    );
    server.wait(observation_deadline);
    // A live, noncooperative WebSocket must reach actual peer EOF, possibly
    // after framework channel/close frames, without a client close response.
    ws.wait_for_peer_close(observation_deadline.saturating_duration_since(Instant::now()))
        .await
        .expect("WebSocket peer must close during application Quit");
    for mut stream in [poll, incomplete] {
        let mut bytes = Vec::new();
        // EOF and a TLS close/reset both settle the retained peer. A timeout
        // or a full response cap would leave transport retirement unproven.
        let result = tokio::time::timeout(
            observation_deadline.saturating_duration_since(Instant::now()),
            (&mut stream).take(8192).read_to_end(&mut bytes),
        )
        .await
        .expect("HTTP/TLS peer remained open after Quit");
        if let Err(error) = result {
            assert!(
                matches!(
                    error.kind(),
                    std::io::ErrorKind::UnexpectedEof
                        | std::io::ErrorKind::ConnectionReset
                        | std::io::ErrorKind::ConnectionAborted
                ),
                "HTTP/TLS read failed without establishing peer closure: {error}"
            );
        }
        assert!(bytes.len() < 8192, "unexpected oversized shutdown response");
    }
    assert!(
        tokio::net::TcpStream::connect(("127.0.0.1", port))
            .await
            .is_err(),
        "listener must retire during application Quit"
    );
    assert!(
        Instant::now() < observation_deadline,
        "TLS Quit was unbounded"
    );
}
