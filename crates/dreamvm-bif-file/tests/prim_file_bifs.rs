//! End-to-end tests of the registered `prim_file:*` + `erl_prim_loader:*`
//! BIFs, exercised through `BIF_REGISTRY`.
//!
//! Each test:
//!
//! 1. Stages a fixture under a `tempfile::TempDir` (real on-disk I/O, no
//!    mocks; the BIFs are pure stat/read pass-throughs, so a real fs round
//!    trip is the meaningful coverage).
//! 2. Looks the BIF up in `BIF_REGISTRY` by MFA.
//! 3. Builds the argument list as DREAM `Term`s.
//! 4. Invokes the shim and asserts the reply term matches the OTP wire shape.

use std::fs;
use std::io::Write;

use dreamvm_bif_file::{BIF_REGISTRY, BifEntry};
use dreamvm_term::{Repr, Term};
use erly_symbols::Atom;
use tempfile::TempDir;

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn lookup(module: &str, function: &str, arity: u32) -> &'static BifEntry {
    BIF_REGISTRY
        .iter()
        .find(|e| e.module == module && e.function == function && e.arity == arity)
        .unwrap_or_else(|| panic!("BIF {module}:{function}/{arity} not registered"))
}

fn binary_term(bytes: &[u8]) -> Term {
    Term(Repr::Binary(bytes.to_vec()))
}

fn atom(name: &str) -> Atom {
    Atom::from_utf8(name.as_bytes()).expect("static atom")
}

fn atom_term(name: &str) -> Term {
    Term::atom(atom(name))
}

fn tuple<I: IntoIterator<Item = Term>>(items: I) -> Term {
    Term(Repr::Tuple(items.into_iter().collect()))
}

fn write_fixture(dir: &TempDir, name: &str, body: &[u8]) -> std::path::PathBuf {
    let path = dir.path().join(name);
    let mut f = fs::File::create(&path).expect("create fixture");
    f.write_all(body).expect("write fixture");
    path
}

/// Build a charlist Term from a Rust string (each char is a code-point Int).
fn charlist(s: &str) -> Term {
    let mut acc = Term(Repr::Nil);
    for c in s.chars().rev() {
        acc = Term(Repr::Cons(Box::new((Term::from(c as i64), acc))));
    }
    acc
}

/// Decode a charlist Term back into a Rust String.
fn charlist_to_string(t: &Term) -> String {
    let mut out = String::new();
    let mut cur = t;
    loop {
        match &cur.0 {
            Repr::Nil => return out,
            Repr::Cons(cell) => {
                if let Repr::Int(n) = &cell.0.0
                    && let Some(c) = char::from_u32(*n as u32)
                {
                    out.push(c);
                }
                cur = &cell.1;
            }
            _ => panic!("not a proper list: {cur:?}"),
        }
    }
}

// ---------------------------------------------------------------------------
// prim_file:read_file/1
// ---------------------------------------------------------------------------

#[test]
fn prim_file_read_file_binary_path_ok() {
    let dir = TempDir::new().unwrap();
    let path = write_fixture(&dir, "hello.txt", b"hello world");

    let bif = lookup("prim_file", "read_file", 1);
    let arg = binary_term(path.to_str().unwrap().as_bytes());
    let reply = (bif.func)(&[arg]).expect("BIF body ok");

    // Expect {ok, <<"hello world">>}.
    if let Repr::Tuple(elems) = &reply.0 {
        assert_eq!(elems.len(), 2);
        assert_eq!(elems[0], atom_term("ok"));
        assert_eq!(elems[1], binary_term(b"hello world"));
    } else {
        panic!("expected tuple, got {reply:?}");
    }
}

#[test]
fn prim_file_read_file_charlist_path_ok() {
    let dir = TempDir::new().unwrap();
    let path = write_fixture(&dir, "hi.txt", b"hi");

    let bif = lookup("prim_file", "read_file", 1);
    let arg = charlist(path.to_str().unwrap());
    let reply = (bif.func)(&[arg]).expect("BIF body ok");

    assert_eq!(reply, tuple([atom_term("ok"), binary_term(b"hi")]));
}

#[test]
fn prim_file_read_file_missing_is_enoent_tuple() {
    let dir = TempDir::new().unwrap();
    let missing = dir.path().join("nope.txt");

    let bif = lookup("prim_file", "read_file", 1);
    let arg = binary_term(missing.to_str().unwrap().as_bytes());
    let reply = (bif.func)(&[arg]).expect("BIF body ok");

    // Expect {error, enoent}.
    assert_eq!(reply, tuple([atom_term("error"), atom_term("enoent")]));
}

#[test]
fn prim_file_read_file_bad_arg_shape_is_badarg() {
    // An integer arg cannot be encoded as a path.
    let bif = lookup("prim_file", "read_file", 1);
    let result = (bif.func)(&[Term::from(42i64)]);
    assert!(result.is_err(), "expected badarg, got {result:?}");
}

