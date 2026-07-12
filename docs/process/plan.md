# DREAM plan

The rolling plan: *Now* plus the immediately-next item. Past items
are pruned; the doc stays small because the loop reads it every
session.

The **durable queue** -- decided-but-not-yet-done work behind *Now*
-- lives in `backlog.md`, not here. **Per-crate engineering detail**
lives in each crate's `docs/crates/<name>.md`. This doc carries
neither; it names the current work-unit and points at the others.

Target: <=250 lines. A growing backlog is `backlog.md`'s problem,
not a reason to bloat this doc.

See `loop.md` for how to update this file.

## Update protocol

- *Now* is **only** in-progress work plus the immediately-next
  item. Not a running history of the milestone.
- *Last completed* is **capped at one item** and overwritten on
  each chunk completion -- not appended to. The git log is the
  canonical history.
- A "chunk" is the DoD-reaching unit, not the commit.
- *Recent discoveries* gets distilled and emptied at each loop
  step. A non-empty section after a commit means the loop was not
  followed.
- Queued work behind *Now* goes to `backlog.md`. *Open questions*
  is for genuinely-undecided items only.

## Where DREAM is

**v0.6 shipped** (v0.6.0 tagged 2026-06-30, internal milestone gate). Full OTP
parity (no known incompatibilities), multi-node Phoenix LiveView with cross-node
presence (`just acceptance` 23/23), empty BEAM-shaped parity backlog. Perf was a
REPORT, not a gate.

**v0.7 shipped** (v0.7.0 tagged 2026-07-11, internal milestone gate): the
performance + native-code release. The ADR-0023-amended ship gate (1.5x-class +
the named-residual exception list) is met -- six of nine wall rows faster than C
BEAM, jemalloc default (ADR 0028), the SHIP-LIST parity items closed,
`bif-gap-sweep` at zero functional gaps. Cut record:
`docs/perf/runs/v0.7-cut-2026-07-11.md`.

**v0.8 is the current target: Rust<->BEAM interop + the test-suite / fuzzing
work.** The parity-or-better PERFORMANCE completion continues v0.8-parallel /
v0.9 (the named residuals, each owned by a landed design on the backlog's
hard-problem shelf). The perf program lab notebook is `docs/perf/`; the forward
backlog is `docs/process/backlog.md`. 1.0 follows the v0.6 production soak per
ADR 0007. See `docs/design/02-roadmap.md` for the milestone arc.

## Now

**Prove the public Rust facade from an external consumer.** The current
"one dependency" smoke test runs inside a package that already depends on the
crates named by macro expansion, so it cannot detect missing downstream
dependencies. Build the documented happy path in a clean fixture first, then
repair the facade until that fixture compiles.

Definition of done:

- A fixture manifest depends only on the supported SDK and test facade, not on
  their implementation crates or workspace-wide dev dependencies.
- The fixture demonstrates the current compile failures before facade changes.
- Derives and registration macros resolve through the supported facade without
  requiring users to add `dreamvm-nif`, `dreamvm-messaging`,
  `dreamvm-resources`, or `inventory` themselves.
- Native registration macros and every type in their public signatures are
  reachable from the documented SDK path.
- The fixture is part of a routine repository check and its docs show the same
  code that CI compiles.
- `just gate` passes.

## Next

**Normalize public identity and error types.** A pid returned by `Node::spawn_*`
must be accepted directly by `Node::call` and `Node::send`; leaked ref and error
types must be exported or hidden behind coherent SDK types.

## Last completed

**Cross-module native mailbox await repair** (2026-07-12). An unresolved first
scan now preserves its active module before re-parking. The focused scheduler
regression, the full mailbox-await suite, and the formerly ignored proc_lib /
LiveView acceptance case pass. `just acceptance-test` now rebuilds the release
daemon and production Phoenix fixture before a targeted acceptance run.

## Recent discoveries

(Empty per the update protocol. Discoveries get distilled into
durable destinations: scope docs, backlog, memory, ADRs.)

## Open questions

(None.)
