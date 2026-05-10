//! Resolution options for the heap resolver.
//!
//! See `docs/crates/rizer-crashdump-resolver.md` for the rationale behind
//! the default values.

/// Options controlling heap-pointer resolution.
///
/// Passed to [`crate::HeapResolver::with_options`]. The [`Default`]
/// implementation matches the defaults documented in the scope doc
/// (`max_depth: 64, follow_shared: true`).
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Copy, Debug)]
pub struct ResolveOptions {
    /// Maximum recursion depth before emitting
    /// [`crate::ResolvedTerm::DepthCut`].
    ///
    /// Defaults to `64`. Chosen to cover deep but realistic structures
    /// (long association lists, nested tuples) without permitting
    /// unbounded recursion on a pathological dump. The inspector's
    /// legacy value of `20` was too aggressive for real supervisor
    /// state trees.
    pub max_depth: usize,
    /// When `true` (the default), an address that has already produced
    /// a fully resolved value during this traversal is materialised again
    /// on a second occurrence (sharing-preserving behaviour): after
    /// `resolve_inner` materialises a subtree at address X, X is removed
    /// from the visited set (post-order pop) so a sibling reference to X
    /// resolves again rather than collapsing to
    /// [`crate::ResolvedTerm::Cycle`].
    ///
    /// When `false`, addresses remain marked after the first visit, and the
    /// second occurrence becomes `Cycle { addr }` even when no genuine cycle
    /// exists. The `false` mode keeps rendered output compact at the cost of
    /// conflating sharing with cycles.
    pub follow_shared: bool,
}

impl Default for ResolveOptions {
    fn default() -> Self {
        Self {
            max_depth: 64,
            follow_shared: true,
        }
    }
}
