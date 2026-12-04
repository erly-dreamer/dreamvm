//! The ERTS `%T` term printer, the one renderer behind `erlang:display/1`,
//! `erts_internal:term_to_string/1,2`, `erlang:fun_to_list/1`, and match
//! specification diagnostics and `{display, X}`.
//!
//! A transcription of `print_term` in OTP's `erl_printf_term.c`. Precision is
//! OTP's shared signed counter (`dcount`), not a character cap or a nesting
//! depth: every term costs one unit before it prints, an atom also costs its
//! byte length, and each string character and binary octet costs one unit.
//! Punctuation costs nothing. Exhaustion stops the output where it stands and
//! `"... "` follows it. The result is bytes, including atom UTF-8 and
//! printable Latin-1 string bytes, rather than Unicode code points.
//!
//! The printer reads any [`TermSource`]: a process heap, a turn's read view, or
//! a term a match specification built.

use dreamvm_core_word::{
    AtomTable, CLOSURE_FLAG_EXT_FUN, CLOSURE_FLAG_NATIVE_FUN, CLOSURE_FLAG_WIRE_FUN,
    EMPTY_TUPLE_RAW, HDR_BIG_INT, HDR_CLOSURE, HDR_COLD_HANDLE, HDR_EXTERNAL_ID, HDR_FLATMAP,
    HDR_FLOAT, HDR_HAMT_NODE, HDR_HEAP_BIN, HDR_LOCAL_REF, HDR_NATIVE_REC, HDR_REFC_BIN,
    HDR_SUB_BIN, HDR_SUBTAG_MASK, HeaderWord, NodeIdentityTable, NodeSlot, RawWord, TAG_BOXED,
    TAG_CONS, TAG_TUPLE, erly_bridge,
};

use crate::bigint::OwnedBigInt;
use crate::compare::extract_bitstring;
use crate::ets_full::{CmpSrc, TermSource};

/// What the renderer needs from the runtime beyond the term's own words.
pub trait TermPrinterHost {
    /// `<C.N.S>`, `#Port<C.N>`, or `#Ref<C.…>` for the remote-node identity whose boxed
    /// words are `words`, where `C` is the node's channel number (`dist_entry_channel_no`,
    /// the node name's atom index). The slice is the readable tail from the object's
    /// start; the exact external-id extent is not re-validated before the call.
    fn external_identity(&self, words: &[RawWord]) -> Option<String>;

    /// The defining module atom, `old_index`, and `old_uniq` of a loaded local fun with
    /// closure `flags` and `packed` target word.
    fn local_fun(&self, flags: u8, packed: u64) -> Option<LocalFunIdentity>;

    /// Whether this host can resolve local funs at all. A host without loaded code
    /// answers `false`, and its local funs print as `#Fun<>`, as without a host.
    fn knows_local_funs(&self) -> bool {
        true
    }
}

/// The fun-entry fields `%T` prints for a local fun.
#[derive(Clone, Copy, Debug)]
pub struct LocalFunIdentity {
    pub module_atom: u32,
    pub old_index: i32,
    pub old_uniq: i32,
}

/// A term the renderer cannot spell: a VM-internal word, or, with a host, an identity
/// the host cannot resolve.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Unprintable;

/// Renders `root` as `erts_dsprintf("%.*T", precision, root)` does.
///
/// Without a host, a remote identity prints as `#External<>` and a local fun whose
/// entry is unknown as `#Fun<>`, since neither the node table nor loaded code is
/// reachable. With `max_bytes`, diagnostic rendering stops at the byte cap and
/// limits lookahead for string detection and scalar conversion. If lookahead ends
/// within a printable prefix, the renderer emits it in string form and stops.
/// Expensive scalars can appear as `...`.
pub fn render_term<'a, S: TermSource<'a>>(
    src: S,
    atoms: &AtomTable,
    host: Option<&dyn TermPrinterHost>,
    root: RawWord,
    precision: i64,
    max_bytes: Option<usize>,
) -> Result<Vec<u8>, Unprintable> {
    let mut printer = Printer {
        src,
        atoms,
        host,
        out: Vec::new(),
        dcount: precision,
        max_bytes: max_bytes.unwrap_or(usize::MAX),
        lookahead: max_bytes,
        stack: vec![Work::Term(root)],
    };
    printer.run()?;
    if let Some(cap) = max_bytes {
        printer.out.truncate(cap);
    } else if printer.dcount <= 0 {
        printer.out.extend_from_slice(b"... ");
    }
    Ok(printer.out)
}

