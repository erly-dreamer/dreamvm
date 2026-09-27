//! Atom-creation / atom-existence BIF handlers routed through the node atom
//! table.
//!
//! Contains the handlers for `erlang:list_to_existing_atom/1`,
//! `erlang:binary_to_atom/{1,2}`, and
//! `erlang:binary_to_existing_atom/{1,2}`. The default composition dispatches
//! these handlers and `erlang:list_to_atom/1` here. Selected runtime routes
//! only `list_to_atom/1` through its lexical process provider in this cut; the
//! five sibling handlers and registrations remain unchanged.
//!
//! ## Why these live in the interp intercept, not the `#[bif]` surface
//!
//! The create-variants (`list_to_atom`, `binary_to_atom`) and the
//! exists-variants (`list_to_existing_atom`, `binary_to_existing_atom`) must
//! observe and feed the SAME node-global atom table -- DREAM's analogue of
//! OTP's `erts_atom_table`. That single `AtomTable` (shared by `Arc::clone` to
//! every scheduler + the dist layer, built once at daemon boot) is the
//! authoritative "was this string ever seen as an atom?" registry, fed by the
//! loader, dist receive, `register`/`whereis`, and now these BIFs.
//!
//! A pure stateless `#[bif]` body has no handle to that table; it would have to
//! mint via a throwaway `AtomTable::default()`, leaving the observed-set
//! incomplete so `*_existing_atom` could never raise `badarg` for an absent
//! atom (the bug this module fixes). Reaching `ProcessBifCtx::atom_table`
//! requires process state. The default intercept provides that authority,
//! while selected `list_to_atom/1` reaches it through a closed process-BIF
//! capability.
//!
//! ## Identity stays canonical
//!
//! The atom table is a DREAM runtime subsystem (the observed-set + in-VM
//! packing); atom IDENTITY still lives in `erly_symbols::Atom`. Interning here
//! does not fork identity -- it records membership in the node's observed-set
//! and returns a packed `AtomIndex` wrapping the canonical `AtomId`.

use dreamvm_atom_table::{AtomTable, AtomTableError};
use dreamvm_error::Exception;
use dreamvm_term::{ReprOwned, ReprView, Term};

/// OTP `MAX_ATOM_CHARACTERS` -- 255 Unicode codepoints
/// (`erts/emulator/beam/atom.h`).
const ATOM_MAX_CHARS: usize = 255;

/// Outcome of parsing a charlist/binary argument into an atom name.
///
/// Separating the over-length case from a plain parse error lets the create-
/// path map it to `system_limit` (OTP `list_to_atom_1` / `binary_to_atom`
/// `must_exist=0`) while the exists-path collapses it into `badarg` (OTP
/// `list_to_existing_atom_1` / `must_exist=1`, which never reports
/// `system_limit`).
enum NameParse {
    /// A well-formed name within the 255-codepoint cap.
    Ok(String),
    /// The argument parsed but the decoded name exceeds the atom-length cap.
    TooLong,
    /// The argument was malformed (improper list, non-integer element,
    /// out-of-range codepoint, invalid UTF-8, or a bad encoding atom).
    BadArg,
}

// ---------------------------------------------------------------------------
// Argument parsing (shared by the create- and exists-variants)
// ---------------------------------------------------------------------------

/// Walk a charlist (proper list of Unicode codepoints) into a `String`.
///
/// Mirrors OTP `erts_unicode_list_to_buf` (used by both `list_to_atom_1` and
/// `list_to_existing_atom_1`): rejects improper lists, non-integer elements,
/// and codepoints outside the Unicode scalar range as `BadArg`; a name beyond
/// `MAX_ATOM_CHARACTERS` is `TooLong`. OTP checks nil and improper tails before
/// the cap, but checks the cap before decoding the head of the next cons.
fn parse_charlist(list: &Term) -> NameParse {
    let mut name = String::new();
    let mut char_count = 0;
    let mut cur = list.clone();
    loop {
        match cur.into_repr_owned() {
            ReprOwned::Nil => break,
            ReprOwned::Cons(head, tail) => {
                if char_count >= ATOM_MAX_CHARS {
                    return NameParse::TooLong;
                }
                let cp = match head.view() {
                    ReprView::Int(n) => n,
                    _ => return NameParse::BadArg,
                };
                let ch = match char::from_u32(cp as u32) {
                    Some(c) => c,
                    None => return NameParse::BadArg,
                };
                name.push(ch);
                char_count += 1;
                cur = tail;
            }
            _ => return NameParse::BadArg,
        }
    }
    NameParse::Ok(name)
}

