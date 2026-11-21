//! The heap words a term occupies in OTP's 64-bit layout.
//!
//! DREAM's own object layouts differ from OTP's in places (binaries, refs,
//! maps), so a size OTP reports or charges is computed here, object by object,
//! in OTP's layout rather than read from DREAM's heap.

use dreamvm_core_word::{
    EMPTY_TUPLE_RAW, HDR_BIG_INT, HDR_CLOSURE, HDR_COLD_HANDLE, HDR_EXTERNAL_ID, HDR_FLATMAP,
    HDR_FLOAT, HDR_HAMT_NODE, HDR_HEAP_BIN, HDR_LOCAL_REF, HDR_NATIVE_REC, HDR_REFC_BIN,
    HDR_SUB_BIN, HDR_SUBTAG_MASK, HeaderWord, RawWord, SPACE_LITERAL, TAG_BOXED, TAG_CONS,
    TAG_MASK, TAG_OVERFLOW, TAG_TUPLE,
};

use crate::binary::unwrap_bit_window_in_heap;
use crate::region::{HeapMut, decode_header_layout};

/// The largest binary OTP keeps on a process heap (`ERL_ONHEAP_BINARY_LIMIT`).
const ONHEAP_BINARY_LIMIT: usize = 64;

/// Which of OTP's size functions [`otp_term_words`] follows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TermWords {
    /// `size_object`, as `erts_debug:flat_size/1` reports: every edge is
    /// followed, so a shared subterm counts once per occurrence, and literals
    /// count like any other term.
    Flat,
    /// `size_shared`, as `erts_debug:size_shared/1` reports: each object
    /// counts once and literals not at all.
    Shared,
    /// `size_object_litopt`, the words a send copies (`erts_send_message` in
    /// erl_message.c): every edge is followed, and a literal is referenced
    /// rather than copied, so it counts nothing.
    Copied,
    /// `copy_shared_calculate` with `copy_literals` set, the literal area
    /// `persistent_term:put/2` allocates (erl_bif_persistent.c): each runtime
    /// object counts once, and every literal occurrence counts flat.
    CopyLiterals,
}

/// The words `root` occupies in OTP's layout, counted as `mode` says, or the
/// first count that reaches `limit` when the term is at least that large.
#[must_use]
pub fn otp_term_words(heap: &HeapMut<'_>, root: RawWord, mode: TermWords, limit: usize) -> usize {
    otp_terms_words(heap, &[root], mode, limit)
}

