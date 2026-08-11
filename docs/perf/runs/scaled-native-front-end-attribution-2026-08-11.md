# Scaled native instruction-front-end attribution: 2026-08-11

The current JIT's instruction-cache refill growth does not clear the retained
performance program's integrated floor on the scaled EEx or Plug compiler
subjects. After matched same-mode control subtraction, the JIT adds front-end
stalled cycles equal to 0.101% of interpreter cycles for EEx-200 and 0.631%
for Plug.Debugger. Both are below the 2% integrated threshold. Total L1
instruction-cache misses fall under the JIT in both subjects, and iTLB results
are mixed.

This packet selects no optimization. It records an instruction-locality
constraint for the future C5 product without extending the current interpreter
hook, exact-site selector, scheduler-local JIT cache, or legacy text owner.

The [machine-readable sidecar](scaled-native-front-end-attribution-2026-08-11.json)
contains every raw arithmetic mean and relative standard deviation, the exact
control subtraction, normalized event rates, fixture and binary identities,
and the digest of every raw artifact.

The complete compact result set is also retained in the
[durable evidence archive][front-end-evidence]. It preserves the historical
external path, original raw and event-block manifests, every CSV, stdout,
stderr, and smoke row, and a committed-subset manifest. Only the two copied
release binaries are omitted; their reviewed identities remain below and in
the sidecar. The committed-subset manifest covers 87 archived files other than
itself and has SHA-256
`8116ffd020912d64929679c4cbc39619224ac66886d9498eb9d6417ec4046fb8`.

[front-end-evidence]: ../evidence/scaled-native-front-end-attribution-2026-08-11/README.md

## Why this measurement

The preceding
[scaled compiler attribution](scaled-elixir-compiler-attribution-2026-08-11.md)
found that the JIT removes 7.50% of EEx-200 retired instructions and 3.87% of
Plug.Debugger retired instructions. Its successful-finalization inventory
contained about 3.0 MB and 4.2 MB of machine code, respectively, while the
generic cache-miss and minor-fault rows increased. Generic cache misses do not
separate instruction and data traffic, and finalized text bytes do not prove a
front-end cost.

The current exact-site native observer retains a selected definition,
callsite, and target MFA. It is not a workload denominator. The current JIT
code observer retains exact source identities and reports compile, text,
binding, cache, and duplicate-source work, but not exhaustive native execution
terminals. Extending either current mechanism would preserve the expiring
interpreter hook or legacy JIT owner as the shape of future C5 evidence.

This run therefore uses existing Zen 5 hardware counters around ordinary
release binaries. It adds no runtime observer, storage, branch, identity, or
content retention.

## Subjects and output identity

The binaries were built from one source tree without `test-observability`:

```console
cargo build -p dreamvm-cli --release
cargo build -p dreamvm-cli --release --no-default-features \
  --features unsafe-arena,embedded-otp,embedded-elixir,embedded-source,alloc-jemalloc
```

The default JIT binary has SHA-256
`a590a6f665ebde55d2da5f875cb136d86ce04592d3e88d1bf35a16c22be32be6`.
The feature-matched interpreter binary has SHA-256
`906f56684f7b32879f9ba8e6acb0c2c2d60199c7553fb2cc18b826caeed4b027`.

EEx used `scripts/perf-elixir-compiler.exs`, whose SHA-256 is
`d5c68206ea74bb078da4cf129a6252e070f569721b9c56dcb0f96b76b6ce943c`.
Every scaled repetition compiled `DreamvmEexCompileProbe.N200`, rendered 691
bytes, and returned SHA-256
`e19081590f6cca09d1bf261eac735474134cbf6c21a041c17f8e77c092eabc9b`.
Every control compiled `DreamvmEexCompileProbe.N0` and rendered the empty
SHA-256 result.

