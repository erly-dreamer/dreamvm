//! `$ROOT/releases/RELEASES` file reader and writer.
//!
//! ## What this module does
//!
//! `release_handler` reads and writes the `RELEASES` file via `file:consult`
//! and `file:write_file`. The file is the authoritative on-disk registry of
//! installed release versions and their status. This module provides the
//! Rust-side primitives that the boot path and any host-runtime tooling that
//! inspects releases can use without going through the interpreter.
//!
//! ## File format
//!
//! A single Erlang term `[{release, Name, Vsn, ErtsVsn, Libs, Status} | ...]`
//! followed by a full stop, optionally preceded by a `%% coding: utf-8`
//! comment. `Libs` is a list of `{AppName, AppVsn, LibDir}` triples. `Status`
//! is one of `unpacked | current | permanent | old`.
//!
//! OTP writes the file with `io:format(Fd, "%% ~s~n~tp.~n", [...])` producing
//! exactly the UTF-8 form with an encoding comment on line 1:
//! ```text
//! %% coding: utf-8
//! [{release,"Erlang/OTP","29","17.0.5",
//!           [{kernel,"11.0.1","lib/kernel-11.0.1"},
//!            ...],
//!           permanent}].
//! ```
//!
//! We write the same form: a single-line comment `%% coding: utf-8` followed
//! by `<term>.\n` via `erly_erl_term::print_term`. On read, the comment is
//! consumed by `erly_erl_term::parse_terms` (which strips `%` comments).
//!
//! ## OTP source references
//!
//! - `do_write_release/3` writes the file.
//! - The file is read via `file:consult`.
//! - `#release{}` is the record definition (`name`, `vsn`, `erts_vsn`,
//!   `libs`, `status`).
//! - `write_releases/3` notes that `current` is remapped to `unpacked` before
//!   write, as a restart would not know which was `permanent`; callers must
//!   honour this invariant.
//!
//! All four live in `release_handler.erl`.

use std::fmt;
use std::io;
use std::path::Path;

use erly_erl_term::Term;

// ---------------------------------------------------------------------------
// Public types
// ---------------------------------------------------------------------------

/// Status of an installed release, per `release_handler`'s state machine
/// (the `#release{}` record's `status` field).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReleaseStatus {
    /// Unpacked but not installed.
    Unpacked,
    /// Currently running (not yet made permanent).
    Current,
    /// Installed and made permanent (survives restart).
    Permanent,
    /// Previously installed, now superseded.
    Old,
}

impl ReleaseStatus {
    fn as_str(&self) -> &'static str {
        match self {
            ReleaseStatus::Unpacked => "unpacked",
            ReleaseStatus::Current => "current",
            ReleaseStatus::Permanent => "permanent",
            ReleaseStatus::Old => "old",
        }
    }

    fn persisted_str(&self) -> &'static str {
        match self {
            ReleaseStatus::Current => ReleaseStatus::Unpacked.as_str(),
            status => status.as_str(),
        }
    }
}

impl fmt::Display for ReleaseStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A single `{AppName, AppVsn, LibDir}` entry from the `libs` list.
///
/// Produced by `release_handler`'s `check_rel_data/4` and stored in the
/// `#release.libs` field.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppEntry {
    /// Application name, e.g. `"kernel"`.
    pub name: String,
    /// Application version string, e.g. `"11.0.1"`.
    pub vsn: String,
    /// Path to the application directory, relative or absolute, e.g.
    /// `"lib/kernel-11.0.1"`. OTP uses a relative path when `Root` is empty
    /// (relocatable layout).
    pub lib_dir: String,
}

/// A single `{release, Name, Vsn, ErtsVsn, Libs, Status}` entry.
///
/// Mirrors `release_handler`'s `#release{name, vsn, erts_vsn, libs = [],
/// status}` record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReleaseEntry {
    /// Release name string, e.g. `"myapp"`.
    pub name: String,
    /// Release version string, e.g. `"1.0.0"`.
    pub vsn: String,
    /// ERTS version string, e.g. `"14.0"`.
    pub erts_vsn: String,
    /// Application library entries.
    pub apps: Vec<AppEntry>,
    /// Current status of this release.
    pub status: ReleaseStatus,
}

// ---------------------------------------------------------------------------
// Error type
// ---------------------------------------------------------------------------

