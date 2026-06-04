# Cross-crate prose / by-design drift -- axis-2 batch 1, 2026-06

## Methodology

Read each target document end-to-end noting every claim that could
have drifted: ADR citations (verify the ADR exists and its current
status); crate name references (verify the crate exists and its
status); "currently anticipated", "the choice will be made", and
"next" language that implies future work (verify whether that work
has now shipped); cross-doc references (verify the target doc/section
still exists); and outside-repo paths in committed docs (per the
no-outside-repo-paths discipline in memory). Spot-checked specific
code claims against source when the claim named a concrete type or
file. Did NOT re-sweep scope-doc-vs-code drift -- that is axis-1's
territory.

Documents covered:

- `docs/by-design.md` (entire file)
- `docs/stewardship/scope-and-completeness.md`
- `docs/stewardship/test-discipline.md`
- `docs/stewardship/resilience.md`
- `docs/stewardship/performance-bar.md`
- `docs/process/loop.md`
- `docs/process/bootstrap.md`
- `docs/process/periodic-audit.md`
- `CLAUDE.md`
- Spot checks: `docs/crates/erly-erldist.md`,
  `docs/crates/erly-cprof-blocking.md`,
  `docs/crates/erly-beam-format.md` (cross-crate reference
  sections only)

## Findings

### docs/by-design.md

**Finding 1: `~/audits/erly/false-positives.md` outside-repo path
cited twice**

- Lines 1608-1609 and 1665-1666 both cite
  `~/audits/erly/false-positives.md` as a reference for the
  `NodeDownReason` and function-subtyping entries.
- The no-outside-repo-paths discipline (memory entry) prohibits
  committed docs from pointing into outside-repo files. Naming a
  sibling project is fine; pointing into it is not; an audit
  directory at `~/audits/` is an ephemeral artifact with no path
  stable across machines.
- Both occurrences serve as "we declined this audit finding"
  cross-references. The correct form is to describe the decision
  ("audit finding declined; reasoning recorded in this entry")
  without the path.
- Severity: **discipline** (outside-repo path in committed doc)
- Resolution: remove or replace with prose description; e.g. "the
  audit finding declining `ConnectionSetupFailed` was reviewed and
  declined; rationale above" -- the entry itself already carries
  the full rationale, so the external cite is redundant.

**Finding 2: "erly-node-tokio rewrite" entry says "the choice is made
during the host-tier-1 buildout" -- already resolved**

- Entry "Why is `erly-node-tokio` a rewrite...", lines 1460-1464:
  "Neither is a syntactic port; both require redesigning the node's
  internal architecture. The choice is made during the host-tier-1
  buildout, which stabilises the Node API on blocking first."
- `erly-node-tokio` is `Status: ready (v0.1)` and uses
  `Arc<tokio::sync::Mutex<NodeCore>>` (confirmed in
  `crates/erly-node-tokio/src/core.rs` line 3). The choice was
  made; the buildout shipped.
- The entry reads as if the decision is future work, but it is past.
- Severity: **drift** (forward-looking language on a shipped
  decision)
- Resolution: amend the entry to say which model was chosen
  (`Arc<Mutex<NodeCore>>` -- straight ownership translation) and
  that the rewrite shipped. "Detail in ADR 0028" remains correct.

**Finding 3: `erly-node-blocking` "chunked buildout" entry lists
`erly-cover-blocking` and `erly-cluster-mutate` as "currently
anticipated" future large buildouts -- both have shipped**

- Entry "Why does `erly-node-blocking` ship as multiple chunks...",
  lines 1368-1374: "the two currently anticipated are
  `erly-cover-blocking` (Wave 5; ...) and the planned post-Wave-5
  `erly-cluster-mutate`".
- `erly-cover-blocking` is `Status: ready (v0.1)`; `erly-cluster-
  mutate` is `Status: ready`. Both crates exist with full
  implementations.
- Severity: **drift** (both named as anticipated but already shipped)
- Resolution: update the sentence to past tense noting both
  subsequently shipped, or trim the list to only the principle
  (the trigger for chunking) without naming future examples.

**Finding 4: `NodeSubstrate` seam entry says "`pg-host` next" --
already shipped**

- Entry "What does the `NodeSubstrate` seam abstract...", line 920:
  "`file-host`, `code-host` done; `pg-host` next".
