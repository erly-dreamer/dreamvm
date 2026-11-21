//! ERTS `%T` term rendering for `erts_internal:term_to_string/2`.
//!
//! A transcription of `print_term` in OTP's `erl_printf_term.c`. Precision is
//! OTP's shared signed counter (`dcount`), not a character cap or a nesting
//! depth: every term costs one unit before it prints, an atom also costs its
//! byte length, and each string character and binary octet costs one unit.
//! Punctuation costs nothing. Exhaustion stops the output where it stands and
//! `"... "` follows it. The result is bytes, including atom UTF-8 and
//! printable Latin-1 string bytes, rather than Unicode code points.

use dreamvm_core_heap::bigint::read_bigint_view;
use dreamvm_core_heap::binary::{read_binary_bytes_any_offset, read_bits_be_u64};
use dreamvm_core_heap::region::TurnRead;
use dreamvm_core_word::{
    AtomTable, CLOSURE_FLAG_EXT_FUN, CLOSURE_FLAG_WIRE_FUN, EMPTY_TUPLE_RAW, HDR_BIG_INT,
    HDR_CLOSURE, HDR_COLD_HANDLE, HDR_EXTERNAL_ID, HDR_FLATMAP, HDR_FLOAT, HDR_HAMT_NODE,
    HDR_HEAP_BIN, HDR_LOCAL_REF, HDR_NATIVE_REC, HDR_REFC_BIN, HDR_SUB_BIN, HDR_SUBTAG_MASK,
    RawWord, TAG_BOXED, TAG_CONS, TAG_TUPLE,
};

use crate::stdlib_ext::format_bigint_bytes;

/// What the renderer needs from the runtime beyond the term's own words.
pub trait TermPrinterHost {
    /// `<C.N.S>`, `#Port<C.N>`, or `#Ref<C.…>` for the remote-node identity whose boxed
    /// words are `words`, where `C` is the node's channel number (`dist_entry_channel_no`,
    /// the node name's atom index).
    fn external_identity(&self, words: &[RawWord]) -> Option<String>;

    /// The defining module atom, `old_index`, and `old_uniq` of a loaded local fun with
    /// closure `flags` and `packed` target word.
    fn local_fun(&self, flags: u8, packed: u64) -> Option<LocalFunIdentity>;
}

/// The fun-entry fields `%T` prints for a local fun.
#[derive(Clone, Copy, Debug)]
pub struct LocalFunIdentity {
    pub module_atom: u32,
    pub old_index: i32,
    pub old_uniq: i32,
}

/// A term the renderer cannot spell: a VM-internal word, or an identity the host cannot
/// resolve.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Unprintable;

/// Renders `root` as `erts_dsprintf("%.*T", precision, root)` does.
pub fn render_term(
    read: &TurnRead<'_, '_>,
    atoms: &AtomTable,
    host: &dyn TermPrinterHost,
    root: RawWord,
    precision: i64,
) -> Result<Vec<u8>, Unprintable> {
    let mut printer = Printer {
        read,
        atoms,
        host,
        out: Vec::new(),
        dcount: precision,
        stack: vec![Work::Term(root)],
    };
    printer.run()?;
    if printer.dcount <= 0 {
        printer.out.extend_from_slice(b"... ");
    }
    Ok(printer.out)
}

/// `pid_to_list/1` spelling of a local pid.
pub(crate) fn local_pid_text(word: RawWord) -> Option<String> {
    let (sched, serial, slot) = word.as_pid()?;
    let id = (u32::from(sched) << 16) | (slot & 0xFFFF);
    Some(format!("<0.{id}.{serial}>"))
}

/// `port_to_list/1` spelling of a local port.
pub(crate) fn local_port_text(word: RawWord) -> Option<String> {
    let (id, _) = word.as_port()?;
    Some(format!("#Port<0.{id}>"))
}

/// `ref_to_list/1` spelling of a local reference id word.
pub(crate) fn local_ref_text(ref_id: u64) -> String {
    format!(
        "#Ref<0.{}.{}.{}>",
        ref_id >> 36,
        (ref_id >> 18) & 0x3FFFF,
        ref_id & 0x3FFFF
    )
}

enum Work {
    Term(RawWord),
    /// The rest of a list after its first cell: `,` then the next cell, or `|` and a tail.
    Cell(RawWord),
    Text(&'static [u8]),
}

enum Flow {
    Continue,
    Done,
}

struct Printer<'r, 'a, 't> {
    read: &'r TurnRead<'a, 't>,
    atoms: &'r AtomTable,
    host: &'r dyn TermPrinterHost,
    out: Vec<u8>,
    dcount: i64,
    stack: Vec<Work>,
}

