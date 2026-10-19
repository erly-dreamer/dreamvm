//! Runtime access to the build-time-embedded Elixir stdlib.
//!
//! `build.rs` packs the pinned Elixir `lib/{elixir,eex,ex_unit,iex,logger,mix}`
//! tree into `$OUT_DIR/embedded_elixir.zip` when the `embedded-elixir` feature
//! is ON. This module `include_bytes!`s that blob and hands it to the
//! code-server as an [`EmbeddedArchive`](dreamvm_code_server::EmbeddedArchive) served
//! under [`EMBEDDED_ELIXIR_ROOT`](dreamvm_code_server::EMBEDDED_ELIXIR_ROOT), so
//! `elixir`/`iex`/`mix` resolve their stdlib with no Elixir install on disk.
//!
//! Elixir ships as a set of OTP applications under the same `lib/<app>/ebin`
//! layout as OTP itself, so the same archive type backs both blobs; they differ
//! only in the virtual root each is registered under (so a single `CodePath` can
//! carry both and route each virtual path to the archive that owns it).
//!
//! When the feature is OFF, [`embedded_elixir`] returns `None`; callers fall
//! back to an on-disk Elixir root (or fail with a clear message).

#[cfg(feature = "embedded-elixir")]
use dreamvm_code_server::{EMBEDDED_ELIXIR_ROOT, EmbeddedArchive};

/// The packed Elixir blob, embedded at build time (deflate ZIP).
#[cfg(feature = "embedded-elixir")]
static EMBEDDED_ELIXIR_ZIP: &[u8] =
    include_bytes!(concat!(env!("OUT_DIR"), "/embedded_elixir.zip"));

/// Its SHA-256, written by `build.rs` beside the archive.
#[cfg(feature = "embedded-elixir")]
static EMBEDDED_ELIXIR_SHA256: &[u8] =
    include_bytes!(concat!(env!("OUT_DIR"), "/embedded_elixir.zip.sha256"));

/// The exact Elixir archive carried by this executable.
///
/// Assembly copies these bytes into generated crates so rebuilding an ejected
/// project does not depend on an Elixir installation on the host.
#[cfg(feature = "embedded-elixir")]
pub(crate) fn embedded_elixir_zip() -> Option<&'static [u8]> {
    (!EMBEDDED_ELIXIR_ZIP.is_empty()).then_some(EMBEDDED_ELIXIR_ZIP)
}

#[cfg(not(feature = "embedded-elixir"))]
pub(crate) fn embedded_elixir_zip() -> Option<&'static [u8]> {
    None
}

/// The embedded Elixir set for this build, or `None` when built
/// `--no-default-features` (feature off).
///
/// Cheap, idempotent: the returned handle is `Arc`-backed and clones share the
/// one process-global blob.
#[cfg(feature = "embedded-elixir")]
pub(crate) fn embedded_elixir() -> Option<EmbeddedArchive> {
    // A zero-length blob means the feature was on but the build wrote a
    // placeholder (should not happen -- build.rs panics when Elixir is
    // unfindable with the feature on). Guard anyway so an empty embed degrades
    // to "no embedded Elixir" rather than a malformed-archive surprise.
    let bytes = embedded_elixir_zip()?;
    let digest: [u8; 32] = EMBEDDED_ELIXIR_SHA256
        .try_into()
        .expect("build.rs writes the digest of a non-empty archive");
    Some(EmbeddedArchive::from_zip_bytes_with_sha256(
        bytes,
        EMBEDDED_ELIXIR_ROOT,
        digest,
    ))
}

/// No embedded Elixir: this build dropped the feature.
#[cfg(not(feature = "embedded-elixir"))]
pub(crate) fn embedded_elixir() -> Option<dreamvm_code_server::EmbeddedArchive> {
    None
}
