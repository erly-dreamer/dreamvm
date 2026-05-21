# rizer-crashdump-diff

Status: ready
Release: v0.1
Layer: 4 (see xtask layer map; depends on `rizer-symbols` and
`rizer-crashdump`)

## What this crate is

A structural diff over two `rizer_crashdump::CrashDump<'a>`
values. Input is a pair of already-parsed crashdumps; output is
a `CrashDumpDiff` value enumerating what changed across the
header, process table, loaded modules, ETS tables,
spawned-as MFA distribution, and the memory buckets. The crate
decides nothing about whether a delta indicates a *bug*, a
*capacity regression*, or a *misconfiguration*; it surfaces the
*shape* of the change between the two snapshots, normalised once
so consumers do not redo per-section sifting work.

The forcing function is the toolbox-grade test: any consumer that
holds two dumps -- "the dump from Tuesday" and "the dump after
the incident" -- reaches for "give me the structural deltas"
within the first hour of work. Today the only implementation
lives embedded inside `rizer-crashdump-inspector`'s engine;
promoting it to a focused sibling crate gives the next tool
builder a reusable primitive and pairs with
`rizer-crashdump-resolver` as the second member of the Phase 7.5
view-crate cluster.

What this crate is *not*: it is not a parser, it does not perform
heap-content diffing (a hypothetical `rizer-erl-term-diff` does
that, consuming `ResolvedTerm` from `rizer-crashdump-resolver`),
and it does not classify deltas by significance. It consumes
already-decoded `CrashDump<'a>` values and walks their typed
projections. The format-reader / diff split mirrors
`rizer-beam-diff`'s shape relative to `rizer-beam-format`.

This is a view crate per ADR 0010: structural computation over
already-validated upstream data. It inherits `rizer-crashdump`'s
differential oracle; it does not own one. The bias-risk that
ADR 0008 exists to catch is pinned upstream by the oracle on the
crashdump section parsers.

Reference:
`~/github/erlang/otp/lib/observer/src/crashdump_viewer.erl` (the
canonical OTP reader, whose section accessors define the fields
we diff over); the existing `compute_diff` implementation in the
rizer-tools project's crashdump engine is the starting point but
not the oracle (see *Notes on design choices* for the divergences).

## Scope

A single crate exposing a `CrashDumpDiff` value, per-axis delta
types, and a single entry point that walks two `CrashDump<'a>`
inputs and emits the combined diff. Identity types live in
`rizer-symbols`; this crate does not define a parallel `Pid` or
`Atom`.

### Inputs

```text
pub fn diff<'a>(a: &CrashDump<'a>, b: &CrashDump<'a>) -> CrashDumpDiff;
```

Total over both inputs. Walks each axis once. No errors: if both
inputs decoded cleanly enough to construct, the diff itself
cannot fail. No options struct at v0.1; the inspector's
`compute_diff` has none and the toolbox primitive matches.
Thresholding, sorting, and presentation policy are consumer
choices.

The borrowed `CrashDump<'a>` shape lets callers diff dumps that
share a lifetime or have independent backing buffers without
forcing materialisation. The diff value itself is owned;
borrowed identifiers from either dump are interned through
`rizer-symbols` or copied into owned strings where the borrow
shape would force a unifying lifetime.

### Output

