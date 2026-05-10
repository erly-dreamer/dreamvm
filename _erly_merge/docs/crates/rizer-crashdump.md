# rizer-crashdump

Status: ready
Release: v0.1
Layer: 3 (see xtask layer map; depends on `rizer-symbols`)

## What this crate is

A reader for the OTP `erl_crash.dump` text format, the file the
BEAM emulator emits when it terminates abnormally. Input is the
raw bytes of a crash dump (typically a few-MB to a few-GB UTF-8
text file). Output is a typed `CrashDump` value with header
metadata, an index of every tagged section, and typed
projections of the high-value summary sections (atoms, loaded
modules, process table, port table, ETS table, distribution,
memory). The crate decides nothing about whether a dump
indicates a *bug*, a *capacity problem*, or a *misconfiguration*;
it surfaces the *shape* of the dump, normalised once so
consumers do not redo the per-section sifting work.

This is the second crate of phase 7.5 (focused-toolbox
follow-on) and the first format-reader crate added since phase 6.
The forcing function is the toolbox-grade test: anyone writing
crash-triage tooling, post-mortem dashboards, or CI failure-log
grepping over OTP nodes reaches for a typed crashdump reader as
their first hour of work. The OTP `crashdump_viewer` is
GUI-focused and has no programmatic-extract API; line-grepping
crash dumps by hand is the current alternative. This crate
replaces the line-grep with a typed value.

Reference: `~/github/erlang/otp/erts/doc/guides/crash_dump.md`
(canonical documentation of the format -- regenerable via
`mise current`),
`~/github/erlang/otp/lib/observer/src/crashdump_viewer.erl`
(OTP's reference parser; load-bearing for the section-tag set
and the per-section line-format), and
`~/github/erlang/otp/lib/observer/test/crashdump_viewer_SUITE_data/`
(real-world crash dump fixtures shipped in the OTP test suite).
Where the doc and the source disagree, the source wins.

This crate IS a format-reader crate; ADR 0008's
differential-oracle discipline applies. The oracle compares our
parsed output against fields extracted from
`crashdump_viewer:start_link/1` for a corpus of real crash dumps
generated with `mise.toml`-pinned OTP. Round-trip is *not* a
property: this is a read-only crate (rendering crash dumps is
out of domain).

## Scope

A single crate exposing a typed `CrashDump` value, an entry
point `from_bytes` that accepts raw crash dump bytes, typed
projections of the seven summary sections listed below, an
index of all other sections (with raw bodies for consumer
post-processing), and a typed `CrashDumpError` for malformed
input.

### Input shape

```text
pub fn from_bytes(bytes: &[u8]) -> Result<CrashDump<'_>, CrashDumpError>;
```

Crash dumps are UTF-8 text. Bytes that are not valid UTF-8
surface as `CrashDumpError::InvalidUtf8 { offset }`; the
emulator emits ASCII or Latin-1 in nearly all sections, but the
`=binary:` and `=literals` sections may carry hex-encoded
binary values that include arbitrary bytes after decoding.
Decoding those is deferred; the section bodies remain available
as raw bytes via the section index.

The returned `CrashDump<'a>` borrows from `bytes` to keep the
allocation profile flat; consumers wanting an owned value
clone individual fields. This matches the `rizer_beam_format::
ParsedBeam<'a>` shape.

### Output shape

