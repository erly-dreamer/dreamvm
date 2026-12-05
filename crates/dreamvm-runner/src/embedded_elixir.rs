//! Runtime access to the build-time-embedded Elixir stdlib.
//!
//! Delegates to `dreamvm-embedded-bundles`, which packs and caches the
//! immutable Elixir archive in a Layer 6 leaf crate. When `embedded-elixir` is
//! off, [`embedded_elixir`] returns `None` and callers fall back to an on-disk
//! Elixir root (`DREAMVM_ELIXIR_ROOT`, `[toolchain] elixir_root`, or PATH
//! discovery); when none of those exists, the launcher fails loudly with
//! discovery advice.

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
/// `embedded-elixir` feature. The containing module only compiles under
/// `beam-std`, so the accessor additionally requires it.
///
/// The first call initializes the process-wide cache inside
/// `dreamvm-embedded-bundles` (parsing the archive's central directory and
/// recording the build-side digest); later calls clone the cached
/// `Arc`-backed handle in `O(1)`.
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
