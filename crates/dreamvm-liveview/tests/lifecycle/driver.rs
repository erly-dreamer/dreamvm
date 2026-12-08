//! Host service and assertions for the lifecycle view. Every callback runs on
//! its own BEAM process through the production `dreamvm_liveview` BIFs.

use std::collections::HashMap;
use std::path::Path;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use crate::protocol::{Answer, Ask, Detail, Page, SERVICE};
use dreamvm::codec::ExceptionClass;
use dreamvm::imports::{ImportError, beam_module};
use dreamvm::messaging::ReplyTo;
use dreamvm::prelude::*;
use dreamvm_liveview::prelude::*;

const TIMEOUT: Duration = Duration::from_secs(10);
const VIEW: &str = "lifecycle";

/// `{ready, Reply, Assigns, Pushes, Navigation, RenderGen, Flashes, Streams}`.
type Ready = (
    Atom,
    Option<Vec<(String, String)>>,
    Page,
    Vec<u64>,
    Atom,
    u64,
    Vec<u64>,
    Vec<u64>,
);

#[derive(Encode)]
struct Wrapped {
    #[term(rename = "__dreamvm_value__")]
    value: Atom,
}

#[beam_module("dreamvm_liveview")]
#[allow(clippy::too_many_arguments)]
mod view {
    #[import]
    pub(super) fn mount(
        key: String,
        params: HashMap<String, String>,
        session: HashMap<String, String>,
        connect: HashMap<String, String>,
        assigns: HashMap<String, String>,
        connected: bool,
    ) -> Ready;
    #[import]
    pub(super) fn handle_event(
        key: String,
        name: String,
        payload: HashMap<String, String>,
        assigns: Page,
    ) -> Ready;
    #[import]
    pub(super) fn handle_info(key: String, message: Wrapped, assigns: Page) -> Ready;
}

/// An ignored message changes no assign and keeps the socket's `RenderGen`.
type Ignored = (
    Atom,
    Atom,
    HashMap<String, String>,
    Vec<u64>,
    Atom,
    Atom,
    Vec<u64>,
    Vec<u64>,
);

#[beam_module("dreamvm_liveview")]
mod undeclared {
    #[import]
    pub(super) fn handle_info(key: String, message: Wrapped, assigns: Page) -> Ignored;
}

struct Service {
    app: &'static str,
    accepted: i64,
    held: Option<(ReplyTo, Answer)>,
    holding: mpsc::Sender<Pid>,
}

impl TypedGenServer for Service {
    type Calls = Ask;
    type Cast = NoMessage;
    type Info = NoMessage;
}

impl HandleCall<Ask> for Service {
    fn handle_call(
        &mut self,
        ask: Ask,
        ctx: &mut ServiceContext<'_>,
    ) -> TypedCallReply<Answer, Self> {
        let caller = ctx.client_pid().expect("a call has a caller").clone();
        match ask {
            Ask::Notify => ctx.send(&caller, atom("service_note")).expect("send note"),
            Ask::Hold => self.accepted += 1,
            Ask::Release => {
                let (reply_to, answer) = self.held.take().expect("a withheld call");
                // The caller stopped waiting, so the reply is late by design.
                ctx.node().reply(reply_to, answer).ok();
            }
            Ask::Read => {}
        }
        let answer = Answer {
            caller: caller.clone(),
            page: page(self.app, self.accepted, &format!("{ask:?}")),
        };
        if matches!(ask, Ask::Hold) {
            let reply_to = ctx.take_reply_to().expect("a call has a reply handle");
            assert_eq!(reply_to.client_pid(), Some(&caller));
            self.held = Some((reply_to, answer));
            self.holding.send(caller).ok();
            return TypedCallReply::NoReply;
        }
        TypedCallReply::Reply(answer)
    }
}

fn page(app: &str, accepted: i64, status: &str) -> Page {
    let detail = Detail { label: app.into() };
    Page {
        app: app.into(),
        accepted,
        status: status.into(),
        detail: Some(Component::new(detail.clone())),
        rows: KeyedRows::new(vec![(RowKey::from("row"), detail)]).unwrap(),
    }
}

fn mount(vm: &Vm, params: &[(&str, &str)], connected: bool) -> Result<Ready, ImportError> {
    view::mount_blocking(
        vm.node(),
        VIEW.into(),
        strings(params),
        HashMap::new(),
        HashMap::new(),
        HashMap::new(),
        connected,
        TIMEOUT,
    )
}

fn event(vm: &Vm, name: &str, payload: &[(&str, &str)], page: &Page) -> Result<Ready, ImportError> {
    view::handle_event_blocking(
        vm.node(),
        VIEW.into(),
        name.into(),
        strings(payload),
        page.clone(),
        TIMEOUT,
    )
}

fn strings(pairs: &[(&str, &str)]) -> HashMap<String, String> {
    pairs
        .iter()
        .map(|&(key, value)| (key.to_owned(), value.to_owned()))
        .collect()
}

fn info(vm: &Vm, message: &'static str, page: &Page) -> Result<Ready, ImportError> {
    let message = Wrapped {
        value: atom(message),
    };
    view::handle_info_blocking(vm.node(), VIEW.into(), message, page.clone(), TIMEOUT)
}

