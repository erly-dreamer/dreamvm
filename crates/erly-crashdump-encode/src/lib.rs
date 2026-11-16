//! Encode a [`CrashDump`] to OTP's `erl_crash.dump` text format.
//!
//! This is the write direction over the data model [`erly_crashdump`]
//! reads: it takes a snapshot of VM state and serialises it to the OTP
//! text format that crash-dump viewers (`crashdump_viewer`, `observer`)
//! and [`erly_crashdump`] itself consume.
//!
//! ## Quick start
//!
//! The encoder is the inverse of the reader, so a dump round-trips
//! through both directions:
//!
//! ```
//! let bytes = b"=erl_crash_dump:0.5\n\
//!     Mon Jan  1 00:00:00 2025\n\
//!     Slogan: test\n\
//!     System version: Erlang/OTP 28\n\
//!     Atoms: 1\n\
//!     Calling Thread: scheduler:1\n\
//!     =no_distribution\n\
//!     =atoms\n\
//!     ok\n\
//!     =end\n";
//! let dump = erly_crashdump::from_bytes(bytes).unwrap();
//! let text = erly_crashdump_encode::encode(&dump);
//! let again = erly_crashdump::from_bytes(text.as_bytes()).unwrap();
//! assert_eq!(again.header.slogan, "test");
//! assert_eq!(again.atoms.atoms.len(), 1);
//! assert!(!again.is_truncated());
//! ```
//!
//! ## Background
//!
//! When a BEAM VM terminates abnormally it writes an `erl_crash.dump`
//! text file describing the state at crash time, so post-mortem tooling
//! can read it back. The VM builds a snapshot of its process table,
//! ports, ETS tables, memory counters, schedulers, distribution links,
//! loaded modules, and atom table, then renders the OTP text format
//! section by section.
//!
//! Atom-table entries follow OTP's `%T` rendering exactly. Names that satisfy
//! the emulator's ASCII/Latin-1 bare-atom predicate stay unquoted; every other
//! name gets surrounding single quotes with OTP's quote, backslash, control,
//! octal, and UTF-8 handling.
//!
//! If you are coming from Rust and have not worked with Erlang crash
//! dumps: this crate does the rendering step only. The host runtime (a
//! real BEAM VM, or a BEAM-compatible VM such as DREAM) builds the
//! [`CrashDump`] from its live state at crash time and passes it to
//! [`encode`]; the returned [`String`] is what gets written to disk as
//! `erl_crash.dump`. The output matches the section order and line
//! shapes OTP's emulator emits, so it parses back through the reader
//! and renders correctly in `crashdump_viewer`.
//!
//! ## Main entry points
//!
//! - [`encode`] - render a [`CrashDump`] to the OTP `erl_crash.dump`
//!   text format. The output opens with `=erl_crash_dump:<version>` and
//!   closes with `=end`, unless the source dump is flagged truncated.
//! - [`encode_binary_body`] - encode raw bytes as a `=binary:<HexAddr>`
//!   section body line, for hosts that emit refc-binary contents.
//!
//! ## Related crates
//!
//! - [`erly_crashdump`] - the reader this crate is the inverse of. Both
//!   directions share one `CrashDump` data model.
//! - [`erly_symbols`] - the identity types (`Pid`, `Port`,
//!   `MonitorTarget`) carried by a dump.
//!
//! ## Runtime stance and limitations
//!
//! Sans-io: no sockets, no runtime, no threads, no logging. [`encode`]
//! is a pure function over the reader's data model; the file-write edge
//! (`std::fs::write`) is a one-line caller concern and stays out of
//! the core.
//!
//! The `serde` feature (off by default) pulls the matching feature on
//! [`erly_crashdump`] and [`erly_symbols`] so borrowed projections
//! round-trip; this crate adds no serde-derived types of its own.
//!
//! The crate emits the summary sections a crashing VM needs for a
//! usable triage view (header, memory, processes, ports, ETS,
//! schedulers, distribution, loaded modules, atoms). The term-decoded
//! sections (process heaps, mailboxes, dictionaries, persistent terms,
//! binaries) are not emitted; a host that needs them emits that text
//! directly.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

use std::fmt::Write as _;

