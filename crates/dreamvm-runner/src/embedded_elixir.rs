//! Runtime access to the build-time-embedded Elixir stdlib.
//!
//! Delegates to `dreamvm-embedded-bundles`, which packs and caches the
//! immutable Elixir archive in a Layer 6 leaf crate. When `embedded-elixir` is
//! off, [`embedded_elixir`] returns `None` and callers fall back to an on-disk
//! Elixir root.

/// The exact Elixir archive carried by this executable.
///
/// Assembly copies these bytes into generated crates so rebuilding an ejected
/// project does not depend on an Elixir installation on the host.
pub(crate) fn embedded_elixir_zip() -> Option<&'static [u8]> {
    #[cfg(feature = "embedded-elixir")]
    {
        dreamvm_embedded_bundles::embedded_elixir_zip()
    }
    #[cfg(not(feature = "embedded-elixir"))]
    {
        None
    }
}

/// The embedded Elixir set for this build, or `None` when built without the
/// `embedded-elixir` feature.
///
/// Cheap and idempotent: the returned handle is `Arc`-backed and cached inside
/// `dreamvm-embedded-bundles`.
pub(crate) fn embedded_elixir() -> Option<dreamvm_core_code::EmbeddedArchive> {
    #[cfg(feature = "embedded-elixir")]
    {
        dreamvm_embedded_bundles::embedded_elixir()
    }
    #[cfg(not(feature = "embedded-elixir"))]
    {
        None
    }
}
