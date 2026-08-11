# Scaled Elixir compiler JIT attribution

## Decision

The current JIT removes material interpreter dispatch work from both scaled
compiler subjects. After subtracting a matched mode-specific control, it
reduces retired instructions by 7.50% for EEx-200 and 3.87% for
Plug.Debugger. Task clock moves by 5.39% and 2.04%, respectively. This clears
the performance plan's 2% integrated floor for the current JIT contribution.

Do not optimize the current leaf-JIT hook or interpreter call funnel from this
result. Both are expiring runtime authorities. The later execution-word-safe
product must preserve the measured benefit while replacing them. The residual
clone, compare, drop, and root observations feed the term and C5 structural
work. They do not authorize another optimization of legacy `Term` ownership.

No disjoint owner-local implementation clears the retention threshold. This
packet changes maintainer evidence only.

## Subjects and provenance

Both binaries came from the same integrated source tree after the BIF and IR
name-resolution frontier audit. Both use the release profile, unsafe arena,
embedded OTP, embedded Elixir, embedded source, jemalloc, and
`test-observability`. The JIT binary additionally enables `unsafe-jit`.

- JIT binary SHA-256:
  `0bfa8b112623c595572e7a07811b3c837b0edeff23a6eeb4626438f0210ad333`
- Interpreter binary SHA-256:
  `206ed3f29ad03a507894f3c2cdd9d004a6aa562d9cd0f4cd308ecbf1fe6be038`
- Host: `zeek`, Linux 7.1.6-arch1-1, x86-64 AMD Ryzen AI MAX+ 395,
  32 logical CPUs, and the `powersave` governor.
- Tools: rustc 1.95.0, perf 7.1.1-1, OTP 29.0.5, and Elixir
  1.20.3-otp-29.
- Scheduler boundary: `+S 1:1`; the process was not CPU-pinned.

EEx uses `scripts/perf-elixir-compiler.exs` with source SHA-256
`d5c68206ea74bb078da4cf129a6252e070f569721b9c56dcb0f96b76b6ce943c`.
Every scaled run compiles exactly `DreamvmEexCompileProbe.N200`, renders 691
bytes, and returns SHA-256
`e19081590f6cca09d1bf261eac735474134cbf6c21a041c17f8e77c092eabc9b`.
The zero-expression control compiles the corresponding empty module and
renders the empty SHA-256 result.

Plug uses `lib/plug/debugger.ex` from the acceptance fixture's locked Plug
1.20.3 tree. The source SHA-256 is
`73d6037ae14677354d6d3ac4a97ace2d8bcf4dd3c5d295bd0dfe80cc56b82d67`;
the fixture lock SHA-256 is
`90d93aa8b66f053e38609307a9d38645590c2ad4aaccf4d1c89afba42d6242bc`.
Every scaled run compiles exactly `Elixir.Plug.Debugger` and returns 214,832
BEAM bytes. Its control starts the same launcher and dependency path, then
prints one marker without compiling the source.

The [machine-readable sidecar](scaled-elixir-compiler-attribution-2026-08-11.json)
retains the raw perf means and relative standard deviations, control
subtractions, stopped-runtime counters, profile totals, and raw-artifact
digests.

## Method and limits

Each perf-stat row uses three repetitions:

```console
perf stat -x, -r 3 \
  -e task-clock:u,cycles:u,instructions:u,branches:u,\
branch-misses:u,cache-misses:u,minor-faults,major-faults -- \
  env ELIXIR_ERL_OPTIONS='+S 1:1' \
  DREAMVM_PERF_RUNTIME_JSON=/absolute/runtime.json \
  /absolute/dreamvm-MODE-observe elixir \
  scripts/perf-elixir-compiler.exs COUNT
```

The measured tree already had the locked acceptance dependencies provisioned.
From a clean tree, provision the exact fixture from the workspace root first:

```console
just acceptance-fixtures
```

Every Plug command ran with
`/home/devuser/projects/dreamvm/acceptance/phoenix_app/deps/plug` as its
working directory. The scaled command was:

```console
perf stat -x, -r 3 -o /absolute/plug-MODE-perf.csv \
  -e task-clock:u,cycles:u,instructions:u,branches:u,\
branch-misses:u,cache-misses:u,minor-faults,major-faults -- \
  env \
  ERL_LIBS=/home/devuser/projects/dreamvm/acceptance/phoenix_app/_build/prod/lib \
  ELIXIR_ERL_OPTIONS='+S 1:1' \
  DREAMVM_PERF_RUNTIME_JSON=/absolute/plug-MODE-runtime.json \
  /absolute/dreamvm-MODE-observe elixir -e \
  'expected = :"Elixir.Plug.Debugger"; mods = Code.compile_file("lib/plug/debugger.ex"); IO.puts("modules=#{length(mods)} exact=#{Enum.map(mods, &elem(&1, 0)) == [expected]} beam_bytes=#{byte_size(elem(hd(mods), 1))}")'
```

