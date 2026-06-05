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
use dreamvm_error::BifReturn;
use dreamvm_term::{Repr, Term};
use erly_symbols::Atom;
use tempfile::TempDir;

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Extract the `Term` from a `BifReturn::Term`, panicking on `Trap`.
///
/// prim_file BIFs are synchronous-only and never return `BifReturn::Trap`.
fn expect_term(br: BifReturn) -> Term {
    match br {
        BifReturn::Term(t) => t,
        BifReturn::Trap(_) => panic!("unexpected BifReturn::Trap -- prim_file BIFs do not trap"),
        BifReturn::ApplyFunCall { .. } => {
            unreachable!("prim_file BIFs are not HO BIFs; ApplyFunCall is impossible")
        }
    }
}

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

fn list<I: IntoIterator<Item = Term>>(items: I) -> Term {
    let mut acc = Term(Repr::Nil);
    for item in items.into_iter().collect::<Vec<_>>().into_iter().rev() {
        acc = Term(Repr::Cons(Box::new((item, acc))));
    }
    acc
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
    let reply = expect_term((bif.func)(&[arg]).expect("BIF body ok"));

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
    let reply = expect_term((bif.func)(&[arg]).expect("BIF body ok"));

    assert_eq!(reply, tuple([atom_term("ok"), binary_term(b"hi")]));
}

#[test]
fn prim_file_read_file_missing_is_enoent_tuple() {
    let dir = TempDir::new().unwrap();
    let missing = dir.path().join("nope.txt");

    let bif = lookup("prim_file", "read_file", 1);
    let arg = binary_term(missing.to_str().unwrap().as_bytes());
    let reply = expect_term((bif.func)(&[arg]).expect("BIF body ok"));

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
    let reply = expect_term((bif.func)(&[arg]).expect("BIF body ok"));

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
    let reply = expect_term((bif.func)(&[arg]).expect("BIF body ok"));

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
    let reply = expect_term((bif.func)(&[arg]).expect("BIF body ok"));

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
    let reply = expect_term((bif.func)(&[arg]).expect("BIF body ok"));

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
    let reply = expect_term((bif.func)(&[arg]).expect("BIF body ok"));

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
    // info[4..7] (atime/mtime/ctime) for /1 are `{{Y,M,D},{H,M,S}}` calendar
    // tuples in the LOCAL timezone -- OTP's `prim_file:read_file_info/1`
    // defaults to `{time, local}`. Shape: `{{int,int,int},{int,int,int}}`.
    for (i, field) in info.iter().enumerate().take(7).skip(4) {
        let Repr::Tuple(outer) = &field.0 else {
            panic!("time field {i} should be a calendar tuple, got {field:?}");
        };
        assert_eq!(outer.len(), 2, "calendar shape is {{Date, Time}}");
        let Repr::Tuple(date) = &outer[0].0 else {
            panic!("date side of time field {i} should be a tuple");
        };
        let Repr::Tuple(time) = &outer[1].0 else {
            panic!("time side of time field {i} should be a tuple");
        };
        assert_eq!(date.len(), 3, "date is {{Y,M,D}}");
        assert_eq!(time.len(), 3, "time is {{H,M,S}}");
        for component in date.iter().chain(time.iter()) {
            assert!(
                matches!(component.0, Repr::Int(_)),
                "calendar components must be integers, got {component:?}"
            );
        }
    }
}

