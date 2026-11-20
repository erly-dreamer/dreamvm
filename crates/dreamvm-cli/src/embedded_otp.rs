//! Runtime access to the build-time-embedded OTP set.
//!
//! `build.rs` packs the pinned OTP `lib/`/`releases/`/`bin/` artifacts into
//! `$OUT_DIR/embedded_otp.zip` when the `embedded-otp` feature is ON.
//!
//! When the feature is OFF, [`embedded_otp`] returns `None`; callers fall back
//! to an explicit on-disk OTP root (or fail with a clear message).

#[cfg(feature = "embedded-otp")]
use dreamvm_core_code::EmbeddedArchive;

/// The packed OTP blob, embedded at build time with the measured selective
/// Stored policy.
#[cfg(feature = "embedded-otp")]
static EMBEDDED_OTP_ZIP: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/embedded_otp.zip"));

/// Its SHA-256, written by `build.rs` beside the archive.
#[cfg(feature = "embedded-otp")]
static EMBEDDED_OTP_SHA256: &[u8] =
    include_bytes!(concat!(env!("OUT_DIR"), "/embedded_otp.zip.sha256"));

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
    let bytes = embedded_otp_zip()?;
    let digest: [u8; 32] = EMBEDDED_OTP_SHA256
        .try_into()
        .expect("build.rs writes the digest of a non-empty archive");
    Some(EmbeddedArchive::from_zip_bytes_with_sha256(
        bytes,
        dreamvm_core_code::EMBEDDED_OTP_ROOT,
        digest,
    ))
}

/// No embedded OTP: this build dropped the feature.
#[cfg(not(feature = "embedded-otp"))]
pub(crate) fn embedded_otp() -> Option<dreamvm_core_code::EmbeddedArchive> {
    None
}

#[cfg(all(test, feature = "embedded-otp"))]
mod tests {
    use sha2::{Digest, Sha256};

    #[test]
    fn the_build_time_digest_is_the_archive_digest() {
        let archive = super::embedded_otp().expect("embedded OTP is on");
        let bytes = super::embedded_otp_zip().expect("embedded OTP bytes");
        let expected: [u8; 32] = Sha256::digest(bytes).into();
        assert_eq!(archive.sha256(), hex_of(&expected));
    }

    fn hex_of(bytes: &[u8]) -> String {
        bytes.iter().map(|byte| format!("{byte:02x}")).collect()
    }
}
