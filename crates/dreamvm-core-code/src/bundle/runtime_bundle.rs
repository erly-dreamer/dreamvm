//! Immutable runtime content selected for one DREAM VM.

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::fmt;
use std::io::{Read, Seek};
use std::str::FromStr;

use crate::{
    ApplicationBundle, CodePath, EMBEDDED_ELIXIR_ROOT, EMBEDDED_OTP_ROOT, EmbeddedArchive,
    embedded::ParsedEmbeddedArchiveError,
};

/// The runtime contents linked into one assembled VM.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RuntimeProfile {
    /// No bundled OTP or Elixir. May carry a self-contained BEAM application.
    Minimal,
    /// The selected OTP runtime and optional assembled BEAM application.
    Otp,
    /// The selected OTP and Elixir runtimes and optional assembled application.
    Elixir,
}

impl RuntimeProfile {
    /// The stable manifest and provenance spelling.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Minimal => "minimal",
            Self::Otp => "otp",
            Self::Elixir => "elixir",
        }
    }
}

impl fmt::Display for RuntimeProfile {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// Canonical code-affecting provenance of one assembled runtime bundle.
///
/// Application archives and an optional boot image do not alter the runtime
/// provider contract. The exact compressed OTP and Elixir archive bytes do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuntimeBundleProvenance {
    profile: RuntimeProfile,
    runtime_archives: BTreeMap<String, [u8; 32]>,
}

impl RuntimeBundleProvenance {
    /// The declared runtime profile. The `minimal` / `otp` / `elixir`
    /// spellings are governed by [`RuntimeProfile::as_str`] and `FromStr`.
    pub const fn profile(&self) -> RuntimeProfile {
        self.profile
    }

    /// Ordered SHA-256 identities of the exact selected runtime archives.
    pub const fn runtime_archives(&self) -> &BTreeMap<String, [u8; 32]> {
        &self.runtime_archives
    }
}

/// An unsupported runtime-profile spelling.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("unknown runtime profile {0:?}; expected minimal, otp, or elixir")]
pub struct RuntimeProfileParseError(String);

impl FromStr for RuntimeProfile {
    type Err = RuntimeProfileParseError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "minimal" => Ok(Self::Minimal),
            "otp" => Ok(Self::Otp),
            "elixir" => Ok(Self::Elixir),
            other => Err(RuntimeProfileParseError(other.to_owned())),
        }
    }
}

/// Runtime bytes that do not match their declared profile.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum RuntimeBundleError {
    /// The OTP archive is missing or rooted somewhere other than the fixed OTP root.
    #[error("the {profile} profile requires an OTP archive rooted at {EMBEDDED_OTP_ROOT}")]
    MissingOtp {
        /// Profile whose runtime contents require OTP.
        profile: RuntimeProfile,
    },
    /// The Elixir archive is missing or rooted somewhere other than the fixed Elixir root.
    #[error("the elixir profile requires an Elixir archive rooted at {EMBEDDED_ELIXIR_ROOT}")]
    MissingElixir,
    /// The executable supplied OTP bytes to a profile that excludes them.
    #[error("the {profile} profile must not carry an OTP archive")]
    UnexpectedOtp {
        /// Profile that excludes OTP.
        profile: RuntimeProfile,
    },
    /// The executable supplied Elixir bytes to a profile that excludes them.
    #[error("the {profile} profile must not carry an Elixir archive")]
    UnexpectedElixir {
        /// Profile that excludes Elixir.
        profile: RuntimeProfile,
    },
    /// The OTP archive fails structural admission: it does not parse as a ZIP
    /// or does not use the canonical layout.
    #[error("invalid OTP runtime archive: {0}")]
    InvalidOtpArchive(#[source] RuntimeArchiveError),
    /// The Elixir archive fails structural admission: it does not parse as a
    /// ZIP or does not use the canonical layout.
    #[error("invalid Elixir runtime archive: {0}")]
    InvalidElixirArchive(#[source] RuntimeArchiveError),
}

/// A malformed or incorrectly laid-out runtime archive.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum RuntimeArchiveError {
    /// The ZIP container is unreadable or exceeds the index budget.
    #[error("invalid ZIP container: {0}")]
    InvalidZip(String),
    /// A path is malformed or a file conflicts with a directory at that path.
    #[error("invalid runtime archive path {0:?}")]
    InvalidPath(String),
    /// A runtime payload entry is a link or another entry that is not a regular file.
    #[error("runtime archive entry {0:?} is not a regular file")]
    NonRegularFile(String),
    /// Two central-directory entries name the same file.
    #[error("duplicate runtime archive path {0:?}")]
    DuplicatePath(String),
    /// No application ebin payload can be installed on the code path.
    #[error("archive has no lib/<application>/ebin/<file> entries")]
    MissingEbin,
}

