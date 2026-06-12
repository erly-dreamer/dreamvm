//! NIF-surface shape tests for `prim_tty:*` NIFs (v0.6 fabrication sweep).
//!
//! Drives each registered prim_tty NIF through the real `BifTable` using the
//! EXACT argument shapes the OTP `prim_tty.erl` Erlang wrappers pass, and
//! asserts the EXACT return shapes the C NIFs produce.
//!
//! OTP C source: `erts/emulator/nifs/common/prim_tty_nif.c`
//! OTP Erlang wrapper: `lib/kernel/src/prim_tty.erl`
//!
//! ## Shape pinning
//!
//! | BIF                     | OTP wrapper call shape              | OTP C NIF return shape                  |
//! |-------------------------|-------------------------------------|-----------------------------------------|
//! | `tigetnum_nif/1`        | `tigetnum_nif([Char, 0])`           | bare `int` (tgetnum result; -1 if miss) |
//! | `tigetflag_nif/1`       | `tigetflag_nif([Char, 0])`          | `true \| false` (atom)                  |
//! | `tigetstr_nif/1`        | `tigetstr_nif([Char, 0])`           | `{ok, Binary} \| false` (atom)          |
//! | `wcwidth/1`             | `wcwidth(Codepoint)`                | bare `int` or `{error, not_printable}`  |
//!
//! ## OTP 29.0.1 live probes
//!
//! ```text
//! prim_tty:tigetnum("co")          -> 80      (bare int; tgetnum("co\0"))
//! prim_tty:tigetnum("nonexistent") -> -1      (bare int; tgetnum returns -1 for unknown)
//! prim_tty:tigetflag("xn")        -> true     (atom)
//! prim_tty:tigetflag("nonexist")  -> false    (atom)
//! prim_tty:wcwidth($A)             -> 1       (bare int; not {ok, 1})
//! prim_tty:wcwidth(16#200B)        -> 0       (bare int; zero-width space)
//! ```
//!
//! ## Bug class (NIF-surface fabrication)
//!
//! `tigetnum_nif` previously returned `{ok, N}` on a hit and `{error, undefined}`
//! on a miss. The OTP C NIF returns a BARE integer in both cases (the raw
//! `tgetnum()` result: the number on hit, -1 on miss). The fabricated wrapping
//! did not cause boot failures because `prim_tty.erl:init/2` pattern-matches
//! `case tigetnum("co") of {ok, Cs} -> Cs; _ -> default` -- DREAM accidentally
//! matched the `{ok, Cs}` arm (getting the real terminal width), while OTP
//! always hits `_` (using the default). Now corrected to match the C NIF.
//!
//! Source citations:
//! - `erts/emulator/nifs/common/prim_tty_nif.c:841` `tty_tigetnum_nif`:
//!   `return enif_make_int(env, tgetnum((char*)CAP.data));`
//! - `lib/kernel/src/prim_tty.erl:1405` `tigetnum(Char) -> tigetnum_nif([Char,0]).`
//! - `lib/kernel/src/prim_tty.erl:337` `case tigetnum("co") of {ok, Cs} -> Cs; _ -> default`

use dreamvm_bif_erlang::BifTable;
use dreamvm_term::{ReprView, Term};
use erly_symbols::Atom;

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn int(n: i64) -> Term {
    Term::from(n)
}

fn atom_term(name: &str) -> Term {
    Term::atom(Atom::from_utf8(name.as_bytes()).expect("valid ASCII atom"))
}

fn nil() -> Term {
    Term::nil()
}

fn list_cons(head: Term, tail: Term) -> Term {
    Term::cons(head, tail)
}

/// Build a proper list from a slice.
fn list(elems: &[Term]) -> Term {
    let mut acc = nil();
    for e in elems.iter().rev() {
        acc = list_cons(e.clone(), acc);
    }
    acc
}

/// Dispatch `prim_tty:func/arity` through the real BifTable.
fn call(table: &BifTable, func: &str, args: &[Term]) -> Result<Term, dreamvm_error::Exception> {
    let bif_ref = table
        .lookup("prim_tty", func, args.len() as u32)
        .unwrap_or_else(|| panic!("prim_tty:{func}/{} not in BifTable", args.len()));
    table.dispatch(bif_ref, args).map(|br| match br {
        dreamvm_error::BifReturn::Term(t) => t,
        dreamvm_error::BifReturn::Trap(_) => unreachable!("unexpected Trap"),
        dreamvm_error::BifReturn::ApplyFunCall { .. } => unreachable!("unexpected ApplyFunCall"),
    })
}