/// Resolve the encoding atom of `binary_to_atom/2`.
///
/// `utf8` / `unicode` and `latin1` are the only valid encodings; anything else
/// is `badarg` (OTP `binary_to_atom` final `else` branch).
#[derive(Clone, Copy)]
enum Encoding {
    Utf8,
    Latin1,
}

fn parse_encoding(encoding: &Term) -> Option<Encoding> {
    match encoding.view() {
        ReprView::Atom(a) => match a.atom().as_str() {
            "utf8" | "unicode" => Some(Encoding::Utf8),
            "latin1" => Some(Encoding::Latin1),
            _ => None,
        },
        _ => None,
    }
}

/// Extract the byte payload of a `binary()` argument.
///
/// Returns `None` for a non-binary (or sub-byte bitstring) argument, which the
/// caller maps to `badarg` (OTP `erts_get_aligned_binary_bytes` returning
/// `NULL`).
fn binary_bytes(binary: &Term) -> Option<&[u8]> {
    binary.as_binary()
}

// ---------------------------------------------------------------------------
// Create-path: list_to_atom / binary_to_atom (OTP am_atom_put: insert-or-return)
// ---------------------------------------------------------------------------

/// Map an `AtomTable::intern` error to the BEAM exception OTP raises on the
/// create path: a full table is `system_limit` (OTP aborts; DREAM surfaces a
/// per-process `system_limit` -- see `AtomTableError::CapExceeded` docs), and
/// an over-length name is `system_limit` too (OTP `ATOM_MAX_CHARS_ERROR`).
fn intern_error_to_exception(err: AtomTableError) -> Exception {
    match err {
        AtomTableError::CapExceeded { .. }
        | AtomTableError::ProcessCapacityExceeded { .. }
        | AtomTableError::NameTooLong { .. } => Exception::system_limit_no_interner(),
    }
}

/// `erlang:list_to_atom/1` -- intern a charlist into the node atom table.
///
/// OTP `bif.c::list_to_atom_1`: parse-error -> `badarg`, over-length ->
/// `system_limit`, otherwise `erts_atom_put` (insert-or-return).
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub(crate) fn dispatch_list_to_atom(
    args: &[Term],
    atom_table: &AtomTable,
) -> Result<Term, Exception> {
    match parse_charlist(&args[0]) {
        NameParse::Ok(name) => atom_table
            .intern(&name)
            .map(Term::atom_indexed)
            .map_err(intern_error_to_exception),
        NameParse::TooLong => Err(Exception::system_limit_no_interner()),
        NameParse::BadArg => Err(Exception::badarg_no_interner()),
    }
}

/// `erlang:binary_to_atom/2` -- intern a binary (utf8 | latin1) into the node
/// atom table.
///
/// OTP `erl_unicode.c::binary_to_atom` (`must_exist=0`): non-binary or bad
/// encoding -> `badarg`, invalid UTF-8 -> `badarg`, over-length ->
/// `system_limit`, otherwise `erts_atom_put_index`.
pub(crate) fn dispatch_binary_to_atom_2(
    args: &[Term],
    atom_table: &AtomTable,
) -> Result<Term, Exception> {
    let bytes = match binary_bytes(&args[0]) {
        Some(b) => b,
        None => return Err(Exception::badarg_no_interner()),
    };
    let enc = match parse_encoding(&args[1]) {
        Some(e) => e,
        None => return Err(Exception::badarg_no_interner()),
    };
    match enc {
        Encoding::Utf8 => {
            let name = match std::str::from_utf8(bytes) {
                Ok(s) => s,
                Err(_) => return Err(Exception::badarg_no_interner()),
            };
            if name.chars().count() > ATOM_MAX_CHARS {
                return Err(Exception::system_limit_no_interner());
            }
            atom_table
                .intern(name)
                .map(Term::atom_indexed)
                .map_err(intern_error_to_exception)
        }
        Encoding::Latin1 => atom_table
            .intern_latin1(bytes)
            .map(Term::atom_indexed)
            .map_err(intern_error_to_exception),
    }
}

