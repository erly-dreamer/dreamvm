//! Encode a [`CrashDump`] to OTP's `erl_crash.dump` text format.
//!
//! This is the write direction over the data model [`crate`]
//! reads: it takes a snapshot of VM state and serialises it to the OTP
//! text format that crash-dump viewers (`crashdump_viewer`, `observer`)
//! and [`crate::from_bytes`] consume.
//!
//! ## Quick start
//!
//! Read a dump and re-export its summary sections as OTP text. The
//! writer exports selected summary fields from the reader's
//! projection for each section: header, memory, process, port, ETS,
//! scheduler, distribution, loaded-module, and atom. It does not
//! re-emit every field a real dump carries; a dump's dirty scheduler
//! and dirty run queue sections, for example, have no summary
//! projection and are dropped. The round-trip example below reads a
//! dump first, so it needs the `reader` feature:
//!
//! ```
//! # #[cfg(feature = "reader")] {
//! let bytes = b"=erl_crash_dump:0.5\n\
//!     Wed Jan  1 00:00:00 2025\n\
//!     Slogan: test\n\
//!     System version: Erlang/OTP 28\n\
//!     Atoms: 1\n\
//!     Calling Thread: scheduler:1\n\
//!     =no_distribution\n\
//!     =atoms\n\
//!     ok\n\
//!     =end\n";
//! let dump = erly_crashdump::from_bytes(bytes).unwrap();
//! let text = erly_crashdump::encode::encode(&dump);
//! let again = erly_crashdump::from_bytes(text.as_bytes()).unwrap();
//! assert_eq!(again.header.slogan, "test");
//! assert_eq!(again.atoms.atoms.len(), 1);
//! assert!(!again.is_truncated());
//! # }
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
//! Atom names in identity fields and atom-table rows follow OTP's `%T`
//! rendering. Names that satisfy
//! the emulator's ASCII/Latin-1 bare-atom predicate stay unquoted; every other
//! name gets surrounding single quotes with OTP's quote, backslash, control,
//! octal, and UTF-8 handling.
//!
//! If you are coming from Rust and have not worked with Erlang crash
//! dumps: this module does the rendering step only. The host runtime (a
//! real BEAM VM, or a BEAM-compatible VM such as DREAM) builds the
//! [`CrashDump`] from its live state at crash time and passes it to
//! [`encode`]; the returned [`String`] is what gets written to disk as
//! `erl_crash.dump`. The encoder uses OTP's section and field syntax.
//!
//! ## Main entry points
//!
//! - [`encode`] - render a [`CrashDump`] to the OTP `erl_crash.dump`
//!   text format. The output opens with `=erl_crash_dump:<version>` and
//!   closes with `=end`, unless the source dump is flagged truncated.
//! - [`encode_to`] - the same text, written to an [`std::io::Write`] section
//!   by section, so a failing or size-capped writer stops the formatting.
//! - [`encode_binary_body`] - encode raw bytes as a `=binary:<HexAddr>`
//!   section body line, for hosts that emit refc-binary contents.
//!
//! ## Runtime stance and limitations
//!
//! Sans-io: no sockets, no runtime, no threads, no logging. [`encode`]
//! is a pure function over the crate's data model, and [`encode_to`]
//! writes only to the writer the caller supplies; opening the file stays
//! a caller concern.
//!
//! The crate emits the summary sections a crashing VM needs for a
//! usable triage view (header, memory, processes, ports, ETS,
//! schedulers, distribution, loaded modules, atoms). The term-decoded
//! sections (process heaps, mailboxes, dictionaries, persistent terms,
//! binaries) are not emitted; a host that needs them emits that text
//! directly.
//!
//! Process and port monitor references are all-zero placeholders. Named
//! process monitors use the dump's local node, or `nonode@nohost` when the
//! local node is absent. Peer channels are numbered from 1 in visible,
//! hidden, then disconnected order.

use std::collections::HashMap;
use std::fmt::Write as _;

use base64::Engine as _;
use erly_symbols::{MonitorTarget, NodeName, Pid, Port};

use crate::{
    DistributionSummary, EtsTableEntry, LoadedModuleEntry, MemoryInfo, MfaArgs, MfaArgsKind,
    PortEntry, PortFlag, PortState, ProcessEntry, ProcessState, SavedCall, VHeapUnused,
};

/// The parsed dump this module renders. Re-exported from the crate root.
pub use crate::CrashDump;

