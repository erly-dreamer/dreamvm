//! A real VM-local typed service consumes the companion envelope and the same
//! structural reply passes naturally into the bounded continuation callback.
#![forbid(unsafe_code)]

use dreamvm::codec::ExceptionClass;
use dreamvm::imports::ImportError;
use dreamvm::imports::beam_module;
use dreamvm::prelude::*;
use dreamvm_liveview::prelude::*;
use std::collections::HashMap;
use std::sync::{
    Arc,
    atomic::{AtomicI64, Ordering},
};
use std::time::Duration;

#[derive(Assigns, Encode, Decode, Clone, Debug, PartialEq, Eq)]
struct Detail {
    label: String,
}
impl ComponentAssigns for Detail {
    fn template() -> &'static Template<Self> {
        heex!(Detail, "<p>{@label}</p>")
    }
}
#[derive(Assigns, Encode, Decode, Clone, Debug, PartialEq, Eq)]
struct Reply {
    app: String,
    count: i64,
    status: String,
    detail: Option<Component<Detail>>,
    rows: KeyedRows<Detail>,
}
#[derive(LiveEvent, Encode, Decode, Request)]
#[reply(Reply)]
enum RequestMessage {
    HTTPReady,
    Read,
    Control,
    Set { count: i64 },
}
#[derive(LiveEvent, Encode, Decode)]
enum Continuation {
    HTTPReady,
    Mounted,
    Updated { previous: i64 },
}
#[derive(LiveEvent)]
enum Event {
    Control,
    Set { count: String },
}
struct Host;
impl HostProtocol for Host {
    type Request = RequestMessage;
    type Reply = Reply;
    type Continuation = Continuation;
    const SERVICES: &'static [HostService] = &[
        HostService::new("liveview_contract_host", Duration::from_secs(1)),
        HostService::new("liveview_contract_control", Duration::from_millis(250)),
    ];
    fn service_index(request: &Self::Request) -> usize {
        match request {
            RequestMessage::Control => 1,
            RequestMessage::Set { count } if *count < 0 => 99,
            _ => 0,
        }
    }
}
struct HostView;
struct OversizedDeadlineHost;
impl HostProtocol for OversizedDeadlineHost {
    type Request = RequestMessage;
    type Reply = Reply;
    type Continuation = Continuation;
    const SERVICES: &'static [HostService] = &[HostService::new(
        "liveview_contract_host",
        Duration::from_millis(u32::MAX as u64 + 1),
    )];
}
struct OversizedDeadlineView;
impl LiveView for OversizedDeadlineView {
    const NAME: &'static str = "host_oversized_deadline";
    type Assigns = Reply;
    type Event = Event;
    type Info = Event;
    type Host = OversizedDeadlineHost;
    fn template() -> &'static Template<Reply> {
        HostView::template()
    }
    fn mount(
        _: Payload<'_>,
        _: Payload<'_>,
        _: Payload<'_>,
        _: &ViewCtx<'_>,
    ) -> Result<ViewAction<Self>, ViewError> {
        Ok(ViewAction::host(
            RequestMessage::Read,
            Continuation::Mounted,
        ))
    }
    fn handle_event(
        _: Event,
        assigns: Reply,
        _: &ViewCtx<'_>,
    ) -> Result<ViewAction<Self>, ViewError> {
        Ok(ViewAction::ready(assigns))
    }
}
register_live_view!(OversizedDeadlineView);
impl LiveView for HostView {
    const NAME: &'static str = "host_contract";
    type Assigns = Reply;
    type Event = Event;
    type Info = Event;
    type Host = Host;
    fn template() -> &'static Template<Reply> {
        heex!(Reply, "<main>{@app}{@count}{@detail}{@rows}</main>")
    }
    fn mount(
        _: Payload<'_>,
        _: Payload<'_>,
        connect: Payload<'_>,
        _ctx: &ViewCtx<'_>,
    ) -> Result<ViewAction<Self>, ViewError> {
        let _replay = connect.get::<Option<String>>("replay")?;
        Ok(ViewAction::host(
            RequestMessage::HTTPReady,
            Continuation::HTTPReady,
        ))
    }
    fn handle_event(
        event: Event,
        mut a: Reply,
        _: &ViewCtx<'_>,
    ) -> Result<ViewAction<Self>, ViewError> {
        if matches!(event, Event::Control) {
            return Ok(ViewAction::host(
                RequestMessage::Control,
                Continuation::Updated { previous: a.count },
            ));
        }
        let Event::Set { count } = event else {
            return Err(ViewError::InvalidField);
        };
        let previous = a.count;
        a.count = -999; // owned temporary mutation must not cross Host
        let _ = a;
        Ok(ViewAction::host(
            RequestMessage::Set {
                count: count.parse().map_err(|_| ViewError::InvalidField)?,
            },
            Continuation::Updated { previous },
        ))
    }
    fn resume_host(
        cont: Continuation,
        reply: Result<Reply, HostError>,
        original: Option<Reply>,
        _: &ViewCtx<'_>,
    ) -> Result<ViewReady<Reply>, ViewError> {
        match cont {
            Continuation::Mounted | Continuation::HTTPReady => Ok(ViewReady::new(
                reply.map_err(|_| ViewError::HostUnavailable)?,
            )),
            Continuation::Updated { previous } => {
                let mut old = original.ok_or(ViewError::InvalidField)?;
                if old.count != previous {
                    return Err(ViewError::InvalidField);
                }
                let new = match reply {
                    Ok(new) => new,
                    Err(_) => {
                        old.status = "unacknowledged".into();
                        old
                    }
                };
                ViewReady::new(new).reply([("status", "handled")])
            }
        }
    }
}
register_live_view!(HostView);
struct Service {
    app: &'static str,
    count: Arc<AtomicI64>,
}
impl TypedGenServer for Service {
    type Calls = HostEnvelope<RequestMessage>;
    type Cast = NoMessage;
    type Info = NoMessage;
}
impl HandleCall<HostEnvelope<RequestMessage>> for Service {
    fn handle_call(
        &mut self,
        envelope: HostEnvelope<RequestMessage>,
        ctx: &mut ServiceContext<'_>,
    ) -> TypedCallReply<Reply, Self> {
        // This check also exercises provenance-bearing Pid decoding in the
        // generic native envelope, without an ambient app or VM lookup.
        assert_eq!(envelope.subscriber, ctx.self_pid());
        if let RequestMessage::Set { count } = envelope.request {
            self.count.store(count, Ordering::SeqCst);
        }
        TypedCallReply::Reply(Reply {
            app: self.app.into(),
            count: self.count.load(Ordering::SeqCst),
            status: "published".into(),
            detail: Some(Component::new(Detail {
                label: self.app.into(),
            })),
            rows: KeyedRows::new(vec![(
                RowKey::from("row"),
                Detail {
                    label: "bounded".into(),
                },
            )])
            .unwrap(),
        })
    }
}
#[derive(Encode)]
struct Wrapped<T> {
    #[term(rename = "__dreamvm_value__")]
    value: T,
}
#[derive(Encode)]
struct Error {
    #[term(rename = "__dreamvm_error__")]
    error: Atom,
}
type HostAction = (Atom, Atom, i64, RequestMessage, Continuation);
type Ready = (Atom, Option<Vec<(String, String)>>, Reply, Vec<u64>, Atom);
// Six BEAM arguments plus the generated SDK node/deadline parameters.
#[allow(clippy::too_many_arguments)]
#[beam_module("dreamvm_liveview")]
mod view {
    #[import]
    pub(super) fn mount(
        key: String,
        params: HashMap<String, String>,
        session: HashMap<String, String>,
        connect: HashMap<String, String>,
        connected: bool,
    ) -> HostAction;
    #[import]
    pub(super) fn handle_event(
        key: String,
        name: String,
        payload: HashMap<String, String>,
        assigns: Reply,
    ) -> HostAction;
    #[import]
    pub(super) fn resume_host(
        key: String,
        cont: Wrapped<Continuation>,
        result: Wrapped<Reply>,
        original: Option<Reply>,
        connected: bool,
        allow_reply: bool,
    ) -> Ready;
}
#[allow(clippy::too_many_arguments)]
#[beam_module("dreamvm_liveview")]
mod failed {
    #[import]
    pub(super) fn resume_host(
        key: String,
        cont: Wrapped<Continuation>,
        result: Error,
        original: Option<Reply>,
        connected: bool,
        allow_reply: bool,
    ) -> Ready;
}
const TIMEOUT: Duration = Duration::from_secs(5);
#[test]
fn typed_host_envelope_and_structural_reply_roundtrip_in_separate_vms() {
    let vms = [
        Vm::start_blocking(VmConfig::new()).unwrap(),
        Vm::start_blocking(VmConfig::new()).unwrap(),
    ];
    for (vm, app) in vms.iter().zip(["first-app", "second-app"]) {
        // A timeout outside OTP's receive-after range must fail before a Host
        // descriptor is returned; the companion must never send this request.
        assert!(
            view::mount_blocking(
                vm.node(),
                "host_oversized_deadline".into(),
                HashMap::new(),
                HashMap::new(),
                HashMap::new(),
                true,
                TIMEOUT,
            )
            .is_err()
        );
        let count = Arc::new(AtomicI64::new(7));
        let service = vm
            .node()
            .spawn_named_service_once_blocking(
                atom("liveview_contract_host"),
                Service {
                    app,
                    count: Arc::clone(&count),
                },
            )
            .unwrap();
        let control = vm
            .node()
            .spawn_named_service_once_blocking(
                atom("liveview_contract_control"),
                Service {
                    app,
                    count: Arc::clone(&count),
                },
            )
            .unwrap();
        let (tag, name, timeout, request, continuation) = view::mount_blocking(
            vm.node(),
            "host_contract".into(),
            HashMap::new(),
            HashMap::new(),
            HashMap::from([("replay".into(), "public-nonce".into())]),
            true,
            TIMEOUT,
        )
        .unwrap();
        assert_eq!(tag, atom("host"));
        assert_eq!(name, atom("liveview_contract_host"));
        assert_eq!(timeout, 1000);
        assert!(matches!(request, RequestMessage::HTTPReady));
        assert!(matches!(continuation, Continuation::HTTPReady));
        let reply = service
            .call_blocking(
                HostEnvelope {
                    subscriber: service.pid().clone(),
                    request,
                },
                TIMEOUT,
            )
            .unwrap();
        let (tag, event_reply, assigns, _, _) = view::resume_host_blocking(
            vm.node(),
            "host_contract".into(),
            Wrapped {
                value: continuation,
            },
            Wrapped { value: reply },
            None,
            true,
            false,
            TIMEOUT,
        )
        .unwrap();
        assert_eq!(tag, atom("ready"));
        assert!(event_reply.is_none());
        assert_eq!(assigns.app, app);
        assert_eq!(assigns.count, 7);
        assert_eq!(assigns.status, "published");
        assert_eq!(
            assigns.detail.as_ref().expect("detail component").0.label,
            app
        );
        assert_eq!(
            assigns.rows.rows(),
            &[(
                RowKey::from("row"),
                Detail {
                    label: "bounded".into()
                }
            )]
        );
        let (tag, target, deadline, request, continuation) = view::handle_event_blocking(
            vm.node(),
            "host_contract".into(),
            "control".into(),
            HashMap::new(),
            assigns.clone(),
            TIMEOUT,
        )
        .unwrap();
        assert_eq!(tag, atom("host"));
        assert_eq!(target, atom("liveview_contract_control"));
        assert_eq!(deadline, 250);
        let controlled = control
            .call_blocking(
                HostEnvelope {
                    subscriber: control.pid().clone(),
                    request,
                },
                TIMEOUT,
            )
            .unwrap();
        assert_eq!(controlled.app, app);
        assert_eq!(controlled.count, 7);
        // Complete the control continuation like the mount and Set legs.
        let (tag, event_reply, resumed, _, _) = view::resume_host_blocking(
            vm.node(),
            "host_contract".into(),
            Wrapped {
                value: continuation,
            },
            Wrapped { value: controlled },
            Some(assigns.clone()),
            true,
            true,
            TIMEOUT,
        )
        .unwrap();
        assert_eq!(tag, atom("ready"));
        assert_eq!(event_reply, Some(vec![("status".into(), "handled".into())]));
        assert_eq!(resumed.app, app);
        assert_eq!(resumed.count, 7);
        // An out-of-range service slot must refuse as a raised `badarg` before
        // any request is sent, not as any other error category.
        match view::handle_event_blocking(
            vm.node(),
            "host_contract".into(),
            "set".into(),
            HashMap::from([("count".into(), "-1".into())]),
            assigns.clone(),
            TIMEOUT,
        )
        .map(|_| ())
        {
            Err(ImportError::Raised(exception)) => {
                assert_eq!(exception.class, ExceptionClass::Error);
                assert_eq!(
                    exception.reason.as_atom().as_ref().map(Atom::as_str),
                    Some("badarg"),
                    "invalid service slot must refuse as badarg, got {:?}",
                    exception.reason
                );
            }
            other => panic!("expected a badarg callback refusal, got {other:?}"),
        }
        assert_eq!(count.load(Ordering::SeqCst), 7);

        let (tag, target, deadline, request, continuation) = view::handle_event_blocking(
            vm.node(),
            "host_contract".into(),
            "set".into(),
            HashMap::from([("count".into(), "42".into())]),
            assigns.clone(),
            TIMEOUT,
        )
        .unwrap();
        assert_eq!(tag, atom("host"));
        assert_eq!(target, atom("liveview_contract_host"));
        assert_eq!(deadline, 1000);
        let reply = service
            .call_blocking(
                HostEnvelope {
                    subscriber: service.pid().clone(),
                    request,
                },
                TIMEOUT,
            )
            .unwrap();
        let (tag, event_reply, updated, pushes, navigation) = view::resume_host_blocking(
            vm.node(),
            "host_contract".into(),
            Wrapped {
                value: continuation,
            },
            Wrapped { value: reply },
            Some(assigns.clone()),
            true,
            true,
            TIMEOUT,
        )
        .unwrap();
        assert_eq!(tag, atom("ready"));
        assert_eq!(event_reply, Some(vec![("status".into(), "handled".into())]));
        assert_eq!(
            updated,
            Reply {
                app: app.into(),
                count: 42,
                status: "published".into(),
                detail: Some(Component::new(Detail { label: app.into() })),
                rows: KeyedRows::new(vec![(
                    RowKey::from("row"),
                    Detail {
                        label: "bounded".into()
                    }
                )])
                .unwrap(),
            }
        );
        assert!(pushes.is_empty(), "ready Set must not push: {pushes:?}");
        assert_eq!(navigation, atom("nil"));
        // A failed exchange falls back to the retained original assigns with an
        // unacknowledged status; acceptance pins the real timeout end to end.
        let (_, _, fallback, _, _) = failed::resume_host_blocking(
            vm.node(),
            "host_contract".into(),
            Wrapped {
                value: Continuation::Updated { previous: 7 },
            },
            Error {
                error: atom("timeout"),
            },
            Some(assigns),
            true,
            true,
            TIMEOUT,
        )
        .unwrap();
        assert_eq!(fallback.count, 7);
        assert_eq!(fallback.status, "unacknowledged");
    }
    for vm in vms {
        assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
    }
}

