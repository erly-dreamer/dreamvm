//! Callback process monitoring on a real embedded runtime.
//!
//! The services queue lifecycle effects from `started` / `handle_continue`,
//! then queue a self-message on the same ordered lane. Observing that message
//! proves the preceding monitor or demonitor has been applied without making
//! the synchronous callback wait for scheduler acknowledgement.

use std::time::Duration;

use dreamvm_host_runtime::raw_gen_server::{
    Call, CallReply, CastReply, Context, ContinueReply, EffectError, GenServer, InfoReply,
};
use dreamvm_host_runtime::{
    CallError, HandleCall, NoMessage, ProcessHandle, ServiceContext, ServiceSpec, ShutdownOutcome,
    TypedAction, TypedCallReply, TypedGenServer, Vm, VmConfig,
};
use dreamvm_messaging::{ProcessEffectError, ProcessMonitor, Request};
use dreamvm_nif::{Decode, Encode, OwnedTerm};
use dreamvm_term::{Pid as DreamPid, Ref as DreamRef};
use erly_etf::Term as EtfTerm;
use erly_symbols::{Atom, Pid as ErlPid, Ref as ErlRef};

const TIMEOUT: Duration = Duration::from_secs(5);

fn atom(name: &str) -> Atom {
    Atom::from_utf8(name.as_bytes()).expect("test atom is valid")
}

#[derive(Clone, Copy)]
enum MonitorMode {
    Keep,
    Demonitor,
}

#[derive(Debug, Clone, PartialEq, Eq, Encode, Decode)]
#[term(tag = "callback_exit")]
struct CallbackExit {
    code: i64,
}

#[derive(Encode, Decode, Request)]
#[term(tuple)]
#[reply(())]
struct StopTarget {
    reason: CallbackExit,
}

struct Target;

impl TypedGenServer for Target {
    type Calls = StopTarget;
    type Cast = NoMessage;
    type Info = NoMessage;
}

impl HandleCall<StopTarget> for Target {
    fn handle_call(
        &mut self,
        request: StopTarget,
        _context: &mut ServiceContext<'_>,
    ) -> TypedCallReply<()> {
        TypedCallReply::stop_no_reply(request.reason)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Encode, Decode)]
#[term(tag = "DOWN")]
struct DownNotice {
    reference: ErlRef,
    kind: Atom,
    object: ErlPid,
    reason: OwnedTerm,
}

#[derive(Encode, Decode)]
#[term(tuple)]
struct CallbackReady;

#[derive(Decode)]
#[term(untagged)]
enum MonitorInfo {
    Down(DownNotice),
    Ready(CallbackReady),
}

#[derive(Debug, Clone, Encode, Decode)]
#[term(tag = "monitor_snapshot")]
struct MonitorSnapshot {
    ready: bool,
    monitor: Option<ErlRef>,
    down: Option<DownNotice>,
    error: Option<Atom>,
}

#[derive(Encode, Decode, Request)]
#[term(tuple)]
#[reply(MonitorSnapshot)]
struct GetMonitorSnapshot;

struct TypedMonitorService {
    target: DreamPid,
    mode: MonitorMode,
    monitor: Option<ProcessMonitor>,
    down: Option<DownNotice>,
    ready: bool,
    error: Option<Atom>,
}

impl TypedMonitorService {
    fn new(target: DreamPid, mode: MonitorMode) -> Self {
        Self {
            target,
            mode,
            monitor: None,
            down: None,
            ready: false,
            error: None,
        }
    }
}

impl TypedGenServer for TypedMonitorService {
    type Calls = GetMonitorSnapshot;
    type Cast = NoMessage;
    type Info = MonitorInfo;

