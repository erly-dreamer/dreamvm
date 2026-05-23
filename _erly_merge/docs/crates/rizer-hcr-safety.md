# rizer-hcr-safety

Status: ready
Release: v0.1
Layer: 7 (see xtask layer map; depends on `rizer-symbols`,
`rizer-diagnostics`, `rizer-beam-format`, `rizer-erl-ast`,
`rizer-spec`, `rizer-beam-diff`, `rizer-spec-diff`,
`rizer-appup`, `rizer-relup`, `rizer-release`,
`rizer-code-server-model`;
`rizer-etf` is a dev-dependency only)

## What this crate is

The application that consumes everything phase 6 and the first
half of phase 7 produced and emits a hot-code-reload safety
verdict. Inputs are an old-side and new-side compiled BEAM
(plus optionally an appup, a relup, a release tarball, a code-
server snapshot from a live cluster, and a code-server-model
snapshot for cross-checking). Output is a `SafetyReport`
enumerating every finding the analysis surfaced, classified by
severity (`Safe` / `Risky` / `Unsafe`) and source (which
upstream check fired).

The crate decides nothing about whether to *perform* an upgrade
-- that is the operator's call. It surfaces what would
plausibly go wrong if the upgrade ran, structured so the
operator (or a tool that consumes the report) can answer the
question "is it safe to run this upgrade now?".

This is the first non-trivial application built on the rizer
foundation. Phase 6 delivered the primitives:
`rizer-beam-diff` for binary-surface deltas, `rizer-spec-diff`
for signature-level deltas, `rizer-appup` and `rizer-relup` for
upgrade intent, `rizer-release` for the release-shape walker.
Phase 7's first crate (`rizer-code-server-model`) modelled the
runtime rules for code loading. This crate is where those
inputs are policy-judged.

