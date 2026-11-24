//! Section index: first-pass scan over crash dump bytes, building a
//! directory of every `=tag` or `=tag:id` section and its byte range.

use std::collections::HashMap;

/// Bloom-filter-based hints recording which atom names appear in each
/// term-decoded section.
///
/// Built during `build_index` at near-zero cost (one byte-scan per
/// section body for `A<hex_len>:<name>` tokens). Used by
/// [`crate::CrashDump::sections_containing_atom`] to skip sections
/// that provably do not contain a target atom.
///
/// False positives (reported present but actually absent) are possible
/// by design: any bloom filter trades accuracy for space.
///
/// The index has no false negatives **for atoms that appear as bare
/// `A<hex_len>:<name>` tokens**. Atoms that occur only inside encoded
/// payloads -- `E<size>:<b64>` (external-format), `D` (distributed
/// external term), or `S` (info-string) fields -- are outside the
/// scanner's scope and may not be found via `may_contain`.
/// [`crate::CrashDump::sections_containing_atom`] documents this
/// scope limit.
///
/// The filter is fixed-width: 256 bits per section
/// (4 x u64 = 32 bytes). For a dump with 10k term sections this is
/// 320KB total, dominated by the dump's own size. The hash is FNV-ish
/// (mul-by-31 + add-byte); collisions reduce skip effectiveness but
/// do not affect correctness.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Debug, Clone, Default)]
pub struct AtomHints {
    /// Maps section `body_offset` to a fixed-width bloom filter.
    filters: HashMap<usize, [u64; BLOOM_WORDS]>,
}

const BLOOM_WORDS: usize = 4;

/// Hash an atom name into a bloom-filter bit index 0..255.
///
/// FNV-ish: `(31 * h + b) mod 256` per byte. The mod-256 truncation
/// folds the `u32` into the bit space; the bloom filter has 256 bits.
fn atom_hint_hash(name: &str) -> u8 {
    let mut h: u32 = 0;
    for b in name.bytes() {
        h = h.wrapping_mul(31).wrapping_add(b as u32);
    }
    (h % 256) as u8
}

impl AtomHints {
    /// Create empty hints.
    pub fn new() -> Self {
        Self::default()
    }

    /// Record atoms found in the section body at `body_offset`.
    ///
    /// Scans the body for `A<hex_len>:<name>` tokens and ORs each
    /// name's hash into the section's filter. Sections whose filter
    /// stays all-zero (no atoms found) are not stored, saving the
    /// HashMap entry and signalling "no atom hint -- assume present"
    /// at lookup time (false-positive bias is correctness-safe).
    pub fn scan_section(&mut self, body_offset: usize, body: &[u8]) {
        let mut filter = [0u64; BLOOM_WORDS];
        let text = std::str::from_utf8(body).unwrap_or("");
        for line in text.lines() {
            let line = line.trim_end_matches('\r');
            if line.starts_with('=') || line.is_empty() {
                break;
            }
            scan_atoms_in_line(line, &mut filter);
        }
        if filter != [0u64; BLOOM_WORDS] {
            self.filters.insert(body_offset, filter);
        }
    }

    /// Return `true` if `section` may contain an atom whose hash is
    /// `hint_hash`. Returns `true` (false-positive bias) when no
    /// filter was recorded for the section.
    pub(crate) fn may_contain(&self, section: &SectionRef<'_>, hint_hash: u8) -> bool {
        let Some(filter) = self.filters.get(&section.body_offset) else {
            return true;
        };
        let word_idx = (hint_hash as usize) / 64;
        let bit_idx = (hint_hash as usize) % 64;
        if word_idx < BLOOM_WORDS {
            filter[word_idx] & (1u64 << bit_idx) != 0
        } else {
            true
        }
    }

    /// Return the hash bit index for an atom name. Used by
    /// [`crate::CrashDump::sections_containing_atom`].
    pub(crate) fn hash(name: &str) -> u8 {
        atom_hint_hash(name)
    }
}

/// Scan one line for `A<hex_len>:<name>` atom tokens, ORing each
/// found name's hash into `filter`.
fn scan_atoms_in_line(line: &str, filter: &mut [u64; BLOOM_WORDS]) {
    let bytes = line.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'A' && i + 1 < bytes.len() {
            let rest = &bytes[i + 1..];
            if let Some(colon_pos) = rest.iter().position(|&b| b == b':') {
                let len = std::str::from_utf8(&rest[..colon_pos])
                    .ok()
                    .and_then(|s| usize::from_str_radix(s, 16).ok());
                if let Some(len) = len {
                    let name_start = i + 1 + colon_pos + 1;
                    let name_end = name_start + len;
                    if name_end <= bytes.len()
                        && let Ok(name) = std::str::from_utf8(&bytes[name_start..name_end])
                    {
                        let h = atom_hint_hash(name);
                        let word_idx = (h as usize) / 64;
                        let bit_idx = (h as usize) % 64;
                        if word_idx < BLOOM_WORDS {
                            filter[word_idx] |= 1u64 << bit_idx;
                        }
                    }
                    i = name_end;
                    continue;
                }
            }
        }
        i += 1;
    }
}

