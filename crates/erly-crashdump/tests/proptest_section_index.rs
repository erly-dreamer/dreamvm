//! Property tests for the section index.
//!
//! Tests that the section index invariants hold for any input:
//! - Total function: `from_bytes` never panics on any byte sequence.
//! - Every section's body range is within the source.
//! - `iter_sections(tag)` returns the same entries as filtering the full index.
//! - Body offsets are non-overlapping.
//! - Every `=tag` line in the source (except `=end`) is indexed.

use erly_crashdump::from_bytes;
use proptest::prelude::*;

proptest! {
    /// `from_bytes` is total: it never panics on any byte sequence,
    /// regardless of content. It may return Ok or Err, but must not panic.
    ///
    /// Clipped to 64 KB to keep test time bounded (the invariant holds at
    /// any size but proptest's shrinking becomes slow on large inputs).
    #[test]
    fn from_bytes_never_panics(data in prop::collection::vec(any::<u8>(), 0..=65536)) {
        let _result = from_bytes(&data);
    }

    /// Section body ranges must be within the source.
    #[test]
    fn section_body_offsets_within_source(data in prop::collection::vec(any::<u8>(), 0..=65536)) {
        if let Ok(cd) = from_bytes(&data) {
            let source_len = cd.sections.source.len();
            for section in &cd.sections.sections {
                prop_assert!(
                    section.body_offset + section.body_len <= source_len,
                    "section {:?} body_offset {} + body_len {} > source_len {}",
                    section.tag,
                    section.body_offset,
                    section.body_len,
                    source_len
                );
            }
        }
    }

    /// Section bodies must not overlap: for any two sections ordered by
    /// body_offset, the earlier section's body must end no later than the
    /// next section's body starts.
    #[test]
    fn section_bodies_non_overlapping(data in prop::collection::vec(any::<u8>(), 0..=65536)) {
        if let Ok(cd) = from_bytes(&data) {
            let mut ordered: Vec<_> = cd.sections.sections.iter().collect();
            ordered.sort_by_key(|s| s.body_offset);
            for pair in ordered.windows(2) {
                let a = pair[0];
                let b = pair[1];
                prop_assert!(
                    a.body_offset + a.body_len <= b.body_offset,
                    "sections {:?} and {:?} have overlapping bodies: \
                     [{}, {}) vs [{}, {})",
                    a.tag, b.tag,
                    a.body_offset, a.body_offset + a.body_len,
                    b.body_offset, b.body_offset + b.body_len,
                );
            }
        }
    }

    /// Every `=tag` line in the source (at column 0) must appear in the
    /// section index, except for `=end` which is the termination sentinel.
    ///
    /// This verifies the indexer does not silently drop any section.
    #[test]
    fn every_tag_line_indexed(data in prop::collection::vec(any::<u8>(), 0..=65536)) {
        if let Ok(text) = std::str::from_utf8(&data)
            && let Ok(cd) = from_bytes(&data)
        {
            let tag_line_count = text
                .lines()
                .filter(|line| line.starts_with('=') && !line.starts_with("=end"))
                .count();
            prop_assert_eq!(
                cd.sections.sections.len(),
                tag_line_count,
                "tag line count ({}) != sections.len() ({})",
                tag_line_count,
                cd.sections.sections.len()
            );
        }
    }

    /// `iter_sections(tag)` returns exactly the same sections as filtering
    /// `sections.sections` by tag.
    #[test]
    fn iter_sections_matches_manual_filter(data in prop::collection::vec(any::<u8>(), 0..=65536)) {
        if let Ok(cd) = from_bytes(&data) {
            // Collect all unique tags.
            let tags: std::collections::HashSet<&str> = cd
                .sections
                .sections
                .iter()
                .map(|s| s.tag)
                .collect();

            for tag in &tags {
                let via_iter: Vec<_> = cd.sections.iter_sections(tag).collect();
                let via_filter: Vec<_> = cd
                    .sections
                    .sections
                    .iter()
                    .filter(|s| s.tag == *tag)
                    .collect();
                prop_assert_eq!(
                    via_iter.len(),
                    via_filter.len(),
                    "iter_sections({:?}) count mismatch",
                    tag
                );
                for (a, b) in via_iter.iter().zip(via_filter.iter()) {
                    prop_assert_eq!(
                        a.body_offset, b.body_offset,
                        "iter_sections({:?}) body_offset mismatch",
                        tag
                    );
                    prop_assert_eq!(
                        a.body_len, b.body_len,
                        "iter_sections({:?}) body_len mismatch",
                        tag
                    );
                }
            }
        }
    }
}