/// Error from [`Releases::read`] or [`Releases::write`].
#[derive(Debug, thiserror::Error)]
pub enum ReleasesError {
    /// The RELEASES file could not be read (missing, permission denied, etc.).
    ///
    /// A missing file is graceful per OTP: `release_handler` creates the file
    /// on first `create_RELEASES` call. Callers that want to treat a missing
    /// file as an empty list can match on [`ReleasesError::Io`] and check
    /// `io::ErrorKind::NotFound`.
    #[error("I/O error reading/writing RELEASES at {path}: {source}")]
    Io {
        /// The file path.
        path: std::path::PathBuf,
        /// The underlying I/O error.
        source: io::Error,
    },
    /// The file did not parse as valid Erlang terms.
    #[error("parse error in RELEASES at {path}: {source}")]
    Parse {
        /// The file path.
        path: std::path::PathBuf,
        /// The underlying parse error.
        source: erly_erl_term::ParseError,
    },
    /// The top-level term was not a list.
    #[error("RELEASES at {path}: top-level term is not a list")]
    NotAList {
        /// The file path.
        path: std::path::PathBuf,
    },
    /// A release entry tuple had an unrecognised shape.
    ///
    /// Each entry must be `{release, Name, Vsn, ErtsVsn, Libs, Status}`.
    #[error("RELEASES at {path}: malformed release entry: {detail}")]
    MalformedEntry {
        /// The file path.
        path: std::path::PathBuf,
        /// Human-readable description of the structural mismatch.
        detail: String,
    },
    /// An application name cannot be represented as an Erlang atom.
    #[error("invalid application name {name:?} in RELEASES entry: {source}")]
    InvalidApplicationName {
        /// The invalid application name.
        name: String,
        /// The atom construction error.
        #[source]
        source: erly_symbols::AtomError,
    },
}

// ---------------------------------------------------------------------------
// Public API
// ---------------------------------------------------------------------------

/// Reader/writer for `$ROOT/releases/RELEASES`.
pub struct Releases;

impl Releases {
    /// Read and parse `$root/releases/RELEASES`.
    ///
    /// Returns an empty `Vec` if the file does not exist (matches the
    /// `release_handler` fallback that creates the file on first install).
    ///
    /// # Errors
    ///
    /// Returns [`ReleasesError::Io`] for an I/O error other than `NotFound`,
    /// [`ReleasesError::Parse`] if the file is not valid Erlang-term syntax,
    /// [`ReleasesError::NotAList`] if the top-level term is not a list, or
    /// [`ReleasesError::MalformedEntry`] if a release tuple has an
    /// unrecognised shape.
    ///
    /// OTP's `release_handler` reads via `consult(filename:join(ReleaseDir,
    /// "RELEASES"), Masters)`.
    pub fn read(root: &Path) -> Result<Vec<ReleaseEntry>, ReleasesError> {
        let path = releases_path(root);
        let bytes = match std::fs::read(&path) {
            Ok(b) => b,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(source) => return Err(ReleasesError::Io { path, source }),
        };
        parse_releases(&bytes, &path)
    }

    /// Serialise `entries` and write them to `$root/releases/RELEASES`,
    /// creating or truncating the file.
    ///
    /// The format matches OTP exactly:
    /// ```text
    /// %% coding: utf-8
    /// [{release,...},...].
    /// ```
    ///
    /// [`ReleaseStatus::Current`] is runtime-only state and is persisted as
    /// [`ReleaseStatus::Unpacked`], matching OTP's `write_releases/3`.
    ///
    /// # Errors
    ///
    /// Returns [`ReleasesError::InvalidApplicationName`] if an application
    /// name cannot be represented as an Erlang atom, or [`ReleasesError::Io`]
    /// if the file cannot be written (permission denied, disk full, etc.).
    ///
    /// OTP's `do_write_release/3` writes via
    /// `io:format(Fd, "%% ~s~n~tp.~n", [utf8, Releases])`.
    pub fn write(root: &Path, entries: &[ReleaseEntry]) -> Result<(), ReleasesError> {
        let path = releases_path(root);
        let term = build_term(entries)?;
        let body = format!("%% coding: utf-8\n{}.\n", erly_erl_term::print_term(&term));
        std::fs::write(&path, body.as_bytes()).map_err(|source| ReleasesError::Io { path, source })
    }
}

// ---------------------------------------------------------------------------
// Internal helpers
// ---------------------------------------------------------------------------

