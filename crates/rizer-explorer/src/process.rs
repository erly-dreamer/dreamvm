//! `process` subcommand dispatch and renderers.
//!
//! Wraps `Session::{process_list, process_info, registered, whereis,
//! is_alive}`.

use std::io::Write;

use rizer_cluster::process::{
    Item, LastCalls, LinkTarget, MfaLocation, MonitorBy, MonitorTarget, ProcessInfo,
    ProcessInfoKeys, ProcessPriority, ProcessStatus, RegisteredEntry, StackFrame, StackFrameArity,
    WhereisTarget,
};
use rizer_symbols::{Pid, Port};

use crate::args::{
    ProcessInfoArgs, ProcessIsAlive, ProcessListArgs, ProcessRegisteredArgs, ProcessWhereis,
};
use crate::connect::with_session;
use crate::error::{CliError, EXIT_SUCCESS, session_error_to_cli};
use crate::parse::{parse_pid, str_to_atom};
use crate::render::{KeyValueTable, format_term};

// ---------------------------------------------------------------------------
// process list
// ---------------------------------------------------------------------------

/// Run `process list`.
pub fn run_list(args: &ProcessListArgs, stdout: &mut dyn Write, stderr: &mut dyn Write) -> u8 {
    with_session(
        &args.conn,
        stderr,
        |session, _peer_creation, rpc_timeout| {
            let pids = session
                .process_list(rpc_timeout)
                .map_err(session_error_to_cli)?;
            for pid in &pids {
                let node = pid.node().as_str();
                let id = pid.id();
                let serial = pid.serial();
                // OTP pid_to_list/1 emits <NodeIdTag.Id.Serial>; from the remote
                // node's frame these pids are local (NodeIdTag = 0). Creation
                // lives on the connection, not in the textual form.
                //
                // The `@node` suffix is unique to this verb: process list is a
                // flat dump with no surrounding context, so the node has to be
                // spelled out per-line. Other renderers (process info, app
                // tree, ets info owner/heir) drop the suffix because the
                // surrounding output already names the node.
                writeln!(stdout, "<0.{id}.{serial}>@{node}").ok();
            }
            Ok(EXIT_SUCCESS)
        },
    )
}

// ---------------------------------------------------------------------------
// process info
// ---------------------------------------------------------------------------

/// Run `process info`.
pub fn run_info(args: &ProcessInfoArgs, stdout: &mut dyn Write, stderr: &mut dyn Write) -> u8 {
    with_session(&args.conn, stderr, |session, peer_creation, rpc_timeout| {
        let node_atom = str_to_atom(&args.conn.node)?;
        let pid = parse_pid(&args.pid, node_atom, peer_creation)?;

        let keys = resolve_process_info_keys(args.keys.as_deref())?;
        let info = session
            .process_info(pid, keys, rpc_timeout)
            .map_err(session_error_to_cli)?;

        let Some(info) = info else {
            return Err(CliError::not_found(format!(
                "process {} not found (already exited?)",
                args.pid
            )));
        };

        render_process_info(&info, stdout);
        Ok(EXIT_SUCCESS)
    })
}

/// Resolve `--keys` into `ProcessInfoKeys`.
///
/// CLI keyword mapping:
/// - omitted: a small CLI-curated subset suitable for terminal display.
/// - `"all"`: every unit variant of `Item` (40 keys) -- the genuine
///   "give me everything" set, via [`ProcessInfoKeys::all`].
/// - `"default"`: the cluster-crate-curated 23-key default subset, via
///   [`ProcessInfoKeys::default_set`].
/// - otherwise: a comma-separated list of key names.
fn resolve_process_info_keys(keys_arg: Option<&str>) -> Result<ProcessInfoKeys, CliError> {
    match keys_arg {
        None => {
            // CLI-curated default subset (smaller than ProcessInfoKeys::DEFAULT
            // -- tuned for two-column terminal output).
            Ok(ProcessInfoKeys(vec![
                Item::Status,
                Item::CurrentFunction,
                Item::MessageQueueLen,
                Item::Memory,
                Item::Reductions,
                Item::RegisteredName,
                Item::GroupLeader,
                Item::TotalHeapSize,
                Item::Links,
            ]))
        }
        Some("all") => Ok(ProcessInfoKeys::all()),
        Some("default") => Ok(ProcessInfoKeys::default_set()),
        Some(s) => {
            let mut keys = Vec::new();
            for part in s.split(',') {
                let k = part.trim();
                let key = parse_process_info_key(k)?;
                keys.push(key);
            }
            Ok(ProcessInfoKeys(keys))
        }
    }
}

