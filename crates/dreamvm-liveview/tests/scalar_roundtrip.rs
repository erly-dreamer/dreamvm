//! Typed scalar round-trips through actual linked native callbacks.
use std::collections::HashMap;
use std::time::Duration;

use dreamvm_liveview::prelude::*;
use dreamvm_native::imports::beam_module;
use dreamvm_native::prelude::*;

#[derive(Assigns, Encode, Decode)]
struct Counter {
    count: i64,
}
#[derive(LiveEvent)]
enum Event {
    Noop,
    EmptyReply,
    Invalid { count: i64 },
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
        _: &mut ViewCtx<'_>,
    ) -> Result<Counter, ViewError> {
        Ok(Counter {
            count: params.get("count")?,
        })
    }
    fn handle_event(
        event: Event,
        assigns: &mut Counter,
        _: &mut ViewCtx<'_>,
    ) -> Result<EventOutcome, ViewError> {
        if matches!(event, Event::EmptyReply) {
            return Ok(EventOutcome::Reply(Vec::new()));
        }
        if let Event::Invalid { count } = event {
            assigns.count = count;
        }
        Ok(EventOutcome::NoReply)
    }
}
register_live_view!(ScalarView);

#[beam_module("dreamvm_liveview")]
mod view {
    #[import]
    pub(super) fn mount(
        key: String,
        params: HashMap<String, i64>,
        session: HashMap<String, i64>,
        connected: bool,
    ) -> (Counter, Vec<u64>);
    #[import]
    pub(super) fn render_dynamics(key: String, assigns: Counter, track: bool) -> Vec<String>;
    #[import]
    pub(super) fn handle_info(
        key: String,
        message: Atom,
        assigns: Counter,
    ) -> (HashMap<Atom, i64>, Vec<u64>);
}

#[derive(Encode)]
struct TrackedCounter<C> {
    count: i64,
    #[term(rename = "__changed__")]
    changes: C,
}

#[beam_module("dreamvm_liveview")]
mod tracked_view {
    #[import]
    pub(super) fn render_dynamics(
        key: String,
        assigns: TrackedCounter<HashMap<Atom, bool>>,
        track: bool,
    ) -> Vec<Atom>;
    #[import]
    pub(super) fn handle_event(
        key: String,
        name: String,
        payload: HashMap<String, i64>,
        assigns: Counter,
    ) -> (Atom, HashMap<Atom, i64>, Vec<u64>);
}

#[beam_module("dreamvm_liveview")]
mod nil_view {
    #[import]
    pub(super) fn render_dynamics(
        key: String,
        assigns: TrackedCounter<Atom>,
        track: bool,
    ) -> Vec<String>;
}

#[beam_module("dreamvm_liveview")]
mod invalid_view {
    #[import]
    pub(super) fn render_dynamics(
        key: String,
        assigns: TrackedCounter<Vec<bool>>,
        track: bool,
    ) -> Vec<String>;
}

#[beam_module("dreamvm_liveview")]
mod changed_view {
    #[import]
    pub(super) fn render_dynamics(
        key: String,
        assigns: TrackedCounter<HashMap<Atom, bool>>,
        track: bool,
    ) -> Vec<String>;
    #[import]
    pub(super) fn handle_event(
        key: String,
        name: String,
        payload: HashMap<String, i64>,
        assigns: Counter,
    ) -> (Vec<(String, String)>, HashMap<Atom, i64>, Vec<u64>);
}

#[beam_module("dreamvm_liveview")]
mod optional_view {
    #[import]
    pub(super) fn render_dynamics(
        key: String,
        assigns: TrackedCounter<HashMap<Atom, bool>>,
        track: bool,
    ) -> Vec<Option<String>>;
    #[import]
    pub(super) fn handle_event(
        key: String,
        name: String,
        payload: HashMap<String, i64>,
        assigns: Counter,
    ) -> (Option<Vec<(String, String)>>, HashMap<Atom, i64>, Vec<u64>);
}