// ---------------------------------------------------------------------------
// prim_tty:tigetnum_nif/1
//
// OTP C source: prim_tty_nif.c:841 tty_tigetnum_nif
//   `return enif_make_int(env, tgetnum((char*)CAP.data));`
//
// OTP wrapper: prim_tty.erl:1405
//   `tigetnum(Char) -> tigetnum_nif([Char, 0]).`
//
// Return shape: BARE integer (tgetnum result).
//   - present cap: the numeric value (e.g. 80 for "co" on a standard terminal)
//   - absent cap:  -1 (tgetnum's "not present" sentinel)
//
// OTP 29.0.1 probe: prim_tty:tigetnum("co") -> 80 (bare int)
//                   prim_tty:tigetnum("nonexistent") -> -1
// ---------------------------------------------------------------------------

/// `tigetnum_nif(["co", 0])` -- the exact call shape from `tigetnum("co")`.
///
/// The OTP wrapper passes `[Char, 0]` as the iolist argument to the NIF.
/// The C NIF uses `enif_inspect_iolist_as_binary` to flatten it and calls
/// `tgetnum(name)`. The return is a BARE integer -- not `{ok, N}`.
///
/// OTP 29.0.1: `prim_tty:tigetnum("co")` returns `80` (bare integer on a
/// standard 80-column terminal), not `{ok, 80}`.
#[test]
fn tigetnum_nif_returns_bare_integer_on_known_cap() {
    let t = BifTable::new();
    // Exact wrapper call shape: tigetnum_nif([Char, 0]) where Char = "co"
    // "co" as iolist element then NUL: [[$c,$o], 0] = [[99,111], 0]
    // Or more precisely: tigetnum("co") -> tigetnum_nif(["co", 0])
    // where "co" is the string [99, 111].
    // The NIF flattens via enif_inspect_iolist_as_binary -> bytes "co\0".
    let char_co = list(&[int(b'c' as i64), int(b'o' as i64)]);
    let arg = list(&[char_co, int(0)]);
    let result = call(&t, "tigetnum_nif", &[arg]).expect("tigetnum_nif([\"co\", 0])");
    // Must be a BARE integer (the tgetnum result), NOT {ok, N} or {error, _}.
    // When terminfo is loaded, "co" (columns) returns the terminal width.
    // When terminfo is not loaded or "co" is absent, tgetnum returns -1.
    // Either way: always an integer.
    assert!(
        matches!(result.view(), ReprView::Int(_)),
        "tigetnum_nif must return a bare integer, got {:?}. \
         OTP C NIF: `enif_make_int(env, tgetnum((char*)CAP.data))` \
         (prim_tty_nif.c:841). Previous DREAM bug: returned {{ok, N}} \
         instead of the bare int.",
        result
    );
    // Sanity: the value must be -1 (not present) or a non-negative column count.
    if let ReprView::Int(n) = result.view() {
        assert!(
            n == -1 || n > 0,
            "tigetnum_nif result must be -1 (absent) or positive (col count), got {n}"
        );
    }
}

/// `tigetnum_nif([nonexistent_cap, 0])` -- absent capability returns -1 (bare int).
///
/// OTP C NIF: `tgetnum` returns -1 for an unknown/absent capability name.
/// DREAM must return bare `-1`, not `{error, undefined}` or similar.
///
/// OTP 29.0.1: `prim_tty:tigetnum("xyz_no_such_cap")` returns `-1`.
#[test]
fn tigetnum_nif_returns_minus_one_for_absent_cap() {
    let t = BifTable::new();
    // Build [NulTerminatedCapName, 0] iolist for a cap that no terminal has.
    let cap_chars: Vec<Term> = b"xyz_no_such_cap_ever"
        .iter()
        .map(|&b| int(b as i64))
        .collect();
    let cap_name = list(&cap_chars);
    let arg = list(&[cap_name, int(0)]);
    let result = call(&t, "tigetnum_nif", &[arg]).expect("tigetnum_nif absent cap");
    assert_eq!(
        result,
        int(-1),
        "tigetnum_nif for absent cap must return bare -1 (tgetnum sentinel). \
         OTP C NIF: `return enif_make_int(env, tgetnum(...))` where tgetnum \
         returns -1 for unknown capabilities (prim_tty_nif.c:841). \
         Previous DREAM bug: returned {{error, undefined}}."
    );
}

