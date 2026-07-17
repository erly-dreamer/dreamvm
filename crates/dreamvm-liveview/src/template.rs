//! The compiled template: `Phoenix.LiveView.Rendered`'s static/dynamic split
//! computed at Rust build time by `heex!`.
//!
//! Contract (verified against phoenix_live_view 1.1.30, see
//! `docs/design/rust-liveview.md`): `statics.len() == slots.len() + 1`;
//! the dynamics list answers `dynamic.(track_changes?)` — `None` (BEAM `nil`)
//! marks an unchanged slot and is only valid when tracking is on.

/// The dynamics list one render produces — `Rendered.dynamic.(track?)`'s
/// return value. `None` encodes as BEAM `nil` (unchanged slot).
pub type Dynamics = Vec<Option<String>>;

/// One dynamic slot: a render function over the typed assigns and the assign
/// fields whose change forces a re-render of this slot.
pub struct Slot<A: 'static> {
    pub render: fn(&A) -> String,
    pub deps: &'static [&'static str],
}

/// A compiled template for assigns type `A`.
pub struct Template<A: 'static> {
    pub statics: &'static [&'static str],
    pub slots: &'static [Slot<A>],
    pub fingerprint: i64,
    pub root: bool,
}

/// The `__changed__` view of one render: which assign names changed since
/// the last render. `AllChanged` mirrors `__changed__: nil` ("always
/// render") and the fingerprint-mismatch full render.
pub enum Changed {
    AllChanged,
    Keys(Vec<String>),
}

impl Changed {
    pub fn contains(&self, key: &str) -> bool {
        match self {
            Changed::AllChanged => true,
            Changed::Keys(keys) => keys.iter().any(|k| k == key),
        }
    }
}

impl<A> Template<A> {
    /// Evaluate the dynamics list for one render.
    ///
    /// With `track_changes` off (first render, fingerprint mismatch), every
    /// slot renders. With it on, a slot whose dependency set has no member
    /// in `changed` yields `None`, exactly as an Elixir HEEx template's
    /// compiled dynamic returns `nil` for untouched assigns
    /// (engine.ex:206-219).
    pub fn render_dynamics(&self, assigns: &A, changed: &Changed, track_changes: bool) -> Dynamics {
        self.slots
            .iter()
            .map(|slot| {
                if track_changes && !slot.deps.iter().any(|dep| changed.contains(dep)) {
                    None
                } else {
                    Some((slot.render)(assigns))
                }
            })
            .collect()
    }

    /// The whole rendered page as a plain string (statics interleaved with
    /// all dynamics). Used by tests and dead renders.
    pub fn render_flat(&self, assigns: &A) -> String {
        let mut out = String::new();
        for (index, text) in self.statics.iter().enumerate() {
            out.push_str(text);
            if let Some(slot) = self.slots.get(index) {
                out.push_str(&(slot.render)(assigns));
            }
        }
        out
    }
}
