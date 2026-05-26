# DREAM

**D**aniel's **R**usty **E**rlang **A**bstract **M**achine.

A Rust BEAM-compatible VM built on top of erly primitives. Not a port
of the C BEAM; a ground-up Rust implementation that loads `.beam`
files, speaks Erlang distribution, and participates as a real BEAM
node in clusters.

## Status

**v0.1 -- factorial ships.**

```
$ dreamvm-cli run factorial.beam factorial:fact/1 20
2432902008176640000
```

The v0.1 milestone proves the end-to-end loader → IR → interpreter →
BIF path with a curated set of 11 crates (foundation, IR, BIFs,
interpreter, top-level library, CLI, test infra). All 11 scope docs
are at `Status: ready` per ADR 0005. See
`docs/design/02-roadmap.md` for the v0.2-v0.5 arc.

The v0.5 acceptance target is a 3-node DREAM cluster running Phoenix
LiveView with Phoenix.PubSub + Phoenix.Presence across nodes, with
TLS, hot code reload, and the major BEAM strengths intact.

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

## Build

```sh
mise install       # one-time: install pinned BEAM toolchain (OTP 28.3)
just gate          # pre-commit gate (fmt + clippy + layers)
just preflight     # full local CI sweep
```

erly is consumed via path dependency at `../erly/`; make sure that
checkout is present before building.

## Try it

```sh
cargo build --release -p dreamvm-cli
./target/release/dreamvm-cli run \
    crates/dreamvm-test-fixtures/fixtures/factorial.beam \
    factorial:fact/1 20
# prints 2432902008176640000
```

## License

Apache-2.0.
