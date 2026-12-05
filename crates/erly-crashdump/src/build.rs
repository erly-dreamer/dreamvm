//! Producer-side builder for [`CrashDump`].
//!
//! [`crate::from_bytes`] is the reader: it turns crash-dump *bytes* into a
//! [`CrashDump`], populating private bookkeeping along the way -- the
//! section index over the source bytes, the per-section atom-hint bloom
//! filters, the truncation bit, and the parse-warning log. That
//! bookkeeping only makes sense for a value that came from parsing.
//!
//! A *producer* -- a live BEAM-compatible VM emitting its own
//! `erl_crash.dump` for [`crate::encode`] to serialise -- has no
//! source bytes to parse. It holds structured state (a process table,
//! memory counters, loaded modules, ...) and needs to assemble a
//! [`CrashDump`] from it. The struct's parse-only fields are
//! `pub(crate)`, so a producer in another crate cannot write the struct
//! literal directly. This builder is that missing door: it takes the
//! sections the encoder reads and fills the parse-only fields with empty
//! defaults, yielding a [`CrashDump`] the encoder consumes unchanged.
//!
//! Only the sections [`crate::encode`] emits are settable. Everything
//! else stays empty because the encoder does not read it: the lazy
//! term-decoded sections (`proc_heaps`, `binaries`, ...) have no
//! source bytes to decode from, and the eagerly parsed sections the
//! builder has no setters for (`allocators`, `timers`, `stacks`,
//! `funs`, dirty schedulers) simply default to empty.
//!
//! ```
//! use erly_crashdump::{CrashDump, CrashDumpHeader};
//!
//! let header = CrashDumpHeader {
//!     dump_version: "0.5".to_string(),
//!     created: "Wed Jun 10 12:34:56 2026".to_string(),
//!     slogan: "init terminating".to_string(),
//!     system_version: "Erlang/OTP 29".to_string(),
//!     atom_count: Some(0),
//!     triggering_thread: "scheduler:1".to_string(),
//!     taints: None,
//! };
//! let dump: CrashDump<'_> = CrashDump::builder(header).build();
//! assert!(!dump.is_truncated());
//! ```

use std::collections::HashMap;
use std::str::FromStr;

use erly_symbols::Atom;

use crate::index::{AtomHints, SectionIndex};
use crate::types::{
    AtomTable, CrashDump, CrashDumpHeader, DistributionSummary, EtsTableEntry, EtsTableSummary,
    LoadedModulesSummary, MemoryInfo, PortEntry, PortSummary, ProcessEntry, ProcessSummary,
    SchedulerInfo,
};

impl<'a> CrashDump<'a> {
    /// Start building a [`CrashDump`] from producer-held state.
    ///
    /// The header is mandatory because every dump the encoder emits opens
    /// with it ([`CrashDumpHeader`] carries the `=erl_crash_dump` version,
    /// slogan, system version, atom count, and triggering thread). All
    /// other sections default to empty; set the ones the producer has via
    /// the [`CrashDumpBuilder`] setters, then call
    /// [`CrashDumpBuilder::build`].
    pub fn builder(header: CrashDumpHeader) -> CrashDumpBuilder<'a> {
        CrashDumpBuilder::new(header)
    }
}

/// Builder that assembles a [`CrashDump`] from producer-held sections.
///
/// Constructed via [`CrashDump::builder`]. Every setter takes the data a
/// producer naturally holds (a plain `Vec` for the newtype-wrapped
/// collections, the section struct for the richer ones) and returns
/// `self` for chaining. [`CrashDumpBuilder::build`] yields the
/// [`CrashDump`] for `erly_crashdump::encode::encode`.
pub struct CrashDumpBuilder<'a> {
    header: CrashDumpHeader,
    atoms: AtomTable,
    loaded_modules: LoadedModulesSummary,
    processes: ProcessSummary<'a>,
    ports: PortSummary<'a>,
    ets_tables: EtsTableSummary<'a>,
    distribution: DistributionSummary,
    memory: MemoryInfo,
    schedulers: Vec<SchedulerInfo>,
    local_node_atom: Atom,
    truncated: bool,
}

impl<'a> CrashDumpBuilder<'a> {
    /// Create a builder with the given header and every section empty.
    ///
    /// `local_node` defaults to `nonode@nohost` (the non-distributed
    /// sentinel, matching the reader's default) and the dump is not
    /// truncated. Prefer [`CrashDump::builder`] as the entry point.
    #[allow(clippy::missing_panics_doc)]
    pub fn new(header: CrashDumpHeader) -> Self {
        Self {
            header,
            atoms: AtomTable::default(),
            loaded_modules: LoadedModulesSummary::default(),
            processes: ProcessSummary::default(),
            ports: PortSummary::default(),
            ets_tables: EtsTableSummary::default(),
            distribution: DistributionSummary::default(),
            memory: MemoryInfo::default(),
            schedulers: Vec::new(),
            // Infallible: `nonode@nohost` is a valid atom. Mirrors the
            // reader's `from_bytes` default for a non-distributed node.
            local_node_atom: Atom::from_str("nonode@nohost")
                .expect("nonode@nohost is a valid atom"),
            truncated: false,
        }
    }