/// Reference to a single `=tag` section in the crash dump source.
///
/// The tag name and id are slices borrowed from the source bytes.
/// `SectionRef` is `Copy`: it is two `&'a str` fields and two `usize`
/// fields with no heap allocation.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(bound(deserialize = "'de: 'a")))]
#[derive(Debug, Clone, Copy)]
pub struct SectionRef<'a> {
    /// The literal tag name, e.g. `"proc"`, `"ets"`, `"binary"`.
    #[cfg_attr(feature = "serde", serde(borrow))]
    pub tag: &'a str,
    /// The post-colon identifier for sections whose tag carries one
    /// (e.g. for `=proc:<0.42.0>` the id is `"<0.42.0>"`). `None`
    /// for tags without an id (e.g. `=memory`, `=atoms`).
    #[cfg_attr(feature = "serde", serde(borrow))]
    pub id: Option<&'a str>,
    /// Byte offset into the source where the section body starts
    /// (the line immediately after the `=tag` line).
    pub body_offset: usize,
    /// Byte length of the section body.
    pub body_len: usize,
}

/// Index of every `=tag` section found in the crash dump source, in
/// source order. The source bytes are retained as a slice borrow so
/// `body_at` can return body slices without copying.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(bound(deserialize = "'de: 'a")))]
#[derive(Debug)]
pub struct SectionIndex<'a> {
    /// All sections found in the crash dump, in source order.
    pub sections: Vec<SectionRef<'a>>,
    /// The original source bytes; used by `body_at` to return body
    /// slices. Skipped during serialization -- the bytes are already
    /// the input the caller holds, and including them would
    /// quadruple typical JSON output.
    #[cfg_attr(feature = "serde", serde(skip, default = "empty_bytes"))]
    pub source: &'a [u8],
    /// Secondary index: tag name -> sections with that tag, in source
    /// order. Built once during [`build_index`] at O(n) cost; enables
    /// O(1) lookup by tag via [`SectionIndex::sections_by_tag`].
    ///
    /// Skipped during serialization: the primary `sections` vec is the
    /// authoritative representation; this is a derived acceleration
    /// structure that is cheap to rebuild.
    #[cfg_attr(feature = "serde", serde(skip, default = "HashMap::new"))]
    pub(crate) by_tag: HashMap<&'a str, Vec<SectionRef<'a>>>,
}

#[cfg(feature = "serde")]
fn empty_bytes<'a>() -> &'a [u8] {
    &[]
}

impl<'a> SectionIndex<'a> {
    /// Return the raw bytes of `section`'s body.
    pub fn body_at(&self, section: &SectionRef<'a>) -> &'a [u8] {
        &self.source[section.body_offset..section.body_offset + section.body_len]
    }

    /// Iterate over all sections with the given tag name, in source order.
    ///
    /// O(n) per call: scans the entire section list. Adequate for one-off
    /// lookups; use [`SectionIndex::sections_by_tag`] for repeated lookups
    /// on the same tag.
    pub fn iter_sections(&self, tag: &str) -> impl Iterator<Item = &SectionRef<'a>> {
        self.sections.iter().filter(move |s| s.tag == tag)
    }

    /// All sections with the given tag, in source order.
    ///
    /// O(1) lookup via the secondary index built during `build_index`.
    /// Returns an empty slice when no sections carry the tag.
    ///
    /// Contrast with [`SectionIndex::iter_sections`] which is O(n) per call
    /// but does not require the secondary index to be populated (e.g. after
    /// serde deserialisation).
    pub fn sections_by_tag(&self, tag: &str) -> &[SectionRef<'a>] {
        self.by_tag.get(tag).map(Vec::as_slice).unwrap_or_default()
    }
}

/// Set of section tags whose bodies should be scanned into [`AtomHints`].
///
/// Term-decoded sections are the ones callers want to atom-search;
/// scanning header / atoms / memory etc. is wasted work because their
/// shape is already typed.
#[cfg(feature = "reader")]
const TERM_SECTION_TAGS: &[&str] = &[
    "proc_heap",
    "proc_messages",
    "proc_dictionary",
    "persistent_terms",
    "literals",
];

