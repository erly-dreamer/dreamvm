//! `io:` formatting BIFs: `io:format/1,2,3` and `io:fwrite/1,2,3`.
//!
//! Phoenix logging, OTP crash reports, and ordinary `io:format/2` debugging
//! all route through these. Before v0.4 the entire `io:` module was `undef`.
//!
//! ## What this module implements
//!
//! A focused subset of OTP's `io_lib:format/2` control sequences, matching
//! `lib/stdlib/src/io_lib_format.erl`:
//!
//! - `~p` -- pretty-print a term (reuses `Display for Term`, which renders
//!   OTP `~p`-style output).
//! - `~w` -- write a term without pretty-printing. DREAM's `Display` does not
//!   line-wrap, so `~w` and `~p` produce identical output here; the directives
//!   are kept distinct so arg consumption and field handling match OTP.
//! - `~s` -- a string (Erlang char-code list, binary, or atom).
//! - `~b` -- an integer in base 10.
//! - `~c` -- a character (integer code point, masked to latin-1 per OTP).
//! - `~e` / `~f` / `~g` -- floats (scientific / fixed / shortest).
//! - `~n` -- newline.
//! - `~~` -- a literal tilde.
//! - `~i` -- ignore: consume one arg and produce no output.
//!   OTP: `io_lib_format.erl:529` `control_small($i, [_A], ...)`.
//! - `~t` modifier -- unicode-translation prefix (`~ts`, `~tp`, `~tw`). For
//!   DREAM's current term model `~t` sets the encoding to unicode; `~ts`
//!   accepts unicode strings and UTF-8 binaries (behaves like `~s` on the
//!   current term representation), `~tp`/`~tw` behave like `~p`/`~w`. The
//!   modifier is consumed by the spec parser and has no additional effect
//!   beyond what the underlying directive already does. OTP:
//!   `io_lib_format.erl:241` `modifiers([$t|Fmt], Args, Spec)`.
//!
//! Field width and precision modifiers are honoured where they apply
//! (`~5w`, `~-10s`, `~.2f`, `~.3e`, `~10.2f`). The `*` field/precision form
//! (`~*w`) consumes an integer argument for the width, matching
//! `io_lib_format:field_value/2`.
//!
//! ## Pure core + I/O shell
//!
//! [`format_to_string`] is the pure formatter: `(Format, Args) -> Result<String,
//! Exception>`. It performs no I/O, so it is exhaustively unit-testable. The
//! `#[bif]` bodies call it and then write the result to stdout (or stderr for
//! the `standard_error` device), returning `ok`.
//!
//! ## OTP behaviour matched
//!
//! - Arg-count mismatch -> `error:badarg`. OTP raises `badarg` from
//!   `io_lib_format:collect_cc/2` when a control char has no argument, and
//!   the calling `io:format/2` surfaces it. We mirror this: running out of
//!   args mid-directive, or leftover args after the format string is
//!   consumed, is `badarg`.
//! - Format must be a string (char-code list) or binary. A bare atom Format
//!   is the deprecated `io:format(atom)` form; OTP treats a non-list/binary
//!   Format as `badarg` in `io_lib:format/2`, so we do too.
//! - `~c` masks its code point to latin-1 (`A band 255`):
//!   `io_lib_format.erl:525` `control_small($c, ...)`.
//! - `~b` default base is 10: `io_lib_format.erl:590` `base(none) -> 10`.
//!
//! OTP source of truth: `lib/stdlib/src/io_lib_format.erl`
//! (`collect_cseq/2`, `field_width/2`, `precision/2`, `collect_cc/2`,
//! `control_small/7`).

use std::fmt::Write as _;

use dreamvm_error::Exception;
use dreamvm_term::{Repr, Term};

/// Reduction cost for `io:format` / `io:fwrite`.
///
/// Formatting cost scales with the term sizes, but OTP charges these as
/// ordinary BIF calls; a flat cost is adequate at v0.4 and consistent with
/// the other stdlib BIF entries.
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
/// routes to stdout. DREAM does not model the full IO-server protocol at
/// v0.4, so any non-`standard_error` device is treated as stdout.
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

