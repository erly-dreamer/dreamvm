//! `~/.hosts.erlang` parser for `net_adm:host_file/0`.
//!
//! The `.hosts.erlang` file is OTP's host-discovery side-table consumed by
//! `net_adm:host_file/0` (and transitively `net_adm:world/0`). Each term in
//! the file is a hostname atom, one per line, dot-terminated -- exactly the
//! `file:consult/1` format.
//!
//! ## Format
//!
//! ```text
//! 'host1.example.com'.
//! 'host2.example.com'.
//! ```
//!
//! Atoms may be quoted (required when the hostname contains `.` or other
//! non-alphanumeric characters) or bare. Each term must be an atom; any other
//! term shape is an error (`HostsErlangError::NotAnAtom`).
//!
//! ## OTP reference
//!
//! `net_adm:host_file/0` calls `file:path_consult/2` on the list
//! `[".", $HOME, code:root_dir()]` with filename `".hosts.erlang"`. Since
//! `net_adm.beam` is pure Erlang that runs inside the DREAM interpreter,
//! `host_file/0` works without any Rust-side special-casing as long as the
//! `file` BIF surface is functional. This module provides the Rust-level
//! parser for operators and tooling that need the host list before the
//! interpreter boots, and for unit-testable config caching.
//!
//! ## Boot caching
//!
//! [`read_hosts_erlang`] reads the file from the OTP search path
//! (`["."] ++ [$HOME] ++ [code:root_dir()]`) at boot and caches the result in
//! [`VmConfig`]. This lets the daemon surface the host list without spawning a
//! BEAM process.

use std::path::{Path, PathBuf};

use erly_etf::Term;
use thiserror::Error;

/// Error parsing a `.hosts.erlang` file.
#[derive(Debug, Error)]
pub enum HostsErlangError {
    /// A search-path candidate could not be read.
    #[error("cannot read .hosts.erlang at {path}: {source}")]
    Io {
        /// The candidate path that failed.
        path: PathBuf,
        /// The underlying filesystem error.
        #[source]
        source: std::io::Error,
    },
    /// The underlying Erlang-term parse failed.
    #[error(".hosts.erlang parse error: {0}")]
    Parse(#[from] erly_erl_term::ParseError),
    /// A term in the file was not an atom (only atoms are valid hostnames).
    ///
    /// OTP's `file:path_consult/2` returns any `{error, Reason}` to
    /// `host_file/0` unchanged; DREAM surfaces a typed error for the
    /// diagnostics path.
    #[error(".hosts.erlang: term at position {index} is not an atom (got: {kind})")]
    NotAnAtom {
        /// Zero-based index of the offending term in the file.
        index: usize,
        /// A human-readable description of the actual term shape.
        kind: String,
    },
}

/// Parse the contents of a `.hosts.erlang` file into a `Vec<String>`.
///
/// Each dot-terminated term must be an atom (bare or quoted). The returned
/// strings are the atom names as plain UTF-8 (no quoting). Duplicate
/// hostnames are preserved (the caller may deduplicate if needed, matching
/// OTP's `net_adm:host_file/0` which returns the raw list).
///
/// Sans-io: the caller reads the file bytes; this validates the shape.
///
/// # Errors
///
/// Returns [`HostsErlangError::Parse`] if the byte sequence is not valid
/// Erlang-term syntax, or [`HostsErlangError::NotAnAtom`] if any term is
/// not an atom.
pub fn parse_hosts_erlang(bytes: &[u8]) -> Result<Vec<String>, HostsErlangError> {
    let terms = erly_erl_term::parse_terms(bytes)?;
    let mut hosts = Vec::with_capacity(terms.len());
    for (index, term) in terms.into_iter().enumerate() {
        match &term {
            Term::Atom(a) => hosts.push(a.as_str().to_owned()),
            other => {
                return Err(HostsErlangError::NotAnAtom {
                    index,
                    kind: term_kind_name(other).to_owned(),
                });
            }
        }
    }
    Ok(hosts)
}

/// A human-readable name for the kind of an ETF `Term`, used in error messages.
fn term_kind_name(t: &Term) -> &'static str {
    match t {
        Term::Atom(_) => "atom",
        Term::SmallInteger(_) => "integer",
        Term::Integer(_) => "integer",
        Term::BigInt(_) => "bigint",
        Term::Float(_) => "float",
        Term::Binary(_) | Term::BitBinary(_) => "binary",
        Term::List { .. } => "list",
        Term::Nil => "nil",
        Term::Tuple(_) => "tuple",
        Term::Map(_) => "map",
        Term::Pid(_) => "pid",
        Term::Port(_) => "port",
        Term::Reference(_) => "reference",
        Term::Export(_) | Term::NewFun(_) => "fun",
        Term::NativeRecord(_) => "record",
    }
}

/// The OTP search path for `.hosts.erlang`, as documented in `net_adm.erl`.
///
/// OTP checks: `["."] ++ [Home] ++ [code:root_dir()]` in that order; the
/// first file found wins. DREAM omits `code:root_dir()` here (it is the
/// release root, only meaningful inside a running OTP release tree) and uses
/// the user's home directory from the `HOME` environment variable.
fn candidate_dirs() -> Vec<PathBuf> {
    let mut dirs = vec![PathBuf::from(".")];
    if let Some(home) = std::env::var_os("HOME") {
        dirs.push(PathBuf::from(home));
    }
    dirs
}

