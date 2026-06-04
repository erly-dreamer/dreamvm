# Cross-crate prose / by-design drift -- axis-2 batch 2, 2026-06

## Methodology

Same methodology as batch 1. Read each target document end-to-end
noting: stale code citations; stale ADR references; stale cross-crate
references (renamed/deleted crates); forward-looking framing for
shipped work; outside-repo path references; patterns described that
the code no longer follows. Spot-checked specific code and crate
claims against source files. Did NOT re-sweep scope-doc-vs-code
drift -- that is axis-1's territory.

Documents covered:

- `docs/stewardship/triage.md`
- `docs/stewardship/multi-otp-fixtures.md`
- `docs/stewardship/ecosystem-citizenship.md`
- `docs/stewardship/substrate-conformance.md`
- `docs/stewardship/simplicity.md`
- `docs/stewardship/trust-model.md`
- `docs/design/00-overview.md`
- `docs/design/01-architecture.md`
- `docs/design/02-roadmap.md` (entire doc)
- `docs/design/03-axes-of-growth.md`
- `docs/design/06-concurrency-direction.md`
- `docs/design/07-concurrency-patterns.md`
- `docs/decisions/0028-0032` (status check only; referenced
  throughout batch 2 docs)

## Findings

### docs/design/00-overview.md

**Finding 1: Tier 2-3 section labels multiple crates as
"(anticipated)" that are all `ready (v0.1)`**

- Lines 113-131: `erly-source`, `erly-gleam-cache`, `erly-project`,
  `erly-app-resource`, `erly-crashdump`, `erly-trace-events`, and
  `erly-core-erlang` each appear with the `(anticipated)` qualifier.
- All seven are `Status: ready (v0.1)` per their scope docs and
  exist in `crates/`.
- Severity: **drift** (forward-looking labels on fully shipped crates)
- Resolution: remove the `(anticipated)` qualifier from each entry
  in the tier sketch. The tier sketch is orientation, not a release
  tracker; dropped qualifiers let the roadmap table carry the status.

**Finding 2: "Order of work" section says `erly-types` is "deferred
until a second consumer materialises" -- shipped**

- Lines 165-166: "Land only when an analyzer consumer demands them.
  `erly-types` is deferred until a second consumer materialises."
- `erly-types` is `Status: ready (v0.1)` and exists in `crates/`.
  The roadmap (line 559) confirms it.
- Severity: **drift** (deferred framing on a shipped crate)
- Resolution: update the "Order of work" summary to note that
  `erly-types`, `erly-spec-lower`, and `erly-types-stdlib` all
  shipped (phase 10 partial); the deferred trigger is now items
  past `erly-types-stdlib` (the `erly-ir` / inference tier), not
  `erly-types` itself.

---

### docs/design/01-architecture.md

**Finding 3: Layer diagram marks multiple shipped crates as
"(anticipated)"**

- Lines 120-131: The `(anticipated; tool-builder test applies...)` block
  names `erly-behaviours`, `erly-edoc`, `erly-exdoc`,
  `erly-project-lock`, `erly-ets-snapshot`, and `erly-elixir-ast`
  as anticipated.
- `erly-behaviours`, `erly-edoc`, `erly-exdoc`, `erly-project-lock`,
  and `erly-ets-snapshot` are all `Status: ready`. The `erly-elixir-ast`
  name was split into `erly-elixir-quoted` (source-text) and
  `erly-elixir-dbgi` (compiled), both `Status: ready`.
- Severity: **drift** (anticipated block applies to shipped crates;
  `erly-elixir-ast` name is stale)
- Resolution: remove the `(anticipated)` block wrapper from the
  diagram, update `erly-elixir-ast` to `erly-elixir-quoted +
  erly-elixir-dbgi`.

**Finding 4: Layer diagram mentions `erly-profiling` which does not
exist**

- Line 107: `erly-config erly-profiling erly-dets` lists
  `erly-profiling` as a layer 2-3 crate.