/// An immutable, per-VM runtime bundle.
///
/// Clones share archive bytes, but no selection or code-path state is global.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RuntimeBundle {
    profile: RuntimeProfile,
    otp: Option<EmbeddedArchive>,
    elixir: Option<EmbeddedArchive>,
    applications: ApplicationBundle,
}

impl RuntimeBundle {
    /// A runtime with application payloads but no bundled OTP or Elixir.
    pub fn minimal(applications: ApplicationBundle) -> Self {
        Self {
            profile: RuntimeProfile::Minimal,
            otp: None,
            elixir: None,
            applications,
        }
    }

    /// Validate an OTP runtime and bind optional assembled application payloads.
    ///
    /// The ZIP must use DREAM's runtime layout, including at least one
    /// `lib/<application>/ebin/<file>` entry. Invalid containers and paths are
    /// rejected before the bundle can be installed. Admission is structural:
    /// container parse, path shape, regular-file entries, duplicate paths, and
    /// the ebin requirement. Per-entry decompression, size limits, and content
    /// integrity are observed when an entry is read, not here.
    ///
    /// # Errors
    ///
    /// Returns [`RuntimeBundleError::InvalidOtpArchive`] when `otp_zip` is not
    /// a structurally valid runtime ZIP with the canonical
    /// `lib/<application>/ebin` layout.
    pub fn otp(
        otp_zip: impl Into<Cow<'static, [u8]>>,
        applications: ApplicationBundle,
    ) -> Result<Self, RuntimeBundleError> {
        Self::from_archives(
            RuntimeProfile::Otp,
            Some(EmbeddedArchive::from_zip_bytes(otp_zip, EMBEDDED_OTP_ROOT)),
            None,
            applications,
        )
    }

    /// Validate an Elixir runtime: OTP, Elixir, and optional application payloads.
    ///
    /// Both ZIPs must use DREAM's runtime layout, including at least one
    /// `lib/<application>/ebin/<file>` entry each. Admission is structural, as
    /// for [`Self::otp`].
    ///
    /// # Errors
    ///
    /// Returns [`RuntimeBundleError::InvalidOtpArchive`] or
    /// [`RuntimeBundleError::InvalidElixirArchive`] when the corresponding ZIP
    /// is not a structurally valid runtime archive with the canonical
    /// `lib/<application>/ebin` layout.
    pub fn elixir(
        otp_zip: impl Into<Cow<'static, [u8]>>,
        elixir_zip: impl Into<Cow<'static, [u8]>>,
        applications: ApplicationBundle,
    ) -> Result<Self, RuntimeBundleError> {
        Self::from_archives(
            RuntimeProfile::Elixir,
            Some(EmbeddedArchive::from_zip_bytes(otp_zip, EMBEDDED_OTP_ROOT)),
            Some(EmbeddedArchive::from_zip_bytes(
                elixir_zip,
                EMBEDDED_ELIXIR_ROOT,
            )),
            applications,
        )
    }