impl Printer<'_, '_, '_> {
    fn run(&mut self) -> Result<(), Unprintable> {
        while let Some(work) = self.stack.pop() {
            let flow = match work {
                Work::Text(text) => {
                    self.out.extend_from_slice(text);
                    Flow::Continue
                }
                Work::Cell(cell) => self.cell(cell)?,
                Work::Term(term) => self.term(term)?,
            };
            if let Flow::Done = flow {
                break;
            }
        }
        Ok(())
    }

    /// `(*dcount)-- <= 0`: debits one unit and reports whether the counter was exhausted.
    fn debit(&mut self) -> bool {
        let exhausted = self.dcount <= 0;
        self.dcount -= 1;
        exhausted
    }

    /// Pushes `items` so they pop in the order given.
    fn push_seq(&mut self, items: Vec<Work>) {
        self.stack.extend(items.into_iter().rev());
    }

    fn atom_name(&self, atom_id: u32) -> Result<String, Unprintable> {
        self.atoms.resolve(atom_id).ok_or(Unprintable)
    }

    /// `PRINT_ATOM`: prints the atom, debits its byte length, and stops on exhaustion.
    fn atom(&mut self, atom_id: u32) -> Result<Flow, Unprintable> {
        let name = self.atom_name(atom_id)?;
        let text = quoted_atom(&name);
        self.dcount -= name.len() as i64;
        self.out.extend_from_slice(&text);
        Ok(if self.dcount <= 0 {
            Flow::Done
        } else {
            Flow::Continue
        })
    }

    fn word_at(&self, word: RawWord, offset: usize) -> Result<RawWord, Unprintable> {
        self.read
            .space_slice(word.0)
            .get(word.ptr_index() + offset)
            .copied()
            .ok_or(Unprintable)
    }

    fn cell(&mut self, cell: RawWord) -> Result<Flow, Unprintable> {
        let (head, tail) = self
            .read
            .as_cons(self.read.brand(cell))
            .ok_or(Unprintable)?;
        let tail = tail.raw();
        if !tail.is_nil() {
            if tail.tag() == TAG_CONS {
                self.push_seq(vec![Work::Text(b","), Work::Cell(tail)]);
            } else {
                self.push_seq(vec![Work::Text(b"|"), Work::Term(tail)]);
            }
        }
        self.term(head.raw())
    }

    fn term(&mut self, term: RawWord) -> Result<Flow, Unprintable> {
        if self.debit() {
            return Ok(Flow::Done);
        }
        if let Some(value) = term.as_small() {
            self.out.extend_from_slice(value.to_string().as_bytes());
            return Ok(Flow::Continue);
        }
        if term.is_nil() {
            self.out.extend_from_slice(b"[]");
            return Ok(Flow::Continue);
        }
        if term.0 == EMPTY_TUPLE_RAW {
            self.out.extend_from_slice(b"{}");
            return Ok(Flow::Continue);
        }
        if let Some(atom_id) = term.as_atom() {
            return self.atom(atom_id);
        }
        if let Some(text) = local_pid_text(term).or_else(|| local_port_text(term)) {
            self.out.extend_from_slice(text.as_bytes());
            return Ok(Flow::Continue);
        }
        match term.tag() {
            TAG_CONS => self.list(term),
            TAG_TUPLE => {
                let arity = RawWord::header_payload(self.word_at(term, 0)?.0);
                let mut items = vec![Work::Text(b"{")];
                for index in 0..arity {
                    if index != 0 {
                        items.push(Work::Text(b","));
                    }
                    let element = self
                        .read
                        .tuple_element_1based(self.read.brand(term), index + 1)
                        .ok_or(Unprintable)?;
                    items.push(Work::Term(element.raw()));
                }
                items.push(Work::Text(b"}"));
                self.push_seq(items);
                Ok(Flow::Continue)
            }
            TAG_BOXED => self.boxed(term),
            _ => Err(Unprintable),
        }
    }

    fn list(&mut self, list: RawWord) -> Result<Flow, Unprintable> {
        let Some(chars) = self.printable_string(list) else {
            self.out.push(b'[');
            self.push_seq(vec![Work::Cell(list), Work::Text(b"]")]);
            return Ok(Flow::Continue);
        };
        self.out.push(b'"');
        for byte in chars {
            if self.debit() {
                return Ok(Flow::Done);
            }
            match byte {
                b'\n' => self.out.extend_from_slice(b"\\n"),
                b'"' => self.out.extend_from_slice(b"\\\""),
                _ => self.out.push(byte),
            }
        }
        self.out.push(b'"');
        Ok(Flow::Continue)
    }

    /// `is_printable_string`: the bytes of a proper, non-empty list of Latin-1 characters
    /// that are not control characters, other than space, newline, tab, and return.
    fn printable_string(&self, mut list: RawWord) -> Option<Vec<u8>> {
        let mut chars = Vec::new();
        while list.tag() == TAG_CONS {
            let (head, tail) = self.read.as_cons(self.read.brand(list))?;
            let c = head.raw().as_small().filter(|c| (0..=255).contains(c))? as u8;
            let control = c < b' ' || c == 127 || (128..160).contains(&c);
            if control && !matches!(c, b' ' | b'\n' | b'\t' | b'\r') {
                return None;
            }
            chars.push(c);
            list = tail.raw();
        }
        list.is_nil().then_some(chars)
    }

    fn boxed(&mut self, term: RawWord) -> Result<Flow, Unprintable> {
        let hdr = self.word_at(term, 0)?.0;
        match hdr & HDR_SUBTAG_MASK {
            HDR_BIG_INT => {
                let big = read_bigint_view(self.read, self.read.brand(term)).ok_or(Unprintable)?;
                let text = format_bigint_bytes(big.is_negative, big.raw_limbs(), 10);
                self.out.extend_from_slice(&text);
            }
            HDR_FLOAT => {
                let value = f64::from_bits(self.word_at(term, 1)?.0);
                self.out
                    .extend_from_slice(format_float_e6(value).as_bytes());
            }
            HDR_LOCAL_REF | HDR_COLD_HANDLE => {
                let id = self.word_at(term, 1)?.0;
                self.out.extend_from_slice(local_ref_text(id).as_bytes());
            }
            HDR_EXTERNAL_ID => {
                let words = self
                    .read
                    .space_slice(term.0)
                    .get(term.ptr_index()..)
                    .ok_or(Unprintable)?;
                let text = self.host.external_identity(words).ok_or(Unprintable)?;
                self.out.extend_from_slice(text.as_bytes());
            }
            HDR_HEAP_BIN | HDR_REFC_BIN | HDR_SUB_BIN => return self.bitstring(term, hdr),
            HDR_CLOSURE => self.fun(term, hdr)?,
            HDR_NATIVE_REC => return self.record(term, hdr),
            HDR_FLATMAP => {
                let size = RawWord::header_payload(hdr);
                let keys = self.word_at(term, 1)?;
                let mut items = vec![Work::Text(b"#{")];
                for index in 0..size {
                    if index != 0 {
                        items.push(Work::Text(b","));
                    }
                    let key = self
                        .read
                        .tuple_element_1based(self.read.brand(keys), index + 1)
                        .ok_or(Unprintable)?;
                    items.push(Work::Term(key.raw()));
                    items.push(Work::Text(b"=>"));
                    items.push(Work::Term(self.word_at(term, 2 + index)?));
                }
                items.push(Work::Text(b"}"));
                self.push_seq(items);
            }
            HDR_HAMT_NODE => self.hamt_node(term, hdr)?,
            _ => return Err(Unprintable),
        }
        Ok(Flow::Continue)
    }

    /// A large-map trie node in OTP's physical order. The head opens the map; an inner node
    /// is itself a printed term, so it costs one unit, while leaves and collision nodes are
    /// printed in place.
    fn hamt_node(&mut self, node: RawWord, hdr: u64) -> Result<(), Unprintable> {
        let mut items = Vec::new();
        if RawWord::is_hamt_head(hdr) {
            items.push(Work::Text(b"#{"));
        }
        let offset = RawWord::hamt_children_offset(hdr);
        for index in 0..RawWord::hamt_child_len(hdr) {
            if index != 0 {
                items.push(Work::Text(b","));
            }
            let child = self.word_at(node, offset + index)?;
            if child.tag() == TAG_CONS {
                self.push_leaf(&mut items, child)?;
                continue;
            }
            let child_hdr = self.word_at(child, 0)?.0;
            if RawWord::is_hamt_collision(child_hdr) {
                for leaf in 0..RawWord::hamt_child_len(child_hdr) {
                    if leaf != 0 {
                        items.push(Work::Text(b","));
                    }
                    let cell = self.word_at(child, 1 + leaf)?;
                    self.push_leaf(&mut items, cell)?;
                }
            } else {
                items.push(Work::Term(child));
            }
        }
        if RawWord::is_hamt_head(hdr) {
            items.push(Work::Text(b"}"));
        }
        self.push_seq(items);
        Ok(())
    }

    fn push_leaf(&self, items: &mut Vec<Work>, cell: RawWord) -> Result<(), Unprintable> {
        let (key, value) = self
            .read
            .as_cons(self.read.brand(cell))
            .ok_or(Unprintable)?;
        items.push(Work::Term(key.raw()));
        items.push(Work::Text(b"=>"));
        items.push(Work::Term(value.raw()));
        Ok(())
    }

    fn record(&mut self, record: RawWord, hdr: u64) -> Result<Flow, Unprintable> {
        let packed = self.word_at(record, 1)?.0;
        let keys = self.word_at(record, 2)?;
        let field_count = RawWord::header_payload(hdr);
        // OTP stores a definition's keys and an instance's values in atom-index order.
        // Equal names keep their definition order.
        let mut fields = Vec::with_capacity(field_count);
        for ordinal in 0..field_count {
            let key = self
                .read
                .tuple_element_1based(self.read.brand(keys), ordinal + 1)
                .ok_or(Unprintable)?
                .raw();
            let atom_id = key.as_atom().ok_or(Unprintable)?;
            fields.push((atom_id, ordinal, key));
        }
        fields.sort_unstable_by_key(|&(atom_id, ordinal, _)| (atom_id, ordinal));

        self.out.push(b'#');
        if let Flow::Done = self.atom((packed >> 32) as u32)? {
            return Ok(Flow::Done);
        }
        self.out.push(b':');
        if let Flow::Done = self.atom(packed as u32)? {
            return Ok(Flow::Done);
        }
        self.out.push(b'{');
        let mut items = Vec::with_capacity(4 * field_count + 1);
        for (index, &(_, ordinal, key)) in fields.iter().enumerate() {
            if index != 0 {
                items.push(Work::Text(b","));
            }
            items.push(Work::Term(key));
            items.push(Work::Text(b"="));
            items.push(Work::Term(self.word_at(record, 3 + ordinal)?));
        }
        items.push(Work::Text(b"}"));
        self.push_seq(items);
        Ok(Flow::Continue)
    }

    fn fun(&mut self, fun: RawWord, hdr: u64) -> Result<(), Unprintable> {
        let flags = ((hdr >> 7) & 0xFF) as u8;
        let packed = self.word_at(fun, 1)?.0;
        if flags & CLOSURE_FLAG_EXT_FUN != 0 {
            let module = self.atom_name((packed >> 32) as u32)?;
            let function = self.atom_name(packed as u32)?;
            let arity = self.word_at(fun, 2)?.as_small().ok_or(Unprintable)?;
            // The names print whole, then debit together, so a fun never splits between
            // its module and function.
            self.dcount -= (module.len() + function.len()) as i64;
            let mut text = b"fun ".to_vec();
            text.extend_from_slice(&quoted_atom(&module));
            text.push(b':');
            text.extend_from_slice(&quoted_atom(&function));
            text.extend_from_slice(format!("/{arity}").as_bytes());
            self.out.extend_from_slice(&text);
            return Ok(());
        }
        let identity = if flags & CLOSURE_FLAG_WIRE_FUN != 0 {
            let meta = self.word_at(fun, 2)?.as_small().ok_or(Unprintable)?;
            let old_uniq = self.word_at(fun, 3)?.as_small().ok_or(Unprintable)?;
            LocalFunIdentity {
                module_atom: packed as u32,
                old_index: meta as u32 as i32,
                old_uniq: old_uniq as i32,
            }
        } else {
            self.host.local_fun(flags, packed).ok_or(Unprintable)?
        };
        let module = self.atom_name(identity.module_atom)?;
        let text = format!(
            "#Fun<{module}.{}.{}>",
            identity.old_index, identity.old_uniq
        );
        self.out.extend_from_slice(text.as_bytes());
        Ok(())
    }

    fn bitstring(&mut self, term: RawWord, hdr: u64) -> Result<Flow, Unprintable> {
        let bit_len = if hdr & HDR_SUBTAG_MASK == HDR_SUB_BIN {
            let (rem_bits, _) = RawWord::sub_bin_rem_bits(hdr);
            (self.word_at(term, 3)?.0 as usize) * 8 + usize::from(rem_bits)
        } else {
            RawWord::header_payload(hdr) * 8
        };
        let byte_len = bit_len / 8;
        let tail_bits = bit_len % 8;
        let word = self.read.brand(term);
        let bytes = if tail_bits == 0 {
            read_binary_bytes_any_offset(self.read, word).ok_or(Unprintable)?
        } else {
            (0..byte_len)
                .map(|i| read_bits_be_u64(self.read, word, i * 8, 8).map(|b| b as u8))
                .collect::<Option<Vec<u8>>>()
                .ok_or(Unprintable)?
        };
        if tail_bits == 0 && byte_len != 0 && bytes.iter().all(|b| (b' '..127).contains(b)) {
            self.out.extend_from_slice(b"<<\"");
            for &byte in &bytes {
                if byte == b'"' {
                    self.out.push(b'\\');
                }
                self.out.push(byte);
                if self.debit() {
                    return Ok(Flow::Done);
                }
            }
            self.out.extend_from_slice(b"\">>");
            return Ok(Flow::Continue);
        }
        self.out.extend_from_slice(b"<<");
        for (index, byte) in bytes.iter().enumerate() {
            if index != 0 {
                self.out.push(b',');
            }
            self.out.extend_from_slice(byte.to_string().as_bytes());
            if self.debit() {
                return Ok(Flow::Done);
            }
        }
        if tail_bits != 0 {
            let value =
                read_bits_be_u64(self.read, word, byte_len * 8, tail_bits).ok_or(Unprintable)?;
            if byte_len != 0 {
                self.out.push(b',');
            }
            self.out
                .extend_from_slice(format!("{value}:{tail_bits}").as_bytes());
        }
        self.out.extend_from_slice(b">>");
        Ok(Flow::Continue)
    }
}

