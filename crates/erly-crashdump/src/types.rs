//! Typed projection structs and enums for crash dump sections.

#[cfg(feature = "reader")]
use crate::parse::binary::BinaryEncoding;

/// Parsed crash dump: the top-level value returned by [`crate::from_bytes`].
///
/// With the `serde` feature it serializes but does not deserialize: its lazy
/// readers read the source bytes it borrows, which serialization omits.
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
#[derive(Debug)]
pub struct CrashDump<'a> {
    /// Header metadata extracted from the `=erl_crash_dump` section.
    pub header: CrashDumpHeader,
    /// Atom table from the `=atoms` section.
    pub atoms: AtomTable,
    /// Loaded-module summary from `=loaded_modules` and `=mod:Name` sections.
    pub loaded_modules: LoadedModulesSummary,
    /// Process table from all `=proc:Pid` sections.
    pub processes: ProcessSummary<'a>,
    /// Port table from all `=port:Id` sections.
    pub ports: PortSummary<'a>,
    /// ETS table summary from all `=ets:Pid` sections.
    pub ets_tables: EtsTableSummary<'a>,
    /// Distribution topology from distribution-related sections.
    pub distribution: DistributionSummary,
    /// Memory statistics from the `=memory` section.
    pub memory: MemoryInfo,
    /// Per-scheduler state from `=scheduler:N` sections.
    pub schedulers: Vec<SchedulerInfo>,
    /// Per-dirty-scheduler state from `=dirty_cpu_scheduler:N` and
    /// `=dirty_io_scheduler:N` sections.
    pub dirty_schedulers: Vec<DirtySchedulerInfo>,
    /// Dirty CPU run queue from `=dirty_cpu_run_queue`, when present.
    pub dirty_cpu_run_queue: Option<DirtyRunQueue>,
    /// Dirty IO run queue from `=dirty_io_run_queue`, when present.
    pub dirty_io_run_queue: Option<DirtyRunQueue>,
    /// Allocator instances from `=allocator:Name` sections.
    pub allocators: Vec<AllocatorInfo>,
    /// Timer entries from `=timer:Id` sections. The section tag carries
    /// the timer's recipient: a pid, or the registered name for a timer
    /// started with a name receiver.
    pub timers: Vec<TimerEntry>,
    /// Process stacks from `=proc_stack:Pid` sections.
    pub stacks: Vec<ProcessStack>,
    /// Anonymous-fun entries from `=fun` sections.
    pub funs: Vec<FunEntry>,
    /// Process heaps from `=proc_heap:Pid` sections.
    ///
    /// **Empty after [`crate::from_bytes`].** Term values are decoded only
    /// on demand via
    /// [`CrashDump::parse_proc_heap`] / [`CrashDump::iter_proc_heaps`],
    /// or populate this field with [`CrashDump::load_all_terms`].
    pub proc_heaps: Vec<ProcessHeap>,
    /// Process message queues from `=proc_messages:Pid` sections.
    /// Empty after [`crate::from_bytes`]; see `proc_heaps`.
    pub proc_messages_list: Vec<ProcessMessages>,
    /// Process dictionaries from `=proc_dictionary:Pid` sections.
    /// Empty after [`crate::from_bytes`]; see `proc_heaps`.
    pub proc_dictionaries: Vec<ProcessDictionary>,
    /// Persistent-term entries from the `=persistent_terms` section.
    /// Empty after [`crate::from_bytes`]; see `proc_heaps`.
    pub persistent_terms: Vec<PersistentTermEntry>,
    /// Literal area from the `=literals` section, when present.
    /// `None` after [`crate::from_bytes`]; see `proc_heaps`.
    pub literals: Option<LiteralArea>,
    /// Refc binary data from `=binary:HexAddr` sections.
    /// Empty after [`crate::from_bytes`]; see `proc_heaps`.
    pub binaries: Vec<BinaryData>,
    #[cfg(feature = "reader")]
    #[cfg_attr(feature = "serde", serde(skip))]
    pub(crate) all_terms_loaded: bool,
    #[cfg(feature = "reader")]
    #[cfg_attr(feature = "serde", serde(skip))]
    pub(crate) binary_encoding: BinaryEncoding,
    /// Index of every `=tag` section encountered, in source order.
    pub sections: crate::index::SectionIndex<'a>,
    /// Atom presence hints per term section, used by
    /// [`CrashDump::sections_containing_atom`]. Built during the
    /// index pass at near-zero cost.
    pub(crate) atom_hints: crate::index::AtomHints,
    /// Local-node atom for constructing pids during lazy term decode.
    /// `nonode@nohost` when distribution is not active.
    pub(crate) local_node_atom: erly_symbols::Atom,
    pub(crate) truncated: bool,
    /// Non-fatal degradations recorded while parsing typed section bodies:
    /// individual malformed lines that the parser skipped rather than
    /// rejecting the whole dump. See [`CrashDump::parse_warnings`] for the
    /// rationale.
    pub(crate) parse_warnings: Vec<ParseWarning>,
}

/// A non-fatal degradation recorded during typed-section parsing.
///
/// Crash dumps in the wild are unreliable (OOM, disk-full, and ad-hoc
/// truncation are routine), so typed projections fall back to defaults
/// when a line within their feeding section is malformed: the parser
/// skips the line and continues, recording a `ParseWarning` so callers
/// can detect the degradation via [`CrashDump::parse_warnings`].
///
/// Things that are *not* per-line degradations (header missing, atom
/// count cap exceeded, "this is not a crash dump") stay hard errors on
/// [`crate::from_bytes`].
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParseWarning {
    /// Section tag the malformed line belonged to.
    pub tag: WarningTag,
    /// Line number within the section body (0 = first line).
    pub line: u32,
    /// Human-readable description of why the line was skipped.
    pub detail: String,
}

/// Closed set of section tags that can produce a [`ParseWarning`].
///
/// This is the typed replacement for the historical `&'static str`
/// tag carried in [`ParseWarning`]. Each variant corresponds to a
/// typed-section parser that records degradations on malformed lines.
/// Two label surfaces exist: [`WarningTag::as_str`] and
/// [`std::fmt::Display`] use the `=<tag>` header names from the dump
/// source, while the `serde` JSON form derives snake_case names from
/// the variant identifiers, so `LoadedModule` displays as `mod` but
/// serialises as `"loaded_module"` (likewise `Process`: `proc` vs
/// `"process"`). The string form of the source tag is exposed via
/// [`WarningTag::as_str`].
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "snake_case"))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum WarningTag {
    /// `=atoms` table -- a row failed to construct as a valid `Atom`.
    Atoms,
    /// `=loaded_modules` / `=mod:<Name>` -- a module name was not a
    /// valid atom.
    LoadedModule,
    /// `=memory` -- a value column failed `u64` parsing.
    Memory,
    /// `=scheduler:<N>` / `=dirty_cpu_run_queue` / `=dirty_io_run_queue`
    /// -- a run-queue length value failed `u32` parsing.
    Scheduler,
    /// `=timer:<Pid>` -- the `Time left` value failed `u64` parsing.
    Timer,
    /// `=ets:<Pid>` -- an `Objects` or `Words` value failed `u64` parsing.
    Ets,
    /// `=proc:<Pid>` -- the section id was not a valid pid string.
    Process,
    /// `=port:<Id>` -- the section id was not a valid port string.
    Port,
    /// `=node` -- the local node name was not a valid `NodeName`.
    Node,
    /// `=visible_node` -- the peer name was not a valid `NodeName`.
    VisibleNode,
    /// `=hidden_node` -- the peer name was not a valid `NodeName`.
    HiddenNode,
    /// `=not_connected` -- the peer name was not a valid `NodeName`.
    NotConnected,
    /// `=proc_heap:<Pid>` -- a heap entry line failed to parse.
    ProcHeap,
    /// `=proc_messages:<Pid>` -- a message line failed to parse.
    ProcMessages,
    /// `=proc_dictionary:<Pid>` -- a dictionary entry line failed to parse.
    ProcDictionary,
    /// `=persistent_terms` -- a persistent-term entry line failed to parse.
    PersistentTerms,
    /// `=literals` -- a literal area heap entry line failed to parse.
    Literals,
    /// A binary section has an invalid address or payload.
    Binary,
}

impl WarningTag {
    /// The lowercase string form of the tag, matching the `=<tag>`
    /// header used in the dump source.
    pub const fn as_str(self) -> &'static str {
        match self {
            WarningTag::Atoms => "atoms",
            WarningTag::LoadedModule => "mod",
            WarningTag::Memory => "memory",
            WarningTag::Scheduler => "scheduler",
            WarningTag::Timer => "timer",
            WarningTag::Ets => "ets",
            WarningTag::Process => "proc",
            WarningTag::Port => "port",
            WarningTag::Node => "node",
            WarningTag::VisibleNode => "visible_node",
            WarningTag::HiddenNode => "hidden_node",
            WarningTag::NotConnected => "not_connected",
            WarningTag::ProcHeap => "proc_heap",
            WarningTag::ProcMessages => "proc_messages",
            WarningTag::ProcDictionary => "proc_dictionary",
            WarningTag::PersistentTerms => "persistent_terms",
            WarningTag::Literals => "literals",
            WarningTag::Binary => "binary",
        }
    }
}

