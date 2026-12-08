//! Runtime code search path: resolve a module name to a `.beam` on disk.
//!
//! The code search path is DREAM's equivalent of OTP's `code:get_path/0`: an
//! ordered list of `ebin` directories scanned front-to-back, where the first
//! directory holding `<module>.beam` resolves the module.
//!
//! # Path-source precedence
//!
//! Highest precedence wins: the first directory in the path that holds
//! `<module>.beam` resolves the module. [`CodePath::from_sources`] assembles
//! the path in this order:
//!
//! 1. `-pa` directories.
//! 2. `dreamvm.toml` `[project] code_paths`.
//! 3. The bundled applications of an assembled executable.
//! 4. The `.boot` script's `{path, [Dir]}` directories, or the `-path`
//!    directories that replace them.
//! 5. `ERL_LIBS` (`lib/*/ebin` of each entry), then the OTP root's own
//!    libraries, then `.`.
//! 6. `-pz` directories.
//!
//! This is the path OTP's code server builds in interactive mode: DREAM hands
//! it sources 2 and 3 as `-pa` flags below the command line's own. In embedded
//! mode the path is what `init` gave the loader, so step 5 is left out, nothing
//! is checked or merged, and `-path` is the whole path. See [`CodePathMode`].
//!
//! `code:add_patha/1` prepends and `code:add_pathz/1` appends at runtime.
//!
//! `which` returning the first match mirrors OTP's `code:which/1`, which walks
//! the path front-to-back through `where_is_file/2` and stops at the first
//! directory that contains the file.
//!
//! # ERL_LIBS handling
//!
//! `ERL_LIBS` is a platform-separated list of library directories (`:` on Unix
//! and `;` on Windows). Each library directory contributes the `ebin` of the
//! highest version of each application, if that version supplies one.

use std::collections::HashMap;
use std::ffi::{OsStr, OsString};
use std::fmt;
use std::io::{self, Cursor};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

use dreamvm_resources::process_exit::{ProcessExitCleanup, register};
use erly_symbols::Atom;
use sha2::{Digest, Sha256};

use crate::archive_entry::{ArchiveEntryReadError, read_archive_entry};
use crate::bundle::ez_archive;

/// The OTP object-file extension (`code:objfile_extension/0` -> `".beam"`).
pub const OBJFILE_EXTENSION: &str = ".beam";

/// The kind of backing source that failed while resolving a module.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModuleSourceKind {
    /// An ordinary file below a code-path directory.
    Filesystem,
    /// An OTP application archive (`.ez`).
    EzArchive,
    /// The ZIP payload of an escript registered as the primary archive.
    PrimaryArchive,
    /// An immutable archive embedded in the Rust executable.
    EmbeddedArchive,
}

impl fmt::Display for ModuleSourceKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Filesystem => "filesystem",
            Self::EzArchive => ".ez archive",
            Self::PrimaryArchive => "primary archive",
            Self::EmbeddedArchive => "embedded archive",
        })
    }
}

/// A stable category for a module-source read failure.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModuleReadErrorKind {
    /// An operating-system I/O failure. The standard error kind is preserved.
    Io(io::ErrorKind),
    /// The source is not a valid ZIP archive, or a bounded entry read
    /// rejected it: the entry's declared or inflated size exceeds the
    /// archive-entry cap, or reserving the entry buffer failed locally.
    /// The exact reason is always retained in [`ModuleReadError::detail`].
    InvalidArchive,
    /// The ZIP archive uses a feature DREAM's reader does not support.
    UnsupportedArchive,
    /// The source could not be used because its shared reader was unavailable.
    Unavailable,
}

/// A source failure encountered while resolving a module from the code path.
///
/// Absence is not an error: [`CodePath::resolve_module`] returns `Ok(None)`
/// when every path entry is a clean miss. This type is reserved for a source
/// that exists but cannot be read or decoded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModuleReadError {
    /// The kind of source that failed.
    pub source_kind: ModuleSourceKind,
    /// The real filesystem path or embedded virtual root of the source.
    pub path: PathBuf,
    /// The ZIP entry being read, when the source is an archive.
    pub entry: Option<String>,
    /// A stable error category, including the OS error kind when available.
    pub kind: ModuleReadErrorKind,
    /// The underlying diagnostic for logs and developer-facing errors.
    pub detail: String,
}

impl fmt::Display for ModuleReadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "failed to read module from {} {}",
            self.source_kind,
            self.path.display()
        )?;
        if let Some(entry) = &self.entry {
            write!(f, " (entry {entry})")?;
        }
        write!(f, ": {}", self.detail)
    }
}

impl std::error::Error for ModuleReadError {}

impl ModuleReadError {
    pub(crate) fn io(
        source_kind: ModuleSourceKind,
        path: impl Into<PathBuf>,
        entry: Option<String>,
        error: &io::Error,
    ) -> Self {
        Self {
            source_kind,
            path: path.into(),
            entry,
            kind: ModuleReadErrorKind::Io(error.kind()),
            detail: error.to_string(),
        }
    }

    pub(crate) fn archive(
        source_kind: ModuleSourceKind,
        path: impl Into<PathBuf>,
        entry: Option<String>,
        error: zip::result::ZipError,
    ) -> Self {
        let kind = match &error {
            zip::result::ZipError::Io(error) => ModuleReadErrorKind::Io(error.kind()),
            zip::result::ZipError::InvalidArchive(_) => ModuleReadErrorKind::InvalidArchive,
            zip::result::ZipError::UnsupportedArchive(_) => ModuleReadErrorKind::UnsupportedArchive,
            zip::result::ZipError::FileNotFound => ModuleReadErrorKind::InvalidArchive,
        };
        Self {
            source_kind,
            path: path.into(),
            entry,
            kind,
            detail: error.to_string(),
        }
    }

    pub(crate) fn unavailable(
        source_kind: ModuleSourceKind,
        path: impl Into<PathBuf>,
        entry: Option<String>,
        detail: impl Into<String>,
    ) -> Self {
        Self {
            source_kind,
            path: path.into(),
            entry,
            kind: ModuleReadErrorKind::Unavailable,
            detail: detail.into(),
        }
    }

    pub(crate) fn archive_entry_read(
        source_kind: ModuleSourceKind,
        path: impl Into<PathBuf>,
        entry: Option<String>,
        error: &ArchiveEntryReadError,
    ) -> Self {
        if let ArchiveEntryReadError::Io(error) = error {
            return Self::io(source_kind, path, entry, error);
        }
        Self {
            source_kind,
            path: path.into(),
            entry,
            kind: ModuleReadErrorKind::InvalidArchive,
            detail: error.to_string(),
        }
    }
}

/// One self-consistent module resolution: the source name and bytes read from it.
#[derive(Debug, Clone)]
pub struct ResolvedModule {
    /// Real or virtual filename used to identify the loaded code.
    pub filename: PathBuf,
    /// Raw `.beam` bytes read from `filename`.
    pub bytes: Vec<u8>,
}

impl ResolvedModule {
    /// Construct a resolution result from its filename and bytes.
    pub fn raw(filename: PathBuf, bytes: Vec<u8>) -> Self {
        Self { filename, bytes }
    }
}

impl PartialEq for ResolvedModule {
    fn eq(&self, other: &Self) -> bool {
        self.filename == other.filename && self.bytes == other.bytes
    }
}

impl Eq for ResolvedModule {}

/// Files materialized for one code path's embedded archives.
///
/// OTP's non-raw `file:open/2` returns a device process backed by a host file.
/// DREAM keeps that protocol intact by giving an embedded resource a temporary
/// host path. The store is lazy so a VM that never opens an embedded resource
/// creates no directory, and it is shared by `CodePath` clones so a temporary
/// path stays valid for the lifetime of that VM's resolver.
#[derive(Debug, Default)]
struct EmbeddedMaterializationStore {
    state: Mutex<Option<EmbeddedMaterializationState>>,
    hard_exit_registered: OnceLock<()>,
}

#[derive(Debug)]
struct EmbeddedMaterializationState {
    root: tempfile::TempDir,
    files: HashMap<PathBuf, MaterializedFile>,
    next_file_id: u64,
}

#[derive(Debug)]
struct MaterializedFile {
    digest: [u8; 32],
    path: PathBuf,
}

impl EmbeddedMaterializationStore {
    fn materialize(self: &Arc<Self>, virtual_path: &Path, bytes: &[u8]) -> io::Result<PathBuf> {
        let digest: [u8; 32] = Sha256::digest(bytes).into();
        let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        if state.is_none() {
            // Register before creating OS state so a concurrent hard exit
            // cannot observe the directory without also seeing its cleanup.
            if self.hard_exit_registered.set(()).is_ok() {
                register(self);
            }
            *state = Some(EmbeddedMaterializationState {
                root: tempfile::Builder::new()
                    .prefix("dreamvm-embedded-files-")
                    .tempdir()?,
                files: HashMap::new(),
                next_file_id: 0,
            });
        }
        let state = state.as_mut().expect("materialization state initialized");

        if let Some(existing) = state.files.get(virtual_path)
            && existing.digest == digest
        {
            return Ok(existing.path.clone());
        }

        let file_id = state.next_file_id;
        let next_file_id = file_id
            .checked_add(1)
            .ok_or_else(|| io::Error::other("embedded materialization file id space exhausted"))?;
        // A generated ASCII leaf avoids platform-specific invalid characters,
        // path-length limits, and collisions between equal basenames.
        let path = state.root.path().join(format!("file-{file_id:016x}"));
        std::fs::write(&path, bytes)?;
        state.next_file_id = next_file_id;
        state.files.insert(
            virtual_path.to_path_buf(),
            MaterializedFile {
                digest,
                path: path.clone(),
            },
        );
        Ok(path)
    }

    fn cleanup(&self) {
        let state = self
            .state
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .take();
        if let Some(state) = state {
            let _ = state.root.close();
        }
    }
}

impl ProcessExitCleanup for EmbeddedMaterializationStore {
    fn cleanup_before_process_exit(&self) {
        self.cleanup();
    }
}

/// The cached, parsed-once ZIP reader over a primary archive.
type CachedPrimaryArchive = zip::ZipArchive<Cursor<Arc<[u8]>>>;

#[derive(Debug, Clone, PartialEq, Eq)]
struct CachedPrimaryArchiveError {
    kind: ModuleReadErrorKind,
    detail: String,
}

/// A registered primary escript archive with a shared parsed ZIP directory.
#[derive(Clone)]
pub struct PrimaryArchive {
    path: PathBuf,
    bytes: Arc<[u8]>,
    archive: Arc<OnceLock<Result<CachedPrimaryArchive, CachedPrimaryArchiveError>>>,
}

impl PrimaryArchive {
    /// Build a primary archive from an archive path and raw ZIP bytes.
    pub fn new(path: PathBuf, bytes: Arc<[u8]>) -> Self {
        Self {
            path,
            bytes,
            archive: Arc::new(OnceLock::new()),
        }
    }

    /// The filesystem path to the primary archive file.
    pub fn path(&self) -> &Path {
        &self.path
    }

    fn parse_source_archive(&self) -> Result<CachedPrimaryArchive, CachedPrimaryArchiveError> {
        // The ZIP reader owns the framing: it locates the central directory
        // by scanning backward for the end-of-central-directory record and
        // derives the archive offset from it, so an escript header before
        // the ZIP is ignored and an otherwise valid empty ZIP (end record
        // only, whatever its comment holds) is read in place.
        let cursor = Cursor::new(Arc::clone(&self.bytes));
        zip::ZipArchive::new(cursor).map_err(|error| {
            let kind = match &error {
                zip::result::ZipError::Io(error) => ModuleReadErrorKind::Io(error.kind()),
                zip::result::ZipError::InvalidArchive(_) => ModuleReadErrorKind::InvalidArchive,
                zip::result::ZipError::UnsupportedArchive(_) => {
                    ModuleReadErrorKind::UnsupportedArchive
                }
                zip::result::ZipError::FileNotFound => ModuleReadErrorKind::InvalidArchive,
            };
            CachedPrimaryArchiveError {
                kind,
                detail: error.to_string(),
            }
        })
    }

    fn get_archive(&self) -> Result<CachedPrimaryArchive, CachedPrimaryArchiveError> {
        self.archive
            .get_or_init(|| self.parse_source_archive())
            .clone()
    }

    fn with_archive<R>(&self, f: impl FnOnce(&mut CachedPrimaryArchive) -> Option<R>) -> Option<R> {
        let mut archive = self.get_archive().ok()?;
        f(&mut archive)
    }

    pub(crate) fn read_entry(&self, entry_path: &str) -> Option<Vec<u8>> {
        let mut archive = self.get_archive().ok()?;
        let mut file = archive.by_name(entry_path).ok()?;
        let size = file.size();
        read_archive_entry(&mut file, size).ok()
    }

    pub(crate) fn read_entry_typed(
        &self,
        entry_path: &str,
    ) -> Result<Option<Vec<u8>>, ModuleReadError> {
        let mut archive = self.get_archive().map_err(|error| ModuleReadError {
            source_kind: ModuleSourceKind::PrimaryArchive,
            path: self.path.clone(),
            entry: Some(entry_path.to_string()),
            kind: error.kind,
            detail: error.detail,
        })?;
        let mut file = match archive.by_name(entry_path) {
            Ok(file) => file,
            Err(zip::result::ZipError::FileNotFound) => return Ok(None),
            Err(error) => {
                return Err(ModuleReadError::archive(
                    ModuleSourceKind::PrimaryArchive,
                    &self.path,
                    Some(entry_path.to_string()),
                    error,
                ));
            }
        };
        let size = file.size();
        let bytes = read_archive_entry(&mut file, size).map_err(|error| {
            ModuleReadError::archive_entry_read(
                ModuleSourceKind::PrimaryArchive,
                &self.path,
                Some(entry_path.to_string()),
                &error,
            )
        })?;
        Ok(Some(bytes))
    }

    pub(crate) fn enumerate_ebin_dirs(&self) -> Vec<String> {
        self.with_archive(|zip| Some(collect_ebin_dirs_from_names(zip.file_names())))
            .unwrap_or_default()
    }
}

impl PartialEq for PrimaryArchive {
    fn eq(&self, other: &Self) -> bool {
        self.path == other.path && self.bytes == other.bytes
    }
}

impl Eq for PrimaryArchive {}

impl fmt::Debug for PrimaryArchive {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PrimaryArchive")
            .field("path", &self.path)
            .field("bytes_len", &self.bytes.len())
            .finish()
    }
}

/// The runtime code search path: an ordered list of `ebin` directories.
///
/// Module resolution walks the list front-to-back; the first directory that
/// holds `<module>.beam` wins. Order encodes precedence (see module docs).
///
/// Optionally holds a primary archive: the bytes of an escript ZIP file,
/// together with the escript's absolute filesystem path. When set, any code
/// path entry that starts with that path is resolved by reading from the
/// in-memory zip rather than the filesystem. This is the DREAM equivalent of
/// `erl_prim_loader`'s `primary_archive` state: OTP stores the open `PrimZip`
/// handle and the escript path in its process dictionary, while DREAM stores
/// the immutable ZIP bytes and shares the parsed directory across lookups.
///
/// Publish disk `.ez` archive updates by atomically replacing the file.
/// The bounded snapshot cache checks mtime and length, and also file identity
/// and change time on Unix. Concurrent in-place writes can invalidate a read.
#[derive(Clone)]
pub struct CodePath {
    /// `ebin` directories in precedence order (front = highest precedence).
    dirs: Vec<PathBuf>,
    /// `Some` once the modules OTP builds into its emulator are restricted to
    /// the inner directory (`None`: the runtime has none), ahead of `dirs`.
    preloaded_dir: Option<Option<PathBuf>>,
    /// The escript primary archive, if one has been registered via
    /// `erl_prim_loader:set_primary_archive/4`.
    primary_archive: Option<PrimaryArchive>,
    /// Immutable ZIP-backed trees, in registration order. OTP, Elixir, and
    /// assembled applications use disjoint virtual roots and share this one
    /// resolver path.
    embedded_archives: Vec<crate::EmbeddedArchive>,
    /// Additional files in an existing code-path directory.
    supplemental_archive: Option<crate::EmbeddedArchive>,
    /// Lazy disk backing for callers that request a host path for a resource.
    /// Clones share the store.
    materializations: Arc<EmbeddedMaterializationStore>,
    /// Bounded cache of parsed `.ez` snapshots shared by clones.
    archives: Arc<ez_archive::ArchiveCache>,
}

impl Default for CodePath {
    fn default() -> Self {
        Self {
            dirs: Vec::new(),
            preloaded_dir: None,
            primary_archive: None,
            embedded_archives: Vec::new(),
            supplemental_archive: None,
            materializations: Arc::new(EmbeddedMaterializationStore::default()),
            archives: Arc::new(ez_archive::ArchiveCache::default()),
        }
    }
}

impl fmt::Debug for CodePath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CodePath")
            .field("dirs", &self.dirs)
            .field("preloaded_dir", &self.preloaded_dir)
            .field("primary_archive", &self.primary_archive)
            .field("embedded_archives", &self.embedded_archives)
            .field("supplemental_archive", &self.supplemental_archive)
            .finish()
    }
}

impl PartialEq for CodePath {
    fn eq(&self, other: &Self) -> bool {
        // Accelerator attachment deliberately does not affect code-path
        // identity: accepted and fallback loading have identical semantics.
        self.dirs == other.dirs
            && self.preloaded_dir == other.preloaded_dir
            && self.primary_archive == other.primary_archive
            && self.embedded_archives == other.embedded_archives
            && self.supplemental_archive == other.supplemental_archive
    }
}

