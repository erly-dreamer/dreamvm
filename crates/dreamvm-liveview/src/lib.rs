//! Serve Phoenix LiveView views whose application code is written entirely
//! in Rust.
//!
//! Phoenix's WebSocket channel, transport, and diff engine keep running as
//! BEAM bytecode, exactly as in an Elixir LiveView. This crate supplies the
//! Rust half: a [`view::LiveView`] trait, a compile-time [`heex!`] template
//! macro that produces the `Phoenix.LiveView.Rendered` static/dynamic split
//! against a typed assigns struct, HTML escape-by-default rendering, and the
//! `dreamvm_liveview` dispatch module that a single DREAM-shipped adapter
//! proxies the LiveView behaviour callbacks through.
//!
//! ## Write a view
//!
//! A view is a struct that implements [`view::LiveView`] and is registered
//! under a name. The router selects it through the route session, so the app
//! developer writes no Elixir:
//!
//! ```no_run
//! use dreamvm_liveview::prelude::*;
//! use dreamvm_native::prelude::*;
//!
//! #[derive(Encode, Decode)]
//! struct CounterAssigns { count: i64 }
//!
//! #[derive(LiveEvent)]
//! enum CounterEvent { Inc }
//!
//! #[derive(Decode)]
//! enum CounterInfo { Tick }
//!
//! struct Counter;
//!
//! impl LiveView for Counter {
//!     const NAME: &'static str = "counter";
//!     type Assigns = CounterAssigns;
//!     type Event = CounterEvent;
//!     type Info = CounterInfo;
//!
//!     fn template() -> &'static Template<CounterAssigns> {
//!         heex!(CounterAssigns,
//!             r#"<div><span>Count: {@count}</span>
//!                <button phx-click="inc">+</button></div>"#)
//!     }
//!
//!     fn mount(_: Params, _: Session, _: &mut ViewCtx<'_>)
//!         -> Result<CounterAssigns, ViewError> {
//!         Ok(CounterAssigns { count: 0 })
//!     }
//!
//!     fn handle_event(ev: CounterEvent, a: &mut CounterAssigns,
//!         _: &mut ViewCtx<'_>) -> Result<EventOutcome, ViewError> {
//!         if let CounterEvent::Inc = ev { a.count += 1; }
//!         Ok(EventOutcome::NoReply)
//!     }
//! }
//!
//! register_live_view!(Counter);
//! ```
//!
//! `heex!` rewrites `@count` to `assigns.count`, so an unknown assign is a
//! compile error at the slot, not an empty render. An unknown event name or a
//! payload that does not decode is a typed [`view::ViewError`], not a silent
//! miss.
//!
//! ## How a Rust view plugs into Phoenix LiveView
//!
//! A LiveView application normally writes the view as an Elixir module that
//! `use`s `Phoenix.LiveView`. Here, one generic Elixir adapter module
//! (`DreamVM.LiveView.Adapter`, shipped as the compiled [`ADAPTER_BEAM`])
//! implements every behaviour callback and delegates into Rust through the
//! [`bifs`] dispatch surface. Phoenix mounts that adapter against a route; the
//! route's session carries the registered view name
//! (`"dreamvm_view" => NAME`), so each Rust view is selected by data rather
//! than by a distinct module.
//!
//! The split is deliberate: Phoenix owns change tracking, `__changed__`
//! bookkeeping, and the diff engine (the adapter merges every assign update
//! through `Phoenix.Component.assign`, so that bookkeeping stays version
//! exact); Rust owns the typed assigns, the event decoding, and the rendered
//! text. View state lives in the typed assigns struct, owned by the BEAM
//! socket as terms. Each callback decodes assigns into the struct, mutates
//! it, and returns only the changed fields, so `Phoenix.Component.assign`
//! sees a minimal change set. There is no Rust-side state registry: a
//! restarting channel process or a reconnect re-runs `mount` and rehydrates
//! from the socket, exactly as in Elixir LiveView.
//!
//! ## Main entry points
//!
//! - [`view::LiveView`]: the trait a Rust view implements.
//! - [`heex!`]: compiles an inline template into the static/dynamic split.
//! - [`register_live_view!`]: registers a view under its `NAME`.
//! - [`html`]: escape-by-default rendering ([`html::ToHtml`], [`html::Raw`],
//!   [`html::render_slot`]).
//! - [`bifs`]: the `dreamvm_liveview` dispatch module. The adapter artifacts
//!   [`ADAPTER_EX`], [`ADAPTER_BEAM`], and [`ADAPTER_MODULE`] live at the crate
//!   root, not in `bifs`.
//!
//! ## Related crates
//!
//! - `dreamvm-liveview-macro`: the `heex!` and `#[derive(LiveEvent)]`
//!   proc-macros (a separate crate because proc-macros must be).
//! - `dreamvm-tokenboard-liveview`: the Tokenboard demo application's counter
//!   view, the first end-to-end consumer of this crate.
//! - `dreamvm-native`: the SDK facade this crate builds on (`Encode`,
//!   `Decode`, `EnvOps`, and the BIF dispatch machinery).
//!
//! ## Runtime stance and limits
//!
//! View callbacks run inside the Phoenix channel process, on its scheduler
//! slot, exactly where Elixir LiveView callbacks run: keep them bounded and
//! non-blocking. [`view::ViewCtx`] exposes the non-suspending capability
//! surface (`send_self`, `send_after`) for server push. The public surface is
//! fully synchronous; there are no async methods to cancel.
//!
//! This version covers flat escaped iodata dynamics: the static/dynamic
//! split, change tracking through `__changed__`, client events, and server
//! push. Nested render trees, list comprehensions, stateful components, file
//! uploads, and live navigation are not supported; the `heex!` parser rejects
//! what it does not compile rather than approximating it.

pub mod bifs;
pub mod event;
pub mod html;
pub mod registry;
pub mod template;
pub mod view;

/// Re-exported for `register_live_view!` expansion.
pub use inventory;

pub use dreamvm_liveview_macro::{LiveEvent, heex};

/// The adapter module source, compiled with the pinned `elixirc` (no Hex
/// dependencies: every Phoenix call is a runtime remote call) into the
/// committed fixture. Shipped so assemblies can embed the adapter without a
/// host toolchain.
pub const ADAPTER_EX: &str = include_str!("../sources/dreamvm_liveview_adapter.ex");

/// The compiled adapter module (`DreamVM.LiveView.Adapter`).
pub const ADAPTER_BEAM: &[u8] = include_bytes!("../fixtures/Elixir.DreamVM.LiveView.Adapter.beam");

/// The adapter's module name as BEAM code addresses it.
pub const ADAPTER_MODULE: &str = "Elixir.DreamVM.LiveView.Adapter";

/// Common imports for a Rust LiveView: the trait, the macros, the HTML
/// helpers, and the view context and error types.
pub mod prelude {
    pub use crate::event::{LiveEvent as LiveEventTrait, Payload};
    pub use crate::html::{Raw, ToHtml};
    pub use crate::register_live_view;
    pub use crate::template::{Changed, Template};
    pub use crate::view::{EventOutcome, LiveView, Params, Session, ViewCtx, ViewError};
    pub use crate::{LiveEvent, heex};
}