    fn started(&mut self, context: &mut ServiceContext<'_>) -> TypedAction {
        match context.monitor(self.target.clone()) {
            Ok(monitor) => {
                if matches!(self.mode, MonitorMode::Demonitor) {
                    context
                        .demonitor(&monitor)
                        .expect("service VM accepts ordered demonitor");
                }
                self.monitor = Some(monitor);
            }
            Err(ProcessEffectError::RemoteUnsupported) => {
                self.error = Some(atom("remote_unsupported"));
            }
            Err(error) => panic!("unexpected typed monitor error: {error}"),
        }
        context
            .send_self(CallbackReady)
            .expect("service VM accepts ordered ready message");
        TypedAction::Continue
    }

    fn handle_info(
        &mut self,
        message: MonitorInfo,
        _context: &mut ServiceContext<'_>,
    ) -> TypedAction {
        match message {
            MonitorInfo::Down(down) => self.down = Some(down),
            MonitorInfo::Ready(_) => self.ready = true,
        }
        TypedAction::Continue
    }
}

impl HandleCall<GetMonitorSnapshot> for TypedMonitorService {
    fn handle_call(
        &mut self,
        _request: GetMonitorSnapshot,
        _context: &mut ServiceContext<'_>,
    ) -> TypedCallReply<MonitorSnapshot> {
        TypedCallReply::Reply(MonitorSnapshot {
            ready: self.ready,
            monitor: self
                .monitor
                .as_ref()
                .map(|monitor| monitor.reference().to_erly()),
            down: self.down.clone(),
            error: self.error.clone(),
        })
    }
}

struct RawMonitorService;

struct RawMonitorState {
    target: ErlPid,
    mode: MonitorMode,
    monitor: Option<DreamRef>,
    down: Option<EtfTerm>,
    ready: bool,
    error: Option<Atom>,
}

impl GenServer for RawMonitorService {
    type State = RawMonitorState;

    fn init(mut args: EtfTerm) -> Result<Self::State, EtfTerm> {
        let mut elements = match &mut args {
            EtfTerm::Tuple(elements) => std::mem::take(elements),
            _ => return Err(EtfTerm::Atom(atom("badarg"))),
        };
        if elements.len() != 2 {
            return Err(EtfTerm::Atom(atom("badarg")));
        }
        let mode = elements.pop().expect("length checked");
        let mode = match &mode {
            EtfTerm::Atom(mode) if mode.as_str() == "keep" => MonitorMode::Keep,
            EtfTerm::Atom(mode) if mode.as_str() == "demonitor" => MonitorMode::Demonitor,
            _ => return Err(EtfTerm::Atom(atom("badarg"))),
        };
        let target = elements.pop().expect("length checked");
        let target = match &target {
            EtfTerm::Pid(pid) => pid.clone(),
            _ => return Err(EtfTerm::Atom(atom("badarg"))),
        };
        Ok(RawMonitorState {
            target,
            mode,
            monitor: None,
            down: None,
            ready: false,
            error: None,
        })
    }

    fn init_continue(_state: &Self::State) -> Option<EtfTerm> {
        Some(EtfTerm::Atom(atom("install_monitor")))
    }

    fn handle_continue(
        mut state: Self::State,
        _message: EtfTerm,
        context: &mut Context<'_>,
    ) -> ContinueReply<Self::State> {
        match context.monitor(state.target.clone()) {
            Ok(monitor) => {
                if matches!(state.mode, MonitorMode::Demonitor) {
                    context
                        .demonitor(&monitor)
                        .expect("service VM accepts ordered demonitor");
                }
                state.monitor = Some(monitor);
            }
            Err(EffectError::RemoteUnsupported) => {
                state.error = Some(atom("remote_unsupported"));
            }
            Err(error) => panic!("unexpected raw monitor error: {error}"),
        }
        context
            .send_self(EtfTerm::Atom(atom("callback_ready")))
            .expect("service VM accepts ordered ready message");
        ContinueReply::NoReply { state }
    }

