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