/// The `%T` and `*_to_list/1` spelling of the remote pid, port, or reference whose boxed
/// words are `words`, with its node resolved through `nodes`. Its channel is the node
/// name's atom index in `atoms` (`dist_entry_channel_no`).
pub fn external_identity_text(
    nodes: &NodeIdentityTable,
    atoms: &AtomTable,
    words: &[RawWord],
) -> Option<String> {
    let hdr = HeaderWord(words.first()?.0);
    if hdr.subtag_raw() != HDR_EXTERNAL_ID {
        return None;
    }
    let kind = hdr.flags() & 0b11;
    let w1 = words.get(1)?.0;
    let ref_parts = erly_bridge::external_ref_parts(words);
    let slot = match ref_parts {
        Some((slot, _, _)) => slot,
        None => NodeSlot(hdr.payload() as u32),
    };
    let (node_name, _creation) = nodes.resolve(slot)?;
    let channel = atoms.intern(&node_name);
    Some(match (kind, ref_parts) {
        (erly_bridge::EXT_ID_KIND_PID, _) => {
            format!("<{channel}.{}.{}>", w1 as u32, w1 >> 32)
        }
        (erly_bridge::EXT_ID_KIND_PORT, _) => format!("#Port<{channel}.{w1}>"),
        (_, Some((_, ids, len))) => {
            let mut text = format!("#Ref<{channel}");
            for id in ids.iter().take(len).rev() {
                text.push_str(&format!(".{id}"));
            }
            text.push('>');
            text
        }
        _ => return None,
    })
}

/// `pid_to_list/1` spelling of a local pid.
pub fn local_pid_text(word: RawWord) -> Option<String> {
    let (number, serial) = word.local_pid_numbers()?;
    Some(format!("<0.{number}.{serial}>"))
}

/// `port_to_list/1` spelling of a local port.
pub fn local_port_text(word: RawWord) -> Option<String> {
    let number = word.as_port_number()?;
    Some(format!("#Port<0.{number}>"))
}

/// `ref_to_list/1` spelling of a local reference or cold handle with header
/// `hdr` and body word `word1`: its OTP reference numbers, highest first.
pub fn local_ref_text(hdr: u64, word1: u64) -> String {
    let [n0, n1, n2] = crate::etf_wire::local_ref_wire_numbers(hdr, word1);
    format!("#Ref<0.{n2}.{n1}.{n0}>")
}

enum Work {
    Term(RawWord),
    /// The rest of a list after its first cell: `,` then the next cell, or `|` and a tail.
    Cell(RawWord),
    TupleFields(RawWord, usize, usize),
    MapFields {
        map: RawWord,
        keys: RawWord,
        index: usize,
        len: usize,
    },
    Text(&'static [u8]),
}

enum Flow {
    Continue,
    Done,
}

struct Printer<'p, S> {
    src: S,
    atoms: &'p AtomTable,
    host: Option<&'p dyn TermPrinterHost>,
    out: Vec<u8>,
    dcount: i64,
    max_bytes: usize,
    lookahead: Option<usize>,
    stack: Vec<Work>,
}