```text
pub struct CrashDump<'a> {
    pub header: CrashDumpHeader,
    pub atoms: AtomTable,
    pub loaded_modules: LoadedModulesSummary,
    pub processes: ProcessSummary<'a>,
    pub ports: PortSummary<'a>,
    pub ets_tables: EtsTableSummary<'a>,
    pub distribution: DistributionSummary,
    pub memory: MemoryInfo,
    pub sections: SectionIndex<'a>,
}

pub struct CrashDumpHeader {
    /// Creation time, as the literal string the emulator wrote
    /// (e.g. "Thu Sep 25 14:23:11 2025"). Format varies across
    /// OTP versions; the parser carries it verbatim.
    pub created: String,
    /// Slogan: the reason for the crash. Verbatim from the
    /// emulator; may be operator-controlled (via
    /// `erlang:halt/1`) or system-generated.
    pub slogan: String,
    /// System version string, e.g. "Erlang/OTP 28 [erts-15.0]".
    pub system_version: String,
    /// Atom count at crash time.
    pub atom_count: u32,
    /// Thread that triggered the dump (e.g. "Scheduler 3", or
    /// "ERTS_INTERNAL_THREAD").
    pub triggering_thread: String,
    /// Verbatim contents of the `Taints:` line (NIFs and drivers
    /// that have loaded native code). `None` when the line is
    /// absent (older OTP, or a node that loaded no NIFs and no
    /// native drivers); `Some("")` when the line is present but
    /// empty. Operationally useful: a crash in a tainted node
    /// points triage at the named NIF / driver as a suspect.
    pub taints: Option<String>,
}

pub struct AtomTable {
    /// Atoms in the order they were emitted by the emulator
    /// (which is the order of the atom-table indices, not the
    /// order of declaration).
    pub atoms: Vec<rizer_symbols::Atom>,
}

pub struct LoadedModulesSummary {
    /// One entry per loaded module. Both `current` and `old`
    /// version sizes are present when the module has both;
    /// only `current` when it is the lone version.
    pub modules: Vec<LoadedModuleEntry>,
    /// Total bytes attributed to loaded code, as reported by
    /// the emulator's summary line. Distinct from the sum of
    /// per-module sizes (which may differ due to alignment).
    pub total_bytes: u64,
}

pub struct LoadedModuleEntry {
    pub module: rizer_symbols::Atom,
    pub current_code_size: u64,
    pub old_code_size: Option<u64>,
}

pub struct ProcessSummary<'a> {
    /// One entry per `=proc:Pid` section. Internal sections
    /// (`=proc_heap`, `=proc_stack`, etc.) for each process
    /// remain in the section index for consumer post-processing.
    pub processes: Vec<ProcessEntry<'a>>,
}

/// OTP encodes links and monitors in the same `Link list` field.
/// `{to,<pid>,#Ref<...>}` becomes `MonitorTarget::Pid`; `{to_atom,name,...}`
/// becomes `MonitorTarget::Name` (pid unavailable without the live node's
/// name table). `{from,...}` entries are the inverse direction and are
/// not captured here.
pub enum MonitorTarget {
    Pid(rizer_symbols::Pid),
    Name(rizer_symbols::Atom),
}

pub struct ProcessEntry<'a> {
    pub pid: rizer_symbols::Pid,
    pub registered_name: Option<rizer_symbols::Atom>,
    pub state: ProcessState,
    pub spawned_as: Option<MfaArgs<'a>>,
    pub message_queue_length: u32,
    /// Total heap words (stack + heap combined; OTP emits `Stack+heap`).
    pub heap_total_words: u64,
    pub old_heap_words: Option<u64>,
    /// Pids this process is linked to.
    pub links: Vec<rizer_symbols::Pid>,
    /// Targets this process monitors, extracted from the `Link list` field.
    pub monitors: Vec<MonitorTarget>,
    /// The process's reduction count at crash time.
    pub reductions: u64,
}

pub struct PortSummary<'a> {
    pub ports: Vec<PortEntry<'a>>,
}

pub struct PortEntry<'a> {
    pub port: rizer_symbols::Port,
    pub state: PortState,
    pub connected_pid: Option<rizer_symbols::Pid>,
    /// Driver or "spawn_driver" string verbatim.
    pub driver: &'a str,
    pub links: Vec<rizer_symbols::Pid>,
}

pub struct EtsTableSummary<'a> {
    pub tables: Vec<EtsTableEntry<'a>>,
}

pub struct EtsTableEntry<'a> {
    /// The pid that owns the table, when applicable.
    pub owner: Option<rizer_symbols::Pid>,
    /// Named-table name if the table is registered, else None.
    pub registered_name: Option<rizer_symbols::Atom>,
    /// Table type as the emulator emits it: "set", "ordered_set",
    /// "bag", "duplicate_bag", or others surfaced verbatim.
    pub table_type: &'a str,
    /// Number of objects.
    pub size: u64,
    /// Bytes consumed (derived from the emulator's `Words:` line,
    /// multiplied by the platform word size).
    pub memory_bytes: u64,
    /// "true" / "false" verbatim; the emulator may have other
    /// values in older versions.
    pub protection: &'a str,
}