- `erly-profiling` does not exist in `crates/` and has no scope doc.
  The profiling functionality landed as separate crates: `erly-fprof`,
  `erly-eprof`, `erly-cprof`, `erly-msacc`.
- Severity: **stale crate name** (phantom crate in the architecture
  diagram)
- Resolution: replace `erly-profiling` with the four actual profiling
  crates or an ellipsis (`erly-fprof erly-eprof erly-cprof ...`).

**Finding 5: Static analysis flow diagram says `erly-types` and
analysis crates are "deferred to second consumer demands them" --
stale**

- Lines 155-157: "The `erly-types` and analysis crates are deferred to
  'second consumer demands them'; `erly-types` is a standalone crate
  once a second consumer appears."
- `erly-types` shipped. Same drift as Finding 2.
- Severity: **drift** (same root as Finding 2; stated here separately
  because it is in a different document)
- Resolution: update to note `erly-types` / `erly-spec-lower` /
  `erly-types-stdlib` shipped; the deferred tier is `erly-ir` and
  above (trigger: a concrete analyser consumer).

---

### docs/design/02-roadmap.md

**Finding 6: Wave 4 "Remaining" list includes `erly-cover-tokio` and
`erly-eprof-tokio`, both of which are `ready (v0.1)` per the
at-a-glance table**

- Lines 837-838: "Remaining: `erly-statistics-tokio`, `erly-cover-tokio`,
  `erly-eprof-tokio`."
- The at-a-glance table (lines 489 and 542) marks both
  `erly-cover-tokio` and `erly-eprof-tokio` as `ready (v0.1)`.
  Both crates exist in `crates/`.
- `erly-statistics-tokio` does not exist (there is no
  `erly-statistics` codec crate and no scope doc for it); this
  entry has no basis.
- Severity: **drift** (two crates still listed as remaining that
  have shipped; one phantom crate)
- Resolution: remove `erly-cover-tokio` and `erly-eprof-tokio` from
  the Remaining list; investigate and remove `erly-statistics-tokio`
  (no codec crate, no scope doc -- unclear what this referred to).

**Finding 7: Wave 6 (`erly-node-tokio` rewrite) section uses
forward-looking language for already-shipped work**

- Lines 889-895: "Tokio implementation of the Mode-A / Mode-B /
  Mode-C Rust-side BEAM node. **This is a rewrite, not a port**: ...
  requires either `Arc<Mutex<NodeCore>>` or the actor pattern.
  Choice made against the API surface settled in Wave 5."
- `erly-node-tokio` is `Status: ready (v0.1)`. The choice was made:
  `Arc<tokio::sync::Mutex<NodeCore>>` (confirmed in scope doc).
  Host tier 1 (both blocking and tokio) is also fully shipped.
- Severity: **drift** (forward-looking wave description for fully
  shipped work; parallels batch 1 Finding 2)
- Resolution: update Wave 6 to past tense noting the crate shipped
  using `Arc<Mutex<NodeCore>>`, and mark the wave complete. Same
  applies to Wave 7 (both `erly-genserver-tokio` and
  `erly-supervisor-host-tokio` are `ready`).

**Finding 8: `erly_companion` (Erlang lib) at-a-glance row shows
`anticipated` in the Foundations laid table but `ready (v0.1)` in
the Foundation buildout table**

- Line 472: `| erly_companion (Erlang lib) | -- | 5 | anticipated |`
  (in the Foundations laid / per-crate at-a-glance table)
- Line 81: `| erly_companion (Erlang lib) | -- | 2 | ready (v0.1)
  | (peer-side .erl source shipped via erly-companion-beams) |`
  (in the Foundation buildout at-a-glance table)
- `erly-companion-beams` is `Status: ready` and contains
  `companion/erly_companion.erl`. The `erly_companion` Erlang lib
  ships via `erly-companion-beams`; the Foundations-laid row should
  match the Foundation-buildout row.
