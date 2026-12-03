//! The `RELEASES` registry file: sans-io reader / writer core.
//!
//! `$ROOT/releases/RELEASES` is the release-handler registry. OTP's
//! `release_handler` writes it with `do_write_release/3`
//! (`lib/sasl/src/release_handler.erl`):
//!
//! ```erlang
//! do_write_release(Dir, RELEASES, NewReleases) ->
//!     {ok, Fd} = file:open(ReleasesFile, [write,{encoding,utf8}]),
//!     ok = io:format(Fd, "%% ~s~n~tp.~n",
//!                    [epp:encoding_to_string(utf8), NewReleases]),
//!     ok = file:close(Fd).
//! ```
//!
//! So the on-disk file is a leading `%% coding: utf-8` comment line followed
//! by a single Erlang term -- a list of `#release{}` records -- terminated by
//! `.`. It is a `file:consult/1`-readable term file (the reader is
//! `consult(File) -> file:consult(...)` at `release_handler.erl:2812`, which
//! expects `{ok, [Term]}`: exactly one term, the list).
//!
//! The record is defined at `release_handler.erl:285`:
//!
//! ```erlang
//! %% libs = [{Lib, Vsn, Dir}]
//! -record(release, {name, vsn, erts_vsn, libs = [], status}).
//! ```
//!
//! A record value serialises as the tagged tuple
//! `{release, Name, Vsn, ErtsVsn, Libs, Status}` (the record name is the
//! first element). `Status` is one of `permanent | current | unpacked | old`
//! (plus the internal `tmp_current`, written back as `unpacked` by
//! `transform_release/3`).
//!
//! This module is sans-io: it turns bytes into typed [`ReleaseEntry`] values
//! and typed values back into bytes. The filesystem edge (open / atomic
//! rename / backup) lives in [`crate::registry_io`].

use erly_etf::{Term, decode_string};
use erly_symbols::Atom;

use crate::error::ReleaseError;
use crate::rel::{as_proper_list, as_tuple};

/// The status of a release in the `RELEASES` registry.
///
/// Mirrors the `Status` field of OTP's `#release{}` record. The lifecycle is
/// `unpacked -> current -> permanent`, with `old` for a superseded permanent
/// release after a successful upgrade (`release_handler.erl`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReleaseStatus {
    /// The release is unpacked on disk but not yet made current.
    Unpacked,
    /// The release is the one currently running but not yet permanent.
    ///
    /// `release_handler` deliberately never *writes* `current` to disk
    /// (`write_releases/3` rewrites it to `unpacked` first, so a node restart
    /// is not confused by a permanent release running while state claims a
    /// non-running release is current). This variant therefore appears in the
    /// in-memory model and round-trips through the writer, but an
    /// OTP-written `RELEASES` file never contains it. We do not silently
    /// rewrite it on write -- that policy belongs to `release_handler`, not to
    /// a host-side I/O primitive.
    Current,
    /// The release is the permanent (boot-default) release.
    Permanent,
    /// The release is a superseded permanent release.
    Old,
    /// An internal transient status used by `release_handler` during an
    /// emulator-restart upgrade. Parsed for completeness;
    /// `transform_release/3` rewrites it to `unpacked` at startup.
    TmpCurrent,
}

impl ReleaseStatus {
    fn atom_str(self) -> &'static str {
        match self {
            ReleaseStatus::Unpacked => "unpacked",
            ReleaseStatus::Current => "current",
            ReleaseStatus::Permanent => "permanent",
            ReleaseStatus::Old => "old",
            ReleaseStatus::TmpCurrent => "tmp_current",
        }
    }

    fn from_atom_str(s: &str) -> Option<ReleaseStatus> {
        match s {
            "unpacked" => Some(ReleaseStatus::Unpacked),
            "current" => Some(ReleaseStatus::Current),
            "permanent" => Some(ReleaseStatus::Permanent),
            "old" => Some(ReleaseStatus::Old),
            "tmp_current" => Some(ReleaseStatus::TmpCurrent),
            _ => None,
        }
    }
}

/// One library entry inside a release's `libs` list: `{Lib, Vsn, Dir}`.
///
/// `lib` is the application atom; `vsn` its version string; `dir` the library
/// directory as recorded on disk. OTP's `check_rel_data/4`
/// (`lib/sasl/src/release_handler.erl`) records either the release's
/// `AppDirs`-supplied directory joined with `<Lib>-<Vsn>`, or the default
/// library location `<Root>/lib/<Lib>-<Vsn>` (just `lib/<Lib>-<Vsn>`,
/// relative, when `Root` is the empty string, for a relocatable registry).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LibEntry {
    /// The application name (the `Lib` atom).
    pub lib: Atom,
    /// The application version string (the `Vsn`).
    pub vsn: String,
    /// The library directory string (the `Dir`).
    pub dir: String,
}

