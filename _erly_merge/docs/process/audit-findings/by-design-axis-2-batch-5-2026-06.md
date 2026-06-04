# Cross-crate prose / by-design drift -- axis-2 batch 5, 2026-06

## Methodology

Same methodology as batches 1-4. Read each target document end-to-end
noting: stale code citations; stale ADR references; stale cross-crate
references (renamed/deleted crates); forward-looking framing for
shipped work; outside-repo path references; superseded design docs
presenting pre-implementation decisions as current. Spot-checked
specific code and crate claims against source files and scope docs.
Did NOT re-sweep scope-doc-vs-code drift (axis-1's territory). Did
NOT re-audit files swept in batches 1-4.

Documents covered:

- `README.md` (workspace root)
- `AGENTS.md` (workspace root)
- `docs/README.md`
- `docs/design/05-production-patterns.md`
- `docs/design/otp-fixture-start-cluster.md`
- `docs/stewardship/README.md`
- `docs/stewardship/posture.md`
- `docs/stewardship/goals-and-non-goals.md`
- `docs/stewardship/capability-family-shape.md`
- `docs/stewardship/roadmap/README.md`
- `docs/stewardship/roadmap/shared-service-mode.md`
- `docs/companion/erly_companion.md`
- `docs/process/backlog.md`
- `docs/process/plan.md`
- `docs/process/concurrency-buildout-plan.md`
- `docs/process/otp-pin-bump.md`
- `docs/process/wishlist-session-bootstrap.md`

## Findings

### docs/design/otp-fixture-start-cluster.md

**Finding 1: Header claims "Status: design (not implemented)" --
`OtpClusterFixture` shipped in 2026-06**

- Line 3: `Status: design (not implemented)`
- `crates/erly-otp-harness/src/cluster.rs` implements
  `OtpClusterSpec` and `OtpClusterFixture` in full.
  `crates/erly-otp-harness/src/lib.rs` line 68:
  `pub use cluster::{OtpClusterFixture, OtpClusterSpec};`.
  `backlog.md` explicitly records: "`start_cluster(n)` -- returns
  `Vec<OtpFixture>` with peers pre-connected. **Shipped 2026-06**."
- Severity: **drift** (status banner says "not implemented" for
  an implementation that shipped)
- Resolution: update line 3 to `Status: design (implemented; see
  `erly-otp-harness`). This doc records the design rationale and
  open questions at time of implementation.`

---

### docs/companion/erly_companion.md

**Finding 2: "Status: anticipated" -- the companion design this
doc describes was superseded by `erly-companion-beams`**

- Line 3: `Status: anticipated`
- Lines 24-41: "The library is operator-deployed... There is no
  in-band code load, no auto-deploy... `code:load_binary/3` is a
  trust decision the operator has not authorised."
- Lines 638-648: "Operator-deployed, not in-band loaded. The
  natural temptation is to ship a small Erlang module from the
  Rust side via `code:load_binary/3` so the operator does not
  have to deploy the companion separately. We deliberately do
  not."
- Reality: `erly-companion-beams` (`Status: ready`) is the
  shipped companion design. Its scope doc (`docs/crates/
  erly-companion-beams.md` line 20) explicitly describes
  `code:load_binary/3` over RPC as the delivery mechanism --
  the very approach this doc rules out. The companion Erlang
  source lives at `crates/erly-companion-beams/companion/
  erly_companion.erl`, not at `companion/erly_companion/`
  as this doc declares (that directory does not exist).
  The `erly-companion-beams` scope doc also says
  `Status: ready (v0.1)`.
- Severity: **drift** (doc describes a pre-decision design that
  was superseded; its "out of domain" and "by design" sections
  actively contradict the shipped crate's approach; a reader
  consulting this doc to understand the companion will receive
  wrong information on the delivery mechanism)
- Resolution: update the status line and add a prominent note
  at the top: "Note: the operator-deployed model described in
  this doc was superseded. The shipped companion uses in-band
  `code:load_binary/3` delivery; see
  `docs/crates/erly-companion-beams.md`. This doc is preserved
  as design-decision history." The "Operator-deployed, not
  in-band loaded" rationale section should be marked as the
  abandoned alternative, not the current design.

**Finding 3: Outside-repo paths in `docs/companion/erly_companion.md`
Deferred section**

- Lines 472, 508: "rizer-hcr-safety in rizer-tools" appears
  twice in the Deferred section as the crate / project that
  would enable hot-reload of anchor configurations and
  code-load coordination.
- `rizer-tools` is a sibling repo path reference, not a doc or
  file in this repository. Per the no-outside-repo-paths
  discipline (memory entry), committed docs must not point into
  sibling-repo names or paths.
- Severity: **discipline** (outside-repo sibling reference in a
  committed doc; two occurrences)
- Resolution: replace with a neutral reference: "a future
  HCR-safety analysis layer" or remove the specific tooling
  name. Coordinates with Finding 2 -- both findings argue for
  annotating or retiring this doc.

---

### AGENTS.md

**Finding 4: "Build a `erly-X-tokio` against an unstable Node
API -> wait; host-tier-1-blocking lands first and stabilises the
Node API surface before `erly-node-tokio` rewrite" is stale**

- Lines 268-270: "- 'Build a `erly-X-tokio` against an unstable
  Node API' -> wait; host-tier-1-blocking lands first and
  stabilises the Node API surface before `erly-node-tokio`
  rewrite."
- Both `erly-node-tokio` (`Status: ready (v0.1)`) and the
  host-tier-1 crates (`erly-genserver-blocking`,
  `erly-supervisor-host-blocking`, both `Status: ready`) have
  shipped. The sequencing constraint no longer exists.
  The "erly-node-tokio rewrite" described as future work in this
  entry is complete.
- Severity: **drift** (forward-looking constraint for shipped
  work; an agent reading this would incorrectly treat building
  `-tokio` capability clients as blocked)
- Resolution: update the shape -> outcome to reflect the current
  state: "erly-node-tokio is `ready (v0.1)`; build
  `-tokio` capability clients against the stable API per ADR
  0028."

**Finding 5: ADR 0024 description in reading-order section uses
`-live` suffix**

- Lines 351-356: "0024 closes ADR 0017's deferred multi-family
  question by establishing `with_node(&Node)` as the canonical
  multi-family adapter- sharing entry point on phase-9.5 `-live`
  wrappers, with `connect` for standalone and `with_adapter` for
  non-default transports (TLS, bespoke)"
- All phase-9.5 wrappers are now `-blocking` per ADR 0032; the
  phrase "phase-9.5 `-live` wrappers" is stale. The same
  `-live` suffix drift was found in ADR 0024's body and the
  README ADR index (batch 4 Findings 4 and 10), but the AGENTS.md
  reading-order summary was not updated in those fixes.
- Severity: **drift** (same stale suffix propagated to AGENTS.md;
  a reader matching this against ADR 0024's fixed body will find
  inconsistency)
- Resolution: replace "phase-9.5 `-live` wrappers" with
  "phase-9.5 `-blocking` clients."

**Finding 6: "Add the live `XLive::connect` client" in
Common-shapes section retains stale prefix and suffix**

- Lines 271-275: "- 'Add the live `XLive::connect` client to a
  sans-io BIF codec crate' -> decline; the codec and the live
  client live in separate crates per ADR 0017."
- `XLive` is not a type that exists in any crate; the current
  suffix is `-blocking`. Per the "Referencing -live crates by
  their pre-rename names" pitfall entry on lines 616-620
  (same file), agents are told to use post-rename names. The
  common-shapes entry does not follow its own pitfall guidance.
- Severity: **cosmetic drift** (inconsistency within AGENTS.md;
  a reader using the common-shapes entry as a template for
  naming would write `XLive::connect` rather than the correct
  `XBlocking::connect`)
- Resolution: update to "Add the `-blocking` client entry
  point `connect()` to a sans-io BIF codec crate."

---

### docs/process/plan.md

**Finding 7: "Up next" carries the Phase-9.5 BIF-codec oracle
work as in-flight; it closed 2026-06**

- Lines 50-58: "Phase-9.5 BIF-codec oracle implementation chunks
  (sequenced). All 8 BIF codec crates plus erly-cluster /
  erly-cluster-mutate inline-parsing cases now classify the
  missing oracle as deferred-with-engineering-reason... Remaining:
  supervisor + process-info + system-info (in flight as parallel
  oracle-build chunks), then app-runtime + net-kernel + pg + global,
  then the cluster/cluster-mutate inline-parsing entries."
- `backlog.md` records: "Phase-9.5 BIF-codec oracle implementation
  -- **closed 2026-06**. All 11 queued oracles shipped this session"
  (with a full enumeration). The `plan.md` "Up next" was not pruned
  when the item closed.
- Per the `plan.md` update protocol (lines 22-42), past-closed
  items are not retained in "Up next"; the git log is the canonical
  history.
- Severity: **drift** (closed item still showing as active work
  in the forward-looking plan; an agent pulling *Up next* into
  *Now* would start re-doing work that shipped)
- Resolution: remove the Phase-9.5 BIF-codec oracle entry from
  *Up next*. Closed items go to git log; the backlog entry already
  records the closure.

**Finding 8: "Periodic-audit continuation" in "Up next" names
stale batch markers**

- Lines 59-61: "Periodic-audit continuation. Axis-3 batch 9
  (next periodic-audit slice). Axis-4-b5, axis-2-b3, axis-3-b7,
  and axis-3-b8 closed."
- At the time of this batch-5 audit, the workspace has:
  axis-1 (14 batches, closed), axis-2 (batches 1-4 done, batch 5
  in progress), axis-3 (10 batches done), axis-4 (8 batches done).
  The batch markers in the "Up next" entry are at least 6 months
  stale.
- Severity: **cosmetic drift** (stale batch numbers are confusing
  but the general "periodic-audit continuation" intent is clear)
- Resolution: update the entry to reflect the current audit
  frontiers (axis-2 batch 5 in progress; axis-3 closed; axis-4
  closed) or simplify to "Periodic-audit continuation -- see
  `periodic-audit.md` for axis/batch status."

---

### docs/process/concurrency-buildout-plan.md

**Finding 9: Per-new-crate boilerplate checklist cites MSRV
"1.75" -- current workspace MSRV is 1.88**

- Lines 195-196: "`rust-version = '1.75'` per ADR 0028's MSRV
  bump if not inherited from workspace."
- The workspace `Cargo.toml` has `rust-version = "1.88"` (ADR
  0033 bumped to 1.85; amended to 1.88 for let-chain support).
  1.75 was the MSRV stated at time of writing ADR 0028; it was
  superseded by ADR 0033 and its amendment.
- Severity: **drift** (a new-crate checklist item citing 1.75
  would produce a crate that incorrectly undershoots the workspace
  floor)
- Resolution: update to `rust-version` inherited from workspace
  (`rust-version.workspace = true`), or update the explicit
  value to 1.88 with a note "superseded; see ADR 0033."

**Finding 10: `concurrency-buildout-plan.md` describes Phases 1-9
as future work -- all phases have shipped**

- Lines 38-410: The document reads as a forward-looking action
  plan. Phase 1 (rename sweep), Phase 2 (async adapter tier),
  Phase 3 (async pool), Phase 4 (async capability clients),
  Phases 5-9 (host tiers), and the Definition of Done are all
  framed as pending work to be done.
- All phases are complete (confirmed against `backlog.md`:
  "Host-fleet NodeSubstrate retrofit -- closed," "Tokio
  sibling-tier readiness fleet pass -- closed," "erly-dist-pool-
  blocking thread-per-peer re-architecture -- Shipped 2026-06,"
  etc.). `erly-node-tokio` is `Status: ready (v0.1)`; all
  named host crates are `Status: ready`.
- The document has no status marker indicating it was a
  pre-execution plan that has since been executed.
- Severity: **drift** (an agent reading this as a current action
  list would begin re-executing completed work; the entire
  sweep-plan section describes what to do, not what was done)
- Resolution: add a header note: "Note: this was the pre-execution
  plan. All phases completed 2026-06. This doc is retained as
  design history; the current state is in `backlog.md` and the
  git log." Alternatively, rename to
  `concurrency-buildout-plan.archive.md` to signal historical
  status.

---

### docs/stewardship/posture.md

**Finding 11: "the `erly-` / `erly-` split" placeholder (same
blank-name pattern as batch 2 findings)**

- Lines 46-47: "See `docs/design/00-overview.md` for the `erly-` /
  `erly-` split that this audience framing anticipates."
- Same blank-prefix placeholder found in `00-overview.md` (batch 2
  Finding 7) and `01-architecture.md` (batch 2 Finding 8). The
  split name (`erly` / `erly-analysis`, or whatever the final
  names are) has not been resolved; both prefix halves render
  as `erly-` / `erly-` in the doc.
- Severity: **cosmetic drift** (same cross-cutting pattern as
  batch 2; propagated by template-copy from 00-overview.md to
  posture.md)
- Resolution: coordinate with the batch 2 Finding 7/8 fix to
  resolve the split names in all three locations (00-overview.md,
  01-architecture.md, and posture.md) together.

---

## Documents with no findings

- `README.md` (workspace root) -- No drift. Navigation pointers
  all resolve. The "See elsewhere for" section accurately
  distinguishes erly from related tools. No phantom crates or
  outside-repo paths.
- `docs/README.md` -- No drift. Layout description matches the
  actual `docs/` tree structure. No stale references.
- `docs/design/05-production-patterns.md` -- No drift. All event
  types (`DistConnectionEvent`, `NodeEvent`, `PoolEvent`) and
  their variant names were verified against source. The deferred
  items (max subscriptions, max in-flight RPCs) correctly cite
  the `erly-node-blocking` scope doc as the deferral location.
  Resource limit framing is honest: "currently unlimited" matches
  the code.
- `docs/stewardship/README.md` -- No drift. The layout index
  accurately reflects the directory contents. The `capability-
  family-shape.md` entry correctly notes the rename from
  `live-family-shape.md`.
- `docs/stewardship/goals-and-non-goals.md` -- No drift.
  Goal and non-goal statements accurately reflect the current
  stewardship posture. ADR citations resolve.
- `docs/stewardship/capability-family-shape.md` -- No drift.
  Entry-point shapes, dependency graphs, cleanup classes, and
  BadRpc lifting pattern are current. `erly-supervisor-blocking`
  as the canonical reference resolves. Both `-blocking` and
  `-tokio` entry points named consistently.
- `docs/stewardship/roadmap/README.md` -- No drift. Single item
  reference (`shared-service-mode.md`) is present and accurate.
- `docs/stewardship/roadmap/shared-service-mode.md` -- No drift.
  Explicitly framed as a direction, not a scheduled item. No
  crate names or ADR citations that could drift.
- `docs/process/backlog.md` -- No drift. The completed items
  are correctly marked "closed" or "shipped." The cross-cutting
  work section accurately reflects the current state of the
  workspace. No phantom crates, no outside-repo paths.
- `docs/process/otp-pin-bump.md` -- No drift. Single active
  entry (`erly-instrument` allocator-histogram formula) is
  accurately scoped with the correct `Peer-OTP: 27.0+`
  constraint and a real engineering reason. No stale paths.
- `docs/process/wishlist-session-bootstrap.md` -- Explicitly
  self-labelled "Not maintained -- treat as a snapshot." No
  claims to current truth; no audit required. Checked for
  outside-repo paths: none beyond the expected "companion
  operator-toolkit project" (a project reference, not a file
  path).

