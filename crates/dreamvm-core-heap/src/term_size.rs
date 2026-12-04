//! Physical heap-word sizing of DREAM terms over `decode_header_layout`.

use std::collections::HashSet;

use dreamvm_core_word::{
    RawWord, SPACE_LITERAL, TAG_BOXED, TAG_CONS, TAG_MASK, TAG_OVERFLOW, TAG_TUPLE,
};

use crate::region::{HeapMut, decode_header_layout};

/// Counting mode for [`dream_term_words`] and [`dream_terms_words`]. Both modes
/// describe DREAM's own physical layout, not OTP's; diagnostic consumers compare
/// DREAM-local quantities with them, not cross-VM storage sizes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TermWords {
    /// Follows every edge and includes literals (`erts_debug:flat_size/1`).
    Flat,
    /// Counts each reachable non-literal heap object once (`erts_debug:size_shared/1`).
    Shared,
}

/// Physical heap words `root` occupies in DREAM's layout. The `limit` is checked
/// between objects, so the result can exceed `limit` by one object's words; it is
/// a stop threshold, not a clipped bound. Roots are assumed to be canonical
/// objects produced by this crate: a pointer-form zero-arity tuple, for
/// instance, sizes as zero words.
#[must_use]
pub fn dream_term_words(heap: &HeapMut<'_>, root: RawWord, mode: TermWords, limit: usize) -> usize {
    dream_terms_words(heap, &[root], mode, limit)
}

/// [`dream_term_words`] for several roots counted together so shared subterms count once
/// under [`TermWords::Shared`].
#[must_use]
pub fn dream_terms_words(
    heap: &HeapMut<'_>,
    roots: &[RawWord],
    mode: TermWords,
    limit: usize,
) -> usize {
    let shared = mode == TermWords::Shared;
    let skips_literals = mode != TermWords::Flat;
    let mut stack: Vec<RawWord> = roots.iter().rev().copied().collect();
    let mut words: usize = 0;
    let mut seen: HashSet<u64> = HashSet::new();

    while let Some(w) = stack.pop() {
        if words >= limit {
            return words;
        }
        if skips_literals && w.is_direct_ptr() && w.ptr_space() == SPACE_LITERAL {
            continue;
        }
        let is_ptr = w.is_direct_ptr() || (w.0 & TAG_MASK) == TAG_OVERFLOW;
        if !is_ptr {
            continue;
        }
        if shared && !seen.insert(w.0) {
            continue;
        }
        let tag = if let Some((orig_tag, _)) = w.as_overflow_ref() {
            orig_tag
        } else {
            w.0 & TAG_MASK
        };
        match tag {
            TAG_CONS => {
                words = words.saturating_add(2);
                if let Some(pair) = heap.object_tail(w, TAG_CONS).and_then(|s| s.get(..2)) {
                    stack.push(pair[1]);
                    stack.push(pair[0]);
                }
            }
            TAG_TUPLE => {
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
            }
            TAG_BOXED => {
                if let Some(tail) = heap.object_tail(w, TAG_BOXED)
                    && let Some(&hdr) = tail.first()
                    && let Some(layout) = decode_header_layout(hdr.0)
                {
                    words = words.saturating_add(layout.total_words);
                    if let Some(children) = tail.get(layout.traced_start..layout.traced_end) {
                        stack.extend_from_slice(children);
                    }
                }
            }
            _ => {}
        }
    }
    words
}
