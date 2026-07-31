# erly-cover-blocking

Status: ready
Release: v0.1
Layer: 7 (application-tier; depends on `erly-symbols`,
`erly-erldist`, `erly-erldist-blocking`, `erly-rpc`,
`erly-cover`, `erly-cluster`, `erly-cluster-fanout`,
`erly-dist-pool-blocking`, `erly-anchor`, `erly-erl-rewrite`,
`erly-beam-format`, `erly-erl-ast`)
Peer-OTP: 26.0+ for the form-patch path; 27.0+ required for
the native path. The Auto path falls back automatically when
the peer reports `code:coverage_support() = false`.

## What this crate is

The blocking runtime control plane for BEAM coverage. A tool builder
points it at a connected peer (or a pool of peers) and asks "what
code is executing right now?"; the crate handles the rest --
instrumentation install, counter survey, lifecycle, cleanup. This
is the "last mile" application that motivated the foundation
buildout: every primitive in layers 1-6 (identity, ETF, RPC,
adapter, pool, fan-out, anchor, rewriter, cover codec) composes
here into a single caller-facing surface.

Two paths sit underneath the same `CoverSession` handle.
The **native path** wraps OTP 27+'s JIT-level coverage BIFs --
`code:set_coverage_mode/1`, `code:get_coverage/2`,
`code:reset_coverage/1`, `code:coverage_support/0` -- via
`erly-rpc`. No module recompilation, no source-side opt-in for
function-level coverage; line-level coverage requires modules
compiled with `[line_coverage]`. The **form-patch path** reads
`Dbgi` forms via `erly-beam-format` + `erly-erl-ast`, runs
them through `erly-erl-rewrite`'s `Instrument` pass with
`BumpArgsTemplate::CounterAdd` (modern OTP shape:
`counters:add(persistent_term:get({cover, Mod}), Index, 1)`),
recompiles via `compile:forms/2`, and hot-loads the
instrumented module. The form-patch path is required for
branch coverage, selective per-line instrumentation, and
Elixir line-level coverage (the Elixir compiler skips
`sys_coverage`, leaving native line modes nothing to count).

The crate is **single-crate lifecycle-oriented** per AGENTS.md's
"live-node crates whose value-add is *lifecycle* stay
single-crate" guidance. ADR 0017's sans-io / `-live` split does
not apply -- the codec lives in `erly-cover` (sans-io); the
value-add here is composition + lifecycle (instrumentation
install / survey / cleanup-on-disconnect), not BIF wrapping.
Same shape as `erly-trace-blocking`, `erly-msacc-blocking`, and
`erly-anchor`.

Tool builders reach for this crate when they need:

- A cluster-wide dead-code survey driven over a live dist
  connection, with disconnect-safe cleanup if the caller
  dies mid-survey.
- A canary-promote gate that asks "did the new code path
  actually execute on the canary fleet?" before promoting.
- A long-running production liveness survey on cold-path
  modules (boolean modes are effectively free per native's
  benchmark numbers).
- Branch coverage on Erlang or Elixir via the form-patch path.
- Elixir line coverage via the form-patch workaround (the
  native path silently produces empty results because Elixir's
  compiler does not emit `executable_line` markers).

References:

- `~/github/erlang/otp/lib/kernel/src/code.erl`:
  `coverage_support/0` (lines 2358-2361),
  `set_coverage_mode/1` (lines 2318-2322),
  `get_coverage/2` (lines 2218-2232),
  `reset_coverage/1` (lines 2347-2350),
  `get_coverage_mode/0,1` (line 2245-2268). The four BIFs the
  native path drives plus the capability probe.
- `~/github/erlang/otp/erts/emulator/beam/erl_bif_coverage.c`:
  the BIF implementations (`code_coverage_support_0` at line
  40, `code_set_coverage_mode_1` at line 50,
  `code_get_coverage_2` at lines 408-441, and
  `code_reset_coverage_1` at lines 444-483). The get and reset
  BIFs resolve the supplied module to its active code header
  and touch only that module's coverage storage.
- `~/github/erlang/otp/lib/tools/src/cover.erl`: the
  traditional form-patch path's reference implementation
  (`compile_beam/1`, `patch_code1/2`, the `#bump{}` record
  and counter-array machinery).
- `~/github/erlang/otp/lib/tools/src/sys_coverage.erl`: the
  abstract-form transform driver `erly-erl-rewrite`'s
  `Instrument` pass mirrors.

This crate is the blocking client half of the `erly-cover`
capability triplet (ADR 0029). The sans-io codec is `erly-cover`;
the tokio sibling is `erly-cover-tokio` (Status: ready, native-path
subset at v0.1). All three share the same wire shape and method
names.

See `docs/stewardship/capability-family-shape.md` for the
cross-crate shape conventions (entry points, BadRpc lifting,
group-leader handling, test strategy).

## Scope

A `CoverSession<'a, A>` for single-peer sessions, a
`ClusterCoverSession<'a, A>` for fleet-wide surveys, a
`CoverageWatcher` for interval-driven snapshots, the
`CoverageSnapshot` shape (with module / function / clause /
line / branch sub-shapes), a `CoverConfig` carrying path /
mode / anchor / filter choices, and a typed error.

### Public surface

