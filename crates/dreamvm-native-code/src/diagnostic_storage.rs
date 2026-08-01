//! Opt-in filesystem publication for canonical native diagnostic records.

use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use dreamvm_loader::BeamSourceIdentity;
use sha2::{Digest, Sha256};

use crate::{
    NATIVE_DIAGNOSTIC_SCHEMA_VERSION, NativeDiagnosticError, NativeDiagnosticProduct,
    NativeDiagnosticRecord,
};

/// Maximum canonical record accepted by the directory writer.
///
/// This matches the strict decoder's default complete-record bound. Producers
/// must select a new storage contract rather than publishing a record that an
/// ordinary maintainer tool refuses to decode.
pub const NATIVE_DIAGNOSTIC_STORAGE_MAX_RECORD_BYTES: usize = 256 * 1024 * 1024;

/// Maximum portable filename length admitted by the storage contract.
///
/// Generated names currently remain below this bound. Keeping a margin below
/// common `NAME_MAX` values leaves room for filesystem implementation details
/// without truncating any identity component.
pub const NATIVE_DIAGNOSTIC_STORAGE_MAX_FILE_NAME_BYTES: usize = 240;

const MAX_TEMPORARY_CREATE_ATTEMPTS: usize = 128;

/// Deterministic filesystem-safe name of one native diagnostic identity.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct NativeDiagnosticFileName(String);

impl NativeDiagnosticFileName {
    /// Borrow the complete ASCII filename, including the `.ndg` extension.
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Convert the filename into its owned string.
    pub fn into_string(self) -> String {
        self.0
    }
}

impl fmt::Display for NativeDiagnosticFileName {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

/// Derive the deterministic storage name of one valid diagnostic record.
///
/// Definition names include exact raw source, product, producer, entry label,
/// and role identity. Static products include their artifact digest. Live
/// products distinguish the presence and value of a comparison artifact.
/// Rejection names retain the same identity dimensions except for role, which
/// schema 1 rejection records do not carry.
///
/// # Errors
///
/// Returns [`NativeDiagnosticStorageError::InvalidRecord`] when the record
/// does not canonicalise -- the name is derived from the canonical form, so a
/// record that cannot produce one has no deterministic name to derive.
pub fn native_diagnostic_file_name(
    record: &NativeDiagnosticRecord,
) -> Result<NativeDiagnosticFileName, NativeDiagnosticStorageError> {
    record
        .canonical_bytes()
        .map_err(NativeDiagnosticStorageError::InvalidRecord)?;
    file_name_for_valid_record(record)
}

/// Explicit handle to one native diagnostic sidecar directory.
///
/// [`Self::open`] never creates a path. [`Self::create`] is the only directory
/// creation entry point. Record publication uses a completed, synced temporary
/// file in this directory and an atomic hard-link create of the final name. It
/// removes the temporary and syncs the directory before reporting success, so
/// a final `.ndg` path never exposes a partial payload or overwrites an
/// existing identity. Directory syncing is part of the baseline Linux
/// filesystem contract; an identical retry repeats it after a post-link
/// failure.
#[derive(Debug)]
pub struct NativeDiagnosticDirectory {
    root: PathBuf,
    next_temporary: AtomicU64,
}

impl NativeDiagnosticDirectory {
    /// Open an existing sidecar directory without creating any path.
    ///
    /// # Errors
    ///
    /// Returns [`NativeDiagnosticStorageError::EmptyDirectoryPath`] for an
    /// empty path, [`NativeDiagnosticStorageError::InspectDirectory`] when the
    /// path cannot be stat-ed, and
    /// [`NativeDiagnosticStorageError::NotDirectory`] when it resolves to
    /// something that is not a directory. A missing directory is an error
    /// here rather than a silent create: [`Self::create`] is the only entry
    /// point that makes a path.
    pub fn open(path: impl AsRef<Path>) -> Result<Self, NativeDiagnosticStorageError> {
        let root = validate_directory_path(path.as_ref())?;
        validate_existing_directory(&root)?;
        Ok(Self {
            root,
            next_temporary: AtomicU64::new(0),
        })
    }