/// [`otp_term_words`] for several roots counted together, so a subterm they
/// share counts once where `mode` shares.
#[must_use]
pub fn otp_terms_words(
    heap: &HeapMut<'_>,
    roots: &[RawWord],
    mode: TermWords,
    limit: usize,
) -> usize {
    let shared = matches!(mode, TermWords::Shared | TermWords::CopyLiterals);
    let skips_literals = mode != TermWords::Flat;
    let mut stack: Vec<RawWord> = roots.iter().rev().copied().collect();
    let mut words: usize = 0;
    let mut seen = std::collections::HashSet::new();
    while let Some(w) = stack.pop() {
        if words >= limit {
            return words;
        }
        if skips_literals && w.is_direct_ptr() && w.ptr_space() == SPACE_LITERAL {
            if mode == TermWords::CopyLiterals {
                let flat = otp_term_words(heap, w, TermWords::Flat, limit.saturating_sub(words));
                words = words.saturating_add(flat);
            }
            continue;
        }
        if shared && (w.is_direct_ptr() || (w.0 & TAG_MASK) == TAG_OVERFLOW) && !seen.insert(w.0) {
            continue;
        }
        if w.is_nil()
            || w.0 == EMPTY_TUPLE_RAW
            || w.as_small().is_some()
            || w.as_atom().is_some()
            || w.as_pid().is_some()
            || w.as_port().is_some()
        {
            continue;
        }
        if (w.0 & TAG_MASK) == TAG_CONS
            || ((w.0 & TAG_MASK) == TAG_OVERFLOW && ((w.0 >> 3) & TAG_MASK) == TAG_CONS)
        {
            words = words.saturating_add(2);
            if let Some(pair) = heap.object_tail(w, TAG_CONS).and_then(|s| s.get(..2)) {
                stack.push(pair[1]);
                stack.push(pair[0]);
            }
            continue;
        }
        if (w.0 & TAG_MASK) == TAG_TUPLE
            || ((w.0 & TAG_MASK) == TAG_OVERFLOW && ((w.0 >> 3) & TAG_MASK) == TAG_TUPLE)
        {
            if let Some(tail) = heap.object_tail(w, TAG_TUPLE)
                && let Some(&hdr) = tail.first()
            {
                let arity = RawWord::header_payload(hdr.0);
                if arity > 0 {
                    words = words.saturating_add(1 + arity);
                    if let Some(elems) = tail.get(1..1 + arity) {
                        stack.extend_from_slice(elems);
                    }
                }
            }
            continue;
        }
        if let Some(tail) = heap.object_tail(w, TAG_BOXED)
            && let Some(&hdr) = tail.first()
        {
            let sub = hdr.0 & HDR_SUBTAG_MASK;
            let payload = RawWord::header_payload(hdr.0);
            let own = otp_object_words(hdr.0).unwrap_or(0);
            match sub {
                HDR_FLOAT | HDR_BIG_INT | HDR_LOCAL_REF | HDR_COLD_HANDLE | HDR_EXTERNAL_ID => {
                    words = words.saturating_add(own);
                }
                // OTP 29 (`erl_bits.h`): heap bits are a header, a size, and the
                // data words; an off-heap binary is an `ErlSubBits` (5 words)
                // over a `BinRef` (3); a window is an `ErlSubBits` over its
                // original's storage.
                // A literal binary too large for a process heap is stored inline, as
                // module literals are, but is an off-heap binary on OTP.
                HDR_HEAP_BIN if payload <= ONHEAP_BINARY_LIMIT => words = words.saturating_add(own),
                HDR_HEAP_BIN | HDR_REFC_BIN => words = words.saturating_add(8),
                // A window copies as heap bits up to 64 bytes
                // (`erts_extracted_bitstring_size`).
                HDR_SUB_BIN
                    if unwrap_bit_window_in_heap(heap, w)
                        .is_some_and(|(_, _, bits)| bits <= 64 * 8) =>
                {
                    let bits = unwrap_bit_window_in_heap(heap, w).map_or(0, |(_, _, bits)| bits);
                    words = words.saturating_add(2 + bits.div_ceil(64));
                }
                HDR_SUB_BIN => {
                    words = words.saturating_add(5);
                    if let Some(&orig) = tail.get(1) {
                        let orig_is_refc = heap
                            .object_tail(orig, TAG_BOXED)
                            .and_then(|t| t.first())
                            .is_some_and(|h| {
                                let sub = h.0 & HDR_SUBTAG_MASK;
                                sub == HDR_REFC_BIN
                                    || (sub == HDR_HEAP_BIN
                                        && RawWord::header_payload(h.0) > ONHEAP_BINARY_LIMIT)
                            });
                        if !orig_is_refc {
                            stack.push(orig);
                        } else if !shared || seen.insert(orig.0) {
                            words = words.saturating_add(3);
                        }
                    }
                }
                // OTP's flatmap is a header, its size, a pointer to its keys
                // tuple, and the values; the keys tuple is its own object.
                HDR_FLATMAP => {
                    words = words.saturating_add(own);
                    if let Some(&kt) = tail.get(1) {
                        stack.push(kt);
                    }
                    if let Some(vals) = tail.get(2..2 + payload) {
                        stack.extend_from_slice(vals);
                    }
                }
                // Trie nodes have OTP's layout (`erl_map.h`): a head holds the
                // map size before its children.
                HDR_HAMT_NODE => {
                    words = words.saturating_add(own);
                    let children =
                        RawWord::hamt_children_offset(hdr.0)..RawWord::hamt_node_words(hdr.0);
                    if let Some(kids) = tail.get(children) {
                        stack.extend_from_slice(kids);
                    }
                }
                HDR_NATIVE_REC => {
                    words = words.saturating_add(own);
                    if let Some(vals) = tail.get(3..3 + payload) {
                        stack.extend_from_slice(vals);
                    }
                }
                // A local fun is a 2-word `ErlFunThing` and its free variables.
                HDR_CLOSURE
                    if (HeaderWord(hdr.0).flags() & dreamvm_core_word::CLOSURE_FLAG_EXT_FUN)
                        == 0 =>
                {
                    words = words.saturating_add(own);
                    if let Some(free) = tail.get(2..2 + payload) {
                        stack.extend_from_slice(free);
                    }
                }
                // An external fun is OTP's export entry's own fun, a global
                // literal (`erts_is_literal`), so only `Flat` counts it.
                HDR_CLOSURE if !skips_literals => words = words.saturating_add(2),
                HDR_CLOSURE => {}
                _ => words = words.saturating_add(2),
            }
        }
    }
    words
}

