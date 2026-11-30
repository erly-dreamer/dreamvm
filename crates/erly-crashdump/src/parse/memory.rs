//! Parser for the `=memory` section.

use crate::types::{MemoryInfo, ParseWarning, WarningTag};

/// Parse memory key/value pairs from the `=memory` section body.
///
/// Each line is `key: value` where value is a decimal byte count.
/// Lines without the `: ` separator or whose value does not parse as a
/// u64 are skipped and recorded as a [`ParseWarning`]; the remaining keys
/// still populate. Crash
/// dumps in the wild routinely carry truncated tails on the value line
/// of the last-emitted key, and matching `crashdump_viewer`'s "show
/// what is readable" behaviour beats rejecting the whole dump.
pub fn parse_memory(body: &str, warnings: &mut Vec<ParseWarning>) -> MemoryInfo {
    let mut info = MemoryInfo::default();

    for (lineno, line) in body.lines().enumerate() {
        if line.starts_with('=') || line.is_empty() {
            break;
        }
        let Some((key, val_str)) = line.split_once(": ") else {
            warnings.push(ParseWarning {
                tag: WarningTag::Memory,
                line: lineno as u32,
                detail: format!("line {line:?} is not a \"key: value\" pair"),
            });
            continue;
        };
        let val: u64 = match val_str.trim_end().parse() {
            Ok(v) => v,
            Err(_) => {
                warnings.push(ParseWarning {
                    tag: WarningTag::Memory,
                    line: lineno as u32,
                    detail: format!("value {:?} is not a valid u64 for key {:?}", val_str, key),
                });
                continue;
            }
        };

        match key {
            "total" => info.total = Some(val),
            "processes" => info.processes = Some(val),
            "processes_used" => info.processes_used = Some(val),
            "system" => info.system = Some(val),
            "atom" => info.atom = Some(val),
            "atom_used" => info.atom_used = Some(val),
            "binary" => info.binary = Some(val),
            "code" => info.code = Some(val),
            "ets" => info.ets = Some(val),
            other => info.other.push((other.to_string(), val)),
        }
    }

    info
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A field cut before its separator is reported like a bad value.
    #[test]
    fn line_without_separator_is_a_warning() {
        let mut warnings = Vec::new();
        let info = parse_memory("total: 10\nprocesses\nsystem: 4\n", &mut warnings);
        assert_eq!(info.total, Some(10));
        assert_eq!(info.processes, None);
        assert_eq!(info.system, Some(4));
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        assert_eq!(warnings[0].line, 1);
    }
}