    /// Explicitly create a sidecar directory and any missing parents.
    ///
    /// # Errors
    ///
    /// Returns [`NativeDiagnosticStorageError::EmptyDirectoryPath`] for an
    /// empty path and [`NativeDiagnosticStorageError::CreateDirectory`] when
    /// the directory or one of its parents cannot be created. The created
    /// path is then validated as [`Self::open`] validates an existing one, so
    /// [`NativeDiagnosticStorageError::InspectDirectory`] and
    /// [`NativeDiagnosticStorageError::NotDirectory`] remain reachable -- a
    /// path that exists as a non-directory fails here rather than being
    /// replaced.
    pub fn create(path: impl AsRef<Path>) -> Result<Self, NativeDiagnosticStorageError> {
        let root = validate_directory_path(path.as_ref())?;
        fs::create_dir_all(&root).map_err(|source| {
            NativeDiagnosticStorageError::CreateDirectory {
                path: root.clone(),
                source,
            }
        })?;
        validate_existing_directory(&root)?;
        Ok(Self {
            root,
            next_temporary: AtomicU64::new(0),
        })
    }

    /// Return the exact directory used for sidecar publication.
    pub fn path(&self) -> &Path {
        &self.root
    }

    /// Persist exactly one canonical record under its deterministic name.
    ///
    /// An identical existing payload is an idempotent success. A different
    /// payload at the same exact identity fails closed and remains unchanged.
    ///
    /// # Errors
    ///
    /// Returns [`NativeDiagnosticStorageError::InvalidRecord`] when the record
    /// does not canonicalise, and
    /// [`NativeDiagnosticStorageError::RecordTooLarge`] when its canonical
    /// payload exceeds `NATIVE_DIAGNOSTIC_STORAGE_MAX_RECORD_BYTES`. Both are
    /// checked before anything touches the filesystem. Publication then
    /// surfaces [`NativeDiagnosticStorageError::WriteTemporary`] and
    /// [`NativeDiagnosticStorageError::SyncTemporary`] for the staged payload,
    /// and the link and directory-sync failures of the atomic rename. A
    /// different payload already stored under the same identity fails closed
    /// and leaves the existing file untouched, rather than overwriting it.
    pub fn persist(
        &self,
        record: &NativeDiagnosticRecord,
    ) -> Result<NativeDiagnosticWrite, NativeDiagnosticStorageError> {
        let payload = record
            .canonical_bytes()
            .map_err(NativeDiagnosticStorageError::InvalidRecord)?;
        if payload.len() > NATIVE_DIAGNOSTIC_STORAGE_MAX_RECORD_BYTES {
            return Err(NativeDiagnosticStorageError::RecordTooLarge {
                actual: payload.len(),
                maximum: NATIVE_DIAGNOSTIC_STORAGE_MAX_RECORD_BYTES,
            });
        }
        let file_name = file_name_for_valid_record(record)?;
        let destination = self.root.join(file_name.as_str());
        if let Some(status) = compare_existing(&destination, &payload)? {
            self.sync_directory()?;
            return Ok(NativeDiagnosticWrite {
                path: destination,
                status,
            });
        }

        let (temporary_path, mut temporary) = self.create_temporary(&file_name)?;
        if let Err(source) = temporary.write_all(&payload) {
            drop(temporary);
            return Err(cleanup_after_io_error(
                temporary_path,
                |path, source| NativeDiagnosticStorageError::WriteTemporary { path, source },
                source,
            ));
        }
        if let Err(source) = temporary.sync_all() {
            drop(temporary);
            return Err(cleanup_after_io_error(
                temporary_path,
                |path, source| NativeDiagnosticStorageError::SyncTemporary { path, source },
                source,
            ));
        }
        drop(temporary);

        match fs::hard_link(&temporary_path, &destination) {
            Ok(()) => {
                remove_temporary(&temporary_path)?;
                self.sync_directory()?;
                Ok(NativeDiagnosticWrite {
                    path: destination,
                    status: NativeDiagnosticWriteStatus::Created,
                })
            }
            Err(source) if source.kind() == io::ErrorKind::AlreadyExists => {
                remove_temporary(&temporary_path)?;
                let status = compare_existing(&destination, &payload)?.ok_or_else(|| {
                    NativeDiagnosticStorageError::ConcurrentPublicationLost {
                        path: destination.clone(),
                    }
                })?;
                self.sync_directory()?;
                Ok(NativeDiagnosticWrite {
                    path: destination,
                    status,
                })
            }
            Err(source) => {
                remove_temporary(&temporary_path)?;
                Err(NativeDiagnosticStorageError::Publish {
                    temporary: temporary_path,
                    destination,
                    source,
                })
            }
        }
    }

