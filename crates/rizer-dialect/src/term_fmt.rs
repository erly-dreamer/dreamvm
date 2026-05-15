//! Term rendering per dialect with depth-cap enforcement.

use std::fmt;

use rizer_etf::Term;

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
            // base-256; accumulate into a u128 for values that fit (typical
            // case for OTP bigints encountered in tool output), else fall back
            // to a hex representation.
            use rizer_etf::Sign;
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
                // Too wide for u128; emit hex for diagnostic purposes.
                write!(f, "{sign_str}0x")?;
                for d in b.digits.iter().rev() {
                    write!(f, "{d:02x}")?;
                }
                Ok(())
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
            // Render as `<<bytes/bits_in_last>>`.
            write!(
                f,
                "<<{} bits>>",
                bb.bytes().len() * 8 - (8 - bb.bits_in_last_byte() as usize)
            )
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
        Term::Pid(pid) => node_fmt::fmt_pid(f, dialect, pid, None),
        Term::Port(port) => node_fmt::fmt_port(f, dialect, port, None),
        Term::Reference(r) => node_fmt::fmt_ref(f, dialect, r, None),
        Term::Export(e) => {
            // `fun M:F/A` reference -- always Erlang-canonical form.
            write!(f, "fun {}:{}/{}", e.module, e.function, e.arity)
        }
        Term::NewFun(nf) => {
            // Compiled fun -- show the module and arity for identification.
            write!(f, "#Fun<{}.{}.{}>", nf.module, nf.index, nf.arity)
        }
        // ATOM_CACHE_REF is a distribution-layer artifact; it should be
        // resolved before a term reaches display code.
        Term::AtomCacheRef(tix) => write!(f, "<<atom_cache_ref:{tix}>>"),
    }
}

/// Render a binary as Erlang/Elixir `<<...>>`.
fn fmt_binary(f: &mut fmt::Formatter<'_>, bytes: &[u8]) -> fmt::Result {
    // If the bytes are valid UTF-8 and contain only printable-ish characters,
    // render as a string binary for readability. Otherwise render as a byte list.
    // This matches the crashdump-engine convention.
    if bytes.len() <= 32 {
        if let Ok(s) = std::str::from_utf8(bytes)
            && !s.is_empty()
            && s.chars().all(|c| !c.is_control() || c == '\n' || c == '\t')
        {
            return write!(f, "<<\"{s}\">>");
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
            return write!(f, "<<\"{s}\">>");
        }
        write!(f, "<<...>> ({} bytes)", bytes.len())
    } else {
        write!(f, "<<...>> ({} bytes)", bytes.len())
    }
}
