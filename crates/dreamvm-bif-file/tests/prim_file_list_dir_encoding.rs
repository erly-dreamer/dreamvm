//! `prim_file:list_dir/1` + `list_dir_all/1` rendering of directory entries
//! whose bytes are not valid in the active filename encoding (`+fnl` / `+fnu` /
//! `+fna`), driven through the real `BIF_REGISTRY` surface.
//!
//! Ground truth is OTP 29.0.5, differentially probed over a directory holding a
//! name with a `0xFF` byte (invalid UTF-8). `list_dir/1` is process-aware so it
//! can emit the `+fnuw` logger event; these return-shape tests use its detached
//! adapter, while runtime coverage checks the event itself.
//!
//! ```text
//! +fnu  list_dir     -> {ok, ["valid_utf8_é"]}                  (bad name SKIPPED)
//! +fnu  list_dir_all -> {ok, [<<"bad_\xff_name">>, "valid..."]} (bad name RAW BINARY)
//! +fnl  list_dir     -> {ok, ["bad_\xff_name", "valid_utf8_..."]} (per-byte latin-1)
//! +fnl  list_dir_all -> same as +fnl list_dir
//! ```
//!
//! Under `+fnl` the valid-UTF-8 name `utf8_é` (bytes `0xC3 0xA9`) is rendered
//! per BYTE (`[195, 169]`), not collapsed to the single code point `233` -- the
//! ERTS `+fnl` `erts_bin_bytes_to_list` path.
//!
//! These direct BIF calls use the standalone fallback settings, so the encoding
//! lifecycle runs inside one serial test to keep ordering deterministic without
//! a mutex (mirrors `native_name_encoding.rs`). The test is Unix-only: it needs
//! a raw non-UTF-8 byte name, which only the Unix `OsStrExt` bytes path can
//! stage.

#![cfg(all(unix, not(feature = "term-heap-kernel-migration")))]

use std::os::unix::ffi::OsStrExt;

use dreamvm_bif_file::{
    BIF_REGISTRY, BifEntry, FilenameWarningMode, NativeNameEncoding, list_dir_detached,
    set_filename_warning_mode, set_native_name_encoding,
};
use dreamvm_error::NativeOutcome;
use dreamvm_term::{ReprView, Term};
use tempfile::TempDir;

fn lookup(module: &str, function: &str, arity: u32) -> &'static BifEntry {
    BIF_REGISTRY
        .iter()
        .find(|e| e.module == module && e.function == function && e.arity == arity)
        .unwrap_or_else(|| panic!("BIF {module}:{function}/{arity} not registered"))
}

fn expect_term(br: NativeOutcome) -> Term {
    match br {
        NativeOutcome::Return(t) => t,
        other => panic!("expected NativeOutcome::Return, got {other:?}"),
    }
}

/// One decoded directory entry: either a charlist (its raw integer code points)
/// or a raw `binary()` (its bytes).
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Entry {
    Chars(Vec<i64>),
    Bin(Vec<u8>),
}

/// Drive a `prim_file:<verb>/1` over `dir` and decode `{ok, List}` into a sorted
/// `Vec<Entry>`.
fn list_entries(verb: &str, dir: &TempDir) -> Vec<Entry> {
    let mut entries = list_entries_in_order(verb, dir);
    entries.sort();
    entries
}

/// Drive a directory BIF without hiding the filesystem enumeration order.
fn list_entries_in_order(verb: &str, dir: &TempDir) -> Vec<Entry> {
    let arg = Term::binary(dir.path().as_os_str().as_bytes().to_vec());
    let reply = if verb == "list_dir" {
        list_dir_detached(arg).expect("detached list_dir returns a value")
    } else {
        expect_term((lookup("prim_file", verb, 1).func)(&[arg]))
    };

    let ReprView::Tuple(outer) = reply.view() else {
        panic!("{verb}: expected a tuple, got {reply:?}");
    };
    assert_eq!(
        outer[0],
        Term::atom(erly_symbols::Atom::from_utf8(b"ok").unwrap())
    );

    let mut entries = Vec::new();
    let mut cur = &outer[1];
    while let ReprView::Cons(head, tail) = cur.view() {
        entries.push(match head.view() {
            ReprView::Binary(bytes) => Entry::Bin(bytes.to_vec()),
            ReprView::Cons(..) | ReprView::Nil => Entry::Chars(charlist_ints(head)),
            other => panic!("{verb}: entry is neither charlist nor binary: {other:?}"),
        });
        cur = tail;
    }
    entries
}

/// Collect the raw integer code points of a charlist `Term`.
fn charlist_ints(t: &Term) -> Vec<i64> {
    let mut out = Vec::new();
    let mut cur = t;
    loop {
        match cur.view() {
            ReprView::Nil => return out,
            ReprView::Cons(head, tail) => {
                let ReprView::Int(n) = head.view() else {
                    panic!("charlist element is not an integer: {head:?}");
                };
                out.push(n);
                cur = tail;
            }
            other => panic!("not a proper list: {other:?}"),
        }
    }
}

fn chars(s: &str) -> Entry {
    Entry::Chars(s.chars().map(|c| c as i64).collect())
}

