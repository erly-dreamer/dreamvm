# What closing the quadratic HAMT walk did to `binary_SUITE`, 2026-08-20

The ordered-HAMT-walk fix (`perf(term): sort an identity-keyed HAMT's walk once
instead of rescanning it`) was argued from a comparator-counter microbenchmark:
100 704 260 comparisons before against 102 110 after on a 4 097-entry map with
one `self()` key. It named `binary_SUITE`'s `t2b_deterministic` as a plausible
victim and was careful not to claim causation. This record settles it.

**It was that case, and the case is now green.** `t2b_deterministic` moves from
`absent` (the suite wedged on it) to `ok`, matching C BEAM. The recorded
partial's DREAM population goes 25 -> 33 cases and its divergence rows 37 -> 32.

**The suite still does not finish.** The abort moved eight cases later, to
`big_binary_to_term`, and it is a different fault with a different cause: the
collector, not the map walk. Both halves are below.

## The arm, and the host

Every DREAM number here is the **shipped `unsafe-arena` arena collector arm**
with the JIT on: `cargo build --release -p dreamvm-cli --bin dreamvm` on default
features (`unsafe-arena`, `embedded-otp`, `embedded-elixir`, `embedded-source`,
`unsafe-jit`, `alloc-jemalloc`). This is the binary `corpus::dream_binary()`
picks up, and it is not the arm `cargo test -p dreamvm-gc` or
`dreamvm-host-runtime`'s test binaries measure.

The corpus harness never builds, so the release binary was built immediately
before the run and the rebuilt tip binary came out byte-identical to the
control binary the ladder below was measured on.

AMD Ryzen AI MAX+ 395, 32 logical CPUs, 124 GB RAM, pinned OTP 29.0.5, corpus
at `OTP-29.0.5` / `5cf5f9725452f4e1b6a4890e8ff0305d76924b98`.

**Load.** Three other lanes were building throughout. `loadavg1` ranged from
**0.5 to 80** across the window; the corpus run itself spanned roughly 19 -> 80
-> 3. Wall figures here are colour, and the pre/post ladder was deliberately
read as a ratio for that reason (see the bias note below).

## The 124 GB matters: the heavy leg actually runs

`t2b_deterministic/1` gates its expensive half on `total_memory() > 15` (GB).
On this host that is taken, so `t2b_deterministic_heavy/1` merges the seeded
map into `make_map(1_000_000)`. A smaller host would skip it and never see the
wedge at all.

## Why this case and not another

`t2b_deterministic_1/2` seeds `Map0` with 100 keys drawn from `random_term/0`,
whose case 5 is `self()` and case 6 is `make_ref()`
(`erts/emulator/test/binary_SUITE.erl:874-898`, read at the pinned tag). A
VM-local pid, port or ref is exactly what denies the map its cached key
schedule, so essentially every run of this case produces an uncached map: the
mix varies per run, the presence of at least one identity key does not.
`test_deterministic/1` then matches `Map = binary_to_term(Bin)`, and that map
equality is the ordered walk.

The commit's own note that `dreamvm-etf` already sorts its borrowed pair vector
per encode holds up here: `term_to_binary(Map, [deterministic])` was never on
the quadratic path. The match on the way back was.

## Positional evidence, before any measurement

The previously recorded partial's `[suite.dream]` table covers `all/0` in order
through `b2t_used_big` and stops. Common Test's own line in the recorded abort
detail agrees: `*** SKIPPED test case 22 of 54 ***`, and `b2t_used_big` is case
22 once the `iolist_size_benchmarks` group expands to its six cases.
`t2b_deterministic` is case 23, the very next one and the first case in
`all/0` order with no DREAM record at all.

The abort sat on the predicted case exactly, with no cases skipped in between.

## The ladder: the law, and its removal

`test_deterministic(maps:merge(make_map(N), Map0))`, the case's own workload,
timed inside the VM (`det_N_ms`). Pre-fix is the tip with
`crates/dreamvm-term/src/term.rs` alone reverted to `dda1dbe58^` and the release
binary rebuilt; everything else is identical.

| N | DREAM pre-fix | DREAM post-fix | ratio | C BEAM |
| ---: | ---: | ---: | ---: | ---: |
| 2 500 | 897 ms | 18 ms | 50x | 1 ms |
| 5 000 | 2 724 ms | 32 ms | 85x | |
| 10 000 | 9 332 ms | 71 ms | 131x | 7 ms |
| 20 000 | 38 190 ms | 141 ms | 271x | |
| 40 000 | >120 s (capped) | 322 ms | | 58 ms |
| 80 000 | | 749 ms | | |