```text
pub struct CrashDumpDiff {
    /// Header field deltas: slogan, system version, creation
    /// timestamps. The dumps' headers are largely diagnostic
    /// strings; the diff carries both sides verbatim.
    pub header: HeaderDelta,

    /// Per-bucket memory deltas: one entry per memory category
    /// whose value differs between the two dumps. Categories
    /// with `bytes_a == bytes_b` are omitted so `diff(x, x)` is
    /// structurally empty. Raw bytes and percent change; no
    /// thresholding -- consumers filter to taste.
    pub memory: Vec<MemoryCategoryDelta>,

    /// Net change in process count (b - a). Negative when
    /// processes have exited; positive when new ones spawned.
    pub process_count_delta: i64,

    /// Per-process heap-word deltas for processes present in
    /// both dumps. Both growth and shrinkage included; sort
    /// order is deterministic (see *Diff semantics*).
    pub heap_deltas: Vec<HeapDelta>,

    /// Loaded-module deltas: added, removed, version-changed,
    /// hot-code-load. Keyed by module name.
    pub modules: Vec<ModuleDelta>,

    /// Spawned-as MFA distribution deltas: per-MFA process
    /// count change. Raw counts on both sides; thresholding
    /// is the consumer's job.
    pub spawned_as: Vec<SpawnedAsDelta>,

    /// ETS table deltas: added, removed, grew, shrunk.
    /// Registered tables only at v0.1 (see *Open questions*).
    pub ets_tables: Vec<EtsTableDelta>,
}

pub struct HeaderDelta {
    pub slogan_changed: bool,
    pub slogan_a: String,
    pub slogan_b: String,
    pub system_version_changed: bool,
    pub system_version_a: String,
    pub system_version_b: String,
    pub created_a: String,
    pub created_b: String,
}

pub struct MemoryCategoryDelta {
    /// Bucket name ("total", "processes", "system", "atom",
    /// "binary", "code", "ets", or any "other" bucket the
    /// dump emitted).
    pub name: String,
    pub bytes_a: u64,
    pub bytes_b: u64,
    /// Byte difference (b - a); signed.
    pub delta: i64,
    /// Percentage change relative to a, or `None` when a was
    /// zero (avoids inf / NaN for new buckets).
    pub pct_change: Option<f64>,
}

pub struct HeapDelta {
    pub pid: rizer_symbols::Pid,
    /// Registered name on the b-side (the "new" dump), if any.
    ///
    /// Naming convention: the unsuffixed field is the b-side value;
    /// the `_a`-suffixed field is the a-side ("old" dump). This matches
    /// the `delta = b - a` orientation used throughout `CrashDumpDiff`.
    /// Consumers displaying a single name should prefer `registered_name`
    /// (b-side); consumers detecting renames or unregistration compare
    /// both fields.
    pub registered_name: Option<rizer_symbols::Atom>,
    pub registered_name_a: Option<rizer_symbols::Atom>,
    /// Spawned-as MFA at b-side; carried for display
    /// convenience. None when the dump omitted it.
    pub spawned_as: Option<String>,
    pub heap_words_a: u64,
    pub heap_words_b: u64,
    /// Word delta (b - a); signed. Both growth and shrinkage
    /// surface here.
    pub delta: i64,
    pub pct_change: Option<f64>,
}

pub struct ModuleDelta {
    pub module: rizer_symbols::Atom,
    pub change: ModuleChange,
}

pub enum ModuleChange {
    /// Module present only in dump b.
    Added { current_code_size: u64 },
    /// Module present only in dump a.
    Removed { old_code_size: u64 },
    /// Current-code size changed; no old-code retained on
    /// either side.
    VersionChanged {
        old_current: u64,
        old_old: Option<u64>,
        new_current: u64,
        new_old: Option<u64>,
    },
    /// Old code retained on the b-side, indicating a hot
    /// code load happened between dumps.
    HotCodeLoad {
        current_size: u64,
        old_code_size: u64,
    },
}

pub struct SpawnedAsDelta {
    /// Module:Function/Arity string verbatim. The crashdump
    /// emits MFA in source-or-arity form (see
    /// `rizer_crashdump::MfaArgsKind`); the diff renders it
    /// to a single string for set-difference keying.
    pub mfa: String,
    pub before_count: usize,
    pub after_count: usize,
}

pub struct EtsTableDelta {
    /// Registered table name. v0.1 keys ETS deltas by name;
    /// unnamed tables are skipped (see *Open questions*).
    pub name: rizer_symbols::Atom,
    pub change: EtsChange,
}

pub enum EtsChange {
    Added { size: u64, memory_bytes: u64 },
    Removed { size: u64, memory_bytes: u64 },
    Grew {
        old_size: u64,
        new_size: u64,
        old_memory: u64,
        new_memory: u64,
    },
    Shrunk {
        old_size: u64,
        new_size: u64,
        old_memory: u64,
        new_memory: u64,
    },
}
```