use base64::Engine as _;
use erly_crashdump::{
    EtsTableEntry, LoadedModuleEntry, MemoryInfo, MfaArgs, MfaArgsKind, PortEntry, PortFlag,
    PortState, ProcessEntry, ProcessState, SavedCall, VHeapUnused,
};
use erly_symbols::{MonitorTarget, Pid, Port};

/// The parsed dump this crate renders. Re-exported from `erly-crashdump`
/// because [`encode`] takes one: a caller should not need a direct
/// dependency on the parser crate purely to spell the encoder's argument.
pub use erly_crashdump::CrashDump;

/// Encode a [`CrashDump`] to the OTP `erl_crash.dump` text format.
///
/// The output opens with the source dump's `=erl_crash_dump:<version>`
/// header line and ends with the `=end` marker when the source dump
/// is not flagged truncated; a truncated dump is rendered without
/// `=end` so the round-trip preserves the truncation bit
/// ([`CrashDump::is_truncated`]).
///
/// Sections are emitted in OTP's canonical order: header, memory,
/// per-process (`=proc:<Pid>`), per-port (`=port:<Id>`),
/// per-ETS-table (`=ets:<Pid>`), per-scheduler (`=scheduler:<N>`),
/// distribution (`=node` / `=visible_node` / `=hidden_node` /
/// `=not_connected` / `=no_distribution`), loaded modules
/// (`=loaded_modules` + `=mod:<Name>`), and atoms (`=atoms`), then
/// `=end`.
///
/// This function never panics; it renders any [`CrashDump`] value.
pub fn encode(dump: &CrashDump<'_>) -> String {
    let mut out = String::with_capacity(4096);

    encode_header(&mut out, dump);
    encode_memory(&mut out, &dump.memory);

    for proc in &dump.processes.processes {
        encode_process(&mut out, proc);
    }
    for port in &dump.ports.ports {
        encode_port(&mut out, port);
    }
    for table in &dump.ets_tables.tables {
        encode_ets(&mut out, table);
    }
    encode_schedulers(&mut out, dump);
    encode_distribution(&mut out, dump);
    encode_loaded_modules(&mut out, dump);
    encode_atoms(&mut out, dump);

    // `=end` is the termination sentinel (erl_crash_dump.c:693). A
    // truncated source dump never wrote it; preserve that so the
    // round-trip recovers `is_truncated()`.
    if !dump.is_truncated() {
        out.push_str("=end\n");
    }

    out
}

/// Encode the `=erl_crash_dump` header section.
///
/// Mirrors `erl_crash_dump.c::erl_crash_dump_v`: the version line carries
/// the creation timestamp on its tail (`=erl_crash_dump:<version>\n<ctime>`),
/// then `Slogan:` (593), `System version:` (597), `Taints:` (600),
/// `Atoms:` (602), and `Calling Thread:` (606).
fn encode_header(out: &mut String, dump: &CrashDump<'_>) {
    let h = &dump.header;
    // Header tag + creation time. OTP emits `=erl_crash_dump:0.5\n`
    // immediately followed by ctime() output (which itself ends in `\n`).
    let _ = writeln!(out, "=erl_crash_dump:{}", h.dump_version);
    out.push_str(&h.created);
    out.push('\n');
    // Slogan may be multi-line; the reader rejoins continuation lines.
    let _ = writeln!(out, "Slogan: {}", h.slogan);
    let _ = writeln!(out, "System version: {}", h.system_version);
    if let Some(taints) = &h.taints {
        let _ = writeln!(out, "Taints: {taints}");
    }
    let _ = writeln!(out, "Atoms: {}", h.atom_count);
    let _ = writeln!(out, "Calling Thread: {}", h.triggering_thread);
}

/// Encode the `=memory` section (erl_alloc.c:2530-2532: `%T: %bpu`).
///
/// Only the keys present (`Some`) are emitted, then the `other` tail in
/// source order, matching the reader's `MemoryInfo` projection.
fn encode_memory(out: &mut String, mem: &MemoryInfo) {
    out.push_str("=memory\n");
    let typed: [(&str, Option<u64>); 9] = [
        ("total", mem.total),
        ("processes", mem.processes),
        ("processes_used", mem.processes_used),
        ("system", mem.system),
        ("atom", mem.atom),
        ("atom_used", mem.atom_used),
        ("binary", mem.binary),
        ("code", mem.code),
        ("ets", mem.ets),
    ];
    for (key, val) in typed {
        if let Some(v) = val {
            let _ = writeln!(out, "{key}: {v}");
        }
    }
    for (key, v) in &mem.other {
        let _ = writeln!(out, "{key}: {v}");
    }
}