The forcing function was always this analyzer. Every scope
decision in the foundation crates ("is *presence* enough? is
*signature shape* enough?") was justified by what
`rizer-hcr-safety` would consume. Phase 7's second crate
exists to validate those scope decisions in a real consumer.

Reference: `lib/sasl/src/release_handler.erl` (the OTP
implementation that this analyzer reasons about),
`lib/sasl/doc/references/release_handling.md` (OTP's
design-principles description of release upgrades),
`erts/doc/guides/code.md` (code-server semantics), and the
classes-of-issue catalogue in
`lib/sasl/doc/references/appup.md` (the OTP doc enumerates
what can go wrong; this crate enumerates how to detect those
classes statically).

This crate is **not** a wire format or protocol crate; ADR
0008 does not apply directly. Its inputs are typed values
from upstream view crates (each of which inherits oracle
coverage per ADR 0010). The correctness contract is "the
analyzer's findings match the documented OTP runtime
behaviour for each class of upgrade hazard"; the test
discipline is real-fixture pairs (committed BEAM + appup
pairs exercising each finding category) plus property tests
where applicable plus per-finding unit tests.

## Scope

A single crate exposing an `analyze` entry point that takes
a typed `HcrSafetyInput` and returns a typed
`SafetyReport`. The crate is the consumer-facing surface for
HCR analysis; the supporting types (`Verdict`, `Finding`,
`FindingKind`, `Severity`) form the report vocabulary.

`SafetyReport` also exposes a `to_diagnostics()` projection
producing `rizer_diagnostics::Diagnostic` values for consumers
that want the cross-analyzer wire shape (CLI renderers, LSP
bridges, CI tooling). The typed `FindingKind` enum stays the
canonical structured shape -- it carries crate-specific payload
data (`BTreeSet<Pid>`, `ChangeConfidence`, embedded
`FunctionSpecDiff`) that the uniform `Diagnostic` projection
does not generalise. Severity mapping: `Info` and `Safe`
collapse onto `Diagnostic`'s `Note` (both non-promoting),
`Risky` -> `Warning`, `Unsafe` -> `Error`. Each `FindingKind`
variant projects to a stable `DiagnosticCode` slug under
namespace `"hcr-safety"`. The diagnostic projection is lossy
by design.

### Entry point

```text
pub fn analyze(input: &HcrSafetyInput<'_>) -> SafetyReport;
```

Total over the input shape; the analyzer never errors. If an
input is malformed (e.g. the old and new BEAMs aren't the
same module), that surfaces as a `Finding`, not a `Result`
error. This matches the rizer-beam-diff / rizer-spec-diff
total-function pattern documented in `by-design.md`.

### Input shape

```text
pub struct HcrSafetyInput<'a> {
    /// The pre-upgrade compiled BEAM. The analyzer extracts a
    /// `CompiledModule` (rizer-beam-diff input) and a `SpecDb`
    /// (rizer-spec input) from this side.
    pub old_module: &'a rizer_beam_format::ParsedBeam<'a>,

    /// The post-upgrade compiled BEAM. Same extraction shape.
    pub new_module: &'a rizer_beam_format::ParsedBeam<'a>,

    /// The application upgrade plan, if available. When present,
    /// the analyzer cross-checks declared intent against the
    /// observed diff (e.g. an appup `{update, Mod}` with no
    /// `gen_server` callback changes in the diff is a no-op
    /// finding; an `{update, Mod, soft}` with a state-shape
    /// change is an `Unsafe` finding).
    pub appup: Option<&'a rizer_appup::Appup>,

    /// The compiled release upgrade script, if available.
    /// Accepted for forward compatibility. v0.1 emits only a
    /// `CheckSkippedMissingInput` finding on absence and does
    /// not extract additional findings from a present `Relup`
    /// value; relup-instruction-vs-code_change alignment is
    /// deferred.
    pub relup: Option<&'a rizer_relup::Relup>,

    /// The release tarball context, if available.
    /// Accepted for forward compatibility. v0.1 emits only a
    /// `CheckSkippedMissingInput` finding on absence and does
    /// not extract additional findings from a present `Release`
    /// value; cross-application supervision data is deferred.
    pub release: Option<&'a rizer_release::Release<'a>>,

    /// A snapshot of a live cluster's code server state, if
    /// available. When present, the analyzer answers
    /// state-dependent questions like "would a soft_purge
    /// succeed right now?" / "are there processes still
    /// holding old code that block this upgrade?".
    pub code_server: Option<&'a rizer_code_server_model::Snapshot>,

    /// The upgrade direction and base version, if known.
    ///
    /// Governs how `pre_purge_for_module` selects appup instruction
    /// sequences when evaluating code-server findings:
    ///
    /// - `Some(UpgradeDirection::Up { base_vsn })`: OTP-faithful path,
    ///   mirroring `systools_relup:get_script_from_appup` at
    ///   `lib/sasl/src/systools_relup.erl:475-503`. Only the `upgrades`
    ///   sequences are searched; entries are matched against `base_vsn`
    ///   via `appup_search_for_version/2` at `:505-517` (exact-string
    ///   comparison; `VersionMatch::Regex` entries are skipped).
    /// - `Some(UpgradeDirection::Down { base_vsn })`: same but for the
    ///   `downgrades` sequences.
    /// - `None`: conservative aggregate. Both `upgrades` and `downgrades`
    ///   sequences are searched; the most pessimistic `PurgeKind` found
    ///   is returned (`BrutalPurge` > `SoftPurge`). Existing callers
    ///   without direction information receive a maximally-cautious result
    ///   rather than `None`, preventing misclassification of downgrade
    ///   severity.
    pub upgrade: Option<UpgradeDirection>,

    /// The parsed `.app` resource for the application that owns
    /// the module under upgrade, if available. When present, the
    /// analyzer checks whether the module being upgraded is the
    /// application's `{mod, {Module, Args}}` callback.
    /// Slice 1 finding: `ApplicationCallbackModuleUpgraded` (Risky).
    pub app_resource: Option<&'a rizer_app_resource::App>,

    /// Supervisor child specs, one `SupervisorModuleSpecs` per
    /// supervisor module in the project (each extracted via
    /// `rizer_childspec::extract_child_specs`). When present, the
    /// analyzer checks whether the module under upgrade is named
    /// in any supervisor's child spec -- as a start MFA module or
    /// in a child's `modules` list.
    /// Slice 2 finding: `SupervisorChildModuleUpgraded` (Risky).
    pub supervisor_child_specs: Option<&'a [SupervisorModuleSpecs]>,
}

pub enum UpgradeDirection {
    /// Upgrading from `base_vsn` to the current version.
    /// Selects the `upgrades` sequences in the appup.
    Up { base_vsn: rizer_appup::Version },
    /// Downgrading to `base_vsn` from the current version.
    /// Selects the `downgrades` sequences in the appup.
    Down { base_vsn: rizer_appup::Version },
}
```

The analyzer degrades gracefully on missing optional inputs:
findings that require a particular input simply do not appear
in the report (with a single informational `Finding` noting
"this check requires X; X was not provided"). The required
inputs are the two BEAMs; everything else enriches the report
without being load-bearing.

### Output shape

```text
pub struct SafetyReport {
    /// Overall verdict. The most-severe finding's severity wins.
    pub verdict: Verdict,

    /// Findings in source order, grouped loosely by category.
    /// Empty vec is possible (Safe verdict with no observations
    /// -- a no-op upgrade).
    pub findings: Vec<Finding>,

    /// The module under analysis (derived from the old or new
    /// BEAM; if they disagree, that disagreement is itself a
    /// finding and `module` reflects the old side).
    pub module: rizer_symbols::ModuleRef,
}

pub enum Verdict {
    /// No findings rose above the `Safe` severity. The upgrade
    /// is structurally sound under the inputs provided.
    Safe,

    /// At least one `Risky` finding. The upgrade may succeed but
    /// has identified hazards the operator should review.
    Risky,

    /// At least one `Unsafe` finding. The upgrade is structurally
    /// unsound; running it will plausibly crash, kill processes,
    /// or leave the cluster in an inconsistent state.
    Unsafe,
}

pub struct Finding {
    pub severity: Severity,
    pub kind: FindingKind,
    /// Human-readable rendering of the finding. The `kind` field
    /// carries machine-routable structure; the message provides
    /// the operator-facing explanation.
    pub message: String,
}

pub enum Severity { Info, Safe, Risky, Unsafe }

pub enum FindingKind {
    // ----- Module identity / sanity -----

    /// Old and new BEAMs claim different module names. This is
    /// almost certainly an input mistake; the rest of the
    /// analysis is moot.
    ModuleNameDiffers {
        old: rizer_symbols::ModuleRef,
        new: rizer_symbols::ModuleRef,
    },

    /// A BEAM could not be parsed into a CompiledModule. `side`
    /// identifies which input failed (`"old"` or `"new"`);
    /// `detail` carries the underlying error message. Triggered
    /// when `rizer_beam_diff::from_parsed_beam` returns an error
    /// (e.g. `MissingModuleAtom`), meaning the BEAM structure is
    /// corrupt enough that module identity cannot be established.
    /// Severity is always `Unsafe`; the analysis cannot proceed.
    ParseError {
        side: &'static str,
        detail: String,
    },

    // ----- Spec / signature changes -----

    /// A function's parameter spec narrowed (the new spec accepts
    /// strictly fewer values). Existing callers passing values
    /// in the now-rejected set will receive function-clause
    /// errors after the upgrade.
    ///
    /// Per-parameter identification (which_parameter: u8) is
    /// deferred to the rizer-types integration;
    /// rizer-spec-diff's ParameterNarrowed variant does not
    /// expose a parameter index.
    SpecParameterNarrowed {
        function: rizer_symbols::FunctionRef,
    },

    /// A function's return spec widened (the new spec produces
    /// values the old spec didn't allow). Existing callers
    /// pattern-matching narrowly on the return may fail.
    SpecReturnWidened {
        function: rizer_symbols::FunctionRef,
    },

    /// The spec change is structurally complex enough that the
    /// simple subtyping predicate (rizer-spec-diff) gave up.
    /// Operator review recommended.
    ///
    /// `diff` carries the triggering `FunctionSpecDiff` variant
    /// (`Ambiguous`, `Mixed`, or `Changed { left, right }`).
    /// For `Changed`, both sides are present and let tool builders
    /// show exactly what changed. Mirrors `CallbackSignatureChanged`.
    SpecAmbiguous {
        function: rizer_symbols::FunctionRef,
        diff: rizer_spec_diff::FunctionSpecDiff,
    },

    // ----- Export surface -----

    /// A function exported in old is not exported in new. Any
    /// remote call to this function from another module will
    /// crash after the upgrade.
    ExportRemoved {
        function: rizer_symbols::FunctionRef,
    },

    /// A function with one arity was removed and a function of
    /// the same name with a different arity was added. Likely
    /// a refactor; flagged for review since callers of the old
    /// arity break.
    ExportArityChanged {
        function_name: rizer_symbols::Atom,
        old_arity: u8,
        new_arity: u8,
    },

    // ----- Behaviour / callback surface -----

    /// A `-callback` declaration was added on the new side.
    /// Existing implementing modules don't define the new
    /// callback; if the behaviour module dispatches to it,
    /// they will crash.
    CallbackAdded {
        function: rizer_symbols::FunctionRef,
    },

    /// A `-callback` declaration was removed. Implementing
    /// modules that defined it now have a dead function; not
    /// dangerous but worth flagging.
    CallbackRemoved {
        function: rizer_symbols::FunctionRef,
    },

    /// A `-callback`'s signature changed in a way that's a
    /// proper subtype change (rizer-spec-diff classification).
    CallbackSignatureChanged {
        function: rizer_symbols::FunctionRef,
        diff: rizer_spec_diff::FunctionSpecDiff,
    },

    /// A `-behaviour(M)` declaration was added or removed on the
    /// module under analysis. Adding a behaviour means new
    /// callbacks the module must implement; removing means
    /// behaviour-dispatching code in M will no longer reach this
    /// module.
    BehaviourMembershipChanged {
        added: BTreeSet<rizer_symbols::Atom>,
        removed: BTreeSet<rizer_symbols::Atom>,
    },

    // ----- gen_server state-shape -----

    /// The new module appears to be a `gen_server` (its
    /// behaviour list includes `gen_server` and it has the
    /// expected callbacks) and its `init/1` return shape
    /// changed in a way that suggests the state record changed.
    /// Without a `code_change/3` callback handling the
    /// migration, processes upgraded mid-flight will crash on
    /// the first message after upgrade.
    ///
    /// The analyzer surfaces this when:
    /// - both sides claim `-behaviour(gen_server)`,
    /// - `init/1`'s return-spec or absform body changed
    ///   structurally,
    /// - `code_change/3` is absent on the new side (presence
    ///   check only; stub-vs-real-handler analysis is deferred
    ///   to a follow-on).
    GenServerStateShapeChange {
        has_code_change: bool,
        confidence: ChangeConfidence,
    },

    // ----- Code-server-state findings (require Snapshot) -----

    /// Loading the new module would auto-purge running old code
    /// and kill the listed processes. This is `Unsafe` if the
    /// appup specified `soft_purge`; `Risky` otherwise (the
    /// operator may have intended a brutal purge).
    LoadWouldKill {
        killed: BTreeSet<rizer_symbols::Pid>,
        appup_pre_purge: Option<rizer_appup::PurgeKind>,
    },

    /// The appup specified `soft_purge` but the code-server
    /// snapshot shows holders that would block it. Without
    /// further action (waiting for holders to exit, or a
    /// brutal purge), the upgrade will fail.
    SoftPurgeWouldBlock {
        holders: BTreeSet<rizer_symbols::Pid>,
    },

    // ----- Appup vs diff alignment -----

    /// The appup declared an action (e.g. `{update, Mod}`) but
    /// the diff shows nothing meaningful changed in Mod. The
    /// upgrade will perform unnecessary work; flagged
    /// informational.
    AppupActionWithoutDiff {
        instruction_tag: &'static str,
    },

    /// The diff shows changes (e.g. a callback added) but the
    /// appup has no instruction for this module. Running the
    /// release upgrade will skip this module's update; the
    /// changes won't take effect.
    DiffWithoutAppupAction,

    /// The appup specified `{update, Mod, soft, ...}` but the
    /// diff includes a `code_change`-requiring change. Soft
    /// updates don't run `code_change/3`; this combination
    /// will leave processes in inconsistent state.
    SoftUpdateWithStateChange,

    // ----- Attribute / compile-info -----

    /// The `-vsn` attribute didn't change between old and new
    /// despite other observable changes in the module. OTP's
    /// `release_handler` records `{Mod, OldVsn, NewVsn}` and
    /// passes `OldVsn` as the first argument to `code_change/3`
    /// when running an upgrade; an unchanged vsn across a real
    /// module change may cause `code_change` to misidentify the
    /// state version it is migrating from.
    UnchangedVsnWithDiff,

    /// Compile-options or OTP-release changed between sides.
    /// Informational unless the OTP-release skip is wider than
    /// one major version, which is `Risky`.
    CompileEnvironmentChanged {
        old_otp_release: Option<String>,
        new_otp_release: Option<String>,
    },

    // ----- Supervisor child-spec -----

    /// The module under upgrade is named in a supervisor's child spec --
    /// either as a child's start module or in a child's `modules` list.
    /// Risky (review-this): the upgrade touches a supervised process, so
    /// the child's restart strategy and code_change ordering are in play.
    SupervisorChildModuleUpgraded {
        supervisor: rizer_symbols::Atom,
        module: rizer_symbols::Atom,
        via: ChildSpecRef,
    },

    // ----- Meta -----

    /// A check that requires an optional input was skipped
    /// because the input wasn't provided. Informational, surfaced
    /// once per skipped check.
    CheckSkippedMissingInput {
        check: &'static str,
        missing: &'static str,
    },
}

pub enum ChildSpecRef {
    /// The module is a child's start MFA module (the behaviour module).
    StartModule,
    /// The module appears in a child's `modules` list (release_handler
    /// code_change scope).
    ModulesList,
}

pub enum ChangeConfidence {
    /// The structural-diff signal is strong (e.g. `init/1`
    /// spec changed).
    High,
    /// The structural-diff signal is moderate (e.g. `init/1`
    /// body changed but no spec evidence).
    Medium,
    /// The structural-diff signal is weak (e.g. a non-state
    /// part of the gen_server callback set changed but
    /// `code_change/3` is also missing).
    Low,
}
```

The `FindingKind` enumeration is intentionally explicit. Each
variant corresponds to a class of issue that has a documented
OTP failure mode; the `message` field renders the variant's
data into operator-facing prose. v0.1 ships the variants
above; future findings either extend the existing categories
or add new variants (per the additive-evolution discipline).

## Out of scope

### Out of domain

- **Performing the upgrade.** The crate analyzes; it does not
  load code, purge versions, or invoke `release_handler`. A
  consumer that wants a "run if safe" loop wires this crate's
  output into `rizer-cluster`'s control surface, but that
  loop is the consumer's, not ours.
- **Cross-module callgraph analysis.** Findings like
  "ExportRemoved" surface that an export disappeared; they
  do not enumerate which other modules call it. That requires
  a multi-module callgraph (anticipated `rizer-callgraph`,
  layer 5+, not on the roadmap until phase 10's static-
  analysis pipeline). When `rizer-callgraph` lands, the
  `ExportRemoved` finding gains a `callers: Vec<ModuleRef>`
  field; until then, the consumer chases the impact.
- **Type lattice and proper subtyping.** rizer-spec-diff's
  simple subtyping predicate (and its `Ambiguous` escape
  hatch) is what this crate consumes; we do not run a
  set-theoretic typer here. `rizer-types` (the set-theoretic
  lattice) has since landed, so once rizer-spec-diff wires it in
  this crate gains tighter findings that reduce the ambiguity
  rate.
- **Liveness analysis.** "Will this process be in the
  middle of a callback when the upgrade runs?" is a runtime
  question this crate does not answer. The code-server
  snapshot tells us who's holding old code at the snapshot
  instant; race-condition modelling is out of scope.
- **Permission and trust enforcement.** This crate does not
  decide who can run an upgrade; that is the operator's
  authentication-and-authorization concern.
- **Salsa, async runtimes, logging.** Sans-io per ADR 0002.
  An incremental adapter (`rizer-hcr-safety-salsa`) lands
  if a real LSP-shaped consumer needs it.

### Must build before ready

(None outstanding.)

Slice 1 shipped: the `ApplicationCallbackModuleUpgraded` finding detects
when the module under upgrade is the application's `{mod, {Module, Args}}`
callback declared in its `.app` resource. The input is
`HcrSafetyInput::app_resource: Option<&rizer_app_resource::App>`;
when absent a `CheckSkippedMissingInput` finding is emitted.
Severity is `Risky` (review-this signal, not inherently unsafe).

Slice 2 shipped: the `SupervisorChildModuleUpgraded` finding detects
when the module under upgrade is named in any supervisor's child spec --
either as a child's start MFA module (`via: StartModule`) or in a
child's `modules` list (`via: ModulesList`). The input is
`HcrSafetyInput::supervisor_child_specs: Option<&[SupervisorModuleSpecs]>`;
the consumer extracts specs per supervisor module via
`rizer_childspec::extract_child_specs` and collects them into
`SupervisorModuleSpecs { supervisor: Atom, specs: SupervisorChildSpecs }`.
When absent, a `CheckSkippedMissingInput` finding is emitted. Severity is
`Risky` (review-this signal): the upgrade touches a supervised process so
the child's restart strategy and code_change ordering are in play.
Conservative unknown handling: `Resolved::Unknown` and `Modules::Dynamic`
are never matched -- a finding is only emitted from statically-known
values. `StartModule` is preferred over `ModulesList` when a single child
matches both (start is checked first; one finding per child). Dedup is
keyed on the `(supervisor, via)` pair: multiple children in the *same*
supervisor that match identically collapse to one finding, but two
*distinct* supervisors that each reference the module yield two findings
(one per supervisor) -- distinct supervisors are never collapsed.

### Deferred (with engineering reason)

- **Multi-module analysis.** v0.1 analyzes one module pair
  at a time. A release upgrade typically touches many
  modules; running the analyzer per pair and aggregating is
  the v0.1 shape. A `analyze_release(release_old, release_new)`
  entry that walks both releases' module sets and produces
  a consolidated report lands when the consumer pattern
  settles. Engineering reason: the per-module shape is the
  natural unit; multi-module aggregation is bookkeeping
  that can live in the consumer or be added additively.
- **Records-with-typed-fields lifting into spec-diff.** A
  `-record(point, {x :: integer(), y :: float()})` change
  to `{x :: float(), y :: integer()}` is a state-shape
  change that the v0.1 spec-diff catches via the absform
  tracking in `rizer-spec`, but the rendering doesn't
  surface "this is a record-field type change" specifically.
  Tighter classification lands when consumer feedback shapes
  it.
- **Confidence-tuning for `GenServerStateShapeChange`.** The
  confidence levels (High / Medium / Low) are heuristic
  v0.1 buckets. Tuning them requires real-world false-
  positive / false-negative data from a real consumer. Lands
  as a follow-on once consumer feedback exists. The severity
  mapping is also deferred: v0.1 uses a conservative-
  aggressive rule -- any `has_code_change=false` finding maps
  to `Severity::Unsafe` regardless of `ChangeConfidence`,
  including `Low`. Confidence-to-severity mapping (e.g. Low
  -> Risky, High -> Unsafe) is a follow-on once the
  confidence heuristics are tuned.
- **Multi-version-skip relup analysis.** OTP supports
  upgrading a release directly across multiple version
  jumps; the analyzer treats the relup as a single
  transition. Per-version-jump analysis (running the
  analyzer N-1 times for an N-version skip) is bookkeeping
  the consumer can do; v0.1 doesn't bake it in.

## Definition of done for v0.1

- `analyze` implemented; total over the documented input
  shape.
- All `FindingKind` variants reachable; each has a unit
  test triggering it on a constructed input.
- Real-fixture corpus: at minimum five committed BEAM-pair
  fixtures under `crates/rizer-hcr-safety/tests/fixtures/`,
  each demonstrating a distinct finding class:
  - **safe-recompile**: bit-identical recompile, expected
    `Verdict::Safe` with no findings beyond informational.
  - **export-removed**: function exported on old, removed
    on new; expected `ExportRemoved` finding,
    `Verdict::Unsafe`.
  - **spec-narrowed**: function spec narrows; expected
    `SpecParameterNarrowed` finding, `Verdict::Risky`.
  - **gen-server-state-shape**: gen_server module with
    `init/1` body change and no `code_change/3`; expected
    `GenServerStateShapeChange` finding,
    `Verdict::Unsafe`.
  - **callback-added**: behaviour module with new
    `-callback` declaration; expected `CallbackAdded`
    finding, `Verdict::Risky`.
  Fixtures regenerate via a `cargo xtask
  gen-hcr-safety-fixtures` that compiles the test sources
  with `mise`-pinned OTP and commits the resulting BEAMs.
- Unit tests covering every `FindingKind` variant (no
  fixture dependency) -- tests either construct a minimal
  `HcrSafetyInput` and call `analyze`, or exercise the
  detector directly via its `check*` function. The real-
  fixture tests prove the end-to-end path; the unit tests
  prove each finding's detection logic in isolation.
- Property tests covering the verdict-aggregation rule
  (most-severe finding's severity wins) and the
  no-findings-implies-safe rule.
- Layer 7 entry in `crates/xtask/src/main.rs::layer_map`.
  All five gates green.
- Scope-doc Status set to `ready` (Release: v0.1) and the
  per-crate at-a-glance row in `02-roadmap.md` updated.

## Trust model

Inputs are typed values from upstream view crates, each of
which inherits oracle coverage. The trust boundary is at
`ParsedBeam` construction time and `from_term` parsing time;
once those succeed, this crate trusts the typed values it
receives. Same-access caveat applies: an operator analyzing
their own release.

The crate produces findings, not actions. There is no
boundary at which a malicious input could cause this crate
to do something destructive -- the crate emits a report and
returns. The operator's downstream tooling decides whether
to act on the report.

## Performance budget

- Workload: per-module-pair. A typical upgrade analysis
  runs the analyzer once per module that changed (typically
  tens of modules per release). Each invocation is cheap:
  the upstream diff crates have already done the structural
  work; this crate routes their outputs through finding-
  detection logic.
- Budget: under 1 millisecond per module-pair on a typical
  module. Each finding-detection rule is a small predicate
  over already-typed values.
- Benchmarks: not earned at v0.1. Same posture as the
  phase-6 view crates: measurement comes when a consumer
  surfaces a workload the budget needs to be defended
  against.

## Test strategy

- **Unit tests.** Per-`FindingKind` tests with hand-
  constructed `HcrSafetyInput` values. Each test
  constructs an input shape that should produce a
  specific finding and asserts the variant + severity.
- **Real-fixture pairs.** Five committed BEAM-pair
  fixtures (see Definition of done) exercising the
  end-to-end pipeline. Each fixture test asserts the
  expected verdict and the presence of specific finding
  kinds via `analyze_pair`.
- **Property tests.** Verdict aggregation: a report's
  verdict equals the most-severe finding's severity (with
  no findings -> `Safe`). Total-function: `analyze`
  never panics on any constructed `HcrSafetyInput`.
- **No oracle.** Per ADR 0010 (view-crate inheritance
  criterion), this is an *analysis* crate, not a format
  decoder. Its inputs come from oracle-backed upstream
  crates; its own logic is policy judgement, not
  canonical-format interpretation. Property tests +
  per-finding unit tests + real-fixture round-trips are
  the discipline.

## Runtime stance

Sans-io per ADR 0002. Pure data + finding-detection
logic. `Send + Sync + 'static` at the public surface
(where lifetimes allow -- `HcrSafetyInput<'a>` borrows
from upstream values). Std-only plus the long list of
upstream rizer crates declared in Cargo.toml. No
`unsafe`, no panics on user input.

## Open questions

1. **`SafetyReport` rendering surface.** The `Finding`
   struct has a `message: String` for human consumption.
   v0.1 renders messages inline; a `Display` impl on
   `SafetyReport` walks findings in source order. A
   richer rendering (terminal colors, Markdown output,
   JSON-lines for structured log consumption) belongs in
   a sibling `rizer-hcr-safety-render` crate or a
   binary-only formatter; not v0.1.
2. **Confidence-tuning for `GenServerStateShapeChange`.**
   See Out of scope / Deferred. Tracked here for visibility.
   Includes the severity mapping: v0.1 maps any
   `has_code_change=false` finding to `Unsafe` regardless
   of confidence level. Confidence-to-severity tuning is
   part of the same follow-on.
3. **`analyze_release` multi-module entry.** See Out of
   scope / Deferred. The single-module entry is the
   primitive; multi-module is bookkeeping.
4. **`Finding::source_location` field.** Several findings
   have natural source positions (e.g. `SpecAmbiguous`
   could carry the absform `Anno` from rizer-spec).
   v0.1 omits this for shape simplicity; positional
   rendering lands when a consumer (e.g. an LSP-shaped
   tool) surfaces the need.
5. **`rizer-callgraph` integration.** When the callgraph
   crate ships, several findings (`ExportRemoved`,
   `BehaviourMembershipChanged`) gain a "list of affected
   callers" field. The integration is additive (existing
   findings stay valid; the new field is `Option`).
