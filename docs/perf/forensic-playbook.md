# Structural performance forensics

Use these methods when timing or counter ratios show a regression and you need
exact code, layout, machine-instruction, cache, and allocation attribution
before changing runtime structure. Follow the
[quiet-host procedure](quiet-host-measurement.md) whenever wall time, task CPU,
cycles, or cache misses are interpreted. Keep all raw captures, disassemblies,
profiles, and scratch probes in an external `$WORKDIR` outside the repositories.

## Separate cold startup from steady-state slopes

Cold CLI startup retires substantial fixed work before the requested MFA runs.
Any single-point command under roughly two seconds mixes that fixed startup
floor with per-operation execution cost, which can make an unchanged or faster
loop appear regressed.

Always pair a small control input (`N_lo`) with a larger input (`N_hi`) on the
same frozen executable and compute the marginal slope:

```text
per_op_cost = (metric(N_hi) - metric(N_lo)) / (N_hi - N_lo)
```

Report both the whole-command figure (when required by a maintained row) and the
marginal slope so boot regressions and steady-state regressions are never
conflated.

## Hardware PMU stall decomposition

User-space retired instructions (`instructions:u`) are deterministic across host
load on fixed-work inputs (excluding wall-timer workloads) and provide a fast
first screen. On a verified quiet core, collect cache and TLB events alongside
instructions and cycles in one pass:

```console
taskset -c "$MEASURE_CPU" perf stat -x';' \
  -e task-clock,cycles:u,instructions:u,branches:u,branch-misses:u,L1-dcache-loads:u,L1-dcache-load-misses:u,dTLB-load-misses:u,L1-icache-load-misses:u \
  -- "$DREAM_BIN" run "$FIXTURES/ring.beam" ring:run/2 1000 750000 --pa "$FIXTURES"
```

Diagnostic signatures:

- High `instructions:u` delta with high IPC (`> 3.5`): redundant software
  staging, validation, copying, or repeated conversions.
- High `L1-dcache-load-misses:u` and `dTLB-load-misses:u` with depressed IPC:
  per-process or per-operation working-set bloat exceeding L1D and L2 capacity.
- High cold-start `L1-icache-load-misses:u`: monomorphization, drop-glue, or
  large cold inline state expanding `.text`.

## Scoped-DWARF call-graph profiling

Full workspace `debug = 2` builds with embedded archives produce multi-gigabyte
binaries and slow symbolication. For call-graph attribution, build a slim
runtime binary (`--no-default-features`) with line/debug info and frame
pointers, supplying OTP from `mise`:

```console
CARGO_PROFILE_RELEASE_DEBUG=1 \
RUSTFLAGS="-C force-frame-pointers=yes" \
  cargo build --release --locked --no-default-features -p dreamvm-cli --bin dreamvm

DREAM_OTP_ROOT="$(mise where erlang)" taskset -c "$MEASURE_CPU" \
  perf record -F 4000 -e instructions:u --call-graph fp -o "$WORKDIR/perf.data" \
  -- "$SLIM_DWARF_BIN" run "$FIXTURES/subsys_etf.beam" subsys_etf:run/1 80 --pa "$FIXTURES"

perf report -i "$WORKDIR/perf.data" --stdio --no-inline --percent-limit 0.35 \
  > "$WORKDIR/incl.txt"
perf report -i "$WORKDIR/perf.data" --stdio --no-inline --no-children --percent-limit 0.30 \
  > "$WORKDIR/self.txt"
```

Two rules keep `perf report` fast and accurate:

1. Always pass `--no-inline` on large Rust DWARF binaries. Reconstructing inline
   frames across gigabyte-scale `.debug_info` takes minutes and obscures
   call-tree rollups; `--no-inline` finishes in seconds.
2. Check the share of `BootExecutor::run` vs `Scheduler::run_entry` at the top
   of `incl.txt`. Normalize subtrees under `Scheduler::run_entry` by its total
   share so startup samples do not dilute steady-state percentages.

## Exact struct layouts and cache-line geometry

