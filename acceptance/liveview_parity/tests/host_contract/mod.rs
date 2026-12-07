//! Test-only real Phoenix callbacks; application facts stay in captured services.
use super::{ClusterPki, Duration, Instant, WsClient, attribute, decode_base64, frame, tls_client};
use dreamvm::bif::BifCallError;
use dreamvm::embed::{BeamEnvironment, SchedulerTopology};
use dreamvm::imports::beam_module;
use dreamvm::prelude::*;
use dreamvm::process::CallError;
use dreamvm::process::{ProcessMonitor, Ref};
use dreamvm_liveview::prelude::*;
use dreamvm_liveview::{MapValueRef, RenderField};
use dreamvm_test::toolchain::{ElixirInstallation, OtpInstallation};
use std::collections::HashMap;
use std::io::Write as _;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};

const CALL: Duration = Duration::from_secs(3);
const HOST_WAIT: Duration = Duration::from_millis(500);
// These counters observe only the unique test view bodies/types below. They
// hold no capability, view state, runtime hook or VM-wide instrumentation.
static COMPLETED: AtomicUsize = AtomicUsize::new(0);
static CANCELLED: AtomicUsize = AtomicUsize::new(0);
static STRUCTURAL_ENTRIES: AtomicUsize = AtomicUsize::new(0);

#[derive(Assigns, Encode, Decode, Clone)]
struct State {
    owner: String,
    app: String,
    count: i64,
    status: String,
}
#[derive(Encode, Decode, Request)]
#[reply(State)]
enum RequestMessage {
    Read {
        claim: String,
        connected: bool,
    },
    Set {
        claim: String,
        mode: String,
        count: i64,
    },
}
#[derive(LiveEvent)]
enum Event {
    Set { mode: String, count: String },
}
#[derive(Field, Encode)]
enum Info {
    Published { app: String, count: i64 },
}
/// Spans one callback's service call. Dropping it before `finish` means the
/// callback future was cancelled while it waited.
struct InFlight {
    finished: bool,
}
impl InFlight {
    fn finish(mut self) {
        self.finished = true;
    }
}
impl Drop for InFlight {
    fn drop(&mut self) {
        let counter = if self.finished {
            &COMPLETED
        } else {
            &CANCELLED
        };
        counter.fetch_add(1, Ordering::SeqCst);
    }
}

#[beam_module("Elixir.Phoenix.PubSub")]
mod pubsub {
    #[import(process)]
    pub(super) fn subscribe(pubsub: Atom, topic: String) -> Atom;
    #[import]
    pub(super) fn broadcast(pubsub: Atom, topic: String, message: Info) -> Atom;
}
#[beam_module("Elixir.Registry")]
mod registry {
    #[import]
    pub(super) fn lookup(registry: Atom, key: String) -> Vec<(Pid, OwnedTerm)>;
}
pub(super) fn pubsub_name() -> Atom {
    atom("Elixir.Tokenboard.PubSub")
}

// Each compiled view binds its service name and claim. Browser params select
// neither the native service nor the capability used by its requests.
fn service_name(app: usize) -> Atom {
    atom(if app == 0 {
        "host_fixture_first_service"
    } else {
        "host_fixture_second_service"
    })
}
async fn exchange(
    app: usize,
    ctx: &mut ViewCtx<'_>,
    request: RequestMessage,
) -> Result<State, BifCallError> {
    let in_flight = InFlight { finished: false };
    let result = ctx.call(service_name(app), request, HOST_WAIT).await;
    in_flight.finish();
    result
}
struct AppView<const APP: usize>;
impl<const APP: usize> LiveView for AppView<APP> {
    const NAME: &'static str = if APP == 0 {
        "host_fixture_first"
    } else {
        "host_fixture_second"
    };
    type Assigns = State;
    type Event = Event;
    type Info = Info;
    fn template() -> &'static Template<State> {
        heex!(
            State,
            "<section id=\"host\"><p id=\"owner\">{@owner}</p><p id=\"app\">{@app}</p><p id=\"count\">{@count}</p><p id=\"status\">{@status}</p></section>"
        )
    }
    fn mount(
        _: Payload<'_>,
        _: Payload<'_>,
        _: Payload<'_>,
        ctx: &MountCtx<'_>,
    ) -> Result<ViewStep<State>, ViewError> {
        let mounting = ctx.pid();
        Ok(ctx.async_step(move |ctx| {
            Box::pin(async move {
                let beam_self: Pid = ctx.apply("erlang", "self", &[] as &[i64]).await?;
                if beam_self != mounting || beam_self != ctx.pid() {
                    return Err(ViewError::InvalidField.into());
                }
                let connected = ctx.connected();
                if connected {
                    pubsub::subscribe(ctx, pubsub_name(), app_name(APP).into()).await?;
                }
                let request = RequestMessage::Read {
                    claim: claim(APP).into(),
                    connected,
                };
                let state = exchange(APP, ctx, request).await?;
                if state.owner != beam_self.to_string() {
                    return Err(ViewError::InvalidField.into());
                }
                Ok(ViewReady::new(state))
            })
        }))
    }
    async fn handle_event(
        Event::Set { mode, count }: Event,
        mut state: State,
        ctx: &mut ViewCtx<'_>,
    ) -> Result<ViewReady<State>, LiveViewError> {
        let count = count.parse().map_err(|_| ViewError::InvalidField)?;
        // This suspended frame holds the temporary value through the wait.
        // Phoenix must never see it, whether the call succeeds, fails or is
        // cancelled.
        let previous = std::mem::replace(&mut state.count, -999);
        let raise = [atom("for_phoenix")];
        if mode == "uncaught-raise" {
            ctx.apply::<_, i64>("erlang", "error", &raise).await?;
        }
        if mode == "caught-raise" {
            let caught = ctx.apply_caught::<_, i64>("erlang", "error", &raise);
            if caught.await?.is_ok() {
                return Err(ViewError::InvalidField.into());
            }
        }
        let propagate = mode == "hold-uncaught";
        let request = RequestMessage::Set {
            claim: claim(APP).into(),
            mode,
            count,
        };
        state = match exchange(APP, ctx, request).await {
            Ok(new) if new.owner == ctx.pid().to_string() => new,
            Ok(_) => return Err(ViewError::InvalidField.into()),
            Err(error) if propagate => return Err(error.into()),
            Err(error) => State {
                count: previous,
                status: match &error {
                    BifCallError::Call(call) if matches!(**call, CallError::Timeout) => "timeout",
                    _ => "server unavailable",
                }
                .into(),
                ..state
            },
        };
        Ok(ViewReady::new(state).reply([("handled", true)])?)
    }
    async fn handle_info(
        info: Info,
        mut state: State,
        _: &mut ViewCtx<'_>,
    ) -> Result<ViewReady<Self::Assigns>, LiveViewError> {
        let Info::Published { app, count } = info;
        if app != state.app {
            return Err(ViewError::InvalidField.into());
        }
        state.count = count;
        Ok(ViewReady::new(state))
    }
}
register_live_view!(AppView<0>);
register_live_view!(AppView<1>);

