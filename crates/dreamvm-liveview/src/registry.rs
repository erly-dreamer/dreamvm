//! The view registry: monomorphized `LiveView` impls erased behind a
//! term-in/term-out vtable, collected through `inventory` exactly like
//! DREAM's native child types.

use std::collections::HashMap;
use std::sync::OnceLock;

use dreamvm_native::bif::Term;
use dreamvm_native::codec::{OwnedTerm, TermRef};
use dreamvm_native::env::EnvOps;
use dreamvm_native::prelude::Decode;

use crate::event::{LiveEvent, Payload};
use crate::template::{Changed, Dynamics};
use crate::view::{EventOutcome, LiveView, Params, Session, ViewCtx, ViewError, term_to_owned};

/// Erased render-dynamics entry: assigns term + track_changes.
pub type RenderDynamicsFn = fn(&Term, bool) -> Result<Dynamics, ViewError>;

pub struct ViewVtable {
    pub template: fn() -> (&'static [&'static str], i64, bool),
    pub mount: fn(&mut dyn EnvOps, &Term, &Term) -> Result<OwnedTerm, ViewError>,
    pub render_dynamics: RenderDynamicsFn,
    #[allow(clippy::type_complexity)]
    pub handle_event: fn(
        &mut dyn EnvOps,
        &str,
        &Term,
        &Term,
    ) -> Result<(Option<OwnedTerm>, OwnedTerm), ViewError>,
    pub handle_info: fn(&mut dyn EnvOps, &Term, &Term) -> Result<OwnedTerm, ViewError>,
}

pub struct ViewRegistration {
    pub name: &'static str,
    pub vtable: ViewVtable,
}

inventory::collect!(ViewRegistration);

impl ViewRegistration {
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
    let payload: Payload = TermRef::new(payload).decode().map_err(ViewError::Decode)?;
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
) -> Result<OwnedTerm, ViewError> {
    let mut decoded: V::Assigns = decode_assigns(assigns)?;
    // An info message outside the declared protocol is dropped, mirroring
    // the typed gen_server default: return the assigns unchanged.
    let Ok(info) = TermRef::new(msg).decode::<V::Info>() else {
        return Ok(OwnedTerm::encode(&decoded));
    };
    let mut ctx = ViewCtx::new(env);
    V::handle_info(info, &mut decoded, &mut ctx)?;
    Ok(OwnedTerm::encode(&decoded))
}

fn decode_assigns<A: Decode>(assigns: &Term) -> Result<A, ViewError> {
    TermRef::new(assigns).decode().map_err(ViewError::Decode)
}

/// Extract the `__changed__` view from the assigns map.
///
/// `__changed__: nil` (and an absent key) mean "always render", matching
/// `Phoenix.LiveView.Utils.changed?/1`'s treatment of a nil changed map.
fn decode_changed(assigns: &Term) -> Result<Changed, ViewError> {
    use dreamvm_native::prelude::Atom;

    #[derive(Decode)]
    struct ChangedProbe {
        // The raw term: `__changed__` can be a map OR the literal atom
        // `nil` (a present nil is not an absent key, so `Option<map>` does
        // not fit).
        #[term(rename = "__changed__")]
        changed: Option<OwnedTerm>,
    }

    let probe: ChangedProbe = TermRef::new(assigns).decode().map_err(ViewError::Decode)?;
    let Some(changed) = probe.changed else {
        return Ok(Changed::AllChanged);
    };
    if let Ok(map) = changed.decode::<HashMap<Atom, OwnedTerm>>() {
        return Ok(Changed::Keys(
            map.keys().map(|atom| atom.as_str().to_owned()).collect(),
        ));
    }
    match changed.decode::<Option<Atom>>() {
        // `__changed__: nil` -- change tracking off, render everything
        // (`Phoenix.LiveView.Utils.changed?/1` treats nil as always-changed).
        Ok(None) => Ok(Changed::AllChanged),
        _ => Err(ViewError::custom(
            "__changed__ is neither a map nor nil".to_owned(),
        )),
    }
}