impl std::fmt::Display for WarningTag {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

impl<'a> CrashDump<'a> {
    /// True when the dump lacks the canonical `=end` marker.
    ///
    /// Most real-world dumps from disk-full or out-of-memory failures
    /// lack it; callers should not treat truncation as a hard error
    /// unless they need a specific section that did not finish writing.
    pub fn is_truncated(&self) -> bool {
        self.truncated
    }

    /// Non-fatal degradations recorded while parsing typed section bodies.
    ///
    /// Crash dumps in the wild are routinely truncated or mangled by
    /// OOM and disk-full conditions. Parsers can recover by retaining
    /// a partial projection and reporting warnings. This list contains
    /// eager warnings and those added by `load_all_terms`.
    /// Point readers and iterators return their own warnings. Hard errors (no
    /// header, atom-count cap exceeded, invalid UTF-8) still come back
    /// from [`crate::from_bytes`] as `Err`.
    pub fn parse_warnings(&self) -> &[ParseWarning] {
        &self.parse_warnings
    }

    /// The local-node atom used to construct pids during lazy term
    /// decode. `nonode@nohost` when distribution is not active.
    pub fn local_node(&self) -> &erly_symbols::Atom {
        &self.local_node_atom
    }

    /// Decode one process heap by section id, on demand.
    ///
    /// `pid_str` is the literal id of the `=proc_heap:<id>` section
    /// (e.g. `"<0.42.0>"`). Returns `None` if no such section exists or
    /// the id is not a valid pid. Unparseable individual lines are
    /// recorded as [`ParseWarning`]s in the second element of the
    /// returned tuple. When the section is present but its body is not
    /// valid UTF-8, returns an empty heap plus a [`WarningTag::ProcHeap`]
    /// warning rather than a silent `None`, so callers can tell a
    /// present-but-skipped section from an absent one.
    #[cfg(feature = "reader")]
    pub fn parse_proc_heap(&self, pid_str: &str) -> Option<(ProcessHeap, Vec<ParseWarning>)> {
        let section = self
            .sections
            .sections_by_tag("proc_heap")
            .iter()
            .find(|s| s.id == Some(pid_str))?;
        let pid = crate::parse::pid_port::parse_pid(pid_str.trim(), &self.local_node_atom)?;
        let body = self.sections.body_at(section);
        let Ok(body_str) = std::str::from_utf8(body) else {
            return Some((
                ProcessHeap {
                    pid,
                    entries: Vec::new(),
                },
                vec![invalid_utf8_warning(WarningTag::ProcHeap, pid_str)],
            ));
        };
        Some(decode_proc_heap(pid, body_str, self.binary_encoding))
    }

    /// Read registers in emission order, beside the existing stack frames.
    /// Returns `None` when the process has no stack section.
    #[cfg(feature = "reader")]
    pub fn stack_registers(&self, pid_str: &str) -> Option<StackRegisters> {
        let section = self
            .sections
            .sections_by_tag("proc_stack")
            .iter()
            .find(|s| s.id == Some(pid_str))?;
        let body = std::str::from_utf8(self.sections.body_at(section)).unwrap_or("");
        Some(crate::parse::proc_stack::parse_stack_registers(body))
    }

    /// Read outgoing monitors, preserving references and resolving pid channels.
    /// Returns `None` when no process section exists, or an empty list when
    /// the section has no outgoing monitors.
    #[cfg(feature = "reader")]
    pub fn link_monitors(&self, pid_str: &str) -> Option<Vec<LinkMonitor>> {
        let section = self
            .sections
            .sections_by_tag("proc")
            .iter()
            .find(|s| s.id == Some(pid_str))?;
        let body = std::str::from_utf8(self.sections.body_at(section)).unwrap_or("");
        let raw = body
            .lines()
            .find_map(|line| line.strip_prefix("Link list: "))
            .unwrap_or("");
        Some(crate::parse::pid_port::parse_link_monitors(
            raw,
            &self.local_node_atom,
            &self.sections,
        ))
    }

    /// Stream every `=proc_heap:Pid` section, calling `f` with each
    /// decoded heap and its associated parse warnings.
    ///
    /// Streaming via callback rather than returning an iterator keeps
    /// peak memory bounded to one heap at a time -- callers that need
    /// every heap in memory call [`Self::load_all_terms`] instead.
    #[cfg(feature = "reader")]
    pub fn iter_proc_heaps<F>(&self, mut f: F)
    where
        F: FnMut(ProcessHeap, Vec<ParseWarning>),
    {
        for section in self.sections.sections_by_tag("proc_heap") {
            let Some(id) = section.id else {
                continue;
            };
            let Some(pid) = crate::parse::pid_port::parse_pid(id.trim(), &self.local_node_atom)
            else {
                continue;
            };
            let body = self.sections.body_at(section);
            let Ok(body_str) = std::str::from_utf8(body) else {
                continue;
            };
            let (heap, warnings) = decode_proc_heap(pid, body_str, self.binary_encoding);
            f(heap, warnings);
        }
    }

    /// Decode one process mailbox by section id, on demand.
    ///
    /// Returns the decoded mailbox and any parse warnings for unparseable
    /// lines. When the section is present but its body is not valid UTF-8,
    /// returns an empty mailbox plus a [`WarningTag::ProcMessages`] warning
    /// rather than a silent `None`.
    #[cfg(feature = "reader")]
    pub fn parse_proc_messages(
        &self,
        pid_str: &str,
    ) -> Option<(ProcessMessages, Vec<ParseWarning>)> {
        let section = self
            .sections
            .sections_by_tag("proc_messages")
            .iter()
            .find(|s| s.id == Some(pid_str))?;
        let pid = crate::parse::pid_port::parse_pid(pid_str.trim(), &self.local_node_atom)?;
        let body = self.sections.body_at(section);
        let Ok(body_str) = std::str::from_utf8(body) else {
            return Some((
                ProcessMessages {
                    pid,
                    messages: Vec::new(),
                },
                vec![invalid_utf8_warning(WarningTag::ProcMessages, pid_str)],
            ));
        };
        Some(decode_proc_messages(pid, body_str, self.binary_encoding))
    }

    /// Stream every `=proc_messages:Pid` section.
    ///
    /// `f` receives the decoded messages and any parse warnings for that section.
    #[cfg(feature = "reader")]
    pub fn iter_proc_messages<F>(&self, mut f: F)
    where
        F: FnMut(ProcessMessages, Vec<ParseWarning>),
    {
        for section in self.sections.sections_by_tag("proc_messages") {
            let Some(id) = section.id else {
                continue;
            };
            let Some(pid) = crate::parse::pid_port::parse_pid(id.trim(), &self.local_node_atom)
            else {
                continue;
            };
            let body = self.sections.body_at(section);
            let Ok(body_str) = std::str::from_utf8(body) else {
                continue;
            };
            let (msgs, warnings) = decode_proc_messages(pid, body_str, self.binary_encoding);
            f(msgs, warnings);
        }
    }

    /// Decode one process dictionary by section id, on demand.
    ///
    /// Returns the decoded dictionary and any parse warnings for
    /// unparseable lines. When the section is present but its body is not
    /// valid UTF-8, returns an empty dictionary plus a
    /// [`WarningTag::ProcDictionary`] warning rather than a silent `None`.
    #[cfg(feature = "reader")]
    pub fn parse_proc_dictionary(
        &self,
        pid_str: &str,
    ) -> Option<(ProcessDictionary, Vec<ParseWarning>)> {
        let section = self
            .sections
            .sections_by_tag("proc_dictionary")
            .iter()
            .find(|s| s.id == Some(pid_str))?;
        let pid = crate::parse::pid_port::parse_pid(pid_str.trim(), &self.local_node_atom)?;
        let body = self.sections.body_at(section);
        let Ok(body_str) = std::str::from_utf8(body) else {
            return Some((
                ProcessDictionary {
                    pid,
                    entries: Vec::new(),
                },
                vec![invalid_utf8_warning(WarningTag::ProcDictionary, pid_str)],
            ));
        };
        Some(decode_proc_dictionary(pid, body_str, self.binary_encoding))
    }

