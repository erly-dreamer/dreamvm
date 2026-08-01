//! The view registry: monomorphized `LiveView` impls erased behind a
//! term-in/term-out vtable, collected through `inventory` exactly like
//! DREAM's native child types.

use std::collections::{HashMap, HashSet};
use std::sync::OnceLock;

use dreamvm_native::bif::{ReprView, Term};
use dreamvm_native::codec::{OwnedTerm, TermRef};
use dreamvm_native::env::EnvOps;
use dreamvm_native::prelude::Decode;

use crate::event::{LiveEvent, Payload};
use crate::template::{Changed, Dynamics};
use crate::view::{EventOutcome, LiveView, Params, Session, ViewCtx, ViewError, term_to_owned};

/// Erased render-dynamics entry: assigns term + track_changes.
pub type RenderDynamicsFn = fn(&Term, bool) -> Result<Dynamics, ViewError>;

/// Erased `handle_info` entry: env, message term, assigns term. `None` means
/// the message was outside the view's `Info` protocol and the assigns are
/// unchanged, so the caller can hand its own term straight back.
pub type HandleInfoFn = fn(&mut dyn EnvOps, &Term, &Term) -> Result<Option<OwnedTerm>, ViewError>;

/// The term-in/term-out dispatch table for one registered view. It erases the
/// concrete [`LiveView`] implementation so the registry can hold every view
/// behind one type; the shims at the bottom of this file build the entries
/// through [`ViewRegistration::of`].
pub struct ViewVtable {
    /// `template/1`: the static segments, fingerprint, and root bit.
    pub template: fn() -> (&'static [&'static str], i64, bool),
    /// `mount/3`: decode params and session, run [`LiveView::mount`], return
    /// the initial assigns as a term.
    pub mount: fn(&mut dyn EnvOps, &Term, &Term) -> Result<OwnedTerm, ViewError>,
    /// `render_dynamics/3`: decode assigns and `__changed__`, evaluate the
    /// template's dynamic slots.
    pub render_dynamics: RenderDynamicsFn,
    /// `handle_event/4`: decode the event, run the callback, return the
    /// optional reply map and the changed assigns.
    #[allow(clippy::type_complexity)]
    pub handle_event: fn(
        &mut dyn EnvOps,
        &str,
        &Term,
        &Term,
    ) -> Result<(Option<OwnedTerm>, OwnedTerm), ViewError>,
    /// `handle_info/3`: decode the message, run the callback, return the
    /// changed assigns, or `None` when the message was outside the view's
    /// `Info` protocol and the assigns are therefore unchanged.
    pub handle_info: HandleInfoFn,
}

/// One registered view: its registry key and its erased dispatch table.
pub struct ViewRegistration {
    /// The [`LiveView::NAME`] this view is registered under.
    pub name: &'static str,
    /// The erased callback dispatch table.
    pub vtable: ViewVtable,
}

inventory::collect!(ViewRegistration);

impl ViewRegistration {
    /// Build the registration for a concrete `LiveView` impl, erasing its
    /// types behind the vtable shims.
    pub const fn of<V: LiveView>() -> Self {
        Self {
            name: V::NAME,
            vtable: ViewVtable {
                template: erased_template::<V>,
                mount: erased_mount::<V>,
                render_dynamics: erased_render_dynamics::<V>,
                handle_event: erased_handle_event::<V>,
                handle_info: erased_handle_info::<V>,
            },
        }
    }
}

/// Register a `LiveView` impl under its `NAME`.
#[macro_export]
macro_rules! register_live_view {
    ($view:ty) => {
        $crate::inventory::submit! {
            $crate::registry::ViewRegistration::of::<$view>()
        }
    };
}

/// Look a registered view up by name. The map is built once; registration
/// is link-time (inventory), so late registrations cannot exist.
pub fn lookup(name: &str) -> Option<&'static ViewRegistration> {
    static VIEWS: OnceLock<HashMap<&'static str, &'static ViewRegistration>> = OnceLock::new();
    VIEWS
        .get_or_init(|| {
            inventory::iter::<ViewRegistration>()
                .map(|registration| (registration.name, registration))
                .collect()
        })
        .get(name)
        .copied()
}

// ---------------------------------------------------------------------------
// Erased shims
// ---------------------------------------------------------------------------

fn erased_template<V: LiveView>() -> (&'static [&'static str], i64, bool) {
    let template = V::template();
    (template.statics, template.fingerprint, template.root)
}

fn erased_mount<V: LiveView>(
    env: &mut dyn EnvOps,
    params: &Term,
    session: &Term,
) -> Result<OwnedTerm, ViewError> {
    let params = Params(term_to_owned(params));
    let session = Session(term_to_owned(session));
    let mut ctx = ViewCtx::new(env);
    let assigns = V::mount(params, session, &mut ctx)?;
    Ok(OwnedTerm::encode(&assigns))
}

