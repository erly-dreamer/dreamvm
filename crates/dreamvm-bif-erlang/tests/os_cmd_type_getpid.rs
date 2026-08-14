//! Behavioural tests for `os:cmd/{1,2}`, `os:type/0`, `os:getpid/0`,
//! `os:version/0`, and `os:perf_counter/{0,1}`.
//!
//! All tests run only on Unix (Linux / macOS), where `sh` is guaranteed.
//! Windows is excluded via `#[cfg(unix)]`.
//!
//! Behaviour is pinned against OTP 29.0.5 (the `mise.toml` oracle); the
//! `os:cmd` option set is exactly `max_size` + `exception_on_failure` (there
//! is no `return => binary`), unknown keys are ignored, and the command runs
//! under an absolute `/bin/sh` wrapped as `(<cmd>\n) </dev/null` with stdin
//! closed. The wrapper's EOT frame bounds the output read independently of
//! pipe closure, and both output streams share the same pipe.
//!
//! OTP sources consulted:
//! - `lib/kernel/src/os.erl:521-621` -- `cmd/1`, `cmd/2`, `do_cmd/2`
//! - `lib/kernel/src/os.erl::mk_cmd/3` -- shell wrapping + stdin redirect
//! - `lib/kernel/src/os.erl::get_option/3` -- option semantics
//! - `lib/kernel/src/os.erl:383-384` -- `type/0`
//! - `lib/kernel/src/os.erl:153-155` -- `getpid/0`
//! - `lib/kernel/src/os.erl:401-402` -- `version/0` (delegates to `erlang:system_info(os_version)`)
//! - `erts/emulator/sys/unix/sys.c::os_version` -- three successive `get_number` calls
//! - `lib/kernel/src/os.erl:263-269` -- `perf_counter/{0,1}` (NIF stubs; same source as monotonic time)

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
    table.dispatch(bif_ref, args).into_sync_result()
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

/// A binary is **not** a command. `os_command()` is `atom() | io_lib:chars()`,
/// and `io_lib:chars()` has no binary alternative, so `validate1/1` has no
/// clause for one. Verified against OTP 29.0.5: `os:cmd(<<"echo bin">>)`
/// raises `error:badarg` with `*** argument 1: not a list of characters`.
/// DREAM used to accept it, which was leniency, not compatibility.
#[cfg(unix)]
#[test]
fn cmd_1_binary_command_arg_is_badarg() {
    let t = BifTable::new();
    let cmd = Term::binary(b"echo binary".to_vec());
    let err = call_os(&t, "cmd", &[cmd]).expect_err("a binary command must be badarg");
    assert_eq!(err.class, dreamvm_error::Class::Error);
}

/// A binary *inside* the list is rejected the same way: `validate2/1` has no
/// binary clause either. Verified against OTP 29.0.5:
/// `os:cmd(["echo ", <<"nested">>])` raises `error:badarg`.
#[cfg(unix)]
#[test]
fn cmd_1_nested_binary_is_badarg() {
    let t = BifTable::new();
    let cmd = Term::cons(
        charlist("echo "),
        Term::cons(Term::binary(b"nested".to_vec()), nil()),
    );
    let err = call_os(&t, "cmd", &[cmd]).expect_err("a nested binary must be badarg");
    assert_eq!(err.class, dreamvm_error::Class::Error);
}

/// `io_lib:chars()` is a **deep** list, so `os:cmd` flattens it. This is the
/// shape `shell_test_lib:tmux/1` builds, and rejecting it cost every case of
/// `io_ansi_SUITE`. Verified against OTP 29.0.5: `os:cmd(["echo ", "hi"])`
/// returns `"hi\n"`.
#[cfg(unix)]
#[test]
fn cmd_1_deep_charlist_is_flattened() {
    let t = BifTable::new();
    let cmd = Term::cons(charlist("echo "), Term::cons(charlist("hi"), nil()));
    let got = call_os(&t, "cmd", &[cmd]).expect("cmd/1 with a deep list");
    assert_eq!(flatten_charlist(&got).expect("charlist"), "hi\n");
}

