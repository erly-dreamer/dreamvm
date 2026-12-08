//! Actual linked callbacks preserve scalar, tracking and event protocol boundaries.
#![forbid(unsafe_code)]

use dreamvm::codec::ExceptionClass;
use dreamvm::imports::ImportError;
use dreamvm::imports::beam_module;
use dreamvm::prelude::*;
use dreamvm_liveview::prelude::*;
use std::collections::HashMap;
use std::time::Duration;

#[derive(Assigns, Encode, Decode, Debug, PartialEq, Eq)]
struct Counter {
    count: i64,
}
#[derive(LiveEvent)]
enum Event {
    Noop,
    EmptyReply,
    Set { count: String },
}
struct ScalarView;
impl LiveView for ScalarView {
    const NAME: &'static str = "scalar_range";
    type Assigns = Counter;
    type Event = Event;
    type Info = Event;
    fn template() -> &'static Template<Counter> {
        heex!(Counter, "<p>{@count}</p>")
    }
    fn mount(
        params: Payload<'_>,
        _: Payload<'_>,
        _: Payload<'_>,
        _: &MountCtx<'_>,
    ) -> Result<ViewStep<Self::Assigns>, ViewError> {
        let count = params
            .get_str("count")?
            .parse()
            .map_err(|_| ViewError::InvalidField)?;
        Ok(ViewStep::ready(Counter { count }))
    }
    async fn handle_event(
        event: Event,
        mut assigns: Counter,
        _: &mut ViewCtx<'_>,
    ) -> Result<ViewReady<Self::Assigns>, LiveViewError> {
        if matches!(event, Event::EmptyReply) {
            return Ok(ViewReady::new(assigns).reply(std::iter::empty::<(&str, Value)>())?);
        }
        if let Event::Set { count } = event {
            assigns.count = count.parse().map_err(|_| ViewError::InvalidField)?;
        }
        Ok(ViewReady::new(assigns))
    }
}
register_live_view!(ScalarView);
struct LimitView;
impl LiveView for LimitView {
    const NAME: &'static str = "typed_limits";
    type Assigns = Counter;
    type Event = Event;
    type Info = Event;
    fn template() -> &'static Template<Counter> {
        ScalarView::template()
    }
    fn mount(
        params: Payload<'_>,
        _: Payload<'_>,
        _: Payload<'_>,
        _: &MountCtx<'_>,
    ) -> Result<ViewStep<Self::Assigns>, ViewError> {
        let kind = params.get_str("kind")?;
        let limit = ProjectionBudget::new(Limits {
            candidate_pairs: 0,
            ..Limits::default()
        });
        let result = if kind == "map" {
            params.get_with_budget::<String>("count", &limit)
        } else {
            params.get_str("count")
        };
        if !matches!(result, Err(ViewError::LimitExceeded)) {
            return Err(ViewError::InvalidField);
        }
        Ok(ViewStep::ready(Counter { count: 1 }))
    }
    async fn handle_event(
        _: Event,
        a: Counter,
        _: &mut ViewCtx<'_>,
    ) -> Result<ViewReady<Self::Assigns>, LiveViewError> {
        Ok(ViewReady::new(a))
    }
}
register_live_view!(LimitView);

