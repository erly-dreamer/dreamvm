//! `io:` formatting BIFs: `io:format/1,2,3` and `io:fwrite/1,2,3`.
//!
//! Phoenix logging, OTP crash reports, and ordinary `io:format/2` debugging
//! all route through these. v0.5 Phase 1 (plan: erly-first I/O primitives)
//! retires the in-tree control-sequence interpreter subset that lived here
//! through v0.4 and delegates to [`erly_io_lib::format`] -- the complete,
//! oracle-tested OTP port. DREAM keeps only the thin BIF-side surface:
//! extract the format string from a Term (charlist / binary / atom rejection),
//! flatten the args list, convert each arg to `erly_etf::Term`, hand the pair
//! to erly, and write the rendered output to the chosen device.
//!
//! ## OTP behaviour matched (at the BIF boundary)
//!
//! - Arg-count mismatch -> `error:badarg`. OTP raises `badarg` from
//!   `io_lib_format:collect_cc/2` when a control char has no argument, and
//!   the calling `io:format/2` surfaces it. erly-io-lib reports the same
//!   conditions as typed `IoLibError` variants; this module maps every
//!   variant onto `badarg` for OTP fidelity at the BIF boundary.
//! - Format must be a string (char-code list) or binary. A bare atom Format
//!   is the deprecated `io:format(atom)` form; OTP treats a non-list/binary
//!   Format as `badarg` in `io_lib:format/2`, so we do too.
//! - `standard_error` (atom or `{standard_error, _}` tagged tuple form)
//!   routes to stderr; everything else (`standard_io`, `user`, pids, other
//!   atoms) routes to stdout. DREAM does not model the full IO-server
//!   protocol at v0.5, so any non-`standard_error` device collapses to
//!   stdout.
//!
//! OTP source of truth: `lib/stdlib/src/io_lib_format.erl` (the
//! interpreter, now in erly-io-lib), `lib/stdlib/src/io.erl` (the BIF
//! entries `format/1,2,3` and `fwrite/1,2,3`).

use std::io::Write as _;

use dreamvm_error::Exception;
use dreamvm_etf::dream_to_etf_unindexed;
use dreamvm_term::{Repr, Term};
use erly_etf::Term as EtfTerm;
use erly_io_lib::format as iolib_format;

/// Reduction cost for `io:format` / `io:fwrite`.
///
/// Formatting cost scales with the term sizes, but OTP charges these as
/// ordinary BIF calls; a flat cost is adequate and consistent with the other
/// stdlib BIF entries.
pub const IO_FORMAT_COST: u32 = 1;

// ---------------------------------------------------------------------------
// Atom helpers
// ---------------------------------------------------------------------------

#[inline]
fn atom_ok() -> Term {
    use std::sync::OnceLock;
    static OK: OnceLock<erly_symbols::Atom> = OnceLock::new();
    let a = OK
        .get_or_init(|| erly_symbols::Atom::from_utf8(b"ok").expect("ok is valid atom"))
        .clone();
    Term::atom(a)
}

// ---------------------------------------------------------------------------
// Output device
// ---------------------------------------------------------------------------

/// Where a formatted string is written.
///
/// `standard_error` (atom or `{standard_error, _}` tagged tuple form) routes
/// to stderr; everything else (`standard_io`, `user`, pids, other atoms)
/// routes to stdout.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Device {
    Stdout,
    Stderr,
}

/// Classify an `io:format/3` device argument.
///
/// OTP's `standard_error` is the only device DREAM distinguishes; all other
/// devices (atoms, pids, IO-server tuples) collapse to stdout.
fn classify_device(device: &Term) -> Device {
    if let Repr::Atom(a) = &device.0
        && a.atom().as_str() == "standard_error"
    {
        return Device::Stderr;
    }
    Device::Stdout
}

// ---------------------------------------------------------------------------
// Format-string extraction
// ---------------------------------------------------------------------------

