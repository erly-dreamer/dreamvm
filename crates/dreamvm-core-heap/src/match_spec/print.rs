//! OTP's `%T` term printer (`erl_printf_term.c`), over terms in any
//! [`TermSource`]: the compiler's diagnostics print the spec in the process
//! heap, and `{display, X}` prints a value the evaluator built.

use dreamvm_core_word::{
    AtomTable, HDR_BIG_INT, HDR_CLOSURE, HDR_COLD_HANDLE, HDR_EXTERNAL_ID, HDR_FLATMAP, HDR_FLOAT,
    HDR_HAMT_NODE, HDR_HEAP_BIN, HDR_LOCAL_REF, HDR_REFC_BIN, HDR_SUB_BIN, HDR_SUBTAG_MASK,
    RawWord, TAG_BOXED, TAG_CONS, TAG_TUPLE,
};

use crate::bigint::OwnedBigInt;
use crate::compare::{collect_map_pairs, extract_bitstring};
use crate::ets_full::{CmpSrc, TermSource};

/// Renders `w` as `erts_printf("%T")` does, stopping once `limit` bytes exist.
pub(crate) fn print_term<'a, S: TermSource<'a>>(
    src: S,
    atoms: &AtomTable,
    w: RawWord,
    limit: usize,
) -> Vec<u8> {
    let mut out = Vec::new();
    Printer { src, atoms, limit }.term(w, &mut out);
    out.truncate(limit);
    out
}

struct Printer<'t, S> {
    src: S,
    atoms: &'t AtomTable,
    limit: usize,
}

impl<'a, S: TermSource<'a>> Printer<'_, S> {
    fn term(&self, w: RawWord, out: &mut Vec<u8>) {
        if out.len() > self.limit {
            return;
        }
        if w.is_nil() {
            out.extend_from_slice(b"[]");
        } else if let Some(id) = w.as_atom() {
            print_atom(&self.atoms.resolve(id).unwrap_or_default(), out);
        } else if let Some(n) = w.as_small() {
            out.extend_from_slice(n.to_string().as_bytes());
        } else if w.0 == RawWord::EMPTY_TUPLE.0 {
            out.extend_from_slice(b"{}");
        } else if let Some((sched, serial, slot)) = w.as_pid() {
            let id = (u32::from(sched) << 16) | (slot & 0xFFFF);
            out.extend_from_slice(format!("<0.{id}.{serial}>").as_bytes());
        } else if let Some((id, _)) = w.as_port() {
            out.extend_from_slice(format!("#Port<0.{id}>").as_bytes());
        } else {
            match self.src.ptr_tag(w) {
                Some(TAG_CONS) => self.list(w, out),
                Some(TAG_TUPLE) => self.tuple(w, out),
                Some(TAG_BOXED) => self.boxed(w, out),
                _ => out.extend_from_slice(b"#Native<>"),
            }
        }
    }

    fn tuple(&self, w: RawWord, out: &mut Vec<u8>) {
        let elems = tuple_elems(self.src, w).unwrap_or_default();
        out.push(b'{');
        for (i, &e) in elems.iter().enumerate() {
            if i > 0 {
                out.push(b',');
            }
            self.term(e, out);
            if out.len() > self.limit {
                return;
            }
        }
        out.push(b'}');
    }

    fn list(&self, w: RawWord, out: &mut Vec<u8>) {
        let (items, tail) = list_items(self.src, w);
        if tail.is_nil()
            && let Some(bytes) = printable_string(&items)
        {
            out.push(b'"');
            for b in bytes {
                match b {
                    b'\n' => out.extend_from_slice(b"\\n"),
                    b'"' => out.extend_from_slice(b"\\\""),
                    b => out.push(b),
                }
            }
            out.push(b'"');
            return;
        }
        out.push(b'[');
        for (i, &e) in items.iter().enumerate() {
            if i > 0 {
                out.push(b',');
            }
            self.term(e, out);
            if out.len() > self.limit {
                return;
            }
        }
        if !tail.is_nil() {
            out.push(b'|');
            self.term(tail, out);
        }
        out.push(b']');
    }

    fn boxed(&self, w: RawWord, out: &mut Vec<u8>) {
        let Some((hdr, first)) = self
            .src
            .object_tail(w, TAG_BOXED)
            .and_then(|t| Some((t.first()?.0, t.get(1).map_or(0, |x| x.0))))
        else {
            out.extend_from_slice(b"#Native<>");
            return;
        };
        match hdr & HDR_SUBTAG_MASK {
            HDR_FLOAT => print_float(f64::from_bits(first), out),
            HDR_BIG_INT => match OwnedBigInt::from_compare_source(CmpSrc(self.src), w) {
                Some(n) => out.extend_from_slice(n.to_num().to_string().as_bytes()),
                None => out.extend_from_slice(b"#Native<>"),
            },
            HDR_HEAP_BIN | HDR_REFC_BIN | HDR_SUB_BIN => self.bitstring(w, out),
            HDR_FLATMAP | HDR_HAMT_NODE => {
                out.extend_from_slice(b"#{");
                for (i, (k, v)) in collect_map_pairs(CmpSrc(self.src), w)
                    .into_iter()
                    .enumerate()
                {
                    if i > 0 {
                        out.push(b',');
                    }
                    self.term(k, out);
                    out.extend_from_slice(b"=>");
                    self.term(v, out);
                    if out.len() > self.limit {
                        return;
                    }
                }
                out.push(b'}');
            }
            HDR_LOCAL_REF | HDR_COLD_HANDLE => out.extend_from_slice(
                format!(
                    "#Ref<0.{}.{}.{}>",
                    first >> 36,
                    (first >> 18) & 0x3FFFF,
                    first & 0x3FFFF
                )
                .as_bytes(),
            ),
            HDR_EXTERNAL_ID => out.extend_from_slice(b"#External<>"),
            HDR_CLOSURE => out.extend_from_slice(b"#Fun<>"),
            _ => out.extend_from_slice(b"#Native<>"),
        }
    }

    fn bitstring(&self, w: RawWord, out: &mut Vec<u8>) {
        let Some(bits) = extract_bitstring(CmpSrc(self.src), w) else {
            out.extend_from_slice(b"<<>>");
            return;
        };
        let whole = bits.bit_len / 8;
        let rem = bits.bit_len % 8;
        let bytes: Vec<u8> = (0..whole)
            .map(|i| (bits.read_bits_msb(i * 8, 8) >> 56) as u8)
            .collect();
        if rem == 0 && !bytes.is_empty() && bytes.iter().all(|&b| (b' '..127).contains(&b)) {
            out.extend_from_slice(b"<<\"");
            for &b in &bytes {
                if b == b'"' {
                    out.push(b'\\');
                }
                out.push(b);
            }
            out.extend_from_slice(b"\">>");
            return;
        }
        out.extend_from_slice(b"<<");
        for (i, b) in bytes.iter().enumerate() {
            if i > 0 {
                out.push(b',');
            }
            out.extend_from_slice(b.to_string().as_bytes());
        }
        if rem != 0 {
            if !bytes.is_empty() {
                out.push(b',');
            }
            let last = bits.read_bits_msb(whole * 8, rem) >> (64 - rem);
            out.extend_from_slice(format!("{last}:{rem}").as_bytes());
        }
        out.extend_from_slice(b">>");
    }
}

