# Orchestration: dispatching and integrating agent work

The outer loop: how a session drives DREAM work through subagents --
dispatch, supervision, integration, cleanup. The inner loop
(`loop.md`) governs each unit of work no matter who executes it; a
subagent working a chunk owes the same reflection and routing
discipline as a solo session.

The invariants in this doc are stable; the mechanisms (pool layout,
scripts, merge tooling) evolve. When an invariant and a mechanism
conflict, the invariant wins and the mechanism gets fixed.

## The main-checkout invariant

Other projects reference `~/projects/dreamvm` directly on the
filesystem and need it operational at all times. The main checkout
therefore:

- stays on `main`, never on a stray branch;
- never holds uncommitted breakage or a mid-rebase state;
- is green at every commit boundary.

Implementation work happens in isolated worktrees; the main checkout
integrates finished work and does nothing else.

## Solo vs orchestrated

Sequential single-stream work is the default; it is cheaper to
reason about, and parallel agents sharing build state have burned us
before. Orchestration earns its overhead when the queue holds
genuinely independent chunks (different crates, no shared surfaces)
or when review / investigation can run alongside implementation.

Either way the plan stays single-stream: one *Now* item, one
definition of done. Parallel dispatch is an execution detail inside
that item, not a second plan stream.

## Dispatch protocol

- **One orchestrator owns main.** Subagents never commit to or merge
  into main; they commit on their own branch in their own worktree.
  Integration is the orchestrator's job.
- **Shared base.** Reset each worktree to current main HEAD before
  dispatch; stale bases turn into integration conflicts.
- **Isolated builds.** Parallel agents must never share a cargo
  `target/` dir (see `CLAUDE.md` "Per-worktree build isolation").
  Current mechanism: the persistent worktree pool at
  `.claude/agent-pool/slot-{1..4}` (`scripts/agent-pool-init.sh`,
  `scripts/agent-pool-reset.sh`), which keeps cargo caches warm
  across dispatches.
- **Parallel only when disjoint.** Two agents touching the same
  crate -- or both reshaping a surface their siblings build against
  -- serialize.
- **Self-contained briefs.** A dispatch brief carries everything a
  cold agent needs: the chunk's definition of done, the scope doc(s)
  and ADRs to read, constraints, and where findings get routed. The
  brief doubles as the recovery contract when the agent dies (see
  triage below).
- **Worktree-relative paths.** Briefs say explicitly: work inside
  your worktree directory; do not use absolute paths into the main
  checkout. Absolute paths are how agent work bleeds into main.
- **Delete-on-completion, never tombstone.** A brief instructs the
  agent to **remove** the chunk's `backlog.md` entry when it lands and
  to record completion in the commit message plus the design / scope /
  crate doc. A brief must never say "mark the backlog entry LANDED";
  that habit rewrites finished work back into a forward-looking file as
  history. The same rule binds the orchestrator at integration: the
  landed entry is deleted, not flipped to DONE. See the rule at the top
  of `backlog.md`.

## Supervising dispatched work

- **Context exhaustion = full triage.** When an agent runs out of
  context or its result smells truncated, do not assume the
  remainder is cosmetic (clippy, fmt). Re-read the brief, diff what
  shipped against the definition of done, and decide finish vs
  re-dispatch. Entire features can be missing.
- **Resume minimally.** An agent that hit an intermittent error
  resumes with a minimal nudge ("Continue."), not a re-prompt;
  re-explaining the task makes it pivot and redo finished work.
- **Verify liveness; do not trust it.** "In flight" in your own
  notes is not evidence. Check the worktree and branch for activity;
  if siblings reported in and this one never did, it is dead --
  re-dispatch.
- **Harvest before discharge.** When an agent completes, collect its
  found-but-not-fixed observations (its loop Q1/Q11 answers) and
  route them per the loop's routing table. Discoveries die in closed
  agent transcripts.

## Integration protocol

Per merge batch, in order:

1. **Review first.** The fresh-eyes review per loop Q10 -- a
   review subagent, dispatched either by the working agent or by
   the orchestrator; never self-review -- has happened before
   integration, and its findings are addressed.
