//! Term rendering: the `io_lib:write/1,2` form (`~w`/`~W`) and the
//! single-line `io_lib_pretty` form (`~p`/`~P`).
//!
//! Two rendering modes share one recursive walk:
//!
//! - **write mode** (`~w`/`~W`, the `write`/`write_limited` API): faithful
//!   to `io_lib.erl::write1/4` with `latin1` encoding. Lists always render
//!   as `[..]` (no printable-string detection); binaries as `<<..>>`.
//! - **print mode** (`~p`/`~P`): faithful to `io_lib_pretty.erl`'s
//!   *single-line* form. Printable lists render as `"..."` strings,
//!   printable binaries as `<<"...">>`, atoms quoted identically. The
//!   multi-line column-breaking layout is out of scope (see scope doc).
//!
//! `depth` mirrors OTP's `D`: `< 0` is unlimited; the recursive walk
//! decrements it and prints `...` when it reaches `1`.
//!
//! References: `io_lib.erl::write1/4`, `write_tail/4`, `write_tuple/5`,
//! `write_map/4`, `write_binary/3`, `printable_latin1_list/1`,
//! `printable_unicode_list/1`, `write_string/2`; `io_lib_pretty.erl`
//! `print_length/7`.

use erly_etf::{BigInt, Sign, Term};

use crate::float::fwrite_g_shortest;

/// Rendering mode selector.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Mode {
    /// `~w` / `io_lib:write`: no string detection.
    Write,
    /// `~p`: printable lists/binaries render as strings; `strings`
    /// controls whether detection is enabled (the `l` modifier disables it).
    Print { strings: bool },
}

/// Render a term with no depth limit in write mode (`io_lib:write/1`).
pub fn write(term: &Term) -> String {
    write_limited(term, -1)
}

/// Render a term with a depth limit in write mode (`io_lib:write/2`).
///
/// `depth < 0` is unlimited; `depth == 0` renders `"..."` (matching OTP's
/// `write(Term, 0, ...)` short-circuit).
pub fn write_limited(term: &Term, depth: i32) -> String {
    let mut out = String::new();
    if depth == 0 {
        out.push_str("...");
        return out;
    }
    write_term(&mut out, term, depth, Mode::Write);
    out
}

/// Entry point used by the `~p` directive. Single-line pretty form.
pub(crate) fn print_single_line(term: &Term, depth: i32, strings: bool) -> String {
    let mut out = String::new();
    if depth == 0 {
        out.push_str("...");
        return out;
    }
    write_term(&mut out, term, depth, Mode::Print { strings });
    out
}

/// The shared recursive renderer. `depth` follows OTP's `D` convention.
fn write_term(out: &mut String, term: &Term, depth: i32, mode: Mode) {
    match term {
        Term::SmallInteger(v) => out.push_str(itoa(i64::from(*v)).as_str()),
        Term::Integer(v) => out.push_str(itoa(i64::from(*v)).as_str()),
        Term::BigInt(b) => write_bigint(out, b),
        Term::Float(f) => out.push_str(&fwrite_g_shortest(f.value())),
        Term::Atom(a) => erly_symbols::push_atom_name(out, a.as_str()),
        Term::Nil => out.push_str("[]"),
        Term::List { elements, tail } => write_list(out, elements, tail, depth, mode),
        Term::Tuple(elems) => write_tuple(out, elems, depth, mode),
        Term::Binary(bytes) => write_binary(out, bytes, depth, mode),
        Term::BitBinary(bb) => write_bit_binary(out, bb, depth),
        Term::Map(pairs) => write_map(out, pairs, depth, mode),
        Term::NativeRecord(rec) => write_native_record(out, rec, depth, mode),
        // Pids / ports / refs / funs have node- and runtime-specific textual
        // forms (`<0.10.0>`, `#Ref<...>`, `#Fun<...>`) that a sans-io
        // renderer cannot reproduce faithfully (the values are not in the
        // Term). Render the OTP-shaped wrapper so the output is recognisable;
        // these are excluded from the differential oracle for that reason.
        Term::Pid(p) => {
            // OTP renders `<Node.Id.Serial>` with a runtime-assigned node
            // index; the index is not in the wire Term, so this cannot be
            // byte-faithful. Render the available fields in the OTP shape.
            out.push('<');
            out.push_str(itoa(i64::from(p.id())).as_str());
            out.push('.');
            out.push_str(itoa(i64::from(p.serial())).as_str());
            out.push('>');
        }
        Term::Port(p) => {
            out.push_str("#Port<");
            out.push_str(itoa(p.id() as i64).as_str());
            out.push('>');
        }
        Term::Reference(r) => {
            out.push_str("#Ref<");
            for (i, id) in r.ids().iter().enumerate() {
                if i > 0 {
                    out.push('.');
                }
                out.push_str(itoa(i64::from(*id)).as_str());
            }
            out.push('>');
        }
        Term::Export(e) => {
            out.push_str("fun ");
            erly_symbols::push_atom_name(out, e.module.as_str());
            out.push(':');
            erly_symbols::push_atom_name(out, e.function.as_str());
            out.push('/');
            out.push_str(itoa(i64::from(e.arity)).as_str());
        }
        Term::NewFun(_) => out.push_str("#Fun<...>"),
    }
}