pub struct DistributionSummary {
    /// Local node name, when distribution was active.
    pub local_node: Option<rizer_symbols::NodeName>,
    /// Visible peer nodes (`=visible_node:Name`).
    pub visible_nodes: Vec<rizer_symbols::NodeName>,
    /// Hidden peer nodes (`=hidden_node:Name`).
    pub hidden_nodes: Vec<rizer_symbols::NodeName>,
    /// Nodes reachable but not currently connected
    /// (`=not_connected:Name`).
    pub not_connected_nodes: Vec<rizer_symbols::NodeName>,
    /// Whether `=no_distribution` was emitted (i.e. the node
    /// crashed without joining a cluster).
    pub no_distribution: bool,
}

pub struct MemoryInfo {
    /// The OTP standard buckets, in bytes. Each is `Some` when
    /// present in the dump and `None` when absent (older OTP
    /// versions omit some).
    pub total: Option<u64>,
    pub processes: Option<u64>,
    pub system: Option<u64>,
    pub atom: Option<u64>,
    pub binary: Option<u64>,
    pub code: Option<u64>,
    pub ets: Option<u64>,
    /// All other memory keys not pulled into a typed field.
    /// Order is preserved.
    pub other: Vec<(String, u64)>,
}

pub struct SectionIndex<'a> {
    /// Every `=tag` section the parser encountered, in source
    /// order, with byte offsets into the original input. Use
    /// `body_at` to retrieve the raw section body for sections
    /// the typed projections do not handle.
    pub sections: Vec<SectionRef<'a>>,
    pub source: &'a [u8],
}

#[derive(Copy, Clone)]
pub struct SectionRef<'a> {
    /// The literal tag name, e.g. "proc", "ets", "binary".
    /// Borrowed from the source bytes; no heap allocation.
    pub tag: &'a str,
    /// The post-colon identifier, when the section's tag has
    /// one (e.g. for `=proc:<0.42.0>`, the id is `<0.42.0>`).
    /// Borrowed from the source bytes.
    pub id: Option<&'a str>,
    /// Byte range in the source for the section's body
    /// (everything between this section's `=tag` line and the
    /// next `=tag` line or end-of-file).
    pub body_offset: usize,
    pub body_len: usize,
}

impl<'a> SectionIndex<'a> {
    pub fn body_at(&self, section: &SectionRef<'a>) -> &'a [u8];
    pub fn iter_sections(&self, tag: &str) -> impl Iterator<Item = &SectionRef<'a>>;
}

pub enum ProcessState {
    Running,
    Runnable,
    Waiting,
    Suspended,
    Garbing,
    Exiting,
    /// Verbatim string for shapes the parser does not classify.
    Other(String),
}

pub enum PortState {
    Connected,
    Closing,
    /// Verbatim string for shapes the parser does not classify.
    Other(String),
}

pub struct MfaArgs<'a> {
    pub module: rizer_symbols::Atom,
    pub function: rizer_symbols::Atom,
    /// Either a list of arguments rendered as Erlang source, or
    /// a numeric arity when the emulator omits the args list.
    pub args: MfaArgsKind<'a>,
}

pub enum MfaArgsKind<'a> {
    /// The emulator emitted the spawn args in source form.
    Source(&'a str),
    /// The emulator emitted only the arity.
    Arity(u8),
}
```

### Error type

```text
pub enum CrashDumpError {
    /// Bytes are not valid UTF-8.
    InvalidUtf8 { offset: usize },

    /// The first non-empty line is not the canonical
    /// `=erl_crash_dump:0.5` (or similar) header tag.
    MissingHeader,

