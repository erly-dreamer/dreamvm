# DREAM

**D**aniel's **R**usty **E**rlang **A**bstract **M**achine.

A Rust BEAM-compatible VM built on top of erly primitives. Not a port
of the C BEAM; a ground-up Rust implementation that loads `.beam`
files, speaks Erlang distribution, and participates as a real BEAM
node in clusters.

## Status

**v0.5 shipped. v0.6 is the current target: production-grade BEAM replacement.**

```
$ dreamvm-cli run factorial.beam factorial:fact/1 20
2432902008176640000

$ dreamvm-cli daemon --name n1@127.0.0.1 --cookie mycluster
```

v0.5 ships the Phoenix LiveView clustered acceptance gate: a 3-node
DREAM cluster running Phoenix LiveView with Phoenix.PubSub + Presence
across nodes over mTLS distribution, hot code reload, and the major
BEAM strengths intact (`just acceptance` passes 11/0).

**v0.6** is the production-grade milestone: full OTP parity with no
known incompatibilities, comparable-or-better performance vs C BEAM
on the named workloads, and an empty BEAM-shaped backlog. 1.0 follows
v0.6 after the API soak per ADR 0007.

For what works and what does not, see `docs/known-limitations.md`
before evaluating DREAM for a production use case.

## Documentation

`docs/README.md` is the full doc index. Quick links:

- `docs/install.md` -- how to install DREAM (cargo, mise plugin, compat-binary).
- `docs/known-limitations.md` -- what is not yet supported; read before
  evaluating for production.
- `docs/beam-compat-matrix.md` -- per-module / per-function coverage table.
- `docs/deploy-guide.md` -- systemd / Kubernetes operator guide.
- `docs/dreamvm-cli-help.md` -- full CLI reference.
- `docs/diagnostic-runbook.md` -- first-look troubleshooting.

## Where to start (agents and contributors)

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