- Severity: **drift** (inconsistent status between two tables for
  the same entity in the same doc)
- Resolution: update the Foundations laid at-a-glance row to
  `ready (v0.1)` with the same parenthetical as the buildout row.

**Finding 9: Open question 3 ("Async adapter shape") is resolved --
`AsyncAdapter` / `LocalAsyncAdapter` shipped**

- Lines 688-690: "**Async adapter shape.** Single `AsyncAdapter`
  re-exported from `erly-erldist` versus a separate async trait
  family. Decide if and when an async consumer materialises."
- `erly-erldist::async_adapter` defines `LocalAsyncAdapter` (via
  `trait-variant`) and exports `AsyncAdapter` publicly. The shape
  described in the question ("single `AsyncAdapter` re-exported from
  `erly-erldist`") was the chosen approach. Multiple tokio-tier
  clients now consume it.
- Severity: **drift** (open question sitting open on a resolved
  decision)
- Resolution: strike through or remove question 3 and add it to
  the "Resolved" section with a one-line note: "resolved: single
  `AsyncAdapter` / `LocalAsyncAdapter` pair in `erly-erldist` per
  the approach described in ADR 0028."

---

### docs/design/06-concurrency-direction.md

**Finding 10: "Stewardship updates required" section references a
non-existent `updates/stewardship-and-scope-updates.md`**

- Line 1006: "See `updates/stewardship-and-scope-updates.md` for
  the full list."
- This file does not exist in the repository (`find docs/ -name
  "stewardship-and-scope-updates.md"` returns empty). The updates
  it described were done before or as part of the strategy landing.
- Severity: **stale cross-doc reference** (dead link in the
  strategy doc)
- Resolution: remove the reference; the headline items immediately
  following the pointer are themselves the list. Replace the
  pointer sentence with "The key changes:" and keep the list.

**Finding 11: `-live` rename sweep section references a non-existent
`sweep/rename-and-async-buildout.md`**

- Line 666-667: "See ADR 0032 for the full convention and
  `sweep/rename-and-async-buildout.md` for the execution plan."
- `sweep/rename-and-async-buildout.md` does not exist (the plan
  lives at `docs/process/concurrency-buildout-plan.md`). The
  sweep is also complete (no `-live` crates remain).
- Severity: **stale cross-doc reference** + **drift** (sweep is
  done; plan doc path is wrong)
- Resolution: update the sentence to note the rename sweep is
  complete; remove or replace the stale path reference with
  `docs/process/concurrency-buildout-plan.md` if the historical
  record is wanted.

**Finding 12: "Initial set" of host crates uses base names without
runtime suffixes for crates that shipped with `-{core,blocking,tokio}`
triplets -- misleading framing**

- Lines 683-710: The list describes `erly-pg-host`,
  `erly-global-host`, `erly-supervisor-host`, `erly-genserver`,
  `erly-code-host`, `erly-erpc-host`, and `erly-io-host` as
  singular crates. All of these shipped as `-{core,blocking,tokio}`
  triplets (e.g., `erly-pg-host-{core,blocking,tokio}`).
  `erly-genserver` shipped as `erly-genserver-{core,blocking,tokio}`.
- Line 730 says "A future `erly-pg-host` would depend on ..." --
  `erly-pg-host-blocking` and `erly-pg-host-tokio` are both
  `Status: ready`.
- Severity: **drift** (the planning names differ from the shipped
  crate names; "a future erly-pg-host" is past tense)
- Resolution: update the "Initial set" list to use the actual
  shipped names (`erly-pg-host-{core,blocking,tokio}` etc.); fix
  "A future erly-pg-host would depend on" to past tense naming the
  actual dependency from the shipped crate.

**Finding 13: "erly-node-tokio is a rewrite" section presents the
ownership-model choice as open -- already resolved**

- Lines 971-999: The section says "The tokio sibling cannot be a
  mechanical translation. The ownership model needs redesign:
  Option A (`Arc<Mutex>`) vs Option B (actor pattern). The right
  choice surfaces with the host-tier-1 buildout..."
- `erly-node-tokio` is `Status: ready (v0.1)` and uses
  `Arc<tokio::sync::Mutex<NodeCore>>` (Option A). The host-tier-1
  buildout is complete. This is the same class of drift as batch 1
  Findings 2 and 12.
- Severity: **drift** (open-choice framing on a resolved decision)
- Resolution: update the section to state that `Arc<Mutex<NodeCore>>`
  was chosen and the crate shipped; note the reasoning briefly
  (simpler to audit, acceptable contention profile at the node's
  call granularity). The "is a rewrite, not a port" warning in the
  open-questions block (line 1091) has the same staleness; fix both
  together.

**Finding 14: `erly-iff` cited as a foundation crate -- not a
workspace crate**

- Lines 144, 178: The tier table and architecture diagram both cite
  `erly-iff` as a foundation-tier crate alongside `erly-etf` and
  `erly-symbols`.
- `erly-iff` does not exist as a standalone crate. IFF parsing is
  implemented as the `iff` module inside `erly-beam-format` (confirmed
  in `crates/erly-beam-format/src/lib.rs`). It is not in the workspace
  `Cargo.toml` or the layer map.
- Severity: **stale crate name** (phantom crate in the tier diagram;
  may mislead implementors)
- Resolution: replace `erly-iff` with `erly-beam-format` (which
  contains the IFF logic) or omit it from the foundation tier list
  if the intent was to call out a separate crate.

**Finding 15: `erly-dist-pool-tokio-local` listed as shipping "in
Wave 3" in the "Shipped in v0.1, NOT deferred" section, but deferred
in Wave 10 of the roadmap and does not exist**

- Lines 1057-1062 (06-concurrency-direction.md): "**Single-threaded
  async pool** (`erly-dist-pool-tokio-local`): ships in Wave 3
  alongside `erly-dist-pool-tokio`."
- `docs/design/02-roadmap.md` line 822: lists it as "(deferred; see
  Wave 10)" with trigger "consumer needs `LocalSet` / per-core
  architecture."