    fn sync_directory(&self) -> Result<(), NativeDiagnosticStorageError> {
        let directory = File::open(&self.root).map_err(|source| {
            NativeDiagnosticStorageError::SyncDirectory {
                path: self.root.clone(),
                source,
            }
        })?;
        directory
            .sync_all()
            .map_err(|source| NativeDiagnosticStorageError::SyncDirectory {
                path: self.root.clone(),
                source,
            })
    }

    fn create_temporary(
        &self,
        file_name: &NativeDiagnosticFileName,
    ) -> Result<(PathBuf, File), NativeDiagnosticStorageError> {
        let identity_hash = Sha256::digest(file_name.as_str().as_bytes());
        let process = std::process::id();
        for _ in 0..MAX_TEMPORARY_CREATE_ATTEMPTS {
            let sequence = self.next_temporary.fetch_add(1, Ordering::Relaxed);
            let mut temporary_name = format!(".dreamndg-tmp-{process:08x}-{sequence:016x}-");
            push_hex(&mut temporary_name, &identity_hash);
            let path = self.root.join(temporary_name);
            match OpenOptions::new().write(true).create_new(true).open(&path) {
                Ok(file) => return Ok((path, file)),
                Err(source) if source.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(source) => {
                    return Err(NativeDiagnosticStorageError::CreateTemporary { path, source });
                }
            }
        }
        Err(NativeDiagnosticStorageError::TemporaryNameExhausted {
            directory: self.root.clone(),
        })
    }
}

/// Outcome of one successful diagnostic publication request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NativeDiagnosticWriteStatus {
    /// This request atomically created the final `.ndg` path.
    Created,
    /// The final path already held the exact canonical payload.
    AlreadyPresent,
}

/// Successful native diagnostic publication.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NativeDiagnosticWrite {
    path: PathBuf,
    status: NativeDiagnosticWriteStatus,
}

impl NativeDiagnosticWrite {
    /// Return the final deterministic `.ndg` path.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Return whether this request created or reused the exact payload.
    pub const fn status(&self) -> NativeDiagnosticWriteStatus {
        self.status
    }
}

/// Typed failure while naming, opening, or publishing a diagnostic sidecar.
#[derive(Debug)]
pub enum NativeDiagnosticStorageError {
    /// The supplied record violates its codec invariants.
    InvalidRecord(NativeDiagnosticError),
    /// The canonical payload exceeds the storage and default decode bound.
    RecordTooLarge {
        /// Actual canonical byte length.
        actual: usize,
        /// Maximum admitted byte length.
        maximum: usize,
    },
    /// The caller supplied an empty directory path.
    EmptyDirectoryPath,
    /// The existing directory path cannot be inspected.
    InspectDirectory {
        /// Caller-selected directory path.
        path: PathBuf,
        /// Filesystem error.
        source: io::Error,
    },
    /// The selected path exists but is not a real directory.
    NotDirectory {
        /// Caller-selected path.
        path: PathBuf,
    },
    /// Explicit directory creation failed.
    CreateDirectory {
        /// Caller-selected directory path.
        path: PathBuf,
        /// Filesystem error.
        source: io::Error,
    },
    /// A future identity vocabulary exceeded the portable filename bound.
    FileNameTooLong {
        /// Generated byte length.
        actual: usize,
        /// Maximum admitted byte length.
        maximum: usize,
    },
    /// An existing identity path cannot be inspected.
    InspectExisting {
        /// Deterministic final path.
        path: PathBuf,
        /// Filesystem error.
        source: io::Error,
    },
    /// An existing identity path is not one regular record file.
    AmbiguousExistingPath {
        /// Deterministic final path.
        path: PathBuf,
    },
    /// An existing identity path carries a different payload.
    ConflictingIdentity {
        /// Deterministic final path.
        path: PathBuf,
        /// Canonical payload length requested by the caller.
        requested_bytes: usize,
        /// Existing payload length.
        existing_bytes: u64,
    },
    /// An equal-length existing payload cannot be read for exact comparison.
    ReadExisting {
        /// Deterministic final path.
        path: PathBuf,
        /// Filesystem error.
        source: io::Error,
    },
    /// Bounded create-new retries could not reserve a temporary path.
    TemporaryNameExhausted {
        /// Selected sidecar directory.
        directory: PathBuf,
    },
    /// A create-new temporary file could not be opened.
    CreateTemporary {
        /// Attempted temporary path.
        path: PathBuf,
        /// Filesystem error.
        source: io::Error,
    },
    /// The canonical payload could not be completely written.
    WriteTemporary {
        /// Temporary path.
        path: PathBuf,
        /// Filesystem error.
        source: io::Error,
    },
    /// The completed temporary payload could not be synced.
    SyncTemporary {
        /// Temporary path.
        path: PathBuf,
        /// Filesystem error.
        source: io::Error,
    },
    /// The final link and temporary cleanup could not be durably committed.
    ///
    /// The final path may already exist. Retrying the identical record repeats
    /// this directory sync and is safe.
    SyncDirectory {
        /// Selected sidecar directory.
        path: PathBuf,
        /// Filesystem error.
        source: io::Error,
    },
    /// Atomic create-new publication of the final path failed.
    Publish {
        /// Completed temporary path.
        temporary: PathBuf,
        /// Deterministic final path.
        destination: PathBuf,
        /// Filesystem error.
        source: io::Error,
    },
    /// A temporary path could not be removed after publication or failure.
    CleanupTemporary {
        /// Temporary path.
        path: PathBuf,
        /// Filesystem error.
        source: io::Error,
    },
    /// A racing publisher's final path disappeared before comparison.
    ConcurrentPublicationLost {
        /// Deterministic final path.
        path: PathBuf,
    },
}

