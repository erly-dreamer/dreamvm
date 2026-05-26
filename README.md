# DREAM

**D**aniel's **R**usty **E**rlang **A**bstract **M**achine.

A Rust BEAM-compatible VM built on top of erly primitives. Not a port
of the C BEAM; a ground-up Rust implementation that loads `.beam`
files, speaks Erlang distribution, and participates as a real BEAM
node in clusters.

## Status

**v0.3 -- stdlib core, distribution begins, first NIFs, OTP behaviour
substrate.**

```
$ dreamvm-cli run factorial.beam factorial:fact/1 20
2432902008176640000

$ dreamvm-cli run ring.beam ring:run/2 3 300
100
```

v0.3 ships the substrate for OTP behaviours: `gen_server`,
`supervisor`, and `application` callback bodies execute correctly
under the v0.2 scheduler + the v0.3 process-BIF surface (signal queue,
`#[bif(wants_process = true)]` macro, link/monitor/exit semantics).
The full behaviour-loop end-to-end is deferred to v0.4 alongside the
~30 BEAM opcodes the OTP behaviour modules emit which `dreamvm-interp`
doesn't yet support (enumerated in `docs/crates/dreamvm-interp.md`'s
v0.4 opcode-coverage section).

v0.3 adds 10 new crates (`dreamvm-bif-lists`, `-bif-maps`,
`-persistent-term`, `-ets`, `-code-server`, `-port`, `-bif-crypto`,
`-bif-jiffy`, `-distribution`, `-node`) and grows the v0.1/v0.2 crates
that the new surface depends on. All 26 v0.3-shipping scope docs are
at `Status: ready` per ADR 0005. See `CHANGELOG.md` for the full
v0.3.0 entry and `docs/design/02-roadmap.md` for the v0.4-v0.5 arc.

Known v0.3 deferrals (each with concrete engineering reasons in the
relevant scope doc): full OTP behaviour-loop end-to-end; cross-node
distribution round-trip integration test; HMAC + streaming hash;
fun-invocation surface for higher-order lists/maps BIFs; ETS
`update_element/3` + CATree backend; cluster-wide hot reload;
`Repr::Resource` variant + `bif-ssl`/`-asn1`/`-public-key`. All
land at v0.4.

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
