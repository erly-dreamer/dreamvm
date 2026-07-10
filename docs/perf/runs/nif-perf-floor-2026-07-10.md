# NIF-surface perf floor (B7 / B2 / B3 / B8) -- 2026-07-10

Lane NF. Task #24 (adopted 2026-07-10): a REPORT-FIRST throughput floor for the
re-authored NIF surfaces (crypto / jiffy / zstd) plus the standing
allocation-count conversion regression net. Gates nothing unless a surface is
grossly off; this run adjudicates each surface against the design budgets.

Artifacts:
- `scripts/perf-nif.sh` -- the B7 cross-VM harness (mirrors `perf-subsystems.sh`).
- `docs/perf/rigs/nif_perf.erl` -- the shared driver both VMs run.
- `crates/dreamvm-nif/benches/b2b3_conversion.rs` -- B2/B3 alloc-assert + throughput.
- `crates/dreamvm-ir/tests/b8_nif_boot_scan.rs` -- B8 boot-scan structural test.

## B7 -- cross-VM throughput

Method: both VMs load the SAME `nif_perf.beam` (compiled once by the pinned
OTP 29.0.1 `erlc +deterministic`) and run the SAME entry through their
`erl -noshell -eval` front door. Each row prints one deterministic differential
answer any conforming impl reproduces (a crc32 fold, invariant to the benign
representation freedoms -- see the rig header); the harness gates the row on
answer equality before trusting counters. Per-(VM,+S) boot counters are
subtracted. `perf stat -r 5`, OTP `+sbwt none`, DREAM default parking, +S1.

Sizes: crypto hash/AEAD 1 MiB payload x 1200 / 1500; jiffy a 200-record JSON
document (~23 KB encoded) x 2000; zstd 1 MiB x 800. Sized so both VMs clear
their ~0.73-0.84 B-instruction boot floor (share < ~25%).

Boot baseline @ +S1: DREAM 836.3M ins / 497.5M cyc; C BEAM 734.0M ins / 417.3M cyc.

| surface       | metric | DREAM (net) | C BEAM (net) | ratio | boot-share D/C | verdict |
|---------------|--------|-------------|--------------|-------|----------------|---------|
| crypto_hash   | ins    | 3.712 B     | 3.892 B      | 0.95  | 18% / 16%      | within 1.5x (PARITY) |
|               | cyc    | 2.834 B     | 2.835 B      | 1.00  |                | |
| crypto_aead   | ins    | 62.570 B    | 2.207 B      | 28.35 | 1% / 25%       | **GROSSLY-OFF** (budget 1.5x) |
|               | cyc    | 34.317 B    | 1.226 B      | 27.98 |                | |
| jiffy_encdec  | ins    | 21.841 B    | 7.196 B      | 3.04  | 4% / 9%        | needs-a-lane (budget 2.0x) |
|               | cyc    | 10.663 B    | 1.607 B      | 6.64  |                | |
| zstd_rt       | ins    | 2.941 B     | 7.258 B      | 0.41  | 22% / 9%       | report-only (BETTER) |
|               | cyc    | 1.700 B     | 1.795 B      | 0.95  |                | |

ratio = (DREAM - DREAM_boot) / (CBEAM - CBEAM_boot), lower is better. Read ins
WITH cyc.

### Per-surface verdicts

- **crypto hash -- PARITY (0.95x ins / 1.00x cyc).** `crypto:hash(sha256, 1MiB)`
  is at parity with OTP's OpenSSL SHA-256. DREAM's hash path is backed by `ring`
  (BoringSSL assembly), the same class as OpenSSL. Within the 1.5x budget. No
  action.

- **crypto AEAD -- GROSSLY OFF (~28x ins / ~28x cyc).** `aes_256_gcm`
  encrypt+decrypt of 1 MiB is ~28x the instructions of OTP's OpenSSL AES-GCM.
  This is a real no-surprises violation on any AEAD-heavy workload (TLS record
  crypto that does NOT go through rustls, `crypto_one_time_aead` in application
  code). It is a REPORT with a profile (below), NOT fixed in this lane.

- **jiffy -- OVER BUDGET (3.04x ins / 6.64x cyc).** `jiffy:encode`+`decode` of a
  realistic 200-record JSON document is ~3x the instructions and ~6.6x the
  cycles of the real jiffy 2.0.1 C NIF. Over the 2.0x budget but not grossly
  off. The cycles ratio being ~2x the instructions ratio points at a
  memory-bound gap (allocation / copying in the serde_json parse + EJSON-tuple
  construction), not raw instruction count -- a jiffy lane should profile that.
  Needs-a-lane.