fn claim(app: usize) -> &'static str {
    if app == 0 {
        "first-server-capability"
    } else {
        "second-server-capability"
    }
}
fn app_name(app: usize) -> &'static str {
    if app == 0 { "first" } else { "second" }
}

#[derive(Decode)]
enum ServiceInfo {
    #[term(rename = "DOWN", tuple)]
    Down {
        reference: Ref,
        object_type: Atom,
        subscriber: Pid,
        reason: OwnedTerm,
    },
}
#[derive(Clone, Debug, PartialEq, Eq)]
enum Observed {
    Subscribed(usize, Pid),
    Accepted(usize, Pid, String),
    Released(usize, Pid),
    Down(usize, Pid),
}
#[derive(Default)]
struct Facts {
    count: i64,
    accepted: usize,
    subscriptions: HashMap<Pid, ProcessMonitor>,
    gates: HashMap<String, mpsc::SyncSender<()>>,
    hold_subscription: bool,
    last_down: String,
}
struct Service {
    app: usize,
    facts: Arc<Mutex<Facts>>,
    observed: mpsc::SyncSender<Observed>,
}
impl TypedGenServer for Service {
    type Calls = RequestMessage;
    type Cast = NoMessage;
    type Info = ServiceInfo;
    fn handle_info(&mut self, info: ServiceInfo, _: &mut ServiceContext<'_>) -> TypedAction<Self> {
        let ServiceInfo::Down {
            reference,
            object_type,
            subscriber,
            reason,
        } = info;
        assert_eq!(object_type, atom("process"));
        let mut facts = self.facts.lock().unwrap();
        if facts
            .subscriptions
            .get(&subscriber)
            .is_some_and(|m| m.reference() == &reference)
        {
            facts.subscriptions.remove(&subscriber);
            facts.last_down = format!("{reason:?}");
            self.observed
                .try_send(Observed::Down(self.app, subscriber))
                .unwrap();
        }
        TypedAction::Continue
    }
}
impl HandleCall<RequestMessage> for Service {
    fn handle_call(
        &mut self,
        request: RequestMessage,
        ctx: &mut ServiceContext<'_>,
    ) -> TypedCallReply<State, Self> {
        let subscriber = ctx.client_pid().expect("a call has a caller").clone();
        let mut facts = self.facts.lock().unwrap();
        let (request_claim, connected) = match &request {
            RequestMessage::Read { claim, connected } => (claim, *connected),
            RequestMessage::Set { claim, .. } => (claim, false),
        };
        if request_claim != claim(self.app) {
            return TypedCallReply::Reply(State {
                owner: subscriber.to_string(),
                app: app_name(self.app).into(),
                count: facts.count,
                status: "rejected".into(),
            });
        }
        if connected && !facts.subscriptions.contains_key(&subscriber) {
            facts
                .subscriptions
                .insert(subscriber.clone(), ctx.monitor(&subscriber).unwrap());
            self.observed
                .try_send(Observed::Subscribed(self.app, subscriber.clone()))
                .unwrap();
        }
        let mut mode = if connected && std::mem::take(&mut facts.hold_subscription) {
            "hold-subscription".into()
        } else {
            String::new()
        };
        if let RequestMessage::Set {
            mode: requested,
            count,
            ..
        } = request
        {
            facts.count = count;
            facts.accepted += 1;
            mode = requested;
            self.observed
                .try_send(Observed::Accepted(
                    self.app,
                    subscriber.clone(),
                    mode.clone(),
                ))
                .unwrap();
        }
        let reply = State {
            owner: subscriber.to_string(),
            app: app_name(self.app).into(),
            count: facts.count,
            status: "published".into(),
        };
        if mode == "normal" {
            for recipient in facts.subscriptions.keys() {
                ctx.send(
                    recipient.clone(),
                    Info::Published {
                        app: app_name(self.app).into(),
                        count: facts.count,
                    },
                )
                .unwrap();
            }
        }
        if mode == "die" {
            return TypedCallReply::stop_noreply(atom("controlled_host_stop"));
        }
        if mode.starts_with("hold") {
            let (release, waiting) = mpsc::sync_channel(1);
            assert!(facts.gates.insert(mode, release).is_none());
            let reply_to = ctx.take_reply_to().expect("a call has a reply handle");
            let node = ctx.node().clone();
            let observed = self.observed.clone();
            let app = self.app;
            std::thread::spawn(move || {
                if waiting.recv_timeout(Duration::from_secs(30)).is_ok() {
                    let _ = observed.try_send(Observed::Released(app, subscriber));
                    let _ = node.reply(reply_to, reply);
                }
            });
            return TypedCallReply::NoReply;
        }
        TypedCallReply::Reply(reply)
    }
}

