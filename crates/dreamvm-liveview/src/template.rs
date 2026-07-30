//! The compiled template: `Phoenix.LiveView.Rendered`'s static/dynamic split
//! computed at Rust build time by `heex!`.
//!
//! Contract (verified against `phoenix_live_view` 1.1.30):
//! `statics.len() == slots.len() + 1`; the dynamics list answers
//! `dynamic.(track_changes?)`, and `None` (BEAM `nil`) marks an unchanged
//! slot that is only valid when tracking is on.

use std::collections::HashSet;

/// The dynamics list one render produces — `Rendered.dynamic.(track?)`'s
/// return value. `None` encodes as BEAM `nil` (unchanged slot).
pub type Dynamics = Vec<Option<String>>;

/// One dynamic slot: a render function over the typed assigns plus the assign
/// fields whose change forces this slot to re-render.
pub struct Slot<A: 'static> {
    /// Renders this slot's content for one set of assigns.
    pub render: fn(&A) -> String,
    /// The assign field names this slot reads. When change tracking is on and
    /// none of these appear in [`Changed`], the slot yields `None`.
    pub deps: &'static [&'static str],
}

/// A compiled template for assigns type `A`.
pub struct Template<A: 'static> {
    /// The `N + 1` literal segments interleaved around the `N` slots.
    pub statics: &'static [&'static str],
    /// The `N` dynamic slots, in interleave order.
    pub slots: &'static [Slot<A>],
    /// A stable equality token over the static structure. `Phoenix.LiveView.Diff`
    /// compares it to decide a change-tracked re-render versus a full render.
    pub fingerprint: i64,
    /// Whether the template has a single static root tag, the
    /// `Phoenix.LiveView.Rendered.root` bit.
    pub root: bool,
}

/// The `__changed__` view of one render: which assign names changed since
/// the last render. `AllChanged` mirrors `__changed__: nil` ("always
/// render") and the fingerprint-mismatch full render.
pub enum Changed<'a> {
    /// Render every slot: first render, fingerprint mismatch, or a `nil`
    /// changed map.
    AllChanged,
    /// Render only slots that read one of these assign names.
    Keys(HashSet<&'a str>),
}

impl Changed<'_> {
    /// Whether `key` is among the changed names (always `true` for
    /// [`AllChanged`](Self::AllChanged)).
    pub fn contains(&self, key: &str) -> bool {
        match self {
            Changed::AllChanged => true,
            Changed::Keys(keys) => keys.contains(key),
        }
    }
}

impl<A> Template<A> {
    /// Evaluate the dynamics list for one render.
    ///
    /// With `track_changes` off (first render, fingerprint mismatch), every
    /// slot renders. With it on, a slot whose dependency set has no member
    /// in `changed` yields `None`, exactly as an Elixir HEEx template's
    /// compiled dynamic returns `nil` for untouched assigns.
    pub fn render_dynamics(
        &self,
        assigns: &A,
        changed: &Changed<'_>,
        track_changes: bool,
    ) -> Dynamics {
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