#[cfg(feature = "reader")]
fn finish_section<'a>(
    source: &'a [u8],
    sections: &mut Vec<SectionRef<'a>>,
    by_tag: &mut HashMap<&'a str, Vec<SectionRef<'a>>>,
    atom_hints: &mut AtomHints,
    (tag, id, body_start): (&'a str, Option<&'a str>, usize),
    body_end: usize,
) {
    let body_len = body_end.saturating_sub(body_start);

    if TERM_SECTION_TAGS.contains(&tag) {
        atom_hints.scan_section(body_start, &source[body_start..body_start + body_len]);
    }

    let section = SectionRef {
        tag,
        id,
        body_offset: body_start,
        body_len,
    };
    by_tag.entry(tag).or_default().push(section);
    sections.push(section);
}

/// Build the section index from a validated UTF-8 string.
///
/// Returns the index, whether `=end` was found (the complement of
/// `is_truncated`), and the [`AtomHints`] bloom filters for term
/// sections.
#[cfg(feature = "reader")]
pub fn build_index<'a>(source: &'a [u8], text: &'a str) -> (SectionIndex<'a>, bool, AtomHints) {
    let mut sections: Vec<SectionRef<'a>> = Vec::new();
    let mut by_tag: HashMap<&'a str, Vec<SectionRef<'a>>> = HashMap::new();
    let mut found_end = false;
    let mut atom_hints = AtomHints::new();

    // Walk lines. For each `=tag` or `=tag:id` line at column 0, record
    // the tag + id and compute the body range as everything up to (but not
    // including) the next `=tag` line or EOF.
    //
    // We track byte offsets by walking the source as bytes while using the
    // already-validated UTF-8 slice for line iteration.
    let mut open_section: Option<(&'a str, Option<&'a str>, usize)> = None;
    let mut pos = 0usize;
    for line in text.lines() {
        let line_start = pos;

        // Advance past the line content plus the newline. `lines()` strips
        // the trailing `\n` (and `\r\n`); we need to account for both.
        pos += line.len();
        if pos < source.len() {
            if source[pos] == b'\r' {
                pos += 1;
            }
            if pos < source.len() && source[pos] == b'\n' {
                pos += 1;
            }
        }

        if !line.starts_with('=') {
            continue;
        }

        if let Some(section) = open_section.take() {
            finish_section(
                source,
                &mut sections,
                &mut by_tag,
                &mut atom_hints,
                section,
                line_start,
            );
        }

        // Parse `=tag` or `=tag:id` from the line (strip leading `=`).
        // Slices borrow from `text`, which has lifetime `'a`.
        let rest = &line[1..]; // after the '='
        let (tag, id) = if let Some(colon_pos) = rest.find(':') {
            let tag_part = &rest[..colon_pos];
            let id_part = &rest[colon_pos + 1..];
            (
                tag_part,
                if id_part.is_empty() {
                    None
                } else {
                    Some(id_part)
                },
            )
        } else {
            (rest, None)
        };

        if tag == "end" {
            // `=end` is the termination sentinel; it has no body and is not
            // part of the section list. `is_truncated()` is the caller-facing
            // surface for whether `=end` was present.
            found_end = true;
            continue;
        }

        open_section = Some((tag, id, pos));
    }

    if let Some(section) = open_section {
        finish_section(
            source,
            &mut sections,
            &mut by_tag,
            &mut atom_hints,
            section,
            source.len(),
        );
    }

    (
        SectionIndex {
            sections,
            source,
            by_tag,
        },
        found_end,
        atom_hints,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    // AtomHints -------------------------------------------------------------

    /// No false negatives: every atom we insert must be found.
    #[test]
    fn atom_hints_no_false_negatives() {
        let atoms = ["foo", "bar", "baz", "erlang", "init", "my_server"];
        let body_text: String = atoms
            .iter()
            .map(|a| format!("A{:x}:{a}\n", a.len()))
            .collect();
        let body = body_text.as_bytes();

        let mut hints = AtomHints::new();
        hints.scan_section(0, body);

        for atom in &atoms {
            let h = AtomHints::hash(atom);
            let fake_section = SectionRef {
                tag: "proc_heap",
                id: None,
                body_offset: 0,
                body_len: body.len(),
            };
            assert!(
                hints.may_contain(&fake_section, h),
                "false negative for atom {atom:?}"
            );
        }
    }

    /// A section with no atom tokens has no filter entry; `may_contain`
    /// returns `true` (false-positive bias, not false-negative) for any hash.
    #[test]
    fn atom_hints_empty_section_always_positive() {
        let mut hints = AtomHints::new();
        hints.scan_section(0, b"I42\nN\n");

        let fake_section = SectionRef {
            tag: "proc_heap",
            id: None,
            body_offset: 0,
            body_len: 6,
        };
        // No filter stored -> may_contain must return true for all hashes.
        for h in 0u8..=255 {
            assert!(
                hints.may_contain(&fake_section, h),
                "should be positive at hash {h}"
            );
        }
    }

    /// An atom that was NOT inserted should not be a false negative
    /// (but may be a false positive -- we don't assert absence here).
    #[test]
    fn atom_hints_inserted_atom_survives_round_trip() {
        let mut hints = AtomHints::new();
        hints.scan_section(100, b"A3:gen\n");
        let h = AtomHints::hash("gen");
        let s = SectionRef {
            tag: "proc_heap",
            id: None,
            body_offset: 100,
            body_len: 7,
        };
        assert!(hints.may_contain(&s, h));
    }

    // build_index -----------------------------------------------------------

    /// Minimal happy path: two sections are indexed with correct byte ranges.
    #[cfg(feature = "reader")]
    #[test]
    fn build_index_two_sections() {
        let src = b"=erl_crash_dump:0.5\nThu Sep 25 14:23:11 2025\n=atoms\nfoo\nbar\n";
        let text = std::str::from_utf8(src).unwrap();
        let (index, found_end, _hints) = build_index(src, text);

        // `=end` was not present.
        assert!(!found_end);

        // Two sections: "erl_crash_dump" and "atoms".
        assert_eq!(index.sections.len(), 2);
        assert_eq!(index.sections[0].tag, "erl_crash_dump");
        assert_eq!(index.sections[1].tag, "atoms");

        // Section bodies must lie within source bounds.
        for s in &index.sections {
            assert!(s.body_offset + s.body_len <= src.len());
        }

        // Body offsets must be non-overlapping and in source order.
        let s0 = &index.sections[0];
        let s1 = &index.sections[1];
        assert!(s0.body_offset + s0.body_len <= s1.body_offset);
    }

    /// Single-section dump: body runs to EOF.
    #[cfg(feature = "reader")]
    #[test]
    fn build_index_single_section() {
        let src = b"=memory\ntotal: 1024\n";
        let text = std::str::from_utf8(src).unwrap();
        let (index, found_end, _hints) = build_index(src, text);

        assert!(!found_end);
        assert_eq!(index.sections.len(), 1);
        assert_eq!(index.sections[0].tag, "memory");
        assert_eq!(
            index.sections[0].body_len,
            src.len() - index.sections[0].body_offset
        );
    }

    /// Empty input: no sections, no end marker.
    #[cfg(feature = "reader")]
    #[test]
    fn build_index_empty_input() {
        let src = b"";
        let text = "";
        let (index, found_end, _hints) = build_index(src, text);
        assert!(!found_end);
        assert!(index.sections.is_empty());
    }

    /// `=end` marker is detected; it is NOT added to the section list.
    #[cfg(feature = "reader")]
    #[test]
    fn build_index_end_marker_detected() {
        let src = b"=atoms\nfoo\n=end\n";
        let text = std::str::from_utf8(src).unwrap();
        let (index, found_end, _hints) = build_index(src, text);
        assert!(found_end);
        assert_eq!(
            index.sections.len(),
            1,
            "=end must not appear in the section list"
        );
    }

    /// Streaming finalization preserves CRLF offsets and empty bodies.
    #[cfg(feature = "reader")]
    #[test]
    fn build_index_crlf_and_consecutive_sections() {
        let src = b"=first\r\n=second:id\r\nbody\r\n=end\r\n";
        let text = std::str::from_utf8(src).unwrap();
        let (index, found_end, _hints) = build_index(src, text);

        assert!(found_end);
        assert_eq!(index.sections.len(), 2);
        assert_eq!(index.body_at(&index.sections[0]), b"");
        assert_eq!(index.sections[1].id, Some("id"));
        assert_eq!(index.body_at(&index.sections[1]), b"body\r\n");
    }

    /// Section with a colon id: tag and id are parsed correctly.
    #[cfg(feature = "reader")]
    #[test]
    fn build_index_section_with_id() {
        let src = b"=proc:<0.42.0>\nState: Running\n";
        let text = std::str::from_utf8(src).unwrap();
        let (index, _found_end, _hints) = build_index(src, text);
        assert_eq!(index.sections.len(), 1);
        assert_eq!(index.sections[0].tag, "proc");
        assert_eq!(index.sections[0].id, Some("<0.42.0>"));
    }

    /// Secondary tag index agrees with the primary sections list.
    #[cfg(feature = "reader")]
    #[test]
    fn build_index_secondary_tag_index_consistent() {
        let src = b"=proc:<0.1.0>\nState: Running\n=proc:<0.2.0>\nState: Waiting\n=atoms\nfoo\n";
        let text = std::str::from_utf8(src).unwrap();
        let (index, _found_end, _hints) = build_index(src, text);

        let by_tag_proc = index.sections_by_tag("proc");
        let primary_proc: Vec<_> = index.sections.iter().filter(|s| s.tag == "proc").collect();
        assert_eq!(by_tag_proc.len(), primary_proc.len());
        for (bt, pr) in by_tag_proc.iter().zip(primary_proc.iter()) {
            assert_eq!(bt.body_offset, pr.body_offset);
        }
    }
}
