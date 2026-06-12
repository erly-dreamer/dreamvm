//! Behavioural tests for `os:cmd/{1,2}`, `os:type/0`, and `os:getpid/0`.
//!
//! All tests run only on Unix (Linux / macOS), where `sh` is guaranteed.
//! Windows is excluded via `#[cfg(unix)]`.
//!
//! OTP sources consulted:
//! - `lib/kernel/src/os.erl:521-621` -- `cmd/1`, `cmd/2`, `do_cmd/2`
//! - `lib/kernel/src/os.erl:383-384` -- `type/0`
//! - `lib/kernel/src/os.erl:153-155` -- `getpid/0`

use dreamvm_bif_erlang::BifTable;
use dreamvm_term::{ReprOwned, Term};
use erly_symbols::Atom;

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn atom_term(name: &str) -> Term {
    Term::atom(Atom::from_utf8(name.as_bytes()).expect("valid atom"))
}

fn nil() -> Term {
    Term::nil()
}

fn charlist(s: &str) -> Term {
    let mut acc = nil();
    for ch in s.chars().rev() {
        acc = Term::cons(Term::from(ch as i64), acc);
    }
    acc
}

fn map_term(pairs: Vec<(Term, Term)>) -> Term {
    Term::map_from_sorted_map(dreamvm_term::SortedMap::new(pairs))
}

fn call_os(table: &BifTable, func: &str, args: &[Term]) -> Result<Term, dreamvm_error::Exception> {
    let bif_ref = table
        .lookup("os", func, args.len() as u32)
        .unwrap_or_else(|| panic!("os:{func}/{} not registered", args.len()));
    table.dispatch(bif_ref, args).map(|br| match br {
        dreamvm_error::BifReturn::Term(t) => t,
        dreamvm_error::BifReturn::Trap(_) => {
            unreachable!(
                "test BIF unexpectedly returned Trap -- non-trapping BIFs only in this test"
            )
        }
        dreamvm_error::BifReturn::ApplyFunCall { .. } => {
            unreachable!("not an HO BIF -- ApplyFunCall is impossible here")
        }
    })
}

/// Flatten a proper charlist into a Rust String. Returns None if the term
/// is not a proper charlist of non-negative integer codepoints.
fn flatten_charlist(t: &Term) -> Option<String> {
    let mut out = String::new();
    let mut cur = t.clone();
    loop {
        match cur.into_repr_owned() {
            ReprOwned::Nil => return Some(out),
            ReprOwned::Cons(cell_h, cell_t) => {
                let (head, tail) = (cell_h, cell_t);
                let n = match head.into_repr_owned() {
                    ReprOwned::Int(n) => n,
                    _ => return None,
                };
                out.push(char::from_u32(n as u32)?);
                cur = tail;
            }
            _ => return None,
        }
    }
}

// ---------------------------------------------------------------------------
// os:cmd/1
// ---------------------------------------------------------------------------

/// Basic smoke test: `os:cmd("echo hello")` returns a charlist containing
/// "hello\n". The newline matches OTP behaviour (shell echo appends it).
#[cfg(unix)]
#[test]
fn cmd_1_echo_hello_returns_charlist_with_newline() {
    let t = BifTable::new();
    let got = call_os(&t, "cmd", &[charlist("echo hello")]).expect("cmd/1");
    let s = flatten_charlist(&got).expect("cmd result must be a charlist");
    assert_eq!(s, "hello\n");
}

/// `os:cmd("echo hello")` accepts binary command argument.
#[cfg(unix)]
#[test]
fn cmd_1_binary_command_arg_is_accepted() {
    let t = BifTable::new();
    let cmd = Term::binary(b"echo binary".to_vec());
    let got = call_os(&t, "cmd", &[cmd]).expect("cmd/1 with binary");
    let s = flatten_charlist(&got).expect("charlist");
    assert_eq!(s, "binary\n");
}

/// `os:cmd("echo hello")` accepts atom command argument (OTP os_command() type
/// includes `atom()`).
#[cfg(unix)]
#[test]
fn cmd_1_atom_command_arg_is_accepted() {
    // The atom `pwd` exists as a valid shell command.
    let t = BifTable::new();
    let cmd = atom_term("pwd");
    let got = call_os(&t, "cmd", &[cmd]).expect("cmd/1 with atom");
    let s = flatten_charlist(&got).expect("charlist");
    // pwd returns a path ending in newline; just check it is non-empty.
    assert!(!s.is_empty(), "pwd output must be non-empty");
    assert!(s.ends_with('\n'), "pwd output must end with newline");
}