/// `erlang:binary_to_atom/1` -- defaults to `utf8` encoding.
pub(crate) fn dispatch_binary_to_atom_1(
    args: &[Term],
    atom_table: &AtomTable,
) -> Result<Term, Exception> {
    let bytes = match binary_bytes(&args[0]) {
        Some(b) => b,
        None => return Err(Exception::badarg_no_interner()),
    };
    let name = match std::str::from_utf8(bytes) {
        Ok(s) => s,
        Err(_) => return Err(Exception::badarg_no_interner()),
    };
    if name.chars().count() > ATOM_MAX_CHARS {
        return Err(Exception::system_limit_no_interner());
    }
    atom_table
        .intern(name)
        .map(Term::atom_indexed)
        .map_err(intern_error_to_exception)
}

// ---------------------------------------------------------------------------
// Exists-path: *_existing_atom (OTP erts_atom_get: present-or-badarg)
// ---------------------------------------------------------------------------

/// `erlang:list_to_existing_atom/1` -- resolve a charlist to an atom that
/// already exists in the node atom table, else `badarg`.
///
/// OTP `bif.c::list_to_existing_atom_1`: ANY parse failure (including
/// over-length, unlike the create path) -> `badarg`; otherwise `erts_atom_get`
/// -> present -> the atom, absent -> `badarg`.
pub(crate) fn dispatch_list_to_existing_atom(
    args: &[Term],
    atom_table: &AtomTable,
) -> Result<Term, Exception> {
    let name = match parse_charlist(&args[0]) {
        NameParse::Ok(name) => name,
        // OTP maps over-length to badarg on the exists-path (it never reaches
        // system_limit -- erts_atom_get simply cannot find an over-cap name).
        NameParse::TooLong | NameParse::BadArg => return Err(Exception::badarg_no_interner()),
    };
    atom_table
        .existing(&name)
        .map(Term::atom_indexed)
        .ok_or_else(Exception::badarg_no_interner)
}

/// `erlang:binary_to_existing_atom/2` -- resolve a binary (utf8 | latin1) to an
/// existing atom, else `badarg`.
///
/// OTP `erl_unicode.c::binary_to_atom` (`must_exist=1`): non-binary or bad
/// encoding -> `badarg`; otherwise `erts_atom_get` -> present -> the atom,
/// absent (or over-length, which can never be present) -> `badarg`.
pub(crate) fn dispatch_binary_to_existing_atom_2(
    args: &[Term],
    atom_table: &AtomTable,
) -> Result<Term, Exception> {
    let bytes = match binary_bytes(&args[0]) {
        Some(b) => b,
        None => return Err(Exception::badarg_no_interner()),
    };
    let enc = match parse_encoding(&args[1]) {
        Some(e) => e,
        None => return Err(Exception::badarg_no_interner()),
    };
    let found = match enc {
        // For the utf8 path the bytes must be valid UTF-8 to name any atom;
        // invalid UTF-8 could never have been interned (intern stores str), so
        // it is simply absent -> badarg. Decode first so an over-cap or
        // invalid sequence resolves to None, matching erts_atom_get's miss.
        Encoding::Utf8 => match std::str::from_utf8(bytes) {
            Ok(name) => atom_table.existing(name),
            Err(_) => None,
        },
        Encoding::Latin1 => atom_table.existing_latin1(bytes),
    };
    found
        .map(Term::atom_indexed)
        .ok_or_else(Exception::badarg_no_interner)
}

/// `erlang:binary_to_existing_atom/1` -- defaults to `utf8` encoding.
pub(crate) fn dispatch_binary_to_existing_atom_1(
    args: &[Term],
    atom_table: &AtomTable,
) -> Result<Term, Exception> {
    let bytes = match binary_bytes(&args[0]) {
        Some(b) => b,
        None => return Err(Exception::badarg_no_interner()),
    };
    let found = match std::str::from_utf8(bytes) {
        Ok(name) => atom_table.existing(name),
        Err(_) => None,
    };
    found
        .map(Term::atom_indexed)
        .ok_or_else(Exception::badarg_no_interner)
}