/// The elements of the tuple at `w`.
pub(crate) fn tuple_elems<'a, S: TermSource<'a>>(src: S, w: RawWord) -> Option<Vec<RawWord>> {
    if w.0 == RawWord::EMPTY_TUPLE.0 {
        return Some(Vec::new());
    }
    let tail = src.object_tail(w, TAG_TUPLE)?;
    let arity = RawWord::header_payload(tail.first()?.0);
    tail.get(1..=arity).map(<[RawWord]>::to_vec)
}

/// The elements of the list at `w`, and whatever ends it.
pub(crate) fn list_items<'a, S: TermSource<'a>>(src: S, w: RawWord) -> (Vec<RawWord>, RawWord) {
    let mut items = Vec::new();
    let mut cur = w;
    while let Some(cell) = src.object_tail(cur, TAG_CONS).and_then(|c| c.get(..2)) {
        items.push(cell[0]);
        cur = cell[1];
    }
    (items, cur)
}

fn is_lower(c: u32) -> bool {
    (u32::from(b'a')..=u32::from(b'z')).contains(&c) || ((223..=255).contains(&c) && c != 247)
}

fn is_alnum(c: u32) -> bool {
    (u32::from(b'0')..=u32::from(b'9')).contains(&c)
        || is_lower(c)
        || (u32::from(b'A')..=u32::from(b'Z')).contains(&c)
        || ((192..=222).contains(&c) && c != 215)
}

fn print_atom(name: &str, out: &mut Vec<u8>) {
    if name.is_empty() {
        out.extend_from_slice(b"''");
        return;
    }
    let mut chars = name.chars().map(u32::from);
    let first = chars.next().unwrap_or(0);
    let need_quote = !is_lower(first) || chars.any(|c| !is_alnum(c) && c != u32::from(b'_'));
    if need_quote {
        out.push(b'\'');
    }
    for ch in name.chars() {
        match ch {
            '\'' => out.extend_from_slice(b"\\'"),
            '\\' => out.extend_from_slice(b"\\\\"),
            '\n' => out.extend_from_slice(b"\\n"),
            '\u{c}' => out.extend_from_slice(b"\\f"),
            '\t' => out.extend_from_slice(b"\\t"),
            '\r' => out.extend_from_slice(b"\\r"),
            '\u{8}' => out.extend_from_slice(b"\\b"),
            '\u{b}' => out.extend_from_slice(b"\\v"),
            c if (c as u32) < 32 || (128..=159).contains(&(c as u32)) => {
                out.extend_from_slice(format!("\\{:03o}", c as u32).as_bytes());
            }
            c => {
                let mut buf = [0_u8; 4];
                out.extend_from_slice(c.encode_utf8(&mut buf).as_bytes());
            }
        }
    }
    if need_quote {
        out.push(b'\'');
    }
}

/// C's `%e` with precision 6.
fn print_float(f: f64, out: &mut Vec<u8>) {
    let text = format!("{f:.6e}");
    let (mantissa, exponent) = text.split_once('e').unwrap_or((&text, "0"));
    let exponent: i32 = exponent.parse().unwrap_or(0);
    let sign = if exponent < 0 { '-' } else { '+' };
    out.extend_from_slice(format!("{mantissa}e{sign}{:02}", exponent.abs()).as_bytes());
}

/// `is_printable_string`: a non-empty proper list of printable bytes.
fn printable_string(items: &[RawWord]) -> Option<Vec<u8>> {
    items
        .iter()
        .map(|item| {
            item.as_small()
                .and_then(|n| u8::try_from(n).ok())
                .filter(|&c| {
                    let control = c < b' ' || c == 127 || (128..160).contains(&c);
                    !control || matches!(c, b' ' | b'\n' | b'\t' | b'\r')
                })
        })
        .collect()
}