/// Encode one `=proc:<Pid>` section.
///
/// Header `=proc:%T` (break.c:247). Body lines per break.c: `State:`
/// (250), `Name:` (285), `Spawned as:` (290), `Last scheduled in for:`
/// / `Current call:` (295-305), `Spawned by:` (307),
/// `Message queue length:` (317), heap-fragment lines (340-342),
/// `Last calls:` (348-367), `Link list:` (372), `Reductions:` (390),
/// `Stack+heap:` (392), `OldHeap:` (393), `Heap unused:` (395),
/// `OldHeap unused:` (396), `BinVHeap:` (398), `OldBinVHeap:` (399),
/// binary-vheap-unused lines (400-407), `Memory:` (408),
/// `Internal State:` (423). The reader keys off the exact `Key: Value`
/// text, so the spelling here must match OTP token-for-token.
fn encode_process(out: &mut String, proc: &ProcessEntry<'_>) {
    out.push_str("=proc:");
    write_pid(out, &proc.pid);
    out.push('\n');
    let _ = writeln!(out, "State: {}", process_state_text(&proc.state));
    if let Some(name) = &proc.registered_name {
        let _ = writeln!(out, "Name: {}", name.as_str());
    }
    if let Some(mfa) = &proc.spawned_as {
        out.push_str("Spawned as: ");
        write_mfa(out, mfa);
        out.push('\n');
    }
    if let Some(mfa) = &proc.last_scheduled_in_for {
        out.push_str("Last scheduled in for: ");
        write_mfa(out, mfa);
        out.push('\n');
    }
    if let Some(mfa) = &proc.current_call {
        out.push_str("Current call: ");
        write_mfa(out, mfa);
        out.push('\n');
    }
    if let Some(spawned_by) = &proc.spawned_by {
        let _ = writeln!(out, "Spawned by: {spawned_by}");
    }
    if let Some(value) = proc.message_queue_length {
        let _ = writeln!(out, "Message queue length: {value}");
    }
    if let Some(count) = proc.heap_fragment_count {
        let _ = writeln!(out, "Number of heap fragments: {count}");
    }
    if let Some(words) = proc.heap_fragment_data {
        let _ = writeln!(out, "Heap fragment data: {words}");
    }
    if !proc.last_calls.is_empty() {
        out.push_str("Last calls: ");
        for (index, call) in proc.last_calls.iter().enumerate() {
            if index != 0 {
                out.push(' ');
            }
            write_saved_call(out, call);
        }
        out.push('\n');
    }
    encode_link_list(out, &proc.links, &proc.monitors);
    if let Some(value) = proc.reductions {
        let _ = writeln!(out, "Reductions: {value}");
    }
    if let Some(value) = proc.heap_total_words {
        let _ = writeln!(out, "Stack+heap: {value}");
    }
    if let Some(old) = proc.old_heap_words {
        let _ = writeln!(out, "OldHeap: {old}");
    }
    if let Some(unused) = proc.heap_unused {
        let _ = writeln!(out, "Heap unused: {unused}");
    }
    if let Some(unused) = proc.old_heap_unused {
        let _ = writeln!(out, "OldHeap unused: {unused}");
    }
    if let Some(v) = proc.bin_vheap {
        let _ = writeln!(out, "BinVHeap: {v}");
    }
    if let Some(v) = proc.old_bin_vheap {
        let _ = writeln!(out, "OldBinVHeap: {v}");
    }
    if let Some(unused) = proc.bin_vheap_unused {
        let _ = writeln!(out, "BinVHeap unused: {}", fmt_vheap_unused(unused));
    }
    if let Some(unused) = proc.old_bin_vheap_unused {
        let _ = writeln!(out, "OldBinVHeap unused: {}", fmt_vheap_unused(unused));
    }
    if let Some(mem) = proc.memory_bytes {
        let _ = writeln!(out, "Memory: {mem}");
    }
    if let Some(pc) = &proc.program_counter {
        let _ = writeln!(out, "Program counter: {pc}");
    }
    if let Some(internal) = &proc.internal_state {
        let _ = writeln!(out, "Internal State: {internal}");
    }
}