fn parse_process_info_key(s: &str) -> Result<Item, CliError> {
    match s {
        "current_function" => Ok(Item::CurrentFunction),
        "current_location" => Ok(Item::CurrentLocation),
        "current_stacktrace" => Ok(Item::CurrentStacktrace),
        "status" => Ok(Item::Status),
        "priority" => Ok(Item::Priority),
        "trap_exit" => Ok(Item::TrapExit),
        "message_queue_len" => Ok(Item::MessageQueueLen),
        "messages" => Ok(Item::Messages),
        "dictionary" => Ok(Item::Dictionary),
        "links" => Ok(Item::Links),
        "monitored_by" => Ok(Item::MonitoredBy),
        "monitors" => Ok(Item::Monitors),
        "registered_name" => Ok(Item::RegisteredName),
        "group_leader" => Ok(Item::GroupLeader),
        "total_heap_size" => Ok(Item::TotalHeapSize),
        "heap_size" => Ok(Item::HeapSize),
        "stack_size" => Ok(Item::StackSize),
        "memory" => Ok(Item::Memory),
        "garbage_collection" => Ok(Item::GarbageCollection),
        "reductions" => Ok(Item::Reductions),
        "last_calls" => Ok(Item::LastCalls),
        "trace" => Ok(Item::Trace),
        "error_handler" => Ok(Item::ErrorHandler),
        _ => Err(CliError::usage(format!(
            "unknown process_info key {s:?}; valid keys: \
             current_function, current_location, current_stacktrace, status, \
             priority, trap_exit, message_queue_len, messages, dictionary, \
             links, monitored_by, monitors, registered_name, group_leader, \
             total_heap_size, heap_size, stack_size, memory, \
             garbage_collection, reductions, last_calls, trace, error_handler"
        ))),
    }
}