- **zstd -- BETTER THAN OTP (0.41x ins / 0.95x cyc).** `zstd:compress`+
  `decompress` round-trip: DREAM runs at 0.41x the instructions and 0.95x the
  cycles of OTP's C zstd NIF (both drive the SAME OTP `zstd.beam` orchestration;
  DREAM answers the `-nifs` leaves over libzstd). zstd was scoped as a
  CAPABILITY lever, not a ratio lever (nif-abi.md "Attribution"); it satisfies
  the floor and then some. No action.

### crypto AEAD profile (the grossly-off surface)

`perf record -g` on a DREAM-only `crypto_aead(1 MiB, 600)` run
(`scratchpad/lane-nf-aead.perf`):

```
65.81%  <aes::autodetect::Aes256 as cipher::block::BlockEncrypt>::encrypt_with_backend::inner
22.45%  polyval::backend::clmul::Polyval::mul          (GHASH, hardware pclmulqdq)
 2.42%  dreamvm_bif_crypto::cipher::gcm_op_raw::{{closure}}   (DREAM glue)
 1.45%  polyval::backend::autodetect::...::update_with_backend
```

88% of the cost is in the RustCrypto `aes-gcm` primitives (AES block encrypt +
polyval GHASH); only ~2.4% is DREAM's `gcm_op_raw` boundary glue. So the gap is
the crypto LIBRARY's bulk throughput, NOT DREAM's native-boundary wiring.

Root cause: DREAM's AES-GCM is pure-Rust RustCrypto `aes` 0.8 + `aes-gcm` 0.10.
The binary DOES contain the AES-NI intrinsics (`aes::ni::*` symbols +
`aes::autodetect::aes_intrinsics::init_get` runtime detection) and GHASH runs on
hardware `clmul`, so this is NOT a software-AES fallback -- it is that
RustCrypto's `aes-gcm` drives the block cipher one block at a time through the
autodetect wrapper and runs AES-CTR + GHASH as two separate passes, where
OpenSSL uses a pipelined, stitched AES-GCM. The `crypto:hash` parity vs the AEAD
gap is the same story from both ends: `ring`-backed paths match OpenSSL, the
RustCrypto-backed AEAD path does not.

Lead (NOT this lane): `ring` is already a `dreamvm-bif-crypto` dependency and
`ring::aead` exposes `AES_128_GCM` / `AES_256_GCM` (BoringSSL asm, OTP-class).
The common `crypto_one_time_aead` case (96-bit IV, 16-byte tag, aes_128/256_gcm)
could route through `ring::aead`, falling back to the RustCrypto path for the
exotic cases `ring` does not cover (aes_192_gcm, non-96-bit IVs via manual J0,
custom tag lengths). NOTE: ADR 0026's `c-openssl` feature is explicitly scoped
to the exotic CORRECTNESS tail that returns `notsup` (brainpool / binary curves
/ Ed448 / DSA / SLH-DSA); it does NOT reroute mainline AES-GCM, so it is NOT the
escape hatch here. Closing this gap needs a new lane (the `ring::aead` fast path)
or a fresh decision to extend the perf-routing posture.

### B7 oracle honesty notes

- **crypto**: both VMs ship the standard `crypto` module; the eval string is
  symmetric. DREAM answers natively (ring / RustCrypto), OTP via its C NIF
  (OpenSSL). Clean.
- **zstd**: `zstd` is OTP stdlib (both VMs ship `zstd.beam`); DREAM implements
  the `-nifs` leaves natively, OTP uses its C NIF. Both run the SAME beam
  orchestration. Clean and symmetric. No `ezstd` / CLI oracle needed.
