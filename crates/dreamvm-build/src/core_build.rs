//! Zero-legacy-spine `dreamvm-core-code`-backed BEAM application archive packer
//! and `.beam` validator.
//!
//! Validates compiled `.beam` files directly through
//! [`dreamvm_core_code::beam_loader::load_beam_module`] and `.app` manifests
//! through [`erly_release::app_resource::from_source_bytes`], emitting deterministic ZIP
//! archives (`Stored` by default, optional `Deflated`) with a canonical
//! `.dreamvm/index` manifest and SHA-256 entry digests without depending on
//! `dreamvm-code-server`.

#![forbid(unsafe_code)]

use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;
use std::io::{Cursor, Read, Write};
use std::path::{Component, Path, PathBuf};

use dreamvm_core_code::beam_loader::load_beam_module;
use dreamvm_core_code::{
    APPLICATION_FILE_MODE, APPLICATION_INDEX_HEADER, ApplicationBundleError,
    validate_application_archive, validate_application_identity,
};
use dreamvm_core_word::AtomTable;
use erly_release::app_resource::{Vsn, from_source_bytes as parse_app_resource};
use sha2::{Digest, Sha256};

/// Canonical header line for generated `.dreamvm/index` manifests.
pub const CORE_APPLICATION_INDEX_HEADER: &str = "DREAM_APPLICATION_BUNDLE_V1";

/// Canonical UNIX permissions applied to every entry in deterministic archives.
pub const CORE_APPLICATION_FILE_MODE: u32 = 0o644;

/// Maximum ZIP entries admitted in one core application archive (including `.dreamvm/index`).
pub const MAX_CORE_APPLICATION_FILES: usize = 16_384;

/// Maximum uncompressed bytes for one archive entry.
pub const MAX_CORE_APPLICATION_FILE_BYTES: u64 = 128 * 1024 * 1024;

/// Maximum aggregate uncompressed bytes across all entries in an archive.
pub const MAX_CORE_APPLICATION_TOTAL_BYTES: u64 = 512 * 1024 * 1024;

/// Maximum uncompressed bytes for `ebin/<name>.app`.
pub const MAX_CORE_APP_RESOURCE_BYTES: usize = 1024 * 1024;

/// Maximum byte length admitted when validating a single `.beam` payload.
pub const MAX_CORE_BEAM_BYTES: usize = 128 * 1024 * 1024;

/// Maximum length of an application name or version segment.
pub const MAX_CORE_IDENTITY_BYTES: usize = 255;

/// Maximum eager per-entry `Vec::with_capacity` reservation before streaming reads
/// confirm actual payload bytes (guards against lying ZIP local-file headers).
const MAX_INITIAL_ENTRY_ALLOC_BYTES: u64 = 64 * 1024;

/// 16-byte register-return pair (`(rax, rdx)`, `0` `sret` spills) for hot header probes.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CoreBuildProbePair {
    /// Declared IFF `FOR1` form size (uncompressed) or input byte length (gzip).
    pub lo: u64,
    /// Bit `0`: valid BEAM container magic (`1`), Bit `1`: gzip-compressed (`2`).
    pub hi: u64,
}

/// Zero-`sret`, zero-`panic_bounds_check` probe checking whether `bytes` begins
/// with a `FOR1...BEAM` IFF header or gzip `.beam` magic (`0x1F 0x8B`).
#[inline(never)]
pub fn core_build_beam_header_probe(bytes: &[u8]) -> CoreBuildProbePair {
    if let Some((&[b0, b1], _)) = bytes.split_first_chunk::<2>()
        && b0 == 0x1F
        && b1 == 0x8B
    {
        return CoreBuildProbePair {
            lo: bytes.len() as u64,
            hi: 0b11,
        };
    }
    let Some((hdr, _)) = bytes.split_first_chunk::<12>() else {
        return CoreBuildProbePair { lo: 0, hi: 0 };
    };
    let [m0, m1, m2, m3, s0, s1, s2, s3, t0, t1, t2, t3] = *hdr;
    if [m0, m1, m2, m3] != *b"FOR1" || [t0, t1, t2, t3] != *b"BEAM" {
        return CoreBuildProbePair { lo: 0, hi: 0 };
    }
    let declared = u32::from_be_bytes([s0, s1, s2, s3]) as u64;
    CoreBuildProbePair {
        lo: declared,
        hi: 0b01,
    }
}

/// Compression mode for [`pack_core_archive_with_compression`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CoreArchiveCompression {
    /// Uncompressed deterministic ZIP (`Stored`), optimal for boot latency.
    #[default]
    Stored,
    /// Deterministic `Deflate` compression.
    Deflated,
}

impl CoreArchiveCompression {
    const fn to_zip_method(self) -> zip::CompressionMethod {
        match self {
            Self::Stored => zip::CompressionMethod::Stored,
            Self::Deflated => zip::CompressionMethod::Deflated,
        }
    }
}

/// Metadata extracted from a validated `.beam` payload via `dreamvm-core-code`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CoreBeamValidation {
    /// Decoded Erlang module atom name.
    pub module_name: String,
    /// OTP `beam_lib:md5/1` digest carried by the module.
    pub md5: [u8; 16],
    /// SHA-256 digest of the input `.beam` bytes.
    pub sha256: [u8; 32],
    /// Number of lowered `Insn` words in the `CodeModule`.
    pub insn_count: usize,
    /// Number of exported functions in the `CodeModule`.
    pub export_count: usize,
    /// Number of function descriptors in the `CodeModule`.
    pub function_count: usize,
    /// Whether the module defines an `-on_load` entrypoint.
    pub has_on_load: bool,
}

/// Summary of one validated entry inside a packed core archive.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CoreArchiveEntryInfo {
    /// Normalized archive-relative path (`ebin/...` or `priv/...`).
    pub path: String,
    /// Uncompressed byte length.
    pub size: u64,
    /// Normalized UNIX permissions (`0o644`).
    pub mode: u32,
    /// Lowercase hex SHA-256 of the uncompressed payload.
    pub sha256_hex: String,
    /// Validated `.beam` summary when `path` is an `ebin/*.beam` module.
    pub beam: Option<CoreBeamValidation>,
}

/// Validated manifest summary returned by [`inspect_core_archive`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CoreApplicationManifest {
    /// Application atom name.
    pub name: String,
    /// Application literal version.
    pub version: String,
    /// SHA-256 digest of the entire serialized archive bytes.
    pub archive_sha256: [u8; 32],
    /// Ordered entries recorded in `.dreamvm/index`.
    pub entries: Vec<CoreArchiveEntryInfo>,
}