fn write_mfa(out: &mut String, mfa: &MfaArgs<'_>) {
    let _ = write!(out, "{}:{}", mfa.module.as_str(), mfa.function.as_str());
    match &mfa.args {
        // OTP emits `mod:fun/arity`; the reader's `parse_mfa` recovers
        // `Arity` from `/N`.
        MfaArgsKind::Arity(n) => {
            let _ = write!(out, "/{n}");
        }
        MfaArgsKind::Source(source) => out.push_str(source),
    }
}

fn write_saved_call(out: &mut String, call: &SavedCall<'_>) {
    match call {
        SavedCall::Send => out.push_str("send"),
        SavedCall::Receive => out.push_str("'receive'"),
        SavedCall::Timeout => out.push_str("timeout"),
        SavedCall::Mfa(mfa) => write_mfa(out, mfa),
        SavedCall::Other(value) => out.push_str(value),
    }
}

fn fmt_vheap_unused(unused: VHeapUnused) -> String {
    match unused {
        VHeapUnused::Words(words) => words.to_string(),
        VHeapUnused::Overflow => "overflow".to_string(),
    }
}

/// Encode the `Link list:` line.
///
/// OTP emits links and monitors in one bracketed list (break.c:372).
/// Plain pids render as `<0.id.serial>`; pid monitors as
/// `{to,<pid>,#Ref<0.0.0.0>}`; named monitors as
/// `{to,{Name,nonode@nohost},#Ref<0.0.0.0>}` (break.c:220, the
/// `ERTS_ML_FLG_NAME` shape). The reference is a placeholder: the dump
/// does carry a real ref, but the reader discards it (it keys only on
/// the `to`/`from` and pid/name shape), so a synthetic `#Ref<0.0.0.0>`
/// round-trips identically. An empty list is omitted entirely, matching
/// the reader's "no Link list line -> empty links/monitors".
fn encode_link_list(out: &mut String, links: &[Pid], monitors: &[MonitorTarget]) {
    if links.is_empty() && monitors.is_empty() {
        return;
    }
    out.push_str("Link list: [");
    let mut first = true;
    for pid in links {
        write_separator(out, &mut first, ", ");
        write_pid(out, pid);
    }
    for mon in monitors {
        write_separator(out, &mut first, ", ");
        match mon {
            MonitorTarget::Pid(pid) => {
                out.push_str("{to,");
                write_pid(out, pid);
                out.push_str(",#Ref<0.0.0.0>}");
            }
            MonitorTarget::Name(name) => {
                let _ = write!(
                    out,
                    "{{to,{{{},nonode@nohost}},#Ref<0.0.0.0>}}",
                    name.as_str()
                );
            }
        }
    }
    out.push_str("]\n");
}

