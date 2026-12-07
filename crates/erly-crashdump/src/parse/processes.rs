//! Parser for `=proc:Pid` sections.

use std::collections::HashMap;

use erly_symbols::{Atom, MonitorTarget};

use super::atoms::parse_display_atom;
use super::parse_optional_num_or_warn;
use super::pid_port::{parse_link_list, parse_mfa, parse_pid};
use crate::types::{
    ParseWarning, ProcessEntry, ProcessState, ProcessSummary, SavedCall, VHeapUnused, WarningTag,
};

/// Build a `ProcessSummary` from the section list.
///
/// A `=proc:Pid` section whose id is missing or not a valid pid is skipped
/// (and recorded as a [`ParseWarning`]). Per-field malformed values inside
/// the body leave optional counters absent, or fall back to the field's
/// documented default, rather than rejecting the section.
pub fn parse_processes<'a>(
    sections: &[crate::index::SectionRef],
    source: &'a [u8],
    local_node: &Atom,
    peers: &HashMap<u32, Atom>,
    warnings: &mut Vec<ParseWarning>,
) -> ProcessSummary<'a> {
    let mut processes: Vec<ProcessEntry<'a>> = Vec::with_capacity(sections.len());

    for section in sections {
        debug_assert_eq!(section.tag, "proc");
        let Some(pid_str) = section.id else {
            warnings.push(ParseWarning {
                tag: WarningTag::Process,
                line: 0,
                detail: "=proc section has no pid id".to_owned(),
            });
            continue;
        };

        let pid = match parse_pid(pid_str, local_node) {
            Some(p) => p,
            None => {
                warnings.push(ParseWarning {
                    tag: WarningTag::Process,
                    line: 0,
                    detail: format!("section id {:?} is not a valid pid", pid_str),
                });
                continue;
            }
        };

        let body_bytes = &source[section.body_offset..section.body_offset + section.body_len];
        let body = std::str::from_utf8(body_bytes).expect("sub-slice of validated source");

        processes.push(parse_proc_body(pid, body, local_node, peers, warnings));
    }

    ProcessSummary { processes }
}

fn parse_proc_body<'a>(
    pid: erly_symbols::Pid,
    body: &'a str,
    local_node: &Atom,
    peers: &HashMap<u32, Atom>,
    warnings: &mut Vec<ParseWarning>,
) -> ProcessEntry<'a> {
    let mut registered_name: Option<Atom> = None;
    let mut state = ProcessState::Other(String::new());
    let mut spawned_as: Option<crate::types::MfaArgs<'a>> = None;
    let mut last_scheduled_in_for: Option<crate::types::MfaArgs<'a>> = None;
    let mut current_call: Option<crate::types::MfaArgs<'a>> = None;
    let mut message_queue_length: Option<u32> = None;
    let mut heap_fragment_count: Option<u64> = None;
    let mut heap_fragment_data: Option<u64> = None;
    let mut last_calls: Vec<SavedCall<'a>> = Vec::new();
    let mut heap_total_words: Option<u64> = None;
    let mut old_heap_words: Option<u64> = None;
    let mut links: Vec<erly_symbols::Pid> = Vec::new();
    let mut monitors: Vec<MonitorTarget> = Vec::new();
    let mut reductions: Option<u64> = None;
    let mut memory_bytes: Option<u64> = None;
    let mut program_counter: Option<&'a str> = None;
    let mut spawned_by: Option<&'a str> = None;
    let mut internal_state: Option<&'a str> = None;
    let mut heap_unused: Option<u64> = None;
    let mut old_heap_unused: Option<u64> = None;
    let mut bin_vheap: Option<u64> = None;
    let mut old_bin_vheap: Option<u64> = None;
    let mut bin_vheap_unused: Option<VHeapUnused> = None;
    let mut old_bin_vheap_unused: Option<VHeapUnused> = None;
    let mut in_last_calls = false;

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
        if let Some(val) = line.strip_prefix("Last calls:") {
            in_last_calls = true;
            if !val.trim().is_empty() {
                last_calls.push(parse_saved_call(val.trim()));
            }
            continue;
        }
        if in_last_calls {
            let call = line.trim();
            if call.is_empty() {
                in_last_calls = false;
                continue;
            }
            let parsed = parse_saved_call(call);
            if !matches!(parsed, SavedCall::Other(_)) || !line.contains(": ") {
                last_calls.push(parsed);
                continue;
            }
        }
        let Some(colon_pos) = line.find(": ") else {
            continue;
        };
        in_last_calls = false;
        let key = &line[..colon_pos];
        let val = &line[colon_pos + 2..];

        match key {
            "Name" => registered_name = parse_display_atom(val.trim_end()).ok(),
            "State" => state = parse_process_state(val.trim_end()),
            "Spawned as" => spawned_as = parse_mfa(val.trim_end()),
            "Last scheduled in for" => last_scheduled_in_for = parse_mfa(val.trim_end()),
            "Current call" => current_call = parse_mfa(val.trim_end()),
            "Message queue length" => {
                message_queue_length = parse_optional_num_or_warn(
                    val.trim_end(),
                    WarningTag::Process,
                    line_idx,
                    "Message queue length",
                    warnings,
                );
            }
            "Number of heap fragments" => {
                heap_fragment_count = parse_optional_num_or_warn(
                    val.trim_end(),
                    WarningTag::Process,
                    line_idx,
                    "Number of heap fragments",
                    warnings,
                );
            }
            "Heap fragment data" => {
                heap_fragment_data = parse_optional_num_or_warn(
                    val.trim_end(),
                    WarningTag::Process,
                    line_idx,
                    "Heap fragment data",
                    warnings,
                );
            }
            "Stack+heap" => {
                heap_total_words = parse_optional_num_or_warn(
                    val.trim_end(),
                    WarningTag::Process,
                    line_idx,
                    "Stack+heap",
                    warnings,
                );
            }
            "OldHeap" => old_heap_words = val.trim_end().parse().ok(),
            "Reductions" => {
                reductions = parse_optional_num_or_warn(
                    val.trim_end(),
                    WarningTag::Process,
                    line_idx,
                    "Reductions",
                    warnings,
                );
            }
            "Link list" => {
                let (l, m) = parse_link_list(val, local_node, peers);
                links = l;
                monitors = m;
            }
            "Memory" => memory_bytes = val.trim_end().parse().ok(),
            "Program counter" => program_counter = Some(val.trim_end()),
            "Spawned by" => spawned_by = Some(val.trim_end()),
            "Internal State" => internal_state = Some(val.trim_end()),
            "Heap unused" => heap_unused = val.trim_end().parse().ok(),
            "OldHeap unused" => old_heap_unused = val.trim_end().parse().ok(),
            "BinVHeap" => bin_vheap = val.trim_end().parse().ok(),
            "OldBinVHeap" => old_bin_vheap = val.trim_end().parse().ok(),
            "BinVHeap unused" => bin_vheap_unused = parse_vheap_unused(val.trim_end()),
            "OldBinVHeap unused" => old_bin_vheap_unused = parse_vheap_unused(val.trim_end()),
            _ => {}
        }
    }

    ProcessEntry {
        pid,
        registered_name,
        state,
        spawned_as,
        last_scheduled_in_for,
        current_call,
        message_queue_length,
        heap_fragment_count,
        heap_fragment_data,
        last_calls,
        heap_total_words,
        old_heap_words,
        links,
        monitors,
        reductions,
        memory_bytes,
        program_counter,
        spawned_by,
        internal_state,
        heap_unused,
        old_heap_unused,
        bin_vheap,
        old_bin_vheap,
        bin_vheap_unused,
        old_bin_vheap_unused,
    }
}

