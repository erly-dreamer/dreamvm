//! Parse OTP crash dumps (`erl_crash.dump`).
//!
//! When a BEAM VM terminates abnormally it writes an `erl_crash.dump`
//! text file describing the state at crash time: the slogan, the process
//! table, ports, ETS tables, memory breakdown, loaded modules, scheduler
//! run queues, allocators, pending timers, and (lazily) process heaps,
//! mailboxes, dictionaries, persistent terms, and binaries. This crate
//! reads those bytes into a typed [`CrashDump`] value.
//!
//! ## Quick start
//!
//! The parser needs the `reader` feature:
//!
//! ```
//! # #[cfg(feature = "reader")] {
//! let bytes = b"=erl_crash_dump:0.5\n\
//!     Wed Jan  1 00:00:00 2025\n\
//!     Slogan: test\n\
//!     System version: Erlang/OTP 28\n\
//!     Atoms: 1\n\
//!     Calling Thread: scheduler:1\n\
//!     =atoms\n\
//!     ok\n\
//!     =end\n";
//! let dump = erly_crashdump::from_bytes(bytes).unwrap();
//! assert_eq!(dump.header.slogan, "test");
//! assert_eq!(dump.atoms.atoms.len(), 1);
//! assert!(!dump.is_truncated());
//! # }
//! ```
//!
//! ## Background
//!
//! An `erl_crash.dump` is a line-oriented text file produced by
//! `erts/emulator/beam/erl_crash_dump.c`. Sections open with `=tag` or
//! `=tag:id` at column 0 and run until the next `=tag` line or `=end`.
//! The format is bespoke: it is not ETF (`term_to_binary`) and not
//! Erlang source. Most section bodies are `Key: Value` pairs the
//! emulator prints directly; a few (process heaps, mailboxes, persistent
//! terms) use a custom single-character-tag term encoding, and the
//! [`TermValue`] and [`HeapEntry`] variants document their individual
//! tags.
//!
//! Atom-table rows use the atom display syntax emitted by OTP rather than
//! carrying quotes as data. Quoted rows are decoded to their original names,
//! including escaped quotes, backslashes, named control escapes, three-digit
//! octal escapes, and literal UTF-8 code points.
//!
//! If you are coming from Rust: the crash dump is OTP's post-mortem
//! snapshot, the input to `crashdump_viewer` and `observer`'s crash-dump
//! mode. Real dumps are routinely truncated (the VM died mid-write) and
//! carry mangled lines (OOM, disk-full); the parser treats those as soft
//! degradations recorded in [`CrashDump::parse_warnings`] rather than
//! rejecting the whole dump.
//!
//! ## Main entry points
//!
//! - [`from_bytes`] - parse a full dump into a [`CrashDump`]. The
//!   returned value borrows the input bytes for zero-copy section bodies;
//!   term-decoded sections (heaps, mailboxes, dictionaries, persistent
//!   terms, binaries) stay lazy and are materialised on demand.
//! - [`probe`] - cheap byte-level check for whether a slice starts with
//!   the `=erl_crash_dump:` header. Useful when a tool routes bytes
//!   between several BEAM format parsers.
//! - [`CrashDump`] - the parsed value. Walk its public fields for the
//!   eagerly parsed sections (processes, ports, ETS, memory, schedulers,
//!   allocators, timers, stacks, funs); call its methods for the lazy
//!   term-decoded sections.
//! - [`CrashDumpError`] / [`ParseWarning`] - hard errors (no header,
//!   invalid UTF-8, atom-count cap exceeded) come back from
//!   [`from_bytes`]; per-line degradations land in
//!   [`CrashDump::parse_warnings`].
//! - [`CrashDumpBuilder`] - assemble a [`CrashDump`] from producer-held
//!   state for the sibling encoder to serialise.
//!
//! ## Related crates
//!
//! - [`erly_symbols`] - the identity types ([`erly_symbols::Atom`],
//!   [`erly_symbols::Pid`], [`erly_symbols::Port`],
//!   [`erly_symbols::NodeName`], [`erly_symbols::MonitorTarget`])
//!   carried by a parsed dump.
//! - `encode` - the `encode` feature module that serialises a
//!   [`CrashDump`] back to OTP text bytes.
//! - `cbor` - the `cbor` / `encode` feature module providing pure
//!   structured CBOR crashdump and `.sim.cbor` reproducer schemas.
//!
//! ## Runtime stance and limitations
//!
//! Sans-io: no sockets, no runtime, no threads, no logging. [`CrashDump`]
//! borrows the input bytes for zero-copy section bodies; callers wanting
//! owned data clone individual fields.
//!
//! The `serde` feature (off by default) adds `Serialize` and `Deserialize`
//! derives on public types. The input bytes themselves are skipped during
//! serialization (the caller already holds them), so [`CrashDump`] and
//! [`SectionIndex`], whose readers need those bytes, serialize only.
//!
//! The parser accepts dump format versions up to 0.5. Lazy binary and term
//! readers use hex for earlier dumps and Base64 for 0.5. Point readers and
//! iterators read the indexed source, independently of edits to materialised
//! fields. Pid and port creation is not
//! emitted in the textual format; this crate synthesises `creation = 1`
//! as a sentinel so crashdump-origin identifiers stay distinguishable from
//! live local-encoding identifiers (which carry creation 0).

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod build;
#[cfg(feature = "cbor")]
pub mod cbor;
#[cfg(feature = "encode")]
pub mod encode;
mod error;
mod index;
#[cfg(feature = "reader")]
mod parse;
#[cfg(feature = "cbor")]
pub mod sim_reproducer;
mod term_value_stack;
mod types;

