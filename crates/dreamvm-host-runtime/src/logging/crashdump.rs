#![forbid(unsafe_code)]
//! DREAM's structured crashdump model, encoders, and reader.
//!
//! [`CrashDump`] is defined in [`erly_crashdump::cbor`] and can be serialized
//! to versioned CBOR for `dreamvm inspect crashdump`, or mapped to OTP-shaped text
//! through [`erly_crashdump::encode`]. Composition roots populate the model
//! from live snapshots owned by the scheduler, process table, code server,
//! ETS, ports, distribution, memory counters, and logging backend.

use std::str::FromStr;

pub use erly_crashdump::cbor::{
    ApplicationBuildEntry, BuildInfoSection, CRASHDUMP_MAGIC, CRASHDUMP_VERSION, CrashDump,
    CrashDumpError, EtsTableInfo, FlightEventEntry, FlightRingCoverage, IncidentAnnotationEntry,
    IncidentEntry, IsolateForensicsSection, IsolateProcessForensics, LogEntry, MemoryStats,
    ModuleInfo, NativeActorEntry, NativeCrateEntry, NodeInfo, PeerInfo, PortInfo, ProcessInfo,
    SchedulerInfo, ShadowStackEntry, SnapshotPreface, SnapshotTier, TruncationMarker,
    WaitProfileEntry, read_crashdump, truncate_diagnostic_str, write_crashdump,
};
use erly_crashdump::{MfaArgs, MfaArgsKind};
#[cfg(test)]
use erly_crashdump::{PortFlag, ProcessState};
use erly_symbols::{Atom, NodeName, Pid, Port};

use crate::logging::event::LogEvent;
use crate::logging::level::Level;

/// The [`TruncationMarker`] reason of a dump whose per-process listing cannot
/// be read, as on the pooled multi-scheduler backend. Its `omitted_bytes` is the
/// number of live processes the empty listing leaves out, so an empty
/// `processes` list reads as unavailable, not as an idle system.
pub const POOLED_PROCESS_LISTING_UNAVAILABLE: &str = "processes_unavailable_pooled_backend";

/// Logging-ring capture extensions on [`CrashDump`].
pub trait CrashDumpLogExt {
    /// Fill `recent_log` from a VM's backend.
    fn capture_recent_log_from(&mut self, backend: &crate::logging::Backend);
}

impl CrashDumpLogExt for CrashDump {
    fn capture_recent_log_from(&mut self, backend: &crate::logging::Backend) {
        self.recent_log = backend
            .recent_events()
            .into_iter()
            .map(LogEntry::from)
            .collect();
    }
}

/// Log-event reconstruction helpers on [`LogEntry`].
pub trait LogEntryExt {
    /// Reconstruct a [`LogEvent`] from this entry. Returns `None` if the level
    /// name is not one of the eight OTP levels (a corrupt or future dump).
    fn to_log_event(&self) -> Option<LogEvent>;
}

impl LogEntryExt for LogEntry {
    fn to_log_event(&self) -> Option<LogEvent> {
        let level = Level::from_atom_name(&self.level)?;
        Some(LogEvent::new(
            level,
            self.message.clone(),
            self.meta.clone(),
        ))
    }
}

impl From<LogEvent> for LogEntry {
    fn from(e: LogEvent) -> Self {
        LogEntry {
            level: e.level.atom_name().to_string(),
            message: e.message,
            meta: e.meta,
        }
    }
}

/// Render the memory and allocator portion of a runtime diagnostic.
///
/// Unknown memory values are omitted, as in the crashdump schema. DREAM uses
/// the Rust global allocator and does not expose ERTS allocated-area counters;
/// their numeric fields remain absent instead of reporting zero bytes.
#[doc(hidden)]
pub fn system_info_memory_text(memory: &MemoryStats, runtime_counts: &[(&str, u64)]) -> String {
    use std::fmt::Write;
    let mut output = String::from("=memory\n");
    for (name, value) in [
        ("total", memory.total),
        ("processes", memory.processes),
        ("processes_used", memory.processes_used),
        ("system", memory.system),
        ("atom", memory.atom),
        ("atom_used", memory.atom_used),
        ("binary", memory.binary),
        ("code", memory.code),
        ("ets", memory.ets),
    ] {
        if let Some(value) = value {
            let _ = writeln!(output, "{name}: {value}");
        }
    }
    output.push_str(
        "=allocated_areas\n\
         =allocator:sys_alloc\noption e: true\noption m: rust_global\n",
    );
    output.push_str("=dream_runtime\n");
    for (name, value) in runtime_counts {
        let _ = writeln!(output, "{name}: {value}");
    }
    output
}

/// Write a [`CrashDump`] to `w` in the OTP `erl_crash.dump` text format that
/// `crashdump_viewer` reads.
///
/// The text is streamed section by section directly from `dump` using a small
/// reusable buffer rather than cloning `dump` into a second in-memory model.
/// The first error from `w` stops formatting immediately, so a size-capped or
/// deadline-bounded writer (such as `ERL_CRASH_DUMP_BYTES` or
/// `ERL_CRASH_DUMP_SECONDS`) halts work right at its budget without extra RAM
/// overhead.
///
/// Values the model does not know are omitted rather than written as zero,
/// and so is an atom count too wide for the text format's `u32`.
/// A process's `Spawned as:` or `Current call:` line is also omitted when its
/// module or function name contains `:`, because the captured
/// `module:function/arity` text cannot then be split reliably.
///
/// # Errors
///
/// Returns the first error `w` returns.
pub fn write_crashdump_text<W: std::io::Write>(dump: &CrashDump, w: &mut W) -> std::io::Result<()> {
    use std::fmt::Write as _;

    const STREAM_CHUNK_BYTES: usize = 16 * 1024;

    let mut buf = String::with_capacity(4096);
    let flush = |buf: &mut String, w: &mut W| -> std::io::Result<()> {
        if !buf.is_empty() {
            w.write_all(buf.as_bytes())?;
            buf.clear();
        }
        Ok(())
    };

    // Build peer channel table (visible, hidden, not_connected numbered from 1)
    // once so both `=port:` connected pids and distribution sections agree.
    let mut channels: std::collections::HashMap<&str, u32> = std::collections::HashMap::new();
    let mut visible_peers: Vec<&str> = Vec::new();
    let mut hidden_peers: Vec<&str> = Vec::new();
    let mut disconnected_peers: Vec<&str> = Vec::new();
    if let Some(node) = dump.node.as_ref() {
        for peer in &node.peers {
            if NodeName::parse(&peer.name).is_err() {
                continue;
            }
            match peer.visibility.as_str() {
                "visible" => visible_peers.push(peer.name.as_str()),
                "hidden" => hidden_peers.push(peer.name.as_str()),
                _ => disconnected_peers.push(peer.name.as_str()),
            }
        }
        for (idx, name) in visible_peers
            .iter()
            .chain(hidden_peers.iter())
            .chain(disconnected_peers.iter())
            .enumerate()
        {
            channels.insert(*name, (idx as u32) + 1);
        }
    }

    // 1. Header (`=erl_crash_dump:0.5`).
    buf.push_str("=erl_crash_dump:0.5\n");
    buf.push_str(&dump.created);
    buf.push('\n');
    let _ = writeln!(buf, "Slogan: {}", dump.slogan);
    let _ = writeln!(buf, "System version: {}", dump.system_version);
    // The `Atoms:` line is read as a `u32`: a count beyond that is omitted as
    // unknown rather than written as a different number.
    if let Some(count) = dump.atom_count.and_then(|n| u32::try_from(n).ok()) {
        let _ = writeln!(buf, "Atoms: {count}");
    }
    let triggering_thread = dump.triggering_thread.as_deref().unwrap_or("unknown");
    let _ = writeln!(buf, "Calling Thread: {triggering_thread}");

    // 2. `=memory`.
    buf.push_str("=memory\n");
    if let Some(m) = dump.memory.as_ref() {
        for (key, value) in [
            ("total", m.total),
            ("processes", m.processes),
            ("processes_used", m.processes_used),
            ("system", m.system),
            ("atom", m.atom),
            ("atom_used", m.atom_used),
            ("binary", m.binary),
            ("code", m.code),
            ("ets", m.ets),
        ] {
            if let Some(v) = value {
                let _ = writeln!(buf, "{key}: {v}");
            }
        }
    }
    flush(&mut buf, w)?;

    // 3. `=proc:<Pid>` (streamed per process).
    for p in &dump.processes {
        let Ok(pid) = Pid::from_str(&p.pid) else {
            continue;
        };
        let _ = writeln!(buf, "=proc:<0.{}.{}>", pid.id(), pid.serial());
        let _ = writeln!(buf, "State: {}", p.state);
        if let Some(name) = p.registered_name.as_deref()
            && Atom::from_str(name).is_ok()
        {
            write_otp_atom_line(&mut buf, "Name: ", name);
        }
        if let Some(mfa) = p.spawned_as.as_deref().and_then(parse_mfa) {
            buf.push_str("Spawned as: ");
            write_otp_mfa(&mut buf, &mfa);
            buf.push('\n');
        }
        if let Some(mfa) = p.current_function.as_deref().and_then(parse_mfa) {
            buf.push_str("Current call: ");
            write_otp_mfa(&mut buf, &mfa);
            buf.push('\n');
        }
        // A length beyond the format's `u32` is omitted, not rewritten as a
        // different count.
        if let Some(qlen) = p.message_queue_len.and_then(|n| u32::try_from(n).ok()) {
            let _ = writeln!(buf, "Message queue length: {qlen}");
        }
        if let Some(reds) = p.reductions {
            let _ = writeln!(buf, "Reductions: {reds}");
        }
        if let Some(words) = p.stack_heap_words {
            let _ = writeln!(buf, "Stack+heap: {words}");
        }
        flush(&mut buf, w)?;
    }

    // 4. `=port:<Id>` (streamed per port).
    for p in &dump.ports {
        let Ok(port) = Port::from_str(&p.id) else {
            continue;
        };
        let connected_pid = p
            .connected_pid
            .as_deref()
            .and_then(|s| Pid::from_str(s).ok());
        let _ = writeln!(buf, "=port:#Port<0.{}>", port.id());
        let state_str = match (connected_pid.is_some(), p.binary_mode) {
            (true, true) => "CONNECTED|BINARY_IO",
            (true, false) => "CONNECTED",
            (false, true) => "BINARY_IO",
            (false, false) => "0x0",
        };
        let _ = writeln!(buf, "State: {state_str}");
        if let Some(pid) = connected_pid {
            let channel = channels.get(pid.node().as_str()).copied().unwrap_or(0);
            let _ = writeln!(buf, "Connected: <{channel}.{}.{}>", pid.id(), pid.serial());
        }
        if let Some(slot) = p.slot {
            let _ = writeln!(buf, "Slot: {slot}");
        }
        if let Some(v) = p.input_bytes {
            let _ = writeln!(buf, "Input: {v}");
        }
        if let Some(v) = p.output_bytes {
            let _ = writeln!(buf, "Output: {v}");
        }
        if let Some(v) = p.queue_bytes {
            let _ = writeln!(buf, "Queue: {v}");
        }
        if let Some(driver) = p.name.as_deref()
            && !driver.is_empty()
        {
            let _ = writeln!(buf, "Port controls external process: {driver}");
        }
        flush(&mut buf, w)?;
    }

    // 5. `=ets:<Pid>` (streamed per ETS table).
    for t in &dump.ets_tables {
        buf.push_str("=ets");
        if let Ok(owner) = Pid::from_str(&t.owner) {
            let _ = write!(buf, ":<0.{}.{}>", owner.id(), owner.serial());
        }
        buf.push('\n');
        if Atom::from_str(&t.name).is_ok() {
            write_otp_atom_line(&mut buf, "Name: ", &t.name);
        }
        if let Some(size) = t.object_count {
            let _ = writeln!(buf, "Objects: {size}");
        }
        if let Some(words) = t.words {
            let _ = writeln!(buf, "Words: {}", words.saturating_mul(8).div_ceil(8));
        }
        if !t.table_type.is_empty() {
            let _ = writeln!(buf, "Type: {}", t.table_type);
        }
        flush(&mut buf, w)?;
    }

    // 6. `=scheduler:<N>`.
    for s in &dump.schedulers {
        let _ = writeln!(buf, "=scheduler:{}", s.id);
        buf.push_str("Scheduler Sleep Info Flags: \n");
        buf.push_str("Scheduler Sleep Info Aux Work: \n");
        buf.push_str("Current Port: \n");
        if let Some(n) = s.run_queue_len.and_then(|n| u32::try_from(n).ok()) {
            let _ = writeln!(buf, "Run Queue Normal Length: {n}");
        }
        buf.push_str("Run Queue Flags: \n");
        buf.push_str("Current Process: ");
        if let Some(pid) = s
            .current_process
            .as_deref()
            .and_then(|p| Pid::from_str(p).ok())
        {
            let _ = write!(buf, "<0.{}.{}>", pid.id(), pid.serial());
        }
        buf.push('\n');
        flush(&mut buf, w)?;
    }

    // 7. Distribution (`=no_distribution` or `=node:` + peer channels).
    match dump.node.as_ref() {
        None => buf.push_str("=no_distribution\n"),
        Some(node) => {
            if NodeName::parse(&node.name).is_ok() {
                write_otp_atom_line(&mut buf, "=node:", &node.name);
            }
            let mut channel = 1u32;
            for (tag, list) in [
                ("visible_node", &visible_peers),
                ("hidden_node", &hidden_peers),
                ("not_connected", &disconnected_peers),
            ] {
                for name in list {
                    let _ = writeln!(buf, "={tag}:{channel}");
                    write_otp_atom_line(&mut buf, "Name: ", name);
                    channel += 1;
                }
            }
        }
    }
    flush(&mut buf, w)?;

    // 8. `=loaded_modules` + per-module `=mod:<Name>`.
    let mut total_current: u64 = 0;
    let mut total_old: u64 = 0;
    for m in &dump.modules {
        if Atom::from_str(&m.name).is_ok() {
            total_current = total_current.saturating_add(m.current_size_bytes.unwrap_or(0));
            total_old = total_old.saturating_add(m.old_size_bytes.unwrap_or(0));
        }
    }
    buf.push_str("=loaded_modules\n");
    let _ = writeln!(buf, "Current code: {total_current}");
    let _ = writeln!(buf, "Old code: {total_old}");
    for m in &dump.modules {
        if Atom::from_str(&m.name).is_err() {
            continue;
        }
        write_otp_atom_line(&mut buf, "=mod:", &m.name);
        let _ = writeln!(buf, "Current size: {}", m.current_size_bytes.unwrap_or(0));
        if let Some(old) = m.old_size_bytes {
            let _ = writeln!(buf, "Old size: {old}");
        }
        if buf.len() >= STREAM_CHUNK_BYTES {
            flush(&mut buf, w)?;
        }
    }
    flush(&mut buf, w)?;

    // 9. `=atoms` (reverse admission order, matching OTP's `dump_atoms`).
    buf.push_str("=atoms\n");
    for name in dump.atoms.iter().rev() {
        if Atom::from_str(name).is_err() {
            continue;
        }
        write_otp_atom_line(&mut buf, "", name);
        if buf.len() >= STREAM_CHUNK_BYTES {
            flush(&mut buf, w)?;
        }
    }

    // 10. `=end`.
    buf.push_str("=end\n");
    flush(&mut buf, w)
}