fn write_list(out: &mut String, elements: &[Term], tail: &Term, depth: i32, mode: Mode) {
    // Print mode: printable-list detection. OTP's pretty path only treats a
    // *proper* list (Nil tail) made of printable codepoints as a string.
    if let Mode::Print { strings: true } = mode
        && matches!(tail, Term::Nil)
        && let Some(codepoints) = as_printable_codepoints(elements)
    {
        write_quoted_string(out, &codepoints);
        return;
    }

    if depth == 1 {
        out.push_str("[...]");
        return;
    }
    out.push('[');
    let mut d = depth;
    for (i, el) in elements.iter().enumerate() {
        if d == 1 {
            // OTP's write_tail prints "|..." when depth runs out mid-list.
            out.push_str("|...");
            out.push(']');
            return;
        }
        if i > 0 {
            out.push(',');
        }
        write_term(out, el, d - 1, mode);
        d -= 1;
    }
    // Improper tail.
    if !matches!(tail, Term::Nil) {
        if d == 1 {
            out.push_str("|...");
        } else {
            out.push('|');
            write_term(out, tail, d - 1, mode);
        }
    }
    out.push(']');
}

fn write_tuple(out: &mut String, elems: &[Term], depth: i32, mode: Mode) {
    if elems.is_empty() {
        out.push_str("{}");
        return;
    }
    if depth == 1 {
        out.push_str("{...}");
        return;
    }
    out.push('{');
    let mut d = depth;
    for (i, el) in elems.iter().enumerate() {
        if d == 1 {
            out.push_str(",...");
            out.push('}');
            return;
        }
        if i > 0 {
            out.push(',');
        }
        write_term(out, el, d - 1, mode);
        d -= 1;
    }
    out.push('}');
}

fn write_map(out: &mut String, pairs: &[(Term, Term)], depth: i32, mode: Mode) {
    if pairs.is_empty() {
        out.push_str("#{}");
        return;
    }
    if depth == 1 {
        // OTP write_map: `write_map(_, 1, ...) -> "#{}"`.
        out.push_str("#{}");
        return;
    }
    // Mirrors OTP's write_map/4 + write_map_body/5:
    // - D0 = D - 1 is the depth at which each key/value is rendered.
    // - The first pair is rendered unconditionally (write_map renders it
    //   before entering write_map_body).
    // - write_map_body decrements a counter from D0; when it reaches 1 it
    //   emits ",..." and returns WITHOUT checking whether more pairs exist.
    // - The counter is not re-initialised per pair: one shared countdown.
    let d0 = depth - 1;
    out.push_str("#{");
    let (first, rest) = pairs.split_first().expect("non-empty checked above");
    write_term(out, &first.0, d0, mode);
    out.push_str(" => ");
    write_term(out, &first.1, d0, mode);
    let mut d = d0;
    for (k, v) in rest {
        if d == 1 {
            // Depth counter hit 1: OTP write_map_body emits ",...".
            // OTP checks the counter BEFORE the iterator, so ",..." is
            // emitted regardless of whether more pairs remain.
            out.push_str(",...");
            out.push('}');
            return;
        }
        out.push(',');
        write_term(out, k, d0, mode);
        out.push_str(" => ");
        write_term(out, v, d0, mode);
        d -= 1;
    }
    // OTP write_map_body checks D == 1 before maps:next/1, so ",...}" is
    // emitted even when there are no further pairs (the counter ran out
    // concurrently with the last pair).
    if d == 1 {
        out.push_str(",...");
    }
    out.push('}');
}