#[test]
fn tracked_render_and_event_outcome_use_elixir_nil() {
    let vm = Vm::start_blocking(VmConfig::new()).expect("minimal VM");
    let deadline = Duration::from_secs(5);
    let dynamics = tracked_view::render_dynamics_blocking(
        vm.node(),
        "scalar_range".into(),
        TrackedCounter {
            count: 7,
            changes: HashMap::new(),
        },
        true,
        deadline,
    )
    .expect("unchanged dynamics contain the Elixir nil atom");
    assert_eq!(dynamics, vec![atom("nil")]);
    let dynamics = changed_view::render_dynamics_blocking(
        vm.node(),
        "scalar_range".into(),
        TrackedCounter {
            count: 7,
            changes: HashMap::from([(atom("count"), true)]),
        },
        true,
        deadline,
    )
    .expect("a tracked changed field renders its value");
    assert_eq!(dynamics, vec!["7"]);
    let dynamics = nil_view::render_dynamics_blocking(
        vm.node(),
        "scalar_range".into(),
        TrackedCounter {
            count: 7,
            changes: atom("nil"),
        },
        true,
        deadline,
    )
    .expect("Elixir nil change metadata requests a full render");
    assert_eq!(dynamics, vec!["7"]);
    let error = invalid_view::render_dynamics_blocking(
        vm.node(),
        "scalar_range".into(),
        TrackedCounter {
            count: 7,
            changes: Vec::new(),
        },
        true,
        deadline,
    )
    .expect_err("an empty list is not nil change metadata");
    let dreamvm_native::imports::ImportError::Raised(exception) = error else {
        panic!("unexpected error: {error:?}");
    };
    assert_eq!(exception.to_string(), "error:'badarg'");
    let (reply, updates, pushes) = tracked_view::handle_event_blocking(
        vm.node(),
        "scalar_range".into(),
        "noop".into(),
        HashMap::new(),
        Counter { count: 7 },
        deadline,
    )
    .expect("NoReply is the Elixir nil atom");
    assert_eq!(reply, atom("nil"));
    assert!(updates.is_empty() && pushes.is_empty());
    let (reply, updates, pushes) = changed_view::handle_event_blocking(
        vm.node(),
        "scalar_range".into(),
        "empty_reply".into(),
        HashMap::new(),
        Counter { count: 7 },
        deadline,
    )
    .expect("a present empty reply remains an empty list of pairs");
    assert!(reply.is_empty() && updates.is_empty() && pushes.is_empty());
    let dynamics = optional_view::render_dynamics_blocking(
        vm.node(),
        "scalar_range".into(),
        TrackedCounter {
            count: 7,
            changes: HashMap::new(),
        },
        true,
        deadline,
    )
    .expect("typed optional dynamics follow the exact atom wire contract");
    assert_eq!(dynamics, vec![None]);
    for (name, expected) in [("noop", None), ("empty_reply", Some(Vec::new()))] {
        let (reply, _, _) = optional_view::handle_event_blocking(
            vm.node(),
            "scalar_range".into(),
            name.into(),
            HashMap::new(),
            Counter { count: 7 },
            deadline,
        )
        .expect("typed optional replies preserve absence versus a present empty reply");
        assert_eq!(reply, expected);
    }
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

#[test]
fn declared_i64_assigns_round_trip_through_real_native_callbacks() {
    let vm = Vm::start_blocking(VmConfig::new()).expect("minimal VM");
    let deadline = Duration::from_secs(5);
    // Both canonical BEAM small boundaries and Rust's full signed range.
    for count in [
        i64::MIN,
        -(1i64 << 60) - 1,
        -(1i64 << 60),
        (1i64 << 60) - 1,
        1i64 << 60,
        i64::MAX,
    ] {
        let params = std::collections::HashMap::from([("count".to_owned(), count)]);
        let (assigns, pushes) = view::mount_blocking(
            vm.node(),
            "scalar_range".into(),
            params,
            Default::default(),
            false,
            deadline,
        )
        .expect("decode params and install typed assigns");
        assert_eq!(assigns.count, count);
        assert!(pushes.is_empty());
        let dynamics = view::render_dynamics_blocking(
            vm.node(),
            "scalar_range".into(),
            assigns,
            false,
            deadline,
        )
        .expect("decode socket assigns and render");
        assert_eq!(dynamics, vec![count.to_string()]);
    }
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

#[test]
fn unknown_info_is_ignored_but_declared_invalid_payload_is_not() {
    use dreamvm_native::imports::ImportError;
    let vm = Vm::start_blocking(VmConfig::new()).expect("minimal VM");
    let deadline = Duration::from_secs(5);
    let (updates, pushes) = view::handle_info_blocking(
        vm.node(),
        "scalar_range".into(),
        atom("unknown"),
        Counter { count: 7 },
        deadline,
    )
    .expect("unknown info leaves original assigns alone");
    assert!(updates.is_empty() && pushes.is_empty());
    // A named variant requires a payload field. An atom identifies the
    // declared variant but cannot supply that field, so this is not unknown.
    let error = view::handle_info_blocking(
        vm.node(),
        "scalar_range".into(),
        atom("invalid"),
        Counter { count: 7 },
        deadline,
    )
    .expect_err("declared malformed info must retain its conversion error");
    let ImportError::Raised(exception) = error else {
        panic!("unexpected error: {error:?}")
    };
    assert_eq!(
        exception.class,
        dreamvm_native::codec::ExceptionClass::Error
    );
    assert_eq!(exception.to_string(), "error:'badarg'");
    let dynamics = view::render_dynamics_blocking(
        vm.node(),
        "scalar_range".into(),
        Counter { count: 7 },
        false,
        deadline,
    )
    .expect("ordinary callbacks remain usable after the caller exception");
    assert_eq!(dynamics, vec!["7"]);
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}
