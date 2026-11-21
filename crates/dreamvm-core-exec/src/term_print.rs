//! The ERTS term printer, `erts_printf("%.*T", Precision, Term)`
//! (`erts/emulator/beam/erl_printf_term.c`).
//!
//! `erlang:display/1`, `erts_internal:term_to_string/2`, and `erlang:fun_to_list/1` print
//! through it. The result is bytes, not text: an atom contributes its UTF-8 name and a
//! printable string contributes its Latin-1 characters as single bytes, exactly as ERTS
//! writes them.
//!
//! The precision is one signed budget shared by the whole term. Entering any term costs
//! one unit, as does each character of a printed string and each byte of a binary; an
//! atom costs its name's length in bytes. Punctuation is free. Printing stops where the
//! budget runs out, leaving brackets open, and an exhausted budget appends `"... "`.
//!
//! Maps print in this VM's internal key order, as ERTS prints its own. Neither order is
//! specified, and DREAM's hash trie is not ERTS's, so a large map's order and its
//! truncation point differ from OTP's; the set of associations does not.

use dreamvm_core_code::CLOSURE_FLAG_HAS_MOD_ID;
use dreamvm_core_heap::etf_wire::{RawWordSource, collect_map_pairs_iter, read_bitstring};
use dreamvm_core_word::erly_bridge::{
    EXT_ID_KIND_PID, EXT_ID_KIND_PORT, EXT_ID_KIND_REF, external_ref_parts,
};
use dreamvm_core_word::{
    AtomTable, CLOSURE_FLAG_EXT_FUN, CLOSURE_FLAG_WIRE_FUN, EMPTY_TUPLE_RAW, HDR_BIG_INT,
    HDR_CLOSURE, HDR_COLD_HANDLE, HDR_EXTERNAL_ID, HDR_FLATMAP, HDR_FLOAT, HDR_HAMT_NODE,
    HDR_HEAP_BIN, HDR_LOCAL_REF, HDR_NATIVE_REC, HDR_REFC_BIN, HDR_SUB_BIN, HDR_SUBTAG_MASK,
    HDR_TUPLE, HeaderWord, NodeIdentityTable, NodeSlot, RawWord, TAG_BOXED, TAG_CONS, TAG_TUPLE,
};

use crate::interp::InterpTurnEnv;

/// `erts_internal:term_to_string/2` and `display/1` print with `INT_MAX` when unbounded.
pub(crate) const UNBOUNDED: i64 = i32::MAX as i64;

/// `#Fun<Module.OldIndex.OldUniq>` of a local fun, as its module's lambda table gives it.
pub(crate) struct LocalFunName {
    pub module: u32,
    pub old_index: u32,
    pub old_uniq: u32,
}

/// A term this VM holds but cannot spell as ERTS would, such as a local fun whose module
/// code is gone or an identity naming a node the VM no longer knows. ERTS cannot reach
/// these states, so callers raise `badarg` rather than print an invented spelling.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Unprintable;

/// What the printer needs from the VM besides the term's heap.
pub(crate) struct TermPrinter<'a> {
    pub atoms: &'a AtomTable,
    /// The VM's node table, naming the node of each external pid, port, and reference.
    pub nodes: Option<&'a NodeIdentityTable>,
    /// Looks up a local fun from its closure flags and packed word.
    pub local_fun: &'a dyn Fn(u8, u64) -> Option<LocalFunName>,
}

/// Whether printing goes on (`L_outer_loop`) or stops (`L_done`).
#[derive(PartialEq, Eq)]
enum Flow {
    Continue,
    Done,
}

/// The printer's pending work (`erl_printf_term.c`'s `WSTACK`).
enum Work {
    /// Punctuation, which costs no budget.
    Text(&'static [u8]),
    /// A term to print (`PRT_TERM`).
    Term(RawWord),
    /// The rest of a list from this cell (`PRT_ONE_CONS`).
    Cons(RawWord),
}

impl TermPrinter<'_> {
    /// `erts_printf_term`: `term` printed under `precision`, ending in `"... "` when the
    /// budget ran out.
    pub(crate) fn print(
        &self,
        src: &impl RawWordSource,
        term: RawWord,
        precision: i64,
    ) -> Result<Vec<u8>, Unprintable> {
        let mut out = Vec::new();
        let mut budget = precision;
        self.print_term(src, term, &mut budget, &mut out)?;
        if budget <= 0 {
            out.extend_from_slice(b"... ");
        }
        Ok(out)
    }