impl fmt::Display for NativeDiagnosticStorageError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidRecord(error) => {
                write!(formatter, "invalid native diagnostic record: {error}")
            }
            Self::RecordTooLarge { actual, maximum } => write!(
                formatter,
                "native diagnostic storage payload has {actual} bytes, maximum is {maximum}"
            ),
            Self::EmptyDirectoryPath => {
                formatter.write_str("native diagnostic directory path is empty")
            }
            Self::InspectDirectory { path, source } => write!(
                formatter,
                "cannot inspect native diagnostic directory `{}`: {source}",
                path.display()
            ),
            Self::NotDirectory { path } => write!(
                formatter,
                "native diagnostic path `{}` is not a directory",
                path.display()
            ),
            Self::CreateDirectory { path, source } => write!(
                formatter,
                "cannot create native diagnostic directory `{}`: {source}",
                path.display()
            ),
            Self::FileNameTooLong { actual, maximum } => write!(
                formatter,
                "native diagnostic filename has {actual} bytes, maximum is {maximum}"
            ),
            Self::InspectExisting { path, source } => write!(
                formatter,
                "cannot inspect existing native diagnostic `{}`: {source}",
                path.display()
            ),
            Self::AmbiguousExistingPath { path } => write!(
                formatter,
                "native diagnostic identity path `{}` is not one regular file",
                path.display()
            ),
            Self::ConflictingIdentity {
                path,
                requested_bytes,
                existing_bytes,
            } => write!(
                formatter,
                concat!(
                    "native diagnostic identity `{}` already has a different payload ",
                    "(requested {} bytes, existing {} bytes)"
                ),
                path.display(),
                requested_bytes,
                existing_bytes
            ),
            Self::ReadExisting { path, source } => write!(
                formatter,
                "cannot read existing native diagnostic `{}`: {source}",
                path.display()
            ),
            Self::TemporaryNameExhausted { directory } => write!(
                formatter,
                concat!(
                    "cannot reserve a native diagnostic temporary file in `{}` after ",
                    "{} attempts"
                ),
                directory.display(),
                MAX_TEMPORARY_CREATE_ATTEMPTS
            ),
            Self::CreateTemporary { path, source } => write!(
                formatter,
                "cannot create native diagnostic temporary file `{}`: {source}",
                path.display()
            ),
            Self::WriteTemporary { path, source } => write!(
                formatter,
                "cannot write native diagnostic temporary file `{}`: {source}",
                path.display()
            ),
            Self::SyncTemporary { path, source } => write!(
                formatter,
                "cannot sync native diagnostic temporary file `{}`: {source}",
                path.display()
            ),
            Self::SyncDirectory { path, source } => write!(
                formatter,
                "cannot sync native diagnostic directory `{}` after \
publication: {source}; retrying the identical record is safe",
                path.display()
            ),
            Self::Publish {
                temporary,
                destination,
                source,
            } => write!(
                formatter,
                "cannot atomically publish native diagnostic `{}` as `{}`: {source}",
                temporary.display(),
                destination.display()
            ),
            Self::CleanupTemporary { path, source } => write!(
                formatter,
                "cannot remove native diagnostic temporary file `{}`: {source}",
                path.display()
            ),
            Self::ConcurrentPublicationLost { path } => write!(
                formatter,
                "racing native diagnostic publication at `{}` disappeared before comparison",
                path.display()
            ),
        }
    }
}