fn releases_path(root: &Path) -> std::path::PathBuf {
    root.join("releases").join("RELEASES")
}

/// Parse a `[{release,...}...]` term from `bytes`.
fn parse_releases(bytes: &[u8], path: &Path) -> Result<Vec<ReleaseEntry>, ReleasesError> {
    let terms = erly_erl_term::parse_terms(bytes).map_err(|source| ReleasesError::Parse {
        path: path.to_path_buf(),
        source,
    })?;

    // `file:consult` returns a list of terms; the RELEASES file contains
    // exactly one term: the list of release entries.
    let mut first = match terms.into_iter().next() {
        Some(t) => t,
        None => return Ok(Vec::new()),
    };

    let elements = match &mut first {
        Term::Nil => return Ok(Vec::new()),
        Term::List { elements, tail } if matches!(tail.as_ref(), Term::Nil) => {
            std::mem::take(elements)
        }
        _ => {
            return Err(ReleasesError::NotAList {
                path: path.to_path_buf(),
            });
        }
    };

    elements
        .into_iter()
        .map(|elem| parse_entry(elem, path))
        .collect()
}

/// Parse one `{release, Name, Vsn, ErtsVsn, Libs, Status}` tuple.
fn parse_entry(mut term: Term, path: &Path) -> Result<ReleaseEntry, ReleasesError> {
    let bad = |detail: &str| ReleasesError::MalformedEntry {
        path: path.to_path_buf(),
        detail: detail.to_owned(),
    };

    let elems = match &mut term {
        Term::Tuple(e) => std::mem::take(e),
        _ => return Err(bad("expected a tuple")),
    };

    // {release, Name, Vsn, ErtsVsn, Libs, Status} -- 6 fields.
    if elems.len() != 6 {
        return Err(bad(&format!(
            "expected 6-element tuple, got {}",
            elems.len()
        )));
    }

    let mut it = elems.into_iter();

    // Field 0: atom `release`.
    let release_tag = it.next().unwrap();
    match &release_tag {
        Term::Atom(a) if a.as_str() == "release" => {}
        other => {
            return Err(bad(&format!(
                "first field must be atom 'release', got: {other:?}"
            )));
        }
    }

    // Fields 1-3: Name, Vsn, ErtsVsn -- charlist strings.
    let name = term_to_string(it.next().unwrap())
        .ok_or_else(|| bad("Name must be a string (charlist)"))?;
    let vsn =
        term_to_string(it.next().unwrap()).ok_or_else(|| bad("Vsn must be a string (charlist)"))?;
    let erts_vsn = term_to_string(it.next().unwrap())
        .ok_or_else(|| bad("ErtsVsn must be a string (charlist)"))?;

    // Field 4: Libs list.
    let apps = parse_libs(it.next().unwrap(), path)?;

    // Field 5: Status atom.
    let status_term = it.next().unwrap();
    let status = match &status_term {
        Term::Atom(a) => match a.as_str() {
            "unpacked" => ReleaseStatus::Unpacked,
            "current" => ReleaseStatus::Current,
            "permanent" => ReleaseStatus::Permanent,
            "old" => ReleaseStatus::Old,
            other => return Err(bad(&format!("unknown status atom: {other}"))),
        },
        _ => return Err(bad("Status must be an atom")),
    };

    Ok(ReleaseEntry {
        name,
        vsn,
        erts_vsn,
        apps,
        status,
    })
}

/// Parse the `Libs` field: `[{AppName, AppVsn, LibDir} | ...]`.
fn parse_libs(mut term: Term, path: &Path) -> Result<Vec<AppEntry>, ReleasesError> {
    let bad = |detail: &str| ReleasesError::MalformedEntry {
        path: path.to_path_buf(),
        detail: detail.to_owned(),
    };

    let elements = match &mut term {
        Term::Nil => return Ok(Vec::new()),
        Term::List { elements, tail } if matches!(tail.as_ref(), Term::Nil) => {
            std::mem::take(elements)
        }
        _ => return Err(bad("Libs must be a proper list")),
    };

    elements
        .into_iter()
        .map(|mut elem| {
            let fields = match &mut elem {
                Term::Tuple(f) => std::mem::take(f),
                _ => return Err(bad("Libs entry must be a tuple")),
            };
            if fields.len() != 3 {
                return Err(bad(&format!(
                    "Libs entry must be a 3-tuple, got {}",
                    fields.len()
                )));
            }
            let mut fi = fields.into_iter();
            let app_name = term_to_string(fi.next().unwrap())
                .ok_or_else(|| bad("AppName must be a string (atom or charlist)"))?;
            let app_vsn = term_to_string(fi.next().unwrap())
                .ok_or_else(|| bad("AppVsn must be a string (charlist)"))?;
            let lib_dir = term_to_string(fi.next().unwrap())
                .ok_or_else(|| bad("LibDir must be a string (charlist)"))?;
            Ok(AppEntry {
                name: app_name,
                vsn: app_vsn,
                lib_dir,
            })
        })
        .collect()
}