fn render_process_info(info: &ProcessInfo, out: &mut dyn Write) {
    let mut t = KeyValueTable::new();

    if let Some(s) = &info.status {
        t.push("status", format_process_status(*s));
    }
    if let Some(f) = &info.current_function {
        t.push(
            "current_function",
            format!("{}:{}/{}", f.module.as_str(), f.function.as_str(), f.arity),
        );
    }
    if let Some(n) = info.message_queue_len {
        t.push("message_queue_len", n.to_string());
    }
    if let Some(m) = info.memory {
        t.push("memory", crate::render::format_bytes(m));
    }
    if let Some(r) = info.reductions {
        t.push("reductions", r.to_string());
    }
    if let Some(name) = &info.registered_name {
        t.push("registered_name", name.as_str().to_owned());
    } else {
        t.push("registered_name", "(none)".to_owned());
    }
    if let Some(gl) = &info.group_leader {
        t.push("group_leader", format_pid(gl));
    }
    if let Some(n) = info.total_heap_size {
        t.push("total_heap_size", format!("{n} words"));
    }
    if let Some(links) = &info.links {
        if links.is_empty() {
            t.push("links", "(none)".to_owned());
        } else {
            let formatted: Vec<String> = links
                .iter()
                .map(|l| match l {
                    LinkTarget::Pid(p) => format_pid(p),
                    LinkTarget::Port(p) => format!("port:{:?}", p),
                })
                .collect();
            t.push("links", formatted.join(", "));
        }
    }
    if let Some(p) = &info.priority {
        t.push("priority", format_process_priority(*p));
    }
    if let Some(trap) = info.trap_exit {
        t.push("trap_exit", trap.to_string());
    }
    if let Some(entries) = &info.monitored_by {
        if entries.is_empty() {
            t.push("monitored_by", "(none)".to_owned());
        } else {
            let formatted: Vec<String> = entries
                .iter()
                .map(|m| match m {
                    MonitorBy::Pid(p) => format_pid(p),
                    MonitorBy::Port(p) => format!("port:{:?}", p),
                    MonitorBy::Other(t) => format!("nif:{t:?}"),
                })
                .collect();
            t.push("monitored_by", formatted.join(", "));
        }
    }
    if let Some(monitors) = &info.monitors {
        if monitors.is_empty() {
            t.push("monitors", "(none)".to_owned());
        } else {
            let formatted: Vec<String> = monitors
                .iter()
                .map(|m| match m {
                    MonitorTarget::Process(p) => format_pid(p),
                    MonitorTarget::ProcessName { name, node } => {
                        format!("{}/{}", name.as_str(), node.as_str())
                    }
                    MonitorTarget::Port(p) => format!("port:{:?}", p),
                    MonitorTarget::PortName { name, node } => {
                        format!("port:{}/{}", name.as_str(), node.as_str())
                    }
                    MonitorTarget::TimeOffset(a) => {
                        format!("time_offset:{}", a.as_str())
                    }
                })
                .collect();
            t.push("monitors", formatted.join(", "));
        }
    }
    if let Some(gc) = &info.garbage_collection {
        // Render each well-known GC field. Vendor / OTP-version-drift
        // keys land in `gc.extra` (raw term).
        if let Some(n) = gc.minor_gcs {
            t.push("gc.minor_gcs", n.to_string());
        }
        if let Some(n) = gc.fullsweep_after {
            t.push("gc.fullsweep_after", n.to_string());
        }
        if let Some(n) = gc.min_heap_size {
            t.push("gc.min_heap_size", n.to_string());
        }
        if let Some(n) = gc.min_bin_vheap_size {
            t.push("gc.min_bin_vheap_size", n.to_string());
        }
        if let Some(mhs) = &gc.max_heap_size {
            t.push("gc.max_heap_size", format_term(mhs));
        }
        for (k, v) in &gc.extra {
            t.push(format!("gc.{}", k.as_str()), format_term(v));
        }
    }
    if let Some(err) = &info.error_handler {
        t.push("error_handler", err.as_str().to_owned());
    }
    if let Some(msgs) = &info.messages {
        t.push("messages", format!("[{} message(s)]", msgs.len()));
    }
    if let Some(n) = info.heap_size {
        t.push("heap_size", format!("{n} words"));
    }
    if let Some(n) = info.stack_size {
        t.push("stack_size", format!("{n} words"));
    }
    if let Some(loc) = &info.current_location {
        t.push("current_location", format_mfa_location(loc));
    }
    if let Some(frames) = &info.current_stacktrace {
        if frames.is_empty() {
            t.push("current_stacktrace", "(empty)".to_owned());
        } else {
            for (i, f) in frames.iter().enumerate() {
                t.push(format!("current_stacktrace[{i}]"), format_stack_frame(f));
            }
        }
    }
    if let Some(dict) = &info.dictionary {
        if dict.is_empty() {
            t.push("dictionary", "(empty)".to_owned());
        } else {
            for (k, v) in dict {
                t.push(format!("dictionary[{}]", format_term(k)), format_term(v));
            }
        }
    }
    if let Some(lc) = &info.last_calls {
        match lc {
            LastCalls::Disabled => {
                t.push("last_calls", "(disabled)".to_owned());
            }
            LastCalls::Enabled(calls) => {
                if calls.is_empty() {
                    t.push("last_calls", "(none)".to_owned());
                } else {
                    let formatted: Vec<String> = calls
                        .iter()
                        .map(|m| {
                            format!("{}:{}/{}", m.module.as_str(), m.function.as_str(), m.arity)
                        })
                        .collect();
                    t.push("last_calls", formatted.join(", "));
                }
            }
        }
    }
    if let Some(trace_flags) = info.trace {
        t.push("trace", format!("0x{trace_flags:x}"));
    }

    t.render(out).ok();
}

fn format_mfa_location(loc: &MfaLocation) -> String {
    let mfa = format!(
        "{}:{}/{}",
        loc.mfa.module.as_str(),
        loc.mfa.function.as_str(),
        loc.mfa.arity
    );
    match (&loc.file, loc.line) {
        (Some(f), Some(l)) => format!("{mfa} ({f}:{l})"),
        (Some(f), None) => format!("{mfa} ({f})"),
        (None, Some(l)) => format!("{mfa} (line {l})"),
        (None, None) => mfa,
    }
}

fn format_stack_frame(f: &StackFrame) -> String {
    let arity_str = match &f.arity {
        StackFrameArity::Arity(a) => a.to_string(),
        StackFrameArity::Args(args) => {
            let parts: Vec<String> = args.iter().map(format_term).collect();
            format!("({})", parts.join(", "))
        }
    };
    let mfa = format!(
        "{}:{}/{}",
        f.module.as_str(),
        f.function.as_str(),
        arity_str
    );
    match (&f.file, f.line) {
        (Some(file), Some(line)) => format!("{mfa} ({file}:{line})"),
        (Some(file), None) => format!("{mfa} ({file})"),
        (None, Some(line)) => format!("{mfa} (line {line})"),
        (None, None) => mfa,
    }
}