- `erly-pg-host-core` is `Status: ready`. The retrofit is complete.
- Severity: **drift** (stale "in-progress" marker)
- Resolution: update to "`file-host`, `code-host`, `pg-host` done"
  and remove the "next" marker, or reframe around the full set of
  retrofitted hosts.

**Finding 5: `erpc-host` entry counts "four host-crate retrofits
before erpc-host (genserver, pg, file, code)" -- `global` was also
retrofitted before erpc**

- Entry "Why did `erly-erpc-host` require a new spawn-request
  seam...", line 1252: "The four host-crate retrofits before
  erpc-host (genserver, pg, file, code)".
- `erly-global-host-core` is `Status: ready` and its commit
  (`b880c37e feat(erly-global-host-...): extract -core, tokio
  parity`) lands before the ADR-0035 commit
  (`c4c61752 feat(erly-{node-substrate,...,erpc-host-blocking}):
  event-based spawn seam`). So global was also retrofitted before
  erpc-host.
- Severity: **cosmetic** (count is wrong; the narrative principle
  is correct)
- Resolution: change "four" to "five" and add "global" to the list,
  or rephrase to avoid the count.

**Finding 6: ADR 0023 description in CLAUDE.md's reading-order
section refers to the now-removed `SpawnHandler` API**

*(See CLAUDE.md Finding 1 below -- the same drift appears in
`docs/by-design.md`'s ADR inline-description paragraph. Not a
direct reference in by-design.md itself; tracked under CLAUDE.md.)*

---

### docs/process/bootstrap.md

**Finding 7: "Current state" section describes the concurrency-
direction wave as future work -- nearly all waves complete**

- Lines 20-43 frame the concurrency buildout as "The next major
  buildout": naming sweep, async adapter tier, async pool, async
  capability clients, host tier 1, `erly-node-tokio` rewrite,
  host tier 1 (tokio), host tiers 2-3.
- Actual state: all wave-1 through wave-4 crates are `Status:
  ready` or `ready (v0.1)`. `erly-node-tokio` is `ready (v0.1)`.
  `erly-dist-pool-tokio` is the only in-progress item
  (`Status: in progress`). Wave-5 host fleet is largely shipped
  (`erly-genserver-blocking`, `erly-supervisor-host-blocking`,
  `erly-pg-host-core`, `erly-file-host-core`, `erly-code-host-core`,
  `erly-global-host-core`, `erly-erpc-host-blocking` -- all ready).
- The entire "Current state" section is stale forward-looking
  framing for work that has shipped.
- Severity: **drift** (significant; a fresh agent reading this
  section would plan work that is already done)
- Resolution: rewrite "Current state" to reflect the actual
  shipped state: foundation tier complete + ready, concurrency
  waves largely complete, `erly-dist-pool-tokio` in-progress,
  periodic-audit sweeps as the current primary activity.

**Finding 8: "First implementation steps" section describes the
`-live` rename sweep as "Likely... the head of the queue"**

- Lines 151-164 describe picking a `-live` crate and renaming it
  as the "likely" first action. No `-live` crates remain in the
  workspace (`ls crates/ | grep '\-live'` returns empty).
- This section is completely stale; the rename sweep is done.
- Severity: **drift** (a fresh agent would waste a session
  attempting a rename that has already been completed)
- Resolution: replace "First implementation steps" guidance with
  the current actual entry point: check `plan.md` *Now* (currently
  "No active Now item -- pull from backlog.md"); or trim the section
  to just "Check `plan.md` *Now* first; the literal next action
  depends on what's in the queue."

**Finding 9: ADR range cited as "ADRs 0001 through 0021"**

- Line 138: "- `docs/decisions/` -- ADRs 0001 through 0021.
  `README.md` indexes them."
- ADRs now extend through 0036 (0033 MSRV, 0034 NodeSubstrate
  seam, 0035 inbound spawn-request seam, 0036 host-crate oracle
  carve-out). The cited range is 15 ADRs short.
- Severity: **drift** (a reader would not know to look for ADRs
  beyond 0021)
- Resolution: update to "ADRs 0001 through 0036" or replace with
  "see `README.md` for the full list."

---

### CLAUDE.md

