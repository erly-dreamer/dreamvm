# dreamvm-bif-zstd

Milestone: v0.7 (NIF-5, the first NIF-boundary consumer).

## What this crate is

The OTP 28 `zstd` stdlib module's one-shot codec, as native dirty-CPU BIFs:
`zstd:compress/1` and `zstd:decompress/1`. OTP's `zstd` is NIF-backed; DREAM
fake-`ok`s its `load_nif` (in `dreamvm-interp`'s `runtime_code_loading.rs`
already-loaded set) so `zstd.beam` commits, and answers the MFAs natively (ADR
0025: "NIF support" = the Erlang-visible contract satisfied by Rust, the `.so`
never loads). Closes the `zstd` honest-`notsup` surface.

The crate is the `crypto`/`dreamvm-bif-crypto` shape 1:1 (a `BIF_REGISTRY`
extended into the merged table by `dreamvm::build_bif_table`, plus inventory).

## Layer

Layer 6 (a BIF crate), depends on `dreamvm-term`, `dreamvm-error`,
`dreamvm-bif-traits`, `dreamvm-bif-macro`, `dreamvm-resources`, `dreamvm-nif`,
`erly-symbols`, `inventory`, `tokio`, and the C-backed `zstd` crate.

## Backend (ADR 0021 necessary-FFI)

libzstd via the C `zstd` crate, isolated to `backend.rs`. No mature pure-Rust
zstd *encoder* exists (`ruzstd` is decode-only; `rust-zstd` is 0.1.0/unproven),
so compress requires the C library; using it for decompress too keeps one mature
codec + one API. This is the same FFI posture as `dreamvm-bif-crypto`'s `ring`
(ADR 0021, module-isolated), NOT ADR 0009 perf-unsafe. libzstd (1.5.x) is the
same library OTP bundles, so frames interoperate. Daniel-ratified 2026-07-03.

## Dirty-CPU + the cancel token

Both BIFs are `#[bif(schedule = "dirty_cpu")]` (NIF-4): the body runs on the
tokio blocking pool behind the cancellable trap, freeing the scheduler thread.
libzstd is one-shot (`encode_all`/`decode_all`), a single uninterruptible C
call, so the closure observes cancellation only at ENTRY -- the documented
non-checkpointing-CPU-closure limit. A streaming surface (later) could
checkpoint between blocks.

## Differential (ADR 0008) -- a PRINCIPLED, KNOWN divergence

zstd frames are non-canonical (libzstd's own output varies by version / level /
platform), so `compress` output is NOT byte-compared to OTP's -- over-strict and
unachievable. The differential is cross-impl ROUND-TRIP (`dreamvm-test/tests/
zstd_diff.rs`): decompress is byte-EXACT against OTP frames (the strong half);
compress round-trips (`decompress(compress(X)) == X`, and each impl reads the
other's frames). Same non-silent-divergence discipline as the file-BIF
`{error, closed}` deviation, documented here + at the test.

## First-surface scope (flagged notsup, never silent)

Shipped: `compress/1` (libzstd default level 3), `decompress/1`, over BINARY
input. Deferred (each a documented `notsup` / `badarg` until its surface lands):
`compress/2` + `decompress/2` option maps (compressionLevel + the advanced
params); iodata (iolist) input (`Vec<u8>` decodes from a binary only); the
streaming/context/dict API (the `Resource<T>` surface); `term_to_binary(T,
[{compressed, zstd}])` (a separate erts surface reusing this backend).

## Open issue (blocks the VM-level differential): dirty-trap driving

Dispatch is NOT the problem -- native-BIF-wins routes `zstd:compress` to the
native BIF correctly (proven: a NON-dirty build of these BIFs round-trips
through the full VM via `Vm::call`). The gap is the dirty-cpu path: a
`#[bif(schedule="dirty_cpu")]` BIF returns a `spawn_blocking` trap, and through
the `Vm::run_scheduled` embedding facade -- a `new_current_thread()` runtime
`.enter()`d and driven synchronously by a manual `run_entry` loop -- the
blocking closure never runs / the trap never resumes, so `Vm::call("zstd", ...)`
hangs. `zstd_diff.rs`'s VM tests are `#[ignore]`d pending this.

This is broader than the test: any embedded/synchronous VM use of a dirty BIF
(and, by the same attribution+runtime gating, the file BIFs when they trap)
would hang in `run_scheduled` if it cannot drive spawn_blocking traps. The
resolution -- whether `run_scheduled` should drive dirty traps, or dirty BIFs
resolve only under the daemon `run()` loop (a real multi-thread runtime pumping
the blocking pool) and the differential should use the daemon harness (the
`file_diff_oracle` BootExecutor + `sched.run()` shape) -- is a scheduler-tier
decision flagged to the lead.
