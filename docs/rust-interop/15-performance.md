# 15 -- Performance characteristics of the boundary (measured)

The developer-facing question this appendix answers with numbers:
Rust<->Rust vs Rust<->Erlang vs Erlang<->Erlang -- when does the
boundary pay, when is it a wash, when does pure OTP win? The
decision rule everything is keyed to (owner-set): differences of
~1 order of magnitude are things a DREAM developer should NOT have
to think about; ~3 OOM are real trade-offs that must shape program
structure.

Method (house discipline): `instructions:u` (`perf -r5`+),
boot-subtracted, compiled fixtures only, a byte-identical work kernel
across Rust/OTP/DREAM (checksum-verified) so cross-VM instruction
counts are a true common currency. Measured 2026-07-11 on main
`2aa4c460`; artifacts + rigs in `spikes/boundary-matrix/` and
`spikes/eval-cost/`. OOM = log10(ratio).

## The two taxes (the headline)

There are two different costs here, and conflating them is how the
wrong conclusions get drawn:

**1. The language-boundary tax is UNDER one order of magnitude --
effectively free at the hop level.** An Elixir caller gen_calling a
RUST server on DREAM pays ~0.64x the Elixir-to-Elixir hop (composed
~58k vs measured ~90k instructions): the caller-side machinery is
shared, and the native server side REPLACES the interpreted
receive+reply. Choosing Rust vs BEAM for a process body is an
ergonomics/capability decision, not a hop-cost decision. Likewise
eval-vs-call (`06`): 0.8-1.1x, never an OOM-class choice.

**2. The process-fabric tax is 2.5-3.3 OOM -- and it is intrinsic to
the process model, not a DREAM boundary cost.** A gen_call-shaped hop
versus a local function call, on each system:

| system                    | hop / local call | OOM  |
|---------------------------|-----------------:|-----:|
| C-BEAM (OTP 29)           |            ~294x | 2.47 |
| DREAM (today)             |          ~1,826x | 3.26 |
| raw Rust (tokio channels) |            ~231x | 2.36 |

Even pure Rust with no BEAM anywhere pays ~2.4 OOM for a cross-task
round trip. The multi-OOM cost is what message-passing concurrency
COSTS, everywhere; DREAM's fabric delta over C-BEAM is 8.9x = 0.95
OOM (under one order, and owned by the v0.8-parallel perf program,
which lowers eval and call together).

## The matrix

| cell | shape                                  | ins/op            | status |
|------|----------------------------------------|-------------------|--------|
| M1   | E->E gen_call hop                      | DREAM ~90k / OTP ~10.1k (8.9x) | measured |
| M2   | E->R resident call (native host server)| ~58k (55-62k) = 0.64x M1-DREAM | COMPOSED (see honesty) |
| eval | spawn+apply+reply (either direction's one-shot) | DREAM 74-83k / OTP ~10.7-11.6k | measured (`spikes/eval-cost`) |
| M3   | R->E resident await                    | --                | needs A5 (AwaitMailbox) |
| M4   | R->R via VM mailboxes (RTT)            | > M5              | needs A5 / D tiers |
| M5   | R->R raw floor (tokio mpsc+oneshot RTT)| 3,241             | measured |
| ref  | Rust body per kernel-iter              | 1.5               | measured |
| ref  | OTP body per kernel-iter (BeamAsm)     | 46.3              | measured |
| ref  | DREAM body per kernel-iter (interp)    | 125.6             | measured |

The reference rows carry the crossover engine: **a Rust body is ~31x
(~1.5 OOM) leaner than the same work in Erlang on C-BEAM**, and ~84x
leaner than on DREAM's interpreter today.

## The crossover (the product number)

"Elixir caller -> Rust server on DREAM" vs "Erlang caller -> Erlang
server on C-BEAM," as a function of handler-body size M (identical
kernel both sides):

```
M1_OTP(M) = 10,100 + 46.3 * M
M2(M)     = ~58,000 + 1.5 * M
crossover M* ~= 1,070 kernel-iters   (range ~1,000-1,160)
```

| body M (iters) | OTP E->E | Rust-on-DREAM E->R | winner |
|---------------:|---------:|-------------------:|--------|
| 0              | 10,100   | 58,000             | OTP 5.7x (0.76 OOM) |
| 100            | 14,730   | 58,150             | OTP 3.9x |
| 1,000          | 56,400   | 59,500             | ~parity |
| 2,000          | 102,700  | 61,000             | Rust 1.7x |
| 10,000         | 473,100  | 73,000             | Rust 6.5x |
| 100,000        | 4.64M    | 208,000            | Rust 22x (1.35 OOM) |