/// One `#release{}` record from the `RELEASES` registry.
///
/// The 5 fields mirror `-record(release, {name, vsn, erts_vsn, libs, status})`
/// at `release_handler.erl:285`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReleaseEntry {
    /// The release name string.
    pub name: String,
    /// The release version string.
    pub vsn: String,
    /// The ERTS version string.
    pub erts_vsn: String,
    /// The library entries (`[{Lib, Vsn, Dir}]`), in file order.
    pub libs: Vec<LibEntry>,
    /// The release status.
    pub status: ReleaseStatus,
}

/// Parse the bytes of a `RELEASES` registry file into typed entries.
///
/// Composes `erly_etf::consult::parse_term` (which strips the leading
/// `%% coding: utf-8` comment line and reads the single list term) with
/// [`from_releases_term`]. This is the host-side equivalent of
/// `release_handler.erl`'s `consult(File) -> file:consult(...)` followed by the
/// `{ok, [Term]}` match.
///
/// # Errors
///
/// - [`ReleaseError::ReleasesSourceDecode`] if the bytes are not a valid
///   `file:consult/1` term.
/// - [`ReleaseError::ReleasesMalformed`] if the term is not a list of
///   well-formed `#release{}` tuples.
pub fn parse_releases(bytes: &[u8]) -> Result<Vec<ReleaseEntry>, ReleaseError> {
    let term = erly_etf::consult::parse_term(bytes)
        .map_err(|source| ReleaseError::ReleasesSourceDecode { source })?;
    from_releases_term(&term)
}

/// Parse a single `Term` (the top-level list from a `RELEASES` file) into
/// typed entries.
///
/// The term must be a proper list of `{release, Name, Vsn, ErtsVsn, Libs,
/// Status}` 6-tuples. The empty list (an empty registry, as written by
/// `do_ensure_RELEASES`) is accepted and yields an empty vector.
///
/// # Errors
///
/// [`ReleaseError::ReleasesMalformed`] with a human-readable `detail` when the
/// shape does not match.
pub fn from_releases_term(term: &Term) -> Result<Vec<ReleaseEntry>, ReleaseError> {
    let items = as_proper_list(term).ok_or_else(|| ReleaseError::ReleasesMalformed {
        detail: "top-level term must be a proper list of #release{} tuples".into(),
    })?;
    items
        .iter()
        .enumerate()
        .map(|(i, t)| {
            parse_release_tuple(t).map_err(|detail| ReleaseError::ReleasesMalformed {
                detail: format!("release entry {i}: {detail}"),
            })
        })
        .collect()
}

fn parse_release_tuple(term: &Term) -> Result<ReleaseEntry, String> {
    let elems = as_tuple(term).ok_or("expected a {release, ...} tuple")?;
    if elems.len() != 6 {
        return Err(format!(
            "expected a 6-element {{release, Name, Vsn, ErtsVsn, Libs, Status}} \
             tuple, got {}-tuple",
            elems.len()
        ));
    }
    match &elems[0] {
        Term::Atom(a) if a.as_str() == "release" => {}
        Term::Atom(a) => {
            return Err(format!(
                "tag must be the atom 'release', got '{}'",
                a.as_str()
            ));
        }
        _ => return Err("tag (element 1) must be the atom 'release'".into()),
    }
    let name = decode_string(&elems[1])
        .map_err(|shape| format!("name (element 2) must be a string, got {shape}"))?;
    let vsn = decode_string(&elems[2])
        .map_err(|shape| format!("vsn (element 3) must be a string, got {shape}"))?;
    let erts_vsn = decode_string(&elems[3])
        .map_err(|shape| format!("erts_vsn (element 4) must be a string, got {shape}"))?;
    let libs = parse_libs(&elems[4])?;
    let status = match &elems[5] {
        Term::Atom(a) => ReleaseStatus::from_atom_str(a.as_str()).ok_or_else(|| {
            format!(
                "status (element 6) must be permanent|current|unpacked|old|tmp_current, \
                 got '{}'",
                a.as_str()
            )
        })?,
        _ => return Err("status (element 6) must be a status atom".into()),
    };
    Ok(ReleaseEntry {
        name,
        vsn,
        erts_vsn,
        libs,
        status,
    })
}

fn parse_libs(term: &Term) -> Result<Vec<LibEntry>, String> {
    let items = as_proper_list(term).ok_or("libs (element 5) must be a proper list")?;
    items
        .iter()
        .enumerate()
        .map(|(i, t)| parse_lib_tuple(t).map_err(|e| format!("libs[{i}]: {e}")))
        .collect()
}

