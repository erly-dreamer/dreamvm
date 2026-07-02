//! Embedded OTP: a self-contained, in-memory OTP `lib/` tree served from a
//! single compressed (deflate) ZIP blob.
//!
//! # Why this exists
//!
//! A `dreamvm` binary built with the `embedded-otp` feature carries the full
//! OTP `.beam` set (the ~1300 modules under `<root>/lib/*/ebin`, plus the
//! `.app` resources and `releases/<vsn>/*.boot` scripts) inside the executable.
//! That lets the binary boot on a host with no OTP install on disk and no
//! `DREAM_OTP_ROOT` set: the runtime presents the embedded blob as a *virtual
//! OTP root* and every existing resolution path -- the boot-script `$ROOT`
//! expansion, `code:which/1`, `code:ensure_loaded/1`, `where_is_file/1` --
//! resolves against it unchanged.
//!
//! # The virtual-root convention
//!
//! Embedded files are keyed by their path relative to the OTP root, with `/`
//! separators (the ZIP entry convention): for example
//! `lib/kernel-11.0.1/ebin/kernel.beam` or `releases/29/no_dot_erlang.boot`.
//!
//! The runtime hands [`CodePath`](crate::CodePath) virtual code-path entries of
//! the form `<EMBEDDED_OTP_ROOT>/lib/<app>-<vsn>/ebin`, and resolves a `-boot`
//! value against `<EMBEDDED_OTP_ROOT>/bin/<name>.boot` etc. When such a path is
//! looked up, the resolver strips the [`EMBEDDED_OTP_ROOT`] prefix and reads the
//! remainder from the in-memory ZIP. Like the existing primary-archive (escript
//! ZIP) machinery in `code_path`, the bytes are held in memory; the ZIP central
//! directory is parsed once and cached (see [`EmbeddedOtp::archive`]), and each
//! entry is inflated on demand.
//!
//! # Compression
//!
//! The blob is a deflate ZIP. The full OTP `.beam` set is ~50 MB raw and
//! ~15-20 MB compressed; the loader takes raw `.beam` bytes, so a module is
//! decompressed lazily on first reference (profiling showed startup is
//! dominated by the interpreted boot *sequence*, not parsing, so there is no
//! pre-parsed/serialized-IR cache -- raw beam + lazy parse is correct).

use std::io::{Cursor, Read};
use std::path::Path;
use std::sync::Arc;

/// The sentinel virtual OTP root for the embedded set.
///
/// Chosen to be an absolute, clearly-synthetic path that cannot collide with a
/// real on-disk OTP install. Code-path entries and `$ROOT`-expanded boot paths
/// that begin with this prefix are served from the embedded ZIP rather than the
/// filesystem.
pub const EMBEDDED_OTP_ROOT: &str = "/__dream_embedded_otp__";

/// The sentinel virtual root for the embedded Elixir set.
///
/// Elixir ships as a set of OTP applications (`elixir`, `eex`, `ex_unit`,
/// `iex`, `logger`, `mix`) under `<install>/lib/<app>/ebin` -- the exact same
/// layout as OTP's own `lib/`. The embedded Elixir blob therefore reuses
/// [`EmbeddedOtp`] verbatim, distinguished only by this root: code-path entries
/// and `-elixir_root`-expanded paths that begin with this prefix are served
/// from the embedded Elixir ZIP. Kept disjoint from [`EMBEDDED_OTP_ROOT`] so a
/// single [`CodePath`](crate::CodePath) can register both blobs and route each
/// virtual path to the archive that owns it.
pub const EMBEDDED_ELIXIR_ROOT: &str = "/__dream_embedded_elixir__";

