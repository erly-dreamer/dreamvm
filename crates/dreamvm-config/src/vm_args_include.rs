//! I/O-aware `vm.args` loader with nested `-args_file` expansion.
//!
//! ## What this module does
//!
//! OTP's `vm.args` (and `-args_file` includes) support recursive inclusion via
//! the `-args_file /path/to/other.args` directive. When DREAM encounters
//! `-args_file` inside a `vm.args` file it reads, parses, and inlines that
//! file's flags at the directive's position, exactly as OTP's `erlexec.c`
//! `get_file_args` does.
//!
//! Recursion is unbounded in depth; cycle detection is required.
//!
//! ## Why not extend `erly-config`?
//!
//! `erly-config` is a sans-io crate: bytes in, typed value out. It
//! deliberately does not perform file I/O. Include expansion requires I/O at
//! the point of expansion, so it lives here instead, mirroring the same split
//! used for `sys.config` include chaining in [`crate::sys_config_include`].
//!
//! ## Cycle detection
//!
//! A `HashSet<PathBuf>` of absolute, canonicalised paths is threaded through
//! the recursion. Revisiting a path returns
//! [`VmArgsIncludeError::CycleDetected`]. After each file is fully expanded,
//! its path is removed from the seen set so that sibling includes (e.g.
//! `-args_file a.args` appearing twice) are not false positives.
//!
//! ## Path resolution
//!
//! Relative paths in `-args_file` directives are resolved against the process
//! working directory. OTP passes each directive's filename directly to
//! `read_args_file`, which opens it without joining it to the including file.
//!
//! ## OTP source
//!
//! `erlexec.c`: `get_file_args`, `read_args_file`, and the `-args_file`
//! branch inside `get_file_args`.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use erly_config::{VmArgs, VmFlag, parse_vm_args};

/// Error from [`load_vm_args`].
#[derive(Debug, thiserror::Error)]
pub enum VmArgsIncludeError {
    /// A `-args_file` directive referred to a file that could not be read
    /// (missing, permission denied, etc.).
    #[error("args_file include not found: {path}: {source}")]
    IncludeNotFound {
        /// The path that could not be read.
        path: PathBuf,
        /// The underlying I/O error.
        source: std::io::Error,
    },
    /// A cycle was detected: `path` was already in the current include stack.
    #[error("args_file cycle detected: {path} is already in the include chain")]
    CycleDetected {
        /// The path that was revisited.
        path: PathBuf,
    },
    /// The file was not valid UTF-8 or contained a malformed flag token.
    #[error("parse error in {path}: {source}")]
    ParseError {
        /// The file that failed to parse.
        path: PathBuf,
        /// The underlying parse error.
        source: erly_config::VmArgsError,
    },
    /// The root path could not be canonicalised.
    #[error("cannot canonicalise {path}: {source}")]
    CanonicaliseFailed {
        /// The path that failed to canonicalise.
        path: PathBuf,
        /// The underlying I/O error.
        source: std::io::Error,
    },
    /// A `-args_file` directive appeared with no path argument. OTP's launcher
    /// treats this as a usage error and aborts startup
    /// (`erlexec.c`'s `get_file_args` calls `usage("-args_file")` when no
    /// argument follows the flag); DREAM mirrors that by refusing to boot
    /// rather than silently dropping the directive.
    #[error("-args_file in {path} has no path argument")]
    MissingArgsFilePath {
        /// The file that contained the pathless `-args_file` directive.
        path: PathBuf,
    },
}

/// Load a `vm.args` file from disk, recursively expanding any
/// `-args_file <path>` directives encountered in the file or its includes.
///
/// ## Include expansion
///
/// Each `-args_file <path>` directive is replaced in-place by the flags from
/// the referenced file. The directive itself is not included in the output.
/// Expansion is recursive: an included file may itself contain
/// `-args_file` directives.
///
/// ## Path resolution
///
/// Relative paths are resolved against the process working directory,
/// mirroring OTP's behaviour in `erlexec.c:get_file_args`.
///
/// ## Cycle detection
///
/// Paths are canonicalised before being added to the `seen` set. A revisit
/// returns [`VmArgsIncludeError::CycleDetected`]. Sibling includes (the same
/// file included more than once at the same level, not in a cycle) are allowed,
/// matching OTP's behaviour of not deduplicating includes.
///
/// # Errors
///
/// Returns a [`VmArgsIncludeError`] variant for any failure: a missing or
/// unreadable include ([`VmArgsIncludeError::IncludeNotFound`]), a cycle
/// ([`VmArgsIncludeError::CycleDetected`]), a parse error
/// ([`VmArgsIncludeError::ParseError`]), a canonicalisation failure
/// ([`VmArgsIncludeError::CanonicaliseFailed`]), or a pathless `-args_file`
/// directive ([`VmArgsIncludeError::MissingArgsFilePath`]).
pub fn load_vm_args(path: &Path) -> Result<VmArgs, VmArgsIncludeError> {
    let abs = path
        .canonicalize()
        .map_err(|source| VmArgsIncludeError::CanonicaliseFailed {
            path: path.to_owned(),
            source,
        })?;
    let mut seen = HashSet::new();
    load_recursive(&abs, &mut seen)
}