- The crate does not exist in `crates/`. The "Shipped in v0.1, NOT
  deferred" section is therefore wrong about this item.
- Severity: **drift** (conflicting claims within the same wave plan;
  the crate is deferred, not shipped)
- Resolution: remove `erly-dist-pool-tokio-local` from the "Shipped
  in v0.1, NOT deferred" list in `06-concurrency-direction.md`; it
  belongs in Wave 10 deferred as the roadmap correctly states.

**Finding 16: "Layer position" subsection says host crates are
"inherently `erly-node-blocking`-bound" -- superseded by ADR 0034**

- Line 715: "`erly-X-host` crates are inherently
  `erly-node-blocking`-bound (or `-tokio`)."
- ADR 0034 (accepted) made host crates generic over `NodeSubstrate`.
  Confirmed in code: `erly-pg-host-core/src/lib.rs` uses
  `PgHost<M>` generic over `NodeSubstrate`. The crates are not
  node-bound; they are substrate-generic.
- Severity: **drift** (the design statement contradicts the shipped
  implementation)
- Resolution: update to "generic over a `NodeSubstrate` impl (ADR
  0034); `erly-node-blocking` and `erly-node-tokio` are the two
  standard implementors."

**Finding 17: "Architecture doc will be updated alongside the rename
pass" -- the pass is done**

- Lines 199-200: "The architecture doc
  (`docs/design/01-architecture.md`) will be updated alongside the
  rename pass to reflect this."
- The rename pass (Wave 1) is complete; the architecture doc now has
  a "Runtime axis (added by ADR 0028)" section (line 246). The
  forward-looking statement is a stale note from when the strategy
  doc was written.
- Severity: **cosmetic drift** (a planning note that outlived its
  purpose)
