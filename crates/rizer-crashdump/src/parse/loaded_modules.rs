//! Parser for `=loaded_modules` (totals) and `=mod:Name` sections.

use std::str::FromStr;

use rizer_symbols::Atom;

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

    if let Some(section) = sections.iter().find(|s| s.tag == "loaded_modules") {
        let body_bytes = &source[section.body_offset..section.body_offset + section.body_len];
        let body = std::str::from_utf8(body_bytes).unwrap_or("");
        for line in body.lines() {
            if line.starts_with('=') || line.is_empty() {
                break;
            }
            if let Some(val) = line.strip_prefix("Current code: ") {
                total_bytes = val.trim_end().parse().unwrap_or(0);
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

        for line in body.lines() {
            if line.starts_with('=') || line.is_empty() {
                break;
            }
            if let Some(val) = line.strip_prefix("Current size: ") {
                current_code_size = val.trim_end().parse().unwrap_or(0);
            } else if let Some(val) = line.strip_prefix("Old size: ") {
                let v: u64 = val.trim_end().parse().unwrap_or(0);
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
    }
}