---

## Summary

- Documents with drift: 5 (`otp-fixture-start-cluster.md`,
  `docs/companion/erly_companion.md`, `AGENTS.md`, `plan.md`,
  `concurrency-buildout-plan.md`, `posture.md`)
- Documents clean: 11
- Total findings: 11

  - drift (status banner on shipped work): 2 (Findings 1, 10)
  - drift (superseded design presented as current): 1 (Finding 2)
  - drift (forward-looking language on completed work): 2
    (Findings 4, 7)
  - drift (stale batch markers / closed items in active queue): 2
    (Findings 8, 9)
  - drift (stale suffix post-ADR-0032): 2 (Findings 5, 6)
  - drift (blank-name placeholder): 1 (Finding 11)
  - discipline (outside-repo sibling reference): 1 (Finding 3)

## Immediate-fix flags

Finding 2 (`docs/companion/erly_companion.md`) is the most
actionable: the doc actively contradicts the shipped design
on the load-delivery mechanism (`code:load_binary/3` is "out of
domain" per the doc; it is the implementation in the shipped
crate). An agent consulting the companion doc to understand
how the companion works would receive wrong information.

Finding 7 (`plan.md` "Up next" with closed oracle work) and
Finding 10 (`concurrency-buildout-plan.md` as an executed-but-
unlabelled plan) are the most likely to mislead an agent about
what work is pending.

