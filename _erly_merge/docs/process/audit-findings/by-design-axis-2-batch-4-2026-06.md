# Cross-crate prose / by-design drift -- axis-2 batch 4, 2026-06

## Methodology

Same methodology as batches 1-3. Read each target document end-to-end
noting: stale code citations; stale ADR references; stale cross-crate
references (renamed/deleted crates); forward-looking framing for
shipped work; outside-repo path references; patterns described that the
code no longer follows. Spot-checked specific code and crate claims
against source files and scope docs. Did NOT re-sweep scope-doc-vs-code
drift (axis-1's territory). Did NOT re-audit files swept in batches 1-3
unless ROT-since-batch-3 was observed.

Documents covered:

- `docs/decisions/0001` through `0027` and `0036` (all ADRs not
  previously swept in batches 1-3, which covered 0028-0035)
- `docs/decisions/README.md` (ADR index)
- `docs/process/loop.md`
- `docs/process/bootstrap.md`
- `docs/process/periodic-audit.md`
- `docs/upstream-footguns.md`
- `docs/upstream-issues.md`

## Findings

### docs/decisions/0002-sans-io-foundation.md

**Finding 1: "Scope (amended)" section cites `erly-iff` as a
foundation-tier example -- phantom crate**

- Line 81: "**Foundation tier**: `erly-etf`, `erly-symbols`, `erly-iff`,
  `erly-companion-beams`, every format crate."
- `erly-iff` does not exist as a standalone workspace crate. IFF
  parsing lives as the `iff` module inside `erly-beam-format` (confirmed:
  `crates/erly-beam-format/src/lib.rs`). The same phantom propagated into
  `docs/design/06-concurrency-direction.md` (batch 2 Finding 14) and
  `docs/design/glossary.md` (batch 3 Finding 9) from the same
  design-vocabulary origin. The "Scope (amended)" section was added at the
  same time as those docs.
- Severity: **stale crate name** (phantom crate in a tier example)
- Resolution: replace `erly-iff` with `erly-beam-format` in the
  foundation-tier list. Coordinate with the batch 2 / batch 3 fixes so all
  three occurrences land together per ADR 0011's enumeration discipline.

---

### docs/decisions/0017-phase-9.5-sans-io-live-split.md

**Finding 2: Decision section and Naming section retain the `-live`
suffix throughout -- the naming was superseded by ADR 0032**

- Lines 116-118: "`erly-<family>-live` -- live client crate at layer 5."
  The Decision section defines the two-crate shape as `erly-<family>` +
  `erly-<family>-live`.
- Lines 237-239: "**Naming.** `-live` suffix for the live-client crate,
  matching the established phase-9.5 convention. Not `-blocking` (describes
  implementation strategy, not purpose)..."
- The Broadening section (lines 298-330) documents ADR 0032's retirement
  of `-live` and the rename to `-blocking`, but the main Decision section
  still presents `-live` as the authoritative name and explicitly defends
  it over `-blocking`. A reader skimming the Decision will see conflicting
  guidance without reaching the Broadening section.
- All `-live` crates in the workspace are now `-blocking` (confirmed:
  `ls crates/ | grep '\-live$'` returns empty).
- Severity: **drift** (the Naming rationale actively defends a suffix
  that has since been superseded; the Decision prose presents `-live` as
  the current name)
- Resolution: update the Decision section to use `-blocking` throughout
  and add an inline note: "Note: the suffix was originally `-live`;
  renamed to `-blocking` by ADR 0032." Alternatively, note in the
  Naming section that ADR 0032's Broadening section is the current
  authority.

---

### docs/decisions/0022-client-crate-identity-fabricated-vs-node-bound.md

**Finding 3: "Pattern generalises to phase-9.5 wrappers" uses `-live`
suffix for crate names that are now `-blocking`**

- Lines 137-145: "every phase-9.5 `-live` client wrapper that today takes
  a `Connection`..." and the two example constructor signatures:
  `XLive::connect(conn: Connection) -> XLive` (standalone) and
  `XLive::with_node(node: &Node) -> Result<XLive, ...>` (Node-bound).
- All phase-9.5 client wrappers are now `-blocking` crates per ADR 0032;
  the `XLive` type prefix does not exist in any crate. The real type names
  are `ProcessInfoClient`, `AppRuntimeClient`, etc. (per scope docs and
  ADR 0025's `start_X_blocking` method surface).
- Severity: **drift** (stale suffix + stale type-name prefix in the
  generalisation paragraph)
- Resolution: update to use `-blocking` suffix and remove or neutralise
  the `XLive::` prefix, noting that `with_node` moved to `Node::start_X`
  per ADR 0025.

---

### docs/decisions/0024-with-node-as-multi-family-adapter-sharing.md

**Finding 4: Body text uses `-live` suffix extensively -- crates are
now `-blocking`**

- Line 99: "`with_node(&Node)` is the canonical multi-family adapter-
  sharing entry point on every phase-9.5 `-live` wrapper."
- Lines 143-155: Scope section lists "All existing `-blocking` crates"
  correctly (the rename was in flight), but lines 99, 128, 163-164 and the
  Alternatives section (lines 267-272) continue to say "-live wrappers."
- The mix of old `-live` and newer `-blocking` within the same ADR creates
  a confusing read for someone encountering it after ADR 0032.
- Severity: **drift** (inconsistent suffix usage within the ADR body
  after ADR 0032 completed the rename)
- Resolution: update all `-live wrapper` references to `-blocking client`
  throughout. The Scope section's list already uses `-blocking`; the
  preamble text and Alternatives section need the same update.

---

### docs/decisions/0025-node-owned-node-bound-constructors.md

**Finding 5: Context and Amendment sections use `-live` suffix for
crates that are now `-blocking`**

- Line 13: "ADR 0022 introduced the standalone vs Node-bound constructor
  pattern for client-style crates (`erly-rpc` and the phase-9.5 `-live`
  wrappers)."
- Line 28: "...the `-live` wrappers)."
- Amendment section line 437: "`start_process_info_live`" as the method
  name example -- the method is named `start_process_info_blocking` per
  the Decision table at lines 78-79.
- The body of the Decision correctly uses `-blocking` crate names (lines
  78-79 table, lines 73-74), so the drift is isolated to the Context
  section and the Amendment's example method name.
- Severity: **drift** (stale suffix in context framing and one
  inconsistent method name in the amendment)
- Resolution: update lines 13, 28 to use `-blocking`; update
  `start_process_info_live` in the amendment to
  `start_process_info_blocking`.

---

### docs/decisions/0034-node-substrate-seam.md

**Finding 6: "Why now (cheap), why never-again (retrofit cost)"
section describes host crates as not-yet-built -- all are `ready`**

- Lines 193-194: "The OTP-service hosts past the in-progress few are
  **not built yet** (erly Waves 5-9, mostly `anticipated`). Writing them
  generic-over-the-trait from day one costs nothing extra: there is no
  fleet to retrofit."
- Lines 213-214: "2. The **already-built** hosts re-target the trait:
  `erly-genserver-blocking`, `erly-supervisor-host-blocking`,
  `erly-pg-host-{blocking,tokio}`, `erly-global-host-*`,
  `erly-erpc-host-*` (whichever have landed). Mechanical."
- Reality: all named host crates are `Status: ready` and the entire
  host fleet is complete (confirmed: `erly-supervisor-host-blocking`,
  `erly-genserver-blocking`, `erly-pg-host-core`, `erly-file-host-core`,
  `erly-code-host-core`, `erly-global-host-core`, `erly-io-host-core`,
  `erly-erpc-host-blocking` all `Status: ready`). The `anticipated` framing
  is a verbatim copy of the design-time rationale written before the fleet
  shipped.
- Severity: **drift** (the "why now" rationale presents the host-fleet
  retrofit as future work; it shipped)
- Resolution: update the "Why now" section to past tense: the retrofit
  cost was paid; the seam is proven. The rationale still holds as history
  but should describe it as completed, not pending.

---

### docs/decisions/README.md

**Finding 7: ADR 0023 description names `SpawnHandler` / `SpawnDecision`
/ `NodeReplyHandle` -- all removed by ADR 0035**

- Lines 117-123: "`erly-node-blocking`'s `SpawnHandler` returns
  `SpawnDecision::{ Reply, Defer }`. The Defer arm transfers reply
  responsibility to the consumer via a Send + Sync `SpawnRequestHandle`;
  the consumer calls `NodeReplyHandle::reply_spawn_request` from any
  thread."
- ADR 0035 deleted `SpawnHandler`, `SpawnDecision`, `SpawnRequestHandle`,
  and `NodeReplyHandle` from `erly-node-blocking` (and later from
  `erly-node-tokio`). ADR 0023's own header correctly says "principle
  stands; SpawnHandler/NodeReplyHandle mechanism superseded by ADR 0035's
  event-based spawn-request seam." The README index description was not
  updated to reflect this.
- Severity: **drift** (the README presents removed types as the current
  mechanism; a reader consulting the index would search for
  `SpawnHandler` in the codebase and find nothing)
- Resolution: update the ADR 0023 index entry to describe the principle
  ("node owns no executor; consumer-controlled deferred replies") rather
  than the superseded mechanism. Add a note: "The original SpawnHandler /
  NodeReplyHandle mechanism was superseded by ADR 0035's event model;
  the principle stands."

**Finding 8: ADR 0028 README entry says "MSRV 1.75" -- current MSRV is
1.88**

- Line 172: "`erly-node-tokio` is a rewrite, not a port. MSRV 1.75."
- ADR 0033 bumped the MSRV to 1.85 for edition 2024, then amended it to
  1.88 for let-chain support. The README index entry for ADR 0028 still
  cites the original 1.75 floor, which was superseded by a dedicated ADR.
- Severity: **drift** (a reader scanning the index for "what MSRV is
  ADR 0028 about" would see 1.75 and miss that it was superseded twice)
- Resolution: update the ADR 0028 entry to note the MSRV was superseded:
  "MSRV 1.75 (superseded by ADR 0033: now 1.88)."

**Finding 9: ADR 0017 README entry uses `-live` suffix in description
and "out of scope" examples**

- Lines 74-81: "...a sans-io codec crate plus a `-live` sibling..."
  and "out of scope: lifecycle-oriented `-live` crates (`erly-trace-blocking`,
  `erly-msacc-blocking`, etc.)." The out-of-scope examples use the correct
  `-blocking` names but the description still calls the pattern a
  `-live` sibling.
- ADR 0032 retired the `-live` suffix. The index description preserves
  the pre-rename framing.
- Severity: **cosmetic drift** (description inconsistency; the crate names
  in the examples are correct `-blocking`, so an implementer is not
  materially misled, but the prefix language is stale)
- Resolution: update the index entry to use "-blocking sibling" instead
  of "-live sibling."

**Finding 10: ADR 0024 README entry still says "`with_node(&Node)` is
the canonical entry point on phase-9.5 `-live` wrappers"**

- Lines 126-128: "`with_node(&Node)` is the canonical multi-family
  adapter-sharing entry point on phase-9.5 `-live` wrappers."
- Both the `-live` suffix (retired by ADR 0032) and the description of
  `with_node` on the client crate (moved to `Node::start_X` by ADR 0025)
  are stale.
- Severity: **drift** (both the suffix and the constructor location are
  wrong against the current codebase)
- Resolution: update to: "`Node::start_X` is the canonical Node-bound
  entry point for `-blocking` clients (ADR 0025 moved the constructor
  from the client crate to Node; ADR 0032 renamed `-live` to
  `-blocking`)."

---

### docs/decisions/0033-msrv-1.85-for-edition-2024.md

**Finding 11: Consequences section contains an outside-repo path**

- Line 79: "DREAM (`~/projects/dreamvm/`) adopts the same 1.85 floor;
  its workspace Cargo.toml was scaffolded with the corrected version."
- `~/projects/dreamvm/` is an outside-repo path per the
  no-outside-repo-paths discipline (memory entry). Committed docs must
  not point into sibling-repo or scratch paths.
- The amended section (at the top of the ADR, lines 1-38) does not
  contain this reference; it is confined to the original Consequences
  block.
- Severity: **discipline** (outside-repo path in a committed ADR)
- Resolution: replace "DREAM (`~/projects/dreamvm/`) adopts the same
  1.85 floor..." with "The DREAM companion workspace adopts the same
  floor." No file path needed.

---

## Documents with no findings

- `docs/decisions/0001` -- No drift. Layer rule is accurately described.
- `docs/decisions/0003` through `0016` -- No drift. All crate names and
  ADR references resolve. No outside-repo paths. No forward-looking
  language on shipped work.
- `docs/decisions/0018` through `0021` -- No drift.
- `docs/decisions/0023` -- ADR body accurately summarised; stale
  description is in the README index (Finding 7).
- `docs/decisions/0026`, `0027` -- No drift.
- `docs/decisions/0035` -- No drift. Both update sections correctly
  describe the shipped state, including the tokio retrofit.
- `docs/decisions/0036` -- No drift.
- `docs/process/loop.md` -- No drift. The Q9 framing for buildout commit
  shape is current. No outside-repo paths. No phantom crates.
- `docs/process/bootstrap.md` -- No drift. MSRV correctly named as 1.88.
  The `erly-` / `erly-` reference is a deliberate forward-looking split
  direction documented identically in `docs/design/00-overview.md`, not
  a copy artifact.
- `docs/process/periodic-audit.md` -- No drift. The axis list is current.
  Axis-7 correctly notes the 174-basename sweep as done. Axis-3 notes the
  encode-oracle sweep as done. No phantom crates.
- `docs/upstream-footguns.md` -- No findings. All crate names resolve.
  Sibling-project mentions (`rizer-callgraph`, `rizer-explorer`) are
  project names, not file paths. No phantom crates. All mitigation
  citations resolve.
- `docs/upstream-issues.md` -- No findings. All five entries are
  clearly status-labelled. `noted` entries are honest about not yet
  being filed. No crate names or ADR citations that could drift.

---

## Summary

- Documents with drift: 6 (`0002`, `0017`, `0022`, `0024`, `0025`,
  `0033`, `0034`, `README.md`)
- Documents clean: 12
- Total findings: 11
  - discipline (outside-repo path): 1 (Finding 11)
  - drift (stale suffix post-ADR-0032 rename): 5 (Findings 2, 3, 4, 5, 9, 10)
  - drift (forward-looking language on shipped work): 2 (Findings 6)
  - drift (phantom crate): 1 (Finding 1)
  - drift (superseded mechanism described as current): 2 (Findings 7, 8)

Note: Findings 9 and 10 are sub-items under README.md, giving a raw
finding count of 11 across those 8 docs.

## Immediate-fix flags

None rise to the "actively harmful to a tool builder" level that
batch 3 Finding 6 (walkthrough "not buildable today" banner) did.
Finding 7 (README ADR 0023 description of removed types) is the
most likely to mislead an implementer searching for `SpawnHandler`
in the codebase and finding nothing.

## Cross-cutting patterns observed

1. **ADR 0032's `-live` -> `-blocking` rename did not sweep all ADR
   bodies.** Findings 2, 3, 4, 5, 9, and 10 all trace to the same
   root: the rename pass updated crate names and scope docs, but left
   stale suffix language in several ADR bodies and the README index.
   The six findings resolve in a single coordinated sweep of the
   affected ADR prose.

2. **The phantom `erly-iff` crate continues to propagate.** Batch 2
   Finding 14 (concurrency-direction.md), batch 3 Finding 9
   (glossary.md), and now Finding 1 (ADR 0002) each trace to the same
   original design-vocabulary document. When the fix batch lands, all
   three sites should be updated together per ADR 0011.

3. **ADR bodies preserve design-time rationale without distinguishing
   "this was the situation then" from "this is the situation now."**
   Finding 6 (ADR 0034 host fleet "not built yet") is the canonical
   example: the "why now is cheap" argument was load-bearing at
   decision time and remains historically accurate, but reads as a
   false present-tense claim now that the fleet has shipped. A
   lightweight past-tense annotation ("This work has shipped. The
   rationale above was accurate at decision time.") would preserve
   the historical record without misleading a fresh reader.
