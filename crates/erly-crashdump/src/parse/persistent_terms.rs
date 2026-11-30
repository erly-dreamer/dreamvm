//! Parser for the `=persistent_terms` section.
//!
//! Each line is one entry: `<key>|<value>` where each side is an inline
//! term. `HeapPointer` is the most common shape; consumers resolve via
//! the literal area or process heaps.

use super::{binary::BinaryEncoding, term::parse_inline_term_with};
use crate::index::SectionRef;
use crate::types::{ParseWarning, PersistentTermEntry, WarningTag};

/// Parse the `=persistent_terms` section.
///
/// Returns `(entries, warnings)`. `entries` is empty when no
/// `=persistent_terms` section is present; `warnings` records lines that
/// could not be parsed as `key | value` pairs.
pub fn parse_persistent_terms(
    sections: &[SectionRef<'_>],
    source: &[u8],
    encoding: BinaryEncoding,
) -> (Vec<PersistentTermEntry>, Vec<ParseWarning>) {
    let mut result = Vec::new();
    let mut warnings = Vec::new();
    for section in sections.iter().filter(|s| s.tag == "persistent_terms") {
        let body_bytes = &source[section.body_offset..section.body_offset + section.body_len];
        let body = std::str::from_utf8(body_bytes).unwrap_or("");

        for (line_idx, line) in body.lines().enumerate() {
            let line = line.trim_end_matches('\r');
            if line.starts_with('=') || line.is_empty() {
                break;
            }
            if let Some(entry) = parse_persistent_term_line(line, encoding) {
                result.push(entry);
            } else {
                warnings.push(ParseWarning {
                    tag: WarningTag::PersistentTerms,
                    line: line_idx as u32,
                    detail: format!("unparseable persistent_term entry: {line}"),
                });
            }
        }
    }
    (result, warnings)
}

fn parse_persistent_term_line(line: &str, encoding: BinaryEncoding) -> Option<PersistentTermEntry> {
    let (key, rest) = parse_inline_term_with(line, encoding)?;
    let rest = rest.strip_prefix('|')?;
    match parse_inline_term_with(rest, encoding)? {
        (value, "") => Some(PersistentTermEntry { key, value }),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::TermValue;

    #[test]
    fn parses_heap_pointer_pair() {
        let entry =
            parse_persistent_term_line("H7F993F698EA8|H7F993F698EC0", BinaryEncoding::Base64)
                .unwrap();
        assert_eq!(entry.key, TermValue::HeapPointer(0x7F993F698EA8));
        assert_eq!(entry.value, TermValue::HeapPointer(0x7F993F698EC0));
    }

    #[test]
    fn parses_atom_key() {
        let entry =
            parse_persistent_term_line("AC:logger_proxy|H7F993F6FC558", BinaryEncoding::Base64)
                .unwrap();
        assert_eq!(entry.key, TermValue::Atom("logger_proxy".to_string()));
        assert_eq!(entry.value, TermValue::HeapPointer(0x7F993F6FC558));
    }

    #[test]
    fn parses_integer_pair() {
        let entry = parse_persistent_term_line("I5|I10", BinaryEncoding::Base64).unwrap();
        assert_eq!(entry.key, TermValue::SmallInt(5));
        assert_eq!(entry.value, TermValue::SmallInt(10));
    }

    /// A value followed by anything else is a malformed row, not a pair.
    #[test]
    fn trailing_text_after_the_value_is_a_warning() {
        let source = b"I5|I10junk\nI6|I11\n";
        let section = SectionRef {
            tag: "persistent_terms",
            id: None,
            body_offset: 0,
            body_len: source.len(),
        };
        let (entries, warnings) =
            parse_persistent_terms(&[section], source, BinaryEncoding::Base64);
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].key, TermValue::SmallInt(6));
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        assert_eq!(warnings[0].line, 0);
    }
}
