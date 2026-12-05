//! Term rendering per dialect.
//!
//! Compound terms are walked through an explicit heap frame stack rather than
//! by recursion, so an unlimited render is safe at any nesting depth. See
//! [`fmt_term`].

use std::fmt;

use erly_etf::Term;
use erly_symbols::{Atom, write_atom_name};
use num_bigint::BigUint;

use crate::dialect::{Dialect, atom_fmt, node_fmt};

/// A partially-rendered compound term, parked on [`fmt_term`]'s frame stack
/// while one of its children is rendered.
///
/// One variant per compound shape. Each holds the child slice, the index of
/// the next child, and whatever sub-position that shape needs to know which
/// separator comes next.
enum Frame<'a> {
    List {
        elements: &'a [Term],
        tail: &'a Term,
        next: usize,
        /// Set once the improper tail has been offered, so the frame closes
        /// on the following call rather than offering it again.
        tail_offered: bool,
    },
    Tuple {
        elements: &'a [Term],
        next: usize,
    },
    Map {
        pairs: &'a [(Term, Term)],
        next: usize,
        /// `true` between a pair's key and its value.
        want_value: bool,
        /// The dialect's closing brace.
        close: &'static str,
    },
    Record {
        fields: &'a [(Atom, Term)],
        next: usize,
        /// `true` while inside a `{FieldName, Value}` pair, so the next call
        /// closes it before moving on.
        in_pair: bool,
        is_exported: bool,
    },
}

/// Render `term` in `dialect` into `f`, truncating past `max_depth` nesting
/// levels when one is given.
///
/// `max_depth` is `None` for an unlimited render (the `Dialect::term`
/// default, whose OTP counterpart is `~p`) and `Some(limit)` for a
/// caller-selected bound (`Dialect::term_limited`, whose counterpart is
/// `~P` / `~W`). A term at nesting depth `>= limit` renders as `...`; the
/// root is at depth 0.
///
/// Nesting is not on the native call stack. This renderer used to recurse and
/// carried a hardcoded ten-level cap to keep that safe, which silently
/// truncated ordinary terms with no way for the caller to say otherwise --
/// OTP's `~p` has no cap at all, and its `~P` / `~W` take the depth from the
/// caller. Compound state lives in `frames` on the heap instead, so an
/// unlimited render is bounded by memory (resilience discipline,
/// `CONTRIBUTING.md`).
pub(crate) fn fmt_term(
    f: &mut fmt::Formatter<'_>,
    dialect: Dialect,
    term: &Term,
    max_depth: Option<usize>,
) -> fmt::Result {
    let mut frames: Vec<Frame<'_>> = Vec::new();
    let mut current = term;

    loop {
        // Render `current`: `...` past the caller's bound, otherwise a leaf,
        // otherwise a compound's opener plus the frame its children walk
        // through. The bound is checked before the opener, so a truncated
        // compound contributes only the marker.
        if max_depth.is_some_and(|limit| frames.len() >= limit) {
            f.write_str("...")?;
        } else if let Some(frame) = open_compound(f, dialect, current)? {
            frames.push(frame);
        } else {
            fmt_leaf(f, dialect, current)?;
        }

        // Ask the innermost frame for its next child, closing frames that
        // have none left.
        current = loop {
            let Some(frame) = frames.last_mut() else {
                return Ok(());
            };
            match next_child(f, dialect, frame)? {
                Some(child) => break child,
                None => {
                    frames.pop();
                }
            }
        };
    }
}