    fn handle_call(
        state: Self::State,
        call: Call,
        _context: &mut Context<'_>,
    ) -> CallReply<Self::State> {
        let snapshot = EtfTerm::Tuple(vec![
            EtfTerm::Atom(atom("monitor_snapshot")),
            EtfTerm::Atom(atom(if state.ready { "true" } else { "false" })),
            state
                .monitor
                .clone()
                .map(|monitor| EtfTerm::Reference(monitor.to_erly()))
                .unwrap_or_else(|| EtfTerm::Atom(atom("nil"))),
            state
                .down
                .clone()
                .unwrap_or_else(|| EtfTerm::Atom(atom("nil"))),
            state
                .error
                .clone()
                .map(EtfTerm::Atom)
                .unwrap_or_else(|| EtfTerm::Atom(atom("nil"))),
        ]);
        call.reply(snapshot, state)
    }

    fn handle_cast(
        state: Self::State,
        _message: EtfTerm,
        _context: &mut Context<'_>,
    ) -> CastReply<Self::State> {
        CastReply::Continue { state }
    }

    fn handle_info(
        mut state: Self::State,
        message: EtfTerm,
        _context: &mut Context<'_>,
    ) -> InfoReply<Self::State> {
        if matches!(&message, EtfTerm::Atom(value) if value.as_str() == "callback_ready") {
            state.ready = true;
        } else if matches!(
            &message,
            EtfTerm::Tuple(elements)
                if elements.len() == 5
                    && matches!(&elements[0], EtfTerm::Atom(tag) if tag.as_str() == "DOWN")
        ) {
            state.down = Some(message);
        }
        InfoReply::Continue { state }
    }
}

fn raw_monitor_spec(target: DreamPid, mode: MonitorMode) -> ServiceSpec {
    let mode = match mode {
        MonitorMode::Keep => "keep",
        MonitorMode::Demonitor => "demonitor",
    };
    ServiceSpec::gen_server::<RawMonitorService>(EtfTerm::Tuple(vec![
        EtfTerm::Pid(target.to_erly()),
        EtfTerm::Atom(atom(mode)),
    ]))
}

async fn typed_snapshot(process: &ProcessHandle) -> MonitorSnapshot {
    process
        .call(GetMonitorSnapshot, TIMEOUT)
        .await
        .expect("typed monitor service answers")
}

async fn raw_snapshot(process: &ProcessHandle) -> MonitorSnapshot {
    process
        .call::<GetRawMonitorSnapshot>(GetRawMonitorSnapshot, TIMEOUT)
        .await
        .expect("raw monitor service answers")
        .decode::<MonitorSnapshot>()
        .expect("raw snapshot keeps the typed wire shape")
}

#[derive(Encode, Request)]
#[term(tuple)]
#[reply(OwnedTerm)]
struct GetRawMonitorSnapshot;

