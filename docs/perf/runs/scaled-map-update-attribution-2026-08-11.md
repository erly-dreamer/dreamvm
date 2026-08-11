# Scaled compiler map-update attribution

## Decision

Do not reopen a map-update optimization from the current compiler residual.
The current native small-map helpers execute too little of either scaled
subject to clear the performance plan's 2% integrated floor. The interpreter
does execute many updates, but the dominant rows are structurally shared HAMT
updates. Changing that representation belongs to the active C1 term work, not
to a parallel optimization of legacy `Term` or HAMT ownership.

The retained change is diagnostic only. A nondefault, fixed-size observer now
counts interpreter and native assoc and exact attempts, source representation
and size, update pairs, genuine heap-backed scratch, output builders, each
class's requested payload capacity, logical source-entry transfer, and
exhaustive terminal outcomes. Ordinary builds contain none of this observer or
its branches.

## Subjects and output identity

The subjects and controls match the preceding
[scaled compiler attribution](scaled-elixir-compiler-attribution-2026-08-11.md).
Both diagnostic binaries use the release profile, unsafe arena, embedded OTP,
embedded Elixir, embedded source, jemalloc, and `test-observability`. The JIT
binary additionally enables `unsafe-jit`.

- EEx-200 compiled `DreamvmEexCompileProbe.N200`, rendered 691 bytes, and
  returned SHA-256
  `e19081590f6cca09d1bf261eac735474134cbf6c21a041c17f8e77c092eabc9b`
  in both modes. EEx-0 compiled the corresponding empty module and rendered
  the empty SHA-256 result.
- Plug compiled exactly `Elixir.Plug.Debugger` from the locked Plug 1.20.3
  fixture and returned 214,832 BEAM bytes in both modes. Its control printed
  `control=plug` and compiled no source.

The [machine-readable sidecar](scaled-map-update-attribution-2026-08-11.json)
retains binary and fixture digests, every nonzero raw row, the fixed bucket and
outcome orders, and runtime-artifact digests.

## Counter contract

Each row is keyed by backend, assoc versus exact operation, and flat, HAMT, or
non-map source. One attempt reaches exactly one of `completed`, `deoptimized`,
`failed`, or `aborted`; RAII classifies an otherwise unmarked early return or
unwind as aborted. One fixed source-size bucket is also required per attempt.
The stopped report asserts both conservation rules before writing JSON.

`scratch_buffers` counts genuine heap-backed temporary buffers, not allocator
calls or result builders. `scratch_requested_payload_bytes` is capacity times
element size for those buffers. `output_builder_buffers` separately counts the
merged result vectors. The label is representation-neutral: assoc may consume
its vector while promoting beyond flat, while exact-flat retains the vector in
the completed output. A failed or deoptimized attempt may discard its builder.
`output_builder_requested_payload_bytes` is builder capacity times element
size. Both byte metrics exclude allocator metadata, size-class effects,
detached HAMT payloads, and RSS.
`logical_source_entry_clones` counts source entry positions transferred into an
output builder, including a builder later discarded by deoptimization. It is
not a count of `Term::clone` calls,
reference-count operations, or copied payload graphs.

The observer is caller-thread local and contains fixed arrays only. It retains
no term, module, instruction address, process identity, or VM identity. Each
scheduler takes and resets its snapshot after its drive loop stops; the CLI
then merges stopped snapshots once and preserves the per-scheduler rows.

## Method

The binaries were built from the same source tree:

```console
cargo build -p dreamvm-cli --release --features test-observability
cargo build -p dreamvm-cli --release --no-default-features \
  --features unsafe-arena,embedded-otp,embedded-elixir,embedded-source,alloc-jemalloc,test-observability
```

EEx used this command with `MODE` set first to `jit`, then to `interp`, and
`COUNT` set to 200 and 0 within each mode:

```console
env ELIXIR_ERL_OPTIONS='+S 1:1' \
  DREAMVM_PERF_RUNTIME_JSON=/absolute/eexCOUNT-MODE-runtime.json \
  /absolute/dreamvm-MODE-observe elixir \
  scripts/perf-elixir-compiler.exs COUNT
```