Plug used the locked 1.20.3 source with SHA-256
`73d6037ae14677354d6d3ac4a97ace2d8bcf4dd3c5d295bd0dfe80cc56b82d67`.
The fixture lock SHA-256 is
`90d93aa8b66f053e38609307a9d38645590c2ad4aaccf4d1c89afba42d6242bc`.
Every current JIT and interpreter repetition compiled exactly
`Elixir.Plug.Debugger` and returned 216,436 BEAM bytes. This is the current
identity already reviewed in the
[scaled code-service attribution](scaled-code-service-attribution-2026-08-11.md).
The earlier 214,832-byte scaled compiler identity is historical. Source, lock,
and tool hashes are unchanged, so this record does not assign a cause to the
output evolution.

C BEAM returns 218,496 bytes for the same current command. That value is
separate oracle context, not a substitute for either DREAM output identity and
not a parity adjudication in this packet.

The canonical fixture command fetched the locked dependencies and then failed
at its final audit because the locked Phoenix.LiveView 1.1.30 has advisory
EEF-CVE-2026-64941:

```console
just acceptance-fixtures
```

The advisory is unrelated to this local compiler attribution. It is retained
as a provisioning failure rather than reported as a passing fixture gate.

## Method

The host was `zeek`, Linux 7.1.6-arch1-1, on an AMD Ryzen AI MAX+ 395 with 32
logical CPUs, the `amd-pstate-epp` driver, and the `powersave` governor. The
process used `+S 1:1` and was not CPU-pinned. Tools were rustc 1.95.0, perf
7.1.1-1, OTP 29.0.5, and Elixir 1.20.3-otp-29.

Each row uses `perf stat -x, -r 3`. Perf reports the arithmetic mean and
relative standard deviation. Runs were event-blocked and then mode-blocked,
not interleaved. Every event reports 100% time enabled. The three blocks avoid
hardware-counter multiplexing:

```text
A: task-clock:u, cycles:u, instructions:u, stalled-cycles-frontend:u,
   ic_tag_hit_miss.instruction_cache_miss:u
B: task-clock:u, cycles:u, instructions:u, ic_cache_fill_l2:u,
   ic_cache_fill_sys:u
C: task-clock:u, cycles:u, instructions:u,
   bp_l1_tlb_miss_l2_tlb_hit:u,
   bp_l1_tlb_miss_l2_tlb_miss.all:u
```

For each block, `EVENTS` was the corresponding comma-separated list. EEx used
this exact shape with `COUNT` set to 0 and 200 in each mode:

```console
perf stat -x, -r 3 -o /absolute/eexCOUNT-MODE-BLOCK.csv \
  -e "$EVENTS" -- \
  env ELIXIR_ERL_OPTIONS='+S 1:1' \
  /absolute/dreamvm-MODE elixir \
  scripts/perf-elixir-compiler.exs COUNT
```

Plug ran from `acceptance/phoenix_app/deps/plug`. The scaled command was:

```console
perf stat -x, -r 3 -o /absolute/plug-MODE-BLOCK.csv \
  -e "$EVENTS" -- \
  env \
  ERL_LIBS=/home/devuser/projects/dreamvm/acceptance/phoenix_app/_build/prod/lib \
  ELIXIR_ERL_OPTIONS='+S 1:1' \
  /absolute/dreamvm-MODE elixir -e \
  'expected = :"Elixir.Plug.Debugger"; mods = Code.compile_file("lib/plug/debugger.ex"); IO.puts("modules=#{length(mods)} exact=#{Enum.map(mods, &elem(&1, 0)) == [expected]} beam_bytes=#{byte_size(elem(hd(mods), 1))}")'
```

The matched Plug control changed the output path and expression:

```console
perf stat -x, -r 3 -o /absolute/plug0-MODE-BLOCK.csv \
  -e "$EVENTS" -- \
  env \
  ERL_LIBS=/home/devuser/projects/dreamvm/acceptance/phoenix_app/_build/prod/lib \
  ELIXIR_ERL_OPTIONS='+S 1:1' \
  /absolute/dreamvm-MODE elixir -e \
  'IO.puts("control=plug")'
```

Here `/absolute` expanded to
`/home/devuser/dream-slot-3-disk/perf-c5-front-end`. Each normalized value is
the scaled arithmetic mean minus the same-mode control mean from the same event
block. Task clock, cycles, and instructions repeat in every block as a
normalization check. Values from different blocks are not pooled.