`Vec<...>` (not `BTreeMap`) is used per-axis because the diff
emits a flat list of changed entries and the natural ordering is
domain-specific (e.g. heap deltas sort by absolute delta
descending; ETS deltas by table name). Each axis documents its
sort order under *Diff semantics*; consumers wanting alternative
orders re-sort the slice.

### Diff semantics

- **Header.** Field-by-field equality. Slogan, system version,
  and creation timestamps are diagnostic strings; both sides are
  carried so consumers can render side-by-side. No structural
  parse of the version string -- the inspector's
  `extract_otp_version` heuristic is presentation-layer policy
  and lives in the consumer.
- **Memory.** Set union over bucket names from both dumps.
  Missing buckets (older OTP, partial dump) appear as zero on
  the missing side, so the delta is the present side's value.
  No thresholding; raw deltas and `pct_change` flow through.
- **Process matching.** By `Pid`. The dump emits pids as
  `<0.42.0>`-shape and `rizer-crashdump` interns them via
  `rizer-symbols::Pid` with a synthetic `creation` per the
  parent crate's open question; the same pid in two dumps from
  the same node round-trips to the same `Pid` value, which is
  the correct match key. Registered-name matching is an
  alternative consumers may want for "the same logical process
  was restarted under a new pid"; v0.1 declines, see *Open
  questions*. Processes in only one dump contribute to
  `process_count_delta` but do not appear in `heap_deltas`
  (which is the matched-pair axis).
- **Heap deltas.** Per-process heap-word delta for processes
  present in both dumps. Both growth (positive delta) and
  shrinkage (negative delta) surface; the inspector's "growers
  only" filter is presentation-layer policy and is dropped.
  Sort order: descending by `delta.abs()`, tie-break by
  `pid.to_string()` ascending, so the order is deterministic
  regardless of HashMap iteration.
- **Modules.** By module name. Added / Removed / VersionChanged
  / HotCodeLoad mirror the inspector's classification; the
  variants encode the four shapes a code-load policy cares
  about. Sort order: ascending by module name.
- **Spawned-as.** Set union over MFA strings from both dumps.
  Raw counts on both sides; the inspector's 10%-threshold
  filter is dropped (the toolbox version emits every change
  and lets consumers filter). Sort order: ascending by MFA
  string. Processes whose `spawned_as` is `None` are excluded
  from the count maps -- they have no MFA key.
- **ETS tables.** Set union over registered names. Unnamed
  tables (anonymous `ets:new(_, [])`-shape) are skipped at
  v0.1; their identity across dumps is the runtime-assigned
  `tid`, which `rizer-crashdump` does not currently carry as a
  stable key. See *Open questions*. Grew vs Shrunk is decided
  by the size delta; same-size-but-different-memory entries
  surface under whichever direction the memory delta points.
  Sort order: ascending by name.

## Out of scope

### Out of domain

- **Pretty-printing the diff.** No `Display` impl that emits
  prose. Consumers wanting rendering write their own; the
  rizer-crashdump-inspector renderer is the case study and
  belongs there. Mirrors `rizer-crashdump`'s posture.
- **Thresholding deltas.** The inspector applies a 10%-change
  threshold to memory and spawned-as deltas; that is
  presentation-layer policy and is the consumer's call.
  Toolbox primitive emits raw deltas.