#[beam_module("Elixir.Tokenboard.Endpoint")]
mod endpoint {
    #[import]
    pub(super) fn server_info(scheme: Atom) -> (Atom, ((i64, i64, i64, i64), i64));
}
#[beam_module("Elixir.Tokenboard.StructuralProbe")]
mod snapshot {
    #[import]
    pub(super) fn html(pid: Pid) -> String;
}
#[beam_module("erlang")]
mod erlang {
    #[import]
    pub(super) fn exit(pid: Pid, reason: Atom) -> bool;
    #[import]
    pub(super) fn is_process_alive(pid: Pid) -> bool;
}

/// Starts the Phoenix application on one scheduler and returns its HTTPS port.
pub(super) fn boot(configure: impl FnOnce(VmConfig) -> VmConfig) -> (Vm, u16, ClusterPki) {
    let root = PathBuf::from(
        std::env::var_os("DREAMVM_LIVEVIEW_PARITY_BEAM_ROOT").expect(
            "prepare locked MIX_ENV=test parity fixture and set DREAMVM_LIVEVIEW_PARITY_BEAM_ROOT",
        ),
    );
    let otp = OtpInstallation::discover().unwrap();
    let elixir = ElixirInstallation::discover().unwrap();
    let pki = ClusterPki::generate("host-contract", 0);
    let environment = BeamEnvironment::from_pairs([
        ("TOKENBOARD_PORT", "0".into()),
        (
            "TOKENBOARD_CERT",
            pki.https.cert_pem.to_string_lossy().into_owned(),
        ),
        (
            "TOKENBOARD_KEY",
            pki.https.key_pem.to_string_lossy().into_owned(),
        ),
    ])
    .unwrap();
    let config = VmConfig::new()
        .scheduler_topology(SchedulerTopology::single())
        .library_dir(otp.root().join("lib"))
        .library_dir(elixir.root().join("lib"))
        .library_dir(root.join("lib"))
        .beam_environment(environment)
        .start_application("tokenboard");
    let vm = Vm::start_blocking(configure(config)).unwrap();
    let (tag, (_, port)) = endpoint::server_info_blocking(vm.node(), atom("https"), CALL).unwrap();
    assert_eq!(tag, atom("ok"));
    (vm, port.try_into().unwrap(), pki)
}

/// The page Phoenix serves before the socket connects.
pub(super) async fn dead_render(port: u16, pki: &ClusterPki, path: &str) -> String {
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
    response.body_string()
}

/// Connects the page in `html` and sends its join, without awaiting the reply.
pub(super) async fn send_join(
    port: u16,
    pki: &ClusterPki,
    path: &str,
    html: &str,
) -> (WsClient, String) {
    let topic = format!("lv:{}", attribute(html, "id"));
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
    ws.send_text(&serde_json::json!(["1","1",topic,"phx_join",{"url":format!("https://localhost:{port}{path}"),"params":{"_csrf_token":"","_mounts":0},"session":attribute(html,"data-phx-session"),"static":attribute(html,"data-phx-static")}]).to_string()).await.unwrap();
    (ws, topic)
}

struct Fixture {
    vm: Option<Vm>,
    facts: [Arc<Mutex<Facts>>; 2],
    observed: mpsc::Receiver<Observed>,
    port: u16,
    pki: ClusterPki,
}
impl Fixture {
    fn start() -> Self {
        let (vm, port, pki) = boot(|config| config);
        let facts = [
            Arc::new(Mutex::new(Facts::default())),
            Arc::new(Mutex::new(Facts::default())),
        ];
        let (sender, observed) = mpsc::sync_channel(64);
        for (app, facts) in facts.iter().enumerate() {
            vm.node()
                .spawn_named_service_once_blocking(
                    service_name(app),
                    Service {
                        app,
                        facts: Arc::clone(facts),
                        observed: sender.clone(),
                    },
                )
                .unwrap();
        }
        Self {
            vm: Some(vm),
            facts,
            observed,
            port,
            pki,
        }
    }
    fn vm(&self) -> &Vm {
        self.vm.as_ref().unwrap()
    }
    fn next(&self) -> Observed {
        self.observed
            .recv_timeout(CALL)
            .expect("real host/subscriber barrier")
    }
    fn release(&self, app: usize, mode: &str) {
        self.facts[app]
            .lock()
            .unwrap()
            .gates
            .remove(mode)
            .expect("accepted deferred call")
            .send(())
            .unwrap();
    }
    fn html(&self, pid: &Pid) -> String {
        String::from_utf8(decode_base64(
            &snapshot::html_blocking(self.vm().node(), pid.clone(), CALL).unwrap(),
        ))
        .unwrap()
    }
    fn stop(&mut self) {
        assert_eq!(
            self.vm.take().unwrap().stop_blocking(),
            ShutdownOutcome::Drained
        );
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        for facts in &self.facts {
            let mut facts = match facts.lock() {
                Ok(facts) => facts,
                Err(poisoned) => poisoned.into_inner(),
            };
            facts.gates.clear();
        }
        if let Some(vm) = self.vm.take() {
            let outcome = vm.stop_blocking();
            let _ = writeln!(
                std::io::stderr(),
                "host fixture fallback cleanup: {outcome:?}"
            );
        }
    }
}