/// Stderr is merged into the output (OTP: `stderr_to_stdout` port option).
#[cfg(unix)]
#[test]
fn cmd_1_stderr_merged_into_output() {
    let t = BifTable::new();
    // Write to stderr via the shell; OTP merges it.
    let got = call_os(&t, "cmd", &[charlist("echo err >&2")]).expect("cmd/1 stderr");
    let s = flatten_charlist(&got).expect("charlist");
    assert_eq!(s, "err\n");
}

/// Empty command string returns empty charlist (the shell exits immediately).
#[cfg(unix)]
#[test]
fn cmd_1_empty_command_returns_empty_charlist() {
    let t = BifTable::new();
    let got = call_os(&t, "cmd", &[charlist("")]).expect("cmd/1 empty");
    // Empty output: the result should be Nil.
    assert_eq!(got, nil());
}

/// Non-string argument raises error:badarg.
#[cfg(unix)]
#[test]
fn cmd_1_integer_arg_is_badarg() {
    let t = BifTable::new();
    let err = call_os(&t, "cmd", &[Term::from(42i64)]).expect_err("integer must be badarg");
    assert_eq!(err.class, dreamvm_error::Class::Error);
}

// ---------------------------------------------------------------------------
// os:cmd/2
// ---------------------------------------------------------------------------

/// `os:cmd/2` with empty options map behaves like `os:cmd/1`.
#[cfg(unix)]
#[test]
fn cmd_2_empty_opts_behaves_like_cmd_1() {
    let t = BifTable::new();
    let opts = map_term(vec![]);
    let got = call_os(&t, "cmd", &[charlist("echo same"), opts]).expect("cmd/2");
    let s = flatten_charlist(&got).expect("charlist");
    assert_eq!(s, "same\n");
}

/// `{max_size, N}` truncates output to N bytes.
#[cfg(unix)]
#[test]
fn cmd_2_max_size_truncates_output() {
    let t = BifTable::new();
    let opts = map_term(vec![(atom_term("max_size"), Term::from(3i64))]);
    // "hello\n" is 6 bytes; max_size 3 should give "hel".
    let got = call_os(&t, "cmd", &[charlist("echo hello"), opts]).expect("cmd/2 max_size");
    let s = flatten_charlist(&got).expect("charlist");
    assert_eq!(s, "hel");
}

/// `{max_size, infinity}` is the default -- no truncation.
#[cfg(unix)]
#[test]
fn cmd_2_max_size_infinity_is_no_cap() {
    let t = BifTable::new();
    let opts = map_term(vec![(atom_term("max_size"), atom_term("infinity"))]);
    let got = call_os(&t, "cmd", &[charlist("echo world"), opts]).expect("cmd/2 infinity");
    let s = flatten_charlist(&got).expect("charlist");
    assert_eq!(s, "world\n");
}

/// `{return, binary}` returns a binary instead of a charlist.
#[cfg(unix)]
#[test]
fn cmd_2_return_binary_yields_binary_term() {
    let t = BifTable::new();
    let opts = map_term(vec![(atom_term("return"), atom_term("binary"))]);
    let got = call_os(&t, "cmd", &[charlist("echo binout"), opts]).expect("cmd/2 return binary");
    match got.into_repr_owned() {
        ReprOwned::Binary(b) => {
            assert_eq!(b.as_slice(), b"binout\n");
        }
        other => panic!("expected Binary, got {other:?}"),
    }
}

/// `{return, list}` (explicit) returns a charlist.
#[cfg(unix)]
#[test]
fn cmd_2_return_list_yields_charlist() {
    let t = BifTable::new();
    let opts = map_term(vec![(atom_term("return"), atom_term("list"))]);
    let got = call_os(&t, "cmd", &[charlist("echo listout"), opts]).expect("cmd/2 return list");
    let s = flatten_charlist(&got).expect("charlist");
    assert_eq!(s, "listout\n");
}

/// Non-map opts arg is badarg.
#[cfg(unix)]
#[test]
fn cmd_2_non_map_opts_is_badarg() {
    let t = BifTable::new();
    let err = call_os(&t, "cmd", &[charlist("echo x"), charlist("not_a_map")]).expect_err("badarg");
    assert_eq!(err.class, dreamvm_error::Class::Error);
}

/// Unknown opts key is badarg.
#[cfg(unix)]
#[test]
fn cmd_2_unknown_opts_key_is_badarg() {
    let t = BifTable::new();
    let opts = map_term(vec![(atom_term("unknown_key"), atom_term("val"))]);
    let err = call_os(&t, "cmd", &[charlist("echo x"), opts]).expect_err("unknown key badarg");
    assert_eq!(err.class, dreamvm_error::Class::Error);
}