impl Eq for CodePath {}

/// How OTP's code server forms its path at startup (`code_server:init/3`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum CodePathMode {
    /// Merge the library directories in and drop directories that do not exist.
    #[default]
    Interactive,
    /// Use the boot loader's path as it is.
    Embedded,
}

/// The set of path sources that feed [`CodePath::from_sources`].
///
/// Each field carries the directories from one source, the one to search first
/// leading. Precedence between sources is fixed by the assembly order in
/// `from_sources` (see module docs).
#[derive(Debug, Clone, Default)]
pub struct CodePathSources {
    /// Whether the path is formed as for `-mode interactive` or `-mode embedded`.
    pub mode: CodePathMode,
    /// `-pa` directories.
    pub pa: Vec<PathBuf>,
    /// `-pz` directories.
    pub pz: Vec<PathBuf>,
    /// The `-path` directories, which replace `boot_paths`.
    pub explicit_path: Option<Vec<PathBuf>>,
    /// The raw `ERL_LIBS` environment value, if set.
    ///
    /// Each entry is a *library* directory; its `<app>/ebin` children are
    /// added (OTP `get_user_lib_dirs_1/1`). The platform path separator is
    /// used, matching OTP.
    pub erl_libs: Option<OsString>,
    /// The `ebin` directories under the OTP root's `lib`.
    pub otp_lib_paths: Vec<PathBuf>,
    /// `dreamvm.toml` `[project] code_paths` (each is an `ebin` directory).
    pub dream_toml_paths: Vec<PathBuf>,
    /// The virtual `ebin` directories of bundled applications.
    pub bundled_paths: Vec<PathBuf>,
    /// `.boot` / `.script` `{path, [Dir]}` directives (each is an `ebin` dir).
    pub boot_paths: Vec<PathBuf>,
}

/// Resolved `(filename, bytes)` pair borrowing uncompressed embedded slices directly.
pub type BorrowedResolvedModule<'a> = (PathBuf, std::borrow::Cow<'a, [u8]>);

impl CodePath {
    /// An empty code path. Resolves nothing until directories are added.
    pub fn new() -> Self {
        Self::default()
    }

    /// Build a code path directly from an ordered directory list.
    ///
    /// The first directory has the highest precedence. Used by tests and by
    /// callers that have already assembled the order themselves.
    pub fn from_dirs(dirs: impl IntoIterator<Item = PathBuf>) -> Self {
        Self {
            dirs: dirs.into_iter().collect(),
            ..Self::default()
        }
    }

    /// Build a code path from OTP-style library directories alone.
    ///
    /// Each entry contains application directories such as
    /// `<library>/<app>/ebin`; it is not itself an `ebin` directory. The
    /// working directory is not searched.
    pub fn from_library_dirs(library_dirs: &[PathBuf]) -> Self {
        let archives = Arc::new(ez_archive::ArchiveCache::default());
        let dirs = expand_library_dirs(library_dirs, &archives);
        Self {
            archives,
            ..Self::from_dirs(dirs)
        }
    }

    /// Assemble a code path from the OTP precedence of sources.
    ///
    /// See the module docs for the order. `ERL_LIBS` entries are expanded to
    /// their `<app>/ebin` children that exist on disk, matching OTP's
    /// `get_user_lib_dirs_1/1`.
    ///
    /// Interactive mode drops directories that do not exist, as OTP does:
    /// `code_server:strip_path/2` filters the boot path through `check_path/1`,
    /// and `-pa` / `-pz` reach the path through `code_server:add_path/6`, which
    /// returns `{error, bad_directory}` without touching the path when
    /// `check_path/1` rejects the directory. A `.ez` archive entry counts as
    /// existing, so `-pa /lib/app-1.0.ez/app-1.0/ebin` survives exactly as it
    /// does in OTP, and so does a directory of the embedded runtimes, whose
    /// archives are registered after assembly.
    pub fn from_sources(sources: &CodePathSources) -> Self {
        // One bounded archive cache answers the startup admission probes and
        // the library expansion, then becomes the code path's own cache so
        // runtime lookups reuse the containers already parsed.
        let archives = Arc::new(ez_archive::ArchiveCache::default());
        let dirs = match sources.mode {
            CodePathMode::Embedded => embedded_mode_dirs(sources),
            CodePathMode::Interactive => interactive_mode_dirs(sources, &archives),
        };
        Self {
            archives,
            ..Self::from_dirs(dirs)
        }
    }

    /// Read the modules OTP builds into its emulator
    /// ([`OTP_PRELOADED_MODULES`](crate::OTP_PRELOADED_MODULES)) from `dir`,
    /// the runtime's `erts-<vsn>/ebin`, and nowhere else. Nothing on the path
    /// can then replace one, as in OTP, even one that `dir` lacks, or when
    /// the runtime has no such directory (`None`).
    pub fn set_preloaded_dir(&mut self, dir: Option<PathBuf>) {
        self.preloaded_dir = Some(dir);
    }

    /// Whether `module` is read only from the
    /// [preloaded](Self::set_preloaded_dir) directory.
    pub fn is_preloaded(&self, module: &str) -> bool {
        self.preloaded_dir.is_some() && crate::OTP_PRELOADED_MODULES.contains(&module)
    }

    /// The directories and the primary archive that can supply `module`.
    fn module_sources(&self, module: &str) -> (&[PathBuf], Option<&PrimaryArchive>) {
        match &self.preloaded_dir {
            Some(dir) if self.is_preloaded(module) => (dir.as_slice(), None),
            _ => (&self.dirs, self.primary_archive.as_ref()),
        }
    }

    /// Register an immutable archive under its virtual root.
    ///
    /// Re-registering the same root replaces its handle in place, preserving
    /// archive order and code-path precedence.
    pub fn add_embedded_archive(&mut self, embedded: crate::EmbeddedArchive) {
        if let Some(existing) = self
            .embedded_archives
            .iter_mut()
            .find(|existing| existing.root() == embedded.root())
        {
            *existing = embedded;
        } else {
            self.embedded_archives.push(embedded);
        }
    }

    /// Supplies files alongside an existing code directory. The archive owns
    /// only its files, and its root is not added to the search path.
    pub fn set_supplemental_archive(&mut self, archive: crate::EmbeddedArchive) {
        self.supplemental_archive = Some(archive);
    }

    /// Every registered embedded archive in lookup order.
    pub fn embedded_archives(&self) -> impl Iterator<Item = &crate::EmbeddedArchive> {
        self.embedded_archives
            .iter()
            .chain(&self.supplemental_archive)
    }

    /// Return the embedded OTP archive if one is registered under [`crate::EMBEDDED_OTP_ROOT`].
    pub fn embedded_otp_archive(&self) -> Option<&crate::EmbeddedArchive> {
        self.embedded_archives()
            .find(|archive| archive.root() == crate::EMBEDDED_OTP_ROOT)
    }