    fn print_term(
        &self,
        src: &impl RawWordSource,
        root: RawWord,
        budget: &mut i64,
        out: &mut Vec<u8>,
    ) -> Result<(), Unprintable> {
        let mut stack = vec![Work::Term(root)];
        while let Some(work) = stack.pop() {
            let term = match work {
                Work::Text(text) => {
                    out.extend_from_slice(text);
                    continue;
                }
                Work::Term(term) => term,
                Work::Cons(cell) => {
                    let (head, tail) = cons(src, cell)?;
                    push_list_rest(&mut stack, tail);
                    head
                }
            };
            if !spend(budget) || self.print_one(src, term, budget, &mut stack, out)? == Flow::Done
            {
                return Ok(());
            }
        }
        Ok(())
    }

    /// One term's own text; its elements go on `stack`.
    fn print_one(
        &self,
        src: &impl RawWordSource,
        term: RawWord,
        budget: &mut i64,
        stack: &mut Vec<Work>,
        out: &mut Vec<u8>,
    ) -> Result<Flow, Unprintable> {
        if let Some(value) = term.as_small() {
            out.extend_from_slice(value.to_string().as_bytes());
        } else if let Some(atom) = term.as_atom() {
            return Ok(self.atom(atom, budget, out));
        } else if term.is_nil() {
            out.extend_from_slice(b"[]");
        } else if term.0 == EMPTY_TUPLE_RAW {
            out.extend_from_slice(b"{}");
        } else if term.as_pid().is_some() {
            let text = dreamvm_core_bif::registry::local_pid_text(term).ok_or(Unprintable)?;
            out.extend_from_slice(text.as_bytes());
        } else if term.as_port().is_some() {
            let text = dreamvm_core_bif::registry::local_port_text(term).ok_or(Unprintable)?;
            out.extend_from_slice(text.as_bytes());
        } else if term.tag() == TAG_CONS {
            return self.list(src, term, budget, stack, out);
        } else if term.tag() == TAG_TUPLE {
            let words = src.read_tail(term, TAG_TUPLE).ok_or(Unprintable)?;
            let header = words.first().ok_or(Unprintable)?.0;
            if header & HDR_SUBTAG_MASK != HDR_TUPLE {
                return Err(Unprintable);
            }
            let elements = words
                .get(1..1 + RawWord::header_payload(header))
                .ok_or(Unprintable)?;
            out.push(b'{');
            stack.push(Work::Text(b"}"));
            push_sequence(stack, elements.iter().map(|&e| [Work::Term(e)]));
        } else if term.tag() == TAG_BOXED {
            return self.boxed(src, term, budget, stack, out);
        } else {
            return Err(Unprintable);
        }
        Ok(Flow::Continue)
    }

    /// `print_atom_name` plus `PRINT_ATOM`'s stop once the atom spent the budget.
    fn atom(&self, atom: u32, budget: &mut i64, out: &mut Vec<u8>) -> Flow {
        self.atom_name(atom, budget, out);
        if *budget <= 0 {
            Flow::Done
        } else {
            Flow::Continue
        }
    }

    /// `print_atom_name`: the quoted name, debited by its length in bytes.
    fn atom_name(&self, atom: u32, budget: &mut i64, out: &mut Vec<u8>) {
        let printed = self.atoms.with_str(atom, |name| {
            *budget -= name.len() as i64;
            out.extend_from_slice(erts_print_atom(name).as_bytes());
        });
        if printed.is_none() {
            out.extend_from_slice(format!("<bad atom index: {atom}>").as_bytes());
        }
    }

    fn list(
        &self,
        src: &impl RawWordSource,
        term: RawWord,
        budget: &mut i64,
        stack: &mut Vec<Work>,
        out: &mut Vec<u8>,
    ) -> Result<Flow, Unprintable> {
        let Some(chars) = printable_string(src, term) else {
            out.push(b'[');
            stack.push(Work::Text(b"]"));
            stack.push(Work::Cons(term));
            return Ok(Flow::Continue);
        };
        out.push(b'"');
        for c in chars {
            if !spend(budget) {
                return Ok(Flow::Done);
            }
            match c {
                b'\n' => out.extend_from_slice(b"\\n"),
                b'"' => out.extend_from_slice(b"\\\""),
                c => out.push(c),
            }
        }
        out.push(b'"');
        Ok(Flow::Continue)
    }