proptest! {
    /// For valid crash dump fragments, section bodies contain the expected data.
    #[test]
    fn body_at_returns_subslice_of_source(
        middle in "[a-zA-Z0-9 :.\n]{0,200}"
    ) {
        // Construct a minimal valid dump with an injected body.
        let dump = format!(
            "=erl_crash_dump:0.5\n\
             Mon Jan  1 00:00:00 2025\n\
             Slogan: test\n\
             System version: Erlang/OTP 28\n\
             Atoms: 1\n\
             Calling Thread: scheduler:1\n\
             =no_distribution\n\
             =memory\n\
             {middle}\
             =atoms\n\
             nonode@nohost\n\
             =end\n"
        );
        let bytes = dump.as_bytes();
        if let Ok(cd) = from_bytes(bytes) {
            for section in &cd.sections.sections {
                let body = cd.sections.body_at(section);
                // The body must be a sub-slice of the source.
                let source_start = cd.sections.source.as_ptr() as usize;
                let source_end = source_start + cd.sections.source.len();
                let body_start = body.as_ptr() as usize;
                let body_end = body_start + body.len();
                prop_assert!(
                    body_start >= source_start && body_end <= source_end,
                    "body of section {:?} is not within source",
                    section.tag
                );
            }
            // =end must not appear in the section list.
            prop_assert!(
                cd.sections.sections.iter().all(|s| s.tag != "end"),
                "=end sentinel must not appear in section list"
            );
        }
    }
}

proptest! {
    /// AtomHints must have no false negatives: if an atom appears in a
    /// term-decoded section's body, `sections_containing_atom(name)`
    /// must return that section. False positives are acceptable per the
    /// bloom-filter design; a regression in the hash function or scan
    /// logic would surface here as a missing hit.
    ///
    /// We construct a dump that injects a known atom name into each of the
    /// five term section tags (`proc_heap`, `proc_messages`,
    /// `proc_dictionary`, `persistent_terms`, `literals` per
    /// `index::TERM_SECTION_TAGS`) using the crash-dump's text format
    /// (`A<hex_len>:<name>`), parse it, and assert every such section is
    /// returned by `sections_containing_atom`. Exercising all five tags
    /// (not just `proc_dictionary`) catches a `scan_section` regression on
    /// any one of them.
    #[test]
    fn atom_hints_no_false_negatives(
        atom_name in "[a-zA-Z][a-zA-Z0-9_]{0,30}",
        tag_idx in 0usize..5,
    ) {
        // proc_heap / proc_messages / proc_dictionary carry a `<pid>` id;
        // persistent_terms / literals are bare section headers.
        let (tag, header) = match tag_idx {
            0 => ("proc_heap", "=proc_heap:<0.42.0>".to_string()),
            1 => ("proc_messages", "=proc_messages:<0.42.0>".to_string()),
            2 => ("proc_dictionary", "=proc_dictionary:<0.42.0>".to_string()),
            3 => ("persistent_terms", "=persistent_terms".to_string()),
            _ => ("literals", "=literals".to_string()),
        };
        let dump = format!(
            "=erl_crash_dump:0.5\n\
             Mon Jan  1 00:00:00 2025\n\
             Slogan: test\n\
             System version: Erlang/OTP 28\n\
             Atoms: 1\n\
             Calling Thread: scheduler:1\n\
             =no_distribution\n\
             =memory\n\
             total: 100\n\
             =atoms\n\
             nonode@nohost\n\
             {header}\n\
             A{len:X}:{name}\n\
             =end\n",
            header = header,
            len = atom_name.len(),
            name = atom_name,
        );
        let bytes = dump.as_bytes();
        let cd = from_bytes(bytes).expect("constructed dump should parse");
        let candidates: Vec<_> = cd.sections_containing_atom(&atom_name).collect();
        // The injected section's body contains the atom token; the bloom
        // filter must include it.
        prop_assert!(
            candidates.iter().any(|s| s.tag == tag),
            "sections_containing_atom({:?}) missed the {} section that \
             contains it -- false negative regression",
            atom_name,
            tag,
        );
    }
}