// ---------------------------------------------------------------------------
// prim_tty:tigetflag_nif/1
//
// OTP C source: prim_tty_nif.c:852 tty_tigetflag_nif
//   `if (tgetflag((char*)CAP.data)) return atom_true; return atom_false;`
//
// OTP wrapper: prim_tty.erl:1407
//   `tigetflag(Char) -> tigetflag_nif([Char, 0]).`
//
// Return shape: `true` or `false` atom. Already correct in DREAM.
// Pinning here to guard against regression.
//
// OTP 29.0.1 probe: prim_tty:tigetflag("xn") -> true
//                   prim_tty:tigetflag("nonexistent") -> false
// ---------------------------------------------------------------------------

/// `tigetflag_nif(["xn", 0])` -- exact OTP wrapper call shape.
///
/// "xn" is the "automatic right margin" flag, set on most terminal types
/// (xterm, xterm-256color). Returns `true` or `false`. DREAM correctly
/// returns atoms.
///
/// OTP C NIF: `tgetflag -> atom_true | atom_false`
/// (prim_tty_nif.c:852).
#[test]
fn tigetflag_nif_returns_boolean_atom_with_wrapper_shape() {
    let t = BifTable::new();
    let xn_chars: Vec<Term> = b"xn".iter().map(|&b| int(b as i64)).collect();
    let cap_name = list(&xn_chars);
    let arg = list(&[cap_name, int(0)]);
    let result = call(&t, "tigetflag_nif", &[arg]).expect("tigetflag_nif([\"xn\", 0])");
    // Must be the atom `true` or `false`.
    assert!(
        matches!(result.view(), ReprView::Atom(a) if a.atom().as_str() == "true" || a.atom().as_str() == "false"),
        "tigetflag_nif must return atom true or false, got {:?}. \
         OTP C NIF prim_tty_nif.c:852: `if (tgetflag(...)) return atom_true; return atom_false;`",
        result
    );
}

/// Absent flag returns `false`.
///
/// OTP C NIF: `tgetflag` returns 0 for unknown/absent flags -> `atom_false`.
#[test]
fn tigetflag_nif_absent_flag_returns_false_with_wrapper_shape() {
    let t = BifTable::new();
    let cap_chars: Vec<Term> = b"no_such_flag_xyz".iter().map(|&b| int(b as i64)).collect();
    let cap_name = list(&cap_chars);
    let arg = list(&[cap_name, int(0)]);
    let result = call(&t, "tigetflag_nif", &[arg]).expect("tigetflag_nif absent");
    assert_eq!(
        result,
        atom_term("false"),
        "tigetflag_nif for absent flag must return false atom. \
         OTP C NIF prim_tty_nif.c:852."
    );
}

// ---------------------------------------------------------------------------
// prim_tty:tigetstr_nif/1
//
// OTP C source: prim_tty_nif.c:865 tty_tigetstr_nif
//   hit:  `return enif_make_tuple2(env, atom_ok, enif_make_binary(env, &ret));`
//   miss: `if (!str) return atom_false;`
//   invalid cap: `if (str == (char*)-1) return enif_make_badarg(env);`
//
// OTP wrapper: prim_tty.erl:1409
//   `tigetstr(Char) -> tigetstr_nif([Char, 0]).`
//
// Return shape: `{ok, Binary} | false`. Already correct in DREAM.
// Pinning here to guard against regression.
//
// OTP 29.0.1 probe: prim_tty:tigetstr("sgr0") -> {ok, <<...>>} (reset string)
//                   prim_tty:tigetstr("nonexistent") -> false
// ---------------------------------------------------------------------------

/// `tigetstr_nif` with absent cap returns `false`.
///
/// OTP C NIF: `if (!str) return atom_false;`
/// (prim_tty_nif.c:865). Shape: `false` atom.
#[test]
fn tigetstr_nif_absent_cap_returns_false_with_wrapper_shape() {
    let t = BifTable::new();
    let cap_chars: Vec<Term> = b"no_such_str_xyz".iter().map(|&b| int(b as i64)).collect();
    let cap_name = list(&cap_chars);
    let arg = list(&[cap_name, int(0)]);
    let result = call(&t, "tigetstr_nif", &[arg]).expect("tigetstr_nif absent");
    assert_eq!(
        result,
        atom_term("false"),
        "tigetstr_nif for absent cap must return atom false. \
         OTP C NIF prim_tty_nif.c:865: `if (!str) return atom_false;`"
    );
}