/// Decode a term that is either an atom or a charlist to a Rust `String`.
///
/// OTP uses charlists for strings in the RELEASES file (the parser produces
/// `Term::List` of `SmallInteger` codepoints). Atoms are also accepted for
/// AppName since older OTP versions used atom app names in some contexts.
fn term_to_string(term: Term) -> Option<String> {
    match &term {
        Term::Atom(a) => Some(a.as_str().to_owned()),
        Term::Nil => Some(String::new()),
        Term::List { elements, tail } if matches!(tail.as_ref(), Term::Nil) => {
            charlist_to_string(elements)
        }
        _ => None,
    }
}

/// Decode a proper list of integer codepoints to a `String`.
fn charlist_to_string(elements: &[Term]) -> Option<String> {
    let mut s = String::with_capacity(elements.len());
    for elem in elements {
        let cp: u32 = match elem {
            Term::SmallInteger(b) => u32::from(*b),
            Term::Integer(i) if *i >= 0 => u32::try_from(*i).ok()?,
            _ => return None,
        };
        s.push(char::from_u32(cp)?);
    }
    Some(s)
}

/// Build the Erlang term for the list of release entries.
///
/// Produces `[{release, Name, Vsn, ErtsVsn, Libs, Status} | ...]` as a
/// `Term::List` that `erly_erl_term::print_term` can serialise.
fn build_term(entries: &[ReleaseEntry]) -> Result<Term, ReleasesError> {
    if entries.is_empty() {
        return Ok(Term::Nil);
    }

    let elems = entries
        .iter()
        .map(entry_to_term)
        .collect::<Result<Vec<_>, _>>()?;
    Ok(Term::List {
        elements: elems,
        tail: Box::new(Term::Nil),
    })
}

fn entry_to_term(entry: &ReleaseEntry) -> Result<Term, ReleasesError> {
    let release_atom = atom("release");
    let name = string_to_charlist(&entry.name);
    let vsn = string_to_charlist(&entry.vsn);
    let erts_vsn = string_to_charlist(&entry.erts_vsn);
    let libs = apps_to_term(&entry.apps)?;
    let status = atom(entry.status.persisted_str());

    Ok(Term::Tuple(vec![
        release_atom,
        name,
        vsn,
        erts_vsn,
        libs,
        status,
    ]))
}

fn apps_to_term(apps: &[AppEntry]) -> Result<Term, ReleasesError> {
    if apps.is_empty() {
        return Ok(Term::Nil);
    }
    let elems = apps
        .iter()
        .map(app_to_term)
        .collect::<Result<Vec<_>, _>>()?;
    Ok(Term::List {
        elements: elems,
        tail: Box::new(Term::Nil),
    })
}

fn app_to_term(app: &AppEntry) -> Result<Term, ReleasesError> {
    let name = erly_symbols::Atom::from_utf8(app.name.as_bytes()).map_err(|source| {
        ReleasesError::InvalidApplicationName {
            name: app.name.clone(),
            source,
        }
    })?;
    Ok(Term::Tuple(vec![
        Term::Atom(name),
        string_to_charlist(&app.vsn),
        string_to_charlist(&app.lib_dir),
    ]))
}

/// Construct an `Atom` term from a known-valid ASCII string.
///
/// Panics if `name` is not a valid Erlang atom; only call with compile-time
/// constants or values already validated as valid atoms.
fn atom(name: &str) -> Term {
    Term::Atom(
        erly_symbols::Atom::from_utf8(name.as_bytes())
            .unwrap_or_else(|_| panic!("invalid atom: {name}")),
    )
}