    /// Validate a bundle assembled from archive handles.
    ///
    /// This applies the same ZIP and layout checks as [`Self::otp`] and
    /// [`Self::elixir`], so compiled-in archives cannot bypass validation.
    /// Clones of an archive handle share validation and application-directory
    /// caches. Cold OTP and Elixir archives may validate concurrently. OTP
    /// errors take priority.
    ///
    /// # Errors
    ///
    /// Returns [`RuntimeBundleError`] when `profile` and the supplied archives
    /// disagree: a required archive is absent or rooted elsewhere
    /// (`MissingOtp`, `MissingElixir`), an archive is supplied to a profile
    /// that excludes it (`UnexpectedOtp`, `UnexpectedElixir`), or an archive
    /// fails structural admission (`InvalidOtpArchive`,
    /// `InvalidElixirArchive`).
    pub fn from_archives(
        profile: RuntimeProfile,
        otp: Option<EmbeddedArchive>,
        elixir: Option<EmbeddedArchive>,
        applications: ApplicationBundle,
    ) -> Result<Self, RuntimeBundleError> {
        match profile {
            RuntimeProfile::Minimal => {}
            RuntimeProfile::Otp | RuntimeProfile::Elixir
                if otp
                    .as_ref()
                    .is_none_or(|archive| archive.root() != EMBEDDED_OTP_ROOT) =>
            {
                return Err(RuntimeBundleError::MissingOtp { profile });
            }
            _ => {}
        }
        if profile == RuntimeProfile::Minimal && otp.is_some() {
            return Err(RuntimeBundleError::UnexpectedOtp { profile });
        }
        if profile != RuntimeProfile::Elixir && elixir.is_some() {
            return Err(RuntimeBundleError::UnexpectedElixir { profile });
        }
        if profile == RuntimeProfile::Elixir
            && elixir
                .as_ref()
                .is_none_or(|archive| archive.root() != EMBEDDED_ELIXIR_ROOT)
        {
            return Err(RuntimeBundleError::MissingElixir);
        }
        if let (Some(otp), Some(elixir)) = (&otp, &elixir) {
            let sequential = || (otp.validate_runtime(), elixir.validate_runtime());
            let (otp_result, elixir_result) = if otp.runtime_validation_cached()
                || elixir.runtime_validation_cached()
            {
                sequential()
            } else {
                std::thread::scope(|scope| {
                    match std::thread::Builder::new().spawn_scoped(scope, || otp.validate_runtime())
                    {
                        Ok(worker) => {
                            let elixir_result = elixir.validate_runtime();
                            let otp_result = worker
                                .join()
                                .unwrap_or_else(|panic| std::panic::resume_unwind(panic));
                            (otp_result, elixir_result)
                        }
                        Err(_) => sequential(),
                    }
                })
            };
            otp_result.map_err(RuntimeBundleError::InvalidOtpArchive)?;
            elixir_result.map_err(RuntimeBundleError::InvalidElixirArchive)?;
        } else if let Some(otp) = &otp {
            otp.validate_runtime()
                .map_err(RuntimeBundleError::InvalidOtpArchive)?;
        }
        Ok(Self {
            profile,
            otp,
            elixir,
            applications,
        })
    }

    /// The declared runtime profile.
    pub const fn profile(&self) -> RuntimeProfile {
        self.profile
    }

    /// Produce canonical code-affecting provenance from this exact bundle.
    ///
    /// Each runtime archive reports its recorded SHA-256: computed over the
    /// compressed bytes by [`EmbeddedArchive::from_zip_bytes`], or trusted
    /// from the caller-supplied value recorded by
    /// [`EmbeddedArchive::from_zip_bytes_with_sha256`].
    pub fn provenance(&self) -> RuntimeBundleProvenance {
        let mut runtime_archives = BTreeMap::new();
        if let Some(otp) = &self.otp {
            runtime_archives.insert("otp".to_owned(), otp.sha256_bytes());
        }
        if let Some(elixir) = &self.elixir {
            runtime_archives.insert("elixir".to_owned(), elixir.sha256_bytes());
        }
        RuntimeBundleProvenance {
            profile: self.profile,
            runtime_archives,
        }
    }

    /// Immutable assembled application payloads.
    pub fn applications(&self) -> &ApplicationBundle {
        &self.applications
    }

    /// Whether this VM carries OTP bytes.
    pub const fn has_otp(&self) -> bool {
        self.otp.is_some()
    }

    /// Whether this VM carries Elixir bytes.
    pub const fn has_elixir(&self) -> bool {
        self.elixir.is_some()
    }

    /// The selected OTP archive, if any.
    pub fn otp_archive(&self) -> Option<&EmbeddedArchive> {
        self.otp.as_ref()
    }

    /// The selected Elixir archive, if any.
    pub fn elixir_archive(&self) -> Option<&EmbeddedArchive> {
        self.elixir.as_ref()
    }

    /// Return a copy of this bundle with any embedded Elixir archive omitted.
    ///
    /// Pure-OTP tool entrypoints such as `ct_run` use this so embedded Elixir
    /// code-path entries are not added to OTP-only tool runs.
    pub fn without_elixir(&self) -> Self {
        let profile = match self.profile {
            RuntimeProfile::Elixir => RuntimeProfile::Otp,
            other => other,
        };
        Self {
            profile,
            otp: self.otp.clone(),
            elixir: None,
            applications: self.applications.clone(),
        }
    }

