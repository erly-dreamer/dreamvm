# Rand seed virtual process dictionary entry

## Triage note (2026-07-02 pull)

Pulled 2026-07-02 from `origin/zeek/perf-ideas` (reviewed, PULL tier -- full
record: `docs/perf/runs/zeek-triage-2026-07-02.md`). Every implicit rand draw
materializes the full state tuple + queues a deferred pdict write that is only
observable via `get(rand_seed)`/`get()`/`get_keys`. The four-state override
model in this doc (absent / rand-owned / user-owned / erased) is the right
contract -- drive the differential gate off exactly those transitions plus the
`get()`/`get_keys(Value)` echoes. Bench FIRST (uniform/0 tight loop with and
without a periodic `get(rand_seed)`) so the win is proven before the contract
work is paid.

## Status

Research candidate. This is a safe Rust first experiment around `rand:*`
observable state, separate from the broader process dictionary storage question.

## Current shape

The operational PRNG state lives compactly on `Process` as
`Option<Box<[u64]>>` (`dreamvm-process/src/process.rs:1881`). The rand module
also promises OTP-compatible pdict visibility: after state-mutating rand calls,
`erlang:get(rand_seed)` should see the current state tuple
(`dreamvm-bif-erlang/src/rand_mod.rs:115`).

To bridge the layer split, rand BIFs materialize an Erlang state term with
`randstate_to_tuple` (`dreamvm-bif-erlang/src/rand_mod.rs:2064`) and queue a
deferred pdict write through `pending_pdict_writes`
(`dreamvm-bif-erlang/src/rand_mod.rs:1635`). `uniform/0`, `uniform/1`,
`bytes/1`, `uniform_real/0`, and related stateful calls do this after every draw
(`dreamvm-bif-erlang/src/rand_mod.rs:2282`,
`dreamvm-bif-erlang/src/rand_mod.rs:2305`,
`dreamvm-bif-erlang/src/rand_mod.rs:2490`).

That means a tight random loop pays for:

- PRNG state update
- full Erlang state tuple construction
- queueing a `(rand_seed, State)` pair
- interpreter drain into the pdict vector
- future pdict scan cost

The state tuple is only needed when user code observes the pdict entry, but it is
built eagerly for every implicit-state draw.

## Candidate experiments

### Instrument rand state observability

Count stateful rand calls, `get(rand_seed)`, `put(rand_seed, _)`,
`erase(rand_seed)`, `get/0`, `erase/0`, and `get_keys` interactions. Separate
ordinary draws from code that actually inspects the seed.

Expected upside: measurement only. It validates whether eager pdict writes are a
real cost.

Risk: low if behind disabled-default attribution counters.

### Virtual `rand_seed` pdict entry

Treat `rand_seed` as a virtual pdict slot backed by `Process::rand_state`.
Stateful rand calls update only the compact process field and mark the virtual
entry dirty. Pdict operations materialize the tuple only when the entry becomes
observable.

Observable cases to preserve:

- `erlang:get(rand_seed)`
- `erlang:get()`
- `erlang:get_keys()` and `get_keys(Value)`
- `erlang:erase(rand_seed)` and `erase()`
- user `put(rand_seed, Value)` overriding the rand-owned state
- state-passing rand functions that must not touch pdict

Expected upside: medium to high for rand-heavy loops. It removes repeated tuple
and list construction from the common draw path.

Risk: medium. The pdict contract is visible and user mutation of `rand_seed` must
interact exactly with rand's implicit state.

### Compact pending sentinel

As a smaller step, queue a sentinel such as `PendingPdictWrite::RandSeed` instead
of a fully materialized tuple. The interpreter drain can then overwrite the pdict
entry lazily, or materialize once at the boundary.

Expected upside: medium if full virtualization is too invasive.

Risk: low to medium. This keeps the existing deferred-write shape but needs a
typed pending-write enum instead of the current pair vector.

### Direct state tuple builder cleanup

If eager materialization remains, reduce its cost:

- avoid repeated atom-name construction for handler map keys
- use fixed small tuple builders for `{Handler, AlgState}`
- avoid rebuilding ring state lists unless the current algorithm uses them
- pre-size handler maps for each algorithm family

Expected upside: low to medium. Useful only if virtualization is rejected.

Risk: low.

## Fastest-period track

No unsafe code is needed. The fastest maintainable version is a virtual pdict
entry with an explicit override state:

- absent, no rand state yet
- rand-owned, backed by compact `Process::rand_state`
- user-owned, pdict value is authoritative
- erased, next implicit rand call follows OTP seed behavior

The risky part is semantics, not raw memory access.

## Attribution plan

Add benches for:

- `rand:uniform/0` tight loop
- `rand:uniform(N)` with small and large `N`
- `rand:bytes(N)` for small and medium `N`
- draw loop with periodic `get(rand_seed)`
- draw loop after `put(rand_seed, State)` and `erase(rand_seed)`

App-shaped probes:

- randomized ID generation
- randomized test data generation
- sampling or backoff loops that do not inspect pdict

Success criteria:

- draw-only loops stop allocating state tuples per call
- `get(rand_seed)` and whole-pdict operations remain OTP-compatible
- user pdict mutation has explicit, tested interaction with the rand module

## Notes

This is related to [[process-dictionary-storage]], but it is not just a better
pdict container. The opportunity exists because DreamVM already has a compact,
authoritative rand state outside the visible pdict.