    /// Stream every `=proc_dictionary:Pid` section.
    ///
    /// `f` receives the decoded dictionary and any parse warnings for that section.
    #[cfg(feature = "reader")]
    pub fn iter_proc_dictionaries<F>(&self, mut f: F)
    where
        F: FnMut(ProcessDictionary, Vec<ParseWarning>),
    {
        for section in self.sections.sections_by_tag("proc_dictionary") {
            let Some(id) = section.id else {
                continue;
            };
            let Some(pid) = crate::parse::pid_port::parse_pid(id.trim(), &self.local_node_atom)
            else {
                continue;
            };
            let body = self.sections.body_at(section);
            let Ok(body_str) = std::str::from_utf8(body) else {
                continue;
            };
            let (dict, warnings) = decode_proc_dictionary(pid, body_str, self.binary_encoding);
            f(dict, warnings);
        }
    }

    /// Decode the persistent-terms section on demand.
    ///
    /// Returns `(entries, warnings)`. `entries` is empty when no
    /// `=persistent_terms` section is present; `warnings` records lines that
    /// could not be parsed as `key | value` pairs.
    ///
    /// Reads the indexed source, including after bulk materialisation.
    #[cfg(feature = "reader")]
    pub fn parse_persistent_terms(&self) -> (Vec<PersistentTermEntry>, Vec<ParseWarning>) {
        crate::parse::persistent_terms::parse_persistent_terms(
            self.sections.sections_by_tag("persistent_terms"),
            self.sections.source,
            self.binary_encoding,
        )
    }

    /// Decode the literals section on demand.
    ///
    /// Returns `Some((area, warnings))` when the section is present.
    /// `warnings` records lines that could not be parsed as heap entries.
    /// Returns `None` when no `=literals` section is present.
    ///
    /// Reads the indexed source, including after bulk materialisation.
    #[cfg(feature = "reader")]
    pub fn parse_literals(&self) -> Option<(LiteralArea, Vec<ParseWarning>)> {
        crate::parse::proc_heap::parse_literals(
            self.sections.sections_by_tag("literals"),
            self.sections.source,
            self.binary_encoding,
        )
    }

    /// Decode one refc binary by section address (hex string), on
    /// demand.
    ///
    /// Returns `None` only when no `=binary:<addr_str>` section exists or
    /// `addr_str` is not a hex address. When the section is present, returns
    /// `Some((data, warnings))`: `data` is `Some` for a well-formed body and
    /// `None` when the body could not be decoded (invalid UTF-8, malformed
    /// size or payload). The `warnings` vec carries a
    /// [`WarningTag::Binary`] entry whenever `data` is `None`, so a
    /// present-but-skipped section is observable rather than collapsing into
    /// the same `None` as an absent one.
    #[cfg(feature = "reader")]
    pub fn parse_binary(&self, addr_str: &str) -> Option<(Option<BinaryData>, Vec<ParseWarning>)> {
        let section = self
            .sections
            .sections_by_tag("binary")
            .iter()
            .find(|s| s.id == Some(addr_str))?;
        let address = u64::from_str_radix(addr_str.trim(), 16).ok()?;
        let body = self.sections.body_at(section);
        let Ok(body_str) = std::str::from_utf8(body) else {
            return Some((None, vec![binary_decode_warning(address)]));
        };
        match crate::parse::binary::decode_binary_body(body_str, address, self.binary_encoding) {
            Some(data) => Some((Some(data), Vec::new())),
            None => Some((None, vec![binary_decode_warning(address)])),
        }
    }

    /// Stream every `=binary:HexAddr` section.
    ///
    /// The callback receives `(data, warnings)` for each section. `data` is
    /// `Some` for a successfully decoded section; `None` when the body could
    /// not be decoded or the address is missing or malformed. The
    /// `warnings` vec is non-empty when `data` is `None`, describing the
    /// decode failure so callers can observe the malformed section without
    /// inspecting it themselves. Well-formed sections produce `Some(data)` and
    /// an empty warnings vec.
    #[cfg(feature = "reader")]
    pub fn iter_binaries<F>(&self, mut f: F)
    where
        F: FnMut(Option<BinaryData>, Vec<ParseWarning>),
    {
        for section in self.sections.sections_by_tag("binary") {
            let Some(address) = section
                .id
                .and_then(|id| u64::from_str_radix(id.trim(), 16).ok())
            else {
                f(
                    None,
                    vec![ParseWarning {
                        tag: WarningTag::Binary,
                        line: 0,
                        detail: format!("invalid binary section address {:?}", section.id),
                    }],
                );
                continue;
            };
            let result = std::str::from_utf8(self.sections.body_at(section))
                .ok()
                .and_then(|body| {
                    crate::parse::binary::decode_binary_body(body, address, self.binary_encoding)
                });
            let warnings = if result.is_none() {
                vec![binary_decode_warning(address)]
            } else {
                Vec::new()
            };
            f(result, warnings);
        }
    }

    /// Populate every term-decoded section field on `self`.
    ///
    /// Materialises source sections once and appends their warnings to the
    /// aggregate log. Existing nonempty materialised fields are retained.
    /// Point readers and iterators continue to read the indexed source.
    #[cfg(feature = "reader")]
    pub fn load_all_terms(&mut self) {
        if self.all_terms_loaded {
            return;
        }
        self.all_terms_loaded = true;
        if self.proc_heaps.is_empty() {
            let mut heaps = Vec::with_capacity(self.sections.sections_by_tag("proc_heap").len());
            let mut heap_warnings = Vec::new();
            self.iter_proc_heaps(|h, w| {
                heaps.push(h);
                heap_warnings.extend(w);
            });
            self.proc_heaps = heaps;
            self.parse_warnings.extend(heap_warnings);
        }
        if self.proc_messages_list.is_empty() {
            let mut msgs = Vec::with_capacity(self.sections.sections_by_tag("proc_messages").len());
            let mut msg_warnings = Vec::new();
            self.iter_proc_messages(|m, w| {
                msgs.push(m);
                msg_warnings.extend(w);
            });
            self.proc_messages_list = msgs;
            self.parse_warnings.extend(msg_warnings);
        }
        if self.proc_dictionaries.is_empty() {
            let mut dicts =
                Vec::with_capacity(self.sections.sections_by_tag("proc_dictionary").len());
            let mut dict_warnings = Vec::new();
            self.iter_proc_dictionaries(|d, w| {
                dicts.push(d);
                dict_warnings.extend(w);
            });
            self.proc_dictionaries = dicts;
            self.parse_warnings.extend(dict_warnings);
        }
        if self.persistent_terms.is_empty() {
            let (pt, pt_warnings) = self.parse_persistent_terms();
            self.persistent_terms = pt;
            self.parse_warnings.extend(pt_warnings);
        }
        if self.literals.is_none()
            && let Some((lit, lit_warnings)) = self.parse_literals()
        {
            self.literals = Some(lit);
            self.parse_warnings.extend(lit_warnings);
        }
        if self.binaries.is_empty() {
            let mut bins = Vec::with_capacity(self.sections.sections_by_tag("binary").len());
            let mut bin_warnings = Vec::new();
            self.iter_binaries(|b, w| {
                if let Some(data) = b {
                    bins.push(data);
                }
                bin_warnings.extend(w);
            });
            self.binaries = bins;
            self.parse_warnings.extend(bin_warnings);
        }
    }

    /// Sections with the given tag, in source order.
    ///
    /// O(1) lookup via a secondary index built once during
    /// [`crate::from_bytes`] at O(n) total cost. Returns an empty slice
    /// when no sections carry the tag.
    ///
    /// Contrast with `sections.iter_sections(tag)`, which is O(n) per
    /// call. Both surfaces are preserved: the iterator form is fine for
    /// one-off scans; this method is the right tool for repeated lookups
    /// on the same tag (e.g. iterating `"=proc_heap"` sections after
    /// already having looked up `"=proc"` sections).
    pub fn sections_by_tag(&self, tag: &str) -> &[crate::index::SectionRef<'a>] {
        self.sections.sections_by_tag(tag)
    }

