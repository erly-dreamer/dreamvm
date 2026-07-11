# 09 -- Acceptance: the one-sentence test

v0.5 proved that a milestone with a one-sentence acceptance test stays
honest. v0.8's:

> **A 3-node DREAM cluster runs ONE hybrid application -- Elixir/Phoenix
> front, Rust natives throughout -- in which every native seam is
> load-bearing, and the demo survives a node kill and a native-crate
> upgrade without dropping its story.**

## The demo: Tokenboard

A Phoenix LiveView dashboard over a document-tokenizing pipeline.
Throwaway-quality by design -- the artifact is the passing test and the
demo repo, not a maintained product. Each element exists to make one
seam load-bearing:

1. **Ported NIF package** -- `ex_tokenize` (a real hex package shape)
   compiled in via the build manifest + Tier-0 interception; the Elixir
   package is byte-identical to what runs on stock BEAM.
2. **Rust gen_server via the erly cores** -- the pool manager runs as
   an erly-genserver-core service on the DREAM substrate, supervised
   from the Elixir tree, called with plain `GenServer.call` from
   LiveView.
3. **dirty_cpu + cancellation** -- large-doc tokenization offloads;
   the demo kills a request mid-offload and the dashboard shows the
   blocking-pool thread freed (`dreamvm:blocking_pool_info/0`). The
   closure polls its cancel token at chunk boundaries -- cooperative,
   as documented, not magic.
4. **Native gen_call round trip, both physics** -- (a) the Home-1 pool
   manager synchronously calls a config server from inside a callback
   via the CHANNEL-ALIAS path (R1 -- the off-VM waiting idiom); and
   (b) an in-scheduler specialist (the latency-coupled config-cache
   shape) makes the same call via the NATIVE AWAIT seam
   (AwaitMailbox: ref-match + deadline) -- the one new VM seam doing
   real gating work from its v0.8-gating consumer. (The fiber tier
   also consumes this seam, but as element 8 it does not gate.)
5. **Timers both ways** -- an `Env`-armed `send_after` on the Rust
   side; `{noreply, State, Timeout}` sugar on the erly-core side; one
   wheel underneath.
6. **Typed imports, both rungs** -- config lookup as an eval-backed
   `#[beam_module]` import with boot validation; one hot path on
   `#[import(inline)]`, exercising the R6 fault contract.
7. **The observability panel** -- `dreamvm:native_info/0`,
   `resource_info/1`, `build_info/0` rendered LIVE in the dashboard:
   the VM introspecting its native tier IS a demo panel.
8. **Fiber-tier presence** -- at least one process on the fiber tier
   (experimental), demonstrating blocking-looking Rust in the same
   supervision tree. Its absence does not fail the milestone (the tier
   is experimental); its presence is the headline screenshot.

**Two survival beats:**

- **Node kill.** Pool managers on every node absorb the loss; one named
  singleton recovers via distributed-application takeover; LiveView
  blips and recovers. (Node-local supervision is not overclaimed --
  both mechanisms are shown for what they are.)
- **Native-crate upgrade.** `ex_tokenize` 1.2 -> 1.3: `dreamvm build`,
  rolling restart, the documented mixed-version window, `build_info`
  showing per-node roll progress.

## The gates (beyond "the demo runs")

1. **Differential.** Every touched surface keeps its ADR 0008 oracles
   green; no new exemptions beyond the cataloged deviations.
2. **Perf.** Two distinct disciplines, named separately so they cannot
   blur. GATES (self-relative regressions, hold on the tagging
   release): PG-FAST fast-entry preservation, PG-DECODE/PG-ENCODE typed
   codec parity with hand-written code including zero-alloc borrow
   asserts (the perf program's B1/B2/B3). REPORTS (published numbers,
   adjudicated -- never micro-ratio gates): PG-TRAP trap round-trip +
   offload crossover (the demo's offload threshold cites it), and the
   ported-surface budgets (crypto-class within 1.5x, jiffy-class
   within 2x of the C NIF on real BEAM -- report-first per the
   adopted backlog framing; a surface grossly over budget is a
   no-surprises finding to fix, not a ratio gate to game).
3. **Docs.** The rustler port guide ships as a real guide, validated by
   porting the demo's own crate; `dreamvm-test` + oracle replay are
   what the guide teaches.
4. **Surface governance.** Every public `dreamvm:*` function and
   `dreamvm-native` API touched carries a stability tier
   (experimental / candidate / stable) from day one -- v0.8 is the
   moment external code starts depending on this surface.

## Critical path (dependency-ordered)

The slowest of these gates the tag: the AwaitMailbox implementation
(the one new VM seam -- on the critical path because element 4(b)'s
in-scheduler consumer gates, not because of the non-gating fiber
tier), R6 (with the first inline import), the erly-core
wiring, `dreamvm build` + manifest, and the P2 exit-to-peers close.
Everything else is parallelizable library/tooling work. Stage the demo
accordingly: seams first (elements 1-6 on one node), survival beats
second (3-node + kill + roll).

## What is deliberately NOT in the test

Grains/virtual actors, WASM plugins, deterministic sim, dev-mode
dlopen reload -- all post-v0.8 chapters with their own triggers.
Native selective receive appears ONLY in its gen_call form (element 4),
not as a general tour. The fiber tier appears but does not gate.
