//! Immutable OTP application payloads linked into a DREAM executable.

use std::collections::{BTreeMap, BTreeSet};
use std::io::{Cursor, Read};
use std::path::{Component, Path};
use std::sync::Arc;

use erly_release::app_resource::Vsn;
use sha2::{Digest, Sha256};

use super::archive_entry::{ArchiveEntryReadError, read_archive_entry_with_limit};
use crate::{EmbeddedArchive, parse_app_resource};

/// The marker stored at the start of every assembled application index.
pub const APPLICATION_INDEX_HEADER: &str = "DREAM_APPLICATION_BUNDLE_V1";

/// The normalized mode currently supported for application payload files.
pub const APPLICATION_FILE_MODE: u32 = 0o644;

/// Maximum ZIP entries, including the generated `.dreamvm/index`.
pub const MAX_APPLICATION_FILES: usize = 16_384;
/// Maximum uncompressed bytes in one archive entry.
pub const MAX_APPLICATION_FILE_BYTES: u64 = 128 * 1024 * 1024;
/// Maximum aggregate uncompressed bytes across all archive entries.
pub const MAX_APPLICATION_TOTAL_BYTES: u64 = 512 * 1024 * 1024;
/// Maximum uncompressed bytes in the application's `.app` resource.
pub const MAX_APP_RESOURCE_BYTES: usize = 1024 * 1024;

/// The synthetic virtual-root namespace for generated application archives.
/// Identity hyphens are spelled `+` inside it (see
/// [`EmbeddedApplication::from_zip_bytes`]), so a root never collides with an
/// ordinary OTP `<app>-<vsn>` directory entry.
pub(crate) const EMBEDDED_APP_ROOT_PREFIX: &str = "/__dream_embedded_app__/";

/// One immutable OTP application carried by an executable.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EmbeddedApplication {
    name: Arc<str>,
    version: Arc<str>,
    archive: EmbeddedArchive,
}

/// A malformed assembled application payload.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ApplicationBundleError {
    /// The application name or version cannot safely form a virtual path.
    #[error("invalid embedded application identity {name:?} version {version:?}")]
    InvalidIdentity {
        /// Application atom name.
        name: String,
        /// Application version.
        version: String,
    },
    /// The ZIP container is malformed.
    #[error("invalid embedded application archive: {0}")]
    InvalidArchive(String),
    /// An archive entry is not a normalized relative path.
    #[error("invalid embedded application path {0:?}")]
    InvalidPath(String),
    /// Two ZIP entries name the same destination.
    #[error("duplicate embedded application path {0:?}")]
    DuplicatePath(String),
    /// A payload is outside the application archive's supported trees.
    #[error("unsupported embedded application path {0:?}; payloads must be below ebin/ or priv/")]
    UnsupportedPath(String),
    /// The archive carries an application resource for another identity.
    #[error(
        "unexpected application resource {path:?}; this archive must contain only {expected:?}"
    )]
    UnexpectedAppResource {
        /// Resource found in the archive.
        path: String,
        /// Resource selected by the archive identity.
        expected: String,
    },
    /// The archive has no generated index.
    #[error("embedded application archive has no .dreamvm/index")]
    MissingIndex,
    /// The generated index does not satisfy the bundle index format.
    #[error("invalid embedded application index: {0}")]
    InvalidIndex(String),
    /// Manifest, index, and `.app` identity do not agree.
    #[error("embedded application identity mismatch: {0}")]
    IdentityMismatch(String),
    /// An indexed payload is absent, unexpected, or has different metadata.
    #[error("embedded application payload mismatch for {path:?}: {reason}")]
    PayloadMismatch {
        /// Normalized relative path.
        path: String,
        /// Mismatch description.
        reason: String,
    },
    /// The `.app` resource is malformed.
    #[error("invalid embedded application resource: {0}")]
    InvalidAppResource(String),
    /// An application name appears more than once in a bundle.
    #[error("embedded application {0} appears more than once")]
    DuplicateApplication(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct IndexedFile<'a> {
    path: &'a str,
    size: u64,
    mode: u32,
    sha256: &'a str,
}

#[derive(Debug)]
struct ArchiveFileEntry {
    size: u64,
    mode: u32,
    sha256: String,
}