    /// Iterate every section that may contain the named atom,
    /// according to per-section bloom-filter hints.
    ///
    /// Returns sections whose hint says the atom is *possibly*
    /// present. Sections without a recorded hint are always returned.
    /// Use this to skip sections during search-by-atom-name workloads
    /// on large dumps.
    ///
    /// **Scope**: the index scans only bare `A<hex_len>:<name>` tokens.
    /// False positives (reported present but actually absent) are
    /// possible by design.
    /// For atoms appearing as `A` tokens there are no false negatives;
    /// atoms occurring only inside `E`/`D` encoded payloads or `S`
    /// info-string fields are outside the index's scope and may not
    /// be found via this method.
    pub fn sections_containing_atom(
        &self,
        name: &str,
    ) -> impl Iterator<Item = &crate::index::SectionRef<'a>> + '_ {
        let h = AtomHints::hash(name);
        let hints = &self.atom_hints;
        self.sections
            .sections
            .iter()
            .filter(move |s| {
                matches!(
                    s.tag,
                    "proc_heap"
                        | "proc_messages"
                        | "proc_dictionary"
                        | "persistent_terms"
                        | "literals"
                )
            })
            .filter(move |s| hints.may_contain(s, h))
    }
}

/// Build the warning recorded when a term section's body is present but
/// not valid UTF-8. Reported with `line: 0` because the failure is a
/// property of the whole section body, not a single line.
#[cfg(feature = "reader")]
fn invalid_utf8_warning(tag: WarningTag, id: &str) -> ParseWarning {
    ParseWarning {
        tag,
        line: 0,
        detail: format!("section {id:?} body is not valid UTF-8; section skipped"),
    }
}

/// Build the warning for a binary section with a malformed body.
#[cfg(feature = "reader")]
fn binary_decode_warning(address: u64) -> ParseWarning {
    ParseWarning {
        tag: WarningTag::Binary,
        line: 0,
        detail: format!("failed to decode binary section at address {address:x}"),
    }
}

#[cfg(feature = "reader")]
fn decode_proc_heap(
    pid: erly_symbols::Pid,
    body: &str,
    encoding: BinaryEncoding,
) -> (ProcessHeap, Vec<ParseWarning>) {
    use crate::parse::term::parse_heap_entry_with;
    let mut entries = Vec::new();
    let mut warnings = Vec::new();
    for (line_idx, line) in body.lines().enumerate() {
        let line = line.trim_end_matches('\r');
        if line.starts_with('=') || line.is_empty() {
            break;
        }
        if let Some((addr, entry)) = parse_heap_entry_with(line, encoding) {
            entries.push((addr, entry));
        } else {
            warnings.push(ParseWarning {
                tag: WarningTag::ProcHeap,
                line: line_idx as u32,
                detail: format!("unparseable heap entry: {line}"),
            });
        }
    }
    (ProcessHeap { pid, entries }, warnings)
}

#[cfg(feature = "reader")]
fn decode_proc_messages(
    pid: erly_symbols::Pid,
    body: &str,
    encoding: BinaryEncoding,
) -> (ProcessMessages, Vec<ParseWarning>) {
    use crate::parse::term::parse_inline_term_with;
    let mut messages = Vec::new();
    let mut warnings = Vec::new();
    for (line_idx, line) in body.lines().enumerate() {
        let line = line.trim_end_matches('\r');
        if line.starts_with('=') || line.is_empty() {
            break;
        }
        if let Some((msg, rest)) = parse_inline_term_with(line, encoding) {
            messages.push(msg);
            let (fragments, token) = rest.split_once(':').unwrap_or((rest, ""));
            let token = parse_inline_term_with(token, encoding);
            let has_atom_context = line
                .strip_prefix('D')
                .and_then(|line| line.split_once(':'))
                .and_then(|(count, _)| usize::from_str_radix(count, 16).ok())
                .is_some_and(|count| count != 0);
            if has_atom_context
                || !fragments.is_empty()
                || !matches!(token, Some((_, rest)) if rest.trim_end().is_empty())
            {
                warnings.push(ParseWarning {
                    tag: WarningTag::ProcMessages,
                    line: line_idx as u32,
                    detail: format!(
                        "message has missing, invalid, or unprojected row data: {line}"
                    ),
                });
            }
        } else {
            warnings.push(ParseWarning {
                tag: WarningTag::ProcMessages,
                line: line_idx as u32,
                detail: format!("unparseable message term: {line}"),
            });
        }
    }
    (ProcessMessages { pid, messages }, warnings)
}

#[cfg(feature = "reader")]
fn decode_proc_dictionary(
    pid: erly_symbols::Pid,
    body: &str,
    encoding: BinaryEncoding,
) -> (ProcessDictionary, Vec<ParseWarning>) {
    use crate::parse::term::parse_inline_term_with;
    let mut entries = Vec::new();
    let mut warnings = Vec::new();
    for (line_idx, line) in body.lines().enumerate() {
        let line = line.trim_end_matches('\r');
        if line.starts_with('=') || line.is_empty() {
            break;
        }
        if let Some((term, _)) = parse_inline_term_with(line, encoding) {
            entries.push(term);
        } else {
            warnings.push(ParseWarning {
                tag: WarningTag::ProcDictionary,
                line: line_idx as u32,
                detail: format!("unparseable dictionary entry: {line}"),
            });
        }
    }
    (ProcessDictionary { pid, entries }, warnings)
}

use crate::index::AtomHints;

/// Metadata extracted from the `=erl_crash_dump` header section.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Debug, Clone)]
pub struct CrashDumpHeader {
    /// Crash dump format version from the `=erl_crash_dump:<version>`
    /// section tag. The parser accepts versions up to 0.5, matching
    /// OTP's `crashdump_viewer` maximum-version check.
    pub dump_version: String,
    /// Creation time as the literal string the emulator wrote
    /// (e.g. "Thu Sep 25 14:23:11 2025"). Format varies across OTP
    /// versions; the parser carries it verbatim.
    pub created: String,
    /// Slogan: the reason for the crash. Verbatim from the emulator;
    /// may be operator-controlled (via `erlang:halt/1`) or system-generated.
    pub slogan: String,
    /// System version string, e.g. "Erlang/OTP 28 [erts-15.0]".
    pub system_version: String,
    /// Atom count at crash time (`Atoms:`). `None` when the dump has no
    /// `Atoms:` line; OTP always writes one, and `crashdump_viewer` reads a
    /// dump without it as an unknown count.
    pub atom_count: Option<u32>,
    /// Thread that triggered the dump (e.g. "scheduler:1" or
    /// "ERTS_INTERNAL_THREAD").
    pub triggering_thread: String,
    /// Comma-separated list of NIF and driver names that have loaded
    /// native code, verbatim from the `Taints:` line. `None` when the
    /// line is absent (older OTP, or a node that loaded no NIFs and
    /// no native drivers). Operationally useful: a crash in a tainted
    /// node points triage at the named NIF / driver as a suspect.
    pub taints: Option<String>,
}

/// The atom table from the `=atoms` section.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Debug, Clone, Default)]
pub struct AtomTable {
    /// Atoms in the order the dump emitted them.
    ///
    /// Tagged OTP's `dump_atoms` prints occupied atom-table indices in
    /// descending order, starting from the table's end
    /// (`erts/emulator/beam/atom.c`). The reader keeps rows in source
    /// order, so a vector position here is an output ordinal, not the
    /// emitter's atom-table index.
    pub atoms: Vec<erly_symbols::Atom>,
}

/// Summary of loaded modules from `=loaded_modules` and `=mod:Name` sections.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Debug, Clone, Default)]
pub struct LoadedModulesSummary {
    /// One entry per loaded module.
    pub modules: Vec<LoadedModuleEntry>,
    /// Total bytes attributed to loaded code as reported by the
    /// emulator's `Current code:` summary line. May differ from the sum
    /// of per-module sizes due to alignment.
    pub total_bytes: u64,
    /// Total bytes attributed to retained old code from the
    /// `Old code:` summary line. `None` when the line is absent.
    pub old_total_bytes: Option<u64>,
}

/// A single loaded-module entry from a `=mod:Name` section.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Debug, Clone)]
pub struct LoadedModuleEntry {
    /// The module atom.
    pub module: erly_symbols::Atom,
    /// Bytes in the current version of the module's code.
    pub current_code_size: u64,
    /// Bytes retained in the *old* code version when a module is mid hot
    /// code load (the OTP "Old size:" line). `None` when the dump emitted
    /// no `Old size:` line, which is the steady-state case for a module
    /// without retained old code.
    pub old_code_size: Option<u64>,
}

/// Summary of all process sections (`=proc:Pid`).
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(bound(deserialize = "'de: 'a")))]
#[derive(Debug, Default)]
pub struct ProcessSummary<'a> {
    /// One entry per `=proc:Pid` section.
    pub processes: Vec<ProcessEntry<'a>>,
}

/// A monitor target extracted from a process's Link list.
///
/// OTP encodes monitors in the same `Link list` field as links.
/// `{to,<pid>,#Ref<...>}` entries become `Pid`; `{to,{name,node},#Ref<...>}`
/// entries become `Name` (the pid is unavailable without querying the live
/// node's name table). The flag `ERTS_ML_FLG_NAME` (defined at
/// `erts/emulator/beam/erl_monitor_link.h:503`) controls which shape OTP
/// emits; the nested-tuple form is printed at `break.c:220`.
///
/// Re-exported from `erly-symbols` so callers of this crate do not need
/// a direct `erly-symbols` dependency to name the type.
pub use erly_symbols::MonitorTarget;

