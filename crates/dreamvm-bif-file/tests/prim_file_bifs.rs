//! End-to-end tests of the registered `prim_file:*` + `erl_prim_loader:*`
//! BIFs, exercised through the public `BIF_REGISTRY` and the distinct local
//! NIF registry where the loaded OTP module owns a private stub.
//!
//! Each test:
//!
//! 1. Stages a fixture under a `tempfile::TempDir` (real on-disk I/O, no
//!    mocks; the BIFs are pure stat/read pass-throughs, so a real fs round
//!    trip is the meaningful coverage).
//! 2. Looks the BIF up in `BIF_REGISTRY` by MFA.
//! 3. Builds the argument list as DREAM `Term`s.
//! 4. Invokes the shim and asserts the reply term matches the OTP wire shape.

#![cfg(not(feature = "term-heap-kernel-migration"))]

use std::fs;
use std::io::Write;

#[cfg(unix)]
use dreamvm_bif_file::PRIVATE_NIF_REGISTRY;
use dreamvm_bif_file::{BIF_REGISTRY, BifEntry, list_dir_detached};
use dreamvm_error::NativeOutcome;
use dreamvm_term::{ReprView, Term};
use erly_symbols::Atom;
use tempfile::TempDir;

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Extract the `Term` from a direct, off-slot BIF call, panicking on `Trap`.
///
/// Dirty-I/O BIFs deliberately stay synchronous outside a scheduler slot, so
/// this detached adapter suite receives `NativeOutcome::Return` from both the
/// inline and trapping production paths.
fn expect_term(br: NativeOutcome) -> Term {
    match br {
        NativeOutcome::Return(t) => t,
        NativeOutcome::Except(exc) => panic!("unexpected NativeOutcome::Except: {exc:?}"),
        NativeOutcome::Trap(_) => {
            panic!("unexpected trap from a direct off-slot prim_file call")
        }
        NativeOutcome::Yielding(_) => {
            panic!("unexpected NativeOutcome::Yielding -- prim_file BIFs do not yield")
        }
        NativeOutcome::AwaitMailbox(_) => {
            unreachable!("prim_file BIFs do not await; AwaitMailbox is impossible")
        }
        NativeOutcome::ApplyFunCall { .. } => {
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

#[cfg(unix)]
fn lookup_private_nif(module: &str, function: &str, arity: u32) -> &'static BifEntry {
    PRIVATE_NIF_REGISTRY
        .iter()
        .find(|e| e.module == module && e.function == function && e.arity == arity)
        .unwrap_or_else(|| panic!("private NIF {module}:{function}/{arity} not registered"))
}

fn call_list_dir(arg: Term) -> Term {
    list_dir_detached(arg).expect("detached list_dir returns a value")
}

fn binary_term(bytes: &[u8]) -> Term {
    Term::binary(bytes.to_vec())
}

fn atom(name: &str) -> Atom {
    Atom::from_utf8(name.as_bytes()).expect("static atom")
}

fn atom_term(name: &str) -> Term {
    Term::atom(atom(name))
}

fn tuple<I: IntoIterator<Item = Term>>(items: I) -> Term {
    Term::tuple(items.into_iter().collect())
}

fn list<I: IntoIterator<Item = Term>>(items: I) -> Term {
    let mut acc = Term::nil();
    for item in items.into_iter().collect::<Vec<_>>().into_iter().rev() {
        acc = Term::cons(item, acc);
    }
    acc
}

fn call_public_write_file(filename: Term, bytes: Term, modes: Option<Term>) -> Term {
    let mut args = vec![filename, bytes];
    if let Some(modes) = modes {
        args.push(modes);
    }
    expect_term((lookup("file", "write_file", args.len() as u32).func)(
        &args,
    ))
}

fn write_fixture(dir: &TempDir, name: &str, body: &[u8]) -> std::path::PathBuf {
    let path = dir.path().join(name);
    let mut f = fs::File::create(&path).expect("create fixture");
    f.write_all(body).expect("write fixture");
    path
}

fn open_read_handle(path: &std::path::Path) -> Term {
    let reply = expect_term((lookup("prim_file", "open", 2).func)(&[
        binary_term(path.to_str().expect("temporary path is UTF-8").as_bytes()),
        list([atom_term("read"), atom_term("binary")]),
    ]));
    let ReprView::Tuple(outer) = reply.view() else {
        panic!("expected open to return a tuple, got {reply:?}");
    };
    assert_eq!(outer[0], atom_term("ok"), "open failed: {reply:?}");
    outer[1].clone()
}

fn file_info_record(
    atime: Term,
    mtime: Term,
    ctime: Term,
    mode: Term,
    uid: Term,
    gid: Term,
) -> Term {
    tuple([
        atom_term("file_info"),
        Term::from(0i64),
        atom_term("regular"),
        atom_term("read_write"),
        atime,
        mtime,
        ctime,
        mode,
        Term::from(1i64),
        Term::from(0i64),
        Term::from(0i64),
        Term::from(0i64),
        uid,
        gid,
    ])
}

/// Build a charlist Term from a Rust string (each char is a code-point Int).
fn charlist(s: &str) -> Term {
    let mut acc = Term::nil();
    for c in s.chars().rev() {
        acc = Term::cons(Term::from(c as i64), acc);
    }
    acc
}

/// Decode a charlist Term back into a Rust String.
fn charlist_to_string(t: &Term) -> String {
    let mut out = String::new();
    let mut cur = t;
    loop {
        match cur.view() {
            ReprView::Nil => return out,
            ReprView::Cons(cell_h, cell_t) => {
                if let ReprView::Int(n) = cell_h.view()
                    && let Some(c) = char::from_u32(n as u32)
                {
                    out.push(c);
                }
                cur = cell_t;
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
    let reply = expect_term((bif.func)(&[arg]));

    // Expect {ok, <<"hello world">>}.
    if let ReprView::Tuple(elems) = reply.view() {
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
    let reply = expect_term((bif.func)(&[arg]));

    assert_eq!(reply, tuple([atom_term("ok"), binary_term(b"hi")]));
}

#[test]
fn prim_file_read_file_missing_is_enoent_tuple() {
    let dir = TempDir::new().unwrap();
    let missing = dir.path().join("nope.txt");

    let bif = lookup("prim_file", "read_file", 1);
    let arg = binary_term(missing.to_str().unwrap().as_bytes());
    let reply = expect_term((bif.func)(&[arg]));

    // Expect {error, enoent}.
    assert_eq!(reply, tuple([atom_term("error"), atom_term("enoent")]));
}

#[test]
fn prim_file_read_file_bad_arg_shape_is_badarg_tuple() {
    // An integer arg cannot be encoded as a path. OTP `prim_file:read_file/1`
    // wraps `encode_path/1` in `try ... catch error:badarg -> {error, badarg}`
    // (`erts/preloaded/src/prim_file.erl:564-570`), so a non-path argument
    // returns the tuple `{error, badarg}` -- it does NOT raise.
    let bif = lookup("prim_file", "read_file", 1);
    let reply = expect_term((bif.func)(&[Term::from(42i64)]));
    assert_eq!(reply, tuple([atom_term("error"), atom_term("badarg")]));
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
    let reply = expect_term((bif.func)(&[arg]));

    assert_eq!(reply, tuple([atom_term("error"), atom_term("eisdir")]));
}

#[test]
fn prim_file_list_dir_on_regular_file_is_enotdir() {
    // POSIX ENOTDIR: opendir(3) on a non-directory returns ENOTDIR; OTP's
    // file.erl posix() type names this `enotdir`.
    let dir = TempDir::new().unwrap();
    let file_path = write_fixture(&dir, "not_a_dir.txt", b"x");

    let arg = binary_term(file_path.to_str().unwrap().as_bytes());
    let reply = call_list_dir(arg);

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
    let reply = expect_term((bif.func)(&[arg]));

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
    let reply = expect_term((bif.func)(&[arg]));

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
    let reply = expect_term((bif.func)(&[arg]));

    // {ok, {file_info, Size, regular, _, _, _, _, _, _, _, _, _, _, _}}.
    let ReprView::Tuple(outer) = reply.view() else {
        panic!("expected outer tuple, got {reply:?}");
    };
    assert_eq!(outer.len(), 2);
    assert_eq!(outer[0], atom_term("ok"));

    let ReprView::Tuple(info) = outer[1].view() else {
        panic!("expected #file_info{{}} tuple, got {:?}", outer[1]);
    };
    assert_eq!(info.len(), 14, "#file_info{{}} has 14 fields");
    assert_eq!(info[0], atom_term("file_info"));
    assert_eq!(info[1], Term::from(5i64), "size in bytes");
    assert_eq!(info[2], atom_term("regular"));
    // info[3] (access) varies by umask; just assert it is an atom.
    assert!(matches!(info[3].view(), ReprView::Atom(_)));
    // info[4..7] (atime/mtime/ctime) for /1 are `{{Y,M,D},{H,M,S}}` calendar
    // tuples in the LOCAL timezone -- OTP's `prim_file:read_file_info/1`
    // defaults to `{time, local}`. Shape: `{{int,int,int},{int,int,int}}`.
    for (i, field) in info.iter().enumerate().take(7).skip(4) {
        let ReprView::Tuple(outer) = field.view() else {
            panic!("time field {i} should be a calendar tuple, got {field:?}");
        };
        assert_eq!(outer.len(), 2, "calendar shape is {{Date, Time}}");
        let ReprView::Tuple(date) = outer[0].view() else {
            panic!("date side of time field {i} should be a tuple");
        };
        let ReprView::Tuple(time) = outer[1].view() else {
            panic!("time side of time field {i} should be a tuple");
        };
        assert_eq!(date.len(), 3, "date is {{Y,M,D}}");
        assert_eq!(time.len(), 3, "time is {{H,M,S}}");
        for component in date.iter().chain(time.iter()) {
            assert!(
                matches!(component.view(), ReprView::Int(_)),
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
    let reply = expect_term((bif.func)(&[arg, opts_list]));

    let ReprView::Tuple(outer) = reply.view() else {
        panic!("expected outer tuple, got {reply:?}");
    };
    assert_eq!(outer[0], atom_term("ok"));
    let ReprView::Tuple(info) = outer[1].view() else {
        panic!("expected #file_info{{}} tuple");
    };
    for (i, field) in info.iter().enumerate().take(7).skip(4) {
        assert!(
            matches!(field.view(), ReprView::Int(_)),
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
    let reply = expect_term((bif.func)(&[arg, opts_list]));

    let ReprView::Tuple(outer) = reply.view() else {
        panic!("expected outer tuple");
    };
    let ReprView::Tuple(info) = outer[1].view() else {
        panic!("expected #file_info{{}} tuple");
    };
    // mtime in UTC: positive year, month/day/hour/min/sec in valid ranges.
    let ReprView::Tuple(mtime) = info[5].view() else {
        panic!("mtime must be a calendar tuple under {{time, universal}}");
    };
    let ReprView::Tuple(date) = mtime[0].view() else {
        panic!("date side")
    };
    let ReprView::Int(year) = date[0].view() else {
        panic!("year")
    };
    assert!(year >= 1970, "fresh file's mtime year cannot be pre-epoch");
}

#[test]
fn prim_file_read_file_info_2_non_list_opts_is_function_clause() {
    // OTP `read_file_info/2` evaluates `proplist_get_value(time, Opts, local)`
    // as a call argument before the body's `try`/`catch`. `proplist_get_value/3`
    // (`erts/preloaded/src/prim_file.erl:885-892`) is defined only over `[]` and
    // cons cells, so a non-list `Opts` (here the bare atom `notalist`) matches
    // no clause and raises `function_clause` -- NOT `{error, badarg}`. The path
    // is valid, so the failure can only come from the Opts argument.
    let dir = TempDir::new().unwrap();
    let path = write_fixture(&dir, "fc.txt", b"x");

    let bif = lookup("prim_file", "read_file_info", 2);
    let arg = binary_term(path.to_str().unwrap().as_bytes());
    let exc = (bif.func)(&[arg, atom_term("notalist")])
        .into_sync_result()
        .expect_err("non-list Opts must raise, not return a tuple");
    assert_eq!(
        exc.value,
        atom_term("function_clause"),
        "non-list Opts must raise error:function_clause"
    );
}

#[test]
fn prim_file_read_link_info_2_non_list_opts_is_function_clause() {
    // Same proplist_get_value/3 contract as read_file_info/2
    // (`erts/preloaded/src/prim_file.erl:654-655`).
    let dir = TempDir::new().unwrap();
    let path = write_fixture(&dir, "fc_link.txt", b"x");

    let bif = lookup("prim_file", "read_link_info", 2);
    let arg = binary_term(path.to_str().unwrap().as_bytes());
    let exc = (bif.func)(&[arg, atom_term("foo")])
        .into_sync_result()
        .expect_err("non-list Opts must raise, not return a tuple");
    assert_eq!(exc.value, atom_term("function_clause"));
}

#[test]
fn prim_file_read_file_info_2_unknown_proper_list_opts_defaults_local() {
    // A proper list whose entries do not match `{time, _}` falls through to the
    // `local` default in proplist_get_value/3 -- it must NOT raise.
    let dir = TempDir::new().unwrap();
    let path = write_fixture(&dir, "deflt.txt", b"x");

    let bif = lookup("prim_file", "read_file_info", 2);
    let arg = binary_term(path.to_str().unwrap().as_bytes());
    let opts = list([
        atom_term("raw"),
        tuple([atom_term("other"), atom_term("v")]),
    ]);
    let reply = expect_term((bif.func)(&[arg, opts]));
    let ReprView::Tuple(outer) = reply.view() else {
        panic!("expected outer tuple");
    };
    assert_eq!(outer[0], atom_term("ok"), "valid file + proper Opts -> ok");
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
    let reply = expect_term((bif.func)(&[arg, Term::nil()]));

    let ReprView::Tuple(outer) = reply.view() else {
        panic!("expected outer tuple");
    };
    let ReprView::Tuple(info) = outer[1].view() else {
        panic!("expected #file_info{{}} tuple");
    };
    // mtime must be a calendar tuple, not an Int.
    assert!(
        matches!(info[5].view(), ReprView::Tuple(_)),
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
    let reply = expect_term((bif.func)(&[arg]));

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

    let arg = binary_term(dir.path().to_str().unwrap().as_bytes());
    let reply = call_list_dir(arg);

    let ReprView::Tuple(outer) = reply.view() else {
        panic!("expected tuple, got {reply:?}");
    };
    assert_eq!(outer[0], atom_term("ok"));

    // Walk the proper list, decode each charlist back into a string, sort
    // (the OS does not guarantee order).
    let mut names = Vec::new();
    let mut cur = &outer[1];
    while let ReprView::Cons(cell_h, cell_t) = cur.view() {
        names.push(charlist_to_string(cell_h));
        cur = cell_t;
    }
    names.sort();
    assert_eq!(names, vec!["a.txt".to_string(), "b.txt".to_string()]);
}

#[test]
fn prim_file_list_dir_missing_is_enoent() {
    let dir = TempDir::new().unwrap();
    let missing = dir.path().join("no_such_dir");

    let arg = binary_term(missing.to_str().unwrap().as_bytes());
    let reply = call_list_dir(arg);

    assert_eq!(reply, tuple([atom_term("error"), atom_term("enoent")]));
}

// ---------------------------------------------------------------------------
// prim_file:list_dir_all/1
//
// OTP `prim_file.erl:610` `list_dir_all/1` -> `list_dir_1(Name, false)`
// (SkipInvalid=false). On the supported UTF-8 target it returns the same
// `{ok, [Charlist]}` shape as `list_dir/1` -- probed against OTP 29.0.5:
//   prim_file:list_dir("/tmp/d") =:= prim_file:list_dir_all("/tmp/d") -> true
// for UTF-8-named entries.
// ---------------------------------------------------------------------------

#[test]
fn prim_file_list_dir_all_returns_charlist_names() {
    let dir = TempDir::new().unwrap();
    write_fixture(&dir, "a.txt", b"a");
    write_fixture(&dir, "b.txt", b"b");

    let bif = lookup("prim_file", "list_dir_all", 1);
    let arg = binary_term(dir.path().to_str().unwrap().as_bytes());
    let reply = expect_term((bif.func)(&[arg]));

    let ReprView::Tuple(outer) = reply.view() else {
        panic!("expected tuple, got {reply:?}");
    };
    assert_eq!(outer[0], atom_term("ok"));

    let mut names = Vec::new();
    let mut cur = &outer[1];
    while let ReprView::Cons(cell_h, cell_t) = cur.view() {
        names.push(charlist_to_string(cell_h));
        cur = cell_t;
    }
    names.sort();
    assert_eq!(names, vec!["a.txt".to_string(), "b.txt".to_string()]);
}

#[test]
fn prim_file_list_dir_all_matches_list_dir_on_utf8_names() {
    // OTP differential: on UTF-8-named entries list_dir/1 and list_dir_all/1
    // are byte-identical (only undecodable names differ -- skip vs raw-binary).
    let dir = TempDir::new().unwrap();
    write_fixture(&dir, "one.txt", b"1");
    write_fixture(&dir, "two.txt", b"2");
    let arg = binary_term(dir.path().to_str().unwrap().as_bytes());

    let ld = call_list_dir(arg.clone());
    let lda = expect_term((lookup("prim_file", "list_dir_all", 1).func)(&[arg]));

    let sorted_names = |t: &Term| {
        let ReprView::Tuple(outer) = t.view() else {
            panic!("expected tuple");
        };
        let mut names = Vec::new();
        let mut cur = &outer[1];
        while let ReprView::Cons(h, tl) = cur.view() {
            names.push(charlist_to_string(h));
            cur = tl;
        }
        names.sort();
        names
    };
    assert_eq!(sorted_names(&ld), sorted_names(&lda));
}

#[test]
fn prim_file_list_dir_all_missing_is_enoent() {
    let dir = TempDir::new().unwrap();
    let missing = dir.path().join("no_such_dir");

    let bif = lookup("prim_file", "list_dir_all", 1);
    let arg = binary_term(missing.to_str().unwrap().as_bytes());
    let reply = expect_term((bif.func)(&[arg]));

    assert_eq!(reply, tuple([atom_term("error"), atom_term("enoent")]));
}

#[test]
fn prim_file_list_dir_all_on_regular_file_is_enotdir() {
    // Same ENOTDIR envelope as list_dir/1 on a non-directory.
    let dir = TempDir::new().unwrap();
    let file_path = write_fixture(&dir, "not_a_dir.txt", b"x");

    let bif = lookup("prim_file", "list_dir_all", 1);
    let arg = binary_term(file_path.to_str().unwrap().as_bytes());
    let reply = expect_term((bif.func)(&[arg]));

    assert_eq!(reply, tuple([atom_term("error"), atom_term("enotdir")]));
}

#[test]
fn prim_file_list_dir_all_non_path_arg_is_badarg() {
    // encode_path wrapper: a non-path arg yields {error, badarg}, never a raise.
    let bif = lookup("prim_file", "list_dir_all", 1);
    let reply = expect_term((bif.func)(&[Term::from(42i64)]));
    assert_eq!(reply, tuple([atom_term("error"), atom_term("badarg")]));
}

// ---------------------------------------------------------------------------
// prim_file:get_cwd/0 + get_device_cwd_nif/1 + set_cwd/1
// ---------------------------------------------------------------------------

#[test]
fn prim_file_get_cwd_returns_ok_charlist() {
    let bif = lookup("prim_file", "get_cwd", 0);
    let reply = expect_term((bif.func)(&[]));

    let ReprView::Tuple(outer) = reply.view() else {
        panic!("expected tuple, got {reply:?}");
    };
    assert_eq!(outer.len(), 2);
    assert_eq!(outer[0], atom_term("ok"));
    // The cwd is a non-empty proper list.
    assert!(matches!(outer[1].view(), ReprView::Cons(_, _)));
}

#[test]
fn prim_file_get_cwd_matches_process_cwd() {
    // Assert that the BIF returns the actual process CWD -- not some
    // sandbox-rooted or hard-coded path. This pins the routing through
    // `fs_ops::cwd_raw()`.
    let bif = lookup("prim_file", "get_cwd", 0);
    let reply = expect_term((bif.func)(&[]));

    let expected = std::env::current_dir().expect("current_dir");

    let ReprView::Tuple(outer) = reply.view() else {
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

#[cfg(unix)]
#[test]
fn prim_file_get_device_cwd_matches_unix_nif_argument_precedence() {
    let bif = lookup_private_nif("prim_file", "get_device_cwd_nif", 1);
    let enotsup = tuple([atom_term("error"), atom_term("enotsup")]);

    for drive in [1i64, i64::from(i32::MAX), i64::from(i32::MIN)] {
        assert_eq!(expect_term((bif.func)(&[Term::from(drive)])), enotsup);
    }

    for malformed in [
        Term::from(i64::from(i32::MAX) + 1),
        Term::from(i64::from(i32::MIN) - 1),
        Term::bigint(num_bigint::BigInt::from(1u8) << 80),
        binary_term(b"c:"),
        Term::nil(),
    ] {
        let NativeOutcome::Except(exception) = (bif.func)(&[malformed]) else {
            panic!("expected badarg from a malformed drive index");
        };
        assert_eq!(exception.value, atom_term("badarg"));
    }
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
    let reply = expect_term((bif.func)(&[arg]));

    let ReprView::Tuple(outer) = reply.view() else {
        panic!("expected error tuple, got {reply:?}");
    };
    assert_eq!(outer.len(), 2);
    assert_eq!(outer[0], atom_term("error"));
    // The exact errno (enoent / enotdir) depends on which segment of the
    // missing path the OS rejected; both are documented in
    // `io_error_to_posix`'s mapping. Assert it's a posix atom rather
    // than pinning to one specific value.
    assert!(matches!(outer[1].view(), ReprView::Atom(_)));
}

#[test]
fn prim_file_set_cwd_returns_badarg_tuple_for_non_path_input() {
    // A tuple is not a valid path shape. OTP `prim_file:set_cwd/1` wraps
    // `encode_path/1` in `try ... catch error:badarg -> {error, badarg}`
    // (`erts/preloaded/src/prim_file.erl:794-802`), returning the tuple
    // `{error, badarg}` -- it does NOT raise.
    let bif = lookup("prim_file", "set_cwd", 1);
    let arg = tuple([atom_term("not"), atom_term("a"), atom_term("path")]);
    let reply = expect_term((bif.func)(&[arg]));
    assert_eq!(reply, tuple([atom_term("error"), atom_term("badarg")]));
}

#[test]
fn prim_file_path_bifs_return_badarg_tuple_for_non_path_input() {
    // Every `prim_file:*` path entry point wraps `encode_path/1` in
    // `try ... catch error:badarg -> {error, badarg}`, so a non-path argument
    // (here an integer) is observed as the tuple `{error, badarg}`, never a
    // raised exception (`erts/preloaded/src/prim_file.erl:564-846`). This pins
    // the contract for the write-side and link-side BIFs in one place.
    let bad = || Term::from(42i64);
    let valid_file_info = || {
        file_info_record(
            Term::from(1i64),
            Term::from(1i64),
            Term::from(1i64),
            atom_term("undefined"),
            atom_term("undefined"),
            atom_term("undefined"),
        )
    };
    let want = tuple([atom_term("error"), atom_term("badarg")]);

    assert_eq!(call_list_dir(bad()), want);

    for (module, function, arity, args) in [
        ("prim_file", "delete", 1, vec![bad()]),
        ("prim_file", "make_dir", 1, vec![bad()]),
        ("prim_file", "del_dir", 1, vec![bad()]),
        ("prim_file", "read_link", 1, vec![bad()]),
        ("prim_file", "read_link_all", 1, vec![bad()]),
        ("prim_file", "read_link_info", 1, vec![bad()]),
        ("prim_file", "rename", 2, vec![bad(), bad()]),
        ("prim_file", "make_link", 2, vec![bad(), bad()]),
        ("prim_file", "make_symlink", 2, vec![bad(), bad()]),
        (
            "prim_file",
            "open",
            2,
            vec![bad(), list([atom_term("read")])],
        ),
        ("prim_file", "write_file", 2, vec![bad(), binary_term(b"x")]),
        (
            "prim_file",
            "write_file",
            3,
            vec![bad(), binary_term(b"x"), list([])],
        ),
        (
            "prim_file",
            "write_file_info",
            2,
            vec![bad(), valid_file_info()],
        ),
        (
            "prim_file",
            "write_file_info",
            3,
            vec![
                bad(),
                valid_file_info(),
                list([tuple([atom_term("time"), atom_term("posix")])]),
            ],
        ),
    ] {
        let bif = lookup(module, function, arity);
        let reply = expect_term((bif.func)(&args));
        assert_eq!(
            reply, want,
            "{module}:{function}/{arity} on a non-path arg must yield {{error, badarg}}"
        );
    }
}

// ---------------------------------------------------------------------------
// Filename shapes around the atom question.
//
// OTP's `prim_file` refuses an atom filename outright, in the NIF entry point
// rather than in `encode_path/1`'s Erlang wrapper:
//
//   /* Prim file explicitly does not allow atoms, although we could
//      very well cope with it. ... */
//   if (is_atom(BIF_ARG_1)) {
//       BIF_ERROR(BIF_P,BADARG);
//   }
//
// (`erts/emulator/beam/erl_unicode.c:2641-2646`, OTP-29.0.) Probed on OTP
// 29.0.5: `prim_file:read_file(foo)` and `prim_file:read_file_info(foo)` are
// both `{error, badarg}`, where DREAM reads (or stats) the file named "foo".
//
// DREAM knowingly diverges here, because the interpreter delegates
// `file:read_file/1` and its siblings straight to these BIFs without running
// `file.erl`'s `file_name_1/2` atom normalisation
// (`lib/kernel/src/file.erl:2984-2995`). Rejecting atoms in this crate alone
// would fix `prim_file:read_file(foo)` and break `file:read_file(foo)` in the
// same stroke. See the `path` module docs.
//
// The neighbouring shapes below are settled and pinned so that a later fix to
// the atom case cannot drift them.
// ---------------------------------------------------------------------------

#[test]
fn prim_file_treats_empty_list_as_an_empty_path_not_an_atom() {
    // `[]` is nil, not an atom, and OTP encodes it as the empty path -- the
    // stat then fails with `enoent`. Whichever way the atom case is resolved,
    // `ReprView::Nil` must stay accepted.
    //
    // Verified against OTP 29.0.5:
    //   prim_file:read_file([])      -> {error,enoent}
    //   prim_file:read_file_info([]) -> {error,enoent}
    for (function, arity) in [("read_file", 1), ("read_file_info", 1)] {
        let bif = lookup("prim_file", function, arity);
        let reply = expect_term((bif.func)(&[Term::nil()]));
        assert_eq!(
            reply,
            tuple([atom_term("error"), atom_term("enoent")]),
            "prim_file:{function}/{arity} on [] must stat the empty path"
        );
    }
}

#[test]
fn prim_file_charlist_filenames_keep_working() {
    // A code-point list is `encode_path/1`'s primary accepted shape, and the
    // one a fix to the atom case must leave untouched.
    let dir = TempDir::new().unwrap();
    let path = write_fixture(&dir, "charlist.txt", b"chars");
    let charlist = list(
        path.to_str()
            .unwrap()
            .chars()
            .map(|ch| Term::from(ch as i64)),
    );

    let bif = lookup("prim_file", "read_file", 1);
    let reply = expect_term((bif.func)(&[charlist]));

    assert_eq!(reply, tuple([atom_term("ok"), binary_term(b"chars")]));
}

#[test]
fn prim_file_rejects_an_atom_inside_a_filename_list() {
    // A list-embedded atom is a separate OTP code path: `erts_native_filename_need`
    // walks the list and falls into its final `else` for a non-integer element,
    // yielding badarg. DREAM already agrees here, and must keep agreeing: the
    // bare-atom divergence above must not be "generalised" into accepting `[foo]`.
    //
    // Verified against OTP 29.0.5: prim_file:read_file([foo]) -> {error,badarg}
    let bif = lookup("prim_file", "read_file", 1);
    let reply = expect_term((bif.func)(&[list([atom_term("foo")])]));

    assert_eq!(reply, tuple([atom_term("error"), atom_term("badarg")]));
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
    let reply = expect_term((bif.func)(&[arg]));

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
    let reply = expect_term((bif.func)(&[arg]));

    // Crucially the gen_server downgrade: bare `error`, not `{error, enoent}`.
    // Matches `erl_prim_loader.erl`'s `check_file_result` collapse.
    assert_eq!(reply, atom_term("error"));
}

#[test]
fn erl_prim_loader_read_file_collapses_a_malformed_path_to_bare_error() {
    // RED before the fix: this entry point propagated `extract_path`'s badarg
    // with `?`, so a malformed filename raised where OTP returns a value.
    //
    // OTP path: `erl_prim_loader:read_file/1` (`erl_prim_loader.erl:298-299`)
    // hands the name to `prim_file:read_file/1`, whose
    // `try ... catch error:badarg -> {error, badarg}` wrapper
    // (`prim_file.erl:564-570`) turns the malformed name into a value; then
    // `check_file_result(_, _, {error, _}) -> error`
    // (`erl_prim_loader.erl:470-471`) collapses it to the bare atom.
    //
    // Verified against OTP 29.0.5:
    //   erl_prim_loader:read_file([a,b]) -> error
    //
    // `[a,b]` is deliberate: it is a proper list, which is the argument shape
    // `erl_prim_loader` accepts, and its atom elements make it an invalid path.
    let bif = lookup("erl_prim_loader", "read_file", 1);
    let arg = list([atom_term("a"), atom_term("b")]);
    let reply = expect_term((bif.func)(&[arg]));

    assert_eq!(
        reply,
        atom_term("error"),
        "a malformed filename must reach the loader's bare `error`, not raise"
    );
}

// ---------------------------------------------------------------------------
// {time, bogus} badarg parity -- OTP differential tests
//
// OTP `prim_file:read_file_info/2` (and `read_link_info/2`) call
// `adjust_times(FileInfo, TimeType)` which pattern-matches on the known time
// types.  An unrecognised `TimeType` atom (anything other than `posix`,
// `local`, `universal`) has no matching clause in `adjust_times`, raising
// `function_clause` inside the body's `try`/`catch error:_ -> {error, badarg}`
// (`erts/preloaded/src/prim_file.erl:657-664`).
//
// OTP further performs the *stat first, adjust times second* ordering:
// a missing path with a bogus time option returns `{error, enoent}` (the stat
// fires and fails before `adjust_times` runs), not `{error, badarg}`.
//
// Verified against OTP 29.0.5:
//   erl -eval 'R = prim_file:read_file_info("/etc/hostname", [{time, bogus}]),
//              io:format("~w~n", [R]), halt().'
//   -> {error,badarg}
//   erl -eval 'R = prim_file:read_file_info("/no/such", [{time, bogus}]),
//              io:format("~w~n", [R]), halt().'
//   -> {error,enoent}
// ---------------------------------------------------------------------------

#[test]
fn prim_file_read_file_info_2_bogus_time_on_existing_file_is_badarg() {
    // RED: prior to fix, DREAM coerced `bogus` to `local` and returned `{ok, Info}`.
    // OTP contract: `{error, badarg}` for any unrecognised time atom.
    //
    // OTP source: `prim_file.erl:657-664` `read_info_1/3` -> `adjust_times/2`;
    // `adjust_times` has no clause for unknown `TimeType` -> `function_clause`
    // -> caught by `catch error:_ -> {error, badarg}`.
    let dir = TempDir::new().unwrap();
    let path = write_fixture(&dir, "bogus_time.txt", b"x");

    let bif = lookup("prim_file", "read_file_info", 2);
    let opts = list([tuple([atom_term("time"), atom_term("bogus")])]);
    let reply = expect_term((bif.func)(&[
        binary_term(path.to_str().unwrap().as_bytes()),
        opts,
    ]));
    assert_eq!(
        reply,
        tuple([atom_term("error"), atom_term("badarg")]),
        "bogus time atom on existing file: OTP returns {{error, badarg}}"
    );
}

#[test]
fn prim_file_read_file_info_2_bogus_time_on_missing_file_is_enoent() {
    // OTP stat-first ordering: stat runs before `adjust_times`, so a missing
    // path returns `{error, enoent}` even when the time option is bogus.
    //
    // OTP source: `prim_file.erl:657-664`:
    //   read_info_1(Name, FollowLinks, TimeType) ->
    //     try
    //       case read_info_nif(encode_path(Name), FollowLinks) of
    //         {error, Reason} -> {error, Reason};   <-- enoent fires here
    //         FileInfo -> {ok, adjust_times(FileInfo, TimeType)}  <-- bogus atom here
    //       end
    //     catch
    //       error:_ -> {error, badarg}
    //
    // Verified against OTP 29.0.5:
    //   prim_file:read_file_info("/no/such", [{time, bogus}]) -> {error,enoent}
    let dir = TempDir::new().unwrap();
    let missing = dir.path().join("nope.txt");

    let bif = lookup("prim_file", "read_file_info", 2);
    let opts = list([tuple([atom_term("time"), atom_term("bogus")])]);
    let reply = expect_term((bif.func)(&[
        binary_term(missing.to_str().unwrap().as_bytes()),
        opts,
    ]));
    assert_eq!(
        reply,
        tuple([atom_term("error"), atom_term("enoent")]),
        "missing path + bogus time: OTP returns {{error, enoent}} (stat-first ordering)"
    );
}

#[test]
fn prim_file_read_link_info_2_bogus_time_on_existing_file_is_badarg() {
    // Same `adjust_times` path as `read_file_info/2`.
    // OTP source: `prim_file.erl:653-655` `read_link_info/2` ->
    // `read_info_1(Name, 0, proplist_get_value(time, Opts, local))`.
    let dir = TempDir::new().unwrap();
    let path = write_fixture(&dir, "bogus_link_time.txt", b"x");

    let bif = lookup("prim_file", "read_link_info", 2);
    let opts = list([tuple([atom_term("time"), atom_term("bogus")])]);
    let reply = expect_term((bif.func)(&[
        binary_term(path.to_str().unwrap().as_bytes()),
        opts,
    ]));
    assert_eq!(
        reply,
        tuple([atom_term("error"), atom_term("badarg")]),
        "bogus time atom on existing file: OTP returns {{error, badarg}}"
    );
}

#[test]
fn prim_file_read_link_info_2_bogus_time_on_missing_file_is_enoent() {
    // Same stat-first ordering as `read_file_info/2`.
    let dir = TempDir::new().unwrap();
    let missing = dir.path().join("nope_link.txt");

    let bif = lookup("prim_file", "read_link_info", 2);
    let opts = list([tuple([atom_term("time"), atom_term("bogus")])]);
    let reply = expect_term((bif.func)(&[
        binary_term(missing.to_str().unwrap().as_bytes()),
        opts,
    ]));
    assert_eq!(
        reply,
        tuple([atom_term("error"), atom_term("enoent")]),
        "missing path + bogus time: OTP returns {{error, enoent}} (stat-first ordering)"
    );
}

// ---------------------------------------------------------------------------
// A bare `time` atom in the options list.
//
// `proplist_get_value/3` treats a bare key as the flag value `true`:
//
//   proplist_get_value(Key, [Key | _Rest], _Default) -> true;
//
// (`erts/preloaded/src/prim_file.erl:889-890`). So `[time]` resolves the time
// type to `true`, which reaches `adjust_times/2` -> `from_posix_seconds/2`.
// That function has clauses only for `universal` and `local`
// (`prim_file.erl:909-912`), so `true` raises `function_clause`, caught as
// `{error, badarg}`.
//
// This is the same destination as `{time, bogus}` but a different route in:
// DREAM's options walk only matched the `{time, Value}` tuple, so a bare
// `time` fell through to the "any other head" arm and silently defaulted to
// `local` -- returning `{ok, #file_info{}}` where OTP returns an error.
//
// Verified against OTP 29.0.5:
//   prim_file:read_file_info("/etc/hostname", [time]) -> {error,badarg}
//   prim_file:read_file_info("/no/such/path", [time]) -> {error,enoent}
// ---------------------------------------------------------------------------

#[test]
fn prim_file_read_file_info_2_bare_time_atom_on_existing_file_is_badarg() {
    let dir = TempDir::new().unwrap();
    let path = write_fixture(&dir, "bare_time.txt", b"x");

    let bif = lookup("prim_file", "read_file_info", 2);
    let reply = expect_term((bif.func)(&[
        binary_term(path.to_str().unwrap().as_bytes()),
        list([atom_term("time")]),
    ]));

    assert_eq!(
        reply,
        tuple([atom_term("error"), atom_term("badarg")]),
        "a bare `time` key resolves to `true`, which has no from_posix_seconds/2 clause"
    );
}

#[test]
fn prim_file_read_file_info_2_bare_time_atom_on_missing_file_is_enoent() {
    // Load-bearing companion: it pins the stat-first ordering for the bare-atom
    // route, matching the `{time, bogus}` pair above. The stat fires and fails
    // before `adjust_times` ever sees the bogus time type.
    let dir = TempDir::new().unwrap();
    let missing = dir.path().join("no_such_bare_time.txt");

    let bif = lookup("prim_file", "read_file_info", 2);
    let reply = expect_term((bif.func)(&[
        binary_term(missing.to_str().unwrap().as_bytes()),
        list([atom_term("time")]),
    ]));

    assert_eq!(
        reply,
        tuple([atom_term("error"), atom_term("enoent")]),
        "missing path + bare `time`: stat runs first, so `enoent` wins"
    );
}

#[test]
fn prim_file_read_link_info_2_bare_time_atom_is_badarg() {
    // `read_link_info/2` reads the option through the same
    // `proplist_get_value(time, Opts, local)` call (`prim_file.erl:655`).
    let dir = TempDir::new().unwrap();
    let path = write_fixture(&dir, "bare_time_link.txt", b"x");

    let bif = lookup("prim_file", "read_link_info", 2);
    let reply = expect_term((bif.func)(&[
        binary_term(path.to_str().unwrap().as_bytes()),
        list([atom_term("time")]),
    ]));

    assert_eq!(reply, tuple([atom_term("error"), atom_term("badarg")]));
}

#[test]
fn prim_file_read_handle_info_2_bare_time_atom_is_badarg() {
    // `read_handle_info/2` -> `read_handle_info_1(Fd, proplist_get_value(time,
    // Opts, local))` (`prim_file.erl:669-670`), then the same `adjust_times`.
    //
    // Verified against OTP 29.0.5 on an open read handle:
    //   prim_file:read_handle_info(Fd, [time]) -> {error,badarg}
    let dir = TempDir::new().unwrap();
    let path = write_fixture(&dir, "bare_time_handle.txt", b"x");

    let open_bif = lookup("prim_file", "open", 2);
    let open_reply = expect_term((open_bif.func)(&[
        binary_term(path.to_str().unwrap().as_bytes()),
        list([atom_term("read"), atom_term("binary")]),
    ]));
    let ReprView::Tuple(outer) = open_reply.view() else {
        panic!("expected open to succeed, got {open_reply:?}");
    };
    let fd = outer[1].clone();

    let bif = lookup("prim_file", "read_handle_info", 2);
    let reply = expect_term((bif.func)(&[fd, list([atom_term("time")])]));

    assert_eq!(reply, tuple([atom_term("error"), atom_term("badarg")]));
}

#[test]
fn prim_file_write_file_info_3_bare_time_atom_is_badarg_before_the_path() {
    // The write side converts the times BEFORE `encode_path/1` and before any
    // filesystem call (`prim_file.erl:698-712`), so a bogus time type wins over
    // a missing path -- the opposite ordering from the read side.
    //
    // Verified against OTP 29.0.5:
    //   prim_file:write_file_info("/no/such/path", FI, [time]) -> {error,badarg}
    //   prim_file:write_file_info("/no/such/path", FI, [])      -> {error,enoent}
    let dir = TempDir::new().unwrap();
    let missing = dir.path().join("no_such_write_info.txt");
    // Times left `undefined` so they convert cleanly under any time type; the
    // only thing that may fail is the time type itself.
    let info = file_info_record(
        atom_term("undefined"),
        atom_term("undefined"),
        atom_term("undefined"),
        Term::from(0o644i64),
        Term::from(0i64),
        Term::from(0i64),
    );

    let bif = lookup("prim_file", "write_file_info", 3);
    let reply = expect_term((bif.func)(&[
        binary_term(missing.to_str().unwrap().as_bytes()),
        info,
        list([atom_term("time")]),
    ]));

    assert_eq!(
        reply,
        tuple([atom_term("error"), atom_term("badarg")]),
        "time conversion precedes the path on the write side"
    );
}

// ---------------------------------------------------------------------------
// v0.6 Chain F: write side differential oracle tests.
//
// Each test stages a real on-disk condition and asserts the BIF returns the
// OTP wire shape. Differential oracle: the expected values were verified
// against OTP 29.0.5 (`erl -eval "prim_file:..." -s erlang halt`).
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// prim_file:write_file/2
// ---------------------------------------------------------------------------

#[test]
fn prim_file_write_file_2_creates_file() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("out.txt");

    let bif = lookup("prim_file", "write_file", 2);
    let arg_path = binary_term(path.to_str().unwrap().as_bytes());
    let arg_data = binary_term(b"hello");
    let reply = expect_term((bif.func)(&[arg_path, arg_data]));

    // OTP: `ok` on success.
    assert_eq!(reply, atom_term("ok"));
    assert_eq!(fs::read(&path).unwrap(), b"hello");
}

#[test]
fn prim_file_write_file_2_overwrites_existing() {
    let dir = TempDir::new().unwrap();
    let path = write_fixture(&dir, "existing.txt", b"old content");

    let bif = lookup("prim_file", "write_file", 2);
    let reply = expect_term((bif.func)(&[
        binary_term(path.to_str().unwrap().as_bytes()),
        binary_term(b"new content"),
    ]));

    assert_eq!(reply, atom_term("ok"));
    assert_eq!(fs::read(&path).unwrap(), b"new content");
}

#[test]
fn prim_file_write_file_2_missing_parent_is_enoent() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("no_such_dir").join("out.txt");

    let bif = lookup("prim_file", "write_file", 2);
    let reply = expect_term((bif.func)(&[
        binary_term(path.to_str().unwrap().as_bytes()),
        binary_term(b"x"),
    ]));

    // POSIX ENOENT: parent directory does not exist.
    assert_eq!(reply, tuple([atom_term("error"), atom_term("enoent")]));
}

#[test]
fn prim_file_write_file_2_accepts_iolist_bytes() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("iolist.txt");

    // Build iolist: [<<"hel">>, $l, $o] -- mixes binary and integer.
    let iolist = list([
        binary_term(b"hel"),
        Term::from(b'l' as i64),
        Term::from(b'o' as i64),
    ]);

    let bif = lookup("prim_file", "write_file", 2);
    let reply = expect_term((bif.func)(&[
        binary_term(path.to_str().unwrap().as_bytes()),
        iolist,
    ]));

    assert_eq!(reply, atom_term("ok"));
    assert_eq!(fs::read(&path).unwrap(), b"hello");
}

#[test]
fn prim_file_write_file_2_rejects_root_and_improper_tail_bytes_as_values() {
    let dir = TempDir::new().unwrap();
    let bif = lookup("prim_file", "write_file", 2);
    let badarg = tuple([atom_term("error"), atom_term("badarg")]);

    for (name, data) in [
        ("root-byte", Term::int(1)),
        ("integer-tail", Term::cons(Term::int(1), Term::int(2))),
        (
            "nested-integer-tail",
            list([Term::cons(Term::int(1), Term::int(2))]),
        ),
    ] {
        let path = dir.path().join(name);
        let reply = expect_term((bif.func)(&[
            binary_term(path.to_str().unwrap().as_bytes()),
            data,
        ]));
        assert_eq!(reply, badarg, "{name}");
        assert_eq!(fs::read(&path).unwrap(), b"", "{name} must be created");
    }
}

#[test]
fn prim_file_write_file_2_open_errors_precede_invalid_iodata() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("missing-parent").join("out");
    let bif = lookup("prim_file", "write_file", 2);
    let reply = expect_term((bif.func)(&[
        binary_term(path.to_str().unwrap().as_bytes()),
        Term::cons(Term::int(1), Term::int(2)),
    ]));

    assert_eq!(reply, tuple([atom_term("error"), atom_term("enoent")]));
}

#[test]
fn public_file_write_file_2_validates_before_opening() {
    let dir = TempDir::new().unwrap();
    let new_path = dir.path().join("new");
    let existing_path = write_fixture(&dir, "existing", b"keep");
    let missing_path = dir.path().join("missing-parent").join("out");
    let invalid = || Term::cons(Term::int(1), Term::int(2));
    let badarg = tuple([atom_term("error"), atom_term("badarg")]);

    for path in [&new_path, &existing_path, &missing_path] {
        let reply = call_public_write_file(
            binary_term(path.to_str().unwrap().as_bytes()),
            invalid(),
            None,
        );
        assert_eq!(reply, badarg);
    }
    assert!(!new_path.exists());
    assert!(!missing_path.exists());
    assert_eq!(fs::read(existing_path).unwrap(), b"keep");
}

// ---------------------------------------------------------------------------
// prim_file:write_file/3
// ---------------------------------------------------------------------------

#[test]
fn prim_file_write_file_3_append_mode() {
    let dir = TempDir::new().unwrap();
    let path = write_fixture(&dir, "append.txt", b"first");

    let bif = lookup("prim_file", "write_file", 3);
    let modes = list([atom_term("append")]);
    let reply = expect_term((bif.func)(&[
        binary_term(path.to_str().unwrap().as_bytes()),
        binary_term(b"second"),
        modes,
    ]));

    assert_eq!(reply, atom_term("ok"));
    assert_eq!(fs::read(&path).unwrap(), b"firstsecond");
}

#[test]
fn prim_file_write_file_3_append_exclusive_rejects_existing_before_iodata() {
    let dir = TempDir::new().unwrap();
    let path = write_fixture(&dir, "append-exclusive.txt", b"keep");
    let bif = lookup("prim_file", "write_file", 3);
    let modes = list([atom_term("append"), atom_term("exclusive")]);
    let reply = expect_term((bif.func)(&[
        binary_term(path.to_str().unwrap().as_bytes()),
        Term::cons(Term::int(1), Term::int(2)),
        modes,
    ]));

    assert_eq!(reply, tuple([atom_term("error"), atom_term("eexist")]));
    assert_eq!(fs::read(path).unwrap(), b"keep");
}

#[test]
fn prim_file_write_file_3_empty_modes_overwrites() {
    let dir = TempDir::new().unwrap();
    let path = write_fixture(&dir, "over.txt", b"old");

    let bif = lookup("prim_file", "write_file", 3);
    let reply = expect_term((bif.func)(&[
        binary_term(path.to_str().unwrap().as_bytes()),
        binary_term(b"new"),
        Term::nil(),
    ]));

    assert_eq!(reply, atom_term("ok"));
    assert_eq!(fs::read(&path).unwrap(), b"new");
}

#[test]
fn prim_file_write_file_3_returns_badarg_for_an_integer_tail() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("invalid-iodata");
    let bif = lookup("prim_file", "write_file", 3);
    let reply = expect_term((bif.func)(&[
        binary_term(path.to_str().unwrap().as_bytes()),
        Term::cons(Term::int(1), Term::int(2)),
        Term::nil(),
    ]));

    assert_eq!(reply, tuple([atom_term("error"), atom_term("badarg")]));
    assert_eq!(fs::read(path).unwrap(), b"");
}

#[test]
fn prim_file_write_file_3_open_errors_and_side_effects_precede_invalid_iodata() {
    let dir = TempDir::new().unwrap();
    let existing_path = write_fixture(&dir, "existing", b"truncate-me");
    let missing_path = dir.path().join("missing-parent").join("out");
    let bif = lookup("prim_file", "write_file", 3);
    let invalid = || Term::cons(Term::int(1), Term::int(2));

    let existing_reply = expect_term((bif.func)(&[
        binary_term(existing_path.to_str().unwrap().as_bytes()),
        invalid(),
        Term::nil(),
    ]));
    assert_eq!(
        existing_reply,
        tuple([atom_term("error"), atom_term("badarg")])
    );
    assert_eq!(fs::read(existing_path).unwrap(), b"");

    let missing_reply = expect_term((bif.func)(&[
        binary_term(missing_path.to_str().unwrap().as_bytes()),
        invalid(),
        Term::nil(),
    ]));
    assert_eq!(
        missing_reply,
        tuple([atom_term("error"), atom_term("enoent")])
    );
}

#[test]
fn public_file_write_file_3_validates_before_opening() {
    let dir = TempDir::new().unwrap();
    let new_path = dir.path().join("new");
    let existing_path = write_fixture(&dir, "existing", b"keep");
    let missing_path = dir.path().join("missing-parent").join("out");
    let invalid = || Term::cons(Term::int(1), Term::int(2));
    let badarg = tuple([atom_term("error"), atom_term("badarg")]);

    for path in [&new_path, &existing_path, &missing_path] {
        let reply = call_public_write_file(
            binary_term(path.to_str().unwrap().as_bytes()),
            invalid(),
            Some(Term::nil()),
        );
        assert_eq!(reply, badarg);
    }
    assert!(!new_path.exists());
    assert!(!missing_path.exists());
    assert_eq!(fs::read(existing_path).unwrap(), b"keep");
}

#[test]
fn public_file_write_file_3_append_exclusive_matches_otp_ordering() {
    let dir = TempDir::new().unwrap();
    let existing_path = write_fixture(&dir, "existing", b"keep");
    let new_path = dir.path().join("new");
    let modes = || list([atom_term("append"), atom_term("exclusive")]);

    let existing = call_public_write_file(
        binary_term(existing_path.to_str().unwrap().as_bytes()),
        binary_term(b"replace"),
        Some(modes()),
    );
    assert_eq!(existing, tuple([atom_term("error"), atom_term("eexist")]));
    assert_eq!(fs::read(&existing_path).unwrap(), b"keep");

    let invalid = call_public_write_file(
        binary_term(existing_path.to_str().unwrap().as_bytes()),
        Term::cons(Term::int(1), Term::int(2)),
        Some(modes()),
    );
    assert_eq!(invalid, tuple([atom_term("error"), atom_term("badarg")]));
    assert_eq!(fs::read(existing_path).unwrap(), b"keep");

    let created = call_public_write_file(
        binary_term(new_path.to_str().unwrap().as_bytes()),
        binary_term(b"created"),
        Some(modes()),
    );
    assert_eq!(created, atom_term("ok"));
    assert_eq!(fs::read(new_path).unwrap(), b"created");
}

// ---------------------------------------------------------------------------
// prim_file:write_file_info/{2,3}
// ---------------------------------------------------------------------------

#[test]
fn prim_file_write_file_info_3_sets_posix_mtime() {
    let dir = TempDir::new().unwrap();
    let path = write_fixture(&dir, "touch.txt", b"x");
    let atime = 1_600_000_001i64;
    let mtime = 1_600_000_123i64;
    let info = file_info_record(
        Term::from(atime),
        Term::from(mtime),
        Term::from(mtime),
        atom_term("undefined"),
        atom_term("undefined"),
        atom_term("undefined"),
    );
    let opts = list([tuple([atom_term("time"), atom_term("posix")])]);

    let bif = lookup("prim_file", "write_file_info", 3);
    let reply = expect_term((bif.func)(&[
        binary_term(path.to_str().unwrap().as_bytes()),
        info,
        opts,
    ]));

    assert_eq!(reply, atom_term("ok"));
    let modified = fs::metadata(&path)
        .unwrap()
        .modified()
        .unwrap()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    assert_eq!(modified, mtime as u64);
}

#[cfg(unix)]
#[test]
fn prim_file_write_file_info_2_sets_mode_with_local_default() {
    use std::os::unix::fs::PermissionsExt as _;

    let dir = TempDir::new().unwrap();
    let path = write_fixture(&dir, "mode.txt", b"x");
    let info = file_info_record(
        atom_term("undefined"),
        atom_term("undefined"),
        atom_term("undefined"),
        Term::from(0o600i64),
        atom_term("undefined"),
        atom_term("undefined"),
    );

    let bif = lookup("prim_file", "write_file_info", 2);
    let reply = expect_term((bif.func)(&[
        binary_term(path.to_str().unwrap().as_bytes()),
        info,
    ]));

    assert_eq!(reply, atom_term("ok"));
    let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600);
}

#[test]
fn prim_file_write_file_info_3_invalid_time_field_is_badarg_tuple() {
    let dir = TempDir::new().unwrap();
    let path = write_fixture(&dir, "bad-time.txt", b"x");
    let info = file_info_record(
        atom_term("not_a_time"),
        Term::from(1i64),
        Term::from(1i64),
        atom_term("undefined"),
        atom_term("undefined"),
        atom_term("undefined"),
    );
    let opts = list([tuple([atom_term("time"), atom_term("posix")])]);

    let bif = lookup("prim_file", "write_file_info", 3);
    let reply = expect_term((bif.func)(&[
        binary_term(path.to_str().unwrap().as_bytes()),
        info,
        opts,
    ]));

    assert_eq!(reply, tuple([atom_term("error"), atom_term("badarg")]));
}

#[test]
fn prim_file_write_file_info_3_malformed_record_raises_badmatch() {
    let dir = TempDir::new().unwrap();
    let path = write_fixture(&dir, "bad-record.txt", b"x");
    let info = atom_term("not_file_info");
    let opts = list([tuple([atom_term("time"), atom_term("posix")])]);

    let bif = lookup("prim_file", "write_file_info", 3);
    let exc = (bif.func)(&[
        binary_term(path.to_str().unwrap().as_bytes()),
        info.clone(),
        opts,
    ])
    .into_sync_result()
    .expect_err("malformed #file_info{} must raise like OTP prim_file");
    assert_eq!(exc.value, tuple([atom_term("badmatch"), info]));
}

#[test]
fn prim_file_write_file_info_3_missing_path_is_enoent() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("missing.txt");
    let info = file_info_record(
        Term::from(1i64),
        Term::from(1i64),
        Term::from(1i64),
        atom_term("undefined"),
        atom_term("undefined"),
        atom_term("undefined"),
    );
    let opts = list([tuple([atom_term("time"), atom_term("posix")])]);

    let bif = lookup("prim_file", "write_file_info", 3);
    let reply = expect_term((bif.func)(&[
        binary_term(path.to_str().unwrap().as_bytes()),
        info,
        opts,
    ]));

    assert_eq!(reply, tuple([atom_term("error"), atom_term("enoent")]));
}

// ---------------------------------------------------------------------------
// prim_file:delete/1
// ---------------------------------------------------------------------------

#[test]
fn prim_file_delete_removes_file() {
    let dir = TempDir::new().unwrap();
    let path = write_fixture(&dir, "to_delete.txt", b"x");

    let bif = lookup("prim_file", "delete", 1);
    let reply = expect_term((bif.func)(&[binary_term(
        path.to_str().unwrap().as_bytes(),
    )]));

    assert_eq!(reply, atom_term("ok"));
    assert!(!path.exists());
}

#[test]
fn prim_file_delete_missing_is_enoent() {
    let dir = TempDir::new().unwrap();
    let missing = dir.path().join("ghost.txt");

    let bif = lookup("prim_file", "delete", 1);
    let reply = expect_term((bif.func)(&[binary_term(
        missing.to_str().unwrap().as_bytes(),
    )]));

    assert_eq!(reply, tuple([atom_term("error"), atom_term("enoent")]));
}

// ---------------------------------------------------------------------------
// prim_file:rename/2
// ---------------------------------------------------------------------------

#[test]
fn prim_file_rename_moves_file() {
    let dir = TempDir::new().unwrap();
    let src = write_fixture(&dir, "before.txt", b"data");
    let dst = dir.path().join("after.txt");

    let bif = lookup("prim_file", "rename", 2);
    let reply = expect_term((bif.func)(&[
        binary_term(src.to_str().unwrap().as_bytes()),
        binary_term(dst.to_str().unwrap().as_bytes()),
    ]));

    assert_eq!(reply, atom_term("ok"));
    assert!(!src.exists());
    assert!(dst.exists());
    assert_eq!(fs::read(&dst).unwrap(), b"data");
}

#[test]
fn prim_file_rename_missing_source_is_enoent() {
    let dir = TempDir::new().unwrap();
    let src = dir.path().join("no_such.txt");
    let dst = dir.path().join("dst.txt");

    let bif = lookup("prim_file", "rename", 2);
    let reply = expect_term((bif.func)(&[
        binary_term(src.to_str().unwrap().as_bytes()),
        binary_term(dst.to_str().unwrap().as_bytes()),
    ]));

    assert_eq!(reply, tuple([atom_term("error"), atom_term("enoent")]));
}

// ---------------------------------------------------------------------------
// prim_file:make_dir/1
// ---------------------------------------------------------------------------

#[test]
fn prim_file_make_dir_creates_directory() {
    let dir = TempDir::new().unwrap();
    let new_dir = dir.path().join("new_subdir");

    let bif = lookup("prim_file", "make_dir", 1);
    let reply = expect_term((bif.func)(&[binary_term(
        new_dir.to_str().unwrap().as_bytes(),
    )]));

    assert_eq!(reply, atom_term("ok"));
    assert!(new_dir.is_dir());
}

#[test]
fn prim_file_make_dir_existing_is_eexist() {
    let dir = TempDir::new().unwrap();

    let bif = lookup("prim_file", "make_dir", 1);
    let reply = expect_term((bif.func)(&[binary_term(
        dir.path().to_str().unwrap().as_bytes(),
    )]));

    // POSIX EEXIST: directory already exists.
    assert_eq!(reply, tuple([atom_term("error"), atom_term("eexist")]));
}

// ---------------------------------------------------------------------------
// prim_file:del_dir/1
// ---------------------------------------------------------------------------

#[test]
fn prim_file_del_dir_removes_empty_directory() {
    let dir = TempDir::new().unwrap();
    let sub = dir.path().join("empty_sub");
    fs::create_dir(&sub).unwrap();

    let bif = lookup("prim_file", "del_dir", 1);
    let reply = expect_term((bif.func)(&[binary_term(sub.to_str().unwrap().as_bytes())]));

    assert_eq!(reply, atom_term("ok"));
    assert!(!sub.exists());
}

#[test]
fn prim_file_del_dir_nonempty_is_eexist() {
    let dir = TempDir::new().unwrap();
    // The TempDir itself is non-empty (we can add a file to be explicit).
    write_fixture(&dir, "occupant.txt", b"x");

    let bif = lookup("prim_file", "del_dir", 1);
    let reply = expect_term((bif.func)(&[binary_term(
        dir.path().to_str().unwrap().as_bytes(),
    )]));

    // OTP `efile_del_dir` remaps the raw `rmdir(2)` ENOTEMPTY to EEXIST:
    // `file:del_dir/1` over a non-empty directory returns `{error, eexist}`,
    // never `enotempty` (verified vs OTP 29.0.5; `unix_prim_file.c:efile_del_dir`
    // `if(saved_errno == ENOTEMPTY) saved_errno = EEXIST;`).
    assert_eq!(reply, tuple([atom_term("error"), atom_term("eexist")]));
}

// ---------------------------------------------------------------------------
// prim_file:make_symlink/2 + read_link/1
// ---------------------------------------------------------------------------

#[test]
fn prim_file_make_symlink_and_read_link_round_trip() {
    let dir = TempDir::new().unwrap();
    let target = write_fixture(&dir, "real.txt", b"content");
    let link = dir.path().join("link.txt");

    // Create symlink.
    let make_bif = lookup("prim_file", "make_symlink", 2);
    let make_reply = expect_term((make_bif.func)(&[
        binary_term(target.to_str().unwrap().as_bytes()),
        binary_term(link.to_str().unwrap().as_bytes()),
    ]));
    assert_eq!(make_reply, atom_term("ok"));
    assert!(link.exists());

    // Read the symlink target.
    let read_bif = lookup("prim_file", "read_link", 1);
    let read_reply = expect_term((read_bif.func)(&[binary_term(
        link.to_str().unwrap().as_bytes(),
    )]));

    let ReprView::Tuple(outer) = read_reply.view() else {
        panic!("expected tuple, got {read_reply:?}");
    };
    assert_eq!(outer[0], atom_term("ok"));
    // The target charlist decodes back to the target path.
    let got = charlist_to_string(&outer[1]);
    assert_eq!(got, target.to_str().unwrap());
}

#[test]
fn prim_file_read_link_on_non_symlink_is_einval() {
    let dir = TempDir::new().unwrap();
    let regular = write_fixture(&dir, "regular.txt", b"x");

    let bif = lookup("prim_file", "read_link", 1);
    let reply = expect_term((bif.func)(&[binary_term(
        regular.to_str().unwrap().as_bytes(),
    )]));

    // prim_file:read_link returns {error, einval} for non-symlinks
    // (OTP: `translate_raw_name` with AcceptRawNames=false -> einval).
    assert_eq!(reply, tuple([atom_term("error"), atom_term("einval")]));
}

// ---------------------------------------------------------------------------
// prim_file:read_link_info/1
// ---------------------------------------------------------------------------

#[test]
fn prim_file_read_link_info_follows_symlink_to_regular() {
    // read_link_info uses lstat: reports the symlink itself, not the target.
    let dir = TempDir::new().unwrap();
    let target = write_fixture(&dir, "target.txt", b"data");
    let link = dir.path().join("the_link");
    std::os::unix::fs::symlink(&target, &link).unwrap();

    let bif = lookup("prim_file", "read_link_info", 1);
    let reply = expect_term((bif.func)(&[binary_term(
        link.to_str().unwrap().as_bytes(),
    )]));

    let ReprView::Tuple(outer) = reply.view() else {
        panic!("expected tuple");
    };
    assert_eq!(outer[0], atom_term("ok"));
    let ReprView::Tuple(info) = outer[1].view() else {
        panic!("expected #file_info{{}} tuple");
    };
    // lstat on a symlink reports `symlink` type, not `regular`.
    assert_eq!(info[2], atom_term("symlink"));
}

// ---------------------------------------------------------------------------
// prim_file:make_link/2 (hard link)
// ---------------------------------------------------------------------------

#[test]
fn prim_file_make_link_creates_hard_link() {
    let dir = TempDir::new().unwrap();
    let src = write_fixture(&dir, "original.txt", b"content");
    let link = dir.path().join("hardlink.txt");

    let bif = lookup("prim_file", "make_link", 2);
    let reply = expect_term((bif.func)(&[
        binary_term(src.to_str().unwrap().as_bytes()),
        binary_term(link.to_str().unwrap().as_bytes()),
    ]));

    assert_eq!(reply, atom_term("ok"));
    // Both paths should read the same content.
    assert_eq!(fs::read(&link).unwrap(), b"content");
}

// ---------------------------------------------------------------------------
// prim_file:open/2 -- `directory`, `skip_type_check`, and `sync` modes.
//
// `efile_translate_modelist` recognises all three
// (`erts/emulator/nifs/common/prim_file_nif.c:505-523`), and on Unix they
// reach the `open(2)` flags and the post-open type check
// (`erts/emulator/nifs/unix/unix_prim_file.c:163-213`):
//
// - `directory` adds `O_DIRECTORY`, so opening a regular file fails;
// - the `EISDIR` type check runs only when neither `skip_type_check` nor
//   `directory` is set;
// - `sync` adds `O_SYNC`.
//
// Probed on OTP 29.0.5 (Linux):
//   prim_file:open(File, [read, directory])         -> {error,enotdir}
//   prim_file:open(Dir,  [read, directory])         -> {ok, Fd}
//   prim_file:open(Dir,  [read, skip_type_check])   -> {ok, Fd}
//   prim_file:open(Dir,  [read])                    -> {error,eisdir}
//   prim_file:open(File, [read, write, directory])  -> {error,einval}
//   prim_file:open(File, [write, sync])             -> {ok, Fd}, writes land
// ---------------------------------------------------------------------------

/// Open `path` with `modes` and report the reply as either `Ok` (closing the
/// descriptor) or the posix error atom.
fn open_outcome(path: &std::path::Path, modes: &[&str]) -> Result<(), String> {
    let open_bif = lookup("prim_file", "open", 2);
    let reply = expect_term((open_bif.func)(&[
        binary_term(path.to_str().unwrap().as_bytes()),
        list(modes.iter().map(|m| atom_term(m))),
    ]));
    let ReprView::Tuple(outer) = reply.view() else {
        panic!("expected a 2-tuple reply, got {reply:?}");
    };
    match outer[0].view() {
        ReprView::Atom(a) if a.atom().as_str() == "ok" => {
            let close_bif = lookup("prim_file", "close", 1);
            expect_term((close_bif.func)(&[outer[1].clone()]));
            Ok(())
        }
        _ => match outer[1].view() {
            ReprView::Atom(a) => Err(a.atom().as_str().to_string()),
            other => panic!("expected a posix error atom, got {other:?}"),
        },
    }
}

#[test]
fn prim_file_open_directory_mode_rejects_a_regular_file() {
    // RED before the fix: `directory` fell into `parse_modes`' ignore arm, so
    // `O_DIRECTORY` was never set and DREAM opened the regular file.
    let dir = TempDir::new().unwrap();
    let file = write_fixture(&dir, "not_a_dir.txt", b"x");

    assert_eq!(
        open_outcome(&file, &["read", "directory"]),
        Err("enotdir".to_string()),
        "`directory` must set O_DIRECTORY, which rejects a regular file"
    );
}

#[test]
fn prim_file_open_directory_mode_accepts_a_directory() {
    // RED before the fix: with `directory` dropped, the post-open type check
    // saw a plain read-open of a directory and returned `{error, eisdir}`.
    let dir = TempDir::new().unwrap();

    assert_eq!(
        open_outcome(dir.path(), &["read", "directory"]),
        Ok(()),
        "`directory` requests a dirfd, so the EISDIR type check must not run"
    );
}

#[test]
fn prim_file_open_skip_type_check_accepts_a_directory() {
    // RED before the fix: `skip_type_check` was dropped, so the EISDIR check
    // fired anyway.
    let dir = TempDir::new().unwrap();

    assert_eq!(
        open_outcome(dir.path(), &["read", "skip_type_check"]),
        Ok(()),
        "`skip_type_check` suppresses the EISDIR type check"
    );
}

#[test]
fn prim_file_open_plain_read_of_a_directory_is_still_eisdir() {
    // The guard for the two tests above: with neither flag set, the type check
    // must keep firing.
    let dir = TempDir::new().unwrap();

    assert_eq!(
        open_outcome(dir.path(), &["read"]),
        Err("eisdir".to_string()),
        "a plain read-open of a directory keeps its EISDIR type check"
    );
}

#[test]
fn prim_file_open_sync_mode_still_writes() {
    // `sync` adds O_SYNC, which changes durability rather than the reply
    // shape. What is observable here is that requesting it neither fails the
    // open nor loses the bytes.
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("synced.txt");

    let open_bif = lookup("prim_file", "open", 2);
    let open_reply = expect_term((open_bif.func)(&[
        binary_term(path.to_str().unwrap().as_bytes()),
        list([atom_term("write"), atom_term("sync")]),
    ]));
    let ReprView::Tuple(outer) = open_reply.view() else {
        panic!("expected open to succeed, got {open_reply:?}");
    };
    assert_eq!(outer[0], atom_term("ok"));
    let fd = outer[1].clone();

    let write_bif = lookup("prim_file", "write", 2);
    assert_eq!(
        expect_term((write_bif.func)(&[fd.clone(), binary_term(b"synced")])),
        atom_term("ok")
    );
    let close_bif = lookup("prim_file", "close", 1);
    expect_term((close_bif.func)(&[fd]));

    assert_eq!(fs::read(&path).unwrap(), b"synced");
}

// ---------------------------------------------------------------------------
// prim_file:open/2 + write/2 + close/1 (streaming write)
// ---------------------------------------------------------------------------

#[test]
fn prim_file_open_write_close_round_trip() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("streamed.txt");

    let open_bif = lookup("prim_file", "open", 2);
    let write_bif = lookup("prim_file", "write", 2);
    let close_bif = lookup("prim_file", "close", 1);

    let modes = list([atom_term("write")]);
    let open_reply = expect_term((open_bif.func)(&[
        binary_term(path.to_str().unwrap().as_bytes()),
        modes,
    ]));

    // {ok, {file_descriptor, prim_file, <Resource>}}
    let ReprView::Tuple(outer) = open_reply.view() else {
        panic!("expected tuple from open, got {open_reply:?}");
    };
    assert_eq!(outer[0], atom_term("ok"));
    let fd = outer[1].clone();

    // Verify the #file_descriptor{} shape: {file_descriptor, prim_file, _}.
    let ReprView::Tuple(fd_tuple) = fd.view() else {
        panic!("expected file_descriptor tuple, got {fd:?}");
    };
    assert_eq!(fd_tuple.len(), 3);
    assert_eq!(fd_tuple[0], atom_term("file_descriptor"));
    assert_eq!(fd_tuple[1], atom_term("prim_file"));

    // Write two chunks.
    let write1 = expect_term((write_bif.func)(&[fd.clone(), binary_term(b"hello ")]));
    assert_eq!(write1, atom_term("ok"));

    let write2 = expect_term((write_bif.func)(&[fd.clone(), binary_term(b"world")]));
    assert_eq!(write2, atom_term("ok"));

    // Close.
    let close_reply = expect_term((close_bif.func)(std::slice::from_ref(&fd)));
    assert_eq!(close_reply, atom_term("ok"));

    // Verify on-disk content.
    assert_eq!(fs::read(&path).unwrap(), b"hello world");

    // OTP's closed NIF-resource state remains a tombstone and returns EINVAL.
    let close2 = expect_term((close_bif.func)(&[fd]));
    assert_eq!(close2, tuple([atom_term("error"), atom_term("einval")]));
}

#[test]
fn prim_file_write_returns_badarg_for_invalid_iodata() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("invalid-streamed.txt");
    let open_bif = lookup("prim_file", "open", 2);
    let write_bif = lookup("prim_file", "write", 2);
    let close_bif = lookup("prim_file", "close", 1);

    let open_reply = expect_term((open_bif.func)(&[
        binary_term(path.to_str().unwrap().as_bytes()),
        list([atom_term("write")]),
    ]));
    let ReprView::Tuple(outer) = open_reply.view() else {
        panic!("expected open to succeed");
    };
    let fd = outer[1].clone();

    let reply = expect_term((write_bif.func)(&[
        fd.clone(),
        Term::cons(Term::int(1), Term::int(2)),
    ]));
    assert_eq!(reply, tuple([atom_term("error"), atom_term("badarg")]));
    expect_term((close_bif.func)(&[fd]));
}

#[test]
fn prim_file_open_nonexistent_parent_is_enoent() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("no_such_dir").join("file.txt");

    let bif = lookup("prim_file", "open", 2);
    let modes = list([atom_term("write")]);
    let reply = expect_term((bif.func)(&[
        binary_term(path.to_str().unwrap().as_bytes()),
        modes,
    ]));

    assert_eq!(reply, tuple([atom_term("error"), atom_term("enoent")]));
}

#[test]
fn prim_file_open_exclusive_on_existing_is_eexist() {
    // OTP maps the `exclusive` mode to `O_EXCL` (`exclusive` implies write
    // intent), so opening an existing file with `[write, exclusive]` fails with
    // `{error, eexist}` (`erts/emulator/nifs/common/prim_file_nif.c:511-531`,
    // `erts/emulator/nifs/unix/unix_prim_file.c:159-161`).
    let dir = TempDir::new().unwrap();
    let path = write_fixture(&dir, "exists.txt", b"already here");

    let bif = lookup("prim_file", "open", 2);
    let modes = list([atom_term("write"), atom_term("exclusive")]);
    let reply = expect_term((bif.func)(&[
        binary_term(path.to_str().unwrap().as_bytes()),
        modes,
    ]));
    assert_eq!(reply, tuple([atom_term("error"), atom_term("eexist")]));
}

#[test]
fn prim_file_open_exclusive_creates_new_file() {
    // `exclusive` on a path that does not yet exist creates it and returns a
    // usable `#file_descriptor{}` -- O_EXCL only rejects pre-existing files.
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("fresh.txt");

    let open_bif = lookup("prim_file", "open", 2);
    let close_bif = lookup("prim_file", "close", 1);
    let modes = list([atom_term("write"), atom_term("exclusive")]);
    let reply = expect_term((open_bif.func)(&[
        binary_term(path.to_str().unwrap().as_bytes()),
        modes,
    ]));
    let ReprView::Tuple(outer) = reply.view() else {
        panic!("expected open to succeed, got {reply:?}");
    };
    assert_eq!(outer[0], atom_term("ok"), "exclusive create must succeed");
    assert!(path.exists(), "exclusive open must create the file");
    expect_term((close_bif.func)(std::slice::from_ref(&outer[1])));
}

#[test]
fn prim_file_write_to_closed_handle_is_einval() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("tmp.txt");

    let open_bif = lookup("prim_file", "open", 2);
    let write_bif = lookup("prim_file", "write", 2);
    let close_bif = lookup("prim_file", "close", 1);

    let modes = list([atom_term("write")]);
    let open_reply = expect_term((open_bif.func)(&[
        binary_term(path.to_str().unwrap().as_bytes()),
        modes,
    ]));
    let ReprView::Tuple(outer) = open_reply.view() else {
        panic!("expected open to succeed");
    };
    let fd = outer[1].clone();

    // Close first.
    expect_term((close_bif.func)(std::slice::from_ref(&fd)));

    // Write after close -- OTP's prim_file NIF `file_handle_wrapper` returns
    // `{error, einval}` for a CLOSED descriptor and `write/2` passes the tuple
    // through unchanged (`erts/preloaded/src/prim_file.erl:247-262`,
    // `erts/emulator/nifs/common/prim_file_nif.c:339-354`).
    let write_reply = expect_term((write_bif.func)(&[fd, binary_term(b"x")]));
    assert_eq!(
        write_reply,
        tuple([atom_term("error"), atom_term("einval")])
    );
}

// ---------------------------------------------------------------------------
// prim_file:read_line/1
// ---------------------------------------------------------------------------
//
// OTP contract (probed against OTP 29.0.5 via `prim_file:read_line/1`):
//   - Returns `{ok, Binary}` including the trailing `\n`.
//   - Returns `{ok, Binary}` without `\n` when at EOF before a newline.
//   - Returns `eof` immediately when at end of file.
//   - Normalises `\r\n` to `\n` (confirmed: `<<"line1\r\n">>` -> `{ok, <<"line1\n">>`).
//
// Reference: `erts/preloaded/src/prim_file.erl:206` `read_line/1`.

#[test]
fn prim_file_read_line_single_line_with_newline() {
    // OTP 29.0.5 probe:
    //   {ok,F}=prim_file:open(File,[read,raw,binary]),
    //   prim_file:read_line(F) -> {ok, <<"hello\n">>}
    let dir = TempDir::new().unwrap();
    let path = write_fixture(&dir, "single_line.txt", b"hello\n");

    let open_bif = lookup("prim_file", "open", 2);
    let modes = list([atom_term("read"), atom_term("binary")]);
    let open_reply = expect_term((open_bif.func)(&[
        binary_term(path.to_str().unwrap().as_bytes()),
        modes,
    ]));
    let ReprView::Tuple(outer) = open_reply.view() else {
        panic!("expected open to succeed, got {open_reply:?}");
    };
    let fd = outer[1].clone();

    let bif = lookup("prim_file", "read_line", 1);
    let reply = expect_term((bif.func)(&[fd]));
    assert_eq!(
        reply,
        tuple([atom_term("ok"), Term::binary(b"hello\n".to_vec())]),
        "single line: expected {{ok, <<\"hello\\n\">>}}"
    );
}

#[test]
fn prim_file_read_line_multiple_lines_in_order() {
    // Two lines; second read_line returns the second line; third returns eof.
    // OTP 29.0.5 probe:
    //   R1={ok,<<"line1\n">>}, R2={ok,<<"line2\n">>}, R3=eof
    let dir = TempDir::new().unwrap();
    let path = write_fixture(&dir, "two_lines.txt", b"line1\nline2\n");

    let open_bif = lookup("prim_file", "open", 2);
    let modes = list([atom_term("read"), atom_term("binary")]);
    let open_reply = expect_term((open_bif.func)(&[
        binary_term(path.to_str().unwrap().as_bytes()),
        modes,
    ]));
    let ReprView::Tuple(outer) = open_reply.view() else {
        panic!("expected open to succeed");
    };
    let fd = outer[1].clone();

    let bif = lookup("prim_file", "read_line", 1);
    let r1 = expect_term((bif.func)(std::slice::from_ref(&fd)));
    let r2 = expect_term((bif.func)(std::slice::from_ref(&fd)));
    let r3 = expect_term((bif.func)(std::slice::from_ref(&fd)));

    assert_eq!(
        r1,
        tuple([atom_term("ok"), Term::binary(b"line1\n".to_vec())])
    );
    assert_eq!(
        r2,
        tuple([atom_term("ok"), Term::binary(b"line2\n".to_vec())])
    );
    assert_eq!(
        r3,
        atom_term("eof"),
        "at end of file: expected bare eof atom"
    );
}

#[test]
fn prim_file_read_line_eof_on_empty_file() {
    // OTP 29.0.5 probe: prim_file:read_line on /dev/null -> eof
    let dir = TempDir::new().unwrap();
    let path = write_fixture(&dir, "empty.txt", b"");

    let open_bif = lookup("prim_file", "open", 2);
    let modes = list([atom_term("read"), atom_term("binary")]);
    let open_reply = expect_term((open_bif.func)(&[
        binary_term(path.to_str().unwrap().as_bytes()),
        modes,
    ]));
    let ReprView::Tuple(outer) = open_reply.view() else {
        panic!("expected open to succeed");
    };
    let fd = outer[1].clone();

    let bif = lookup("prim_file", "read_line", 1);
    let reply = expect_term((bif.func)(&[fd]));
    assert_eq!(
        reply,
        atom_term("eof"),
        "empty file: expected bare eof atom"
    );
}

#[test]
fn prim_file_read_line_no_trailing_newline_returns_partial() {
    // OTP 29.0.5 probe: file with no trailing newline -> {ok, <<"hello">>} then eof.
    let dir = TempDir::new().unwrap();
    let path = write_fixture(&dir, "no_newline.txt", b"hello");

    let open_bif = lookup("prim_file", "open", 2);
    let modes = list([atom_term("read"), atom_term("binary")]);
    let open_reply = expect_term((open_bif.func)(&[
        binary_term(path.to_str().unwrap().as_bytes()),
        modes,
    ]));
    let ReprView::Tuple(outer) = open_reply.view() else {
        panic!("expected open to succeed");
    };
    let fd = outer[1].clone();

    let bif = lookup("prim_file", "read_line", 1);
    let r1 = expect_term((bif.func)(std::slice::from_ref(&fd)));
    let r2 = expect_term((bif.func)(std::slice::from_ref(&fd)));

    assert_eq!(
        r1,
        tuple([atom_term("ok"), Term::binary(b"hello".to_vec())]),
        "no trailing newline: last partial line still returned as {{ok, Bin}}"
    );
    assert_eq!(r2, atom_term("eof"));
}

#[test]
fn prim_file_read_line_crlf_normalized_to_lf() {
    // OTP 29.0.5 probe: CRLF -> {ok, <<"line1\n">>} (CR stripped).
    // Reference: `prim_file.erl:239` `read_line_1/4` CRLF branch:
    //   `<<Line:CRIndex/binary, "\r\n">> -> {ok, <<Line/binary, "\n">>}`.
    let dir = TempDir::new().unwrap();
    let path = write_fixture(&dir, "crlf.txt", b"line1\r\nline2\n");

    let open_bif = lookup("prim_file", "open", 2);
    let modes = list([atom_term("read"), atom_term("binary")]);
    let open_reply = expect_term((open_bif.func)(&[
        binary_term(path.to_str().unwrap().as_bytes()),
        modes,
    ]));
    let ReprView::Tuple(outer) = open_reply.view() else {
        panic!("expected open to succeed");
    };
    let fd = outer[1].clone();

    let bif = lookup("prim_file", "read_line", 1);
    let r1 = expect_term((bif.func)(std::slice::from_ref(&fd)));
    let r2 = expect_term((bif.func)(std::slice::from_ref(&fd)));

    assert_eq!(
        r1,
        tuple([atom_term("ok"), Term::binary(b"line1\n".to_vec())]),
        "CRLF line: \\r\\n must be normalised to \\n (OTP prim_file.erl:239)"
    );
    assert_eq!(
        r2,
        tuple([atom_term("ok"), Term::binary(b"line2\n".to_vec())])
    );
}

// ---------------------------------------------------------------------------
// prim_file:read_handle_info/1,2
// ---------------------------------------------------------------------------
//
// OTP contract (probed against OTP 29.0.5):
//   prim_file:read_handle_info(Fd) -> {ok, #file_info{}} -- same shape as
//   read_file_info/1 (local time by default).
//   prim_file:read_handle_info(Fd, [{time, posix}]) -> {ok, #file_info{}} with
//   posix integer times.
//
// Reference: `erts/preloaded/src/prim_file.erl:667` `read_handle_info/1,2`.

#[test]
fn prim_file_read_handle_info_1_matches_read_file_info_1() {
    // OTP 29.0.5 probe:
    //   {ok,F}=prim_file:open(File,[read,raw]),
    //   {ok,HInfo}=prim_file:read_handle_info(F),
    //   {ok,PInfo}=prim_file:read_file_info(File),
    //   HInfo =:= PInfo -> true (modulo timing)
    // Shape: {ok, {file_info, Size, regular, _, _, _, _, _, _, _, _, _, _, _}}
    let dir = TempDir::new().unwrap();
    let path = write_fixture(&dir, "handle_info.txt", b"12345");

    let open_bif = lookup("prim_file", "open", 2);
    let modes = list([atom_term("read"), atom_term("binary")]);
    let open_reply = expect_term((open_bif.func)(&[
        binary_term(path.to_str().unwrap().as_bytes()),
        modes,
    ]));
    let ReprView::Tuple(outer) = open_reply.view() else {
        panic!("expected open to succeed");
    };
    let fd = outer[1].clone();

    let bif = lookup("prim_file", "read_handle_info", 1);
    let reply = expect_term((bif.func)(&[fd]));

    // Outer shape: {ok, {file_info, ...}}.
    let ReprView::Tuple(outer) = reply.view() else {
        panic!("expected outer ok-tuple, got {reply:?}");
    };
    assert_eq!(outer.len(), 2, "outer tuple must be 2-element");
    assert_eq!(outer[0], atom_term("ok"));

    // Inner #file_info{}: 14-element tuple with file_info tag.
    let ReprView::Tuple(info) = outer[1].view() else {
        panic!("expected file_info tuple, got {:?}", outer[1]);
    };
    assert_eq!(info.len(), 14, "#file_info{{}} must be 14 elements");
    assert_eq!(info[0], atom_term("file_info"));
    // Size field: 5 bytes.
    assert_eq!(info[1], Term::from(5i64), "size must be 5");
    // Type field: regular.
    assert_eq!(info[2], atom_term("regular"));
}

#[test]
fn prim_file_read_handle_info_2_posix_time_returns_integer_times() {
    // OTP 29.0.5 probe:
    //   prim_file:read_handle_info(F, [{time,posix}]) -> {ok, {file_info,...}}
    //   with integer mtime/atime/ctime fields.
    let dir = TempDir::new().unwrap();
    let path = write_fixture(&dir, "handle_info_posix.txt", b"hello");

    let open_bif = lookup("prim_file", "open", 2);
    let modes = list([atom_term("read"), atom_term("binary")]);
    let open_reply = expect_term((open_bif.func)(&[
        binary_term(path.to_str().unwrap().as_bytes()),
        modes,
    ]));
    let ReprView::Tuple(outer) = open_reply.view() else {
        panic!("expected open to succeed");
    };
    let fd = outer[1].clone();

    let bif = lookup("prim_file", "read_handle_info", 2);
    let opts = list([tuple([atom_term("time"), atom_term("posix")])]);
    let reply = expect_term((bif.func)(&[fd, opts]));

    let ReprView::Tuple(outer) = reply.view() else {
        panic!("expected outer ok-tuple");
    };
    assert_eq!(outer[0], atom_term("ok"));

    let ReprView::Tuple(info) = outer[1].view() else {
        panic!("expected file_info tuple");
    };
    assert_eq!(info.len(), 14);
    // Posix time: atime (index 4), mtime (5), ctime (6) must be integers.
    assert!(
        matches!(info[4].view(), ReprView::Int(_)),
        "atime must be an integer in posix mode, got {:?}",
        info[4]
    );
    assert!(
        matches!(info[5].view(), ReprView::Int(_)),
        "mtime must be an integer in posix mode, got {:?}",
        info[5]
    );
    assert!(
        matches!(info[6].view(), ReprView::Int(_)),
        "ctime must be an integer in posix mode, got {:?}",
        info[6]
    );
}

#[test]
fn prim_file_read_handle_info_2_bogus_time_on_open_fd_is_badarg() {
    // OTP 29.0.5 probe:
    //   prim_file:read_handle_info(F, [{time, bogus}]) -> {error, badarg}
    // Reference: `prim_file.erl:672-681` -- stat succeeds, adjust_times/2
    //   raises function_clause on unknown TimeType -> catch error:_ -> {error, badarg}.
    let dir = TempDir::new().unwrap();
    let path = write_fixture(&dir, "handle_info_bogus.txt", b"x");

    let open_bif = lookup("prim_file", "open", 2);
    let modes = list([atom_term("read"), atom_term("binary")]);
    let open_reply = expect_term((open_bif.func)(&[
        binary_term(path.to_str().unwrap().as_bytes()),
        modes,
    ]));
    let ReprView::Tuple(outer) = open_reply.view() else {
        panic!("expected open to succeed");
    };
    let fd = outer[1].clone();

    let bif = lookup("prim_file", "read_handle_info", 2);
    let opts = list([tuple([atom_term("time"), atom_term("bogus")])]);
    let reply = expect_term((bif.func)(&[fd, opts]));
    assert_eq!(
        reply,
        tuple([atom_term("error"), atom_term("badarg")]),
        "bogus time atom on open fd must yield {{error, badarg}}"
    );
}

#[cfg(unix)]
#[test]
fn prim_file_read_handle_info_1_describes_an_open_unlinked_file() {
    // OTP's efile_read_handle_info calls fstat(2), so the open file remains
    // inspectable after unlink(2). Its directory link count has reached zero.
    let dir = TempDir::new().unwrap();
    let path = write_fixture(&dir, "open_then_unlinked.txt", b"still open");
    let fd = open_read_handle(&path);
    fs::remove_file(&path).expect("unlink while handle remains open");

    let reply = expect_term((lookup("prim_file", "read_handle_info", 1).func)(&[fd]));
    let ReprView::Tuple(outer) = reply.view() else {
        panic!("expected outer ok tuple, got {reply:?}");
    };
    assert_eq!(outer[0], atom_term("ok"));
    let ReprView::Tuple(info) = outer[1].view() else {
        panic!("expected #file_info{{}}, got {:?}", outer[1]);
    };
    assert_eq!(info[1], Term::from(10i64), "size");
    assert_eq!(info[2], atom_term("regular"), "type");
    assert_eq!(info[8], Term::from(0i64), "links after unlink");
}

#[cfg(unix)]
#[test]
fn prim_file_read_handle_info_2_bad_time_after_unlinked_fstat_is_badarg() {
    // The direct handle stat must succeed before OTP's unknown time format is
    // translated to `{error,badarg}`. A path-based stat would incorrectly
    // return `enoent` after this unlink.
    let dir = TempDir::new().unwrap();
    let path = write_fixture(&dir, "unlinked_bad_time.txt", b"x");
    let fd = open_read_handle(&path);
    fs::remove_file(&path).expect("unlink while handle remains open");

    let reply = expect_term((lookup("prim_file", "read_handle_info", 2).func)(&[
        fd,
        list([tuple([atom_term("time"), atom_term("bogus")])]),
    ]));
    assert_eq!(reply, tuple([atom_term("error"), atom_term("badarg")]));
}

#[test]
fn prim_file_read_handle_info_closed_handle_is_einval_before_time_conversion() {
    let dir = TempDir::new().unwrap();
    let path = write_fixture(&dir, "closed_handle.txt", b"x");
    let fd = open_read_handle(&path);
    let close_reply = expect_term((lookup("prim_file", "close", 1).func)(
        std::slice::from_ref(&fd),
    ));
    assert_eq!(close_reply, atom_term("ok"));

    let valid = expect_term((lookup("prim_file", "read_handle_info", 1).func)(
        std::slice::from_ref(&fd),
    ));
    assert_eq!(valid, tuple([atom_term("error"), atom_term("einval")]));

    let bad_time = expect_term((lookup("prim_file", "read_handle_info", 2).func)(&[
        fd,
        list([tuple([atom_term("time"), atom_term("bogus")])]),
    ]));
    assert_eq!(
        bad_time,
        tuple([atom_term("error"), atom_term("einval")]),
        "closed handle error wins before bad time conversion"
    );
}

#[test]
fn prim_file_read_handle_info_malformed_fd_is_a_badarg_value() {
    // `read_handle_info_1/2` wraps fd extraction in `try ... catch error:_`,
    // so malformed descriptors return a value rather than raising.
    let malformed = atom_term("not_a_file_descriptor");
    let expected = tuple([atom_term("error"), atom_term("badarg")]);

    let arity_one = expect_term((lookup("prim_file", "read_handle_info", 1).func)(
        std::slice::from_ref(&malformed),
    ));
    assert_eq!(arity_one, expected);

    let arity_two = expect_term((lookup("prim_file", "read_handle_info", 2).func)(&[
        malformed,
        Term::nil(),
    ]));
    assert_eq!(arity_two, expected);
}

#[test]
fn prim_file_read_handle_info_2_non_list_opts_precede_malformed_fd() {
    // `proplist_get_value/3` is evaluated before entering
    // `read_handle_info_1/2`'s try/catch. A non-list therefore raises
    // function_clause before the malformed handle can become `{error,badarg}`.
    let outcome = (lookup("prim_file", "read_handle_info", 2).func)(&[
        atom_term("not_a_file_descriptor"),
        atom_term("not_a_list"),
    ]);
    let exc = outcome
        .into_sync_result()
        .expect_err("non-list opts must raise before inspecting the fd");
    assert_eq!(exc.value, atom_term("function_clause"));
}

// ---------------------------------------------------------------------------
// prim_file:altname/1
// ---------------------------------------------------------------------------
//
// OTP contract (probed against OTP 29.0.5):
//   prim_file:altname(Path) -> {error, enotsup}
// This is the Windows 8.3 short name; on Linux it is always enotsup.
// Reference: `erts/preloaded/src/prim_file.erl:842` `altname/1` ->
//   `altname_nif/1` -- on Linux the NIF returns ENOTSUP.

#[test]
fn prim_file_altname_returns_enotsup_on_linux() {
    // OTP 29.0.5 probe:
    //   prim_file:altname("/etc/hostname") -> {error, enotsup}
    let bif = lookup("prim_file", "altname", 1);
    let reply = expect_term((bif.func)(&[binary_term(b"/etc/hostname")]));
    assert_eq!(
        reply,
        tuple([atom_term("error"), atom_term("enotsup")]),
        "prim_file:altname/1 must return {{error, enotsup}} on Linux (OTP 29.0.5 probed)"
    );
}

#[test]
fn prim_file_altname_on_nonexistent_path_still_enotsup() {
    // Linux altname NIF returns enotsup unconditionally (does not stat the path).
    // OTP 29.0.5: prim_file:altname("/no/such/path") -> {error, enotsup}
    let bif = lookup("prim_file", "altname", 1);
    let reply = expect_term((bif.func)(&[binary_term(b"/no/such/path")]));
    assert_eq!(reply, tuple([atom_term("error"), atom_term("enotsup")]));
}

#[test]
fn prim_file_open_append_mode_appends() {
    let dir = TempDir::new().unwrap();
    let path = write_fixture(&dir, "append_stream.txt", b"initial");

    let open_bif = lookup("prim_file", "open", 2);
    let write_bif = lookup("prim_file", "write", 2);
    let close_bif = lookup("prim_file", "close", 1);

    let modes = list([atom_term("append")]);
    let open_reply = expect_term((open_bif.func)(&[
        binary_term(path.to_str().unwrap().as_bytes()),
        modes,
    ]));
    let ReprView::Tuple(outer) = open_reply.view() else {
        panic!("expected open to succeed");
    };
    let fd = outer[1].clone();

    expect_term((write_bif.func)(&[fd.clone(), binary_term(b"_appended")]));
    expect_term((close_bif.func)(&[fd]));

    assert_eq!(fs::read(&path).unwrap(), b"initial_appended");
}

// ---------------------------------------------------------------------------
// Embedded NUL in a filename
//
// Both of C BEAM's filename encoders reject a name containing a zero byte: the
// charlist walk bails on a zero code point (`erl_unicode.c:2313-2316`) and the
// binary path scans the bytes (`erl_unicode.c:2667-2668`). Probed on OTP
// 29.0.5:
//
//   prim_file:read_file(<<"foo\0bar">>)    -> {error, badarg}
//   prim_file:read_file("foo\0bar")        -> {error, badarg}
//   prim_file:list_dir("foo\0bar")         -> {error, badarg}
//   file:read_file_info("foo\0bar")        -> {error, badarg}
//   prim_file:internal_name2native("f\0o") -> error:badarg (raise)
//
// Accepting the NUL would hand the kernel a name silently truncated at the
// zero byte, so a read of `<<"secret\0decoy">>` would open `secret`.
// ---------------------------------------------------------------------------

#[test]
fn prim_file_path_bifs_reject_an_embedded_nul_byte() {
    let want = tuple([atom_term("error"), atom_term("badarg")]);

    // Both accepted name shapes carry the NUL: a binary and a charlist.
    for name in [
        binary_term(b"foo\0bar"),
        list("foo\0bar".bytes().map(|b| Term::from(b as i64))),
    ] {
        for (module, function, arity) in [
            ("prim_file", "read_file", 1),
            ("prim_file", "read_file_info", 1),
            ("prim_file", "read_link_info", 1),
            ("prim_file", "del_dir", 1),
            ("prim_file", "delete", 1),
            ("prim_file", "make_dir", 1),
            ("prim_file", "set_cwd", 1),
        ] {
            let bif = lookup(module, function, arity);
            let reply = expect_term((bif.func)(std::slice::from_ref(&name)));
            assert_eq!(
                reply, want,
                "{module}:{function}/{arity} on a NUL-bearing name must yield \
                 {{error, badarg}}"
            );
        }

        assert_eq!(
            call_list_dir(name.clone()),
            want,
            "prim_file:list_dir/1 on a NUL-bearing name must yield {{error, badarg}}"
        );
    }
}

#[test]
fn prim_file_open_rejects_an_embedded_nul_byte() {
    let bif = lookup("prim_file", "open", 2);
    let reply = expect_term((bif.func)(&[
        binary_term(b"foo\0bar"),
        list([atom_term("read")]),
    ]));
    assert_eq!(reply, tuple([atom_term("error"), atom_term("badarg")]));
}

// ---------------------------------------------------------------------------
// Handle operations on a non-descriptor argument
//
// `prim_file`'s handle operations reach the descriptor through `get_fd_data/1`,
// whose only clause heads on `#file_descriptor{}`. `function_clause` is not
// caught by the surrounding `catch error:badarg`, so it reaches the caller.
// Probed on OTP 29.0.5, every one of these raises `error:function_clause`:
//
//   prim_file:read(foo, 10) / position(foo, bof) / truncate(foo) / close(foo)
//   prim_file:read_line(foo) / sync(foo) / datasync(foo) / advise(foo,0,0,normal)
//   prim_file:allocate(foo,0,1) / pread(foo,0,1) / pwrite(foo,0,<<1>>)
//   prim_file:write(foo,<<1>>)
//
// `{error, badarg}` is the `file` module's wrapper answer (`file:close(foo)`),
// not `prim_file`'s.
// ---------------------------------------------------------------------------

#[test]
fn prim_file_handle_bifs_raise_function_clause_on_a_non_descriptor() {
    let bad = || atom_term("foo");
    for (module, function, arity, args) in [
        ("prim_file", "read", 2, vec![bad(), Term::from(10_i64)]),
        ("prim_file", "position", 2, vec![bad(), atom_term("bof")]),
        ("prim_file", "truncate", 1, vec![bad()]),
        ("prim_file", "close", 1, vec![bad()]),
        ("prim_file", "read_line", 1, vec![bad()]),
        ("prim_file", "sync", 1, vec![bad()]),
        ("prim_file", "datasync", 1, vec![bad()]),
        (
            "prim_file",
            "advise",
            4,
            vec![
                bad(),
                Term::from(0_i64),
                Term::from(0_i64),
                atom_term("normal"),
            ],
        ),
        (
            "prim_file",
            "allocate",
            3,
            vec![bad(), Term::from(0_i64), Term::from(1_i64)],
        ),
        (
            "prim_file",
            "pread",
            3,
            vec![bad(), Term::from(0_i64), Term::from(1_i64)],
        ),
        (
            "prim_file",
            "pwrite",
            3,
            vec![bad(), Term::from(0_i64), binary_term(b"x")],
        ),
        ("prim_file", "write", 2, vec![bad(), binary_term(b"x")]),
    ] {
        let bif = lookup(module, function, arity);
        match (bif.func)(&args) {
            NativeOutcome::Except(exc) => assert!(
                format!("{exc:?}").contains("function_clause"),
                "{module}:{function}/{arity} on a non-descriptor must raise \
                 function_clause, got {exc:?}"
            ),
            other => {
                panic!("{module}:{function}/{arity} on a non-descriptor must raise, got {other:?}")
            }
        }
    }
}