```text
pub struct CoverSession<'a, A: erly_erldist::Adapter> {
    // Owns: borrowed Rpc + Adapter, optional Anchor for cleanup,
    // resolved CoverPath + CoverageMode, instrumented-module set
    // for teardown, capability-probe result from coverage_support/0.
}

pub struct CoverConfig {
    pub path: CoverPath,
    pub mode: CoverageMode,
    pub anchor_policy: AnchorPolicy,
    pub module_filter: ModuleFilter,
    /// Form-patch path needs `erly_companion`'s beam-loading
    /// helpers; when true, install fails fast on absent companion
    /// rather than partially proceeding.
    pub companion_required_for_form_patch: bool,
}

pub enum CoverPath {
    /// OTP 27+ JIT-level instrumentation. Cheap.
    Native,
    /// rewriter + recompile + hot-load. Universal across OTP
    /// versions; supports branches and Elixir line coverage.
    FormPatch,
    /// Prefer Native when peer reports
    /// `code:coverage_support() = true` and the requested mode is
    /// supported on the native path; otherwise fall back to
    /// FormPatch. See *Path selection logic*.
    Auto,
}

pub enum CoverageMode {
    Function,
    FunctionCounters,
    Line,
    LineCounters,
    /// Form-patch only; native has no branch hook.
    Branch,
}

pub enum AnchorPolicy {
    /// Install an anchor on session begin; cleanup runs on
    /// disconnect (uncover instrumented modules, drop counter
    /// arrays, erase persistent_term entries). Safe default.
    RequireAnchor,
    /// Use an anchor if the companion library is present; skip
    /// otherwise. Caller accepts the risk of leaked
    /// instrumentation when the caller crashes mid-session.
    OptionalAnchor,
    /// Skip the anchor entirely. Caller manages cleanup
    /// explicitly via `end()` / `Drop`.
    NoAnchor,
}

pub enum ModuleFilter {
    /// All currently-loaded user modules (skips kernel / stdlib /
    /// the cover machinery itself). On the native path, only those
    /// (re)loaded after `begin` actually report coverage; see
    /// behavioural guarantee 6.
    All,
    Include(Vec<Atom>),
    /// Instrument all modules except those in the exclusion list.
    /// Unlike `All`, `Exclude` does NOT apply the stdlib skip
    /// automatically -- callers control the full excluded set.
    Exclude(Vec<Atom>),
}

impl<'a, A: erly_erldist::Adapter> CoverSession<'a, A> {
    // -- Single-node lifecycle --
    //
    // Identity sources per ADR 0022 / ADR 0025: this crate borrows
    // the caller's `&mut erly_rpc::Rpc` rather than synthesising its
    // own identity, so the two-constructor split (standalone vs
    // Node-bound) lives one level up. A Mode-A caller passes an Rpc
    // built via `Rpc::new`; a Mode-B/C caller passes an Rpc built
    // via `Node::start_rpc` (per ADR 0025, the Node-bound constructor
    // lives on `erly-node-blocking`, not on `Rpc`). CoverSession itself does
    // not need a separate Node-bound constructor; the identity it
    // presents on the wire is whichever shape the supplied Rpc was
    // constructed with.

    /// Begin a single-peer coverage session. Probes
    /// `code:coverage_support()` to resolve `Auto`; installs the
    /// anchor per `AnchorPolicy`; instruments the filtered module
    /// set per the chosen path.
    pub fn begin(
        rpc: &'a mut erly_rpc::Rpc,
        adapter: &'a mut A,
        config: CoverConfig,
        timeout: Duration,
    ) -> Result<Self, CoverClientError>;

    /// Snapshot the current counters. Does not reset; does not
    /// stop. Safe to call repeatedly.
    pub fn snapshot(
        &mut self,
        timeout: Duration,
    ) -> Result<CoverageSnapshot, CoverClientError>;

    /// Zero the counters in place. Useful for "what executed in
    /// the next N seconds" patterns.
    pub fn reset(
        &mut self,
        timeout: Duration,
    ) -> Result<(), CoverClientError>;

    /// Snapshot + reset with bounded per-phase pipelining. The
    /// snapshot phase completes before reset begins. Per-module
    /// operations are not atomic across the module set; see
    /// *Snapshot atomicity* in Behavioural guarantees.
    pub fn snapshot_and_reset(
        &mut self,
        timeout: Duration,
    ) -> Result<CoverageSnapshot, CoverClientError>;

    /// End the session: uncover all instrumented modules, drop
    /// counter arrays, run anchor cleanup, return a final
    /// snapshot.
    pub fn end(
        self,
        timeout: Duration,
    ) -> Result<CoverageSnapshot, CoverClientError>;

    /// Path the session resolved to. Useful for diagnostics --
    /// `CoverPath::Auto` is internal; the resolved path is
    /// either `Native` or `FormPatch`.
    pub fn path(&self) -> CoverPath;
}

// -- Recipes --

impl<'a, A: erly_erldist::Adapter> CoverSession<'a, A> {
    /// "What executed during the closure?" Begin + run + snapshot
    /// + end, with cleanup on closure panic.
    pub fn between<F, R>(
        rpc: &'a mut erly_rpc::Rpc,
        adapter: &'a mut A,
        config: CoverConfig,
        timeout: Duration,
        f: F,
    ) -> Result<(R, CoverageSnapshot), CoverClientError>
    where
        F: FnOnce() -> R;

    /// Snapshot at a fixed interval. Returns a watcher that
    /// yields snapshots until dropped or `end_watch()` is called.
    pub fn watch(
        self,
        interval: Duration,
    ) -> CoverageWatcher<'a, A>;
}

pub struct CoverageWatcher<'a, A: erly_erldist::Adapter> {
    // Wraps the underlying CoverSession plus the interval timer.
}

impl<'a, A: erly_erldist::Adapter> CoverageWatcher<'a, A> {
    /// Block up to `timeout` waiting for the next interval-driven
    /// snapshot.
    pub fn next_snapshot(
        &mut self,
        timeout: Duration,
    ) -> Result<CoverageSnapshot, CoverClientError>;

    /// Stop the watcher and run end-of-session cleanup.
    pub fn end(
        self,
        timeout: Duration,
    ) -> Result<CoverageSnapshot, CoverClientError>;
}

// -- Cluster-wide --

pub struct ClusterCoverSession<'a, A: erly_erldist::Adapter> {
    // Wraps a FleetSession + per-peer CoverSession state.
}

impl<'a, A: erly_erldist::Adapter> ClusterCoverSession<'a, A> {
    /// Begin a session across every healthy peer in the pool.
    /// Per-peer failure isolation: a peer that fails to
    /// instrument lands in the FleetResult's failures bucket;
    /// the survey continues on the rest.
    pub fn begin(
        pool: &'a mut erly_dist_pool_blocking::Pool<A>,
        local_caller: erly_rpc::LocalCaller,
        config: CoverConfig,
        timeout: Duration,
    ) -> Result<Self, CoverClientError>;

    pub fn survey(
        &mut self,
        timeout: Duration,
    ) -> erly_cluster_fanout::FleetResult<CoverageSnapshot>;

    pub fn survey_and_reset(
        &mut self,
        timeout: Duration,
    ) -> erly_cluster_fanout::FleetResult<CoverageSnapshot>;

    pub fn end(
        self,
        timeout: Duration,
    ) -> erly_cluster_fanout::FleetResult<CoverageSnapshot>;
}

// -- Snapshot shape --

pub struct CoverageSnapshot {
    pub modules: Vec<ModuleCoverage>,
    pub mode: CoverageMode,
    pub path_used: CoverPath,
    pub at: Instant,
}

pub struct ModuleCoverage {
    pub module: Atom,
    pub functions: Vec<FunctionCoverage>,
}

pub struct FunctionCoverage {
    pub function: Atom,
    pub arity: u32,
    pub clauses: Vec<ClauseCoverage>,
    /// Populated when mode = Line / LineCounters / Branch.
    pub line_coverage: Vec<LineCoverage>,
    /// Populated when mode = Branch (form-patch only).
    pub branch_coverage: Vec<BranchCoverage>,
}

pub struct ClauseCoverage {
    pub clause_index: u32,
    pub hit: bool,
    /// Some when mode is one of the `*_counters` variants.
    pub call_count: Option<u64>,
}

pub struct LineCoverage {
    pub line: u32,
    pub hit: bool,
    pub call_count: Option<u64>,
}

pub struct BranchCoverage {
    /// Source line of the branch node (the `case`/`if`/`receive`/`try` keyword).
    pub node_line: u32,
    /// Which arm of the branch node, and how many arms total.
    pub label: erly_erl_rewrite::BranchLabel,
    /// What kind of branch node this arm belongs to.
    pub branch_kind: erly_erl_rewrite::BranchKind,
    /// Compiler-synthesized arm (e.g. an Elixir `if`/`cond` else-arm).
    pub generated: bool,
    pub hit: bool,
    pub call_count: Option<u64>,
}

// -- Error --

pub enum CoverClientError {
    /// Peer reported `coverage_support() = false` and the
    /// caller asked for `CoverPath::Native` explicitly.
    CoverNotAvailable { reason: String },
    /// Requested mode is not supported on the resolved path
    /// (e.g. `Branch` on `Native`, `Line` on `Native` for a
    /// module compiled without `[line_coverage]`).
    CoverModeUnsupported { mode: CoverageMode, path: CoverPath },
    /// Form-patch path failed to recompile / reload a module.
    InstrumentationFailed { module: Atom, reason: String },
    /// Form-patch path needs `erly_companion` for the
    /// beam-loading helpers; absent peer-side library.
    CompanionRequired { reason: &'static str },
    /// `AnchorPolicy::RequireAnchor` selected but the companion
    /// library is not on the peer's code path.
    AnchorRequired { reason: &'static str },
    /// Adapter-level transport failure. The typed source is boxed
    /// and preserved so callers can downcast or walk the chain.
    Adapter { source: Box<dyn Error + Send + Sync + 'static> },
    /// Registered action count for an anchor `cleanup_anchor` RPC
    /// overflows `i32`, the wire width the companion expects.
    ActionCountOverflow(erly_anchor::ActionCountOverflow),
    /// The underlying connection did not negotiate `DFLAG_SPAWN`
    /// (erpc methods require it).
    SpawnNotNegotiated(erly_rpc::SpawnNotNegotiated),
    /// The remote node wrapped the reply in a `{badrpc, Reason}`
    /// envelope that does not map to a special cover outcome. The
    /// full reason term is preserved (top-level BadRpc convention).
    /// Special cover badrpc shapes (`coverage_support/0` undef,
    /// `get_coverage/2` badarg, `elixir_erl` undef) keep their
    /// dedicated variants.
    BadRpc { call: &'static str, reason: Box<Term> },
    /// Reply term did not match any expected shape for the
    /// driven BIF or cover RPC.
    UnexpectedReply {
        context: &'static str,
        term: erly_etf::TermDescription,
    },
    /// Per-peer cluster-session error surfaced from the fan-out
    /// layer. The typed source is boxed so callers can downcast
    /// or walk the source chain.
    Cluster { source: Box<dyn Error + Send + Sync + 'static> },
    /// Form-patch path: module already instrumented by another
    /// cover-server session on the peer. Honour multi-tenancy.
    AlreadyCovered { module: Atom },
    /// `get_coverage/2` / equivalent called on a module that
    /// was never instrumented by this session.
    NotCovered { module: Atom },
    /// Form-patch path not yet implemented (chunk B). Returned
    /// when `CoverPath::FormPatch` (or `Auto` -> `FormPatch`)
    /// is selected in chunk A.
    FormPatchDeferred { reason: &'static str },
    /// `code:coverage_support/0` is not exported on the peer
    /// (pre-OTP 27). Surfaced via `{badrpc, {'EXIT', {undef, _}}}`.
    CoverageSupportUndef,
}
```