- Resolution: remove the sentence; it has no durable value once the
  pass is done.

---

### docs/design/07-concurrency-patterns.md

**Finding 18: Pattern G "Status" note says `erly-dist-pool-tokio-local`
"ships in Wave 3 of the buildout" -- deferred, not shipped**

- Lines 331-333: "**Status**: `erly-dist-pool-tokio-local` ships
  alongside `erly-dist-pool-tokio` in Wave 3 of the buildout."
- As established in Finding 15, `erly-dist-pool-tokio-local` is
  deferred (Wave 10) with a consumer trigger; it does not exist.
- Severity: **drift** (a consumer reading Pattern G would conclude
  the pool variant is available)
- Resolution: update the Status note to "**Status**: deferred.
  `erly-dist-pool-tokio-local` is in Wave 10 with trigger: a consumer
  requiring `LocalSet` / per-core architecture. Pattern G consumers
  can use Pattern C with a current-thread runtime and `LocalSet`
  manually until then."

---

### docs/decisions/0028-0032 (status checks)

**Finding 19: ADRs 0028, 0029, 0031, 0032 still have `Status:
Proposed` despite the strategy being shipped**

- ADR 0028 (async runtime strategy): `Status: Proposed`
- ADR 0029 (capability crate triplet): `Status: Proposed`
- ADR 0031 (host crates): `Status: Proposed (amended by ADR 0034)`
- ADR 0032 (naming convention): `Status: Proposed`
- ADR 0030 (blocking pool): `Status: Partially implemented`
- All four strategies are fully implemented. The workspace has dozens
  of `-blocking` and `-tokio` siblings per ADR 0029, the `-host`
  crates per ADR 0031, the naming per ADR 0032, and tokio adoption
  at the correct tiers per ADR 0028. ADR 0030's waker mechanism is
  in `erly-dist-pool-blocking` (`ready (v0.1)`).
- The CLAUDE.md reading-order section describes these ADRs as covering
  "the concurrency direction" which implies they are accepted
  decisions. Retaining `Proposed` or `Partially implemented` status
  contradicts the shipped reality.
- Severity: **drift** (four load-bearing ADRs whose implementation
  is complete still carry Proposed / Partially-implemented status)
- Resolution: flip ADR 0028, 0029, 0031, 0032 to `Accepted`; flip
  ADR 0030 to `Accepted` (waker design shipped; the pool is
  `ready (v0.1)`). Note the implementation date on each if the
  format uses it.

---

### docs/stewardship/triage.md

No findings. All ADR references resolve (0002, 0003, 0004, 0005,
0007, 0008, 0028, 0029, 0030, 0031, 0032). The routing rules are
abstract enough not to drift with crate names. No crate names cited.
No outside-repo paths.

---

### docs/stewardship/multi-otp-fixtures.md

No findings. No crate names cited by crate path. The xtask commands
(`gen-<crate>-fixtures`, `gen-<crate>-oracle`) are template
references, not specific crate names; no drift risk. No ADR
citations. No outside-repo paths.

---

### docs/stewardship/ecosystem-citizenship.md

No findings. No crate names beyond abstract policy examples. No ADR
citations. No outside-repo paths.

---

### docs/stewardship/substrate-conformance.md

No findings. The ADR 0034 reference resolves; ADR 0008 and
`test-discipline.md` references resolve. The crate names cited
(`erly-node-substrate-conformance`, `erly-node-blocking`,
`erly-node-tokio`) all exist and are `Status: ready`. The "DREAM
post-v0.5" forward reference is appropriately framed as a future
implementor -- not a stale anticipation. Coverage count (27 pinned
scenarios; 24 cited rules) is in the scope doc, not this doc; no
drift risk here.

---

### docs/stewardship/simplicity.md