#[derive(Encode, Decode, Request)]
#[reply(Option<i64>)]
struct AppRequest {
    claim: String,
    value: Option<i64>,
}
#[derive(Encode, Decode, Clone, Debug, PartialEq, Eq)]
struct AppNotice {
    app: String,
    count: i64,
}
#[derive(Encode, Decode, Request)]
#[reply(Vec<AppNotice>)]
struct ReadNotices;
struct AppSubscriber(Vec<AppNotice>);
impl TypedGenServer for AppSubscriber {
    type Calls = ReadNotices;
    type Cast = NoMessage;
    type Info = AppNotice;
    fn handle_info(&mut self, notice: AppNotice, _: &mut ServiceContext<'_>) -> TypedAction<Self> {
        assert!(self.0.len() < 4, "bounded fixture notification log");
        self.0.push(notice);
        TypedAction::Continue
    }
}
impl HandleCall<ReadNotices> for AppSubscriber {
    fn handle_call(
        &mut self,
        _: ReadNotices,
        _: &mut ServiceContext<'_>,
    ) -> TypedCallReply<Vec<AppNotice>, Self> {
        TypedCallReply::Reply(self.0.clone())
    }
}
struct ScopedAppService {
    app: &'static str,
    claim: &'static str,
    subscriber: Pid,
    count: i64,
}
impl TypedGenServer for ScopedAppService {
    type Calls = HostEnvelope<AppRequest>;
    type Cast = NoMessage;
    type Info = NoMessage;
}
impl HandleCall<HostEnvelope<AppRequest>> for ScopedAppService {
    fn handle_call(
        &mut self,
        envelope: HostEnvelope<AppRequest>,
        ctx: &mut ServiceContext<'_>,
    ) -> TypedCallReply<Option<i64>, Self> {
        // Both the capability and notification recipient belong to the server's
        // captured application, rather than an ambient/current app selector.
        if envelope.request.claim != self.claim || envelope.subscriber != self.subscriber {
            return TypedCallReply::Reply(None);
        }
        if let Some(count) = envelope.request.value {
            self.count = count;
            ctx.send(
                self.subscriber.clone(),
                AppNotice {
                    app: self.app.into(),
                    count,
                },
            )
            .unwrap();
        }
        TypedCallReply::Reply(Some(self.count))
    }
}