async fn wait_for_snapshot<F, Fut>(
    mut read: F,
    ready: impl Fn(&MonitorSnapshot) -> bool,
) -> MonitorSnapshot
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = MonitorSnapshot>,
{
    tokio::time::timeout(TIMEOUT, async {
        loop {
            let snapshot = read().await;
            if ready(&snapshot) {
                return snapshot;
            }
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    })
    .await
    .expect("callback effects settle before the test deadline")
}

fn assert_noproc(snapshot: &MonitorSnapshot, target: &DreamPid) {
    let monitor = snapshot.monitor.as_ref().expect("monitor ref is returned");
    let down = snapshot.down.as_ref().expect("dead target sends DOWN");
    assert_eq!(&down.reference, monitor);
    assert_eq!(down.kind.as_str(), "process");
    assert_eq!(down.object, target.to_erly());
    assert_eq!(
        down.reason
            .decode::<Atom>()
            .expect("noproc is an atom")
            .as_str(),
        "noproc"
    );
}

async fn stop_target(target: &ProcessHandle, reason: CallbackExit) {
    let result = target
        .call(
            StopTarget {
                reason: reason.clone(),
            },
            TIMEOUT,
        )
        .await;
    let Err(CallError::ServerDown(call_reason)) = result else {
        panic!("stop request must observe the target exit, got {result:?}");
    };
    assert_eq!(
        call_reason
            .decode::<CallbackExit>()
            .expect("call retains typed exit reason"),
        reason
    );
}

fn assert_exact_down(snapshot: &MonitorSnapshot, target: &DreamPid, reason: &CallbackExit) {
    let monitor = snapshot.monitor.as_ref().expect("monitor ref is returned");
    let down = snapshot.down.as_ref().expect("target exit sends DOWN");
    assert_eq!(&down.reference, monitor);
    assert_eq!(down.kind.as_str(), "process");
    assert_eq!(down.object, target.to_erly());
    assert_eq!(
        down.reason
            .decode::<CallbackExit>()
            .expect("DOWN retains typed exit reason"),
        *reason
    );
}

#[test]
fn typed_and_raw_callbacks_monitor_on_a_borrowed_current_thread_runtime() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("test runtime builds");
    runtime.block_on(async {
        tokio::time::timeout(TIMEOUT, async {
            let vm = Vm::start(VmConfig::new().tokio_handle(tokio::runtime::Handle::current()))
                .await
                .expect("DREAM borrows the current-thread runtime");
            let node = vm.node().clone();
            let dead = node
                .try_assume_pid_scope(ErlPid::new(atom("nonode@nohost"), 999_999, 0, 0))
                .expect("the absent PID is valid in this VM's local identity range")
                .pid()
                .clone();

            let typed_dead = node
                .spawn_service(ServiceSpec::typed({
                    let dead = dead.clone();
                    move || TypedMonitorService::new(dead.clone(), MonitorMode::Keep)
                }))
                .await
                .expect("typed monitor service starts");
            let snapshot = wait_for_snapshot(
                || typed_snapshot(&typed_dead),
                |snapshot| snapshot.ready && snapshot.down.is_some(),
            )
            .await;
            assert_noproc(&snapshot, &dead);

            let raw_dead = node
                .spawn_service(raw_monitor_spec(dead.clone(), MonitorMode::Keep))
                .await
                .expect("raw monitor service starts");
            let snapshot = wait_for_snapshot(
                || raw_snapshot(&raw_dead),
                |snapshot| snapshot.ready && snapshot.down.is_some(),
            )
            .await;
            assert_noproc(&snapshot, &dead);

            let typed_target = node
                .spawn_service(ServiceSpec::typed(|| Target))
                .await
                .expect("typed target starts");
            let typed_live = node
                .spawn_service(ServiceSpec::typed({
                    let target = typed_target.pid().clone();
                    move || TypedMonitorService::new(target.clone(), MonitorMode::Keep)
                }))
                .await
                .expect("typed live monitor starts");
            wait_for_snapshot(|| typed_snapshot(&typed_live), |snapshot| snapshot.ready).await;
            let typed_reason = CallbackExit { code: 41 };
            stop_target(&typed_target, typed_reason.clone()).await;
            let snapshot = wait_for_snapshot(
                || typed_snapshot(&typed_live),
                |snapshot| snapshot.down.is_some(),
            )
            .await;
            assert_exact_down(&snapshot, typed_target.pid(), &typed_reason);

            let raw_target = node
                .spawn_service(ServiceSpec::typed(|| Target))
                .await
                .expect("raw test target starts");
            let raw_live = node
                .spawn_service(raw_monitor_spec(
                    raw_target.pid().clone(),
                    MonitorMode::Keep,
                ))
                .await
                .expect("raw live monitor starts");
            wait_for_snapshot(|| raw_snapshot(&raw_live), |snapshot| snapshot.ready).await;
            let raw_reason = CallbackExit { code: 42 };
            stop_target(&raw_target, raw_reason.clone()).await;
            let snapshot = wait_for_snapshot(
                || raw_snapshot(&raw_live),
                |snapshot| snapshot.down.is_some(),
            )
            .await;
            assert_exact_down(&snapshot, raw_target.pid(), &raw_reason);

            let typed_cancel_target = node
                .spawn_service(ServiceSpec::typed(|| Target))
                .await
                .expect("typed demonitor target starts");
            let typed_cancel = node
                .spawn_service(ServiceSpec::typed({
                    let target = typed_cancel_target.pid().clone();
                    move || TypedMonitorService::new(target.clone(), MonitorMode::Demonitor)
                }))
                .await
                .expect("typed demonitor service starts");
            wait_for_snapshot(|| typed_snapshot(&typed_cancel), |snapshot| snapshot.ready).await;
            stop_target(&typed_cancel_target, CallbackExit { code: 51 }).await;

            let raw_cancel_target = node
                .spawn_service(ServiceSpec::typed(|| Target))
                .await
                .expect("raw demonitor target starts");
            let raw_cancel = node
                .spawn_service(raw_monitor_spec(
                    raw_cancel_target.pid().clone(),
                    MonitorMode::Demonitor,
                ))
                .await
                .expect("raw demonitor service starts");
            wait_for_snapshot(|| raw_snapshot(&raw_cancel), |snapshot| snapshot.ready).await;
            stop_target(&raw_cancel_target, CallbackExit { code: 52 }).await;

            tokio::time::sleep(Duration::from_millis(20)).await;
            let typed_cancelled = typed_snapshot(&typed_cancel).await;
            assert!(typed_cancelled.monitor.is_some());
            assert!(
                typed_cancelled.down.is_none(),
                "typed demonitor suppresses later DOWN"
            );
            let raw_cancelled = raw_snapshot(&raw_cancel).await;
            assert!(raw_cancelled.monitor.is_some());
            assert!(
                raw_cancelled.down.is_none(),
                "raw demonitor suppresses later DOWN"
            );

            assert_eq!(
                vm.stop().await.expect("DREAM stops"),
                ShutdownOutcome::Drained
            );
        })
        .await
        .expect("borrowed current-thread callback test completes");
    });
}

