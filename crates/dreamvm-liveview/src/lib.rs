//! Rust surface for Phoenix LiveView on DREAM.
//!
//! Phoenix's channels, transport, and diff engine keep running as BEAM
//! bytecode; this crate supplies the Rust side: a [`view::LiveView`] trait,
//! a compile-time [`heex!`] template macro producing the
//! `Phoenix.LiveView.Rendered` static/dynamic split with typed assigns, and
//! the `dreamvm_liveview` dispatch module the DREAM-shipped adapter
//! (`sources/dreamvm_liveview_adapter.ex`, `DreamVM.LiveView.Adapter`)
//! proxies the behaviour callbacks through.
//!
//! Design and verified wire contract: `docs/design/rust-liveview.md`.
//! Dispatch primitive: `docs/design/native-module-export.md`.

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

pub mod prelude {
    pub use crate::event::{LiveEvent as LiveEventTrait, Payload};
    pub use crate::html::{Raw, ToHtml};
    pub use crate::register_live_view;
    pub use crate::template::{Changed, Template};
    pub use crate::view::{EventOutcome, LiveView, Params, Session, ViewCtx, ViewError};
    pub use crate::{LiveEvent, heex};
}