impl EmbeddedApplication {
    /// Validate and bind one generated application archive.
    ///
    /// Every payload is checked against the index before the handle
    /// can be installed. The manifest identity, index identity, and parsed
    /// `ebin/<name>.app` name/version must agree.
    ///
    /// # Errors
    ///
    /// Returns [`ApplicationBundleError`] when `name` or `version` cannot form
    /// a virtual path, the ZIP container or its generated index is malformed,
    /// an entry is not a normalized relative path or lands outside the
    /// supported trees, two entries name the same destination, an indexed
    /// payload is absent or carries different metadata, or the manifest,
    /// index, and `ebin/<name>.app` identities disagree.
    pub fn from_zip_bytes(
        name: impl Into<String>,
        version: impl Into<String>,
        bytes: impl Into<std::borrow::Cow<'static, [u8]>>,
    ) -> Result<Self, ApplicationBundleError> {
        let name = name.into();
        let version = version.into();
        let bytes = bytes.into();
        validate_application_archive(&name, &version, bytes.as_ref())?;

        // The first hyphen separates the name from the version, as the code
        // server reads it. The identity validator excludes '+', so replacing
        // name hyphens keeps distinct identities on distinct roots.
        let path_name = name.replace('-', "+");
        let root: Arc<str> = format!("{EMBEDDED_APP_ROOT_PREFIX}{path_name}-{version}").into();
        Ok(Self {
            name: name.into(),
            version: version.into(),
            archive: EmbeddedArchive::from_zip_bytes(bytes, root),
        })
    }

    /// The OTP application name.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// The application version verified against its `.app` resource.
    pub fn version(&self) -> &str {
        &self.version
    }

    /// The synthetic archive root for this name and version.
    ///
    /// Different identities have separate roots. Registering another archive
    /// with the same identity replaces its content at the same root.
    pub fn root(&self) -> &str {
        self.archive.root()
    }

    /// The application's virtual `ebin` directory.
    pub fn ebin_dir(&self) -> std::path::PathBuf {
        Path::new(self.root()).join("ebin")
    }
}

/// Validate an assembled application archive without retaining its bytes.
///
/// This is the check used by [`EmbeddedApplication::from_zip_bytes`]. Build
/// tooling can call it on a borrowed buffer before writing or embedding the
/// archive, avoiding another full payload allocation.
///
/// Producers write a newline-terminated index with LF line endings, strictly
/// sorted paths, decimal sizes, octal modes, and lowercase SHA-256 digests.
/// Admission also accepts CRLF and numerically equivalent size and mode
/// spellings. It requires regular ZIP files and compares their low permission bits.
///
/// # Errors
///
/// Returns [`ApplicationBundleError`] when the identity is unsafe, the ZIP is
/// malformed, an entry violates path or size rules, the generated index does
/// not match the payload, or `ebin/<name>.app` declares another name or
/// version.
pub fn validate_application_archive(
    name: &str,
    version: &str,
    bytes: &[u8],
) -> Result<(), ApplicationBundleError> {
    validate_application_identity(name, version)?;
    validate_archive(name, version, bytes)
}

/// Validate an application name and version before building an archive.
///
/// Both values become part of a virtual path and the line-oriented bundle
/// index. They therefore use the same portable ASCII subset as
/// [`validate_application_archive`].
///
/// # Errors
///
/// Returns [`ApplicationBundleError::InvalidIdentity`] when either value is
/// empty, is `.` or `..`, or contains a character outside ASCII letters,
/// digits, `.`, `-`, and `_`.
pub fn validate_application_identity(
    name: &str,
    version: &str,
) -> Result<(), ApplicationBundleError> {
    if !valid_identity_part(name) || !valid_identity_part(version) {
        return Err(ApplicationBundleError::InvalidIdentity {
            name: name.to_owned(),
            version: version.to_owned(),
        });
    }
    Ok(())
}