    fn boxed(
        &self,
        src: &impl RawWordSource,
        term: RawWord,
        budget: &mut i64,
        stack: &mut Vec<Work>,
        out: &mut Vec<u8>,
    ) -> Result<Flow, Unprintable> {
        let words = src.read_tail(term, TAG_BOXED).ok_or(Unprintable)?;
        let header = words.first().ok_or(Unprintable)?.0;
        match header & HDR_SUBTAG_MASK {
            HDR_FLOAT => {
                let value = f64::from_bits(words.get(1).ok_or(Unprintable)?.0);
                if !value.is_finite() {
                    return Err(Unprintable);
                }
                out.extend_from_slice(
                    dreamvm_core_word::format_float_scientific(value, 6).as_bytes(),
                );
            }
            HDR_BIG_INT => {
                let limbs = words
                    .get(1..1 + RawWord::header_payload(header))
                    .ok_or(Unprintable)?;
                out.extend_from_slice(&dreamvm_core_bif::stdlib_ext::format_bigint_bytes(
                    RawWord::big_int_is_negative(header),
                    limbs,
                    10,
                ));
            }
            HDR_HEAP_BIN | HDR_REFC_BIN | HDR_SUB_BIN => {
                let (bytes, bit_len) = read_bitstring(src, term).ok_or(Unprintable)?;
                return Ok(bitstring(&bytes, bit_len, budget, out));
            }
            HDR_LOCAL_REF | HDR_COLD_HANDLE => {
                let text = dreamvm_core_bif::registry::local_ref_text(words).ok_or(Unprintable)?;
                out.extend_from_slice(text.as_bytes());
            }
            HDR_EXTERNAL_ID => {
                let text = external_identity_text(self.atoms, self.nodes, words)
                    .ok_or(Unprintable)?
                    .1;
                out.extend_from_slice(text.as_bytes());
            }
            HDR_CLOSURE => self.fun(words, header, budget, out)?,
            HDR_FLATMAP | HDR_HAMT_NODE => {
                let pairs = collect_map_pairs_iter(src, term).ok_or(Unprintable)?;
                out.extend_from_slice(b"#{");
                stack.push(Work::Text(b"}"));
                push_sequence(
                    stack,
                    pairs
                        .iter()
                        .map(|&(k, v)| [Work::Term(k), Work::Text(b"=>"), Work::Term(v)]),
                );
            }
            HDR_NATIVE_REC => {
                let count = RawWord::header_payload(header);
                let packed = words.get(1).ok_or(Unprintable)?.0;
                let values = words.get(3..3 + count).ok_or(Unprintable)?;
                let keys = if count == 0 {
                    &[][..]
                } else {
                    let key_tuple = *words.get(2).ok_or(Unprintable)?;
                    src.read_tail(key_tuple, TAG_BOXED)
                        .and_then(|k| k.get(1..1 + count))
                        .ok_or(Unprintable)?
                };
                out.push(b'#');
                if self.atom((packed >> 32) as u32, budget, out) == Flow::Done {
                    return Ok(Flow::Done);
                }
                out.push(b':');
                if self.atom(packed as u32, budget, out) == Flow::Done {
                    return Ok(Flow::Done);
                }
                out.push(b'{');
                stack.push(Work::Text(b"}"));
                push_sequence(
                    stack,
                    keys.iter()
                        .zip(values)
                        .map(|(&k, &v)| [Work::Term(k), Work::Text(b"="), Work::Term(v)]),
                );
            }
            _ => return Err(Unprintable),
        }
        Ok(Flow::Continue)
    }