**Finding 10: ADR range described as "ADRs 0001-0027 are the
current set" -- misses ADRs 0033-0036**

- Lines 323-325: "ADRs 0001-0027 are the current set" followed by
  inline descriptions of ADRs up through 0032 ("ADRs 0028 through
  0032 cover the concurrency direction").
- ADRs 0033 (MSRV 1.88), 0034 (NodeSubstrate seam), 0035 (inbound
  spawn-request seam), and 0036 (host-crate oracle carve-out) exist
  and are accepted. All four are load-bearing decisions that affect
  active crate development.
- Severity: **drift** (an agent using CLAUDE.md as its ADR
  reference will miss four significant decisions)
- Resolution: extend the inline list to include 0033 (MSRV bump to
  1.85, amended to 1.88), 0034 (NodeSubstrate seam), 0035 (inbound
  spawn-request seam), and 0036 (host-crate oracle carve-out).

**Finding 11: ADR 0023 described as establishing the pattern for
`SpawnHandler` -- the `SpawnHandler` API was removed by ADR 0035**

- Lines 345-348: "0023 establishes the consumer-controlled
  deferred-reply pattern for `erly-node-blocking`'s `SpawnHandler`
  (erly-node-blocking owns no executor; consumers compose with
  whatever runtime / thread pool they already use)".
- ADR 0035 removed `SpawnHandler` / `SpawnDecision` / the
  `NodeConfig::spawn_handler` install. The ADR 0035 text notes
  "ADR 0023's *principle* stands... only its `NodeReplyHandle`
  *mechanism* is superseded by the event model."
- ADR 0023 still says `Status: Accepted` without noting the
  mechanism supersession.
- Severity: **drift** (SpawnHandler no longer exists; describing
  ADR 0023 as its origin confuses anyone searching for where that
  API comes from)
- Resolution: update ADR 0023's description to: "establishes the
  consumer-controlled deferred-reply principle; the original
  `SpawnHandler`/`NodeReplyHandle` mechanism was superseded by ADR
  0035's event model -- the principle (no executor in the node)
  stands." Also update ADR 0023's own Status line to note the
  mechanism supersession.

**Finding 12: "Treating `erly-node-tokio` as a port" pitfall says
"the choice surfaces during the host-tier-1 buildout" -- already
resolved**

- Lines 590-593: "The choice surfaces during the host-tier-1
  buildout (which stabilises the API surface on blocking first).
  Sequencing per ADR 0028."
- `erly-node-tokio` shipped as `Status: ready (v0.1)` using
  `Arc<tokio::sync::Mutex<NodeCore>>`. The choice is made and the
  crate is done.
- The pitfall entry remains useful (warn against treating it as a
  port) but the forward-looking "choice surfaces" framing is stale.
- Severity: **drift** (minor; the pitfall's core message is still
  valid, but a reader might wonder if the node is still pre-choice)
- Resolution: update to: "The choice was made: `Arc<tokio::sync::
  Mutex<NodeCore>>` -- straight ownership translation with a per-
  drive-loop lock acquire. (The actor pattern was considered and
  declined for the same reason.) Detail in ADR 0028."

---

### docs/stewardship/scope-and-completeness.md

No findings. ADR citations (ADR 0005, ADR 0007, ADR 0009) resolve
correctly. Crate names cited (`erly-cprof-blocking`, `erly-cprof`,
`erly-trace-blocking`, `erly-cprof`, `erly-eprof`) all exist. The
exemplar deferrals (`erly-net-kernel::nodes_info/0`,
`erly-supervisor::which_child/2`) are genuinely still deferred with
valid engineering reasons. The counter-example (`erly-fprof-blocking`
`{procs, PidSpec}` deferral that was promoted) matches history.

---

### docs/stewardship/test-discipline.md

No findings. All crate names cited (`erly-trace-events`, `erly-dets`,
`erly-disk-log`, `erly-mnesia`, `erly-edoc`, `erly-exdoc`,
`erly-behaviours`, `erly-project-lock`, `erly-elixir-quoted`,
`erly-eprof`, `erly-otp-harness`, `erly-node-blocking`,
`erly-trace-blocking`, `erly-erldist-tls-blocking`) all exist.
ADR 0008, ADR 0016 citations resolve. OtpFixture self-skip pattern
is accurate against the code. `check-fixtures-compile` xtask
reference is valid. The one historical case study (`erly-exdoc`
`@typedoc` fixture) was confirmed present in `upstream-footguns.md`.

---

### docs/stewardship/resilience.md

No findings. ADR references (ADR 0002, ADR 0030) resolve. Crate
examples (`erly-cluster-strategy`'s `DiscoveryStrategy`) exist.
All patterns-to-maintain are consistent with the workspace's current
approach to typed errors. No cross-crate ref drift.

---

### docs/stewardship/performance-bar.md

No findings. Crate names cited (`erly-dist-pool-blocking`,
`erly-dist-pool-tokio`) exist. ADR 0030 reference resolves. Budget
section framing is abstract enough to not drift with specific crates.
The "Raspberry Pi-class" idle-draw constraint is a stewardship
principle, not a code claim; no drift.

---

### docs/process/loop.md

No findings. The loop itself is 210 lines (budget 200; 5% over --
within acceptable variance). ADR reference (via pointer to AGENTS.md
`Re-grounding` section) resolves; that section exists at line 398.
No cross-crate references.

---

### docs/process/periodic-audit.md

No findings in the core axis framework. Crate references
(`erly-erldist`, `erly-rpc`, `erly-eprof-blocking`,
`erly-app-resource`) all exist. The "Swept clean" notes for axis 3
(oracle direction), axis 6 (ADR-0010 misapplication), and axis 7
(citations resolve) reflect the post-sweep state. The note on axis 9
(`erly-eprof-blocking` Open Q5 rewrite) is accurate against the
current scope doc.

---

### Spot-checked scope docs (cross-crate reference sections)

**erly-erldist.md**, **erly-cprof-blocking.md**,
**erly-beam-format.md**: all cross-crate references in the
Cross-references sections resolve to existing crates
(`erly-symbols`, `erly-etf`, `erly-erldist-blocking`,
`erly-erldist-tokio`, `erly-cluster`, `erly-rpc`, `erly-anchor`,
`erly-dist-pool-blocking`, `erly-cluster-strategy`,
`erly-cluster-fanout`, `erly-spec`). No stale crate names or
missing scope docs.

---

## Summary

- Documents clean: 6 (scope-and-completeness.md, test-discipline.md,
  resilience.md, performance-bar.md, loop.md, periodic-audit.md)
- Documents with drift: 3 (by-design.md, bootstrap.md, CLAUDE.md)
- Total findings: 12
  - discipline (outside-repo path): 1 (Finding 1)
  - drift (forward-looking language on shipped work): 7 (Findings 2,
    3, 4, 7, 8, 10, 12)
  - drift (stale API reference): 1 (Finding 11)
  - drift (ADR range stale): 2 (Findings 9, 10)
  - cosmetic (count wrong): 1 (Finding 5)

## Cross-cutting patterns observed

1. **"Currently anticipated" / "next" language ages poorly.** Three
   findings (3, 4, 7) share the same root: a doc was written
   mid-buildout and named upcoming items in the present tense. Once
   those items shipped, the docs were not updated. A targeted pass at
   session start (grep for "currently", "next", "is the next forcing
   function", "anticipated" in process/ and by-design.md) could catch
   these before they accumulate.

2. **ADR-range prose needs periodic updating.** Both CLAUDE.md and
   bootstrap.md cite ADR ranges by number (0001-0027, 0001-0021). As
   ADRs land the ranges go stale silently. The `README.md` in
   `docs/decisions/` is already the canonical indexed list; both
   CLAUDE.md and bootstrap.md should point at it rather than
   restating the range.

3. **Mechanism descriptions survive after the mechanism is removed.**
   Finding 11 (ADR 0023 / SpawnHandler) is the canonical instance.
   When an ADR removes a specific mechanism, the prose describing
   that mechanism as "the current pattern" needs updating at the same
   time. The principle behind ADR 0023 is still valid; only the
   surface form changed. Updating the ADR status to note the
   mechanism supersession would close this class.

4. **Outside-repo audit paths should not appear in committed docs.**
   Finding 1 is isolated to two occurrences in by-design.md. The
   entries themselves carry the full rationale; the external cite is
   redundant and violates the no-outside-repo-paths discipline.