    /// A required header field (created, slogan, system_version,
    /// or thread) was absent.
    MissingHeaderField { field: &'static str },

    /// A typed projection's value has the wrong shape (e.g. the
    /// memory total is not parseable as u64, the atom count is
    /// not a number).
    SectionShape {
        tag: &'static str,
        line: u32,
        detail: String,
    },

    /// The dump was truncated: the `=end` marker is missing AND
    /// the final section's body looks incomplete (e.g. mid-line
    /// at EOF). Truncation alone (no `=end`) is informational
    /// and surfaces via [`CrashDump::is_truncated`]; this error
    /// fires only when the truncation prevents typed extraction
    /// of a header field.
    TruncatedAtRequiredField { tag: &'static str },
}
```

`CrashDumpError` implements `std::error::Error` and `Display`.

### Truncation handling

```text
impl<'a> CrashDump<'a> {
    /// True when the dump lacks the canonical `=end` marker.
    /// Most real-world dumps from disk-full or out-of-memory
    /// failures lack it; consumers should not treat truncation
    /// as a hard error unless they need a specific section that
    /// did not finish writing.
    pub fn is_truncated(&self) -> bool;
}
```

A truncated dump is *parseable* up to the point of truncation;
typed projections fall back to defaults when their feeding
section is incomplete. This matches `crashdump_viewer`'s own
behaviour: it shows what is readable and marks the dump as
truncated in the header.

## Out of scope

### Out of domain

- **Writing crash dumps.** This is a read-only crate. The
  emulator emits dumps; we read them. Synthetic dump generation
  for testing lives in the test fixtures, not the crate's
  public surface.
- **Live runtime introspection.** The crate parses files;
  it does not connect to live nodes. Runtime introspection
  is `rizer-cluster`'s domain.
- **Crashdump rendering.** No `Display` for `CrashDump` that
  emits the original text format. Consumers wanting prose
  render their own.
- **Crashdump diff.** A `diff_dumps(left, right)` analogue to
  `rizer-beam-diff` is plausible but lives in a future
  `rizer-crashdump-diff` crate. Lands when a real
  diff-consumer surfaces the need.
- **Salsa, async runtimes, logging.** Sans-io per ADR 0002.

### Deferred (with engineering reason)

- **Term decoding for `=proc_heap`, `=proc_stack`,
  `=proc_dictionary`, `=proc_messages`, `=persistent_terms`,
  `=literals`, `=binary` sections.** These sections carry term
  values rendered in the emulator's external term-text format
  (a custom encoding distinct from ETF and from canonical
  Erlang source). v0.1 surfaces the section bodies as raw bytes
  via the section index; consumers needing typed extraction
  decode the bodies themselves. Engineering reason: the
  term-text format is undocumented outside `crashdump_viewer.erl`'s
  source; reverse-engineering it correctly requires a separate
  focused commit with its own oracle. Lands when a consumer
  needs typed extraction.
- **Allocator details (`=allocator:Name`).** The per-allocator
  sections carry deeply nested allocator-implementation-specific
  state. v0.1 surfaces them via the section index without
  typed projection; allocator analysis lands when a consumer
  needs it. The seven OTP standard memory buckets in `MemoryInfo`
  cover the common cases.
- **Scheduler / run-queue typed projections.** v0.1 surfaces
  these via the section index; typed projections (per-scheduler
  state, run-queue depths, dirty-CPU-scheduler info) land when
  a consumer surfaces the need.
- **Hash-table / index-table internal counts.** `=hash_table:Name`
  and `=index_table:Name` carry emulator-internal hash bucket
  fill rates. v0.1 surfaces them via the section index; typed
  projection is deferred.
- **Fun-table extraction.** `=fun` sections list anonymous funs.
  v0.1 surfaces them via the section index.
- **Timer extraction.** `=timer:Pid` sections list pending
  timers. v0.1 surfaces them via the section index.
- **Older-than-OTP-26 dumps.** v0.1 targets OTP 26+ crash dump
  format. Older OTP versions emit subtly different fields;
  back-compat surfaces as deferred until a consumer surfaces
  the need (per the `mise.toml`-pinned toolchain discipline).
- **Differential oracle for older OTP versions.** The oracle
  runs against the `mise.toml`-pinned OTP. Cross-version
  validation is deferred per the `rizer-beam-diff` precedent
  (multi-toolchain build pipeline question).

## Definition of done for v0.1

- `CrashDump`, `CrashDumpHeader`, `AtomTable`,
  `LoadedModulesSummary`, `ProcessSummary`, `PortSummary`,
  `EtsTableSummary`, `DistributionSummary`, `MemoryInfo`,
  `SectionIndex`, and their nested types implemented.
- `from_bytes` implemented; total over input shape; returns
  `Result`; never panics on user input.
- `CrashDumpError` with all five variants reachable via unit
  tests.
- Real-fixture corpus: at minimum three committed
  crash dump fixtures under
  `crates/rizer-crashdump/tests/fixtures/`:
  - `minimal.dump`: a small synthetic crash dump generated by
    `erlang:halt("test crash")` on a fresh node. Exercises
    every required header field and the basic section set.
  - `with-distribution.dump`: a dump from a node that joined
    a cluster, exercising `=visible_node`, `=hidden_node`,
    `=not_connected`.
  - `with-many-processes.dump`: a dump from a node that
    spawned >1000 processes, exercising the process-table
    parser at non-trivial scale.
  Fixtures regenerate via `cargo xtask gen-crashdump-fixtures`
  which spins up an ephemeral OTP node, triggers a dump, and
  copies the result. Generation is hermetic: the node spawns
  with `-noshell -no_epmd`, runs a known halt sequence, and
  exits.
- Differential oracle per ADR 0008: a probe escript drives
  `crashdump_viewer:start_link/1` against each fixture and
  emits the typed-extracted fields (atoms, modules, processes,
  ports, ETS, distribution, memory) as a TOML
  digest. Our parser's output is asserted to match the digest.
  Probe lives at `crates/xtask/oracles/crashdump/probe.erl`;
  digest at `crates/rizer-crashdump/tests/fixtures/crashdump_oracle.toml`.
- Section-index property tests: every section in the source
  is indexed; the body offsets / lengths sum to the file size
  minus the line-tag bytes; iter_sections by tag returns the
  same entries that the full index has with that tag.
- Per-section unit tests covering each typed projection's
  "wrong shape" failure path.
- Layer 3 entry in `crates/xtask/src/main.rs::layer_map`.
  All five gates green.
- Scope-doc Status set to `ready` (Release: v0.1) and the
  per-crate at-a-glance row in `02-roadmap.md` updated.

## Trust model

Inputs are user-supplied crash dump bytes from the user's own
emulator. Same-access caveat applies: a user analysing their
own node's crash. The parser fails clean on malformed input
(returns `Err`, never panics) but does not defend against
adversarial input designed to exhaust resources -- per the
trust model, that is out of scope.

Truncation is *not* an error condition; it is a fact of
real-world dumps (disk-full, container-killed) and is exposed
via `is_truncated()`.

## Performance budget

- Workload: per-crash-dump-file. Sizes range from a few hundred
  KB (small library application crash) to multiple GB (large
  production node with millions of processes / large heaps).
  The parser is single-pass over the bytes; allocation is
  one `Vec` per typed projection plus a `SectionIndex` of
  borrows.
- Budget: linear in file size, under 2 seconds per GB on a
  modern machine for the typed-projection pipeline. The
  section-index build is the hot path; per-line parsing of
  typed projections is post-index.
- Benchmarks: a `criterion` bench against a synthetic 100MB
  fixture earned at v0.1 because the multi-GB workload is
  realistic and unbounded growth would surface only at scale.
  The bench measures `from_bytes` end-to-end; the budget
  asserts a 100MB dump parses in under 200ms on the CI host.

## Test strategy

- **Unit tests.** Per-error-variant tests with hand-constructed
  invalid inputs (missing header, malformed memory line,
  truncated mid-section). Per-typed-projection happy-path tests
  with hand-crafted minimal dumps (a `MemoryInfo`-only fragment,
  a single-process fragment, etc.).
- **Real fixtures.** Three committed crash dumps. Tests assert
  per-fixture: header field values, process count, ETS table
  count, distribution shape.
- **Differential oracle.** Per ADR 0008. Probe drives
  `crashdump_viewer` and emits a TOML digest; our parser's
  output matches. Regenerate via
  `cargo xtask gen-crashdump-oracle` against `mise.toml`-pinned
  OTP.
- **Property tests.** Section-index invariants
  (offset/length-sum, tag-iteration consistency, no overlapping
  bodies). `from_bytes` total: never panics on any byte
  sequence (proptest-generated; clipped to a max length to keep
  test time bounded).
- **No fuzz target at v0.1.** The proptest covering "never
  panics on any byte sequence" is the close-substitute. A
  cargo-fuzz target lands when a proptest failure surfaces a
  shape proptest cannot generate.

## Runtime stance

Sans-io per ADR 0002. Pure data + pure parser. The borrowed
`CrashDump<'a>` shape is intentional: zero-copy where the
input is already in memory, with the consumer choosing whether
to materialise owned data. Std-only plus `rizer-symbols`.
`rizer-etf` is *not* a direct dep at v0.1: term-text decoding
for `=proc_heap` etc. is deferred, and the emulator's internal
text format differs from ETF anyway. No `unsafe`, no panics on
user input.

## Open questions

1. **Pid / Port format compatibility.** The crash dump renders
   pids as `<0.42.0>` and ports as `#Port<0.4>`. These are
   not the canonical OTP-26 dist-protocol shapes
   `rizer-symbols::Pid` carries (which include a `creation`
   field the textual format does not emit). v0.1 synthesises
   `creation = 1` as a sentinel for crashdump-origin pids and
   ports. ADR 0012 makes any `u32` value (including 0) valid;
   the choice of 1 keeps crashdump-origin identifiers
   distinguishable from live local-encoding identifiers
   (which carry creation=0 per OTP's
   `DFLAG_LOCAL_EXT`/`DFLAG_ETS_COMPRESSED` paths). The
   distinction is internal to rizer-crashdump consumers; the
   API surface communicates the origin separately.
2. **Atom-table cap.** A pathological dump could declare
   `atom_count: u32::MAX`; v0.1 rejects allocations above a
   sanity cap (e.g. 10M atoms) with `SectionShape`. The cap is
   a correctness bound, not a security limit; it prevents
   accidental OOM on a corrupted dump.
3. **Section-tag tag namespace.** v0.1 enumerates the tags
   from `crashdump_viewer.erl`'s `tag_to_atom/1`. New OTP
   versions may add tags; the section index carries them as
   `Other` (any unknown tag flows into `SectionRef.tag` as the
   raw string). Typed projections do not yet handle them.
4. **Synthetic-dump generator hermeticity.** The
   `gen-crashdump-fixtures` xtask spawns an OTP node and
   triggers a dump. Test-host instability (e.g. EPMD already
   running, port collisions) could break regeneration. Mitigation:
   the xtask uses `-no_epmd -name nonode@nohost`. If this
   proves brittle, the fallback is to commit pre-built fixtures
   without a regeneration recipe (a precedent rizer has
   declined elsewhere). v0.1 ships with regeneration; if
   problems surface, revisit.

## Notes on design choices

Three load-bearing decisions:

- **Section index + typed projections, not "everything typed."**
  The crashdump format has 25+ section tags, several of which
  encode emulator-internal state in custom text formats. v0.1
  ships typed projections for the seven highest-value summary
  sections (header, atoms, loaded modules, processes, ports,
  ETS tables, distribution, memory) and surfaces every other
  section via the index for consumer post-processing.
  Tool-builder test: the typed projections cover the questions
  a triage-dashboard, a CI-failure-grepper, or a node-postmortem
  tool asks first; the section index gives a programmatic
  escape hatch for the rest. Shipping typed projections for
  all 25 tags would multiply the v0.1 surface and oracle
  burden without clear consumer benefit.
- **Borrowed `CrashDump<'a>` for zero-copy reads.** Crash dumps
  can be multi-GB; copying every borrowed string into owned
  data would multiply memory usage. The borrow shape lets
  consumers choose the materialisation cost. Owned forms (e.g.
  `String` for `header.slogan`) are used where the raw bytes
  pass through utf8-validation that the borrow couldn't avoid.
- **`crashdump_viewer.erl` as the load-bearing reference.** The
  format documentation is informal; the parser source is
  authoritative. Where they disagree (and they do, especially
  on field ordering within a section), source wins. The
  oracle pins this: any divergence between our parser and
  `crashdump_viewer`'s output surfaces as a failed differential
  test.