// ---------------------------------------------------------------------------
// Internal
// ---------------------------------------------------------------------------

fn load_recursive(path: &Path, seen: &mut HashSet<PathBuf>) -> Result<VmArgs, VmArgsIncludeError> {
    // Cycle check: insert returns false if the path is already present.
    if !seen.insert(path.to_owned()) {
        return Err(VmArgsIncludeError::CycleDetected {
            path: path.to_owned(),
        });
    }

    let bytes = std::fs::read(path).map_err(|source| VmArgsIncludeError::IncludeNotFound {
        path: path.to_owned(),
        source,
    })?;

    let raw = parse_vm_args(&bytes).map_err(|source| VmArgsIncludeError::ParseError {
        path: path.to_owned(),
        source,
    })?;

    let flags = expand_flags(raw.flags, path, seen)?;

    // Cycle-set management: pop this path so sibling includes (the same file
    // referenced from two positions in a parent) do not trigger a false
    // positive. A true cycle is parent -> child -> ... -> parent, which is
    // caught before the pop because the parent is still in `seen` when the
    // child's recursive call happens.
    seen.remove(path);

    Ok(VmArgs { flags })
}

/// Walk `flags`, expanding any `-args_file <path>` directives in-place.
///
/// `source_path` is the file the flags were read from, used only to give a
/// pathless `-args_file` directive a precise error location.
fn expand_flags(
    flags: Vec<VmFlag>,
    source_path: &Path,
    seen: &mut HashSet<PathBuf>,
) -> Result<Vec<VmFlag>, VmArgsIncludeError> {
    let mut out: Vec<VmFlag> = Vec::with_capacity(flags.len());

    for flag in flags {
        if flag.name == "-args_file" {
            // The directive takes exactly one argument: the path to include.
            // A pathless `-args_file` is a usage error: OTP's erlexec.c calls
            // `usage("-args_file")` and aborts startup rather than continuing
            // with the rest of the config. DREAM mirrors that loud failure so
            // a malformed release vm.args does not boot with part of its
            // config silently dropped. (`IncludeNotFound` still covers the
            // case where a path was given but the file is absent.)
            let Some(include_str) = flag.args.first() else {
                return Err(VmArgsIncludeError::MissingArgsFilePath {
                    path: source_path.to_owned(),
                });
            };

            let include_path = PathBuf::from(include_str);
            let abs = canonicalise_include(&include_path)?;
            let child = load_recursive(&abs, seen)?;

            // OTP inlines the child's flags at the directive's position.
            out.extend(child.flags);
        } else {
            out.push(flag);
        }
    }

    Ok(out)
}