/// Write a compound term's opening text and return the frame its children are
/// walked through. Returns `None` for a leaf, which the caller renders whole.
fn open_compound<'a>(
    f: &mut fmt::Formatter<'_>,
    dialect: Dialect,
    term: &'a Term,
) -> Result<Option<Frame<'a>>, fmt::Error> {
    Ok(Some(match term {
        Term::List { elements, tail } => {
            f.write_str("[")?;
            Frame::List {
                elements,
                tail: tail.as_ref(),
                next: 0,
                tail_offered: false,
            }
        }
        Term::Tuple(elements) => {
            f.write_str("{")?;
            Frame::Tuple { elements, next: 0 }
        }
        Term::Map(pairs) => {
            // Open brace depends on dialect: `#{` for Erlang/Gleam, `%{` for Elixir.
            let (open, close) = match dialect {
                Dialect::Elixir => ("%{", "}"),
                Dialect::Erlang | Dialect::Gleam => ("#{", "}"),
            };
            f.write_str(open)?;
            Frame::Map {
                pairs,
                next: 0,
                want_value: false,
                close,
            }
        }
        Term::NativeRecord(record) => {
            f.write_str("records:create(")?;
            atom_fmt::fmt_atom(f, dialect, &record.module)?;
            f.write_str(", ")?;
            atom_fmt::fmt_atom(f, dialect, &record.name)?;
            f.write_str(", [")?;
            Frame::Record {
                fields: &record.fields,
                next: 0,
                in_pair: false,
                is_exported: record.is_exported,
            }
        }
        _ => return Ok(None),
    }))
}

/// Write whatever separator precedes the frame's next child and return that
/// child, or write the frame's closing text and return `None`.
fn next_child<'a>(
    f: &mut fmt::Formatter<'_>,
    dialect: Dialect,
    frame: &mut Frame<'a>,
) -> Result<Option<&'a Term>, fmt::Error> {
    match frame {
        Frame::List {
            elements,
            tail,
            next,
            tail_offered,
        } => {
            if let Some(element) = elements.get(*next) {
                if *next > 0 {
                    f.write_str(", ")?;
                }
                *next += 1;
                return Ok(Some(element));
            }
            if !*tail_offered {
                *tail_offered = true;
                // A `Nil` tail prints nothing: it is the proper-list
                // terminator. Any other tail is rendered after `|`. A
                // list tail is a stored continuation, so `[1|[2]]`
                // re-reads as the same list as `[1,2]`; only a non-list
                // tail is an improper tail.
                if !matches!(tail, Term::Nil) {
                    f.write_str("|")?;
                    return Ok(Some(tail));
                }
            }
            f.write_str("]")?;
            Ok(None)
        }
        Frame::Tuple { elements, next } => {
            if let Some(element) = elements.get(*next) {
                if *next > 0 {
                    f.write_str(", ")?;
                }
                *next += 1;
                return Ok(Some(element));
            }
            f.write_str("}")?;
            Ok(None)
        }
        Frame::Map {
            pairs,
            next,
            want_value,
            close,
        } => {
            if *want_value {
                *want_value = false;
                let value = &pairs[*next].1;
                *next += 1;
                f.write_str(" => ")?;
                return Ok(Some(value));
            }
            match pairs.get(*next) {
                Some((key, _)) => {
                    if *next > 0 {
                        f.write_str(", ")?;
                    }
                    *want_value = true;
                    Ok(Some(key))
                }
                None => {
                    f.write_str(close)?;
                    Ok(None)
                }
            }
        }
        Frame::Record {
            fields,
            next,
            in_pair,
            is_exported,
        } => {
            if *in_pair {
                // The field value just finished; close its `{Name, Value}`.
                *in_pair = false;
                *next += 1;
                f.write_str("}")?;
            }
            match fields.get(*next) {
                Some((field_name, value)) => {
                    if *next > 0 {
                        f.write_str(", ")?;
                    }
                    f.write_str("{")?;
                    atom_fmt::fmt_atom(f, dialect, field_name)?;
                    f.write_str(", ")?;
                    *in_pair = true;
                    Ok(Some(value))
                }
                None => {
                    f.write_str("], #{is_exported => ")?;
                    f.write_str(if *is_exported { "true" } else { "false" })?;
                    f.write_str("})")?;
                    Ok(None)
                }
            }
        }
    }
}