/// Nesting is arbitrarily deep and `[]` may appear anywhere as an empty
/// segment. Verified against OTP 29.0.5:
/// `os:cmd([[],["echo"],[[" "]],["de",["ep"]]])` returns `"deep\n"`.
#[cfg(unix)]
#[test]
fn cmd_1_arbitrary_nesting_and_empty_segments() {
    let t = BifTable::new();
    let cmd = Term::cons(
        nil(),
        Term::cons(
            charlist("echo"),
            Term::cons(
                Term::cons(charlist(" "), nil()),
                Term::cons(
                    Term::cons(charlist("de"), Term::cons(charlist("ep"), nil())),
                    nil(),
                ),
            ),
        ),
    );
    let got = call_os(&t, "cmd", &[cmd]).expect("cmd/1 with nested segments");
    assert_eq!(flatten_charlist(&got).expect("charlist"), "deep\n");
}

/// Trailing zero codepoints are stripped (`string:trim(List, trailing, [0])`),
/// but a zero followed by a non-zero has no `validate3/1` clause. Verified
/// against OTP 29.0.5: `os:cmd("echo t\0\0")` returns `"t\n"` and
/// `os:cmd("echo a\0b")` raises `error:badarg`.
#[cfg(unix)]
#[test]
fn cmd_1_trailing_zeros_trimmed_interior_zero_is_badarg() {
    let t = BifTable::new();
    let got = call_os(&t, "cmd", &[charlist("echo t\0\0")]).expect("trailing zeros are trimmed");
    assert_eq!(flatten_charlist(&got).expect("charlist"), "t\n");

    let err = call_os(&t, "cmd", &[charlist("echo a\0b")])
        .expect_err("a zero followed by a non-zero must be badarg");
    assert_eq!(err.class, dreamvm_error::Class::Error);
}