/// Summary fields extracted from a single `=proc:Pid` section.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(bound(deserialize = "'de: 'a")))]
#[derive(Debug)]
pub struct ProcessEntry<'a> {
    /// Process identifier.
    pub pid: erly_symbols::Pid,
    /// Registered name, when present.
    pub registered_name: Option<erly_symbols::Atom>,
    /// Process lifecycle state.
    pub state: ProcessState,
    /// MFA the process was spawned as, when present.
    pub spawned_as: Option<MfaArgs<'a>>,
    /// Current function when OTP emits `Last scheduled in for:`.
    pub last_scheduled_in_for: Option<MfaArgs<'a>>,
    /// Current function when OTP emits `Current call:`.
    pub current_call: Option<MfaArgs<'a>>,
    /// Length of the process message queue at crash time. `None` if absent or malformed.
    pub message_queue_length: Option<u32>,
    /// Number of heap fragments from `Number of heap fragments:`.
    pub heap_fragment_count: Option<u64>,
    /// Total heap-fragment data words from `Heap fragment data:`.
    pub heap_fragment_data: Option<u64>,
    /// Saved calls from `Last calls:`, in the order OTP emitted them.
    pub last_calls: Vec<SavedCall<'a>>,
    /// Total heap words (stack + heap combined) at crash time. `None` if absent or malformed.
    pub heap_total_words: Option<u64>,
    /// Old heap words, when the process had an old heap.
    pub old_heap_words: Option<u64>,
    /// Pids this process is linked to, with channels resolved from the dump.
    /// The indexed source retains the complete link list.
    pub links: Vec<erly_symbols::Pid>,
    /// Targets this process monitors, extracted from the `Link list` field.
    pub monitors: Vec<MonitorTarget>,
    /// Reduction count at crash time. `None` if absent or malformed.
    pub reductions: Option<u64>,
    /// Memory consumed by this process in bytes (the emulator's `Memory:`
    /// line). `None` when the line is absent.
    pub memory_bytes: Option<u64>,
    /// Program counter, verbatim from the `Program counter:` line
    /// (e.g. `"0x... (mod:fun/arity + offset)"`).
    pub program_counter: Option<&'a str>,
    /// Pid of the process that spawned this one, verbatim from the
    /// `Spawned by:` line. Carried as text because OTP emits
    /// non-pid sentinels here for system processes (e.g. `"<>"`).
    pub spawned_by: Option<&'a str>,
    /// Internal state, verbatim from the `Internal State:` line.
    pub internal_state: Option<&'a str>,
    /// Unused words on the young heap (from `Heap unused:`).
    pub heap_unused: Option<u64>,
    /// Unused words on the old heap (from `OldHeap unused:`).
    pub old_heap_unused: Option<u64>,
    /// Virtual heap size for off-heap binaries (from `BinVHeap:`).
    pub bin_vheap: Option<u64>,
    /// Old virtual heap size for off-heap binaries (from `OldBinVHeap:`).
    pub old_bin_vheap: Option<u64>,
    /// Unused virtual heap size for off-heap binaries.
    pub bin_vheap_unused: Option<VHeapUnused>,
    /// Unused old virtual heap size for off-heap binaries.
    pub old_bin_vheap_unused: Option<VHeapUnused>,
}

/// Binary virtual-heap unused value from process sections.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VHeapUnused {
    /// Numeric unused word count.
    Words(u64),
    /// OTP emitted the `overflow` sentinel.
    Overflow,
}

/// One saved-call entry from a process `Last calls:` field.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(bound(deserialize = "'de: 'a")))]
#[derive(Debug)]
pub enum SavedCall<'a> {
    /// Built-in send pseudo-call.
    Send,
    /// Built-in receive pseudo-call.
    Receive,
    /// Built-in timeout pseudo-call.
    Timeout,
    /// Module/function/arity call entry.
    Mfa(MfaArgs<'a>),
    /// Verbatim unclassified entry.
    Other(&'a str),
}

/// Summary of all port sections (`=port:Id`).
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(bound(deserialize = "'de: 'a")))]
#[derive(Debug, Default)]
pub struct PortSummary<'a> {
    /// One entry per `=port:Id` section.
    pub ports: Vec<PortEntry<'a>>,
}

/// Summary fields extracted from a single `=port:Id` section.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(bound(deserialize = "'de: 'a")))]
#[derive(Debug)]
pub struct PortEntry<'a> {
    /// Port identifier.
    pub port: erly_symbols::Port,
    /// Port state flags.
    pub state: PortState,
    /// Pid connected to this port, when present.
    pub connected_pid: Option<erly_symbols::Pid>,
    /// Description from a port control line, including a Unix fd port's name.
    /// The indexed source retains the original control label.
    pub driver: &'a str,
    /// Pids linked to this port.
    pub links: Vec<erly_symbols::Pid>,
    /// Hex-formatted task flag bitmask, verbatim from the `Task Flags:` line.
    pub task_flags: Option<&'a str>,
    /// Scheduler slot the port is assigned to (from `Slot:`).
    pub slot: Option<u64>,
    /// Pid targets from port monitor entries. The indexed source retains
    /// the complete pairs, including references and resource targets.
    pub monitors: Vec<erly_symbols::Pid>,
    /// Suspended pids in source order.
    pub suspended: Vec<erly_symbols::Pid>,
    /// Registered name if the port has one (from `Registered as:`).
    pub registered_name: Option<erly_symbols::Atom>,
    /// Bytes received from the port (from `Input:`).
    pub input_bytes: Option<u64>,
    /// Bytes sent to the port (from `Output:`).
    pub output_bytes: Option<u64>,
    /// Queued bytes pending send (from `Queue:`).
    pub queue_bytes: Option<u64>,
    /// Port-specific data verbatim (from `Port Data:`).
    pub port_data: Option<&'a str>,
}

/// Summary of all ETS table sections (`=ets:Pid`).
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(bound(deserialize = "'de: 'a")))]
#[derive(Debug, Default)]
pub struct EtsTableSummary<'a> {
    /// One entry per `=ets:Pid` section.
    pub tables: Vec<EtsTableEntry<'a>>,
}

/// Summary fields extracted from a single `=ets:Pid` section.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(bound(deserialize = "'de: 'a")))]
#[derive(Debug)]
pub struct EtsTableEntry<'a> {
    /// The pid that owns the table, when applicable.
    pub owner: Option<erly_symbols::Pid>,
    /// Named-table name if the table is registered, else None.
    pub registered_name: Option<erly_symbols::Atom>,
    /// Table type: "set", "ordered_set", "bag", "duplicate_bag", or
    /// others surfaced verbatim.
    pub table_type: &'a str,
    /// Number of objects in the table (`Objects:`), or `None` when the
    /// line is absent or malformed.
    pub size: Option<u64>,
    /// Bytes consumed by the table, or `None` when unknown. The dump emits
    /// this as `Words: <N>`; we multiply by 8 (the BEAM's word size on
    /// every supported platform) so callers do not have to know the
    /// conversion.
    pub memory_bytes: Option<u64>,
    /// Protection level: "public", "protected", "private".
    pub protection: &'a str,
    /// Table identifier, verbatim from the `Table:` line. Either an
    /// atom name (named table) or a `#Ref<...>` reference.
    pub table_id: Option<&'a str>,
    /// Number of hash buckets in the table (from `Buckets:`).
    pub buckets: Option<u64>,
    /// Average chain length across all buckets (from `Chain Length Avg:`).
    pub chain_length_avg: Option<f64>,
    /// Maximum chain length (from `Chain Length Max:`).
    pub chain_length_max: Option<u64>,
    /// Minimum chain length (from `Chain Length Min:`).
    pub chain_length_min: Option<u64>,
    /// Standard deviation of chain lengths
    /// (from `Chain Length Std Dev:`).
    pub chain_length_std_dev: Option<f64>,
    /// Expected standard deviation of chain lengths
    /// (from `Chain Length Expected Std Dev:`).
    pub chain_length_expected_std_dev: Option<f64>,
    /// Whether the table is fixed. A decimal kept-item count on the
    /// `Fixed:` line indicates fixation, including a count of zero.
    pub fixed: Option<bool>,
    /// Whether the table uses object compression (from `Compressed:`).
    pub compressed: Option<bool>,
    /// Write-concurrency setting verbatim: `"true"`, `"false"`, or
    /// `"auto"` (from `Write Concurrency:`).
    pub write_concurrency: Option<&'a str>,
    /// Whether read concurrency is enabled (from `Read Concurrency:`).
    pub read_concurrency: Option<bool>,
}