impl<'a, S: TermSource<'a>> Printer<'_, S> {
    fn run(&mut self) -> Result<(), Unprintable> {
        while self.out.len() < self.max_bytes
            && let Some(work) = self.stack.pop()
        {
            let flow = match work {
                Work::Text(text) => {
                    self.out.extend_from_slice(text);
                    Flow::Continue
                }
                Work::Cell(cell) => self.cell(cell)?,
                Work::Term(term) => self.term(term)?,
                Work::TupleFields(tuple, index, len) => {
                    if index == len {
                        self.out.push(b'}');
                        Flow::Continue
                    } else {
                        if index != 0 {
                            self.out.push(b',');
                        }
                        self.stack.push(Work::TupleFields(tuple, index + 1, len));
                        self.term(self.tuple_element(tuple, index)?)?
                    }
                }
                Work::MapFields {
                    map,
                    keys,
                    index,
                    len,
                } => {
                    if index == len {
                        self.out.push(b'}');
                        Flow::Continue
                    } else {
                        if index != 0 {
                            self.out.push(b',');
                        }
                        self.stack.extend([
                            Work::MapFields {
                                map,
                                keys,
                                index: index + 1,
                                len,
                            },
                            Work::Term(self.word_at(map, 2 + index)?),
                            Work::Text(b"=>"),
                        ]);
                        self.term(self.tuple_element(keys, index)?)?
                    }
                }
            };
            if matches!(flow, Flow::Done) {
                break;
            }
        }
        Ok(())
    }

    fn spend_lookahead(&mut self, cost: usize) -> bool {
        if let Some(remaining) = &mut self.lookahead {
            if cost > *remaining {
                return false;
            }
            *remaining -= cost;
        }
        true
    }

    /// `(*dcount)-- <= 0`: debits one unit and reports whether the counter was
    /// exhausted. Arithmetic is saturating, so every `precision` input (including
    /// `i64::MIN`) is accepted without overflow.
    fn debit(&mut self) -> bool {
        let exhausted = self.dcount <= 0;
        self.dcount = self.dcount.saturating_sub(1);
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
        self.dcount = self.dcount.saturating_sub(name.len() as i64);
        self.out.extend_from_slice(&quoted_atom(&name));
        Ok(if self.dcount <= 0 {
            Flow::Done
        } else {
            Flow::Continue
        })
    }

    fn object(&self, word: RawWord, tag: u64) -> Result<&'a [RawWord], Unprintable> {
        self.src.object_tail(word, tag).ok_or(Unprintable)
    }

    fn word_at(&self, word: RawWord, offset: usize) -> Result<RawWord, Unprintable> {
        self.object(word, TAG_BOXED)?
            .get(offset)
            .copied()
            .ok_or(Unprintable)
    }

    fn tuple_element(&self, tuple: RawWord, index: usize) -> Result<RawWord, Unprintable> {
        self.object(tuple, TAG_TUPLE)?
            .get(1 + index)
            .copied()
            .ok_or(Unprintable)
    }

    fn cons(&self, cell: RawWord) -> Result<(RawWord, RawWord), Unprintable> {
        match self.object(cell, TAG_CONS)? {
            [head, tail, ..] => Ok((*head, *tail)),
            _ => Err(Unprintable),
        }
    }

    fn is_cons(&self, word: RawWord) -> bool {
        self.src.ptr_tag(word) == Some(TAG_CONS)
    }

    fn cell(&mut self, cell: RawWord) -> Result<Flow, Unprintable> {
        let (head, tail) = self.cons(cell)?;
        if !tail.is_nil() {
            if self.is_cons(tail) {
                // Pushed so `,` pops first.
                self.stack.push(Work::Cell(tail));
                self.stack.push(Work::Text(b","));
            } else {
                self.stack.push(Work::Term(tail));
                self.stack.push(Work::Text(b"|"));
            }
        }
        self.term(head)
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
        match self.src.ptr_tag(term) {
            Some(TAG_CONS) => self.list(term),
            Some(TAG_TUPLE) => {
                let header = self.object(term, TAG_TUPLE)?.first().ok_or(Unprintable)?;
                let arity = RawWord::header_payload(header.0);
                self.out.push(b'{');
                self.stack.push(Work::TupleFields(term, 0, arity));
                Ok(Flow::Continue)
            }
            Some(TAG_BOXED) => self.boxed(term),
            _ => Err(Unprintable),
        }
    }

    fn list(&mut self, list: RawWord) -> Result<Flow, Unprintable> {
        let Some((chars, complete)) = self.printable_string(list) else {
            self.out.push(b'[');
            // Pushed so `]` pops after the cells.
            self.stack.push(Work::Text(b"]"));
            self.stack.push(Work::Cell(list));
            return Ok(Flow::Continue);
        };
        self.out.push(b'"');
        for byte in chars {
            if self.out.len() >= self.max_bytes {
                return Ok(Flow::Done);
            }
            if self.debit() {
                return Ok(Flow::Done);
            }
            match byte {
                b'\n' => self.out.extend_from_slice(b"\\n"),
                b'"' => self.out.extend_from_slice(b"\\\""),
                _ => self.out.push(byte),
            }
        }
        if !complete {
            return Ok(Flow::Done);
        }
        self.out.push(b'"');
        Ok(Flow::Continue)
    }

    /// Reads printable Latin-1 characters and reports whether the scan reached the end
    /// of a proper list before running out of lookahead.
    fn printable_string(&mut self, mut list: RawWord) -> Option<(Vec<u8>, bool)> {
        let mut chars = Vec::new();
        while self.is_cons(list) {
            if !self.spend_lookahead(1) {
                return Some((chars, false));
            }
            let (head, tail) = self.cons(list).ok()?;
            let c = head.as_small().filter(|c| (0..=255).contains(c))? as u8;
            let control = c < b' ' || c == 127 || (128..160).contains(&c);
            if control && !matches!(c, b' ' | b'\n' | b'\t' | b'\r') {
                return None;
            }
            chars.push(c);
            list = tail;
        }
        list.is_nil().then_some((chars, true))
    }

    fn boxed(&mut self, term: RawWord) -> Result<Flow, Unprintable> {
        let words = self.object(term, TAG_BOXED)?;
        let hdr = words.first().ok_or(Unprintable)?.0;
        match hdr & HDR_SUBTAG_MASK {
            HDR_BIG_INT => {
                let limbs = RawWord::header_payload(hdr);
                // One 64-bit limb can account for about twenty decimal digits.
                let affordable = self.lookahead.is_none_or(|n| limbs <= n.div_ceil(20));
                if !affordable || !self.spend_lookahead(limbs) {
                    self.out.extend_from_slice(b"...");
                    return Ok(Flow::Continue);
                }
                let big =
                    OwnedBigInt::from_compare_source(CmpSrc(self.src), term).ok_or(Unprintable)?;
                self.out
                    .extend_from_slice(big.to_num().to_string().as_bytes());
            }
            HDR_FLOAT => {
                let value = f64::from_bits(self.word_at(term, 1)?.0);
                self.out
                    .extend_from_slice(format_float_e6(value).as_bytes());
            }
            HDR_LOCAL_REF | HDR_COLD_HANDLE => {
                let hdr = self.word_at(term, 0)?.0;
                let word1 = self.word_at(term, 1)?.0;
                self.out
                    .extend_from_slice(local_ref_text(hdr, word1).as_bytes());
            }
            HDR_EXTERNAL_ID => match self.host {
                Some(host) => {
                    let text = host.external_identity(words).ok_or(Unprintable)?;
                    self.out.extend_from_slice(text.as_bytes());
                }
                None => self.out.extend_from_slice(b"#External<>"),
            },
            HDR_HEAP_BIN | HDR_REFC_BIN | HDR_SUB_BIN => return self.bitstring(term),
            HDR_CLOSURE => self.fun(term, hdr)?,
            HDR_NATIVE_REC => return self.record(term, hdr),
            HDR_FLATMAP => {
                let len = RawWord::header_payload(hdr);
                let keys = self.word_at(term, 1)?;
                self.out.extend_from_slice(b"#{");
                self.stack.push(Work::MapFields {
                    map: term,
                    keys,
                    index: 0,
                    len,
                });
            }
            HDR_HAMT_NODE => self.hamt_node(term)?,
            _ => return Err(Unprintable),
        }
        Ok(Flow::Continue)
    }

    /// A CHAMP large-map trie node in physical slot order (`inline_kvs`, then `subnodes`).
    fn hamt_node(&mut self, node: RawWord) -> Result<(), Unprintable> {
        let words = self.object(node, TAG_BOXED)?;
        let view = crate::hamt::decode_hamt_node(words).ok_or(Unprintable)?;
        let mut items = Vec::new();
        match view {
            crate::hamt::HamtNodeView::Champ {
                is_head,
                inline_kvs,
                subnodes,
                ..
            } => {
                if is_head {
                    items.push(Work::Text(b"#{"));
                }
                let mut first = true;
                let (kv_pairs, _) = inline_kvs.as_chunks::<2>();
                for &[key, value] in kv_pairs {
                    if !first {
                        items.push(Work::Text(b","));
                    }
                    first = false;
                    items.push(Work::Term(key));
                    items.push(Work::Text(b"=>"));
                    items.push(Work::Term(value));
                }
                for &child in subnodes {
                    if !first {
                        items.push(Work::Text(b","));
                    }
                    first = false;
                    let child_words = self.object(child, TAG_BOXED)?;
                    match crate::hamt::decode_hamt_node(child_words).ok_or(Unprintable)? {
                        crate::hamt::HamtNodeView::Collision {
                            inline_kvs: coll_kvs,
                            ..
                        } => {
                            let (coll_pairs, _) = coll_kvs.as_chunks::<2>();
                            for (i, &[ck, cv]) in coll_pairs.iter().enumerate() {
                                if i != 0 {
                                    items.push(Work::Text(b","));
                                }
                                items.push(Work::Term(ck));
                                items.push(Work::Text(b"=>"));
                                items.push(Work::Term(cv));
                            }
                        }
                        crate::hamt::HamtNodeView::Champ { .. } => {
                            items.push(Work::Term(child));
                        }
                    }
                }
                if is_head {
                    items.push(Work::Text(b"}"));
                }
            }
            crate::hamt::HamtNodeView::Collision { inline_kvs, .. } => {
                let (pairs, _) = inline_kvs.as_chunks::<2>();
                let remaining = self.max_bytes.saturating_sub(self.out.len());
                for (i, &[key, value]) in pairs.iter().take(remaining).enumerate() {
                    if i != 0 {
                        items.push(Work::Text(b","));
                    }
                    items.push(Work::Term(key));
                    items.push(Work::Text(b"=>"));
                    items.push(Work::Term(value));
                }
            }
        }
        self.push_seq(items);
        Ok(())
    }

    fn record(&mut self, record: RawWord, hdr: u64) -> Result<Flow, Unprintable> {
        let packed = self.word_at(record, 1)?.0;
        let keys = self.word_at(record, 2)?;
        let field_count = RawWord::header_payload(hdr);
        if !self.spend_lookahead(field_count) {
            self.out.extend_from_slice(b"...");
            return Ok(Flow::Continue);
        }
        // OTP stores a definition's keys and an instance's values in atom-index order.
        // Equal names keep their definition order.
        let mut fields = Vec::with_capacity(field_count);
        for ordinal in 0..field_count {
            let key = self.tuple_element(keys, ordinal)?;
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
        if flags & CLOSURE_FLAG_NATIVE_FUN != 0 {
            let module = self.atom_name((packed >> 32) as u32)?;
            let arity = (packed & 0xFF) as u32;
            let handle_w = self.word_at(fun, 2)?;
            let uniq = if let Some(tail) = self.src.object_tail(handle_w, TAG_BOXED) {
                (tail.get(1).map_or(0, |w| w.0) as u32) & 0x07FF_FFFF
            } else {
                0
            };
            let text = format!("#Fun<{module}.{arity}.{uniq}>");
            self.out.extend_from_slice(text.as_bytes());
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
            match self.host {
                Some(host) if host.knows_local_funs() => {
                    host.local_fun(flags, packed).ok_or(Unprintable)?
                }
                _ => {
                    self.out.extend_from_slice(b"#Fun<>");
                    return Ok(());
                }
            }
        };
        let module = self.atom_name(identity.module_atom)?;
        let text = format!(
            "#Fun<{module}.{}.{}>",
            identity.old_index, identity.old_uniq
        );
        self.out.extend_from_slice(text.as_bytes());
        Ok(())
    }

    fn bitstring(&mut self, term: RawWord) -> Result<Flow, Unprintable> {
        let bits = extract_bitstring(CmpSrc(self.src), term).ok_or(Unprintable)?;
        let byte_len = bits.bit_len / 8;
        let tail_bits = bits.bit_len % 8;
        let bytes = || (0..byte_len).map(|i| (bits.read_bits_msb(i * 8, 8) >> 56) as u8);
        let printable_len = if tail_bits == 0 && byte_len != 0 {
            let scan_len = self.lookahead.as_mut().map_or(byte_len, |remaining| {
                let scan_len = byte_len.min(*remaining);
                *remaining -= scan_len;
                scan_len
            });
            bytes()
                .take(scan_len)
                .all(|b| (b' '..127).contains(&b))
                .then_some(scan_len)
        } else {
            None
        };
        if let Some(printable_len) = printable_len {
            self.out.extend_from_slice(b"<<\"");
            for byte in bytes().take(printable_len) {
                if self.out.len() >= self.max_bytes {
                    return Ok(Flow::Done);
                }
                if byte == b'"' {
                    self.out.push(b'\\');
                }
                self.out.push(byte);
                if self.debit() {
                    return Ok(Flow::Done);
                }
            }
            if printable_len < byte_len {
                return Ok(Flow::Done);
            }
            self.out.extend_from_slice(b"\">>");
            return Ok(Flow::Continue);
        }
        self.out.extend_from_slice(b"<<");
        for (index, byte) in bytes().enumerate() {
            if self.out.len() >= self.max_bytes {
                return Ok(Flow::Done);
            }
            if index != 0 {
                self.out.push(b',');
            }
            self.out.extend_from_slice(byte.to_string().as_bytes());
            if self.debit() {
                return Ok(Flow::Done);
            }
        }
        if tail_bits != 0 {
            let value = bits.read_bits_msb(byte_len * 8, tail_bits) >> (64 - tail_bits);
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
    use super::{Unprintable, format_float_e6, quoted_atom, render_term};
    use crate::{RegionOwner, bigint::from_sign_and_limbs, binary::alloc_binary_raw};
    use dreamvm_core_word::{AtomTable, RawWord, SPACE_YOUNG, TAG_TUPLE};

    #[test]
    fn diagnostic_rendering_bounds_large_binary_and_bigint_work() {
        let atoms = AtomTable::new();
        let mut owner = RegionOwner::with_capacity(2048, 0);
        owner
            .with_heap_mut(|heap| {
                let mut bytes = [b'a'; 4096];
                let printable = alloc_binary_raw(heap, &bytes);
                bytes[4095] = 0;
                let bin = alloc_binary_raw(heap, &bytes);
                let big = from_sign_and_limbs(heap, false, &[1; 1024]);
                bytes[255] = 0;
                let list = heap.alloc_byte_list(&bytes[..256]);
                assert_eq!(
                    render_term(&*heap, &atoms, None, bin, i64::MAX, Some(7)).unwrap(),
                    b"<<\"aaaa"
                );
                assert_eq!(
                    render_term(&*heap, &atoms, None, big, i64::MAX, Some(7)).unwrap(),
                    b"..."
                );
                assert_eq!(
                    render_term(&*heap, &atoms, None, printable, 3, None).unwrap(),
                    b"<<\"aaa... "
                );
                assert_eq!(
                    render_term(&*heap, &atoms, None, list, i64::MAX, Some(7)).unwrap(),
                    b"\"aaaaaa"
                );
            })
            .unwrap();
    }

    #[test]
    fn minimum_precision_immediate_renders_exhausted_suffix() {
        let atoms = AtomTable::new();
        let mut owner = RegionOwner::with_capacity(64, 0);
        owner
            .with_heap_mut(|heap| {
                assert_eq!(
                    render_term(&*heap, &atoms, None, RawWord::small(1), i64::MIN, None).unwrap(),
                    b"... "
                );
            })
            .unwrap();
    }

    #[test]
    fn tuple_pointer_past_the_heap_top_is_unprintable() {
        let atoms = AtomTable::new();
        let mut owner = RegionOwner::with_capacity(64, 0);
        owner
            .with_heap_mut(|heap| {
                let past_top = RawWord::direct(TAG_TUPLE, SPACE_YOUNG, heap.young_top);
                assert_eq!(
                    render_term(&*heap, &atoms, None, past_top, i64::MAX, None),
                    Err(Unprintable)
                );
            })
            .unwrap();
    }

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