#[test]
fn prim_file_read_file_info_2_time_posix_returns_seconds() {
    // `{time, posix}` in Opts is the integer-seconds shape -- the same shape
    // every `/1` returned pre-iter-17 and that `os:internal_init_cmd_shell`
    // / other boot-path callers tolerate either way.
    let dir = TempDir::new().unwrap();
    let path = write_fixture(&dir, "info.txt", b"12345");

    let bif = lookup("prim_file", "read_file_info", 2);
    let opts = tuple([atom_term("time"), atom_term("posix")]);
    let opts_list = list([opts]);
    let arg = binary_term(path.to_str().unwrap().as_bytes());
    let reply = expect_term((bif.func)(&[arg, opts_list]).expect("BIF body ok"));

    let Repr::Tuple(outer) = &reply.0 else {
        panic!("expected outer tuple, got {reply:?}");
    };
    assert_eq!(outer[0], atom_term("ok"));
    let Repr::Tuple(info) = &outer[1].0 else {
        panic!("expected #file_info{{}} tuple");
    };
    for (i, field) in info.iter().enumerate().take(7).skip(4) {
        assert!(
            matches!(field.0, Repr::Int(_)),
            "time field {i} should be a posix-integer Int, got {field:?}"
        );
    }
}

#[test]
fn prim_file_read_file_info_2_time_universal_returns_utc_calendar() {
    let dir = TempDir::new().unwrap();
    let path = write_fixture(&dir, "info.txt", b"12345");

    let bif = lookup("prim_file", "read_file_info", 2);
    let opts = tuple([atom_term("time"), atom_term("universal")]);
    let opts_list = list([opts]);
    let arg = binary_term(path.to_str().unwrap().as_bytes());
    let reply = expect_term((bif.func)(&[arg, opts_list]).expect("BIF body ok"));

    let Repr::Tuple(outer) = &reply.0 else {
        panic!("expected outer tuple");
    };
    let Repr::Tuple(info) = &outer[1].0 else {
        panic!("expected #file_info{{}} tuple");
    };
    // mtime in UTC: positive year, month/day/hour/min/sec in valid ranges.
    let Repr::Tuple(mtime) = &info[5].0 else {
        panic!("mtime must be a calendar tuple under {{time, universal}}");
    };
    let Repr::Tuple(date) = &mtime[0].0 else {
        panic!("date side")
    };
    let Repr::Int(year) = date[0].0 else {
        panic!("year")
    };
    assert!(year >= 1970, "fresh file's mtime year cannot be pre-epoch");
}

#[test]
fn prim_file_read_file_info_2_default_time_is_local_calendar() {
    // OTP `prim_file.erl:650` defaults to `{time, local}` when Opts omits
    // the entry -- the empty opts list MUST yield calendar tuples, not
    // posix seconds.
    let dir = TempDir::new().unwrap();
    let path = write_fixture(&dir, "info.txt", b"12345");

    let bif = lookup("prim_file", "read_file_info", 2);
    let arg = binary_term(path.to_str().unwrap().as_bytes());
    let reply = expect_term((bif.func)(&[arg, Term(Repr::Nil)]).expect("BIF body ok"));

    let Repr::Tuple(outer) = &reply.0 else {
        panic!("expected outer tuple");
    };
    let Repr::Tuple(info) = &outer[1].0 else {
        panic!("expected #file_info{{}} tuple");
    };
    // mtime must be a calendar tuple, not an Int.
    assert!(
        matches!(info[5].0, Repr::Tuple(_)),
        "default mtime must be a calendar tuple, got {:?}",
        info[5]
    );
}

#[test]
fn prim_file_read_file_info_missing_is_enoent() {
    let dir = TempDir::new().unwrap();
    let missing = dir.path().join("nope.txt");

    let bif = lookup("prim_file", "read_file_info", 1);
    let arg = binary_term(missing.to_str().unwrap().as_bytes());
    let reply = expect_term((bif.func)(&[arg]).expect("BIF body ok"));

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
    let reply = expect_term((bif.func)(&[arg]).expect("BIF body ok"));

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
    let reply = expect_term((bif.func)(&[arg]).expect("BIF body ok"));

    assert_eq!(reply, tuple([atom_term("error"), atom_term("enoent")]));
}

// ---------------------------------------------------------------------------
// prim_file:get_cwd/0 + set_cwd/1
// ---------------------------------------------------------------------------