/// Encode one `=port:<Id>` section.
///
/// Header `=port:#Port<0.id>`. Body per io.c `dump_port`: `State:`,
/// `Connected:`, `Links:` (space-separated pids),
/// `Registered as:`, `Slot:`, `Input:`, `Output:`, `Queue:`,
/// `Port controls <desc>: <driver>` (the driver-name line the reader
/// keys off via the `Port controls ` prefix).
fn encode_port(out: &mut String, port: &PortEntry<'_>) {
    out.push_str("=port:");
    write_port(out, &port.port);
    out.push('\n');
    out.push_str("State: ");
    write_port_state(out, &port.state);
    out.push('\n');
    if let Some(pid) = &port.connected_pid {
        out.push_str("Connected: ");
        write_pid(out, pid);
        out.push('\n');
    }
    if !port.links.is_empty() {
        out.push_str("Links: ");
        write_pid_list_space(out, &port.links);
        out.push('\n');
    }
    if let Some(tf) = port.task_flags {
        let _ = writeln!(out, "Task Flags: {tf}");
    }
    if let Some(slot) = port.slot {
        let _ = writeln!(out, "Slot: {slot}");
    }
    if !port.monitors.is_empty() {
        out.push_str("Monitors: ");
        write_pid_list_space(out, &port.monitors);
        out.push('\n');
    }
    if !port.suspended.is_empty() {
        out.push_str("Suspended: ");
        write_pid_list_space(out, &port.suspended);
        out.push('\n');
    }
    if let Some(name) = &port.registered_name {
        let _ = writeln!(out, "Registered as: {}", name.as_str());
    }
    if let Some(v) = port.input_bytes {
        let _ = writeln!(out, "Input: {v}");
    }
    if let Some(v) = port.output_bytes {
        let _ = writeln!(out, "Output: {v}");
    }
    if let Some(v) = port.queue_bytes {
        let _ = writeln!(out, "Queue: {v}");
    }
    if let Some(d) = port.port_data {
        let _ = writeln!(out, "Port Data: {d}");
    }
    // Driver name: the reader extracts it from a `Port controls <desc>:`
    // line. The head must match a tag the real OTP
    // `crashdump_viewer:get_portinfo/2` recognizes, else the viewer logs
    // it `unexpected` and drops the name line. io.c `dump_port` emits
    // `Port controls external process: <name>` for a spawn/OS port (the
    // main kind DREAM populates); `linked-in driver` / `forker process`
    // are the other erts tags. erly's `PortEntry` carries no port-kind
    // discriminator, so we emit the `external process` tag. The reader
    // keys off the generic `Port controls ` prefix, so the driver name
    // still round-trips.
    if !port.driver.is_empty() {
        let _ = writeln!(out, "Port controls external process: {}", port.driver);
    }
}

/// Encode one `=ets:<Pid>` section.
///
/// Header `=ets:%T` (erl_db.c:5669, the owner pid). Body per erl_db.c:
/// `Table:` (5640), `Name:` (5641), `Objects:` (5645), `Words:` (5646),
/// `Type:` (5651), `Protection:` (5652), `Compressed:` (5653),
/// `Write Concurrency:` (5654), `Read Concurrency:` (5655); hash-table
/// stats per erl_db_hash.c (`Buckets:`, `Chain Length *:`, `Fixed:`).
///
/// The reader stores ETS memory as `Words * 8`; we emit `Words:` by
/// dividing back so the round-trip recovers `memory_bytes`.
fn encode_ets(out: &mut String, table: &EtsTableEntry<'_>) {
    out.push_str("=ets:");
    if let Some(owner) = &table.owner {
        write_pid(out, owner);
    } else {
        // erl_db.c:5669 always prints the owner pid in the section tag;
        // a table with no recorded owner falls back to the canonical
        // local sentinel so the section still parses.
        out.push_str("<0.0.0>");
    }
    out.push('\n');
    if let Some(id) = &table.table_id {
        let _ = writeln!(out, "Table: {id}");
    }
    if let Some(name) = &table.registered_name {
        let _ = writeln!(out, "Name: {}", name.as_str());
    }
    let _ = writeln!(out, "Objects: {}", table.size);
    // The reader multiplies `Words:` by 8 (BEAM word size). Real BEAM
    // dumps are word-aligned; synthetic inputs that are not aligned are
    // rounded up so the encoded word count does not under-report memory.
    let _ = writeln!(out, "Words: {}", table.memory_bytes.div_ceil(8));
    if !table.table_type.is_empty() {
        let _ = writeln!(out, "Type: {}", table.table_type);
    }
    if !table.protection.is_empty() {
        let _ = writeln!(out, "Protection: {}", table.protection);
    }
    if let Some(b) = table.buckets {
        let _ = writeln!(out, "Buckets: {b}");
    }
    if let Some(v) = table.chain_length_avg {
        let _ = writeln!(out, "Chain Length Avg: {v}");
    }
    if let Some(v) = table.chain_length_max {
        let _ = writeln!(out, "Chain Length Max: {v}");
    }
    if let Some(v) = table.chain_length_min {
        let _ = writeln!(out, "Chain Length Min: {v}");
    }
    if let Some(v) = table.chain_length_std_dev {
        let _ = writeln!(out, "Chain Length Std Dev: {v}");
    }
    if let Some(v) = table.chain_length_expected_std_dev {
        let _ = writeln!(out, "Chain Length Expected Std Dev: {v}");
    }
    if let Some(b) = table.fixed {
        let _ = writeln!(out, "Fixed: {b}");
    }
    if let Some(b) = table.compressed {
        let _ = writeln!(out, "Compressed: {b}");
    }
    if let Some(wc) = &table.write_concurrency {
        let _ = writeln!(out, "Write Concurrency: {wc}");
    }
    if let Some(b) = table.read_concurrency {
        let _ = writeln!(out, "Read Concurrency: {b}");
    }
}