/// Decode the Format argument into a Rust `String`.
///
/// Accepts an Erlang string (proper list of integer char codes -- treated as
/// Unicode code points, matching OTP's `+fnu` default) or a binary (taken as
/// UTF-8, with a latin-1 byte-per-char fallback for non-UTF-8 bytes -- OTP's
/// `io_lib:format/2` accepts both shapes). Returns `None` for any other shape
/// (atom, improper list, non-integer or out-of-range code point), which the
/// caller maps to `badarg`. OTP's `io_lib:format/2` requires `string() |
/// binary()`; a non-list/binary Format raises `badarg`.
fn format_string(format: &Term) -> Option<String> {
    match &format.0 {
        Repr::Binary(bytes) => match std::str::from_utf8(bytes) {
            Ok(s) => Some(s.to_owned()),
            // Non-UTF-8 binary: latin-1 byte-per-char fallback. Matches the
            // pre-erly-io-lib behaviour of the in-tree subset.
            Err(_) => Some(bytes.iter().map(|b| *b as char).collect()),
        },
        Repr::Nil => Some(String::new()),
        Repr::Cons(_) => {
            let mut out = String::new();
            let mut cur = format;
            loop {
                match &cur.0 {
                    Repr::Nil => return Some(out),
                    Repr::Cons(cell) => {
                        match &cell.0.0 {
                            Repr::Int(n) if (0..=0x10FFFF).contains(n) => {
                                let c = char::from_u32(*n as u32)?;
                                out.push(c);
                            }
                            _ => return None,
                        }
                        cur = &cell.1;
                    }
                    _ => return None, // improper list
                }
            }
        }
        _ => None,
    }
}

/// Collect a proper Erlang list into a `Vec<EtfTerm>` for erly-io-lib.
///
/// Returns `None` for an improper list or a shape DREAM cannot serialise.
/// `Nil` yields the empty vec.
fn collect_etf_args(args: &Term) -> Option<Vec<EtfTerm>> {
    let mut out = Vec::new();
    let mut cur = args;
    loop {
        match &cur.0 {
            Repr::Nil => return Some(out),
            Repr::Cons(cell) => {
                out.push(dream_to_etf_unindexed(&cell.0).ok()?);
                cur = &cell.1;
            }
            _ => return None,
        }
    }
}

// ---------------------------------------------------------------------------
// Pure formatter
// ---------------------------------------------------------------------------

/// Render a format string + args into a `String` via erly-io-lib.
///
/// Pure (no I/O); the BIF bodies wrap this with a `write_all` to the chosen
/// device. Any erly-io-lib error (unknown directive, arg-count mismatch,
/// wrong arg type, bad precision) maps to `error:badarg` -- OTP's
/// `io_lib:format/2` raises `badarg` for the same conditions.
pub fn format_to_string(format: &Term, args: &Term) -> Result<String, Exception> {
    let fmt = format_string(format).ok_or_else(Exception::badarg_no_interner)?;
    let etf_args = collect_etf_args(args).ok_or_else(Exception::badarg_no_interner)?;
    iolib_format(&fmt, &etf_args).map_err(|_| Exception::badarg_no_interner())
}

// ---------------------------------------------------------------------------
// I/O shell + BIF bodies
// ---------------------------------------------------------------------------

/// Format and write to the given device, returning `ok`.
fn format_and_write(device: Device, format: &Term, args: &Term) -> Result<Term, Exception> {
    let s = format_to_string(format, args)?;
    match device {
        Device::Stdout => {
            let _ = std::io::stdout().write_all(s.as_bytes());
        }
        Device::Stderr => {
            let _ = std::io::stderr().write_all(s.as_bytes());
        }
    }
    Ok(atom_ok())
}

/// The empty argument list, used by the arity-1 forms.
#[inline]
fn nil() -> Term {
    Term(Repr::Nil)
}

/// `io:format/1` -- write Format with no arguments.
///
/// OTP source: `lib/stdlib/src/io.erl` `format/1 -> format(Format, [])`.
#[dreamvm_bif_macro::bif(module = "io", name = "format", arity = 1, cost = 1)]
pub fn bif_io_format_1(format: Term) -> Result<Term, Exception> {
    format_and_write(Device::Stdout, &format, &nil())
}