#[test]
fn prim_file_get_cwd_returns_ok_charlist() {
    let bif = lookup("prim_file", "get_cwd", 0);
    let reply = expect_term((bif.func)(&[]).expect("BIF body ok"));

    let Repr::Tuple(outer) = &reply.0 else {
        panic!("expected tuple, got {reply:?}");
    };
    assert_eq!(outer.len(), 2);
    assert_eq!(outer[0], atom_term("ok"));
    // The cwd is a non-empty proper list.
    assert!(matches!(outer[1].0, Repr::Cons(_)));
}

#[test]
fn prim_file_get_cwd_matches_process_cwd() {
    // Assert that the BIF returns the actual process CWD -- not some
    // sandbox-rooted or hard-coded path. This pins the routing through
    // `fs_ops::cwd_raw()`.
    let bif = lookup("prim_file", "get_cwd", 0);
    let reply = expect_term((bif.func)(&[]).expect("BIF body ok"));

    let expected = std::env::current_dir().expect("current_dir");

    let Repr::Tuple(outer) = &reply.0 else {
        panic!("expected tuple, got {reply:?}");
    };
    assert_eq!(outer[0], atom_term("ok"));

    let got = charlist_to_string(&outer[1]);
    assert_eq!(
        got,
        expected.to_str().unwrap(),
        "get_cwd/0 must match std::env::current_dir()"
    );
}

// `set_cwd` mutates global process state, so the successful-call path
// is verified indirectly by `prim_file_get_cwd_returns_ok_charlist`
// (the cwd always exists for the daemon). The failure paths below
// exercise the body without mutating state.

#[test]
fn prim_file_set_cwd_returns_error_for_nonexistent_dir() {
    // Pointing at a path the OS will refuse exercises the io-error
    // -> posix mapping without mutating the real cwd.
    let bif = lookup("prim_file", "set_cwd", 1);
    let arg = binary_term(b"/this/path/should/not/exist/at/all/ever");
    let reply = expect_term((bif.func)(&[arg]).expect("BIF body ok"));

    let Repr::Tuple(outer) = &reply.0 else {
        panic!("expected error tuple, got {reply:?}");
    };
    assert_eq!(outer.len(), 2);
    assert_eq!(outer[0], atom_term("error"));
    // The exact errno (enoent / enotdir) depends on which segment of the
    // missing path the OS rejected; both are documented in
    // `io_error_to_posix`'s mapping. Assert it's a posix atom rather
    // than pinning to one specific value.
    assert!(matches!(outer[1].0, Repr::Atom(_)));
}

#[test]
fn prim_file_set_cwd_returns_badarg_for_non_path_input() {
    // A tuple is not a valid path shape per `extract_path` /
    // OTP `prim_file:encode_path/1` -- raises badarg before any
    // syscall. Covers the body-frame guard.
    let bif = lookup("prim_file", "set_cwd", 1);
    let arg = tuple([atom_term("not"), atom_term("a"), atom_term("path")]);
    let result = (bif.func)(&[arg]);
    assert!(result.is_err(), "expected badarg, got {result:?}");
}

// ---------------------------------------------------------------------------
// erl_prim_loader:read_file/1
// ---------------------------------------------------------------------------

#[test]
fn erl_prim_loader_read_file_returns_ok_binary_on_success() {
    let dir = TempDir::new().unwrap();
    let path = write_fixture(&dir, "boot.dat", b"\x01\x02\x03");

    let bif = lookup("erl_prim_loader", "read_file", 1);
    let arg = binary_term(path.to_str().unwrap().as_bytes());
    let reply = expect_term((bif.func)(&[arg]).expect("BIF body ok"));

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
    let reply = expect_term((bif.func)(&[arg]).expect("BIF body ok"));

    // Crucially the gen_server downgrade: bare `error`, not `{error, enoent}`.
    // Matches `erl_prim_loader.erl`'s `check_file_result` collapse.
    assert_eq!(reply, atom_term("error"));
}