async fn begin_join(fixture: &Fixture, app: usize) -> (WsClient, String) {
    let path = if app == 0 {
        "/host-first"
    } else {
        "/host-second"
    };
    let before = fixture.facts[app].lock().unwrap().subscriptions.len();
    let html = dead_render(fixture.port, &fixture.pki, path).await;
    assert_eq!(
        fixture.facts[app].lock().unwrap().subscriptions.len(),
        before,
        "dead render cannot subscribe"
    );
    send_join(fixture.port, &fixture.pki, path, &html).await
}

async fn join(fixture: &Fixture, app: usize, deadline: Instant) -> (WsClient, String, Pid) {
    let (mut ws, topic) = begin_join(fixture, app).await;
    let joined = frame(&mut ws, Some("1"), "phx_reply", deadline).await;
    assert_eq!(joined[4]["status"], "ok", "{joined}");
    let Observed::Subscribed(observed_app, pid) = fixture.next() else {
        panic!("connected mount must subscribe")
    };
    assert_eq!(observed_app, app);
    assert_eq!(
        super::unescape(joined[4]["response"]["rendered"]["0"].as_str().unwrap()),
        pid.to_string(),
        "the service's caller must be the callback PID"
    );
    (ws, topic, pid)
}

async fn send_set(ws: &mut WsClient, topic: &str, reference: &str, mode: &str, count: i64) {
    ws.send_text(&serde_json::json!(["1",reference,topic,"event",{"type":"click","event":"set","value":{"mode":mode,"count":count.to_string()}}]).to_string()).await.unwrap();
}

async fn set_reply(ws: &mut WsClient, reference: &str, deadline: Instant) -> serde_json::Value {
    for _ in 0..8 {
        let wire = ws
            .read_frame(deadline.saturating_duration_since(Instant::now()).min(CALL))
            .await
            .unwrap();
        let text = wire.text();
        assert!(
            !text.contains("-999"),
            "temporary assigns were published: {text}"
        );
        let value: serde_json::Value = serde_json::from_str(&text).unwrap();
        if value[1] == reference && value[3] == "phx_reply" {
            assert_eq!(value[4]["status"], "ok");
            assert_eq!(
                value[4]["response"]["diff"]["r"]["handled"], true,
                "{value}"
            );
            return value;
        }
    }
    panic!("missing finite host event acknowledgement")
}

fn assert_count(fixture: &Fixture, pid: &Pid, count: i64, status: &str) {
    let html = fixture.html(pid);
    assert!(
        html.contains(&format!("id=\"count\">{count}</p>")),
        "{html}"
    );
    assert!(
        html.contains(&format!("id=\"status\">{status}</p>")),
        "{html}"
    );
    assert!(!html.contains("-999"));
}

fn completed() -> usize {
    COMPLETED.load(Ordering::SeqCst)
}

/// Waits for `expected` cancelled callbacks in total, then checks there are no more.
fn assert_cancelled(expected: usize) {
    let deadline = Instant::now() + CALL;
    while CANCELLED.load(Ordering::SeqCst) < expected && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(CANCELLED.load(Ordering::SeqCst), expected);
}

fn pubsub_subscribers(fixture: &Fixture, app: usize) -> Vec<Pid> {
    let topic = app_name(app).into();
    registry::lookup_blocking(fixture.vm().node(), pubsub_name(), topic, CALL)
        .unwrap()
        .into_iter()
        .map(|(pid, _)| pid)
        .collect()
}