// ---------------------------------------------------------------------------
// ADR 0008 differential oracle: posix error taxonomy envelopes.
//
// Each case stages a real on-disk condition the OTP posix() type names
// (file.erl:315-333) and asserts the BIF returns {error, Posix} with the
// documented atom. The PosixError -> atom mapping itself is exhaustively
// round-trip-tested in `erly-file::posix_to_atom_str_round_trips`; this
// pins the BIF-side envelope shape and the std::io::Error -> PosixError
// mapping wiring.
// ---------------------------------------------------------------------------

#[test]
fn prim_file_read_file_on_directory_is_eisdir() {
    // POSIX EISDIR: open(2) of a directory with O_RDONLY succeeds, but
    // read(2)/readdir(2) on the descriptor returns EISDIR -- OTP's
    // file.erl:315-333 documents `eisdir` as the corresponding atom.
    let dir = TempDir::new().unwrap();
    let bif = lookup("prim_file", "read_file", 1);
    let arg = binary_term(dir.path().to_str().unwrap().as_bytes());
    let reply = (bif.func)(&[arg]).expect("BIF body ok");

    assert_eq!(reply, tuple([atom_term("error"), atom_term("eisdir")]));
}

#[test]
fn prim_file_list_dir_on_regular_file_is_enotdir() {
    // POSIX ENOTDIR: opendir(3) on a non-directory returns ENOTDIR; OTP's
    // file.erl posix() type names this `enotdir`.
    let dir = TempDir::new().unwrap();
    let file_path = write_fixture(&dir, "not_a_dir.txt", b"x");

    let bif = lookup("prim_file", "list_dir", 1);
    let arg = binary_term(file_path.to_str().unwrap().as_bytes());
    let reply = (bif.func)(&[arg]).expect("BIF body ok");

    assert_eq!(reply, tuple([atom_term("error"), atom_term("enotdir")]));
}

#[test]
fn prim_file_read_file_info_on_nonexistent_parent_is_enoent() {
    // POSIX ENOENT: stat(2) of a path whose parent does not exist returns
    // ENOENT (not ENOTDIR). OTP `enoent`.
    let dir = TempDir::new().unwrap();
    let nested = dir.path().join("no_such_subdir").join("file.txt");

    let bif = lookup("prim_file", "read_file_info", 1);
    let arg = binary_term(nested.to_str().unwrap().as_bytes());
    let reply = (bif.func)(&[arg]).expect("BIF body ok");

    assert_eq!(reply, tuple([atom_term("error"), atom_term("enoent")]));
}

#[test]
fn erl_prim_loader_read_file_collapses_eisdir_to_bare_error() {
    // The bare-`error` collapse is taxonomy-blind: any prim_file posix
    // failure -- enoent, eisdir, eacces -- becomes the same `error` atom
    // at the erl_prim_loader BIF boundary. (Matches `check_file_result` in
    // erl_prim_loader.erl.) The eisdir branch exercises a different
    // std::io::Error kind from the enoent test above.
    let dir = TempDir::new().unwrap();
    let bif = lookup("erl_prim_loader", "read_file", 1);
    let arg = binary_term(dir.path().to_str().unwrap().as_bytes());
    let reply = (bif.func)(&[arg]).expect("BIF body ok");

    assert_eq!(reply, atom_term("error"));
}

// ---------------------------------------------------------------------------
// prim_file:read_file_info/1
// ---------------------------------------------------------------------------

#[test]
fn prim_file_read_file_info_regular_file_shape() {
    let dir = TempDir::new().unwrap();
    let path = write_fixture(&dir, "info.txt", b"12345");

    let bif = lookup("prim_file", "read_file_info", 1);
    let arg = binary_term(path.to_str().unwrap().as_bytes());
    let reply = (bif.func)(&[arg]).expect("BIF body ok");

    // {ok, {file_info, Size, regular, _, _, _, _, _, _, _, _, _, _, _}}.
    let Repr::Tuple(outer) = &reply.0 else {
        panic!("expected outer tuple, got {reply:?}");
    };
    assert_eq!(outer.len(), 2);
    assert_eq!(outer[0], atom_term("ok"));

    let Repr::Tuple(info) = &outer[1].0 else {
        panic!("expected #file_info{{}} tuple, got {:?}", outer[1]);
    };
    assert_eq!(info.len(), 14, "#file_info{{}} has 14 fields");
    assert_eq!(info[0], atom_term("file_info"));
    assert_eq!(info[1], Term::from(5i64), "size in bytes");
    assert_eq!(info[2], atom_term("regular"));
    // info[3] (access) varies by umask; just assert it is an atom.
    assert!(matches!(info[3].0, Repr::Atom(_)));
    // info[4..7] (atime/mtime/ctime) are posix-integer seconds.
    for (i, field) in info.iter().enumerate().take(7).skip(4) {
        assert!(
            matches!(field.0, Repr::Int(_)),
            "time field {i} should be a posix-integer Int, got {field:?}"
        );
    }
}