#[track_caller]
fn acknowledged(result: Result<Ready, ImportError>) -> Page {
    let (tag, reply, page, pushes, navigation, _, _, _) = result.expect("callback finishes");
    assert_eq!(tag, atom("ready"));
    assert_eq!(reply, Some(vec![("status".into(), "handled".into())]));
    assert!(pushes.is_empty());
    assert_eq!(navigation, atom("nil"));
    page
}

#[track_caller]
fn raised(result: Result<Ready, ImportError>, class: ExceptionClass, reason: &'static str) {
    match result {
        Err(ImportError::Raised(exception)) => {
            assert_eq!(exception.class, class);
            assert_eq!(exception.reason.decode::<Atom>().unwrap(), atom(reason));
        }
        other => panic!("expected {class:?}:{reason}, got {other:?}"),
    }
}

/// Runs the whole contract against `vm`, which must already serve the view.
/// `app` distinguishes services when several VMs run at once. Returns the
/// `RenderGen` the view mounted with: 0 when it is linked into the host.
pub fn assert_lifecycle(vm: &Vm, app: &'static str, scratch: &Path) -> u64 {
    let (holding, held) = mpsc::channel();
    let service = vm
        .node()
        .spawn_named_service_once_blocking(
            atom(SERVICE),
            Service {
                app,
                accepted: 0,
                held: None,
                holding,
            },
        )
        .unwrap();

    // Mount defers to an async step on the same process, for both renders.
    let [_, render_gen] = [false, true].map(|connected| {
        let (tag, reply, mounted, _, _, render_gen, _, _) = mount(vm, &[], connected).unwrap();
        assert_eq!(tag, atom("ready"));
        assert_eq!(reply, None);
        let status = format!("same=true connected={connected}");
        assert_eq!(mounted, page(app, 0, &status));
        render_gen
    });
    let start = page(app, 0, "mounted");

    // Only a client event may be acknowledged.
    let refused = mount(vm, &[("reply", "no")], true);
    raised(refused, ExceptionClass::Error, "badarg");
    let refused = info(vm, "reply_from_info", &start);
    raised(refused, ExceptionClass::Error, "badarg");
    let (_, reply, refreshed, _, _, _, _, _) = info(vm, "refresh", &start).unwrap();
    assert_eq!((reply, refreshed), (None, page(app, 0, "Read")));
    let message = Wrapped {
        value: atom("undeclared"),
    };
    let (_, _, updates, _, _, unchanged, _, _) =
        undeclared::handle_info_blocking(vm.node(), VIEW.into(), message, start.clone(), TIMEOUT)
            .unwrap();
    assert!(updates.is_empty());
    assert_eq!(unchanged, atom("nil"));

    let identity = acknowledged(event(vm, "identity", &[], &start));
    assert_eq!(
        identity.status,
        format!("same=true mailbox={:?}", [atom("service_note")])
    );

    let caught = acknowledged(event(vm, "caught_raise", &[], &start));
    assert!(
        caught.status.starts_with("caught ") && caught.status.contains("refresh_failed"),
        "{}",
        caught.status
    );
    let uncaught = event(vm, "uncaught_raise", &[], &start);
    raised(uncaught, ExceptionClass::Throw, "for_phoenix");

    let timed_out = event(vm, "uncaught_timeout", &[], &start);
    raised(timed_out, ExceptionClass::Exit, "timeout");
    held.recv_timeout(TIMEOUT).unwrap();

    let fallback = acknowledged(event(vm, "refresh_fallback", &[], &start));
    assert_eq!(fallback, page(app, 0, "unacknowledged"));
    held.recv_timeout(TIMEOUT).unwrap();

    let late = acknowledged(event(vm, "late_reply", &[], &start));
    assert_eq!(late.status, "timed_out=true Release Read mailbox=[]");
    held.recv_timeout(TIMEOUT).unwrap();

    // Kill the process while its callback waits on an accepted call.
    let guard = scratch.join(format!("{app}-drops"));
    let guard_text = guard.to_str().unwrap();
    std::thread::scope(|scope| {
        let hang = scope.spawn(|| event(vm, "hang", &[("guard", guard_text)], &start));
        let caller = held.recv_timeout(TIMEOUT).unwrap();
        assert!(!guard.exists(), "the callback is still suspended");
        let killed: bool = vm
            .node()
            .eval_blocking(
                "erlang",
                "exit",
                &[
                    OwnedTerm::encode(&caller).unwrap(),
                    OwnedTerm::encode(&atom("kill")).unwrap(),
                ],
                TIMEOUT,
            )
            .unwrap();
        assert!(killed);
        let published = hang.join().unwrap();
        assert!(
            published.is_err(),
            "a killed callback published {published:?}"
        );
    });
    let deadline = Instant::now() + TIMEOUT;
    while !guard.exists() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(5));
    }

    // The service kept all four accepted calls and can still answer the dead
    // caller without reviving its callback.
    let after = service.call_blocking(Ask::Release, TIMEOUT).unwrap();
    assert_eq!(after.page.accepted, 4);
    let after = acknowledged(event(vm, "caught_raise", &[], &start));
    assert_eq!(after.accepted, 4);
    assert_eq!(std::fs::read(&guard).unwrap(), b"x", "dropped exactly once");
    render_gen
}
