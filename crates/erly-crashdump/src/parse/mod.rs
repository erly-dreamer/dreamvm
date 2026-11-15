//! Per-section typed parsers for crash dump sections.

use std::str::FromStr;

use crate::types::{ParseWarning, WarningTag};

/// Parse a decimal numeric field, recording a [`ParseWarning`] and
/// returning the type's default (0) when the value does not parse.
///
/// This is the shared form of the per-field degradation pattern that
/// [`memory::parse_memory`] establishes inline: a malformed numeric
/// value within an otherwise-readable section body skips to a
/// documented sentinel (`0`) rather than silently swallowing the
/// degradation via `unwrap_or(0)`. Consumers observe the skipped field
/// through [`crate::CrashDump::parse_warnings`] and can tell "the value
/// was genuinely 0" from "the value was corrupt and we substituted 0".
///
/// `key` names the field for the warning detail; `line` is the line
/// number within the section body (0 = first line).
pub(crate) fn parse_num_or_warn<T>(
    val: &str,
    tag: WarningTag,
    line: u32,
    key: &str,
    warnings: &mut Vec<ParseWarning>,
) -> T
where
    T: FromStr + Default,
{
    parse_optional_num_or_warn(val, tag, line, key, warnings).unwrap_or_default()
}

/// Parse a numeric field, warning and leaving it absent when malformed.
pub(crate) fn parse_optional_num_or_warn<T: FromStr>(
    val: &str,
    tag: WarningTag,
    line: u32,
    key: &str,
    warnings: &mut Vec<ParseWarning>,
) -> Option<T> {
    match val.parse::<T>() {
        Ok(v) => Some(v),
        Err(_) => {
            warnings.push(ParseWarning {
                tag,
                line,
                detail: format!("value {val:?} is not a valid number for field {key:?}"),
            });
            None
        }
    }
}

pub mod allocator;
pub mod atoms;
pub mod binary;
pub mod distribution;
pub mod ets;
pub mod fun;
pub mod header;
pub mod loaded_modules;
pub mod memory;
pub mod persistent_terms;
pub mod pid_port;
pub mod ports;
pub mod proc_heap;
pub mod proc_stack;
pub mod processes;
pub mod scheduler;
pub mod term;
pub mod timer;