/// Distribution topology extracted from distribution-related sections.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Debug, Clone, Default)]
pub struct DistributionSummary {
    /// Local node name, when distribution was active.
    pub local_node: Option<erly_symbols::NodeName>,
    /// Visible peer nodes. Tagged OTP emits `=visible_node:<channel>`
    /// headings with the peer name on the `Name:` body line
    /// (`erts/emulator/beam/dist.c`); the reader also accepts the
    /// older name-keyed form `=visible_node:<name>`.
    pub visible_nodes: Vec<erly_symbols::NodeName>,
    /// Hidden peer nodes (same heading forms as [`Self::visible_nodes`]).
    pub hidden_nodes: Vec<erly_symbols::NodeName>,
    /// Nodes reachable but not currently connected (same heading forms
    /// as [`Self::visible_nodes`]).
    pub not_connected_nodes: Vec<erly_symbols::NodeName>,
    /// Whether `=no_distribution` was emitted (node crashed without
    /// joining a cluster).
    pub no_distribution: bool,
}

/// Memory statistics from the `=memory` section.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Debug, Clone, Default)]
pub struct MemoryInfo {
    /// Total memory in bytes.
    pub total: Option<u64>,
    /// Memory attributed to processes in bytes.
    pub processes: Option<u64>,
    /// Memory actually used by processes in bytes (a subset of `processes`).
    /// OTP emits this as `processes_used` in the `=memory` section.
    pub processes_used: Option<u64>,
    /// System memory in bytes.
    pub system: Option<u64>,
    /// Memory attributed to atoms in bytes.
    pub atom: Option<u64>,
    /// Memory actually used by atoms in bytes (a subset of `atom`).
    /// OTP emits this as `atom_used` in the `=memory` section.
    pub atom_used: Option<u64>,
    /// Memory attributed to binary heap in bytes.
    pub binary: Option<u64>,
    /// Memory attributed to loaded code in bytes.
    pub code: Option<u64>,
    /// Memory attributed to ETS tables in bytes.
    pub ets: Option<u64>,
    /// All other memory keys not mapped to a typed field, in source order.
    pub other: Vec<(String, u64)>,
}

/// Process lifecycle state from the "State:" line of a `=proc` section.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProcessState {
    /// Process is currently executing on a scheduler.
    Running,
    /// Process is ready to run but not yet executing. OTP's internal name for
    /// this state is `am_runnable`; the crash dumper writes it as `Scheduled`
    /// (per `erts/emulator/beam/erl_process_dump.c::dump_process_state`).
    Scheduled,
    /// Process is waiting in a receive or timer.
    Waiting,
    /// Process has been suspended via `erlang:suspend_process/1`.
    Suspended,
    /// Process is currently garbage collecting.
    Garbing,
    /// Process is in the exiting state.
    Exiting,
    /// OTP's `Non Existing` sentinel for an `am_free` process.
    NonExisting,
    /// OTP's `Undefined` sentinel for an unclassified process state.
    Undefined,
    /// Verbatim string for states the parser does not classify.
    Other(String),
}

/// One of the 13 named flag bits OTP's `dump_port_state`
/// (`erts/emulator/beam/io.c:5046-5088`) may emit for a port.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum PortFlag {
    /// `CONNECTED` — port has an owner process.
    Connected,
    /// `EXITING` — port is shutting down.
    Exiting,
    /// `DISTR` — port is a distribution channel.
    Distribution,
    /// `BINARY_IO` — port uses binary I/O mode.
    BinaryIo,
    /// `SOFT_EOF` — port signals EOF softly.
    SoftEof,
    /// `CLOSING` — port close is in progress.
    Closing,
    /// `SEND_CLOSED` — send side has been closed.
    SendClosed,
    /// `LINEBUF_IO` — port uses line-buffered I/O.
    LinebufIo,
    /// `FREE` — port slot is free.
    Free,
    /// `INITIALIZING` — port is being initialised.
    Initializing,
    /// `PORT_LOCK` — port has an associated lock.
    PortSpecificLock,
    /// `INVALID` — port descriptor is invalid.
    Invalid,
    /// `HALT` — system halt is in progress.
    Halt,
}

/// Port state from the `State:` line of a `=port` section.
///
/// OTP's `dump_port_state` emits up to 13 named flag tokens delimited by `|`
/// (e.g. `CONNECTED|BINARY_IO`), the no-flags sentinel `0x0`, or a raw hex
/// value for unrecognised bits. All well-known tokens map to [`PortFlag`]
/// members in `flags`; anything unrecognised is preserved verbatim in `raw`.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PortState {
    /// The set of well-known flags present on this port.
    pub flags: std::collections::BTreeSet<PortFlag>,
    /// Verbatim original value when OTP emits the no-flags `0x0` sentinel or
    /// any unrecognised bit token. `None` when every token was a well-known
    /// flag name.
    pub raw: Option<String>,
}

/// Module:function/args triple as parsed from "Spawned as:" lines.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(bound(deserialize = "'de: 'a")))]
#[derive(Debug)]
pub struct MfaArgs<'a> {
    /// The module atom.
    pub module: erly_symbols::Atom,
    /// The function atom.
    pub function: erly_symbols::Atom,
    /// The args or arity.
    pub args: MfaArgsKind<'a>,
}

/// The args portion of a spawned-as MFA.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(bound(deserialize = "'de: 'a")))]
#[derive(Debug)]
pub enum MfaArgsKind<'a> {
    /// The emulator emitted the spawn args in source form.
    Source(&'a str),
    /// The emulator emitted only the arity.
    Arity(u8),
}

/// Scheduler state from a single `=scheduler:N` section.
///
/// Each regular (non-dirty) scheduler emits one section. Run-queue lengths
/// are captured per priority class; the current-process fields are
/// populated only when the scheduler was running a process at the time
/// the dump was taken.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Debug, Clone)]
pub struct SchedulerInfo {
    /// Scheduler number from the section tag (e.g. `1` for `=scheduler:1`).
    pub scheduler_id: u32,
    /// Sleep info flags verbatim
    /// (e.g. `"SLEEPING | TSE_SLEEPING | WAITING"`). Empty string when
    /// the scheduler was running.
    pub sleep_info_flags: String,
    /// Aux-work flags verbatim
    /// (e.g. `"DELAYED_AW_WAKEUP | DD_THR_PRGR"`).
    pub sleep_info_aux_work: String,
    /// Current port the scheduler is handling, verbatim. `None` when
    /// the scheduler is not handling a port.
    pub current_port: Option<String>,
    /// Maximum run-queue length observed, when the line is present and valid.
    pub run_queue_max_length: Option<u32>,
    /// High-priority run-queue length, when the line is present and valid.
    pub run_queue_high_length: Option<u32>,
    /// Normal-priority run-queue length, when the line is present and valid.
    pub run_queue_normal_length: Option<u32>,
    /// Low-priority run-queue length, when the line is present and valid.
    pub run_queue_low_length: Option<u32>,
    /// Port run-queue length, when the line is present and valid.
    pub run_queue_port_length: Option<u32>,
    /// Run-queue flags verbatim
    /// (e.g. `"OUT_OF_WORK | HALFTIME_OUT_OF_WORK"`).
    pub run_queue_flags: String,
    /// Process currently executing on this scheduler. `None` when the
    /// scheduler was idle.
    pub current_process: Option<erly_symbols::Pid>,
    /// Lifecycle state of the current process, verbatim
    /// (e.g. `"Running"`).
    pub current_process_state: Option<String>,
    /// Program counter of the current process, verbatim.
    pub current_process_program_counter: Option<String>,
    /// Internal process state flags of the current process, verbatim
    /// (the `Current Process Internal State:` line, e.g.
    /// `"ACTIVE | RUNNING | ..."`). `None` when the line is absent.
    pub current_process_internal_state: Option<String>,
    /// Limited stack trace of the current process: each line after
    /// `Current Process Limited Stack Trace:`, verbatim and in dump order
    /// (return-address frames, and the `skipping N frames` marker OTP
    /// prints for deep stacks). Empty when the scheduler was idle or the
    /// trace is absent.
    #[cfg_attr(feature = "serde", serde(default))]
    pub current_process_stack_trace: Vec<String>,
}

/// State of one dirty scheduler (CPU or IO) from a
/// `=dirty_cpu_scheduler:N` or `=dirty_io_scheduler:N` section.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Debug, Clone)]
pub struct DirtySchedulerInfo {
    /// Scheduler number from the section tag.
    pub scheduler_id: u32,
    /// Whether this is a dirty CPU or dirty IO scheduler.
    pub scheduler_type: DirtySchedulerType,
    /// Sleep info flags verbatim.
    pub sleep_info_flags: String,
    /// Aux-work flags verbatim.
    pub sleep_info_aux_work: String,
    /// Process currently executing on this scheduler. `None` when idle.
    pub current_process: Option<erly_symbols::Pid>,
    /// Internal process state flags of the current process, verbatim.
    /// `None` when the line is absent.
    pub current_process_internal_state: Option<String>,
    /// Limited stack trace of the current process, verbatim and in dump
    /// order. Empty when the scheduler was idle or the trace is absent.
    #[cfg_attr(feature = "serde", serde(default))]
    pub current_process_stack_trace: Vec<String>,
}