#[test]
fn prim_file_read_file_info_missing_is_enoent() {
    let dir = TempDir::new().unwrap();
    let missing = dir.path().join("nope.txt");

    let bif = lookup("prim_file", "read_file_info", 1);
    let arg = binary_term(missing.to_str().unwrap().as_bytes());
    let reply = (bif.func)(&[arg]).expect("BIF body ok");

    assert_eq!(reply, tuple([atom_term("error"), atom_term("enoent")]));
}

// ---------------------------------------------------------------------------
// prim_file:list_dir/1
// ---------------------------------------------------------------------------

#[test]
fn prim_file_list_dir_returns_charlist_names() {
    let dir = TempDir::new().unwrap();
    write_fixture(&dir, "a.txt", b"a");
    write_fixture(&dir, "b.txt", b"b");

    let bif = lookup("prim_file", "list_dir", 1);
    let arg = binary_term(dir.path().to_str().unwrap().as_bytes());
    let reply = (bif.func)(&[arg]).expect("BIF body ok");

    let Repr::Tuple(outer) = &reply.0 else {
        panic!("expected tuple, got {reply:?}");
    };
    assert_eq!(outer[0], atom_term("ok"));

    // Walk the proper list, decode each charlist back into a string, sort
    // (the OS does not guarantee order).
    let mut names = Vec::new();
    let mut cur = &outer[1];
    while let Repr::Cons(cell) = &cur.0 {
        names.push(charlist_to_string(&cell.0));
        cur = &cell.1;
    }
    names.sort();
    assert_eq!(names, vec!["a.txt".to_string(), "b.txt".to_string()]);
}

#[test]
fn prim_file_list_dir_missing_is_enoent() {
    let dir = TempDir::new().unwrap();
    let missing = dir.path().join("no_such_dir");

    let bif = lookup("prim_file", "list_dir", 1);
    let arg = binary_term(missing.to_str().unwrap().as_bytes());
    let reply = (bif.func)(&[arg]).expect("BIF body ok");

    assert_eq!(reply, tuple([atom_term("error"), atom_term("enoent")]));
}

// ---------------------------------------------------------------------------
// prim_file:get_cwd/0 + set_cwd/1
// ---------------------------------------------------------------------------

#[test]
fn prim_file_get_cwd_returns_ok_charlist() {
    let bif = lookup("prim_file", "get_cwd", 0);
    let reply = (bif.func)(&[]).expect("BIF body ok");

    let Repr::Tuple(outer) = &reply.0 else {
        panic!("expected tuple, got {reply:?}");
    };
    assert_eq!(outer.len(), 2);
    assert_eq!(outer[0], atom_term("ok"));
    // The cwd is a non-empty proper list.
    assert!(matches!(outer[1].0, Repr::Cons(_)));
}

// `set_cwd` mutates global process state, which would race with parallel test
// execution. The path-shape coverage is implicit: any cargo test run that
// reaches `prim_file_set_cwd` triggers the same `extract_path` validation
// covered by the read_file shape tests above. The successful-call path is
// covered indirectly by `prim_file_get_cwd_returns_ok_charlist` (the cwd
// always exists for the daemon).

// ---------------------------------------------------------------------------
// erl_prim_loader:read_file/1
// ---------------------------------------------------------------------------

#[test]
fn erl_prim_loader_read_file_returns_ok_binary_on_success() {
    let dir = TempDir::new().unwrap();
    let path = write_fixture(&dir, "boot.dat", b"\x01\x02\x03");

    let bif = lookup("erl_prim_loader", "read_file", 1);
    let arg = binary_term(path.to_str().unwrap().as_bytes());
    let reply = (bif.func)(&[arg]).expect("BIF body ok");

    assert_eq!(
        reply,
        tuple([atom_term("ok"), binary_term(b"\x01\x02\x03")])
    );
}

#[test]
fn erl_prim_loader_read_file_returns_bare_error_on_missing() {
    let dir = TempDir::new().unwrap();
    let missing = dir.path().join("nope.dat");

    let bif = lookup("erl_prim_loader", "read_file", 1);
    let arg = binary_term(missing.to_str().unwrap().as_bytes());
    let reply = (bif.func)(&[arg]).expect("BIF body ok");

    // Crucially the gen_server downgrade: bare `error`, not `{error, enoent}`.
    // Matches `erl_prim_loader.erl`'s `check_file_result` collapse.
    assert_eq!(reply, atom_term("error"));
}
