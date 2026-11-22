//! Build-time embedded OTP and Elixir runtime archives and pinned toolchain
//! metadata for DREAM.
//!
//! This leaf crate isolates the large immutable OTP and Elixir archive blobs
//! from higher-layer runtime crates so edits to the interpreter, actor
//! scheduler, BIFs, or CLI do not trigger recompilation of the embedded
//! `.rodata` archives.
//!
//! Both archive features (`embedded-otp` and `embedded-elixir`) are off by
//! default. When enabled, `build.rs` packs the pinned installation trees (or
//! installs prepacked archives supplied via `DREAM_EMBED_OTP_ARCHIVE` and
//! `DREAM_EMBED_ELIXIR_ARCHIVE`) and records their SHA-256 sidecars.
//! [`embedded_otp`] and [`embedded_elixir`] cache the constructed
//! [`EmbeddedArchive`] inside process-wide [`std::sync::OnceLock`]s so
//! repeated VM boots share one parsed ZIP central directory in `O(1)`.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

pub use dreamvm_core_code::EmbeddedArchive;

/// The OTP release version pinned in the workspace `mise.toml`.
pub const SUPPORTED_OTP_RELEASE: &str = env!("DREAM_SUPPORTED_OTP_RELEASE");

/// The Rebar version pinned in the workspace `mise.toml`, or empty when unset.
pub const MISE_PIN_REBAR: &str = env!("DREAM_MISE_PIN_REBAR");

/// The Gleam version pinned in the workspace `mise.toml`, or empty when unset.
pub const MISE_PIN_GLEAM: &str = env!("DREAM_MISE_PIN_GLEAM");

/// The ZIP compression policy recorded for the embedded OTP archive when
/// `embedded-otp` is enabled (`"boot-beams-stored"` or `"deflated"`).
pub const OTP_ZIP_POLICY: Option<&str> = option_env!("DREAM_EMBED_OTP_ZIP_POLICY");

/// The provenance of the embedded OTP archive (`"packed-root"` or
/// `"configured-prepacked"`) when `embedded-otp` is enabled.
pub const OTP_ZIP_SOURCE: Option<&str> = option_env!("DREAM_EMBED_OTP_ZIP_SOURCE");

/// Number of Stored entries in the embedded OTP archive when `embedded-otp` is
/// enabled.
pub const OTP_ZIP_STORED_ENTRIES: Option<&str> = option_env!("DREAM_EMBED_OTP_ZIP_STORED_ENTRIES");

/// Total compressed byte size of Stored entries in the embedded OTP archive
/// when `embedded-otp` is enabled.
pub const OTP_ZIP_STORED_COMPRESSED_BYTES: Option<&str> =
    option_env!("DREAM_EMBED_OTP_ZIP_STORED_COMPRESSED_BYTES");

/// Total uncompressed byte size of Stored entries in the embedded OTP archive
/// when `embedded-otp` is enabled.
pub const OTP_ZIP_STORED_UNCOMPRESSED_BYTES: Option<&str> =
    option_env!("DREAM_EMBED_OTP_ZIP_STORED_UNCOMPRESSED_BYTES");

/// Number of Deflated entries in the embedded OTP archive when `embedded-otp`
/// is enabled.
pub const OTP_ZIP_DEFLATED_ENTRIES: Option<&str> =
    option_env!("DREAM_EMBED_OTP_ZIP_DEFLATED_ENTRIES");

/// Total compressed byte size of Deflated entries in the embedded OTP archive
/// when `embedded-otp` is enabled.
pub const OTP_ZIP_DEFLATED_COMPRESSED_BYTES: Option<&str> =
    option_env!("DREAM_EMBED_OTP_ZIP_DEFLATED_COMPRESSED_BYTES");

/// Total uncompressed byte size of Deflated entries in the embedded OTP archive
/// when `embedded-otp` is enabled.
pub const OTP_ZIP_DEFLATED_UNCOMPRESSED_BYTES: Option<&str> =
    option_env!("DREAM_EMBED_OTP_ZIP_DEFLATED_UNCOMPRESSED_BYTES");

#[cfg(feature = "embedded-otp")]
static EMBEDDED_OTP_ZIP: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/embedded_otp.zip"));

#[cfg(feature = "embedded-otp")]
static EMBEDDED_OTP_SHA256: &[u8] =
    include_bytes!(concat!(env!("OUT_DIR"), "/embedded_otp.zip.sha256"));

#[cfg(feature = "embedded-elixir")]
static EMBEDDED_ELIXIR_ZIP: &[u8] =
    include_bytes!(concat!(env!("OUT_DIR"), "/embedded_elixir.zip"));

#[cfg(feature = "embedded-elixir")]
static EMBEDDED_ELIXIR_SHA256: &[u8] =
    include_bytes!(concat!(env!("OUT_DIR"), "/embedded_elixir.zip.sha256"));

/// Returns the raw embedded OTP ZIP archive bytes carried by this build, or
/// `None` when the `embedded-otp` feature is disabled.
#[must_use]
pub fn embedded_otp_zip() -> Option<&'static [u8]> {
    #[cfg(feature = "embedded-otp")]
    {
        (!EMBEDDED_OTP_ZIP.is_empty()).then_some(EMBEDDED_OTP_ZIP)
    }
    #[cfg(not(feature = "embedded-otp"))]
    {
        None
    }
}

