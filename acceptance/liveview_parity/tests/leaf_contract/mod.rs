//! A hot-reloaded leaf view behind the shipped adapter and a real Phoenix
//! socket. The diffs asserted here are the ones Phoenix sends to the browser.

use std::path::Path;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use dreamvm::imports::beam_module;
use dreamvm::messaging::ReplyTo;
use dreamvm::prelude::*;
use dreamvm_host_runtime::dev_reload::DevReloadRegistry;
use serde_json::{Value, json};

use super::host_contract::{boot, dead_render, pubsub_name, send_join};
use super::{ClusterPki, WsClient, event, frame};

#[path = "../../../../crates/dreamvm-liveview/tests/lifecycle/leaf.rs"]
mod leaf;

const WAIT: Duration = Duration::from_secs(10);

#[beam_module("Elixir.Phoenix.PubSub")]
mod pubsub {
    #[import]
    pub(super) fn broadcast(pubsub: Atom, topic: String, message: Atom) -> Atom;
}

#[derive(Encode, Decode, Request)]
#[reply(i64)]
enum Gate {
    Amount,
}

/// Hands each caller's reply handle to the test.
struct GateService(mpsc::Sender<ReplyTo>);

impl TypedGenServer for GateService {
    type Calls = Gate;
    type Cast = NoMessage;
    type Info = NoMessage;
}

impl HandleCall<Gate> for GateService {
    fn handle_call(&mut self, _: Gate, ctx: &mut ServiceContext<'_>) -> TypedCallReply<i64, Self> {
        self.0.send(ctx.take_reply_to().unwrap()).unwrap();
        TypedCallReply::NoReply
    }
}

fn soon() -> Instant {
    Instant::now() + WAIT
}

/// Builds and loads the view showing `field`, with its first assign named `count`.
fn load(leaves: &leaf::Leaves, field: &str, count: &str) {
    let source = include_str!("view.rs")
        .replace("FIELD", field)
        .replace("COUNT", count);
    leaves.load("lv_contract", &[("lib.rs", &source)]).unwrap();
}

async fn join(port: u16, pki: &ClusterPki) -> (WsClient, String, Value) {
    let html = dead_render(port, pki, "/leaf").await;
    let (mut ws, topic) = send_join(port, pki, "/leaf", &html).await;
    let joined = frame(&mut ws, Some("1"), "phx_reply", soon()).await;
    assert_eq!(joined[4]["status"], "ok", "{joined}");
    (ws, topic, joined[4]["response"]["rendered"].clone())
}

#[test]
fn leaf_callbacks_and_reloads_keep_phoenix_diffs_correct() {
    if !DevReloadRegistry::is_dlopen_available() {
        eprintln!("skip: this build cannot load leaf crates");
        return;
    }
    let scratch = tempfile::tempdir().unwrap();
    let crates = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../crates");
    let leaves = leaf::Leaves::new(&crates, scratch.path(), "parity");
    load(&leaves, "count", "count");
    let (vm, port, pki) = boot(VmConfig::enable_dev_reload);
    let (callers, waiting) = mpsc::channel();
    vm.node()
        .spawn_named_service_once_blocking(atom("leaf_gate"), GateService(callers))
        .unwrap();
    let runtime = tokio::runtime::Runtime::new().unwrap();
    runtime.block_on(async {
        let (mut ws, topic, rendered) = join(port, &pki).await;
        assert_eq!(rendered["0"], "1");
        assert_eq!(rendered["1"], "mounted");

        // The mount step subscribed the channel process.
        pubsub::broadcast_blocking(
            vm.node(),
            pubsub_name(),
            "leaf".into(),
            atom("published"),
            WAIT,
        )
        .unwrap();
        let pushed = frame(&mut ws, None, "diff", soon()).await;
        assert_eq!(pushed[4], json!({"1": "published"}));

        // Callback, Elixir function, async BIF, BEAM call: all one process.
        let diff = event(&mut ws, &topic, "2", "reenter", json!({}), soon()).await;
        assert_eq!(diff, json!({"1": "same=true value=42"}));

        // `{@count}` becomes `{@total}` with an equal fingerprint. Neither value
        // changes, so only an untracked render can replace what is on screen.
        load(&leaves, "total", "count");
        let note = json!({"text": "reloaded"});
        let diff = event(&mut ws, &topic, "3", "note", note, soon()).await;
        assert_eq!(diff["0"], "2", "{diff}");
        assert_eq!(diff["1"], "reloaded", "{diff}");
        assert_eq!(diff["2"]["k"]["0"]["0"], "2", "{diff}");
        assert!(diff.get("s").is_none(), "same fingerprint: {diff}");
        // Tracking resumes on the next render.
        let note = json!({"text": "tracked"});
        let diff = event(&mut ws, &topic, "4", "note", note, soon()).await;
        assert_eq!(diff, json!({"1": "tracked"}));

        // A panic drops the suspended frame once and takes down one channel.
        let guard = scratch.path().join("drops");
        let click = json!({"type": "click", "event": "panic", "value": {"guard": guard}});
        ws.send_text(&json!(["1", "5", topic, "event", click]).to_string())
            .await
            .unwrap();
        frame(&mut ws, Some("1"), "phx_error", soon()).await;
        assert_eq!(std::fs::read(&guard).unwrap(), b"x");

        // A callback of the old code finishes after its assign was renamed.
        // Phoenix renders that result with the code that produced it.
        load(&leaves, "count", "count");
        let (mut ws, topic, rendered) = join(port, &pki).await;
        assert_eq!(rendered["0"], "1");
        let click = json!({"type": "click", "event": "add", "value": {}});
        ws.send_text(&json!(["1", "2", topic, "event", click]).to_string())
            .await
            .unwrap();
        let reply_to = waiting.recv_timeout(WAIT).unwrap();
        load(&leaves, "total", "amount");
        vm.node().reply(reply_to, 6_i64).unwrap();
        let reply = frame(&mut ws, Some("2"), "phx_reply", soon()).await;
        assert_eq!(reply[4]["response"]["diff"], json!({"0": "7"}), "{reply}");
        let (_ws, _, rendered) = join(port, &pki).await;
        assert_eq!(rendered["0"], "2", "new sockets run the new code");
    });
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}