/// Encode every `=scheduler:<N>` section.
///
/// Mirrors the reader's `SchedulerInfo` projection
/// (erl_process_dump.c scheduler dump): `Scheduler Sleep Info Flags:`,
/// `Scheduler Sleep Info Aux Work:`, `Current Port:`, the five
/// `Run Queue * Length:` lines (each omitted when the reader's field
/// is absent), `Run Queue Flags:`, `Current Process:`,
/// `Current Process State:`, `Current Process Program counter:`.
fn encode_schedulers(out: &mut String, dump: &CrashDump<'_>) {
    for sched in &dump.schedulers {
        let _ = writeln!(out, "=scheduler:{}", sched.scheduler_id);
        let _ = writeln!(
            out,
            "Scheduler Sleep Info Flags: {}",
            sched.sleep_info_flags
        );
        let _ = writeln!(
            out,
            "Scheduler Sleep Info Aux Work: {}",
            sched.sleep_info_aux_work
        );
        let _ = writeln!(
            out,
            "Current Port: {}",
            sched.current_port.as_deref().unwrap_or("")
        );
        if let Some(v) = sched.run_queue_max_length {
            let _ = writeln!(out, "Run Queue Max Length: {v}");
        }
        if let Some(v) = sched.run_queue_high_length {
            let _ = writeln!(out, "Run Queue High Length: {v}");
        }
        if let Some(v) = sched.run_queue_normal_length {
            let _ = writeln!(out, "Run Queue Normal Length: {v}");
        }
        if let Some(v) = sched.run_queue_low_length {
            let _ = writeln!(out, "Run Queue Low Length: {v}");
        }
        if let Some(v) = sched.run_queue_port_length {
            let _ = writeln!(out, "Run Queue Port Length: {v}");
        }
        let _ = writeln!(out, "Run Queue Flags: {}", sched.run_queue_flags);
        out.push_str("Current Process: ");
        if let Some(pid) = &sched.current_process {
            write_pid(out, pid);
        }
        out.push('\n');
        if let Some(state) = &sched.current_process_state {
            let _ = writeln!(out, "Current Process State: {state}");
        }
        if let Some(pc) = &sched.current_process_program_counter {
            let _ = writeln!(out, "Current Process Program counter: {pc}");
        }
    }
}

/// Encode the distribution sections.
///
/// Per dist.c `info_dist_entry`: `=node:<Name>` for the local node, and
/// `=visible_node` / `=hidden_node` / `=not_connected` peer sections
/// whose node name is carried on a `Name:` body line. When the source
/// dump recorded `no_distribution`, emit the `=no_distribution` sentinel
/// (erl_crash_dump.c) instead.
///
/// Peer sections are emitted in the reader's "synthetic fixture" shape
/// (`=visible_node:<Name>` with the name in the section id), which the
/// reader's `extract_peer_name` handles via its non-integer-id fallback.
/// This keeps the encoder independent of the per-node integer channel
/// numbers OTP assigns at runtime, which a snapshot does not carry.
fn encode_distribution(out: &mut String, dump: &CrashDump<'_>) {
    let dist = &dump.distribution;
    if dist.no_distribution {
        out.push_str("=no_distribution\n");
        return;
    }
    if let Some(node) = &dist.local_node {
        let _ = writeln!(out, "=node:{}", node.as_str());
    }
    for node in &dist.visible_nodes {
        let _ = writeln!(out, "=visible_node:{}", node.as_str());
    }
    for node in &dist.hidden_nodes {
        let _ = writeln!(out, "=hidden_node:{}", node.as_str());
    }
    for node in &dist.not_connected_nodes {
        let _ = writeln!(out, "=not_connected:{}", node.as_str());
    }
}