#[cfg(test)]
mod tests {
    //! Constructed-input invariant tests for the atom create/exists dispatch.
    //!
    //! These drive the dispatch functions directly against a real node
    //! `AtomTable` (NOT a mock) -- the exact subsystem the BIFs route through
    //! in production. A full `.beam` differential fixture is the broader
    //! oracle, but the `dreamvm::Vm` test harness builds the scheduler with a
    //! FRESH atom table that does not share the loader's literal-atom set, so a
    //! fixture run through it cannot exercise the "literal atom present in the
    //! same module" case faithfully. These unit tests pin the invariant that
    //! matters: `*_existing_atom` raises `badarg` for an absent atom and
    //! succeeds once the atom has been interned (insert-then-find ordering),
    //! across utf8 and latin1, with the OTP over-length error split
    //! (`system_limit` on create, `badarg` on exists).

    use dreamvm_atom_table::AtomTable;
    use dreamvm_term::{ReprView, Term};

    use super::*;

    /// Build a charlist `Term` from a `&str` (proper list of codepoints).
    fn charlist(s: &str) -> Term {
        let mut list = Term::nil();
        for ch in s.chars().rev() {
            list = Term::cons(Term::int(ch as i64), list);
        }
        list
    }

    fn bin(bytes: &[u8]) -> Term {
        Term::binary(bytes.to_vec())
    }

    fn enc(name: &str) -> Term {
        Term::atom(erly_symbols::Atom::from_utf8(name.as_bytes()).unwrap())
    }

    fn charlist_prefix(len: usize, mut tail: Term) -> Term {
        for _ in 0..len {
            tail = Term::cons(Term::int('a' as i64), tail);
        }
        tail
    }

    fn reason(exc: &Exception) -> Option<String> {
        match exc.value.view() {
            ReprView::Atom(a) => Some(a.atom().as_str().to_owned()),
            _ => None,
        }
    }

    fn atom_name(t: &Term) -> Option<String> {
        match t.view() {
            ReprView::Atom(a) => Some(a.atom().as_str().to_owned()),
            _ => None,
        }
    }

    // ---- list_to_existing_atom/1 ----

