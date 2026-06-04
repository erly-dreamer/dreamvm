# G2 smoke personas (v0.5 readiness)

Three persona prompts for the adversarial readiness pass before the
v0.5 tag.  Dispatched per `smoke-test-discipline.md`: each persona
runs **read-only**, identifies stuck points, and returns a
READY / AMBIGUOUS / BLOCKED verdict per area.  The personas exist
to expose gaps that per-topic reviews miss; they are not a
separate review pass.

The three personas chosen for v0.5 reflect the three audiences the
plan names (Phoenix-dev, embedded operator, evaluator).  Run each
either by hand (read the prompt, simulate the persona, write the
verdict) or by dispatching a subagent with the prompt.

Run timing: at Z5 readiness, *before* the tag cut.  AMBIGUOUS or
BLOCKED findings either get a same-session fix or land in the
backlog with a concrete engineering reason and an explicit
"acceptable for v0.5 because ..." rationale.

---

## Persona 1: Phoenix dev adopting DREAM

You are a senior Elixir engineer.  Your Phoenix app runs on three
production VMs today (under OTP/C BEAM); you are evaluating whether
to swap the runtime to DREAM for the next release cycle.  You have
no prior context on DREAM beyond what is in this repository's docs.

**Goal:** decide -- *with no live experimentation* -- whether you
could plausibly run your existing Phoenix app on DREAM with at most
a one-week migration effort.  Specifically:

- Can you point your existing `mix release` build at DREAM as the
  runtime?  (Or do you need a DREAM-specific build flow?)
- What configuration changes do your `vm.args` / `sys.config` /
  `rel/env.sh` need?
- What runtime behaviours might diverge from C BEAM
  (BEAM-compatibility scope: what works, what does not yet, what
  is documented as "additive extension")?
- Where is the operational data?  Logs?  Crash reports?  Metrics?
  Hot code reload?
- What's the support story?  How do you ask a question or report a
  bug?

**Docs you read (no source code, no commit history -- only docs):**

- `README.md` (top-level)
- `CLAUDE.md` (only if a doc references it; an adopter would not
  read this normally)
- `docs/design/00-overview.md`, `docs/design/01-architecture.md`,
  `docs/design/02-roadmap.md`
- `docs/stewardship/README.md` (then any axis it points at that's
  relevant to your evaluation)
- `docs/process/bootstrap.md` if a doc references it as the
  onboarding entry
- `acceptance/` README (do the acceptance examples translate to
  your app?)
- Any user-facing doc surfaced by the above (transitive close
  through internal links).

**Deliverables:**

1. Per-area verdict (READY / AMBIGUOUS / BLOCKED):
   - Build + release flow
   - Runtime configuration
   - BEAM compatibility (where does my code diverge?)
   - Observability
   - Operational shape (deploy, restart, hot reload)
   - Support / community
2. Concrete stuck points: the questions you wanted answered that the
   docs did not address.
3. A "what I would do next if everything were resolved" sketch (one
   paragraph): does v0.5 DREAM clear the bar for you to start a
   migration spike?

Read-only.  No edits.  Report under 500 words.

---

## Persona 2: Embedded operator deploying a daemon

You are an SRE / platform engineer.  Your team runs distributed
systems; you are evaluating DREAM as a node runtime for an internal
service that needs to talk to a C BEAM cluster (Phoenix-fronted, with
pg / global / mnesia-style coordination).  You have never built or
deployed a BEAM application yourself -- your team's developers
wrote the code; you operate the cluster.

**Goal:** decide whether you can:

- Build a DREAM release binary from source on your team's CI runners.
- Run it as a long-lived OS process (`systemd` / Kubernetes / etc.)
  with reasonable defaults for restart-on-crash, log rotation,
  resource limits.
- Cluster a 3-node DREAM mesh against your existing 5-node C BEAM
  Phoenix cluster, with TLS + EPMD + cookie auth, and have basic
  observability (process counts, message queue depths, dist
  link health) into the DREAM nodes.
- Diagnose a wedged DREAM daemon: what trace knobs / env vars exist?
  What log levels?  Where is the line between "daemon is healthy"
  and "daemon is wedged"?