impl std::error::Error for NativeDiagnosticStorageError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::InvalidRecord(error) => Some(error),
            Self::InspectDirectory { source, .. }
            | Self::CreateDirectory { source, .. }
            | Self::InspectExisting { source, .. }
            | Self::ReadExisting { source, .. }
            | Self::CreateTemporary { source, .. }
            | Self::WriteTemporary { source, .. }
            | Self::SyncTemporary { source, .. }
            | Self::SyncDirectory { source, .. }
            | Self::Publish { source, .. }
            | Self::CleanupTemporary { source, .. } => Some(source),
            Self::RecordTooLarge { .. }
            | Self::EmptyDirectoryPath
            | Self::NotDirectory { .. }
            | Self::FileNameTooLong { .. }
            | Self::AmbiguousExistingPath { .. }
            | Self::ConflictingIdentity { .. }
            | Self::TemporaryNameExhausted { .. }
            | Self::ConcurrentPublicationLost { .. } => None,
        }
    }
}

fn validate_directory_path(path: &Path) -> Result<PathBuf, NativeDiagnosticStorageError> {
    if path.as_os_str().is_empty() {
        return Err(NativeDiagnosticStorageError::EmptyDirectoryPath);
    }
    Ok(path.to_owned())
}

fn validate_existing_directory(path: &Path) -> Result<(), NativeDiagnosticStorageError> {
    let metadata = fs::symlink_metadata(path).map_err(|source| {
        NativeDiagnosticStorageError::InspectDirectory {
            path: path.to_owned(),
            source,
        }
    })?;
    if metadata.file_type().is_dir() {
        Ok(())
    } else {
        Err(NativeDiagnosticStorageError::NotDirectory {
            path: path.to_owned(),
        })
    }
}

fn file_name_for_valid_record(
    record: &NativeDiagnosticRecord,
) -> Result<NativeDiagnosticFileName, NativeDiagnosticStorageError> {
    let mut name = match record {
        NativeDiagnosticRecord::Definition(_) => {
            format!("definition-v{NATIVE_DIAGNOSTIC_SCHEMA_VERSION}")
        }
        NativeDiagnosticRecord::Rejection(_) => {
            format!("rejection-v{NATIVE_DIAGNOSTIC_SCHEMA_VERSION}")
        }
    };
    let (raw_beam, producer, product, comparison, entry_label, role) = match record {
        NativeDiagnosticRecord::Definition(record) => {
            let BeamSourceIdentity::RawBeam(raw_beam) = record.definition.shared().source() else {
                unreachable!("validated persisted definition has raw BEAM identity");
            };
            (
                raw_beam,
                record.producer.fingerprint(),
                record.definition.product(),
                record.comparison_artifact.as_ref().map(|key| key.digest()),
                record.definition.shared().function().entry_label(),
                Some(record.definition.shared().function().role()),
            )
        }
        NativeDiagnosticRecord::Rejection(record) => (
            record.raw_beam,
            record.producer.fingerprint(),
            record.product,
            record.comparison_artifact.as_ref().map(|key| key.digest()),
            record.entry_label,
            None,
        ),
    };
    name.push_str("-b");
    push_hex(&mut name, raw_beam.as_bytes());
    match product {
        NativeDiagnosticProduct::LiveJit => {
            name.push_str("-j-p");
            push_hex(&mut name, producer.as_bytes());
            match comparison {
                Some(digest) => {
                    name.push_str("-c");
                    push_hex(&mut name, digest.as_bytes());
                }
                None => name.push_str("-cnone"),
            }
        }
        NativeDiagnosticProduct::StaticArtifact(artifact) => {
            name.push_str("-a");
            push_hex(&mut name, artifact.as_bytes());
            name.push_str("-p");
            push_hex(&mut name, producer.as_bytes());
        }
    }
    name.push_str("-e");
    use fmt::Write as _;
    write!(name, "{entry_label:08x}").expect("writing to String cannot fail");
    if let Some(role) = role {
        write!(name, "-r{:02x}", role.code()).expect("writing to String cannot fail");
    }
    name.push_str(".ndg");
    if name.len() > NATIVE_DIAGNOSTIC_STORAGE_MAX_FILE_NAME_BYTES {
        return Err(NativeDiagnosticStorageError::FileNameTooLong {
            actual: name.len(),
            maximum: NATIVE_DIAGNOSTIC_STORAGE_MAX_FILE_NAME_BYTES,
        });
    }
    debug_assert!(name.bytes().all(|byte| {
        byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-' || byte == b'.'
    }));
    Ok(NativeDiagnosticFileName(name))
}