## Cross-cutting patterns observed

1. **Executed plans stay as forward-looking docs.** Findings 1,
   7, and 10 share the same root: a design doc or action plan
   written pre-execution was never marked historical after the
   work shipped. The same pattern was found in batch 4 Finding 6
   (ADR 0034 "not built yet" for a fleet that shipped). A
   lightweight "This was the plan; all phases complete as of
   <date>" annotation on action-plan-style docs would resolve
   this class.

2. **ADR 0032 `-live` -> `-blocking` rename did not sweep
   AGENTS.md's prose.** Findings 5 and 6 are the same root
   cause as batch 4's six findings: the rename pass updated
   crate names and scope docs but not the prose summaries
   in AGENTS.md. Finding 5 is in the reading-order ADR summary;
   Finding 6 is in the common-shapes table. Both propagated by
   template-copy from the earlier docs that were also found
   stale in batch 4.

3. **`docs/companion/erly_companion.md` describes an obsolete
   design.** This is a unique finding with no batch-1-4 parallel:
   the doc's "out of domain" section directly contradicts what
   the shipped crate does. It was likely written before the
   decision was made to use `code:load_binary/3` delivery
   (captured in `erly-companion-beams`) and was never updated
   or annotated as superseded. The outside-repo reference
   (Finding 3) is a secondary issue; the primary concern is the
   design-direction contradiction.
