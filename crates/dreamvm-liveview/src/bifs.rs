//! The `dreamvm_liveview` dispatch module: the Erlang-visible functions the
//! DREAM-shipped adapter calls (native module export, layer 1 —
//! `docs/design/native-module-export.md`).
//!
//! Every function is a synchronous BIF running on the channel process's
//! scheduler slot. Term shapes are pinned by the adapter
//! (`sources/dreamvm_liveview_adapter.erl`) and by the verified wire
//! contract in `docs/design/rust-liveview.md`.

use dreamvm_native::bif::{Exception, Term, bif};
use dreamvm_native::codec::{Bytes, OwnedTerm};
use dreamvm_native::env::EnvOps;

use crate::registry::{ViewRegistration, lookup};
use crate::view::unknown_view;

fn view(name: &str) -> Result<&'static ViewRegistration, Exception> {
    lookup(name).ok_or_else(|| unknown_view(name))
}

/// `dreamvm_liveview:adapter_beam()` -> the compiled
/// `DreamVM.LiveView.Adapter` module as a binary, ready for
/// `code:load_binary('Elixir.DreamVM.LiveView.Adapter',
/// "dreamvm_liveview_adapter", Beam)`. This is how an application loads
/// the DREAM-shipped adapter at boot without carrying the `.beam` on disk.
/// stability: experimental
#[bif(
    module = "dreamvm_liveview",
    name = "adapter_beam",
    arity = 0,
    cost = 10
)]
fn adapter_beam() -> Bytes {
    Bytes::copy_from_slice(crate::ADAPTER_BEAM)
}

/// `dreamvm_liveview:template(ViewKey)` ->
/// `{Statics :: [binary()], Fingerprint :: integer(), Root :: boolean()}`.
/// stability: experimental
#[bif(module = "dreamvm_liveview", name = "template", arity = 1, cost = 10)]
fn template(view_key: String) -> Result<(Vec<String>, i64, bool), Exception> {
    let registration = view(&view_key)?;
    let (statics, fingerprint, root) = (registration.vtable.template)();
    Ok((
        statics.iter().map(|text| (*text).to_owned()).collect(),
        fingerprint,
        root,
    ))
}

/// `dreamvm_liveview:mount(ViewKey, Params, Session)` -> initial assigns map.
/// stability: experimental
#[bif(
    module = "dreamvm_liveview",
    name = "mount",
    arity = 3,
    cost = 100,
    wants_env = true
)]
fn mount(
    env: &mut dyn EnvOps,
    view_key: String,
    params: Term,
    session: Term,
) -> Result<OwnedTerm, Exception> {
    let registration = view(&view_key)?;
    (registration.vtable.mount)(env, &params, &session)
        .map_err(crate::view::ViewError::into_exception)
}

/// `dreamvm_liveview:render_dynamics(ViewKey, Assigns, TrackChanges)` ->
/// `[nil | binary()]` — the `Rendered.dynamic` fun's return value, with
/// `nil` marking unchanged slots when `TrackChanges` is `true`.
/// stability: experimental
#[bif(
    module = "dreamvm_liveview",
    name = "render_dynamics",
    arity = 3,
    cost = 100
)]
fn render_dynamics(
    view_key: String,
    assigns: Term,
    track_changes: bool,
) -> Result<crate::template::Dynamics, Exception> {
    let registration = view(&view_key)?;
    (registration.vtable.render_dynamics)(&assigns, track_changes)
        .map_err(crate::view::ViewError::into_exception)
}

/// `dreamvm_liveview:handle_event(ViewKey, Event, Payload, Assigns)` ->
/// `{nil | ReplyMap, NewAssigns}`. A reply is always a map per the LiveView
/// contract, so `nil` unambiguously means no-reply.
/// stability: experimental
#[bif(
    module = "dreamvm_liveview",
    name = "handle_event",
    arity = 4,
    cost = 100,
    wants_env = true
)]
fn handle_event(
    env: &mut dyn EnvOps,
    view_key: String,
    event: String,
    payload: Term,
    assigns: Term,
) -> Result<(Option<OwnedTerm>, OwnedTerm), Exception> {
    let registration = view(&view_key)?;
    (registration.vtable.handle_event)(env, &event, &payload, &assigns)
        .map_err(crate::view::ViewError::into_exception)
}

/// `dreamvm_liveview:handle_info(ViewKey, Msg, Assigns)` -> `NewAssigns`.
/// A message outside the view's `Info` protocol returns the assigns
/// unchanged (dropped, the typed-service default).
/// stability: experimental
#[bif(
    module = "dreamvm_liveview",
    name = "handle_info",
    arity = 3,
    cost = 100,
    wants_env = true
)]
fn handle_info(
    env: &mut dyn EnvOps,
    view_key: String,
    msg: Term,
    assigns: Term,
) -> Result<OwnedTerm, Exception> {
    let registration = view(&view_key)?;
    (registration.vtable.handle_info)(env, &msg, &assigns)
        .map_err(crate::view::ViewError::into_exception)
}
