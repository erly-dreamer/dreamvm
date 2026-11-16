//! Parser for `=proc_stack:Pid` sections.
//!
//! Each section emits the process's stack frames, interleaved with
//! register dump lines (`y0:`, `y1:`, ...). Register lines are skipped;
//! frames are extracted with `address`, optional return-info prefix,
//! and optional `module:function/arity` MFA.

use erly_symbols::Atom;

use super::pid_port::parse_pid;
use crate::index::SectionRef;
use crate::types::{ProcessStack, StackFrame, StackRegister, StackRegisters};

/// Parse all `=proc_stack:Pid` sections in source order.
pub fn parse_proc_stacks(
    sections: &[SectionRef<'_>],
    source: &[u8],
    local_node: &Atom,
) -> Vec<ProcessStack> {
    let mut result = Vec::with_capacity(sections.len());
    for section in sections {
        debug_assert_eq!(section.tag, "proc_stack");
        let Some(pid_str) = section.id else {
            continue;
        };
        let Some(pid) = parse_pid(pid_str.trim(), local_node) else {
            continue;
        };

        let body_bytes = &source[section.body_offset..section.body_offset + section.body_len];
        let body = std::str::from_utf8(body_bytes).unwrap_or("");

        result.push(parse_stack_body(pid, body));
    }
    result
}

fn parse_stack_body(pid: erly_symbols::Pid, body: &str) -> ProcessStack {
    let mut frames: Vec<StackFrame> = Vec::new();

    walk_stack_body(body, |is_frame, address, info| {
        if !is_frame {
            return;
        }
        let (return_info, mfa) = parse_frame_info(info);
        frames.push(StackFrame {
            address: address.to_string(),
            return_info,
            mfa,
        });
    });

    ProcessStack { pid, frames }
}

pub(crate) fn parse_stack_registers(body: &str) -> StackRegisters {
    let mut registers = StackRegisters {
        top: Vec::new(),
        frames: Vec::new(),
    };
    walk_stack_body(body, |is_frame, name, value| {
        if is_frame {
            registers.frames.push(Vec::new());
        } else {
            let target = registers.frames.last_mut().unwrap_or(&mut registers.top);
            target.push(StackRegister {
                name: name.to_owned(),
                value: value.to_owned(),
            });
        }
    });
    registers
}

/// Apply the same line rules to frames and register projections.
fn walk_stack_body(body: &str, mut visit: impl FnMut(bool, &str, &str)) {
    for line in body.lines() {
        let line = line.trim_end_matches('\r');
        if line.starts_with('=') || line.is_empty() {
            break;
        }
        if let Some((name, value)) = line.split_once(':') {
            if is_register_line(line) {
                visit(false, name, value);
            } else if name.starts_with("0x") || name.starts_with("0X") {
                visit(true, name, value);
            }
        }
    }
}

/// Detect a register dump line (`y<N>:`).
///
/// Required structure: `y` followed by one or more digits, then `:`.
/// Anything else (including a bare `y:` with no index) is not a
/// register line.
fn is_register_line(line: &str) -> bool {
    let bytes = line.as_bytes();
    if bytes.is_empty() || bytes[0] != b'y' {
        return false;
    }
    let mut i = 1;
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        i += 1;
    }
    i > 1 && i < bytes.len() && bytes[i] == b':'
}

fn parse_frame_info(info: &str) -> (Option<String>, Option<String>) {
    let mfa = extract_mfa(info);
    let return_info = extract_return_info(info);
    (return_info, mfa)
}

/// Extract the parenthesised MFA portion of a frame line.
///
/// Returns `Some` only when the parenthesised content looks like an
/// MFA (contains `/` or `:`); sentinels like
/// `<terminate process normally>` return `None`.
fn extract_mfa(info: &str) -> Option<String> {
    let open = info.rfind('(')?;
    let close = info.rfind(')')?;
    if close <= open {
        return None;
    }
    let inner = &info[open + 1..close];
    if !inner.contains('/') && !inner.contains(':') {
        return None;
    }
    Some(inner.to_string())
}

/// Extract the prefix before the parenthesised MFA, e.g.
/// `"SReturn addr 0xF036CC40"`.
fn extract_return_info(info: &str) -> Option<String> {
    let paren_pos = info.find('(')?;
    let prefix = info[..paren_pos].trim_end();
    if prefix.is_empty() {
        return None;
    }
    Some(prefix.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::str::FromStr;

    fn local_node() -> Atom {
        Atom::from_str("nonode@nohost").unwrap()
    }

    #[test]
    fn frames_extracted_with_mfa() {
        let body = "y0:A8:infinity\n\
                    y1:H7FA9F8181978\n\
                    0x00007fa9f8181f08:SReturn addr 0xF036CC40 (erl_eval:receive_clauses/8 + 192)\n\
                    y0:H7FA9F9AC0C48\n\
                    0x00007fa9f8181f38:SReturn addr 0xF0202248 (<terminate process normally>)\n";
        let pid = parse_pid("<0.1441.0>", &local_node()).unwrap();
        let stack = parse_stack_body(pid, body);
        assert_eq!(stack.frames.len(), 2);
        assert_eq!(stack.frames[0].address, "0x00007fa9f8181f08");
        assert_eq!(
            stack.frames[0].mfa.as_deref(),
            Some("erl_eval:receive_clauses/8 + 192")
        );
        assert!(stack.frames[1].mfa.is_none()); // sentinel rejected
    }

    #[test]
    fn register_line_detection() {
        assert!(is_register_line("y0:A8:infinity"));
        assert!(is_register_line("y12:something"));
        assert!(!is_register_line("0x00007fa9f8181f08:SReturn addr"));
        assert!(!is_register_line("y:A8")); // bare `y:` rejected
    }
}