/// The words OTP's layout of the boxed object with header `hdr` takes, as
/// [`otp_terms_words`] counts it, when that depends on the header alone: a float,
/// bignum, heap or off-heap binary, map node, native record, local fun, reference,
/// magic reference or external identity (erl_term.h, erl_bits.h, erl_map.h). A
/// local reference and a magic reference are three words, an external pid or port
/// four, and an external reference four with one id, five with two or three, and six
/// with four or five. None of these is smaller in OTP than in DREAM. `None` for a
/// sub-binary, an external fun and a binary too large for a process heap, whose size
/// depends on what they refer to, and for a header that is not a boxed object's.
#[must_use]
pub fn otp_object_words(hdr: u64) -> Option<usize> {
    let payload = RawWord::header_payload(hdr);
    Some(match hdr & HDR_SUBTAG_MASK {
        HDR_FLOAT => 2,
        HDR_BIG_INT => 1 + payload,
        HDR_HEAP_BIN if payload <= ONHEAP_BINARY_LIMIT => 2 + payload.div_ceil(8),
        HDR_REFC_BIN => 8,
        HDR_FLATMAP => 3 + payload,
        HDR_HAMT_NODE => RawWord::hamt_node_words(hdr),
        HDR_NATIVE_REC => 3 + payload,
        HDR_CLOSURE if (HeaderWord(hdr).flags() & dreamvm_core_word::CLOSURE_FLAG_EXT_FUN) == 0 => {
            2 + payload
        }
        HDR_LOCAL_REF | HDR_COLD_HANDLE => 3,
        // `EXTERNAL_THING_HEAD_SIZE` (3) and the data: a pid's or port's 64 bits, a
        // reference's `ids / 2 + 1` words, its 32-bit id count and the ids
        // (`dec_term`, external.c).
        HDR_EXTERNAL_ID => {
            if HeaderWord(hdr).flags() & 0b11 != dreamvm_core_word::erly_bridge::EXT_ID_KIND_REF {
                4
            } else {
                4 + dreamvm_core_word::erly_bridge::external_ref_id_count(hdr) / 2
            }
        }
        _ => return None,
    })
}

/// The words OTP's layout of the heap object with header `hdr` takes beyond DREAM's
/// (`decode_header_layout`): [`otp_object_words`] less DREAM's words, and one for a
/// sub-binary, which OTP keeps as a five-word `ErlSubBits` (erl_bits.h). Zero for
/// an object OTP does not keep on a process heap, such as an external fun.
#[must_use]
pub fn otp_extra_words(hdr: u64) -> u32 {
    let extra = match (otp_object_words(hdr), decode_header_layout(hdr)) {
        (Some(otp), Some(layout)) => otp.saturating_sub(layout.total_words),
        _ if hdr & HDR_SUBTAG_MASK == HDR_SUB_BIN => 1,
        _ => 0,
    };
    u32::try_from(extra).unwrap_or(u32::MAX)
}