fn validate_archive(
    expected_name: &str,
    expected_version: &str,
    bytes: &[u8],
) -> Result<(), ApplicationBundleError> {
    let mut zip = zip::ZipArchive::new(Cursor::new(bytes))
        .map_err(|error| ApplicationBundleError::InvalidArchive(error.to_string()))?;
    if zip.len() > MAX_APPLICATION_FILES {
        return Err(ApplicationBundleError::InvalidArchive(format!(
            "{} entries exceeds the {MAX_APPLICATION_FILES} entry limit",
            zip.len()
        )));
    }
    let mut files = BTreeMap::new();
    let mut declared_total_bytes = 0_u64;
    let mut inflated_total_bytes = 0_u64;
    let app_path = format!("ebin/{expected_name}.app");
    let mut index_file = None;
    let mut app_resource = None;
    for position in 0..zip.len() {
        let mut entry = zip
            .by_index(position)
            .map_err(|error| ApplicationBundleError::InvalidArchive(error.to_string()))?;
        let path = entry.name().to_string();
        validate_relative_path(&path)?;
        validate_application_payload_path(expected_name, &path)?;
        let is_index = path == ".dreamvm/index";
        if (is_index && index_file.is_some()) || files.contains_key(&path) {
            return Err(ApplicationBundleError::DuplicatePath(path));
        }
        let unix_mode = entry.unix_mode().unwrap_or(0);
        if unix_mode & 0o170000 != 0o100000 {
            return Err(ApplicationBundleError::InvalidArchive(format!(
                "entry {path:?} is not a regular file"
            )));
        }
        if entry.size() > MAX_APPLICATION_FILE_BYTES {
            return Err(ApplicationBundleError::InvalidArchive(format!(
                "entry {path:?} exceeds the {MAX_APPLICATION_FILE_BYTES} byte limit"
            )));
        }
        if path == app_path && entry.size() > MAX_APP_RESOURCE_BYTES as u64 {
            return Err(ApplicationBundleError::InvalidAppResource(format!(
                "resource is {} bytes; limit is {MAX_APP_RESOURCE_BYTES} bytes",
                entry.size()
            )));
        }
        declared_total_bytes = declared_total_bytes
            .checked_add(entry.size())
            .ok_or_else(|| {
                ApplicationBundleError::InvalidArchive("total entry size overflow".to_string())
            })?;
        if declared_total_bytes > MAX_APPLICATION_TOTAL_BYTES {
            return Err(ApplicationBundleError::InvalidArchive(format!(
                "payload exceeds the {MAX_APPLICATION_TOTAL_BYTES} byte limit"
            )));
        }
        let mode = unix_mode & 0o777;
        let (entry_size, digest) = if is_index || path == app_path {
            let limit = if is_index {
                MAX_APPLICATION_FILE_BYTES
            } else {
                MAX_APP_RESOURCE_BYTES as u64
            };
            let size = entry.size();
            let payload = read_archive_entry_with_limit(&mut entry, size, limit).map_err(
                |error| match error {
                    ArchiveEntryReadError::TooLarge { .. } if !is_index => {
                        ApplicationBundleError::InvalidAppResource(format!(
                            "resource expands beyond the {limit} byte limit"
                        ))
                    }
                    _ => ApplicationBundleError::InvalidArchive(error.to_string()),
                },
            )?;
            let size = payload.len() as u64;
            if is_index {
                index_file = Some((payload, mode));
                (size, None)
            } else {
                let digest = sha256_hex(&payload);
                app_resource = Some(payload);
                (size, Some(digest))
            }
        } else {
            let mut hasher = Sha256::new();
            let size = std::io::copy(&mut entry.take(MAX_APPLICATION_FILE_BYTES + 1), &mut hasher)
                .map_err(|error| ApplicationBundleError::InvalidArchive(error.to_string()))?;
            if size > MAX_APPLICATION_FILE_BYTES {
                return Err(ApplicationBundleError::InvalidArchive(format!(
                    "entry {path:?} expands beyond the file-size limit"
                )));
            }
            (
                size,
                Some(crate::embedded::hex_lowercase(&hasher.finalize())),
            )
        };
        inflated_total_bytes = inflated_total_bytes
            .checked_add(entry_size)
            .ok_or_else(|| {
                ApplicationBundleError::InvalidArchive("inflated payload size overflow".to_string())
            })?;
        if inflated_total_bytes > MAX_APPLICATION_TOTAL_BYTES {
            return Err(ApplicationBundleError::InvalidArchive(format!(
                "inflated payload exceeds the {MAX_APPLICATION_TOTAL_BYTES} byte limit"
            )));
        }
        if let Some(sha256) = digest {
            files.insert(
                path,
                ArchiveFileEntry {
                    size: entry_size,
                    mode,
                    sha256,
                },
            );
        }
    }

    let (index_bytes, index_mode) = index_file.ok_or(ApplicationBundleError::MissingIndex)?;
    if index_mode != APPLICATION_FILE_MODE {
        return Err(ApplicationBundleError::InvalidIndex(format!(
            ".dreamvm/index mode {:o} is not the required {:o}",
            index_mode, APPLICATION_FILE_MODE
        )));
    }
    let index = std::str::from_utf8(&index_bytes)
        .map_err(|error| ApplicationBundleError::InvalidIndex(error.to_string()))?;
    let indexed = parse_index(expected_name, expected_version, index)?;

    let mut app_resource_matched = false;

    for expected in indexed {
        let path = expected.path;
        let actual = files
            .remove(path)
            .ok_or_else(|| ApplicationBundleError::PayloadMismatch {
                path: path.to_owned(),
                reason: "indexed file is absent".to_string(),
            })?;
        if actual.size != expected.size {
            return Err(ApplicationBundleError::PayloadMismatch {
                path: path.to_owned(),
                reason: format!("size {} != {}", actual.size, expected.size),
            });
        }
        if actual.mode != expected.mode {
            return Err(ApplicationBundleError::PayloadMismatch {
                path: path.to_owned(),
                reason: format!("mode {:o} != {:o}", actual.mode, expected.mode),
            });
        }
        if actual.sha256 != expected.sha256 {
            return Err(ApplicationBundleError::PayloadMismatch {
                path: path.to_owned(),
                reason: "SHA-256 digest differs".to_string(),
            });
        }
        if path == app_path {
            app_resource_matched = true;
        }
    }
    if let Some((path, _)) = files.into_iter().next() {
        return Err(ApplicationBundleError::PayloadMismatch {
            path,
            reason: "archive file is not indexed".to_string(),
        });
    }

    if !app_resource_matched {
        return Err(ApplicationBundleError::PayloadMismatch {
            path: app_path.clone(),
            reason: "required application resource is absent".to_string(),
        });
    }

    let app = app_resource.ok_or_else(|| ApplicationBundleError::PayloadMismatch {
        path: app_path,
        reason: "required application resource is absent".to_string(),
    })?;
    if app.len() > MAX_APP_RESOURCE_BYTES {
        return Err(ApplicationBundleError::InvalidAppResource(format!(
            "resource exceeds the {MAX_APP_RESOURCE_BYTES} byte limit"
        )));
    }
    let resource = parse_app_resource(&app)
        .map_err(|error| ApplicationBundleError::InvalidAppResource(error.to_string()))?;

    if resource.name.as_str() != expected_name {
        return Err(ApplicationBundleError::IdentityMismatch(format!(
            "manifest/index name {expected_name:?}, .app name {:?}",
            resource.name.as_str()
        )));
    }
    match resource.vsn {
        Some(Vsn::Literal(ref actual)) if actual == expected_version => {}
        Some(Vsn::Literal(actual)) => {
            return Err(ApplicationBundleError::IdentityMismatch(format!(
                "manifest/index version {expected_version:?}, .app version {actual:?}"
            )));
        }
        _ => {
            return Err(ApplicationBundleError::IdentityMismatch(
                ".app must contain a literal version".to_string(),
            ));
        }
    }
    Ok(())
}