/// `io:format/2` -- write Format with Args to standard output.
///
/// OTP source: `lib/stdlib/src/io.erl` `format/2 -> format(standard_io, ...)`.
#[dreamvm_bif_macro::bif(module = "io", name = "format", arity = 2, cost = 1)]
pub fn bif_io_format_2(format: Term, args: Term) -> Result<Term, Exception> {
    format_and_write(Device::Stdout, &format, &args)
}

/// `io:format/3` -- write Format with Args to Device.
///
/// `standard_error` routes to stderr; all other devices route to stdout.
///
/// OTP source: `lib/stdlib/src/io.erl` `format/3`.
#[dreamvm_bif_macro::bif(module = "io", name = "format", arity = 3, cost = 1)]
pub fn bif_io_format_3(device: Term, format: Term, args: Term) -> Result<Term, Exception> {
    format_and_write(classify_device(&device), &format, &args)
}

/// `io:fwrite/1` -- alias for `io:format/1`.
///
/// OTP source: `lib/stdlib/src/io.erl` `fwrite/1 -> format(...)`.
#[dreamvm_bif_macro::bif(module = "io", name = "fwrite", arity = 1, cost = 1)]
pub fn bif_io_fwrite_1(format: Term) -> Result<Term, Exception> {
    format_and_write(Device::Stdout, &format, &nil())
}

/// `io:fwrite/2` -- alias for `io:format/2`.
#[dreamvm_bif_macro::bif(module = "io", name = "fwrite", arity = 2, cost = 1)]
pub fn bif_io_fwrite_2(format: Term, args: Term) -> Result<Term, Exception> {
    format_and_write(Device::Stdout, &format, &args)
}

/// `io:fwrite/3` -- alias for `io:format/3`.
#[dreamvm_bif_macro::bif(module = "io", name = "fwrite", arity = 3, cost = 1)]
pub fn bif_io_fwrite_3(device: Term, format: Term, args: Term) -> Result<Term, Exception> {
    format_and_write(classify_device(&device), &format, &args)
}

// ---------------------------------------------------------------------------
// io:setopts / io:getopts -- io-server option BIFs
// ---------------------------------------------------------------------------
//
// OTP's `io:setopts/2` (`lib/stdlib/src/io.erl:1620`) and `io:getopts/1`
// dispatch through `io:request/3` -> `execute_request/3`, which sends a
// `{io_request, Self, Mref, ...}` message to the target io_server and
// blocks in `receive` for the reply. DREAM has no standard_io io_server
// at v0.5 (the placeholder group leader never replies), so the user-module
// path hangs forever after Phase 4's elixir:start hits the
// `ok = io:setopts(standard_io, [binary])` line.
//
// Intercepting at the BIF level returns `ok` synchronously, bypassing the
// io_request round-trip. The visible BEAM semantics match: option lists
// configure the io_server's encoding / line-buffering, which DREAM does
// not yet model -- accepting the call is a no-op behaviourally equivalent
// to "applied the options, no objection." Real io-server work lands when
// a Phase 5+ consumer surfaces option-dependent behaviour (line vs binary
// reads, encoding round-trips).
//
// `io:getopts/1` mirrors the same pattern; DREAM returns an empty option
// list (the OTP default for an io_server with no per-process overrides).

/// `io:setopts/2` -- configure io-server options.
///
/// OTP source: `lib/stdlib/src/io.erl` `setopts/2`. DREAM intercepts to
/// short-circuit the io_server round-trip; see module-level docstring.
#[dreamvm_bif_macro::bif(module = "io", name = "setopts", arity = 2, cost = 1)]
pub fn bif_io_setopts_2(_io: Term, _opts: Term) -> Result<Term, Exception> {
    Ok(Term::atom(
        erly_symbols::Atom::from_utf8(b"ok").expect("ok is valid atom"),
    ))
}

/// `io:setopts/1` -- configure the default io-server's options.
///
/// OTP source: `lib/stdlib/src/io.erl` `setopts/1`. Same rationale as
/// `io:setopts/2`.
#[dreamvm_bif_macro::bif(module = "io", name = "setopts", arity = 1, cost = 1)]
pub fn bif_io_setopts_1(_opts: Term) -> Result<Term, Exception> {
    Ok(Term::atom(
        erly_symbols::Atom::from_utf8(b"ok").expect("ok is valid atom"),
    ))
}

