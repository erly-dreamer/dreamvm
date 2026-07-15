//! Immutable runtime content selected for one DREAM VM.

use std::borrow::Cow;
use std::collections::BTreeSet;
use std::fmt;
use std::io::Cursor;
use std::str::FromStr;

use crate::{
    ApplicationBundle, CodePath, EMBEDDED_ELIXIR_ROOT, EMBEDDED_OTP_ROOT, EmbeddedArchive,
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
    /// The OTP archive is not a readable runtime ZIP with the canonical layout.
    #[error("invalid OTP runtime archive: {0}")]
    InvalidOtpArchive(#[source] RuntimeArchiveError),
    /// The Elixir archive is not a readable runtime ZIP with the canonical layout.
    #[error("invalid Elixir runtime archive: {0}")]
    InvalidElixirArchive(#[source] RuntimeArchiveError),
}

/// A malformed or incorrectly laid-out runtime archive.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum RuntimeArchiveError {
    /// The bytes are not a readable ZIP container.
    #[error("invalid ZIP container: {0}")]
    InvalidZip(String),
    /// An entry is not a normalized relative file path.
    #[error("invalid runtime archive path {0:?}")]
    InvalidPath(String),
    /// Runtime payloads contain files, not directory or link entries.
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
    /// rejected before the bundle can be installed.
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
    /// `lib/<application>/ebin/<file>` entry each.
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
        if let Some(otp) = &otp {
            validate_runtime_archive(otp).map_err(RuntimeBundleError::InvalidOtpArchive)?;
        }
        if let Some(elixir) = &elixir {
            validate_runtime_archive(elixir).map_err(RuntimeBundleError::InvalidElixirArchive)?;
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

    /// Install all selected code paths and archive handles behind existing paths.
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

fn validate_runtime_archive(archive: &EmbeddedArchive) -> Result<(), RuntimeArchiveError> {
    let mut zip = zip::ZipArchive::new(Cursor::new(archive.blob_bytes()))
        .map_err(|error| RuntimeArchiveError::InvalidZip(error.to_string()))?;
    let mut paths = BTreeSet::new();
    let mut has_ebin = false;

    for position in 0..zip.len() {
        let entry = zip
            .by_index(position)
            .map_err(|error| RuntimeArchiveError::InvalidZip(error.to_string()))?;
        let path = entry.name().to_string();
        if !valid_runtime_path(&path) {
            return Err(RuntimeArchiveError::InvalidPath(path));
        }
        let unix_mode = entry.unix_mode().unwrap_or(0);
        if entry.is_dir() || (unix_mode & 0o170000 != 0 && unix_mode & 0o170000 != 0o100000) {
            return Err(RuntimeArchiveError::NonRegularFile(path));
        }
        if !paths.insert(path.clone()) {
            return Err(RuntimeArchiveError::DuplicatePath(path));
        }

        let parts: Vec<_> = path.split('/').collect();
        has_ebin |= parts.len() == 4
            && parts[0] == "lib"
            && parts[2] == "ebin"
            && !parts[1].is_empty()
            && !parts[3].is_empty();
    }

    if !has_ebin {
        return Err(RuntimeArchiveError::MissingEbin);
    }
    Ok(())
}

fn valid_runtime_path(path: &str) -> bool {
    !path.is_empty()
        && !path.contains('\\')
        && !path.starts_with('/')
        && !path.ends_with('/')
        && !path
            .split('/')
            .any(|component| component.is_empty() || component == "." || component == "..")
}

#[cfg(test)]
mod tests {
    use std::io::{Cursor, Write};

    use super::*;

    fn zip(path: &str, bytes: &[u8]) -> Vec<u8> {
        let mut output = Vec::new();
        {
            let mut archive = zip::ZipWriter::new(Cursor::new(&mut output));
            archive
                .start_file(path, zip::write::FileOptions::default())
                .unwrap();
            archive.write_all(bytes).unwrap();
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
    fn byte_constructors_reject_archives_without_runtime_layout() {
        let wrong_layout = zip("kernel.beam", b"OTP");
        assert_eq!(
            RuntimeBundle::otp(wrong_layout, ApplicationBundle::empty()).unwrap_err(),
            RuntimeBundleError::InvalidOtpArchive(RuntimeArchiveError::MissingEbin)
        );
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