    /// Set the atom table (the `=atoms` section), one entry per atom in
    /// emission order.
    pub fn atoms(mut self, atoms: Vec<Atom>) -> Self {
        self.atoms = AtomTable { atoms };
        self
    }

    /// Set the loaded-module summary (the `=loaded_modules` totals and
    /// the per-module `=mod:<Name>` sections).
    pub fn loaded_modules(mut self, loaded_modules: LoadedModulesSummary) -> Self {
        self.loaded_modules = loaded_modules;
        self
    }

    /// Set the process table (one [`ProcessEntry`] per `=proc:<Pid>`
    /// section).
    pub fn processes(mut self, processes: Vec<ProcessEntry<'a>>) -> Self {
        self.processes = ProcessSummary { processes };
        self
    }

    /// Set the port table (one [`PortEntry`] per `=port:<Id>` section).
    pub fn ports(mut self, ports: Vec<PortEntry<'a>>) -> Self {
        self.ports = PortSummary { ports };
        self
    }

    /// Set the ETS table summary (one [`EtsTableEntry`] per `=ets:<Pid>`
    /// section).
    pub fn ets_tables(mut self, tables: Vec<EtsTableEntry<'a>>) -> Self {
        self.ets_tables = EtsTableSummary { tables };
        self
    }

    /// Set the distribution topology (the `=node` / `=visible_node` /
    /// `=hidden_node` / `=not_connected` / `=no_distribution` sections).
    pub fn distribution(mut self, distribution: DistributionSummary) -> Self {
        self.distribution = distribution;
        self
    }

    /// Set the memory statistics (the `=memory` section).
    pub fn memory(mut self, memory: MemoryInfo) -> Self {
        self.memory = memory;
        self
    }

    /// Set the per-scheduler state (one [`SchedulerInfo`] per
    /// `=scheduler:<N>` section).
    pub fn schedulers(mut self, schedulers: Vec<SchedulerInfo>) -> Self {
        self.schedulers = schedulers;
        self
    }

    /// Set the local-node atom used when formatting identities.
    ///
    /// Defaults to `nonode@nohost`. The crash-dump text format prints the
    /// local node as id `0` regardless, so the encoder does not read this
    /// value; it is informational for the built value.
    pub fn local_node(mut self, local_node: Atom) -> Self {
        self.local_node_atom = local_node;
        self
    }

    /// Mark the dump as truncated (no `=end` marker).
    ///
    /// A real crash dump is truncated when the emulator died mid-write
    /// (OOM, disk-full). The encoder omits the `=end` sentinel for a
    /// truncated dump so [`CrashDump::is_truncated`] round-trips.
    pub fn truncated(mut self, truncated: bool) -> Self {
        self.truncated = truncated;
        self
    }

    /// Finish building, yielding the [`CrashDump`] for the encoder.
    ///
    /// The parse-only fields the reader populates (the section index, the
    /// atom-hint filters, the parse-warning log, and the lazy
    /// term-decoded sections) are set to their empty values: a
    /// producer-built dump carries no source bytes to index or lazily
    /// decode, and the encoder reads none of them.
    pub fn build(self) -> CrashDump<'a> {
        CrashDump {
            header: self.header,
            atoms: self.atoms,
            loaded_modules: self.loaded_modules,
            processes: self.processes,
            ports: self.ports,
            ets_tables: self.ets_tables,
            distribution: self.distribution,
            memory: self.memory,
            schedulers: self.schedulers,
            dirty_schedulers: Vec::new(),
            dirty_cpu_run_queue: None,
            dirty_io_run_queue: None,
            allocators: Vec::new(),
            timers: Vec::new(),
            stacks: Vec::new(),
            funs: Vec::new(),
            proc_heaps: Vec::new(),
            proc_messages_list: Vec::new(),
            proc_dictionaries: Vec::new(),
            persistent_terms: Vec::new(),
            literals: None,
            binaries: Vec::new(),
            #[cfg(feature = "reader")]
            all_terms_loaded: false,
            #[cfg(feature = "reader")]
            binary_encoding: Default::default(),
            // No source bytes: an empty section index borrowing the
            // `'static` empty slice (which coerces to any `'a`).
            sections: SectionIndex {
                sections: Vec::new(),
                source: &[],
                by_tag: HashMap::new(),
            },
            atom_hints: AtomHints::new(),
            local_node_atom: self.local_node_atom,
            truncated: self.truncated,
            parse_warnings: Vec::new(),
        }
    }
}
