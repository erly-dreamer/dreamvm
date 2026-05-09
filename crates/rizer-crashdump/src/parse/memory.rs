//! Parser for the `=memory` section.

use crate::error::CrashDumpError;
use crate::types::MemoryInfo;

/// Parse memory key/value pairs from the `=memory` section body.
///
/// Each line is `key: value` where value is a decimal byte count.
/// Lines that do not parse as a u64 are surfaced as `SectionShape`.
pub fn parse_memory(body: &str) -> Result<MemoryInfo, CrashDumpError> {
    let mut info = MemoryInfo::default();

    for (lineno, line) in body.lines().enumerate() {
        if line.starts_with('=') || line.is_empty() {
            break;
        }
        let (key, val_str) = match line.split_once(": ") {
            Some(pair) => pair,
            None => continue,
        };
        let val: u64 = val_str
            .trim_end()
            .parse()
            .map_err(|_| CrashDumpError::SectionShape {
                tag: "memory",
                line: lineno as u32,
                detail: format!("value {:?} is not a valid u64 for key {:?}", val_str, key),
            })?;

        match key {
            "total" => info.total = Some(val),
            "processes" => info.processes = Some(val),
            "system" => info.system = Some(val),
            "atom" => info.atom = Some(val),
            "binary" => info.binary = Some(val),
            "code" => info.code = Some(val),
            "ets" => info.ets = Some(val),
            other => info.other.push((other.to_string(), val)),
        }
    }

    Ok(info)
}