/// `print_atom_name`: quotes an atom unless it starts with a Latin-1 lowercase letter and
/// continues with Latin-1 alphanumerics or `_`, escaping control characters.
fn quoted_atom(name: &str) -> Vec<u8> {
    let lower =
        |c: char| c.is_ascii_lowercase() || ('\u{df}'..='\u{ff}').contains(&c) && c != '\u{f7}';
    let upper =
        |c: char| c.is_ascii_uppercase() || ('\u{c0}'..='\u{de}').contains(&c) && c != '\u{d7}';
    let mut chars = name.chars();
    let quoted = chars.next().is_none_or(|first| !lower(first))
        || chars.any(|c| !(lower(c) || upper(c) || c.is_ascii_digit() || c == '_'));
    if !quoted {
        return name.as_bytes().to_vec();
    }
    let mut out = vec![b'\''];
    for c in name.chars() {
        match c {
            '\'' => out.extend_from_slice(b"\\'"),
            '\\' => out.extend_from_slice(b"\\\\"),
            '\n' => out.extend_from_slice(b"\\n"),
            '\u{c}' => out.extend_from_slice(b"\\f"),
            '\t' => out.extend_from_slice(b"\\t"),
            '\r' => out.extend_from_slice(b"\\r"),
            '\u{8}' => out.extend_from_slice(b"\\b"),
            '\u{b}' => out.extend_from_slice(b"\\v"),
            c if u32::from(c) < 32 || (128..160).contains(&u32::from(c)) => {
                out.extend_from_slice(format!("\\{:03o}", u32::from(c)).as_bytes());
            }
            c => out.extend_from_slice(c.encode_utf8(&mut [0; 4]).as_bytes()),
        }
    }
    out.push(b'\'');
    out
}

