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
        _: Event,
        _: &mut Counter,
        _: &mut ViewCtx<'_>,
    ) -> Result<EventOutcome, ViewError> {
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