/// Encode the `=loaded_modules` totals section and one `=mod:<Name>`
/// section per loaded module.
///
/// Totals: `Current code:` (break.c:494). Per-module: `Current size:`
/// (break.c:524) and the optional `Old size:` (break.c:539).
fn encode_loaded_modules(out: &mut String, dump: &CrashDump<'_>) {
    let lm = &dump.loaded_modules;
    out.push_str("=loaded_modules\n");
    let _ = writeln!(out, "Current code: {}", lm.total_bytes);
    if let Some(old) = lm.old_total_bytes {
        let _ = writeln!(out, "Old code: {old}");
    }
    for module in &lm.modules {
        encode_module(out, module);
    }
}

fn encode_module(out: &mut String, module: &LoadedModuleEntry) {
    let _ = writeln!(out, "=mod:{}", module.module.as_str());
    let _ = writeln!(out, "Current size: {}", module.current_code_size);
    if let Some(old) = module.old_code_size {
        let _ = writeln!(out, "Old size: {old}");
    }
}

/// Encode the `=atoms` section (erl_crash_dump.c:690), one atom per line
/// in atom-table-index order, matching the reader's `AtomTable`.
///
/// `atom.c::dump_atoms` renders each entry through `%T`, whose
/// `erl_printf_term.c::print_atom_name` implementation selects the bare form
/// or writes surrounding single quotes and the crashdump escape grammar.
fn encode_atoms(out: &mut String, dump: &CrashDump<'_>) {
    out.push_str("=atoms\n");
    for atom in &dump.atoms.atoms {
        encode_atom_table_entry(out, atom.as_str());
    }
}