// The identity types the parsed dump's own fields carry: process and
// scheduler entries hold `Pid`s, port entries `Port`s, the distribution
// summary `NodeName`s, and every module / function name is an `Atom`.
pub use erly_symbols::{Atom, NodeName, Pid, Port, Ref};

pub use build::CrashDumpBuilder;
pub use error::CrashDumpError;
pub use index::{AtomHints, SectionIndex, SectionRef};
#[cfg(feature = "reader")]
pub use parse::term::{parse_heap_entry, parse_inline_term};
pub use types::{
    AllocatorInfo, AtomTable, BinaryData, CrashDump, CrashDumpHeader, DirtyRunQueue,
    DirtySchedulerInfo, DirtySchedulerType, DistributionSummary, EtsTableEntry, EtsTableSummary,
    FunEntry, HeapEntry, LinkMonitor, LinkMonitorTarget, LiteralArea, LoadedModuleEntry,
    LoadedModulesSummary, MapData, MemoryInfo, MfaArgs, MfaArgsKind, MonitorTarget, ParseWarning,
    PersistentTermEntry, PortEntry, PortFlag, PortState, PortSummary, ProcessDictionary,
    ProcessEntry, ProcessHeap, ProcessMessages, ProcessStack, ProcessState, ProcessSummary, RefKey,
    SavedCall, SchedulerInfo, StackFrame, StackRegister, StackRegisters, TermValue, TimerEntry,
    TimerRecipient, VHeapUnused, WarningTag,
};

#[cfg(feature = "reader")]
use std::str::FromStr;

/// Return `true` if `bytes` looks like an OTP crash dump.
///
/// Checks that the input starts with the mandatory `=erl_crash_dump:`
/// section tag that the emitter writes unconditionally
/// (`erts/emulator/beam/erl_crash_dump.c:566`). The check is byte-level and
/// never allocates; it inspects only the first 16 bytes.
///
/// False positives are bugs. False negatives on edge inputs (e.g. a
/// dump whose first bytes were corrupted) are acceptable.
///
/// This function never panics, even on empty input.
pub fn probe(bytes: &[u8]) -> bool {
    bytes.starts_with(b"=erl_crash_dump:")
}