fn erased_render_dynamics<V: LiveView>(
    assigns: &Term,
    track_changes: bool,
) -> Result<Dynamics, ViewError> {
    let decoded: V::Assigns = decode_assigns(assigns)?;
    let changed = decode_changed(assigns)?;
    Ok(V::template().render_dynamics(&decoded, &changed, track_changes))
}

fn erased_handle_event<V: LiveView>(
    env: &mut dyn EnvOps,
    name: &str,
    payload: &Term,
    assigns: &Term,
) -> Result<(Option<OwnedTerm>, OwnedTerm), ViewError> {
    let mut decoded: V::Assigns = decode_assigns(assigns)?;
    let payload: Payload<'_> = TermRef::new(payload)
        .decode_ref()
        .map_err(ViewError::Decode)?;
    let event = V::Event::decode_event(name, &payload)?;
    let mut ctx = ViewCtx::new(env);
    let outcome = V::handle_event(event, &mut decoded, &mut ctx)?;
    let reply = match outcome {
        EventOutcome::NoReply => None,
        EventOutcome::Reply(reply) => Some(reply),
    };
    Ok((reply, OwnedTerm::encode(&decoded)))
}

fn erased_handle_info<V: LiveView>(
    env: &mut dyn EnvOps,
    msg: &Term,
    assigns: &Term,
) -> Result<Option<OwnedTerm>, ViewError> {
    // The message is decoded FIRST. An info message outside the declared
    // protocol is dropped, mirroring the typed gen_server default, and a
    // dropped message must not cost a decode and a re-encode of assigns it
    // never touches: `None` tells the BIF to hand back the caller's own
    // assigns term. A channel process that arms a timer, holds a monitor, or
    // subscribes to a topic sees these on every unrelated signal.
    let Ok(info) = TermRef::new(msg).decode::<V::Info>() else {
        return Ok(None);
    };
    let mut decoded: V::Assigns = decode_assigns(assigns)?;
    let mut ctx = ViewCtx::new(env);
    V::handle_info(info, &mut decoded, &mut ctx)?;
    Ok(Some(OwnedTerm::encode(&decoded)))
}

fn decode_assigns<A: Decode>(assigns: &Term) -> Result<A, ViewError> {
    TermRef::new(assigns).decode().map_err(ViewError::Decode)
}

/// Extract the `__changed__` view from the assigns map.
///
/// `__changed__: nil` (and an absent key) mean "always render", matching
/// `Phoenix.LiveView.Utils.changed?/1`'s treatment of a nil changed map.
fn decode_changed(assigns: &Term) -> Result<Changed<'_>, ViewError> {
    let Some(changed) = map_value_by_atom_name(assigns, "__changed__")? else {
        return Ok(Changed::AllChanged);
    };
    if changed
        .as_atom()
        .is_some_and(|atom| atom.atom().as_str() == "nil")
    {
        return Ok(Changed::AllChanged);
    }

    let keys = match changed.view() {
        ReprView::Map(map) => changed_atom_names(map.iter().map(|(key, _)| key))?,
        ReprView::HamtMap(map) => changed_atom_names(map.iter().map(|(key, _)| key))?,
        _ => {
            return Err(ViewError::custom(
                "__changed__ is neither a map nor nil".to_owned(),
            ));
        }
    };
    Ok(Changed::Keys(keys))
}

fn map_value_by_atom_name<'a>(map: &'a Term, name: &str) -> Result<Option<&'a Term>, ViewError> {
    let find = |key: &'a Term, value: &'a Term| {
        key.as_atom()
            .is_some_and(|atom| atom.atom().as_str() == name)
            .then_some(value)
    };
    match map.view() {
        ReprView::Map(map) => Ok(map.iter().find_map(|(key, value)| find(key, value))),
        ReprView::HamtMap(map) => Ok(map.iter().find_map(|(key, value)| find(key, value))),
        _ => Err(ViewError::custom("assigns is not a map".to_owned())),
    }
}

fn changed_atom_names<'a>(
    mut keys: impl Iterator<Item = &'a Term>,
) -> Result<HashSet<&'a str>, ViewError> {
    let mut names = HashSet::with_capacity(keys.size_hint().0);
    keys.try_for_each(|key| {
        let name = key
            .as_atom()
            .map(|atom| atom.atom().as_str())
            .ok_or_else(|| ViewError::custom("__changed__ contains a non-atom key".to_owned()))?;
        names.insert(name);
        Ok::<_, ViewError>(())
    })?;
    Ok(names)
}