The matched no-op control changed only the output paths and final expression:

```console
perf stat -x, -r 3 -o /absolute/plug0-MODE-perf.csv \
  -e task-clock:u,cycles:u,instructions:u,branches:u,\
branch-misses:u,cache-misses:u,minor-faults,major-faults -- \
  env \
  ERL_LIBS=/home/devuser/projects/dreamvm/acceptance/phoenix_app/_build/prod/lib \
  ELIXIR_ERL_OPTIONS='+S 1:1' \
  DREAMVM_PERF_RUNTIME_JSON=/absolute/plug0-MODE-runtime.json \
  /absolute/dreamvm-MODE-observe elixir -e \
  'IO.puts("control=plug")'
```

`MODE` was first `jit` with the recorded JIT binary, then `interp` with the
recorded interpreter binary. The scaled assertion printed
`modules=1 exact=true beam_bytes=214832` in every repetition. The control
printed `control=plug` and compiled no source.

For the measured commands, `/absolute` expanded to
`/home/devuser/dream-slot-3-disk/perf-scaled-compiler`. The raw stat CSVs,
stopped-runtime JSON, output, profile data, and flat reports remain there for
this review. The durable sidecar records their required digests and normalized
values; it does not claim that worktree-external target artifacts are tracked
source files.

`perf stat -r 3` reports an arithmetic mean and relative standard deviation.
It does not retain each repetition as a separate row. The JIT and interpreter
blocks were measured sequentially rather than interleaved. The runtime JSON is
the final repetition's stopped snapshot, not a three-run aggregate. Host work
was active and the process was unpinned, so task clock, cycles, cache misses,
and faults are directional diagnostic signals. Retired instructions are the
primary signal.

Control subtraction removes the mode-specific zero subject from the scaled
subject. EEx-0 still performs one empty compilation, while the Plug control is
a launcher no-op. The subtraction is useful for the JIT on/off attribution,
but it is not a maintained absolute compiler baseline and is not comparable to
the ordinary feature-off rows in `status.md`.

Single additional profiles use user-space instructions, DWARF call chains,
and an 8,192-byte user stack:

```console
perf record -e instructions:u -c PERIOD \
  --call-graph dwarf,8192 -o PROFILE.data -- COMMAND
perf report --stdio --no-children --sort=symbol \
  --show-nr-samples -i PROFILE.data
```

EEx uses period 1,000,003. Plug uses period 4,000,003. All profiles lose zero
samples. A separate `DREAM_JIT_DUMP_DIR` run inventories successful finalized
definitions and machine bytes. That inventory is not the number of admission
attempts, deoptimizations, completions, or resumes. The current observer can
count those outcomes only for one exact selected site, not for a whole
compiler run.

## Perf-stat result

Values below are the arithmetic means after subtracting each mode's control.
The delta is JIT relative to the interpreter, so a negative value removes
work.

| Subject | Metric | JIT | Interpreter | Delta |
| --- | --- | ---: | ---: | ---: |
| EEx-200 | Instructions | 95.828 B | 103.602 B | -7.50% |
| EEx-200 | Task clock | 5.265 s | 5.565 s | -5.39% |
| EEx-200 | Cycles | 26.803 B | 28.208 B | -4.98% |
| EEx-200 | Branches | 17.729 B | 18.095 B | -2.02% |
| Plug.Debugger | Instructions | 327.881 B | 341.080 B | -3.87% |
| Plug.Debugger | Task clock | 20.390 s | 20.815 s | -2.04% |
| Plug.Debugger | Cycles | 103.874 B | 106.305 B | -2.29% |
| Plug.Debugger | Branches | 57.745 B | 57.989 B | -0.42% |

The JIT also increases the control-subtracted cache-miss estimate by 24.43%
for EEx and 11.05% for Plug. Minor faults increase by 13.11% and 19.76%.
Those rows remain visible because the JIT emits about 3.0 to 4.2 million
machine-code bytes during these short compiler processes. They prevent
treating the instruction win as a blanket memory or locality win.

## Runtime counters

Message and ownership boundaries do not explain the JIT difference. EEx has
813 local deliveries, admissions, enqueues, and payload copies in both modes.
Plug has 1,820 local deliveries and admissions, 1,819 enqueues and copies, and
one off-heap detach in both modes. EEx uses 1,000 home-copy operations and
3,000 words in both modes; Plug uses 585 operations and 3,376 words.