/// Canonicalise an include path, mapping a failure to
/// [`VmArgsIncludeError::IncludeNotFound`].
fn canonicalise_include(path: &Path) -> Result<PathBuf, VmArgsIncludeError> {
    path.canonicalize()
        .map_err(|source| VmArgsIncludeError::IncludeNotFound {
            path: path.to_owned(),
            source,
        })
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write as _;

    /// Write bytes to a temp file and return the path.
    fn write_temp(dir: &tempfile::TempDir, name: &str, content: &[u8]) -> PathBuf {
        let p = dir.path().join(name);
        let mut f = std::fs::File::create(&p).unwrap();
        f.write_all(content).unwrap();
        p
    }

    fn args_file(path: &Path) -> Vec<u8> {
        format!("-args_file {}\n", path.display()).into_bytes()
    }

    // -----------------------------------------------------------------------
    // Happy-path: -args_file expansion
    // -----------------------------------------------------------------------

    #[test]
    fn args_file_inlines_child_flags() {
        // parent.args: -args_file /absolute/path/to/child.args
        // child.args:  -name foo@host
        // -> parent inherits -name foo@host
        let dir = tempfile::tempdir().unwrap();
        let child_path = write_temp(&dir, "child.args", b"-name foo@host\n");
        write_temp(&dir, "parent.args", &args_file(&child_path));
        let parent_path = dir.path().join("parent.args");
        let args = load_vm_args(&parent_path).expect("should load");
        assert_eq!(args.flags.len(), 1);
        assert_eq!(args.flags[0].name, "-name");
        assert_eq!(args.flags[0].args, vec!["foo@host".to_string()]);
    }

    #[test]
    fn args_file_inlined_at_directive_position() {
        // parent.args: -setcookie c1, -args_file /child.args, +P 2048
        // child.args:  -name bar@host
        // -> flags in order: -setcookie, -name, +P
        let dir = tempfile::tempdir().unwrap();
        let child_path = write_temp(&dir, "child.args", b"-name bar@host\n");
        let parent = format!(
            "-setcookie c1\n-args_file {}\n+P 2048\n",
            child_path.display()
        );
        write_temp(&dir, "parent.args", parent.as_bytes());
        let args = load_vm_args(&dir.path().join("parent.args")).unwrap();
        assert_eq!(args.flags.len(), 3);
        assert_eq!(args.flags[0].name, "-setcookie");
        assert_eq!(args.flags[1].name, "-name");
        assert_eq!(args.flags[2].name, "+P");
    }

    #[test]
    fn three_level_nesting() {
        // a.args -> b.args -> c.args; c.args has -name leaf@host
        let dir = tempfile::tempdir().unwrap();
        let c_path = write_temp(&dir, "c.args", b"-name leaf@host\n");
        let b_path = write_temp(&dir, "b.args", &args_file(&c_path));
        write_temp(&dir, "a.args", &args_file(&b_path));
        let args = load_vm_args(&dir.path().join("a.args")).unwrap();
        assert_eq!(args.flags.len(), 1);
        assert_eq!(args.flags[0].name, "-name");
        assert_eq!(args.flags[0].args, vec!["leaf@host".to_string()]);
    }

    #[test]
    fn sibling_includes_do_not_trigger_false_cycle() {
        // parent.args includes child.args twice; same file, not a cycle.
        let dir = tempfile::tempdir().unwrap();
        let child_path = write_temp(&dir, "child.args", b"+P 1024\n");
        let child = child_path.display();
        let parent = format!("-args_file {child}\n-args_file {child}\n");
        write_temp(&dir, "parent.args", parent.as_bytes());
        let result = load_vm_args(&dir.path().join("parent.args"));
        // Two copies of +P 1024 -- odd but legal, matching OTP's no-dedup.
        assert!(result.is_ok(), "sibling re-include must not be a cycle");
        let args = result.unwrap();
        assert_eq!(args.flags.len(), 2);
    }

    // -----------------------------------------------------------------------
    // Error cases
    // -----------------------------------------------------------------------

    #[test]
    fn cycle_parent_includes_child_includes_parent() {
        // a.args: -args_file b.args
        // b.args: -args_file a.args
        let dir = tempfile::tempdir().unwrap();
        let a_path = dir.path().join("a.args");
        let b_path = dir.path().join("b.args");
        write_temp(&dir, "a.args", &args_file(&b_path));
        write_temp(&dir, "b.args", &args_file(&a_path));
        let err = load_vm_args(&dir.path().join("a.args")).unwrap_err();
        assert!(
            matches!(err, VmArgsIncludeError::CycleDetected { .. }),
            "cycle a->b->a must be detected, got: {err}"
        );
    }

    #[test]
    fn missing_include_returns_include_not_found() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("nonexistent.args");
        write_temp(&dir, "parent.args", &args_file(&missing));
        let err = load_vm_args(&dir.path().join("parent.args")).unwrap_err();
        assert!(
            matches!(err, VmArgsIncludeError::IncludeNotFound { .. }),
            "missing include must be IncludeNotFound, got: {err}"
        );
    }

    #[test]
    fn missing_root_returns_canonicalise_failed() {
        let err = load_vm_args(Path::new("/nonexistent/path/vm.args")).unwrap_err();
        assert!(
            matches!(
                err,
                VmArgsIncludeError::CanonicaliseFailed { .. }
                    | VmArgsIncludeError::IncludeNotFound { .. }
            ),
            "nonexistent root must fail with CanonicaliseFailed or IncludeNotFound, got: {err}"
        );
    }

    #[test]
    fn args_file_without_path_argument_is_a_usage_error() {
        // A bare -args_file with no argument is a usage error in OTP
        // (erlexec.c calls usage("-args_file") and aborts). DREAM must fail
        // loud rather than silently dropping the directive and booting with
        // part of the config missing.
        let dir = tempfile::tempdir().unwrap();
        write_temp(&dir, "vm.args", b"-args_file\n-noshell\n");
        let err = load_vm_args(&dir.path().join("vm.args")).unwrap_err();
        assert!(
            matches!(err, VmArgsIncludeError::MissingArgsFilePath { .. }),
            "pathless -args_file must be a usage error, got: {err}"
        );
    }

    #[test]
    fn relative_args_file_uses_process_working_directory() {
        let cwd = std::env::current_dir().unwrap();
        let dir = tempfile::Builder::new()
            .prefix("dreamvm-args-cwd-")
            .tempdir_in(&cwd)
            .unwrap();
        let child_path = write_temp(&dir, "child.args", b"-name cwd@host\n");
        let nested_dir = dir.path().join("nested");
        std::fs::create_dir(&nested_dir).unwrap();
        let relative_child = child_path.strip_prefix(&cwd).unwrap();
        let parent_path = nested_dir.join("parent.args");
        std::fs::write(&parent_path, args_file(relative_child)).unwrap();

        let args = load_vm_args(&parent_path).expect("relative include should use cwd");
        assert_eq!(args.flags.len(), 1);
        assert_eq!(args.flags[0].name, "-name");
        assert_eq!(args.flags[0].args, ["cwd@host"]);
    }
}