fn encode_atom_table_entry(out: &mut String, name: &str) {
    if !atom_name_needs_quotes(name) {
        out.push_str(name);
        out.push('\n');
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
    out.push('\n');
}

/// OTP `erl_printf_term.c`'s `need_quote` predicate for `%T` atoms.
///
/// Unlike Erlang source canonicalisation, this does not quote reserved words
/// and does quote `@`. The accepted letters are deliberately limited to the
/// ASCII and Latin-1 ranges in OTP's `IS_LOWER` / `IS_UPPER` macros.
fn atom_name_needs_quotes(name: &str) -> bool {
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

// ---------------------------------------------------------------------------
// Identity formatting -- OTP crashdump shapes, NOT erly Display.
// ---------------------------------------------------------------------------

/// Write a pid in OTP's crashdump shape `<0.id.serial>`.
///
/// The crashdump always prints node-id `0` for the local node; the
/// reader's `parse_pid` discards the leading node-id field. The erly
/// `Pid` Display prints the node *atom* (`<nonode@nohost.id.serial>`),
/// which the reader would reject, so we format the OTP shape directly.
fn write_pid(out: &mut String, pid: &Pid) {
    let _ = write!(out, "<0.{}.{}>", pid.id(), pid.serial());
}

/// Write a port in OTP's crashdump shape `#Port<0.id>`.
fn write_port(out: &mut String, port: &Port) {
    let _ = write!(out, "#Port<0.{}>", port.id());
}

/// Space-separated pid list, the shape the reader's port `Links:` /
/// `Monitors:` / `Suspended:` parsers expect.
fn write_pid_list_space(out: &mut String, pids: &[Pid]) {
    for (index, pid) in pids.iter().enumerate() {
        if index != 0 {
            out.push(' ');
        }
        write_pid(out, pid);
    }
}

fn write_separator(out: &mut String, first: &mut bool, separator: &str) {
    if *first {
        *first = false;
    } else {
        out.push_str(separator);
    }
}

/// Map a [`ProcessState`] back to OTP's `State:` token.
///
/// `am_runnable` is written as `Scheduled` by the dumper
/// (erl_process_dump.c::dump_process_state); the rest are 1:1.
fn process_state_text(state: &ProcessState) -> &str {
    match state {
        ProcessState::Running => "Running",
        ProcessState::Scheduled => "Scheduled",
        ProcessState::Waiting => "Waiting",
        ProcessState::Suspended => "Suspended",
        ProcessState::Garbing => "Garbing",
        ProcessState::Exiting => "Exiting",
        ProcessState::NonExisting => "Non Existing",
        ProcessState::Undefined => "Undefined",
        ProcessState::Other(state) => state,
    }
}

/// Render a [`PortState`] back to the `|`-delimited flag tokens OTP's
/// `dump_port_state` emits (io.c). When the source state carried a `raw`
/// verbatim string (the no-flags `0x0` sentinel or unrecognised bits),
/// emit it unchanged so the round-trip preserves it.
fn write_port_state(out: &mut String, state: &PortState) {
    if let Some(raw) = &state.raw {
        out.push_str(raw);
        return;
    }
    if state.flags.is_empty() {
        // No flags and no raw: the canonical no-flags sentinel.
        out.push_str("0x0");
        return;
    }
    for (index, flag) in state.flags.iter().copied().enumerate() {
        if index != 0 {
            out.push('|');
        }
        out.push_str(port_flag_token(flag));
    }
}

/// The OTP token for one [`PortFlag`] (io.c `dump_port_state`).
fn port_flag_token(flag: PortFlag) -> &'static str {
    match flag {
        PortFlag::Connected => "CONNECTED",
        PortFlag::Exiting => "EXITING",
        PortFlag::Distribution => "DISTR",
        PortFlag::BinaryIo => "BINARY_IO",
        PortFlag::SoftEof => "SOFT_EOF",
        PortFlag::Closing => "CLOSING",
        PortFlag::SendClosed => "SEND_CLOSED",
        PortFlag::LinebufIo => "LINEBUF_IO",
        PortFlag::Free => "FREE",
        PortFlag::Initializing => "INITIALIZING",
        PortFlag::PortSpecificLock => "PORT_LOCK",
        PortFlag::Invalid => "INVALID",
        PortFlag::Halt => "HALT",
    }
}

/// Encode raw bytes as a `=binary:<HexAddr>` section body line
/// (`<hex_size>:<base64>`), the shape [`erly_crashdump`]'s binary
/// decoder expects. Use this when emitting refc-binary contents
/// alongside the summary sections.
///
/// The size is written in hexadecimal and the payload in standard
/// base64.
///
/// # Examples
///
/// ```
/// let line = erly_crashdump_encode::encode_binary_body(b"hello");
/// // 5 bytes -> hex "5", then standard base64 of the payload.
/// assert_eq!(line, "5:aGVsbG8=");
/// ```
pub fn encode_binary_body(bytes: &[u8]) -> String {
    let b64 = base64::engine::general_purpose::STANDARD.encode(bytes);
    format!("{:x}:{}", bytes.len(), b64)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn atom_table_entries_match_otp_print_atom_name_grammar() {
        let cases = [
            ("safe_atom9", "safe_atom9\n"),
            ("after", "after\n"),
            ("café", "café\n"),
            ("", "''\n"),
            ("=sectionish", "'=sectionish'\n"),
            ("nonode@nohost", "'nonode@nohost'\n"),
            ("'leading", "'\\'leading'\n"),
            ("embedded'quote", "'embedded\\'quote'\n"),
            ("back\\slash", "'back\\\\slash'\n"),
            ("line\nfeed", "'line\\nfeed'\n"),
            ("form\u{c}feed", "'form\\ffeed'\n"),
            ("tab\tstop", "'tab\\tstop'\n"),
            ("return\rstop", "'return\\rstop'\n"),
            ("back\u{8}space", "'back\\bspace'\n"),
            ("vertical\u{b}tab", "'vertical\\vtab'\n"),
            ("control\u{1}byte", "'control\\001byte'\n"),
            ("c1\u{80}byte", "'c1\\200byte'\n"),
            ("héllo 世界", "'héllo 世界'\n"),
        ];

        for (name, expected) in cases {
            let mut encoded = String::new();
            encode_atom_table_entry(&mut encoded, name);
            assert_eq!(encoded, expected, "atom name {name:?}");
        }
    }

    #[test]
    fn binary_body_round_trips_size_and_payload() {
        let body = encode_binary_body(b"/home/devuser/");
        // 14 bytes -> hex "e", standard base64 of the path.
        assert!(body.starts_with("e:"));
        let (hex, b64) = body.split_once(':').unwrap();
        assert_eq!(u64::from_str_radix(hex, 16).unwrap(), 14);
        let decoded = base64::engine::general_purpose::STANDARD
            .decode(b64)
            .unwrap();
        assert_eq!(decoded, b"/home/devuser/");
    }
}