6. **Oracle-against-systools-result.** OTP's `systools`
   has its own pre-flight checks; comparing our findings
   against systools' output for a corpus of upgrade
   pairs would be a higher-confidence validation. Not
   v0.1; the engineering cost is non-trivial and
   `systools`'s output format isn't designed for
   programmatic comparison. Lands as a follow-on if
   real-world consumer feedback reveals false-positive
   or false-negative drift.

## Notes on design choices

Three load-bearing decisions:

- **Total `analyze` function over typed inputs.** The
  alternative (`analyze` returns `Result`, with
  malformed-input errors) would put the burden on the
  caller to distinguish "no findings" from "couldn't
  analyze." Routing structural problems as
  high-severity findings instead lets the consumer
  always inspect the report and use the verdict +
  findings as the unified surface. This matches the
  rizer-beam-diff / rizer-spec-diff totality pattern.
- **Optional inputs as `Option<&T>`, with informational
  findings on absence.** Rather than typed-state
  builders or feature flags, the analyzer accepts
  whichever optional inputs the caller provides and
  surfaces a `CheckSkippedMissingInput` finding for
  each absent input (`appup`, `relup`, `release`, and
  `code_server`). This makes the output report
  self-describing -- a consumer reading the findings
  understands what was and wasn't analyzed without
  cross-referencing the call site. When `relup` or
  `release` is present in v0.1, the analyzer notes the
  input but emits no additional findings from it; those
  findings (relup-instruction-vs-code_change alignment,
  app-graph supervision data) are deferred.
- **Severity-based verdict aggregation, not category-
  based.** A `Verdict::Unsafe` is reached as soon as a
  single `Severity::Unsafe` finding appears, regardless
  of category. The alternative (per-category verdicts:
  spec-verdict, export-verdict, code-server-verdict)
  would let consumers pick-and-choose, but v0.1 ships
  the simpler aggregation since real consumers want
  "should I run this upgrade?" as one bit. Per-category
  rendering lands in the rendering surface
  (Open Q1) if needed.
