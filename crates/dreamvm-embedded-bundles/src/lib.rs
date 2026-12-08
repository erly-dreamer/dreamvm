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
//! installs prepacked archives supplied via `DREAMVM_EMBED_OTP_ARCHIVE` and
//! `DREAMVM_EMBED_ELIXIR_ARCHIVE`) and records their SHA-256 sidecars.
//! [`embedded_otp`] and [`embedded_elixir`] cache the constructed
//! [`EmbeddedArchive`] inside process-wide [`std::sync::OnceLock`]s so
//! repeated VM boots share one parsed ZIP central directory in `O(1)`.
//!
//! Packing the Elixir archive from an installation also compiles the DREAM
//! wrapper modules, so the selected Elixir root (`DREAMVM_ELIXIR_ROOT` or the
//! pinned installation) must be a full install that contains its own
//! `bin/elixirc`; the build fails otherwise rather than using another compiler
//! from `PATH`. Prepacked archives need no compiler.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

pub use dreamvm_core_code::{
    EmbeddedArchive, MISE_PIN_GLEAM, MISE_PIN_REBAR, SUPPORTED_OTP_RELEASE,
};
pub use dreamvm_core_word::FrozenAtomBase;

/// The ZIP compression policy recorded for the embedded OTP archive when
/// `embedded-otp` is enabled (`"boot-beams-stored"` or `"deflated"`).
pub const OTP_ZIP_POLICY: Option<&str> = option_env!("DREAMVM_EMBED_OTP_ZIP_POLICY");

/// The ZIP compression policy recorded for the embedded Elixir archive when
/// `embedded-elixir` is enabled (`"ebin-stored"` or `"deflated"`).
pub const ELIXIR_ZIP_POLICY: Option<&str> = option_env!("DREAMVM_EMBED_ELIXIR_ZIP_POLICY");

/// The provenance of the embedded OTP archive (`"packed-root"` or
/// `"configured-prepacked"`) when `embedded-otp` is enabled.
pub const OTP_ZIP_SOURCE: Option<&str> = option_env!("DREAMVM_EMBED_OTP_ZIP_SOURCE");

/// Number of Stored entries in the embedded OTP archive when `embedded-otp` is
/// enabled.
pub const OTP_ZIP_STORED_ENTRIES: Option<&str> =
    option_env!("DREAMVM_EMBED_OTP_ZIP_STORED_ENTRIES");

/// Total compressed byte size of Stored entries in the embedded OTP archive
/// when `embedded-otp` is enabled.
pub const OTP_ZIP_STORED_COMPRESSED_BYTES: Option<&str> =
    option_env!("DREAMVM_EMBED_OTP_ZIP_STORED_COMPRESSED_BYTES");

/// Total uncompressed byte size of Stored entries in the embedded OTP archive
/// when `embedded-otp` is enabled.
pub const OTP_ZIP_STORED_UNCOMPRESSED_BYTES: Option<&str> =
    option_env!("DREAMVM_EMBED_OTP_ZIP_STORED_UNCOMPRESSED_BYTES");

/// Number of Deflated entries in the embedded OTP archive when `embedded-otp`
/// is enabled.
pub const OTP_ZIP_DEFLATED_ENTRIES: Option<&str> =
    option_env!("DREAMVM_EMBED_OTP_ZIP_DEFLATED_ENTRIES");

/// Total compressed byte size of Deflated entries in the embedded OTP archive
/// when `embedded-otp` is enabled.
pub const OTP_ZIP_DEFLATED_COMPRESSED_BYTES: Option<&str> =
    option_env!("DREAMVM_EMBED_OTP_ZIP_DEFLATED_COMPRESSED_BYTES");

/// Total uncompressed byte size of Deflated entries in the embedded OTP archive
/// when `embedded-otp` is enabled.
pub const OTP_ZIP_DEFLATED_UNCOMPRESSED_BYTES: Option<&str> =
    option_env!("DREAMVM_EMBED_OTP_ZIP_DEFLATED_UNCOMPRESSED_BYTES");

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

#[cfg(feature = "embedded-otp")]
static EMBEDDED_FROZEN_ATOMS_BIN: &[u8] =
    include_bytes!(concat!(env!("OUT_DIR"), "/frozen_atoms.bin"));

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

/// Returns the raw serialized `frozen_atoms.bin` bytes built from the embedded
/// OTP (and optional Elixir) `.beam` archives, or `None` when `embedded-otp`
/// is disabled.
#[must_use]
pub fn embedded_frozen_atoms_bytes() -> Option<&'static [u8]> {
    #[cfg(feature = "embedded-otp")]
    {
        (!EMBEDDED_FROZEN_ATOMS_BIN.is_empty()).then_some(EMBEDDED_FROZEN_ATOMS_BIN)
    }
    #[cfg(not(feature = "embedded-otp"))]
    {
        None
    }
}