/// Discriminator for dirty schedulers and their run queues.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DirtySchedulerType {
    /// Dirty CPU scheduler (long-running CPU-bound work).
    DirtyCpu,
    /// Dirty IO scheduler (long-running IO-bound work).
    DirtyIo,
}

/// Dirty run-queue state from `=dirty_cpu_run_queue` or
/// `=dirty_io_run_queue`.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Debug, Clone)]
pub struct DirtyRunQueue {
    /// Whether this is the dirty CPU or dirty IO queue.
    pub queue_type: DirtySchedulerType,
    /// Maximum run-queue length observed, when the line is present and valid.
    pub run_queue_max_length: Option<u32>,
    /// High-priority run-queue length, when the line is present and valid.
    pub run_queue_high_length: Option<u32>,
    /// Normal-priority run-queue length, when the line is present and valid.
    pub run_queue_normal_length: Option<u32>,
    /// Low-priority run-queue length, when the line is present and valid.
    pub run_queue_low_length: Option<u32>,
    /// Port run-queue length, when the line is present and valid.
    pub run_queue_port_length: Option<u32>,
    /// Run-queue flags verbatim.
    pub run_queue_flags: String,
}

/// Allocator instance from an `=allocator:Name` section.
///
/// The emulator emits one section per allocator instance (e.g.
/// `sys_alloc`, `temp_alloc[0]`, `binary_alloc[3]`). Allocator
/// internals vary across versions; this type carries the option,
/// version, and stat lines as `(key, value)` pairs of strings rather
/// than imposing a typed schema that would skew across OTP versions.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Debug, Clone)]
pub struct AllocatorInfo {
    /// Allocator instance name, verbatim from the section tag id.
    pub name: String,
    /// `option Key: Value` lines as `(key, value)` pairs.
    pub options: Vec<(String, String)>,
    /// `versions:` line verbatim, when present.
    pub versions: Option<String>,
    /// Block, carrier, and call statistic lines as `(key, value)` pairs.
    pub stats: Vec<(String, String)>,
}

/// The recipient a pending timer fires at, as printed in the `=timer:`
/// section tag. Tagged OTP prints the timer's receiver there: the pid
/// for a process recipient, or the registered name for a timer started
/// with a name receiver (`erts/emulator/beam/erl_hl_timer.c`).
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "snake_case"))]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TimerRecipient {
    /// A process recipient (`=timer:<0.x.y>`).
    Pid(erly_symbols::Pid),
    /// A registered-name recipient (`=timer:Name`). No pid is known
    /// from the dump; callers that need one must resolve the name
    /// against the dump's process table.
    RegisteredName(erly_symbols::Atom),
}

/// One pending timer entry from a `=timer:Id` section.
///
/// Emitted per active timer by the emulator for each pending BIF
/// timer (`erlang:send_after`, `erlang:start_timer`).
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Debug, Clone)]
pub struct TimerEntry {
    /// Recipient the timer fires at, from the section tag.
    pub recipient: TimerRecipient,
    /// Timer message verbatim. Often a bare atom
    /// (e.g. `"refresh_timeout"`) or a tuple.
    pub message: String,
    /// Milliseconds remaining until the timer fires. A body without a
    /// parsable `Time left` line yields the 0 sentinel and records a
    /// [`ParseWarning`].
    pub time_left: u64,
}

/// Stack frames from a `=proc_stack:Pid` section.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Debug, Clone)]
pub struct ProcessStack {
    /// Process whose stack this is.
    pub pid: erly_symbols::Pid,
    /// Stack frames in emission order (bottom-of-stack first per OTP's
    /// `dump_proc_stack` -- see `erts/emulator/beam/erl_process_dump.c`).
    pub frames: Vec<StackFrame>,
}

/// One frame from a process stack section.
///
/// The crash dump emits each frame as `<HexAddr>:SReturn addr <HexAddr>
/// (mod:fun/arity + offset)` (or `SCall` variants). Register lines
/// (`y0:`, `y1:`, ...) interleaved with frames are skipped.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Debug, Clone)]
pub struct StackFrame {
    /// Frame address, verbatim (e.g. `"0x00007fa9f8181f08"`).
    pub address: String,
    /// Raw return-info annotation before the parenthesised MFA
    /// (e.g. `"SReturn addr 0xF036CC40"`). `None` when the line lacks
    /// this prefix.
    pub return_info: Option<String>,
    /// `module:function/arity [+ offset]` extracted from the
    /// parenthesised portion, when present and not a sentinel like
    /// `"<terminate process normally>"`.
    pub mfa: Option<String>,
}

/// One register line, with its name and value kept as written.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StackRegister {
    /// Register name (`y0`, `y1`, ...).
    pub name: String,
    /// Text after the colon. Heap pointers are not resolved.
    pub value: String,
}

/// Registers before the first frame and after each frame line.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StackRegisters {
    /// Top frame's registers, before any return-address line.
    pub top: Vec<StackRegister>,
    /// `frames[i]` follows `ProcessStack.frames[i]`.
    pub frames: Vec<Vec<StackRegister>>,
}

/// A dump reference's node and zero-padded external-format id words.
/// Creation is omitted because the dump's reference text does not carry it.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct RefKey {
    /// Originating node.
    pub node: erly_symbols::Atom,
    /// Id words in external-format order, padded with zeros.
    pub ids: [u32; 5],
}

impl RefKey {
    /// Read OTP's `#Ref<C.wN..w0>` form for channel zero only.
    /// Remote channels, malformed text and all-zero placeholders have no key.
    pub fn from_text(text: &str, local_node: &erly_symbols::Atom) -> Option<Self> {
        let inner = text.strip_prefix("#Ref<")?.strip_suffix('>')?;
        let (channel, words) = inner.split_once('.')?;
        if channel.parse::<u32>().ok()? != 0 {
            return None;
        }
        let mut ids = [0; 5];
        for (i, word) in words.rsplit('.').enumerate() {
            *ids.get_mut(i)? = word.parse().ok()?;
        }
        if ids == [0; 5] {
            return None;
        }
        Some(Self {
            node: local_node.clone(),
            ids,
        })
    }

    /// Build a key from a reference decoded from external format.
    pub fn from_ref(reference: &erly_symbols::Ref) -> Self {
        let mut ids = [0; 5];
        ids[..reference.ids().len()].copy_from_slice(reference.ids());
        Self {
            node: reference.node().clone(),
            ids,
        }
    }
}

/// An outgoing process monitor from a link-list `{to,...}` entry.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinkMonitor {
    /// Process or registered name being monitored.
    pub target: LinkMonitorTarget,
    /// Reference text, verbatim.
    pub reference: String,
    /// Local reference key, absent for remote channels or placeholders.
    pub key: Option<RefKey>,
}

/// A monitored process, with its node resolved when the dump names it.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LinkMonitorTarget {
    /// Pid on the local node or a node named by a distribution section.
    Pid(erly_symbols::Pid),
    /// Pid whose channel has no named node in this dump.
    Unresolved {
        /// Distribution channel.
        channel: u32,
        /// Process id.
        id: u32,
        /// Process serial.
        serial: u32,
    },
    /// Registered name and its node.
    Name {
        /// Registered name.
        name: erly_symbols::Atom,
        /// Node of the registered name.
        node: erly_symbols::Atom,
    },
}

/// One anonymous-fun entry from a `=fun` section.
///
/// The emulator emits one section per loaded fun, with module + uniq +
/// index identifying the fun, plus addresses and a refcount for
/// diagnostics.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Debug, Clone)]
pub struct FunEntry {
    /// Module that defined the fun.
    pub module: Option<erly_symbols::Atom>,
    /// Uniqueness integer.
    pub uniq: Option<u64>,
    /// Function-table index.
    pub index: Option<u32>,
    /// Code address verbatim (e.g. `"0x00007f9936806d28"`).
    pub address: Option<String>,
    /// JIT-native address verbatim, when present.
    pub native_address: Option<String>,
    /// Reference count.
    pub refc: Option<u64>,
}