    #[test]
    fn list_to_existing_atom_absent_raises_badarg() {
        let table = AtomTable::default();
        let err =
            dispatch_list_to_existing_atom(&[charlist("never_seen_xyz")], &table).unwrap_err();
        assert_eq!(reason(&err).as_deref(), Some("badarg"));
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    #[test]
    fn list_to_existing_atom_succeeds_after_intern_ordering() {
        // (c) X = list_to_atom("freshly_minted_xyz"),
        //     list_to_existing_atom("freshly_minted_xyz") -> succeeds.
        let table = AtomTable::default();
        let minted = dispatch_list_to_atom(&[charlist("freshly_minted_xyz")], &table).unwrap();
        let found =
            dispatch_list_to_existing_atom(&[charlist("freshly_minted_xyz")], &table).unwrap();
        assert_eq!(minted, found, "exists-lookup must return the minted atom");
        assert_eq!(atom_name(&found).as_deref(), Some("freshly_minted_xyz"));
    }

    #[test]
    fn list_to_existing_atom_present_in_table_succeeds() {
        // (a)-analogue: an atom interned by any prior path (here, an explicit
        // intern standing in for a module literal) is found.
        let table = AtomTable::default();
        table.intern("already_here").unwrap();
        let found = dispatch_list_to_existing_atom(&[charlist("already_here")], &table).unwrap();
        assert_eq!(atom_name(&found).as_deref(), Some("already_here"));
    }

    #[test]
    fn list_to_existing_atom_over_255_is_badarg() {
        // (e) OTP `list_to_existing_atom_1` maps over-length to badarg (it
        // never reaches system_limit -- erts_atom_get simply cannot find it).
        let table = AtomTable::default();
        let err =
            dispatch_list_to_existing_atom(&[charlist(&"a".repeat(256))], &table).unwrap_err();
        assert_eq!(reason(&err).as_deref(), Some("badarg"));
    }

    #[test]
    fn list_to_existing_atom_does_not_mint() {
        // A failed existence check must not insert: a follow-up list_to_atom of
        // the same name is the FIRST writer (the table was empty before).
        let table = AtomTable::default();
        assert!(dispatch_list_to_existing_atom(&[charlist("ghost")], &table).is_err());
        assert_eq!(table.len(), 0, "exists-check must be read-only");
    }

    // list_to_atom/1 default create path.

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    #[test]
    fn list_to_atom_interns_and_is_findable() {
        let table = AtomTable::default();
        let a = dispatch_list_to_atom(&[charlist("minted")], &table).unwrap();
        assert_eq!(atom_name(&a).as_deref(), Some("minted"));
        assert!(
            table.existing("minted").is_some(),
            "list_to_atom must intern into the node table"
        );
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    #[test]
    fn list_to_atom_over_255_is_system_limit() {
        // OTP `list_to_atom_1`: over-length -> SYSTEM_LIMIT (i == -2).
        let table = AtomTable::default();
        let err = dispatch_list_to_atom(&[charlist(&"a".repeat(256))], &table).unwrap_err();
        assert_eq!(reason(&err).as_deref(), Some("system_limit"));
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    #[test]
    fn list_to_atom_accepts_255_multibyte_codepoints() {
        let table = AtomTable::default();
        let name = "\u{00e9}".repeat(ATOM_MAX_CHARS);

        let atom = dispatch_list_to_atom(&[charlist(&name)], &table).unwrap();

        assert_eq!(atom_name(&atom).as_deref(), Some(name.as_str()));
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    #[test]
    fn list_to_atom_vm_cap_is_a_process_system_limit() {
        let table = AtomTable::new(1);
        table.intern("already_full").unwrap();

        let err = dispatch_list_to_atom(&[charlist("one_too_many")], &table).unwrap_err();
        assert_eq!(reason(&err).as_deref(), Some("system_limit"));
        assert!(table.existing("one_too_many").is_none());
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    #[test]
    fn list_to_atom_bad_element_is_badarg() {
        let table = AtomTable::default();
        // A non-integer list element -> badarg.
        let bad = Term::cons(enc("not_an_int"), Term::nil());
        let err = dispatch_list_to_atom(&[bad], &table).unwrap_err();
        assert_eq!(reason(&err).as_deref(), Some("badarg"));
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    #[test]
    fn list_to_atom_checks_length_before_256th_element() {
        let table = AtomTable::default();
        let invalid_256th = Term::cons(enc("not_an_int"), Term::nil());
        let overlong = charlist_prefix(ATOM_MAX_CHARS, invalid_256th);

        let err = dispatch_list_to_atom(&[overlong], &table).unwrap_err();

        assert_eq!(reason(&err).as_deref(), Some("system_limit"));
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    #[test]
    fn list_to_atom_checks_improper_tail_before_length_limit() {
        let table = AtomTable::default();
        let improper = charlist_prefix(ATOM_MAX_CHARS, enc("not_a_list"));

        let err = dispatch_list_to_atom(&[improper], &table).unwrap_err();

        assert_eq!(reason(&err).as_deref(), Some("badarg"));
    }

    #[test]
    fn list_to_existing_atom_collapses_256th_element_limit_to_badarg() {
        let table = AtomTable::default();
        let invalid_256th = Term::cons(enc("not_an_int"), Term::nil());
        let overlong = charlist_prefix(ATOM_MAX_CHARS, invalid_256th);

        let err = dispatch_list_to_existing_atom(&[overlong], &table).unwrap_err();

        assert_eq!(reason(&err).as_deref(), Some("badarg"));
    }

    // ---- binary_to_existing_atom/{1,2} ----

    #[test]
    fn binary_to_existing_atom_utf8_absent_raises_badarg() {
        let table = AtomTable::default();
        let err = dispatch_binary_to_existing_atom_2(&[bin(b"absent_b"), enc("utf8")], &table)
            .unwrap_err();
        assert_eq!(reason(&err).as_deref(), Some("badarg"));
    }

    #[test]
    fn binary_to_existing_atom_utf8_present_succeeds() {
        let table = AtomTable::default();
        table.intern("present_b").unwrap();
        let found =
            dispatch_binary_to_existing_atom_2(&[bin(b"present_b"), enc("utf8")], &table).unwrap();
        assert_eq!(atom_name(&found).as_deref(), Some("present_b"));
        // arity-1 defaults to utf8 and finds the same atom.
        let found1 = dispatch_binary_to_existing_atom_1(&[bin(b"present_b")], &table).unwrap();
        assert_eq!(found, found1);
    }

    #[test]
    fn binary_to_existing_atom_latin1_finds_utf8_canonical() {
        // (d) latin1 path: intern the UTF-8-canonical atom, then look it up via
        // a latin1-encoded binary. 0xE9 = Latin-1 'e-acute' = U+00E9.
        let table = AtomTable::default();
        table.intern("\u{00e9}").unwrap();
        let found =
            dispatch_binary_to_existing_atom_2(&[bin(&[0xe9]), enc("latin1")], &table).unwrap();
        assert_eq!(atom_name(&found).as_deref(), Some("\u{00e9}"));
    }

    #[test]
    fn binary_to_existing_atom_latin1_absent_raises_badarg() {
        let table = AtomTable::default();
        let err =
            dispatch_binary_to_existing_atom_2(&[bin(&[0xe9]), enc("latin1")], &table).unwrap_err();
        assert_eq!(reason(&err).as_deref(), Some("badarg"));
    }

    #[test]
    fn binary_to_existing_atom_over_255_is_badarg() {
        // (e) exists-path over-length -> badarg (cannot be present).
        let table = AtomTable::default();
        let err = dispatch_binary_to_existing_atom_2(&[bin(&vec![b'a'; 256]), enc("utf8")], &table)
            .unwrap_err();
        assert_eq!(reason(&err).as_deref(), Some("badarg"));
    }

    #[test]
    fn binary_to_existing_atom_bad_encoding_raises_badarg() {
        let table = AtomTable::default();
        table.intern("x").unwrap();
        let err =
            dispatch_binary_to_existing_atom_2(&[bin(b"x"), enc("utf16")], &table).unwrap_err();
        assert_eq!(reason(&err).as_deref(), Some("badarg"));
    }

    // ---- binary_to_atom/{1,2} (create path) ----

    #[test]
    fn binary_to_atom_utf8_interns() {
        let table = AtomTable::default();
        let a = dispatch_binary_to_atom_2(&[bin(b"hello"), enc("utf8")], &table).unwrap();
        assert_eq!(atom_name(&a).as_deref(), Some("hello"));
        assert!(table.existing("hello").is_some());
    }

    #[test]
    fn binary_atom_input_borrows_term_storage() {
        let binary = bin(b"borrowed");
        let expected = binary.as_binary().unwrap();
        let actual = binary_bytes(&binary).unwrap();

        assert_eq!(actual.as_ptr(), expected.as_ptr());
    }

    #[test]
    fn binary_to_atom_invalid_utf8_is_badarg() {
        let table = AtomTable::default();
        let err = dispatch_binary_to_atom_2(&[bin(&[0xFF]), enc("utf8")], &table).unwrap_err();
        assert_eq!(reason(&err).as_deref(), Some("badarg"));
    }

    #[test]
    fn binary_to_atom_over_255_is_system_limit() {
        let table = AtomTable::default();
        let err =
            dispatch_binary_to_atom_2(&[bin(&vec![b'a'; 256]), enc("utf8")], &table).unwrap_err();
        assert_eq!(reason(&err).as_deref(), Some("system_limit"));
    }

    #[test]
    fn binary_to_atom_latin1_interns_canonical() {
        let table = AtomTable::default();
        let a = dispatch_binary_to_atom_2(&[bin(&[0xe9]), enc("latin1")], &table).unwrap();
        assert_eq!(atom_name(&a).as_deref(), Some("\u{00e9}"));
        // The UTF-8 existence predicate finds the canonical form.
        assert!(table.existing("\u{00e9}").is_some());
    }

    #[test]
    fn binary_to_atom_non_binary_is_badarg() {
        let table = AtomTable::default();
        let err = dispatch_binary_to_atom_1(&[Term::int(42)], &table).unwrap_err();
        assert_eq!(reason(&err).as_deref(), Some("badarg"));
    }
}