/// Returns the raw embedded Elixir ZIP archive bytes carried by this build, or
/// `None` when the `embedded-elixir` feature is disabled.
#[must_use]
pub fn embedded_elixir_zip() -> Option<&'static [u8]> {
    #[cfg(feature = "embedded-elixir")]
    {
        (!EMBEDDED_ELIXIR_ZIP.is_empty()).then_some(EMBEDDED_ELIXIR_ZIP)
    }
    #[cfg(not(feature = "embedded-elixir"))]
    {
        None
    }
}

/// Returns the cached embedded OTP [`EmbeddedArchive`], or `None` when the
/// `embedded-otp` feature is disabled.
///
/// Repeated calls clone the `Arc`-backed handle stored in a process-wide
/// [`std::sync::OnceLock`], sharing the parsed ZIP central directory in `O(1)`.
///
/// # Panics
///
/// Panics if the build-time SHA-256 sidecar for a non-empty archive is not
/// 32 bytes long.
#[must_use]
pub fn embedded_otp() -> Option<EmbeddedArchive> {
    #[cfg(feature = "embedded-otp")]
    {
        static CACHE: std::sync::OnceLock<Option<EmbeddedArchive>> = std::sync::OnceLock::new();
        CACHE
            .get_or_init(|| {
                let bytes = embedded_otp_zip()?;
                let digest: [u8; 32] = EMBEDDED_OTP_SHA256
                    .try_into()
                    .expect("build.rs writes the digest of a non-empty archive");
                Some(EmbeddedArchive::from_zip_bytes_with_sha256(
                    bytes,
                    dreamvm_core_code::EMBEDDED_OTP_ROOT,
                    digest,
                ))
            })
            .clone()
    }
    #[cfg(not(feature = "embedded-otp"))]
    {
        None
    }
}

/// Returns the cached embedded Elixir [`EmbeddedArchive`], or `None` when the
/// `embedded-elixir` feature is disabled.
///
/// Repeated calls clone the `Arc`-backed handle stored in a process-wide
/// [`std::sync::OnceLock`], sharing the parsed ZIP central directory in `O(1)`.
///
/// # Panics
///
/// Panics if the build-time SHA-256 sidecar for a non-empty archive is not
/// 32 bytes long.
#[must_use]
pub fn embedded_elixir() -> Option<EmbeddedArchive> {
    #[cfg(feature = "embedded-elixir")]
    {
        static CACHE: std::sync::OnceLock<Option<EmbeddedArchive>> = std::sync::OnceLock::new();
        CACHE
            .get_or_init(|| {
                let bytes = embedded_elixir_zip()?;
                let digest: [u8; 32] = EMBEDDED_ELIXIR_SHA256
                    .try_into()
                    .expect("build.rs writes the digest of a non-empty archive");
                Some(EmbeddedArchive::from_zip_bytes_with_sha256(
                    bytes,
                    dreamvm_core_code::EMBEDDED_ELIXIR_ROOT,
                    digest,
                ))
            })
            .clone()
    }
    #[cfg(not(feature = "embedded-elixir"))]
    {
        None
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn supported_otp_release_is_populated() {
        assert!(!super::SUPPORTED_OTP_RELEASE.is_empty());
    }

    #[cfg(not(feature = "embedded-otp"))]
    #[test]
    fn default_build_omits_embedded_archives() {
        assert!(super::embedded_otp_zip().is_none());
        assert!(super::embedded_otp().is_none());
        assert!(super::embedded_elixir_zip().is_none());
        assert!(super::embedded_elixir().is_none());
        assert!(super::OTP_ZIP_POLICY.is_none());
    }

    #[cfg(feature = "embedded-otp")]
    #[test]
    fn embedded_otp_digest_matches_and_handle_is_cached() {
        use sha2::{Digest, Sha256};

        let first = super::embedded_otp().expect("embedded OTP is on");
        let second = super::embedded_otp().expect("embedded OTP is cached");
        assert_eq!(
            first, second,
            "OnceLock cache must return Arc-identical handles"
        );
        let bytes = super::embedded_otp_zip().expect("embedded OTP bytes");
        let expected: [u8; 32] = Sha256::digest(bytes).into();
        let hex: String = expected.iter().map(|byte| format!("{byte:02x}")).collect();
        assert_eq!(first.sha256(), hex);
    }

    #[cfg(feature = "embedded-elixir")]
    #[test]
    fn embedded_elixir_digest_matches_and_handle_is_cached() {
        use sha2::{Digest, Sha256};

        let first = super::embedded_elixir().expect("embedded Elixir is on");
        let second = super::embedded_elixir().expect("embedded Elixir is cached");
        assert_eq!(
            first, second,
            "OnceLock cache must return Arc-identical handles"
        );
        let bytes = super::embedded_elixir_zip().expect("embedded Elixir bytes");
        let expected: [u8; 32] = Sha256::digest(bytes).into();
        let hex: String = expected.iter().map(|byte| format!("{byte:02x}")).collect();
        assert_eq!(first.sha256(), hex);
    }
}