/// One inline term value as encoded in a crash dump.
///
/// Inline terms appear directly on the line they describe: in
/// `=proc_messages` lines, `=proc_dictionary` lines, the leaves of
/// heap entries, and elsewhere. The encoding is the custom text
/// format produced by `erts/emulator/beam/erl_process_dump.c`,
/// distinct from ETF and from canonical Erlang source. Each variant
/// below documents the tag that produces it. Clone, equality, debug
/// formatting, and destruction use explicit work stacks so deeply
/// nested values do not consume the Rust call stack. Debug output is
/// always compact: `{:#?}` deliberately produces the same
/// representation as `{:?}`. The serde derives stay recursive;
/// stack-safety of serialisation is out of scope.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum TermValue {
    /// Atom (`A<hex_len>:<utf8_bytes>`).
    Atom(String),
    /// Small integer (`I<decimal>`), fits in `i64`.
    SmallInt(i64),
    /// Bignum carried verbatim because the dump may emit it in
    /// either decimal or hex form (e.g. `B16#FF`, `B-12345`).
    /// Kept as a string so callers preserve the source form.
    BigInt(String),
    /// Float carried verbatim as the dump's textual representation.
    Float(String),
    /// `nil` / empty list (`N`).
    Nil,
    /// Cons cell (`l<head>|<tail>` heap entry, or used in nested
    /// term structures).
    Cons(Box<TermValue>, Box<TermValue>),
    /// Tuple (`t<hex_arity>:<elem,...>`).
    Tuple(Vec<TermValue>),
    /// Map represented as a flat list of `(key, value)` pairs --
    /// the form used when the dump emits the map's contents
    /// inline rather than via heap entries.
    Map(Vec<(TermValue, TermValue)>),
    /// External-encoding pid (`P<a.b.c>`). The crash dump strips
    /// the creation field; callers needing a `erly_symbols::Pid`
    /// supply the local node atom.
    Pid {
        /// Node-id integer (a-component of `<a.b.c>`).
        node: u32,
        /// Pid id integer (b-component).
        id: u32,
        /// Pid serial integer (c-component).
        serial: u32,
    },
    /// External-encoding port (`p<n.id>`).
    Port {
        /// Node-id integer.
        node: u64,
        /// Port id.
        id: u64,
    },
    /// Inline-decoded binary (e.g. `Yh<size>:<b64>` heap entry).
    Binary(Vec<u8>),
    /// Opaque bytes from the declared first payload of a `D` distributed
    /// term. The indexed source retains the ordered atom translation table
    /// and any later fragments.
    ExternalFormat(Vec<u8>),
    /// Heap pointer (`H<hex_addr>`) -- a reference to an addressed
    /// entry elsewhere in the dump's heap. Resolution is the
    /// caller's responsibility (see `ProcessHeap::entries`).
    HeapPointer(u64),
    /// Diagnostic info string (`S...`) emitted by the dump in
    /// place of a term it could not encode.
    InfoString(String),
}

/// One addressed heap entry: a value living at a hex address in
/// the dump's heap.
///
/// Heap entries are emitted as `<hex_addr>:<payload>` lines in
/// `=proc_heap` and `=literals` sections. The address is preserved
/// in the enclosing `Vec<(u64, HeapEntry)>` so callers can build
/// an address-to-entry map for `HeapPointer` resolution.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Debug, Clone, PartialEq)]
pub enum HeapEntry {
    /// Cons cell heap entry (`l<head>|<tail>`).
    Cons(TermValue, TermValue),
    /// Tuple heap entry (`t<hex_arity>:<elem,...>`).
    Tuple(Vec<TermValue>),
    /// Float heap entry (`F<hex_len>:<text>`).
    Float(String),
    /// Bignum heap entry (`B<text>`).
    BigInt(String),
    /// On-heap binary (`Yh<hex_size>:<b64>`).
    HeapBinary(Vec<u8>),
    /// Reference-counted off-heap binary
    /// (`Yc<hex_ptr>:<hex_offset>:<hex_size>`). Resolution to the
    /// underlying bytes happens via `BinaryData` keyed by `ptr`.
    RefcBinary {
        /// Address of the underlying refc binary in the dump.
        ptr: u64,
        /// Raw second field of the `Yc` line. For a sub-binary slice
        /// it is a byte offset into the referenced binary; for the
        /// refc binary's own entry, tagged OTP writes the address of
        /// its `orig_bytes` array there instead
        /// (`erts/emulator/beam/erl_process_dump.c`). The value is
        /// preserved verbatim.
        offset: u64,
        /// Number of bytes referenced.
        size: u64,
    },
    /// Sub-binary slice (`Ys<hex_ptr>:<hex_offset>:<hex_size>`).
    SubBinary {
        /// Address of the parent binary or refc binary.
        ptr: u64,
        /// Byte offset into the parent.
        offset: u64,
        /// Number of bytes in the sub-binary.
        size: u64,
    },
    /// Map heap entry, in one of three on-disk shapes -- see
    /// [`MapData`].
    Map(MapData),
    /// External-encoding pid heap entry.
    ExternalPid {
        /// Node-id integer.
        node: u32,
        /// Pid id integer.
        id: u32,
        /// Pid serial integer.
        serial: u32,
    },
    /// External-encoding port heap entry.
    ExternalPort {
        /// Node-id integer.
        node: u64,
        /// Port id.
        id: u64,
    },
    /// External-format payload (`E<hex_size>:<b64>` or distributed
    /// external term `D`). Contents are the raw bytes after decode.
    ExternalFormat(Vec<u8>),
}

/// On-disk shape of a map heap entry.
///
/// OTP's crash dump emits maps in one of three forms depending on
/// representation: flat (small maps), hash-head (large map root),
/// or hash-node (large map internal node). All three are surfaced
/// verbatim; callers needing a normalized `(key, value)` view
/// reconstruct it themselves from `Flat::keys` / `Flat::values`
/// or by walking the hash trie.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Debug, Clone, PartialEq)]
pub enum MapData {
    /// Flat-map shape (`Mf<size>:<keys>:<values>`).
    Flat {
        /// Number of key-value pairs.
        size: u64,
        /// Inline term carrying the keys (often a tuple).
        keys: TermValue,
        /// Values in the same order as the keys.
        values: Vec<TermValue>,
    },
    /// Hash-map root node (`Mh<size>:<node_arity>:<elements>`).
    HashHead {
        /// Total number of pairs in the map.
        size: u64,
        /// Number of elements at this node.
        node_arity: u64,
        /// Elements in source order.
        elements: Vec<TermValue>,
    },
    /// Hash-map internal node (`Mn<node_arity>:<elements>`).
    HashNode {
        /// Number of elements at this node.
        node_arity: u64,
        /// Elements in source order.
        elements: Vec<TermValue>,
    },
}

/// One process's heap from a `=proc_heap:Pid` section.
///
/// Heap entries are stored as `(address, entry)` pairs so callers
/// can build a global `addr -> entry` map for `HeapPointer`
/// resolution.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Debug, Clone)]
pub struct ProcessHeap {
    /// Process whose heap this is.
    pub pid: erly_symbols::Pid,
    /// `(address, entry)` pairs in source order.
    pub entries: Vec<(u64, HeapEntry)>,
}

/// One process's message queue from a `=proc_messages:Pid` section.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Debug, Clone)]
pub struct ProcessMessages {
    /// Process whose mailbox this is.
    pub pid: erly_symbols::Pid,
    /// Message terms in queue order. The source row retains its sequence
    /// token. Readers warn about missing or malformed tokens, trailing data,
    /// and distributed atom tables or fragments outside the projection.
    pub messages: Vec<TermValue>,
}

/// One process's process dictionary from a `=proc_dictionary:Pid`
/// section.
///
/// Each entry references the whole `(key, value)` pair: OTP's process
/// dictionary stores the pair as a tuple and its dump walker hands that
/// tuple to the section printer (`erts/emulator/beam/erl_process_dict.c`,
/// `erl_process_dump.c`), so a dictionary row prints the tuple's heap
/// pointer. Entries therefore surface here as [`TermValue::HeapPointer`]
/// values whose addressed heap row holds the tuple carrying both key and
/// value; resolution is the caller's responsibility (see
/// `ProcessHeap::entries`).
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Debug, Clone)]
pub struct ProcessDictionary {
    /// Process whose dictionary this is.
    pub pid: erly_symbols::Pid,
    /// Dictionary entries in source order.
    pub entries: Vec<TermValue>,
}

/// One persistent-term entry from the `=persistent_terms` section.
///
/// Each entry is a `key | value` pair. Both sides may be heap
/// pointers; callers resolve via the literal area or process
/// heaps as appropriate.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Debug, Clone, PartialEq)]
pub struct PersistentTermEntry {
    /// Persistent term key.
    pub key: TermValue,
    /// Persistent term value.
    pub value: TermValue,
}

/// The literal area from the `=literals` section.
///
/// Literals are heap entries shared across the whole node. The
/// section uses the same encoding as `=proc_heap`.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Debug, Clone, Default)]
pub struct LiteralArea {
    /// `(address, entry)` pairs in source order.
    pub entries: Vec<(u64, HeapEntry)>,
}

/// One refc binary's contents from a `=binary:HexAddr` section.
///
/// Body format is `<hex_size>:<base64_bytes>` on a single line.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Debug, Clone)]
pub struct BinaryData {
    /// Address of the binary in the dump's heap (the section id).
    pub address: u64,
    /// Size of the binary in bytes (matches `data.len()` for
    /// well-formed dumps; carried separately because the on-disk
    /// `<size>:` header is the authoritative shape).
    pub size: u64,
    /// Decoded bytes.
    pub data: Vec<u8>,
}
