# Interop perf regression net (PG-FAST / PG-DECODE / PG-ENCODE / PG-FULL)

## Historical boundary evidence

This report records the retired owning-`Term` dispatch and codec boundary.
Its PG-FAST and PG-FULL benchmark is removed with that authority; its source
and measurements remain in Git history. These baselines do not govern the
current selected process-owned entry and are not a current acceptance gate.

The v0.8 native-call boundary (the `#[bif]` fast entry, the typed
`FromTerm`/`IntoTerm` codec, the `BifTable` dispatch path) is about to grow its
public crate: B1 reworks the codec into `TermRef`/`Decode`, B2 widens container
coverage, B3 adds the typestate `Env`. This file is the **standing gate net**
that protects the shipped boundary's cost BEFORE those increments start moving
it. Every gate here is writable against SHIPPED code today; B1/B2/B3 then have
to keep them green.

- **Lever**: none. This is a REGRESSION NET, not a lever. It moves no ratio; it
  pins the cost of code that already exists so a later change cannot silently
  regress it.
- **Status**: landed (v0.8 B4). The four gate rows below have recorded
  baselines; the zero-alloc borrow gate is a CI-enforced test.

## The gate rule (read before you "fix" a red row)

These rows are **SELF-RELATIVE**. A gate compares the boundary against its OWN
prior cost, never against C BEAM. There is no VM-vs-C-BEAM ratio anywhere in
this file (that discipline lives in the REPORTS half of `09-acceptance.md` gate
2, not here). A gate goes red when a change makes the SAME bench slower than the
baseline below.

A red row does not auto-block; it demands evidence. Per project law
(`docs/perf/README.md`): **counters are the verdict, wall is color.** A row that
regressed on wall is a prompt to run the `instructions:u` A/B interleaved, not a
verdict. To land a change that reddens a row you owe:

1. `instructions:u` A/B (interleaved, quiet host) on the reddened bench:
   `instructions:u` is deterministic to ~0.02% under load; wall swings several
   percent, so a wall-only regression is not yet a regression.
2. an explicit adjudication in this file: what moved the row, why the new cost
   is justified (or the fix that returns it to baseline), and the re-pinned
   number. A term-model change that legitimately re-costs a row RE-PINS it here;
   an accidental one gets fixed.

The zero-alloc borrow gate (PG-DECODE, below) is different in kind: it is a
BINARY test, not a wall number. It fails the build, not a benchmark, and has no
adjudication path short of "the borrow stopped being a borrow", which is a bug.

## The gates

| Gate       | Protects                                              | Bench / test                                                                 | Crate                |
|------------|-------------------------------------------------------|------------------------------------------------------------------------------|----------------------|
| PG-FAST    | `#[bif]` fast bare-`Term` entry codegen (no regress)  | Retired entry-only benchmark (Git history)        | `dreamvm-bif-erlang` |
| PG-FULL    | Full round trip: `lookup` + `dispatch` (cold site)    | Retired lookup/dispatch benchmark (Git history)         | `dreamvm-bif-erlang` |
| PG-DECODE  | `FromTerm` decode cost + zero-copy borrow invariant   | `benches/b2b3_conversion.rs` group `b2b3_decode` + `tests/alloc_borrow.rs`    | `dreamvm-nif`        |
| PG-ENCODE  | `IntoTerm` encode cost + pinned alloc counts          | `benches/b2b3_conversion.rs` group `b2b3_encode` + in-bench `alloc_asserts()` | `dreamvm-nif`        |

The gate ids are DOC ids, chosen so they never collide with increment ids
(A*/B*); the criterion group names keep their shipped spellings. The mapping to
the boundary perf program's original bench ids (`nif-abi.md`): PG-FAST = B1,
PG-FULL = B4, PG-DECODE/PG-ENCODE = B2/B3.

### The seams each gate covers

- **PG-FAST**: `BifTable::dispatch` (`dreamvm-bif-erlang/src/dispatch.rs:642`)
  with a PRE-RESOLVED `BifRef`. This is the steady-state hot path: the
  interpreter caches the ref at the call site, so every call after the first
  pays entry-only cost (arg extraction + cost charge + `dispatch_isolated` +
  body + `NativeOutcome` return). The three fast rows span the arg shapes: two
  immediates (`plus`), one boxed binary (`byte_size`), one heap-walking list
  body (`length`, the len-cost control showing a regression is entry-localized).
- **PG-FULL**: the same `dispatch` PLUS the per-call `BifTable::lookup`
  (MFA -> `BifRef`) in the timed region. Same BIF as `plus`, so PG-FULL minus
  PG-FAST is the LOOKUP's share of a cold, uncached call site. Diagnostic: the
  interpreter caches the ref, so the steady state is PG-FAST; PG-FULL bounds the
  first call.
- **PG-DECODE**: `<&[u8]>::from_term` / `<&str>::from_term` (the zero-copy
  borrowing set), `Vec<u8>`/`String` (the owned copy set), and scalar decodes
  off immediates. The BORROW invariant is enforced as a hard test, not a bench.
- **PG-ENCODE**: `i64::into_term` (immediate, no heap), `Vec<u8>`/`&str`
  into a heap arc-binary term. The alloc counts are pinned constants
  (`ENCODE_BYTES_ALLOCS`, `ENCODE_STR_ALLOCS`) re-pinned only on a deliberate
  term-model change.