#[test]
fn real_host_faults_cancellation_and_reconnect_keep_original_callback_ownership() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let mut fixture = Fixture::start();
    let initial = completed();
    let deadline = Instant::now() + Duration::from_secs(25);
    runtime.block_on(async {
        let (mut first, first_topic, first_pid) = join(&fixture, 0, deadline).await;
        let (mut second, second_topic, second_pid) = join(&fixture, 1, deadline).await;
        assert_ne!(first_pid, second_pid);
        assert!(
            completed() > initial,
            "mount must complete a real service call"
        );
        // The subscriber Phoenix.PubSub recorded is the same process, and only
        // that process receives the topic's broadcast.
        assert_eq!(
            pubsub_subscribers(&fixture, 0),
            std::slice::from_ref(&first_pid)
        );
        let published = Info::Published {
            app: app_name(0).into(),
            count: 5,
        };
        pubsub::broadcast_blocking(
            fixture.vm().node(),
            pubsub_name(),
            app_name(0).into(),
            published,
            CALL,
        )
        .unwrap();
        assert_count(&fixture, &first_pid, 5, "published");
        assert_count(&fixture, &second_pid, 0, "published");
        send_set(&mut first, &first_topic, "2", "normal", 10).await;
        assert_eq!(
            fixture.next(),
            Observed::Accepted(0, first_pid.clone(), "normal".into())
        );
        set_reply(&mut first, "2", deadline).await;
        assert_count(&fixture, &first_pid, 10, "published");
        assert_count(&fixture, &second_pid, 0, "published");
        send_set(&mut second, &second_topic, "2", "normal", 20).await;
        assert_eq!(
            fixture.next(),
            Observed::Accepted(1, second_pid.clone(), "normal".into())
        );
        set_reply(&mut second, "2", deadline).await;
        assert_count(&fixture, &first_pid, 10, "published");
        assert_count(&fixture, &second_pid, 20, "published");

        send_set(&mut first, &first_topic, "3", "hold-timeout", 11).await;
        assert_eq!(
            fixture.next(),
            Observed::Accepted(0, first_pid.clone(), "hold-timeout".into())
        );
        // A different original channel/service remains schedulable while the
        // first channel's callback waits for its service.
        send_set(&mut second, &second_topic, "3", "normal", 21).await;
        assert_eq!(
            fixture.next(),
            Observed::Accepted(1, second_pid.clone(), "normal".into())
        );
        set_reply(&mut second, "3", deadline).await;
        set_reply(&mut first, "3", deadline).await;
        assert_count(&fixture, &first_pid, 10, "timeout");
        assert_eq!(fixture.facts[0].lock().unwrap().accepted, 2);
        assert_eq!(
            fixture.facts[0].lock().unwrap().count,
            11,
            "timeout cannot erase accepted app work"
        );
        let finished = completed();
        fixture.release(0, "hold-timeout");
        assert_eq!(fixture.next(), Observed::Released(0, first_pid.clone()));
        send_set(&mut second, &second_topic, "4", "normal", 22).await;
        assert_eq!(
            fixture.next(),
            Observed::Accepted(1, second_pid.clone(), "normal".into())
        );
        set_reply(&mut second, "4", deadline).await;
        assert_eq!(
            completed(),
            finished + 1,
            "a late reply completed another callback"
        );
        assert_count(&fixture, &first_pid, 10, "timeout");

        let cancelled = CANCELLED.load(Ordering::SeqCst);
        send_set(&mut first, &first_topic, "4", "hold-killed", 12).await;
        assert_eq!(
            fixture.next(),
            Observed::Accepted(0, first_pid.clone(), "hold-killed".into())
        );
        assert!(
            erlang::exit_blocking(fixture.vm().node(), first_pid.clone(), atom("kill"), CALL)
                .unwrap()
        );
        assert_eq!(fixture.next(), Observed::Down(0, first_pid.clone()));
        assert_cancelled(cancelled + 1);
        assert!(
            !erlang::is_process_alive_blocking(fixture.vm().node(), first_pid.clone(), CALL)
                .unwrap()
        );
        assert!(
            fixture.facts[0].lock().unwrap().subscriptions.is_empty(),
            "monitor DOWN must release without a terminate hook"
        );
        drop(first);
        let (first, _, replacement_pid) = join(&fixture, 0, deadline).await;
        assert_ne!(first_pid, replacement_pid);
        assert_count(&fixture, &replacement_pid, 12, "published");
        assert_eq!(
            fixture.facts[0].lock().unwrap().accepted,
            3,
            "reconnect cannot replay the prior command"
        );
        let finished = completed();
        fixture.release(0, "hold-killed");
        assert_eq!(fixture.next(), Observed::Released(0, first_pid.clone()));
        send_set(&mut second, &second_topic, "5", "normal", 23).await;
        assert_eq!(
            fixture.next(),
            Observed::Accepted(1, second_pid.clone(), "normal".into())
        );
        set_reply(&mut second, "5", deadline).await;
        assert_eq!(completed(), finished + 1, "a killed callback completed");
        assert_count(&fixture, &replacement_pid, 12, "published");

        assert!(
            erlang::exit_blocking(
                fixture.vm().node(),
                replacement_pid.clone(),
                atom("kill"),
                CALL
            )
            .unwrap()
        );
        assert_eq!(fixture.next(), Observed::Down(0, replacement_pid));
        drop(first);
        fixture.facts[0].lock().unwrap().hold_subscription = true;
        let (pending, _) = begin_join(&fixture, 0).await;
        let Observed::Subscribed(0, pending_pid) = fixture.next() else {
            panic!("gated connected mount subscription")
        };
        assert!(
            erlang::exit_blocking(fixture.vm().node(), pending_pid.clone(), atom("kill"), CALL)
                .unwrap()
        );
        assert_eq!(fixture.next(), Observed::Down(0, pending_pid.clone()));
        assert_cancelled(cancelled + 2);
        let (mut first, first_topic, newest_pid) = join(&fixture, 0, deadline).await;
        let finished = completed();
        fixture.release(0, "hold-subscription");
        assert_eq!(fixture.next(), Observed::Released(0, pending_pid));
        send_set(&mut second, &second_topic, "6", "normal", 24).await;
        assert_eq!(
            fixture.next(),
            Observed::Accepted(1, second_pid.clone(), "normal".into())
        );
        set_reply(&mut second, "6", deadline).await;
        assert_eq!(
            completed(),
            finished + 1,
            "stale subscription reply reached a new callback"
        );
        assert_count(&fixture, &newest_pid, 12, "published");
        assert_eq!(fixture.facts[0].lock().unwrap().subscriptions.len(), 1);
        assert!(
            fixture.facts[0]
                .lock()
                .unwrap()
                .subscriptions
                .contains_key(&newest_pid)
        );
        drop(pending);

        send_set(&mut first, &first_topic, "2", "die", 30).await;
        assert_eq!(
            fixture.next(),
            Observed::Accepted(0, newest_pid.clone(), "die".into())
        );
        set_reply(&mut first, "2", deadline).await;
        assert_count(&fixture, &newest_pid, 12, "server unavailable");
        assert_eq!(fixture.facts[0].lock().unwrap().accepted, 4);
        assert_eq!(fixture.facts[0].lock().unwrap().count, 30);
        drop(first);

        // A caught exception leaves the callback able to await again.
        send_set(&mut second, &second_topic, "7", "caught-raise", 25).await;
        assert_eq!(
            fixture.next(),
            Observed::Accepted(1, second_pid.clone(), "caught-raise".into())
        );
        set_reply(&mut second, "7", deadline).await;
        assert_count(&fixture, &second_pid, 25, "published");

        // An uncaught one ends the channel with its original reason.
        send_set(&mut second, &second_topic, "8", "uncaught-raise", 26).await;
        frame(&mut second, Some("1"), "phx_error", deadline).await;
        assert_eq!(fixture.next(), Observed::Down(1, second_pid));
        let reason = std::mem::take(&mut fixture.facts[1].lock().unwrap().last_down);
        assert!(reason.contains("for_phoenix"), "{reason}");
        assert_eq!(fixture.facts[1].lock().unwrap().count, 25);
        drop(second);

        // So does an uncaught timeout, and the service keeps the work.
        let (mut second, second_topic, second_pid) = join(&fixture, 1, deadline).await;
        send_set(&mut second, &second_topic, "2", "hold-uncaught", 27).await;
        assert_eq!(
            fixture.next(),
            Observed::Accepted(1, second_pid.clone(), "hold-uncaught".into())
        );
        frame(&mut second, Some("1"), "phx_error", deadline).await;
        assert_eq!(fixture.next(), Observed::Down(1, second_pid));
        let reason = std::mem::take(&mut fixture.facts[1].lock().unwrap().last_down);
        assert!(reason.contains("timeout"), "{reason}");
        assert_eq!(fixture.facts[1].lock().unwrap().count, 27);
        assert_cancelled(cancelled + 2);
        drop(second);
    });
    fixture.stop();

    // VM retirement owns this separate still-waiting original channel. The
    // service may stop first, so the callback either sees it go down or is
    // cancelled. It settles once either way, with no artificial reply.
    let settled = || completed() + CANCELLED.load(Ordering::SeqCst);
    let mut fixture = Fixture::start();
    runtime.block_on(async {
        let (mut channel, topic, pid) =
            join(&fixture, 0, Instant::now() + Duration::from_secs(8)).await;
        send_set(&mut channel, &topic, "2", "hold-vm-stop", 40).await;
        assert_eq!(
            fixture.next(),
            Observed::Accepted(0, pid, "hold-vm-stop".into())
        );
        let before = settled();
        fixture.stop();
        assert_eq!(settled(), before + 1);
        assert_eq!(fixture.facts[0].lock().unwrap().accepted, 1);
        assert_eq!(fixture.facts[0].lock().unwrap().count, 40);
        drop(channel);
    });
}