/// C `"%.6e"`: six fraction digits and an exponent of at least two digits with its sign.
fn format_float_e6(value: f64) -> String {
    let text = format!("{value:.6e}");
    let (mantissa, exponent) = text.split_once('e').unwrap_or((&text, "0"));
    let exponent: i32 = exponent.parse().unwrap_or(0);
    let sign = if exponent < 0 { '-' } else { '+' };
    format!("{mantissa}e{sign}{:02}", exponent.unsigned_abs())
}

#[cfg(test)]
mod tests {
    use super::{format_float_e6, quoted_atom};

    #[test]
    fn floats_use_c_exponent_form() {
        assert_eq!(format_float_e6(1.25), "1.250000e+00");
        assert_eq!(format_float_e6(-0.0), "-0.000000e+00");
        assert_eq!(format_float_e6(1.0e-100), "1.000000e-100");
    }

    #[test]
    fn atoms_quote_and_escape_like_print_atom_name() {
        assert_eq!(quoted_atom("ok"), b"ok");
        assert_eq!(quoted_atom(""), b"''");
        assert_eq!(quoted_atom("Ok"), b"'Ok'");
        assert_eq!(quoted_atom("a'b"), b"'a\\'b'");
        assert_eq!(quoted_atom("\u{1}"), b"'\\001'");
    }
}