/// Render a term with no children of its own.
///
/// The compound variants never reach here: [`open_compound`] takes them.
fn fmt_leaf(f: &mut fmt::Formatter<'_>, dialect: Dialect, term: &Term) -> fmt::Result {
    match term {
        Term::SmallInteger(n) => write!(f, "{n}"),
        Term::Integer(n) => write!(f, "{n}"),
        Term::BigInt(b) => {
            // Display as a signed decimal string. Digits are little-endian
            // base-256. Values that fit in u128 (up to 16 bytes) use a
            // direct accumulation; larger values use repeated divmod-by-10
            // to produce digits without any allocation beyond the digit
            // buffer. Both paths match OTP shell output (decimal).
            use erly_etf::Sign;
            let sign_str = match b.sign {
                Sign::Negative => "-",
                Sign::Positive => "",
            };
            if b.digits.len() <= 16 {
                let mut val: u128 = 0;
                for (i, &d) in b.digits.iter().enumerate() {
                    val |= (d as u128) << (8 * i);
                }
                write!(f, "{sign_str}{val}")
            } else {
                f.write_str(sign_str)?;
                fmt_biguint_decimal(f, b.digits.as_slice())
            }
        }
        Term::Float(ef) => {
            // Display floats with enough precision to round-trip. The `{}`
            // format for f64 loses precision on values like 1.1; using `{:?}`
            // gives the Rust debug form. For human-readable tool output,
            // `:?` is acceptable and matches the intent.
            write!(f, "{:?}", ef.value())
        }
        Term::Atom(atom) => atom_fmt::fmt_atom(f, dialect, atom),
        Term::Nil => f.write_str("[]"),
        Term::Binary(bytes) => fmt_binary(f, dialect, bytes),
        Term::BitBinary(bb) => {
            // Render as `<<N bits>>`.
            //
            // For a non-empty bit string: total bits = bytes.len() * 8 - (8 -
            // bits_in_last_byte). For the empty bit string (`<<>>`), bytes is
            // empty and bits_in_last_byte is 0 per the BitBinary invariant --
            // the subtraction would underflow on usize, so special-case it.
            let total_bits = if bb.bytes().is_empty() {
                0
            } else {
                bb.bytes().len() * 8 - (8 - bb.bits_in_last_byte() as usize)
            };
            write!(f, "<<{total_bits} bits>>")
        }
        Term::Pid(pid) => node_fmt::fmt_pid(f, dialect, pid, None),
        Term::Port(port) => node_fmt::fmt_port(f, dialect, port, None),
        Term::Reference(r) => node_fmt::fmt_ref(f, dialect, r, None),
        Term::Export(e) => {
            // `fun M:F/A` reference -- always Erlang-canonical form, with
            // canonical atom quoting on both module and function
            // atoms (matches the Erlang MFA path's contract; bare `Atom`
            // Display would bypass quoting for names that need it).
            f.write_str("fun ")?;
            write_atom_name(f, e.module.as_str())?;
            f.write_str(":")?;
            write_atom_name(f, e.function.as_str())?;
            write!(f, "/{}", e.arity)
        }
        Term::NewFun(nf) => {
            // Compiled fun -- `#Fun<Module.old_index.old_uniq>`.
            //
            // OTP writes the module atom raw (no quoting): erl_printf_term.c:683
            // uses `erts_atom_get_name(ap)` + `PRINT_BUF`, not `print_atom_name`.
            // The export arm above uses canonical atom quoting (correct for
            // `fun M:F/A` source-text form); this arm must NOT.
            //
            // The two numeric slots are old_index and old_uniq (not index and
            // arity): erl_printf_term.c:686,689 reference `fe->old_index` and
            // `fe->old_uniq` explicitly.
            write!(
                f,
                "#Fun<{}.{}.{}>",
                nf.module.as_str(),
                nf.old_index,
                nf.old_uniq
            )
        }
        Term::List { .. } | Term::Tuple(_) | Term::Map(_) | Term::NativeRecord(_) => {
            unreachable!("compound terms are opened as frames, not rendered as leaves")
        }
    }
}

/// Write a little-endian base-256 byte slice as decimal digits.
///
/// `num-bigint` batches base conversion into machine-word chunks and uses
/// larger divisors for very large values. Its digit API lets this formatter
/// reuse one output vector instead of constructing a second decimal String.
fn fmt_biguint_decimal(f: &mut fmt::Formatter<'_>, digits_le: &[u8]) -> fmt::Result {
    let value = BigUint::from_bytes_le(digits_le);
    let mut decimal_digits = value.to_radix_be(10);
    for digit in &mut decimal_digits {
        *digit += b'0';
    }
    let decimal = std::str::from_utf8(&decimal_digits).map_err(|_| fmt::Error)?;
    f.write_str(decimal)
}

