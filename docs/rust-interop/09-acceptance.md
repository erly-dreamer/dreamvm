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

## The showcase demo (non-gating): "Hello, Mike"

A remake of the Erlang-the-Movie phone-call scene. The original works
because it is mundane -- two people chatting while someone fixes the
switch under them. Same here, except the call is video, the encoder is
hardware-assisted Rust, and the bug is three lines of Elixir. Ninety
seconds, recorded. The script:

---

*Split screen. JOE and ROBERT are on a video call. MIKE is on call,
terminal open, coffee going cold.*

**JOE:** Hello, Robert.

**ROBERT:** Hello, Joe. Can you share the diagram?

**JOE:** Sure, one second --

*Joe shares his screen. His video tile freezes, then goes dark.
The audio doesn't so much as click.*

**JOE:** ...you still there?

**ROBERT:** I hear you fine. Your video's gone, though.

**JOE:** Typical. Hang on, I'll ping Mike.

*Cut to Mike. He attaches a shell to the running node. A crash report
is already waiting for him: Joe's encoder process died -- and has been
politely dying every few seconds since, each time the supervisor
stands it back up. The reason line says why:*

```
{encoder_init, {invalid_dimensions, 1080, 607}}
```

**MIKE** *(to himself)*: Six-oh-seven. That's an odd height. Hardware
won't take odd.

*He traces the fresh encoder process and watches the next message
arrive -- there it is, the session server handing it width 1080,
height 607, straight from the browser, unrounded. The bug isn't in
the encoder at all. It's upstream, in Elixir, in the function that
builds the parameters.*

*Mike fixes the rounding, recompiles the one module, and loads it
into the running node. No deploy. No restart. The supervisor was
going to retry the encoder anyway; this time it gets even numbers.*

*Joe's video tile blinks back on, screen-share and all.*

**ROBERT:** There you are.

**JOE:** What did you do?

**MIKE** *(joining the call)*: Fixed it while you were talking.

**JOE:** Hello, Mike.

**MIKE:** Hello, Joe.

---

*Closing card:*

> The crash was in native code. The fix was a live reload.
> The call never dropped.

Three things the scene shows without saying: a native encoder crash
took down one process, not the node -- the audio ran through the whole
incident; Mike debugged Rust from an Erlang shell, crash report to
message trace, without knowing or caring where the language boundary
was; and the bug lived on the Elixir side because that is where
changeable logic belongs -- the side you can fix while the call is
still up. (Had the bug been in the Rust half: rolling restart, state
handoff, call still up -- slower than a reload, faster than an
outage.)

Builds after E3 + D1; non-gating; the artifact is the recording plus
the runnable repo.

## What is deliberately NOT in the test

Grains/virtual actors, WASM plugins, deterministic sim, dev-mode
dlopen reload -- all post-v0.8 chapters with their own triggers.
Native selective receive appears ONLY in its gen_call form (element 4),
not as a general tour. The fiber tier appears but does not gate.
