//! Parsers for `=scheduler:N`, `=dirty_cpu_scheduler:N`,
//! `=dirty_io_scheduler:N`, `=dirty_cpu_run_queue`, and
//! `=dirty_io_run_queue` sections.

use erly_symbols::Atom;

use super::parse_optional_num_or_warn;
use super::pid_port::parse_pid;
use crate::index::SectionRef;
use crate::types::{
    DirtyRunQueue, DirtySchedulerInfo, DirtySchedulerType, ParseWarning, SchedulerInfo, WarningTag,
};

/// The current-process block OTP prints at the end of every scheduler section
/// (`erl_process.c` `print_current_process_info`), identical for regular,
/// dirty CPU and dirty I/O schedulers.
#[derive(Default)]
struct CurrentProcessBlock {
    pid: Option<erly_symbols::Pid>,
    state: Option<String>,
    program_counter: Option<String>,
    internal_state: Option<String>,
    stack_trace: Vec<String>,
    in_stack_trace: bool,
}

impl CurrentProcessBlock {
    /// Consume `line` when it belongs to the block; `false` leaves it to the
    /// caller's own keys.
    ///
    /// The block is last in the section, so every non-empty line after the
    /// trace header is a trace line.
    fn accept(&mut self, line: &str, local_node: &Atom) -> bool {
        if self.in_stack_trace {
            if !line.trim().is_empty() {
                self.stack_trace.push(line.trim_end().to_string());
            }
            return true;
        }
        if line == "Current Process Limited Stack Trace:" {
            self.in_stack_trace = true;
            return true;
        }
        let Some(colon_pos) = line.find(": ") else {
            return false;
        };
        let val = line[colon_pos + 2..].trim_end();
        match &line[..colon_pos] {
            "Current Process" => {
                self.pid = if val.is_empty() {
                    None
                } else {
                    parse_pid(val, local_node)
                };
            }
            "Current Process State" => self.state = nonempty_owned(val),
            "Current Process Internal State" => self.internal_state = nonempty_owned(val),
            "Current Process Program counter" => self.program_counter = nonempty_owned(val),
            _ => return false,
        }
        true
    }
}