/// Owns an `Arc` clone of the blob so the cached [`zip::ZipArchive`] is not
/// self-referential (it would otherwise borrow `EmbeddedOtp::blob`). Derefs to
/// the byte slice, satisfying `Cursor`'s `AsRef<[u8]>` bound.
struct BlobBytes(Arc<std::borrow::Cow<'static, [u8]>>);

impl AsRef<[u8]> for BlobBytes {
    fn as_ref(&self) -> &[u8] {
        self.0.as_ref().as_ref()
    }
}

/// The cached, parsed-once ZIP reader over the embedded blob.
type CachedArchive = zip::ZipArchive<Cursor<BlobBytes>>;

/// An in-memory, compressed OTP `lib/` tree.
///
/// Cheap to clone (the blob and the parsed central directory are held behind
/// [`Arc`]s). Construct from the build-time-embedded bytes via
/// [`EmbeddedOtp::from_zip_bytes`].
#[derive(Clone)]
pub struct EmbeddedOtp {
    /// The virtual root this archive answers to (one of [`EMBEDDED_OTP_ROOT`]
    /// or [`EMBEDDED_ELIXIR_ROOT`]). A path is "owned" by this archive only when
    /// it lives under this prefix; the prefix is stripped to form the in-archive
    /// entry key. Lets one type back both the embedded OTP and Elixir blobs.
    root: &'static str,
    /// The deflate ZIP blob: entries keyed by path-relative-to-OTP-root.
    blob: Arc<std::borrow::Cow<'static, [u8]>>,
    /// The ZIP central directory, parsed ONCE and shared across clones.
    ///
    /// The previous design re-ran `ZipArchive::new` -- a full parse of the
    /// ~1300-entry central directory -- on EVERY lookup, so a cold boot loading
    /// ~150 modules re-parsed it ~150 times (measured ~12s in a debug build vs
    /// ~0.9s on a disk OTP). Parse once here; inflate each entry on demand. The
    /// `Mutex` serializes reads (one entry inflate at a time) -- boot module
    /// loads are effectively sequential and the lock is held only for the single
    /// `read_to_end` of one entry. `None` when the blob is malformed. Lazily
    /// initialized so construction stays cheap and a never-read handle never
    /// parses.
    archive: Arc<std::sync::OnceLock<Option<std::sync::Mutex<CachedArchive>>>>,
}

impl std::fmt::Debug for EmbeddedOtp {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EmbeddedOtp")
            .field("blob_len", &self.blob.len())
            .finish()
    }
}

impl PartialEq for EmbeddedOtp {
    /// Identity comparison: two handles are equal when they share the same
    /// `Arc` allocation. The embedded blob is process-global and never mutated,
    /// so pointer identity is the meaningful equality (and avoids comparing tens
    /// of megabytes). Distinct allocations carrying the same bytes compare
    /// unequal -- acceptable, as the runtime constructs exactly one handle.
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.blob, &other.blob)
    }
}

impl Eq for EmbeddedOtp {}

impl EmbeddedOtp {
    /// Build an embedded-OTP handle from a deflate ZIP blob.
    ///
    /// `bytes` is typically the `include_bytes!`-embedded build output
    /// (`&'static [u8]`), but an owned `Vec<u8>` works too (tests, a runtime
    /// archive read from disk). The bytes are validated lazily on first lookup.
    pub fn from_zip_bytes(bytes: impl Into<std::borrow::Cow<'static, [u8]>>) -> Self {
        Self::from_zip_bytes_with_root(bytes, EMBEDDED_OTP_ROOT)
    }

    /// Build an embedded handle from a deflate ZIP blob served under `root`.
    ///
    /// Same as [`from_zip_bytes`](Self::from_zip_bytes) but with an explicit
    /// virtual root, so the Elixir blob can be registered under
    /// [`EMBEDDED_ELIXIR_ROOT`] while the OTP blob keeps [`EMBEDDED_OTP_ROOT`].
    pub fn from_zip_bytes_with_root(
        bytes: impl Into<std::borrow::Cow<'static, [u8]>>,
        root: &'static str,
    ) -> Self {
        Self {
            root,
            blob: Arc::new(bytes.into()),
            archive: Arc::new(std::sync::OnceLock::new()),
        }
    }