    /// A fun: `fun M:F/A` for an export fun, `#Fun<M.OldIndex.OldUniq>` for a local one.
    fn fun(
        &self,
        words: &[RawWord],
        header: u64,
        budget: &mut i64,
        out: &mut Vec<u8>,
    ) -> Result<(), Unprintable> {
        let flags = ((header >> 7) & 0xFF) as u8;
        let packed = words.get(1).ok_or(Unprintable)?.0;
        if flags & CLOSURE_FLAG_EXT_FUN != 0 {
            let arity = words.get(2).and_then(|w| w.as_small()).ok_or(Unprintable)?;
            // ERTS debits both names but cannot stop between them.
            out.extend_from_slice(b"fun ");
            self.atom_name((packed >> 32) as u32, budget, out);
            out.push(b':');
            self.atom_name(packed as u32, budget, out);
            out.extend_from_slice(format!("/{arity}").as_bytes());
            return Ok(());
        }
        let local = if flags & CLOSURE_FLAG_WIRE_FUN != 0 {
            let meta = words.get(2).and_then(|w| w.as_small()).ok_or(Unprintable)?;
            let old_uniq = words.get(3).and_then(|w| w.as_small()).ok_or(Unprintable)?;
            LocalFunName {
                module: packed as u32,
                old_index: meta as u32,
                old_uniq: old_uniq as u32,
            }
        } else {
            (self.local_fun)(flags, packed).ok_or(Unprintable)?
        };
        // The module name is written raw, never quoted, and costs nothing.
        out.extend_from_slice(b"#Fun<");
        self.atoms
            .with_str(local.module, |name| out.extend_from_slice(name.as_bytes()))
            .ok_or(Unprintable)?;
        out.extend_from_slice(
            format!(
                ".{}.{}>",
                local.old_index as i32, local.old_uniq as i32
            )
            .as_bytes(),
        );
        Ok(())
    }
}

/// `term` printed from the running process's heap, local funs resolved through its code.
pub(crate) fn print_in_turn(
    env: &InterpTurnEnv<'_, '_>,
    atoms: &AtomTable,
    term: RawWord,
    precision: i64,
) -> Result<Vec<u8>, Unprintable> {
    let code_server = env.code_server;
    let current = env.module;
    let local_fun = |flags: u8, packed: u64| {
        let defining = packed as u32;
        let module = if flags & CLOSURE_FLAG_HAS_MOD_ID != 0 {
            code_server?.get_by_id(defining)?
        } else if defining == current.name_atom {
            current
        } else {
            let cs = code_server?;
            cs.get_by_id(cs.active_id_of(defining)?)?
        };
        let lambda = module.lambdas.get((packed >> 32) as usize)?;
        Some(LocalFunName {
            module: module.name_atom,
            old_index: lambda.old_index,
            old_uniq: lambda.old_uniq,
        })
    };
    let printer = TermPrinter {
        atoms,
        nodes: code_server.map(|cs| cs.nodes.as_ref()),
        local_fun: &local_fun,
    };
    env.heap
        .with_turn_read(term, |read, _| printer.print(read, term, precision))
        .ok_or(Unprintable)?
}

/// `(*dcount)-- > 0`: whether a unit was left before this one was spent.
fn spend(budget: &mut i64) -> bool {
    let left = *budget;
    *budget -= 1;
    left > 0
}

fn cons(src: &impl RawWordSource, cell: RawWord) -> Result<(RawWord, RawWord), Unprintable> {
    match src.read_tail(cell, TAG_CONS).and_then(|pair| pair.get(..2)) {
        Some(&[head, tail]) => Ok((head, tail)),
        _ => Err(Unprintable),
    }
}

/// What follows a list element: `,` and the next cell, `|` and an improper tail, or nothing.
fn push_list_rest(stack: &mut Vec<Work>, tail: RawWord) {
    if tail.is_nil() {
        return;
    }
    if tail.tag() == TAG_CONS {
        stack.push(Work::Cons(tail));
        stack.push(Work::Text(b","));
    } else {
        stack.push(Work::Term(tail));
        stack.push(Work::Text(b"|"));
    }
}

/// Queues comma-separated items so the first pops first.
fn push_sequence<const N: usize>(
    stack: &mut Vec<Work>,
    items: impl DoubleEndedIterator<Item = [Work; N]> + ExactSizeIterator,
) {
    let len = items.len();
    for (index, item) in items.rev().enumerate() {
        stack.extend(item.into_iter().rev());
        if index + 1 != len {
            stack.push(Work::Text(b","));
        }
    }
}

/// `is_printable_string`: the characters of a non-empty proper list of Latin-1
/// printable or space characters.
fn printable_string(src: &impl RawWordSource, mut list: RawWord) -> Option<Vec<u8>> {
    let mut chars = Vec::new();
    while list.tag() == TAG_CONS {
        let (head, tail) = cons(src, list).ok()?;
        let c = u8::try_from(head.as_small()?).ok()?;
        let control = c < b' ' || c == 127 || (128..160).contains(&c);
        if control && !matches!(c, b' ' | b'\n' | b'\t' | b'\r') {
            return None;
        }
        chars.push(c);
        list = tail;
    }
    list.is_nil().then_some(chars)
}

