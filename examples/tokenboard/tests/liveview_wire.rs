//! One real Phoenix wire transaction, independently driven on stock and Rust.
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use dreamvm_acceptance::pki::ClusterPki;
use dreamvm_test_toolchain::{ElixirInstallation, OtpInstallation};
use serde_json::{Value, json};

// Reuse the acceptance socket implementation, not a second WebSocket parser.
const COOKIE: &str = "tokenboard_wire_unused_dist_cookie";
#[allow(dead_code)]
#[path = "../../../crates/dreamvm-acceptance/tests/harness/tls_client.rs"]
mod tls_client;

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
    ws: &mut tls_client::WsClient,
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
    ws: &mut tls_client::WsClient,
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
    ws.send_frame(tls_client::WsOpcode::Close, &[])
        .await
        .unwrap();
    let closed = ws.read_frame(Duration::from_secs(5)).await.unwrap();
    assert_eq!(closed.opcode, tls_client::WsOpcode::Close);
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