fn validate_relative_path(path: &str) -> Result<(), ApplicationBundleError> {
    if path.is_empty()
        || path.contains('\\')
        || path.chars().any(char::is_control)
        || path.starts_with('/')
        || path.ends_with('/')
        || path
            .split('/')
            .any(|component| component.is_empty() || component == "." || component == "..")
    {
        return Err(ApplicationBundleError::InvalidPath(path.to_string()));
    }
    let parsed = Path::new(path);
    if parsed.components().any(|component| {
        !matches!(component, Component::Normal(_))
            || component.as_os_str().is_empty()
            || component.as_os_str() == "."
            || component.as_os_str() == ".."
    }) {
        return Err(ApplicationBundleError::InvalidPath(path.to_string()));
    }
    Ok(())
}

fn validate_application_payload_path(
    expected_name: &str,
    path: &str,
) -> Result<(), ApplicationBundleError> {
    if path == ".dreamvm/index" {
        return Ok(());
    }
    let Some((tree, relative)) = path.split_once('/') else {
        return Err(ApplicationBundleError::UnsupportedPath(path.to_owned()));
    };
    if !matches!(tree, "ebin" | "priv") || relative.is_empty() {
        return Err(ApplicationBundleError::UnsupportedPath(path.to_owned()));
    }
    if tree == "ebin"
        && Path::new(relative)
            .extension()
            .is_some_and(|ext| ext == "app")
    {
        let expected = format!("ebin/{expected_name}.app");
        if path != expected {
            return Err(ApplicationBundleError::UnexpectedAppResource {
                path: path.to_owned(),
                expected,
            });
        }
    }
    Ok(())
}