    /// Install all selected code paths and archive handles behind existing paths.
    ///
    /// Installation is additive: it never removes or reorders prior entries,
    /// so installing a different bundle over an already-installed one retains
    /// the previous bundle's paths. Archive handles with the same root are
    /// replaced in place rather than duplicated. Compose a fresh [`CodePath`]
    /// when a full bundle replacement is intended.
    pub fn install(&self, path: &mut CodePath) {
        self.applications.append_code_paths(path);
        if let Some(otp) = &self.otp {
            for ebin in otp.lib_ebin_dirs() {
                path.add_pathz(ebin);
            }
        }
        if let Some(elixir) = &self.elixir {
            for ebin in elixir.lib_ebin_dirs() {
                path.add_pathz(ebin);
            }
        }
        self.register_archives(path);
    }

    /// Register selected immutable archives without changing path precedence.
    pub fn register_archives(&self, path: &mut CodePath) {
        self.applications.register_archives(path);
        if let Some(otp) = &self.otp {
            path.add_embedded_archive(otp.clone());
        }
        if let Some(elixir) = &self.elixir {
            path.add_embedded_archive(elixir.clone());
        }
    }
}

pub(crate) fn validate_runtime_archive(
    archive: &EmbeddedArchive,
) -> Result<(), RuntimeArchiveError> {
    match archive.with_parsed_archive(validate_runtime_layout) {
        Ok(result) => result,
        Err(ParsedEmbeddedArchiveError::Unreadable(error)) => Err(error),
        Err(ParsedEmbeddedArchiveError::Poisoned) => {
            // Validation remains independent of lookup availability. Cache the
            // result of reparsing immutable source bytes even if the pool is
            // poisoned; module reads still report the original poison error.
            let mut zip = archive
                .reparse_source_archive()
                .map_err(RuntimeArchiveError::InvalidZip)?;
            validate_runtime_layout(&mut zip)
        }
    }
}