/// Parse a crash dump from raw bytes.
///
/// Returns a [`CrashDump`] value whose lifetime is bound to `bytes`. The
/// returned value borrows `bytes` directly for zero-copy section bodies;
/// callers wanting owned data clone individual fields.
///
/// The eager pass validates the full source as UTF-8, checks the header,
/// and indexes every section; the typed term-decoding work (process
/// heaps, mailboxes, dictionaries, persistent terms, literals, binaries)
/// is deferred until requested or bulk-loaded via
/// [`CrashDump::load_all_terms`].
///
/// # Errors
///
/// - [`CrashDumpError::InvalidUtf8`]: bytes are not valid UTF-8.
/// - [`CrashDumpError::MissingHeader`]: first line lacks the
///   `=erl_crash_dump:` prefix, or the header tag carries no version.
/// - [`CrashDumpError::UnsupportedVersion`]: dump version is newer than 0.5.
/// - [`CrashDumpError::MissingHeaderField`]: a required header field is absent.
/// - [`CrashDumpError::TruncatedAtRequiredField`]: dump is truncated before a required field.
/// - [`CrashDumpError::SectionShape`]: the dump is structurally not a
///   crash dump (the version tag or atom count is not a number, or
///   the atom count exceeds its cap).
///   Per-line malformed values inside section bodies do **not** raise
///   `SectionShape`; they are recorded in [`CrashDump::parse_warnings`]
///   and the line is skipped.
#[cfg(feature = "reader")]
#[allow(clippy::missing_panics_doc)]
pub fn from_bytes(bytes: &[u8]) -> Result<CrashDump<'_>, CrashDumpError> {
    // Step 1: validate UTF-8.
    let text = std::str::from_utf8(bytes).map_err(|e| CrashDumpError::InvalidUtf8 {
        offset: e.valid_up_to(),
    })?;

    // Step 2: check header line.
    let first_line = text.lines().next().unwrap_or("").trim_end();
    if !first_line.starts_with("=erl_crash_dump:") {
        return Err(CrashDumpError::MissingHeader);
    }

    // Step 3: build section index plus atom hints for term sections.
    let (section_index, found_end, atom_hints) = index::build_index(bytes, text);
    let truncated = !found_end;

    // Step 4: parse header.
    let header_section = section_index
        .sections_by_tag("erl_crash_dump")
        .first()
        .ok_or(CrashDumpError::MissingHeader)?;
    let header_body_bytes =
        &bytes[header_section.body_offset..header_section.body_offset + header_section.body_len];
    let header_body = std::str::from_utf8(header_body_bytes).unwrap_or("");
    let header = parse::header::parse_header(header_section, header_body, truncated)?;

    // Step 5: parse all typed projections. Per-line malformed values
    // inside a section body skip-and-continue, recording a warning the
    // caller can inspect via `CrashDump::parse_warnings`. Hard errors
    // remain for "this isn't a crash dump" cases (atom-count cap, etc).
    let mut parse_warnings: Vec<types::ParseWarning> = Vec::new();

    let distribution = parse::distribution::parse_distribution_with_source(
        &section_index.sections,
        bytes,
        &mut parse_warnings,
    );

    // The local node atom is used to construct Pid and Port values. It is the
    // node the distribution summary reports; when distribution is not active,
    // OTP emits `=no_distribution` and the local node is `nonode@nohost`.
    let local_node_atom = distribution.local_node.clone().map_or_else(
        || erly_symbols::Atom::from_str("nonode@nohost").unwrap(),
        erly_symbols::Atom::from,
    );

    let atoms_body = section_index
        .sections_by_tag("atoms")
        .first()
        .map(|s| &bytes[s.body_offset..s.body_offset + s.body_len])
        .unwrap_or(b"");
    let atoms = parse::atoms::parse_atoms(
        std::str::from_utf8(atoms_body).unwrap_or(""),
        header.atom_count.unwrap_or(0),
        &mut parse_warnings,
    )?;

    let memory_body = section_index
        .sections_by_tag("memory")
        .first()
        .map(|s| &bytes[s.body_offset..s.body_offset + s.body_len])
        .unwrap_or(b"");
    let memory = parse::memory::parse_memory(
        std::str::from_utf8(memory_body).unwrap_or(""),
        &mut parse_warnings,
    );

    let loaded_modules =
        parse::loaded_modules::parse_loaded_modules(&section_index, bytes, &mut parse_warnings);

    let peers = parse::distribution::peer_channels(&section_index);

    let processes = parse::processes::parse_processes(
        section_index.sections_by_tag("proc"),
        bytes,
        &local_node_atom,
        &peers,
        &mut parse_warnings,
    );

    let ports = parse::ports::parse_ports(
        section_index.sections_by_tag("port"),
        bytes,
        &local_node_atom,
        &peers,
        &mut parse_warnings,
    );

    let ets_tables = parse::ets::parse_ets_tables(
        section_index.sections_by_tag("ets"),
        bytes,
        &local_node_atom,
        &mut parse_warnings,
    );

    let schedulers = parse::scheduler::parse_schedulers(
        section_index.sections_by_tag("scheduler"),
        bytes,
        &local_node_atom,
        &mut parse_warnings,
    );
    let dirty_schedulers =
        parse::scheduler::parse_dirty_schedulers(&section_index.sections, bytes, &local_node_atom);
    let (dirty_cpu_run_queue, dirty_io_run_queue) = parse::scheduler::parse_dirty_run_queues(
        &section_index.sections,
        bytes,
        &mut parse_warnings,
    );
    let allocators =
        parse::allocator::parse_allocators(section_index.sections_by_tag("allocator"), bytes);
    let timers = parse::timer::parse_timers(
        section_index.sections_by_tag("timer"),
        bytes,
        &local_node_atom,
        &mut parse_warnings,
    );
    let stacks = parse::proc_stack::parse_proc_stacks(
        section_index.sections_by_tag("proc_stack"),
        bytes,
        &local_node_atom,
    );
    let funs = parse::fun::parse_funs(section_index.sections_by_tag("fun"), bytes);

    // Term-decoded sections stay lazy: the fields below start empty
    // and callers materialise on demand via the methods on
    // `CrashDump` (see `parse_proc_heap`, `iter_proc_heaps`, etc.) or
    // populate them in one pass with `load_all_terms`.

    let binary_encoding = parse::header::binary_encoding(&header.dump_version);
    Ok(CrashDump {
        header,
        atoms,
        loaded_modules,
        processes,
        ports,
        ets_tables,
        distribution,
        memory,
        schedulers,
        dirty_schedulers,
        dirty_cpu_run_queue,
        dirty_io_run_queue,
        allocators,
        timers,
        stacks,
        funs,
        proc_heaps: Vec::new(),
        proc_messages_list: Vec::new(),
        proc_dictionaries: Vec::new(),
        persistent_terms: Vec::new(),
        literals: None,
        binaries: Vec::new(),
        all_terms_loaded: false,
        binary_encoding,
        sections: section_index,
        atom_hints,
        local_node_atom,
        truncated,
        parse_warnings,
    })
}