No findings. ADR citations (0004, 0007, 0009, 0017, 0029) all
resolve and the cited crate names in the outbound-queue example
(`erly-anchor`, `erly-cluster`, `erly-otp-harness`) all exist.
The `VecDeque`-based outbound-queue pattern is consistent with
`crates/erly-rpc/src/state.rs` (confirmed: `outbound:
VecDeque<DistMessage>` is present). No outside-repo paths.

---

### docs/stewardship/trust-model.md

No findings. Crate names cited (`erly-beam-format`, `erly-etf`,
`erly-cookie`, `erly-epmd`, `erly-erldist`, `erly-rpc`) all exist.
The `roadmap/shared-service-mode.md` forward reference is a
deliberate future direction, not a stale anticipation. No ADR
citations. No outside-repo paths. The host-crate section correctly
describes the host-crate trust model with no node-substrate drift.

---

### docs/design/03-axes-of-growth.md

No findings. The axis descriptions are abstract enough not to drift
with crate names. Concrete examples cited (`erly-types`, `erly-etf`,
`erly-beam-format`, `erly-symbols`, `erly-cookie`, `erly-erl-ast`)
all exist. ADR 0004 reference resolves. The "Substrate observation
(Wave 5)" aside about mutation testing correctly qualifies itself as
a non-roadmap observation. No outside-repo paths.

---

## Summary

- Documents clean: 7 (triage.md, multi-otp-fixtures.md,
  ecosystem-citizenship.md, substrate-conformance.md, simplicity.md,
  trust-model.md, 03-axes-of-growth.md)
- Documents with drift: 5 (00-overview.md, 01-architecture.md,
  02-roadmap.md, 06-concurrency-direction.md,
  07-concurrency-patterns.md)
- ADR status drift: 5 ADRs (0028-0032, Finding 19)
- Total findings: 19
  - drift (forward-looking language on shipped work): 9 (Findings
    1, 2, 3, 5, 7, 9, 13, 17, 18)
  - drift (inconsistency within the same doc): 2 (Findings 8, 15)
  - stale crate name (phantom / renamed): 3 (Findings 4, 12, 14)
  - stale cross-doc reference (dead link): 2 (Findings 10, 11)
  - drift (ADR status not updated after implementation): 1
    (Finding 19, covering 5 ADRs)
  - drift (design statement contradicts shipped impl): 2 (Findings
    6, 16)

## Cross-cutting patterns observed

1. **The concurrency-direction docs were written as a planning
   artefact and not retrospectively updated.** Findings 10-18 share
   the same root: `06-concurrency-direction.md` and
   `07-concurrency-patterns.md` were authored as forward-looking
   strategy docs and landed largely as-is. Once the strategy shipped
   (Waves 1-9), the planning language became drift. A single
   "strategy retrospective" pass -- converting "will", "is a
   rewrite", "ships in Wave 3", "future `erly-pg-host`", "are
   inherently node-bound", "see `updates/...`" to past tense --
   would close most of these.

2. **ADR status drift is a consequence of the same pattern.**
   ADRs 0028-0032 were filed as `Proposed` when the strategy landed;
   nobody flipped them to `Accepted` once the crates shipped. The
   project treats them as accepted (CLAUDE.md describes them as
   defining the concurrency direction), but the status line says
   otherwise.

3. **"Anticipated" qualifiers in layer diagrams age poorly.** Three
   findings (1, 3, 5) trace to the same shape: a tier sketch or
   layer diagram annotated with `(anticipated)` labels that were
   never removed when the crates shipped. A grep for `anticipated`
   in `docs/design/` at session start is a cheap early-warning
   check.

4. **Cross-document consistency for in-progress items is hard.**
   Finding 8 (`erly_companion` status disagreeing between two tables
   in the same doc) and Findings 6/15 (crates listed as remaining or
   shipping that have shipped or are deferred) show that a doc with
   two status-tracking tables in it will eventually diverge. The
   roadmap's `at-a-glance` table is the canonical tracker; the prose
   "Wave N" sections should point at it, not maintain a parallel
   status.