/// Encode a Rust `String` as an Erlang charlist (`[Integer]`).
///
/// OTP uses charlists for string fields in the RELEASES file (not binaries).
/// This matches what `io:format("~tp", [String])` would emit for an OTP
/// string value.
fn string_to_charlist(s: &str) -> Term {
    if s.is_empty() {
        return Term::Nil;
    }
    let elems = s
        .chars()
        .map(|character| {
            let codepoint = character as u32;
            if codepoint <= u8::MAX.into() {
                Term::SmallInteger(codepoint as u8)
            } else {
                Term::Integer(codepoint as i32)
            }
        })
        .collect();
    Term::List {
        elements: elems,
        tail: Box::new(Term::Nil),
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    // -----------------------------------------------------------------------
    // Parse fixture (constructed inline, not from disk)
    // -----------------------------------------------------------------------

    const FIXTURE: &[u8] = b"\
%% coding: utf-8\n\
[{release,\"myapp\",\"1.0.0\",\"14.2\",\
[{\"kernel\",\"9.0\",\"lib/kernel-9.0\"},\
{\"stdlib\",\"5.0\",\"lib/stdlib-5.0\"}],\
permanent}].\n";

    #[test]
    fn parse_fixture_produces_expected_entry() {
        let path = std::path::PathBuf::from("RELEASES");
        let entries = parse_releases(FIXTURE, &path).expect("should parse");
        assert_eq!(entries.len(), 1);
        let e = &entries[0];
        assert_eq!(e.name, "myapp");
        assert_eq!(e.vsn, "1.0.0");
        assert_eq!(e.erts_vsn, "14.2");
        assert_eq!(e.status, ReleaseStatus::Permanent);
        assert_eq!(e.apps.len(), 2);
        assert_eq!(e.apps[0].name, "kernel");
        assert_eq!(e.apps[0].vsn, "9.0");
        assert_eq!(e.apps[0].lib_dir, "lib/kernel-9.0");
        assert_eq!(e.apps[1].name, "stdlib");
        assert_eq!(e.apps[1].vsn, "5.0");
    }

    // -----------------------------------------------------------------------
    // Round-trip: write then read returns identical data
    // -----------------------------------------------------------------------

    #[test]
    fn round_trip_write_then_read_is_identical() {
        let dir = tempfile::tempdir().unwrap();
        // Create the releases/ subdirectory that the path helper expects.
        let releases_dir = dir.path().join("releases");
        std::fs::create_dir_all(&releases_dir).unwrap();

        let entries = vec![
            ReleaseEntry {
                name: "myapp".to_owned(),
                vsn: "1.2.3".to_owned(),
                erts_vsn: "15.0".to_owned(),
                apps: vec![
                    AppEntry {
                        name: "kernel".to_owned(),
                        vsn: "10.0".to_owned(),
                        lib_dir: "lib/kernel-10.0".to_owned(),
                    },
                    AppEntry {
                        name: "stdlib".to_owned(),
                        vsn: "6.0".to_owned(),
                        lib_dir: "lib/stdlib-6.0".to_owned(),
                    },
                ],
                status: ReleaseStatus::Permanent,
            },
            ReleaseEntry {
                name: "myapp".to_owned(),
                vsn: "1.2.2".to_owned(),
                erts_vsn: "15.0".to_owned(),
                apps: vec![],
                status: ReleaseStatus::Old,
            },
        ];

        Releases::write(dir.path(), &entries).expect("write should succeed");
        let got = Releases::read(dir.path()).expect("read should succeed");
        assert_eq!(got, entries, "round-trip must preserve all fields exactly");
    }

    #[test]
    fn round_trip_preserves_non_latin1_release_metadata() {
        let dir = tempfile::tempdir().unwrap();
        let releases_dir = dir.path().join("releases");
        std::fs::create_dir_all(&releases_dir).unwrap();

        let entries = vec![ReleaseEntry {
            name: "acme €".to_owned(),
            vsn: "版本 1".to_owned(),
            erts_vsn: "17.0".to_owned(),
            apps: vec![AppEntry {
                name: "kernel".to_owned(),
                vsn: "版本 1".to_owned(),
                lib_dir: "lib/应用-1".to_owned(),
            }],
            status: ReleaseStatus::Permanent,
        }];

        Releases::write(dir.path(), &entries).expect("write should succeed");
        let got = Releases::read(dir.path()).expect("read should succeed");
        assert_eq!(
            got, entries,
            "Unicode metadata must preserve its codepoints"
        );
    }

    // -----------------------------------------------------------------------
    // Missing file -> empty list (graceful, not an error)
    // -----------------------------------------------------------------------

    #[test]
    fn missing_file_returns_empty_vec() {
        let dir = tempfile::tempdir().unwrap();
        let got = Releases::read(dir.path()).expect("missing RELEASES should be Ok");
        assert!(got.is_empty(), "missing RELEASES must return empty list");
    }

    // -----------------------------------------------------------------------
    // Write output matches OTP format
    // -----------------------------------------------------------------------

    #[test]
    fn write_output_starts_with_utf8_comment_and_ends_with_dot() {
        let dir = tempfile::tempdir().unwrap();
        let releases_dir = dir.path().join("releases");
        std::fs::create_dir_all(&releases_dir).unwrap();

        let entries = vec![ReleaseEntry {
            name: "acme".to_owned(),
            vsn: "0.1.0".to_owned(),
            erts_vsn: "13.0".to_owned(),
            apps: vec![],
            status: ReleaseStatus::Unpacked,
        }];

        Releases::write(dir.path(), &entries).unwrap();
        let raw = std::fs::read_to_string(releases_dir.join("RELEASES")).unwrap();
        assert!(
            raw.starts_with("%% coding: utf-8\n"),
            "file must start with OTP-standard encoding comment"
        );
        let trimmed = raw.trim_end();
        assert!(trimmed.ends_with('.'), "file must end with a full stop");
    }

    #[test]
    fn write_encodes_application_names_as_atoms() {
        let dir = tempfile::tempdir().unwrap();
        let releases_dir = dir.path().join("releases");
        std::fs::create_dir_all(&releases_dir).unwrap();

        let entries = vec![ReleaseEntry {
            name: "acme".to_owned(),
            vsn: "0.1.0".to_owned(),
            erts_vsn: "13.0".to_owned(),
            apps: vec![AppEntry {
                name: "kernel".to_owned(),
                vsn: "9.0".to_owned(),
                lib_dir: "lib/kernel-9.0".to_owned(),
            }],
            status: ReleaseStatus::Unpacked,
        }];

        Releases::write(dir.path(), &entries).unwrap();
        let raw = std::fs::read_to_string(releases_dir.join("RELEASES")).unwrap();
        assert!(
            raw.contains("{kernel,\"9.0\",\"lib/kernel-9.0\"}"),
            "application name must retain OTP's atom representation: {raw}"
        );
    }

    #[test]
    fn write_rejects_application_names_that_exceed_the_atom_limit() {
        let dir = tempfile::tempdir().unwrap();
        let releases_dir = dir.path().join("releases");
        std::fs::create_dir_all(&releases_dir).unwrap();

        let name = "a".repeat(256);
        let entries = vec![ReleaseEntry {
            name: "acme".to_owned(),
            vsn: "0.1.0".to_owned(),
            erts_vsn: "13.0".to_owned(),
            apps: vec![AppEntry {
                name: name.clone(),
                vsn: "1".to_owned(),
                lib_dir: "lib/invalid-1".to_owned(),
            }],
            status: ReleaseStatus::Unpacked,
        }];

        let error = Releases::write(dir.path(), &entries).unwrap_err();
        assert!(matches!(
            error,
            ReleasesError::InvalidApplicationName {
                name: invalid_name,
                source: erly_symbols::AtomError::TooLong,
            } if invalid_name == name
        ));
        assert!(
            !releases_dir.join("RELEASES").exists(),
            "invalid entries must be rejected before writing"
        );
    }

    #[test]
    fn write_persists_current_status_as_unpacked() {
        let dir = tempfile::tempdir().unwrap();
        let releases_dir = dir.path().join("releases");
        std::fs::create_dir_all(&releases_dir).unwrap();

        let entries = vec![ReleaseEntry {
            name: "acme".to_owned(),
            vsn: "0.1.0".to_owned(),
            erts_vsn: "13.0".to_owned(),
            apps: vec![],
            status: ReleaseStatus::Current,
        }];

        Releases::write(dir.path(), &entries).unwrap();
        let raw = std::fs::read_to_string(releases_dir.join("RELEASES")).unwrap();
        assert!(
            raw.contains(",unpacked}"),
            "runtime-only current status must not reach disk: {raw}"
        );
        assert!(
            !raw.contains(",current}"),
            "runtime-only current status must not reach disk: {raw}"
        );
    }

    // -----------------------------------------------------------------------
    // Status variants round-trip
    // -----------------------------------------------------------------------

    #[test]
    fn status_variants_round_trip_with_current_persisted_as_unpacked() {
        let dir = tempfile::tempdir().unwrap();
        let releases_dir = dir.path().join("releases");
        std::fs::create_dir_all(&releases_dir).unwrap();

        for (status, expected) in [
            (ReleaseStatus::Unpacked, ReleaseStatus::Unpacked),
            (ReleaseStatus::Current, ReleaseStatus::Unpacked),
            (ReleaseStatus::Permanent, ReleaseStatus::Permanent),
            (ReleaseStatus::Old, ReleaseStatus::Old),
        ] {
            let entries = vec![ReleaseEntry {
                name: "test".to_owned(),
                vsn: "0.0.1".to_owned(),
                erts_vsn: "14.0".to_owned(),
                apps: vec![],
                status: status.clone(),
            }];
            Releases::write(dir.path(), &entries).unwrap();
            let got = Releases::read(dir.path()).unwrap();
            assert_eq!(
                got[0].status, expected,
                "status {status} must persist as {expected}"
            );
        }
    }

    // -----------------------------------------------------------------------
    // Malformed entry returns honest error
    // -----------------------------------------------------------------------

    #[test]
    fn malformed_tuple_arity_returns_error() {
        // Only 5 fields instead of 6 -- missing Status.
        let bad: &[u8] = b"[{release,\"bad\",\"1\",\"13\",[]}].\n";
        let path = std::path::PathBuf::from("RELEASES");
        let err = parse_releases(bad, &path).unwrap_err();
        assert!(
            matches!(err, ReleasesError::MalformedEntry { .. }),
            "wrong arity must return MalformedEntry, got: {err}"
        );
    }

    // -----------------------------------------------------------------------
    // Real OTP RELEASES file parses correctly
    // -----------------------------------------------------------------------

    /// Verify that the format produced by an actual OTP installation parses.
    ///
    /// This fixture matches the content of a real OTP 29 RELEASES file:
    /// `%% coding: utf-8\n[{release,"Erlang/OTP","29","17.0.5",[...],permanent}].`
    ///
    /// OTP's `do_write_release/3` writes this format.
    #[test]
    fn real_otp_releases_format_parses() {
        let fixture: &[u8] = b"\
%% coding: utf-8\n\
[{release,\"Erlang/OTP\",\"29\",\"17.0.5\",\
[{kernel,\"11.0.1\",\"lib/kernel-11.0.1\"},\
{stdlib,\"8.0\",\"lib/stdlib-8.0\"},\
{sasl,\"4.4\",\"lib/sasl-4.4\"}],\
permanent}].\n";
        let path = std::path::PathBuf::from("RELEASES");
        let entries = parse_releases(fixture, &path).expect("real OTP format must parse");
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].name, "Erlang/OTP");
        assert_eq!(entries[0].vsn, "29");
        assert_eq!(entries[0].erts_vsn, "17.0.5");
        assert_eq!(entries[0].status, ReleaseStatus::Permanent);
        assert_eq!(entries[0].apps.len(), 3);
        // Atom-form app names (real OTP uses atoms for app names):
        assert_eq!(entries[0].apps[0].name, "kernel");
        assert_eq!(entries[0].apps[0].lib_dir, "lib/kernel-11.0.1");
    }

    // -----------------------------------------------------------------------
    // Read back the live OTP RELEASES file if available
    // -----------------------------------------------------------------------

    /// Integration-flavoured: read the actual RELEASES file from the OTP
    /// installation and verify it parses without error.
    ///
    /// Skipped silently if the file does not exist (CI without full OTP install).
    #[test]
    fn live_otp_releases_file_parses_if_present() {
        // Look for any OTP 29 or similar RELEASES file on disk.
        let candidate =
            std::path::Path::new("/home/devuser/.local/share/mise/installs/erlang/29.0.5");
        if !candidate.exists() {
            return; // Not installed; skip gracefully.
        }
        let got = Releases::read(candidate).expect("live OTP RELEASES must parse");
        assert!(
            !got.is_empty(),
            "live OTP RELEASES must contain at least one entry"
        );
        assert_eq!(got[0].status, ReleaseStatus::Permanent);
    }
}