/// Encode a [`CrashDump`] to the OTP `erl_crash.dump` text format.
///
/// The output opens with the source dump's `=erl_crash_dump:<version>`
/// header line and ends with the `=end` marker when the source dump
/// is not flagged truncated; a truncated dump is rendered without
/// `=end` so the round-trip preserves the truncation bit
/// ([`CrashDump::is_truncated`]).
///
/// Sections are emitted in this encoder's stable summary order:
/// header, memory, per-process (`=proc:<Pid>`), per-port
/// (`=port:<Id>`), per-ETS-table (`=ets:<Pid>`, or a tag-only `=ets`
/// for a synthetic model whose owner is absent), per-scheduler
/// (`=scheduler:<N>`), distribution (`=node` / `=visible_node` /
/// `=hidden_node` / `=not_connected` / `=no_distribution`), loaded
/// modules (`=loaded_modules` + `=mod:<Name>`), and atoms (`=atoms`),
/// then `=end`. OTP's own emitter orders some of these differently
/// (e.g. scheduler sections before the process table); the reader
/// accepts either order because sections are indexed by tag.
pub fn encode(dump: &CrashDump<'_>) -> String {
    let mut out = String::with_capacity(4096);
    // Appending to a `String` cannot fail.
    let _ = encode_sections(dump, |section| {
        out.push_str(section);
        Ok(())
    });
    out
}

/// Encode a [`CrashDump`] as [`encode`] does, writing each section to `w`
/// as soon as it is formatted.
///
/// A writer that returns an error stops the encoding: no later section is
/// formatted. A writer that caps the dump size, as `ERL_CRASH_DUMP_BYTES`
/// does, can therefore end the work at the cap instead of after formatting
/// the whole dump.
///
/// # Errors
///
/// Returns the first error `w` returns.
pub fn encode_to<W: std::io::Write>(dump: &CrashDump<'_>, w: &mut W) -> std::io::Result<()> {
    encode_sections(dump, |section| w.write_all(section.as_bytes()))
}

/// How much atom-table text [`encode_sections`] formats before handing it on.
const SECTION_CHUNK_BYTES: usize = 64 * 1024;

