# DREAM

**D**aniel's **R**usty **E**rlang **A**bstract **M**achine.

A Rust BEAM-compatible VM built on top of erly primitives. Not a port
of the C BEAM; a ground-up Rust implementation that loads `.beam`
files, speaks Erlang distribution, and participates as a real BEAM
node in clusters.

This is the implementation workspace. The design exploration lives at
`~/projects/dreamvm-docs/` and remains the authoritative design
reference; new design questions surfaced during implementation get
added back there.

## Status

**v0.1 buildout in progress.** No code yet -- workspace scaffolding
and stewardship docs land first per ADR 0005 (per-crate scope docs)
and the discipline captured in `docs/stewardship/`.

The v0.5 acceptance target is a 3-node DREAM cluster running Phoenix
LiveView with Phoenix.PubSub + Phoenix.Presence across nodes, with
TLS, hot code reload, and the major BEAM strengths intact. See
`docs/design/02-roadmap.md`.

## Where to start

Agents and humans picking this up cold should read:

1. `CLAUDE.md` -- agent entry point: posture, disciplines, common
   pitfalls.
2. `docs/process/bootstrap.md` -- current state, environment setup.
3. `docs/process/loop.md` -- the working loop.
4. `docs/process/plan.md` -- the current *Now* item.

For deeper context:

- `docs/design/00-overview.md` -- what DREAM is, the v0.5 acceptance
  test.
- `docs/design/01-architecture.md` -- layer map and crate tiers.
- `docs/design/02-roadmap.md` -- milestone-by-milestone arc.
- `docs/stewardship/README.md` -- direction, trust model, goals,
  explicit non-goals.
- `docs/decisions/` -- ADRs.
- `docs/crates/<name>.md` -- per-crate scope docs.

For the original design braindumps:

- `~/projects/dreamvm-docs/` -- 33 topic directories, ~90 files. The
  exploration that led here.

## Build

```sh
mise install       # one-time: install pinned BEAM toolchain
just gate          # pre-commit gate (fmt + clippy + layers)
just preflight     # full local CI sweep
```

erly is consumed via path dependency at `../erly/`; make sure that
checkout is present before building.

## License

Apache-2.0.
