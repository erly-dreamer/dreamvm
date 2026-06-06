//! Runtime code search path: resolve a module name to a `.beam` on disk.
//!
//! # What this module is
//!
//! DREAM's equivalent of OTP's code search path. Where C BEAM resolves a
//! module name to a `.beam` file by scanning an ordered list of `ebin`
//! directories (`code:get_path/0`), this module provides the same: an
//! ordered list of directories and a `which` lookup that returns the first
//! directory holding `<module>.beam`.
//!
//! Through v0.4 the code server's `{path, [Dir]}` boot directive was
//! "informational" only -- no module was ever resolved from disk; every OTP
//! module DREAM ran was a committed fixture loaded via `include_bytes!`. ADR
//! 0010 turns that into real resolution: third-party `.beam` (OTP stdlib,
//! Elixir stdlib, a Phoenix dependency tree) is loaded on demand from on-disk
//! `ebin` directories, never vendored into version control.
//!
//! # Path-source precedence (BEAM-faithful)
//!
//! Highest precedence wins -- the FIRST directory in the path that holds
//! `<module>.beam` resolves the module. [`CodePath::from_sources`] assembles
//! the path in this order:
//!
//! 1. `-pa` CLI flags (prepended, in given order).
//! 2. `ERL_LIBS` environment variable (`lib/*/ebin` of each entry).
//! 3. `dream.toml` `[code] paths`.
//! 4. The `.boot` / `.script` `{path, [Dir]}` directives.
//! 5. `-pz` CLI flags (appended, in given order).
//!
//! This mirrors `code_server.erl::add_loader_path/2` (lines 513-535), whose
//! final assembly is `add_pa_pz(Path, Pa, Pz)` = `Pa ++ Path ++ Pz`: the
//! `-pa` directories sit at the front of the path and the `-pz` directories
//! at the back, with `ERL_LIBS` (`get_user_lib_dirs/0`, line 127) and the
//! boot/lib paths in between. `code:add_patha/1` prepends and
//! `code:add_pathz/1` appends (`code.erl:1071,1106`); `-pa`/`-pz` map to
//! those (`init` calls them at startup).
//!
//! `which` returning the first match mirrors `code.erl::which/1` (line 1782)
//! -> `where_is_file/2` (line 1817), which walks the path front-to-back and
//! stops at the first directory that contains the file.
//!
//! # ERL_LIBS handling
//!
//! `ERL_LIBS` is a colon-separated (Unix) list of *library* directories.
//! Each entry is NOT itself an `ebin`; OTP scans each entry's immediate
//! sub-directories and keeps only those whose basename is `ebin`
//! (`code_server.erl::get_user_lib_dirs_1/1`, lines 141-151: "Only add paths
//! trailing with ./ebin"). We mirror that: for each `ERL_LIBS` entry, every
//! `<entry>/<app>/ebin` directory that exists is added to the path.
//!
//! # Layer
//!
//! Layer 7. The path resolver reads the filesystem (lazy on-disk module
//! resolution). Per ADR 0002 the sans-io discipline applies to layers 4-6,
//! not layer 7, so synchronous `std::fs` lookups here are fine; the async
//! file-read step for the actual load lives in [`crate::async_loader`].

use std::path::{Path, PathBuf};

use erly_symbols::Atom;

use crate::ez_archive;

/// The OTP object-file extension (`code:objfile_extension/0` -> `".beam"`).
///
/// OTP source: `init.erl::objfile_extension/0` (returns `".beam"`); surfaced
/// via `code:objfile_extension/0` (`code.erl:541`).
pub const OBJFILE_EXTENSION: &str = ".beam";

/// The runtime code search path: an ordered list of `ebin` directories.
///
/// Module resolution walks the list front-to-back; the first directory that
/// holds `<module>.beam` wins. Order encodes precedence (see module docs).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CodePath {
    /// `ebin` directories in precedence order (front = highest precedence).
    dirs: Vec<PathBuf>,
}

