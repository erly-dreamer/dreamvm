//! Term rendering per dialect with depth-cap enforcement.

use std::fmt;

use erly_etf::Term;
use erly_symbols::write_atom_name;
use num_bigint::BigUint;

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
            return fmt_string_binary(f, s);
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
            return fmt_string_binary(f, s);
        }
        write!(f, "<<...>> ({} bytes)", bytes.len())
    } else {
        write!(f, "<<...>> ({} bytes)", bytes.len())
    }
}

fn fmt_string_binary(f: &mut fmt::Formatter<'_>, s: &str) -> fmt::Result {
    f.write_str("<<\"")?;
    escape_erl_string(f, s)?;
    f.write_str("\">>")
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
