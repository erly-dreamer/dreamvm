//! Term rendering per dialect with depth-cap enforcement.

use std::fmt;

use erly_etf::Term;
use erly_symbols::push_atom_name;

use crate::{Dialect, MAX_TERM_DEPTH, atom_fmt, node_fmt};

/// Render `term` in `dialect` at `depth` into `f`.
///
/// `depth` starts at 0 and increments for each recursive call into a
/// compound term's children. When `depth >= MAX_TERM_DEPTH`, the function
/// emits `...` and returns immediately without recursing further.
pub(crate) fn fmt_term(
    f: &mut fmt::Formatter<'_>,
    dialect: Dialect,
    term: &Term,
    depth: usize,
) -> fmt::Result {
    if depth >= MAX_TERM_DEPTH {
        return f.write_str("...");
    }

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
                // Arbitrary-precision decimal via repeated divmod by 10.
                // Work on a mutable copy of the digits (big-endian for
                // long division, then convert back).
                let decimal_str = bigint_to_decimal(b.digits.as_slice());
                write!(f, "{sign_str}{decimal_str}")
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
        Term::List { elements, tail } => {
            f.write_str("[")?;
            for (i, elem) in elements.iter().enumerate() {
                if i > 0 {
                    f.write_str(", ")?;
                }
                fmt_term(f, dialect, elem, depth + 1)?;
            }
            match tail.as_ref() {
                Term::Nil => {}
                other => {
                    f.write_str("|")?;
                    fmt_term(f, dialect, other, depth + 1)?;
                }
            }
            f.write_str("]")
        }
        Term::Binary(bytes) => fmt_binary(f, bytes),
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
        Term::Tuple(elems) => {
            f.write_str("{")?;
            for (i, elem) in elems.iter().enumerate() {
                if i > 0 {
                    f.write_str(", ")?;
                }
                fmt_term(f, dialect, elem, depth + 1)?;
            }
            f.write_str("}")
        }
        Term::Map(pairs) => {
            // Open brace depends on dialect: `#{` for Erlang/Gleam, `%{` for Elixir.
            let (open, close) = match dialect {
                Dialect::Elixir => ("%{", "}"),
                Dialect::Erlang | Dialect::Gleam => ("#{", "}"),
            };
            f.write_str(open)?;
            for (i, (k, v)) in pairs.iter().enumerate() {
                if i > 0 {
                    f.write_str(", ")?;
                }
                fmt_term(f, dialect, k, depth + 1)?;
                f.write_str(" => ")?;
                fmt_term(f, dialect, v, depth + 1)?;
            }
            f.write_str(close)
        }
        Term::NativeRecord(record) => {
            f.write_str("records:create(")?;
            atom_fmt::fmt_atom(f, dialect, &record.module)?;
            f.write_str(", ")?;
            atom_fmt::fmt_atom(f, dialect, &record.name)?;
            f.write_str(", [")?;
            for (i, (field_name, value)) in record.fields.iter().enumerate() {
                if i > 0 {
                    f.write_str(", ")?;
                }
                f.write_str("{")?;
                atom_fmt::fmt_atom(f, dialect, field_name)?;
                f.write_str(", ")?;
                fmt_term(f, dialect, value, depth + 1)?;
                f.write_str("}")?;
            }
            f.write_str("], #{is_exported => ")?;
            f.write_str(if record.is_exported { "true" } else { "false" })?;
            f.write_str("})")
        }
        Term::Pid(pid) => node_fmt::fmt_pid(f, dialect, pid, None),
        Term::Port(port) => node_fmt::fmt_port(f, dialect, port, None),
        Term::Reference(r) => node_fmt::fmt_ref(f, dialect, r, None),
        Term::Export(e) => {
            // `fun M:F/A` reference -- always Erlang-canonical form, with
            // canonical `push_atom_name` quoting on both module and function
            // atoms (matches the Erlang MFA path's contract; bare `Atom`
            // Display would bypass quoting for names that need it).
            let mut m = String::new();
            push_atom_name(&mut m, e.module.as_str());
            let mut fun = String::new();
            push_atom_name(&mut fun, e.function.as_str());
            write!(f, "fun {}:{}/{}", m, fun, e.arity)
        }
        Term::NewFun(nf) => {
            // Compiled fun -- `#Fun<Module.old_index.old_uniq>`.
            //
            // OTP writes the module atom raw (no quoting): erl_printf_term.c:683
            // uses `erts_atom_get_name(ap)` + `PRINT_BUF`, not `print_atom_name`.
            // The export arm above uses `push_atom_name` quoting (correct for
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
        // ATOM_CACHE_REF is a distribution-layer artifact; it should be
        // resolved before a term reaches display code.
        Term::AtomCacheRef(tix) => write!(f, "<<atom_cache_ref:{tix}>>"),
    }
}

/// Convert a little-endian base-256 byte slice to a decimal string.
///
/// Used for BigInt values wider than 16 bytes (> u128 range). Implements
/// repeated divide-by-10 (long division in base 256) to extract decimal
/// digits from least-significant to most-significant, then reverses them.
/// Matches OTP shell output which always renders integers in decimal.
fn bigint_to_decimal(digits_le: &[u8]) -> String {
    if digits_le.is_empty() {
        return "0".to_string();
    }
    // Work with a big-endian copy so that long division is left-to-right.
    let mut num: Vec<u8> = digits_le.iter().rev().copied().collect();
    let mut decimal_digits: Vec<u8> = Vec::new();

    // Repeat: divide num by 10, collect the remainder as the next decimal digit.
    loop {
        let mut remainder: u32 = 0;
        let mut all_zero = true;
        for byte in num.iter_mut() {
            let cur = remainder * 256 + *byte as u32;
            *byte = (cur / 10) as u8;
            remainder = cur % 10;
            if *byte != 0 {
                all_zero = false;
            }
        }
        decimal_digits.push(remainder as u8);
        if all_zero {
            break;
        }
    }
    // Digits are least-significant first; reverse and convert to chars.
    decimal_digits
        .iter()
        .rev()
        .map(|&d| (b'0' + d) as char)
        .collect()
}

/// Render a binary as Erlang/Elixir `<<...>>`.
fn fmt_binary(f: &mut fmt::Formatter<'_>, bytes: &[u8]) -> fmt::Result {
    // If the bytes are valid UTF-8 and contain only printable-ish characters,
    // render as a string binary for readability. Otherwise render as a byte list.
    // This matches the crashdump-engine convention.
    //
    // String contents are escaped per Erlang string syntax: `"` and `\` must
    // be backslash-escaped; otherwise the produced `<<"...">>` is not parseable
    // back as a binary literal.
    if bytes.len() <= 32 {
        if let Ok(s) = std::str::from_utf8(bytes)
            && !s.is_empty()
            && s.chars().all(|c| !c.is_control() || c == '\n' || c == '\t')
        {
            return write!(f, "<<\"{}\">>", escape_erl_string(s));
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
            return write!(f, "<<\"{}\">>", escape_erl_string(s));
        }
        write!(f, "<<...>> ({} bytes)", bytes.len())
    } else {
        write!(f, "<<...>> ({} bytes)", bytes.len())
    }
}

/// Escape a UTF-8 string for inclusion in an Erlang `"..."` string literal.
///
/// Per Erlang syntax, `"` and `\` are the two characters that break string
/// literal parsing when emitted unescaped. Newlines / tabs are kept literal
/// since the caller has already filtered control bytes other than `\n` and
/// `\t`, both of which Erlang's scanner accepts inside a string literal.
fn escape_erl_string(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            c => out.push(c),
        }
    }
    out
}
