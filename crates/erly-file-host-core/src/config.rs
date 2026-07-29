//! [`FileRoot`] and [`FileHostConfig`]: sandbox root and host configuration.

use std::path::{Component, Path, PathBuf};

use erly_file::PosixError;

// ---------------------------------------------------------------------------
// FileRoot
// ---------------------------------------------------------------------------

/// The sandbox root for a [`FileHost`](crate::FileHost).
///
/// Every path argument the host receives is resolved relative to this root.
/// This is a **correctness bound** (don't read outside the configured root by
/// accident), **not** an adversarial security sandbox -- erly does not defend
/// against a malicious peer crafting path-traversal requests. Same-access
/// caveat applies per the trust-model discipline.
///
/// An absolute requested path is treated as relative to the root (the leading
/// `/` is stripped). Traversal outside the root (via `..` components) surfaces
/// as `PosixError::Eacces`.
#[derive(Debug, Clone)]
pub struct FileRoot {
    root: PathBuf,
}

impl FileRoot {
    /// Construct a `FileRoot` from the given directory path.
    ///
    /// The path is used as-is; canonicalisation is the caller's
    /// responsibility.
    pub fn new(root: PathBuf) -> Self {
        Self { root }
    }

    /// The configured root directory.
    pub fn path(&self) -> &Path {
        &self.root
    }

    /// Resolve `requested` relative to the root.
    ///
    /// Absolute requested paths are treated as relative to root (leading `/`
    /// stripped). The result is normalised lexically; any result that would
    /// escape root (via `..` after lexical normalisation) returns
    /// `Err(PosixError::Eacces)`.
    ///
    /// This is a lexical operation only -- no `stat` is performed.
    pub fn resolve(&self, requested: &Path) -> Result<PathBuf, PosixError> {
        // Strip a leading `/` so absolute paths are treated as root-relative.
        let relative = strip_leading_root(requested);

        // Lexically normalise: walk components, reject `..` that escape root.
        let mut resolved = self.root.clone();
        let mut depth: usize = 0;
        for component in relative.components() {
            match component {
                Component::Normal(seg) => {
                    resolved.push(seg);
                    depth += 1;
                }
                Component::ParentDir => {
                    if depth == 0 {
                        // Would escape the root.
                        return Err(PosixError::Eacces);
                    }
                    resolved.pop();
                    depth -= 1;
                }
                Component::CurDir => {
                    // `.` -- no-op.
                }
                Component::RootDir | Component::Prefix(_) => {
                    // A second leading `/` or Windows prefix inside a relative
                    // segment should not occur after strip_leading_root, but
                    // treat conservatively as Eacces.
                    return Err(PosixError::Eacces);
                }
            }
        }
        Ok(resolved)
    }
}

/// Strip the leading `RootDir` component from an absolute path so it becomes
/// root-relative.
fn strip_leading_root(p: &Path) -> PathBuf {
    let mut comps = p.components().peekable();
    if comps
        .peek()
        .map(|c| matches!(c, Component::RootDir | Component::Prefix(_)))
        .unwrap_or(false)
    {
        comps.next(); // drop the leading /
    }
    comps.collect()
}

// ---------------------------------------------------------------------------
// FileHostConfig
// ---------------------------------------------------------------------------

/// Configuration for a [`FileHost`](crate::FileHost).
///
/// Controls optional behaviour. The host is read-only by default; write
/// operations require explicit opt-in.
#[derive(Debug, Clone, Copy)]
pub struct FileHostConfig {
    /// Whether the host is read-only.
    ///
    /// `true` (default) -- write-surface requests (`write_file`, `make_dir`,
    /// `delete`, `rename`, ...) all reply `{error, eacces}` without touching
    /// the filesystem.
    ///
    /// `false` -- write-surface requests are served. The caller must enable
    /// this deliberately; a host that writes its own filesystem on peer request
    /// is a capability that should not be on by default.
    pub read_only: bool,
}

impl Default for FileHostConfig {
    fn default() -> Self {
        Self { read_only: true }
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    fn root() -> FileRoot {
        FileRoot::new(PathBuf::from("/sandbox"))
    }

    #[test]
    fn resolve_simple_relative() {
        let r = root().resolve(Path::new("foo/bar.txt")).unwrap();
        assert_eq!(r, PathBuf::from("/sandbox/foo/bar.txt"));
    }

    #[test]
    fn resolve_absolute_treated_as_relative() {
        let r = root().resolve(Path::new("/foo/bar.txt")).unwrap();
        assert_eq!(r, PathBuf::from("/sandbox/foo/bar.txt"));
    }

    #[test]
    fn resolve_dotdot_within_root_ok() {
        let r = root().resolve(Path::new("a/../b.txt")).unwrap();
        assert_eq!(r, PathBuf::from("/sandbox/b.txt"));
    }

    #[test]
    fn resolve_dotdot_escape_returns_eacces() {
        let err = root().resolve(Path::new("../escape")).unwrap_err();
        assert_eq!(err, PosixError::Eacces);
    }

    #[test]
    fn resolve_deep_dotdot_escape_returns_eacces() {
        let err = root().resolve(Path::new("a/b/../../..")).unwrap_err();
        assert_eq!(err, PosixError::Eacces);
    }

    #[test]
    fn resolve_absolute_escape_via_dotdot() {
        // /foo/../../../escape  -> strips leading /, then depth underflows
        let err = root()
            .resolve(Path::new("/foo/../../../escape"))
            .unwrap_err();
        assert_eq!(err, PosixError::Eacces);
    }

    #[test]
    fn file_host_config_default_is_read_only() {
        assert!(FileHostConfig::default().read_only);
    }
}