    /// Read a file (e.g. a `.app` resource, a `priv/` data file, or an
    /// `include/` header) from whichever embedded archive owns `path`,
    /// borrowing zero-copy when stored uncompressed.
    pub fn embedded_read_file_cow<'a>(
        &'a self,
        path: &std::path::Path,
    ) -> Option<std::borrow::Cow<'a, [u8]>> {
        self.embedded_archives().find_map(|e| e.read_file_cow(path))
    }

    /// Read a file (e.g. a `.app` resource, a `priv/` data file, or an
    /// `include/` header) from whichever embedded archive owns `path`, or `None`
    /// when no embedded archive owns it.
    pub fn embedded_read_file(&self, path: &std::path::Path) -> Option<Vec<u8>> {
        self.embedded_read_file_cow(path)
            .map(std::borrow::Cow::into_owned)
    }

    /// Give an embedded file a host path for a caller that needs a disk file.
    ///
    /// The first open writes the archive bytes beneath a lazy per-code-path
    /// temporary directory. Later opens of the same content reuse the path.
    /// Replacing an archive entry with different bytes creates a new path so an
    /// already-open file keeps its original contents. The store never rewrites
    /// a path it has issued, and cache hits return the issued host path without
    /// re-reading disk; callers must treat materialized files as read-only and
    /// preserve them until the last clone of this code path is dropped.
    ///
    /// Returns `Ok(None)` when no registered embedded archive contains `path`.
    ///
    /// # Errors
    ///
    /// Returns the underlying [`io::Error`] when the temporary directory or
    /// the materialized file cannot be created or written.
    pub fn materialize_embedded_file(&self, path: &Path) -> io::Result<Option<PathBuf>> {
        let Some(bytes) = self.embedded_read_file(path) else {
            return Ok(None);
        };
        self.materializations.materialize(path, &bytes).map(Some)
    }

    /// List the immediate children of the virtual directory `path` from
    /// whichever embedded archive owns it (the `erl_prim_loader:list_dir/1`
    /// shape), or `None` when no embedded archive owns it.
    pub fn embedded_list_dir(&self, path: &std::path::Path) -> Option<Vec<String>> {
        let mut names = self
            .embedded_archives
            .iter()
            .find_map(|e| e.list_dir(path))?;
        for name in self.supplemental_dir_entries(path) {
            if !names.contains(&name) {
                names.push(name);
            }
        }
        Some(names)
    }

    /// Extra entries to merge into the existing directory listing.
    pub fn supplemental_dir_entries(&self, path: &Path) -> Vec<String> {
        self.supplemental_archive
            .as_ref()
            .and_then(|archive| archive.list_dir(path))
            .unwrap_or_default()
    }

    /// List a directory owned by an embedded, primary, or `.ez` archive.
    ///
    /// The outer option distinguishes a host path from a virtual archive
    /// path. The inner option distinguishes an archive directory from a path
    /// without either a directory entry or members beneath it.
    pub fn loader_virtual_list_dir(&self, path: &Path) -> Option<Option<Vec<String>>> {
        if self.embedded_owns(path) {
            return Some(self.embedded_list_dir(path));
        }
        if let Some(archive) = &self.primary_archive
            && let Ok(suffix) = path.strip_prefix(archive.path())
        {
            let names = archive.with_archive(|zip| {
                archive_list_dir_from_zip(zip, suffix.to_string_lossy().as_ref())
            });
            return Some(names);
        }
        ez_archive::archive_split(path).map(|_| ez_archive::archive_list_dir(&self.archives, path))
    }

    /// Read the exact metadata available for a virtual file or directory from
    /// whichever embedded archive owns `path`.
    pub fn embedded_metadata(&self, path: &std::path::Path) -> Option<crate::EmbeddedFileMetadata> {
        self.embedded_archives
            .iter()
            .find_map(|e| e.metadata(path))
            .or_else(|| self.supplemental_file_metadata(path))
    }

    fn supplemental_file_metadata(&self, path: &Path) -> Option<crate::EmbeddedFileMetadata> {
        self.supplemental_archive
            .as_ref()?
            .metadata(path)
            .filter(|entry| entry.file_type == crate::EmbeddedFileType::Regular)
    }

    /// True when `path` is in an embedded namespace or is a supplemental file.
    pub fn embedded_owns(&self, path: &std::path::Path) -> bool {
        self.embedded_archives.iter().any(|e| e.owns(path))
            || self.supplemental_file_metadata(path).is_some()
    }

    /// Register an escript primary archive.
    ///
    /// `archive_path` is the absolute path to the escript file; `bytes` is the
    /// raw file content (an escript header optionally followed by the ZIP).
    /// The ZIP reader locates the central directory on its own and derives
    /// the archive offset from it, so the leading header needs no local
    /// framing knowledge and an archive without any member entry is still a
    /// valid, empty archive. The parsed directory is cached and shared by
    /// every later lookup on this code path and its clones.
    ///
    /// Mirrors OTP's `erl_prim_loader:prim_set_primary_archive/5`, which
    /// stores the open `PrimZip` handle keyed by the archive file path.
    pub fn set_primary_archive(&mut self, archive_path: PathBuf, bytes: Vec<u8>) {
        self.primary_archive = Some(PrimaryArchive::new(archive_path, Arc::from(bytes)));
    }

    /// Clear the primary archive (undo a previous `set_primary_archive`).
    ///
    /// Mirrors OTP's `prim_set_primary_archive/5` with `undefined` args, which
    /// closes the open `PrimZip` and sets `primary_archive` to `undefined`.
    pub fn clear_primary_archive(&mut self) {
        self.primary_archive = None;
    }

    /// Return the absolute path of the registered primary archive, if any.
    pub fn primary_archive_path(&self) -> Option<&Path> {
        self.primary_archive.as_ref().map(|a| a.path())
    }

    /// Enumerate the `<app>/ebin` directory names inside the primary archive.
    ///
    /// Scans the ZIP central directory for entries of the form `<app>/ebin/`
    /// (or `<app>/ebin/<anything>`) and collects the unique `<app>/ebin`
    /// prefix strings. The list is returned in sorted order (deterministic).
    ///
    /// Mirrors OTP's `erl_prim_loader:load_prim_archive/3`, which uses a fold
    /// over the zip with reversed-component matching. DREAM uses a forward
    /// string scan with the same semantics.
    pub fn enumerate_archive_ebin_dirs(&self) -> Vec<String> {
        let Some(archive) = &self.primary_archive else {
            return Vec::new();
        };
        archive.enumerate_ebin_dirs()
    }

    /// Try to read a `.beam` file from the primary archive.
    ///
    /// `dir` is a code-path entry (may be a virtual path under the archive
    /// root); `module` is the bare module name.  Returns `None` if there is
    /// no primary archive, if `dir` does not live under the archive path, or
    /// if the entry is not found inside the ZIP.
    ///
    /// The virtual path convention matches `erl_prim_loader`'s primary archive
    /// resolution: `<archive_file>/<in_archive_ebin_dir>` is the virtual path
    /// stored in `CodePath::dirs`; DREAM splits at the archive boundary and
    /// reads the remainder from the ZIP.
    fn read_from_primary_archive(&self, dir: &Path, module: &str) -> Option<Vec<u8>> {
        let archive = self.primary_archive.as_ref()?;
        // `dir` must start with the archive path for it to be a virtual entry.
        let suffix = dir.strip_prefix(archive.path()).ok()?;
        let suffix_str = suffix.to_string_lossy();
        // Build the in-archive entry path: <suffix>/<module>.beam
        // suffix is e.g. "rebar/ebin" when the virtual dir is "<archive>/rebar/ebin".
        let entry = if suffix_str.is_empty() {
            format!("{module}.beam")
        } else {
            format!("{}/{module}.beam", suffix_str.trim_end_matches('/'))
        };
        archive.read_entry(&entry)
    }

    fn resolve_from_primary_archive(
        &self,
        dir: &Path,
        module: &str,
    ) -> Result<Option<Vec<u8>>, ModuleReadError> {
        let Some(archive) = self.primary_archive.as_ref() else {
            return Ok(None);
        };
        let Ok(suffix) = dir.strip_prefix(archive.path()) else {
            return Ok(None);
        };
        let suffix = suffix.to_string_lossy();
        let entry = if suffix.is_empty() {
            format!("{module}.beam")
        } else {
            format!("{}/{module}.beam", suffix.trim_end_matches('/'))
        };
        archive.read_entry_typed(&entry)
    }

    /// Read an arbitrary file from the primary archive given its virtual path.
    ///
    /// Unlike [`CodePath::resolve_module`], this serves *any* in-archive
    /// entry (e.g. a `.app` resource), not just `<module>.beam`. The
    /// `virtual_path` is the value [`CodePath::where_is_file`] returns for an
    /// archive-resident file: `<archive_file>/<in_archive_entry>` (for example
    /// `<escript>/rebar/ebin/rebar.app`). DREAM strips the archive-file prefix
    /// and reads the remainder from the ZIP central directory.
    ///
    /// Returns `None` if there is no primary archive, if `virtual_path` does
    /// not live under the archive path, or if the entry is absent from the ZIP.
    ///
    /// This is the read side of `erl_prim_loader:read_file/1` for the primary
    /// archive: OTP's `application_controller:prim_consult/1` resolves a `.app`
    /// via `code:where_is_file/1` then reads it through `erl_prim_loader`, which
    /// is archive-aware. DREAM routes the archive case here.
    pub fn read_file_from_primary_archive(&self, virtual_path: &Path) -> Option<Vec<u8>> {
        let archive = self.primary_archive.as_ref()?;
        let suffix = virtual_path.strip_prefix(archive.path()).ok()?;
        let entry = suffix.to_string_lossy();
        let entry = entry.trim_start_matches('/');
        if entry.is_empty() {
            return None;
        }
        archive.read_entry(entry)
    }

    /// Zero-copy virtual loader file read borrowing uncompressed embedded entries directly.
    #[must_use]
    pub fn read_loader_virtual_file_cow<'a>(
        &'a self,
        path: &Path,
    ) -> Option<std::borrow::Cow<'a, [u8]>> {
        self.read_file_from_primary_archive(path)
            .map(std::borrow::Cow::Owned)
            .or_else(|| self.embedded_read_file_cow(path))
            .or_else(|| {
                let (archive, entry) = ez_archive::archive_split(path)?;
                (!entry.is_empty())
                    .then(|| ez_archive::read_entry(&self.archives, &archive, &entry))
                    .flatten()
                    .map(std::borrow::Cow::Owned)
            })
    }

    /// Read one virtual loader filename from this immutable code-path state.
    ///
    /// A caller can clone the code path at admission and invoke this method on
    /// a blocking worker. The clone shares archive bytes, while the selected
    /// ordered path and archive registrations remain fixed for that request.
    #[must_use]
    pub fn read_loader_virtual_file(&self, path: &Path) -> Option<Vec<u8>> {
        self.read_loader_virtual_file_cow(path)
            .map(std::borrow::Cow::into_owned)
    }

    /// The current code path as an ordered slice (front = highest precedence).
    ///
    /// Mirrors OTP's `code:get_path/0`.
    pub fn get_path(&self) -> &[PathBuf] {
        &self.dirs
    }

    /// Whether `dir` names a directory this code path could load code from.
    ///
    /// This is OTP's `code_server:check_path/1` in its default `strict` mode
    /// (`init:code_path_choice/0` returns `strict` unless
    /// `-code_path_choice relaxed` is given): the entry is accepted exactly as
    /// stated when `code_server:is_dir/1` -- `erl_prim_loader:read_file_info/1`
    /// reporting `#file_info{type=directory}` -- says it is a directory.
    ///
    /// The BIF layer calls this to decide `code:add_path/1`,
    /// `code:add_paths/1`, and `code:set_path/1` outcomes. It is *not* applied
    /// by the path mutators themselves: a host installs an embedded runtime by
    /// pushing its virtual `ebin` entries and only then registering the archive
    /// that backs them, so a validating mutator would reject the very entries
    /// it is being handed.
    ///
    /// Because `erl_prim_loader` resolves archives transparently, every source
    /// this code path can serve counts: real directories, `.ez` archive
    /// interiors, registered embedded archives, and the escript primary
    /// archive. Registered embedded roots remain virtual namespaces and never
    /// fall back to host directories under the same prefix.
    pub fn is_valid_path_entry(&self, dir: &Path) -> bool {
        if self.embedded_owns(dir) {
            return self.embedded_archives().any(|archive| {
                matches!(
                    archive.metadata(dir),
                    Some(metadata) if metadata.file_type == crate::EmbeddedFileType::Directory
                )
            });
        }
        dir.is_dir()
            || ez_archive::archive_dir_exists(&self.archives, dir)
            || self.primary_archive_dir_exists(dir)
    }

    /// Whether `dir` is the primary archive's root or an interior directory.
    fn primary_archive_dir_exists(&self, dir: &Path) -> bool {
        let Some(archive) = self.primary_archive.as_ref() else {
            return false;
        };
        let Ok(suffix) = dir.strip_prefix(archive.path()) else {
            return false;
        };
        let suffix = suffix.to_string_lossy();
        let suffix = suffix.trim_end_matches('/');
        archive
            .with_archive(|zip| {
                let prefix = format!("{suffix}/");
                Some(suffix.is_empty() || zip.file_names().any(|name| name.starts_with(&prefix)))
            })
            .unwrap_or(false)
    }

    /// Prepend a directory to the path (highest precedence).
    ///
    /// Mirrors OTP's `code:add_patha/1` (the `-pa` flag maps here). If the
    /// directory is already present elsewhere in the path, it is moved to the
    /// front, matching OTP's de-duplication intent that a directory occurs at
    /// most once.
    pub fn add_patha(&mut self, dir: impl Into<PathBuf>) {
        let dir = dir.into();
        self.dirs.retain(|d| d != &dir);
        self.dirs.insert(0, dir);
    }

    /// Append a directory to the path (lowest precedence).
    ///
    /// Mirrors OTP's `code:add_pathz/1` (the `-pz` flag and the default
    /// `code:add_path/1` map here).
    ///
    /// De-duplication is not symmetric with [`Self::add_patha`]. OTP's
    /// `code_server:do_add(last, Dir, Path)` leaves an already-present
    /// directory in place (only refreshing its cache metadata) and appends only
    /// when it is absent; `do_add(first, ...)` instead removes the old copy and
    /// moves it to the front. So `add_patha` re-prioritises an existing
    /// directory to the front, while `add_pathz` must not move one to the back.
    /// Moving it back would let a boot-script `{path,...}` re-add of a
    /// kernel/stdlib ebin jump that ebin behind a `-pz` directory already on
    /// the tail, re-shadowing the real kernel module and wedging kernel boot.
    pub fn add_pathz(&mut self, dir: impl Into<PathBuf>) {
        let dir = dir.into();
        if !self.dirs.iter().any(|d| d == &dir) {
            self.dirs.push(dir);
        }
    }

    /// Append several directories, in order.
    ///
    /// Mirrors OTP's `code:add_paths/1`, which delegates to append semantics.
    pub fn add_paths(&mut self, dirs: impl IntoIterator<Item = PathBuf>) {
        for dir in dirs {
            self.add_pathz(dir);
        }
    }

    /// Replace the entire path with `dirs`, in order.
    ///
    /// Mirrors OTP's `code:set_path/1`.
    pub fn set_path(&mut self, dirs: impl IntoIterator<Item = PathBuf>) {
        self.dirs = dirs.into_iter().collect();
    }

    /// Replace the directory of application `name` in the path with `new_dir`.
    ///
    /// Mirrors OTP's heuristic: extract the app name from each existing entry
    /// by taking the last directory component (or its parent if the basename is
    /// `ebin`) and discarding everything from the first hyphen onward. The
    /// first matching entry is replaced; if none match, `new_dir` is appended.
    /// Both outcomes apply and report success, as OTP's
    /// `code_server:replace_path1/7` returns `true` whether it replaced an
    /// entry or appended. Callers should validate `new_dir` exists before
    /// calling.
    pub fn replace_path(&mut self, name: &str, new_dir: impl Into<PathBuf>) {
        let new_dir = new_dir.into();
        for entry in self.dirs.iter_mut() {
            if entry_app_name(entry) == name {
                *entry = new_dir;
                return;
            }
        }
        self.dirs.push(new_dir);
    }

    /// Remove a path entry by application name or by exact directory.
    ///
    /// Mirrors OTP's `code:del_path/1`, which accepts either:
    ///   - an atom (or charlist that is an app name): the first entry whose
    ///     app-name heuristic matches is removed (the heuristic of
    ///     [`Self::replace_path`]);
    ///   - a charlist that is a directory: the entry equal to that directory
    ///     is removed.
    ///
    /// Returns `true` if an entry was removed, `false` if no entry matched,
    /// matching OTP's `true | false` return. OTP's `{error, bad_name}` (raised
    /// when `filename:join` fails on a malformed name) is unreachable here: the
    /// caller has already validated the argument shape.
    ///
    /// Both matches are tried against every entry, in path order, and the
    /// first entry that satisfies *either* is removed. OTP's `del_path1/5`
    /// (`lib/kernel/src/code_server.erl`) walks the path with two clauses per
    /// entry (`get_name(P) =:= Name`, followed by `Name =:= P`).
    /// `code_server:del_path/4` normalizes atoms and charlists before matching.
    pub fn del_path(&mut self, target: &str) -> bool {
        let target_os = std::ffi::OsStr::new(target);
        if let Some(pos) = self
            .dirs
            .iter()
            .position(|entry| entry_app_name(entry) == target || entry.as_os_str() == target_os)
        {
            self.dirs.remove(pos);
            true
        } else {
            false
        }
    }

    /// Resolve a module name to the `.beam` file that would be loaded.
    ///
    /// Walks the path front-to-back; returns the first `<dir>/<module>.beam`
    /// that exists. For regular directories this is a real filesystem path. For
    /// `.ez` archive entries (see `ez_archive`) the path may be a virtual path
    /// like `/lib/app-1.0.ez/app-1.0/ebin`: the archive is real, the remainder
    /// is the in-archive prefix. For primary-archive entries (escript ZIP), the
    /// path is a virtual path under the escript file.
    ///
    /// To read the bytes and resolved filename together, call
    /// [`CodePath::resolve_module`] instead of `std::fs::read`, as the latter
    /// will not handle archive entries.
    ///
    /// Mirrors OTP's `code:which/1`, which resolves through
    /// `where_is_file/2`: first match in path order wins.
    /// Registered embedded roots are virtual namespaces. A missing member
    /// continues to later entries without probing the host at that filename.
    pub fn which(&self, module: &Atom) -> Option<PathBuf> {
        let filename = format!("{}{}", module.as_str(), OBJFILE_EXTENSION);
        let (dirs, primary_archive) = self.module_sources(module.as_str());
        for dir in dirs {
            let candidate = dir.join(&filename);
            // Case 0: embedded virtual dir. A code-path entry under its
            // registered root resolves from the in-memory blob; the returned path
            // is the virtual `<dir>/<module>.beam` (callers needing bytes use
            // `resolve_module`, which routes the same virtual dir back here).
            if self
                .embedded_archives()
                .any(|e| e.contains_module(dir, module.as_str()))
            {
                return Some(candidate);
            }
            if self.embedded_owns(&candidate) {
                continue;
            }
            // Case 1: regular directory.
            if candidate.is_file() {
                return Some(candidate);
            }
            // Case 2: .ez archive entry (direct archive file or virtual path
            // containing an archive component). Check whether the archive exists
            // and contains the module.
            if let Ok(Some(resolved)) =
                ez_archive::resolve_module_from_archive_entry(&self.archives, dir, module.as_str())
            {
                return Some(resolved.filename);
            }
            // Case 3: primary-archive virtual path (escript ZIP).
            // The virtual path is <archive_file>/<in_archive_ebin_dir>.
            if self
                .read_from_primary_archive(dir, module.as_str())
                .is_some()
            {
                return Some(dir.join(&filename));
            }
        }
        // Case 4: primary-archive ROOT. `escript:create/2` lays a simple
        // archive out with the `.beam` at the ZIP root (no `<app>/ebin/`
        // dir), so `enumerate_archive_ebin_dirs` adds no virtual code-path
        // entry and the per-dir loop above never tries it. OTP resolves an
        // escript archive's main module from the archive root via
        // `erl_prim_loader`; mirror that with a root lookup (suffix empty ->
        // `<module>.beam`). The per-dir loop wins first for the rebar3-style
        // `<app>/ebin/` layout, so this only fires for root-level modules.
        if let Some(archive) = primary_archive
            && self
                .read_from_primary_archive(archive.path(), module.as_str())
                .is_some()
        {
            return Some(archive.path().join(&filename));
        }
        None
    }

    /// Identify the embedded archive that owns a module's winning code-path
    /// entry.
    ///
    /// Ordinary path precedence is checked first on every call, including
    /// filesystem, application-archive, and primary-archive entries, and
    /// ruling those earlier sources out can read their payloads. The winning
    /// embedded entry itself is identified from parsed central-directory
    /// metadata without reading its payload. The returned archive handle
    /// identifies immutable bytes, not just a filename; replacing an archive
    /// under the same virtual root changes that identity. Use
    /// [`CodePath::leading_embedded_module`] for a probe that never touches
    /// the host filesystem or any payload.
    pub fn selected_embedded_module(
        &self,
        module: &Atom,
    ) -> Option<(crate::EmbeddedArchive, PathBuf)> {
        if self.embedded_archives.is_empty() && self.supplemental_archive.is_none() {
            return None;
        }
        let filename = self.which(module)?;
        let dir = filename.parent()?;
        let archive = self
            .embedded_archives()
            .find(|archive| archive.contains_module(dir, module.as_str()))?;
        Some((archive.clone(), filename))
    }

    /// Identify an embedded winner in the first code-path entry only.
    ///
    /// This conservative probe never performs host filesystem I/O or inflates
    /// a payload. A miss leaves full path resolution to the loader worker,
    /// including every later entry and mutable source that could shadow it.
    pub fn leading_embedded_module(
        &self,
        module: &Atom,
    ) -> Option<(crate::EmbeddedArchive, PathBuf)> {
        let dir = self.module_sources(module.as_str()).0.first()?;
        let archive = self
            .embedded_archives()
            .find(|archive| archive.contains_module(dir, module.as_str()))?;
        Some((
            archive.clone(),
            dir.join(format!("{}.beam", module.as_str())),
        ))
    }

    /// List sibling BEAM names only from the selected immutable archive.
    ///
    /// No host directory is enumerated. Names are sorted for deterministic
    /// bounded speculative preparation; this does not load or activate code.
    pub fn embedded_module_siblings(
        &self,
        archive: &crate::EmbeddedArchive,
        dir: &Path,
        limit: usize,
    ) -> Vec<String> {
        if !self
            .embedded_archives()
            .any(|registered| registered == archive)
        {
            return Vec::new();
        }
        let mut names = archive.module_stems_in_dir(dir);
        names.sort_unstable();
        names.truncate(limit);
        names
    }

    /// Resolve and read a module in one code-path traversal.
    ///
    /// The filename and bytes in [`ResolvedModule`] always come from the same
    /// source. A missing file or archive entry is a clean miss. Operational
    /// failures are remembered while later path entries are tried, matching
    /// OTP's uncached loader fallback: a later success wins, otherwise the
    /// first failure is returned. `Ok(None)` therefore means every source was
    /// checked successfully and the module was absent.
    /// Embedded roots own their namespace, including missing entries.
    /// Host modules must be regular files and fit [`crate::MAX_ARCHIVE_ENTRY_BYTES`].
    ///
    /// `module_name` names a bare module (no `/` or `\`) and resolves as
    /// `<dir>/<module>.beam` on every entry. A name containing a path
    /// separator resolves as a nested `.beam` target instead: it is joined
    /// below each path entry for host, `.ez`, and primary-archive reads, and
    /// embedded archives treat it as a relative in-archive path whose
    /// segments must be non-empty and may not be `.`, `..`, or contain `\`.
    /// An absolute or backslash name is therefore served only from the host
    /// filesystem, verbatim. Runner inspection and host code resolution pass
    /// canonical atom names; the nested form is for path-oriented callers.
    ///
    /// # Errors
    ///
    /// Returns the first [`ModuleReadError`] if any source fails and no source
    /// supplies the module. The error includes the failing path.
    /// Zero-copy module resolution borrowing `Stored` embedded archive slices directly.
    pub fn resolve_module_name_cow<'a>(
        &'a self,
        module_name: &str,
    ) -> Result<Option<BorrowedResolvedModule<'a>>, ModuleReadError> {
        let timed = tracing::enabled!(
            target: "dreamvm_code_server::load",
            tracing::Level::TRACE
        );
        let started = timed.then(std::time::Instant::now);
        let trace_success = |source: &'static str, bytes: usize| {
            if let Some(started) = started.as_ref() {
                tracing::trace!(
                    target: "dreamvm_code_server::load",
                    module = module_name,
                    source,
                    bytes,
                    resolve_us = started.elapsed().as_micros(),
                    "module resolved"
                );
            }
        };
        let filename_lazy: OnceLock<String> = OnceLock::new();
        let make_filename = || -> &str {
            filename_lazy
                .get_or_init(|| format!("{module_name}{OBJFILE_EXTENSION}"))
                .as_str()
        };
        let is_bare_module = !module_name.contains('/') && !module_name.contains('\\');
        let mut first_error = None;
        let (dirs, primary_archive) = self.module_sources(module_name);
        for dir in dirs {
            // Case 0: embedded virtual dir (zero PathBuf allocation on bare-module misses!).
            if is_bare_module {
                let mut dir_is_embedded = false;
                let archives = self
                    .embedded_archives
                    .iter()
                    .map(|archive| (archive, true))
                    .chain(
                        self.supplemental_archive
                            .iter()
                            .map(|archive| (archive, false)),
                    );
                for (archive, owns_directory) in archives {
                    if archive.owns(dir) {
                        dir_is_embedded |= owns_directory;
                        match archive.resolve_module_cow(dir, module_name) {
                            Ok(Some(bytes)) => {
                                trace_success("embedded_archive", bytes.len());
                                return Ok(Some((dir.join(make_filename()), bytes)));
                            }
                            Ok(None) => {}
                            Err(error) => remember_first_error(&mut first_error, error),
                        }
                    }
                }
                if dir_is_embedded {
                    continue;
                }
            } else {
                for archive in self.embedded_archives() {
                    match archive.resolve_module_cow(dir, module_name) {
                        Ok(Some(bytes)) => {
                            trace_success("embedded_archive", bytes.len());
                            return Ok(Some((dir.join(make_filename()), bytes)));
                        }
                        Ok(None) => {}
                        Err(error) => remember_first_error(&mut first_error, error),
                    }
                }
            }
            let candidate = dir.join(make_filename());
            if self.embedded_owns(&candidate) {
                continue;
            }

            // Case 1: regular directory.
            match read_host_file(&candidate, crate::MAX_ARCHIVE_ENTRY_BYTES) {
                Ok(bytes) => {
                    trace_success("filesystem", bytes.len());
                    return Ok(Some((candidate, std::borrow::Cow::Owned(bytes))));
                }
                Err(error) if clean_filesystem_miss(error.kind()) => {}
                Err(error) => remember_first_error(
                    &mut first_error,
                    ModuleReadError::io(ModuleSourceKind::Filesystem, candidate, None, &error),
                ),
            }

            // Case 2: .ez archive entry.
            match ez_archive::resolve_module_from_archive_entry(&self.archives, dir, module_name) {
                Ok(Some(resolved)) => {
                    trace_success("ez_archive", resolved.bytes.len());
                    return Ok(Some((
                        resolved.filename,
                        std::borrow::Cow::Owned(resolved.bytes),
                    )));
                }
                Ok(None) => {}
                Err(error) => remember_first_error(&mut first_error, error),
            }

            // Case 3: primary-archive virtual path (escript ZIP).
            match self.resolve_from_primary_archive(dir, module_name) {
                Ok(Some(bytes)) => {
                    trace_success("primary_archive", bytes.len());
                    return Ok(Some((
                        dir.join(make_filename()),
                        std::borrow::Cow::Owned(bytes),
                    )));
                }
                Ok(None) => {}
                Err(error) => remember_first_error(&mut first_error, error),
            }
        }
        // Case 4: primary-archive ROOT (flat `escript:create/2` archive).
        if let Some(archive) = primary_archive {
            match self.resolve_from_primary_archive(archive.path(), module_name) {
                Ok(Some(bytes)) => {
                    trace_success("primary_archive", bytes.len());
                    return Ok(Some((
                        archive.path().join(make_filename()),
                        std::borrow::Cow::Owned(bytes),
                    )));
                }
                Ok(None) => {}
                Err(error) => remember_first_error(&mut first_error, error),
            }
        }
        first_error.map_or(Ok(None), Err)
    }

    pub fn resolve_module(&self, module: &Atom) -> Result<Option<ResolvedModule>, ModuleReadError> {
        self.resolve_module_name_cow(module.as_str()).map(|opt| {
            opt.map(|(filename, bytes)| ResolvedModule::raw(filename, bytes.into_owned()))
        })
    }

    /// Resolve an application's private directory from the current path.
    ///
    /// The first named path entry wins, matching code_server's name lookup.
    /// A private directory inside an application archive keeps its virtual
    /// path. Ordinary entries match OTP's first-hyphen heuristic. An entry
    /// under the generated-application root namespace matches only the
    /// registered generated application whose validated identity that root
    /// carries (see [`crate::EmbeddedApplication`]); the encoded `+` spelling
    /// is neither proof of registration nor an alias for the hyphenated
    /// identity, so it cannot shadow an ordinary application of that name.
    pub fn priv_dir(&self, application: &str) -> Option<PathBuf> {
        let entry = self.dirs.iter().find(|entry| {
            if entry.starts_with(super::application_bundle::EMBEDDED_APP_ROOT_PREFIX) {
                return self
                    .registered_generated_app_name(entry)
                    .is_some_and(|name| name == application);
            }
            let name = entry_app_name(entry);
            if name.as_ref() == "ebin" {
                // `entry_app_name` cannot yield `.`: `Path::file_name` never
                // returns a current-dir component, so only a bare `ebin`
                // reaches this arm and is judged against its absolute form.
                return std::env::current_dir()
                    .ok()
                    .map(|current| current.join(entry))
                    .is_some_and(|absolute| entry_app_name(&absolute) == application);
            }
            name == application
        })?;
        let mut directory = if entry.file_name() == Some(OsStr::new("ebin")) {
            entry.parent()?.to_path_buf()
        } else {
            entry.clone()
        };
        // code_server:del_ebin_1 makes only bare ebin and App/ebin
        // absolute. Longer relative application paths retain their spelling.
        if directory.is_relative()
            && entry.file_name() == Some(OsStr::new("ebin"))
            && entry.components().count() <= 2
        {
            directory = std::env::current_dir().ok()?.join(directory);
        }
        if let Some(archive) = directory
            .parent()
            .filter(|parent| parent.extension() == Some(OsStr::new("ez")))
        {
            directory = archive.with_extension("");
        }
        let base = directory.file_name()?.to_string_lossy();
        let archive = PathBuf::from(format!("{}.ez", directory.to_string_lossy()));
        // OTP selects the first archive root that can be listed, then tests
        // its subdirectories. A later root cannot supply a missing priv dir.
        let unversioned_base = base
            .rsplit_once('-')
            .map_or(base.as_ref(), |(name, _)| name);
        for name in [unversioned_base, base.as_ref()] {
            let root = archive.join(name);
            if let Some(Some(names)) = self.loader_virtual_list_dir(&root) {
                let candidate = root.join("priv");
                if names.iter().any(|name| name == "priv") && self.is_valid_path_entry(&candidate) {
                    return Some(candidate);
                }
                break;
            }
        }
        Some(directory.join("priv"))
    }

    /// The validated identity of a registered generated application whose
    /// `ebin` path entry is `entry`, or `None` when no registered archive owns
    /// that root or the root does not spell `<name>-<version>`.
    ///
    /// The root encodes the identity with each hyphen as `+` (the identity
    /// grammar admits `-` but not `+`), so the first `-` separates the encoded
    /// name from the version. A matching path prefix alone proves nothing:
    /// the root must belong to an archive registered on this code path.
    fn registered_generated_app_name(&self, entry: &Path) -> Option<String> {
        let root = if entry.file_name() == Some(OsStr::new("ebin")) {
            entry.parent()?
        } else {
            entry
        };
        let root_str = root.to_str()?;
        let encoded_name = root_str
            .strip_prefix(super::application_bundle::EMBEDDED_APP_ROOT_PREFIX)?
            .split_once('-')?
            .0;
        self.embedded_archives()
            .any(|archive| archive.root() == root_str)
            .then(|| encoded_name.replace('+', "-"))
    }

    /// Resolve an arbitrary filename on the code path, the `code:where_is_file/1`
    /// primitive (as distinct from `which/1`, which only resolves `<module>.beam`).
    ///
    /// Walks the path front-to-back and returns the first `<dir>/<filename>` that
    /// exists. The boot path uses this to locate an application's `.app` resource
    /// (`code:where_is_file("foo.app")`), exactly as OTP's `application:load/1`
    /// does before it `file:consult`s the resource.
    ///
    /// Mirrors OTP's `code:where_is_file/1`: first match in path order wins;
    /// the filename is taken verbatim (no extension appended).
    /// Embedded entries use virtual metadata, including directory targets.
    /// Archive lookups use entry names from the parsed container without
    /// decompressing entry payloads; a name that is a directory prefix also
    /// resolves, exactly as OTP's archive file-info fold does. A cold cache
    /// still reads the container file itself.
    /// An owned miss continues to the next entry without host fallback.
    ///
    /// Primary-archive files whose virtual directories are not path entries
    /// are found afterwards by one sorted scan of the archive's `ebin`
    /// directories plus a flat-root check. That fallback runs only after the
    /// whole path missed, so it can never shadow a path entry.
    pub fn where_is_file(&self, filename: &str) -> Option<PathBuf> {
        // One parsed archive snapshot answers every primary-archive probe in
        // the walk and the fallback; the central directory is parsed once and
        // cached on the archive.
        let primary_path = self.primary_archive.as_ref().map(|a| a.path());
        let primary_zip = self
            .primary_archive
            .as_ref()
            .and_then(|archive| archive.get_archive().ok());
        let primary_names: Option<std::collections::HashSet<&str>> =
            primary_zip.as_ref().map(|zip| zip.file_names().collect());
        for dir in &self.dirs {
            let candidate = dir.join(filename);
            // Case 0: embedded virtual dir. An `.app` resource
            // (or any sibling file) inside an embedded set resolves to its
            // virtual path; `embedded_read_file` serves the bytes.
            if self.embedded_owns(&candidate) {
                if self.embedded_metadata(&candidate).is_some() {
                    return Some(candidate);
                }
                continue;
            }
            // Case 1: regular filesystem entry. OTP accepts any target whose
            // `erl_prim_loader:read_file_info/1` succeeds, including a
            // directory, rather than requiring a regular file.
            if candidate.exists() {
                return Some(candidate);
            }
            // Case 2: `.ez` archive entry (direct archive file or virtual path
            // containing a `.ez` component). Symmetric with `which`/`resolve_module`
            // Case 2, but for an arbitrary verbatim filename rather than
            // `<module>.beam`. Without this, an `.app` resource sibling inside a
            // `.ez` archive is unresolvable through `application:load/1`'s
            // `where_is_file(AppName ++ ".app")` even though the `.beam` modules
            // in the same archive load fine. OTP's `where_is_file/1` resolves
            // through `erl_prim_loader`, which is archive-aware.
            // The helper reports the full virtual `<archive>/<entry>` path, so
            // a direct `.ez` entry (whose matched entry name is relative to the
            // archive root) and a `.ez/<app>/ebin` entry (whose prefix is
            // already in the dir) come back in the same shape.
            if let Some(resolved) =
                ez_archive::where_is_file_in_archive(&self.archives, dir, filename)
            {
                return Some(resolved);
            }
            // Case 3: primary-archive virtual dir (escript ZIP). Symmetric with
            // `which`/`resolve_module` Case 3: the dir names a path under the
            // registered escript, and existence is answered from central-directory
            // names without opening the entry payload.
            if let (Some(path), Some(names)) = (primary_path, primary_names.as_ref())
                && let Ok(suffix) = dir.strip_prefix(path)
            {
                let suffix = suffix.to_string_lossy();
                let entry = if suffix.is_empty() {
                    filename.to_owned()
                } else {
                    format!("{}/{}", suffix.trim_end_matches('/'), filename)
                };
                if names.contains(entry.as_str()) {
                    return Some(path.join(entry));
                }
            }
        }
        // Primary-archive fallback for files whose virtual directories are not
        // path entries: an escript-packaged app's .app resource lives at
        // `<archive>/<app>/ebin/<filename>` -- a virtual path inside the
        // archive zip, not a real filesystem entry. `application:load/1` calls
        // `where_is_file(AppName ++ ".app")`; without the archive scan it
        // returns None and the app silently fails to load even though
        // `resolve_module` for the same prefix resolves correctly.
        if let (Some(zip), Some(names)) = (primary_zip.as_ref(), primary_names.as_ref()) {
            let path = primary_path.expect("archive present with its zip");
            let matched = collect_ebin_dirs_from_names(zip.file_names())
                .into_iter()
                .find_map(|ebin_dir| {
                    let virtual_path = format!("{ebin_dir}/{filename}");
                    names
                        .contains(virtual_path.as_str())
                        .then(|| path.join(virtual_path))
                })
                .or_else(|| {
                    // Flat `escript:create/2` archive root: no `<app>/ebin/`
                    // dir, so the scan above yields nothing. OTP reaches a
                    // root-level entry through `erl_prim_loader`, whose
                    // archive split leaves an empty in-archive prefix.
                    names.contains(filename).then(|| path.join(filename))
                });
            if let Some(resolved) = matched {
                return Some(resolved);
            }
        }
        None
    }

    /// Number of directories on the path.
    pub fn len(&self) -> usize {
        self.dirs.len()
    }

    /// Whether the path is empty.
    pub fn is_empty(&self) -> bool {
        self.dirs.is_empty()
    }
}