fn write_native_record(out: &mut String, rec: &erly_etf::NativeRecord, depth: i32, mode: Mode) {
    out.push('#');
    erly_symbols::push_atom_name(out, rec.module.as_str());
    out.push(':');
    erly_symbols::push_atom_name(out, rec.name.as_str());
    out.push('{');
    if depth == 1 {
        out.push_str("...}");
        return;
    }
    for (i, (field, value)) in rec.fields.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        erly_symbols::push_atom_name(out, field.as_str());
        out.push_str(" = ");
        write_term(out, value, depth - 1, mode);
    }
    out.push('}');
}

/// `io_lib:write_binary/3` (write mode) and the printable-binary `~p` path.
fn write_binary(out: &mut String, bytes: &[u8], depth: i32, mode: Mode) {
    if let Mode::Print { strings: true } = mode {
        // io_lib_pretty: a binary whose bytes are a printable latin1 string
        // renders as <<"...">>. Under the default `printable_range` (latin1)
        // each byte is a latin1 codepoint
        // (`io_lib_pretty::printable_bin/5` -> `printable_latin1_bin`).
        if let Some(cps) = printable_binary_codepoints(bytes) {
            out.push_str("<<");
            write_quoted_string(out, &cps);
            out.push_str(">>");
            return;
        }
    }
    out.push_str("<<");
    if depth == 1 && !bytes.is_empty() {
        out.push_str("...>>");
        return;
    }
    let mut d = depth;
    for (i, b) in bytes.iter().enumerate() {
        if d == 1 {
            out.push_str("...");
            out.push_str(">>");
            return;
        }
        if i > 0 {
            out.push(',');
        }
        out.push_str(itoa(i64::from(*b)).as_str());
        d -= 1;
    }
    out.push_str(">>");
}

fn write_bit_binary(out: &mut String, bb: &erly_etf::BitBinary, depth: i32) {
    out.push_str("<<");
    let bytes = bb.bytes();
    let bits = bb.bits_in_last_byte();
    if depth == 1 && !bytes.is_empty() {
        out.push_str("...>>");
        return;
    }
    // All bytes but the last are whole; the last carries `bits` significant
    // bits rendered as `value:bits` (io_lib write_binary_body trailing case).
    let (whole, last) = if bits == 8 || bytes.is_empty() {
        (bytes, None)
    } else {
        (&bytes[..bytes.len() - 1], bytes.last().copied())
    };
    let mut first = true;
    let mut d = depth;
    for b in whole {
        if d == 1 {
            out.push_str("...>>");
            return;
        }
        if !first {
            out.push(',');
        }
        first = false;
        out.push_str(itoa(i64::from(*b)).as_str());
        d -= 1;
    }
    if let Some(byte) = last {
        if !first {
            out.push(',');
        }
        // Trailing partial byte: the significant bits are the high `bits`.
        let value = byte >> (8 - bits);
        out.push_str(itoa(i64::from(value)).as_str());
        out.push(':');
        out.push_str(itoa(i64::from(bits)).as_str());
    }
    out.push_str(">>");
}

fn write_bigint(out: &mut String, b: &BigInt) {
    if matches!(b.sign, Sign::Negative) {
        out.push('-');
    }
    out.push_str(&bigint_decimal(&b.digits));
}

/// Convert little-endian base-256 digits to a decimal string.
fn bigint_decimal(digits: &[u8]) -> String {
    // Repeated division of the big-endian digit vector by 10.
    let mut be: Vec<u32> = digits.iter().rev().map(|&d| u32::from(d)).collect();
    if be.iter().all(|&d| d == 0) {
        return "0".to_string();
    }
    let mut out = Vec::new();
    while be.iter().any(|&d| d != 0) {
        let mut rem = 0u32;
        for d in be.iter_mut() {
            let acc = rem * 256 + *d;
            *d = acc / 10;
            rem = acc % 10;
        }
        out.push(b'0' + rem as u8);
        // Trim leading zeros to keep the loop bounded.
        while be.len() > 1 && be[0] == 0 {
            be.remove(0);
        }
    }
    out.reverse();
    String::from_utf8(out).expect("decimal digits are ASCII")
}