fn compare_existing(
    path: &Path,
    requested: &[u8],
) -> Result<Option<NativeDiagnosticWriteStatus>, NativeDiagnosticStorageError> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(source) if source.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(source) => {
            return Err(NativeDiagnosticStorageError::InspectExisting {
                path: path.to_owned(),
                source,
            });
        }
    };
    if !metadata.file_type().is_file() {
        return Err(NativeDiagnosticStorageError::AmbiguousExistingPath {
            path: path.to_owned(),
        });
    }
    if metadata.len() != requested.len() as u64 {
        return Err(NativeDiagnosticStorageError::ConflictingIdentity {
            path: path.to_owned(),
            requested_bytes: requested.len(),
            existing_bytes: metadata.len(),
        });
    }
    let existing = fs::read(path).map_err(|source| NativeDiagnosticStorageError::ReadExisting {
        path: path.to_owned(),
        source,
    })?;
    if existing == requested {
        Ok(Some(NativeDiagnosticWriteStatus::AlreadyPresent))
    } else {
        Err(NativeDiagnosticStorageError::ConflictingIdentity {
            path: path.to_owned(),
            requested_bytes: requested.len(),
            existing_bytes: existing.len() as u64,
        })
    }
}

fn cleanup_after_io_error<F>(
    path: PathBuf,
    error: F,
    source: io::Error,
) -> NativeDiagnosticStorageError
where
    F: FnOnce(PathBuf, io::Error) -> NativeDiagnosticStorageError,
{
    match fs::remove_file(&path) {
        Ok(()) => error(path, source),
        Err(cleanup) => NativeDiagnosticStorageError::CleanupTemporary {
            path,
            source: cleanup,
        },
    }
}

fn remove_temporary(path: &Path) -> Result<(), NativeDiagnosticStorageError> {
    fs::remove_file(path).map_err(|source| NativeDiagnosticStorageError::CleanupTemporary {
        path: path.to_owned(),
        source,
    })
}

