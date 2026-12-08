//! The real callback boundary preserves checked routes through native and Field codecs.
#![forbid(unsafe_code)]

use dreamvm::imports::beam_module;
use dreamvm::prelude::*;
use dreamvm_liveview::prelude::*;
use std::collections::HashMap;
use std::time::Duration;

#[derive(Assigns, Encode, Decode, Debug, PartialEq, Eq)]
struct Routes {
    destination: InternalRoute,
}
#[derive(LiveEvent)]
enum Event {
    Noop,
}
struct RouteView;
impl LiveView for RouteView {
    const NAME: &'static str = "opaque_route_contract";
    type Assigns = Routes;
    type Event = Event;
    type Info = Event;
    fn template() -> &'static Template<Routes> {
        heex!(
            Routes,
            "<a href={@destination}>Open</a><form action={@destination}></form>"
        )
    }
    fn mount(
        _: Payload<'_>,
        _: Payload<'_>,
        _: Payload<'_>,
        _: &MountCtx<'_>,
    ) -> Result<ViewStep<Self::Assigns>, ViewError> {
        Ok(ViewStep::ready(Routes {
            destination: InternalRoute::parse("/")?,
        }))
    }
    async fn handle_event(
        _: Event,
        assigns: Routes,
        _: &mut ViewCtx<'_>,
    ) -> Result<ViewReady<Self::Assigns>, LiveViewError> {
        Ok(ViewReady::new(assigns))
    }
}
register_live_view!(RouteView);

#[beam_module("dreamvm_liveview")]
mod view {
    #[import]
    pub(super) fn handle_event(
        key: String,
        event: String,
        payload: HashMap<String, String>,
        assigns: Routes,
    ) -> (Atom, Atom, Routes, Vec<u64>, Atom, u64, Vec<u64>, Vec<u64>);
    #[import]
    pub(super) fn render_dynamics(key: String, assigns: Routes, track: bool) -> Vec<String>;
}

#[test]
fn actual_native_callback_roundtrips_query_key_value_and_fragment_without_reencoding() {
    let vm = Vm::start_blocking(VmConfig::new()).unwrap();
    for source in [
        "/page?key%5Cname=%7B%22name%22%3A%22quoted%5C%22name%22%7D&literal=%255C#section%5Ctail",
        "/page?key%5cname=value%5cpath#section?fragment=%5c",
    ] {
        let original = Routes {
            destination: InternalRoute::parse(source).unwrap(),
        };
        let (tag, reply, assigns, pushes, navigation, _, _, _) = view::handle_event_blocking(
            vm.node(),
            "opaque_route_contract".into(),
            "noop".into(),
            HashMap::new(),
            original,
            Duration::from_secs(5),
        )
        .unwrap();
        assert_eq!(tag, atom("ready"));
        assert_eq!(reply, atom("nil"));
        assert!(pushes.is_empty());
        assert_eq!(navigation, atom("nil"));
        assert_eq!(assigns.destination.as_str(), source);
        let rendered = view::render_dynamics_blocking(
            vm.node(),
            "opaque_route_contract".into(),
            assigns,
            false,
            Duration::from_secs(5),
        )
        .unwrap();
        assert_eq!(
            rendered,
            vec![
                format!(" href=\"{}\"", source.replace('&', "&amp;")),
                format!(" action=\"{}\"", source.replace('&', "&amp;"))
            ]
        );
    }
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}