#[cfg(not(feature = "beam"))]
#[test]
fn native_only_callbacks_reject_remote_monitors_synchronously() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("test runtime builds");
    runtime.block_on(async {
        tokio::time::timeout(TIMEOUT, async {
            let vm = Vm::start(VmConfig::new().tokio_handle(tokio::runtime::Handle::current()))
                .await
                .expect("native-only DREAM borrows the current-thread runtime");
            let node = vm.node().clone();
            let remote = DreamPid::external(ErlPid::new(atom("peer@host"), 7, 0, 0));

            let typed = node
                .spawn_service(ServiceSpec::typed({
                    let remote = remote.clone();
                    move || TypedMonitorService::new(remote.clone(), MonitorMode::Keep)
                }))
                .await
                .expect("typed service starts");
            let typed =
                wait_for_snapshot(|| typed_snapshot(&typed), |snapshot| snapshot.ready).await;
            assert!(typed.monitor.is_none());
            assert!(typed.down.is_none());
            assert_eq!(
                typed.error.as_ref().map(Atom::as_str),
                Some("remote_unsupported")
            );

            let raw = node
                .spawn_service(raw_monitor_spec(remote, MonitorMode::Keep))
                .await
                .expect("raw service starts");
            let raw = wait_for_snapshot(|| raw_snapshot(&raw), |snapshot| snapshot.ready).await;
            assert!(raw.monitor.is_none());
            assert!(raw.down.is_none());
            assert_eq!(
                raw.error.as_ref().map(Atom::as_str),
                Some("remote_unsupported")
            );

            assert_eq!(
                vm.stop().await.expect("native-only DREAM stops"),
                ShutdownOutcome::Drained
            );
        })
        .await
        .expect("native-only remote rejection test completes");
    });
}
