//! A counter LiveView written in Rust and served through the DREAM-shipped
//! Phoenix adapter. It is the reference application for the Rust LiveView
//! surface: a complete view with typed assigns, a compiled template, client
//! events, and server push, small enough to read end to end.
//!
//! ```ignore
//! use dreamvm_tokenboard_liveview::Counter;
//!
//! // Counter implements dreamvm_liveview::view::LiveView and registers
//! // itself under the key "counter" via register_live_view!.
//! ```
//!
//! The Phoenix router mounts the DREAM adapter and selects this view by
//! registry key:
//!
//! ```elixir
//! live_session :dreamvm_counter, session: %{"dreamvm_view" => "counter"} do
//!   live "/counter", DreamVM.LiveView.Adapter
//! end
//! ```
//!
//! Once mounted, the view renders a client-driven `count` beside a label
//! and a server-driven `ticks` counter. It handles an `inc` click and a
//! `set` event carrying a `value` field, and re-arms a 200ms tick from
//! `handle_info` so the client receives a pushed diff on a steady cadence.
//!
//! # Entry points
//!
//! - [`Counter`]: the [`LiveView`] implementation registered as `"counter"`.
//! - [`CounterAssigns`]: typed socket state (`count`, `label`, `ticks`).
//! - [`CounterEvent`]: client events dispatched by `phx-*` name.
//! - [`CounterInfo`]: the server-push protocol (the `tick` message).
//!
//! # Related crates
//!
//! - `dreamvm-liveview`: the trait, template macro, and runtime this view
//!   is written against. Copy this crate as the starting point for a new
//!   Rust LiveView.
//! - `dreamvm-native`: the `Encode` / `Decode` derives used for assigns and
//!   messages.
//!
//! # Stance
//!
//! This is an acceptance fixture and a copyable example, not a reusable
//! widget library. Reusable LiveView building blocks belong in
//! `dreamvm-liveview`. No workspace crate depends on this one: the
//! acceptance build links it into the generated Tokenboard executables, and
//! the Phoenix route and session wiring live alongside the acceptance
//! harness.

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
    /// Label rendered beside the count.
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
    Set {
        /// The value to jump the counter to.
        value: i64,
    },
}

/// Server-push protocol: the timer message this view sends itself.
/// A unit variant encodes/decodes as the atom `tick`.
#[derive(Encode, Decode, Debug)]
pub enum CounterInfo {
    /// Timer-driven server push: increment the `ticks` counter and re-render.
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
    use dreamvm_native::codec::DecodeRef;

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
        let empty_term = dreamvm_native::bif::Term::map_from_pairs(vec![]);
        let empty = Payload::decode_ref(dreamvm_native::codec::TermRef::new(&empty_term)).unwrap();
        assert_eq!(
            CounterEvent::decode_event("inc", &empty).unwrap(),
            CounterEvent::Inc
        );
        let payload_term = dreamvm_native::bif::Term::map_from_pairs(vec![(
            dreamvm_native::bif::Term::binary(b"value".to_vec()),
            dreamvm_native::bif::Term::int(41),
        )]);
        let payload =
            Payload::decode_ref(dreamvm_native::codec::TermRef::new(&payload_term)).unwrap();
        assert_eq!(
            CounterEvent::decode_event("set", &payload).unwrap(),
            CounterEvent::Set { value: 41 }
        );
    }
}