| Subject | Counter | JIT | Interpreter | Delta |
| --- | --- | ---: | ---: | ---: |
| EEx-200 | Useful process slots | 9,698 | 9,692 | +0.06% |
| EEx-200 | Minor GC passes | 738 | 738 | 0.00% |
| EEx-200 | Major/full-sweep passes | 49 | 49 | 0.00% |
| EEx-200 | Presented root slots | 1,809,268 | 1,810,190 | -0.05% |
| EEx-200 | Young dropped words | 375,409,212 | 375,444,936 | -0.01% |
| EEx-200 | Major evacuated words | 5,675,490 | 5,675,560 | 0.00% |
| Plug.Debugger | Useful process slots | 20,405 | 20,495 | -0.44% |
| Plug.Debugger | Minor GC passes | 2,026 | 2,098 | -3.43% |
| Plug.Debugger | Major/full-sweep passes | 169 | 169 | 0.00% |
| Plug.Debugger | Presented root slots | 4,629,344 | 4,813,991 | -3.84% |
| Plug.Debugger | Young dropped words | 1,801,838,015 | 1,800,665,574 | +0.07% |
| Plug.Debugger | Major evacuated words | 62,666,910 | 61,521,090 | +1.86% |

JIT execution widens the maximum X-register extent to 1,024 in both subjects,
compared with 21 in the interpreter. EEx presents 8,939 X-register roots under
the JIT and 8,046 in the interpreter. Plug presents 32,335 and 29,387. Total
presented roots still fall by 0.05% and 3.84%, respectively, because Y roots
dominate. The 1,024-slot maximum is therefore a process-density and locality
cost for C5 to remove or justify, not evidence that root scanning owns the
current instruction delta.

## Profile attribution

The JIT profiles retain approximately 105.409 billion EEx events and 329.984
billion Plug events. The interpreter profiles retain approximately 110.892
billion and 343.244 billion.

| Subject and mode | Clone + compare + drop self | Current dispatch self | Evacuate + drain self |
| --- | ---: | ---: | ---: |
| EEx JIT | 33.21% | 13.82% `run_slot` | 1.61% |
| EEx interpreter | 31.76% | 22.86% `run_slot` + `dispatch_instr` | 1.46% |
| Plug JIT | 36.84% | 9.79% `run_slot` | 3.40% |
| Plug interpreter | 36.35% | 15.73% `run_slot` + `dispatch_instr` | 3.44% |

Each aggregate is the sum of displayed self percentages from the flat
`perf report`. Clone, compare, and drop name exactly `tagged::clone_word`,
`compare_terms_iterative`, and `tagged::drop_word`. Current dispatch names all
reported `Dispatcher<P>::run_slot` rows plus `dispatch_instr` where present.
Evacuate and drain name exactly `collector::evacuate_word` and
`collector::drain_pending`; it deliberately does not claim all GC work or
include `collector::reclaim_dead`. The sidecar records each component's symbol,
displayed self percentage, sample count, and flat-report digest.

The denominator changes between modes, so percentages alone are not a saved
instruction count. In approximate event counts, current dispatch falls from
25.36 billion to 14.57 billion for EEx and from 53.99 billion to 32.31 billion
for Plug. This is larger than each full-row reduction and narrowly attributes
the JIT win to removing interpreter dispatch while other JIT work offsets part
of the gain.

Term comparison is the largest Plug self row at 23.40% under the JIT and
22.92% in the interpreter. Hash-map, HAMT, map-update, allocation, and cache
symbols are distributed across the remaining profile. No counter identifies
one map size, update site, scratch allocation, or entry clone. Reopening a map
optimization from the flat profile would repeat the low-ceiling speculation
the performance plan rejects.

The successful JIT dump contains:

| Subject | Finalized entries | Unique MFAs | Machine bytes |
| --- | ---: | ---: | ---: |
| EEx-200 | 727 | 351 | 3,036,127 |
| Plug.Debugger | 1,023 | 550 | 4,220,192 |

Compiler modules dominate the inventory. The leading EEx modules include
`beam_ssa`, `beam_ssa_pre_codegen`, `beam_ssa_codegen`, `cerl`, `sets`, and
`beam_ssa_opt`. Plug adds substantial `Elixir.Module.Types.Descr` coverage.
This proves successful native admission across the real compiler workload. It
does not quantify attempts, typed rejections, deoptimizations, completions, or
resumes.

## Routed follow-ups

- C1 receives the 33% to 37% clone, compare, and drop shares plus the exact
  root and GC movement counters. These observations are acceptance consumers
  for the structural term switch, not permission to deepen legacy ownership.
- C5 must retain the current full-row JIT benefit while replacing the current
  hook and call funnel. Its aggregate workload packet must count attempts,
  typed rejections, completions, deoptimizations, yields, and resumes without
  requiring one exact-site selector.
- Compiler map work remains open only behind size, site, scratch-allocation,
  and entry-clone counters. The flat map/hash samples do not select a local
  candidate.
- The 1,024-slot X extent, cache-miss increase, minor-fault increase, and
  emitted-byte inventory remain C5 density and locality acceptance rows.
- The BIF registry, name-and-arity resolver, entry-IP index, scheduler,
  message, and GC owners are not selected by this packet.