fn parse_index<'a>(
    expected_name: &str,
    expected_version: &str,
    index: &'a str,
) -> Result<Vec<IndexedFile<'a>>, ApplicationBundleError> {
    if !index.ends_with('\n') {
        return Err(ApplicationBundleError::InvalidIndex(
            "index must end with a newline".to_string(),
        ));
    }
    let mut lines = index.lines();
    if lines.next() != Some(APPLICATION_INDEX_HEADER) {
        return Err(ApplicationBundleError::InvalidIndex(
            "unsupported header".to_string(),
        ));
    }
    if lines.next() != Some(&format!("name={expected_name}"))
        || lines.next() != Some(&format!("version={expected_version}"))
    {
        return Err(ApplicationBundleError::IdentityMismatch(
            "manifest and index name/version differ".to_string(),
        ));
    }
    let mut indexed: Vec<IndexedFile<'_>> = Vec::new();
    for line in lines {
        // The ZIP entry limit also counts the index itself.
        if indexed.len() == MAX_APPLICATION_FILES - 1 {
            return Err(ApplicationBundleError::InvalidIndex(format!(
                "file records exceed the {MAX_APPLICATION_FILES} archive entry limit"
            )));
        }
        let record = line.strip_prefix("file=").ok_or_else(|| {
            ApplicationBundleError::InvalidIndex(format!("unknown record {line:?}"))
        })?;
        let mut fields = record.split('\t');
        let path = fields.next().unwrap_or_default();
        validate_relative_path(path)?;
        validate_application_payload_path(expected_name, path)?;
        let size = fields
            .next()
            .and_then(|value| value.parse::<u64>().ok())
            .ok_or_else(|| ApplicationBundleError::InvalidIndex(format!("bad size for {path}")))?;
        let mode = fields
            .next()
            .and_then(|value| u32::from_str_radix(value, 8).ok())
            .filter(|mode| *mode == APPLICATION_FILE_MODE)
            .ok_or_else(|| ApplicationBundleError::InvalidIndex(format!("bad mode for {path}")))?;
        let sha256 = fields.next().unwrap_or_default();
        if fields.next().is_some()
            || sha256.len() != 64
            || !sha256
                .bytes()
                .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
        {
            return Err(ApplicationBundleError::InvalidIndex(format!(
                "bad digest for {path}"
            )));
        }
        if indexed.last().is_some_and(|prior| prior.path >= path) {
            return Err(ApplicationBundleError::InvalidIndex(
                "file records are not strictly sorted".to_string(),
            ));
        }
        indexed.push(IndexedFile {
            path,
            size,
            mode,
            sha256,
        });
    }
    Ok(indexed)
}

fn sha256_hex(bytes: &[u8]) -> String {
    crate::embedded::hex_lowercase(&Sha256::digest(bytes))
}

fn valid_identity_part(value: &str) -> bool {
    !value.is_empty()
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.'))
        && value != "."
        && value != ".."
}

/// An immutable set of applications installed into one VM code path.
///
/// The handle owns no process-global state. Clones share only immutable archive
/// bytes and their parsed ZIP directories.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ApplicationBundle {
    applications: Arc<[EmbeddedApplication]>,
}

impl ApplicationBundle {
    /// An empty application bundle.
    pub fn empty() -> Self {
        Self::default()
    }

    /// Build a bundle, rejecting duplicate application identities.
    ///
    /// # Errors
    ///
    /// Returns [`ApplicationBundleError::DuplicateApplication`] when two
    /// applications in `applications` carry the same name.
    pub fn new(
        applications: impl IntoIterator<Item = EmbeddedApplication>,
    ) -> Result<Self, ApplicationBundleError> {
        let applications: Vec<_> = applications.into_iter().collect();
        let mut names = BTreeSet::new();
        for application in &applications {
            if !names.insert(application.name()) {
                return Err(ApplicationBundleError::DuplicateApplication(
                    application.name().to_owned(),
                ));
            }
        }
        Ok(Self {
            applications: applications.into(),
        })
    }

    /// The applications in deterministic bundle order.
    pub fn applications(&self) -> &[EmbeddedApplication] {
        &self.applications
    }

    /// Whether this bundle carries no application payloads.
    pub fn is_empty(&self) -> bool {
        self.applications.is_empty()
    }

    /// Add application ebins and archives behind existing user paths.
    pub fn install(&self, path: &mut crate::CodePath) {
        self.append_code_paths(path);
        self.register_archives(path);
    }

    /// Append each application's virtual ebin without registering bytes yet.
    ///
    /// Composition roots that finish assembling path precedence before
    /// installing archive handles can use this half of [`Self::install`].
    pub fn append_code_paths(&self, path: &mut crate::CodePath) {
        for application in self.applications.iter() {
            path.add_pathz(application.ebin_dir());
        }
    }

