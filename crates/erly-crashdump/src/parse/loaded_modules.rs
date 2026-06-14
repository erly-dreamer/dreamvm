//! Parser for `=loaded_modules` (totals) and `=mod:Name` sections.

use std::str::FromStr;

use erly_symbols::Atom;

use super::parse_num_or_warn;
use crate::index::SectionRef;
use crate::types::{LoadedModuleEntry, LoadedModulesSummary, ParseWarning, WarningTag};

/// Build a `LoadedModulesSummary` from the section list.
///
/// `=loaded_modules` holds the totals; `=mod:Name` sections hold
/// per-module sizes. A `=mod:Name` section whose id is not a valid
/// atom is skipped and recorded as a [`ParseWarning`].
pub fn parse_loaded_modules(
    sections: &[SectionRef],
    source: &[u8],
    warnings: &mut Vec<ParseWarning>,
) -> LoadedModulesSummary {
    let mut total_bytes: u64 = 0;
    let mut old_total_bytes: Option<u64> = None;

    if let Some(section) = sections.iter().find(|s| s.tag == "loaded_modules") {
        let body_bytes = &source[section.body_offset..section.body_offset + section.body_len];
        let body = std::str::from_utf8(body_bytes).unwrap_or("");
        for (line_idx, line) in body.lines().enumerate() {
            if line.starts_with('=') || line.is_empty() {
                break;
            }
            if let Some(val) = line.strip_prefix("Current code: ") {
                total_bytes = parse_num_or_warn(
                    val.trim_end(),
                    WarningTag::LoadedModule,
                    line_idx as u32,
                    "Current code",
                    warnings,
                );
            } else if let Some(val) = line.strip_prefix("Old code: ") {
                old_total_bytes = Some(parse_num_or_warn(
                    val.trim_end(),
                    WarningTag::LoadedModule,
                    line_idx as u32,
                    "Old code",
                    warnings,
                ));
            }
        }
    }

    let mut modules: Vec<LoadedModuleEntry> = Vec::new();

    for section in sections.iter().filter(|s| s.tag == "mod") {
        let Some(mod_name) = section.id else {
            continue;
        };
        let atom = match Atom::from_str(mod_name) {
            Ok(a) => a,
            Err(e) => {
                warnings.push(ParseWarning {
                    tag: WarningTag::LoadedModule,
                    line: 0,
                    detail: format!("module name {:?} is not a valid atom: {e}", mod_name),
                });
                continue;
            }
        };

        let body_bytes = &source[section.body_offset..section.body_offset + section.body_len];
        let body = std::str::from_utf8(body_bytes).unwrap_or("");

        let mut current_code_size: u64 = 0;
        let mut old_code_size: Option<u64> = None;

        for (line_idx, line) in body.lines().enumerate() {
            if line.starts_with('=') || line.is_empty() {
                break;
            }
            if let Some(val) = line.strip_prefix("Current size: ") {
                current_code_size = parse_num_or_warn(
                    val.trim_end(),
                    WarningTag::LoadedModule,
                    line_idx as u32,
                    "Current size",
                    warnings,
                );
            } else if let Some(val) = line.strip_prefix("Old size: ") {
                let v: u64 = parse_num_or_warn(
                    val.trim_end(),
                    WarningTag::LoadedModule,
                    line_idx as u32,
                    "Old size",
                    warnings,
                );
                old_code_size = Some(v);
            }
        }

        modules.push(LoadedModuleEntry {
            module: atom,
            current_code_size,
            old_code_size,
        });
    }

    LoadedModulesSummary {
        modules,
        total_bytes,
        old_total_bytes,
    }
}