struct ObservedText(String);
impl Field for ObservedText {
    fn read(value: MapValueRef<'_>, budget: &ProjectionBudget) -> Result<Self, ViewError> {
        STRUCTURAL_ENTRIES.fetch_add(1, Ordering::SeqCst);
        String::read(value, budget).map(Self)
    }
    fn write(&self, budget: &ProjectionBudget) -> Result<Value, ViewError> {
        self.0.write(budget)
    }
}
impl RenderField for ObservedText {
    fn render(&self, budget: &ProjectionBudget) -> Result<Dynamic, ViewError> {
        STRUCTURAL_ENTRIES.fetch_add(1, Ordering::SeqCst);
        self.0.render(budget)
    }
}
impl dreamvm_liveview::html::AttributeText for ObservedText {
    fn attribute_text(&self) -> std::borrow::Cow<'_, str> {
        STRUCTURAL_ENTRIES.fetch_add(1, Ordering::SeqCst);
        std::borrow::Cow::Borrowed(&self.0)
    }
}
#[derive(Assigns)]
struct Row {
    label: ObservedText,
    value: i64,
    enabled: bool,
    title: ObservedText,
    class: ObservedText,
    identity: ObservedText,
}
impl ComponentAssigns for Row {
    fn template() -> &'static Template<Self> {
        heex!(Self, "<p class={@class}>{@label}{@value}</p>")
    }
}
#[derive(Assigns)]
struct Page {
    marker: ObservedText,
    detail: Option<Component<Row>>,
    rows: KeyedRows<Row>,
}
#[derive(Encode)]
struct PageInput {
    #[term(rename = "__dreamvm_view__")]
    key: String,
    /// Zero: the view is linked into this binary.
    #[term(rename = "__dreamvm_render_gen__")]
    render_gen: u64,
    marker: String,
    detail: Option<Component<InputRow>>,
    rows: KeyedRows<InputRow>,
}
#[derive(Assigns, Encode)]
struct InputRow {
    label: String,
    value: i64,
    enabled: bool,
    title: String,
    class: String,
    identity: String,
}
#[derive(LiveEvent)]
enum Noop {
    Noop,
}
struct FairView;
impl LiveView for FairView {
    const NAME: &'static str = "host_fair_rows";
    type Assigns = Page;
    type Event = Noop;
    type Info = Noop;
    fn template() -> &'static Template<Page> {
        heex!(
            Page,
            "<section><i>{@marker}</i>{@detail}<div>{@rows}</div></section>"
        )
    }
    fn mount(
        _: Payload<'_>,
        _: Payload<'_>,
        _: Payload<'_>,
        _: &MountCtx<'_>,
    ) -> Result<ViewStep<Self::Assigns>, ViewError> {
        Ok(ViewStep::ready(Page {
            marker: ObservedText("root".into()),
            detail: None,
            rows: KeyedRows::empty(),
        }))
    }
    async fn handle_event(
        _: Noop,
        state: Page,
        _: &mut ViewCtx<'_>,
    ) -> Result<ViewReady<Self::Assigns>, LiveViewError> {
        Ok(ViewReady::new(state))
    }
}
register_live_view!(FairView);