/// Extract an application name from a code-path entry, matching OTP's
/// `code_server:get_name/1`.
///
/// The heuristic: if the basename is `ebin` and the parent has a basename,
/// take the parent's basename; otherwise take the entry's own basename. Then
/// discard everything from the first hyphen onward (so `kernel-9.2` becomes
/// `kernel`).
///
/// Returns an empty string if the entry has no recognisable name component.
fn entry_app_name(entry: &Path) -> std::borrow::Cow<'_, str> {
    let basename = entry.file_name().map(OsStr::to_string_lossy);
    let raw = match basename {
        Some(name) if name == "ebin" => entry
            .parent()
            .and_then(Path::file_name)
            .map(OsStr::to_string_lossy)
            .unwrap_or(name),
        Some(name) => name,
        None => std::borrow::Cow::Borrowed(""),
    };
    match raw {
        std::borrow::Cow::Borrowed(raw) => {
            std::borrow::Cow::Borrowed(raw.split_once('-').map_or(raw, |(prefix, _)| prefix))
        }
        std::borrow::Cow::Owned(mut raw) => {
            if let Some(hyphen) = raw.find('-') {
                raw.truncate(hyphen);
            }
            std::borrow::Cow::Owned(raw)
        }
    }
}

/// Expand an `ERL_LIBS` value into the `<app>/ebin` directories that exist.
///
/// `ERL_LIBS` uses the platform path separator. For each library directory,
/// OTP selects one version per application and keeps its `ebin` when it
/// exists as a real directory or an `ebin` inside an `<app>.ez` archive.
///
/// Entries that do not exist or are not directories are silently skipped, as
/// OTP does (`list_dir` returns `error`, the entry is dropped). `archives` is
/// the code path's own cache so an archive admitted here stays parsed for
/// runtime lookups.
fn expand_erl_libs(erl_libs: &OsStr, archives: &ez_archive::ArchiveCache) -> Vec<PathBuf> {
    expand_library_dirs(std::env::split_paths(erl_libs), archives)
}

/// Whether `dir` names a directory the loader can read code from, judged
/// without a [`CodePath`]'s registered archives.
///
/// The filesystem half of OTP's `code_server:is_dir/1`: a real directory, or a
/// directory inside an `.ez` archive, which `erl_prim_loader:read_file_info/1`
/// reports as a directory just like a real one. Use
/// [`CodePath::is_valid_path_entry`] when a code path is in hand: it also
/// accepts embedded and primary-archive virtual directories.
pub fn path_entry_exists(dir: &Path) -> bool {
    dir.is_dir() || ez_archive::archive_dir_exists(&ez_archive::ArchiveCache::default(), dir)
}

/// [`path_entry_exists`] against a shared archive cache, so a container
/// admitted during startup assembly stays parsed for runtime lookups.
fn path_entry_exists_in(dir: &Path, archives: &ez_archive::ArchiveCache) -> bool {
    dir.is_dir() || ez_archive::archive_dir_exists(archives, dir)
}

/// The path `init` hands the loader: `-path` alone, else
/// `Pa ++ BootPath ++ Pz` (`init:make_path/4`).
fn embedded_mode_dirs(sources: &CodePathSources) -> Vec<PathBuf> {
    sources.explicit_path.clone().unwrap_or_else(|| {
        [
            sources.pa.as_slice(),
            &sources.dream_toml_paths,
            &sources.bundled_paths,
            &sources.boot_paths,
            &sources.pz,
        ]
        .concat()
    })
}

/// The path of `code_server:add_loader_path/2` in interactive mode.
fn interactive_mode_dirs(
    sources: &CodePathSources,
    archives: &ez_archive::ArchiveCache,
) -> Vec<PathBuf> {
    let existing = |dirs: &[PathBuf]| -> Vec<PathBuf> {
        dirs.iter()
            .filter(|dir| {
                dir.starts_with(crate::EMBEDDED_OTP_ROOT)
                    || dir.starts_with(crate::EMBEDDED_ELIXIR_ROOT)
                    || path_entry_exists_in(dir, archives)
            })
            .cloned()
            .collect()
    };
    let mut first = existing(&sources.pa);
    first.extend(existing(&sources.dream_toml_paths));
    first.extend_from_slice(&sources.bundled_paths);
    let last = existing(&sources.pz);

    let mut libraries = match &sources.erl_libs {
        Some(libs) => expand_erl_libs(libs, archives),
        None => Vec::new(),
    };
    libraries.extend_from_slice(&sources.otp_lib_paths);
    libraries.push(PathBuf::from("."));

    // `merge_path/3`: a boot directory hides the libraries of the same
    // application, whatever their version.
    let mut boot = existing(
        sources
            .explicit_path
            .as_ref()
            .unwrap_or(&sources.boot_paths),
    );
    boot.retain(|dir| !first.contains(dir) && !last.contains(dir));
    for dir in &boot {
        let name = entry_app_name(dir);
        libraries.retain(|library| library != dir && entry_app_name(library) != name);
    }

    // `add_pa_pz/3`: a directory occurs once, and `-pz` moves one to the end.
    let mut dirs: Vec<PathBuf> = Vec::new();
    for dir in first.into_iter().chain(boot).chain(libraries) {
        if !dirs.contains(&dir) {
            dirs.push(dir);
        }
    }
    for dir in last {
        dirs.retain(|known| *known != dir);
        dirs.push(dir);
    }
    dirs
}

/// One candidate application bundle inside a library directory.
///
/// Mirrors OTP's `code_server:create_bundle/2`: an entry named
/// `<app>-<vsn>` (or `<app>-<vsn>.ez`) carries a comparable numeric version;
/// anything else sorts as version `[0]` under its own full entry name, so it
/// never competes with a versioned sibling of a different app.
struct LibraryBundle {
    /// The application name, or the whole entry name when no numeric version
    /// could be parsed.
    name: String,
    /// Decimal components without leading zeroes, or `["0"]` if unversioned.
    version: Vec<String>,
    /// The entry name exactly as it appears in the library directory.
    entry: OsString,
    /// Whether the entry is an `.ez` archive rather than a directory.
    is_archive: bool,
}

/// Parse a library-directory entry into its comparable bundle identity.
///
/// OTP's `split_base/1` splits the `.ez`-stripped basename on `-`, discarding
/// empty tokens, and treats the last token as the version; `vsn_to_num/1`
/// accepts it only when every `.`-separated component is a run of digits.
/// Components are kept as decimal text so their order has no integer width limit.
fn create_library_bundle(entry: &OsStr) -> LibraryBundle {
    let entry_name = entry.to_string_lossy();
    let (base, is_archive) = match entry_name.strip_suffix(ez_archive::ARCHIVE_EXTENSION) {
        Some(base) => (base, true),
        None => (entry_name.as_ref(), false),
    };
    let parsed = split_library_base(base).and_then(|(name, version)| {
        let numeric: Option<Vec<_>> = version
            .split('.')
            .filter(|component| !component.is_empty())
            .map(|component| {
                component
                    .bytes()
                    .all(|byte| byte.is_ascii_digit())
                    .then(|| {
                        let digits = component.trim_start_matches('0');
                        if digits.is_empty() { "0" } else { digits }.to_owned()
                    })
            })
            .collect();
        Some((name, numeric?))
    });
    let (name, version) = parsed.unwrap_or_else(|| (entry_name.into_owned(), vec!["0".into()]));
    LibraryBundle {
        name,
        version,
        entry: entry.to_owned(),
        is_archive,
    }
}