fn write_otp_mfa(out: &mut String, mfa: &MfaArgs<'_>) {
    use std::fmt::Write as _;
    write_otp_atom(out, mfa.module.as_str());
    out.push(':');
    write_otp_atom(out, mfa.function.as_str());
    match &mfa.args {
        MfaArgsKind::Arity(n) => {
            let _ = write!(out, "/{n}");
        }
        MfaArgsKind::Source(source) => out.push_str(source),
    }
}

fn write_otp_atom_line(out: &mut String, prefix: &str, name: &str) {
    out.push_str(prefix);
    write_otp_atom(out, name);
    out.push('\n');
}

fn write_otp_atom(out: &mut String, name: &str) {
    use std::fmt::Write as _;
    if !otp_atom_needs_quotes(name) {
        out.push_str(name);
        return;
    }
    out.push('\'');
    for ch in name.chars() {
        match ch {
            '\'' => out.push_str("\\'"),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\u{c}' => out.push_str("\\f"),
            '\t' => out.push_str("\\t"),
            '\r' => out.push_str("\\r"),
            '\u{8}' => out.push_str("\\b"),
            '\u{b}' => out.push_str("\\v"),
            other if (other as u32) < 32 || (128..=159).contains(&(other as u32)) => {
                let _ = write!(out, "\\{:03o}", other as u32);
            }
            other => out.push(other),
        }
    }
    out.push('\'');
}

fn otp_atom_needs_quotes(name: &str) -> bool {
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return true;
    };
    !is_otp_latin1_lower(first)
        || chars.any(|ch| !(ch.is_ascii_digit() || is_otp_latin1_letter(ch) || ch == '_'))
}

fn is_otp_latin1_letter(ch: char) -> bool {
    ch.is_ascii_alphabetic()
        || is_otp_latin1_lower(ch)
        || (('\u{c0}'..='\u{de}').contains(&ch) && ch != '\u{d7}')
}

fn is_otp_latin1_lower(ch: char) -> bool {
    ch.is_ascii_lowercase() || (('\u{df}'..='\u{ff}').contains(&ch) && ch != '\u{f7}')
}

/// The OTP text dump as a `String`, for assertions on its content.
#[cfg(test)]
fn crashdump_to_text(dump: &CrashDump) -> String {
    let mut text = Vec::new();
    write_crashdump_text(dump, &mut text).expect("writing to a Vec cannot fail");
    String::from_utf8(text).expect("the encoder writes UTF-8")
}

/// Parse a `module:function/arity` string (DREAM's `spawned_as` /
/// `current_function` shape) into [`MfaArgs`]. Returns `None` when the string
/// is not in that canonical form, so a non-conforming value is dropped rather
/// than emitted as a malformed `Spawned as:` line.
///
/// The capture writes raw atom names, so a colon inside the module or
/// function name makes the split ambiguous. Such a value is dropped too,
/// rather than guessing which colon separates the two atoms.
fn parse_mfa(s: &str) -> Option<MfaArgs<'static>> {
    let (mf, arity_str) = s.rsplit_once('/')?;
    let arity: u8 = arity_str.trim().parse().ok()?;
    let (module, function) = mf.split_once(':')?;
    if function.contains(':') {
        return None;
    }
    Some(MfaArgs {
        module: Atom::from_str(module).ok()?,
        function: Atom::from_str(function).ok()?,
        args: MfaArgsKind::Arity(arity),
    })
}

/// Render a [`CrashDump`] to pretty (indented) JSON for operator consumption.
///
/// This is what `dreamvm inspect crashdump <file>` prints. Serialisation of a plain data
/// model to JSON cannot fail in practice; on the impossible error a diagnostic
/// JSON object is returned rather than panicking on the reader path.
pub fn crashdump_to_json(dump: &CrashDump) -> String {
    serde_json::to_string_pretty(dump)
        .unwrap_or_else(|e| format!("{{\"error\":\"crashdump JSON render failed: {e}\"}}"))
}

/// Render [`query_crashdump_value`] as pretty JSON.
#[must_use]
pub fn query_crashdump_json(
    dump: &CrashDump,
    tier: SnapshotTier,
    sections: &[String],
    max_items: Option<usize>,
) -> String {
    let val = query_crashdump_value(dump, tier, sections, max_items);
    serde_json::to_string_pretty(&val)
        .unwrap_or_else(|e| format!("{{\"error\":\"crashdump query JSON failed: {e}\"}}"))
}