#[beam_module("Elixir.Tokenboard.HostProbe")]
mod probe {
    #[import]
    pub(super) fn prepare(assigns: PageInput) -> OwnedTerm;
    #[import]
    pub(super) fn evaluate(dynamics: OwnedTerm) -> i64;
    #[import]
    pub(super) fn fairness(assigns: PageInput) -> (i64, i64, i64, i64, i64, i64, i64);
    #[import]
    pub(super) fn phase_sample(mode: Atom, assigns: PageInput) -> PhaseSample;
    #[import]
    pub(super) fn equivalent(assigns: PageInput) -> bool;
}

#[derive(Decode, Debug)]
struct PhaseSample {
    header_us: i64,
    dynamic_us: i64,
    maximum_gap_us: i64,
    before_ticks: i64,
    during_ticks: i64,
    after_ticks: i64,
    rows: i64,
    adapter_loaded: bool,
}

fn wide_page() -> PageInput {
    let row = |n: i64| InputRow {
        label: format!("row {n}"),
        value: n,
        enabled: true,
        title: "ordinary".into(),
        class: "row".into(),
        identity: format!("id-{n}"),
    };
    PageInput {
        key: FairView::NAME.into(),
        render_gen: 0,
        marker: "root".into(),
        detail: Some(Component::new(row(0))),
        rows: KeyedRows::new((0..1024).map(|n| (RowKey::from(n), row(n))).collect()).unwrap(),
    }
}

#[test]
fn cold_native_max_rows_complete_within_the_native_resource_budget() {
    let mut fixture = Fixture::start();
    let node = fixture.vm().node();
    // This is the first maximum-size call in its fresh VM. Neither equivalence
    // checks nor prepared-closure exercises may warm the workload first.
    let baseline = STRUCTURAL_ENTRIES.load(Ordering::SeqCst);
    let sample = probe::phase_sample_blocking(node, atom("native"), wide_page(), CALL).unwrap();
    let delta = STRUCTURAL_ENTRIES.load(Ordering::SeqCst) - baseline;
    assert!(
        delta > 0,
        "cold native preparation did not project the fixture"
    );
    assert_eq!(sample.rows, 1024);
    assert!(sample.before_ticks > 0 && sample.after_ticks > 0);
    eprintln!(
        "cold native 1024 six-field rows: header={}us, dynamics={}us, complete={}us, sibling gap={}us, ticks={}/{}/{} projection_delta={delta}",
        sample.header_us,
        sample.dynamic_us,
        sample.header_us + sample.dynamic_us,
        sample.maximum_gap_us,
        sample.before_ticks,
        sample.during_ticks,
        sample.after_ticks,
    );
    // A short native callback may have no in-phase sibling turn. Its complete
    // production cost, including snapshots and term construction, stays bounded.
    assert!(
        sample.header_us + sample.dynamic_us <= 100_000,
        "canonical O1 complete cold native preparation exceeded 100ms"
    );
    let before = STRUCTURAL_ENTRIES.load(Ordering::SeqCst);
    assert!(probe::equivalent_blocking(node, wide_page(), CALL).unwrap());
    assert_eq!(
        STRUCTURAL_ENTRIES.load(Ordering::SeqCst) - before,
        2 * delta
    );
    fixture.stop();
}

