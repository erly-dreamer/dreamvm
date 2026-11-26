//! Parser for `=fun` sections (anonymous-fun entries).

use super::atoms::parse_display_atom;
use crate::index::SectionRef;
use crate::types::FunEntry;

/// Parse all `=fun` sections in source order.
pub fn parse_funs(sections: &[SectionRef<'_>], source: &[u8]) -> Vec<FunEntry> {
    let mut result = Vec::new();
    for section in sections.iter().filter(|s| s.tag == "fun") {
        let body_bytes = &source[section.body_offset..section.body_offset + section.body_len];
        let body = std::str::from_utf8(body_bytes).unwrap_or("");
        result.push(parse_fun_body(body));
    }
    result
}

fn parse_fun_body(body: &str) -> FunEntry {
    let mut module: Option<erly_symbols::Atom> = None;
    let mut uniq: Option<u64> = None;
    let mut index: Option<u32> = None;
    let mut address: Option<String> = None;
    let mut native_address: Option<String> = None;
    let mut refc: Option<u64> = None;

    for line in body.lines() {
        let line = line.trim_end_matches('\r');
        if line.starts_with('=') || line.is_empty() {
            break;
        }
        let Some(colon_pos) = line.find(": ") else {
            continue;
        };
        let key = &line[..colon_pos];
        let val = line[colon_pos + 2..].trim_end();

        match key {
            "Module" => module = parse_display_atom(val).ok(),
            "Uniq" => uniq = val.parse().ok(),
            "Index" => index = val.parse().ok(),
            "Address" => address = Some(val.to_string()),
            "Native_address" => native_address = Some(val.to_string()),
            "Refc" => refc = val.parse().ok(),
            _ => {}
        }
    }

    FunEntry {
        module,
        uniq,
        index,
        address,
        native_address,
        refc,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_minimal_fun() {
        let body = "Module: erl_init\nUniq: 108620456\nIndex: 0\n\
                    Address: 0x00007f9936806d28\nRefc: 1\n";
        let entry = parse_fun_body(body);
        assert_eq!(entry.module.as_ref().map(|m| m.as_str()), Some("erl_init"));
        assert_eq!(entry.uniq, Some(108620456));
        assert_eq!(entry.index, Some(0));
        assert_eq!(entry.address.as_deref(), Some("0x00007f9936806d28"));
        assert!(entry.native_address.is_none());
        assert_eq!(entry.refc, Some(1));
    }

    #[test]
    fn parse_with_native_address() {
        let body = "Module: my_mod\nUniq: 42\nIndex: 3\n\
                    Address: 0x00007f9936806d28\n\
                    Native_address: 0x00007f99368070000\nRefc: 2\n";
        let entry = parse_fun_body(body);
        assert_eq!(entry.native_address.as_deref(), Some("0x00007f99368070000"));
        assert_eq!(entry.refc, Some(2));
    }

    #[test]
    fn parse_partial_fun() {
        let body = "Module: foo\n";
        let entry = parse_fun_body(body);
        assert_eq!(entry.module.as_ref().map(|m| m.as_str()), Some("foo"));
        assert!(entry.uniq.is_none());
    }
}
