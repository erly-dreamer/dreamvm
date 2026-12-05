//! Term formatter matching OTP's observable `ei_print_term` behavior.
//!
//! Each arm reproduces OTP's `erl_call` formatting rules. Where a
//! `Term` variant has no `ei_print_term` representation (native records), this
//! module renders a structural fallback shape; atom-name text is the
//! module-documented exception, and the other shapes match `ei`
//! byte-for-byte.

use std::fmt::{self, Write};

use crate::{BigInt, BitBinary, Export, NewFun, Sign, Term};
use erly_symbols::{Pid, Port, Ref};

/// `BINPRINTSIZE` from `ei_printterm.c`. Binaries and bitstrings
/// print at most this many leading bytes before truncating with
/// `,...`.
const BINPRINTSIZE: usize = 30;

enum RenderFrame<'a> {
    Term(&'a Term),
    Atom(&'a str),
    Text(&'static str),
}

/// Render `term` into `out`, reproducing `ei_print_term` arm for arm.
pub(crate) fn write_term<W: Write>(out: &mut W, term: &Term) -> fmt::Result {
    let mut frames = vec![RenderFrame::Term(term)];
    while let Some(frame) = frames.pop() {
        match frame {
            RenderFrame::Atom(name) => write_atom(out, name)?,
            RenderFrame::Text(text) => out.write_str(text)?,
            RenderFrame::Term(Term::SmallInteger(n)) => write!(out, "{n}")?,
            RenderFrame::Term(Term::Integer(n)) => write!(out, "{n}")?,
            RenderFrame::Term(Term::BigInt(b)) => write_big(out, b)?,
            RenderFrame::Term(Term::Float(f)) => write_float(out, f.value())?,
            RenderFrame::Term(Term::Atom(a)) => write_atom(out, a.as_str())?,
            RenderFrame::Term(Term::Tuple(elems)) => {
                out.write_char('{')?;
                frames.push(RenderFrame::Text("}"));
                for (index, element) in elems.iter().enumerate().rev() {
                    frames.push(RenderFrame::Term(element));
                    if index > 0 {
                        frames.push(RenderFrame::Text(", "));
                    }
                }
            }
            RenderFrame::Term(Term::Nil) => out.write_str("[]")?,
            RenderFrame::Term(Term::List { elements, tail }) => {
                if is_string_shape(elements, tail) {
                    write_string(out, elements)?;
                    continue;
                }
                out.write_char('[')?;
                frames.push(RenderFrame::Text("]"));
                if !matches!(tail.as_ref(), Term::Nil) {
                    frames.push(RenderFrame::Term(tail));
                    frames.push(RenderFrame::Text(" | "));
                }
                for (index, element) in elements.iter().enumerate().rev() {
                    frames.push(RenderFrame::Term(element));
                    if index > 0 {
                        frames.push(RenderFrame::Text(", "));
                    }
                }
            }
            RenderFrame::Term(Term::Binary(bytes)) => write_binary(out, bytes)?,
            RenderFrame::Term(Term::BitBinary(bb)) => write_bitstring(out, bb)?,
            RenderFrame::Term(Term::Map(pairs)) => {
                out.write_str("#{")?;
                frames.push(RenderFrame::Text("}"));
                for (index, (key, value)) in pairs.iter().enumerate().rev() {
                    frames.push(RenderFrame::Term(value));
                    frames.push(RenderFrame::Text(" => "));
                    frames.push(RenderFrame::Term(key));
                    if index > 0 {
                        frames.push(RenderFrame::Text(", "));
                    }
                }
            }
            RenderFrame::Term(Term::Pid(pid)) => write_pid(out, pid)?,
            RenderFrame::Term(Term::Port(port)) => write_port(out, port)?,
            RenderFrame::Term(Term::Reference(reference)) => write_ref(out, reference)?,
            RenderFrame::Term(Term::Export(export)) => write_export(out, export)?,
            RenderFrame::Term(Term::NewFun(fun)) => write_newfun(out, fun)?,
            RenderFrame::Term(Term::NativeRecord(record)) => {
                // `ei` has no RECORD_EXT arm. Preserve this crate's
                // documented additive structural rendering.
                out.write_str("#Record{")?;
                write_atom(out, record.module.as_str())?;
                out.write_char(':')?;
                write_atom(out, record.name.as_str())?;
                frames.push(RenderFrame::Text("}"));
                for (name, value) in record.fields.iter().rev() {
                    frames.push(RenderFrame::Term(value));
                    frames.push(RenderFrame::Text(" => "));
                    frames.push(RenderFrame::Atom(name.as_str()));
                    frames.push(RenderFrame::Text(", "));
                }
            }
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Atoms
// ---------------------------------------------------------------------------

/// `ei`'s atom-quoting rule (`ei_printterm.c` ERL_ATOM_EXT arm):
/// quote iff the first char is not ASCII-lowercase, or any char is not
/// alphanumeric / `_` / `@`. The empty atom (`a[0] == '\0'`) quotes,
/// because `!islower('\0')` is true.
fn needs_quote(name: &str) -> bool {
    let mut chars = name.chars();
    match chars.next() {
        None => true, // empty atom: !islower('\0') -> quote
        Some(first) => {
            if !first.is_ascii_lowercase() {
                return true;
            }
            // The first char is lowercase (hence alnum), so re-checking
            // it against the alnum/_/@ set cannot flip doquote; continue
            // with the positioned iterator, matching the C loop's net
            // effect.
            chars.any(|c| !(c.is_ascii_alphanumeric() || c == '_' || c == '@'))
        }
    }
}

fn write_atom<W: Write>(out: &mut W, name: &str) -> fmt::Result {
    if needs_quote(name) {
        out.write_char('\'')?;
        out.write_str(name)?;
        out.write_char('\'')
    } else {
        out.write_str(name)
    }
}

// ---------------------------------------------------------------------------
// Floats: C printf("%f") -- always six fractional digits
// ---------------------------------------------------------------------------

fn write_float<W: Write>(out: &mut W, d: f64) -> fmt::Result {
    // `%f` is fixed-point with 6 fractional digits. Rust's `{:.6}`
    // matches C's default precision and rounding for finite doubles.
    // `Term::Float` is constructed only from finite values (EtfFloat
    // rejects NaN / Infinity), so no non-finite special-casing.
    write!(out, "{d:.6}")
}

// ---------------------------------------------------------------------------
// Bignums: matches OTP `ei_big_to_str` observable formatting.

/// Matches `ei_big_to_str` formatting. `b.digits` are little-endian base-256.
///
/// `ei` measures size in 16-bit digits: `no_digits = (arity + 1) / 2`
/// where `arity` is the base-256 digit count. When `no_digits <= 4`
/// (the value fits in 64 bits) it prints decimal with an optional
/// leading `-`; otherwise it prints base-16 as `[-]16#HEX` with
/// leading-zero suppression.
fn write_big<W: Write>(out: &mut W, b: &BigInt) -> fmt::Result {
    let arity = b.digits.len();
    let no_digits = arity.div_ceil(2);
    let is_neg = matches!(b.sign, Sign::Negative);

    if no_digits <= 4 {
        // Fits in u64 (8 base-256 bytes). Assemble little-endian.
        let mut val: u64 = 0;
        for (i, &byte) in b.digits.iter().enumerate() {
            val |= (byte as u64) << (i * 8);
        }
        // `ei` prints "-" then the magnitude via `%llu`.
        if is_neg {
            write!(out, "-{val}")
        } else {
            write!(out, "{val}")
        }
    } else {
        // Base-16, most-significant nibble first, leading zeros
        // suppressed (`ei`'s `printed` flag). `ei` walks 16-bit digits
        // high-to-low, four nibbles each; that is identical to walking
        // the base-256 bytes high-to-low, two nibbles each.
        if is_neg {
            out.write_char('-')?;
        }
        out.write_str("16#")?;
        let mut printed = false;
        for &byte in b.digits.iter().rev() {
            for shift in [4u32, 0u32] {
                let nibble = (byte >> shift) & 0xf;
                let c = if nibble < 10 {
                    (b'0' + nibble) as char
                } else {
                    (b'A' + nibble - 10) as char
                };
                if printed {
                    out.write_char(c)?;
                } else if c != '0' {
                    out.write_char(c)?;
                    printed = true;
                }
            }
        }
        if !printed {
            // `ei`'s "very strange to encode zero like this" fallback.
            out.write_char('0')?;
        }
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Lists -- including the STRING_EXT-vs-LIST_EXT tag-dispatch model and
// improper tails (` | TAIL`)
// ---------------------------------------------------------------------------

/// Mirror of `erly-etf`'s encoder STRING_EXT predicate: a non-empty
/// proper list of `SmallInteger`s whose length fits in `u16` is what
/// would round-trip through `STRING_EXT`, so `ei_print_term` would see
/// the string tag and call `print_string`.
fn is_string_shape(elements: &[Term], tail: &Term) -> bool {
    !elements.is_empty()
        && matches!(tail, Term::Nil)
        && elements.len() <= u16::MAX as usize
        && elements.iter().all(|e| matches!(e, Term::SmallInteger(_)))
}

/// Matches `print_string` (`ei_printterm.c`) observable formatting: `"`, then each byte,
/// printable verbatim or as one of the named C escapes
/// (`\n \r \t \v \b \f`), anything else as `\xHH` (lowercase hex),
/// then a closing `"`.
///
/// `print_string` does `int c = *s;` where `s` is `char*`. On a
/// signed-char platform (the pinned 64-bit reference host: x86-64 and
/// aarch64 Linux), a byte `>= 0x80` sign-extends to a NEGATIVE `int`,
/// so `c >= ' '` is false and it falls into the escape arm.
/// `xprintf("\\x%x", c)` then formats the sign-extended 32-bit
/// two's-complement: byte `0xFF` prints as `\xffffffff`, byte `0x80`
/// as `\xffffff80`. This crate reproduces that exactly: only bytes in
/// `0x20..=0x7F` are emitted verbatim; bytes `0x80..=0xFF` take the
/// `\xffffffNN` form.
fn write_string<W: Write>(out: &mut W, elements: &[Term]) -> fmt::Result {
    out.write_char('"')?;
    for e in elements {
        let b = match e {
            Term::SmallInteger(b) => *b,
            // is_string_shape guarantees all elements are SmallInteger.
            _ => unreachable!("write_string called on non-byte list"),
        };
        // `int c = *s` with signed char: bytes >= 0x80 sign-extend.
        let c = b as i8 as i32;
        if c >= b' ' as i32 {
            // 0x20..=0x7F: printable ASCII, emitted verbatim.
            out.write_char(b as char)?;
        } else {
            match b {
                b'\n' => out.write_str("\\n")?,
                b'\r' => out.write_str("\\r")?,
                b'\t' => out.write_str("\\t")?,
                0x0b => out.write_str("\\v")?,
                0x08 => out.write_str("\\b")?,
                0x0c => out.write_str("\\f")?,
                // `\x%x` of the (possibly sign-extended) int. For
                // 0x00..=0x1f this is the plain hex; for 0x80..=0xff it
                // is the 32-bit two's-complement `ffffffNN`.
                _ => write!(out, "\\x{:x}", c as u32)?,
            }
        }
    }
    out.write_char('"')
}

// ---------------------------------------------------------------------------
// Binaries and bitstrings
// ---------------------------------------------------------------------------

fn write_binary<W: Write>(out: &mut W, bytes: &[u8]) -> fmt::Result {
    out.write_str("#Bin<")?;
    let m = bytes.len().min(BINPRINTSIZE);
    for (i, &byte) in bytes.iter().take(m).enumerate() {
        if i > 0 {
            out.write_char(',')?;
        }
        write!(out, "{byte}")?;
    }
    if bytes.len() > BINPRINTSIZE {
        out.write_str(",...")?;
    }
    out.write_char('>')
}

/// Matches the `ERL_BIT_BINARY_EXT` formatting arm. `ei` rejects a bitstring with
/// a nonzero leading bit offset; [`crate::BitBinary`] carries no
/// offset (always 0), so that rejection cannot arise here.
///
/// `bits` = total bit count. Full bytes (`bits / 8`) print as decimal
/// (truncated past `BINPRINTSIZE`); a trailing partial byte prints as
/// `value:bits`, where `value = byte >> (8 - bits)`.
fn write_bitstring<W: Write>(out: &mut W, bb: &BitBinary) -> fmt::Result {
    let bytes = bb.bytes();
    let last_bits = bb.bits_in_last_byte();

    // Total bit count: full bytes contribute 8 each; if the buffer is
    // non-empty the final byte contributes `bits_in_last_byte` instead
    // of 8 (erly-etf invariant: 1..=8 for non-empty, 0 only for empty).
    let total_bits: usize = if bytes.is_empty() {
        0
    } else {
        (bytes.len() - 1) * 8 + last_bits as usize
    };

    out.write_str("#Bits<")?;

    let truncated = total_bits.div_ceil(8) > BINPRINTSIZE;
    let full_bytes = if truncated {
        BINPRINTSIZE
    } else {
        total_bits / 8
    };

    let mut wrote_any = false;
    for &byte in bytes.iter().take(full_bytes) {
        if wrote_any {
            out.write_char(',')?;
        }
        write!(out, "{byte}")?;
        wrote_any = true;
    }

    if truncated {
        out.write_str(",...")?;
    } else {
        let rem = total_bits % 8;
        if rem != 0 {
            // The partial byte sits at index `full_bytes` (== bits/8).
            let partial = bytes[full_bytes];
            if wrote_any {
                out.write_char(',')?;
            }
            write!(out, "{}:{}", partial >> (8 - rem), rem)?;
        }
    }
    out.write_char('>')
}

// ---------------------------------------------------------------------------
// Pids / ports / refs
// ---------------------------------------------------------------------------

/// `ei`'s `<%s.%d.%d>` over `pid.node`, `pid.num`, `pid.serial`
/// (`ei_printterm.c:205`). The `num` and `serial` fields are
/// `unsigned int` in `erlang_pid` (`ei.h:244-245`) but `ei` prints
/// them with SIGNED `%d`, so a word with bit 31 set renders negative.
/// Reproduce that reinterpretation.
fn write_pid<W: Write>(out: &mut W, p: &Pid) -> fmt::Result {
    write!(
        out,
        "<{}.{}.{}>",
        p.node().as_str(),
        p.id() as i32,
        p.serial() as i32
    )
}

/// `ei`'s `#Port<%d.%d>` over `port.id`, `port.creation`
/// (`ei_printterm.c:211`). `ei` prints the id and creation, NOT the
/// node atom. Both are printed with SIGNED `%d`; `port.id` is a 64-bit
/// `EI_ULONGLONG` (`ei.h:252`) passed to a 32-bit `%d`, so `ei` reads
/// only its low 32 bits and reinterprets them signed (e.g.
/// `0x1FFFFFFFF -> -1`). Reproduce both quirks.
fn write_port<W: Write>(out: &mut W, p: &Port) -> fmt::Result {
    write!(
        out,
        "#Port<{}.{}>",
        (p.id() as u32) as i32,
        p.creation() as i32
    )
}

/// `ei`'s `#Ref<` then each id word joined by `.`, then `>`
/// (`ei_printterm.c:217-224`). The `n[]` words are `unsigned int`
/// (`ei.h:260`) printed with SIGNED `%d`, so a word with bit 31 set
/// renders negative. Reproduce that reinterpretation.
fn write_ref<W: Write>(out: &mut W, r: &Ref) -> fmt::Result {
    out.write_str("#Ref<")?;
    let ids = r.ids();
    for (i, &n) in ids.iter().enumerate() {
        if i > 0 {
            out.write_char('.')?;
        }
        write!(out, "{}", n as i32)?;
    }
    out.write_char('>')
}

// ---------------------------------------------------------------------------
// Funs
// ---------------------------------------------------------------------------

/// `EXPORT_EXT` -> `ei`'s `fun %s:%s/%ld` (EI_FUN_EXPORT branch).
fn write_export<W: Write>(out: &mut W, e: &Export) -> fmt::Result {
    write!(
        out,
        "fun {}:{}/{}",
        e.module.as_str(),
        e.function.as_str(),
        e.arity
    )
}

/// `NEW_FUN_EXT` -> `ei`'s `#Fun{%s.%ld.%lu}` (closure branch):
/// module, fun index, and uniq. `ei`'s `fun.u.closure.uniq` is the
/// `old_uniq` field of the new-fun (it is what `ei_decode_fun` stores in
/// `closure.uniq` for a NEW_FUN_EXT, per `decode_fun.c`'s
/// `ei_decode_long` into the `long` field of `ei.h`'s closure struct).
///
/// `ei` prints `closure.uniq` with `%lu` over that C `long`, so the
/// rendered value follows the platform's `long` width: the `c_ulong`
/// cast sign-extends a negative `old_uniq` where `long` is 64 bits and
/// keeps its 32-bit pattern where `long` is 32 bits, matching `%lu` on
/// both.
fn write_newfun<W: Write>(out: &mut W, nf: &NewFun) -> fmt::Result {
    write!(
        out,
        "#Fun{{{}.{}.{}}}",
        nf.module.as_str(),
        nf.index,
        nf.old_uniq as core::ffi::c_ulong
    )
}

// ---------------------------------------------------------------------------
// Unit tests -- documentation of each ei_print_term arm's behaviour.
//
// These constructed-input tests pin the per-type rendering against the
// behaviour read directly from ei_printterm.c. The differential oracle
// (tests/suite/ei_print_oracle.rs, driven by
// tests/fixtures/ei_print_oracle.toml) is the authority; these document
// the dialect's quirks at the unit level for the next reader.
// ---------------------------------------------------------------------------
#[cfg(test)]
mod tests {
    use super::*;
    use crate::EtfFloat;

    fn p(t: &Term) -> String {
        crate::ei::ei_print::print_term(t)
    }

    fn atom(s: &str) -> Term {
        Term::Atom(erly_symbols::Atom::known(s))
    }

    fn si(n: u8) -> Term {
        Term::SmallInteger(n)
    }

    fn proper(elems: Vec<Term>) -> Term {
        Term::List {
            elements: elems,
            tail: Box::new(Term::Nil),
        }
    }

    fn charlist(s: &str) -> Term {
        proper(s.bytes().map(Term::SmallInteger).collect())
    }

    // ----- atoms: ei's !islower + alnum/_/@ quoting rule -----

    #[test]
    fn bare_lowercase_atom_unquoted() {
        assert_eq!(p(&atom("foo")), "foo");
        assert_eq!(p(&atom("foo_bar@baz")), "foo_bar@baz");
        assert_eq!(p(&atom("fooBAR123")), "fooBAR123");
    }

    #[test]
    fn uppercase_start_quotes() {
        assert_eq!(p(&atom("Foo")), "'Foo'");
    }

    #[test]
    fn non_alnum_char_quotes() {
        assert_eq!(p(&atom("foo bar")), "'foo bar'");
        assert_eq!(p(&atom("foo-bar")), "'foo-bar'");
    }

    #[test]
    fn empty_atom_quotes() {
        // ei: a[0] == '\0', !islower('\0') is true -> quote -> ''
        assert_eq!(p(&atom("")), "''");
    }

    #[test]
    fn digit_start_quotes() {
        // !islower('1') -> quote
        assert_eq!(p(&atom("1abc")), "'1abc'");
    }

    // ----- integers -----

    #[test]
    fn integers_print_decimal() {
        assert_eq!(p(&si(0)), "0");
        assert_eq!(p(&si(255)), "255");
        assert_eq!(p(&Term::Integer(256)), "256");
        assert_eq!(p(&Term::Integer(-1)), "-1");
        assert_eq!(p(&Term::Integer(i32::MIN)), "-2147483648");
    }

    // ----- floats: %f -> six fractional digits -----

    #[test]
    fn floats_use_six_fractional_digits() {
        let f = |x: f64| p(&Term::Float(EtfFloat::try_from(x).unwrap()));
        assert_eq!(f(1.0), "1.000000");
        assert_eq!(f(-1.5), "-1.500000");
        // A value with more than 6 fractional digits; %f rounds to 6.
        assert_eq!(f(1.2345678), "1.234568");
        assert_eq!(f(100000.0), "100000.000000");
    }

    // ----- bignums: decimal band vs 16# hex band -----

    #[test]
    fn bignum_small_band_decimal() {
        // 2^64 = digits [0;8] + [1]; 9 base-256 digits -> no_digits = 5
        // is the hex band. The fits-in-u64 band is <= 8 bytes.
        let val = Term::BigInt(crate::BigInt {
            sign: Sign::Positive,
            digits: vec![0xFF; 8], // u64::MAX
        });
        assert_eq!(p(&val), "18446744073709551615");
    }

    #[test]
    fn bignum_negative_small_band() {
        let val = Term::BigInt(crate::BigInt {
            sign: Sign::Negative,
            digits: vec![0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x10],
        });
        // 0x1000000000000001 = 1152921504606846977
        assert_eq!(p(&val), "-1152921504606846977");
    }

    #[test]
    fn bignum_hex_band_suppresses_leading_zeros() {
        // 10 base-256 digits -> no_digits = 5 > 4 -> hex band. The most
        // significant byte is 0x00, so both of its nibbles must be
        // suppressed by ei's `printed` flag.
        // little-endian [EF CD AB 89 67 45 23 01 FF 00]
        // big-endian magnitude: 00 FF 01 23 45 67 89 AB CD EF
        let val = Term::BigInt(crate::BigInt {
            sign: Sign::Positive,
            digits: vec![0xEF, 0xCD, 0xAB, 0x89, 0x67, 0x45, 0x23, 0x01, 0xFF, 0x00],
        });
        assert_eq!(p(&val), "16#FF0123456789ABCDEF");
    }

    #[test]
    fn bignum_hex_band_negative() {
        let val = Term::BigInt(crate::BigInt {
            sign: Sign::Negative,
            digits: vec![0xFF; 10], // no_digits = 5 -> hex band
        });
        assert_eq!(p(&val), "-16#FFFFFFFFFFFFFFFFFFFF");
    }

    // ----- strings vs integer lists -----

    #[test]
    fn byte_list_prints_as_string() {
        assert_eq!(p(&charlist("hello")), "\"hello\"");
    }

    #[test]
    fn string_escapes_control_bytes() {
        // ei's print_string: named escapes, else \xHH (lowercase, no pad)
        assert_eq!(p(&proper(vec![si(b'a'), si(b'\n'), si(b'b')])), "\"a\\nb\"");
        assert_eq!(p(&proper(vec![si(b'\t'), si(b'\r')])), "\"\\t\\r\"");
        assert_eq!(
            p(&proper(vec![si(0x0b), si(0x08), si(0x0c)])),
            "\"\\v\\b\\f\""
        );
        assert_eq!(p(&proper(vec![si(1)])), "\"\\x1\"");
        assert_eq!(p(&proper(vec![si(0x1f)])), "\"\\x1f\"");
    }

    #[test]
    fn string_high_bytes_sign_extend() {
        // ei's `int c = *s` with signed char: 0x80..=0xff become
        // negative ints and print as the 32-bit two's-complement hex.
        assert_eq!(p(&proper(vec![si(0xff), si(b'a')])), "\"\\xffffffffa\"");
        assert_eq!(p(&proper(vec![si(0x80)])), "\"\\xffffff80\"");
        // 0x7f (DEL) is signed-positive (+127 >= 32), so ei emits the
        // raw byte verbatim -- the literal U+007F char, not an escape.
        assert_eq!(p(&proper(vec![si(0x7f)])), "\"\u{7f}\"");
    }

    #[test]
    fn empty_list_is_nil_not_string() {
        assert_eq!(p(&Term::Nil), "[]");
    }

    #[test]
    fn list_with_non_byte_element_prints_as_list() {
        // 256 doesn't fit SmallInteger -> not string-shaped -> [...]
        assert_eq!(p(&proper(vec![si(1), Term::Integer(256)])), "[1, 256]");
    }

    #[test]
    fn list_of_atoms() {
        assert_eq!(p(&proper(vec![atom("a"), atom("b")])), "[a, b]");
    }

    #[test]
    fn improper_list_prints_bar_tail() {
        let t = Term::List {
            elements: vec![si(1), si(2)],
            tail: Box::new(si(3)),
        };
        // ei LIST_EXT arm: elements, then " | " TAIL when tail != NIL.
        // [1,2|3] -- but the elements are SmallIntegers so this is NOT
        // string-shaped (improper tail), so it renders as a list.
        assert_eq!(p(&t), "[1, 2 | 3]");
    }

    // ----- tuples and maps -----

    #[test]
    fn tuple_spacing() {
        assert_eq!(p(&Term::Tuple(vec![])), "{}");
        assert_eq!(p(&Term::Tuple(vec![si(1), si(2)])), "{1, 2}");
    }

    #[test]
    fn map_spacing() {
        assert_eq!(p(&Term::Map(vec![])), "#{}");
        assert_eq!(p(&Term::Map(vec![(atom("a"), si(1))])), "#{a => 1}");
        assert_eq!(
            p(&Term::Map(vec![(atom("a"), si(1)), (atom("b"), si(2))])),
            "#{a => 1, b => 2}"
        );
    }

    // ----- binaries: #Bin<...>, decimal bytes, truncation -----

    #[test]
    fn binary_empty() {
        assert_eq!(p(&Term::Binary(vec![])), "#Bin<>");
    }

    #[test]
    fn binary_bytes() {
        assert_eq!(p(&Term::Binary(vec![1, 2, 3])), "#Bin<1,2,3>");
        assert_eq!(p(&Term::Binary(vec![255, 0])), "#Bin<255,0>");
    }

    #[test]
    fn binary_truncates_past_thirty() {
        let bytes: Vec<u8> = (0u8..31).collect();
        let out = p(&Term::Binary(bytes));
        // Exactly the 30 retained bytes (0..=29), then ",...".
        let retained: Vec<String> = (0u8..30).map(|b| b.to_string()).collect();
        assert_eq!(out, format!("#Bin<{},...>", retained.join(",")));
    }

    // ----- bitstrings: #Bits<...> value:bits trailing -----

    #[test]
    fn bitstring_full_bytes_plus_partial() {
        // 0xAB full, then top 3 bits of 0b1010_0000 = 0b101 = 5
        let bb = BitBinary::new(vec![0xAB, 0b1010_0000], 3).unwrap();
        assert_eq!(p(&Term::BitBinary(bb)), "#Bits<171,5:3>");
    }

    #[test]
    fn bitstring_whole_bytes_only() {
        let bb = BitBinary::new(vec![1, 2, 3], 8).unwrap();
        assert_eq!(p(&Term::BitBinary(bb)), "#Bits<1,2,3>");
    }

    #[test]
    fn bitstring_single_partial_byte() {
        // 5 bits of 0b1101_1000 -> 0b11011 = 27
        let bb = BitBinary::new(vec![0b1101_1000], 5).unwrap();
        assert_eq!(p(&Term::BitBinary(bb)), "#Bits<27:5>");
    }

    // ----- pids / ports / refs -----

    #[test]
    fn pid_shape() {
        let node = erly_symbols::Atom::known("nonode@nohost");
        let pid = erly_symbols::Pid::new(node, 42, 7, 0);
        assert_eq!(p(&Term::Pid(pid)), "<nonode@nohost.42.7>");
    }

    #[test]
    fn port_shape() {
        let node = erly_symbols::Atom::known("nonode@nohost");
        let port = erly_symbols::Port::new(node, 99, 3);
        // ei prints id.creation -- NOT the node.
        assert_eq!(p(&Term::Port(port)), "#Port<99.3>");
    }

    #[test]
    fn ref_shape() {
        let node = erly_symbols::Atom::known("nonode@nohost");
        let r = erly_symbols::Ref::new(node, 0, &[1, 2, 3]).unwrap();
        assert_eq!(p(&Term::Reference(r)), "#Ref<1.2.3>");
    }

    #[test]
    fn identity_words_print_signed() {
        // ei prints pid num/serial, port id/creation, and ref words
        // with SIGNED %d, so bit-31-set words render negative. The
        // selected words below exercise that reinterpretation directly.
        let node = erly_symbols::Atom::known("nonode@nohost");
        let pid = erly_symbols::Pid::new(node.clone(), 0x8000_0001, 0xFFFF_FFFF, 0);
        assert_eq!(p(&Term::Pid(pid)), "<nonode@nohost.-2147483647.-1>");

        // port id is 64-bit; ei's %d reads only the low 32 bits, then
        // signed: 0x1_FFFF_FFFF -> low 32 = 0xFFFFFFFF -> -1.
        let port = erly_symbols::Port::new(node.clone(), 0x1_FFFF_FFFF, 0x8000_0000);
        assert_eq!(p(&Term::Port(port)), "#Port<-1.-2147483648>");

        let r = erly_symbols::Ref::new(node, 0, &[0xC1A2_B3D4, 0x45, 0]).unwrap();
        assert_eq!(p(&Term::Reference(r)), "#Ref<-1046301740.69.0>");
    }

    // ----- funs -----

    #[test]
    fn export_fun() {
        let e = Export {
            module: erly_symbols::Atom::known("lists"),
            function: erly_symbols::Atom::known("reverse"),
            arity: 1,
        };
        assert_eq!(p(&Term::Export(e)), "fun lists:reverse/1");
    }

    #[test]
    fn closure_fun() {
        let node = erly_symbols::Atom::known("nonode@nohost");
        let nf = NewFun {
            size: 0,
            arity: 1,
            uniq: [0u8; 16],
            index: 5,
            module: erly_symbols::Atom::known("mymod"),
            old_index: 5,
            old_uniq: 42,
            pid: erly_symbols::Pid::new(node, 0, 0, 0),
            free_vars: vec![],
        };
        assert_eq!(p(&Term::new_fun(nf)), "#Fun{mymod.5.42}");
    }

    #[test]
    fn closure_fun_negative_old_uniq_sign_extends_like_c_long() {
        // `ei` decodes old_uniq into a C `long` (ei_decode_fun) and prints
        // it with `%lu`, so the unsigned rendering follows the platform's
        // long width: -1 sign-extends to u64::MAX where long is 64 bits
        // and keeps its 32-bit pattern where long is 32 bits.
        let node = erly_symbols::Atom::known("nonode@nohost");
        let nf = NewFun {
            size: 0,
            arity: 1,
            uniq: [0u8; 16],
            index: 5,
            module: erly_symbols::Atom::known("mymod"),
            old_index: 5,
            old_uniq: -1,
            pid: erly_symbols::Pid::new(node, 0, 0, 0),
            free_vars: vec![],
        };
        let expected_uniq = (-1_i64) as core::ffi::c_ulong;
        assert_eq!(
            p(&Term::new_fun(nf)),
            format!("#Fun{{mymod.5.{expected_uniq}}}")
        );
    }

    // ----- nested realistic RPC result -----

    #[test]
    fn nested_ok_tuple() {
        let t = Term::Tuple(vec![
            atom("ok"),
            proper(vec![Term::Tuple(vec![atom("name"), charlist("alice")])]),
        ]);
        assert_eq!(p(&t), "{ok, [{name, \"alice\"}]}");
    }

    #[test]
    fn deeply_nested_tuple_list_and_map_render_on_a_small_stack() {
        fn nested_tuple(mut term: Term, depth: usize) -> Term {
            for _ in 0..depth {
                term = Term::Tuple(vec![term]);
            }
            term
        }

        fn nested_list(mut term: Term, depth: usize) -> Term {
            for _ in 0..depth {
                term = Term::List {
                    elements: vec![term],
                    tail: Box::new(Term::Nil),
                };
            }
            term
        }

        fn nested_map(mut term: Term, depth: usize) -> Term {
            for _ in 0..depth {
                term = Term::Map(vec![(atom("key"), term)]);
            }
            term
        }

        let tuple = nested_tuple(atom("ok"), 20_000);
        let list = nested_list(atom("ok"), 10_000);
        let map = nested_map(atom("ok"), 5_000);

        std::thread::Builder::new()
            .stack_size(128 * 1024)
            .spawn(move || {
                assert_eq!(
                    p(&tuple),
                    format!("{}ok{}", "{".repeat(20_000), "}".repeat(20_000))
                );
                assert_eq!(
                    p(&list),
                    format!("{}ok{}", "[".repeat(10_000), "]".repeat(10_000))
                );
                assert_eq!(
                    p(&map),
                    format!("{}ok{}", "#{key => ".repeat(5_000), "}".repeat(5_000))
                );
            })
            .expect("spawn small-stack formatter")
            .join()
            .expect("small-stack formatter completes");
    }

    // ----- write_term infallibility via print_term -----

    #[test]
    fn print_term_has_no_trailing_newline() {
        assert!(!p(&atom("foo")).ends_with('\n'));
    }
}