/// Decode the Format argument into a `Vec<u32>` of code points.
///
/// Accepts an Erlang string (proper list of integer char codes) or a binary
/// (latin-1 / UTF-8 bytes, taken as-is byte-per-code-point). Returns `None`
/// for any other shape (atom, improper list, non-integer element, etc.),
/// which the caller maps to `badarg`.
///
/// OTP source: `io_lib:format/2` requires a `string()` (char list) or binary;
/// a non-list/binary Format raises `badarg`.
fn format_chars(format: &Term) -> Option<Vec<u32>> {
    match &format.0 {
        Repr::Binary(bytes) => Some(bytes.iter().map(|b| *b as u32).collect()),
        Repr::Nil => Some(Vec::new()),
        Repr::Cons(_) => {
            let mut out = Vec::new();
            let mut cur = format;
            loop {
                match &cur.0 {
                    Repr::Nil => return Some(out),
                    Repr::Cons(cell) => {
                        match &cell.0.0 {
                            Repr::Int(n) if *n >= 0 => out.push(*n as u32),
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

/// Collect a proper Erlang list into a `Vec<Term>`.
///
/// Returns `None` for an improper list. `Nil` yields the empty vec.
fn collect_args(args: &Term) -> Option<Vec<Term>> {
    let mut out = Vec::new();
    let mut cur = args;
    loop {
        match &cur.0 {
            Repr::Nil => return Some(out),
            Repr::Cons(cell) => {
                out.push(cell.0.clone());
                cur = &cell.1;
            }
            _ => return None,
        }
    }
}

// ---------------------------------------------------------------------------
// Directive parsing
// ---------------------------------------------------------------------------

/// Field-width adjustment direction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Adjust {
    Left,
    Right,
}

/// A parsed control sequence's field width / precision modifiers.
struct Spec {
    /// Field width (`None` = unspecified).
    width: Option<usize>,
    /// Adjustment: `right` by default, `left` when the width was negative.
    adjust: Adjust,
    /// Precision after `.` (`None` = unspecified).
    precision: Option<usize>,
}

/// Parse an optional decimal integer or `*` (consumes an arg) from the format
/// cursor. Mirrors `io_lib_format:field_value/2`.
///
/// Returns `Some(value)` if a width/precision number was present, `None`
/// otherwise. A `*` consumes one integer argument (which may be negative,
/// signalling left-adjust per `field_width/3`); a literal digit run is always
/// non-negative since the `-` sign is handled by the caller.
fn parse_field_value(
    chars: &[u32],
    pos: &mut usize,
    args: &mut std::vec::IntoIter<Term>,
) -> Result<Option<i64>, Exception> {
    if *pos < chars.len() && chars[*pos] == b'*' as u32 {
        *pos += 1;
        let a = args.next().ok_or_else(Exception::badarg_no_interner)?;
        match &a.0 {
            Repr::Int(n) => Ok(Some(*n)),
            _ => Err(Exception::badarg_no_interner()),
        }
    } else if *pos < chars.len() && is_ascii_digit(chars[*pos]) {
        let mut v: i64 = 0;
        while *pos < chars.len() && is_ascii_digit(chars[*pos]) {
            v = v
                .checked_mul(10)
                .and_then(|x| x.checked_add((chars[*pos] - b'0' as u32) as i64))
                .ok_or_else(Exception::badarg_no_interner)?;
            *pos += 1;
        }
        Ok(Some(v))
    } else {
        Ok(None)
    }
}

/// ASCII-digit test on a `u32` code point.
#[inline]
fn is_ascii_digit(c: u32) -> bool {
    (b'0' as u32..=b'9' as u32).contains(&c)
}

/// Parse the field-width / precision spec following a `~`.
///
/// Cursor is positioned just after the `~`. On return it points at the
/// control character. Mirrors `io_lib_format:collect_cseq/2`'s
/// `field_width` + `precision` (`pad_char` and the `t/l/k/K` modifiers are
/// out of scope for v0.4 -- the modifiers are silently skipped if present so
/// a `~tp` does not crash, but they have no behavioural effect here).
fn parse_spec(
    chars: &[u32],
    pos: &mut usize,
    args: &mut std::vec::IntoIter<Term>,
) -> Result<Spec, Exception> {
    // Field width, optionally negated (left-adjust). A leading `-` in the
    // format string sets left-adjust; a `*` arg that is itself negative does
    // the same (io_lib_format `field_width/3` handles F < 0).
    let mut adjust = Adjust::Right;
    if *pos < chars.len() && chars[*pos] == b'-' as u32 {
        adjust = Adjust::Left;
        *pos += 1;
    }
    let width = match parse_field_value(chars, pos, args)? {
        Some(w) if w < 0 => {
            adjust = Adjust::Left;
            Some((-w) as usize)
        }
        Some(w) => Some(w as usize),
        None => None,
    };

    // Precision: a `.` followed by an optional field value.
    let precision = if *pos < chars.len() && chars[*pos] == b'.' as u32 {
        *pos += 1;
        match parse_field_value(chars, pos, args)? {
            Some(p) if p >= 0 => Some(p as usize),
            Some(_) => return Err(Exception::badarg_no_interner()),
            None => None,
        }
    } else {
        None
    };

    // Skip the t/l/k modifiers (encoding/strings/maps-order). The `K` form
    // consumes an argument; honour that so arg counting stays correct.
    loop {
        if *pos >= chars.len() {
            break;
        }
        match chars[*pos] as u8 {
            b't' | b'l' | b'k' => {
                *pos += 1;
            }
            b'K' => {
                *pos += 1;
                let _ = args.next().ok_or_else(Exception::badarg_no_interner)?;
            }
            _ => break,
        }
    }

    Ok(Spec {
        width,
        adjust,
        precision,
    })
}

// ---------------------------------------------------------------------------
// Field adjustment
// ---------------------------------------------------------------------------

/// Pad `s` to the field width per `spec`, matching `io_lib_format:adjust/3`.
///
/// No width => unchanged. Right-adjust pads on the left, left-adjust pads on
/// the right. Pad char is space (the `~.Pad` form is out of scope at v0.4).
/// If the string already exceeds the field width it is returned unchanged
/// (OTP does not truncate term output to the field width for `~w`/`~p`).
fn adjust(s: String, spec: &Spec) -> String {
    let Some(width) = spec.width else {
        return s;
    };
    let len = s.chars().count();
    if len >= width {
        return s;
    }
    let pad = " ".repeat(width - len);
    match spec.adjust {
        Adjust::Right => format!("{pad}{s}"),
        Adjust::Left => format!("{s}{pad}"),
    }
}

// ---------------------------------------------------------------------------
// Argument rendering for ~s / ~c / ~b
// ---------------------------------------------------------------------------

/// Render a `~s` argument: an Erlang string (char-code list), binary, or atom.
///
/// OTP source: `io_lib_format.erl` `control_small($s, ...)` and
/// `control_limited($s, ...)` -- accepts iolists, binaries, and atoms.
fn render_string(arg: &Term) -> Result<String, Exception> {
    match &arg.0 {
        Repr::Binary(bytes) => {
            // latin-1 bytes -> chars (matches latin1 default encoding).
            Ok(bytes.iter().map(|b| *b as char).collect())
        }
        Repr::Atom(a) => Ok(a.atom().as_str().to_string()),
        Repr::Nil => Ok(String::new()),
        Repr::Cons(_) => {
            let mut out = String::new();
            string_iolist(arg, &mut out)?;
            Ok(out)
        }
        _ => Err(Exception::badarg_no_interner()),
    }
}

/// Append an iolist (possibly nested) of char codes / binaries to `out`.
///
/// A `~s` arg is an iodata value: a (possibly deep) list of integers in
/// 0..=255 (latin1) and binaries. Anything else is `badarg`.
fn string_iolist(term: &Term, out: &mut String) -> Result<(), Exception> {
    match &term.0 {
        Repr::Nil => Ok(()),
        Repr::Binary(bytes) => {
            for b in bytes {
                out.push(*b as char);
            }
            Ok(())
        }
        Repr::Int(n) if *n >= 0 && *n <= 0x10FFFF => {
            let c = char::from_u32(*n as u32).ok_or_else(Exception::badarg_no_interner)?;
            out.push(c);
            Ok(())
        }
        Repr::Cons(_) => {
            let mut cur = term;
            loop {
                match &cur.0 {
                    Repr::Nil => return Ok(()),
                    Repr::Cons(cell) => {
                        string_iolist(&cell.0, out)?;
                        cur = &cell.1;
                    }
                    // Improper tail: a trailing binary is valid iodata.
                    Repr::Binary(_) => return string_iolist(cur, out),
                    _ => return Err(Exception::badarg_no_interner()),
                }
            }
        }
        _ => Err(Exception::badarg_no_interner()),
    }
}

/// Render a `~b` integer in base 10.
///
/// OTP source: `io_lib_format.erl` `control_small($b, ...)` with default
/// `base(none) -> 10`. A non-integer argument is `badarg`.
fn render_base10(arg: &Term) -> Result<String, Exception> {
    match &arg.0 {
        Repr::Int(n) => Ok(n.to_string()),
        Repr::BigInt(n) => Ok(n.to_string()),
        _ => Err(Exception::badarg_no_interner()),
    }
}

/// Render a `~c` character: a code point masked to latin-1.
///
/// OTP source: `io_lib_format.erl:525` `control_small($c, [A], ...) when
/// is_integer(A) -> char(A band 255, ...)`. The precision (when given) repeats
/// the char that many times (`char/5` uses P as a count); we honour a simple
/// repeat count via precision.
fn render_char(arg: &Term, spec: &Spec) -> Result<String, Exception> {
    let code = match &arg.0 {
        Repr::Int(n) => *n,
        _ => return Err(Exception::badarg_no_interner()),
    };
    let byte = (code & 0xFF) as u8;
    let count = spec.precision.unwrap_or(1);
    Ok((byte as char).to_string().repeat(count))
}

// ---------------------------------------------------------------------------
// Float rendering: ~e / ~f / ~g
// ---------------------------------------------------------------------------

/// Extract an `f64` from a float argument.
///
/// OTP's `~e`/`~f`/`~g` require `is_float(A)`; an integer or other term is
/// `badarg`. (OTP does NOT auto-promote integers for float directives.)
fn float_arg(arg: &Term) -> Result<f64, Exception> {
    match &arg.0 {
        Repr::Float(v) => Ok(*v),
        _ => Err(Exception::badarg_no_interner()),
    }
}

/// `~f`: fixed-point notation. Default precision 6.
///
/// OTP source: `io_lib_format:fwrite_f/5` -> `float_to_list(Fl, [{decimals, P}])`
/// with `P` defaulting to 6.
fn render_f(v: f64, spec: &Spec) -> String {
    let p = spec.precision.unwrap_or(6);
    format!("{v:.p$}")
}

/// `~e`: scientific notation. Default precision 6; OTP shows `P-1` digits
/// after the point with one leading digit.
///
/// OTP source: `io_lib_format:fwrite_e/5`. OTP's `~e` precision counts total
/// significant digits (default 6), so the mantissa carries `P-1` fractional
/// digits. Rust's `{:e}` uses a similar `digits-after-point` count, so we pass
/// `P-1`. OTP renders the exponent with a sign and at least two digits
/// (e.g. `1.00000e+00`); we normalise Rust's `1e0` to that shape.
fn render_e(v: f64, spec: &Spec) -> String {
    let p = spec.precision.unwrap_or(6).max(1);
    let frac = p - 1;
    let raw = format!("{v:.frac$e}");
    normalise_exponent(&raw)
}

/// Normalise a Rust `{:e}` mantissa+exponent string to OTP's `~e` shape:
/// `<mantissa>e<sign><at-least-two-digit-exponent>`.
fn normalise_exponent(raw: &str) -> String {
    let Some(epos) = raw.find('e') else {
        return raw.to_string();
    };
    let (mantissa, exp) = raw.split_at(epos);
    let exp = &exp[1..]; // drop the 'e'
    let (sign, digits) = if let Some(rest) = exp.strip_prefix('-') {
        ('-', rest)
    } else if let Some(rest) = exp.strip_prefix('+') {
        ('+', rest)
    } else {
        ('+', exp)
    };
    let digits = if digits.len() < 2 {
        format!("{digits:0>2}")
    } else {
        digits.to_string()
    };
    format!("{mantissa}e{sign}{digits}")
}

/// `~g`: shortest of `~e`/`~f`, OTP's general float format.
///
/// OTP source: `io_lib_format:fwrite_g/1`. OTP uses fixed notation for
/// magnitudes in `[0.1, 10000)` and scientific otherwise, with 6 significant
/// digits by default. This is a close approximation: we use fixed for that
/// magnitude band and scientific beyond it.
fn render_g(v: f64, spec: &Spec) -> String {
    let p = spec.precision.unwrap_or(6).max(1);
    let abs = v.abs();
    if v == 0.0 || (0.1..100000.0).contains(&abs) {
        // Fixed; OTP's ~g shows P significant digits. Approximate by P
        // fractional digits scaled to the integer part's width.
        let int_digits = if abs >= 1.0 {
            (abs.log10().floor() as i64 + 1).max(1) as usize
        } else {
            1
        };
        let frac = p.saturating_sub(int_digits);
        // Trim is not done by OTP for ~g fixed; leave as-is.
        format!("{v:.frac$}")
    } else {
        let frac = p - 1;
        normalise_exponent(&format!("{v:.frac$e}"))
    }
}

// ---------------------------------------------------------------------------
// The pure formatter
// ---------------------------------------------------------------------------

/// Format `format` with `args`, producing the output string.
///
/// `format` is the Format argument (char-code list or binary); `args` is the
/// argument list term (a proper Erlang list). This is the pure, I/O-free core
/// shared by every `io:format` / `io:fwrite` arity.
///
/// Errors with `error:badarg` on: a non-string/binary Format, a non-list args,
/// an arg-count mismatch (too few or too many args), a malformed directive, or
/// a type-mismatched argument for a directive (e.g. `~b` with a non-integer).
///
/// OTP source: `lib/stdlib/src/io_lib_format.erl` `collect/3` + `build/2`.
pub fn format_to_string(format: &Term, args: &Term) -> Result<String, Exception> {
    let chars = format_chars(format).ok_or_else(Exception::badarg_no_interner)?;
    let arg_vec = collect_args(args).ok_or_else(Exception::badarg_no_interner)?;
    let mut args_iter = arg_vec.into_iter();

    let mut out = String::new();
    let mut pos = 0;
    while pos < chars.len() {
        let ch = chars[pos];
        if ch != b'~' as u32 {
            // Ordinary character. Code points beyond U+10FFFF cannot occur
            // (format_chars yields valid scalar candidates); guard anyway.
            if let Some(c) = char::from_u32(ch) {
                out.push(c);
            } else {
                return Err(Exception::badarg_no_interner());
            }
            pos += 1;
            continue;
        }

        // Consume the `~`.
        pos += 1;
        if pos > chars.len() {
            return Err(Exception::badarg_no_interner());
        }

        let spec = parse_spec(&chars, &mut pos, &mut args_iter)?;
        if pos >= chars.len() {
            // `~` (with optional modifiers) but no control char.
            return Err(Exception::badarg_no_interner());
        }
        let control = chars[pos];
        pos += 1;

        match control as u8 {
            b'~' => {
                // Literal tilde; consumes no argument.
                out.push_str(&adjust("~".to_string(), &spec));
            }
            b'n' => {
                // Newline; consumes no argument.
                out.push_str(&adjust("\n".to_string(), &spec));
            }
            b'p' | b'w' => {
                let a = args_iter.next().ok_or_else(Exception::badarg_no_interner)?;
                // Both reuse Display (OTP ~p shape). DREAM does not line-wrap,
                // so ~w == ~p output here; distinct directives keep arg
                // consumption identical to OTP.
                let mut s = String::new();
                let _ = write!(s, "{a}");
                out.push_str(&adjust(s, &spec));
            }
            b's' => {
                let a = args_iter.next().ok_or_else(Exception::badarg_no_interner)?;
                let mut s = render_string(&a)?;
                // ~s precision truncates the string to P chars (OTP string/6).
                if let Some(p) = spec.precision {
                    s = s.chars().take(p).collect();
                }
                out.push_str(&adjust(s, &spec));
            }
            b'b' => {
                let a = args_iter.next().ok_or_else(Exception::badarg_no_interner)?;
                out.push_str(&adjust(render_base10(&a)?, &spec));
            }
            b'c' => {
                let a = args_iter.next().ok_or_else(Exception::badarg_no_interner)?;
                // ~c uses precision as a repeat count, handled in render_char;
                // do not re-apply it as field precision in adjust.
                let s = render_char(&a, &spec)?;
                let field_spec = Spec {
                    width: spec.width,
                    adjust: spec.adjust,
                    precision: None,
                };
                out.push_str(&adjust(s, &field_spec));
            }
            b'e' => {
                let a = args_iter.next().ok_or_else(Exception::badarg_no_interner)?;
                out.push_str(&adjust(render_e(float_arg(&a)?, &spec), &spec));
            }
            b'f' => {
                let a = args_iter.next().ok_or_else(Exception::badarg_no_interner)?;
                out.push_str(&adjust(render_f(float_arg(&a)?, &spec), &spec));
            }
            b'g' => {
                let a = args_iter.next().ok_or_else(Exception::badarg_no_interner)?;
                out.push_str(&adjust(render_g(float_arg(&a)?, &spec), &spec));
            }
            b'i' => {
                // Ignore: consume one argument, produce no output.
                //
                // OTP source: `io_lib_format.erl:529`
                //   `control_small($i, [_A], _F, _Adj, _P, _Pad, _Enc) -> []`
                // Consumes the arg but emits nothing. Used in format strings
                // like `"~w~i~n"` to discard a value while keeping arg order.
                let _ = args_iter.next().ok_or_else(Exception::badarg_no_interner)?;
                // No output; field width is irrelevant.
            }
            _ => {
                // Unknown / unsupported directive.
                return Err(Exception::badarg_no_interner());
            }
        }
    }

    // Leftover arguments are an arg-count mismatch -> badarg, matching OTP
    // (io_lib:format/2 fails if not all args are consumed).
    if args_iter.next().is_some() {
        return Err(Exception::badarg_no_interner());
    }

    Ok(out)
}

// ---------------------------------------------------------------------------
// I/O shell + BIF bodies
// ---------------------------------------------------------------------------

/// Format and write to the given device, returning `ok`.
fn format_and_write(device: Device, format: &Term, args: &Term) -> Result<Term, Exception> {
    let s = format_to_string(format, args)?;
    match device {
        Device::Stdout => {
            use std::io::Write as _;
            let _ = std::io::stdout().write_all(s.as_bytes());
        }
        Device::Stderr => {
            use std::io::Write as _;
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

    // --- ~~ and literal text ----------------------------------------------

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

    // --- ~p / ~w ----------------------------------------------------------

    #[test]
    fn tilde_w_integer() {
        assert_eq!(fmt("~w", vec![Term::from(42i64)]).unwrap(), "42");
    }

    #[test]
    fn tilde_p_atom() {
        assert_eq!(fmt("~p", vec![atom("ok")]).unwrap(), "ok");
    }

    #[test]
    fn tilde_p_matches_display_for_tuple() {
        // ~p must match Display for Term (OTP ~p shape).
        let tuple = Term(Repr::Tuple(vec![atom("ok"), Term::from(1i64)]));
        let expected = format!("{tuple}");
        assert_eq!(fmt("~p", vec![tuple]).unwrap(), expected);
    }

    #[test]
    fn tilde_p_list_renders_as_string() {
        // A printable char-code list renders as a quoted string via Display.
        let s = estr("hi");
        let expected = format!("{s}");
        assert_eq!(fmt("~p", vec![s]).unwrap(), expected);
        assert_eq!(expected, "\"hi\"");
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

    #[test]
    fn tilde_s_precision_truncates() {
        assert_eq!(fmt("~.3s", vec![estr("hello")]).unwrap(), "hel");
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

    #[test]
    fn tilde_c_masks_to_latin1() {
        // 321 band 255 = 65 = 'A'.
        assert_eq!(fmt("~c", vec![Term::from(321i64)]).unwrap(), "A");
    }

    #[test]
    fn tilde_c_precision_repeats() {
        assert_eq!(fmt("~3c", vec![Term::from(65i64)]).unwrap(), "  A");
        // precision form repeats; "~.3c" repeats 'A' three times.
        assert_eq!(fmt("~.3c", vec![Term::from(65i64)]).unwrap(), "AAA");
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

    #[test]
    fn field_width_exceeded_not_truncated() {
        assert_eq!(fmt("~2w", vec![Term::from(12345i64)]).unwrap(), "12345");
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
    fn tilde_e_scientific() {
        // 1000.0 with default precision 6 -> 1.00000e+03.
        assert_eq!(
            fmt("~e", vec![Term::from(1000.0f64)]).unwrap(),
            "1.00000e+03"
        );
    }

    #[test]
    fn tilde_e_precision() {
        assert_eq!(
            fmt("~.3e", vec![Term::from(1234.0f64)]).unwrap(),
            "1.23e+03"
        );
    }

    #[test]
    fn tilde_g_fixed_band() {
        // In [0.1, 100000) -> fixed notation.
        let out = fmt("~g", vec![Term::from(1.5f64)]).unwrap();
        assert!(out.starts_with("1.5"), "got {out}");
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

    // --- Format type validation -------------------------------------------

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

    // --- ~i (ignore) ----------------------------------------------------------

    /// `~i` consumes its argument and emits nothing.
    ///
    /// OTP source: `io_lib_format.erl:529`
    ///   `control_small($i, [_A], _F, _Adj, _P, _Pad, _Enc) -> []`
    #[test]
    fn tilde_i_consumes_arg_produces_no_output() {
        // The arg is consumed (no leftover error), nothing is emitted.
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
    fn tilde_i_with_atom_arg_ok() {
        assert_eq!(fmt("~i", vec![atom("foo")]).unwrap(), "");
    }

    #[test]
    fn tilde_i_with_no_arg_is_badarg() {
        // No argument available -> badarg.
        assert!(fmt("~i", vec![]).is_err());
    }

    // --- ~t modifier ----------------------------------------------------------

    /// `~t` (unicode translation) modifier is consumed by the spec parser.
    /// For DREAM's term model, `~tp` / `~tw` behave identically to `~p` / `~w`.
    /// `~ts` accepts the same inputs as `~s` (char-code list or binary).
    ///
    /// OTP source: `io_lib_format.erl:241`
    ///   `modifiers([$t|Fmt], Args, Spec) -> modifiers(Fmt, Args, Spec#{encoding => unicode})`
    #[test]
    fn tilde_tp_same_as_p() {
        // ~tp over an integer is the same as ~p.
        let out_p = fmt("~p", vec![Term::from(7i64)]).unwrap();
        let out_tp = fmt("~tp", vec![Term::from(7i64)]).unwrap();
        assert_eq!(out_tp, out_p);
    }

    #[test]
    fn tilde_tw_same_as_w() {
        let out_w = fmt("~w", vec![atom("hello")]).unwrap();
        let out_tw = fmt("~tw", vec![atom("hello")]).unwrap();
        assert_eq!(out_tw, out_w);
    }

    #[test]
    fn tilde_ts_binary_treated_as_string() {
        // ~ts on a binary should yield the same text as ~s.
        let bin = Term(Repr::Binary(b"world".to_vec()));
        assert_eq!(fmt("~ts", vec![bin.clone()]).unwrap(), "world");
        assert_eq!(fmt("~s", vec![bin]).unwrap(), "world");
    }

    #[test]
    fn tilde_ts_atom_yields_atom_name() {
        assert_eq!(fmt("~ts", vec![atom("abc")]).unwrap(), "abc");
    }
}
