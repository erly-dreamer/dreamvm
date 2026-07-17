//! The Tokenboard acceptance application's Rust LiveView: a counter view
//! written 100% in Rust and served through the DREAM-shipped adapter
//! (`DreamVM.LiveView.Adapter`, `docs/design/rust-liveview.md`).
//!
//! The acceptance router selects it by registry key:
//!
//! ```elixir
//! live_session :dreamvm_counter, session: %{"dreamvm_view" => "counter"} do
//!   live "/counter", DreamVM.LiveView.Adapter
//! end
//! ```
//!
//! The view exercises the whole v0.8 LiveView vertical: mount with typed
//! assigns, `heex!` static/dynamic rendering with `__changed__`-driven
//! diffs, client events (`phx-click="inc"`, `set` with a payload field),
//! and server push (a 200ms `ctx.send_after` tick armed in `mount` and
//! re-armed from `handle_info`).

use std::time::Duration;

use dreamvm_liveview::prelude::*;
use dreamvm_native::prelude::{Decode, Encode};

/// Tick period for the server-push demo. Short enough that an acceptance
/// test observes a pushed diff within one read budget; long enough not to
/// flood the channel.
const TICK_PERIOD: Duration = Duration::from_millis(200);

/// Typed assigns: the socket owns these as an atom-keyed map; every
/// callback decodes/encodes through the derived codec.
#[derive(Encode, Decode, Debug, PartialEq)]
pub struct CounterAssigns {
    /// Client-driven counter (`inc` / `set` events).
    pub count: i64,
    /// Static-ish label; only changes if a future event sets it.
    pub label: String,
    /// Server-driven counter: incremented by the tick server push.
    pub ticks: i64,
}

/// Client events, enum-dispatched by `phx-*` event name.
#[derive(LiveEvent, Debug, PartialEq)]
pub enum CounterEvent {
    /// `phx-click="inc"`: increment the counter.
    Inc,
    /// `set` with a `value` payload field: jump the counter.
    Set { value: i64 },
}

/// Server-push protocol: the timer message this view sends itself.
/// A unit variant encodes/decodes as the atom `tick`.
#[derive(Encode, Decode, Debug)]
pub enum CounterInfo {
    Tick,
}

/// The Rust counter LiveView, registered under `"counter"`.
pub struct Counter;

impl LiveView for Counter {
    const NAME: &'static str = "counter";
    type Assigns = CounterAssigns;
    type Event = CounterEvent;
    type Info = CounterInfo;

    fn template() -> &'static Template<CounterAssigns> {
        heex!(
            CounterAssigns,
            r#"<div id="rust-counter"><span id="rc-count">{@label}: {@count}</span><span id="rc-ticks">ticks: {@ticks}</span><button phx-click="inc">+</button></div>"#
        )
    }

    fn mount(
        _params: Params,
        _session: Session,
        ctx: &mut ViewCtx<'_>,
    ) -> Result<CounterAssigns, ViewError> {
        // Arm the server-push tick. The dead render mounts too; its process
        // exits after rendering, so that timer message goes nowhere.
        ctx.send_after(TICK_PERIOD, &CounterInfo::Tick)?;
        Ok(CounterAssigns {
            count: 0,
            label: "Count".to_owned(),
            ticks: 0,
        })
    }

    fn handle_event(
        event: CounterEvent,
        assigns: &mut CounterAssigns,
        _ctx: &mut ViewCtx<'_>,
    ) -> Result<EventOutcome, ViewError> {
        match event {
            CounterEvent::Inc => assigns.count += 1,
            CounterEvent::Set { value } => assigns.count = value,
        }
        Ok(EventOutcome::NoReply)
    }

    fn handle_info(
        info: CounterInfo,
        assigns: &mut CounterAssigns,
        ctx: &mut ViewCtx<'_>,
    ) -> Result<(), ViewError> {
        let CounterInfo::Tick = info;
        assigns.ticks += 1;
        // Re-arm: periodic ticks are an explicit re-arm from handle_info,
        // mirroring the Process.send_after idiom in Elixir LiveViews.
        ctx.send_after(TICK_PERIOD, &CounterInfo::Tick)?;
        Ok(())
    }
}

register_live_view!(Counter);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn template_shape_matches_the_rendered_contract() {
        let template = Counter::template();
        // statics = dynamics + 1, single static root.
        assert_eq!(template.statics.len(), template.slots.len() + 1);
        assert!(template.root);
        // Slot order pins the acceptance test's diff indices:
        // 0 = label, 1 = count, 2 = ticks.
        let deps: Vec<_> = template.slots.iter().map(|slot| slot.deps).collect();
        assert_eq!(deps, vec![&["label"][..], &["count"][..], &["ticks"][..]]);
    }

    #[test]
    fn full_render_shows_count_and_ticks() {
        let template = Counter::template();
        let html = template.render_flat(&CounterAssigns {
            count: 3,
            label: "Count".to_owned(),
            ticks: 7,
        });
        assert_eq!(
            html,
            "<div id=\"rust-counter\"><span id=\"rc-count\">Count: 3</span>\
             <span id=\"rc-ticks\">ticks: 7</span>\
             <button phx-click=\"inc\">+</button></div>"
        );
    }

    #[test]
    fn events_dispatch_by_name_and_payload() {
        let empty = Payload::new();
        assert_eq!(
            CounterEvent::decode_event("inc", &empty).unwrap(),
            CounterEvent::Inc
        );
        let mut payload = Payload::new();
        payload.insert(
            "value".to_owned(),
            dreamvm_native::codec::OwnedTerm::encode(&41_i64),
        );
        assert_eq!(
            CounterEvent::decode_event("set", &payload).unwrap(),
            CounterEvent::Set { value: 41 }
        );
    }
}