The host was active and unpinned. Retired instructions are deterministic
directional evidence, while task clock and cycles remain sensitive to host
conditions. `stalled-cycles-frontend` is the perf alias for issue-idle cycles
on this host. It overlaps other front-end causes and is a conservative upper
bound, not causal I-cache time or a removable-cycle count.

## Control-subtracted front-end result

Block A gives the integrated ceiling. The delta is JIT minus interpreter.

| Subject | Metric | JIT | Interpreter | Delta |
| --- | --- | ---: | ---: | ---: |
| EEx-200 | Instructions | 84.764 B | 92.641 B | -8.50% |
| EEx-200 | Cycles | 23.991 B | 25.615 B | -6.34% |
| EEx-200 | Front-end stalled cycles | 3.624 B | 3.598 B | +0.72% |
| EEx-200 | L1 instruction-cache misses | 4.289 B | 4.444 B | -3.49% |
| Plug.Debugger | Instructions | 297.635 B | 310.844 B | -4.25% |
| Plug.Debugger | Cycles | 96.632 B | 97.123 B | -0.51% |
| Plug.Debugger | Front-end stalled cycles | 14.004 B | 13.391 B | +4.58% |
| Plug.Debugger | L1 instruction-cache misses | 14.930 B | 15.182 B | -1.66% |

The positive stalled-cycle excess is 25,885,851 cycles for EEx and 613,063,552
cycles for Plug. Relative to the corresponding interpreter cycle total, those
are conservative integrated ceilings of 0.101% and 0.631%. Both are below the
2% floor.

Normalizing L1 misses by retired instructions reveals a small density cost
despite the lower total. EEx records 50,604 JIT versus 47,974 interpreter
misses per million instructions. Plug records 50,162 versus 48,843. This is a
locality constraint, but reduced total instructions keep it below the
integrated gate.

## Refill and iTLB corroboration

Instruction-cache refill traffic rises under the JIT:

| Subject | Metric | JIT | Interpreter | Delta |
| --- | --- | ---: | ---: | ---: |
| EEx-200 | L2 line fills | 726,962,247 | 693,713,257 | +4.79% |
| EEx-200 | System or peer-cache line fills | 13,742,142 | 7,796,013 | +76.27% |
| Plug.Debugger | L2 line fills | 2,630,890,998 | 2,288,909,505 | +14.94% |
| Plug.Debugger | System or peer-cache line fills | 64,716,212 | 34,661,857 | +86.71% |

The large percentages on system fills apply to small counts relative to total
cycles. They do not turn refill events into stall time, and they do not
override the sub-2% stalled-cycle ceiling.

The iTLB directions are mixed:

| Subject | Metric | JIT | Interpreter | Delta |
| --- | --- | ---: | ---: | ---: |
| EEx-200 | L1 miss, L2 hit | 179,672,589 | 186,572,348 | -3.70% |
| EEx-200 | L1 and L2 miss | 84,643 | 40,594 | +108.51% |
| Plug.Debugger | L1 miss, L2 hit | 666,060,584 | 627,507,151 | +6.14% |
| Plug.Debugger | L1 and L2 miss | 472,103 | 511,065 | -7.62% |

The full iTLB-miss counts remain tiny relative to the workload's retired
instructions, and the subjects disagree on direction. They do not corroborate
a shared integrated owner.

## Decision

No current text-layout, cache, or hook optimization is selected:

- the conservative front-end stalled-cycle ceiling is below 2% in both
  representative compiler subjects;
- total L1 instruction-cache misses decrease rather than increase;
- refill counts expose a real density and placement constraint, but are event
  counts rather than removable cycles; and
- iTLB outcomes are mixed and the double-miss counts are small.

The future C5 product should preserve this packet as a locality constraint when
it selects the executable product, text store, binding directory, and code
lifetime. This evidence does not authorize optimizing or retaining the current
interpreter hook, JIT cache, exact-site selector, raw-address registry, or
legacy text owner. It also does not close the separate open requirement for
C5-owned aggregate admission, typed rejection, completion, deoptimization,
yield, and resume counters.

Documentation effect: this is maintainer-only performance evidence. Runtime
behavior, public API, and user documentation do not change.