2. **Verify your own state.** `pwd` + `git log` before merging.
   After worktree hopping, the shell's CWD is often not where you
   think, and a merge run from the wrong directory no-ops silently.
3. **Linear history.** Merges into main are ff-only / rebase /
   cherry-pick. No merge commits.
4. **Preflight gates the batch.** `just preflight` green on the
   integrated result before the batch counts as landed. If a merge
   breaks it, the fix is part of the same batch.
5. **Verify main's state.** `git worktree list` + `git status` after
   the batch: main checkout on `main`, clean, fast-forwarded.
6. **Clean up.** Delete merged branches; reset or remove worktrees.
   A leftover branch is a stale base waiting to happen.

Work is "done" only when preflight is green on main and the plan
reflects it (loop steps 7-8).

## Cross-repo work (erly)

erly is a path dependency (`../erly`). Two consequences:

- **erly changes follow erly's process.** Do the work in
  `~/projects/erly` under that project's `CLAUDE.md`, process docs,
  and stewardship docs. What belongs in erly vs DREAM is
  `docs/stewardship/erly-boundary.md`.
- **Never edit erly's live checkout while DREAM builds are in
  flight.** Every concurrent dreamvm workspace build compiles erly
  from that checkout; an in-place edit breaks them all mid-build.
  Use erly's own isolated worktrees for erly changes and land them
  at a quiet point before re-dispatching DREAM agents. Corollary:
  discount erly-compile failures reported by agents that ran
  concurrently with an erly change.

## Known landmines

Mechanism-level lessons. Verify details against the current scripts
before leaning on them.

- Ephemeral worktree-per-dispatch forces full cold workspace builds
  and `/tmp` pressure; the persistent pool exists to avoid both.
  Reset slots to main HEAD between dispatches.
- Worktree cargo target dirs live on the `/tmp` tmpfs; enough
  parallel agents fill it (ENOSPC). Backlog has the move-to-disk
  infra entry.
- `git merge --ff-only` run from inside the wrong worktree reports
  "Already up to date" and merges nothing -- integration step 2
  exists because of this.
- Some agents `cd` out of their worktree and commit to main anyway
  (a later cherry-pick reports "now empty"), or leave the main
  checkout on a stray branch -- integration step 5 exists because
  of this.
- **Boot-path / keystone changes RIPPLE.** A change to the boot driver,
  kernel-supervisor path, or scheduler boot sequence touches surfaces far
  from the changed line (logger, SASL/profiling, erpc, dist). Validate such
  a change against the FULL logger + profiling + erpc + dist-diff surface
  plus a clean full workspace, not just the changed crate's tests -- a
  narrow gate misses the ripple. (The 2026-06-22 K-B/K-C keystone attempt
  regressed exactly this way and had to be reset.)

## v0.8 model assignment (fable orchestrator vs opus lanes)

The full-arc assignment for the v0.8 interop buildout, per increment.
FABLE = the orchestrator loop (or a fable subagent); OPUS = a lane
running from a fable-written brief with fable integration review.
Pattern proven in Phase A: fable pins mechanism/semantics + writes
the brief; opus executes; fable reviews hard at integration -- opus
lanes STOP on spec-vs-tree contradictions rather than improvising.

- DONE, fable: A2 (in full), the A5 mechanism decision + hard review,
  B1 trait core, B3 typestate Env, all integration reviews/ADR cuts.
- DONE, opus lanes: A0+A3, A4, A6, A7, A1, A5 implementation, B4,
  B5, B6, the A2 fresh-eyes review.
- B1 derive rework: OPUS (in flight). B2: OPUS.
- C1: OPUS wiring/tests; FABLE the supervisor-semantics verify half +
  handle_continue contract review.
- C2: FABLE designs the Delivery/ReplyTo/Request surface signatures
  in-loop (consumes the A5 seam + borrow law); OPUS executes the
  mechanical halves from pinned signatures.