/// Project a [`CrashDump`] into tiered JSON (`summary | section | full`) with optional
/// section filtering (`processes`, `schedulers`, `memory`, `ets`, `modules`, `ports`,
/// `flight_ring`, `wait_profiles`, `incidents`, `native_actors`, `shadow_stacks`, `recent_log`, `build_info`).
///
/// Shared across `dreamvm inspect crashdump query` and `dreamvm mcp`.
pub fn query_crashdump_value(
    dump: &CrashDump,
    tier: SnapshotTier,
    sections: &[String],
    max_items: Option<usize>,
) -> serde_json::Value {
    let limit = max_items.unwrap_or(match tier {
        SnapshotTier::Summary => 10,
        SnapshotTier::Section => 100,
        SnapshotTier::Full => usize::MAX,
    });
    // `ets` is the documented short name for the `ets_tables` section.
    let wants = |name: &str| -> bool {
        sections.is_empty()
            || sections
                .iter()
                .any(|s| s == name || s == "all" || (s == "ets" && name == "ets_tables"))
    };

    if tier == SnapshotTier::Summary && sections.is_empty() {
        let mut top_reds: Vec<&ProcessInfo> = dump.processes.iter().collect();
        top_reds.sort_by_key(|p| std::cmp::Reverse(p.reductions.unwrap_or(0)));
        top_reds.truncate(limit.min(5));

        let mut top_q: Vec<&ProcessInfo> = dump.processes.iter().collect();
        top_q.sort_by_key(|p| std::cmp::Reverse(p.message_queue_len.unwrap_or(0)));
        top_q.truncate(limit.min(5));

        let incident_cards: Vec<serde_json::Value> = dump
            .incidents
            .iter()
            .take(limit.min(5))
            .map(|inc| {
                serde_json::json!({
                    "incident_id": inc.incident_id,
                    "crashed_pid": inc.crashed_pid,
                    "sched_id": inc.sched_id,
                    "exit_reason": inc.exit_reason,
                    "recent_senders": inc.recent_senders,
                    "event_count": inc.events.len(),
                })
            })
            .collect();

        return serde_json::json!({
            "magic": dump.magic,
            "version": dump.version,
            "tier": "summary",
            "slogan": dump.slogan,
            "created": dump.created,
            "system_version": dump.system_version,
            "triggering_thread": dump.triggering_thread,
            "preface": dump.preface,
            "counts": {
                "schedulers": dump.schedulers.len(),
                // The live count, which a capture that leaves the listing
                // empty or bounded still records; `processes_listed` is the
                // number of entries below.
                "processes": dump.process_count.unwrap_or(dump.processes.len() as u64),
                "processes_listed": dump.processes.len(),
                "native_actors": dump.native_actors.len(),
                "modules": dump.modules.len(),
                "ets_tables": dump.ets_tables.len(),
                "ports": dump.ports.len(),
                "flight_ring_events": dump.flight_ring.len(),
                "wait_profiles": dump.wait_profiles.len(),
                "incidents": dump.incidents.len(),
                "recent_log": dump.recent_log.len(),
                "truncations": dump.truncations.len(),
            },
            "memory": dump.memory,
            "top_reductions_processes": top_reds,
            "top_mailbox_processes": top_q,
            "incidents": incident_cards,
            "truncations": dump.truncations,
        });
    }

    let mut truncations: Vec<TruncationMarker> = dump.truncations.clone();
    let mut map = serde_json::Map::new();
    let mut bounded = |map: &mut serde_json::Map<String, serde_json::Value>,
                       key: &str,
                       items: serde_json::Value,
                       total: usize| {
        if total > limit {
            truncations.push(TruncationMarker {
                reason: format!("section_{key}_max_items"),
                omitted_bytes: (total - limit) as u64,
            });
        }
        map.insert(key.into(), items);
    };
    // Each list is cut to `limit` before it is serialized.
    macro_rules! bounded_list {
        ($key:literal, $items:expr) => {
            bounded(
                &mut map,
                $key,
                serde_json::json!(&$items[..$items.len().min(limit)]),
                $items.len(),
            )
        };
    }

    if tier == SnapshotTier::Full && sections.is_empty() {
        // Name every field so a new one cannot silently skip the bound.
        let CrashDump {
            magic,
            version,
            slogan,
            created,
            system_version,
            triggering_thread,
            atom_count,
            atoms,
            node,
            schedulers,
            process_count,
            processes,
            modules,
            ets_tables,
            ports,
            memory,
            recent_log,
            build_info,
            preface,
            flight_ring,
            wait_profiles,
            incidents,
            native_actors,
            shadow_stacks,
            truncations: _,
            isolate_forensics,
        } = dump;
        for (key, value) in [
            ("magic", serde_json::json!(magic)),
            ("version", serde_json::json!(version)),
            ("slogan", serde_json::json!(slogan)),
            ("created", serde_json::json!(created)),
            ("system_version", serde_json::json!(system_version)),
            ("triggering_thread", serde_json::json!(triggering_thread)),
            ("atom_count", serde_json::json!(atom_count)),
            ("node", serde_json::json!(node)),
            ("process_count", serde_json::json!(process_count)),
            ("memory", serde_json::json!(memory)),
            ("build_info", serde_json::json!(build_info)),
            ("preface", serde_json::json!(preface)),
            ("isolate_forensics", serde_json::json!(isolate_forensics)),
        ] {
            map.insert(key.into(), value);
        }
        bounded_list!("atoms", atoms);
        bounded_list!("schedulers", schedulers);
        bounded_list!("processes", processes);
        bounded_list!("modules", modules);
        bounded_list!("ets_tables", ets_tables);
        bounded_list!("ports", ports);
        bounded_list!("recent_log", recent_log);
        bounded_list!("flight_ring", flight_ring);
        bounded_list!("wait_profiles", wait_profiles);
        bounded_list!("incidents", incidents);
        bounded_list!("native_actors", native_actors);
        bounded_list!("shadow_stacks", shadow_stacks);
    } else {
        map.insert("magic".into(), serde_json::json!(dump.magic));
        map.insert("version".into(), serde_json::json!(dump.version));
        map.insert("tier".into(), serde_json::json!(tier.as_str()));
        if wants("summary") || wants("header") {
            map.insert("slogan".into(), serde_json::json!(dump.slogan));
            map.insert("created".into(), serde_json::json!(dump.created));
            map.insert(
                "system_version".into(),
                serde_json::json!(dump.system_version),
            );
            map.insert("preface".into(), serde_json::json!(dump.preface));
        }
        macro_rules! wanted_list {
            ($key:literal, $items:expr) => {
                if wants($key) {
                    bounded_list!($key, $items);
                }
            };
        }
        wanted_list!("schedulers", dump.schedulers);
        wanted_list!("processes", dump.processes);
        wanted_list!("modules", dump.modules);
        wanted_list!("ets_tables", dump.ets_tables);
        wanted_list!("ports", dump.ports);
        wanted_list!("recent_log", dump.recent_log);
        wanted_list!("flight_ring", dump.flight_ring);
        wanted_list!("wait_profiles", dump.wait_profiles);
        wanted_list!("incidents", dump.incidents);
        wanted_list!("native_actors", dump.native_actors);
        wanted_list!("shadow_stacks", dump.shadow_stacks);
        if wants("memory") {
            map.insert("memory".into(), serde_json::json!(dump.memory));
        }
        if wants("node") || wants("distribution") {
            map.insert("node".into(), serde_json::json!(dump.node));
        }
        if wants("build_info") {
            map.insert("build_info".into(), serde_json::json!(dump.build_info));
        }
    }
    if !truncations.is_empty() {
        map.insert("truncations".into(), serde_json::json!(truncations));
    }
    serde_json::Value::Object(map)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde::Serialize;

    /// Build a representative dump populating the header, node, scheduler,
    /// process, module, ETS, port, memory, and recent-log sections, with the
    /// optional fields in both populated and absent forms. The remaining
    /// sections (`build_info`, `preface`, `flight_ring`, `wait_profiles`,
    /// `incidents`, `native_actors`, `shadow_stacks`, `truncations`,
    /// `isolate_forensics`) stay absent here and have their own fixtures.
    fn representative_dump() -> CrashDump {
        let mut dump = CrashDump::new(
            "Received SIGUSR1",
            "2026-05-29T12:34:56Z",
            "DREAM 0.5.0 [erts-dream] [64-bit]",
        );
        dump.triggering_thread = Some("scheduler:1".to_string());
        dump.atom_count = Some(12_345);
        dump.node = Some(NodeInfo {
            name: "dream@host".to_string(),
            creation: Some(2),
            peers: vec![PeerInfo {
                name: "peer@host".to_string(),
                visibility: "visible".to_string(),
                creation: Some(3),
            }],
        });
        dump.schedulers = vec![SchedulerInfo {
            id: 1,
            current_process: Some("<0.42.0>".to_string()),
            run_queue_len: Some(0),
            reductions: Some(1_200),
            turns: Some(7),
        }];
        dump.processes = vec![
            ProcessInfo {
                pid: "<0.42.0>".to_string(),
                registered_name: Some("acceptance_counter".to_string()),
                state: "Running".to_string(),
                spawned_as: Some("acceptance:init/1".to_string()),
                current_function: Some("acceptance:loop/1".to_string()),
                reductions: Some(987_654),
                stack_heap_words: Some(2_584),
                message_queue_len: Some(3),
            },
            // A process with all-optional fields absent: proves the schema
            // round-trips a sparse process without fabricating values.
            ProcessInfo {
                pid: "<0.43.0>".to_string(),
                registered_name: None,
                state: "Waiting".to_string(),
                spawned_as: None,
                current_function: None,
                reductions: None,
                stack_heap_words: None,
                message_queue_len: None,
            },
        ];
        dump.modules = vec![ModuleInfo {
            name: "acceptance".to_string(),
            current_size_bytes: Some(4_096),
            old_size_bytes: None,
        }];
        dump.ets_tables = vec![EtsTableInfo {
            owner: "<0.42.0>".to_string(),
            name: "presence".to_string(),
            table_type: "set".to_string(),
            object_count: Some(7),
            words: Some(512),
        }];
        dump.ports = vec![
            PortInfo {
                id: "#Port<dream@host.3>".to_string(),
                slot: Some(3),
                connected_pid: Some("<0.42.0>".to_string()),
                name: Some("/bin/cat".to_string()),
                binary_mode: true,
                input_bytes: Some(128),
                output_bytes: Some(64),
                queue_bytes: Some(0),
            },
            // A ram_file driver port: owner + driver name, no byte counters.
            PortInfo {
                id: "#Port<dream@host.4>".to_string(),
                slot: Some(4),
                connected_pid: Some("<0.42.0>".to_string()),
                name: Some("ram_file_drv".to_string()),
                binary_mode: false,
                input_bytes: None,
                output_bytes: None,
                queue_bytes: None,
            },
        ];
        dump.memory = Some(MemoryStats {
            processes: Some(2_584 * 8),
            code: Some(4_096),
            ..MemoryStats::default()
        });
        dump.recent_log = vec![
            LogEntry {
                level: "error".to_string(),
                message: "supervisor: child terminated".to_string(),
                meta: vec![("mfa".to_string(), "acceptance:loop/1".to_string())],
            },
            LogEntry {
                level: "info".to_string(),
                message: "application started".to_string(),
                meta: Vec::new(),
            },
        ];
        dump
    }

    #[test]
    fn crashdump_text_preserves_unknown_zero_and_omits_oversized_process_counters() {
        let mut dump = representative_dump();
        dump.processes[0].message_queue_len = Some(u64::MAX);
        let text = crashdump_to_text(&dump);
        let sparse_section = text
            .split("=proc:<0.43.0>\n")
            .nth(1)
            .unwrap()
            .split('=')
            .next()
            .unwrap();
        for key in ["Reductions:", "Message queue length:", "Stack+heap:"] {
            assert!(
                !sparse_section.contains(key),
                "invented {key}: {sparse_section}"
            );
        }
        let parsed = erly_crashdump::from_bytes(text.as_bytes()).unwrap();
        let sparse = &parsed.processes.processes[1];
        assert_eq!(sparse.reductions, None);
        assert_eq!(sparse.message_queue_length, None);
        assert_eq!(sparse.heap_total_words, None);
        // `u64::MAX` does not fit the text format's `u32`: omitted, not clamped.
        assert_eq!(parsed.processes.processes[0].message_queue_length, None);

        dump.processes[0].message_queue_len = Some(0);
        dump.processes[0].reductions = Some(0);
        dump.processes[0].stack_heap_words = Some(0);
        let text = crashdump_to_text(&dump);
        let parsed = erly_crashdump::from_bytes(text.as_bytes()).unwrap();
        let zero = &parsed.processes.processes[0];
        assert_eq!(zero.message_queue_length, Some(0));
        assert_eq!(zero.reductions, Some(0));
        assert_eq!(zero.heap_total_words, Some(0));
    }

    #[test]
    fn scheduler_run_queue_len_wider_than_u32_is_omitted_not_clamped() {
        let mut dump = representative_dump();
        dump.schedulers[0].run_queue_len = Some(u64::from(u32::MAX));
        let text = crashdump_to_text(&dump);
        assert!(
            text.contains(&format!("Run Queue Normal Length: {}\n", u32::MAX)),
            "{text}"
        );
        dump.schedulers[0].run_queue_len = Some(u64::from(u32::MAX) + 1);
        let text = crashdump_to_text(&dump);
        assert!(!text.contains("Run Queue Normal Length:"), "{text}");
    }

    #[test]
    fn scheduler_without_run_queue_len_omits_queue_lines() {
        // A scheduler whose tracked normal length is unknown renders no
        // Run Queue * Length: lines at all; a present length renders
        // only the normal line, never the other four as invented 0s.
        let mut dump = representative_dump();
        dump.schedulers[0].run_queue_len = None;
        let text = crashdump_to_text(&dump);
        for key in [
            "Run Queue Normal Length:",
            "Run Queue Max Length:",
            "Run Queue High Length:",
            "Run Queue Low Length:",
            "Run Queue Port Length:",
        ] {
            assert!(!text.contains(key), "invented {key}: {text}");
        }

        dump.schedulers[0].run_queue_len = Some(0);
        let text = crashdump_to_text(&dump);
        assert!(text.contains("Run Queue Normal Length: 0"), "{text}");
        assert!(!text.contains("Run Queue Max Length:"), "{text}");
        assert!(!text.contains("Run Queue High Length:"), "{text}");
        assert!(!text.contains("Run Queue Low Length:"), "{text}");
        assert!(!text.contains("Run Queue Port Length:"), "{text}");
    }

    #[test]
    fn round_trips_through_cbor() {
        // The spine: build -> write CBOR -> read back -> structural equality.
        let dump = representative_dump();
        let mut buf = Vec::new();
        write_crashdump(&dump, &mut buf).expect("write");
        assert!(!buf.is_empty(), "CBOR output should be non-empty");

        let back = read_crashdump(buf.as_slice()).expect("read");
        assert_eq!(back, dump, "round-tripped dump must equal the original");
    }

    #[test]
    fn build_info_section_round_trips_and_renders() {
        // The E3 native manifest: a generated binary's build_info survives the
        // CBOR round trip and its crate names surface in the `dreamvm inspect crashdump`
        // JSON view -- "which native crate versions was this node running".
        let mut dump = representative_dump();
        dump.build_info = Some(BuildInfoSection {
            generated: true,
            runtime_profile: Some("elixir".to_string()),
            otp_archive_sha256: Some("otpfeed".to_string()),
            elixir_archive_sha256: Some("elixirfeed".to_string()),
            rust_target: Some("x86_64-unknown-linux-gnu".to_string()),
            manifest_sha256: Some("deadbeef".to_string()),
            lockfile_sha256: Some("cafef00d".to_string()),
            applications: vec![ApplicationBuildEntry {
                name: "probe".to_string(),
                version: "1.0.0".to_string(),
                sha256: "appfeed".to_string(),
            }],
            application_bundle_sha256: Some("bundlefeed".to_string()),
            natives: vec![NativeCrateEntry {
                name: "ex_tokenize_native".to_string(),
                source: "1.3.0".to_string(),
                rustler_shim: true,
            }],
        });

        let mut buf = Vec::new();
        write_crashdump(&dump, &mut buf).expect("write");
        let back = read_crashdump(buf.as_slice()).expect("read");
        assert_eq!(
            back.build_info, dump.build_info,
            "the native build manifest must survive the CBOR round trip"
        );

        let json = crashdump_to_json(&dump);
        let value: serde_json::Value = serde_json::from_str(&json).expect("valid JSON");
        let build = &value["build_info"];
        assert_eq!(
            build["natives"][0]["name"].as_str(),
            Some("ex_tokenize_native"),
            "{json}"
        );
        assert_eq!(
            build["manifest_sha256"].as_str(),
            Some("deadbeef"),
            "{json}"
        );
        assert_eq!(
            build["applications"][0]["sha256"].as_str(),
            Some("appfeed"),
            "{json}"
        );
        assert_eq!(
            build["application_bundle_sha256"].as_str(),
            Some("bundlefeed"),
            "{json}"
        );
        assert_eq!(
            build["otp_archive_sha256"].as_str(),
            Some("otpfeed"),
            "{json}"
        );
        assert_eq!(
            build["elixir_archive_sha256"].as_str(),
            Some("elixirfeed"),
            "{json}"
        );
        assert_eq!(
            build["natives"][0]["rustler_shim"].as_bool(),
            Some(true),
            "{json}"
        );
    }

    /// Schema v1 `NativeCrateEntry` lacked `rustler_shim`; deserializing the
    /// nested entry alone must default the flag to `false`. This covers the
    /// entry's serde default in isolation; the outer versioned dump reader is
    /// exercised by `round_trips_through_cbor`.
    #[test]
    fn older_schema_v1_native_entry_defaults_the_missing_shim_flag() {
        #[derive(Serialize)]
        struct OlderNativeCrateEntry<'a> {
            name: &'a str,
            source: &'a str,
        }

        let mut bytes = Vec::new();
        ciborium::into_writer(
            &OlderNativeCrateEntry {
                name: "older-native",
                source: "1.0.0",
            },
            &mut bytes,
        )
        .unwrap();
        let decoded: NativeCrateEntry = ciborium::from_reader(bytes.as_slice()).unwrap();
        assert_eq!(decoded.name, "older-native");
        assert_eq!(decoded.source, "1.0.0");
        assert!(!decoded.rustler_shim);
    }

    /// A pooled backend leaves the per-process listing empty. The summary must
    /// still report the live count and say the listing is unavailable.
    #[test]
    fn summary_of_a_pooled_dump_reports_live_processes_and_the_omitted_listing() {
        let mut dump = CrashDump::new("pooled", "2026-05-29T12:34:56Z", "DREAM test");
        dump.process_count = Some(7);
        dump.truncations.push(TruncationMarker {
            reason: POOLED_PROCESS_LISTING_UNAVAILABLE.to_owned(),
            omitted_bytes: 7,
        });

        let summary = query_crashdump_value(&dump, SnapshotTier::Summary, &[], None);
        assert_eq!(summary["counts"]["processes"], 7, "{summary}");
        assert_eq!(summary["counts"]["processes_listed"], 0, "{summary}");
        assert_eq!(
            summary["truncations"][0]["reason"], POOLED_PROCESS_LISTING_UNAVAILABLE,
            "{summary}"
        );
        assert_eq!(summary["truncations"][0]["omitted_bytes"], 7, "{summary}");
    }

    #[test]
    fn json_render_exposes_key_fields() {
        let dump = representative_dump();
        let json = crashdump_to_json(&dump);
        // General info.
        assert!(json.contains("\"magic\""), "{json}");
        assert!(json.contains(CRASHDUMP_MAGIC), "{json}");
        assert!(json.contains("\"version\""), "{json}");
        assert!(json.contains("Received SIGUSR1"), "{json}");
        assert!(json.contains("2026-05-29T12:34:56Z"), "{json}");

        // Each process entry carries its own fields: the busy process's
        // reductions sit under its pid, and the sparse sibling renders its
        // absent optionals as explicit nulls rather than dropping the member.
        let value: serde_json::Value = serde_json::from_str(&json).expect("valid JSON");
        let processes = value["processes"].as_array().expect("processes array");
        assert_eq!(processes.len(), dump.processes.len(), "{json}");
        assert_eq!(processes[0]["pid"].as_str(), Some("<0.42.0>"), "{json}");
        assert_eq!(
            processes[0]["registered_name"].as_str(),
            Some("acceptance_counter"),
            "{json}"
        );
        assert_eq!(
            processes[0]["reductions"].as_u64(),
            Some(987_654),
            "the busy process's reductions render under its own entry: {json}"
        );
        assert_eq!(
            processes[1].get("reductions"),
            Some(&serde_json::Value::Null),
            "the sparse process's reductions render as an explicit null member, not a dropped key: {json}"
        );

        // Sections.
        assert!(json.contains("presence"), "{json}");
        assert!(json.contains("peer@host"), "{json}");
        assert!(json.contains("supervisor: child terminated"), "{json}");
    }

    #[test]
    fn read_rejects_non_crashdump_bytes() {
        // Arbitrary CBOR that is not a CrashDump shape: decode fails.
        let mut buf = Vec::new();
        ciborium::into_writer(&vec![1u8, 2, 3], &mut buf).unwrap();
        let err = read_crashdump(buf.as_slice()).unwrap_err();
        assert!(matches!(err, CrashDumpError::Decode(_)), "{err}");
    }

    #[test]
    fn read_rejects_bad_magic() {
        // A CrashDump-shaped value with the wrong magic tag.
        let mut dump = representative_dump();
        dump.magic = "NOT_A_DREAM_DUMP".to_string();
        let mut buf = Vec::new();
        write_crashdump(&dump, &mut buf).unwrap();
        let err = read_crashdump(buf.as_slice()).unwrap_err();
        assert!(matches!(err, CrashDumpError::BadMagic { .. }), "{err}");
    }

    #[test]
    fn read_rejects_future_version() {
        let mut dump = representative_dump();
        dump.version = CRASHDUMP_VERSION + 1;
        let mut buf = Vec::new();
        write_crashdump(&dump, &mut buf).unwrap();
        let err = read_crashdump(buf.as_slice()).unwrap_err();
        assert!(
            matches!(err, CrashDumpError::UnsupportedVersion { found, supported }
                if found == CRASHDUMP_VERSION + 1 && supported == CRASHDUMP_VERSION),
            "{err}"
        );
    }

    #[test]
    fn log_entry_round_trips_to_log_event() {
        let ev = LogEvent::new(
            Level::Warning,
            "careful",
            vec![("k".to_string(), "v".to_string())],
        );
        let entry = LogEntry::from(ev.clone());
        assert_eq!(entry.level, "warning");
        assert_eq!(entry.to_log_event(), Some(ev));
    }

    #[test]
    fn log_entry_with_unknown_level_does_not_reconstruct() {
        let entry = LogEntry {
            level: "bogus".to_string(),
            message: "x".to_string(),
            meta: Vec::new(),
        };
        assert_eq!(entry.to_log_event(), None);
    }

    #[test]
    fn capture_recent_log_mirrors_the_ring_snapshot() {
        let backend = crate::logging::Backend::default();
        // Two distinguishable events, one carrying metadata, so the zipped
        // comparison pins the capture order as well as the projection.
        backend.emit(LogEvent::new(
            Level::Warning,
            "first marker",
            vec![("mfa".to_string(), "acceptance:loop/1".to_string())],
        ));
        backend.emit(LogEvent::new(Level::Info, "dump marker", Vec::new()));
        let snapshot = backend.recent_events();
        assert_eq!(snapshot.len(), 2);
        let mut dump = CrashDump::new("test", "now", "DREAM test");
        dump.capture_recent_log_from(&backend);

        assert_eq!(dump.recent_log.len(), snapshot.len());
        for (event, entry) in snapshot.iter().zip(dump.recent_log.iter()) {
            assert_eq!(entry.level, event.level.atom_name());
            assert_eq!(entry.message, event.message);
            assert_eq!(entry.meta, event.meta);
        }
        // The populated-metadata row survives with its pairs.
        assert!(
            dump.recent_log
                .iter()
                .any(|entry| entry.message == "first marker"
                    && entry.meta == vec![("mfa".to_owned(), "acceptance:loop/1".to_owned())]),
            "{:?}",
            dump.recent_log
        );
    }

    // -------------------------------------------------------------------------
    // OTP text format tests
    // -------------------------------------------------------------------------

    /// `crashdump_to_text` emits the mandatory OTP header and terminator.
    ///
    /// The text format is consumed by `crashdump_viewer:start/1`
    /// (`lib/observer/src/crashdump_viewer.erl`). The format needs:
    ///
    /// - First line: `=erl_crash_dump:0.5` (the file magic).
    /// - Last content line: `=end` (the `tag_to_atom("end") -> ?ende`
    ///   clause in the parser -- `?ende` is the Erlang macro name; the on-disk
    ///   text is `=end\n`). `=end` is what marks a dump as complete: a dump
    ///   missing it still loads, but the viewer flags it as truncated, so
    ///   every complete dump ends here.
    ///
    /// Sources: `erts/emulator/beam/erl_crash_dump.c::do_crash_dump` (header),
    /// `lib/observer/src/crashdump_viewer.erl::tag_to_atom` (terminator).
    #[test]
    fn text_format_has_otp_header_and_terminator() {
        let dump = representative_dump();
        let text = crashdump_to_text(&dump);

        // OTP magic: first line must be `=erl_crash_dump:0.5`.
        let first_line = text.lines().next().unwrap_or("");
        assert_eq!(
            first_line, "=erl_crash_dump:0.5",
            "first line must be the OTP magic header; got: {first_line:?}"
        );

        // OTP terminator: last non-empty line must be `=end`.
        // `crashdump_viewer.erl` tag_to_atom("end") -> ?ende.
        let last_nonempty = text.lines().rfind(|l| !l.is_empty()).unwrap_or("");
        assert_eq!(
            last_nonempty, "=end",
            "last non-empty line must be `=end`; got: {last_nonempty:?}"
        );
    }

    /// `crashdump_to_text` emits at least one `=proc:<Pid>` section for each
    /// process in the dump, and at least one `=mod:<name>` section for each
    /// loaded module.
    ///
    /// Sources: `erts/emulator/beam/break.c::print_process_info` (`=proc:`),
    /// `break.c` module loop (~line 521, `=mod:`).
    #[test]
    fn text_format_has_proc_and_mod_sections() {
        let dump = representative_dump();
        let text = crashdump_to_text(&dump);

        // Every process pid appears as its own exact section-header line.
        for proc in &dump.processes {
            let header = format!("=proc:{}", proc.pid);
            assert!(
                text.lines().any(|line| line == header),
                "expected {header:?} as an exact section line in:\n{text}"
            );
        }

        // Every module name appears as its own exact section-header line.
        for module in &dump.modules {
            let header = format!("=mod:{}", module.name);
            assert!(
                text.lines().any(|line| line == header),
                "expected {header:?} as an exact section line in:\n{text}"
            );
        }
    }

    /// `crashdump_to_text` emits OTP's field names inside `=proc:`
    /// sections: State, Name (if registered), Spawned as, Current call,
    /// Message queue length, Reductions, Stack+heap.
    ///
    /// Source: `erts/emulator/beam/break.c::print_process_info`.
    #[test]
    fn text_format_proc_fields_are_otp_faithful() {
        let dump = representative_dump();
        let text = crashdump_to_text(&dump);

        // Every checked value belongs to its owning `=proc:` section, cut at
        // the next section tag, and is matched as a complete line.
        let section = |marker: &str| {
            text.split(marker)
                .nth(1)
                .unwrap_or_else(|| panic!("missing {marker} section in:\n{text}"))
                .split('=')
                .next()
                .unwrap_or("")
                .to_owned()
        };
        let has_line = |section: &str, line: &str| section.lines().any(|l| l == line);
        let busy = section("=proc:<0.42.0>\n");
        let sparse = section("=proc:<0.43.0>\n");

        assert!(has_line(&busy, "State: Running"), "{busy}");
        // The representative dump has a process with registered_name "acceptance_counter".
        assert!(has_line(&busy, "Name: acceptance_counter"), "{busy}");
        // Spawned as.
        assert!(has_line(&busy, "Spawned as: acceptance:init/1"), "{busy}");
        // Current call.
        assert!(has_line(&busy, "Current call: acceptance:loop/1"), "{busy}");
        // Message queue length.
        assert!(has_line(&busy, "Message queue length: 3"), "{busy}");
        // Reductions.
        assert!(has_line(&busy, "Reductions: 987654"), "{busy}");
        // Stack+heap.
        assert!(has_line(&busy, "Stack+heap: 2584"), "{busy}");

        // DREAM does not track old-gen separately, so no `OldHeap:` line is
        // emitted anywhere (the encoder writes it only when an old heap is
        // present; the reader treats its absence as "no old heap", not an
        // error). The check spans both sections so an `OldHeap:` line on the
        // sparse sibling cannot hide behind the busy section's absence.
        for sec in [&busy, &sparse] {
            assert!(
                !sec.lines().any(|l| l.starts_with("OldHeap:")),
                "no OldHeap line may be emitted: {sec}"
            );
        }

        // The sparse sibling emits its State but none of its absent optionals.
        assert!(has_line(&sparse, "State: Waiting"), "{sparse}");
        for key in [
            "Name:",
            "Spawned as:",
            "Current call:",
            "Message queue length:",
            "Reductions:",
            "Stack+heap:",
        ] {
            assert!(
                !sparse.lines().any(|l| l.starts_with(key)),
                "sparse section must omit {key}: {sparse}"
            );
        }
    }

    /// `crashdump_to_text` emits `Current size:` for every `=mod:` section and
    /// `Old size:` only for modules with old (not-yet-purged) code.
    ///
    /// The encoder's `Current size:` is a mandatory per-module line (the field
    /// is a non-optional `u64`), so a module whose size DREAM did not capture
    /// is rendered as `Current size: 0` rather than omitted. `Old size:` stays
    /// optional, so a module without old code emits no `Old size:` line.
    ///
    /// Source: `erts/emulator/beam/break.c` module loop (~line 526).
    #[test]
    fn text_format_mod_section_has_size_fields() {
        let mut dump = CrashDump::new("test", "now", "DREAM test");
        dump.modules = vec![
            ModuleInfo {
                name: "mymod".to_string(),
                current_size_bytes: Some(8192),
                old_size_bytes: Some(4096),
            },
            ModuleInfo {
                name: "nosize".to_string(),
                current_size_bytes: None,
                old_size_bytes: None,
            },
        ];
        let text = crashdump_to_text(&dump);

        // Each size belongs to its own `=mod:` section, cut at the next tag.
        let section = |marker: &str| {
            text.split(marker)
                .nth(1)
                .unwrap_or_else(|| panic!("missing {marker} section in:\n{text}"))
                .split('=')
                .next()
                .unwrap_or("")
                .to_owned()
        };
        let mymod = section("=mod:mymod\n");
        // Fields match as complete lines: a duplicate or decorated line does
        // not satisfy the check.
        assert!(mymod.lines().any(|l| l == "Current size: 8192"), "{mymod}");
        assert!(mymod.lines().any(|l| l == "Old size: 4096"), "{mymod}");

        let nosize = section("=mod:nosize\n");
        // nosize has no captured size -> `Current size: 0` (the field is
        // mandatory in the OTP format). `Old size:` stays optional and is
        // absent from this section entirely, and the whole text carries the
        // one `Old size:` line exactly once (mymod's).
        assert!(nosize.lines().any(|l| l == "Current size: 0"), "{nosize}");
        assert!(
            !nosize.lines().any(|l| l.starts_with("Old size:")),
            "{nosize}"
        );
        let old_size_count = text.lines().filter(|l| l.starts_with("Old size:")).count();
        assert_eq!(
            old_size_count, 1,
            "exactly one Old size line (for mymod); got {old_size_count}"
        );
        // Both totals are written, as OTP always does.
        assert!(text.contains("Current code: 8192\n"), "{text}");
        assert!(text.contains("Old code: 4096\n"), "{text}");
    }

    /// Code-size totals saturate instead of overflowing on an implausible
    /// model, in every build profile.
    #[test]
    fn text_format_code_totals_saturate() {
        let mut dump = CrashDump::new("test", "now", "DREAM test");
        dump.modules = ["a", "b"]
            .into_iter()
            .map(|name| ModuleInfo {
                name: name.to_string(),
                current_size_bytes: Some(u64::MAX),
                old_size_bytes: Some(u64::MAX),
            })
            .collect();
        let text = crashdump_to_text(&dump);
        assert!(
            text.contains(&format!("Current code: {}\n", u64::MAX)),
            "{text}"
        );
        assert!(
            text.contains(&format!("Old code: {}\n", u64::MAX)),
            "{text}"
        );
    }

    /// ETS statistics a capture did not measure are omitted from the text,
    /// not written as zero.
    #[test]
    fn text_format_omits_unknown_ets_statistics() {
        let mut dump = CrashDump::new("test", "now", "DREAM test");
        dump.ets_tables = vec![EtsTableInfo {
            owner: "<0.42.0>".to_string(),
            name: "unmeasured".to_string(),
            table_type: "set".to_string(),
            object_count: None,
            words: None,
        }];
        let text = crashdump_to_text(&dump);
        assert!(text.contains("Name: unmeasured"), "{text}");
        assert!(!text.contains("Objects:"), "{text}");
        assert!(!text.contains("Words:"), "{text}");
    }

    /// `crashdump_to_text` on a minimal dump (no processes, no modules)
    /// still produces a valid file with the required header and terminator.
    #[test]
    fn text_format_minimal_dump_is_valid() {
        let dump = CrashDump::new("minimal", "2026-01-01T00:00:00Z", "DREAM test");
        let text = crashdump_to_text(&dump);

        assert!(text.starts_with("=erl_crash_dump:0.5\n"), "{text}");
        assert!(text.contains("Slogan: minimal"), "{text}");
        let last = text.lines().rfind(|l| !l.is_empty()).unwrap_or("");
        assert_eq!(last, "=end", "{text}");
    }

    // -------------------------------------------------------------------------
    // erly-crashdump round-trip: crashdump_to_text output must parse without error
    // -------------------------------------------------------------------------

    /// `crashdump_to_text` produces OTP text format that `erly_crashdump::from_bytes`
    /// accepts without errors.
    ///
    /// This is the end-to-end round-trip: DREAM emits a text crash dump in the
    /// format understood by OTP's `crashdump_viewer` and third-party readers
    /// like `erly-crashdump`. If erly-crashdump rejects the output, operators
    /// cannot use standard OTP tooling to inspect DREAM crash dumps.
    ///
    /// ## What erly-crashdump requires (from its `parse_header` source)
    ///
    /// The header parser at `erly-crashdump/src/parse/header.rs` treats the
    /// following as mandatory for a complete dump (returns
    /// `MissingHeaderField` when absent and the dump has an `=end`
    /// terminator):
    ///
    /// - the creation-time line (the first body line),
    /// - `Slogan:` -- crash reason,
    /// - `System version:` -- emulator version string,
    /// - `Calling Thread:` -- the scheduler/thread that triggered the dump.
    ///
    /// `Atoms: N` is optional: readers treat its absence as an unknown count,
    /// so `crashdump_to_text` writes it only when DREAM captured a count and
    /// never fabricates an `Atoms: 0` line.
    #[cfg(test)]
    mod erly_roundtrip {
        use super::*;

        fn dump_with_atom_count() -> CrashDump {
            let mut d = CrashDump::new(
                "Received SIGUSR1",
                "2026-06-07T00:00:00Z",
                "DREAM 0.5.0 [erts-dream] [64-bit]",
            );
            d.atom_count = Some(42);
            d.processes = vec![ProcessInfo {
                pid: "<0.1.0>".to_string(),
                registered_name: Some("init".to_string()),
                state: "Waiting".to_string(),
                spawned_as: Some("erl_init:start/2".to_string()),
                current_function: Some("init:loop/1".to_string()),
                reductions: Some(1000),
                stack_heap_words: Some(233),
                message_queue_len: Some(0),
            }];
            d.modules = vec![ModuleInfo {
                name: "init".to_string(),
                current_size_bytes: Some(4096),
                old_size_bytes: None,
            }];
            d
        }

        /// A count beyond the text format's `u32` is omitted, not rewritten as
        /// `u32::MAX`; the largest representable count is written as is.
        #[test]
        fn crashdump_to_text_omits_an_atom_count_wider_than_u32() {
            let mut dump = dump_with_atom_count();
            dump.atom_count = Some(u64::from(u32::MAX));
            assert!(crashdump_to_text(&dump).contains(&format!("Atoms: {}\n", u32::MAX)));
            dump.atom_count = Some(u64::from(u32::MAX) + 1);
            let text = crashdump_to_text(&dump);
            assert!(!text.contains("Atoms:"), "{text}");
            assert!(erly_crashdump::from_bytes(text.as_bytes()).is_ok());
        }

        /// The `=atoms` body carries the names, in OTP's descending order.
        ///
        /// `erl_crash_dump.c` writes `=atoms` and then calls `dump_atoms`,
        /// which walks `erts_atom_table` from its last index down, one name
        /// per line. `crashdump_viewer:get_atoms1/4` reads them back numbering
        /// from `Atoms:` down to 1, so the last-admitted atom is the first
        /// line. An empty body left the viewer's atom page blank.
        #[test]
        fn crashdump_to_text_writes_the_atom_table_in_otp_order() {
            let mut dump = dump_with_atom_count();
            dump.atom_count = Some(3);
            dump.atoms = vec!["first".into(), "second".into(), "third".into()];

            let text = crashdump_to_text(&dump);
            let body = text
                .split("=atoms\n")
                .nth(1)
                .expect("the =atoms section is present");
            let lines: Vec<&str> = body
                .lines()
                .take_while(|line| !line.starts_with('='))
                .collect();
            assert_eq!(lines, vec!["third", "second", "first"]);

            let cd = erly_crashdump::from_bytes(text.as_bytes())
                .expect("erly-crashdump parses the populated =atoms section");
            let parsed: Vec<&str> = cd.atoms.atoms.iter().map(|a| a.as_str()).collect();
            assert_eq!(parsed, vec!["third", "second", "first"]);

            // A partial capture (fewer rows than the header count) still
            // renders its rows, in the same descending order.
            let mut partial = dump_with_atom_count();
            partial.atom_count = Some(4);
            partial.atoms = vec!["newer".into(), "older".into()];
            let partial_text = crashdump_to_text(&partial);
            let partial_body = partial_text
                .split("=atoms\n")
                .nth(1)
                .expect("the =atoms section is present");
            let partial_lines: Vec<&str> = partial_body
                .lines()
                .take_while(|line| !line.starts_with('='))
                .collect();
            assert_eq!(partial_lines, vec!["older", "newer"]);
            let partial_cd = erly_crashdump::from_bytes(partial_text.as_bytes())
                .expect("erly-crashdump parses the partial =atoms section");
            // The header count must stay the declared 4, not shrink to the
            // two retained rows: OTP Observer numbers the rows from the
            // declared count down (`crashdump_viewer:get_atoms1/4`), so
            // writing `Atoms: 2` would misnumber them.
            assert_eq!(
                partial_cd.header.atom_count,
                Some(4),
                "the partial dump must carry the declared atom count"
            );
            let partial_parsed: Vec<&str> =
                partial_cd.atoms.atoms.iter().map(|a| a.as_str()).collect();
            assert_eq!(partial_parsed, vec!["older", "newer"]);
        }

        /// The full round-trip: `crashdump_to_text` -> `erly_crashdump::from_bytes`.
        ///
        /// Verifies that erly-crashdump accepts DREAM's output without
        /// returning a hard error (`MissingHeaderField`, `SectionShape`,
        /// etc.), and that the fields that DREAM emits round-trip correctly.
        #[test]
        fn crashdump_to_text_round_trips_through_erly_crashdump() {
            let dump = dump_with_atom_count();
            let text = crashdump_to_text(&dump);

            let cd = erly_crashdump::from_bytes(text.as_bytes()).unwrap_or_else(|e| {
                panic!(
                    "erly-crashdump rejected DREAM crashdump_to_text output: {e}\n\
                     ---\n{text}\n---"
                )
            });

            // Header fields that DREAM emits must survive the round-trip
            // exactly: creation line, slogan, system version, and atom count.
            assert_eq!(
                cd.header.created, "2026-06-07T00:00:00Z",
                "creation line must round-trip; got: {:?}",
                cd.header.created
            );
            assert_eq!(
                cd.header.slogan, "Received SIGUSR1",
                "slogan must round-trip; got: {:?}",
                cd.header.slogan
            );
            assert_eq!(
                cd.header.system_version, "DREAM 0.5.0 [erts-dream] [64-bit]",
                "system_version must round-trip; got: {:?}",
                cd.header.system_version
            );
            assert_eq!(
                cd.header.atom_count,
                Some(42),
                "atom_count must round-trip through Atoms: field"
            );

            // The dump must parse as complete (=end marker is present).
            assert!(
                !cd.is_truncated(),
                "DREAM crashdump_to_text must produce a complete (non-truncated) dump"
            );
        }

        /// A minimal dump (no atom_count, no processes, no modules) still
        /// round-trips through erly-crashdump.
        ///
        /// When `atom_count` is `None` and no atoms were captured, the
        /// `Atoms:` line is omitted, which readers treat as an unknown count.
        #[test]
        fn crashdump_to_text_minimal_round_trips_through_erly_crashdump() {
            // Minimal: no atom_count set -> no Atoms: line.
            let dump = CrashDump::new(
                "minimal crash",
                "2026-06-07T00:00:00Z",
                "DREAM test [64-bit]",
            );
            let text = crashdump_to_text(&dump);

            let cd = erly_crashdump::from_bytes(text.as_bytes()).unwrap_or_else(|e| {
                panic!(
                    "erly-crashdump rejected minimal DREAM crashdump_to_text output: {e}\n\
                     ---\n{text}\n---"
                )
            });

            assert!(
                cd.header.slogan.contains("minimal crash"),
                "minimal dump slogan must round-trip; got: {:?}",
                cd.header.slogan
            );
            assert!(!text.contains("\nAtoms:"), "{text}");

            // Captured atom rows still render without a known total.
            let mut with_rows = dump.clone();
            with_rows.atoms = vec!["only_row".to_string()];
            let rows_text = crashdump_to_text(&with_rows);
            assert!(!rows_text.contains("\nAtoms:"), "{rows_text}");
            assert!(rows_text.contains("=atoms\nonly_row\n"), "{rows_text}");
            assert_eq!(
                cd.header.atom_count, None,
                "an unknown atom count must not be written as Atoms: 0"
            );
            assert!(!cd.is_truncated(), "minimal dump must not be truncated");
        }

        /// The `=proc:<Pid>` section round-trips: erly-crashdump parses the
        /// process and recovers the fields DREAM emits (state, registered name,
        /// reductions, heap size, message-queue length).
        #[test]
        fn crashdump_to_text_proc_section_round_trips() {
            let dump = dump_with_atom_count();
            let text = crashdump_to_text(&dump);

            let cd = erly_crashdump::from_bytes(text.as_bytes())
                .expect("crashdump_to_text must produce erly-parseable output");

            assert_eq!(
                cd.processes.processes.len(),
                1,
                "one process must appear in the erly parse; got {}",
                cd.processes.processes.len()
            );
            let proc = &cd.processes.processes[0];
            assert_eq!(
                format!("<0.{}.{}>", proc.pid.id(), proc.pid.serial()),
                "<0.1.0>",
                "the parsed pid must round-trip"
            );
            assert_eq!(proc.state, ProcessState::Waiting, "state must round-trip");
            assert_eq!(
                proc.registered_name.as_ref().map(|a| a.as_str()),
                Some("init"),
                "registered_name must round-trip via erly; got: {:?}",
                proc.registered_name
            );
            assert_eq!(proc.reductions, Some(1000), "reductions must round-trip");
            assert_eq!(
                proc.heap_total_words,
                Some(233),
                "heap_total_words must round-trip"
            );
            assert_eq!(
                proc.message_queue_length,
                Some(0),
                "message_queue_length must round-trip"
            );
        }

        /// The `=mod:<name>` section round-trips through erly-crashdump.
        #[test]
        fn crashdump_to_text_mod_section_round_trips() {
            let dump = dump_with_atom_count();
            let text = crashdump_to_text(&dump);

            let cd = erly_crashdump::from_bytes(text.as_bytes())
                .expect("crashdump_to_text must produce erly-parseable output");

            assert_eq!(
                cd.loaded_modules.modules.len(),
                1,
                "one module must appear in the erly parse; got {}",
                cd.loaded_modules.modules.len()
            );
            let module = &cd.loaded_modules.modules[0];
            assert_eq!(
                module.module.as_str(),
                "init",
                "module name must round-trip; got: {:?}",
                module.module
            );
            assert_eq!(
                module.current_code_size, 4096,
                "current_code_size must round-trip"
            );
        }
    }

    // -------------------------------------------------------------------------
    // Producer fidelity: DREAM model -> encoder -> reader round-trip
    // -------------------------------------------------------------------------

    /// The producer path -- DREAM's owned [`CrashDump`] mapped through the erly
    /// builder and `erly_crashdump::encode::encode` -- round-trips the fields
    /// these tests select: for each section (header, processes, modules, ETS,
    /// distribution, ports, and memory) the reader recovers the checked values
    /// with what DREAM put into the model. The fence checks selected fields,
    /// not everything the dump emits; the creation timestamp, for example, is
    /// written but not compared here.
    ///
    /// This is the regression fence that replaces the old emitter-vs-encoder
    /// comparison. `crashdump_to_text` *is* the encoder now (it builds an
    /// `erly_crashdump::CrashDump` via the producer builder and hands it to
    /// `encode`), so the meaningful proof is no longer "two emitters agree" but
    /// "the encoded text the producer emits parses back to the producer's own
    /// values." When the encoder's input could only come from the reader, this
    /// round-trip was impossible to write; the producer builder closed that gap.
    mod fence {
        use super::*;

        /// `crashdump_to_text` output parses cleanly and recovers DREAM's source field
        /// values across the header, processes, modules, ETS, and distribution
        /// sections the producer mapped.
        #[test]
        fn producer_round_trips_through_reader() {
            let dump = representative_dump();
            let text = crashdump_to_text(&dump);
            let cd = erly_crashdump::from_bytes(text.as_bytes()).unwrap_or_else(|e| {
                panic!("crashdump_to_text output must parse: {e}\n---\n{text}\n---")
            });

            // Header: the values DREAM supplied survive the round-trip.
            assert_eq!(cd.header.dump_version, "0.5");
            assert_eq!(cd.header.slogan, dump.slogan);
            assert_eq!(cd.header.system_version, dump.system_version);
            assert_eq!(cd.header.atom_count.map(u64::from), dump.atom_count);
            assert_eq!(cd.header.triggering_thread, "scheduler:1");
            assert!(!cd.is_truncated());

            // Processes: count and populated diagnostic fields.
            assert_eq!(cd.processes.processes.len(), dump.processes.len());
            let p0 = &cd.processes.processes[0];
            let src0 = &dump.processes[0];
            assert_eq!(format!("<0.{}.{}>", p0.pid.id(), p0.pid.serial()), src0.pid);
            assert_eq!(
                p0.registered_name.as_ref().map(|a| a.as_str()),
                src0.registered_name.as_deref()
            );
            assert_eq!(p0.state, ProcessState::Running);
            assert_eq!(
                p0.message_queue_length.map(u64::from),
                src0.message_queue_len
            );
            assert_eq!(p0.reductions, src0.reductions);
            assert_eq!(p0.heap_total_words, src0.stack_heap_words);
            let mfa = p0.spawned_as.as_ref().expect("spawned_as survives");
            assert_eq!(mfa.module.as_str(), "acceptance");
            assert_eq!(mfa.function.as_str(), "init");
            assert!(matches!(mfa.args, MfaArgsKind::Arity(1)));
            let current = p0.current_call.as_ref().expect("current_call survives");
            assert_eq!(current.module.as_str(), "acceptance");
            assert_eq!(current.function.as_str(), "loop");
            assert!(matches!(current.args, MfaArgsKind::Arity(1)));

            // Loaded modules: name + current size from DREAM's ModuleInfo.
            assert_eq!(cd.loaded_modules.modules.len(), dump.modules.len());
            let m = &cd.loaded_modules.modules[0];
            assert_eq!(m.module.as_str(), dump.modules[0].name);
            assert_eq!(
                m.current_code_size,
                dump.modules[0].current_size_bytes.unwrap()
            );

            // ETS: owner, name, type, object count, and word count round-trip.
            // The encoder emits `Words: <word count>` (saturating) and the
            // reader multiplies by the 8-byte word size, so the parsed
            // `memory_bytes` equals DREAM's source word count times 8.
            assert_eq!(cd.ets_tables.tables.len(), dump.ets_tables.len());
            let t = &cd.ets_tables.tables[0];
            let src_ets = &dump.ets_tables[0];
            assert_eq!(
                t.owner.as_ref().map(fmt_pid_for_test),
                Some(src_ets.owner.clone()),
                "the table owner must round-trip"
            );
            assert_eq!(
                t.registered_name.as_ref().map(|a| a.as_str()),
                Some(src_ets.name.as_str())
            );
            assert_eq!(t.table_type, src_ets.table_type);
            assert_eq!(t.size, src_ets.object_count);
            assert_eq!(t.memory_bytes, src_ets.words.map(|words| words * 8));

            // Distribution: the local node name survives; the visible peer is
            // bucketed by its visibility string.
            let node = dump.node.as_ref().unwrap();
            assert_eq!(
                cd.distribution.local_node.as_ref().map(|n| n.as_str()),
                Some(node.name.as_str())
            );
            assert!(
                cd.distribution
                    .visible_nodes
                    .iter()
                    .any(|n| n.as_str() == node.peers[0].name),
                "visible peer must round-trip"
            );

            // Ports: both `=port:<Id>` blocks parse, and the
            // fields DREAM populated (connected pid, driver name, slot, I/O
            // counters, binary flag) survive the round-trip.
            assert_eq!(
                cd.ports.ports.len(),
                dump.ports.len(),
                "every port block must parse; got {}",
                cd.ports.ports.len()
            );
            let spawn = &cd.ports.ports[0];
            let src_spawn = &dump.ports[0];
            // The emitter normalizes port ids to local `#Port<0.N>` shape, so
            // the source id's node component (`dream@host`) is dropped by
            // design and only the numeric id survives the round-trip.
            assert_eq!(spawn.port.id(), 3, "port id must round-trip");
            assert_eq!(
                spawn.connected_pid.as_ref().map(fmt_pid_for_test),
                src_spawn.connected_pid.clone(),
                "connected pid must round-trip"
            );
            assert_eq!(spawn.driver, "/bin/cat", "driver name must round-trip");
            assert_eq!(spawn.slot, src_spawn.slot, "slot must round-trip");
            assert_eq!(
                spawn.input_bytes, src_spawn.input_bytes,
                "input bytes must round-trip"
            );
            assert_eq!(
                spawn.output_bytes, src_spawn.output_bytes,
                "output bytes must round-trip"
            );
            assert_eq!(
                spawn.queue_bytes, src_spawn.queue_bytes,
                "queue bytes must round-trip"
            );
            assert!(
                spawn.state.flags.contains(&PortFlag::Connected),
                "an owned port carries CONNECTED; got {:?}",
                spawn.state.flags
            );
            assert!(
                spawn.state.flags.contains(&PortFlag::BinaryIo),
                "a binary-mode port carries BINARY_IO; got {:?}",
                spawn.state.flags
            );
            let ram = &cd.ports.ports[1];
            assert_eq!(ram.driver, "ram_file_drv", "ram_file driver round-trips");
            assert!(
                !ram.state.flags.contains(&PortFlag::BinaryIo),
                "a non-binary port must not carry BINARY_IO"
            );

            // The driver line must carry a tag OTP's
            // crashdump_viewer:get_portinfo/2 recognizes ("external process"
            // / "linked-in driver" / "forker process" / ...), else the viewer
            // logs it `unexpected` and drops the driver name. erly's reader
            // keys off the generic `Port controls ` prefix, so the round-trip
            // asserts above cannot catch a mis-tagged head; guard the raw
            // emitted text directly.
            assert!(
                text.contains("Port controls external process: /bin/cat"),
                "port driver line must use a get_portinfo-recognized tag; got:\n{text}"
            );
            assert!(
                !text.contains("Port controls driver:"),
                "the unrecognized `Port controls driver:` tag must not be emitted"
            );

            // Memory: the keys DREAM reports round-trip; the untracked keys are
            // absent (not fabricated as zero).
            let src_mem = dump.memory.as_ref().unwrap();
            assert_eq!(
                cd.memory.processes, src_mem.processes,
                "processes memory must round-trip"
            );
            assert_eq!(cd.memory.code, src_mem.code, "code memory must round-trip");
            assert_eq!(
                cd.memory.total, None,
                "the fixture leaves total unset, so it must stay absent through the round-trip"
            );
            assert_eq!(
                cd.memory.system, None,
                "the fixture leaves system memory unset, so it must stay absent"
            );
            assert_eq!(
                cd.memory.binary, None,
                "the fixture leaves binary memory unset, so it must stay absent"
            );
            assert_eq!(
                cd.memory.atom, None,
                "the fixture leaves atom memory unset, so it must stay absent"
            );
        }

        /// The erly reader formats a parsed pid back to DREAM's `<0.id.serial>`
        /// display shape so `connected_pid` can be compared to the source
        /// string.
        fn fmt_pid_for_test(pid: &erly_symbols::Pid) -> String {
            format!("<0.{}.{}>", pid.id(), pid.serial())
        }

        /// A `=memory` section with only the keys DREAM tracks still parses,
        /// and the encoder omits the untracked keys entirely (no `total: 0`).
        #[test]
        fn memory_section_omits_untracked_keys() {
            let mut dump = CrashDump::new("x", "now", "DREAM test");
            dump.memory = Some(MemoryStats {
                processes: Some(8_192),
                code: Some(1_024),
                ..MemoryStats::default()
            });
            let text = crashdump_to_text(&dump);

            // The `=memory` section renders exactly the reported keys, in the
            // writer's fixed order, and nothing else.
            let memory_section: Vec<&str> = text
                .split("=memory\n")
                .nth(1)
                .expect("memory section must render")
                .lines()
                .take_while(|line| !line.starts_with('='))
                .collect();
            assert_eq!(
                memory_section,
                vec!["processes: 8192", "code: 1024"],
                "the memory section must carry exactly the tracked keys:\n{text}"
            );

            let cd =
                erly_crashdump::from_bytes(text.as_bytes()).expect("memory section must parse");
            assert_eq!(cd.memory.processes, Some(8_192));
            assert_eq!(cd.memory.code, Some(1_024));
            assert_eq!(cd.memory.total, None);
        }

        /// A port whose id string is malformed is dropped rather than emitted as
        /// a broken `=port:` heading (no fabrication), and the remaining ports
        /// keep their driver backing aligned.
        #[test]
        fn unparseable_port_id_is_dropped() {
            let mut dump = CrashDump::new("x", "now", "DREAM test");
            dump.ports = vec![
                PortInfo {
                    id: "not-a-port".to_string(),
                    slot: Some(1),
                    connected_pid: Some("<0.1.0>".to_string()),
                    name: Some("dropped".to_string()),
                    binary_mode: false,
                    input_bytes: None,
                    output_bytes: None,
                    queue_bytes: None,
                },
                PortInfo {
                    id: "#Port<dream@host.2>".to_string(),
                    slot: Some(2),
                    connected_pid: Some("<0.1.0>".to_string()),
                    name: Some("kept".to_string()),
                    binary_mode: false,
                    input_bytes: None,
                    output_bytes: None,
                    queue_bytes: None,
                },
            ];
            let text = crashdump_to_text(&dump);
            let cd = erly_crashdump::from_bytes(text.as_bytes())
                .expect("crashdump_to_text output must parse");
            assert_eq!(
                cd.ports.ports.len(),
                1,
                "the port with an unparseable id must be dropped"
            );
            assert_eq!(
                cd.ports.ports[0].driver, "kept",
                "the surviving port keeps its own driver name (backing stays aligned)"
            );
        }

        /// A node with no distribution maps to the `=no_distribution` sentinel,
        /// which round-trips as `no_distribution`.
        #[test]
        fn absent_node_round_trips_as_no_distribution() {
            let dump = CrashDump::new("boot crash", "now", "DREAM test");
            assert!(dump.node.is_none());
            let text = crashdump_to_text(&dump);
            let cd = erly_crashdump::from_bytes(text.as_bytes())
                .expect("crashdump_to_text output must parse");
            assert!(cd.distribution.no_distribution);
        }

        /// An MFA whose atoms contain a colon cannot be split reliably, so it
        /// is omitted instead of being reported under the wrong module.
        #[test]
        fn ambiguous_mfa_is_dropped() {
            assert!(parse_mfa("a:b:c/1").is_none());
            let mfa = parse_mfa("lists:map/2").expect("plain mfa parses");
            assert_eq!(mfa.module.as_str(), "lists");
            assert_eq!(mfa.function.as_str(), "map");
        }

        /// A process whose pid string is malformed is dropped rather than
        /// emitted as a broken `=proc:` section (no fabrication).
        #[test]
        fn unparseable_pid_is_dropped() {
            let mut dump = CrashDump::new("x", "now", "DREAM test");
            dump.processes = vec![ProcessInfo {
                pid: "not-a-pid".to_string(),
                registered_name: None,
                state: "Waiting".to_string(),
                spawned_as: None,
                current_function: None,
                reductions: None,
                stack_heap_words: None,
                message_queue_len: None,
            }];
            let text = crashdump_to_text(&dump);
            let cd = erly_crashdump::from_bytes(text.as_bytes())
                .expect("crashdump_to_text output must parse");
            assert!(
                cd.processes.processes.is_empty(),
                "a process with an unparseable pid must not be emitted"
            );
        }
    }

    fn dump_with_tables(count: usize) -> CrashDump {
        let mut dump = CrashDump::new("x", "now", "DREAM test");
        dump.ets_tables = (0..count)
            .map(|i| EtsTableInfo {
                owner: "<0.42.0>".to_string(),
                name: format!("t{i}"),
                table_type: "set".to_string(),
                object_count: Some(1),
                words: Some(8),
            })
            .collect();
        dump
    }

    fn truncation_reasons(value: &serde_json::Value) -> Vec<&str> {
        value["truncations"]
            .as_array()
            .map(|markers| {
                markers
                    .iter()
                    .filter_map(|m| m["reason"].as_str())
                    .collect()
            })
            .unwrap_or_default()
    }

    #[test]
    fn full_query_honours_an_explicit_item_limit() {
        let dump = dump_with_tables(3);
        let value = query_crashdump_value(&dump, SnapshotTier::Full, &[], Some(1));
        assert_eq!(value["ets_tables"].as_array().map(Vec::len), Some(1));
        assert_eq!(truncation_reasons(&value), ["section_ets_tables_max_items"]);
        // The rest of the full dump is still present.
        assert_eq!(value["system_version"], "DREAM test");

        let unbounded = query_crashdump_value(&dump, SnapshotTier::Full, &[], None);
        assert_eq!(unbounded["ets_tables"].as_array().map(Vec::len), Some(3));
        assert!(unbounded.get("truncations").is_none());

        // Atoms count toward the full-tier bound too.
        let mut dump = dump_with_tables(0);
        dump.atoms = vec!["a".to_string(), "b".to_string()];
        let value = query_crashdump_value(&dump, SnapshotTier::Full, &[], Some(1));
        assert_eq!(value["atoms"], serde_json::json!(["a"]));
        assert_eq!(truncation_reasons(&value), ["section_atoms_max_items"]);
    }

    #[test]
    fn ets_section_alias_reports_its_truncation() {
        let dump = dump_with_tables(3);
        for name in ["ets", "ets_tables"] {
            let value =
                query_crashdump_value(&dump, SnapshotTier::Section, &[name.to_string()], Some(2));
            assert_eq!(
                value["ets_tables"].as_array().map(Vec::len),
                Some(2),
                "{name}"
            );
            assert_eq!(
                truncation_reasons(&value),
                ["section_ets_tables_max_items"],
                "{name}"
            );
        }
    }
}