- **Heap-content diff.** Comparing the `ResolvedTerm` shapes of
  two process heaps is a future
  `rizer-erl-term-diff` (anticipated; consumes
  `rizer-crashdump-resolver`). Not this crate.
- **Three-way diff.** Surfacing the diff of `(a, b)` is in
  scope; resolving `(a, b, c)` for a multi-dump correlation
  consumer is not. That's a `rizer-crashdump-diff-set` shape
  (different aggregation -- pairwise vs. set-of-states),
  carrying different invariants.
- **Live-runtime diff.** Comparing a dump against a live node's
  state is `rizer-rpc` plus a hypothetical
  `rizer-process-info` adapter -- different protocol, different
  shape. The diff is file-against-file.
- **Salsa, async runtimes, logging.** Sans-io per ADR 0002.

### Must build before ready

- **Scheduler / dirty-scheduler / run-queue diff.**
  Tool-builder test: a triage consumer wants to know whether
  scheduler load shifted between dumps, dirty schedulers grew,
  or run-queue depth spiked. The data is in the parent crate
  today (`rizer-crashdump` exposes scheduler-info and dirty-
  run-queue projections). The obvious shape is a
  `SchedulerDelta` struct carrying per-scheduler reductions
  delta and a run-queue-length delta, mirroring the process
  `HeapDelta` pattern. Lands before the crate ships ready.
- **Allocator diff.** Tool-builder test: a memory-investigation
  consumer wants per-allocator size deltas (eheap_alloc,
  binary_alloc, etc.). The parent crate exposes
  `Vec<AllocatorInfo>`; the diff is set-keyed by allocator
  name, each entry carrying mbcs/sbcs size deltas. Obvious
  shape -- mirrors the `EtsTableDelta` keyed-by-identity
  pattern. Lands before the crate ships ready.
- **Atom-table diff.** Tool-builder test: atoms added between
  dumps point at code that ran (each `list_to_atom/1` or
  module load adds entries). The `AtomTable`'s `Vec<Atom>` is
  index-ordered; a useful diff is set-difference over names.
  The implementation is one screen of code: collect both
  tables into `BTreeSet<&str>`, emit added/removed vecs.
  Lands before the crate ships ready.
- **Stack-trace diff (coarse structural).** A per-process
  stack-trace comparison that ignores volatile mid-call
  frames (reduction counts, compiler-generated funs) and
  focuses on the top-level MFA sequence is useful for triage:
  "these two crashes have the same call stack shape" vs "the
  stacks diverged." The coarse form -- normalise each frame to
  its `{Module, Function, Arity}` and diff the resulting
  sequences -- does not require a full normalisation policy
  and the data is in the parent crate. Lands before the crate
  ships ready. A richer frame-level normalisation (noise
  removal, OTP-internal frame suppression) is a follow-on
  once the coarse form has been tested against real dump pairs.

### Deferred (with engineering reason)

- **Persistent-term diff.** Tool-builder test: a consumer
  comparing two dumps from the same long-running node wants to
  see "this persistent-term key was added / changed / removed
  between dumps." Engineering reason: the persistent-terms
  section in `rizer-crashdump` is term-decoded lazily
  (`parse_persistent_terms` returns `Vec<PersistentTermEntry>`
  whose values are `TermValue` with un-chased `HeapPointer`s);
  a structural diff over those values requires either a
  pre-resolution step via `rizer-crashdump-resolver` or a
  pointer-aware compare that knows when two `HeapPointer(addr)`
  values are equivalent. Lands once `rizer-erl-term-diff`
  exists; the persistent-term axis composes naturally on top
  of it.