Pre-fix grows 3.0x, 3.4x, 4.1x per doubling: the quadratic law, converging on
4x. Post-fix grows 1.8x, 2.2x, 2.0x, 2.3x, 2.3x. The ratio column growing with N
*is* the exponent coming off.

**The pairing is biased against the fix, not for it.** `loadavg1` read 11.6
immediately before the pre-fix ladder and 26.7 immediately after the post-fix
one; both are adjacent readings rather than concurrent ones, so treat them as
the direction of the bias and not as its size. The busier side is the one that
won by 271x, and a 50x to 271x spread is far outside anything load moves in
wall time.

Single sample per point: `random_term/0` reseeds per run, so the identity-key
mix moves between runs and no individual cell is worth more than its order of
magnitude. The law across the column is the claim.

### The heavy leg, at the size the suite actually uses

At N = 1 000 000, post-fix DREAM completes `test_deterministic/1` in **11 934
ms** against C BEAM's 1 300 ms. Extrapolating the pre-fix quadratic from its
last measured point (38 190 ms at N = 20 000, x2 500 for the x50 in N) puts the
pre-fix cost near **26 hours** against a 45-minute ceiling. The estimate is an
extrapolation and is labelled as one; it was not run to completion, and it did
not need to be.

## The corpus run

`cargo xtask corpus regen otp/erts/emulator/test/binary_SUITE.erl`. C BEAM leg
~9 minutes, DREAM leg to the 45-minute unbudgeted ceiling.

**`t2b_deterministic` ran and passed**, started 02:00:27 and ended 02:00:53,
**26 seconds**, taken at loadavg 55-80, so a quiet host would only improve it.
It is recorded `ok` under both engines and is no longer a divergence row.

Cases newly reached and newly visible as divergences, all of them previously
hidden behind the wedge rather than created by it: `t2b_minor_version`,
`safe_binary_to_term2` and `bad_terms` are `ok` on C BEAM and `failed` on
DREAM. `bad_binary_to_term`, `bad_binary_to_term_2`, `t_hash` and `bad_size`
now agree.

## The new abort is a different fault

DREAM stops at `big_binary_to_term`, case 31 in `all/0` order and the first
absent case in the new record. It is not the map walk, and this was measured
rather than assumed.

`perf record` against the live wedged process, 86 502 samples over 20 s:

| symbol | self |
| --- | ---: |
| `hashbrown::map::HashMap<K,V,S,A>::insert` | 73.1% |
| `dreamvm_gc::collector::evacuate_word` | 17.6% |
| `dreamvm_gc::collector::drain_pending` | 8.2% |

One core pegged at ~105%, RSS oscillating around 5.6 GB, `suite.log` frozen
after `=ended` with no `=result` written, for 36 minutes. C BEAM runs the whole
case in 13 seconds.

The trigger underneath it is a separate DREAM defect. `big_binary_to_term/1`
round-trips a 2 GiB binary, and DREAM's `binary_to_term` rejects a large
`BINARY_EXT` outright:

| payload | DREAM | C BEAM |
| ---: | --- | --- |
| 16 MiB | ok | ok |
| 32 MiB | `badarg` | ok |
| 48 MiB | `badarg` | ok |
| 64 MiB | `badarg` | ok |
| 256 MiB | (not run) | ok |

The encoded term is well-formed (`<<131,109,4,0,0,0,...>>` carries the correct
0x04000000 length), so this is a cap on the decode side between 16 and 32 MiB
that C BEAM does not have.

Standalone, the 2 GiB case *fails fast*: 3.3 s to `badarg`, no wedge. What
wedges is what happens to the failure. The raised `badarg` carries the 2 GiB
argument in its stacktrace, and rendering it produced a **4.29 GB** stderr
dump in the standalone probe (134 MB for the 64 MiB case, the same pathology
at 1/32 scale). Under Common Test that term has to be carried into the test
framework's failure report instead, which is where the collector profile above
comes from.

So the remaining abort is one defect and one amplifier, neither of them the
ordered walk:

1. `binary_to_term` caps `BINARY_EXT` somewhere between 16 and 32 MiB.
2. A `badarg` whose argument is a multi-gigabyte binary is rendered in full.

Both are queued rather than fixed here; this record's question was the walk.

## Verdict

C5 has end-to-end evidence. The case the microbenchmark predicted was the case
the suite died on, it died on it for the predicted reason, and it passes now:
a corpus row that read `absent` reads `ok`.

The suite is still a partial record, and no partial record counts as agreement.
`recovered_cases` 25 -> 33 is the honest measure of what was bought.