fn parse_lib_tuple(term: &Term) -> Result<LibEntry, String> {
    let elems = as_tuple(term).ok_or("expected a {Lib, Vsn, Dir} tuple")?;
    if elems.len() != 3 {
        return Err(format!("expected a 3-tuple, got {}-tuple", elems.len()));
    }
    let lib = match &elems[0] {
        Term::Atom(a) => a.clone(),
        _ => return Err("Lib (field 1) must be an atom".into()),
    };
    let vsn = decode_string(&elems[1])
        .map_err(|shape| format!("Vsn (field 2) must be a string, got {shape}"))?;
    let dir = decode_string(&elems[2])
        .map_err(|shape| format!("Dir (field 3) must be a string, got {shape}"))?;
    Ok(LibEntry { lib, vsn, dir })
}

// ---------------------------------------------------------------------------
// Encode: typed entries -> Term -> bytes
// ---------------------------------------------------------------------------

/// Render typed entries back into the top-level `RELEASES` list `Term`.
///
/// The inverse of [`from_releases_term`]. Strings are emitted as Erlang
/// charlists (`Term::List` of small integers), matching how `systools` and
/// `release_handler` encode `.rel`/`RELEASES` string fields. An empty
/// registry is `Term::Nil` (`[]`), matching the empty form of the
/// `libs` list field.
pub fn releases_to_term(entries: &[ReleaseEntry]) -> Term {
    if entries.is_empty() {
        return Term::Nil;
    }
    let elements = entries.iter().map(release_to_term).collect();
    Term::List {
        elements,
        tail: Box::new(Term::Nil),
    }
}

fn release_to_term(entry: &ReleaseEntry) -> Term {
    Term::Tuple(vec![
        atom_term("release"),
        string_to_charlist(&entry.name),
        string_to_charlist(&entry.vsn),
        string_to_charlist(&entry.erts_vsn),
        libs_to_term(&entry.libs),
        atom_term(entry.status.atom_str()),
    ])
}

fn libs_to_term(libs: &[LibEntry]) -> Term {
    if libs.is_empty() {
        return Term::Nil;
    }
    let elements = libs
        .iter()
        .map(|l| {
            Term::Tuple(vec![
                Term::Atom(l.lib.clone()),
                string_to_charlist(&l.vsn),
                string_to_charlist(&l.dir),
            ])
        })
        .collect();
    Term::List {
        elements,
        tail: Box::new(Term::Nil),
    }
}

/// Render typed entries into the full bytes of a `RELEASES` file.
///
/// Reproduces the structure `release_handler:do_write_release/3` writes: a
/// leading `%% coding: utf-8` comment line, then the single list term
/// terminated by `.`, then a newline.
///
/// The output is term-equivalent to OTP's (it round-trips through
/// `file:consult/1` and through [`parse_releases`] to the identical typed
/// value), but it is *not* byte-for-byte identical to `io:format("~tp", ...)`
/// output -- `erly_etf::consult::print_term` is not the canonical OTP pretty-form
/// (whitespace and charlist-vs-string rendering differ). `RELEASES` is a term
/// file, so term-equality is the correctness bar, not byte-equality.
///
/// The supplied entries are encoded verbatim: unlike OTP's
/// `write_releases/3` (`release_handler.erl`), this renderer performs no
/// status normalization -- OTP rewrites a `current` entry to `unpacked`
/// before writing so a restart never reads a non-running release as
/// current. Callers who want that policy must apply it themselves; see
/// [`ReleaseStatus::Current`].
pub fn print_releases(entries: &[ReleaseEntry]) -> String {
    let term = releases_to_term(entries);
    let mut out = String::from("%% coding: utf-8\n");
    out.push_str(&erly_etf::consult::print_term(&term));
    out.push_str(".\n");
    out
}

fn atom_term(s: &str) -> Term {
    Term::Atom(Atom::from_utf8(s.as_bytes()).expect("status / tag literals are valid atoms"))
}

/// Encode a Rust string as an Erlang charlist `Term` (`Term::List` of
/// `Term::Integer` codepoints, `Term::Nil` for the empty string).
///
/// `Integer(i32)` covers every Unicode scalar; `erly_etf::decode_string` accepts
/// both `SmallInteger` and `Integer` charlist elements, so this round-trips.
fn string_to_charlist(s: &str) -> Term {
    if s.is_empty() {
        return Term::Nil;
    }
    // One element per Unicode scalar value. `s.len()` counts UTF-8 bytes,
    // which is the exact element count for ASCII and an upper bound
    // otherwise (a multi-byte scalar emits fewer elements than bytes).
    let mut elements: Vec<Term> = Vec::with_capacity(s.len());
    elements.extend(s.chars().map(|c| {
        let cp = c as u32;
        match u8::try_from(cp) {
            Ok(b) => Term::SmallInteger(b),
            // chars above 255 fit i32 (max scalar 0x10FFFF < i32::MAX).
            Err(_) => Term::Integer(cp as i32),
        }
    }));
    Term::List {
        elements,
        tail: Box::new(Term::Nil),
    }
}
