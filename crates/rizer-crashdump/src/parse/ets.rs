//! Parser for `=ets:Pid` sections.

use std::str::FromStr;

use rizer_symbols::Atom;

use super::pid_port::parse_pid;
use crate::error::CrashDumpError;
use crate::types::{EtsTableEntry, EtsTableSummary};

/// Build an `EtsTableSummary` from the section list.
pub fn parse_ets_tables<'a>(
    sections: &[crate::index::SectionRef],
    source: &'a [u8],
    local_node: &Atom,
) -> Result<EtsTableSummary<'a>, CrashDumpError> {
    let mut tables: Vec<EtsTableEntry<'a>> = Vec::new();

    for section in sections.iter().filter(|s| s.tag == "ets") {
        let owner_pid = section.id.as_deref().and_then(|s| parse_pid(s, local_node));

        let body_bytes = &source[section.body_offset..section.body_offset + section.body_len];
        let body = std::str::from_utf8(body_bytes).unwrap_or("");

        let entry = parse_ets_body(owner_pid, body, local_node)?;
        tables.push(entry);
    }

    Ok(EtsTableSummary { tables })
}

fn parse_ets_body<'a>(
    owner: Option<rizer_symbols::Pid>,
    body: &'a str,
    _local_node: &Atom,
) -> Result<EtsTableEntry<'a>, CrashDumpError> {
    let mut registered_name: Option<Atom> = None;
    let mut table_type: &'a str = "";
    let mut size: u64 = 0;
    let mut memory_bytes: u64 = 0;
    let mut protection: &'a str = "";

    // Walk raw lines to keep borrowed slices tied to `body`'s lifetime.
    let mut remaining = body;
    while !remaining.is_empty() {
        let (line, rest) = match remaining.find('\n') {
            Some(pos) => (&remaining[..pos], &remaining[pos + 1..]),
            None => (remaining, ""),
        };
        remaining = rest;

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
            "Name" => {
                registered_name = Atom::from_str(val.trim_end()).ok();
            }
            "Type" => {
                table_type = val.trim_end();
            }
            "Objects" => {
                size = val.trim_end().parse().unwrap_or(0);
            }
            "Words" => {
                let words: u64 = val.trim_end().parse().unwrap_or(0);
                memory_bytes = words * 8;
            }
            "Protection" => {
                protection = val.trim_end();
            }
            _ => {}
        }
    }

    Ok(EtsTableEntry {
        owner,
        registered_name,
        table_type,
        size,
        memory_bytes,
        protection,
    })
}