// The common embedded index has already admitted the immutable ZIP tree.
fn validate_runtime_layout<R: Read + Seek>(
    zip: &mut zip::ZipArchive<R>,
) -> Result<(), RuntimeArchiveError> {
    let mut has_ebin = false;
    for position in 0..zip.len() {
        let entry = zip
            .by_index_raw(position)
            .map_err(|error| RuntimeArchiveError::InvalidZip(error.to_string()))?;
        let path = entry.name();
        if entry.is_dir() {
            return Err(RuntimeArchiveError::InvalidPath(path.to_owned()));
        }
        let mut parts = path.split('/');
        has_ebin |= parts.next() == Some("lib")
            && parts.next().is_some()
            && parts.next() == Some("ebin")
            && parts.next().is_some()
            && parts.next().is_none();
    }
    if !has_ebin {
        return Err(RuntimeArchiveError::MissingEbin);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::io::{Cursor, Write};
    use std::path::Path;

    use super::*;

    fn zip(path: &str, bytes: &[u8]) -> Vec<u8> {
        zip_entries(&[(path, bytes)])
    }

    fn zip_entries(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let mut output = Vec::new();
        {
            let mut archive = zip::ZipWriter::new(Cursor::new(&mut output));
            for (path, bytes) in entries {
                archive
                    .start_file(*path, zip::write::FileOptions::default())
                    .unwrap();
                archive.write_all(bytes).unwrap();
            }
            archive.finish().unwrap();
        }
        output
    }

    fn zip_with_symlink(path: &str) -> Vec<u8> {
        let mut output = Vec::new();
        {
            let mut archive = zip::ZipWriter::new(Cursor::new(&mut output));
            archive
                .add_symlink(
                    path,
                    "target",
                    zip::write::FileOptions::default().unix_permissions(0o644),
                )
                .unwrap();
            archive.finish().unwrap();
        }
        output
    }

    #[test]
    fn profiles_select_only_their_declared_archives() {
        let minimal = RuntimeBundle::minimal(ApplicationBundle::empty());
        assert_eq!(minimal.profile(), RuntimeProfile::Minimal);
        assert!(!minimal.has_otp());
        assert!(!minimal.has_elixir());

        let otp_zip = zip("lib/stdlib-1/ebin/lists.beam", b"OTP");
        let elixir_zip = zip("lib/elixir-1/ebin/Elixir.Enum.beam", b"ELIXIR");
        let otp = RuntimeBundle::otp(otp_zip.clone(), ApplicationBundle::empty()).unwrap();
        assert!(otp.has_otp());
        assert!(!otp.has_elixir());

        let elixir =
            RuntimeBundle::elixir(otp_zip, elixir_zip, ApplicationBundle::empty()).unwrap();
        assert!(elixir.has_otp());
        assert!(elixir.has_elixir());
    }

    #[test]
    fn provenance_digests_match_both_runtime_archives_across_clones() {
        let otp_zip = zip("lib/kernel-1/ebin/kernel.beam", b"OTP");
        let elixir_zip = zip("lib/elixir-1/ebin/Elixir.Enum.beam", b"ELIXIR");
        let bundle =
            RuntimeBundle::elixir(otp_zip, elixir_zip, ApplicationBundle::empty()).unwrap();
        let provenance = bundle.provenance();

        assert_eq!(provenance.profile(), RuntimeProfile::Elixir);
        assert_eq!(
            provenance.runtime_archives(),
            &BTreeMap::from([
                (
                    "elixir".to_owned(),
                    bundle.elixir_archive().unwrap().sha256_bytes(),
                ),
                (
                    "otp".to_owned(),
                    bundle.otp_archive().unwrap().sha256_bytes(),
                ),
            ])
        );
        assert_eq!(bundle.clone().provenance(), provenance);
    }

    #[test]
    fn minimal_bundle_provenance_has_no_fabricated_archive() {
        let provenance = RuntimeBundle::minimal(ApplicationBundle::empty()).provenance();
        assert_eq!(provenance.profile(), RuntimeProfile::Minimal);
        assert!(provenance.runtime_archives().is_empty());
    }

    #[test]
    fn byte_constructors_reject_malformed_runtime_archives() {
        assert!(matches!(
            RuntimeBundle::otp(b"not a zip".as_slice(), ApplicationBundle::empty()),
            Err(RuntimeBundleError::InvalidOtpArchive(
                RuntimeArchiveError::InvalidZip(_)
            ))
        ));

        let otp_zip = zip("lib/kernel-1/ebin/kernel.beam", b"OTP");
        assert!(matches!(
            RuntimeBundle::elixir(otp_zip, b"not a zip".as_slice(), ApplicationBundle::empty(),),
            Err(RuntimeBundleError::InvalidElixirArchive(
                RuntimeArchiveError::InvalidZip(_)
            ))
        ));
    }

    #[test]
    fn elixir_validation_preserves_exact_otp_error_precedence() {
        let valid = zip("lib/test/ebin/test.beam", b"BEAM");
        let malformed = b"not a zip".to_vec();
        let duplicate_path = "lib/test/ebin/test.beam";
        let duplicate = zip_entries(&[(duplicate_path, b"first"), (duplicate_path, b"second")]);
        let RuntimeBundleError::InvalidOtpArchive(malformed_error) =
            RuntimeBundle::otp(malformed.clone(), ApplicationBundle::empty()).unwrap_err()
        else {
            panic!("expected invalid ZIP");
        };
        let cases = [
            (valid, None),
            (malformed, Some(malformed_error)),
            (
                duplicate,
                Some(RuntimeArchiveError::DuplicatePath(
                    duplicate_path.to_owned(),
                )),
            ),
        ];
        for (otp_bytes, otp_error) in &cases {
            for (elixir_bytes, elixir_error) in &cases {
                let result = RuntimeBundle::elixir(
                    otp_bytes.clone(),
                    elixir_bytes.clone(),
                    ApplicationBundle::empty(),
                );
                let expected = otp_error
                    .clone()
                    .map(RuntimeBundleError::InvalidOtpArchive)
                    .or_else(|| {
                        elixir_error
                            .clone()
                            .map(RuntimeBundleError::InvalidElixirArchive)
                    });
                assert_eq!(result.err(), expected);
            }
        }
    }

    #[test]
    fn duplicate_detection_reports_the_first_bad_entry() {
        let first = "lib/test/ebin/first.beam";
        let second = "lib/test/ebin/second.beam";
        let bytes = zip_entries(&[(first, b"1"), (second, b"2"), (second, b"3"), (first, b"4")]);
        let parsed = zip::ZipArchive::new(Cursor::new(&bytes)).unwrap();
        assert_eq!(parsed.len(), 4);
        assert_eq!(parsed.file_names().count(), 2);
        assert_eq!(
            RuntimeBundle::otp(bytes, ApplicationBundle::empty()).unwrap_err(),
            RuntimeBundleError::InvalidOtpArchive(RuntimeArchiveError::DuplicatePath(
                second.to_owned()
            ))
        );

        let bytes = zip_entries(&[(first, b"1"), ("../invalid", b"2"), (first, b"3")]);
        assert_eq!(
            RuntimeBundle::otp(bytes, ApplicationBundle::empty()).unwrap_err(),
            RuntimeBundleError::InvalidOtpArchive(RuntimeArchiveError::InvalidPath(
                "../invalid".to_owned()
            ))
        );
    }

    #[test]
    fn raw_validation_still_rejects_invalid_local_headers() {
        let mut bytes = zip("lib/test/ebin/test.beam", b"BEAM");
        bytes[0] = 0;
        assert!(matches!(
            RuntimeBundle::otp(bytes, ApplicationBundle::empty()),
            Err(RuntimeBundleError::InvalidOtpArchive(
                RuntimeArchiveError::InvalidZip(_)
            ))
        ));
    }

    #[test]
    fn a_file_cannot_be_an_ancestor_in_either_archive_view() {
        let file = "lib/test/ebin";
        let child = "lib/test/ebin/test.beam";
        for entries in [
            [(file, &b"file"[..]), (child, &b"BEAM"[..])],
            [(child, &b"BEAM"[..]), (file, &b"file"[..])],
        ] {
            let archive = EmbeddedArchive::from_zip_bytes(zip_entries(&entries), EMBEDDED_OTP_ROOT);
            assert_eq!(
                archive.validate_runtime(),
                Err(RuntimeArchiveError::InvalidPath(file.to_owned()))
            );
            let root = Path::new(EMBEDDED_OTP_ROOT);
            assert!(archive.metadata(&root.join(file)).is_none());
            assert!(archive.list_dir(&root.join(file)).is_none());
            assert!(archive.read_file(&root.join(child)).is_none());
        }
    }

    #[test]
    fn archive_index_rejects_excessive_path_depth() {
        let deep_path = format!("{}data", "dir/".repeat(100));
        let bytes = zip_entries(&[("lib/test/ebin/test.beam", b"BEAM"), (&deep_path, b"data")]);
        let archive = EmbeddedArchive::from_zip_bytes(bytes, EMBEDDED_OTP_ROOT);
        assert!(
            matches!(archive.validate_runtime(), Err(RuntimeArchiveError::InvalidPath(path)) if path == deep_path)
        );
    }

    #[test]
    fn cached_layout_results_survive_pool_poison_without_revalidation() {
        for (entry, expected) in [
            ("lib/test/ebin/test.beam", Ok(())),
            ("test.beam", Err(RuntimeArchiveError::MissingEbin)),
        ] {
            let archive = EmbeddedArchive::from_zip_bytes(zip(entry, b"BEAM"), EMBEDDED_OTP_ROOT);
            assert_eq!(archive.validate_runtime(), expected);
            archive.poison_archive_reader();
            for _ in 0..2 {
                assert_eq!(archive.clone().validate_runtime(), expected);
                assert_eq!(
                    archive.parse_count(),
                    1,
                    "cached layout checks must not reparse"
                );
            }
            if expected.is_ok() {
                assert_eq!(
                    archive.lib_ebin_dirs(),
                    [Path::new(EMBEDDED_OTP_ROOT).join("lib/test/ebin")]
                );
            }
        }
    }

    #[test]
    fn byte_constructors_reject_archives_without_runtime_layout() {
        let wrong_layout = zip("kernel.beam", b"OTP");
        assert_eq!(
            RuntimeBundle::otp(wrong_layout, ApplicationBundle::empty()).unwrap_err(),
            RuntimeBundleError::InvalidOtpArchive(RuntimeArchiveError::MissingEbin)
        );
    }

    #[test]
    fn runtime_archive_public_error_variants_remain_distinct() {
        let invalid_path = zip("../kernel.beam", b"OTP");
        assert_eq!(
            RuntimeBundle::otp(invalid_path, ApplicationBundle::empty()).unwrap_err(),
            RuntimeBundleError::InvalidOtpArchive(RuntimeArchiveError::InvalidPath(
                "../kernel.beam".to_owned()
            ))
        );

        let non_regular = zip_with_symlink("lib/kernel-1/ebin/kernel.beam");
        assert_eq!(
            RuntimeBundle::otp(non_regular, ApplicationBundle::empty()).unwrap_err(),
            RuntimeBundleError::InvalidOtpArchive(RuntimeArchiveError::NonRegularFile(
                "lib/kernel-1/ebin/kernel.beam".to_owned()
            ))
        );

        let duplicate = zip_entries(&[
            ("lib/kernel-1/ebin/kernel.beam", b"first"),
            ("lib/kernel-1/ebin/kernel.beam", b"second"),
        ]);
        assert_eq!(
            RuntimeBundle::otp(duplicate, ApplicationBundle::empty()).unwrap_err(),
            RuntimeBundleError::InvalidOtpArchive(RuntimeArchiveError::DuplicatePath(
                "lib/kernel-1/ebin/kernel.beam".to_owned()
            ))
        );

        let missing_ebin = zip("releases/29/start.boot", b"BOOT");
        assert_eq!(
            RuntimeBundle::otp(missing_ebin, ApplicationBundle::empty()).unwrap_err(),
            RuntimeBundleError::InvalidOtpArchive(RuntimeArchiveError::MissingEbin)
        );
    }

    #[test]
    fn validation_preserves_path_before_entry_kind_order() {
        let mut output = Vec::new();
        {
            let mut archive = zip::ZipWriter::new(Cursor::new(&mut output));
            archive
                .add_directory("lib/kernel-1/ebin/", zip::write::FileOptions::default())
                .unwrap();
            archive.finish().unwrap();
        }
        assert_eq!(
            RuntimeBundle::otp(output, ApplicationBundle::empty()).unwrap_err(),
            RuntimeBundleError::InvalidOtpArchive(RuntimeArchiveError::InvalidPath(
                "lib/kernel-1/ebin/".to_owned()
            ))
        );
    }

    #[test]
    fn validation_install_and_lookup_share_one_archive_parse() {
        let archive = EmbeddedArchive::from_zip_bytes(
            zip("lib/stdlib-1/ebin/lists.beam", b"OTP"),
            EMBEDDED_OTP_ROOT,
        );
        let observer = archive.clone();
        assert_eq!(observer.parse_count(), 0);

        let bundle = RuntimeBundle::from_archives(
            RuntimeProfile::Otp,
            Some(archive),
            None,
            ApplicationBundle::empty(),
        )
        .unwrap();
        assert_eq!(observer.parse_count(), 1, "validation parses the archive");

        let mut path = CodePath::new();
        bundle.install(&mut path);
        assert_eq!(
            observer.parse_count(),
            1,
            "installation reuses validation's parsed central directory"
        );
        let lists = erly_symbols::Atom::from_utf8(b"lists").unwrap();
        assert_eq!(
            path.resolve_module(&lists)
                .unwrap()
                .map(|resolved| resolved.bytes)
                .as_deref(),
            Some(b"OTP".as_slice())
        );
        assert_eq!(
            observer.parse_count(),
            1,
            "module lookup reuses the clone-shared parsed central directory"
        );
    }

    #[test]
    fn cached_parse_failures_are_reused_by_validation_and_typed_lookup() {
        let archive = EmbeddedArchive::from_zip_bytes(b"not a zip".as_slice(), EMBEDDED_OTP_ROOT);
        for _ in 0..2 {
            assert!(matches!(
                RuntimeBundle::from_archives(
                    RuntimeProfile::Otp,
                    Some(archive.clone()),
                    None,
                    ApplicationBundle::empty(),
                ),
                Err(RuntimeBundleError::InvalidOtpArchive(
                    RuntimeArchiveError::InvalidZip(_)
                ))
            ));
        }
        assert_eq!(archive.parse_count(), 1, "a parse failure is cached too");

        let dir = Path::new(EMBEDDED_OTP_ROOT).join("lib/kernel-1/ebin");
        let error = archive.resolve_module_bytes(&dir, "kernel").unwrap_err();
        assert_eq!(error.kind, crate::ModuleReadErrorKind::InvalidArchive);
        assert_eq!(archive.parse_count(), 1);
    }

    #[test]
    fn poisoned_shared_reader_preserves_independent_validation_and_typed_lookup_error() {
        let archive = EmbeddedArchive::from_zip_bytes(
            zip("lib/kernel-1/ebin/kernel.beam", b"OTP"),
            EMBEDDED_OTP_ROOT,
        );
        archive.poison_archive_reader();
        assert_eq!(archive.parse_count(), 1);

        let bundle = RuntimeBundle::from_archives(
            RuntimeProfile::Otp,
            Some(archive.clone()),
            None,
            ApplicationBundle::empty(),
        )
        .expect("validation must fall back to the immutable source bytes");
        assert_eq!(bundle.profile(), RuntimeProfile::Otp);
        assert_eq!(
            archive.parse_count(),
            2,
            "the fallback performs one independent source parse"
        );

        RuntimeBundle::from_archives(
            RuntimeProfile::Otp,
            Some(archive.clone()),
            None,
            ApplicationBundle::empty(),
        )
        .expect("the independent validation result is cached");
        assert_eq!(archive.parse_count(), 2);

        let dir = Path::new(EMBEDDED_OTP_ROOT).join("lib/kernel-1/ebin");
        let error = archive.resolve_module_bytes(&dir, "kernel").unwrap_err();
        assert_eq!(error.kind, crate::ModuleReadErrorKind::Unavailable);
        assert_eq!(
            error.detail, "shared archive reader lock is poisoned",
            "typed module lookup keeps its established poison diagnostic"
        );
        assert_eq!(archive.parse_count(), 2);
    }

    #[test]
    fn archive_constructor_cannot_bypass_runtime_layout_validation() {
        let archive =
            EmbeddedArchive::from_zip_bytes(zip("kernel.beam", b"OTP"), EMBEDDED_OTP_ROOT);
        assert_eq!(
            RuntimeBundle::from_archives(
                RuntimeProfile::Otp,
                Some(archive),
                None,
                ApplicationBundle::empty(),
            )
            .unwrap_err(),
            RuntimeBundleError::InvalidOtpArchive(RuntimeArchiveError::MissingEbin)
        );
    }

    #[test]
    fn installation_resolves_only_selected_archive_modules() {
        let lists = erly_symbols::Atom::from_utf8(b"lists").unwrap();
        let enum_module = erly_symbols::Atom::from_utf8(b"Elixir.Enum").unwrap();
        let otp_zip = zip("lib/stdlib-1/ebin/lists.beam", b"OTP");
        let elixir_zip = zip("lib/elixir-1/ebin/Elixir.Enum.beam", b"ELIXIR");

        let mut minimal_path = CodePath::new();
        RuntimeBundle::minimal(ApplicationBundle::empty()).install(&mut minimal_path);
        assert!(minimal_path.resolve_module(&lists).unwrap().is_none());
        assert!(minimal_path.resolve_module(&enum_module).unwrap().is_none());

        let mut otp_path = CodePath::new();
        RuntimeBundle::otp(otp_zip.clone(), ApplicationBundle::empty())
            .unwrap()
            .install(&mut otp_path);
        assert_eq!(
            otp_path
                .resolve_module(&lists)
                .unwrap()
                .map(|resolved| resolved.bytes)
                .as_deref(),
            Some(b"OTP".as_slice())
        );
        assert!(otp_path.resolve_module(&enum_module).unwrap().is_none());

        let mut elixir_path = CodePath::new();
        RuntimeBundle::elixir(otp_zip, elixir_zip, ApplicationBundle::empty())
            .unwrap()
            .install(&mut elixir_path);
        assert_eq!(
            elixir_path
                .resolve_module(&lists)
                .unwrap()
                .map(|resolved| resolved.bytes)
                .as_deref(),
            Some(b"OTP".as_slice())
        );
        assert_eq!(
            elixir_path
                .resolve_module(&enum_module)
                .unwrap()
                .map(|resolved| resolved.bytes)
                .as_deref(),
            Some(b"ELIXIR".as_slice())
        );
    }

    #[test]
    fn profile_spelling_is_strict_and_stable() {
        for (text, profile) in [
            ("minimal", RuntimeProfile::Minimal),
            ("otp", RuntimeProfile::Otp),
            ("elixir", RuntimeProfile::Elixir),
        ] {
            assert_eq!(text.parse::<RuntimeProfile>().unwrap(), profile);
            assert_eq!(profile.to_string(), text);
        }
        assert!("OTP".parse::<RuntimeProfile>().is_err());
    }
}