`TermDescription` is the canonical type from `erly-etf`
(`pub use erly_etf::TermDescription;` in this crate's
`error.rs`). `BranchLabel` is reused from `erly-erl-rewrite`
without redefinition.

### Path selection logic

`CoverPath::Auto` resolves on `begin()` according to:

1. Probe `code:coverage_support()` on the peer. If `true` and
   the requested mode is in `{Function, FunctionCounters, Line,
   LineCounters}`, prefer **Native**.
2. If the mode is `Line` or `LineCounters` and the target
   modules need it but include any module not compiled with
   `[line_coverage]`, fall back to **FormPatch** (the native
   line modes silently produce empty results for such modules;
   the fallback is the correct outcome).
3. If the mode is `Branch`, always select **FormPatch** -- no
   native branch hook exists.
4. If the peer's runtime is Elixir-derived modules and the mode
   is `Line` / `LineCounters` / `Branch`, fall back to
   **FormPatch** (Elixir compiler skips `sys_coverage`).
5. If **FormPatch** is the chosen path but
   `companion_required_for_form_patch` is true and the companion
   library is absent, surface `CoverClientError::CompanionRequired`
   without partial work.
6. If neither path is viable for the requested mode, surface
   `CoverClientError::CoverModeUnsupported`.

Explicit `CoverPath::Native` skips fallback and surfaces
`CoverNotAvailable` / `CoverModeUnsupported`. Explicit
`CoverPath::FormPatch` skips the native probe.

The resolved path is observable via `CoverSession::path()` for
caller-side diagnostics.

**Deferred: per-module `Auto` fallback (rules 2 and 4).** `resolve_path`
is a pure pre-check on `(requested path, coverage_support, mode)`; it
does **not** inspect each target module's `Dbgi` backend. Two `Auto`
refinements the prose above describes are therefore deferred with an
engineering reason -- per-module `Dbgi` inspection at `begin` is
`O(modules)` extra I/O (a `get_object_code` + chunk decode per module)
that the current pre-check avoids:
- **Rule 2** (`Line`/`LineCounters` + a module not compiled with
  `[line_coverage]` -> fall back to `FormPatch`): not implemented.
  `Auto` + `Line` on OTP 27+ resolves to `Native`; a module without
  `[line_coverage]` reports empty line data.
- **Rule 4** (Elixir module + line/branch mode -> fall back to
  `FormPatch`): not implemented. `Auto` cannot detect Elixir-ness
  without the per-module `Dbgi` peek.
The supported path for these cases is **explicit
`CoverPath::FormPatch`**, which works fully for Erlang and Elixir line
coverage (the form-patch path reads each module's `Dbgi` anyway, so the
backend is known there). Per-module `Dbgi` inspection at `begin` is
the engineering prerequisite for transparent `Auto` routing; it costs
`O(modules)` extra I/O that the current pre-check avoids. Tracked in
*Out of scope -> Deferred*.

