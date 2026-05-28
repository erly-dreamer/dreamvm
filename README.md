# DREAM

**D**aniel's **R**usty **E**rlang **A**bstract **M**achine.

A Rust BEAM-compatible VM built on top of erly primitives. Not a port
of the C BEAM; a ground-up Rust implementation that loads `.beam`
files, speaks Erlang distribution, and participates as a real BEAM
node in clusters.

## Status

**v0.4 -- OTP-behaviour end-to-end + Phoenix-readiness substrate.**

```
$ dreamvm-cli run factorial.beam factorial:fact/1 20
2432902008176640000

$ dreamvm-cli run ring.beam ring:run/2 3 300
100
```

v0.4 closes the v0.3 callback-body-only result with the full OTP
behaviour loop: `gen_server:start_link/3` returns `{ok, Pid}`,
`gen_server:call/2` and `cast/2` round-trip messages, supervisor
`one_for_one` restart works after `exit(Pid, kill)`, gen_statem
state transitions run, and `sys:change_code` -> `Module:code_change/3`
hot-reload completes end-to-end. The workspace ships at 1379 tests
passing across all crates.

v0.4 adds 7 new crates (`dreamvm-types`, `dreamvm-rust-process`,
`dreamvm-jit-cranelift`, `dreamvm-bif-asn1`, `dreamvm-bif-ssl`,
`dreamvm-bif-pg`, `dreamvm-bif-inet`) plus 31 new BEAM opcodes,
real higher-order `lists:*`/`maps:*` BIFs, the BER/TLS/pg-client
foundation for Phoenix HTTPS + cross-node PubSub, and the Tier 1
Cranelift JIT (gated behind `--features unsafe-jit`). All
33 v0.4-shipping scope docs are at `Status: ready` per ADR 0005.
See `CHANGELOG.md` for the full v0.4.0 entry and
`docs/design/02-roadmap.md` for the v0.5 arc.

Known v0.4 deferrals (each with concrete engineering reasons in the
relevant scope doc): `application:start/1` end-to-end (needs
`application_controller`); real `logger` backend (stubs at v0.4);
pg host-side; distribution inbound acceptor + 3-node cluster
fixture; `gen_tcp:controlling_process/2` ownership transfer; A4-fixup
ADR 0009 cleanup. All land at v0.5.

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