Reading: below ~1,000 body-iters per call (roughly tens of
microseconds of Erlang-equivalent work), pure OTP wins -- the DREAM
caller's hop machinery dominates and the Rust server cannot pay it
back. Above the crossover, the Rust server pulls ahead, asymptotically
capped near the ~1.5-OOM body ratio. The entire decision lives inside
a ~2 OOM swing centered on ~1k body-iters. For R->R, the raw floor
says fabric overhead falls below 10% of an RTT once the body exceeds
~2,000 native iters (a VM-mailbox RTT pushes that threshold higher).

## What a developer may conclude (keyed to the OOM rule)

1. **Pick the language of a process body on ergonomics, not hop
   cost** -- the boundary is sub-1-OOM in every measured direction,
   and eval-vs-call never crosses an order.
2. **Pick message-passing vs an inline call knowing it is a 2.5+ OOM
   decision -- exactly as it is on C-BEAM.** Structure with processes
   where you would use processes in OTP; DREAM did not change that
   calculus.
3. **Reach for a Rust server when the per-call WORK is real** --
   heavy compute, tight parse/numeric loops, crypto-shaped kernels,
   anything past ~tens of microseconds per call -- and do not expect
   a hop-speed win for chatty thin-body RPC (there, today, C-BEAM's
   lighter fabric wins until the perf program closes the gap).
4. Between those poles, a Rust process at hop parity is buying the
   OPERATIONAL wins -- supervision, introspection, mobility, memory
   isolation -- not speed. That is a legitimate reason; it is just
   not a latency reason.

## The porting question (workload-shaped guidance)

"Should we rewrite our Erlang system in Rust on DREAM?" -- the numbers
answer by workload shape:

- **Fabric-dominated systems** (messaging/presence/IoT: millions of
  connections, microseconds of work per message) are the WORST rewrite
  candidates. Their handlers sit far below the crossover, so Rust
  bodies collect ~nothing -- while the rewrite surrenders in-place hot
  reload and automatic preemptive fairness exactly where they matter
  most. Port the classic hotspot shapes instead (codecs, crypto,
  compression -- now safe, supervised, first-class), and MEASURE the
  one sleeper win before dismissing a state port: memory density
  (native session structs vs process heaps can be a multi-x RAM win,
  and connection-bound fleets are RAM-budgeted, not CPU-budgeted).
- **Data-plane systems** (streaming, media, switch-like): the per-unit
  path should not cross ANY process hop -- M5 says even raw tokio pays
  2.4 OOM per hop -- so the answer is not "Rust processes" but the
  classic control/data split, finally in one runtime: control plane on
  the process fabric (either language), data plane BELOW it as Rust
  thread/async-tier pids whose packet path never hops (`01-tiers.md`),
  sharing state through ETS/atomics. One node, one supervision tree,
  one deploy -- instead of a BEAM node + a Rust service + a gRPC seam.
- **The preemption trade, named honestly:** Erlang code is uniformly
  preemptible BY CONSTRUCTION (no loops, only calls -- neighbors
  cannot be starved, that bug class is unrepresentable); native-code
  fairness is structural + cooperative (the ladder, `offload`,
  checkpoints, the watchdog, DVM-L001/L003). The concern has the same
  shape and the same canonical answer as NIFs-plus-dirty-schedulers on
  OTP itself -- heavy bodies go to the blocking pool -- with the
  improvement that `env.offload` is one verb and supervised. And Rust
  returns a tail-latency gift BEAM cannot: NO GC inside the handler --
  deterministic memory in the hot path is a p99.9 property per-process
  GC still cannot offer.
- **At parity** (the perf program's target), the crossover slides
  toward zero and the language choice becomes purely about reload,
  ops-interactivity, preemption-safety, and ecosystem -- the
  `docs/why-dream.md` calculus, with hop cost fully out of the
  picture.

## Measurement honesty (what these numbers are NOT)

- **M2 is composed, not end-to-end measured**: caller-side of the
  measured M1 hop + the shipped native drive/reply seam replacing the
  interpreted server side. The six shipped hosts only boot inside the
  daemon install seam, so a simple rig cannot reach one; the unlock is
  a ~40-line echo-RustProcess spike (or the E-phase demo itself). The
  crossover's ORDER (~10^3 iters) is robust across the estimate range;
  its exact value is not.
- **The codec cost is absent**: the native responder echoes a fixnum.
  A real typed server pays decode + the C4 reply copy-out per call --
  a separate line that shifts M2 up and the crossover right for
  non-trivial payloads. Re-measure with B1/B2's real codec (the PG
  gates keep the decode side honest).
- **M3/M4 do not exist yet**: resident native await is the
  uninhabited AwaitMailbox seam (A5); their cells get numbers when the
  native-process tier lands. The eval row is their spawn-shaped proxy.
- **This is the host-driven boundary.** The in-scheduler specialist
  and the fiber tier are different, likely cheaper seams -- unmeasured
  until D-phase. Numbers here are the CONSERVATIVE case.
- DREAM-side absolutes reflect today's interpreter; the v0.8-parallel
  perf program (Gate-2, process-row) moves M1/M2/eval together and
  shifts the crossover LEFT over time.
