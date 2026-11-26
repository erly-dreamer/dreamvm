use super::tokenize::{FILE_ENCODING_SCAN_LIMIT, declares_latin1, is_atom_start};

/// Check whether a byte slice starts like an Erlang term file.
///
/// The probe uses the same source encoding as [`super::parse_terms`], skips
/// whitespace and leading comments, and checks for a term starter. Empty and
/// comment-only files return false. Other text formats can share the same
/// starters, so use this after binary format probes and confirm with the parser.
pub fn probe(bytes: &[u8]) -> bool {
    if declares_latin1(bytes, Some(FILE_ENCODING_SCAN_LIMIT)) {
        return probe_chars(bytes.iter().copied().map(char::from));
    }
    std::str::from_utf8(bytes).is_ok_and(|text| probe_chars(text.chars()))
}

fn probe_chars(mut chars: impl Iterator<Item = char>) -> bool {
    while let Some(c) = chars.next() {
        match c {
            c if c.is_ascii_whitespace() => continue,
            '%' => {
                for next in chars.by_ref() {
                    if matches!(next, '\r' | '\n') {
                        break;
                    }
                }
            }
            c => {
                return is_atom_start(c)
                    || matches!(
                        c,
                        '{' | '[' | '"' | '\'' | '$' | '<' | '-' | '+' | '#' | '0'..='9'
                    );
            }
        }
    }
    false
}