/// Failure modes for [`pack_core_archive`], [`validate_core_beam_bytes`], and
/// [`validate_core_archive`].
#[derive(Debug, thiserror::Error)]
pub enum CorePackError {
    /// A source path could not be inspected or read.
    #[error("cannot read application input {path}: {source}")]
    Read {
        /// Path being read.
        path: PathBuf,
        /// Filesystem failure.
        #[source]
        source: std::io::Error,
    },
    /// The input contains a symlink or another unsupported filesystem object.
    #[error("application input must be a regular file or directory: {0}")]
    UnsupportedFileType(PathBuf),
    /// The input contains target-specific content that an immutable archive cannot run.
    #[error("cannot package {kind} {path}; embedded files cannot be executed by the target host")]
    UnsupportedAsset {
        /// Path to the unsupported input.
        path: PathBuf,
        /// Kind of target-specific asset found.
        kind: &'static str,
    },
    /// Application name or version is unsafe or malformed.
    #[error("invalid embedded application identity {name:?} version {version:?}")]
    InvalidIdentity {
        /// Application name.
        name: String,
        /// Application version.
        version: String,
    },
    /// A payload limit, path invariant, or tree invariant was violated.
    #[error("invalid application input: {0}")]
    InvalidInput(String),
    /// A `.beam` file failed `dreamvm-core-code` validation or module-name matching.
    #[error("invalid BEAM payload {path:?}: {reason}")]
    InvalidBeam {
        /// Archive path or label.
        path: String,
        /// Diagnostic detail.
        reason: String,
    },
    /// The `.app` resource is malformed or oversized.
    #[error("invalid embedded application resource: {0}")]
    InvalidAppResource(String),
    /// Manifest, index, and `.app` identity disagree.
    #[error("embedded application identity mismatch: {0}")]
    IdentityMismatch(String),
    /// The ZIP container is malformed or violates bounds.
    #[error("invalid embedded application archive: {0}")]
    InvalidArchive(String),
    /// An archive entry path is unsafe or non-canonical.
    #[error("invalid embedded application path {0:?}")]
    InvalidPath(String),
    /// Duplicate archive path encountered.
    #[error("duplicate embedded application path {0:?}")]
    DuplicatePath(String),
    /// Path sits outside `ebin/` and `priv/`.
    #[error("unsupported embedded application path {0:?}; payloads must be below ebin/ or priv/")]
    UnsupportedPath(String),
    /// Another `ebin/*.app` resource was found.
    #[error("unexpected application resource {path:?}; expected only {expected:?}")]
    UnexpectedAppResource {
        /// Unexpected `.app` path.
        path: String,
        /// Expected `.app` path.
        expected: String,
    },
    /// Archive does not contain `.dreamvm/index`.
    #[error("embedded application archive has no .dreamvm/index")]
    MissingIndex,
    /// Generated `.dreamvm/index` is malformed or non-canonical.
    #[error("invalid embedded application index: {0}")]
    InvalidIndex(String),
    /// An indexed payload is absent, unexpected, or fails size/mode/digest checks.
    #[error("embedded application payload mismatch for {path:?}: {reason}")]
    PayloadMismatch {
        /// Normalized relative path.
        path: String,
        /// Mismatch description.
        reason: String,
    },
    /// ZIP encoding failed.
    #[error("cannot encode application archive: {0}")]
    Encode(#[from] zip::result::ZipError),
    /// Writing archive bytes failed.
    #[error("cannot write application archive: {0}")]
    Write(#[source] std::io::Error),
}

/// Validates a raw (or gzip-compressed) `.beam` payload using
/// [`dreamvm_core_code::beam_loader::load_beam_module`].
///
/// # Errors
///
/// Returns [`CorePackError::InvalidBeam`] when `bytes` is empty, exceeds
/// [`MAX_CORE_BEAM_BYTES`], or fails `dreamvm-core-code` parsing/lowering.
pub fn validate_core_beam_bytes(bytes: &[u8]) -> Result<CoreBeamValidation, CorePackError> {
    if bytes.is_empty() {
        return Err(CorePackError::InvalidBeam {
            path: "<beam>".to_owned(),
            reason: "BEAM payload is empty".to_owned(),
        });
    }
    if bytes.len() > MAX_CORE_BEAM_BYTES {
        return Err(CorePackError::InvalidBeam {
            path: "<beam>".to_owned(),
            reason: format!(
                "BEAM payload is {} bytes; limit is {MAX_CORE_BEAM_BYTES} bytes",
                bytes.len()
            ),
        });
    }
    let probe = core_build_beam_header_probe(bytes);
    if (probe.hi & 1) == 0 {
        return Err(CorePackError::InvalidBeam {
            path: "<beam>".to_owned(),
            reason: "missing FOR1...BEAM or gzip BEAM header".to_owned(),
        });
    }
    let atoms = AtomTable::with_bootstrap();
    let module = load_beam_module(bytes, &atoms).map_err(|err| CorePackError::InvalidBeam {
        path: "<beam>".to_owned(),
        reason: format!("{err:?}"),
    })?;
    let module_name =
        atoms
            .resolve(module.name_atom)
            .ok_or_else(|| CorePackError::InvalidBeam {
                path: "<beam>".to_owned(),
                reason: "decoded module atom could not be resolved".to_owned(),
            })?;
    let sha256: [u8; 32] = Sha256::digest(bytes).into();
    Ok(CoreBeamValidation {
        module_name,
        md5: module.md5,
        sha256,
        insn_count: module.insns.len(),
        export_count: module.exports.len(),
        function_count: module.functions.len(),
        has_on_load: module.on_load_entry_pc.is_some(),
    })
}

/// Validates an application identity (`name` and `version`) for virtual path and
/// `.dreamvm/index` safety.
///
/// # Errors
///
/// Returns [`CorePackError::InvalidIdentity`] when either value is empty, `.`
/// or `..`, exceeds [`MAX_CORE_IDENTITY_BYTES`], or contains characters outside
/// ASCII alphanumerics, `.`, `-`, and `_`.
pub fn validate_core_application_identity(name: &str, version: &str) -> Result<(), CorePackError> {
    if !valid_identity_part(name) || !valid_identity_part(version) {
        return Err(CorePackError::InvalidIdentity {
            name: name.to_owned(),
            version: version.to_owned(),
        });
    }
    Ok(())
}

/// Packages one compiled OTP application directory into DREAM's deterministic
/// `Stored` ZIP archive format, validating `.app` and every `.beam` module
/// directly through `dreamvm-core-code` without `dreamvm-code-server`.
///
/// # Errors
///
/// Returns [`CorePackError`] on invalid identity, missing or malformed `.app`,
/// invalid `.beam` bytecode, symlinks or native/executable assets, limit
/// violations, or archive validation failure.
pub fn pack_core_archive(
    name: impl AsRef<str>,
    version: impl AsRef<str>,
    root: impl AsRef<Path>,
) -> Result<Vec<u8>, CorePackError> {
    pack_core_archive_with_compression(name, version, root, CoreArchiveCompression::Stored)
}

/// Packages one compiled OTP application directory using the requested
/// deterministic compression mode (`Stored` or `Deflated`).
///
/// # Errors
///
/// Returns [`CorePackError`] on any input, BEAM validation, limit, or ZIP
/// encoding failure.
pub fn pack_core_archive_with_compression(
    name: impl AsRef<str>,
    version: impl AsRef<str>,
    root: impl AsRef<Path>,
    compression: CoreArchiveCompression,
) -> Result<Vec<u8>, CorePackError> {
    let name = name.as_ref();
    let version = version.as_ref();
    let root = root.as_ref();
    validate_core_application_identity(name, version)?;

    let mut files = HashMap::<String, Vec<u8>>::new();
    let mut total_bytes = 0_u64;
    let app_resource_path = format!("ebin/{name}.app");

    require_directory(root, "application root")?;
    let ebin = root.join("ebin");
    require_directory(&ebin, "application ebin")?;
    collect_application_tree(
        root,
        &ebin,
        &app_resource_path,
        false,
        &mut files,
        &mut total_bytes,
    )?;

    let priv_dir = root.join("priv");
    if optional_directory(&priv_dir)? {
        collect_application_tree(
            root,
            &priv_dir,
            &app_resource_path,
            true,
            &mut files,
            &mut total_bytes,
        )?;
    }

    let app_bytes = files.get(&app_resource_path).ok_or_else(|| {
        CorePackError::InvalidInput(format!(
            "required application resource {app_resource_path:?} was not found below {}",
            root.display()
        ))
    })?;
    validate_app_resource_bytes(name, version, app_bytes)?;

    let mut sorted_files: Vec<(String, Vec<u8>)> = files.into_iter().collect();
    shell_sort_by(&mut sorted_files, |a, b| a.0.cmp(&b.0));

    let mut seen_modules = HashMap::<String, String>::new();
    let mut beam_digests = HashMap::<String, String>::new();
    for (path, bytes) in &sorted_files {
        if is_beam_path(path) {
            let validation = validate_beam_for_archive_path(path, bytes)?;
            beam_digests.insert(path.clone(), hex_digest(&validation.sha256));
            if let Some(existing_path) =
                seen_modules.insert(validation.module_name.clone(), path.clone())
            {
                return Err(CorePackError::InvalidBeam {
                    path: path.clone(),
                    reason: format!(
                        "duplicate BEAM module {:?} (already defined at {existing_path:?})",
                        validation.module_name
                    ),
                });
            }
        }
    }

    let mut index = format!("{CORE_APPLICATION_INDEX_HEADER}\nname={name}\nversion={version}\n");
    for (path, bytes) in &sorted_files {
        // Reuse the digest computed by BEAM validation for the same immutable buffer.
        let digest = if let Some(digest) = beam_digests.get(path) {
            digest.clone()
        } else {
            sha256_hex(bytes)
        };
        writeln!(
            index,
            "file={path}\t{}\t{CORE_APPLICATION_FILE_MODE:o}\t{digest}",
            bytes.len(),
        )
        .expect("writing to a String is infallible");
    }
    let index_bytes = index.into_bytes();
    enforce_file_size(".dreamvm/index", index_bytes.len() as u64)?;
    total_bytes = total_bytes
        .checked_add(index_bytes.len() as u64)
        .ok_or_else(|| {
            CorePackError::InvalidInput("application payload aggregate size overflow".to_owned())
        })?;
    if total_bytes > MAX_CORE_APPLICATION_TOTAL_BYTES {
        return Err(CorePackError::InvalidInput(format!(
            "application payload is {total_bytes} uncompressed bytes; limit is {MAX_CORE_APPLICATION_TOTAL_BYTES} bytes"
        )));
    }
    // Every payload path lives under `ebin/` or `priv/`, so `.dreamvm/index` sorts strictly
    // first and inserting at the front preserves the canonical order without a re-sort.
    sorted_files.insert(0, (".dreamvm/index".to_owned(), index_bytes));
    debug_assert!(sorted_files.windows(2).all(|pair| pair[0].0 < pair[1].0));

    let mut output = Vec::new();
    {
        let mut archive = zip::ZipWriter::new(Cursor::new(&mut output));
        let options = zip::write::FileOptions::default()
            .compression_method(compression.to_zip_method())
            .last_modified_time(zip::DateTime::default())
            .unix_permissions(CORE_APPLICATION_FILE_MODE);
        for (path, bytes) in sorted_files {
            archive.start_file(path, options)?;
            archive.write_all(&bytes).map_err(CorePackError::Write)?;
        }
        archive.finish()?;
    }

    validate_core_archive(name, version, &output)?;
    Ok(output)
}

/// Failure while packaging an OTP application directory with [`pack_application`].
#[derive(Debug, thiserror::Error)]
pub enum PackApplicationError {
    /// A source path could not be inspected or read.
    #[error("cannot read application input {path}: {source}")]
    Read {
        /// Path being read.
        path: PathBuf,
        /// Filesystem failure.
        #[source]
        source: std::io::Error,
    },
    /// The input contains a symlink or another unsupported filesystem object.
    #[error("application input must be a regular file or directory: {0}")]
    UnsupportedFileType(PathBuf),
    /// The input contains target-specific content that an archive cannot run.
    #[error("cannot package {kind} {path}; embedded files cannot be executed by the target host")]
    UnsupportedAsset {
        /// Path to the unsupported input.
        path: PathBuf,
        /// Kind of target-specific asset found.
        kind: &'static str,
    },
    /// A payload limit or path invariant was violated.
    #[error("invalid application input: {0}")]
    InvalidInput(String),
    /// ZIP encoding failed.
    #[error("cannot encode application archive: {0}")]
    Encode(#[from] zip::result::ZipError),
    /// Writing an archive entry failed.
    #[error("cannot write application archive: {0}")]
    Write(#[source] std::io::Error),
    /// The identity or completed archive failed canonical validation.
    #[error("application archive is not valid: {0}")]
    Validate(#[source] ApplicationBundleError),
}

impl From<CorePackError> for PackApplicationError {
    fn from(error: CorePackError) -> Self {
        match error {
            CorePackError::Read { path, source } => Self::Read { path, source },
            CorePackError::UnsupportedFileType(path) => Self::UnsupportedFileType(path),
            CorePackError::UnsupportedAsset { path, kind } => Self::UnsupportedAsset { path, kind },
            CorePackError::UnexpectedAppResource { path, expected } => Self::InvalidInput(format!(
                "unexpected application resource {path:?}; this archive must contain only {expected:?}"
            )),
            CorePackError::DuplicatePath(path) => {
                Self::InvalidInput(format!("duplicate application path {path:?}"))
            }
            CorePackError::Encode(err) => Self::Encode(err),
            CorePackError::Write(err) => Self::Write(err),
            other => Self::InvalidInput(other.to_string()),
        }
    }
}

/// Package one built OTP application into DREAM's deterministic `Deflated` archive format.
///
/// `root` is one application directory containing `ebin/<name>.app` and optional `priv/`.
/// Files under `ebin` and `priv` are included recursively; sibling directories such as
/// `src` and `include` are omitted. The `.app` resource, generated `.dreamvm/index`,
/// paths, sizes, and declared identity are checked with [`validate_application_archive`].
///
/// # Errors
///
/// Returns [`PackApplicationError`] when an input cannot be read, contains a symlink,
/// target-specific native or executable asset, or unsupported file type; exceeds payload
/// limits; cannot be encoded; or does not match `name` and `version` in its `.app` resource.
pub fn pack_application(
    name: impl AsRef<str>,
    version: impl AsRef<str>,
    root: impl AsRef<Path>,
) -> Result<Vec<u8>, PackApplicationError> {
    let name = name.as_ref();
    let version = version.as_ref();
    let root = root.as_ref();
    validate_application_identity(name, version).map_err(PackApplicationError::Validate)?;

    let mut files = HashMap::<String, Vec<u8>>::new();
    let mut total_bytes = 0_u64;
    let app_resource_path = format!("ebin/{name}.app");

    require_directory(root, "application root")?;
    let ebin = root.join("ebin");
    require_directory(&ebin, "application ebin")?;
    collect_application_tree(
        root,
        &ebin,
        &app_resource_path,
        false,
        &mut files,
        &mut total_bytes,
    )?;
    let priv_dir = root.join("priv");
    if optional_directory(&priv_dir)? {
        collect_application_tree(
            root,
            &priv_dir,
            &app_resource_path,
            true,
            &mut files,
            &mut total_bytes,
        )?;
    }
    if !files.contains_key(&app_resource_path) {
        return Err(PackApplicationError::InvalidInput(format!(
            "required application resource {app_resource_path:?} was not found below {}",
            root.display()
        )));
    }

    let mut sorted_files: Vec<(String, Vec<u8>)> = files.into_iter().collect();
    shell_sort_by(&mut sorted_files, |a, b| a.0.cmp(&b.0));

    let mut index = format!("{APPLICATION_INDEX_HEADER}\nname={name}\nversion={version}\n");
    for (path, bytes) in &sorted_files {
        writeln!(
            index,
            "file={path}\t{}\t{APPLICATION_FILE_MODE:o}\t{}",
            bytes.len(),
            sha256_hex(bytes)
        )
        .expect("writing to a String is infallible");
    }
    let index = index.into_bytes();
    enforce_file_size(".dreamvm/index", index.len() as u64)?;
    total_bytes = total_bytes.checked_add(index.len() as u64).ok_or_else(|| {
        PackApplicationError::InvalidInput("application payload aggregate size overflow".to_owned())
    })?;
    if total_bytes > MAX_CORE_APPLICATION_TOTAL_BYTES {
        return Err(PackApplicationError::InvalidInput(format!(
            "application payload is {total_bytes} uncompressed bytes; limit is {MAX_CORE_APPLICATION_TOTAL_BYTES} bytes"
        )));
    }
    // Every payload path lives under `ebin/` or `priv/`, so `.dreamvm/index` sorts strictly
    // first and inserting at the front preserves the canonical order without a re-sort.
    sorted_files.insert(0, (".dreamvm/index".to_owned(), index));
    debug_assert!(sorted_files.windows(2).all(|pair| pair[0].0 < pair[1].0));

    let mut output = Vec::new();
    {
        let mut archive = zip::ZipWriter::new(Cursor::new(&mut output));
        let options = zip::write::FileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated)
            .last_modified_time(zip::DateTime::default())
            .unix_permissions(APPLICATION_FILE_MODE);
        for (path, bytes) in sorted_files {
            archive.start_file(path, options)?;
            archive
                .write_all(&bytes)
                .map_err(PackApplicationError::Write)?;
        }
        archive.finish()?;
    }

    validate_application_archive(name, version, &output).map_err(PackApplicationError::Validate)?;
    Ok(output)
}

/// Validates an assembled core application archive without retaining its payload
/// bytes, checking ZIP structure, `.dreamvm/index`, SHA-256 entry digests, `.app`
/// identity, and every `ebin/*.beam` payload via `dreamvm-core-code`.
///
/// # Errors
///
/// Returns [`CorePackError`] on any structural, digest, `.app`, or `.beam`
/// validation failure.
pub fn validate_core_archive(name: &str, version: &str, bytes: &[u8]) -> Result<(), CorePackError> {
    let _ = inspect_core_archive(name, version, bytes)?;
    Ok(())
}

/// Validates and returns the [`CoreApplicationManifest`] for an assembled core
/// application archive.
///
/// # Errors
///
/// Returns [`CorePackError`] on any structural, digest, `.app`, or `.beam`
/// validation failure.
pub fn inspect_core_archive(
    expected_name: &str,
    expected_version: &str,
    bytes: &[u8],
) -> Result<CoreApplicationManifest, CorePackError> {
    validate_core_application_identity(expected_name, expected_version)?;
    let archive_sha256: [u8; 32] = Sha256::digest(bytes).into();
    let mut zip = zip::ZipArchive::new(Cursor::new(bytes))
        .map_err(|err| CorePackError::InvalidArchive(err.to_string()))?;
    if zip.len() > MAX_CORE_APPLICATION_FILES {
        return Err(CorePackError::InvalidArchive(format!(
            "{} entries exceeds the {MAX_CORE_APPLICATION_FILES} entry limit",
            zip.len()
        )));
    }

    let mut files = HashMap::<String, ArchiveFileEntry>::new();
    let mut seen_modules = HashMap::<String, String>::new();
    let mut ordered_paths = Vec::<String>::with_capacity(zip.len().min(MAX_CORE_APPLICATION_FILES));
    let mut prior_zip_path: Option<String> = None;
    let mut declared_total_bytes = 0_u64;
    let mut inflated_total_bytes = 0_u64;
    let app_path = format!("ebin/{expected_name}.app");
    let mut index_file: Option<(Vec<u8>, u32)> = None;
    let mut app_resource: Option<Vec<u8>> = None;

    for position in 0..zip.len() {
        let mut entry = zip
            .by_index(position)
            .map_err(|err| CorePackError::InvalidArchive(err.to_string()))?;
        let path = entry.name().to_owned();
        validate_relative_path(&path)?;
        validate_application_payload_path(expected_name, &path)?;
        if let Some(ref prior) = prior_zip_path {
            if prior.as_str() == path.as_str() {
                return Err(CorePackError::DuplicatePath(path));
            }
            if prior.as_str() > path.as_str() {
                return Err(CorePackError::InvalidArchive(format!(
                    "archive entries are not strictly sorted: {path:?} follows {prior:?}"
                )));
            }
        }
        prior_zip_path = Some(path.clone());
        ordered_paths.push(path.clone());
        let unix_mode = entry.unix_mode().unwrap_or(0);
        if unix_mode & 0o170000 != 0o100000 {
            return Err(CorePackError::InvalidArchive(format!(
                "entry {path:?} is not a regular file"
            )));
        }
        let declared_size = entry.size();
        if declared_size > MAX_CORE_APPLICATION_FILE_BYTES {
            return Err(CorePackError::InvalidArchive(format!(
                "entry {path:?} exceeds the {MAX_CORE_APPLICATION_FILE_BYTES} byte limit"
            )));
        }
        if path == app_path && declared_size > MAX_CORE_APP_RESOURCE_BYTES as u64 {
            return Err(CorePackError::InvalidAppResource(format!(
                "resource is {declared_size} bytes; limit is {MAX_CORE_APP_RESOURCE_BYTES} bytes"
            )));
        }
        declared_total_bytes = declared_total_bytes
            .checked_add(declared_size)
            .ok_or_else(|| CorePackError::InvalidArchive("total entry size overflow".to_owned()))?;
        if declared_total_bytes > MAX_CORE_APPLICATION_TOTAL_BYTES {
            return Err(CorePackError::InvalidArchive(format!(
                "payload exceeds the {MAX_CORE_APPLICATION_TOTAL_BYTES} byte limit"
            )));
        }
        let mode = unix_mode & 0o777;
        let read_limit = if path == app_path {
            MAX_CORE_APP_RESOURCE_BYTES as u64
        } else {
            MAX_CORE_APPLICATION_FILE_BYTES
        };
        let cap = declared_size
            .min(read_limit)
            .min(MAX_INITIAL_ENTRY_ALLOC_BYTES) as usize;
        let mut payload = Vec::with_capacity(cap);
        let mut scratch = [0u8; 8192];
        loop {
            let n = entry
                .read(&mut scratch)
                .map_err(|err| CorePackError::InvalidArchive(err.to_string()))?;
            if n == 0 {
                break;
            }
            let Some(chunk) = scratch.get(..n) else {
                break;
            };
            let next_len = payload.len() as u64 + n as u64;
            if next_len > read_limit {
                if path == app_path {
                    return Err(CorePackError::InvalidAppResource(format!(
                        "resource expands beyond the {MAX_CORE_APP_RESOURCE_BYTES} byte limit"
                    )));
                }
                return Err(CorePackError::InvalidArchive(format!(
                    "entry {path:?} expands beyond the file-size limit"
                )));
            }
            payload.extend_from_slice(chunk);
        }
        inflated_total_bytes = inflated_total_bytes
            .checked_add(payload.len() as u64)
            .ok_or_else(|| {
                CorePackError::InvalidArchive("inflated payload size overflow".to_owned())
            })?;
        if inflated_total_bytes > MAX_CORE_APPLICATION_TOTAL_BYTES {
            return Err(CorePackError::InvalidArchive(format!(
                "inflated payload exceeds the {MAX_CORE_APPLICATION_TOTAL_BYTES} byte limit"
            )));
        }
        let digest = sha256_hex(&payload);
        let entry_size = payload.len() as u64;
        if entry_size != declared_size {
            return Err(CorePackError::InvalidArchive(format!(
                "entry {path:?} declared size {declared_size} != actual size {entry_size}"
            )));
        }
        let beam_validation = if path == ".dreamvm/index" {
            index_file = Some((payload, mode));
            None
        } else if path == app_path {
            app_resource = Some(payload);
            None
        } else if is_beam_path(&path) {
            let validation = validate_beam_for_archive_path(&path, &payload)?;
            if let Some(existing_path) =
                seen_modules.insert(validation.module_name.clone(), path.clone())
            {
                return Err(CorePackError::InvalidBeam {
                    path,
                    reason: format!(
                        "duplicate BEAM module {:?} (already defined at {existing_path:?})",
                        validation.module_name
                    ),
                });
            }
            Some(validation)
        } else {
            None
        };

        if files
            .insert(
                path.clone(),
                ArchiveFileEntry {
                    size: entry_size,
                    mode,
                    sha256: digest,
                    beam: beam_validation,
                },
            )
            .is_some()
        {
            return Err(CorePackError::DuplicatePath(path));
        }
    }

    let (index_bytes, index_mode) = index_file.ok_or(CorePackError::MissingIndex)?;
    files.remove(".dreamvm/index");
    if index_mode != CORE_APPLICATION_FILE_MODE {
        return Err(CorePackError::InvalidIndex(format!(
            ".dreamvm/index mode {:o} is not the required {:o}",
            index_mode, CORE_APPLICATION_FILE_MODE
        )));
    }
    let index_str = std::str::from_utf8(&index_bytes)
        .map_err(|err| CorePackError::InvalidIndex(err.to_string()))?;
    let indexed = parse_index(expected_name, expected_version, index_str)?;

    let mut app_resource_matched = false;
    let mut entries = Vec::with_capacity(indexed.len().min(MAX_CORE_APPLICATION_FILES));
    for (path, expected) in &indexed {
        let actual = files
            .remove(path)
            .ok_or_else(|| CorePackError::PayloadMismatch {
                path: path.clone(),
                reason: "indexed file is absent".to_owned(),
            })?;
        if actual.size != expected.size {
            return Err(CorePackError::PayloadMismatch {
                path: path.clone(),
                reason: format!("size {} != {}", actual.size, expected.size),
            });
        }
        if actual.mode != expected.mode {
            return Err(CorePackError::PayloadMismatch {
                path: path.clone(),
                reason: format!("mode {:o} != {:o}", actual.mode, expected.mode),
            });
        }
        if actual.sha256 != expected.sha256 {
            return Err(CorePackError::PayloadMismatch {
                path: path.clone(),
                reason: "SHA-256 digest differs".to_owned(),
            });
        }
        if path == &app_path {
            app_resource_matched = true;
        }
        entries.push(CoreArchiveEntryInfo {
            path: path.clone(),
            size: actual.size,
            mode: actual.mode,
            sha256_hex: actual.sha256,
            beam: actual.beam,
        });
    }
    for path in ordered_paths {
        if files.contains_key(&path) {
            return Err(CorePackError::PayloadMismatch {
                path,
                reason: "archive file is not indexed".to_owned(),
            });
        }
    }
    if !app_resource_matched {
        return Err(CorePackError::PayloadMismatch {
            path: app_path,
            reason: "required application resource is absent".to_owned(),
        });
    }
    let app = app_resource.ok_or_else(|| CorePackError::PayloadMismatch {
        path: app_path,
        reason: "required application resource is absent".to_owned(),
    })?;
    validate_app_resource_bytes(expected_name, expected_version, &app)?;

    Ok(CoreApplicationManifest {
        name: expected_name.to_owned(),
        version: expected_version.to_owned(),
        archive_sha256,
        entries,
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct IndexedFile {
    size: u64,
    mode: u32,
    sha256: String,
}

#[derive(Debug)]
struct ArchiveFileEntry {
    size: u64,
    mode: u32,
    sha256: String,
    beam: Option<CoreBeamValidation>,
}

fn validate_beam_for_archive_path(
    path: &str,
    bytes: &[u8],
) -> Result<CoreBeamValidation, CorePackError> {
    let validation = validate_core_beam_bytes(bytes).map_err(|err| match err {
        CorePackError::InvalidBeam { reason, .. } => CorePackError::InvalidBeam {
            path: path.to_owned(),
            reason,
        },
        other => other,
    })?;
    let expected_stem = Path::new(path)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or_default();
    if validation.module_name != expected_stem {
        return Err(CorePackError::InvalidBeam {
            path: path.to_owned(),
            reason: format!(
                "module name {:?} does not match filename stem {:?}",
                validation.module_name, expected_stem
            ),
        });
    }
    Ok(validation)
}

fn validate_app_resource_bytes(
    expected_name: &str,
    expected_version: &str,
    app: &[u8],
) -> Result<(), CorePackError> {
    if app.len() > MAX_CORE_APP_RESOURCE_BYTES {
        return Err(CorePackError::InvalidAppResource(format!(
            "resource exceeds the {MAX_CORE_APP_RESOURCE_BYTES} byte limit"
        )));
    }
    let resource = parse_app_resource(app)
        .map_err(|err| CorePackError::InvalidAppResource(err.to_string()))?;
    if resource.name.as_str() != expected_name {
        return Err(CorePackError::IdentityMismatch(format!(
            "manifest/index name {expected_name:?}, .app name {:?}",
            resource.name.as_str()
        )));
    }
    match resource.vsn {
        Some(Vsn::Literal(ref actual)) if actual == expected_version => Ok(()),
        Some(Vsn::Literal(actual)) => Err(CorePackError::IdentityMismatch(format!(
            "manifest/index version {expected_version:?}, .app version {actual:?}"
        ))),
        _ => Err(CorePackError::IdentityMismatch(
            ".app must contain a literal version".to_owned(),
        )),
    }
}

fn parse_index(
    expected_name: &str,
    expected_version: &str,
    index: &str,
) -> Result<Vec<(String, IndexedFile)>, CorePackError> {
    if !index.ends_with('\n') {
        return Err(CorePackError::InvalidIndex(
            "index must end with a newline".to_owned(),
        ));
    }
    let mut lines = index.lines();
    if lines.next() != Some(CORE_APPLICATION_INDEX_HEADER) {
        return Err(CorePackError::InvalidIndex("unsupported header".to_owned()));
    }
    let expected_name_line = format!("name={expected_name}");
    let expected_version_line = format!("version={expected_version}");
    if lines.next() != Some(expected_name_line.as_str())
        || lines.next() != Some(expected_version_line.as_str())
    {
        return Err(CorePackError::IdentityMismatch(
            "manifest and index name/version differ".to_owned(),
        ));
    }
    let mut indexed: Vec<(String, IndexedFile)> = Vec::new();
    for line in lines {
        let record = line
            .strip_prefix("file=")
            .ok_or_else(|| CorePackError::InvalidIndex(format!("unknown record {line:?}")))?;
        let mut fields = record.split('\t');
        let path = fields.next().unwrap_or_default();
        validate_relative_path(path)?;
        validate_application_payload_path(expected_name, path)?;
        let size = fields
            .next()
            .and_then(|value| value.parse::<u64>().ok())
            .ok_or_else(|| CorePackError::InvalidIndex(format!("bad size for {path}")))?;
        let mode = fields
            .next()
            .and_then(|value| u32::from_str_radix(value, 8).ok())
            .filter(|mode| *mode == CORE_APPLICATION_FILE_MODE)
            .ok_or_else(|| CorePackError::InvalidIndex(format!("bad mode for {path}")))?;
        let sha256 = fields.next().unwrap_or_default().to_owned();
        if fields.next().is_some()
            || sha256.len() != 64
            || !sha256
                .bytes()
                .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
        {
            return Err(CorePackError::InvalidIndex(format!(
                "bad digest for {path}"
            )));
        }
        if indexed
            .last()
            .is_some_and(|(prior, _)| prior.as_str() >= path)
        {
            return Err(CorePackError::InvalidIndex(
                "file records are not strictly sorted".to_owned(),
            ));
        }
        if indexed.len() >= MAX_CORE_APPLICATION_FILES {
            return Err(CorePackError::InvalidIndex(
                "too many file records".to_owned(),
            ));
        }
        indexed.push((path.to_owned(), IndexedFile { size, mode, sha256 }));
    }
    Ok(indexed)
}

fn is_beam_path(path: &str) -> bool {
    path.starts_with("ebin/") && Path::new(path).extension().is_some_and(|ext| ext == "beam")
}

fn shell_sort_by<T>(items: &mut [T], mut cmp: impl FnMut(&T, &T) -> core::cmp::Ordering) {
    let len = items.len();
    let mut gap = len / 2;
    while gap > 0 {
        let mut i = gap;
        while i < len {
            let mut j = i;
            while j >= gap {
                if let Some((head, tail)) = items.split_at_mut_checked(j)
                    && let (Some(left), Some(right)) = (head.get_mut(j - gap), tail.first_mut())
                    && cmp(left, right).is_gt()
                {
                    core::mem::swap(left, right);
                    j -= gap;
                } else {
                    break;
                }
            }
            i += 1;
        }
        gap /= 2;
    }
}

fn collect_application_tree(
    root: &Path,
    directory: &Path,
    app_resource_path: &str,
    reject_executables: bool,
    files: &mut HashMap<String, Vec<u8>>,
    total_bytes: &mut u64,
) -> Result<(), CorePackError> {
    if !path_is_dir(directory)? {
        return Ok(());
    }
    let mut entries = Vec::new();
    for entry in std::fs::read_dir(directory).map_err(|source| CorePackError::Read {
        path: directory.to_owned(),
        source,
    })? {
        let entry = entry.map_err(|source| CorePackError::Read {
            path: directory.to_owned(),
            source,
        })?;
        entries.push((entry.file_name(), entry));
    }
    shell_sort_by(&mut entries, |a, b| a.0.cmp(&b.0));

    for (_, entry) in entries {
        let path = entry.path();
        let file_type = entry.file_type().map_err(|source| CorePackError::Read {
            path: path.clone(),
            source,
        })?;
        let relative = archive_relative_path(root, &path)?;
        if file_type.is_dir() {
            collect_application_tree(
                root,
                &path,
                app_resource_path,
                reject_executables,
                files,
                total_bytes,
            )?;
            continue;
        }
        if !file_type.is_file() {
            return Err(CorePackError::UnsupportedFileType(path));
        }
        reject_unsupported_asset(&path, reject_executables)?;
        if relative.starts_with("ebin/")
            && Path::new(&relative)
                .extension()
                .is_some_and(|extension| extension == "app")
            && relative != app_resource_path
        {
            return Err(CorePackError::UnexpectedAppResource {
                path: relative,
                expected: app_resource_path.to_owned(),
            });
        }
        if files.len() + 1 >= MAX_CORE_APPLICATION_FILES {
            return Err(CorePackError::InvalidInput(format!(
                "application payload has too many files; limit is {MAX_CORE_APPLICATION_FILES} including .dreamvm/index"
            )));
        }
        let limit = if relative == app_resource_path {
            MAX_CORE_APP_RESOURCE_BYTES as u64
        } else {
            MAX_CORE_APPLICATION_FILE_BYTES
        };
        let bytes = read_bounded_file(&path, limit)?;
        *total_bytes = total_bytes.checked_add(bytes.len() as u64).ok_or_else(|| {
            CorePackError::InvalidInput("application payload aggregate size overflow".to_owned())
        })?;
        if *total_bytes > MAX_CORE_APPLICATION_TOTAL_BYTES {
            return Err(CorePackError::InvalidInput(format!(
                "application payload exceeds the {MAX_CORE_APPLICATION_TOTAL_BYTES} byte uncompressed limit at {relative:?}"
            )));
        }
        match files.entry(relative) {
            std::collections::hash_map::Entry::Vacant(slot) => {
                slot.insert(bytes);
            }
            std::collections::hash_map::Entry::Occupied(slot) => {
                return Err(CorePackError::DuplicatePath(slot.key().clone()));
            }
        }
    }
    Ok(())
}

fn archive_relative_path(root: &Path, path: &Path) -> Result<String, CorePackError> {
    let relative = path.strip_prefix(root).map_err(|_| {
        CorePackError::InvalidInput(format!(
            "{} is outside application root {}",
            path.display(),
            root.display()
        ))
    })?;
    let mut normalized = String::new();
    for component in relative.components() {
        let Component::Normal(component) = component else {
            return Err(CorePackError::InvalidInput(format!(
                "application path is not relative: {}",
                path.display()
            )));
        };
        let component = component.to_str().ok_or_else(|| {
            CorePackError::InvalidInput(format!(
                "application path is not valid UTF-8: {}",
                path.display()
            ))
        })?;
        if component.contains('\\') || component.chars().any(char::is_control) {
            return Err(CorePackError::InvalidInput(format!(
                "application path cannot be represented in the bundle index: {}",
                path.display()
            )));
        }
        if !normalized.is_empty() {
            normalized.push('/');
        }
        normalized.push_str(component);
    }
    if normalized.is_empty() {
        return Err(CorePackError::InvalidInput(format!(
            "application payload path is empty: {}",
            path.display()
        )));
    }
    Ok(normalized)
}

fn validate_relative_path(path: &str) -> Result<(), CorePackError> {
    if path.is_empty()
        || path.contains('\\')
        || path.chars().any(char::is_control)
        || path.starts_with('/')
        || path.ends_with('/')
        || path
            .split('/')
            .any(|component| component.is_empty() || component == "." || component == "..")
    {
        return Err(CorePackError::InvalidPath(path.to_owned()));
    }
    let parsed = Path::new(path);
    if parsed.components().any(|component| {
        !matches!(component, Component::Normal(_))
            || component.as_os_str().is_empty()
            || component.as_os_str() == "."
            || component.as_os_str() == ".."
    }) {
        return Err(CorePackError::InvalidPath(path.to_owned()));
    }
    Ok(())
}

fn validate_application_payload_path(expected_name: &str, path: &str) -> Result<(), CorePackError> {
    if path == ".dreamvm/index" {
        return Ok(());
    }
    let Some((tree, relative)) = path.split_once('/') else {
        return Err(CorePackError::UnsupportedPath(path.to_owned()));
    };
    if !matches!(tree, "ebin" | "priv") || relative.is_empty() {
        return Err(CorePackError::UnsupportedPath(path.to_owned()));
    }
    if tree == "ebin"
        && Path::new(relative)
            .extension()
            .is_some_and(|ext| ext == "app")
    {
        let expected = format!("ebin/{expected_name}.app");
        if path != expected {
            return Err(CorePackError::UnexpectedAppResource {
                path: path.to_owned(),
                expected,
            });
        }
    }
    Ok(())
}

fn reject_unsupported_asset(path: &Path, reject_executables: bool) -> Result<(), CorePackError> {
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    let native_asset = file_name.ends_with(".so")
        || file_name.contains(".so.")
        || [
            ".dylib", ".dll", ".a", ".o", ".lib", ".obj", ".exe", ".com", ".bat", ".cmd",
        ]
        .iter()
        .any(|extension| file_name.ends_with(extension));
    if native_asset {
        return Err(CorePackError::UnsupportedAsset {
            path: path.to_owned(),
            kind: "a native library, object, or executable resource",
        });
    }

    #[cfg(unix)]
    if reject_executables {
        use std::os::unix::fs::PermissionsExt;

        let mode = std::fs::metadata(path)
            .map_err(|source| CorePackError::Read {
                path: path.to_owned(),
                source,
            })?
            .permissions()
            .mode();
        if mode & 0o111 != 0 {
            return Err(CorePackError::UnsupportedAsset {
                path: path.to_owned(),
                kind: "an executable priv resource",
            });
        }
    }
    Ok(())
}

fn path_is_dir(path: &Path) -> Result<bool, CorePackError> {
    match std::fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_symlink() => {
            Err(CorePackError::UnsupportedFileType(path.to_owned()))
        }
        Ok(metadata) => Ok(metadata.is_dir()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(source) => Err(CorePackError::Read {
            path: path.to_owned(),
            source,
        }),
    }
}

fn require_directory(path: &Path, label: &str) -> Result<(), CorePackError> {
    if path_is_dir(path)? {
        Ok(())
    } else {
        Err(CorePackError::InvalidInput(format!(
            "{label} is not a directory: {}",
            path.display()
        )))
    }
}

fn optional_directory(path: &Path) -> Result<bool, CorePackError> {
    match std::fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_dir() => Ok(true),
        Ok(_) => Err(CorePackError::UnsupportedFileType(path.to_owned())),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(source) => Err(CorePackError::Read {
            path: path.to_owned(),
            source,
        }),
    }
}

fn read_bounded_file(path: &Path, limit: u64) -> Result<Vec<u8>, CorePackError> {
    let mut file = std::fs::File::open(path).map_err(|source| CorePackError::Read {
        path: path.to_owned(),
        source,
    })?;
    let size = file
        .metadata()
        .map_err(|source| CorePackError::Read {
            path: path.to_owned(),
            source,
        })?
        .len();
    if size > limit {
        return Err(CorePackError::InvalidInput(format!(
            "{} is {size} bytes; limit is {limit} bytes",
            path.display()
        )));
    }
    let mut bytes = Vec::with_capacity(size as usize);
    let mut scratch = [0u8; 8192];
    loop {
        let n = file
            .read(&mut scratch)
            .map_err(|source| CorePackError::Read {
                path: path.to_owned(),
                source,
            })?;
        if n == 0 {
            break;
        }
        let Some(chunk) = scratch.get(..n) else {
            break;
        };
        if bytes.len() as u64 + n as u64 > limit {
            return Err(CorePackError::InvalidInput(format!(
                "{} grew beyond the {limit} byte limit while being read",
                path.display()
            )));
        }
        bytes.extend_from_slice(chunk);
    }
    Ok(bytes)
}

fn enforce_file_size(path: &str, size: u64) -> Result<(), CorePackError> {
    if size > MAX_CORE_APPLICATION_FILE_BYTES {
        return Err(CorePackError::InvalidInput(format!(
            "application file {path:?} is {size} bytes; limit is {MAX_CORE_APPLICATION_FILE_BYTES} bytes"
        )));
    }
    Ok(())
}

fn valid_identity_part(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= MAX_CORE_IDENTITY_BYTES
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.'))
        && value != "."
        && value != ".."
}

fn hex_digest(digest: &[u8]) -> String {
    let mut out = String::with_capacity(digest.len() * 2);
    for byte in digest {
        let _ = write!(out, "{byte:02x}");
    }
    out
}

fn sha256_hex(bytes: &[u8]) -> String {
    hex_digest(&Sha256::digest(bytes))
}

/// Checks whether a set of application manifests has duplicate application names
/// or colliding `.beam` module names across applications.
///
/// # Errors
///
/// Returns [`CorePackError::InvalidInput`] when two manifests share an
/// application name or provide the same compiled `.beam` module.
pub fn validate_unique_core_manifests(
    manifests: &[CoreApplicationManifest],
) -> Result<(), CorePackError> {
    let mut seen_apps = HashSet::with_capacity(manifests.len().min(MAX_CORE_APPLICATION_FILES));
    let mut seen_modules = HashMap::<&str, &str>::new();
    for m in manifests {
        if !seen_apps.insert(m.name.as_str()) {
            return Err(CorePackError::InvalidInput(format!(
                "duplicate application {:?}",
                m.name
            )));
        }
        for entry in &m.entries {
            if let Some(ref beam) = entry.beam
                && let Some(prev_app) =
                    seen_modules.insert(beam.module_name.as_str(), m.name.as_str())
            {
                return Err(CorePackError::InvalidInput(format!(
                    "duplicate BEAM module {:?} in application {:?} (already provided by {:?})",
                    beam.module_name, m.name, prev_app
                )));
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use dreamvm_test::toolchain::OtpInstallation;

    fn ensure_canonical_otp() {
        if let Ok(otp) = OtpInstallation::discover() {
            otp.require_canonical_beam()
                .expect("discovered OTP installation must be canonical BEAM");
        }
    }

    fn real_app_tree() -> tempfile::TempDir {
        ensure_canonical_otp();
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(root.path().join("ebin")).unwrap();
        std::fs::create_dir_all(root.path().join("priv")).unwrap();
        std::fs::write(
            root.path().join("ebin/core_probe.app"),
            b"{application, core_probe, [{vsn, \"1.2.3\"}, {modules, [factorial, arith]}, {applications, [kernel, stdlib]}]}.",
        )
        .unwrap();
        std::fs::write(
            root.path().join("ebin/factorial.beam"),
            dreamvm_test_support::fixtures::fixture_bytes("factorial"),
        )
        .unwrap();
        std::fs::write(
            root.path().join("ebin/arith.beam"),
            dreamvm_test_support::fixtures::fixture_bytes("arith"),
        )
        .unwrap();
        std::fs::write(root.path().join("priv/config.txt"), b"core-priv").unwrap();
        root
    }

    #[test]
    fn core_build_packs_real_beam_fixtures_deterministically() {
        let root = real_app_tree();
        let first = pack_core_archive("core_probe", "1.2.3", root.path()).unwrap();
        let second = pack_core_archive("core_probe", "1.2.3", root.path()).unwrap();
        assert_eq!(first, second, "core archive output must be deterministic");

        let manifest = inspect_core_archive("core_probe", "1.2.3", &first).unwrap();
        assert_eq!(manifest.name, "core_probe");
        assert_eq!(manifest.version, "1.2.3");
        assert_eq!(manifest.entries.len(), 4);
        assert_eq!(manifest.entries[0].path, "ebin/arith.beam");
        assert_eq!(
            manifest.entries[0].beam.as_ref().unwrap().module_name,
            "arith"
        );
        assert_eq!(manifest.entries[1].path, "ebin/core_probe.app");
        assert!(manifest.entries[1].beam.is_none());
        assert_eq!(manifest.entries[2].path, "ebin/factorial.beam");
        assert_eq!(
            manifest.entries[2].beam.as_ref().unwrap().module_name,
            "factorial"
        );
        assert_eq!(manifest.entries[3].path, "priv/config.txt");

        // Verify Stored compression mode by default.
        let mut archive = zip::ZipArchive::new(Cursor::new(&first)).unwrap();
        let entry = archive.by_name("ebin/factorial.beam").unwrap();
        assert_eq!(entry.compression(), zip::CompressionMethod::Stored);
        assert_eq!(
            entry.unix_mode().unwrap() & 0o777,
            CORE_APPLICATION_FILE_MODE
        );
    }

    #[test]
    fn core_build_rejects_corrupt_beam_and_module_stem_mismatch() {
        ensure_canonical_otp();
        assert!(validate_core_beam_bytes(b"").is_err());
        assert!(validate_core_beam_bytes(b"NOT_BEAM_BYTES").is_err());
        assert!(validate_core_beam_bytes(b"FOR1\x00\x00\x00\x04BEAM").is_err());

        let valid =
            validate_core_beam_bytes(dreamvm_test_support::fixtures::fixture_bytes("factorial"))
                .unwrap();
        assert_eq!(valid.module_name, "factorial");
        assert!(valid.insn_count > 0);
        assert!(valid.export_count > 0);

        let root = real_app_tree();
        std::fs::write(
            root.path().join("ebin/corrupt.beam"),
            b"FOR1\x00\x00\x00\x04BEAM",
        )
        .unwrap();
        let err = pack_core_archive("core_probe", "1.2.3", root.path()).unwrap_err();
        assert!(
            matches!(err, CorePackError::InvalidBeam { .. }),
            "got {err:?}"
        );

        let root2 = real_app_tree();
        std::fs::write(
            root2.path().join("ebin/wrong_name.beam"),
            dreamvm_test_support::fixtures::fixture_bytes("guards"),
        )
        .unwrap();
        let err2 = pack_core_archive("core_probe", "1.2.3", root2.path()).unwrap_err();
        assert!(
            matches!(err2, CorePackError::InvalidBeam { ref reason, .. } if reason.contains("does not match filename stem")),
            "got {err2:?}"
        );
    }

    #[test]
    fn core_build_header_probe_classifies_beam_and_gzip() {
        let raw = dreamvm_test_support::fixtures::fixture_bytes("factorial");
        let p = core_build_beam_header_probe(raw);
        assert_eq!(p.hi, 0b01);
        assert!(p.lo > 0);

        let gz = core_build_beam_header_probe(&[0x1F, 0x8B, 0x08, 0x00]);
        assert_eq!(gz.hi, 0b11);
        assert_eq!(gz.lo, 4);

        assert_eq!(
            core_build_beam_header_probe(b"BAD!"),
            CoreBuildProbePair { lo: 0, hi: 0 }
        );
    }

    #[test]
    fn core_build_deflated_and_negative_controls() {
        let root = real_app_tree();
        let deflated = pack_core_archive_with_compression(
            "core_probe",
            "1.2.3",
            root.path(),
            CoreArchiveCompression::Deflated,
        )
        .unwrap();
        let legacy_packed = crate::pack_application("core_probe", "1.2.3", root.path()).unwrap();
        assert_eq!(
            deflated, legacy_packed,
            "Deflated core archive must match pack_application byte-for-byte and SHA-256"
        );
        validate_core_archive("core_probe", "1.2.3", &deflated).unwrap();

        let err = validate_core_archive("core_probe", "9.9.9", &deflated).unwrap_err();
        assert!(matches!(err, CorePackError::IdentityMismatch(_)));

        let root_native = real_app_tree();
        std::fs::write(root_native.path().join("priv/nif.so"), b"elf").unwrap();
        let err_native = pack_core_archive("core_probe", "1.2.3", root_native.path()).unwrap_err();
        assert!(matches!(err_native, CorePackError::UnsupportedAsset { .. }));
    }

    #[test]
    fn core_build_rejects_duplicate_beam_modules_unsorted_zip_and_lying_sizes() {
        let root = real_app_tree();
        std::fs::create_dir_all(root.path().join("ebin/nested")).unwrap();
        std::fs::write(
            root.path().join("ebin/nested/factorial.beam"),
            dreamvm_test_support::fixtures::fixture_bytes("factorial"),
        )
        .unwrap();
        let dup_err = pack_core_archive("core_probe", "1.2.3", root.path()).unwrap_err();
        assert!(
            matches!(dup_err, CorePackError::InvalidBeam { ref reason, .. } if reason.contains("duplicate BEAM module")),
            "expected duplicate BEAM module error, got {dup_err:?}"
        );

        // Cross-application BEAM module collision in `validate_unique_core_manifests`.
        let root_a = real_app_tree();
        let bytes_a = pack_core_archive("core_probe", "1.2.3", root_a.path()).unwrap();
        let manifest_a = inspect_core_archive("core_probe", "1.2.3", &bytes_a).unwrap();

        let root_b = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(root_b.path().join("ebin")).unwrap();
        std::fs::write(
            root_b.path().join("ebin/other_app.app"),
            b"{application, other_app, [{vsn, \"0.1.0\"}, {modules, [factorial]}]}.",
        )
        .unwrap();
        std::fs::write(
            root_b.path().join("ebin/factorial.beam"),
            dreamvm_test_support::fixtures::fixture_bytes("factorial"),
        )
        .unwrap();
        let bytes_b = pack_core_archive("other_app", "0.1.0", root_b.path()).unwrap();
        let manifest_b = inspect_core_archive("other_app", "0.1.0", &bytes_b).unwrap();
        let cross_err = validate_unique_core_manifests(&[manifest_a, manifest_b]).unwrap_err();
        assert!(
            matches!(cross_err, CorePackError::InvalidInput(ref msg) if msg.contains("duplicate BEAM module")),
            "expected cross-app module collision, got {cross_err:?}"
        );

        // Unsorted ZIP entries are rejected even if `.dreamvm/index` is sorted.
        let mut unsorted_zip = Vec::new();
        {
            let mut archive = zip::ZipWriter::new(Cursor::new(&mut unsorted_zip));
            let options = zip::write::FileOptions::default()
                .compression_method(zip::CompressionMethod::Stored)
                .last_modified_time(zip::DateTime::default())
                .unix_permissions(CORE_APPLICATION_FILE_MODE);
            let app_bytes = b"{application, core_probe, [{vsn, \"1.2.3\"}]}.";
            let idx = format!(
                "{CORE_APPLICATION_INDEX_HEADER}\nname=core_probe\nversion=1.2.3\nfile=ebin/core_probe.app\t{}\t{CORE_APPLICATION_FILE_MODE:o}\t{}\n",
                app_bytes.len(),
                sha256_hex(app_bytes)
            );
            archive.start_file("ebin/core_probe.app", options).unwrap();
            archive.write_all(app_bytes).unwrap();
            archive.start_file(".dreamvm/index", options).unwrap();
            archive.write_all(idx.as_bytes()).unwrap();
            archive.finish().unwrap();
        }
        let sort_err = inspect_core_archive("core_probe", "1.2.3", &unsorted_zip).unwrap_err();
        assert!(
            matches!(sort_err, CorePackError::InvalidArchive(ref msg) if msg.contains("not strictly sorted")),
            "expected unsorted ZIP rejection, got {sort_err:?}"
        );

        // Crafted ZIP with tampered central-directory uncompressed size (`120 MiB` claimed on
        // tiny `.dreamvm/index` payload) reserves at most `64 KiB` upfront and rejects cleanly!
        let mut tampered = bytes_a;
        let cd_pos = tampered
            .windows(4)
            .position(|w| w == b"PK\x01\x02")
            .expect("central directory header must exist");
        tampered[cd_pos + 24..cd_pos + 28].copy_from_slice(&0x0780_0000_u32.to_le_bytes());
        let lie_err = inspect_core_archive("core_probe", "1.2.3", &tampered).unwrap_err();
        assert!(
            matches!(lie_err, CorePackError::InvalidArchive(_)),
            "expected InvalidArchive on lying central-directory size, got {lie_err:?}"
        );
    }
}