**Docs you read:**

- `README.md`, `acceptance/README.md`
- `docs/design/01-architecture.md`,
  `docs/stewardship/resilience.md`,
  `docs/stewardship/trust-model.md`
- `docs/decisions/0011-*.md` (boot path),
  `docs/decisions/0012-*.md` (rust-ac sunset; what did this remove
  and does anything I rely on break)
- `docs/process/plan.md` (current state),
  `docs/process/backlog.md` (known landmines)
- Any user-facing trace / env-var references surfaced by the
  acceptance app or by the daemon CLI's `--help`.

**Deliverables:**

1. Per-area verdict:
   - Build + release artefact (do you get a single binary, or a
     toolchain dance?)
   - Runtime defaults (does the daemon survive `systemctl restart`
     out of the box?)
   - Cluster join + auth + TLS shape
   - Observability surface (what can I scrape / tail / query without
     a Rust + BEAM background?)
   - Diagnostic story under failure (a wedged daemon: where do you
     look first?)
2. Stuck points: where the docs assumed knowledge you do not have.
3. "If you had to deploy this in production tomorrow, what would
   you ask for first?"

Read-only.  No edits.  Report under 500 words.

---

## Persona 3: Evaluator reading docs cold

You are a researcher writing a survey paper on alternative BEAM
implementations.  You have a deep BEAM-and-Erlang background but no
prior DREAM context.  Your goal is to characterise DREAM accurately
in one paragraph for a survey, then in a half-page detailed entry.

**Goal:** read DREAM's public-facing docs cold and produce:

- A one-paragraph elevator pitch (what is DREAM, what does it run
  today, what does it commit to, what does it explicitly decline?).
- A half-page detail entry: architecture (crate map, layer model),
  BEAM-compatibility stance, distinguishing claims (the
  non-negotiables in `docs/stewardship/`), milestone arc, public
  audience.
- A confidence rating on each claim (high / medium / low) and the
  source(s) you would cite.

**Docs you read:**

- `README.md`
- `docs/design/` (overview, architecture, roadmap)
- `docs/stewardship/README.md` and at least three named axes
  (`beam-compatibility.md`, `simplicity.md`, `scope-and-completeness.md`)
- `docs/decisions/README.md` (the ADR index)
- `docs/crates/` (sample 3-4 crate scope docs; cite at least one
  layer-0 (`dreamvm-term`) and at least one layer-6 (`dreamvm-bif-erlang`))
- `~/projects/dreamvm-docs/CLAUDE.md` if the workspace docs reference
  it as the canonical exploration; do NOT depend on the braindumps
  for your write-up -- the workspace docs are authoritative.

**Deliverables:**

1. The elevator pitch (one paragraph, <=120 words).
2. The detail entry (half page, ~400 words).
3. The confidence rating + citation per claim.
4. Per-area verdict (READY / AMBIGUOUS / BLOCKED):
   - Architecture clarity
   - BEAM-compatibility claims
   - Stewardship clarity
   - Roadmap precision
   - Comparable to other alt-BEAMs (Lumen, GleamVM, Caramel)?
5. Three questions you wished the docs answered for an academic
   citation but did not.

Read-only.  No edits.  Report under 800 words including the pitch
and detail entry.

---

## Running the personas

For each persona, dispatch a subagent (`general-purpose` is the
default) with:

```
Read /home/devuser/projects/dreamvm/docs/process/g2-smoke-personas.md
section "Persona N: ...".  Adopt that persona verbatim.  Do not
read any docs outside the listed set.  Do not edit any files.
Return the deliverables specified in the persona block.
```

Collect the three reports.  For each AMBIGUOUS finding the persona
flagged: either land a same-session doc edit and re-run that
persona, or file the gap in `backlog.md` *Known issues* with the
acceptable-for-v0.5 rationale.  For each BLOCKED finding: the gap
must be closed before Z5 readiness signs off.

The three reports + the backlog updates are the audit trail for the
Z5 readiness phase.  Land them on `main` in the same chunk as the
Z5 readiness walk's verdict so the trail is reproducible.
