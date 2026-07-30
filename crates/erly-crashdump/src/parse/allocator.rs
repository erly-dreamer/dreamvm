//! Parser for `=allocator:Name` sections.
//!
//! The emulator emits one section per allocator instance (e.g.
//! `sys_alloc`, `temp_alloc[0]`, `binary_alloc[3]`) with a `Key: Value`
//! body. Allocator internals vary across OTP versions, so this parser
//! preserves the lines as `(key, value)` pairs of strings rather than
//! imposing a typed schema that would skew across versions.

use crate::index::SectionRef;
use crate::types::AllocatorInfo;

/// Parse all `=allocator:Name` sections in source order.
pub fn parse_allocators(sections: &[SectionRef<'_>], source: &[u8]) -> Vec<AllocatorInfo> {
    let mut result = Vec::with_capacity(sections.len());
    for section in sections {
        debug_assert_eq!(section.tag, "allocator");
        let Some(name) = section.id else {
            continue;
        };
        let name = name.trim_end();
        if name.is_empty() {
            continue;
        }

        let body_bytes = &source[section.body_offset..section.body_offset + section.body_len];
        let body = std::str::from_utf8(body_bytes).unwrap_or("");

        result.push(parse_allocator_body(name, body));
    }
    result
}

fn parse_allocator_body(name: &str, body: &str) -> AllocatorInfo {
    let mut options: Vec<(String, String)> = Vec::new();
    let mut versions: Option<String> = None;
    let mut stats: Vec<(String, String)> = Vec::new();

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

        if let Some(opt_key) = key.strip_prefix("option ") {
            options.push((opt_key.to_string(), val.to_string()));
        } else if key == "versions" {
            versions = Some(val.to_string());
        } else {
            stats.push((key.to_string(), val.to_string()));
        }
    }

    AllocatorInfo {
        name: name.to_string(),
        options,
        versions,
        stats,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_sys_alloc_options_only() {
        let body = "option e: true\n\
                    option m: libc\n\
                    option tt: 131072\n\
                    option tp: 0\n";
        let info = parse_allocator_body("sys_alloc", body);
        assert_eq!(info.name, "sys_alloc");
        assert_eq!(info.options.len(), 4);
        assert_eq!(info.options[0], ("e".to_string(), "true".to_string()));
        assert!(info.versions.is_none());
        assert!(info.stats.is_empty());
    }

    #[test]
    fn parse_temp_alloc_with_versions_and_stats() {
        let body = "versions: 2.1 3.0\n\
                    option e: true\n\
                    option t: 33\n\
                    mbcs blocks[sys_alloc] count: 0 0 0\n\
                    mbcs carriers: 1 1 1\n\
                    temp_alloc calls: 1122\n";
        let info = parse_allocator_body("temp_alloc[0]", body);
        assert_eq!(info.name, "temp_alloc[0]");
        assert_eq!(info.options.len(), 2);
        assert_eq!(info.versions.as_deref(), Some("2.1 3.0"));
        assert_eq!(info.stats.len(), 3);
    }
}
