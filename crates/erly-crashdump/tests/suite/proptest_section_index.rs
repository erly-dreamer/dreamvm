//! Property tests for the section index.
//!
//! Tests that the section index invariants hold:
//! - Total function: `from_bytes` never panics on any byte sequence.
//! - For generated dump-shaped text (valid header plus a mix of section
//!   tags and body lines, so the parser actually admits sections):
//!   every section's body range is within the source, bodies do not
//!   overlap, every `=tag` line is indexed, and the O(n) iterator agrees
//!   with the O(1) tag index.
//! - AtomHints have no false negatives for atoms injected into the
//!   term-decoded sections.

use erly_crashdump::from_bytes;
use proptest::prelude::*;

/// Generates the bytes of a crash dump whose header is valid and whose
/// remaining lines are drawn from a pool of section tags and body text.
/// Purely arbitrary bytes almost never form a parsable dump (the UTF-8
/// and header gates reject them), so the index invariants below are
/// quantified over this dump-shaped generator instead; totality over
/// arbitrary bytes is covered by `from_bytes_never_panics`.
fn generated_dump() -> impl Strategy<Value = Vec<u8>> {
    let line = prop::strategy::Union::new_weighted(vec![
        (3u32, Just("key: 1234".to_string())),
        (3u32, Just("not a section line".to_string())),
        (2u32, Just("=memory".to_string())),
        (2u32, Just("=atoms".to_string())),
        (2u32, Just("=proc:<0.42.0>".to_string())),
        (1u32, Just("=other:7".to_string())),
        (1u32, Just("=end".to_string())),
    ]);
    prop::collection::vec(line, 0..=300).prop_map(|lines| {
        let mut dump = String::from(
            "=erl_crash_dump:0.5\n\
             Wed Jan  1 00:00:00 2025\n\
             Slogan: prop\n\
             System version: Erlang/OTP 28\n\
             Atoms: 1\n\
             Calling Thread: scheduler:1\n",
        );
        for line in lines {
            dump.push_str(&line);
            dump.push('\n');
        }
        dump.into_bytes()
    })
}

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
    fn section_body_offsets_within_source(data in generated_dump()) {
        let cd = from_bytes(&data).expect("generated dump must parse");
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

    /// Section bodies must not overlap: for any two sections ordered by
    /// body_offset, the earlier section's body must end no later than the
    /// next section's body starts.
    #[test]
    fn section_bodies_non_overlapping(data in generated_dump()) {
        let cd = from_bytes(&data).expect("generated dump must parse");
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

    /// Every `=tag` line in the source (at column 0) must appear in the
    /// section index, except for `=end` which is the termination sentinel.
    ///
    /// This verifies the indexer does not silently drop any section.
    #[test]
    fn every_tag_line_indexed(data in generated_dump()) {
        let cd = from_bytes(&data).expect("generated dump must parse");
        let text = std::str::from_utf8(&data).expect("generated dump is UTF-8");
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

    /// `iter_sections(tag)` returns exactly the entries of the O(1)
    /// `sections_by_tag(tag)` index, in the same order: the linear scan
    /// and the secondary tag index must agree on every generated dump.
    #[test]
    fn iter_sections_matches_tag_index(data in generated_dump()) {
        let cd = from_bytes(&data).expect("generated dump must parse");
        let tags: std::collections::HashSet<&str> =
            cd.sections.sections.iter().map(|s| s.tag).collect();
        for tag in tags {
            let via_iter: Vec<_> = cd
                .sections
                .iter_sections(tag)
                .map(|s| (s.tag, s.id, s.body_offset, s.body_len))
                .collect();
            let via_index: Vec<_> = cd
                .sections
                .sections_by_tag(tag)
                .iter()
                .map(|s| (s.tag, s.id, s.body_offset, s.body_len))
                .collect();
            prop_assert_eq!(
                via_iter,
                via_index,
                "iter_sections({:?}) and sections_by_tag({:?}) disagree",
                tag,
                tag
            );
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
             Wed Jan  1 00:00:00 2025\n\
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
    /// Each case injects the generated atom name into all five term
    /// section tags (`proc_heap`, `proc_messages`, `proc_dictionary`,
    /// `persistent_terms`, `literals` per `index::TERM_SECTION_TAGS`)
    /// using the crash-dump's text format (`A<hex_len>:<name>`), parses
    /// the dump once, and asserts every such section is returned by
    /// `sections_containing_atom`. Exercising all five tags (not just
    /// `proc_dictionary`) catches a `scan_section` regression on any one
    /// of them. Generated names are ASCII identifiers.
    #[test]
    fn atom_hints_no_false_negatives(atom_name in "[a-zA-Z][a-zA-Z0-9_]{0,30}") {
        let term_sections = [
            ("proc_heap", "=proc_heap:<0.42.0>"),
            ("proc_messages", "=proc_messages:<0.42.0>"),
            ("proc_dictionary", "=proc_dictionary:<0.42.0>"),
            ("persistent_terms", "=persistent_terms"),
            ("literals", "=literals"),
        ];
        let mut sections = String::new();
        for (_, header) in term_sections {
            sections.push_str(header);
            sections.push('\n');
            sections.push_str(&format!("A{:X}:{}\n", atom_name.len(), atom_name));
        }
        let dump = format!(
            "=erl_crash_dump:0.5\n\
             Wed Jan  1 00:00:00 2025\n\
             Slogan: test\n\
             System version: Erlang/OTP 28\n\
             Atoms: 1\n\
             Calling Thread: scheduler:1\n\
             =no_distribution\n\
             =memory\n\
             total: 100\n\
             =atoms\n\
             nonode@nohost\n\
             {sections}\
             =end\n"
        );
        let bytes = dump.as_bytes();
        let cd = from_bytes(bytes).expect("constructed dump should parse");
        let candidates: Vec<_> = cd.sections_containing_atom(&atom_name).collect();
        // The injected sections' bodies contain the atom token; the bloom
        // filter must include every one of them.
        for (tag, _) in term_sections {
            prop_assert!(
                candidates.iter().any(|s| s.tag == tag),
                "sections_containing_atom({:?}) missed the {} section that \
                 contains it: false negative regression",
                atom_name,
                tag,
            );
        }
    }
}
