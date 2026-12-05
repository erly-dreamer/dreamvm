//! Runtime access to the build-time-embedded OTP set.
//!
//! Delegates to `dreamvm-embedded-bundles`, which packs and caches the
//! immutable OTP archive in a Layer 6 leaf crate. When `embedded-otp` is off,
//! [`embedded_otp`] returns `None` and callers fall back to an explicit on-disk
//! OTP root.

/// The exact OTP archive carried by this executable.
///
/// Assembly copies these bytes into generated crates so rebuilding an ejected
/// project does not rediscover or repack an OTP installation from the host.
pub(crate) fn embedded_otp_zip() -> Option<&'static [u8]> {
    #[cfg(feature = "embedded-otp")]
    {
        dreamvm_embedded_bundles::embedded_otp_zip()
    }
    #[cfg(not(feature = "embedded-otp"))]
    {
        None
    }
}

/// The embedded OTP set for this build, or `None` when built without the
/// `embedded-otp` feature. The containing module only compiles under
/// `beam-std`, so the accessor additionally requires it.
///
/// The first call initializes the process-wide cache inside
/// `dreamvm-embedded-bundles` (parsing the archive's central directory and
/// recording the build-side digest); later calls clone the cached
/// `Arc`-backed handle in `O(1)`.
pub(crate) fn embedded_otp() -> Option<dreamvm_core_code::EmbeddedArchive> {
    #[cfg(feature = "embedded-otp")]
    {
        dreamvm_embedded_bundles::embedded_otp()
    }
    #[cfg(not(feature = "embedded-otp"))]
    {
        None
    }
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