### Language asymmetry

Per stewardship, Erlang is the canonical reference; Elixir
and Gleam compile to Erlang abstract form on the way to BEAM.
Asymmetric depth is by design, not a flaw.

- **Erlang.** Native path works for all four modes when the
  modules are compiled with `[line_coverage]` (for the line
  modes). Form-patch path works fully. Branch coverage via the
  form-patch rewriter emits real per-arm labels and source lines:
  each `BranchCoverage` entry carries `node_line` (the source
  line of the `case`/`if`/`receive`/`try` keyword),
  `BranchLabel::Clause { index, total }` for the arm's position
  within the branch node, `branch_kind` classifying the node
  type, and `generated` for compiler-synthesized arms. The
  mapping is exact because Erlang abstract form == source
  structure (no join layer needed).
- **Elixir.** Native `function` / `function_counters` work
  (the JIT instruments function entries language-agnostically
  at code-load time). Native `line` / `line_counters` are
  silently broken because Elixir's compiler invokes the Erlang
  compiler in a path that skips the `sys_coverage` pass --
  modules carry no `executable_line` instructions for the JIT
  to instrument. The form-patch path covers Elixir line coverage
  and branch coverage: it converts the module's `:elixir_erl`
  debug-info to Erlang abstract forms via the peer-side
  `elixir_erl:debug_info(erlang_v1, ...)` backend callback, then
  instruments and recompiles like any Erlang module. Use **explicit
  `CoverPath::FormPatch`** for Elixir line or branch coverage;
  `Auto` does not yet auto-detect Elixir (see the deferred
  per-module-fallback note above). Elixir branch coverage
  tier-A is validated: `node_line` carries the original `.ex`
  source line (the `erlang_v1` forms carry source lines, so no
  join layer is needed). Compiler-synthesized arms -- the arms
  produced when an Elixir `if` or `cond` lowers to a `case` --
  carry `{generated,true}` in their clause anno; these are counted
  and flagged via `BranchCoverage.generated`. A downstream reporter
  can suppress or separately bucket them; the coverage crate's
  job is to surface the raw data faithfully.
- **Gleam.** Gleam emits Erlang source which goes through the
  standard Erlang compile path. Native + form-patch both work
  in principle; reverse-mapping for branch labels back to
  Gleam source needs the Gleam source-map join, not in scope
  here.

Reference: `~/erly-analysis/coverage/05-language-asymmetry.md`
plus the ElixirForum thread cited in the source-of-truth
links. The Elixir debug-info backend conversion and the
`+line_coverage`-strips-`abstract_code` interaction are recorded in
`docs/upstream-footguns.md` ("Native code coverage").

### Behavioural guarantees

1. **Anchor cleanup is the safety net, not the primary path.**
   `end()` is the documented graceful close; it runs cleanup
   synchronously and surfaces errors. The anchor exists to
   handle the case where the caller dies before `end()` --
   `kill -9`, network drop, host crash. Callers that care
   about cleanup errors call `end()` and read the result; the
   anchor's `{nodedown, _}` cleanup runs best-effort on the
   peer side.
2. **Per-module survey is best-effort, not atomic across
   modules.** `snapshot()` reads counters in module order via
   `get_coverage/2` (native, with at most 64 requests in flight)
   or per-module `counters:get` (form-patch). Traffic during the
   survey can move counters on already-read modules; counts are
   accurate per-module but the survey as a whole is not a
   single-instant view. Callers that need cross-module atomicity
   stop traffic externally for the duration of the survey.
3. **Multi-tenancy: detect existing cover state, fail clean.**
   Form-patch path checks for an existing `cover_server` on the
   peer before attempting to instrument; if one is present and
   the module set overlaps, surface `AlreadyCovered` rather
   than racing the existing session. Read-only snapshots
   against modules another session instrumented are not
   supported at v0.1 (see Open question 6).
4. **`Auto` is observable.** `CoverSession::path()` returns the
   resolved path so callers can log which path the survey
   actually ran on; the `CoverageSnapshot::path_used` field
   captures the same fact for downstream renderers.
5. **Cluster-session uses fan-out's three-bucket result.**
   `ClusterCoverSession::survey` returns
   `FleetResult<CoverageSnapshot>` with `successes` /
   `failures` / `skipped` per `erly-cluster-fanout`'s
   guarantees. A failed peer does not block the survey; its
   slot in `failures` carries the per-peer error.
6. **Native path only counts modules (re)loaded after
   `begin`.** OTP's `code:set_coverage_mode/1` does not
   retroactively instrument already-loaded modules; a module
   is counted only if it is loaded (or reloaded) while a
   coverage mode is active. Surveying a module that was loaded
   before `begin` -- including all boot-loaded stdlib, which is
   sticky and cannot be reloaded -- raises `badarg` peer-side,
   which the survey maps to `NotCovered` and skips
   best-effort. Consequently `ModuleFilter::All` on the native
   path surveys every loaded user module but reports coverage
   only for the subset (re)loaded after `begin`; the rest are
   silently skipped, not errors. A caller that wants coverage
   for a specific already-loaded module reloads it (non-sticky
   user code) after `begin`, or selects the form-patch path
   (which recompiles in place and has no load-ordering
   constraint). Recorded in `docs/upstream-footguns.md`
   ("Native code coverage").

### Per-peer anchor disposition in cluster sessions

`ClusterCoverSession::begin_cluster` runs the per-peer
instrumentation install in parallel across every healthy peer
in the pool; each peer's instrumentation is independent and
must be cleaned up independently. The default
`AnchorPolicy::RequireAnchor` accordingly resolves per-peer,
not cluster-wide.