/// Format the dump one section at a time, handing each to `emit`; the atom
/// table goes in chunks of about [`SECTION_CHUNK_BYTES`].
fn encode_sections(
    dump: &CrashDump<'_>,
    mut emit: impl FnMut(&str) -> std::io::Result<()>,
) -> std::io::Result<()> {
    let mut buf = String::with_capacity(4096);
    let mut flush = |buf: &mut String| {
        let result = emit(buf);
        buf.clear();
        result
    };
    let channels = numbered_peers(&dump.distribution)
        .map(|(channel, _, node)| (node.as_str(), channel))
        .collect();
    let local_node = dump
        .distribution
        .local_node
        .as_ref()
        .map_or("nonode@nohost", NodeName::as_str);

    encode_header(&mut buf, dump);
    encode_memory(&mut buf, &dump.memory);
    flush(&mut buf)?;

    for proc in &dump.processes.processes {
        encode_process(&mut buf, proc, local_node, &channels);
        flush(&mut buf)?;
    }
    for port in &dump.ports.ports {
        encode_port(&mut buf, port, &channels);
        flush(&mut buf)?;
    }
    for table in &dump.ets_tables.tables {
        encode_ets(&mut buf, table);
        flush(&mut buf)?;
    }
    encode_schedulers(&mut buf, dump);
    encode_distribution(&mut buf, &dump.distribution);
    encode_loaded_modules(&mut buf, dump);
    flush(&mut buf)?;

    // The `=atoms` section (erl_crash_dump.c:690): one atom per line in
    // the order the producer supplied (`dump.atoms.atoms`; the builder
    // documents its vector as emission order). The reader indexes rows
    // by position into its `AtomTable`, so the order round-trips.
    // `atom.c::dump_atoms` renders each entry through `%T`, whose
    // `erl_printf_term.c::print_atom_name` selects the bare form or writes
    // surrounding single quotes and the crashdump escape grammar. It is
    // usually the largest section, so it is handed over in chunks.
    buf.push_str("=atoms\n");
    for atom in &dump.atoms.atoms {
        write_atom_line(&mut buf, "", atom.as_str());
        if buf.len() >= SECTION_CHUNK_BYTES {
            flush(&mut buf)?;
        }
    }

    // `=end` is the termination sentinel (erl_crash_dump.c:693). A
    // truncated source dump never wrote it; preserve that so the
    // round-trip recovers `is_truncated()`.
    if !dump.is_truncated() {
        buf.push_str("=end\n");
    }
    flush(&mut buf)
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
    if let Some(atom_count) = h.atom_count {
        let _ = writeln!(out, "Atoms: {atom_count}");
    }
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
fn encode_process(
    out: &mut String,
    proc: &ProcessEntry<'_>,
    local_node: &str,
    channels: &HashMap<&str, u32>,
) {
    out.push_str("=proc:");
    write_pid(out, &proc.pid);
    out.push('\n');
    let _ = writeln!(out, "State: {}", process_state_text(&proc.state));
    if let Some(name) = &proc.registered_name {
        write_atom_line(out, "Name: ", name.as_str());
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
        out.push_str("Last calls:");
        for call in &proc.last_calls {
            out.push(' ');
            write_saved_call(out, call);
            out.push('\n');
        }
        out.push('\n');
    }
    if !proc.links.is_empty() || !proc.monitors.is_empty() {
        out.push_str("Link list: [");
        let mut first = true;
        for pid in &proc.links {
            write_separator(out, &mut first, ", ");
            write_peer_pid(out, pid, channels);
        }
        for monitor in &proc.monitors {
            write_separator(out, &mut first, ", ");
            out.push_str("{to,");
            match monitor {
                MonitorTarget::Pid(pid) => write_peer_pid(out, pid, channels),
                MonitorTarget::Name(name) => {
                    out.push('{');
                    write_atom(out, name.as_str());
                    out.push(',');
                    write_atom(out, local_node);
                    out.push('}');
                }
            }
            out.push_str(",#Ref<0.0.0.0>}");
        }
        out.push_str("]\n");
    }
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
    write_atom(out, mfa.module.as_str());
    out.push(':');
    write_atom(out, mfa.function.as_str());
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

/// Encode one `=port:<Id>` section.
///
/// Header `=port:#Port<0.id>`. Body per io.c `dump_port`: `State:`,
/// `Connected:`, `Links:` (adjacent pids),
/// `Registered as:`, `Slot:`, `Input:`, `Output:`, `Queue:`,
/// `Port controls <desc>: <driver>` (the driver-name line the reader
/// keys off via the `Port controls ` prefix).
fn encode_port(out: &mut String, port: &PortEntry<'_>, channels: &HashMap<&str, u32>) {
    out.push_str("=port:");
    write_port(out, &port.port);
    out.push('\n');
    out.push_str("State: ");
    write_port_state(out, &port.state);
    out.push('\n');
    if let Some(pid) = &port.connected_pid {
        out.push_str("Connected: ");
        write_peer_pid(out, pid, channels);
        out.push('\n');
    }
    if !port.links.is_empty() {
        out.push_str("Links: ");
        write_pid_list(out, &port.links, channels);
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
        for pid in &port.monitors {
            out.push('(');
            write_peer_pid(out, pid, channels);
            out.push_str(",#Ref<0.0.0.0>)");
        }
        out.push('\n');
    }
    if !port.suspended.is_empty() {
        out.push_str("Suspended: ");
        write_pid_list(out, &port.suspended, channels);
        out.push('\n');
    }
    if let Some(name) = &port.registered_name {
        write_atom_line(out, "Registered as: ", name.as_str());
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
/// A table with no recorded owner is emitted as a tag-only `=ets`
/// heading. OTP always prints a real owner pid (`erl_db.c` prints
/// `tb->common.owner`), and Observer indexes ETS tables by the
/// `=ets:<Pid>` section tag, so real VM dumps always populate
/// `owner: Some(pid)`. The id-less heading never occurs in OTP
/// output; it is only this encoder's lossless round-trip
/// representation for synthetic or truncated models whose
/// `owner: None` would otherwise come back from the reader as a
/// fabricated pid.
///
/// Encoding emits `memory_bytes.div_ceil(8)` as `Words:`; reading
/// reconstructs the bytes by multiplying the word count back by
/// the 8-byte BEAM word with saturation. Word-aligned values
/// round-trip exactly. Unaligned values come back rounded up to
/// the next word boundary, except when that multiplication
/// saturates: a value that rounds up to `2^61` words (e.g.
/// `u64::MAX`) reconstructs as `u64::MAX` exactly.
fn encode_ets(out: &mut String, table: &EtsTableEntry<'_>) {
    out.push_str("=ets");
    if let Some(owner) = &table.owner {
        out.push(':');
        write_pid(out, owner);
    }
    out.push('\n');
    if let Some(id) = &table.table_id {
        let _ = writeln!(out, "Table: {id}");
    }
    if let Some(name) = &table.registered_name {
        write_atom_line(out, "Name: ", name.as_str());
    }
    // Unknown statistics are omitted rather than written as zero;
    // `crashdump_viewer` leaves an absent field unset.
    if let Some(size) = table.size {
        let _ = writeln!(out, "Objects: {size}");
    }
    // The reader multiplies `Words:` by 8 (BEAM word size). Real BEAM
    // dumps are word-aligned; synthetic inputs that are not aligned are
    // rounded up so the encoded word count does not under-report memory.
    if let Some(memory_bytes) = table.memory_bytes {
        let _ = writeln!(out, "Words: {}", memory_bytes.div_ceil(8));
    }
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
        if let Some(state) = &sched.current_process_internal_state {
            let _ = writeln!(out, "Current Process Internal State: {state}");
        }
        if let Some(pc) = &sched.current_process_program_counter {
            let _ = writeln!(out, "Current Process Program counter: {pc}");
        }
        if !sched.current_process_stack_trace.is_empty() {
            out.push_str("Current Process Limited Stack Trace:\n");
            for frame in &sched.current_process_stack_trace {
                let _ = writeln!(out, "{frame}");
            }
        }
    }
}

fn numbered_peers(
    dist: &DistributionSummary,
) -> impl Iterator<Item = (u32, &'static str, &NodeName)> {
    [
        ("visible_node", &dist.visible_nodes),
        ("hidden_node", &dist.hidden_nodes),
        ("not_connected", &dist.not_connected_nodes),
    ]
    .into_iter()
    .flat_map(|(tag, nodes)| nodes.iter().map(move |node| (tag, node)))
    .zip(1..)
    .map(|((tag, node), channel)| (channel, tag, node))
}

fn encode_distribution(out: &mut String, dist: &DistributionSummary) {
    if dist.no_distribution {
        out.push_str("=no_distribution\n");
        return;
    }
    if let Some(node) = &dist.local_node {
        write_atom_line(out, "=node:", node.as_str());
    }
    for (channel, tag, node) in numbered_peers(dist) {
        let _ = writeln!(out, "={tag}:{channel}");
        write_atom_line(out, "Name: ", node.as_str());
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
    write_atom_line(out, "=mod:", module.module.as_str());
    let _ = writeln!(out, "Current size: {}", module.current_code_size);
    if let Some(old) = module.old_code_size {
        let _ = writeln!(out, "Old size: {old}");
    }
}

fn write_atom_line(out: &mut String, prefix: &str, name: &str) {
    out.push_str(prefix);
    write_atom(out, name);
    out.push('\n');
}

fn write_atom(out: &mut String, name: &str) {
    if !atom_name_needs_quotes(name) {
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
fn write_pid(out: &mut String, pid: &Pid) {
    let _ = write!(out, "<0.{}.{}>", pid.id(), pid.serial());
}

fn write_peer_pid(out: &mut String, pid: &Pid, channels: &HashMap<&str, u32>) {
    let channel = channels.get(pid.node().as_str()).copied().unwrap_or(0);
    let _ = write!(out, "<{channel}.{}.{}>", pid.id(), pid.serial());
}

/// Write a port in OTP's crashdump shape `#Port<0.id>`.
fn write_port(out: &mut String, port: &Port) {
    let _ = write!(out, "#Port<0.{}>", port.id());
}

fn write_pid_list(out: &mut String, pids: &[Pid], channels: &HashMap<&str, u32>) {
    for pid in pids {
        write_peer_pid(out, pid, channels);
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
/// (`<hex_size>:<base64>`), the shape [`crate`]'s binary
/// decoder expects. Use this when emitting refc-binary contents
/// alongside the summary sections.
///
/// The size is written in hexadecimal and the payload in standard
/// base64.
///
/// # Examples
///
/// ```
/// let line = erly_crashdump::encode::encode_binary_body(b"hello");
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
            write_atom_line(&mut encoded, "", name);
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