/// Parse all `=scheduler:N` sections in source order.
///
/// Sections that lack a numeric id are skipped. A malformed body never
/// drops the scheduler: a run-queue length line that is missing, or
/// whose value does not parse, leaves that field absent; a malformed
/// value records a [`ParseWarning`].
pub fn parse_schedulers(
    sections: &[SectionRef<'_>],
    source: &[u8],
    local_node: &Atom,
    warnings: &mut Vec<ParseWarning>,
) -> Vec<SchedulerInfo> {
    let mut result = Vec::new();
    for section in sections.iter().filter(|s| s.tag == "scheduler") {
        if let Some(info) = parse_scheduler_section(section, source, local_node, warnings) {
            result.push(info);
        }
    }
    result
}

fn parse_scheduler_section(
    section: &SectionRef<'_>,
    source: &[u8],
    local_node: &Atom,
    warnings: &mut Vec<ParseWarning>,
) -> Option<SchedulerInfo> {
    let id_str = section.id?;
    let scheduler_id: u32 = id_str.trim().parse().ok()?;

    let body_bytes = &source[section.body_offset..section.body_offset + section.body_len];
    let body = std::str::from_utf8(body_bytes).unwrap_or("");

    let mut sleep_info_flags = String::new();
    let mut sleep_info_aux_work = String::new();
    let mut current_port: Option<String> = None;
    let mut run_queue_max_length: Option<u32> = None;
    let mut run_queue_high_length: Option<u32> = None;
    let mut run_queue_normal_length: Option<u32> = None;
    let mut run_queue_low_length: Option<u32> = None;
    let mut run_queue_port_length: Option<u32> = None;
    let mut run_queue_flags = String::new();
    let mut current = CurrentProcessBlock::default();

    for (line_idx, line) in body.lines().enumerate() {
        let line_idx = line_idx as u32;
        let line = line.trim_end_matches('\r');
        if line.starts_with('=') {
            break;
        }
        if current.accept(line, local_node) {
            continue;
        }
        let Some(colon_pos) = line.find(": ") else {
            continue;
        };
        let key = &line[..colon_pos];
        let val = line[colon_pos + 2..].trim_end();

        match key {
            "Scheduler Sleep Info Flags" => sleep_info_flags = val.to_string(),
            "Scheduler Sleep Info Aux Work" => sleep_info_aux_work = val.to_string(),
            "Current Port" => current_port = nonempty_owned(val),
            "Run Queue Max Length" => {
                run_queue_max_length =
                    parse_optional_num_or_warn(val, WarningTag::Scheduler, line_idx, key, warnings);
            }
            "Run Queue High Length" => {
                run_queue_high_length =
                    parse_optional_num_or_warn(val, WarningTag::Scheduler, line_idx, key, warnings);
            }
            "Run Queue Normal Length" => {
                run_queue_normal_length =
                    parse_optional_num_or_warn(val, WarningTag::Scheduler, line_idx, key, warnings);
            }
            "Run Queue Low Length" => {
                run_queue_low_length =
                    parse_optional_num_or_warn(val, WarningTag::Scheduler, line_idx, key, warnings);
            }
            "Run Queue Port Length" => {
                run_queue_port_length =
                    parse_optional_num_or_warn(val, WarningTag::Scheduler, line_idx, key, warnings);
            }
            "Run Queue Flags" => run_queue_flags = val.to_string(),
            _ => {}
        }
    }

    Some(SchedulerInfo {
        scheduler_id,
        sleep_info_flags,
        sleep_info_aux_work,
        current_port,
        run_queue_max_length,
        run_queue_high_length,
        run_queue_normal_length,
        run_queue_low_length,
        run_queue_port_length,
        run_queue_flags,
        current_process: current.pid,
        current_process_state: current.state,
        current_process_program_counter: current.program_counter,
        current_process_internal_state: current.internal_state,
        current_process_stack_trace: current.stack_trace,
    })
}

/// Parse all `=dirty_cpu_scheduler:N` and `=dirty_io_scheduler:N` sections.
pub fn parse_dirty_schedulers(
    sections: &[SectionRef<'_>],
    source: &[u8],
    local_node: &Atom,
) -> Vec<DirtySchedulerInfo> {
    let mut result = Vec::new();
    for section in sections {
        let sched_type = match section.tag {
            "dirty_cpu_scheduler" => DirtySchedulerType::DirtyCpu,
            "dirty_io_scheduler" => DirtySchedulerType::DirtyIo,
            _ => continue,
        };
        if let Some(info) = parse_dirty_scheduler_section(section, source, local_node, sched_type) {
            result.push(info);
        }
    }
    result
}

fn parse_dirty_scheduler_section(
    section: &SectionRef<'_>,
    source: &[u8],
    local_node: &Atom,
    scheduler_type: DirtySchedulerType,
) -> Option<DirtySchedulerInfo> {
    let id_str = section.id?;
    let scheduler_id: u32 = id_str.trim().parse().ok()?;

    let body_bytes = &source[section.body_offset..section.body_offset + section.body_len];
    let body = std::str::from_utf8(body_bytes).unwrap_or("");

    let mut sleep_info_flags = String::new();
    let mut sleep_info_aux_work = String::new();
    let mut current = CurrentProcessBlock::default();

    for line in body.lines() {
        let line = line.trim_end_matches('\r');
        if line.starts_with('=') {
            break;
        }
        if current.accept(line, local_node) {
            continue;
        }
        let Some(colon_pos) = line.find(": ") else {
            continue;
        };
        let key = &line[..colon_pos];
        let val = line[colon_pos + 2..].trim_end();

        match key {
            "Scheduler Sleep Info Flags" => sleep_info_flags = val.to_string(),
            "Scheduler Sleep Info Aux Work" => sleep_info_aux_work = val.to_string(),
            _ => {}
        }
    }

    Some(DirtySchedulerInfo {
        scheduler_id,
        scheduler_type,
        sleep_info_flags,
        sleep_info_aux_work,
        current_process: current.pid,
        current_process_internal_state: current.internal_state,
        current_process_stack_trace: current.stack_trace,
    })
}

/// Parse `=dirty_cpu_run_queue` and `=dirty_io_run_queue` sections.
///
/// Returns `(dirty_cpu, dirty_io)`. Each is `None` when its section
/// is absent.
pub fn parse_dirty_run_queues(
    sections: &[SectionRef<'_>],
    source: &[u8],
    warnings: &mut Vec<ParseWarning>,
) -> (Option<DirtyRunQueue>, Option<DirtyRunQueue>) {
    let mut dirty_cpu: Option<DirtyRunQueue> = None;
    let mut dirty_io: Option<DirtyRunQueue> = None;

    for section in sections {
        let queue_type = match section.tag {
            "dirty_cpu_run_queue" => DirtySchedulerType::DirtyCpu,
            "dirty_io_run_queue" => DirtySchedulerType::DirtyIo,
            _ => continue,
        };

        let body_bytes = &source[section.body_offset..section.body_offset + section.body_len];
        let body = std::str::from_utf8(body_bytes).unwrap_or("");

        let rq = parse_run_queue_body(body, queue_type, warnings);
        match queue_type {
            DirtySchedulerType::DirtyCpu => dirty_cpu = Some(rq),
            DirtySchedulerType::DirtyIo => dirty_io = Some(rq),
        }
    }

    (dirty_cpu, dirty_io)
}

fn parse_run_queue_body(
    body: &str,
    queue_type: DirtySchedulerType,
    warnings: &mut Vec<ParseWarning>,
) -> DirtyRunQueue {
    let mut run_queue_max_length: Option<u32> = None;
    let mut run_queue_high_length: Option<u32> = None;
    let mut run_queue_normal_length: Option<u32> = None;
    let mut run_queue_low_length: Option<u32> = None;
    let mut run_queue_port_length: Option<u32> = None;
    let mut run_queue_flags = String::new();

    for (line_idx, line) in body.lines().enumerate() {
        let line_idx = line_idx as u32;
        let line = line.trim_end_matches('\r');
        if line.starts_with('=') || line.is_empty() {
            break;
        }
        let Some(colon_pos) = line.find(": ") else {
            continue;
        };
        let key = &line[..colon_pos];
        let val = line[colon_pos + 2..].trim_end();

        match key {
            "Run Queue Max Length" => {
                run_queue_max_length =
                    parse_optional_num_or_warn(val, WarningTag::Scheduler, line_idx, key, warnings);
            }
            "Run Queue High Length" => {
                run_queue_high_length =
                    parse_optional_num_or_warn(val, WarningTag::Scheduler, line_idx, key, warnings);
            }
            "Run Queue Normal Length" => {
                run_queue_normal_length =
                    parse_optional_num_or_warn(val, WarningTag::Scheduler, line_idx, key, warnings);
            }
            "Run Queue Low Length" => {
                run_queue_low_length =
                    parse_optional_num_or_warn(val, WarningTag::Scheduler, line_idx, key, warnings);
            }
            "Run Queue Port Length" => {
                run_queue_port_length =
                    parse_optional_num_or_warn(val, WarningTag::Scheduler, line_idx, key, warnings);
            }
            "Run Queue Flags" => run_queue_flags = val.to_string(),
            _ => {}
        }
    }

    DirtyRunQueue {
        queue_type,
        run_queue_max_length,
        run_queue_high_length,
        run_queue_normal_length,
        run_queue_low_length,
        run_queue_port_length,
        run_queue_flags,
    }
}

fn nonempty_owned(s: &str) -> Option<String> {
    if s.is_empty() {
        None
    } else {
        Some(s.to_string())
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
    fn parse_scheduler_body_with_running_process() {
        let body = "Scheduler Sleep Info Flags: \n\
                    Scheduler Sleep Info Aux Work: DELAYED_AW_WAKEUP | DD_THR_PRGR\n\
                    Current Port: \n\
                    Run Queue Max Length: 0\n\
                    Run Queue High Length: 0\n\
                    Run Queue Normal Length: 1\n\
                    Run Queue Low Length: 0\n\
                    Run Queue Port Length: 0\n\
                    Run Queue Flags: NONEMPTY_NORMAL | OUT_OF_WORK\n\
                    Current Process: <0.10.0>\n\
                    Current Process State: Running\n\
                    Current Process Program counter: 0x00007fddbba8b998 (erts_internal:gc/1 + 32)\n";
        let section = SectionRef {
            tag: "scheduler",
            id: Some("1"),
            body_offset: 0,
            body_len: body.len(),
        };
        let mut warnings = Vec::new();
        let info = parse_scheduler_section(&section, body.as_bytes(), &local_node(), &mut warnings)
            .unwrap();
        assert_eq!(info.scheduler_id, 1);
        assert_eq!(info.run_queue_normal_length, Some(1));
        let pid = info.current_process.expect("current_process should parse");
        assert_eq!(pid.id(), 10);
        assert_eq!(info.current_process_state.as_deref(), Some("Running"));
        assert!(info.current_process_program_counter.is_some());
    }

    #[test]
    fn parse_dirty_run_queue_body() {
        let body = "Run Queue Max Length: 0\n\
                    Run Queue High Length: 0\n\
                    Run Queue Normal Length: 0\n\
                    Run Queue Low Length: 0\n\
                    Run Queue Port Length: 0\n\
                    Run Queue Flags: OUT_OF_WORK | HALFTIME_OUT_OF_WORK\n";
        let mut warnings = Vec::new();
        let rq = parse_run_queue_body(body, DirtySchedulerType::DirtyCpu, &mut warnings);
        assert_eq!(rq.queue_type, DirtySchedulerType::DirtyCpu);
        assert_eq!(rq.run_queue_flags, "OUT_OF_WORK | HALFTIME_OUT_OF_WORK");
        assert!(warnings.is_empty());
    }

    #[test]
    fn corrupt_run_queue_length_records_warning() {
        // A truncated/garbled numeric value on a run-queue length line
        // must surface as a ParseWarning (not silently become 0).
        let body = "Run Queue Max Length: 0\n\
                    Run Queue Normal Length: 12x\n\
                    Run Queue Flags: OUT_OF_WORK\n";
        let mut warnings = Vec::new();
        let rq = parse_run_queue_body(body, DirtySchedulerType::DirtyCpu, &mut warnings);
        // Documented: the unparseable value is absent, not a 0.
        assert_eq!(rq.run_queue_normal_length, None);
        assert_eq!(warnings.len(), 1);
        assert_eq!(warnings[0].tag, WarningTag::Scheduler);
    }

    #[test]
    fn scheduler_missing_queue_lines_are_absent_without_warning() {
        // A `=scheduler:1` section that omits every queue line but
        // `Run Queue Normal Length: 0`: the present zero is `Some(0)`
        // and the missing lines are `None`, with no ParseWarning.
        let body = "Scheduler Sleep Info Flags: \n\
                    Run Queue Normal Length: 0\n\
                    Run Queue Flags: OUT_OF_WORK\n";
        let section = SectionRef {
            tag: "scheduler",
            id: Some("1"),
            body_offset: 0,
            body_len: body.len(),
        };
        let mut warnings = Vec::new();
        let info = parse_scheduler_section(&section, body.as_bytes(), &local_node(), &mut warnings)
            .unwrap();
        assert_eq!(info.run_queue_normal_length, Some(0));
        assert_eq!(info.run_queue_max_length, None);
        assert_eq!(info.run_queue_high_length, None);
        assert_eq!(info.run_queue_low_length, None);
        assert_eq!(info.run_queue_port_length, None);
        assert!(warnings.is_empty(), "missing lines are not warned");
    }

    #[test]
    fn corrupt_dirty_run_queue_length_is_absent_with_warning() {
        // A `=dirty_cpu_run_queue` whose `Run Queue High Length:` text
        // is malformed: the field is `None` with one Scheduler warning.
        // The body also omits `Run Queue Normal Length:` entirely, so
        // absence of the line itself is `None` too.
        let body = "Run Queue High Length: bad\n\
                    Run Queue Flags: OUT_OF_WORK\n";
        let mut warnings = Vec::new();
        let rq = parse_run_queue_body(body, DirtySchedulerType::DirtyCpu, &mut warnings);
        assert_eq!(rq.run_queue_high_length, None);
        assert_eq!(rq.run_queue_normal_length, None);
        assert_eq!(warnings.len(), 1);
        assert_eq!(warnings[0].tag, WarningTag::Scheduler);
    }
}