## The zero-alloc borrow gate (CI-enforced, not a bench)

`dreamvm-nif/tests/alloc_borrow.rs` is the load-bearing borrow gate and it runs
under `cargo nextest` (so `just preflight`/CI enforces it, unlike the benches).
It asserts something STRONGER than an allocation count: the decoded `&[u8]`/
`&str` slice must ALIAS the source term's byte backing (same pointer, same
length). A borrow that pointed at a fresh copy would both allocate AND fail the
pointer check, so pointer identity subsumes "zero allocs", and it keeps
`dreamvm-nif`'s `unsafe_code = "forbid"` intact (no hand-rolled counting global
allocator needed). The contrast case (`Vec<u8>` decode is a DISTINCT buffer) is
asserted too, so a future change that accidentally made the owned path borrow
(or the borrow path copy) trips it either way.

The `b2b3_conversion` bench ALSO runs an allocation-count net (`alloc_asserts()`
in its `main`, before criterion, via a bench-binary-only `stats_alloc` global
allocator): 0 allocs for the borrow + immediate-scalar set, exactly 1 for the
owned copies, pinned counts for encodes. That net runs on `cargo bench` only;
the CI-enforced subset is `tests/alloc_borrow.rs`. Both exist deliberately:
the test is the always-on gate, the bench net is the fuller pinned-count ledger
that rides the throughput run.

## Baselines (2026-07-11)

**Machine**: AMD Ryzen AI MAX+ 395 (Radeon 8060S), 32 logical CPUs, Linux
7.0.12-arch1-1, rustc 1.94.0, `release` profile.

**Load caveat**: recorded on a SHARED box with other v0.8 lanes building
(load average ~1.6 at capture, having fallen from ~18 earlier in the session,
NOT the fully-quiet host the gate rule wants). These are INDICATIVE absolute
rows for first-pin, captured with reduced criterion timing
(`--warm-up-time 1 --measurement-time 3`). A change adjudicating against these
MUST re-measure both sides interleaved on a quiet host with `instructions:u`;
do not treat a single-digit-percent wall delta against these numbers as a
verdict. Re-pin these rows from a quiet-host run when one is available.

PG-FAST / PG-FULL (`nif1_b1_fast_entry`, 1000 dispatches/iter; per-call =
row / 1000):

| Row                                 | median (1000 calls) | per-call |
|-------------------------------------|---------------------|----------|
| `plus_const_x1000` (PG-FAST)        | 15.09 us            | ~15.1 ns |
| `byte_size_binary_x1000` (PG-FAST)  | 13.53 us            | ~13.5 ns |
| `length_lencost_x1000` (PG-FAST)    | 187.8 us            | ~187 ns  |
| `full_entry_lookup_dispatch_x1000` (PG-FULL) | 36.94 us   | ~36.9 ns |

PG-FULL - PG-FAST(plus) ~= 22 ns: the lookup's share of a cold call site.
`length` is body-dominated (heap-walks a 64-element list), so its entry cost is
a small fraction: it is the control that shows a regression is entry-localized,
not body-wide.

PG-DECODE (`b2b3_decode`, per single conversion):

| Row            | median   |
|----------------|----------|
| `borrow_bytes` | 4.38 ns  |
| `borrow_str`   | 7.73 ns  |
| `owned_vec`    | 21.6 ns  |
| `owned_string` | 22.9 ns  |
| `scalar_u64`   | 1.35 ns  |

PG-ENCODE (`b2b3_encode`, per single conversion):

| Row             | median   |
|-----------------|----------|
| `int_immediate` | 1.64 ns  |
| `bytes_arc`     | 68.5 ns  |

Alloc net (`alloc_asserts()`, printed `b2b3 alloc regression net: OK`): borrow +
immediate-scalar decodes 0 allocs; `Vec<u8>`/`String` decode exactly 1; encode
`i64` 0, `Vec<u8>` 2 (`Arc<[u8]>` copy + boxed cell), `&str` 3.

## Historical reproduction commands

```bash
# PG-DECODE + PG-ENCODE (alloc net runs first, panics on drift)
cargo bench -p dreamvm-nif --bench b2b3_conversion

# The CI-enforced zero-alloc borrow gate (part of `just preflight`)
cargo nextest run -p dreamvm-nif
```

Add `-- --warm-up-time 1 --measurement-time 3` for a fast indicative pass; drop
it for the full-precision criterion run a real adjudication needs. For an A/B
against a change, build both sides and interleave; read `instructions:u`
(`scripts/perf-counters.sh`), not wall, for the verdict.

## Related

- `nif-abi.md`: the boundary perf program (source of the B1-B4 bench ids) and
  the NIF-1/NIF-2 track that shipped these seams.
- `docs/reference/rust-sdk/acceptance.md` gate 2: the GATES-vs-REPORTS split this
  file's "self-relative, never a ratio" rule comes from.
- `docs/perf/README.md`: counters-are-the-verdict measurement discipline.
- `bif_dispatch.rs` (`dreamvm-bif-erlang`) retains canonical name-resolution
  hit and miss measurements. Its owning-term arithmetic dispatch rows are
  retired and remain in Git history. This is distinct from the historical
  PG-FAST and PG-FULL entry measurements above.