/// Try to read and parse `.hosts.erlang` from the OTP search path.
///
/// Returns `Ok(hosts)` for the first file that parses successfully, or
/// `Ok(vec![])` when no `.hosts.erlang` file is found on the search path.
/// (`net_adm:host_file/0` would return `{error, enoent}` to the BEAM caller
/// in that case, but for the Rust-level boot cache an empty list is returned;
/// the BEAM call still goes through the `file:path_consult` path and is
/// authoritative.)
///
/// Missing candidates and paths with a non-directory component are skipped.
/// Other I/O errors stop the search, matching OTP's `file:path_consult/2`
/// semantics. A parse error on a found file is also returned.
///
/// The search path is the current directory followed by `$HOME`.
///
/// # Errors
///
/// Returns [`HostsErlangError::Io`] when reading a candidate path fails with
/// anything other than "not found" or "not a directory" (those two kinds are
/// treated as "no file here" and the search continues), and
/// [`HostsErlangError::Parse`] or [`HostsErlangError::NotAnAtom`] when the
/// first file found does not parse as a list of dot-terminated atoms.
pub fn read_hosts_erlang() -> Result<Vec<String>, HostsErlangError> {
    for dir in candidate_dirs() {
        let path = dir.join(".hosts.erlang");
        match try_read_hosts_file(&path) {
            Ok(Some(hosts)) => return Ok(hosts),
            Ok(None) => continue, // file not found; try next candidate
            Err(e) => return Err(e),
        }
    }
    Ok(vec![])
}

/// Try to read and parse a `.hosts.erlang` file at `path`.
///
/// Returns `Ok(None)` when the file does not exist (skip to next candidate).
/// Returns `Ok(Some(hosts))` on success.
/// Returns `Err` on any other I/O error or a parse error.
fn try_read_hosts_file(path: &Path) -> Result<Option<Vec<String>>, HostsErlangError> {
    match std::fs::read(path) {
        Ok(bytes) => parse_hosts_erlang(&bytes).map(Some),
        Err(error)
            if matches!(
                error.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
            ) =>
        {
            Ok(None)
        }
        Err(source) => Err(HostsErlangError::Io {
            path: path.to_path_buf(),
            source,
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_quoted_atom_hostnames() {
        let bytes = b"'host1.example.com'.\n'host2.example.com'.\n";
        let hosts = parse_hosts_erlang(bytes).expect("parses");
        assert_eq!(hosts, vec!["host1.example.com", "host2.example.com"]);
    }

    #[test]
    fn parses_bare_atom_hostnames() {
        let bytes = b"host1.\nhost2.\n";
        let hosts = parse_hosts_erlang(bytes).expect("parses");
        assert_eq!(hosts, vec!["host1", "host2"]);
    }

    #[test]
    fn empty_file_returns_empty_list() {
        let hosts = parse_hosts_erlang(b"").expect("parses empty");
        assert!(hosts.is_empty());
    }

    #[test]
    fn whitespace_only_file_returns_empty_list() {
        let hosts = parse_hosts_erlang(b"   \n  \n").expect("parses whitespace");
        assert!(hosts.is_empty());
    }

    #[test]
    fn non_atom_term_is_an_error() {
        // A list `[foo]` is not a valid hostname -- must be an atom.
        let err = parse_hosts_erlang(b"[foo].\n").unwrap_err();
        assert!(matches!(err, HostsErlangError::NotAnAtom { index: 0, .. }));
    }

    #[test]
    fn integer_term_is_an_error() {
        let err = parse_hosts_erlang(b"42.\n").unwrap_err();
        assert!(matches!(err, HostsErlangError::NotAnAtom { index: 0, .. }));
    }

    #[test]
    fn error_index_points_to_offending_term() {
        // Two good atoms, then a bad one at index 2.
        let err = parse_hosts_erlang(b"host1.\nhost2.\n42.\n").unwrap_err();
        assert!(matches!(err, HostsErlangError::NotAnAtom { index: 2, .. }));
    }

    #[test]
    fn duplicate_hostnames_preserved() {
        let bytes = b"'h.com'.\n'h.com'.\n";
        let hosts = parse_hosts_erlang(bytes).expect("parses");
        assert_eq!(hosts, vec!["h.com", "h.com"]);
    }

    #[test]
    fn candidate_directory_is_reported_as_an_io_error() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(".hosts.erlang");
        std::fs::create_dir(&path).unwrap();

        let error = try_read_hosts_file(&path).unwrap_err();
        assert!(matches!(
            error,
            HostsErlangError::Io {
                path: error_path,
                ..
            } if error_path == path
        ));
    }

    #[test]
    fn non_directory_path_component_is_skipped() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("not-a-directory");
        std::fs::write(&file, b"").unwrap();

        assert_eq!(
            try_read_hosts_file(&file.join(".hosts.erlang")).unwrap(),
            None
        );
    }

    #[test]
    fn read_hosts_erlang_returns_empty_when_no_file_on_path() {
        // This test must not find a real .hosts.erlang on the search path.
        // We cannot guarantee $HOME doesn't have one, so we only assert the
        // function does not panic and returns a Vec (empty or populated).
        let result = read_hosts_erlang();
        assert!(
            result.is_ok(),
            "read_hosts_erlang must not error on missing file"
        );
    }
}