/// The set of path sources that feed [`CodePath::from_sources`].
///
/// Each field carries the directories from one source. Precedence between
/// sources is fixed by the assembly order in `from_sources` (see module
/// docs); within a source, the given order is preserved.
#[derive(Debug, Clone, Default)]
pub struct CodePathSources {
    /// `-pa` CLI directories (prepended to the path, in order).
    pub pa: Vec<PathBuf>,
    /// `-pz` CLI directories (appended to the path, in order).
    pub pz: Vec<PathBuf>,
    /// The `ERL_LIBS` environment value (colon-separated library dirs), if set.
    ///
    /// Each entry is a *library* directory; its `<app>/ebin` children are
    /// added (OTP `get_user_lib_dirs_1/1`).
    pub erl_libs: Option<String>,
    /// `dream.toml` `[code] paths` (each is an `ebin` directory).
    pub dream_toml_paths: Vec<PathBuf>,
    /// `.boot` / `.script` `{path, [Dir]}` directives (each is an `ebin` dir).
    pub boot_paths: Vec<PathBuf>,
}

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
        }
    }

    /// Assemble a code path from the BEAM-faithful precedence of sources.
    ///
    /// Order: `-pa` ++ `ERL_LIBS`(`*/ebin`) ++ `dream.toml` ++ `.boot {path}`
    /// ++ `-pz`. See module docs for the OTP citation.
    ///
    /// `ERL_LIBS` entries are expanded to their `<app>/ebin` children that
    /// exist on disk (`code_server.erl::get_user_lib_dirs_1/1`).
    pub fn from_sources(sources: &CodePathSources) -> Self {
        let mut dirs: Vec<PathBuf> = Vec::new();

        // 1. -pa: prepend (highest precedence), in given order.
        dirs.extend(sources.pa.iter().cloned());

        // 2. ERL_LIBS: each library dir's <app>/ebin children.
        if let Some(libs) = &sources.erl_libs {
            dirs.extend(expand_erl_libs(libs));
        }

        // 3. dream.toml [code] paths.
        dirs.extend(sources.dream_toml_paths.iter().cloned());

        // 4. .boot / .script {path, [Dir]} directives.
        dirs.extend(sources.boot_paths.iter().cloned());

        // 5. -pz: append (lowest precedence), in given order.
        dirs.extend(sources.pz.iter().cloned());

        Self { dirs }
    }

    /// The current code path as an ordered slice (front = highest precedence).
    ///
    /// OTP: `code:get_path/0` (`code.erl:1065`).
    pub fn get_path(&self) -> &[PathBuf] {
        &self.dirs
    }

    /// Prepend a directory to the path (highest precedence).
    ///
    /// OTP: `code:add_patha/1` (`code.erl:1106`) -- `-pa` maps here. If the
    /// directory is already present elsewhere in the path, it is moved to the
    /// front (matching OTP's `add_path` de-duplication intent: a directory
    /// occurs at most once).
    ///
    /// OTP: `code_server.erl::add_pa/2` removes an existing occurrence before
    /// prepending.
    pub fn add_patha(&mut self, dir: impl Into<PathBuf>) {
        let dir = dir.into();
        self.dirs.retain(|d| d != &dir);
        self.dirs.insert(0, dir);
    }

    /// Append a directory to the path (lowest precedence).
    ///
    /// OTP: `code:add_pathz/1` (`code.erl:1082`) -- `-pz` and the default
    /// `code:add_path/1` map here. De-duplicates as `add_patha`.
    pub fn add_pathz(&mut self, dir: impl Into<PathBuf>) {
        let dir = dir.into();
        self.dirs.retain(|d| d != &dir);
        self.dirs.push(dir);
    }

    /// Append several directories, in order (OTP `code:add_paths/1`).
    ///
    /// OTP: `code:add_paths/1` (`code.erl:1130`) delegates to `add_pathsz/1`
    /// (append).
    pub fn add_paths(&mut self, dirs: impl IntoIterator<Item = PathBuf>) {
        for dir in dirs {
            self.add_pathz(dir);
        }
    }

    /// Replace the entire path with `dirs`, in order (OTP `code:set_path/1`).
    ///
    /// OTP: `code:set_path/1` (`code.erl:1022`).
    pub fn set_path(&mut self, dirs: impl IntoIterator<Item = PathBuf>) {
        self.dirs = dirs.into_iter().collect();
    }

    /// Replace the directory of application `name` in the path with `new_dir`.
    ///
    /// OTP's heuristic (`code_server.erl::replace_path1` + `get_name`): extract
    /// the app name from each existing entry by taking the last directory
    /// component (or its parent if the basename is `ebin`) and discarding
    /// everything from the first hyphen onward. Replace the first matching
    /// entry; if none match, append the new directory.
    ///
    /// Returns `true` once the call is applied (matching OTP). Callers should
    /// validate `new_dir` exists before calling.
    ///
    /// OTP source: `lib/kernel/src/code_server.erl::replace_path1/7`.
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

    /// Resolve a module name to the `.beam` file that would be loaded.
    ///
    /// Walks the path front-to-back; returns the first `<dir>/<module>.beam`
    /// that exists. For regular directories this is a real filesystem path. For
    /// `.ez` archive entries (see `ez_archive`) the path may be a virtual path
    /// like `/lib/app-1.0.ez/app-1.0/ebin` -- the archive is real, the
    /// remainder is the in-archive prefix.
    ///
    /// To read the bytes of the resolved module, call [`CodePath::read_module_bytes`]
    /// instead of `std::fs::read`, as the latter will not handle archive entries.
    ///
    /// OTP: `code:which/1` (`code.erl:1782`) -> `where_is_file/2`
    /// (`code.erl:1817`) -- first match in path order wins.
    pub fn which(&self, module: &Atom) -> Option<PathBuf> {
        let filename = format!("{}{}", module.as_str(), OBJFILE_EXTENSION);
        for dir in &self.dirs {
            // Case 1: regular directory.
            let candidate = dir.join(&filename);
            if candidate.is_file() {
                return Some(candidate);
            }
            // Case 2: .ez archive entry (direct archive file or virtual path
            // containing an archive component). Check whether the archive exists
            // and contains the module.
            if is_or_contains_archive(dir)
                && ez_archive::try_resolve_from_archive_entry(dir, module.as_str()).is_some()
            {
                // Return the "virtual" path: <dir>/<module>.beam.
                // Callers that need bytes must use read_module_bytes.
                return Some(dir.join(&filename));
            }
        }
        None
    }

    /// Read the raw `.beam` bytes for a module resolved via [`CodePath::which`].
    ///
    /// Handles both regular file paths and `.ez` archive paths transparently.
    /// Callers should use this rather than `std::fs::read` on the path returned
    /// by `which`, because `which` may return a virtual path for archive entries.
    ///
    /// Returns `None` if the module cannot be found on any path entry. Returns
    /// `Some(bytes)` on success.
    pub fn read_module_bytes(&self, module: &Atom) -> Option<Vec<u8>> {
        let filename = format!("{}{}", module.as_str(), OBJFILE_EXTENSION);
        for dir in &self.dirs {
            // Case 1: regular directory.
            let candidate = dir.join(&filename);
            if candidate.is_file() {
                return std::fs::read(&candidate).ok();
            }
            // Case 2: .ez archive entry.
            if is_or_contains_archive(dir)
                && let Some(bytes) =
                    ez_archive::try_resolve_from_archive_entry(dir, module.as_str())
            {
                return Some(bytes);
            }
        }
        None
    }

    /// Resolve an arbitrary filename on the code path, the `code:where_is_file/1`
    /// primitive (as distinct from `which/1`, which only resolves `<module>.beam`).
    ///
    /// Walks the path front-to-back and returns the first `<dir>/<filename>` that
    /// exists. The boot path uses this to locate an application's `.app` resource
    /// (`code:where_is_file("foo.app")`), exactly as OTP's `application:load/1`
    /// does before it `file:consult`s the resource.
    ///
    /// OTP: `code:where_is_file/1` (`code.erl:1817`) -- first match in path order
    /// wins; the filename is taken verbatim (no extension appended).
    pub fn where_is_file(&self, filename: &str) -> Option<PathBuf> {
        for dir in &self.dirs {
            let candidate = dir.join(filename);
            if candidate.is_file() {
                return Some(candidate);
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
/// `code_server.erl::get_name/1`.
///
/// The heuristic: if the basename is `ebin`, take the parent's basename;
/// otherwise take the entry's own basename. Then discard everything from
/// the first hyphen onward (so `kernel-9.2` -> `kernel`).
///
/// Returns an empty string if the entry has no recognisable name component.
fn entry_app_name(entry: &Path) -> String {
    let basename = entry.file_name().map(|s| s.to_string_lossy().to_string());
    let raw = match basename.as_deref() {
        Some("ebin") => entry
            .parent()
            .and_then(|p| p.file_name())
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_default(),
        Some(other) => other.to_string(),
        None => String::new(),
    };
    raw.split_once('-')
        .map(|(prefix, _)| prefix.to_string())
        .unwrap_or(raw)
}

/// True if `dir` either is a `.ez` file directly or contains a `.ez` component
/// in its path (indicating a virtual path into an archive).
///
/// Used by [`CodePath::which`] and [`CodePath::read_module_bytes`] to decide
/// whether to delegate to the `ez_archive` module.
fn is_or_contains_archive(dir: &Path) -> bool {
    let s = dir.to_string_lossy();
    s.ends_with(ez_archive::ARCHIVE_EXTENSION)
        || s.contains(&format!("{}/", ez_archive::ARCHIVE_EXTENSION))
        || s.contains(&format!("{}\\", ez_archive::ARCHIVE_EXTENSION))
}

/// Expand an `ERL_LIBS` value into the `<app>/ebin` directories that exist.
///
/// `ERL_LIBS` is colon-separated on Unix. For each library directory, OTP
/// keeps only the immediate children whose basename is `ebin`
/// (`code_server.erl::get_user_lib_dirs_1/1`, lines 141-151). We mirror that:
/// for `<lib>`, every `<lib>/<app>/ebin` that exists on disk is added.
///
/// Entries that do not exist or are not directories are silently skipped, as
/// OTP does (`list_dir` returns `error`, the entry is dropped).
fn expand_erl_libs(erl_libs: &str) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for lib in erl_libs.split(':').filter(|s| !s.is_empty()) {
        let lib_dir = Path::new(lib);
        let Ok(read) = std::fs::read_dir(lib_dir) else {
            continue;
        };
        let mut app_ebins: Vec<PathBuf> = read
            .filter_map(|e| e.ok())
            .filter_map(|e| {
                let ebin = e.path().join("ebin");
                ebin.is_dir().then_some(ebin)
            })
            .collect();
        // Sort for deterministic ordering: read_dir order is unspecified, and
        // a stable path ordering keeps `get_path` reproducible across runs.
        app_ebins.sort();
        out.extend(app_ebins);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn atom(s: &str) -> Atom {
        Atom::from_utf8(s.as_bytes()).expect("ascii atom")
    }

    // -----------------------------------------------------------------------
    // Ordering / precedence assembly
    // -----------------------------------------------------------------------

    #[test]
    fn from_sources_orders_pa_then_dream_toml_then_boot_then_pz() {
        let sources = CodePathSources {
            pa: vec![PathBuf::from("/pa1"), PathBuf::from("/pa2")],
            pz: vec![PathBuf::from("/pz1")],
            erl_libs: None,
            dream_toml_paths: vec![PathBuf::from("/dt")],
            boot_paths: vec![PathBuf::from("/boot")],
        };
        let path = CodePath::from_sources(&sources);
        assert_eq!(
            path.get_path(),
            &[
                PathBuf::from("/pa1"),
                PathBuf::from("/pa2"),
                PathBuf::from("/dt"),
                PathBuf::from("/boot"),
                PathBuf::from("/pz1"),
            ],
            "precedence: -pa, then dream.toml, then .boot {{path}}, then -pz"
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
        let mut path =
            CodePath::from_dirs([PathBuf::from("/lib/stdlib-6.2/ebin")]);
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
    // which: first match in path order wins
    // -----------------------------------------------------------------------

    #[test]
    fn which_returns_first_dir_holding_the_beam() {
        let tmp = tempdir();
        let dir_a = tmp.join("a");
        let dir_b = tmp.join("b");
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
        cleanup(&tmp);
    }

    #[test]
    fn where_is_file_resolves_arbitrary_filename_first_match_wins() {
        let tmp = tempdir();
        let dir_a = tmp.join("a");
        let dir_b = tmp.join("b");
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
        cleanup(&tmp);
    }

    #[test]
    fn which_returns_none_for_absent_module() {
        let tmp = tempdir();
        fs::create_dir_all(&tmp).unwrap();
        let path = CodePath::from_dirs([tmp.clone()]);
        assert_eq!(path.which(&atom("ghost")), None);
        cleanup(&tmp);
    }

    #[test]
    fn which_skips_dir_without_the_beam_and_finds_later_one() {
        let tmp = tempdir();
        let empty = tmp.join("empty");
        let real = tmp.join("real");
        fs::create_dir_all(&empty).unwrap();
        fs::create_dir_all(&real).unwrap();
        fs::write(real.join("found.beam"), b"x").unwrap();

        let path = CodePath::from_dirs([empty, real.clone()]);
        assert_eq!(path.which(&atom("found")), Some(real.join("found.beam")));
        cleanup(&tmp);
    }

    // -----------------------------------------------------------------------
    // ERL_LIBS expansion
    // -----------------------------------------------------------------------

    #[test]
    fn erl_libs_expands_to_app_ebin_children() {
        let tmp = tempdir();
        // Layout: <lib>/appfoo/ebin, <lib>/appbar/ebin, <lib>/noebin/src.
        let lib = tmp.join("lib");
        let foo_ebin = lib.join("appfoo").join("ebin");
        let bar_ebin = lib.join("appbar").join("ebin");
        let no_ebin = lib.join("noebin").join("src");
        fs::create_dir_all(&foo_ebin).unwrap();
        fs::create_dir_all(&bar_ebin).unwrap();
        fs::create_dir_all(&no_ebin).unwrap();

        let sources = CodePathSources {
            erl_libs: Some(lib.to_string_lossy().into_owned()),
            ..Default::default()
        };
        let path = CodePath::from_sources(&sources);
        let got = path.get_path();
        // Both ebin dirs present; the non-ebin app contributes nothing.
        assert!(got.contains(&bar_ebin), "appbar/ebin must be on the path");
        assert!(got.contains(&foo_ebin), "appfoo/ebin must be on the path");
        assert_eq!(got.len(), 2, "only the two */ebin dirs, not noebin/src");
        cleanup(&tmp);
    }

    #[test]
    fn erl_libs_skips_nonexistent_entries() {
        let sources = CodePathSources {
            erl_libs: Some("/no/such/lib/dir:/also/missing".to_string()),
            ..Default::default()
        };
        let path = CodePath::from_sources(&sources);
        assert!(
            path.is_empty(),
            "missing ERL_LIBS dirs must be silently skipped (OTP list_dir error -> drop)"
        );
    }

    // -----------------------------------------------------------------------
    // tiny tmpdir helpers (avoid a tempfile dep for this crate)
    // -----------------------------------------------------------------------

    fn tempdir() -> PathBuf {
        let mut p = std::env::temp_dir();
        let unique = format!(
            "dreamvm-code-path-test-{}-{:?}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        );
        p.push(unique);
        p
    }

    fn cleanup(p: &Path) {
        let _ = fs::remove_dir_all(p);
    }
}