fn parse_process_state(s: &str) -> ProcessState {
    // OTP emits "Garbing\n(limited info)" for Garbing in some versions;
    // strip at first newline.
    let s = s.split('\n').next().unwrap_or(s).trim();
    match s {
        "Running" => ProcessState::Running,
        "Scheduled" => ProcessState::Scheduled,
        "Waiting" => ProcessState::Waiting,
        "Suspended" => ProcessState::Suspended,
        "Garbing" => ProcessState::Garbing,
        "Exiting" => ProcessState::Exiting,
        "Non Existing" => ProcessState::NonExisting,
        "Undefined" => ProcessState::Undefined,
        other => ProcessState::Other(other.to_string()),
    }
}

fn parse_vheap_unused(s: &str) -> Option<VHeapUnused> {
    match s {
        "overflow" => Some(VHeapUnused::Overflow),
        other => other.parse().ok().map(VHeapUnused::Words),
    }
}

fn parse_saved_call(value: &str) -> SavedCall<'_> {
    match value {
        "send" => SavedCall::Send,
        "'receive'" | "receive" => SavedCall::Receive,
        "timeout" => SavedCall::Timeout,
        other => parse_mfa(other).map_or(SavedCall::Other(other), SavedCall::Mfa),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::str::FromStr;

    fn local_node() -> Atom {
        Atom::from_str("nonode@nohost").unwrap()
    }

    #[test]
    fn corrupt_heap_fragment_count_is_absent_not_zero() {
        // `Number of heap fragments: nope` is malformed: the counter
        // stays None (never a fabricated Some(0)) and one Process
        // warning records the degradation.
        let body = "State: Waiting\nNumber of heap fragments: nope\n";
        let pid = erly_symbols::Pid::new(local_node(), 0, 1, 0);
        let mut warnings = Vec::new();
        let entry = parse_proc_body(pid, body, &local_node(), &HashMap::new(), &mut warnings);
        assert_eq!(entry.heap_fragment_count, None);
        assert_eq!(entry.heap_fragment_data, None);
        assert_eq!(warnings.len(), 1);
        assert_eq!(warnings[0].tag, WarningTag::Process);
    }
}