/// `tigetstr_nif` with present cap returns `{ok, Binary}`.
///
/// When terminfo is loaded and the cap is known, tigetstr returns the escape
/// sequence as `{ok, Binary}`. If terminfo is not loaded (xterm not in env),
/// falls back to `false`.
///
/// OTP C NIF: `return enif_make_tuple2(env, atom_ok, enif_make_binary(env, &ret));`
/// (prim_tty_nif.c:865).
#[test]
fn tigetstr_nif_result_shape_is_ok_binary_or_false() {
    let t = BifTable::new();
    // "sgr0" is the reset escape sequence -- present on nearly all terminals.
    // Build [["sgr0"], 0] -- the exact wrapper call shape.
    let cap_chars: Vec<Term> = b"sgr0".iter().map(|&b| int(b as i64)).collect();
    let cap_name = list(&cap_chars);
    let arg = list(&[cap_name, int(0)]);
    let result = call(&t, "tigetstr_nif", &[arg]).expect("tigetstr_nif sgr0");
    // Valid results: {ok, Binary} (cap loaded) or false (terminfo absent).
    let valid = match result.view() {
        ReprView::Tuple(elems) if elems.len() == 2 => {
            matches!(elems[0].view(), ReprView::Atom(a) if a.atom().as_str() == "ok")
                && matches!(elems[1].view(), ReprView::Binary(_))
        }
        ReprView::Atom(a) => a.atom().as_str() == "false",
        _ => false,
    };
    assert!(
        valid,
        "tigetstr_nif must return {{ok, Binary}} or false, got {:?}. \
         OTP C NIF prim_tty_nif.c:865.",
        result
    );
}

// ---------------------------------------------------------------------------
// prim_tty:wcwidth/1
//
// OTP C source: prim_tty_nif.c:309 wcwidth_nif
//   hit (printable): `return enif_make_int(env, width);`  -- bare int
//   miss (control):  `return make_error(env, enif_make_atom(env, "not_printable"));`
//
// The C NIF takes an int codepoint: `enif_get_int(env, argv[0], &i)`.
// DREAM takes an `Repr::Int`. Already correct (fixed in the prim_tty arc).
//
// OTP 29.0.1 probe: prim_tty:wcwidth($A) -> 1 (bare int, not {ok,1})
// ---------------------------------------------------------------------------

/// `wcwidth($A)` returns bare integer `1`.
///
/// OTP C NIF: `return enif_make_int(env, width)` (prim_tty_nif.c:322).
/// NOT wrapped in `{ok, _}`. Already correct post arc-fix; pinned here.
#[test]
fn wcwidth_ascii_returns_bare_int_one() {
    let t = BifTable::new();
    let result = call(&t, "wcwidth", &[int(b'A' as i64)]).expect("wcwidth $A");
    assert_eq!(
        result,
        int(1),
        "wcwidth($A) must return bare integer 1. \
         OTP C NIF prim_tty_nif.c:322: `return enif_make_int(env, width)`."
    );
}

/// `wcwidth` for a control character returns `{error, not_printable}`.
///
/// OTP C NIF: `if (width == -1) return make_error(env, not_printable)`.
/// Codepoint 1 (SOH, a control character) has width -1.
#[test]
fn wcwidth_control_char_returns_error_not_printable() {
    let t = BifTable::new();
    // Codepoint 1 (SOH) is a control character, wcwidth returns -1 -> {error, not_printable}
    let result = call(&t, "wcwidth", &[int(1)]).expect("wcwidth control");
    assert!(
        matches!(result.view(), ReprView::Tuple(elems)
            if elems.len() == 2
            && matches!(elems[0].view(), ReprView::Atom(a) if a.atom().as_str() == "error")
            && matches!(elems[1].view(), ReprView::Atom(a) if a.atom().as_str() == "not_printable")),
        "wcwidth for control char must return {{error, not_printable}}, got {:?}. \
         OTP C NIF prim_tty_nif.c:316.",
        result
    );
}