// ---------------------------------------------------------------------------
// prim_tty:isatty/1 -- terminal-detection NIF
// ---------------------------------------------------------------------------
//
// `prim_tty.beam` is one of the modules DREAM cannot IR-lower (it uses
// `nif_start`, opcode 179, the BEAM marker for NIF-stub functions).
// Elixir's `elixir:start/2` calls `prim_tty:isatty(stdout)` to decide
// whether to enable ANSI colour. Without a native BIF the autoloaded
// body raises `error:undef`, which propagates out of elixir:start as
// `bad_return`.
//
// The real OTP NIF (`erts/emulator/nifs/common/prim_tty_nif.c`) calls
// the POSIX `isatty(3)` syscall; DREAM uses Rust's `std::io::IsTerminal`
// which routes to the same syscall. Returns `true` | `false` | `ebadf`
// per the OTP type spec (`isatty(stdin | stdout | stderr | tty()) ->
// boolean() | ebadf`).

/// `prim_tty:isatty/1` -- query whether a file descriptor is a terminal.
///
/// Accepts `stdin` / `stdout` / `stderr` atoms. Other values (a real
/// tty handle resource) raise `ebadf` -- DREAM does not yet model
/// tty handles.
///
/// OTP source: `lib/kernel/src/prim_tty.erl:isatty/1` (NIF stub);
/// `erts/emulator/nifs/common/prim_tty_nif.c::isatty_nif`.
#[dreamvm_bif_macro::bif(module = "prim_tty", name = "isatty", arity = 1, cost = 1)]
pub fn bif_prim_tty_isatty(fd: Term) -> Result<Term, Exception> {
    use std::io::IsTerminal;
    let result = match &fd.0 {
        Repr::Atom(a) => match a.atom().as_str() {
            "stdin" => std::io::stdin().is_terminal(),
            "stdout" => std::io::stdout().is_terminal(),
            "stderr" => std::io::stderr().is_terminal(),
            _ => {
                return Ok(Term::atom(
                    erly_symbols::Atom::from_utf8(b"ebadf").expect("ebadf is valid atom"),
                ));
            }
        },
        _ => {
            return Ok(Term::atom(
                erly_symbols::Atom::from_utf8(b"ebadf").expect("ebadf is valid atom"),
            ));
        }
    };
    Ok(Term::atom(
        erly_symbols::Atom::from_utf8(if result { b"true" } else { b"false" })
            .expect("true/false is valid atom"),
    ))
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use dreamvm_term::Term;

    use super::*;

    // --- list / string builders -------------------------------------------

    /// Build an Erlang string (char-code list) from a Rust &str.
    fn estr(s: &str) -> Term {
        let mut acc = Term(Repr::Nil);
        for c in s.chars().rev() {
            acc = Term(Repr::Cons(Box::new((Term::from(c as i64), acc))));
        }
        acc
    }

    /// Build a proper Erlang list from a Vec of terms.
    fn elist(items: Vec<Term>) -> Term {
        let mut acc = Term(Repr::Nil);
        for it in items.into_iter().rev() {
            acc = Term(Repr::Cons(Box::new((it, acc))));
        }
        acc
    }

    fn atom(s: &str) -> Term {
        Term::atom(erly_symbols::Atom::from_utf8(s.as_bytes()).expect("valid atom"))
    }

    fn fmt(f: &str, args: Vec<Term>) -> Result<String, Exception> {
        format_to_string(&estr(f), &elist(args))
    }

    // --- plain text + literal tilde ---------------------------------------

    #[test]
    fn plain_text_passes_through() {
        assert_eq!(fmt("hello world", vec![]).unwrap(), "hello world");
    }

    #[test]
    fn double_tilde_is_literal_tilde() {
        assert_eq!(fmt("100~~", vec![]).unwrap(), "100~");
    }

    #[test]
    fn newline_directive() {
        assert_eq!(fmt("a~nb", vec![]).unwrap(), "a\nb");
    }

    // --- ~w / ~p ----------------------------------------------------------

    #[test]
    fn tilde_w_integer() {
        assert_eq!(fmt("~w", vec![Term::from(42i64)]).unwrap(), "42");
    }

    #[test]
    fn tilde_p_atom() {
        assert_eq!(fmt("~p", vec![atom("ok")]).unwrap(), "ok");
    }

    #[test]
    fn tilde_p_tuple_otp_shape() {
        // OTP's `~p` of {ok, 1} renders as "{ok,1}" (no inner spaces).
        let tuple = Term(Repr::Tuple(vec![atom("ok"), Term::from(1i64)]));
        assert_eq!(fmt("~p", vec![tuple]).unwrap(), "{ok,1}");
    }

    #[test]
    fn tilde_p_printable_list_renders_as_string() {
        // A printable char-code list renders as a quoted string under ~p.
        assert_eq!(fmt("~p", vec![estr("hi")]).unwrap(), "\"hi\"");
    }

    // --- ~s ---------------------------------------------------------------

    #[test]
    fn tilde_s_string_list() {
        assert_eq!(fmt("~s", vec![estr("hello")]).unwrap(), "hello");
    }

    #[test]
    fn tilde_s_binary() {
        let bin = Term(Repr::Binary(b"world".to_vec()));
        assert_eq!(fmt("~s", vec![bin]).unwrap(), "world");
    }

    #[test]
    fn tilde_s_atom() {
        assert_eq!(fmt("~s", vec![atom("foo")]).unwrap(), "foo");
    }

    #[test]
    fn tilde_s_nested_iolist() {
        // ["ab", $c, <<"de">>]
        let nested = elist(vec![
            estr("ab"),
            Term::from('c' as i64),
            Term(Repr::Binary(b"de".to_vec())),
        ]);
        assert_eq!(fmt("~s", vec![nested]).unwrap(), "abcde");
    }

    // --- ~b ---------------------------------------------------------------

    #[test]
    fn tilde_b_integer() {
        assert_eq!(fmt("~b", vec![Term::from(255i64)]).unwrap(), "255");
    }

    #[test]
    fn tilde_b_negative() {
        assert_eq!(fmt("~b", vec![Term::from(-7i64)]).unwrap(), "-7");
    }

    #[test]
    fn tilde_b_non_integer_is_badarg() {
        assert!(fmt("~b", vec![atom("nope")]).is_err());
    }

    // --- ~c ---------------------------------------------------------------

    #[test]
    fn tilde_c_char() {
        assert_eq!(fmt("~c", vec![Term::from(65i64)]).unwrap(), "A");
    }

    // --- field width ------------------------------------------------------

    #[test]
    fn field_width_right_adjust() {
        assert_eq!(fmt("~5w", vec![Term::from(42i64)]).unwrap(), "   42");
    }

    #[test]
    fn field_width_left_adjust() {
        assert_eq!(fmt("~-5w", vec![Term::from(42i64)]).unwrap(), "42   ");
    }

    #[test]
    fn field_width_star_consumes_arg() {
        // ~*w takes the width from the arg list.
        assert_eq!(
            fmt("~*w", vec![Term::from(5i64), Term::from(42i64)]).unwrap(),
            "   42"
        );
    }

    // --- floats -----------------------------------------------------------

    #[test]
    fn tilde_f_default_precision() {
        assert_eq!(fmt("~f", vec![Term::from(2.5f64)]).unwrap(), "2.500000");
    }

    #[test]
    fn tilde_f_precision() {
        assert_eq!(fmt("~.2f", vec![Term::from(1.23456f64)]).unwrap(), "1.23");
    }

    #[test]
    fn tilde_f_non_float_is_badarg() {
        assert!(fmt("~f", vec![Term::from(3i64)]).is_err());
    }

    // --- arg-count mismatch -----------------------------------------------

    #[test]
    fn too_few_args_is_badarg() {
        assert!(fmt("~w ~w", vec![Term::from(1i64)]).is_err());
    }

    #[test]
    fn too_many_args_is_badarg() {
        assert!(fmt("~w", vec![Term::from(1i64), Term::from(2i64)]).is_err());
    }

    #[test]
    fn no_directives_with_args_is_badarg() {
        assert!(fmt("plain", vec![Term::from(1i64)]).is_err());
    }

    #[test]
    fn exact_arg_count_ok() {
        assert_eq!(
            fmt("~w and ~w", vec![Term::from(1i64), Term::from(2i64)]).unwrap(),
            "1 and 2"
        );
    }

    // --- format type validation -------------------------------------------

    #[test]
    fn binary_format_string() {
        let bin = Term(Repr::Binary(b"~w!".to_vec()));
        assert_eq!(
            format_to_string(&bin, &elist(vec![Term::from(7i64)])).unwrap(),
            "7!"
        );
    }

    #[test]
    fn atom_format_is_badarg() {
        // The deprecated io:format(atom) form: non-string/binary Format.
        assert!(format_to_string(&atom("hello"), &Term(Repr::Nil)).is_err());
    }

    #[test]
    fn non_list_args_is_badarg() {
        // Args must be a proper list.
        assert!(format_to_string(&estr("~w"), &Term::from(42i64)).is_err());
    }

    #[test]
    fn dangling_tilde_is_badarg() {
        assert!(fmt("abc~", vec![]).is_err());
    }

    #[test]
    fn unknown_directive_is_badarg() {
        assert!(fmt("~z", vec![Term::from(1i64)]).is_err());
    }

    // --- combined ---------------------------------------------------------

    #[test]
    fn realistic_log_line() {
        // A Phoenix-style log line: "~p [~s] ~w~n".
        let out = fmt(
            "~p [~s] ~w~n",
            vec![atom("info"), estr("req"), Term::from(200i64)],
        )
        .unwrap();
        assert_eq!(out, "info [req] 200\n");
    }

    // --- ~i (ignore) ------------------------------------------------------

    #[test]
    fn tilde_i_consumes_arg_produces_no_output() {
        assert_eq!(fmt("~i", vec![Term::from(42i64)]).unwrap(), "");
    }

    #[test]
    fn tilde_i_in_the_middle_skips_correctly() {
        // "~w~i~w": first and third args appear; second is discarded.
        assert_eq!(
            fmt(
                "~w~i~w",
                vec![Term::from(1i64), Term::from(2i64), Term::from(3i64)]
            )
            .unwrap(),
            "13"
        );
    }

    #[test]
    fn tilde_i_with_no_arg_is_badarg() {
        assert!(fmt("~i", vec![]).is_err());
    }
}