#[test]
fn two_apps_in_one_vm_keep_host_capabilities_results_and_notifications_separate() {
    let vm = Vm::start_blocking(VmConfig::new()).unwrap();
    let first = vm
        .node()
        .spawn_service_once_blocking(AppSubscriber(Vec::new()))
        .unwrap();
    let second = vm
        .node()
        .spawn_service_once_blocking(AppSubscriber(Vec::new()))
        .unwrap();
    for (name, app, claim, subscriber, count) in [
        (
            "first_app_host",
            "first",
            "first-capability",
            first.pid(),
            7,
        ),
        (
            "second_app_host",
            "second",
            "second-capability",
            second.pid(),
            70,
        ),
    ] {
        vm.node()
            .spawn_named_service_once_blocking(
                atom(name),
                ScopedAppService {
                    app,
                    claim,
                    subscriber: subscriber.clone(),
                    count,
                },
            )
            .unwrap();
    }
    let call = |name: &'static str, subscriber: Pid, claim: &str, value| {
        vm.node()
            .call_blocking(
                atom(name),
                HostEnvelope {
                    subscriber,
                    request: AppRequest {
                        claim: claim.into(),
                        value,
                    },
                },
                TIMEOUT,
            )
            .unwrap()
    };
    assert_eq!(
        call("first_app_host", first.pid(), "first-capability", None),
        Some(7)
    );
    assert_eq!(
        call("second_app_host", second.pid(), "second-capability", None),
        Some(70)
    );
    assert_eq!(
        call("first_app_host", first.pid(), "second-capability", Some(99)),
        None
    );
    assert_eq!(
        call(
            "second_app_host",
            second.pid(),
            "first-capability",
            Some(99)
        ),
        None
    );
    assert_eq!(
        call("first_app_host", second.pid(), "first-capability", Some(99)),
        None
    );
    assert_eq!(
        call(
            "second_app_host",
            first.pid(),
            "second-capability",
            Some(99)
        ),
        None
    );
    assert_eq!(
        call("first_app_host", first.pid(), "first-capability", Some(8)),
        Some(8)
    );
    assert_eq!(
        call(
            "second_app_host",
            second.pid(),
            "second-capability",
            Some(71)
        ),
        Some(71)
    );
    // These ordinary service calls are mailbox barriers after the host replies;
    // they inspect actual received messages rather than sleeping for absence.
    assert_eq!(
        first.call_blocking(ReadNotices, TIMEOUT).unwrap(),
        vec![AppNotice {
            app: "first".into(),
            count: 8
        }]
    );
    assert_eq!(
        second.call_blocking(ReadNotices, TIMEOUT).unwrap(),
        vec![AppNotice {
            app: "second".into(),
            count: 71
        }]
    );
    assert_eq!(
        call("first_app_host", first.pid(), "first-capability", None),
        Some(8)
    );
    assert_eq!(
        call("second_app_host", second.pid(), "second-capability", None),
        Some(71)
    );
    assert_eq!(first.call_blocking(ReadNotices, TIMEOUT).unwrap().len(), 1);
    assert_eq!(second.call_blocking(ReadNotices, TIMEOUT).unwrap().len(), 1);
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}