// ---------------------------------------------------------------------------
// os:type/0
// ---------------------------------------------------------------------------

/// On Linux, `os:type/0` returns `{unix, linux}`.
#[cfg(target_os = "linux")]
#[test]
fn type_0_returns_unix_linux_on_linux() {
    let t = BifTable::new();
    let got = call_os(&t, "type", &[]).expect("type/0");
    match got.into_repr_owned() {
        ReprOwned::Tuple(elems) if elems.len() == 2 => {
            let family = match elems[0].clone().into_repr_owned() {
                ReprOwned::Atom(a) => a.atom().as_str().to_owned(),
                other => panic!("expected atom for family, got {other:?}"),
            };
            let name = match elems[1].clone().into_repr_owned() {
                ReprOwned::Atom(a) => a.atom().as_str().to_owned(),
                other => panic!("expected atom for name, got {other:?}"),
            };
            assert_eq!(family, "unix");
            assert_eq!(name, "linux");
        }
        other => panic!("expected 2-tuple, got {other:?}"),
    }
}

/// On macOS, `os:type/0` returns `{unix, darwin}`.
#[cfg(target_os = "macos")]
#[test]
fn type_0_returns_unix_darwin_on_macos() {
    let t = BifTable::new();
    let got = call_os(&t, "type", &[]).expect("type/0");
    match got.into_repr_owned() {
        ReprOwned::Tuple(elems) if elems.len() == 2 => {
            let family = match elems[0].clone().into_repr_owned() {
                ReprOwned::Atom(a) => a.atom().as_str().to_owned(),
                other => panic!("expected atom for family, got {other:?}"),
            };
            let name = match elems[1].clone().into_repr_owned() {
                ReprOwned::Atom(a) => a.atom().as_str().to_owned(),
                other => panic!("expected atom for name, got {other:?}"),
            };
            assert_eq!(family, "unix");
            assert_eq!(name, "darwin");
        }
        other => panic!("expected 2-tuple, got {other:?}"),
    }
}

/// On any unix, `os:type/0` returns `{unix, OsAtom}` where OsAtom is non-empty.
/// This complements the platform-specific tests above.
#[cfg(unix)]
#[test]
fn type_0_returns_unix_family_tuple_on_unix() {
    let t = BifTable::new();
    let got = call_os(&t, "type", &[]).expect("type/0");
    match got.into_repr_owned() {
        ReprOwned::Tuple(elems) if elems.len() == 2 => {
            let family = match elems[0].clone().into_repr_owned() {
                ReprOwned::Atom(a) => a.atom().as_str().to_owned(),
                other => panic!("expected atom for family, got {other:?}"),
            };
            let name = match elems[1].clone().into_repr_owned() {
                ReprOwned::Atom(a) => a.atom().as_str().to_owned(),
                other => panic!("expected atom for name, got {other:?}"),
            };
            // On all unix variants, family must be "unix".
            assert_eq!(family, "unix", "unix family must be `unix`");
            assert!(!name.is_empty(), "os name atom must be non-empty");
        }
        other => panic!("expected 2-tuple from os:type/0, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// os:getpid/0
// ---------------------------------------------------------------------------

/// `os:getpid/0` returns a non-empty charlist of decimal digits.
///
/// OTP spec: `Value :: string()` where the string is the decimal PID.
/// OTP source: `lib/kernel/src/os.erl:153-155`.
#[test]
fn getpid_0_returns_decimal_charlist() {
    let t = BifTable::new();
    let got = call_os(&t, "getpid", &[]).expect("getpid/0");
    let s = flatten_charlist(&got).expect("getpid must return a charlist");
    assert!(!s.is_empty(), "PID charlist must be non-empty");
    assert!(
        s.chars().all(|c| c.is_ascii_digit()),
        "PID charlist must contain only decimal digits, got {s:?}"
    );
}

/// The PID in the charlist matches the actual OS process ID as observed
/// by `std::process::id()`.
#[test]
fn getpid_0_matches_std_process_id() {
    let t = BifTable::new();
    let got = call_os(&t, "getpid", &[]).expect("getpid/0");
    let s = flatten_charlist(&got).expect("charlist");
    let pid_from_bif: u32 = s.parse().expect("PID must be a valid u32");
    assert_eq!(
        pid_from_bif,
        std::process::id(),
        "os:getpid/0 must return the current process PID"
    );
}
