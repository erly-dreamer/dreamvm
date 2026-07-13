# gen_server per-hop machinery: fresh profile + hashing-lever negative, 2026-07-11

Lane GS. Row: `ping_pong_bench:run/1` (N `gen_server:call` round-trips against a
`g1_counter` gen_server, default 5000ms call timeout). The clean re-baseline had
this at 8.89x instructions vs OTP. This is a PROFILE-FIRST lane: fresh
attribution on the current `agent-slot-4` binary (base `445f1048`), then the
largest coherent non-term-model lever, or the honest negative.

Binary: `cargo build --release -p dreamvm-cli` (`unsafe-jit` + `unsafe-arena`
defaults, `RUSTUP_TOOLCHAIN=1.94.0`). Profiles `perf record -F 3999 -e cycles:u`
(`--call-graph fp`, N=900000, 27,858 samples). Counters `perf stat -e
instructions:u`, interleaved base/candidate, min of 7 (instructions) / 9
(cycles). Box load ~4-5 on 32 cores.

## Result: HONEST NEGATIVE

The fresh profile is unchanged in shape from the historical gen_server rows: the
per-hop cost is dominated by **term clone/drop churn (~18%, term-model program
#59/#58/#40)** and the **interpreter dispatch core (~19%, ADR-0018 dispatch
program)**. The largest COHERENT non-term-model, non-dispatch, non-rejected
lever the profile offers is the **ref-keyed table hashing (~3.5% SipHash)**. I
built it (FxHash on the ErlRef-keyed monitor / alias / timer tables) and measured
it: **instructions -0.00% (neutral)**. It is reverted. The row is term-model +
dispatch bound; this negative re-ranks the term-build arena (#59) as the real
gen_server lever.

## Fresh attribution (self %, N=900000, cycles:u, fp)

| symbol                                         | self % | category |
| ---------------------------------------------- | -----: | -------- |
| `Dispatcher::run_slot`                         | 12.22  | interp dispatch core |
| `Term::clone`                                  |  5.37  | **term-model** (msg copy) |
| `run_one_with_same_process_continuation`       |  4.34  | scheduler continuation seam |
| `Term::drop`                                   |  4.28  | **term-model** (drop) |
| `drop_in_place<tagged::Boxed>`                 |  3.63  | **term-model** (drop) |
| `tagged::view`                                 |  2.84  | tag decode (type-spec Step 2) |
| `dispatch_resolved_mfa`                        |  2.73  | interp dispatch core |
| `tagged::clone_boxed`                          |  2.23  | **term-model** (clone) |
| `BinaryHeap::pop`                              |  1.72  | timer wheel |
| `dispatch_cold`                                |  1.57  | interp dispatch core |
| `demonitor_impl`                               |  1.46  | monitor/ref lifecycle |
| `resolve_export_call_cached`                   |  1.42  | call/BIF resolution |
| `monitor_setup`                                |  1.41  | monitor/ref lifecycle |
| `SmallVec::drop`                               |  1.32  | **term-model** (drop) |
| `sip::Hasher::write`                           |  1.83  | **hashing (the lever)** |
| `BuildHasher::hash_one`                        |  1.67  | **hashing (the lever)** |
| `SignalDispatch::demonitor`                    |  1.04  | monitor/ref lifecycle |
| `op_return`                                    |  0.99  | interp dispatch core |
| `BifTable::lookup`                             |  0.91  | call/BIF resolution |
| `TimerWheel::next_deadline`                    |  0.88  | timer wheel |
| `deep_copy_word`                               |  0.88  | **term-model** (msg copy) |
| `OwnedTasks::bind_inner` (tokio)               |  0.89  | boot/teardown (amortized) |
| `ProcessBifTable::lookup`                      |  0.80  | call/BIF resolution |
| `TimerWheel::start_abs`                        |  0.79  | timer wheel |
| `OwnedTasks::close_and_shutdown_all` (tokio)   |  0.78  | boot/teardown (amortized) |
| `ProcessTable::get_mut`                        |  0.74  | send / proc table |
| `store_register`                               |  0.63  | interp dispatch core |
| `op_remove_message`                            |  0.62  | interp/receive |
| `AliasRegistry::get`                           |  0.62  | alias lifecycle |
| `deliver_send_prio`                            |  0.58  | send |
| `FunClosure::clone`                            |  0.55  | **term-model** (clone) |

### Category rollup (self %)

| category                                     | share | disposition |
| -------------------------------------------- | ----: | ----------- |
| interp dispatch core (`run_slot` + dispatch) | ~18.7 | dispatch program (ADR 0018); not a GS-lane point fix |
| term clone / drop / copy                     | ~18.3 | **term-model program (#59 arena, #58 copy tax, #40 atoms) -- EXCLUDED** |
| scheduler continuation seam                  |  ~4.3 | fair-resume seam; process-aware path does not batch (not a point lever) |
| monitor / alias / ref lifecycle              |  ~4.5 | genuinely-needed OTP work (mint ref, install signal, alias register/deactivate) |
| timer wheel (arm + cancel + drain per hop)   |  ~3.8 | per-hop-constant (below); #57 already closed the timer surface |
| **ref-keyed table hashing (SipHash)**        |  ~3.5 | **the lever I took -- measured neutral (below)** |
| call / BIF resolution                        |  ~3.1 | landed FxHash dispatch-map pass already took this to FxHash |
| tag decode (`tagged::view`)                  |  ~2.8 | routed to type-specialization Step 2 |
| tokio (bind/spawn/shutdown)                  |  ~2.9 | **boot + teardown, NOT per-hop** (see below) |

Per-hop = ~90,000 instructions (min-of-7). At 8.89x, OTP is ~10K/hop. The 80K/hop
gap is ~37% term-model + dispatch, then a long tail of individually-small,
mostly OTP-necessary lifecycle work.

## What I took and why: FxHash on the ErlRef-keyed lifecycle tables

The largest cost that is (a) not on the do-not-re-pick lists, (b) not owned by
the term-model program, (c) coherent, is the SipHash hashing (~3.5%). Root cause:
`erly_symbols::Atom` is `Arc<str>` with derived `Hash`, so hashing an `ErlRef`
runs the node atom's **full string** ("nonode@nohost", 13 bytes) + creation + 3
id words through SipHash. Every `$gen_call` hop hashes an ErlRef ~12 times:

- timer `entries` insert (arm) + remove (cancel)  -- the 5000ms receive-timeout
- alias `alias_to_owner` register + resolve-on-reply + deactivate
- monitor `monitors_out` / `monitors_in` / `alias_monitors_out` / `priority_monitors_out` create + demonitor-remove

The landed FxHash pass (`fxhash-process-bif-borrowed-args-2026-07-08.md`) moved
the DISPATCH maps (MFA/AtomIndex-keyed in dreamvm-ir / -bif-erlang) to FxHash but
did NOT touch these RUNTIME ErlRef-keyed tables -- confirmed: they were still
`std::collections::HashMap`/`HashSet` (default SipHash), while the `ProcessTable`
pid map already uses a custom `LocalPidHasher`. So the lever is distinct from the
landed one, in-pattern (`LocalPidHasher` / the dispatch-map pass), and
OTP-aligned (OTP keys its timer/monitor trees on the ref's number words, not a
string). Implemented as an `FxHashMap`/`FxHashSet` drop-in on: timer `entries`;
`AliasRegistry.alias_to_owner` + `priority_aliases`; the six `ProcessRareState`
monitor maps. Correctness-preserving (Eq still compares the full ref).

### Measured: NEUTRAL (reverted)

Interleaved instructions:u A/B, min of 7:

| row         | base (ins)     | FxHash (ins)   | delta   |
| ----------- | -------------: | -------------: | ------: |
| gen_server 3e5 | 27,003,871,161 | 27,003,039,136 | **-0.00%** |
| ring 1e3x750e3 |  7,246,998,481 |  7,247,004,130 |  +0.00% |
| fib 37         |  2,899,355,490 |  2,899,245,697 |  -0.00% |
| sieve 16000    |    740,344,241 |    740,286,795 |  -0.01% |

The candidate profile confirms the swap WORKED at the hashing layer
(`sip::Hasher::write` 1.83% -> 0.28% of cycles) -- it just did not move the row.
SipHash's cost is dependency-chain LATENCY (high cycles-per-instruction), not
instruction count, and hashbrown's SIMD group-probe + key-Eq + memory loads
dominate the table-op instruction count identically for both hashers. So removing
SipHash nets ~0 instructions. The cycles A/B was inconclusive (box-noise: it
reported ring +5.11%, impossible since ring touches no ref-keyed table), so per
the measurement discipline the instructions:u verdict stands: NEUTRAL.

Reverted. Recorded here as a rejected probe so no future lane re-attempts the
gen_server hashing angle. (Side note preserved for the record: the swap also
shrank `ProcessRareState` 96 bytes -- six zero-sized `FxBuildHasher` vs
`RandomState` -- and is correctness-clean at 252/252 process+timer tests; a
memory-only re-pull could stand on that alone, but it is NOT a gen_server perf
lever.)

## Two facts that closed adjacent suspects

- **Timer heap does NOT leak.** `TimerWheel::cancel` leaves a heap tombstone;
  the 5000ms receive-timeout is cancelled microseconds later, so I suspected the
  heap grows to ~N over the run (O(log N) pushes). It does not: per-hop
  instructions are FLAT across N (96,609 / 96,609 / 96,456 at N=100K/300K/900K),
  because `next_deadline` drains leading tombstones. The timer cost is a
  per-hop-constant ~3.8% (arm + cancel + drain + ref-mint), matching #57's
  "timer surface needs no lane" -- OTP arms the same receive-timeout.
- **The tokio frames are boot + teardown, not per-hop.** The scheduler's
  `block_on(select! ...)` park path (`run_loop/mod.rs`) is gated on
  `port_table`/`multi_sched`/`sockets`/`traps` -- all absent for a pure
  gen_server `dreamvm run` at N=1 -- so it never fires in steady state. The
  `OwnedTasks::bind_inner` / `close_and_shutdown_all` samples are the
  `async_loader` per-`.beam` module-load task spawns (gen/proc_lib/sys/... at
  boot) plus the one runtime shutdown at `g1_counter:stop`. Confirmed by the
  flat-and-slightly-decreasing per-hop instructions with N (boot amortizing).

## Conclusion + re-rank

The gen_server per-hop machinery gap is **term-model + dispatch bound**. Of the
~80K-instruction/hop gap over OTP, ~18% is term clone/drop (message copy + boxed
churn), ~19% is the interpreter dispatch core, and the remainder is a long tail
of individually-small, mostly OTP-necessary lifecycle work (monitor/ref
create+demonitor, alias register+deactivate, the receive-timeout timer) whose
one shave-able sub-component -- the SipHash on the ref-keyed tables -- is
empirically instruction-neutral. There is **no actionable non-term-model lever
>=2%** on this row.

This re-ranks the **term-build arena (#59)** as the true gen_server lever: the
boxed per-node alloc/clone/drop of the `{'$gen_call', {Pid, [alias|Ref]}, Req}`
request term and the `{Ref, Reply}` response term is the 18% the row cannot shed
without the bump/arena term-build path. Sequence it with #40 (immediate atoms --
the request/response tuples carry atom keys) and #58 (copy tax) as the one
term-model program, per the backlog.

## Validation

- The FxHash candidate built clean (`cargo check` on process/timer/interp/sched/
  bif-erlang) and passed 252/252 `dreamvm-process` + `dreamvm-timer` nextest
  (one struct-size guard threshold updated for the intentional 96-byte shrink).
- Reverted to `445f1048`; working tree clean. This lane lands only this run doc.
- Correctness of both A/B binaries verified equal on gen_server / ring / fib
  before measuring.