/// Render a binary as Erlang/Elixir `<<...>>`.
fn fmt_binary(f: &mut fmt::Formatter<'_>, dialect: Dialect, bytes: &[u8]) -> fmt::Result {
    // If the bytes are valid UTF-8 and contain only printable-ish characters,
    // render as a string binary for readability. Otherwise render as a byte list.
    // This matches the crashdump-engine convention.
    //
    // String contents are escaped per Erlang string syntax: `"` and `\` must
    // be backslash-escaped; otherwise the produced `<<"...">>` is not parseable
    // back as a binary literal. For Erlang/Gleam, non-ASCII UTF-8 strings carry
    // `/utf8` so the rendered literal preserves the original UTF-8 bytes rather
    // than re-encoding code points as Latin-1 bytes.
    if bytes.len() <= 32 {
        if let Ok(s) = std::str::from_utf8(bytes)
            && !s.is_empty()
            && s.chars().all(|c| !c.is_control() || c == '\n' || c == '\t')
        {
            return fmt_string_binary(f, dialect, s);
        }
        f.write_str("<<")?;
        for (i, b) in bytes.iter().enumerate() {
            if i > 0 {
                f.write_str(", ")?;
            }
            write!(f, "{b}")?;
        }
        f.write_str(">>")
    } else if let Ok(s) = std::str::from_utf8(bytes) {
        if s.chars().all(|c| !c.is_control() || c == '\n' || c == '\t') {
            return fmt_string_binary(f, dialect, s);
        }
        write!(f, "<<...>> ({} bytes)", bytes.len())
    } else {
        write!(f, "<<...>> ({} bytes)", bytes.len())
    }
}

fn fmt_string_binary(f: &mut fmt::Formatter<'_>, dialect: Dialect, s: &str) -> fmt::Result {
    f.write_str("<<\"")?;
    match dialect {
        Dialect::Elixir => escape_elixir_string(f, s)?,
        Dialect::Erlang | Dialect::Gleam => escape_erl_string(f, s)?,
    }
    if !s.is_ascii() && matches!(dialect, Dialect::Erlang | Dialect::Gleam) {
        f.write_str("\"/utf8>>")
    } else {
        f.write_str("\">>")
    }
}

/// Escape a UTF-8 string for inclusion in an Erlang `"..."` string literal.
///
/// Per Erlang syntax, `"` and `\` are the two characters that break string
/// literal parsing when emitted unescaped. Newlines / tabs are kept literal
/// since the caller has already filtered control bytes other than `\n` and
/// `\t`, both of which Erlang's scanner accepts inside a string literal.
fn escape_erl_string(f: &mut fmt::Formatter<'_>, s: &str) -> fmt::Result {
    for c in s.chars() {
        match c {
            '"' => f.write_str("\\\"")?,
            '\\' => f.write_str("\\\\")?,
            c => write!(f, "{c}")?,
        }
    }
    Ok(())
}

/// Escape a UTF-8 string for inclusion in an Elixir `"..."` literal.
///
/// Like Erlang, plus one Elixir-specific rule: binary literals interpolate
/// `#{...}`, so the opener is escaped as `\#{` exactly as Elixir's own
/// `Identifier.escape` spells it (elixir/lib/code/identifier.ex:89-91).
/// Without this, displayed text containing a literal `#{` re-evaluates as
/// interpolation instead of round-tripping.
fn escape_elixir_string(f: &mut fmt::Formatter<'_>, s: &str) -> fmt::Result {
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '"' => f.write_str("\\\"")?,
            '\\' => f.write_str("\\\\")?,
            '#' if chars.peek() == Some(&'{') => {
                f.write_str("\\#{")?;
                chars.next();
            }
            c => write!(f, "{c}")?,
        }
    }
    Ok(())
}
