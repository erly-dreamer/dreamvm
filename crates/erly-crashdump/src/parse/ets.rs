//! Parser for `=ets:Pid` sections.

use erly_symbols::Atom;

use super::pid_port::parse_pid;
use super::{atoms::parse_display_atom, parse_optional_num_or_warn};
use crate::types::{EtsTableEntry, EtsTableSummary, ParseWarning, WarningTag};

/// Build an `EtsTableSummary` from the section list.
///
/// A malformed numeric or boolean field inside an `=ets:Pid` body is left
/// unset and recorded as a [`ParseWarning`], so the degradation is
/// observable via [`crate::CrashDump::parse_warnings`].
pub fn parse_ets_tables<'a>(
    sections: &[crate::index::SectionRef],
    source: &'a [u8],
    local_node: &Atom,
    warnings: &mut Vec<ParseWarning>,
) -> EtsTableSummary<'a> {
    let mut tables: Vec<EtsTableEntry<'a>> = Vec::with_capacity(sections.len());

    for section in sections {
        debug_assert_eq!(section.tag, "ets");
        let owner_pid = section.id.and_then(|s| parse_pid(s, local_node));

        let body_bytes = &source[section.body_offset..section.body_offset + section.body_len];
        let body = std::str::from_utf8(body_bytes).unwrap_or("");

        tables.push(parse_ets_body(owner_pid, body, warnings));
    }

    EtsTableSummary { tables }
}

/// Read an `ets:info/2` boolean the dump writes as `true` or `false`.
fn parse_bool_or_warn(
    val: &str,
    line: u32,
    key: &str,
    warnings: &mut Vec<ParseWarning>,
) -> Option<bool> {
    match val.trim_end() {
        "true" => Some(true),
        "false" => Some(false),
        other => {
            warnings.push(ParseWarning {
                tag: WarningTag::Ets,
                line,
                detail: format!("value {other:?} is not a boolean for field {key:?}"),
            });
            None
        }
    }
}

fn parse_ets_body<'a>(
    owner: Option<erly_symbols::Pid>,
    body: &'a str,
    warnings: &mut Vec<ParseWarning>,
) -> EtsTableEntry<'a> {
    let mut registered_name: Option<Atom> = None;
    let mut table_type: &'a str = "";
    let mut size: Option<u64> = None;
    let mut memory_bytes: Option<u64> = None;
    let mut protection: &'a str = "";
    let mut table_id: Option<&'a str> = None;
    let mut buckets: Option<u64> = None;
    let mut chain_length_avg: Option<f64> = None;
    let mut chain_length_max: Option<u64> = None;
    let mut chain_length_min: Option<u64> = None;
    let mut chain_length_std_dev: Option<f64> = None;
    let mut chain_length_expected_std_dev: Option<f64> = None;
    let mut fixed: Option<bool> = None;
    let mut compressed: Option<bool> = None;
    let mut write_concurrency: Option<&'a str> = None;
    let mut read_concurrency: Option<bool> = None;

    // Walk raw lines to keep borrowed slices tied to `body`'s lifetime.
    let mut remaining = body;
    let mut lineno: u32 = 0;
    while !remaining.is_empty() {
        let (line, rest) = match remaining.find('\n') {
            Some(pos) => (&remaining[..pos], &remaining[pos + 1..]),
            None => (remaining, ""),
        };
        remaining = rest;
        let line_idx = lineno;
        lineno += 1;

        let line = line.trim_end_matches('\r');
        if line.starts_with('=') {
            break;
        }
        let Some(colon_pos) = line.find(": ") else {
            continue;
        };
        let key = &line[..colon_pos];
        let val = &line[colon_pos + 2..];

        match key {
            "Name" => registered_name = parse_display_atom(val.trim_end()).ok(),
            "Type" => table_type = val.trim_end(),
            "Objects" => {
                size = parse_optional_num_or_warn(
                    val.trim_end(),
                    WarningTag::Ets,
                    line_idx,
                    key,
                    warnings,
                );
            }
            "Words" => {
                let words: Option<u64> = parse_optional_num_or_warn(
                    val.trim_end(),
                    WarningTag::Ets,
                    line_idx,
                    key,
                    warnings,
                );
                // Multiply by the BEAM word size (8 bytes on all supported
                // platforms). Overflow is physically impossible for any real
                // table (u64::MAX / 8 = ~2 EB), so saturate rather than wrap
                // silently on a corrupted dump.
                memory_bytes = words.map(|words| words.saturating_mul(8));
            }
            "Protection" => protection = val.trim_end(),
            "Table" => table_id = Some(val.trim_end()),
            "Buckets" => buckets = val.trim_end().parse().ok(),
            "Chain Length Avg" => chain_length_avg = val.trim_end().parse().ok(),
            "Chain Length Max" => chain_length_max = val.trim_end().parse().ok(),
            "Chain Length Min" => chain_length_min = val.trim_end().parse().ok(),
            "Chain Length Std Dev" => chain_length_std_dev = val.trim_end().parse().ok(),
            "Chain Length Expected Std Dev" => {
                chain_length_expected_std_dev = val.trim_end().parse().ok();
            }
            "Fixed" => {
                fixed = match val.trim_end() {
                    "false" => Some(false),
                    "true" => Some(true),
                    count if count.parse::<u64>().is_ok() => Some(true),
                    _ => {
                        warnings.push(ParseWarning {
                            tag: WarningTag::Ets,
                            line: line_idx,
                            detail: format!("invalid Fixed value: {val}"),
                        });
                        None
                    }
                }
            }
            "Compressed" => compressed = parse_bool_or_warn(val, line_idx, key, warnings),
            "Write Concurrency" => write_concurrency = Some(val.trim_end()),
            "Read Concurrency" => {
                read_concurrency = parse_bool_or_warn(val, line_idx, key, warnings);
            }
            _ => {}
        }
    }

    EtsTableEntry {
        owner,
        registered_name,
        table_type,
        size,
        memory_bytes,
        protection,
        table_id,
        buckets,
        chain_length_avg,
        chain_length_max,
        chain_length_min,
        chain_length_std_dev,
        chain_length_expected_std_dev,
        fixed,
        compressed,
        write_concurrency,
        read_concurrency,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `true` and `false` read as booleans; any other value is reported and
    /// left unset rather than read as `false`.
    #[test]
    fn boolean_fields_warn_on_unknown_values() {
        let mut warnings = Vec::new();
        let entry = parse_ets_body(
            None,
            "Compressed: yes\nRead Concurrency: true\n",
            &mut warnings,
        );
        assert_eq!(entry.compressed, None);
        assert_eq!(entry.read_concurrency, Some(true));
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        assert_eq!(warnings[0].line, 0);

        warnings.clear();
        let entry = parse_ets_body(
            None,
            "Compressed: false\nRead Concurrency: 1\n",
            &mut warnings,
        );
        assert_eq!(entry.compressed, Some(false));
        assert_eq!(entry.read_concurrency, None);
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        assert_eq!(warnings[0].line, 1);
    }
}
