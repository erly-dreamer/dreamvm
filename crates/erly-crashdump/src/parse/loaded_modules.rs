//! Parser for `=loaded_modules` (totals) and `=mod:Name` sections.

use super::atoms::parse_display_atom;
use super::parse_num_or_warn;
use super::parse_optional_num_or_warn;
use crate::index::SectionIndex;
use crate::types::{LoadedModuleEntry, LoadedModulesSummary, ParseWarning, WarningTag};

/// Build a `LoadedModulesSummary` from the section list.
///
/// `=loaded_modules` holds the totals; `=mod:Name` sections hold
/// per-module sizes. A `=mod:Name` section whose id is not a valid
/// atom is skipped and recorded as a [`ParseWarning`].
pub fn parse_loaded_modules(
    sections: &SectionIndex<'_>,
    source: &[u8],
    warnings: &mut Vec<ParseWarning>,
) -> LoadedModulesSummary {
    let mut total_bytes: u64 = 0;
    let mut old_total_bytes: Option<u64> = None;

    if let Some(section) = sections.sections_by_tag("loaded_modules").first() {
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
                old_total_bytes = parse_optional_num_or_warn(
                    val.trim_end(),
                    WarningTag::LoadedModule,
                    line_idx as u32,
                    "Old code",
                    warnings,
                );
            }
        }
    }

    let mut modules: Vec<LoadedModuleEntry> = Vec::new();

    for section in sections.sections_by_tag("mod") {
        let Some(mod_name) = section.id else {
            continue;
        };
        let atom = match parse_display_atom(mod_name) {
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
                old_code_size = parse_optional_num_or_warn(
                    val.trim_end(),
                    WarningTag::LoadedModule,
                    line_idx as u32,
                    "Old size",
                    warnings,
                );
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::index::build_index;
    use erly_symbols::Atom;
    use std::str::FromStr;

    #[test]
    fn corrupt_old_code_and_old_size_are_absent_not_zero() {
        // `Old code: nope` on the `=loaded_modules` totals and
        // `Old size: nope` on a `=mod:foo` section each stay None with
        // one LoadedModule warning; the valid totals still parse.
        let src = b"=loaded_modules\nCurrent code: 100\nOld code: nope\n\
                    =mod:foo\nCurrent size: 50\nOld size: nope\n";
        let text = std::str::from_utf8(src).unwrap();
        let (index, _found_end, _hints) = build_index(src, text);
        let mut warnings = Vec::new();
        let summary = parse_loaded_modules(&index, src, &mut warnings);
        assert_eq!(summary.total_bytes, 100);
        assert_eq!(summary.old_total_bytes, None);
        assert_eq!(summary.modules.len(), 1);
        assert_eq!(summary.modules[0].module, Atom::from_str("foo").unwrap());
        assert_eq!(summary.modules[0].current_code_size, 50);
        assert_eq!(summary.modules[0].old_code_size, None);
        assert_eq!(warnings.len(), 2);
        for warning in &warnings {
            assert_eq!(warning.tag, WarningTag::LoadedModule);
        }
    }
}
