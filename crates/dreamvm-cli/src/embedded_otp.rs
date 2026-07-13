//! Runtime access to the build-time-embedded OTP set.
//!
//! `build.rs` packs the pinned OTP `lib/`/`releases/`/`bin/` artifacts into
//! `$OUT_DIR/embedded_otp.zip` when the `embedded-otp` feature is ON. This
//! module `include_bytes!`s that blob and hands it to the code-server as an
//! [`EmbeddedArchive`](dreamvm_code_server::EmbeddedArchive) so the binary boots with no
//! OTP install on disk.
//!
//! When the feature is OFF, [`embedded_otp`] returns `None`; callers fall back
//! to an explicit on-disk OTP root (or fail with a clear message).

#[cfg(feature = "embedded-otp")]
use dreamvm_code_server::EmbeddedArchive;

/// The packed OTP blob, embedded at build time (deflate ZIP).
#[cfg(feature = "embedded-otp")]
static EMBEDDED_OTP_ZIP: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/embedded_otp.zip"));

/// The exact OTP archive carried by this executable.
///
/// Assembly copies these bytes into generated crates so rebuilding an ejected
/// project does not rediscover or repack an OTP installation from the host.
#[cfg(feature = "embedded-otp")]
pub(crate) fn embedded_otp_zip() -> Option<&'static [u8]> {
    (!EMBEDDED_OTP_ZIP.is_empty()).then_some(EMBEDDED_OTP_ZIP)
}

#[cfg(not(feature = "embedded-otp"))]
pub(crate) fn embedded_otp_zip() -> Option<&'static [u8]> {
    None
}

/// The embedded OTP set for this build, or `None` when built
/// `--no-default-features` (feature off).
///
/// Cheap, idempotent: the returned handle is `Arc`-backed and clones share the
/// one process-global blob.
#[cfg(feature = "embedded-otp")]
pub(crate) fn embedded_otp() -> Option<EmbeddedArchive> {
    // A zero-length blob means the feature was on but the build wrote a
    // placeholder (should not happen -- build.rs panics when OTP is unfindable
    // with the feature on). Guard anyway so an empty embed degrades to "no
    // embedded OTP" rather than a malformed-archive surprise at first lookup.
    let bytes = embedded_otp_zip()?;
    Some(EmbeddedArchive::from_zip_bytes(
        bytes,
        dreamvm_code_server::EMBEDDED_OTP_ROOT,
    ))
}

/// No embedded OTP: this build dropped the feature.
#[cfg(not(feature = "embedded-otp"))]
pub(crate) fn embedded_otp() -> Option<dreamvm_code_server::EmbeddedArchive> {
    None
}