    /// Register the immutable archives without changing path order.
    pub fn register_archives(&self, path: &mut crate::CodePath) {
        for application in self.applications.iter() {
            path.add_embedded_archive(application.archive.clone());
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use super::*;

    const APP: &[u8] = br#"{application, probe,
        [{description, "probe"},
         {vsn, "1.0.0"},
         {modules, [probe]},
         {applications, [kernel, stdlib]}]}."#;

    fn indexed_zip(
        indexed: &[(&str, &[u8])],
        actual: &[(&str, &[u8])],
        name: &str,
        version: &str,
    ) -> Vec<u8> {
        let mut indexed = indexed.to_vec();
        indexed.sort_by_key(|(path, _)| *path);
        let mut index = format!("{APPLICATION_INDEX_HEADER}\nname={name}\nversion={version}\n");
        for (path, bytes) in indexed {
            index.push_str(&format!(
                "file={path}\t{}\t{:o}\t{}\n",
                bytes.len(),
                APPLICATION_FILE_MODE,
                sha256_hex(bytes)
            ));
        }
        zip_with_index(index.as_bytes(), actual)
    }

    fn zip_with_index(index: &[u8], actual: &[(&str, &[u8])]) -> Vec<u8> {
        let mut output = Vec::new();
        {
            let mut zip = zip::ZipWriter::new(Cursor::new(&mut output));
            let options = zip::write::FileOptions::default()
                .compression_method(zip::CompressionMethod::Deflated)
                .last_modified_time(zip::DateTime::default())
                .unix_permissions(APPLICATION_FILE_MODE);
            zip.start_file(".dreamvm/index", options).unwrap();
            zip.write_all(index).unwrap();
            for (path, bytes) in actual {
                zip.start_file(*path, options).unwrap();
                zip.write_all(bytes).unwrap();
            }
            zip.finish().unwrap();
        }
        output
    }

    #[test]
    fn validated_application_installs_one_virtual_ebin() {
        let entries = [
            ("ebin/probe.app", APP),
            ("ebin/probe.beam", b"FOR1fake" as &[u8]),
            ("priv/message.txt", b"hello" as &[u8]),
        ];
        let application = EmbeddedApplication::from_zip_bytes(
            "probe",
            "1.0.0",
            indexed_zip(&entries, &entries, "probe", "1.0.0"),
        )
        .unwrap();
        let bundle = ApplicationBundle::new([application.clone()]).unwrap();
        let mut path = crate::CodePath::from_dirs(["/operator".into()]);
        bundle.install(&mut path);

        assert_eq!(application.root(), "/__dream_embedded_app__/probe-1.0.0");
        assert_eq!(
            path.get_path(),
            &[
                std::path::PathBuf::from("/operator"),
                std::path::PathBuf::from("/__dream_embedded_app__/probe-1.0.0/ebin"),
            ]
        );
        assert_eq!(
            path.embedded_read_file(Path::new(
                "/__dream_embedded_app__/probe-1.0.0/priv/message.txt"
            )),
            Some(b"hello".to_vec())
        );
    }

    #[test]
    fn distinct_application_identities_keep_separate_archives() {
        fn application(name: &str, version: &str, message: &[u8]) -> EmbeddedApplication {
            let app_path = format!("ebin/{name}.app");
            let app = format!("{{application, '{name}', [{{vsn, \"{version}\"}}]}}.");
            let entries = [
                (app_path.as_str(), app.as_bytes()),
                ("priv/message.txt", message),
            ];
            EmbeddedApplication::from_zip_bytes(
                name,
                version,
                indexed_zip(&entries, &entries, name, version),
            )
            .unwrap()
        }

        let first = application("probe-tools", "1.0", b"first");
        let second = application("probe", "tools-1.0", b"second");
        let hyphenated = application("my-app", "1.0.0", b"hyphenated");
        let mut path = crate::CodePath::new();
        ApplicationBundle::new([first.clone(), second.clone(), hyphenated.clone()])
            .unwrap()
            .install(&mut path);
        // The generated entries precede the ordinary entry, so a lookup must
        // actively skip a generated root whose identity it does not match.
        path.add_pathz("/opt/my+app-9.9/ebin");
        assert_eq!(
            path.get_path(),
            &[
                first.ebin_dir(),
                second.ebin_dir(),
                hyphenated.ebin_dir(),
                "/opt/my+app-9.9/ebin".into(),
            ]
        );
        // Applications are looked up by the name before the first hyphen.
        assert!(
            path.priv_dir("probe")
                .is_some_and(|dir| dir.starts_with(second.root()))
        );
        // A hyphenated generated application is found by its full validated
        // identity through its registered synthetic root.
        assert!(
            path.priv_dir("my-app")
                .is_some_and(|dir| dir.starts_with(hyphenated.root()))
        );
        // The encoded `+` spelling of that root is not an alias: the `my+app`
        // lookup skips the generated root that spells that way and reaches the
        // later ordinary entry genuinely named `my+app`.
        assert!(
            path.priv_dir("my+app")
                .is_some_and(|dir| dir.starts_with("/opt/my+app-9.9"))
        );

        let first_file = Path::new(first.root()).join("priv/message.txt");
        let second_file = Path::new(second.root()).join("priv/message.txt");
        assert_eq!(
            path.embedded_read_file(&first_file),
            Some(b"first".to_vec())
        );
        assert_eq!(
            path.embedded_read_file(&second_file),
            Some(b"second".to_vec())
        );

        ApplicationBundle::new([application("probe-tools", "1.0", b"replacement")])
            .unwrap()
            .install(&mut path);
        assert_eq!(
            path.embedded_read_file(&first_file),
            Some(b"replacement".to_vec())
        );
        assert_eq!(
            path.embedded_read_file(&second_file),
            Some(b"second".to_vec())
        );
    }

    #[test]
    fn rejects_tampered_payload_digest() {
        let indexed = [("ebin/probe.app", APP), ("priv/payload", b"hello")];
        let actual = [("ebin/probe.app", APP), ("priv/payload", b"world")];
        let error = EmbeddedApplication::from_zip_bytes(
            "probe",
            "1.0.0",
            indexed_zip(&indexed, &actual, "probe", "1.0.0"),
        )
        .unwrap_err();
        assert_eq!(
            error,
            ApplicationBundleError::PayloadMismatch {
                path: "priv/payload".into(),
                reason: "SHA-256 digest differs".into(),
            }
        );
    }

    #[test]
    fn rejects_app_resource_identity_mismatch() {
        let wrong = br#"{application, other, [{vsn, "1.0.0"}]} ."#;
        let entries = [("ebin/probe.app", wrong as &[u8])];
        let error = EmbeddedApplication::from_zip_bytes(
            "probe",
            "1.0.0",
            indexed_zip(&entries, &entries, "probe", "1.0.0"),
        )
        .unwrap_err();
        assert!(matches!(error, ApplicationBundleError::IdentityMismatch(_)));
    }

    #[test]
    fn rejects_path_traversal_before_install() {
        let index = format!("{APPLICATION_INDEX_HEADER}\nname=probe\nversion=1.0.0\n");
        let archive = zip_with_index(index.as_bytes(), &[("../escape", b"bad")]);
        assert!(matches!(
            EmbeddedApplication::from_zip_bytes("probe", "1.0.0", archive),
            Err(ApplicationBundleError::InvalidPath(_))
        ));
    }

    #[test]
    fn rejects_payloads_outside_ebin_and_priv() {
        let entries = [
            ("ebin/probe.app", APP),
            ("src/probe.erl", b"-module(probe)." as &[u8]),
        ];
        let error = EmbeddedApplication::from_zip_bytes(
            "probe",
            "1.0.0",
            indexed_zip(&entries, &entries, "probe", "1.0.0"),
        )
        .unwrap_err();

        assert_eq!(
            error,
            ApplicationBundleError::UnsupportedPath("src/probe.erl".to_owned())
        );
    }

    #[test]
    fn rejects_an_application_resource_for_another_identity() {
        let entries = [("ebin/other.app", APP), ("ebin/probe.app", APP)];
        let error = EmbeddedApplication::from_zip_bytes(
            "probe",
            "1.0.0",
            indexed_zip(&entries, &entries, "probe", "1.0.0"),
        )
        .unwrap_err();

        assert_eq!(
            error,
            ApplicationBundleError::UnexpectedAppResource {
                path: "ebin/other.app".to_owned(),
                expected: "ebin/probe.app".to_owned(),
            }
        );
    }

    #[test]
    fn rejects_control_characters_in_payload_paths() {
        let index = format!("{APPLICATION_INDEX_HEADER}\nname=probe\nversion=1.0.0\n");
        let archive = zip_with_index(index.as_bytes(), &[("priv/bad\tname", b"bad")]);
        assert!(matches!(
            EmbeddedApplication::from_zip_bytes("probe", "1.0.0", archive),
            Err(ApplicationBundleError::InvalidPath(_))
        ));
    }

    #[test]
    fn rejects_duplicate_archive_destinations() {
        let index = format!("{APPLICATION_INDEX_HEADER}\nname=probe\nversion=1.0.0\n");
        let archive = zip_with_index(
            index.as_bytes(),
            &[("ebin/probe.app", APP), ("ebin/probe.app", APP)],
        );
        assert!(matches!(
            EmbeddedApplication::from_zip_bytes("probe", "1.0.0", archive),
            Err(ApplicationBundleError::DuplicatePath(_))
        ));
    }

    #[test]
    fn rejects_symlink_entries_before_install() {
        let link_target = b"message.txt";
        let indexed = [
            ("ebin/probe.app", APP),
            ("priv/link", link_target.as_slice()),
        ];
        let mut indexed = indexed.to_vec();
        indexed.sort_by_key(|(path, _)| *path);
        let mut index = format!("{APPLICATION_INDEX_HEADER}\nname=probe\nversion=1.0.0\n");
        for (path, bytes) in indexed {
            index.push_str(&format!(
                "file={path}\t{}\t{:o}\t{}\n",
                bytes.len(),
                APPLICATION_FILE_MODE,
                sha256_hex(bytes)
            ));
        }

        let mut output = Vec::new();
        {
            let mut zip = zip::ZipWriter::new(Cursor::new(&mut output));
            let options = zip::write::FileOptions::default()
                .last_modified_time(zip::DateTime::default())
                .unix_permissions(APPLICATION_FILE_MODE);
            zip.start_file(".dreamvm/index", options).unwrap();
            zip.write_all(index.as_bytes()).unwrap();
            zip.start_file("ebin/probe.app", options).unwrap();
            zip.write_all(APP).unwrap();
            zip.add_symlink("priv/link", "message.txt", options)
                .unwrap();
            zip.finish().unwrap();
        }

        let mut reader = zip::ZipArchive::new(Cursor::new(&output)).unwrap();
        let link = reader.by_name("priv/link").unwrap();
        assert_eq!(
            link.unix_mode().unwrap() & 0o170000,
            0o120000,
            "test archive entry must be a symlink"
        );
        drop(link);
        drop(reader);

        let error = EmbeddedApplication::from_zip_bytes("probe", "1.0.0", output).unwrap_err();
        assert!(
            matches!(error, ApplicationBundleError::InvalidArchive(ref reason)
                if reason.contains("priv/link") && reason.contains("not a regular file")),
            "unexpected error: {error}"
        );
    }

    #[test]
    fn rejects_oversized_app_resource_before_install() {
        let oversized = vec![b'x'; MAX_APP_RESOURCE_BYTES + 1];
        let entries = [("ebin/probe.app", oversized.as_slice())];

        let error = EmbeddedApplication::from_zip_bytes(
            "probe",
            "1.0.0",
            indexed_zip(&entries, &entries, "probe", "1.0.0"),
        )
        .unwrap_err();
        let ApplicationBundleError::InvalidAppResource(reason) = error else {
            panic!("unexpected error: {error}");
        };
        assert!(reason.contains("limit"), "{reason}");
        assert!(
            reason.contains(&MAX_APP_RESOURCE_BYTES.to_string()),
            "{reason}"
        );
    }

    #[test]
    fn rejects_app_resource_that_inflates_past_the_limit() {
        let oversized = vec![b'x'; MAX_APP_RESOURCE_BYTES + 1];
        let mut archive = zip_with_index(b"", &[("ebin/probe.app", &oversized)]);
        let central_header = archive
            .windows(4)
            .rposition(|bytes| bytes == b"PK\x01\x02")
            .unwrap();
        archive[central_header + 24..central_header + 28].copy_from_slice(&1_u32.to_le_bytes());
        assert_eq!(
            validate_application_archive("probe", "1.0.0", &archive),
            Err(ApplicationBundleError::InvalidAppResource(format!(
                "resource expands beyond the {MAX_APP_RESOURCE_BYTES} byte limit"
            )))
        );
    }

    #[test]
    fn rejects_noncanonical_index_order() {
        let index = format!(
            "{APPLICATION_INDEX_HEADER}\nname=probe\nversion=1.0.0\n\
             file=priv/z\t1\t644\t{}\n\
             file=ebin/probe.app\t{}\t644\t{}\n",
            sha256_hex(b"z"),
            APP.len(),
            sha256_hex(APP)
        );
        let archive = zip_with_index(
            index.as_bytes(),
            &[("priv/z", b"z"), ("ebin/probe.app", APP)],
        );
        assert!(matches!(
            EmbeddedApplication::from_zip_bytes("probe", "1.0.0", archive),
            Err(ApplicationBundleError::InvalidIndex(_))
        ));
    }

    #[test]
    fn rejects_index_with_more_rows_than_the_archive_can_hold() {
        let mut index = format!("{APPLICATION_INDEX_HEADER}\nname=probe\nversion=1.0.0\n");
        let digest = sha256_hex(b"");
        for i in 0..MAX_APPLICATION_FILES {
            use std::fmt::Write as _;
            writeln!(index, "file=priv/{i:05}\t0\t644\t{digest}").unwrap();
        }
        assert!(matches!(
            parse_index("probe", "1.0.0", &index),
            Err(ApplicationBundleError::InvalidIndex(reason)) if reason.contains("entry limit")
        ));
    }
}