/// An improper list has no clause in either walk. Verified against OTP 29.0.5:
/// `os:cmd([$e,$c,$h,$o|foo])` raises `error:badarg`.
#[cfg(unix)]
#[test]
fn cmd_1_improper_list_is_badarg() {
    let t = BifTable::new();
    let cmd = Term::cons(Term::from(i64::from(b'e')), atom_term("foo"));
    let err = call_os(&t, "cmd", &[cmd]).expect_err("an improper list must be badarg");
    assert_eq!(err.class, dreamvm_error::Class::Error);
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

/// Empty command string yields a shell syntax error, not an empty charlist.
///
/// OTP wraps the command in a subshell `(<cmd>\n) </dev/null`; an empty body
/// makes `(\n)` an empty subshell, which the shell reports as a syntax error.
/// That diagnostic (merged from stderr) is the command output -- so the result
/// is a non-empty charlist, matching C BEAM. Verified against OTP 29.0.5:
/// `os:cmd("")` returns `"/bin/sh: line 2: syntax error ..."`.
#[cfg(unix)]
#[test]
fn cmd_1_empty_command_yields_syntax_error_output() {
    let t = BifTable::new();
    let got = call_os(&t, "cmd", &[charlist("")]).expect("cmd/1 empty");
    let s = flatten_charlist(&got).expect("charlist");
    assert!(
        s.contains("syntax error"),
        "empty command must produce a shell syntax error, got {s:?}"
    );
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

/// `{max_size, N}` bounds the read and returns at most N bytes.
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

/// There is NO `return => binary` option. OTP's `os_command_opts/0` only
/// defines `max_size` and `exception_on_failure`; an unrecognised key (here
/// `return`) is silently ignored and the result is always a charlist.
///
/// Verified against OTP 29.0.5: `os:cmd("echo x", #{return => binary})` returns
/// the list `"x\n"`, not a binary.
#[cfg(unix)]
#[test]
fn cmd_2_return_key_is_ignored_result_is_always_a_list() {
    let t = BifTable::new();
    let opts = map_term(vec![(atom_term("return"), atom_term("binary"))]);
    let got = call_os(&t, "cmd", &[charlist("echo binout"), opts]).expect("cmd/2");
    let s = flatten_charlist(&got).expect("result must be a charlist, not a binary");
    assert_eq!(s, "binout\n");
}

/// Non-map opts arg is badarg (OTP's `get_option/3` `_ -> throw(badopt)` arm).
#[cfg(unix)]
#[test]
fn cmd_2_non_map_opts_is_badarg() {
    let t = BifTable::new();
    let err = call_os(&t, "cmd", &[charlist("echo x"), charlist("not_a_map")]).expect_err("badarg");
    assert_eq!(err.class, dreamvm_error::Class::Error);
}

/// An unknown opts key is silently ignored, NOT rejected with badarg.
///
/// OTP's `get_option(Opt, Options, Default)` matches any map (`#{}`) and falls
/// back to the default when a key is absent, so an unrecognised key never
/// raises. Verified against OTP 29.0.5: `os:cmd("echo x", #{bogus => 1})`
/// returns `"x\n"`.
#[cfg(unix)]
#[test]
fn cmd_2_unknown_opts_key_is_ignored() {
    let t = BifTable::new();
    let opts = map_term(vec![(atom_term("unknown_key"), atom_term("val"))]);
    let got = call_os(&t, "cmd", &[charlist("echo kept"), opts]).expect("unknown key ignored");
    let s = flatten_charlist(&got).expect("charlist");
    assert_eq!(s, "kept\n");
}

/// `exception_on_failure => true` raises `error({command_failed, Result, Exit})`
/// on a non-zero exit, where `Result` is the captured (stderr-merged) output.
///
/// Verified against OTP 29.0.5:
/// `os:cmd("echo out; exit 7", #{exception_on_failure => true})` raises
/// `error({command_failed, "out\n", 7})`.
#[cfg(unix)]
#[test]
fn cmd_2_exception_on_failure_raises_command_failed() {
    let t = BifTable::new();
    let opts = map_term(vec![(atom_term("exception_on_failure"), atom_term("true"))]);
    let err = call_os(&t, "cmd", &[charlist("echo out; exit 7"), opts])
        .expect_err("non-zero exit must raise");
    assert_eq!(err.class, dreamvm_error::Class::Error);
    match err.value.into_repr_owned() {
        ReprOwned::Tuple(elems) if elems.len() == 3 => {
            match elems[0].clone().into_repr_owned() {
                ReprOwned::Atom(a) => assert_eq!(a.atom().as_str(), "command_failed"),
                other => panic!("expected command_failed atom, got {other:?}"),
            }
            let result = flatten_charlist(&elems[1]).expect("Result must be a charlist");
            assert_eq!(result, "out\n");
            match elems[2].clone().into_repr_owned() {
                ReprOwned::Int(n) => assert_eq!(n, 7),
                other => panic!("expected exit code int, got {other:?}"),
            }
        }
        other => panic!("expected {{command_failed, Result, Exit}} tuple, got {other:?}"),
    }
}

/// `exception_on_failure => true` returns the output normally on a zero exit.
#[cfg(unix)]
#[test]
fn cmd_2_exception_on_failure_returns_output_on_success() {
    let t = BifTable::new();
    let opts = map_term(vec![(atom_term("exception_on_failure"), atom_term("true"))]);
    let got = call_os(&t, "cmd", &[charlist("echo ok"), opts]).expect("zero exit returns output");
    let s = flatten_charlist(&got).expect("charlist");
    assert_eq!(s, "ok\n");
}

/// A command that exits non-zero still returns its output; the exit code is
/// discarded (OTP does not surface it without `exception_on_failure`).
///
/// Verified against OTP 29.0.5: `os:cmd("echo out; exit 3")` returns `"out\n"`.
#[cfg(unix)]
#[test]
fn cmd_1_nonzero_exit_still_returns_output() {
    let t = BifTable::new();
    let got = call_os(&t, "cmd", &[charlist("echo out; exit 3")]).expect("cmd/1 nonzero");
    let s = flatten_charlist(&got).expect("charlist");
    assert_eq!(s, "out\n");
}

/// Output larger than a pipe buffer (>64KB) is returned in full, not truncated
/// at the OS pipe boundary. Exercises the port read loop equivalent.
#[cfg(unix)]
#[test]
fn cmd_1_large_output_over_64k_is_returned_in_full() {
    let t = BifTable::new();
    // 100000 'a' bytes, no newlines, deterministic length.
    let got = call_os(
        &t,
        "cmd",
        &[charlist("yes a | tr -d '\\n' | head -c 100000")],
    )
    .expect("cmd/1 large output");
    let s = flatten_charlist(&got).expect("charlist");
    assert_eq!(s.len(), 100000, "all 100000 bytes must be returned");
    assert!(s.chars().all(|c| c == 'a'), "output must be all 'a'");
}

/// The command's stdin is closed (`</dev/null`), so a command that reads stdin
/// gets EOF immediately and terminates instead of blocking on an inherited
/// descriptor. OTP closes stdin via the same `</dev/null` redirect in mk_cmd.
#[cfg(unix)]
#[test]
fn cmd_1_stdin_is_closed_so_reading_commands_terminate() {
    let t = BifTable::new();
    // `cat` with closed stdin reads EOF immediately and produces no output.
    let got = call_os(&t, "cmd", &[charlist("cat")]).expect("cmd/1 cat with closed stdin");
    assert_eq!(got, nil(), "cat on closed stdin must produce empty output");
}

/// A comment-only command produces a shell syntax error (the subshell body is
/// empty), matching the empty-command case. Verified against OTP 29.0.5.
#[cfg(unix)]
#[test]
fn cmd_1_comment_only_command_yields_syntax_error() {
    let t = BifTable::new();
    let got = call_os(&t, "cmd", &[charlist("# just a comment")]).expect("cmd/1 comment-only");
    let s = flatten_charlist(&got).expect("charlist");
    assert!(
        s.contains("syntax error"),
        "comment-only command must produce a shell syntax error, got {s:?}"
    );
}

/// A command ending in a `#` comment with no trailing newline still runs: the
/// wrapper inserts a `\n` after the command so the comment does not swallow the
/// closing paren. Verified against OTP 29.0.5: returns `"hi\n"`.
#[cfg(unix)]
#[test]
fn cmd_1_trailing_comment_without_newline_runs() {
    let t = BifTable::new();
    let got = call_os(&t, "cmd", &[charlist("echo hi # trailing comment")])
        .expect("cmd/1 trailing comment");
    let s = flatten_charlist(&got).expect("charlist");
    assert_eq!(s, "hi\n");
}

/// `os:cmd` runs under an absolute `/bin/sh`, never a `$PATH`-resolved `sh`
/// (OTP hard-codes the absolute path to avoid PATH/NFS shadowing). The shell
/// builtin `cd` working proves a real shell ran the wrapped command.
#[cfg(unix)]
#[test]
fn cmd_1_runs_shell_builtins_like_cd() {
    let t = BifTable::new();
    let got = call_os(&t, "cmd", &[charlist("cd / && pwd")]).expect("cmd/1 cd builtin");
    let s = flatten_charlist(&got).expect("charlist");
    assert_eq!(s, "/\n");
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

// ---------------------------------------------------------------------------
// os:version/0
//
// OTP 29.0.5: `os:version/0` is defined as `erlang:system_info(os_version)`,
// which on Linux returns `{Major, Minor, Release}` parsed from
// `utsname.release` by three successive `get_number` calls
// (`erts/emulator/sys/unix/sys.c::os_version`).  DREAM intercepts the call
// natively using the same parser via `crate::os_info::os_version_triple`.
//
// Shape contract verified against OTP 29.0.5:
//   os:version() -> {7,0,12}  (on this host: Linux 7.0.12-arch1-1)
// ---------------------------------------------------------------------------

/// `os:version/0` returns a 3-tuple matching OTP's `{Major, Minor, Release}`
/// shape.  All three components must be non-negative integers.
///
/// OTP source: `lib/kernel/src/os.erl:401-402` + `erts/emulator/sys/unix/sys.c`.
#[test]
fn version_0_is_a_non_negative_integer_triple() {
    let t = BifTable::new();
    let got = call_os(&t, "version", &[]).expect("os:version/0");
    match got.into_repr_owned() {
        ReprOwned::Tuple(elems) if elems.len() == 3 => {
            for (idx, elem) in elems.iter().enumerate() {
                match elem.clone().into_repr_owned() {
                    ReprOwned::Int(n) => assert!(
                        n >= 0,
                        "os:version/0 component {idx} must be non-negative, got {n}"
                    ),
                    other => {
                        panic!("os:version/0 component {idx} must be an integer, got {other:?}")
                    }
                }
            }
        }
        other => panic!("os:version/0 must return a 3-tuple, got {other:?}"),
    }
}

/// On Linux, `os:version/0` parses the kernel release from
/// `/proc/sys/kernel/osrelease` using OTP's `get_number` algorithm:
/// split on `.`, take leading digits, stop at the first non-digit.
/// The triple must match what a direct parse of that file would produce.
///
/// Verified against OTP 29.0.5 on the same host:
///   /proc/sys/kernel/osrelease = "7.0.12-arch1-1"
///   os:version()               = {7, 0, 12}
#[cfg(target_os = "linux")]
#[test]
fn version_0_matches_proc_osrelease_parse_on_linux() {
    let t = BifTable::new();
    let got = call_os(&t, "version", &[]).expect("os:version/0");
    let (major, minor, patch) = match got.into_repr_owned() {
        ReprOwned::Tuple(elems) if elems.len() == 3 => {
            let m = match elems[0].clone().into_repr_owned() {
                ReprOwned::Int(n) => n,
                o => panic!("{o:?}"),
            };
            let n = match elems[1].clone().into_repr_owned() {
                ReprOwned::Int(n) => n,
                o => panic!("{o:?}"),
            };
            let p = match elems[2].clone().into_repr_owned() {
                ReprOwned::Int(n) => n,
                o => panic!("{o:?}"),
            };
            (m, n, p)
        }
        other => panic!("expected 3-tuple, got {other:?}"),
    };

    // Parse the same file DREAM reads to derive the triple.
    let release = std::fs::read_to_string("/proc/sys/kernel/osrelease")
        .map(|s| s.trim().to_owned())
        .unwrap_or_default();

    // OTP get_number: leading digits, split on '.', stop at non-digit.
    fn get_number(s: &str) -> (i64, &str) {
        if !s.as_bytes().first().is_some_and(u8::is_ascii_digit) {
            return (0, "");
        }
        let digits_end = s.find(|c: char| !c.is_ascii_digit()).unwrap_or(s.len());
        let num: i64 = s[..digits_end].parse().unwrap_or(0);
        if let Some(dot) = s.find('.')
            && dot == digits_end
        {
            return (num, &s[dot + 1..]);
        }
        (num, "")
    }

    // Replicate the three get_number calls from sys.c::os_version.
    let (exp_major, r1) = get_number(&release);
    let (exp_minor, r2) = get_number(r1);
    let (exp_patch, _) = get_number(r2);

    assert_eq!(
        (major, minor, patch),
        (exp_major, exp_minor, exp_patch),
        "os:version/0 = {{{major},{minor},{patch}}} but /proc parse gives \
         {{{exp_major},{exp_minor},{exp_patch}}} from release = {release:?}"
    );
}

// ---------------------------------------------------------------------------
// os:perf_counter/{0,1}
//
// OTP 29.0.5: `os:perf_counter/0` returns a monotonically increasing integer
// counter in native units (nanoseconds, 1e9 Hz on 64-bit Linux).
// `os:perf_counter/1` converts to the given time unit exactly like
// `erlang:convert_time_unit(os:perf_counter(), perf_counter, Unit)`.
// DREAM backs this with the monotonic clock (same source as
// `erlang:monotonic_time/0`).
//
// Shape verified against OTP 29.0.5:
//   os:perf_counter()              -> 417456410911100  (positive integer)
//   os:perf_counter(millisecond)   -> 417456410         (positive integer)
//   os:perf_counter(second)        -> 417456            (positive integer)
// ---------------------------------------------------------------------------

/// `os:perf_counter/0` returns a positive integer (native units, ns on 64-bit).
///
/// OTP source: `lib/kernel/src/os.erl:263-265` (NIF stub).
#[test]
fn perf_counter_0_is_a_positive_integer() {
    let t = BifTable::new();
    let got = call_os(&t, "perf_counter", &[]).expect("os:perf_counter/0");
    match got.into_repr_owned() {
        ReprOwned::Int(n) => assert!(n > 0, "os:perf_counter/0 must be positive, got {n}"),
        other => panic!("os:perf_counter/0 must return an integer, got {other:?}"),
    }
}

/// Two successive `os:perf_counter/0` calls return non-decreasing values
/// (monotonic clock guarantee).
///
/// OTP contract: the counter is monotonically increasing within a node.
#[test]
fn perf_counter_0_is_monotonically_non_decreasing() {
    let t = BifTable::new();
    let c1 = match call_os(&t, "perf_counter", &[])
        .expect("first call")
        .into_repr_owned()
    {
        ReprOwned::Int(n) => n,
        other => panic!("expected integer, got {other:?}"),
    };
    let c2 = match call_os(&t, "perf_counter", &[])
        .expect("second call")
        .into_repr_owned()
    {
        ReprOwned::Int(n) => n,
        other => panic!("expected integer, got {other:?}"),
    };
    assert!(
        c2 >= c1,
        "os:perf_counter/0 must be non-decreasing: first={c1}, second={c2}"
    );
}

/// `os:perf_counter/1` with `millisecond` returns a non-negative integer.
///
/// OTP contract: `os:perf_counter(millisecond)` is
/// `erlang:convert_time_unit(os:perf_counter(), perf_counter, millisecond)`.
///
/// Verified against OTP 29.0.5: `os:perf_counter(millisecond)` returns a
/// positive integer (the node uptime in milliseconds).
#[test]
fn perf_counter_1_millisecond_is_a_non_negative_integer() {
    let t = BifTable::new();
    let ms = atom_term("millisecond");
    let got = call_os(&t, "perf_counter", &[ms]).expect("os:perf_counter(millisecond)");
    match got.into_repr_owned() {
        ReprOwned::Int(n) => assert!(
            n >= 0,
            "os:perf_counter(millisecond) must be non-negative, got {n}"
        ),
        other => panic!("os:perf_counter(millisecond) must return an integer, got {other:?}"),
    }
}

/// `os:perf_counter/1` with `second` returns a non-negative integer.
///
/// OTP contract: `os:perf_counter(second)` is the counter scaled to seconds.
/// For a node that has been up for more than 1 second the value will be > 0;
/// we only require >= 0 to be safe at cold start.
#[test]
fn perf_counter_1_second_is_a_non_negative_integer() {
    let t = BifTable::new();
    let s = atom_term("second");
    let got = call_os(&t, "perf_counter", &[s]).expect("os:perf_counter(second)");
    match got.into_repr_owned() {
        ReprOwned::Int(n) => assert!(
            n >= 0,
            "os:perf_counter(second) must be non-negative, got {n}"
        ),
        other => panic!("os:perf_counter(second) must return an integer, got {other:?}"),
    }
}

/// `os:perf_counter/1` with an unknown unit atom raises `error:badarg`.
///
/// OTP: unrecognised time units are `badarg` in `erlang:convert_time_unit/3`
/// and therefore in `os:perf_counter/1` too.
#[test]
fn perf_counter_1_unknown_unit_is_badarg() {
    let t = BifTable::new();
    let bad = atom_term("furlongs_per_fortnight");
    let err = call_os(&t, "perf_counter", &[bad]).expect_err("unknown unit must raise badarg");
    assert_eq!(
        err.class,
        dreamvm_error::Class::Error,
        "os:perf_counter/1 with unknown unit must raise error:badarg"
    );
}

/// The millisecond value from `os:perf_counter/1` is consistent with
/// `os:perf_counter/0`: `perf_counter(ms) * 1_000_000 <= perf_counter() + slack`
/// where slack is 100ms (we sample in sequence, so there is a small gap).
///
/// This pins the unit-conversion direction: `perf_counter/0` is native (ns),
/// and the ms form must be smaller by factor ~1e6.
#[test]
fn perf_counter_1_millisecond_is_consistent_with_perf_counter_0() {
    let t = BifTable::new();
    let ns = match call_os(&t, "perf_counter", &[])
        .expect("pc/0")
        .into_repr_owned()
    {
        ReprOwned::Int(n) => n,
        other => panic!("expected int, got {other:?}"),
    };
    let ms = match call_os(&t, "perf_counter", &[atom_term("millisecond")])
        .expect("pc(ms)")
        .into_repr_owned()
    {
        ReprOwned::Int(n) => n,
        other => panic!("expected int, got {other:?}"),
    };
    // ms should be ~ ns / 1_000_000; allow a 100ms slack for sampling gap.
    let expected_ms = ns / 1_000_000;
    let slack_ms = 100i64;
    assert!(
        ms >= expected_ms - slack_ms && ms <= expected_ms + slack_ms,
        "os:perf_counter(ms) = {ms} should be within {slack_ms}ms of ns/1e6 = {expected_ms}"
    );
}