#[derive(Encode)]
struct Tracked<C> {
    count: i64,
    #[term(rename = "__changed__")]
    changed: C,
}
#[derive(Encode)]
struct Wrapped<T> {
    #[term(rename = "__dreamvm_value__")]
    value: T,
}
type Ready = (
    Atom,
    Option<Vec<(String, String)>>,
    Counter,
    Vec<u64>,
    Atom,
    u64,
    Vec<u64>,
    Vec<u64>,
);
#[beam_module("dreamvm_liveview")]
#[allow(clippy::too_many_arguments)]
mod view {
    #[import]
    pub(super) fn mount(
        key: String,
        params: HashMap<String, String>,
        session: HashMap<String, String>,
        connect_params: HashMap<String, String>,
        assigns: HashMap<String, String>,
        connected: bool,
    ) -> Ready;
    #[import]
    pub(super) fn handle_event(
        key: String,
        name: String,
        payload: HashMap<String, String>,
        assigns: Counter,
    ) -> Ready;
    #[import]
    pub(super) fn handle_info(key: String, message: Wrapped<Atom>, assigns: Counter) -> Ready;
    #[import]
    pub(super) fn render_dynamics(key: String, assigns: Counter, track: bool) -> Vec<String>;
}
#[beam_module("dreamvm_liveview")]
mod tracked {
    #[import]
    pub(super) fn render_dynamics(
        key: String,
        assigns: Tracked<HashMap<Atom, bool>>,
        track: bool,
    ) -> Vec<Option<String>>;
}
#[beam_module("dreamvm_liveview")]
mod nil_changed {
    #[import]
    pub(super) fn render_dynamics(key: String, assigns: Tracked<Atom>, track: bool) -> Vec<String>;
}
#[beam_module("dreamvm_liveview")]
mod malformed_changed {
    #[import]
    pub(super) fn render_dynamics(
        key: String,
        assigns: Tracked<Vec<bool>>,
        track: bool,
    ) -> Vec<String>;
}
#[beam_module("dreamvm_liveview")]
mod unknown {
    #[import]
    pub(super) fn handle_info(
        key: String,
        message: Wrapped<Atom>,
        assigns: Counter,
    ) -> (
        Atom,
        Atom,
        HashMap<Atom, i64>,
        Vec<u64>,
        Atom,
        Atom,
        Vec<u64>,
        Vec<u64>,
    );
}
const TIMEOUT: Duration = Duration::from_secs(5);
#[test]
fn exact_i64_native_assigns_and_actual_string_browser_values() {
    let vm = Vm::start_blocking(VmConfig::new()).unwrap();
    for count in [
        i64::MIN,
        -(1i64 << 60) - 1,
        -(1i64 << 60),
        (1i64 << 60) - 1,
        1i64 << 60,
        i64::MAX,
    ] {
        let (tag, reply, assigns, pushes, navigation, _, _, _) = view::mount_blocking(
            vm.node(),
            "scalar_range".into(),
            HashMap::from([("count".into(), count.to_string())]),
            HashMap::new(),
            HashMap::new(),
            HashMap::new(),
            false,
            TIMEOUT,
        )
        .unwrap();
        assert_eq!(tag, atom("ready"));
        assert!(reply.is_none() && pushes.is_empty());
        assert_eq!(navigation, atom("nil"));
        assert_eq!(assigns.count, count);
        assert_eq!(
            view::render_dynamics_blocking(
                vm.node(),
                "scalar_range".into(),
                assigns,
                false,
                TIMEOUT
            )
            .unwrap(),
            vec![count.to_string()]
        );
        let (tag, reply, assigns, pushes, navigation, _, _, _) = view::handle_event_blocking(
            vm.node(),
            "scalar_range".into(),
            "set".into(),
            HashMap::from([("count".into(), count.to_string())]),
            Counter { count: 0 },
            TIMEOUT,
        )
        .unwrap();
        assert_eq!(tag, atom("ready"));
        assert!(reply.is_none() && pushes.is_empty());
        assert_eq!(navigation, atom("nil"));
        assert_eq!(assigns.count, count);
    }
    // The refusal must surface as a raised `badarg`, not any other error
    // category (timeout, decode failure, dispatch artifact).
    match view::handle_event_blocking(
        vm.node(),
        "scalar_range".into(),
        "set".into(),
        HashMap::from([("count".into(), "invalid".into())]),
        Counter { count: 7 },
        TIMEOUT,
    )
    .map(|_| ())
    {
        Err(ImportError::Raised(exception)) => {
            assert_eq!(exception.class, ExceptionClass::Error);
            assert_eq!(
                exception.reason.as_atom().as_ref().map(Atom::as_str),
                Some("badarg"),
                "invalid scalar must refuse as badarg, got {:?}",
                exception.reason
            );
        }
        other => panic!("expected a badarg callback refusal, got {other:?}"),
    }
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}
#[test]
fn tracked_nil_is_reuse_and_empty_event_reply_remains_present() {
    let vm = Vm::start_blocking(VmConfig::new()).unwrap();
    for (track, changes, expected) in [
        (true, HashMap::new(), vec![None]),
        (false, HashMap::new(), vec![Some("7".into())]),
        (
            true,
            HashMap::from([(atom("count"), true)]),
            vec![Some("7".into())],
        ),
    ] {
        assert_eq!(
            tracked::render_dynamics_blocking(
                vm.node(),
                "scalar_range".into(),
                Tracked {
                    count: 7,
                    changed: changes
                },
                track,
                TIMEOUT
            )
            .unwrap(),
            expected
        );
    }
    assert_eq!(
        nil_changed::render_dynamics_blocking(
            vm.node(),
            "scalar_range".into(),
            Tracked {
                count: 7,
                changed: atom("nil")
            },
            true,
            TIMEOUT
        )
        .unwrap(),
        vec!["7"]
    );
    assert!(
        malformed_changed::render_dynamics_blocking(
            vm.node(),
            "scalar_range".into(),
            Tracked {
                count: 7,
                changed: Vec::new()
            },
            true,
            TIMEOUT
        )
        .is_err()
    );
    for (name, expected) in [("noop", None), ("empty_reply", Some(Vec::new()))] {
        let (tag, reply, assigns, pushes, nav, _, _, _) = view::handle_event_blocking(
            vm.node(),
            "scalar_range".into(),
            name.into(),
            HashMap::new(),
            Counter { count: 7 },
            TIMEOUT,
        )
        .unwrap();
        assert_eq!(tag, atom("ready"));
        assert_eq!(reply, expected);
        assert_eq!(assigns.count, 7);
        assert!(pushes.is_empty());
        assert_eq!(nav, atom("nil"));
    }
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}
#[test]
fn unknown_info_is_ignored_and_recognized_malformed_message_fails() {
    let vm = Vm::start_blocking(VmConfig::new()).unwrap();
    // Unknown-info output is an empty map, so decode it separately from full Counter.
    let result = unknown::handle_info_blocking(
        vm.node(),
        "scalar_range".into(),
        Wrapped {
            value: atom("unknown"),
        },
        Counter { count: 7 },
        TIMEOUT,
    )
    .unwrap();
    assert!(result.2.is_empty());
    assert!(
        view::handle_info_blocking(
            vm.node(),
            "scalar_range".into(),
            Wrapped { value: atom("set") },
            Counter { count: 7 },
            TIMEOUT
        )
        .is_err()
    );
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

#[test]
fn binary_and_map_limits_remain_typed_rust_errors_inside_real_callbacks() {
    let vm = Vm::start_blocking(VmConfig::new()).unwrap();
    for (kind, text) in [("binary", "x".repeat(65_537)), ("map", "value".into())] {
        let (_, _, assigns, _, _, _, _, _) = view::mount_blocking(
            vm.node(),
            "typed_limits".into(),
            HashMap::from([("kind".into(), kind.into()), ("count".into(), text)]),
            HashMap::new(),
            HashMap::new(),
            HashMap::new(),
            false,
            TIMEOUT,
        )
        .unwrap();
        assert_eq!(assigns.count, 1);
    }
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}