fn split_library_base(base: &str) -> Option<(String, &str)> {
    let tokens: Vec<_> = base.split('-').filter(|token| !token.is_empty()).collect();
    let (version, name) = tokens.split_last().filter(|(_, rest)| !rest.is_empty())?;
    Some((name.join("-"), version))
}

/// Whether `candidate` should replace `chosen` as the bundle for one app name.
///
/// OTP's `choose/3` walks the bundles in descending sort order and keeps the
/// highest version per name. Among equal versions, the descending walk keeps
/// the first plain name but replaces a previously chosen archive. This yields
/// the greatest plain name, or the least archive name if all are archives.
fn bundle_supersedes(candidate: &LibraryBundle, chosen: &LibraryBundle) -> bool {
    let candidate_version = candidate
        .version
        .iter()
        .map(|digits| (digits.len(), digits));
    let chosen_version = chosen.version.iter().map(|digits| (digits.len(), digits));
    match candidate_version.cmp(chosen_version) {
        std::cmp::Ordering::Greater => true,
        std::cmp::Ordering::Less => false,
        std::cmp::Ordering::Equal => match (candidate.is_archive, chosen.is_archive) {
            (true, true) => candidate.entry < chosen.entry,
            (false, false) => candidate.entry > chosen.entry,
            _ => !candidate.is_archive,
        },
    }
}

/// Resolve the `ebin` directory a chosen bundle contributes, if any.
///
/// OTP's `make_path/3` tries `<lib>/<bundle>/ebin` first, then the archive
/// forms `<lib>/<base>.ez/<app>/ebin` and `<lib>/<base>.ez/<base>/ebin`, and
/// finally the bundle directory itself (`try_ebin_dirs/1`). Because
/// `get_user_lib_dirs_1/1` filters the result to entries whose basename is
/// `ebin`, that third fallback survives only when the bundle entry itself is a
/// directory named `ebin`.
///
/// `cache` is shared across the expansion so an archive admitted for one
/// bundle probe stays parsed for the next.
fn bundle_ebin_dir(
    lib_dir: &Path,
    bundle: &LibraryBundle,
    cache: &ez_archive::ArchiveCache,
) -> Option<PathBuf> {
    let entry_path = lib_dir.join(&bundle.entry);
    let ebin = entry_path.join("ebin");
    if ebin.is_dir() {
        return Some(ebin);
    }
    let entry_name = bundle.entry.to_string_lossy();
    let base = entry_name
        .strip_suffix(ez_archive::ARCHIVE_EXTENSION)
        .unwrap_or(entry_name.as_ref());
    let archive = lib_dir.join(format!("{base}{}", ez_archive::ARCHIVE_EXTENSION));
    let mut candidates = Vec::with_capacity(2);
    if let Some((name, _)) = split_library_base(base) {
        candidates.push(archive.join(name).join("ebin"));
    }
    candidates.push(archive.join(base).join("ebin"));
    candidates
        .into_iter()
        .find(|candidate| ez_archive::archive_dir_exists(cache, candidate))
        .or_else(|| {
            (bundle.entry == OsStr::new("ebin") && entry_path.is_dir()).then_some(entry_path)
        })
}

/// Expand programmatic library directories into their `<app>/ebin` children.
///
/// Each library directory contributes at most one `ebin` per application name,
/// selected by OTP's `code_server:choose_bundles/1` rule: highest numeric
/// version wins, and a plain directory beats an `.ez` archive of the same
/// version. Adding every version instead let a `foo-1.0/ebin` shadow the
/// `foo-2.0/ebin` OTP would have selected.
fn expand_library_dirs<I, P>(library_dirs: I, archives: &ez_archive::ArchiveCache) -> Vec<PathBuf>
where
    I: IntoIterator<Item = P>,
    P: AsRef<Path>,
{
    let mut out = Vec::new();
    for lib_dir in library_dirs {
        let lib_dir = lib_dir.as_ref();
        let Ok(read) = std::fs::read_dir(lib_dir) else {
            continue;
        };
        let mut chosen: HashMap<String, LibraryBundle> = HashMap::new();
        for entry in read.filter_map(Result::ok) {
            let bundle = create_library_bundle(&entry.file_name());
            match chosen.get(&bundle.name) {
                Some(existing) if !bundle_supersedes(&bundle, existing) => {}
                _ => {
                    chosen.insert(bundle.name.clone(), bundle);
                }
            }
        }
        let mut app_ebins: Vec<PathBuf> = chosen
            .values()
            .filter_map(|bundle| bundle_ebin_dir(lib_dir, bundle, archives))
            .collect();
        // Sort for deterministic ordering: read_dir order is unspecified, and
        // a stable path ordering keeps `get_path` reproducible across runs.
        app_ebins.sort();
        out.extend(app_ebins);
    }
    out
}

/// Read central-directory order, not `ZipArchive::file_names` hash-map order.
/// OTP's `prim_list_dir` prepends entries while folding that ordered directory.
pub(crate) fn archive_list_dir_from_zip<R: std::io::Read + std::io::Seek>(
    zip: &mut zip::ZipArchive<R>,
    directory: &str,
) -> Option<Vec<String>> {
    let directory = directory.trim_end_matches('/');
    let prefix = if directory.is_empty() {
        String::new()
    } else {
        format!("{directory}/")
    };
    let mut found = false;
    let mut seen = std::collections::HashSet::new();
    let mut children = Vec::new();
    for index in 0..zip.len() {
        let entry = zip.by_index_raw(index).ok()?;
        let Some(child_path) = entry.name().strip_prefix(&prefix) else {
            continue;
        };
        found = true;
        // OTP synthesizes a directory when a member first implies it.
        if let Some((child, rest)) = child_path.split_once('/') {
            if !child.is_empty() && (seen.insert(child.to_owned()) || rest.is_empty()) {
                children.push(child.to_owned());
            }
        } else if !child_path.is_empty() {
            children.push(child_path.to_owned());
        }
    }
    children.reverse();
    found.then_some(children)
}

/// The `<app>/ebin` prefixes present among already-enumerated ZIP entry names.
///
/// Split out so a caller that has already parsed the central directory can
/// reuse it rather than reopening the archive.
fn collect_ebin_dirs_from_names<'a>(names: impl Iterator<Item = &'a str>) -> Vec<String> {
    let mut ebin_apps = std::collections::BTreeSet::new();
    for name in names {
        // Match entries of the form `<app>/ebin/` or `<app>/ebin/<file>`:
        // the second component must be `ebin`. Walking the split without
        // collecting keeps a large escript archive from allocating a vector
        // per entry.
        let mut parts = name.split('/');
        let Some(app) = parts.next().filter(|app| !app.is_empty()) else {
            continue;
        };
        if parts.next() == Some("ebin") {
            ebin_apps.insert(app);
        }
    }
    ebin_apps
        .into_iter()
        .map(|app| format!("{app}/ebin"))
        .collect()
}

pub(super) fn read_host_file(path: &Path, limit: u64) -> io::Result<Vec<u8>> {
    use super::archive_entry::{ArchiveEntryReadError, read_archive_entry_with_limit};

    let require_file = |metadata: &std::fs::Metadata| {
        if metadata.is_file() {
            Ok(())
        } else {
            let kind = if metadata.is_dir() {
                io::ErrorKind::IsADirectory
            } else {
                io::ErrorKind::InvalidData
            };
            Err(io::Error::new(kind, "expected a regular file"))
        }
    };
    // Reject special files before opening them, and check the handle before reading.
    require_file(&std::fs::metadata(path)?)?;
    let mut file = std::fs::File::open(path)?;
    let metadata = file.metadata()?;
    require_file(&metadata)?;
    read_archive_entry_with_limit(&mut file, metadata.len(), limit).map_err(|error| match error {
        ArchiveEntryReadError::Io(error) => error,
        ArchiveEntryReadError::TooLarge { size, limit } => io::Error::new(
            io::ErrorKind::InvalidData,
            format!("file is {size} bytes and exceeds the {limit} byte limit"),
        ),
        ArchiveEntryReadError::Allocation => io::Error::other("file buffer allocation failed"),
    })
}

fn clean_filesystem_miss(kind: io::ErrorKind) -> bool {
    matches!(
        kind,
        io::ErrorKind::NotFound | io::ErrorKind::NotADirectory | io::ErrorKind::IsADirectory
    )
}