- **jiffy**: jiffy is a hex package, NOT stdlib. DREAM answers
  `jiffy:encode/decode` natively from its BIF table (no beam). The OTP side runs
  the REAL jiffy 2.0.1 (beam + C NIF), provisioned once via
  `rebar3` into `~/.cache/dream-nif-perf/jiffy_build` and added to the OTP run's
  path with `-pa` (auto-detected by the harness; the row SKIPS with a
  provisioning note if absent). jiffy 2.0.1 is the version DREAM's surface
  matches byte-for-byte. One measured asymmetry, documented: the OTP side pays a
  one-time jiffy-NIF dlopen inside the workload (DREAM does not) -- negligible
  over 2000 iters, and it inflates the OTP net (making DREAM look BETTER, not
  worse), so it does not soften the over-budget finding.
  - A representation freedom surfaced while building the rig: real jiffy's
    `encode` returns IODATA (`[Binary]`); DREAM's returns a flattened binary.
    Both are valid iodata; `crc32` / `iolist_size` flatten first, so the
    differential is invariant. The rig never calls `byte_size` on encode output
    (which would badarg on OTP). This is an additive-compatible difference (a
    binary IS valid iodata), not a divergence.

Reproduce: `DREAM_CLI_BIN=<release dreamvm> scripts/perf-nif.sh` (defaults are
the sizes above). All rows are correctness-gated; a mismatch fails the row loud.

## B2 / B3 -- conversion allocation regression net

`crates/dreamvm-nif/benches/b2b3_conversion.rs`. A counting global allocator
(`stats_alloc`, a bench-only dev-dependency -- keeps `dreamvm-nif` at
`unsafe_code = "forbid"`, no `unsafe` in the bench) measures the allocation
delta around ONE conversion call. Asserts (verified this run):

| conversion                     | allocs | invariant |
|--------------------------------|--------|-----------|
| decode `&[u8]` (borrow)        | 0      | zero-copy: aliases the term backing |
| decode `&str` (borrow)         | 0      | zero-copy + UTF-8 validate in place |
| decode `u64` / `i64` (immediate) | 0    | scalar off a smallint |
| decode `bool` / `f64`          | 0      | atom content-compare / float read |
| decode `Vec<u8>` (owned)       | 1      | exactly one owning copy |
| decode `String` (owned)        | 1      | exactly one owning copy |
| encode `i64` (immediate)       | 0      | no heap term |
| encode `Vec<u8>`               | 2      | `Vec`->`Arc<[u8]>` copy + boxed-term cell (pinned) |
| encode `&str`                  | 3      | owned `Vec<u8>` + the two above (pinned) |

The zero counts are the load-bearing NIF-2 invariant (borrows == 0 allocs). The
owned/encode counts are a regression net pinned to the current term model: an
intentional term-model change (e.g. immediate atoms, task #40) re-pins them, an
accidental extra allocation trips them.

Throughput (criterion, dev box): decode borrow `&[u8]` ~4.3 ns, `&str` ~7.5 ns,
scalar `u64` ~1.4 ns, owned `Vec<u8>` ~20.8 ns, owned `String` ~22.6 ns.

## B8 -- boot-scan

`crates/dreamvm-ir/tests/b8_nif_boot_scan.rs`. The `-nifs([...])` native
intercept the lower pass runs on EVERY module load must not impose a per-module
scan cost that grows with the module or with the registered-NIF count. It is
O(functions) with O(1) per function: the boot dispatch table is built once
(`BifTable::new` walks the linker inventory a single time into an FxHashMap), and
per function the intercept does a bounded `first_body_instruction_index` probe
from that function's own `func_start` plus -- only when the first body
instruction is `NifStart` -- exactly one O(1) `resolve_bif` hashmap lookup.

The test lowers a module with one `-nifs`-shaped function plus a growing tail of
ordinary call-free functions (1 / 8 / 64 / 512) through a counting `BifResolver`
and asserts the `resolve_bif` consult count stays fixed at 1 regardless of module
size. A regression that reintroduced a per-function full-module or
full-inventory re-scan would grow the count with the tail and trip it. Passes.

## Validation

`just gate` (fmt + clippy --workspace --all-targets + check-layers + fixture
provenance + trace-oracle): green. `cargo test --workspace --no-run`: green.
B2/B3 asserts + throughput run under `cargo bench -p dreamvm-nif --bench
b2b3_conversion`. B8 under `cargo test -p dreamvm-ir --test b8_nif_boot_scan`.

## Follow-on (leads, not this lane)

1. **crypto AEAD ~28x** -- route common-case `aes_{128,256}_gcm`
   `crypto_one_time_aead` through `ring::aead` (already a dep), RustCrypto
   fallback for the exotic cases. Needs a lane / decision (ADR 0026 does not
   cover it). The single grossly-off surface.
2. **jiffy ~3x ins / ~6.6x cyc** -- profile the encode/decode allocation +
   copy churn (the cycles/instructions gap says memory-bound). Over budget,
   needs-a-lane.