fn push_hex(output: &mut String, bytes: &[u8]) {
    use fmt::Write as _;
    for byte in bytes {
        write!(output, "{byte:02x}").expect("writing to String cannot fail");
    }
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};

    use dreamvm_loader::RawBeamSha256;

    use crate::{
        AbiVersion, ArtifactDimensions, ArtifactSchemaVersions, CodegenPolicy, CompilerIdentity,
        Fingerprint, NativeCodePlacement, NativeCompilerEvidence, NativeDefinitionDiagnostic,
        NativeDiagnosticArtifactKey, NativeDiagnosticBackend, NativeDiagnosticBytes,
        NativeDiagnosticDefinition, NativeDiagnosticMfa, NativeDiagnosticProducerIdentity,
        NativeDiagnosticText, NativeEmissionRecipe, NativeFunctionIdentity, NativeFunctionRole,
        NativeMachineSourceRange, NativeRejectionDiagnostic, NativeRejectionPhase,
        NativeRejectionReason, NativeSourceId, NativeSourceLocation, NativeSourceSite,
        PersistentArtifactKey, RuntimeIdentity, TargetSpec, helper_abi_fingerprint,
    };

    use super::*;

    fn dimensions() -> ArtifactDimensions {
        ArtifactDimensions {
            schemas: ArtifactSchemaVersions {
                native_abi: AbiVersion::new(1, 2),
                manifest: 1,
                lowering: 3,
                helper: 1,
                dispatch: 2,
                admission: 4,
                deopt: 2,
                continuation: 3,
                cost: 1,
            },
            compiler: CompilerIdentity {
                backend: "cranelift".to_owned(),
                version: "0.133.1".to_owned(),
                shared_flags: BTreeMap::from([("opt_level".to_owned(), "speed".to_owned())]),
            },
            target: TargetSpec::baseline_x86_64_linux(),
            codegen: CodegenPolicy::initial_static_object(),
            runtime: RuntimeIdentity {
                otp_release: "29.0".to_owned(),
                runtime_profile: "release".to_owned(),
                runtime_archives: BTreeMap::new(),
                features: BTreeSet::new(),
                capabilities: BTreeSet::new(),
                helper_abi: helper_abi_fingerprint(),
                bif_abi: Fingerprint::new([0x92; 32]),
            },
        }
    }

    fn records() -> (NativeDiagnosticRecord, NativeDiagnosticRecord) {
        let raw = RawBeamSha256::new([0x11; 32]);
        let key =
            PersistentArtifactKey::try_new(BeamSourceIdentity::RawBeam(raw), dimensions()).unwrap();
        let artifact = NativeDiagnosticArtifactKey::new(&key);
        let producer = NativeDiagnosticProducerIdentity::new(raw, dimensions());
        let source = NativeSourceId::from_index(0).unwrap();
        let definition = NativeDiagnosticRecord::Definition(NativeDefinitionDiagnostic {
            definition: NativeDiagnosticDefinition::static_artifact(
                raw,
                key.digest(),
                NativeFunctionIdentity::new(7, NativeFunctionRole::Entry),
                vec![NativeDiagnosticMfa::new("probe", "run", 1, 7)],
            ),
            producer: producer.clone(),
            comparison_artifact: Some(artifact.clone()),
            backend: NativeDiagnosticBackend::Cranelift,
            recipe: NativeEmissionRecipe::Ordinary { entry_label: 7 },
            symbol: "dream_probe_run_1".to_owned(),
            catalog_entry: Some(0),
            sources: vec![NativeSourceSite::new(
                source,
                NativeSourceLocation::BeamInstruction { offset: 41 },
            )],
            decisions: Vec::new(),
            evidence: Box::new(NativeCompilerEvidence {
                raw_clif: NativeDiagnosticText::new("function u0:0() { return }"),
                canonical_clif: NativeDiagnosticText::new("function definition() { return }"),
                vcode: None,
                machine_code: NativeDiagnosticBytes::new(vec![0x90, 0xc3]),
                placement: NativeCodePlacement::ObjectSection {
                    section: ".text.probe".to_owned(),
                    offset: 0,
                },
                source_ranges: vec![NativeMachineSourceRange {
                    start: 0,
                    end: 2,
                    source,
                }],
                frame_to_fp_offset: 0,
                alignment: 16,
                relocations: Vec::new(),
            }),
        });
        let rejection = NativeDiagnosticRecord::Rejection(NativeRejectionDiagnostic {
            raw_beam: raw,
            producer,
            comparison_artifact: Some(artifact),
            backend: NativeDiagnosticBackend::Cranelift,
            product: NativeDiagnosticProduct::StaticArtifact(key.digest()),
            entry_label: 7,
            navigation: vec![NativeDiagnosticMfa::new("probe", "run", 1, 7)],
            phase: NativeRejectionPhase::Lowering,
            reason: NativeRejectionReason::UnsupportedOpcode,
            detail: "unsupported opcode: probe".to_owned(),
            source: Some(NativeSourceLocation::BeamInstruction { offset: 41 }),
        });
        (definition, rejection)
    }

    fn assert_no_temporaries(path: &Path) {
        for entry in fs::read_dir(path).unwrap() {
            let name = entry.unwrap().file_name();
            assert!(!name.to_string_lossy().starts_with(".dreamndg-tmp-"));
        }
    }

    #[test]
    fn names_are_deterministic_safe_and_separate_definitions_from_rejections() {
        let (definition, rejection) = records();
        let first = native_diagnostic_file_name(&definition).unwrap();
        let second = native_diagnostic_file_name(&definition).unwrap();
        let rejected = native_diagnostic_file_name(&rejection).unwrap();

        assert_eq!(first, second);
        assert_ne!(first, rejected);
        assert!(first.as_str().starts_with("definition-v1-b"));
        assert!(first.as_str().ends_with("-e00000007-r00.ndg"));
        assert!(rejected.as_str().starts_with("rejection-v1-b"));
        assert!(rejected.as_str().ends_with("-e00000007.ndg"));
        assert!(first.as_str().len() <= NATIVE_DIAGNOSTIC_STORAGE_MAX_FILE_NAME_BYTES);
        assert!(first.as_str().bytes().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-' || byte == b'.'
        }));
    }

    #[test]
    fn live_comparison_identity_prevents_ambiguous_names() {
        let (mut first, _) = records();
        let NativeDiagnosticRecord::Definition(record) = &mut first else {
            unreachable!();
        };
        let raw = record.producer.raw_beam();
        let function = record.definition.shared().function();
        record.definition = NativeDiagnosticDefinition::live_jit(
            BeamSourceIdentity::RawBeam(raw),
            function,
            record.definition.navigation().to_vec(),
        );
        record.catalog_entry = None;
        record.evidence.placement = NativeCodePlacement::LiveAddress(0x1234_5000);
        let first_name = native_diagnostic_file_name(&first).unwrap();

        let mut second = first.clone();
        let NativeDiagnosticRecord::Definition(record) = &mut second else {
            unreachable!();
        };
        let mut comparison_dimensions = dimensions();
        comparison_dimensions.codegen.optimization_level = "none".to_owned();
        let comparison =
            PersistentArtifactKey::try_new(BeamSourceIdentity::RawBeam(raw), comparison_dimensions)
                .unwrap();
        record.comparison_artifact = Some(NativeDiagnosticArtifactKey::new(&comparison));
        let second_name = native_diagnostic_file_name(&second).unwrap();

        assert_ne!(first_name, second_name);
    }

    #[test]
    fn opening_does_not_create_and_creation_is_explicit() {
        let parent = tempfile::tempdir().unwrap();
        let root = parent.path().join("nested").join("diagnostics");

        assert!(matches!(
            NativeDiagnosticDirectory::open(&root),
            Err(NativeDiagnosticStorageError::InspectDirectory { .. })
        ));
        assert!(!root.exists());
        let directory = NativeDiagnosticDirectory::create(&root).unwrap();
        assert_eq!(directory.path(), root);
        assert!(root.is_dir());
    }

    #[test]
    fn identical_retry_is_idempotent_and_each_file_is_one_canonical_record() {
        let root = tempfile::tempdir().unwrap();
        let directory = NativeDiagnosticDirectory::open(root.path()).unwrap();
        let (definition, _) = records();

        let created = directory.persist(&definition).unwrap();
        let retried = directory.persist(&definition).unwrap();
        assert_eq!(created.status(), NativeDiagnosticWriteStatus::Created);
        assert_eq!(
            retried.status(),
            NativeDiagnosticWriteStatus::AlreadyPresent
        );
        assert_eq!(created.path(), retried.path());
        let stored = fs::read(created.path()).unwrap();
        assert_eq!(stored, definition.canonical_bytes().unwrap());
        assert_eq!(NativeDiagnosticRecord::decode(&stored).unwrap(), definition);
        assert_eq!(fs::read_dir(root.path()).unwrap().count(), 1);
        assert_no_temporaries(root.path());
    }

    #[test]
    fn conflicting_payload_for_one_identity_fails_closed_and_keeps_original() {
        let root = tempfile::tempdir().unwrap();
        let directory = NativeDiagnosticDirectory::open(root.path()).unwrap();
        let (definition, _) = records();
        let created = directory.persist(&definition).unwrap();
        let original = fs::read(created.path()).unwrap();
        let mut conflict = definition.clone();
        let NativeDiagnosticRecord::Definition(record) = &mut conflict else {
            unreachable!();
        };
        record.evidence.raw_clif = NativeDiagnosticText::new("function changed() { return }");

        assert!(matches!(
            directory.persist(&conflict),
            Err(NativeDiagnosticStorageError::ConflictingIdentity { .. })
        ));
        assert_eq!(fs::read(created.path()).unwrap(), original);
        assert_eq!(fs::read_dir(root.path()).unwrap().count(), 1);
        assert_no_temporaries(root.path());
    }

    #[test]
    fn non_file_at_one_identity_is_an_ambiguous_duplicate() {
        let root = tempfile::tempdir().unwrap();
        let directory = NativeDiagnosticDirectory::open(root.path()).unwrap();
        let (definition, _) = records();
        let name = native_diagnostic_file_name(&definition).unwrap();
        fs::create_dir(root.path().join(name.as_str())).unwrap();

        assert!(matches!(
            directory.persist(&definition),
            Err(NativeDiagnosticStorageError::AmbiguousExistingPath { .. })
        ));
        assert_no_temporaries(root.path());
    }

    #[test]
    fn invalid_record_creates_no_partial_or_temporary_file() {
        let root = tempfile::tempdir().unwrap();
        let directory = NativeDiagnosticDirectory::open(root.path()).unwrap();
        let (mut definition, _) = records();
        let NativeDiagnosticRecord::Definition(record) = &mut definition else {
            unreachable!();
        };
        record.symbol.clear();

        assert!(matches!(
            directory.persist(&definition),
            Err(NativeDiagnosticStorageError::InvalidRecord(_))
        ));
        assert_eq!(fs::read_dir(root.path()).unwrap().count(), 0);
    }
}