fn remember_first_error(slot: &mut Option<ModuleReadError>, error: ModuleReadError) {
    if slot.is_none() {
        *slot = Some(error);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn atom(s: &str) -> Atom {
        Atom::from_utf8(s.as_bytes()).expect("ascii atom")
    }

    /// The path without the working directory, which follows the libraries.
    fn libraries(sources: &CodePathSources) -> Vec<PathBuf> {
        let mut dirs = CodePath::from_sources(sources).get_path().to_vec();
        assert_eq!(dirs.pop(), Some(PathBuf::from(".")));
        dirs
    }

    // -----------------------------------------------------------------------
    // Ordering / precedence assembly
    // -----------------------------------------------------------------------

    /// Every mode with and without `-path`. The command-line differentials
    /// compare the same cells with OTP's `code:get_path/0`.
    #[test]
    fn from_sources_orders_every_source_in_both_modes() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let make = |name: &str| {
            let dir = tmp.path().join(name);
            fs::create_dir_all(&dir).expect("create dir");
            dir
        };
        let names = |path: &CodePath| -> Vec<String> {
            let relative = |dir: &PathBuf| dir.strip_prefix(tmp.path()).unwrap_or(dir).to_owned();
            let dirs = path.get_path().iter().map(relative);
            dirs.map(|dir| dir.display().to_string()).collect()
        };
        make("users/boot-9/ebin");
        make("users/user-1/ebin");
        let sources = CodePathSources {
            pa: vec![make("pa1"), make("pa2")],
            pz: vec![make("pz")],
            erl_libs: Some(make("users").into()),
            otp_lib_paths: vec![make("otp/boot-1/ebin"), make("otp/ssl-1/ebin")],
            dream_toml_paths: vec![make("toml1"), make("toml2")],
            bundled_paths: vec!["/bundled/1".into(), "/bundled/2".into()],
            boot_paths: vec![make("otp/boot-1/ebin")],
            ..Default::default()
        };
        let explicit = CodePathSources {
            explicit_path: Some(vec![make("p"), make("pa2"), make("pz"), "/absent".into()]),
            ..sources.clone()
        };
        let in_mode = |mode, sources: &CodePathSources| {
            names(&CodePath::from_sources(&CodePathSources {
                mode,
                ..sources.clone()
            }))
        };
        let first = ["pa1", "pa2", "toml1", "toml2", "/bundled/1", "/bundled/2"];

        // A boot directory hides the libraries of the same application.
        let rest = [
            "otp/boot-1/ebin",
            "users/user-1/ebin",
            "otp/ssl-1/ebin",
            ".",
            "pz",
        ];
        let interactive = CodePathMode::Interactive;
        assert_eq!(in_mode(interactive, &sources), [&first[..], &rest].concat());
        let rest = [
            "p",
            "users/boot-9/ebin",
            "users/user-1/ebin",
            "otp/boot-1/ebin",
            "otp/ssl-1/ebin",
            ".",
            "pz",
        ];
        assert_eq!(
            in_mode(interactive, &explicit),
            [&first[..], &rest].concat()
        );

        let embedded = CodePathMode::Embedded;
        let rest = ["otp/boot-1/ebin", "pz"];
        assert_eq!(in_mode(embedded, &sources), [&first[..], &rest].concat());
        assert_eq!(in_mode(embedded, &explicit), ["p", "pa2", "pz", "/absent"]);
    }

    #[test]
    fn a_preloaded_module_comes_only_from_the_runtime() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let (user, erts) = (tmp.path().join("user"), tmp.path().join("erts-1/ebin"));
        for dir in [&user, &erts] {
            fs::create_dir_all(dir).expect("create dir");
            for module in ["counters", "queue"] {
                let path = dir.join(module).with_extension("beam");
                fs::write(path, dir.as_os_str().as_encoded_bytes()).expect("write module");
            }
        }
        let mut path = CodePath::from_dirs([user.clone()]);
        path.set_preloaded_dir(Some(erts.clone()));
        for (module, dir) in [("counters", &erts), ("queue", &user)] {
            let found = path.resolve_module(&atom(module)).expect("readable");
            let found = found.expect("on the path");
            assert_eq!(found.bytes, dir.as_os_str().as_encoded_bytes(), "{module}");
            assert_eq!(path.which(&atom(module)), Some(found.filename), "{module}");
        }
        for module in ["counters", "queue"] {
            fs::remove_file(erts.join(module).with_extension("beam")).expect("remove module");
        }
        assert!(path.resolve_module(&atom("counters")).unwrap().is_none());
        assert_eq!(path.which(&atom("counters")), None);
        assert!(path.resolve_module(&atom("queue")).unwrap().is_some());
    }

    #[test]
    fn a_runtime_without_preloaded_modules_still_keeps_user_directories_out() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let user = tmp.path().join("user");
        fs::create_dir_all(&user).expect("create dir");
        fs::write(user.join("counters.beam"), b"user").expect("write module");
        let mut path = CodePath::from_dirs([user]);
        assert!(path.resolve_module(&atom("counters")).unwrap().is_some());
        path.set_preloaded_dir(None);
        assert!(path.is_preloaded("counters"));
        assert!(path.resolve_module(&atom("counters")).unwrap().is_none());
        assert_eq!(path.which(&atom("counters")), None);
    }

    /// OTP strips a non-existent directory during startup assembly:
    /// `code_server:strip_path/2` filters the boot path through `check_path/1`
    /// in interactive mode, and `-pa` / `-pz` go through
    /// `code_server:add_path/6`, which refuses a directory `check_path/1`
    /// rejects. Verified on OTP 29.0.5:
    /// `code:set_path(["/definitely/not/here"])` -> `{error, bad_directory}`.
    #[test]
    fn from_sources_drops_directories_that_do_not_exist() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let real = tmp.path().join("real");
        fs::create_dir_all(&real).expect("create dir");
        let absent = tmp.path().join("absent");
        let sources = CodePathSources {
            pa: vec![absent.clone(), real.clone()],
            pz: vec![absent.clone()],
            dream_toml_paths: vec![absent.clone()],
            boot_paths: vec![absent],
            ..Default::default()
        };
        assert_eq!(
            CodePath::from_sources(&sources).get_path(),
            &[real, PathBuf::from(".")]
        );
    }

    /// `check_path/1` runs through `erl_prim_loader`, which resolves archives,
    /// so a `-pa` pointing inside an `.ez` bundle is a directory to OTP and
    /// must survive the strip.
    #[test]
    fn from_sources_keeps_a_directory_inside_an_ez_archive() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let archive = tmp.path().join("pkg-0.1.ez");
        fs::write(
            &archive,
            ez_archive::tests::make_ez_bytes("pkg-0.1", "pkg_module", b"BEAM"),
        )
        .expect("write archive");
        let virtual_ebin = archive.join("pkg-0.1/ebin");
        let sources = CodePathSources {
            pa: vec![virtual_ebin.clone(), archive.join("pkg-0.1/absent")],
            ..Default::default()
        };
        assert_eq!(
            CodePath::from_sources(&sources).get_path(),
            &[virtual_ebin, PathBuf::from(".")]
        );
    }

    #[test]
    fn add_patha_prepends_and_add_pathz_appends() {
        let mut path = CodePath::new();
        path.add_pathz("/b");
        path.add_patha("/a");
        path.add_pathz("/c");
        assert_eq!(
            path.get_path(),
            &[
                PathBuf::from("/a"),
                PathBuf::from("/b"),
                PathBuf::from("/c"),
            ]
        );
    }

    #[test]
    fn add_pathz_keeps_existing_dir_in_place() {
        // OTP `code_server:do_add(last, ...)` (code_server.erl 758-767) leaves an
        // already-present dir where it is (only refreshing its cache metadata);
        // unlike `first`, it does NOT move it to the tail. A boot-script
        // `{path,...}` re-add of a kernel ebin must not jump it behind a `-pz`
        // dir already on the tail -- that re-shadows the real kernel module.
        let mut path =
            CodePath::from_dirs([PathBuf::from("/kernel/ebin"), PathBuf::from("/pz-stub")]);
        path.add_pathz("/kernel/ebin");
        assert_eq!(
            path.get_path(),
            &[PathBuf::from("/kernel/ebin"), PathBuf::from("/pz-stub")],
            "add_pathz must keep an existing dir in place, not move it to the tail"
        );
        // A genuinely new dir still appends.
        path.add_pathz("/new");
        assert_eq!(
            path.get_path(),
            &[
                PathBuf::from("/kernel/ebin"),
                PathBuf::from("/pz-stub"),
                PathBuf::from("/new"),
            ]
        );
    }

    #[test]
    fn add_patha_moves_existing_dir_to_front() {
        // OTP add_path de-duplicates: a dir occurs at most once.
        let mut path = CodePath::from_dirs([PathBuf::from("/a"), PathBuf::from("/b")]);
        path.add_patha("/b");
        assert_eq!(
            path.get_path(),
            &[PathBuf::from("/b"), PathBuf::from("/a")],
            "re-adding an existing dir at the front must not duplicate it"
        );
    }

    #[test]
    fn set_path_replaces_entire_path() {
        let mut path = CodePath::from_dirs([PathBuf::from("/old")]);
        path.set_path([PathBuf::from("/new1"), PathBuf::from("/new2")]);
        assert_eq!(
            path.get_path(),
            &[PathBuf::from("/new1"), PathBuf::from("/new2")]
        );
    }

    #[test]
    fn entry_app_name_strips_version_and_ebin() {
        assert_eq!(entry_app_name(Path::new("/lib/kernel-9.2/ebin")), "kernel");
        assert_eq!(entry_app_name(Path::new("/lib/kernel-9.2")), "kernel");
        assert_eq!(entry_app_name(Path::new("/lib/kernel")), "kernel");
        assert_eq!(entry_app_name(Path::new("/lib/stdlib-6.2/ebin")), "stdlib");
        assert_eq!(entry_app_name(Path::new("ebin")), "ebin");
        assert_eq!(entry_app_name(Path::new("")), "");
    }

    #[test]
    fn replace_path_swaps_matching_app_entry() {
        let mut path = CodePath::from_dirs([
            PathBuf::from("/lib/stdlib-6.2/ebin"),
            PathBuf::from("/lib/kernel-9.2/ebin"),
            PathBuf::from("/lib/sasl-4.0/ebin"),
        ]);
        path.replace_path("kernel", "/lib/kernel-9.3/ebin");
        assert_eq!(
            path.get_path(),
            &[
                PathBuf::from("/lib/stdlib-6.2/ebin"),
                PathBuf::from("/lib/kernel-9.3/ebin"),
                PathBuf::from("/lib/sasl-4.0/ebin"),
            ]
        );
    }

    #[test]
    fn replace_path_appends_when_no_match() {
        let mut path = CodePath::from_dirs([PathBuf::from("/lib/stdlib-6.2/ebin")]);
        path.replace_path("newapp", "/lib/newapp-1.0/ebin");
        assert_eq!(
            path.get_path(),
            &[
                PathBuf::from("/lib/stdlib-6.2/ebin"),
                PathBuf::from("/lib/newapp-1.0/ebin"),
            ]
        );
    }

    // -----------------------------------------------------------------------
    // del_path: app name or exact dir, tried against every entry
    // -----------------------------------------------------------------------

    #[test]
    fn del_path_by_app_name_removes_first_matching_entry() {
        let mut path = CodePath::from_dirs([
            PathBuf::from("/lib/stdlib-6.2/ebin"),
            PathBuf::from("/lib/kernel-9.2/ebin"),
        ]);
        assert!(path.del_path("kernel"), "kernel must be removed");
        assert_eq!(path.get_path(), &[PathBuf::from("/lib/stdlib-6.2/ebin")]);
    }

    #[test]
    fn del_path_by_exact_dir_removes_matching_entry() {
        let mut path = CodePath::from_dirs([
            PathBuf::from("/lib/stdlib-6.2/ebin"),
            PathBuf::from("/opt/myapp/ebin"),
        ]);
        assert!(
            path.del_path("/opt/myapp/ebin"),
            "exact dir must be removed"
        );
        assert_eq!(path.get_path(), &[PathBuf::from("/lib/stdlib-6.2/ebin")]);
    }

    #[test]
    fn del_path_uses_path_order_when_a_name_also_names_an_exact_entry() {
        let app = PathBuf::from("/lib/kernel-9.2/ebin");
        let exact = PathBuf::from("kernel");
        for (first, second) in [(&app, &exact), (&exact, &app)] {
            let mut path = CodePath::from_dirs([first.clone(), second.clone()]);
            assert!(path.del_path("kernel"));
            assert_eq!(path.get_path(), std::slice::from_ref(second));
        }
    }

    #[test]
    fn del_path_returns_false_when_no_entry_matches() {
        let mut path = CodePath::from_dirs([PathBuf::from("/lib/stdlib-6.2/ebin")]);
        assert!(!path.del_path("nosuchapp"), "missing app -> false");
        assert!(!path.del_path("/no/such/dir"), "missing dir -> false");
        // The path is unchanged.
        assert_eq!(path.get_path(), &[PathBuf::from("/lib/stdlib-6.2/ebin")]);
    }

    // -----------------------------------------------------------------------
    // which: first match in path order wins
    // -----------------------------------------------------------------------

    #[test]
    fn which_returns_first_dir_holding_the_beam() {
        let tmp = tempfile::tempdir().unwrap();
        let dir_a = tmp.path().join("a");
        let dir_b = tmp.path().join("b");
        fs::create_dir_all(&dir_a).unwrap();
        fs::create_dir_all(&dir_b).unwrap();
        // Put mymod.beam in BOTH dirs; the first on the path must win.
        fs::write(dir_a.join("mymod.beam"), b"a").unwrap();
        fs::write(dir_b.join("mymod.beam"), b"b").unwrap();

        let path = CodePath::from_dirs([dir_a.clone(), dir_b]);
        assert_eq!(
            path.which(&atom("mymod")),
            Some(dir_a.join("mymod.beam")),
            "which must return the first directory on the path holding the file"
        );
    }

    #[test]
    fn where_is_file_resolves_arbitrary_filename_first_match_wins() {
        let tmp = tempfile::tempdir().unwrap();
        let dir_a = tmp.path().join("a");
        let dir_b = tmp.path().join("b");
        fs::create_dir_all(&dir_a).unwrap();
        fs::create_dir_all(&dir_b).unwrap();
        // An app resource (not a .beam) in both dirs; first on the path wins.
        fs::write(dir_a.join("foo.app"), b"a").unwrap();
        fs::write(dir_b.join("foo.app"), b"b").unwrap();

        let path = CodePath::from_dirs([dir_a.clone(), dir_b]);
        assert_eq!(
            path.where_is_file("foo.app"),
            Some(dir_a.join("foo.app")),
            "where_is_file must return the first dir on the path holding the file"
        );
        // The filename is taken verbatim -- no .beam extension is appended.
        assert_eq!(path.where_is_file("foo"), None);
        assert_eq!(path.where_is_file("ghost.app"), None);
    }

    /// OTP's `code:where_is_file/1` walks the active path front-to-back and
    /// stops at the first entry holding the file (`code.erl` `where_is_file/2`),
    /// and escript ebin directories live on that path. A primary-archive
    /// virtual directory is a path entry, so it must compete in path order,
    /// not after every directory.
    #[test]
    fn where_is_file_resolves_primary_archive_entries_in_path_order() {
        let tmp = tempfile::tempdir().unwrap();
        let host = tmp.path().join("host");
        fs::create_dir_all(&host).unwrap();
        fs::write(host.join("app.app"), b"host resource").unwrap();

        let zip = make_zip_with_files(&[
            ("app/ebin/", b""),
            ("app/ebin/app.app", b"archive resource"),
        ]);
        let archive_path = PathBuf::from("/fake/escript/ordered");
        let virtual_ebin = archive_path.join("app/ebin");

        // Primary-archive entry first on the path wins over the later host dir.
        let mut path = CodePath::new();
        path.set_primary_archive(archive_path.clone(), zip.clone());
        path.add_pathz(virtual_ebin.clone());
        path.add_pathz(host.clone());
        assert_eq!(
            path.where_is_file("app.app"),
            Some(virtual_ebin.join("app.app")),
            "the first path entry holding the file must win"
        );

        // Control: a host dir earlier on the path still beats the archive.
        let mut reversed = CodePath::new();
        reversed.set_primary_archive(archive_path, zip);
        reversed.add_pathz(host.clone());
        reversed.add_pathz(virtual_ebin);
        assert_eq!(
            reversed.where_is_file("app.app"),
            Some(host.join("app.app"))
        );
    }

    #[test]
    fn where_is_file_resolves_an_existing_directory_target() {
        let tmp = tempfile::tempdir().unwrap();
        let search_dir = tmp.path().join("search");
        let target_dir = search_dir.join("target");
        fs::create_dir_all(&target_dir).unwrap();

        let path = CodePath::from_dirs([search_dir]);
        assert_eq!(path.where_is_file("target"), Some(target_dir));
    }

    #[test]
    fn which_returns_none_for_absent_module() {
        let tmp = tempfile::tempdir().unwrap();
        let path = CodePath::from_dirs([tmp.path().to_path_buf()]);
        assert_eq!(path.which(&atom("ghost")), None);
    }

    #[test]
    fn which_skips_dir_without_the_beam_and_finds_later_one() {
        let tmp = tempfile::tempdir().unwrap();
        let empty = tmp.path().join("empty");
        let real = tmp.path().join("real");
        fs::create_dir_all(&empty).unwrap();
        fs::create_dir_all(&real).unwrap();
        fs::write(real.join("found.beam"), b"x").unwrap();

        let path = CodePath::from_dirs([empty, real.clone()]);
        assert_eq!(path.which(&atom("found")), Some(real.join("found.beam")));
    }

    #[test]
    fn resolve_module_clean_miss_is_none() {
        let tmp = tempfile::tempdir().unwrap();
        let path = CodePath::from_dirs([tmp.path().to_path_buf()]);
        assert_eq!(path.resolve_module(&atom("ghost")), Ok(None));
    }

    #[test]
    fn resolve_module_returns_matching_filename_and_bytes() {
        let tmp = tempfile::tempdir().unwrap();
        let beam = tmp.path().join("found.beam");
        fs::write(&beam, b"beam bytes").unwrap();
        let path = CodePath::from_dirs([tmp.path().to_path_buf()]);

        assert_eq!(
            path.resolve_module(&atom("found")).unwrap(),
            Some(ResolvedModule::raw(beam, b"beam bytes".to_vec()))
        );
    }

    #[test]
    fn resolve_module_rejects_a_host_file_larger_than_the_archive_entry_limit() {
        let dir = tempfile::tempdir().unwrap();
        let filename = dir.path().join("oversized.beam");
        fs::File::create(&filename)
            .unwrap()
            .set_len(crate::MAX_ARCHIVE_ENTRY_BYTES + 1)
            .unwrap();
        let path = CodePath::from_dirs([dir.path().to_owned()]);
        let Err(error) = path.resolve_module(&atom("oversized")) else {
            panic!("oversized module was admitted");
        };
        assert_eq!(error.path, filename);
        assert!(error.to_string().contains("byte limit"), "{error}");
    }

    #[cfg(unix)]
    #[test]
    fn resolve_module_reports_filesystem_failure_when_no_source_succeeds() {
        use std::os::unix::fs::symlink;

        let tmp = tempfile::tempdir().unwrap();
        let beam = tmp.path().join("looped.beam");
        symlink("looped.beam", &beam).unwrap();
        let path = CodePath::from_dirs([tmp.path().to_path_buf()]);

        let error = path.resolve_module(&atom("looped")).unwrap_err();
        assert_eq!(error.source_kind, ModuleSourceKind::Filesystem);
        assert_eq!(error.path, beam);
        assert!(matches!(error.kind, ModuleReadErrorKind::Io(_)));
        assert_eq!(error.entry, None);
    }

    #[cfg(unix)]
    #[test]
    fn resolve_module_later_success_beats_earlier_operational_failure() {
        use std::os::unix::fs::symlink;

        let tmp = tempfile::tempdir().unwrap();
        let broken = tmp.path().join("broken");
        let healthy = tmp.path().join("healthy");
        fs::create_dir_all(&broken).unwrap();
        fs::create_dir_all(&healthy).unwrap();
        symlink("choice.beam", broken.join("choice.beam")).unwrap();
        fs::write(healthy.join("choice.beam"), b"later").unwrap();
        let path = CodePath::from_dirs([broken, healthy.clone()]);

        assert_eq!(
            path.resolve_module(&atom("choice")).unwrap(),
            Some(ResolvedModule::raw(
                healthy.join("choice.beam"),
                b"later".to_vec(),
            ))
        );
    }

    #[test]
    fn first_operational_source_error_wins_when_no_source_succeeds() {
        let tmp = tempfile::tempdir().unwrap();
        let first = tmp.path().join("first.ez");
        let second = tmp.path().join("second.ez");
        fs::write(&first, b"not a zip").unwrap();
        fs::write(&second, b"also not a zip").unwrap();
        let path = CodePath::from_dirs([first.join("app/ebin"), second.join("other/ebin")]);
        let error = path.resolve_module(&atom("missing")).unwrap_err();
        assert_eq!(error.source_kind, ModuleSourceKind::EzArchive);
        assert_eq!(error.path, first);
        assert_eq!(error.entry.as_deref(), Some("app/ebin/missing.beam"));
        assert_eq!(error.kind, ModuleReadErrorKind::InvalidArchive);
    }

    #[test]
    fn malformed_ez_is_a_typed_source_failure() {
        let tmp = tempfile::tempdir().unwrap();
        let archive = tmp.path().join("broken.ez");
        fs::write(&archive, b"not a zip").unwrap();
        let path = CodePath::from_dirs([archive.clone()]);

        let error = path.resolve_module(&atom("missing")).unwrap_err();
        assert_eq!(error.source_kind, ModuleSourceKind::EzArchive);
        assert_eq!(error.path, archive);
        assert_eq!(error.kind, ModuleReadErrorKind::InvalidArchive);
    }

    #[test]
    fn direct_ez_resolution_reports_the_concrete_archive_entry() {
        let tmp = tempfile::tempdir().unwrap();
        let archive = tmp.path().join("demo.ez");
        fs::write(
            &archive,
            crate::bundle::ez_archive::tests::make_ez_bytes("demo-1.0", "inside", b"archive beam"),
        )
        .unwrap();
        let path = CodePath::from_dirs([archive.clone()]);
        let filename = archive.join("demo-1.0/ebin/inside.beam");

        assert_eq!(path.which(&atom("inside")), Some(filename.clone()));
        assert_eq!(
            path.resolve_module(&atom("inside")).unwrap(),
            Some(ResolvedModule::raw(filename, b"archive beam".to_vec()))
        );
    }

    #[test]
    fn malformed_embedded_archive_is_a_typed_source_failure() {
        let root = "/__dream_malformed_embedded__";
        let mut path = CodePath::from_dirs([Path::new(root).join("app/ebin")]);
        path.add_embedded_archive(crate::EmbeddedArchive::from_zip_bytes(
            b"not a zip".to_vec(),
            root,
        ));

        let error = path.resolve_module(&atom("missing")).unwrap_err();
        assert_eq!(error.source_kind, ModuleSourceKind::EmbeddedArchive);
        assert_eq!(error.path, PathBuf::from(root));
        assert_eq!(error.entry.as_deref(), Some("app/ebin/missing.beam"));
        assert_eq!(error.kind, ModuleReadErrorKind::InvalidArchive);
    }

    #[test]
    fn embedded_resolution_reports_the_exact_virtual_entry() {
        let root = "/__dream_embedded_resolution__";
        let ebin = Path::new(root).join("demo/ebin");
        let mut path = CodePath::from_dirs([ebin.clone()]);
        path.add_embedded_archive(crate::EmbeddedArchive::from_zip_bytes(
            make_zip_with_files(&[("demo/ebin/inside.beam", b"embedded beam")]),
            root,
        ));

        assert_eq!(
            path.resolve_module(&atom("inside")).unwrap(),
            Some(ResolvedModule::raw(
                ebin.join("inside.beam"),
                b"embedded beam".to_vec(),
            ))
        );
    }

    #[test]
    fn embedded_miss_uses_later_entries_instead_of_a_host_overlay() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("virtual");
        let ebin = root.join("demo/ebin");
        let later = tmp.path().join("later");
        let earlier = tmp.path().join("earlier");
        for dir in [&ebin, &later, &earlier] {
            fs::create_dir_all(dir).unwrap();
            fs::write(dir.join("missing.beam"), dir.to_string_lossy().as_bytes()).unwrap();
        }
        let mut path = CodePath::from_dirs([ebin.clone()]);
        path.add_embedded_archive(crate::EmbeddedArchive::from_zip_bytes(
            make_zip_with_files(&[("demo/ebin/present.beam", b"embedded beam")]),
            root.to_str().unwrap(),
        ));
        let module = atom("missing");
        assert_eq!(path.which(&module), None);
        assert_eq!(path.resolve_module(&module).unwrap(), None);
        assert_eq!(path.where_is_file("missing.beam"), None);

        path.add_pathz(later.clone());
        assert_eq!(path.which(&module), Some(later.join("missing.beam")));
        assert_eq!(
            path.resolve_module(&module).unwrap(),
            Some(ResolvedModule::raw(
                later.join("missing.beam"),
                later.to_string_lossy().as_bytes().to_vec(),
            ))
        );
        assert_eq!(
            path.where_is_file("missing.beam"),
            Some(later.join("missing.beam"))
        );

        path.add_patha(earlier.clone());
        assert_eq!(path.which(&module), Some(earlier.join("missing.beam")));
        assert_eq!(
            path.resolve_module(&module).unwrap().unwrap().bytes,
            earlier.to_string_lossy().as_bytes(),
        );
        assert_eq!(
            path.where_is_file("missing.beam"),
            Some(earlier.join("missing.beam"))
        );
    }

    #[test]
    fn embedded_lookup_keeps_directory_and_absolute_host_targets() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("virtual");
        let ebin = root.join("demo/ebin");
        let host = tmp.path().join("absolute.beam");
        fs::write(&host, b"host beam").unwrap();
        let mut path = CodePath::from_dirs([ebin.clone()]);
        path.add_embedded_archive(crate::EmbeddedArchive::from_zip_bytes(
            make_zip_with_files(&[("demo/ebin/nested/item", b"virtual file")]),
            root.to_str().unwrap(),
        ));
        assert_eq!(path.where_is_file("nested"), Some(ebin.join("nested")));
        assert_eq!(
            path.where_is_file(host.to_str().unwrap()),
            Some(host.clone())
        );
        let absolute_module = atom(host.with_extension("").to_str().unwrap());
        assert_eq!(path.which(&absolute_module), Some(host.clone()));
        assert_eq!(
            path.resolve_module(&absolute_module).unwrap(),
            Some(ResolvedModule::raw(host, b"host beam".to_vec()))
        );
    }

    #[test]
    fn empty_primary_archive_with_local_header_magic_in_its_comment_parses() {
        // A memberless archive is just its end-of-central-directory record.
        // Its comment here carries the `PK\x03\x04` local-file-header magic,
        // which no framing scan may mistake for the archive start.
        let comment = b"PK\x03\x04trailing";
        let mut empty_zip = Vec::new();
        empty_zip.extend_from_slice(&0x0605_4B50_u32.to_le_bytes());
        empty_zip.extend_from_slice(&0_u16.to_le_bytes()); // disk number
        empty_zip.extend_from_slice(&0_u16.to_le_bytes()); // central dir disk
        empty_zip.extend_from_slice(&0_u16.to_le_bytes()); // entries on disk
        empty_zip.extend_from_slice(&0_u16.to_le_bytes()); // total entries
        empty_zip.extend_from_slice(&0_u32.to_le_bytes()); // central dir size
        empty_zip.extend_from_slice(&0_u32.to_le_bytes()); // central dir offset
        empty_zip.extend_from_slice(&(comment.len() as u16).to_le_bytes());
        empty_zip.extend_from_slice(comment);
        let archive = PathBuf::from("/__dream_empty_escript__");
        let mut path = CodePath::new();
        path.set_primary_archive(archive.clone(), empty_zip);
        path.add_pathz(archive.join("ebin"));

        // The archive opens cleanly and simply holds no modules.
        assert_eq!(
            path.resolve_module(&atom("absent")).unwrap(),
            None,
            "an empty primary archive parses and serves no module"
        );
    }

    #[test]
    fn malformed_primary_archive_is_a_typed_source_failure() {
        let archive = PathBuf::from("/__dream_malformed_escript__");
        let mut path = CodePath::from_dirs([archive.join("app/ebin")]);
        path.set_primary_archive(archive.clone(), b"not a zip".to_vec());

        let error = path.resolve_module(&atom("missing")).unwrap_err();
        assert_eq!(error.source_kind, ModuleSourceKind::PrimaryArchive);
        assert_eq!(error.path, archive);
        assert_eq!(error.entry.as_deref(), Some("app/ebin/missing.beam"));
        assert_eq!(error.kind, ModuleReadErrorKind::InvalidArchive);
    }

    #[test]
    fn later_filesystem_module_beats_malformed_earlier_archive() {
        let tmp = tempfile::tempdir().unwrap();
        let archive = tmp.path().join("broken.ez");
        let healthy = tmp.path().join("healthy");
        fs::write(&archive, b"not a zip").unwrap();
        fs::create_dir_all(&healthy).unwrap();
        fs::write(healthy.join("choice.beam"), b"healthy").unwrap();
        let path = CodePath::from_dirs([archive, healthy.clone()]);

        assert_eq!(
            path.resolve_module(&atom("choice")).unwrap(),
            Some(ResolvedModule::raw(
                healthy.join("choice.beam"),
                b"healthy".to_vec(),
            ))
        );
    }

    // -----------------------------------------------------------------------
    // ERL_LIBS expansion
    // -----------------------------------------------------------------------

    #[test]
    fn erl_libs_expands_to_app_ebin_children() {
        let tmp = tempfile::tempdir().unwrap();
        // Layout: <lib>/appfoo/ebin, <lib>/appbar/ebin, <lib>/noebin/src.
        let lib = tmp.path().join("lib");
        let foo_ebin = lib.join("appfoo").join("ebin");
        let bar_ebin = lib.join("appbar").join("ebin");
        let no_ebin = lib.join("noebin").join("src");
        fs::create_dir_all(&foo_ebin).unwrap();
        fs::create_dir_all(&bar_ebin).unwrap();
        fs::create_dir_all(&no_ebin).unwrap();

        let sources = CodePathSources {
            erl_libs: Some(lib.into_os_string()),
            ..Default::default()
        };
        let got = libraries(&sources);
        // Both ebin dirs present; the non-ebin app contributes nothing.
        assert!(got.contains(&bar_ebin), "appbar/ebin must be on the path");
        assert!(got.contains(&foo_ebin), "appfoo/ebin must be on the path");
        assert_eq!(got.len(), 2, "only the two */ebin dirs, not noebin/src");
    }

    /// OTP's `code_server:make_path/3` falls back to the bundle directory itself
    /// when neither `<bundle>/ebin` nor an `.ez` archive `ebin` exists, and
    /// `get_user_lib_dirs_1/1` keeps any entry whose basename is `"ebin"`.
    /// Therefore a direct `<lib>/ebin` directory survives unless `<lib>/ebin/ebin`
    /// already shadows it, whereas a regular file named `ebin` or an unversioned
    /// non-`ebin` directory does not.
    #[test]
    fn erl_libs_accepts_a_direct_ebin_child_directory() {
        let tmp = tempfile::tempdir().unwrap();

        let direct_lib = tmp.path().join("direct");
        let direct_ebin = direct_lib.join("ebin");
        let app_ebin = direct_lib.join("app1").join("ebin");
        fs::create_dir_all(&direct_ebin).unwrap();
        fs::create_dir_all(&app_ebin).unwrap();

        let direct_sources = CodePathSources {
            erl_libs: Some(direct_lib.into_os_string()),
            ..Default::default()
        };
        assert_eq!(libraries(&direct_sources), &[app_ebin, direct_ebin]);

        let nested_lib = tmp.path().join("nested");
        let nested_ebin = nested_lib.join("ebin").join("ebin");
        fs::create_dir_all(&nested_ebin).unwrap();
        let nested_sources = CodePathSources {
            erl_libs: Some(nested_lib.into_os_string()),
            ..Default::default()
        };
        assert_eq!(libraries(&nested_sources), &[nested_ebin]);

        let versioned_lib = tmp.path().join("versioned");
        fs::create_dir_all(versioned_lib.join("ebin-1.0").join("src")).unwrap();
        let versioned_sources = CodePathSources {
            erl_libs: Some(versioned_lib.into_os_string()),
            ..Default::default()
        };
        assert!(libraries(&versioned_sources).is_empty());

        let file_lib = tmp.path().join("file_only");
        fs::create_dir_all(&file_lib).unwrap();
        fs::write(file_lib.join("ebin"), b"not a directory").unwrap();
        let file_sources = CodePathSources {
            erl_libs: Some(file_lib.into_os_string()),
            ..Default::default()
        };
        assert!(libraries(&file_sources).is_empty());
    }

    /// `code_server:choose_bundles/1` keeps one bundle per application name,
    /// the highest numeric version. Adding every version instead let the
    /// lexicographically-first `foo-1.0/ebin` shadow the `foo-2.0/ebin` OTP
    /// would have selected.
    #[test]
    fn library_dirs_keep_only_the_highest_version_of_each_application() {
        let tmp = tempfile::tempdir().unwrap();
        let lib = tmp.path().join("lib");
        let old = lib.join("foo-1.0").join("ebin");
        let new = lib.join("foo-2.0").join("ebin");
        let other = lib.join("bar-0.1").join("ebin");
        fs::create_dir_all(&old).unwrap();
        fs::create_dir_all(&new).unwrap();
        fs::create_dir_all(&other).unwrap();

        let path = CodePath::from_library_dirs(&[lib]);
        assert_eq!(path.get_path(), &[other, new]);
    }

    #[test]
    fn library_dirs_rank_unbounded_numeric_versions_and_equivalent_spellings() {
        let root = tempfile::tempdir().unwrap();
        for name in [
            "same-01.2",
            "same-1.02",
            "large-18446744073709551615",
            "large-18446744073709551616",
        ] {
            fs::create_dir_all(root.path().join(name).join("ebin")).unwrap();
        }
        assert_eq!(
            expand_library_dirs([root.path()], &ez_archive::ArchiveCache::default()),
            [
                root.path().join("large-18446744073709551616/ebin"),
                root.path().join("same-1.02/ebin"),
            ]
        );
    }

    /// A version with a non-numeric component is not comparable
    /// (`code_server:vsn_to_num/1` rejects it), so the entry keeps its own full
    /// name as its bundle name and does not compete with a numeric sibling.
    #[test]
    fn library_dirs_treat_a_non_numeric_version_as_its_own_bundle() {
        let tmp = tempfile::tempdir().unwrap();
        let lib = tmp.path().join("lib");
        let numeric = lib.join("foo-1.0").join("ebin");
        let tagged = lib.join("foo-rc1").join("ebin");
        fs::create_dir_all(&numeric).unwrap();
        fs::create_dir_all(&tagged).unwrap();

        let path = CodePath::from_library_dirs(&[lib]);
        assert_eq!(path.get_path(), &[numeric, tagged]);
    }

    /// `code_server:make_path/3` falls back to `<lib>/<base>.ez/<app>/ebin`
    /// and `<lib>/<base>.ez/<base>/ebin` when the bundle has no plain `ebin`
    /// directory, which is how an `ERL_LIBS` tree of `.ez` bundles reaches the
    /// code path at all. Scanning only for real `ebin` directories dropped
    /// every `.ez`-packaged application silently.
    #[test]
    fn library_dirs_expand_an_ez_bundle_to_its_in_archive_ebin() {
        let tmp = tempfile::tempdir().unwrap();
        let lib = tmp.path().join("lib");
        fs::create_dir_all(&lib).unwrap();
        let archive = lib.join("pkg-0.1.ez");
        fs::write(
            &archive,
            ez_archive::tests::make_ez_bytes("pkg-0.1", "pkg_module", b"BEAM"),
        )
        .unwrap();

        let path = CodePath::from_library_dirs(&[lib]);
        assert_eq!(path.get_path(), &[archive.join("pkg-0.1").join("ebin")]);
    }

    /// The documented tie-break: "the code server first chooses the regular
    /// directory if it exists and second from the archive"
    /// (`lib/kernel/src/code.erl`, archive documentation), which
    /// `code_server:choose/3` implements in its equal-version clause.
    #[test]
    fn library_dirs_prefer_a_plain_directory_over_an_equal_version_archive() {
        let tmp = tempfile::tempdir().unwrap();
        let lib = tmp.path().join("lib");
        let plain = lib.join("pkg-0.1").join("ebin");
        fs::create_dir_all(&plain).unwrap();
        fs::write(
            lib.join("pkg-0.1.ez"),
            ez_archive::tests::make_ez_bytes("pkg-0.1", "pkg_module", b"BEAM"),
        )
        .unwrap();

        let path = CodePath::from_library_dirs(&[lib]);
        assert_eq!(path.get_path(), &[plain]);
    }

    /// `is_valid_path_entry` is `code_server:check_path/1`: it accepts every
    /// source this code path can actually load from, because
    /// `erl_prim_loader:read_file_info/1` reports archive interiors as
    /// directories just like real ones.
    #[test]
    fn is_valid_path_entry_accepts_every_servable_source() {
        let tmp = tempfile::tempdir().unwrap();
        let real = tmp.path().join("real");
        fs::create_dir_all(&real).unwrap();
        let archive = tmp.path().join("pkg-0.1.ez");
        fs::write(
            &archive,
            ez_archive::tests::make_ez_bytes("pkg-0.1", "pkg_module", b"BEAM"),
        )
        .unwrap();

        let mut path = CodePath::new();
        assert!(path.is_valid_path_entry(&real));
        assert!(path.is_valid_path_entry(&archive.join("pkg-0.1/ebin")));
        assert!(!path.is_valid_path_entry(&tmp.path().join("absent")));
        assert!(!path.is_valid_path_entry(&archive.join("pkg-0.1/absent")));

        // An embedded virtual `ebin` is a directory once its archive is
        // registered, and not before -- which is why the mutators cannot
        // validate.
        let embedded = crate::EmbeddedArchive::from_zip_bytes(
            make_zip_with_files(&[("lib/kernel-9.2/ebin/kernel.beam", b"BEAM")]),
            "/embedded/otp",
        );
        let virtual_ebin = PathBuf::from("/embedded/otp/lib/kernel-9.2/ebin");
        assert!(!path.is_valid_path_entry(&virtual_ebin));
        path.add_embedded_archive(embedded);
        assert!(path.is_valid_path_entry(&virtual_ebin));
        assert!(!path.is_valid_path_entry(&PathBuf::from("/embedded/otp/lib/absent")));

        let primary = tmp.path().join("escript");
        path.set_primary_archive(
            primary.clone(),
            make_zip_with_files(&[("app/ebin/", b""), ("app/ebin/mod.beam", b"BEAM")]),
        );
        assert!(path.is_valid_path_entry(&primary));
        assert!(path.is_valid_path_entry(&primary.join("app/ebin")));
        assert!(!path.is_valid_path_entry(&primary.join("app/ebin/mod.beam")));
    }

    #[test]
    fn is_valid_path_entry_keeps_embedded_prefixes_isolated_from_host_dirs() {
        let tmp = tempfile::tempdir().unwrap();
        let shadowed_root = tmp.path().join("embedded_shadow");
        let host_only_ebin = shadowed_root.join("lib/absent-1.0/ebin");
        fs::create_dir_all(&host_only_ebin).unwrap();

        let embedded = crate::EmbeddedArchive::from_zip_bytes(
            make_zip_with_files(&[("lib/kernel-9.2/ebin/kernel.beam", b"BEAM")]),
            shadowed_root.to_str().unwrap(),
        );
        let mut path = CodePath::new();
        path.add_embedded_archive(embedded);

        assert!(path.is_valid_path_entry(&shadowed_root.join("lib/kernel-9.2/ebin")));
        assert!(
            !path.is_valid_path_entry(&host_only_ebin),
            "host directories under an owned embedded prefix must not validate as servable entries"
        );
    }

    #[test]
    fn programmatic_library_dirs_expand_ebins_in_input_order() {
        let tmp = tempfile::tempdir().unwrap();
        let first = tmp.path().join("first");
        let second = tmp.path().join("second");
        let first_ebin = first.join("alpha-1.0").join("ebin");
        let second_ebin = second.join("beta-1.0").join("ebin");
        fs::create_dir_all(&first_ebin).unwrap();
        fs::create_dir_all(&second_ebin).unwrap();

        let path = CodePath::from_library_dirs(&[first, second]);
        assert_eq!(path.get_path(), &[first_ebin, second_ebin]);
    }

    #[test]
    fn erl_libs_uses_the_platform_path_separator() {
        let tmp = tempfile::tempdir().unwrap();
        let first = tmp.path().join("first");
        let second = tmp.path().join("second");
        let first_ebin = first.join("alpha-1.0").join("ebin");
        let second_ebin = second.join("beta-1.0").join("ebin");
        fs::create_dir_all(&first_ebin).unwrap();
        fs::create_dir_all(&second_ebin).unwrap();
        let erl_libs = std::env::join_paths([first, second]).unwrap();

        let sources = CodePathSources {
            erl_libs: Some(erl_libs),
            ..Default::default()
        };

        assert_eq!(libraries(&sources), &[first_ebin, second_ebin]);
    }

    #[test]
    fn erl_libs_skips_nonexistent_entries() {
        let erl_libs = std::env::join_paths(["/no/such/lib/dir", "/also/missing"]).unwrap();
        let sources = CodePathSources {
            erl_libs: Some(erl_libs),
            ..Default::default()
        };
        let path = libraries(&sources);
        assert!(
            path.is_empty(),
            "missing ERL_LIBS dirs must be silently skipped (OTP list_dir error -> drop)"
        );
    }

    // -----------------------------------------------------------------------
    // Primary archive (escript ZIP) support
    // -----------------------------------------------------------------------

    /// Build a minimal ZIP archive in memory containing a fake `.beam` at
    /// `<app>/ebin/<module>.beam`.  Not a valid BEAM binary; only exercises
    /// archive read-back and directory enumeration.
    fn make_zip_bytes(entries: &[(&str, &str, &[u8])]) -> Vec<u8> {
        use std::io::Write;
        let mut buf = Vec::new();
        {
            let cursor = std::io::Cursor::new(&mut buf);
            let mut zip = zip::ZipWriter::new(cursor);
            let opts = zip::write::FileOptions::default()
                .compression_method(zip::CompressionMethod::Stored);
            for (app, module, content) in entries {
                zip.add_directory(format!("{}/ebin/", app), Default::default())
                    .expect("add_directory");
                zip.start_file(format!("{}/ebin/{}.beam", app, module), opts)
                    .expect("start_file");
                zip.write_all(content).expect("write_all");
            }
            zip.finish().expect("finish");
        }
        buf
    }

    /// Build an in-memory ZIP from explicit `(entry_path, content)` pairs, so
    /// tests can place arbitrary resources (e.g. a `.app`) at any path inside
    /// the archive, not just `<app>/ebin/<module>.beam`.
    fn make_zip_with_files(entries: &[(&str, &[u8])]) -> Vec<u8> {
        use std::io::Write;
        let mut buf = Vec::new();
        {
            let cursor = std::io::Cursor::new(&mut buf);
            let mut zip = zip::ZipWriter::new(cursor);
            let opts = zip::write::FileOptions::default()
                .compression_method(zip::CompressionMethod::Stored);
            for (path, content) in entries {
                zip.start_file((*path).to_string(), opts)
                    .expect("start_file");
                zip.write_all(content).expect("write_all");
            }
            zip.finish().expect("finish");
        }
        buf
    }

    #[test]
    fn embedded_candidate_metadata_preserves_shadowing_and_archive_identity() {
        let root = "/__dream_candidate_metadata__";
        let dir = Path::new(root).join("lib/demo/ebin");
        let archive = crate::EmbeddedArchive::from_zip_bytes(
            make_zip_with_files(&[
                ("lib/demo/ebin/inside.beam", b"first"),
                ("lib/demo/ebin/zebra.beam", b"last"),
                ("lib/demo/ebin/nested/hidden.beam", b"nested"),
                ("lib/demo/ebin/demo.app", b"resource"),
            ]),
            root,
        );
        let mut path = CodePath::from_dirs([dir.clone()]);
        path.add_embedded_archive(archive.clone());
        let (selected, filename) = path.selected_embedded_module(&atom("inside")).unwrap();
        assert_eq!(selected, archive);
        assert!(path.leading_embedded_module(&atom("inside")).is_some());
        assert_eq!(filename, dir.join("inside.beam"));
        assert_eq!(
            path.embedded_module_siblings(&selected, &dir, 1),
            ["inside"]
        );
        let host = tempfile::tempdir().unwrap();
        std::fs::write(host.path().join("inside.beam"), b"shadow").unwrap();
        path.add_patha(host.path());
        assert!(path.selected_embedded_module(&atom("inside")).is_none());
        assert!(path.leading_embedded_module(&atom("inside")).is_none());
        assert_eq!(
            path.resolve_module(&atom("inside")).unwrap().unwrap().bytes,
            b"shadow"
        );
        path.del_path(host.path().to_str().unwrap());
        path.add_embedded_archive(crate::EmbeddedArchive::from_zip_bytes(
            make_zip_with_files(&[("lib/demo/ebin/inside.beam", b"replacement")]),
            root,
        ));
        let (replacement, _) = path.selected_embedded_module(&atom("inside")).unwrap();
        assert_ne!(selected, replacement);
        assert!(path.embedded_module_siblings(&selected, &dir, 8).is_empty());
    }

    fn code_path_with_embedded_file(root: &str, contents: &[u8]) -> (CodePath, PathBuf) {
        let archive = crate::EmbeddedArchive::from_zip_bytes(
            make_zip_with_files(&[("include/file.hrl", contents)]),
            root,
        );
        let virtual_path = Path::new(root).join("include/file.hrl");
        let mut code_path = CodePath::new();
        code_path.add_embedded_archive(archive);
        (code_path, virtual_path)
    }

    #[test]
    fn independent_code_paths_own_independent_materialization_roots() {
        let (first, virtual_path) =
            code_path_with_embedded_file("/__dream_materialization_test__", b"first");
        let (second, second_virtual_path) =
            code_path_with_embedded_file("/__dream_materialization_test__", b"second");

        let first_file = first
            .materialize_embedded_file(&virtual_path)
            .unwrap()
            .unwrap();
        let second_file = second
            .materialize_embedded_file(&second_virtual_path)
            .unwrap()
            .unwrap();
        let first_root = first_file.parent().unwrap().to_path_buf();
        let second_root = second_file.parent().unwrap().to_path_buf();

        assert_ne!(first_root, second_root);
        assert_eq!(fs::read(&first_file).unwrap(), b"first");
        assert_eq!(fs::read(&second_file).unwrap(), b"second");

        drop(first);
        assert!(!first_root.exists());
        assert!(second_root.exists());
        assert!(second_file.exists());

        drop(second);
        assert!(!second_root.exists());
    }

    #[test]
    fn code_path_clones_share_materializations_without_changing_equality() {
        let (code_path, virtual_path) =
            code_path_with_embedded_file("/__dream_materialization_clone_test__", b"shared");
        let clone = code_path.clone();
        assert_eq!(code_path, clone);

        let first_file = code_path
            .materialize_embedded_file(&virtual_path)
            .unwrap()
            .unwrap();
        let second_file = clone
            .materialize_embedded_file(&virtual_path)
            .unwrap()
            .unwrap();
        let root = first_file.parent().unwrap().to_path_buf();

        assert_eq!(first_file, second_file);
        assert_eq!(code_path, clone);
        drop(code_path);
        assert!(root.exists());
        drop(clone);
        assert!(!root.exists());
    }

    #[test]
    fn replacement_content_gets_a_new_backing_file() {
        let root = "/__dream_materialization_replace_test__";
        let (mut code_path, virtual_path) = code_path_with_embedded_file(root, b"old");
        let old_file = code_path
            .materialize_embedded_file(&virtual_path)
            .unwrap()
            .unwrap();

        code_path.add_embedded_archive(crate::EmbeddedArchive::from_zip_bytes(
            make_zip_with_files(&[("include/file.hrl", b"new")]),
            root,
        ));
        let new_file = code_path
            .materialize_embedded_file(&virtual_path)
            .unwrap()
            .unwrap();

        assert_ne!(old_file, new_file);
        assert_eq!(fs::read(old_file).unwrap(), b"old");
        assert_eq!(fs::read(new_file).unwrap(), b"new");
    }

    #[test]
    fn materialization_registers_and_runs_its_exit_cleanup() {
        let (code_path, virtual_path) =
            code_path_with_embedded_file("/__dream_materialization_exit_test__", b"contents");
        let file = code_path
            .materialize_embedded_file(&virtual_path)
            .unwrap()
            .unwrap();
        let root = file.parent().unwrap().to_path_buf();
        assert!(root.is_dir());
        assert!(
            code_path
                .materializations
                .hard_exit_registered
                .get()
                .is_some()
        );

        code_path.materializations.cleanup_before_process_exit();

        assert!(!root.exists());
    }

    #[test]
    fn concurrent_materialization_returns_one_live_path() {
        let (code_path, virtual_path) =
            code_path_with_embedded_file("/__dream_materialization_race_test__", b"shared");
        let code_path = Arc::new(code_path);
        let barrier = Arc::new(std::sync::Barrier::new(8));
        let threads: Vec<_> = (0..8)
            .map(|_| {
                let code_path = Arc::clone(&code_path);
                let barrier = Arc::clone(&barrier);
                let virtual_path = virtual_path.clone();
                std::thread::spawn(move || {
                    barrier.wait();
                    code_path
                        .materialize_embedded_file(&virtual_path)
                        .unwrap()
                        .unwrap()
                })
            })
            .collect();
        let paths: Vec<_> = threads
            .into_iter()
            .map(|thread| thread.join().unwrap())
            .collect();

        assert!(paths.iter().all(|path| path == &paths[0]));
        assert_eq!(fs::read(&paths[0]).unwrap(), b"shared");
        let root = paths[0].parent().unwrap().to_path_buf();
        drop(code_path);
        assert!(!root.exists());
    }

    #[test]
    fn primary_archive_enumerates_ebin_dirs_in_sorted_order() {
        let zip = make_zip_bytes(&[
            ("rebar", "rebar3", b"FAKE"),
            ("rebar", "shared", b"FAKE2"),
            ("bbmustache", "bbmustache", b"FAKE3"),
        ]);
        let mut path = CodePath::new();
        path.set_primary_archive(PathBuf::from("/fake/escript"), zip);
        assert_eq!(
            path.enumerate_archive_ebin_dirs(),
            ["bbmustache/ebin", "rebar/ebin"]
        );
    }

    #[test]
    fn set_primary_archive_enables_which_and_resolve_module() {
        let fake_beam = b"BEAM_CONTENT_FOR_MYMOD";
        let zip_bytes = make_zip_bytes(&[("myapp", "mymod", fake_beam)]);

        // Simulate an escript at "/fake/escript/myscript".
        let archive_path = PathBuf::from("/fake/escript/myscript");
        let mut code_path = CodePath::new();
        code_path.set_primary_archive(archive_path.clone(), zip_bytes);

        // Step 4 in the probe: add the virtual ebin path to the code path.
        let virtual_ebin = archive_path.join("myapp/ebin");
        code_path.add_pathz(virtual_ebin);

        // `which` should resolve the module via the primary archive.
        let m = atom("mymod");
        let resolved = code_path.which(&m);
        assert!(
            resolved.is_some(),
            "which() must resolve module from primary archive"
        );
        assert!(
            resolved.unwrap().to_string_lossy().contains("mymod.beam"),
            "resolved path must contain module filename"
        );

        // `resolve_module` must return the actual bytes.
        let resolved = code_path.resolve_module(&m).unwrap();
        assert_eq!(
            resolved,
            Some(ResolvedModule::raw(
                archive_path.join("myapp/ebin/mymod.beam"),
                fake_beam.to_vec(),
            )),
            "resolve_module must return archive bytes"
        );
    }

    #[test]
    fn loader_lists_primary_and_ez_directories_in_archive_fold_order() {
        let zip = make_zip_with_files(&[
            ("app/", b""),
            ("app/ebin/", b""),
            ("app/ebin/first.beam", b"a"),
            ("app/ebin/second.beam", b"b"),
            ("empty/", b""),
        ]);
        let mut path = CodePath::new();
        let primary = PathBuf::from("/__dream_loader_primary__");
        path.set_primary_archive(primary.clone(), zip.clone());
        let expected = Some(Some(vec!["second.beam".into(), "first.beam".into()]));
        assert_eq!(
            path.loader_virtual_list_dir(&primary.join("app/ebin")),
            expected
        );
        assert_eq!(
            path.loader_virtual_list_dir(&primary.join("empty")),
            Some(Some(Vec::new()))
        );
        assert_eq!(
            path.loader_virtual_list_dir(&primary.join("missing")),
            Some(None)
        );

        let temp = tempfile::tempdir().unwrap();
        let ez = temp.path().join("app.ez");
        fs::write(&ez, zip).unwrap();
        assert_eq!(path.loader_virtual_list_dir(&ez.join("app/ebin")), expected);
        assert_eq!(path.loader_virtual_list_dir(temp.path()), None);
    }

    #[test]
    fn priv_dir_resolves_compound_archive_and_relative_disk_paths() {
        let temp = tempfile::tempdir().unwrap();
        // Name lookup strips the first hyphen; archive lookup strips the last.
        let compound_archive = temp.path().join("foo-bar-1.0.ez");
        fs::write(
            &compound_archive,
            make_zip_with_files(&[
                ("foo-bar/", b""),
                ("foo-bar/ebin/", b""),
                ("foo-bar/ebin/module.beam", b"BEAM"),
                ("foo-bar/priv/", b""),
                ("foo-bar/priv/data", b"private"),
            ]),
        )
        .unwrap();
        let compound_path = CodePath::from_dirs([temp.path().join("foo-bar-1.0/ebin")]);
        assert_eq!(
            compound_path.priv_dir("foo"),
            Some(compound_archive.join("foo-bar/priv"))
        );
        let relative = CodePath::from_dirs([PathBuf::from("relative/foo-1.0/ebin")]);
        assert_eq!(
            relative.priv_dir("foo"),
            Some(PathBuf::from("relative/foo-1.0/priv"))
        );
    }

    #[test]
    fn priv_dir_finds_generated_applications_by_their_validated_identity() {
        // A synthetic-root path entry alone proves nothing: without a
        // registered generated application behind it, neither the encoded
        // spelling nor any identity matches. Registered roots are covered by
        // the `ApplicationBundle::install` tests in `application_bundle.rs`.
        let unregistered =
            CodePath::from_dirs([PathBuf::from("/__dream_embedded_app__/my+app-1.0.0/ebin")]);
        assert_eq!(unregistered.priv_dir("my-app"), None);
        assert_eq!(unregistered.priv_dir("my+app"), None);
        let ordinary = CodePath::from_dirs([PathBuf::from("/lib/kernel-10.2/ebin")]);
        assert_eq!(
            ordinary.priv_dir("kernel"),
            Some(PathBuf::from("/lib/kernel-10.2/priv"))
        );
    }

    #[test]
    fn loader_lists_directories_inferred_from_archive_members() {
        let zip = make_zip_with_files(&[
            ("app/ebin/first.beam", b"a"),
            ("app/ebin/second.beam", b"b"),
            ("app/priv/nested/data", b"c"),
        ]);
        let temp = tempfile::tempdir().unwrap();
        let primary = temp.path().join("escript");
        let ez = temp.path().join("app.ez");
        fs::write(&ez, &zip).unwrap();
        let mut path = CodePath::new();
        path.set_primary_archive(primary.clone(), zip);
        for archive in [primary, ez] {
            assert_eq!(
                path.loader_virtual_list_dir(&archive),
                Some(Some(vec!["app".into()]))
            );
            assert_eq!(
                path.loader_virtual_list_dir(&archive.join("app")),
                Some(Some(vec!["priv".into(), "ebin".into()]))
            );
            assert_eq!(
                path.loader_virtual_list_dir(&archive.join("app/ebin")),
                Some(Some(vec!["second.beam".into(), "first.beam".into()]))
            );
            assert!(!path.is_valid_path_entry(&archive.join("app/ebin/first.beam")));
        }
    }

    #[test]
    fn read_file_from_primary_archive_serves_non_beam_resource() {
        // An escript archive carries a `.app` resource alongside its `.beam`
        // modules. `application:load/1` resolves it via `where_is_file` then
        // reads it through `erl_prim_loader:read_file/1`. The archive case
        // must serve the bytes the same way module reads do.
        let app_resource = b"{application,rebar,[{env,[{providers,[a,b]}]}]}.";
        let zip_with_app = make_zip_with_files(&[
            ("rebar/ebin/rebar3.beam", b"BEAM"),
            ("rebar/ebin/rebar.app", app_resource),
        ]);

        let archive_path = PathBuf::from("/fake/escript/rebar3");
        let mut code_path = CodePath::new();
        code_path.set_primary_archive(archive_path.clone(), zip_with_app);

        // `where_is_file` resolves the .app to a virtual path under the archive.
        let resolved = code_path
            .where_is_file("rebar.app")
            .expect("where_is_file must resolve the .app inside the primary archive");
        assert_eq!(resolved, archive_path.join("rebar/ebin/rebar.app"));

        // `read_file_from_primary_archive` on that virtual path returns bytes.
        let bytes = code_path.read_file_from_primary_archive(&resolved);
        assert_eq!(
            bytes.as_deref(),
            Some(app_resource as &[u8]),
            "read_file_from_primary_archive must return the .app resource bytes"
        );

        // A path outside the archive yields None (not a virtual entry).
        assert!(
            code_path
                .read_file_from_primary_archive(Path::new("/etc/hosts"))
                .is_none()
        );
    }

    /// A flat escript archive keeps its resources at the ZIP root.
    ///
    /// `escript:create/2` writes the archive without an `<app>/ebin/` layer,
    /// so `collect_ebin_dirs_from_names` finds nothing to prefix and the
    /// per-ebin scan cannot see the entry. `which` already has this root
    /// fallback (its case 4); `where_is_file` needs the same one, because
    /// `erl_prim_loader`'s archive split leaves an empty in-archive prefix and
    /// reads the entry name verbatim.
    #[test]
    fn where_is_file_resolves_a_root_level_entry_in_a_flat_primary_archive() {
        let app_resource = b"{application,flat,[]}.";
        let zip_bytes = make_zip_with_files(&[("flat.beam", b"BEAM"), ("flat.app", app_resource)]);

        let archive_path = PathBuf::from("/fake/escript/flat");
        let mut code_path = CodePath::new();
        code_path.set_primary_archive(archive_path.clone(), zip_bytes);

        assert_eq!(
            code_path.where_is_file("flat.app"),
            Some(archive_path.join("flat.app")),
        );
        // An absent name is still a clean miss.
        assert!(code_path.where_is_file("ghost.app").is_none());
    }

    #[test]
    fn primary_archive_with_escript_preamble_header() {
        // Simulate an escript: a text preamble followed by a ZIP.
        let preamble = b"#!/usr/bin/env escript\n%%!\n";
        let fake_beam = b"PREAMBLE_TEST";
        let zip_bytes = make_zip_bytes(&[("app", "mod", fake_beam)]);
        let mut escript = preamble.to_vec();
        escript.extend_from_slice(&zip_bytes);

        let archive_path = PathBuf::from("/tmp/test_script");
        let mut code_path = CodePath::new();
        code_path.set_primary_archive(archive_path.clone(), escript);
        code_path.add_pathz(archive_path.join("app/ebin"));

        let m = atom("mod");
        let resolved = code_path.resolve_module(&m).unwrap();
        assert_eq!(
            resolved,
            Some(ResolvedModule::raw(
                archive_path.join("app/ebin/mod.beam"),
                fake_beam.to_vec(),
            )),
            "escript preamble must be skipped when reading from primary archive"
        );
    }

    #[test]
    fn where_is_file_uses_central_directory_even_when_entry_cannot_be_opened() {
        let mut zip_bytes = make_zip_with_files(&[("app/ebin/app.app", b"{application,app,[]}.")]);
        // Corrupt the local file header signature so `ZipArchive::by_name`
        // rejects opening the entry while the central directory still lists it.
        assert_eq!(&zip_bytes[0..4], b"PK\x03\x04");
        zip_bytes[0..4].copy_from_slice(b"BAD!");
        {
            let mut archive = zip::ZipArchive::new(std::io::Cursor::new(&zip_bytes)).unwrap();
            assert!(archive.file_names().any(|n| n == "app/ebin/app.app"));
            assert!(archive.by_name("app/ebin/app.app").is_err());
        }

        let archive_path = PathBuf::from("/fake/escript/encrypted");
        let mut on_path = CodePath::new();
        on_path.set_primary_archive(archive_path.clone(), zip_bytes.clone());
        on_path.add_pathz(archive_path.join("app/ebin"));
        assert_eq!(
            on_path.where_is_file("app.app"),
            Some(archive_path.join("app/ebin/app.app")),
        );

        let mut fallback = CodePath::new();
        fallback.set_primary_archive(archive_path.clone(), zip_bytes);
        assert_eq!(
            fallback.where_is_file("app.app"),
            Some(archive_path.join("app/ebin/app.app")),
        );
    }
}