`pahole` is slow on large monomorphized Rust `.debug_info` sections and can
misreport complex Rust enum niches. Use nightly `rustc` type-size output on the
specific crate under study instead:

```console
RUSTC_BOOTSTRAP=1 cargo +nightly rustc -p dreamvm-interp --release \
  -- -Z print-type-sizes > "$WORKDIR/interp-type-sizes.txt"
```

Inspect total byte size, alignment, enum variant payload sizes (a single large
variant inflates every `Result` or holder move), and field offsets relative to
64-byte cache lines. Hot interpreter fields belong in the first one to two cache
lines; cold parked continuations belong behind fallibly admitted pointers rather
than inline ahead of hot registers.

## Complete ABI-level per-operation allocation census

Internal Rust test counters that wrap only one allocator layer can miss direct
arena allocations or cross-thread runtime spawns. To capture 100% of steady-state
heap allocations on a release-optimized DWARF binary without Valgrind
perturbation, use a headless Python-in-GDB script across paired `N_lo` and
`N_hi` runs:

1. Arm breakpoints after boot (`admit_boot_init_identity`) and disarm before CLI
   result formatting (`pretty_format_result`) so boot and teardown allocations
   are excluded.
2. Inside every Python `Breakpoint.stop()` handler, run
   `gdb.execute("set language c")` before reading x86-64 ABI registers (`$rdi`,
   `$rcx`, `$rdx`, `$r9`); GDB's Rust expression parser rejects raw register
   names when stopped in a Rust frame.
3. Hook all five disjoint non-inlined allocator ABI entrypoints (`arena::alloc`
   itself is `#[inline]`):
   - `___rust_alloc` (`size = $rdi`)
   - `___rust_alloc_zeroed` (`size = $rdi`)
   - `___rust_realloc` (`new_size = $rcx`)
   - `dreamvm_alloc::provider::DirectProvider::allocate_direct` (`size = $rdx`,
     ignoring `size == 0`)
   - `dreamvm_alloc::provider::DirectProvider::resize_direct` (`new_size = $r9`)

Subtracting `(count(N_hi) - count(N_lo)) / (N_hi - N_lo)` by caller backtrace
yields exact per-hop or per-call allocation counts and byte volumes.

## Three-way native machine-code comparison

To compare generated execution directly against C BEAM's JIT (`BeamAsm`):

```console
"$(mise where erlang)/bin/erl" +JDdump true -noshell -pz "$FIXTURES" \
  -eval 'code:ensure_loaded(subsys_binparse), erlang:halt(0).'
```

This writes `<module>.asm` in the current directory (run inside `$WORKDIR`),
showing exact x86-64 instructions emitted per BEAM opcode for side-by-side
comparison with `llvm-objdump -d --demangle` and Cranelift lowering in
`crates/dreamvm-jit-cranelift/`.

## Known tooling pitfalls

- **Valgrind (`callgrind` / `dhat`) SIGSEGV on Linux raw vDSO reads:** `rustix`
  clock initialization in `dreamvm-timer` can fault under Valgrind emulation and
  leave `vgcore.*` files behind. Prefer hardware `perf record` and scripted
  `gdb` allocation censuses.
- **OTP `erl -pa "$FIXTURES"` startup crash:** `crates/dreamvm-test-fixtures/fixtures`
  contains test modules (such as `global.beam`) whose names collide with OTP
  `kernel` modules. Always pass `-pz "$FIXTURES"` (append to code path), never
  `-pa`, when invoking `erl`.
- **`bloaty -d compileunits` 32-bit overflow:** `bloaty` can overflow on ELF
  files exceeding `1 GiB` with DWARF enabled. Use `bloaty` on ordinary release
  binaries for section diffs (`.text`, `.rodata`, `.bss`) and `nm --demangle
  --size-sort --radix=d` grouped by crate prefix for symbol-level attribution,
  paying special attention to `core::ptr::drop_in_place<...>` volume.
- **Slim binary boot without `DREAM_OTP_ROOT`:** `--no-default-features` omits
  the embedded OTP archive; always set `DREAM_OTP_ROOT="$(mise where erlang)"`
  when profiling slim builds.