1. **One Anchor per peer.** Each peer in the
   `ClusterCoverSession` gets its own `Anchor` handle,
   carrying the cleanup actions for that peer's resolved
   path: `CleanupAction::CoverUncover { module,
   original_beam }` per instrumented module on the form-patch
   path (the companion reloads the original bytes and erases
   the counter array's `persistent_term` entry), or a single
   `CleanupAction::SetCoverageModeNone` on the native path
   (`code:set_coverage_mode/1` is node-global). Either way
   the actions cover only that peer's state; cleanup is
   per-peer and there is no cluster-wide rollback.
2. **Mid-survey peer disconnect.** If a peer drops while a
   survey is in flight, that peer's anchor fires on the peer
   side via `monitor_node` -- the documented `{nodedown, _}`
   path runs the per-peer cleanup actions (uncover modules,
   drop counter arrays, erase persistent-term entries). The
   survey continues for every other peer. The `FleetResult`
   from the in-flight call reflects the disconnect: the
   peer lands in `failures` (the per-peer cover RPC returned
   an adapter error mid-call) or `skipped` (fan-out detected
   the disconnect before dispatching the per-peer call),
   depending on when the dist layer surfaced the drop.
3. **End of cluster session.** `ClusterCoverSession::end`
   iterates every peer in the session and sends an explicit
   `cleanup_now` to each peer's anchor. The teardown is
   best-effort per peer: a failed cleanup on one peer
   (peer already gone, companion-side error) is reported in
   the returned `FleetResult` but does not prevent cleanups
   on the remaining peers from running.
4. **Reconnect during a long cluster session.** A peer that
   drops and later reconnects mid-session comes back with
   clean peer-side state (the anchor fired on disconnect,
   so the previous instrumentation is already gone). The
   `ClusterCoverSession` does **not** auto-reinstall cover
   instrumentation on the reconnected peer; the session's
   per-peer state for that peer is gone and the caller
   must rebuild it. The supported pattern is:
   `cluster_session.end()`, observe the new pool state,
   start a fresh `ClusterCoverSession::begin_cluster` --
   which installs per-peer anchors and instrumentation on
   every currently-healthy peer including the reconnected
   one.
5. **`AnchorPolicy::NoAnchor` in cluster mode.** A caller
   that opts out of anchors at the cluster level (the
   `AnchorPolicy` is set once on the `CoverConfig`; it is
   not a per-peer knob) accepts the trade-off that a mid-
   survey disconnect leaks instrumentation on the dropped
   peer's side. The leak is bounded -- the cover-instrumented
   modules carry counter-bump calls but no further harm --
   and the operator's recovery path is a manual repeat of the
   teardown the anchor would have run: reload the affected
   modules from disk and `persistent_term:erase({cover,
   Module})` on the form-patch path,
   `code:set_coverage_mode(none)` on the native path, or a
   peer restart. `cover:stop/0` is *not* a recovery path for
   either -- erly instruments without OTP's `cover` server
   (see `docs/upstream-footguns.md`). Documented as
   a known caller trade-off, mirroring the single-peer
   `NoAnchor` posture in *Notes on design choices*.

### Recipe: production cluster surveys

A long-running service performing periodic cluster-wide
coverage surveys composes the pool's event stream with the
cluster session's lifecycle:

```text
Long-running service performing periodic cluster coverage surveys:

1. Pool subscribes to PoolEvents.
2. On a timer (or trigger), service starts a ClusterCoverSession
   with AnchorPolicy::RequireAnchor + path::Auto.
3. ClusterCoverSession installs per-peer anchors + instrumentation.
4. Service calls survey() to gather snapshots.
5. On PoolEvent::PeerDown for any peer: the cluster session's
   FleetResult will reflect the disconnect on next survey. Service
   ends the session and starts a new one when ready (the
   reconnected peer needs fresh instrumentation).
6. Service calls end() to clean up all per-peer instrumentation
   when the survey period closes.
```

See `erly-dist-pool-blocking.md`'s composing-with-anchor section for
the `PoolEvent` shape this recipe consumes, and
`erly-anchor.md`'s re-install recipe for the per-peer
anchor-install pattern that `ClusterCoverSession::begin_cluster`
runs internally for every peer.

## Out of scope

### Out of domain

Permanent scope cuts. A future release of this crate does not
pick these up; either a different focused crate does, or no
crate does.

- **Coverage data persistence and reporting.** Writing
  `CoverageSnapshot` to disk in lcov / cobertura / clover / html
  / cobertura / coveralls JSON is the caller's job. The
  snapshot is the typed primitive; presentation is a different
  crate's domain (or downstream operator tooling).
- **Coverage analysis -- diffs, deltas, baseline comparisons.**
  Computing "what was newly hit since the previous snapshot,"
  per-PR coverage attribution, or trend analysis lives in a
  sibling `erly-cover-analyze` crate (notional) or in
  caller tooling. This crate emits snapshots; callers
  compare them.
- **Code execution / test running.** Cover-blocking observes
  coverage on whatever runs on the peer; it does not invoke
  tests, drive workloads, or schedule traffic. A caller
  building a test runner with cover-blocking integration owns
  the workload side.
- **Mutation testing.** A different domain that composes with
  `erly-erl-rewrite` (small AST edits + re-run + observe
  result) but does not belong here. The rewriter framework is
  intentionally caller-extensible for exactly this kind of
  reuse.
- **Liveness-map aggregation -- (M,F,A,clause) -> bucketed
  status (Dead / Cold(N) / Warm / Hot).** Product + policy,
  not primitive. The caller joins long-window cover-blocking
  snapshots into whatever bucketing scheme their workflow
  needs. Cover-blocking exposes raw hits / counts.
- **Adaptive-sampling controllers.** "Throttle this counter
  after N hits, re-poke after T seconds" is caller-policy
  on top of cover-blocking's primitives, not part of the primitive.
  The form-patch path's `Instrument::sites` filter is the
  rewriter-side hook callers compose with their own
  throttling helpers.
- **Tokio runtime** -- handled by the sibling crate `erly-cover-tokio`
  per ADR 0028. This crate is blocking-only.
- **Salsa.** ADR 0003. This crate is operational, not a query
  layer.
- **Logging.** Foundation rule. Errors are typed values surfaced
  through `CoverClientError`.

### Deferred (with engineering reason)

- **Selective per-line instrumentation.** Instrument only
  specific lines via the form-patch path's rewriter, leaving
  hot or expensive lines alone. *Engineering reason:* the
  rewriter's `Instrument::sites` already supports
  `SpecificClauses`; a per-line filter needs a precise
  line-selection API (likely an `InstrumentSite::Lines` variant
  on `erly-erl-rewrite` plus a cover-blocking config knob to
  thread it through). Speculative ergonomics: the extension
  hook exists, the built-in sugar does not. The canonical use
  case is a long-running production survey where one or two
  hot lines inside cold-path modules dominate the counter
  overhead; that caller can wire `Instrument::sites` directly
  today.
- **HCR-aware coverage.** Coverage that survives hot module
  reload without losing counter state or double-instrumenting.
  *Engineering reason:* requires HCR-safety integration that
  does not exist yet. The companion-side `code:purge/1`
  sequence and its interaction with active coverage mode is
  the prerequisite; cover-blocking during a relup has no
  defined behaviour today (counters may persist briefly until
  purge, after which `get_coverage/2` returns empty data).
- **Per-process coverage.** Coverage scoped to specific pids
  rather than the whole VM. *Engineering reason:* the native
  path has no per-process knob -- `set_coverage_mode/1` is a
  single global mode with no pid filter. The form-patch path
  could implement per-pid counter dispatch (each instrumented
  site checks `self()` against a registered set) but the
  dispatch overhead changes the counter-bump cost model
  significantly. The most likely caller profile is a test
  runner attributing coverage to specific test processes;
  that caller's shape would anchor the dispatch design.
- **`function_counters` -> `function` reuse warning.** Native
  modes are mutually exclusive at the module level (already-
  loaded modules retain the mode they had at load time); a
  caller that swaps modes mid-survey gets a mix of old and
  new modes across the module set. *Engineering reason:* the
  warning is one bit of caller-facing diagnostics derivable
  from `CoverageSnapshot::mode` and `path_used` -- speculative
  ergonomics. The data is in the snapshot; the diagnostic
  surfacing is caller tooling's job until two or more callers
  independently want the same check.
- **Cross-OTP-version compatibility matrix surveys.** Running
  a single survey against peers on heterogeneous OTP versions
  (some pre-27 needing form-patch, some 27+ on native) and
  merging the results. *Engineering reason:* the fan-out
  primitive already does this -- each `ClusterCoverSession`
  resolves the path per-peer based on that peer's
  `coverage_support()`. What is deferred is a typed surface
  that exposes "this peer ran on path X, that one on path Y"
  in the aggregate result; today the caller reads
  `CoverageSnapshot::path_used` per peer and aggregates
  themselves. Speculative ergonomics on per-peer data callers
  can already walk.
- **Per-module `Auto` fallback (Dbgi-aware path selection).**
  `Auto` rerouting an individual module to `FormPatch` based on
  that module's `Dbgi` backend or `[line_coverage]` build flag --
  i.e. path-selection rules 2 and 4 from *Path selection logic*.
  *Engineering reason:* `resolve_path` is a pure pre-check on
  `(path, coverage_support, mode)`; honouring these rules requires
  a per-module `Dbgi` peek at `begin` (`get_object_code` + chunk
  decode per module), `O(modules)` extra I/O that the current
  pre-check avoids. The supported path for Elixir line coverage
  and Erlang-line-on-non-`[line_coverage]` modules is explicit
  `CoverPath::FormPatch`, which works fully. A caller who wants
  `Auto` to do per-module routing transparently rather than
  selecting `FormPatch` explicitly would need to accept the
  per-module I/O cost at `begin`; the design question (opt-in
  vs default) has no OTP-faithful answer and resolves cheapest
  against a real caller's tolerance for the extra latency.
- **Criterion benchmarks.** Deferred-with-trigger per ADR
  0015. *Engineering reason:* both paths' overhead is
  documented in the OTP-side benchmark numbers (native ~7.8%
  for counter modes on single-process workloads; form-patch
  ~10-100ms per instrumented module for recompile + reload).
  The cover-blocking crate-side overhead (RPC encode / decode,
  fan-out bookkeeping) is microseconds per call. A measured
  crate-local budget is speculative ergonomics until a caller
  reports a latency regression pointing at this crate rather
  than the underlying BIFs or recompile cost.

## Definition of done for v0.1

- Re-exports: `Term` (from `erly-etf`); `SpawnNotNegotiated`,
  `LocalCaller`, `Rpc` (from `erly-rpc`); `Atom` (from `erly-symbols`);
  `Adapter` (from `erly-erldist`, the bound on `CoverSession<A>`);
  `Pool` (from `erly-dist-pool-blocking`) and `FleetResult` (from
  `erly-cluster-fanout`), the cluster-survey vocabulary
  `ClusterCoverSession::begin` / `::survey` take and return; and
  `ActionCountOverflow` (from `erly-anchor`), carried by
  `CoverClientError::ActionCountOverflow`.
- The full public surface (`CoverSession` +
  `ClusterCoverSession` + `CoverageWatcher` + supporting
  types) implemented per the surface above. No `unsafe`, no
  `panic!` on user input, no `unwrap` outside tests.
- Both paths implemented: native via the four `code:` BIFs,
  form-patch via `erly-erl-rewrite` + companion-side beam-
  load helpers. `Auto` resolution per *Path selection logic*.
- Anchor integration: `RequireAnchor` installs an anchor on
  `begin()` whose actions match the resolved path --
  `CleanupAction::CoverUncover { module, original_beam }` per
  instrumented module on the form-patch path, a single
  `CleanupAction::SetCoverageModeNone` on the native path;
  disconnect-driven cleanup runs the anchor's actions.
  `OptionalAnchor` + `NoAnchor` paths skip install per
  documented semantics.
- Single-node + cluster-wide surveys both work end-to-end.
- Mock-adapter unit / lifecycle tests
  (`tests/lifecycle.rs`, `tests/reply_unwrapping.rs`) via
  `erly_otp_harness::mock::MockAdapter`: one test per
  `CoverClientError` variant; begin / snapshot / reset /
  snapshot_and_reset / end envelope assertions for both
  paths; drop-without-end runs the anchor's documented
  best-effort cleanup; recipe surface (`between`, `watch`)
  exercises closure / interval semantics.
- Real-OTP integration tests (`tests/realotp.rs`,
  availability-gated -- self-skip via `OtpFixture` /
  `elixirc_available` when the pinned toolchain is absent, run by
  default otherwise per `test-discipline.md`): all four native
  modes against an Erlang module; the form-patch path (Function /
  Branch / Line / LineCounters) against an Erlang module compiled
  with `+debug_info`; Elixir line coverage via the form-patch
  `elixir_erl` backend conversion. The three-fixture cluster survey
  (`tests/cluster_realotp.rs`) runs by default (self-skips without
  `epmd`/`erl`), serialised intra-binary by `TEST_SERIAL_LOCK`. The
  connector `health_check`s before returning so dead-on-arrival pool
  connections cannot stall the suite (see *Open question 0* below).
  Per-test scenarios mirror `erly-anchor`'s ephemeral-node pattern via
  `erly_otp_harness::OtpFixture`.
- `pub use erly_etf::TermDescription;` in `error.rs`; no
  local redefinition. `pub use erly_erl_rewrite::BranchLabel;`
  in `types.rs` (re-exported from the crate root) for
  branch-coverage snapshots; no local redefinition.
- Layer 7 entry in `crates/xtask/src/main.rs::layer_map`
  with edges to every dependency in the header. All five
  gates green: `cargo fmt --check --all`, `cargo build
  --workspace`, `cargo clippy --workspace --all-targets --
  -D warnings`, `cargo test --workspace`, `cargo xtask
  check-layers`.
- Scope-doc Status set to `ready` (with Release version)
  and the per-crate at-a-glance row in `02-roadmap.md`
  updated.

## Test strategy

- **Unit tests** (`tests/unit.rs`): `CoverConfig` validation;
  path selection logic against constructed
  `coverage_support()` + module-feature combinations;
  `CoverageSnapshot` decoding from constructed reply terms;
  `BranchLabel` propagation through the snapshot shape.
- **Bounded-pipeline unit tests** (`src/session.rs`): requests
  for a 65-module set send one 64-request batch before reply
  polling, then send the remaining request; scripted send and
  rejected-reply failures leave no pending IDs in the reusable
  `Rpc`.
- **Mock-adapter lifecycle tests** (`tests/lifecycle.rs`,
  `tests/reply_unwrapping.rs`): scripted `MockAdapter`
  replies for each native BIF and each cover-RPC; one test
  per `CoverClientError` variant.
- **Real-OTP integration tests** (`tests/realotp.rs`,
  `OtpFixture` self-skip + `elixirc_available` probe when the
  pinned toolchain is absent): full lifecycle on OTP 27 (native) and
  OTP 26 (form-patch). Elixir-line-coverage scenario
  asserts the `Auto` path resolves to `FormPatch` and the
  resulting snapshot is non-empty. Cross-language scenario
  verifies the Elixir line-coverage fallback works.
- **Cluster integration test**: three independent
  `OtpFixture` instances (each with its own ephemeral
  EPMD per the harness shape), wired together erly-side
  via a connector factory that maps `NodeName -> DistConnection`
  per `erly-cluster-fanout`'s `tests/realotp.rs` pattern.
  `ClusterCoverSession::survey` returns one `CoverageSnapshot`
  per node; killing one node mid-survey (`drop(fixture)`)
  lands one entry in `FleetResult::failures` while the
  other two land in `successes`. The 3-fixture template
  imports cluster-fanout's `TEST_SERIAL_LOCK` and `TIMEOUT`
  conventions (60s per-RPC ceiling rather than the 15s
  baseline, because 3+ concurrent BEAMs CPU-starve under
  workspace-parallel load). No new harness primitives are
  required for this; reuse the existing `OtpFixture`
  surface.
- **No oracle file.** Per ADR 0016 (adapter-crate oracle
  carve-out), this crate's wire shapes are the underlying
  BIF / RPC contracts owned by `erly-rpc`, `erly-cluster`,
  `erly-cover`, and `erly-erl-rewrite`. The real-OTP
  integration test is the live differential surface.

## Trust model

The peer is cookie-authenticated at the dist layer; same
posture as the rest of the live-node blocking family. Cover-
instrumentation is a tier-2 operation per the
capability-tier model (`~/erly-analysis/trust-model/`):
mutate-with-risk -- the caller is changing peer state but
the change is bounded (counters and instrumentation, not
arbitrary code execution). The form-patch path's
`compile:forms/2` + `code:load_binary/3` chain is tier-3
(arbitrary code load); the caller accepts that risk by
selecting `CoverPath::FormPatch` explicitly or letting
`Auto` fall back to it.

Capability gating is the caller's responsibility. This
crate exposes the operations and surfaces typed errors;
deciding which tools / users may invoke them is the
deployment shape's concern.

Same-access caveat applies: a caller attacking themselves
(installing destructive `Apply` actions via the anchor,
instrumenting modules they should not touch) is out of
scope.

## Performance budget

- **Native path.** Per-counter read is a `persistent_term`
  lookup plus an atomic load -- microseconds per module.
  A snapshot of 1000 modules on a single peer completes in
  well under one second. Snapshot and reset keep at most 64
  module RPCs in flight per peer. OTP's `code:get_coverage/2`
  and `code:reset_coverage/1` each resolve one module to that
  module's active code header, so the requests have no
  cross-module dependency. The client processes replies in
  request order without serializing network round trips.
  Crate-local work is microseconds per call.
  Single-peer and cluster reply decoding consume the owned ETF
  term and move list, tuple, and remote-error payloads into typed
  results, without cloning the reply tree.
- **Form-patch path.** Setup is expensive: module recompile
  + hot-load runs roughly 10ms-100ms per instrumented
  module depending on module size and BEAM-side compile
  cost. Steady-state survey cost matches the native path
  (counter reads) once instrumentation is in place. Count-list
  decoding consumes the owned ETF reply and moves its element
  vector into typed counts without cloning the reply tree.
- **Cluster surveys.** Sequential fan-out at v0.1 per
  `erly-cluster-fanout`'s shape: total wall time
  ~`per_peer_cost * peer_count`. A 100-node cluster takes
  a few seconds for a native snapshot, longer for form-
  patch setup.
- **"Don't be embarrassing".** The crate adds no work beyond
  what the underlying RPC / cover machinery demands; the
  composition cost is microseconds per call.
- **Benchmarks.** Deferred-with-trigger per ADR 0015.
  Trigger: a workload where survey latency dominates a
  measurable caller outcome (canary-promote gate timing,
  dashboard refresh cadence).

## Runtime stance

Blocking adapter throughout. `CoverSession: !Send` (it owns
mutable borrows of `Rpc` + `Adapter`); `ClusterCoverSession:
!Send` (it owns a mutable borrow of `Pool`); both `!Sync`.
`std`-only plus the declared dependency set plus `thiserror`.
No tokio, no async-std, no salsa. No logging.

## Open questions

0. **[RESOLVED] Cluster form-patch 60-120s stall -- dead-on-arrival
   pool connections.** The `tests/cluster_realotp.rs` form-patch scenarios
   stalled ~60s (sometimes 120s); the native-path scenarios did not.
   Root-caused via per-phase + per-connection instrumentation (none of the
   four `drive_pending` timeout paths fired, and `connect()` itself was
   fast -- the time was net_ticktime dead-peer detection on a silent
   connection). The mechanism, confirmed against OTP `net_kernel`:
   - The pool's connector reconnects under the same local node name
     (`covcluster3_client`) used for every peer. When a peer still holds
     our prior `up` connection, `net_kernel`'s `accept_pending`
     (`net_kernel.erl`: the `state=up` arm) parks the new same-name
     connection in **`up_pending`** -- the dist handshake completes (so
     `connect()` returns `Ok`) but the peer routes/ticks nothing on it
     until its own `net_ticktime` (~60s) evicts the stale `up`.
   - The pool marked that connection `Up` and handed it to `begin_peer`,
     whose first RPC then waited the full net_ticktime. Instrumentation of
     the connector showed these connections fail an immediate
     `health_check` with "connection is already closed" in ~150us (the
     peer closes the limbo/early-life connection right after handshake).
   **Fix (landed):** the pool connector now `health_check`s each
   connection (a real `erlang:node/0` RPC, 2s timeout) before returning
   it; a dead-on-arrival connection is rejected in microseconds and the
   pool retries with a fresh connect, so no RPC ever eats net_ticktime.
   This is the same readiness-probe discipline `connect_live_with_retry`
   uses for single-peer tests; the `Pool::with_connector` contract now
   documents that connectors must return a live connection. The cluster
   tests are un-`#[ignore]`d and run reliably (8/8, ~20-25s). The
   pid/ref-uniqueness fix landed alongside was a separate real OTP-modelling
   divergence (it did not by itself resolve this stall). Related: the
   same-node-name rapid-reconnect footgun in `docs/upstream-footguns.md`.
1. **Cross-module snapshot atomicity.** The current shape
   reads counters module-by-module; traffic during the survey
   moves counters on already-read modules. A caller
   building a "single-instant view of cluster coverage" has
   to stop traffic externally. Worth surfacing in the report
   shape ("window: ~Xs, max drift: Y ms across modules")
   rather than implying instantaneous semantics. The design
   question (what shape the drift metadata takes) resolves
   cheapest against a caller for whom the drift is observable
   in their downstream rendering.
2. **HCR interaction.** What happens if an instrumented
   module is reloaded by something else (a relup,
   `release_handler`, or a competing cover session)? Today
   undefined; the counter slots persist briefly until
   purged, after which `get_coverage/2` returns empty data.
   Detection and a typed `ModuleReplacedExternally` event
   need HCR-safety primitives not yet available.
3. **`Auto` + `Branch` mode.** *Resolved as shipped:* `Auto` +
   `Branch` resolves to `FormPatch` (the caller asked for the
   mode, not the path; native has no branch hook). The
   per-module-Dbgi `Auto` refinements that remain deferred are the
   line-mode ones (rules 2 and 4); see *Out of scope -> Deferred*.
4. **Watcher cadence: fixed vs adaptive.** v0.1 ships a
   fixed-interval watcher. An adaptive variant (denser
   snapshots when coverage is changing, sparser when it is
   not) is caller-policy territory and likely lives in
   downstream tooling. The adaptive policy's parameters
   (thresholds, decay rates) have no OTP-faithful default;
   they are a downstream tool's product decision.
5. **`ModuleFilter::All` default helper.** Today the
   caller either picks an explicit module set or asks
   for "all loaded user modules" (skip kernel / stdlib /
   the cover machinery). The skip set's contents (which
   apps count as "user") are not obvious. Lean: ship a
   curated default skip list plus a `ModuleFilter::All`
   that uses it; a caller who wants different semantics
   builds an explicit `Include` / `Exclude`.