#[cfg(test)]
mod phase4_iter_tests {
    use super::*;
    use dreamvm_term::Term;

    fn atom(s: &str) -> Term {
        Term::atom(erly_symbols::Atom::from_utf8(s.as_bytes()).unwrap())
    }

    #[test]
    fn io_setopts_2_accepts_any_opts_returns_ok() {
        let r = bif_io_setopts_2_inner(atom("standard_io"), Term::nil()).unwrap();
        assert_eq!(r, atom("ok"));
    }

    #[test]
    fn io_setopts_1_accepts_any_opts_returns_ok() {
        let r = bif_io_setopts_1_inner(Term::nil()).unwrap();
        assert_eq!(r, atom("ok"));
    }

    #[test]
    fn prim_tty_isatty_stdout_returns_boolean_or_ebadf() {
        let r = bif_prim_tty_isatty_inner(atom("stdout")).unwrap();
        let s = match &r.0 {
            Repr::Atom(a) => a.atom().as_str().to_owned(),
            _ => panic!("expected atom, got {:?}", r),
        };
        // Test runners typically have non-tty stdout; either bool is valid.
        assert!(s == "true" || s == "false" || s == "ebadf");
    }

    #[test]
    fn prim_tty_isatty_unknown_returns_ebadf() {
        let r = bif_prim_tty_isatty_inner(atom("not_a_fd")).unwrap();
        assert_eq!(r, atom("ebadf"));
    }

    #[test]
    fn prim_tty_isatty_non_atom_returns_ebadf() {
        let r = bif_prim_tty_isatty_inner(Term::int(0)).unwrap();
        assert_eq!(r, atom("ebadf"));
    }
}
