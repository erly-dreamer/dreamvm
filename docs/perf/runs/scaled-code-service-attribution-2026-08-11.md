# Scaled explicit code-service attribution

## Decision

Do not optimize the explicit code service for the current compiler residual.
The positive scaled-minus-control sums of whole-operation wall elapsed remain
below 0.3% of the preceding uninstrumented task-clock authority. The current
profile places the entire runtime worker pool at 2.03% at its highest and below
the performance plan's 2% integrated floor otherwise, before isolating
unrelated worker activity. No code-service-owned implementation can credibly
clear that floor.

The retained change is diagnostic only. A nondefault, fixed-size observer now
counts explicit trapped submissions, synchronous compatibility fallbacks,
serialization and query paths, module batches, worker preparation, exhaustive
terminals, code-service-owned lock acquisitions, and monotonic elapsed wall
time. Ordinary builds contain none of the observer's state, timer reads,
imports, handles, or recording branches.

## Subjects and output identity

The subjects and controls match the preceding
[scaled compiler attribution](scaled-elixir-compiler-attribution-2026-08-11.md).
Both diagnostic binaries use the release profile, unsafe arena, embedded OTP,
embedded Elixir, embedded source, jemalloc, and `test-observability`. The JIT
binary additionally enables `unsafe-jit`.

- EEx-200 compiled `DreamvmEexCompileProbe.N200`, rendered 691 bytes, and
  returned SHA-256
  `e19081590f6cca09d1bf261eac735474134cbf6c21a041c17f8e77c092eabc9b`
  in both modes. EEx-0 compiled `DreamvmEexCompileProbe.N0` and rendered the
  empty SHA-256 result.
- Plug compiled exactly `Elixir.Plug.Debugger` from the locked Plug 1.20.3
  fixture and returned 216,436 BEAM bytes in both modes. Its control printed
  `control=plug` and compiled no source.

The Plug byte count differs from the preceding run, while source, lock, and
current-mode outputs remain identical. This record uses its own exact output
identity and does not treat the earlier byte count as current evidence.

The [machine-readable sidecar](scaled-code-service-attribution-2026-08-11.json)
retains binary and fixture digests, every nonzero raw row, the fixed operation,
fallback, terminal, and field orders, and every runtime and output digest.

## Counter contract

Each trapped submission belongs to one of 18 closed operation classes and
reaches exactly one of `reply`, `reply_dropped`, `cancelled_queued`,
`cancelled_active`, or `query_worker_spawn_failed`. The stopped report checks
that terminal totals equal submissions. Worker reservations begin before
executor submission and survive queueing. An executor-accepted closure dropped
before start selects `cancelled_active` and releases its reservation. Explicit
spawn rejection retains its query-worker failure or serialized error-reply
semantics without a second terminal. Normal completion and contained panic also
release reservations. The sole VM-global take first proves one stopped snapshot
per configured scheduler, then waits for every reservation and consumes and
resets the observer once. A bounded scheduler detach skips the take and report.

Synchronous fallbacks use four fixed classes. Rows contain no module,
application, function, process, term, bytecode, address, or other identity.
The fixed operation set is the only label set. Counters saturate and the report
states whether saturation occurred.

Queue wait, preparation, apply, lock wait, and whole-operation durations are
monotonic elapsed wall time. Their sums may overlap because work can execute
concurrently. They are not CPU time, retired instructions, task-clock shares,
or mutually exclusive phase totals. Lock counters cover only acquisitions by
the explicit code-service owner at the instrumented seams, not unrelated code
server traffic.

## Method

The binaries were built from the same source tree:

```console
cargo build -p dreamvm-cli --release --features test-observability
cargo build -p dreamvm-cli --release --no-default-features \
  --features unsafe-arena,embedded-otp,embedded-elixir,embedded-source,alloc-jemalloc,test-observability
```

EEx used this command with `MODE` set first to `jit`, then to `interpreter`,
and `COUNT` set to 0 and 200 within each mode:

```console
env ELIXIR_ERL_OPTIONS='+S 1:1' \
  DREAMVM_PERF_RUNTIME_JSON=/absolute/eexCOUNT-MODE-runtime.json \
  /absolute/dreamvm-MODE-observe elixir \
  scripts/perf-elixir-compiler.exs COUNT
```

The locked Plug fixture was provisioned first:

```console
just acceptance-fixtures
```

Provisioning fetched the locked dependencies and left the exact Plug source
available. Its final `mix hex.audit` step returned nonzero because the current
locked Phoenix.LiveView 1.1.30 has advisory EEF-CVE-2026-64941. The advisory is
unrelated to this local compiler attribution and is not hidden as a successful
fixture gate.

Every Plug command ran from `acceptance/phoenix_app/deps/plug`. The scaled
command was:

```console
env \
  ERL_LIBS=/home/devuser/projects/dreamvm/acceptance/phoenix_app/_build/prod/lib \
  ELIXIR_ERL_OPTIONS='+S 1:1' \
  DREAMVM_PERF_RUNTIME_JSON=/absolute/plug-MODE-runtime.json \
  /absolute/dreamvm-MODE-observe elixir -e \
  'expected = :"Elixir.Plug.Debugger"; mods = Code.compile_file("lib/plug/debugger.ex"); IO.puts("modules=#{length(mods)} exact=#{Enum.map(mods, &elem(&1, 0)) == [expected]} beam_bytes=#{byte_size(elem(hd(mods), 1))}")'
```

The Plug control changed the output path and expression:

```console
env \
  ERL_LIBS=/home/devuser/projects/dreamvm/acceptance/phoenix_app/_build/prod/lib \
  ELIXIR_ERL_OPTIONS='+S 1:1' \
  DREAMVM_PERF_RUNTIME_JSON=/absolute/plug0-MODE-runtime.json \
  /absolute/dreamvm-MODE-observe elixir -e \
  'IO.puts("control=plug")'
```

Here `/absolute` expanded to
`/home/devuser/dream-slot-3-disk/perf-code-service-attribution`. Each row is one
stopped counter snapshot. Runs were mode-blocked, unpinned, and executed on an
active host under the `powersave` governor. There is no median or statistical
aggregation. The earlier uninstrumented perf run remains the integrated time
and instruction authority.

Focused observer, scheduler, and output-schema tests cover conservation,
consume-and-reset behavior, a queued receiver drop, an unstarted worker
reservation with its RAII-selected terminal, an explicit spawn rejection, an
incomplete scheduler set that leaves the VM aggregate untouched, a contained
worker panic, the existing trapped code-service
pipeline, and deterministic JSON. Default interpreter and scheduler checks
also pass. A default release build followed by this symbol audit supplies an
independent feature-off erasure check:

```console
cargo build -p dreamvm-cli --release
nm -C /home/devuser/dream-slot-3-disk/release/dreamvm | \
  rg 'CodeServiceObservation|code_service_observation'
```

The search returns no matches. The source audit also finds no unguarded
observer module, handle, timer, or recording reference in the ordinary build.

## Results

All rows conserve terminals, report no saturation, and record zero
cancellation, dropped reply, query-worker start failure, preparation failure,
or worker panic. `ensure_loaded` is the dominant explicit operation.

| Subject and mode | Submissions | `ensure_loaded` | Fallbacks | Locks |
| --- | ---: | ---: | ---: | ---: |
| EEx-0 interpreter | 95 | 88 | 2 | 229 |
| EEx-200 interpreter | 1,095 | 1,088 | 4 | 1,232 |
| EEx-0 JIT | 95 | 88 | 2 | 229 |
| EEx-200 JIT | 1,095 | 1,088 | 4 | 1,232 |
| Plug control interpreter | 41 | 38 | 1 | 146 |
| Plug scaled interpreter | 610 | 604 | 42 | 759 |
| Plug control JIT | 41 | 38 | 1 | 146 |
| Plug scaled JIT | 610 | 604 | 42 | 759 |

The exact integer volumes are mode invariant. JIT does not change the number
of explicit-service submissions, synchronous fallbacks, or owned lock
acquisitions in either subject.

Whole-operation elapsed sums provide a conservative routing signal only:

| Subject and mode | Control | Scaled | Difference | Prior task clock | Ratio |
| --- | ---: | ---: | ---: | ---: | ---: |
| EEx interpreter | 59.987 ms | 75.697 ms | +15.711 ms | 5.565 s | 0.282% |
| EEx JIT | 78.215 ms | 66.443 ms | -11.772 ms | 5.265 s | noise |
| Plug interpreter | 44.924 ms | 64.432 ms | +19.507 ms | 20.815 s | 0.094% |
| Plug JIT | 57.237 ms | 76.734 ms | +19.497 ms | 20.390 s | 0.096% |

These ratios divide one instrumented, control-subtracted elapsed sum by the
preceding uninstrumented task clock. They do not turn overlapping wall time
into CPU attribution, and control subtraction includes run-to-run boot noise.
The negative EEx JIT difference demonstrates that uncertainty directly.

The preceding flat profiles place all displayed `tokio-rt-worker` worker rows,
including unrelated work, at 1.93% and 2.03% for EEx interpreter and JIT, and
0.62% and 0.64% for Plug interpreter and JIT. The exact code-service diagnostic
then places the positive scaled work far below that broad upper bound. The
combination rejects implementation work without pretending either signal is a
precise integrated share.

## Ownership judgment

- Preserve the explicit code service's current trapped and compatibility
  behavior. Queue, preparation, apply, and lock work are not the compiler gap.
- Keep the observer as backend-neutral aggregate test observability. It can
  reject or route future code-loading hypotheses without production cost.
- Do not use the current interpreter funnel or JIT hook as optimization
  targets. They remain expiring authorities under the structural plan.
- Reopen code-service implementation work only when a representative run
  attributes a non-expiring owner with a credible path through the 2%
  integrated floor.

No runtime optimization follows from this packet.