#[cfg(feature = "embedded-otp")]
fn cached_frozen_atoms_arc() -> &'static Option<std::sync::Arc<FrozenAtomBase>> {
    static CACHE: std::sync::OnceLock<Option<std::sync::Arc<FrozenAtomBase>>> =
        std::sync::OnceLock::new();
    CACHE.get_or_init(|| {
        let bytes = embedded_frozen_atoms_bytes()?;
        let base = FrozenAtomBase::from_static_bytes(bytes)
            .expect("build.rs emits a valid canonical frozen_atoms.bin");
        Some(std::sync::Arc::new(base))
    })
}

/// Returns a process-wide cached `Arc<FrozenAtomBase>` containing `BOOTSTRAP_ATOMS`
/// (`1..=48`) plus every deduplicated `AtU8`/`Atom` name across the embedded OTP
/// (and optional Elixir) `.beam` archives, or `None` when `embedded-otp` is disabled.
#[must_use]
pub fn embedded_frozen_atoms_arc() -> Option<std::sync::Arc<FrozenAtomBase>> {
    #[cfg(feature = "embedded-otp")]
    {
        cached_frozen_atoms_arc().clone()
    }
    #[cfg(not(feature = "embedded-otp"))]
    {
        None
    }
}

/// Returns the process-wide cached [`FrozenAtomBase`] built from the embedded OTP
/// (and optional Elixir) `.beam` archives, or `None` when `embedded-otp` is disabled.
#[must_use]
pub fn embedded_frozen_atoms() -> Option<&'static FrozenAtomBase> {
    #[cfg(feature = "embedded-otp")]
    {
        cached_frozen_atoms_arc().as_deref()
    }
    #[cfg(not(feature = "embedded-otp"))]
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
        assert!(super::embedded_frozen_atoms().is_none());
        assert!(super::embedded_frozen_atoms_arc().is_none());
        assert!(super::OTP_ZIP_POLICY.is_none());
    }

    #[cfg(feature = "embedded-otp")]
    #[test]
    fn embedded_frozen_atoms_preserve_bootstrap_and_cover_otp_modules() {
        let first = super::embedded_frozen_atoms().expect("frozen atoms present with embedded-otp");
        let second =
            super::embedded_frozen_atoms().expect("frozen atoms cached in process OnceLock");
        assert!(
            core::ptr::eq(first, second),
            "OnceLock must return the exact same &'static FrozenAtomBase"
        );
        assert!(
            first.len() > 5_000,
            "embedded OTP frozen atoms should cover thousands of stdlib/kernel atoms, got {}",
            first.len()
        );
        for (idx0, &boot) in dreamvm_core_word::BOOTSTRAP_ATOMS.iter().enumerate() {
            let expected_id = (idx0 + 1) as u32;
            assert_eq!(first.get_str(expected_id), Some(boot));
            assert_eq!(first.lookup(boot), Some(expected_id));
            assert_eq!(dreamvm_core_word::static_atom(boot), expected_id);
        }
        // Standard OTP module and function names must be pre-indexed at 49..=N_frozen.
        for name in [
            "lists",
            "maps",
            "ets",
            "gen_server",
            "code_server",
            "reverse",
        ] {
            let id = first
                .lookup(name)
                .unwrap_or_else(|| panic!("expected OTP atom {name:?} in FrozenAtomBase"));
            assert!(id > 48 && (id as usize) <= first.len());
            assert_eq!(first.get_str(id), Some(name));
        }

        let table = dreamvm_core_word::AtomTable::with_frozen_base(
            super::embedded_frozen_atoms_arc().unwrap(),
        );
        assert_eq!(table.count(), first.len());
        let dyn_id = table.intern("__dream_runtime_dynamic_probe__");
        assert_eq!(dyn_id, first.len() as u32 + 1);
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

    #[test]
    fn packaged_elixir_sources_match_host_runtime_canonical() {
        let manifest = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let host_rt = manifest.join("../dreamvm-host-runtime/sources");
        if !host_rt.is_dir() {
            return;
        }
        for name in ["dreamvm_elixir.ex", "dreamvm_grain_elixir.ex"] {
            let canonical = host_rt.join(name);
            let packaged = manifest.join("sources").join(name);
            assert!(
                canonical.is_file(),
                "missing canonical host-runtime source {}",
                canonical.display()
            );
            assert!(
                packaged.is_file(),
                "missing packaged Elixir source {}",
                packaged.display()
            );
            let ws_bytes = std::fs::read(&canonical).unwrap();
            let pkg_bytes = std::fs::read(&packaged).unwrap();
            assert_eq!(
                ws_bytes, pkg_bytes,
                "sources/{name} has drifted from host-runtime canonical"
            );
        }
    }
}