- **Port diff.** Tool-builder test: ports added / removed /
  reconnected across dumps surface I/O-layer changes (a driver
  crashed, a port restarted with a new pid). Engineering
  reason: port identity in the dump is the `Port` value, but
  ports are typically driver-keyed in a useful diff (e.g. "the
  TCP port for connection X moved between dumps"). A keying
  scheme that is not driver-aware collapses unrelated ports;
  a driver-aware one requires knowing each port's driver type
  and applying a per-driver key extraction rule. The correct
  shape depends on whether the diff is identity-keyed (raw
  `Port` values only) or driver-keyed, and driver-key
  extraction rules vary across OTP's built-in drivers plus
  user-defined drivers. Landing the identity-keyed form first
  and adding driver-keyed matching as a follow-on is the
  straightforward path; that landing is deferred until the
  port section of `rizer-crashdump` is stable enough to cite.
- **Cross-OTP-version diff.** Tool-builder test: dumps from
  the same node taken across an OTP upgrade should diff cleanly,
  not surface every emulator-internal-string change as a
  delta. Engineering reason: the workspace pins a single OTP
  toolchain in `mise.toml`; multi-version fixture regeneration
  would require either committing pre-built dumps (drift risk)
  or a multi-toolchain build pipeline. Same blocker as the
  cross-version absform diff in `rizer-beam-diff`. Lands when
  the multi-toolchain question is resolved.

## Definition of done for v0.1

- `diff`, `CrashDumpDiff`, `HeaderDelta`,
  `MemoryCategoryDelta`, `HeapDelta`, `ModuleDelta`,
  `ModuleChange`, `SpawnedAsDelta`, `EtsTableDelta`, `EtsChange`
  implemented; total over the documented input shapes.
- Every diff axis has unit tests covering: same input -> empty
  diff; one-side-only addition; one-side-only removal; both
  changed.
- Real-fixture corpus: tests load pairs from the existing
  `rizer-crashdump` fixture set
  (`minimal.dump`, `with-distribution.dump`,
  `with-many-processes.dump`) via
  `rizer_crashdump::CrashDump::from_bytes`, then call `diff` and
  assert per-pair on a committed
  `tests/fixtures/diff_expected.toml` digest summarising
  per-axis counts (memory.changed, heap.count, modules.added,
  modules.removed, ets.added, ets.removed, etc.). At minimum:
  - `diff(minimal, minimal)` produces an empty diff (identity).
  - `diff(minimal, with-distribution)` surfaces module and
    process-count deltas with a documented expected count.
  - `diff(with-distribution, with-many-processes)` exercises
    every populated axis.
  Digest regenerates via a small helper in
  `cargo xtask gen-crashdump-diff-fixtures`.
- Property test: `diff(x, x)` is empty for every fixture
  (identity).
- Property test: `diff(a, b).process_count_delta ==
  -diff(b, a).process_count_delta` for every fixture pair
  (count-axis swap inversion). Same property over each
  set-difference axis (modules added on one side equals modules
  removed on the swap, and vice versa).
- Layer 4 entry in `crates/xtask/src/main.rs::layer_map`. All
  five gates green.
- Scope-doc Status set to `ready` (Release: v0.1) and the
  per-crate at-a-glance row in `02-roadmap.md` updated.

## Trust model

Inputs are validated by `rizer-crashdump` upstream. The diff
inherits that trust posture: malformed dumps cannot reach this
crate (those paths return `CrashDumpError` at construction
time). The diff itself cannot fail; missing fields on either
side surface as zero or `None` per the per-axis semantics, not
as errors. Same-access caveat applies: a user diffing their own
node's dumps.

## Performance budget

- Workload: per-pair. Two dumps of a typical production node
  carry low-thousands of processes, hundreds of loaded modules,
  hundreds of ETS tables, and a handful of memory buckets.
  Largest realistic pairs (a node with millions of processes)
  reach hundreds of thousands of process entries per side.
- Budget: linear in `max(|a|, |b|)` across each axis. HashMap
  construction over processes / modules / ETS dominates;
  per-axis walk is O(n + m). Under 50 ms per typical pair;
  sub-second on million-process pairs.
- Benchmarks: not earned at v0.1. The diff is downstream of
  expensive parse work; consumers measure end-to-end (parse +
  diff) and the diff layer is rarely the bottleneck. A
  Criterion bench earns its place if a consumer surfaces a hot
  path through the diff (a triage UI rendering rolling diffs
  across a dump corpus would be the trigger).

## Test strategy

ADR 0010 view-crate inheritance applies: the diff's logic is
structural computation over already-validated `rizer-crashdump`
data, with no field-extraction defaults, no arity validation,
and no multi-shape dispatch over input sums. Bias-risk
equivalent to a format decoder is absent -- the upstream
oracle pins the section parses, and the diff only walks.
Concretely:

- **Unit tests.** Hand-construct minimal `CrashDump<'a>` values
  for each axis (or build per-axis fragments via the parent
  crate's public types); assert the produced `CrashDumpDiff`
  shape. Per-`ModuleChange`-variant and per-`EtsChange`-variant
  tests exercise each classification path.
- **Real-fixture diff tests.** Reuse the three committed
  `rizer-crashdump` fixtures. Each test pair loads both
  dumps via `from_bytes`, calls `diff`, and asserts on a
  committed `diff_expected.toml` digest (per-axis counts).
  Regenerate via `cargo xtask gen-crashdump-diff-fixtures`.
- **Property tests.** Identity: `diff(x, x)` is empty for any
  fixture-derived `CrashDump`. Count-axis swap inversion:
  `diff(a, b).process_count_delta ==
  -diff(b, a).process_count_delta`; same for the
  `modules.added` / `modules.removed`, `ets_tables` Added /
  Removed, and spawned-as positive/negative mappings.
- **No fuzz target.** Input is bounded by the upstream parser
  (which has its own proptest coverage); adding a fuzz target
  here would re-test the same surface.
- **No dedicated differential oracle.** Per ADR 0010, the
  upstream `rizer-crashdump` oracle covers section-decode
  bias. The diff's correctness is exercised via the combined
  real-fixture + property + per-shape unit tests above.

## Runtime stance

Sans-io per ADR 0002. Pure data + diffing. `Send + Sync +
'static` at the public surface; the diff value is owned and
does not borrow from the input dumps. Std-only plus
`rizer-symbols` and `rizer-crashdump`. No `unsafe`, no panics
on user input.

Serde is opt-in via the `serde` feature per ADR 0014 and pulls
in matching features on `rizer-symbols` and `rizer-crashdump`.
`CrashDumpDiff` and its supporting types are the natural
serialise targets (consumers shipping diff snapshots over the
wire or persisting them between runs).

## Open questions

1. **10%-threshold removal.** The inspector's `compute_diff`
   filters memory and spawned-as deltas by a 10% change
   threshold. The toolbox version emits raw deltas and lets
   consumers filter. The trade-off: raw-delta output produces
   noisier `Vec`s for consumers that want "interesting
   changes only," but the threshold lives at the wrong layer
   in the toolbox (presentation policy in a structural
   primitive). v0.1 ships raw deltas; revisit if a consumer
   surfaces a real cost from the noise.
2. **ETS matching by name vs by `tid`.** v0.1 keys ETS deltas
   by registered name and skips anonymous tables. Anonymous
   tables identified by `tid` would need a stable `tid` key on
   `EtsTableEntry` (the current shape carries the type and
   owner pid but not `tid`). Lands once `rizer-crashdump`
   surfaces `tid` or a consumer surfaces a need that forces
   the question.
3. **Process matching by registered name.** v0.1 matches by
   `Pid`. A consumer wanting "this gen_server was restarted
   under a new pid" would want name-based matching as a
   secondary axis. Sign-off needed: does the diff surface that
   case as a separate `process_renamed` axis (process exited
   with one pid, a process under the same name appeared with
   a different pid), or do consumers compose two diffs (one
   pid-keyed, one name-keyed)? Pid-keyed is the v0.1 default;
   the name-keyed extension is additive.
4. **Scheduler / allocator diff at v0.1.** Currently classified
   as deferred above. Sign-off needed: does the toolbox-builder
   test demand at least a basic scheduler-reductions delta
   axis at v0.1, or is "no precedent in the inspector, no
   consumer surfaced" sufficient to defer? The data is present
   in `rizer-crashdump` either way.
5. **Heap-delta directionality.** v0.1 emits both growth and
   shrinkage with a signed `delta` and sorts by
   `delta.abs()` descending. The inspector emits growers only.
   The toolbox direction is "emit everything"; revisit if a
   consumer surfaces a cost from the additional shrinkage
   entries.
6. **Diff-rendering helper crate.** A `rizer-crashdump-diff-
   render` companion crate that consumes `CrashDumpDiff` and
   produces text or HTML output is anticipated but not yet on
   the roadmap. The split keeps this crate's surface narrow;
   adding the renderer here would conflate primitive-and-
   policy.

## Notes on design choices

Five load-bearing decisions worth calling out:

- **Borrowed `&CrashDump<'a>` inputs, owned `CrashDumpDiff`
  output.** The pre-existing inspector `compute_diff` operates
  on `OwnedCrashDump` (rizer-tools-internal). The toolbox
  version takes the borrowed parent-crate type directly; no
  forced materialisation. The output is owned because consumers
  hold the diff independently of either input dump (e.g.
  serialised to disk, shipped over the wire), and a borrowed
  output would force lifetime gymnastics at every consumer.
- **Raw deltas, no thresholding.** The inspector applies a 10%
  threshold to memory and spawned-as deltas. This is
  presentation-layer policy and lives at the wrong layer in the
  toolbox. The diff emits every change; consumers filter to
  taste. The cost is heavier `Vec`s on consumers that want
  "interesting only," paid with one `.iter().filter(...)` call.
- **Deterministic sort order, not "sorted by interestingness."**
  The inspector sorts `top_heap_growers` descending by growth.
  The toolbox version specifies a deterministic order
  (`delta.abs()` descending, pid string tie-break) so two diffs
  of the same inputs produce equal `Vec`s -- testable by
  property assertion. Consumers wanting alternative orders
  re-sort; the cost is one `.sort_by(...)` call.
- **Pid-keyed process matching, not name-keyed.** Pids are the
  identity OTP itself uses to key processes; matching by
  registered name conflates "the same process across dumps"
  with "the same logical actor across restarts." The latter is
  a useful query but a different one; the diff answers the pid
  question and leaves the name question as an additive
  follow-on. See *Open questions*.
- **Skip unnamed ETS tables at v0.1.** Anonymous tables would
  require a stable `tid` key, which the parent crate does not
  yet surface as a distinct field. Skipping them is the honest
  v0.1 cut; revisit when the parent crate's surface or a
  consumer use case makes the `tid` axis concrete.

## References

- Pre-existing implementation: `compute_diff` in the rizer-tools
  project's crashdump engine. Starting point for the public-API
  shape; not an oracle. Three known divergences captured above
  (10%-threshold removal, owned-input replacement, growers-
  only directionality).
- Sibling shape: `docs/crates/rizer-beam-diff.md` (the layer-3
  diff for compiled BEAM modules; this crate mirrors its
  section structure and oracle posture).
- Sibling crate: `docs/crates/rizer-crashdump-resolver.md` (the
  other Phase 7.5 layer-4 view crate over `rizer-crashdump`).
- Upstream types:
  `crates/rizer-crashdump/src/types.rs` (`CrashDump`,
  `CrashDumpHeader`, `ProcessEntry`, `LoadedModuleEntry`,
  `EtsTableEntry`, `MemoryInfo`).
- OTP-side reference:
  `~/github/erlang/otp/lib/observer/src/crashdump_viewer.erl`,
  whose section accessors define the field set this diff walks.