#[test]
fn max_rows_avoid_projection_reentry_and_keep_the_vm_sibling_responsive() {
    let mut fixture = Fixture::start();
    let node = fixture.vm().node();
    let mut projection_delta = None;
    for temperature in ["cold", "warm"] {
        // Measure progress specifically during preparation, before normalization
        // or later row-closure evaluation can hide a preparation-only stall.
        let baseline = STRUCTURAL_ENTRIES.load(Ordering::SeqCst);
        let sample =
            probe::phase_sample_blocking(node, atom("adapter"), wide_page(), CALL).unwrap();
        let delta = STRUCTURAL_ENTRIES.load(Ordering::SeqCst) - baseline;
        assert!(delta > 0, "Adapter preparation did not project the fixture");
        if let Some(expected) = projection_delta {
            assert_eq!(delta, expected);
        }
        projection_delta = Some(delta);
        assert_eq!(sample.rows, 1024);
        eprintln!(
            "{temperature} Adapter 1024 six-field rows: header={}us, dynamics+conversion={}us, complete={}us, preparation sibling gap={}us, ticks={}/{}/{} projection_delta={delta}",
            sample.header_us,
            sample.dynamic_us,
            sample.header_us + sample.dynamic_us,
            sample.maximum_gap_us,
            sample.before_ticks,
            sample.during_ticks,
            sample.after_ticks,
        );
        assert!(
            sample.before_ticks > 0 && sample.during_ticks > 0 && sample.after_ticks > 0,
            "sibling did not progress before/during/after Adapter preparation"
        );
        assert!(
            sample.maximum_gap_us <= 100_000,
            "canonical O1 sibling gap during Adapter preparation exceeded 100ms"
        );
    }
    // Preserve the complete preparation-plus-closure progress exercise as well
    // as the separate preparation-only observations above.
    let (rows, prepare_us, render_us, maximum_gap_us, before_ticks, during_ticks, after_ticks) =
        probe::fairness_blocking(node, wide_page(), CALL).unwrap();
    assert_eq!(rows, 1024);
    assert!(
        before_ticks > 0 && during_ticks > 0 && after_ticks > 0,
        "sibling did not progress across every render phase: {before_ticks}/{during_ticks}/{after_ticks}"
    );
    eprintln!(
        "1024 six-field rows: prepare={prepare_us}us, prepare+closures={render_us}us, sibling max gap={maximum_gap_us}us"
    );
    assert!(
        maximum_gap_us <= 100_000,
        "canonical O1 single-scheduler sibling gap exceeded the predeclared 100ms gate"
    );
    let baseline = STRUCTURAL_ENTRIES.load(Ordering::SeqCst);
    assert!(probe::equivalent_blocking(node, wide_page(), CALL).unwrap());
    assert_eq!(
        STRUCTURAL_ENTRIES.load(Ordering::SeqCst) - baseline,
        2 * projection_delta.unwrap(),
        "raw/prepared equivalence or closure evaluation reentered native projection"
    );
    let baseline = STRUCTURAL_ENTRIES.load(Ordering::SeqCst);
    let prepared = probe::prepare_blocking(node, wide_page(), CALL).unwrap();
    let before = STRUCTURAL_ENTRIES.load(Ordering::SeqCst);
    assert!(
        before > baseline,
        "the counter must observe genuine native preparation"
    );
    for _ in 0..2 {
        assert_eq!(
            probe::evaluate_blocking(node, prepared.clone(), CALL).unwrap(),
            1024
        );
    }
    assert_eq!(
        STRUCTURAL_ENTRIES.load(Ordering::SeqCst),
        before,
        "Phoenix child/row closures reentered this fixture's native projection"
    );
    fixture.stop();
}

#[test]
#[ignore = "serialized phase diagnosis; select native or adapter in a fresh process"]
fn diagnose_max_row_preparation_phases_without_changing_the_acceptance_gate() {
    let mode = match std::env::var("TOKENBOARD_HOST_PHASE").unwrap().as_str() {
        "native" => atom("native"),
        "adapter" => atom("adapter"),
        _ => panic!("select native or adapter phase diagnosis"),
    };
    let mut fixture = Fixture::start();
    let mut expected_delta = None;
    for temperature in ["cold", "warm"] {
        let before = STRUCTURAL_ENTRIES.load(Ordering::SeqCst);
        let sample =
            probe::phase_sample_blocking(fixture.vm().node(), mode.clone(), wide_page(), CALL)
                .unwrap();
        let delta = STRUCTURAL_ENTRIES.load(Ordering::SeqCst) - before;
        assert!(delta > 0);
        if let Some(expected) = expected_delta {
            assert_eq!(delta, expected);
        }
        expected_delta = Some(delta);
        assert_eq!(sample.rows, 1024);
        assert!(sample.before_ticks > 0 && sample.after_ticks > 0);
        // A short atomic native phase may have no in-phase sibling turn. Record
        // that observation; the automatic resource gates remain separate.
        eprintln!(
            "phase={mode} temperature={temperature} header_us={} dynamic_us={} preparation_us={} sibling_gap_us={} ticks={}/{}/{} adapter_loaded={} projection_delta={delta}",
            sample.header_us,
            sample.dynamic_us,
            sample.header_us + sample.dynamic_us,
            sample.maximum_gap_us,
            sample.before_ticks,
            sample.during_ticks,
            sample.after_ticks,
            sample.adapter_loaded
        );
    }
    let before = STRUCTURAL_ENTRIES.load(Ordering::SeqCst);
    assert!(probe::equivalent_blocking(fixture.vm().node(), wide_page(), CALL).unwrap());
    assert_eq!(
        STRUCTURAL_ENTRIES.load(Ordering::SeqCst) - before,
        2 * expected_delta.unwrap(),
        "BEAM normalization/closure evaluation reentered native projection"
    );
    fixture.stop();
}