6. **Read-only attachment to another cover session's
   instrumentation.** v0.1 refuses to attach when another
   `cover_server` is active on the peer. A read-only mode
   that surveys whatever the existing session
   instrumented (tier-0 of the capability tiers from
   `~/erly-analysis/trust-model/`) is independently
   useful for tools that want to read existing coverage
   data without owning the lifecycle. The attachment
   protocol (how to discover the existing session's module
   set, how to coordinate snapshot timing without racing
   the owning session's reset) has no OTP precedent to
   follow; the design needs a concrete caller workflow to
   anchor it.
7. **Snapshot diff at the crate edge.** A caller
   comparing two snapshots iterates `modules` themselves
   today. A `diff(prev, curr) -> CoverageDelta` helper is
   speculative ergonomics until the diff shape stabilises
   across two or more caller tools. The on-disk
   `.coverdata` shape lives in `erly-cover`; the live
   snapshot shape is this crate's. Where the diff helper
   lives if both stabilise is itself a design question.

## Notes on design choices

Four load-bearing decisions, surfaced because the
alternatives are tempting:

- **Two paths under one `CoverSession`, not two crates.**
  The natural temptation is to ship `erly-cover-blocking-native`
  + `erly-cover-blocking-formpatch` as siblings. We
  deliberately do not. The caller surface is unified --
  the path is a config knob, not a different API. The
  paths share lifecycle (begin / snapshot / end), share
  anchor integration, share the snapshot type, and share
  the cluster surface. Splitting them would force the
  caller to choose at compile time or to switch
  surfaces at runtime; the typed `CoverPath` enum keeps
  the choice as data.
- **Anchor required by default.** `AnchorPolicy::RequireAnchor`
  is the v0.1 default because leaked instrumentation
  persists across the cluster after a caller dies --
  cover-instrumented modules carry counter-bump calls
  forever unless cleaned up, and the operational cost
  compounds across sessions. Callers who know what they
  are doing opt out via `OptionalAnchor` / `NoAnchor`;
  the default rewards the caller who copies the
  examples without reading them. Same posture as the
  `erly-anchor` scope-doc's framing of the second-
  caller relationship.
- **Default `AnchorPolicy::RequireAnchor` is defensive-by-
  design, not OTP-faithful.** OTP's `cover` leaves module
  instrumentation in place when the test runner dies; an
  operator must explicitly `cover:stop/0` or restart the
  node to clean up. We auto-clean on caller disconnect
  via the anchor pattern, which is conservative -- it
  prevents leaked instrumentation from compounding across
  sessions but breaks the OTP-equivalent expectation that
  "if I cover_compile a module, it stays covered until I
  uncover it." Callers building Rust-side coverage
  harnesses that want OTP-equivalent persistence opt in to
  `AnchorPolicy::NoAnchor` and manage cleanup explicitly.
- **Cluster surveys via `FleetSession` composition.**
  Per-peer fan-out machinery already lives in
  `erly-cluster-fanout`; `ClusterCoverSession` is a thin
  wrapper that supplies the per-peer closure. We do not
  reinvent fan-out semantics or per-target failure
  isolation; the three-bucket `FleetResult` carries
  through unchanged.
- **Companion library required for form-patch.** Matches
  the broader pattern (anchor, ETS-table helpers, etc.).
  The form-patch path needs `erly_companion`'s
  beam-loading helpers (`compile:forms/2` + `code:load_binary/3`
  driven from the peer side, not from the caller); the
  caller does not load arbitrary code on the peer
  directly. Companion absence surfaces as a typed
  `CompanionRequired` error rather than partial-success
  ambiguity, same shape as `erly-anchor`'s companion-
  version check.
- **Single-crate lifecycle, not ADR-0017 codec / `-blocking`
  split.** The cover codec is `erly-cover` (sans-io). The
  blocking half here is composition + lifecycle, not BIF
  wrapping. The codec has nothing to do at this layer --
  it parses on-disk `.coverdata` files, which the blocking
  path does not produce mid-session. Splitting further
  would be ceremony, not separation of concerns. Same
  posture as `erly-trace-blocking`, `erly-msacc-blocking`, and
  `erly-anchor`.