/// A bitstring: `<<"text">>` when every byte is printable ASCII, otherwise its byte
/// values with any trailing bits as `Value:Bits`. Each whole byte costs a unit after
/// it is printed.
fn bitstring(bytes: &[u8], bit_len: usize, budget: &mut i64, out: &mut Vec<u8>) -> Flow {
    let whole = &bytes[..bit_len / 8];
    let tail_bits = bit_len % 8;
    if tail_bits == 0 && !whole.is_empty() && whole.iter().all(|b| (b' '..127).contains(b)) {
        out.extend_from_slice(b"<<\"");
        for &byte in whole {
            if byte == b'"' {
                out.push(b'\\');
            }
            out.push(byte);
            if !spend(budget) {
                return Flow::Done;
            }
        }
        out.extend_from_slice(b"\">>");
        return Flow::Continue;
    }
    out.extend_from_slice(b"<<");
    for (index, byte) in whole.iter().enumerate() {
        if index != 0 {
            out.push(b',');
        }
        out.extend_from_slice(byte.to_string().as_bytes());
        if !spend(budget) {
            return Flow::Done;
        }
    }
    if tail_bits != 0 {
        if !whole.is_empty() {
            out.push(b',');
        }
        let value = bytes[bit_len / 8] >> (8 - tail_bits);
        out.extend_from_slice(format!("{value}:{tail_bits}").as_bytes());
    }
    out.extend_from_slice(b">>");
    Flow::Continue
}

/// The kind and text of an external pid, port, or reference, whose boxed words are
/// `words`: `<Channel.Number.Serial>`, `#Port<Channel.Number>`, `#Ref<Channel.N2.N1.N0>`.
///
/// ERTS prints a remote node's channel number as the index of its node-name atom
/// (`dist_entry_channel_no`, `erl_node_container_utils.h`).
pub(crate) fn external_identity_text(
    atoms: &AtomTable,
    nodes: Option<&NodeIdentityTable>,
    words: &[RawWord],
) -> Option<(u8, String)> {
    let header = HeaderWord(words.first()?.0);
    if header.subtag_raw() != HDR_EXTERNAL_ID {
        return None;
    }
    let kind = header.flags() & 0b11;
    let w1 = words.get(1)?.0;
    let ref_parts = external_ref_parts(words);
    let slot = match ref_parts {
        Some((slot, _, _)) => slot,
        None => NodeSlot(header.payload() as u32),
    };
    let (node_name, _creation) = nodes?.resolve(slot)?;
    let channel = atoms.intern(&node_name);
    let text = match (kind, ref_parts) {
        (EXT_ID_KIND_PID, _) => format!("<{channel}.{}.{}>", w1 as u32, w1 >> 32),
        (EXT_ID_KIND_PORT, _) => format!("#Port<{channel}.{w1}>"),
        (EXT_ID_KIND_REF, Some((_, ids, len))) => {
            let mut text = format!("#Ref<{channel}");
            for id in ids.iter().take(len).rev() {
                text.push_str(&format!(".{id}"));
            }
            text.push('>');
            text
        }
        _ => return None,
    };
    Some((kind, text))
}

/// An atom as ERTS `%T` prints it (`print_atom_name`): bare when it starts with a Latin-1
/// lowercase letter and continues with Latin-1 alphanumerics or `_`, otherwise quoted, with
/// control characters escaped.
pub(crate) fn erts_print_atom(name: &str) -> String {
    let lower =
        |c: char| c.is_ascii_lowercase() || ('\u{df}'..='\u{ff}').contains(&c) && c != '\u{f7}';
    let upper =
        |c: char| c.is_ascii_uppercase() || ('\u{c0}'..='\u{de}').contains(&c) && c != '\u{d7}';
    let mut chars = name.chars();
    let bare = chars.next().is_some_and(lower)
        && chars.all(|c| c.is_ascii_digit() || lower(c) || upper(c) || c == '_');
    if bare {
        return name.to_owned();
    }
    let mut out = String::from("'");
    for c in name.chars() {
        match c {
            '\'' => out.push_str("\\'"),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\u{c}' => out.push_str("\\f"),
            '\t' => out.push_str("\\t"),
            '\r' => out.push_str("\\r"),
            '\u{8}' => out.push_str("\\b"),
            '\u{b}' => out.push_str("\\v"),
            c if (c as u32) < 32 || (128..=159).contains(&(c as u32)) => {
                out.push_str(&format!("\\{:03o}", c as u32));
            }
            c => out.push(c),
        }
    }
    out.push('\'');
    out
}