    /// The virtual root this archive answers to.
    pub fn root(&self) -> &'static str {
        self.root
    }

    /// Run `f` against the parsed-once ZIP archive, initializing it on first use.
    /// Returns `None` if the blob is malformed or `f` returns `None`.
    fn with_archive<R>(&self, f: impl FnOnce(&mut CachedArchive) -> Option<R>) -> Option<R> {
        let cell = self.archive.get_or_init(|| {
            let cursor = Cursor::new(BlobBytes(Arc::clone(&self.blob)));
            zip::ZipArchive::new(cursor).ok().map(std::sync::Mutex::new)
        });
        let mut guard = cell.as_ref()?.lock().ok()?;
        f(&mut guard)
    }

    /// Number of bytes in the embedded (compressed) blob.
    pub fn blob_len(&self) -> usize {
        self.blob.len()
    }

    /// Read the `.beam` bytes for `module` under the virtual code-path entry
    /// `dir`, or `None` if `dir` is not an embedded virtual dir or the module is
    /// absent.
    ///
    /// `dir` is a code-path entry such as
    /// `<EMBEDDED_OTP_ROOT>/lib/kernel-11.0.1/ebin`; the in-archive entry is
    /// `lib/kernel-11.0.1/ebin/<module>.beam`.
    pub fn read_module_bytes(&self, dir: &Path, module: &str) -> Option<Vec<u8>> {
        let entry = self.module_entry_name(dir, module)?;
        self.read_entry(&entry)
    }

    /// The virtual ZIP entry name for `<dir>/<module>.beam`, or `None` if `dir`
    /// is not under the embedded root. Shared by [`Self::read_module_bytes`] and
    /// [`Self::contains_module`].
    fn module_entry_name(&self, dir: &Path, module: &str) -> Option<String> {
        let rel = self.strip_root(dir)?;
        Some(if rel.is_empty() {
            format!("{module}.beam")
        } else {
            format!("{}/{module}.beam", rel.trim_end_matches('/'))
        })
    }

    /// Whether `<dir>/<module>.beam` EXISTS in the embedded set, WITHOUT inflating
    /// it. `CodePath::which` checks module existence per code-path dir; using
    /// `read_module_bytes(..).is_some()` there decompressed the whole module just
    /// to discard it (~20% of a message-passing workload, since boot + lazy loads
    /// probe every dir). `by_name` locates the entry via the parsed central
    /// directory's O(1) name map and reads only its local header -- no payload
    /// inflate.
    pub fn contains_module(&self, dir: &Path, module: &str) -> bool {
        let Some(entry) = self.module_entry_name(dir, module) else {
            return false;
        };
        self.with_archive(|zip| Some(zip.by_name(&entry).is_ok()))
            .unwrap_or(false)
    }

    /// Read an arbitrary file (e.g. a `.app` resource or a `.boot` script) at
    /// the virtual path `path`, or `None` if `path` is not under the embedded
    /// root or the entry is absent.
    pub fn read_file(&self, path: &Path) -> Option<Vec<u8>> {
        let rel = self.strip_root(path)?;
        if rel.is_empty() {
            return None;
        }
        self.read_entry(rel.trim_end_matches('/'))
    }

    /// True when `path` is (or lives under) the embedded virtual OTP root.
    pub fn owns(&self, path: &Path) -> bool {
        self.strip_root(path).is_some()
    }

    /// The virtual `<root>/lib/<app>-<vsn>/ebin` directories present in the
    /// embedded set, sorted. The CLI adds these to the code path (and sticks
    /// them) exactly as it does for a discovered on-disk install, so kernel /
    /// stdlib / etc. resolve on first reference.
    pub fn lib_ebin_dirs(&self) -> Vec<std::path::PathBuf> {
        self.with_archive(|zip| {
            let mut dirs = std::collections::BTreeSet::new();
            for name in zip.file_names() {
                // Match `lib/<app>/ebin/<file>` -> `lib/<app>/ebin`.
                let parts: Vec<&str> = name.split('/').collect();
                if parts.len() >= 4 && parts[0] == "lib" && parts[2] == "ebin" {
                    dirs.insert(format!("lib/{}/ebin", parts[1]));
                }
            }
            Some(
                dirs.into_iter()
                    .map(|rel| Path::new(self.root).join(rel))
                    .collect(),
            )
        })
        .unwrap_or_default()
    }

    /// List the immediate children of the virtual directory `dir` (the
    /// `erl_prim_loader:list_dir/1` shape), or `None` if `dir` is not an
    /// embedded directory. Returns bare entry names (no path), de-duplicated and
    /// sorted, covering both files and subdirectories. `code_server:init/3`
    /// drives interactive boot off `list_dir("<Root>/lib")`.
    pub fn list_dir(&self, dir: &Path) -> Option<Vec<String>> {
        let rel = self.strip_root(dir)?;
        let prefix = if rel.is_empty() {
            String::new()
        } else {
            format!("{}/", rel.trim_end_matches('/'))
        };
        self.with_archive(|zip| {
            let mut children = std::collections::BTreeSet::new();
            let mut any = false;
            for name in zip.file_names() {
                let Some(suffix) = name.strip_prefix(&prefix) else {
                    continue;
                };
                if suffix.is_empty() {
                    continue;
                }
                any = true;
                // The first path component under `prefix` is the immediate child
                // (a file when it is the whole suffix, else a subdirectory).
                let child = suffix.split('/').next().unwrap_or(suffix);
                children.insert(child.to_string());
            }
            // A path that matches no entry is not a directory in the archive.
            any.then(|| children.into_iter().collect())
        })
    }

    /// The `.beam` module stems present in the virtual ebin dir `dir`, or an
    /// empty vec if `dir` is not an embedded dir. Used to seed code-server
    /// stickiness / preloaded registration without a filesystem `read_dir`.
    pub fn module_stems_in_dir(&self, dir: &Path) -> Vec<String> {
        let Some(rel) = self.strip_root(dir) else {
            return Vec::new();
        };
        let prefix = format!("{}/", rel.trim_end_matches('/'));
        self.with_archive(|zip| {
            Some(
                zip.file_names()
                    .filter_map(|name| {
                        let file = name.strip_prefix(&prefix)?;
                        // Direct child only (no nested path), `.beam` extension.
                        if file.contains('/') {
                            return None;
                        }
                        file.strip_suffix(".beam").map(|s| s.to_string())
                    })
                    .collect(),
            )
        })
        .unwrap_or_default()
    }

    /// Strip the embedded-root prefix from `path`, returning the in-archive
    /// relative path with forward slashes, or `None` if `path` is not under the
    /// embedded root.
    fn strip_root(&self, path: &Path) -> Option<String> {
        let rel = path.strip_prefix(self.root).ok()?;
        // ZIP entries use forward slashes; on the platforms DREAM targets
        // `PathBuf` already uses `/`, but normalise to be explicit.
        Some(rel.to_string_lossy().replace('\\', "/"))
    }

    /// Read a single named entry from the blob, inflating it on demand against
    /// the parsed-once central directory.
    fn read_entry(&self, entry: &str) -> Option<Vec<u8>> {
        self.with_archive(|zip| {
            let mut file = zip.by_name(entry).ok()?;
            let mut buf = Vec::with_capacity(file.size() as usize);
            file.read_to_end(&mut buf).ok()?;
            Some(buf)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    /// Build a tiny in-memory deflate ZIP with the given (entry, bytes) pairs.
    fn make_zip(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let mut buf = Vec::new();
        {
            let mut w = zip::ZipWriter::new(Cursor::new(&mut buf));
            let opts = zip::write::FileOptions::default()
                .compression_method(zip::CompressionMethod::Deflated);
            for (name, bytes) in entries {
                w.start_file(*name, opts).unwrap();
                w.write_all(bytes).unwrap();
            }
            w.finish().unwrap();
        }
        buf
    }

    #[test]
    fn reads_module_bytes_under_virtual_lib_ebin() {
        let blob = make_zip(&[("lib/kernel-11.0.1/ebin/kernel.beam", b"BEAMfake")]);
        let otp = EmbeddedOtp::from_zip_bytes(blob);
        let dir = Path::new(EMBEDDED_OTP_ROOT).join("lib/kernel-11.0.1/ebin");
        assert_eq!(
            otp.read_module_bytes(&dir, "kernel").as_deref(),
            Some(&b"BEAMfake"[..])
        );
        // A module absent from the archive resolves to None.
        assert!(otp.read_module_bytes(&dir, "nonexistent").is_none());
    }

    /// The ZIP central directory is parsed exactly once and reused across
    /// reads -- the regression guard for the per-lookup `ZipArchive::new`
    /// re-parse that made embedded cold boot ~12s (a boot does hundreds of
    /// reads). Deterministic: the lazy `OnceLock` is empty until the first
    /// read, then populated, and a second read of a different entry reuses it.
    #[test]
    fn central_directory_is_parsed_once_and_cached() {
        let blob = make_zip(&[
            ("lib/kernel-11.0.1/ebin/kernel.beam", b"K"),
            ("lib/stdlib-7.0/ebin/lists.beam", b"L"),
        ]);
        let otp = EmbeddedOtp::from_zip_bytes(blob);
        // Lazy: nothing parsed until the first lookup.
        assert!(otp.archive.get().is_none(), "archive must be parsed lazily");

        let kdir = Path::new(EMBEDDED_OTP_ROOT).join("lib/kernel-11.0.1/ebin");
        assert_eq!(
            otp.read_module_bytes(&kdir, "kernel").as_deref(),
            Some(&b"K"[..])
        );
        // First read populated the one-time parse.
        assert!(
            otp.archive.get().is_some(),
            "first read must populate the cache"
        );

        // A second read of a different entry reuses the SAME cached archive.
        let sdir = Path::new(EMBEDDED_OTP_ROOT).join("lib/stdlib-7.0/ebin");
        assert_eq!(
            otp.read_module_bytes(&sdir, "lists").as_deref(),
            Some(&b"L"[..])
        );

        // A clone shares the parsed archive (the cache is behind an `Arc`).
        let clone = otp.clone();
        assert!(
            clone.archive.get().is_some(),
            "clones share the parsed archive"
        );
    }

    #[test]
    fn non_embedded_dir_is_not_owned() {
        let otp = EmbeddedOtp::from_zip_bytes(make_zip(&[]));
        assert!(!otp.owns(Path::new("/usr/lib/erlang/lib/kernel/ebin")));
        assert!(
            otp.read_module_bytes(Path::new("/real/ebin"), "lists")
                .is_none()
        );
    }

    #[test]
    fn reads_app_resource_file() {
        let blob = make_zip(&[(
            "lib/stdlib-8.0/ebin/stdlib.app",
            b"{application,stdlib,[]}.",
        )]);
        let otp = EmbeddedOtp::from_zip_bytes(blob);
        let p = Path::new(EMBEDDED_OTP_ROOT).join("lib/stdlib-8.0/ebin/stdlib.app");
        assert_eq!(
            otp.read_file(&p).as_deref(),
            Some(&b"{application,stdlib,[]}."[..])
        );
    }

    #[test]
    fn reads_boot_script_under_releases() {
        let blob = make_zip(&[("releases/29/no_dot_erlang.boot", b"\x83fakebootetf")]);
        let otp = EmbeddedOtp::from_zip_bytes(blob);
        let p = Path::new(EMBEDDED_OTP_ROOT).join("releases/29/no_dot_erlang.boot");
        assert_eq!(otp.read_file(&p).as_deref(), Some(&b"\x83fakebootetf"[..]));
    }

    #[test]
    fn lib_ebin_dirs_enumerates_apps_sorted() {
        let blob = make_zip(&[
            ("lib/stdlib-8.0/ebin/lists.beam", b"x"),
            ("lib/kernel-11.0.1/ebin/kernel.beam", b"y"),
            ("lib/kernel-11.0.1/ebin/code.beam", b"z"),
            ("releases/29/start.boot", b"b"),
        ]);
        let otp = EmbeddedOtp::from_zip_bytes(blob);
        let dirs = otp.lib_ebin_dirs();
        assert_eq!(
            dirs,
            vec![
                Path::new(EMBEDDED_OTP_ROOT).join("lib/kernel-11.0.1/ebin"),
                Path::new(EMBEDDED_OTP_ROOT).join("lib/stdlib-8.0/ebin"),
            ],
            "one entry per app, sorted, releases/ excluded"
        );
    }

    /// An archive built under [`EMBEDDED_ELIXIR_ROOT`] serves its entries from
    /// that prefix and disowns the OTP prefix -- so an OTP and an Elixir blob
    /// registered side by side never shadow each other.
    #[test]
    fn elixir_root_archive_owns_only_its_prefix() {
        let blob = make_zip(&[("lib/elixir/ebin/Elixir.Enum.beam", b"ENUM")]);
        let elixir = EmbeddedOtp::from_zip_bytes_with_root(blob, EMBEDDED_ELIXIR_ROOT);
        assert_eq!(elixir.root(), EMBEDDED_ELIXIR_ROOT);

        let dir = Path::new(EMBEDDED_ELIXIR_ROOT).join("lib/elixir/ebin");
        assert_eq!(
            elixir.read_module_bytes(&dir, "Elixir.Enum").as_deref(),
            Some(&b"ENUM"[..])
        );
        // The same logical entry under the OTP root is NOT owned.
        let otp_dir = Path::new(EMBEDDED_OTP_ROOT).join("lib/elixir/ebin");
        assert!(elixir.read_module_bytes(&otp_dir, "Elixir.Enum").is_none());
        assert!(!elixir.owns(&otp_dir));
        assert!(elixir.owns(&dir));
    }

    #[test]
    fn ptr_eq_identity() {
        let a = EmbeddedOtp::from_zip_bytes(make_zip(&[]));
        let b = a.clone();
        assert_eq!(a, b, "clone shares the Arc -> equal");
        let c = EmbeddedOtp::from_zip_bytes(make_zip(&[]));
        assert_ne!(a, c, "distinct allocations compare unequal");
    }
}