From a clean workspace, provision the locked Plug fixture first:

```console
just acceptance-fixtures
```

Every Plug command ran from
`acceptance/phoenix_app/deps/plug`. The scaled command was:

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
`/home/devuser/dream-slot-3-disk/perf-map-update-attribution`. This is one
stopped counter snapshot per subject, control, and mode. There is no median or
timing aggregation. The runs were mode-blocked, unpinned, and executed on an
active host under the `powersave` governor. They make integer work-attribution
claims only. The earlier uninstrumented perf run remains the integrated time
and instruction authority.

## Results

Additive values below subtract the same-mode control. Native percentages use
completed map-update sites as the denominator, so a native deoptimization and
the interpreter replay do not count the same semantic update twice.

| Subject and mode | Interpreter completed | Native completed | Native share | Raw native deopts |
| --- | ---: | ---: | ---: | ---: |
| EEx-200 interpreter | 467,995 | 0 | 0.000% | 0 |
| EEx-200 JIT | 467,699 | 296 | 0.063% | 64 scaled, 64 control |
| Plug interpreter | 1,816,849 | 0 | 0.000% | 0 |
| Plug JIT | 1,812,357 | 4,866 | 0.268% | 64 scaled, 0 control |

The native rows are therefore not a credible integrated owner. Even removing
all their work would require each native map update to cost far more than an
average dynamic update before the packet could approach 2%. Extending the
current helper to handle HAMT maps is even smaller: each scaled JIT subject
records only 64 large-map deoptimizations, and EEx records the same 64 in its
control.

The interpreter-mode rows show where the volume lives:

| Subject | Flat attempts | HAMT attempts | HAMT share | Max assoc HAMT | Max exact HAMT |
| --- | ---: | ---: | ---: | ---: | ---: |
| EEx-200 | 73,649 | 394,346 | 84.3% | 4,808 | 1,405 |
| Plug | 532,013 | 1,284,836 | 70.7% | 8,081 | 2,328 |

`source_entries` sums are much larger because they add the logical source-map
size at every attempt. They are not traversal counts. The HAMT arms already
apply one-pair updates through structural sharing and request only one
16-byte pair buffer for the common attempt. Treating summed map sizes as work
would falsely resurrect the old full-map-copy model.

Flat-result construction does materialize source entry positions. The matched
control subtraction now keeps temporary workspace distinct from result
builders:

| Subject and mode | Logical source entries | Scratch buffers | Scratch payload | Output builders | Builder payload |
| --- | ---: | ---: | ---: | ---: | ---: |
| EEx-200 interpreter | 759,801 | 403,597 | 6,476,816 bytes | 73,649 | 13,225,216 bytes |
| EEx-200 JIT | 759,801 | 403,306 | 6,472,160 bytes | 73,649 | 13,225,328 bytes |
| Plug interpreter | 5,089,586 | 1,340,913 | 21,536,880 bytes | 532,013 | 88,766,896 bytes |
| Plug JIT | 5,097,703 | 1,339,619 | 21,516,176 bytes | 532,387 | 89,224,064 bytes |

Those totals are real movement inputs for C1. They do not isolate a 2% local
map-update cost from the preceding profile's VM-wide clone, compare, and drop
aggregate. The observer also records no failed or aborted attempt in any
scaled or control run, so error handling and guard-drop fallback do not explain
the compiler residual.

## Ownership judgment

- Preserve the measured JIT dispatch benefit while retiring its current hook
  and interpreter funnel. Their map helpers are not a new optimization target.
- Give C1 the exact flat-entry transfer and output-builder totals. The distinct
  scratch totals remain compiler update-path evidence. Do not change legacy
  `Term`, HAMT nodes, clone, compare, or drop ownership here.
- Give the future C5 product the backend split and the fact that current
  large-map native deoptimization is negligible. This does not replace the
  still-open aggregate native admission and completion denominator.
- Reopen a map-update implementation only when a non-expiring owner gains
  direct cost attribution and a credible path through the 2% integrated floor.

No runtime optimization follows from this packet.