/// Drive `prim_file:list_dir/1` over `dir` expecting the `+fnue` failure
/// `{error, {no_translation, RawName}}`; return `RawName`'s raw bytes.
fn list_dir_no_translation(dir: &TempDir) -> Vec<u8> {
    let arg = Term::binary(dir.path().as_os_str().as_bytes().to_vec());
    let reply = list_dir_detached(arg).expect("detached list_dir returns a value");

    let ReprView::Tuple(outer) = reply.view() else {
        panic!("list_dir: expected a 2-tuple, got {reply:?}");
    };
    assert_eq!(
        outer[0],
        Term::atom(erly_symbols::Atom::from_utf8(b"error").unwrap()),
        "+fnue list_dir must return an {{error, _}} tuple",
    );
    let ReprView::Tuple(inner) = outer[1].view() else {
        panic!(
            "+fnue list_dir: reason must be a 2-tuple, got {:?}",
            outer[1]
        );
    };
    assert_eq!(
        inner[0],
        Term::atom(erly_symbols::Atom::from_utf8(b"no_translation").unwrap()),
        "+fnue reason tag must be no_translation",
    );
    let ReprView::Binary(bytes) = inner[1].view() else {
        panic!("+fnue RawName must be a binary(), got {:?}", inner[1]);
    };
    bytes.to_vec()
}

/// Stage a directory with valid names and two names carrying invalid UTF-8.
fn staged_dir() -> TempDir {
    let dir = TempDir::new().unwrap();
    for raw in [
        b"ascii.txt".as_slice(),
        b"bad_a_\xff_name",
        b"utf8_\xc3\xa9",
        b"bad_b_\xfe_name",
    ] {
        let path = dir.path().join(std::ffi::OsStr::from_bytes(raw));
        std::fs::File::create(&path).unwrap_or_else(|e| panic!("staging {raw:?} failed: {e}"));
    }
    dir
}

#[test]
fn list_dir_honours_the_filename_encoding_for_undecodable_names() {
    let dir = staged_dir();

    // ---- +fnu (utf8): the common default -------------------------------
    set_native_name_encoding(Some(NativeNameEncoding::Utf8));

    // list_dir SKIPS the undecodable name; the valid names decode to code
    // points (`é` == U+00E9 == 233, a single element).
    assert_eq!(
        list_entries("list_dir", &dir),
        vec![chars("ascii.txt"), chars("utf8_é")],
        "+fnu list_dir must drop the 0xFF name and code-point-decode the rest",
    );

    // list_dir_all KEEPS the undecodable name as a raw binary.
    let expected_all = {
        let mut v = vec![
            Entry::Bin(b"bad_a_\xff_name".to_vec()),
            Entry::Bin(b"bad_b_\xfe_name".to_vec()),
            chars("ascii.txt"),
            chars("utf8_é"),
        ];
        v.sort();
        v
    };
    assert_eq!(
        list_entries("list_dir_all", &dir),
        expected_all,
        "+fnu list_dir_all must return the 0xFF name as a raw binary()",
    );

    // ---- +fnl (latin1): every byte is one code point -------------------
    set_native_name_encoding(Some(NativeNameEncoding::Latin1));

    // Both verbs return every name as a per-byte latin-1 charlist -- the bad
    // name included, and `utf8_é` rendered as its two bytes [195, 169], NOT
    // the single code point 233.
    let utf8_latin1 = Entry::Chars(b"utf8_\xc3\xa9".iter().map(|b| *b as i64).collect());
    let bad_a_latin1 = Entry::Chars(b"bad_a_\xff_name".iter().map(|b| *b as i64).collect());
    let bad_b_latin1 = Entry::Chars(b"bad_b_\xfe_name".iter().map(|b| *b as i64).collect());
    let expected_latin1 = {
        let mut v = vec![chars("ascii.txt"), utf8_latin1, bad_a_latin1, bad_b_latin1];
        v.sort();
        v
    };
    assert_eq!(
        list_entries("list_dir", &dir),
        expected_latin1,
        "+fnl list_dir must render every name per-byte (no binary, no code-point collapse)",
    );
    assert_eq!(
        list_entries("list_dir_all", &dir),
        expected_latin1,
        "+fnl list_dir_all matches list_dir (all per-byte charlists)",
    );

    // ---- warning mode (+fn{u}{w,i,e}) under utf8 -----------------------
    // The +fnue error path only fires where a name is undecodable, so it is a
    // utf8-encoding concern (latin-1 decodes every byte). Back to utf8.
    set_native_name_encoding(Some(NativeNameEncoding::Utf8));

    let invalids_in_visible_order: Vec<Vec<u8>> = list_entries_in_order("list_dir_all", &dir)
        .into_iter()
        .filter_map(|entry| match entry {
            Entry::Bin(raw) => Some(raw),
            Entry::Chars(_) => None,
        })
        .collect();
    assert_eq!(
        invalids_in_visible_order.len(),
        2,
        "the causal ordering probe needs two undecodable entries",
    );

    // +fnue reports the first invalid entry visited by list_dir_convert/3. The
    // efile list is reversed, so this is the last invalid name visible from
    // list_dir_all/1.
    set_filename_warning_mode(Some(FilenameWarningMode::Error));
    assert_eq!(
        list_dir_no_translation(&dir),
        invalids_in_visible_order
            .last()
            .expect("two invalid list_dir_all entries")
            .clone(),
        "+fnue must report the last visible invalid entry",
    );

    // +fnuw (warning) and +fnui (ignore) keep the default skip RETURN -- the bad
    // name is dropped, the valid names decode. Identical to the no-flag default
    // asserted above, proving w/i are unchanged by this work.
    for mode in [FilenameWarningMode::Warning, FilenameWarningMode::Ignore] {
        set_filename_warning_mode(Some(mode));
        assert_eq!(
            list_entries("list_dir", &dir),
            vec![chars("ascii.txt"), chars("utf8_é")],
            "+fn{mode:?} list_dir must skip the 0xFF name (default behaviour)",
        );
    }

    // Restore fallback defaults for any sibling test ordering.
    set_filename_warning_mode(None);
    set_native_name_encoding(None);
}