fn format_pid(pid: &Pid) -> String {
    // OTP's pid_to_list/1 emits <NodeIdTag.Id.Serial>. From the remote
    // node's frame, all the pids it owns are local (NodeIdTag = 0); we
    // preserve that frame so the user can copy a pid string back into
    // --pid and the parser plus the connection's negotiated creation
    // reconstruct an equivalent wire pid. Creation is intentionally not
    // in the textual form -- it lives on the connection, not the pid.
    let id = pid.id();
    let serial = pid.serial();
    format!("<0.{id}.{serial}>")
}

fn format_port(port: &Port) -> String {
    // OTP's port_to_list/1 emits `#Port<NodeIdTag.Id>`. From the remote
    // node's frame, the port is local (NodeIdTag = 0); creation lives on
    // the connection, not in the textual form.
    format!("#Port<0.{}>", port.id())
}

fn format_process_status(s: ProcessStatus) -> &'static str {
    match s {
        ProcessStatus::Exiting => "exiting",
        ProcessStatus::GarbageCollecting => "garbage_collecting",
        ProcessStatus::Waiting => "waiting",
        ProcessStatus::Running => "running",
        ProcessStatus::Runnable => "runnable",
        ProcessStatus::Suspended => "suspended",
    }
}

fn format_process_priority(p: ProcessPriority) -> &'static str {
    match p {
        ProcessPriority::Low => "low",
        ProcessPriority::Normal => "normal",
        ProcessPriority::High => "high",
        ProcessPriority::Max => "max",
    }
}

// ---------------------------------------------------------------------------
// process registered
// ---------------------------------------------------------------------------

/// Run `process registered`.
pub fn run_registered(
    args: &ProcessRegisteredArgs,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> u8 {
    with_session(
        &args.conn,
        stderr,
        |session, _peer_creation, rpc_timeout| {
            let entries: Vec<RegisteredEntry> = session
                .registered(rpc_timeout)
                .map_err(session_error_to_cli)?;
            for entry in &entries {
                // For each name, do a whereis to resolve it (process or port).
                let name_atom = str_to_atom(entry.name.as_str())?;
                let target_opt = session
                    .whereis(name_atom, rpc_timeout)
                    .map_err(session_error_to_cli)?;
                match target_opt {
                    Some(WhereisTarget::Pid(pid)) => {
                        writeln!(stdout, "{} -> {}", entry.name.as_str(), format_pid(&pid)).ok();
                    }
                    Some(WhereisTarget::Port(port)) => {
                        writeln!(stdout, "{} -> {}", entry.name.as_str(), format_port(&port)).ok();
                    }
                    None => {
                        writeln!(stdout, "{} -> (unregistered)", entry.name.as_str()).ok();
                    }
                }
            }
            Ok(EXIT_SUCCESS)
        },
    )
}

// ---------------------------------------------------------------------------
// process whereis
// ---------------------------------------------------------------------------

/// Run `process whereis`.
pub fn run_whereis(args: &ProcessWhereis, stdout: &mut dyn Write, stderr: &mut dyn Write) -> u8 {
    with_session(
        &args.conn,
        stderr,
        |session, _peer_creation, rpc_timeout| {
            let name_atom = str_to_atom(&args.reg_name)?;
            let target_opt = session
                .whereis(name_atom, rpc_timeout)
                .map_err(session_error_to_cli)?;
            match target_opt {
                Some(WhereisTarget::Pid(pid)) => {
                    writeln!(stdout, "{}", format_pid(&pid)).ok();
                    Ok(EXIT_SUCCESS)
                }
                Some(WhereisTarget::Port(port)) => {
                    writeln!(stdout, "{}", format_port(&port)).ok();
                    Ok(EXIT_SUCCESS)
                }
                None => Err(CliError::not_found(format!(
                    "no process registered as {:?}",
                    args.reg_name
                ))),
            }
        },
    )
}

// ---------------------------------------------------------------------------
// process is-alive
// ---------------------------------------------------------------------------

/// Run `process is-alive`.
pub fn run_is_alive(args: &ProcessIsAlive, stdout: &mut dyn Write, stderr: &mut dyn Write) -> u8 {
    with_session(&args.conn, stderr, |session, peer_creation, rpc_timeout| {
        let node_atom = str_to_atom(&args.conn.node)?;
        let pid = parse_pid(&args.pid, node_atom, peer_creation)?;
        let alive = session
            .is_alive(pid, rpc_timeout)
            .map_err(session_error_to_cli)?;
        if alive {
            writeln!(stdout, "alive").ok();
            Ok(EXIT_SUCCESS)
        } else {
            Err(CliError::not_found(format!(
                "process {} is not alive",
                args.pid
            )))
        }
    })
}