- C3: FABLE pins the eval-helper protocol (R4 + the channel-alias
  timeout-unregister obligation); OPUS builds Node verbs + bench +
  the facade assertion cluster.
- C1b (supervision-tree authoring sugar): OPUS (OTP-faithful
  transcription of supervisor.erl semantics); FABLE reviews the
  public builder surface.
- C3b (the dreamvm-native SDK assembly crate): OPUS, small.
- C4/C5/C6/C7: OPUS (fable reviews remote native spawn + the C7
  signal plumbing).
- D1/D2: OPUS. D3: FABLE OWNS THE CORE (the !Send-coroutine-vs-
  Send-slot decision, unsafe adjudication, GC-roots invariant, R5);
  OPUS does the plumbing/tests from fable's decisions.
- E1/E2/E3/E3b/E4/E6/E7: OPUS (fable reviews E1 trust posture, E3
  process_info contract, E7 lifecycle + idle-cost claims).
- E5 Tokenboard acceptance: FABLE ORCHESTRATES end-to-end; opus
  lanes execute staged seam bring-ups under fable sequencing.
- F1: FABLE pins Hibernate + epoch fencing; OPUS rungs 1-2; fable
  owns the cross-node rung review. F2: OPUS after a fable pass on
  the attribution model.
- Standing: ADR cuts fable-reviewed before commit; public-surface
  commitments get fable integration review. Concurrency: up to 4
  lanes/worktrees (the 2-lane cap of 2026-07-11 was lifted the same
  evening).

## Slot assignment (hard rules)

- **A lane is not released until it CONFIRMS it is done.** The
  orchestrator's "released; stand down" is a REQUEST, not a fact --
  the lane may still be executing follow-up rulings from that same
  message. Wait for the lane's confirmation before treating its slot
  as free. (2026-07-12: an orchestrator reset a slot on the strength
  of its own release message and destroyed COMMITTED work that the
  lane was still producing in response to that message's rulings.)
- **Verify the slot is idle before resetting it**, even when you
  believe you released it: check `git -C <slot> log --oneline -3`
  against what you integrated, and check for recent file mtimes. A
  slot branch commit is NOT safe from `reset --hard`.
- **RECOVERY (prevention will sometimes fail): a slot-branch commit is
  not durable.** `reset --hard` destroys it, and only `git reflog`
  still holds the objects. If a slot was reset while occupied:
  `git -C <slot> reflog` -> find the pre-reset HEAD -> cherry-pick the
  lane's commits onto the new tip. Do this BEFORE reusing the slot;
  the reflog is the only copy.


- The orchestrator names the slot EXPLICITLY in every lane brief.
  A brief that omits the slot is a defective brief -- the agent must
  ASK and WAIT, never self-assign.
- **Occupancy is invisible by inspection.** A live lane holding only
  UNTRACKED files shows "0 commits ahead of main, clean status" --
  identical to an idle slot. Never infer freedom from `git status`.
- Never `git reset --hard` a pool slot you were not assigned. (A
  stray agent did exactly this on 2026-07-12 against a live lane; the
  lane's work survived only because its edits were untracked at that
  instant.)
- An agent that finds itself in the MAIN checkout stops immediately
  and reports: main is the integration checkout and races the
  orchestrator's cherry-picks and sweeps.

## The erly topology (corrected 2026-07-11, learned the hard way)

`.claude/agent-pool/erly` is a SYMLINK to the live `~/projects/erly`
-- there is ONE shared erly checkout for main and every slot worktree
(every `../erly` path-dep resolves to it). Consequences:

- An erly branch switch or commit is INSTANTLY live for every dreamvm
  context. A non-fmt-clean erly commit breaks `just gate` everywhere
  (fmt --check --all reaches the path dep).
- Rules for any lane doing erly work: one feature branch, announced;
  no branch switches mid-multi-lane; every erly commit fmt/clippy
  clean AT the commit; changes additive so dreamvm main still builds.
- Only ONE lane may do erly work at a time (the shared checkout is a
  mutex by construction).
- Integration order: erly branch -> erly main FIRST, then the
  dreamvm-side commits that consume it.