// ---------------------------------------------------------------------------
// Printable-string detection (io_lib_pretty single-line path)
// ---------------------------------------------------------------------------

/// Returns the codepoints if `elements` is a printable proper-list string per
/// `io_lib:printable_latin1_list/1` -- the predicate OTP's `~p` uses under the
/// default `printable_range` (`+pc latin1`).
///
/// OTP routing (`lib/stdlib/src/io_lib_pretty.erl::printable_list/4`,
/// `lib/stdlib/src/io_lib_format.erl`): `~p` formats with `encoding => latin1`
/// and the `latin1` clause of `printable_list/4` calls `printable_latin1_list/1`
/// *unconditionally* -- so `~p` is ALWAYS the latin1 range. `~tp` formats with
/// `encoding => unicode`, whose clause defers to `io_lib:printable_list/1` ->
/// `io:printable_range/0` (default `latin1`); the unicode codepoint range is
/// only reached under `+pc unicode`. No consumer wires `+pc unicode`, so the
/// latin1 predicate is the byte-for-byte OTP default for both controls.
///
/// `printable_latin1_list/1`: every element a printable latin1 char --
/// `0x20..=0x7E`, `0xA0..=0xFF`, plus the named escapes `\t \n \v \f \r \b \e`.
fn as_printable_codepoints(elements: &[Term]) -> Option<Vec<u32>> {
    if elements.is_empty() {
        // The empty list is `[]`, never `""` -- handled by Term::Nil; an
        // empty `elements` slice cannot occur for a List variant.
        return None;
    }
    let mut cps = Vec::with_capacity(elements.len());
    for el in elements {
        let c = small_int_value(el)?;
        if !is_printable_latin1(c) {
            return None;
        }
        cps.push(c);
    }
    Some(cps)
}

/// `io_lib:printable_latin1_bin/2` -- a binary renders as `<<"...">>` under
/// `~p` only when every byte is a printable latin1 char (each byte is one
/// latin1 codepoint; no UTF-8 decode under the default latin1 range).
fn printable_binary_codepoints(bytes: &[u8]) -> Option<Vec<u32>> {
    if bytes.is_empty() {
        return None;
    }
    let cps: Vec<u32> = bytes.iter().map(|&b| u32::from(b)).collect();
    if cps.iter().all(|&c| is_printable_latin1(c)) {
        Some(cps)
    } else {
        None
    }
}

fn small_int_value(t: &Term) -> Option<u32> {
    match t {
        Term::SmallInteger(v) => Some(u32::from(*v)),
        Term::Integer(v) if *v >= 0 => Some(*v as u32),
        _ => None,
    }
}

/// `io_lib:printable_latin1_list/1` per-char predicate.
fn is_printable_latin1(c: u32) -> bool {
    matches!(c, 0x20..=0x7E | 0xA0..=0xFF) || is_named_escape(c)
}

/// The control characters with named escapes that both printable predicates
/// accept: `\n \r \t \v \b \f \e`.
fn is_named_escape(c: u32) -> bool {
    matches!(c, 0x08 | 0x09 | 0x0A | 0x0B | 0x0C | 0x0D | 0x1B)
}

/// `io_lib:write_string/2` with `$"` quote: emit the codepoints with the
/// standard Erlang string escapes.
fn write_quoted_string(out: &mut String, cps: &[u32]) {
    out.push('"');
    for &c in cps {
        match c {
            0x22 => out.push_str("\\\""), // "
            0x5C => out.push_str("\\\\"), // backslash
            0x08 => out.push_str("\\b"),
            0x09 => out.push_str("\\t"),
            0x0A => out.push_str("\\n"),
            0x0B => out.push_str("\\v"),
            0x0C => out.push_str("\\f"),
            0x0D => out.push_str("\\r"),
            0x1B => out.push_str("\\e"),
            _ => {
                // Printable (already validated) -- push the codepoint.
                if let Some(ch) = char::from_u32(c) {
                    out.push(ch);
                }
            }
        }
    }
    out.push('"');
}

/// Local integer-to-string without allocation churn; small helper so the
/// renderer keeps a single linear pass per term.
fn itoa(v: i64) -> String {
    v.to_string()
}
