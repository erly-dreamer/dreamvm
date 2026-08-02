# Generated AOT multi-VM measurement

This runbook measures which startup, loading, and compilation costs repeat
when several DREAM VMs live in one process. It covers an internal generated
AOT boundary. It does not make AOT a supported user workflow.

The harness assembles a production ejected project containing the committed
`rec_mutual.beam`, then replaces only the ejected main with a measurement
subject. It builds that subject twice:

- linked AOT keeps the generated static catalog and object link plan;
- matched fallback uses valid empty catalog and link-plan inputs while keeping
  the application archive, runtime archive, dependencies, release profile, and
  measurement main unchanged.

Interpreter and dynamic-JIT rows use the fallback executable. The interpreter
row does not register the leaf-JIT factory. The dynamic row does. The AOT row
uses the linked executable and registers the same factory.

## Smoke run

The default is deliberately small: one VM, the cloned bundle path, one wall
sample, and one perf repetition across minimal and OTP runtime profiles.

```console
just perf-aot-multivm
```

For a quick correctness and structure check without hardware counters or
procfs and loader diagnostics:

```console
python3 scripts/perf-aot-multivm.py \
  --vm-counts 1 \
  --bundle-strategies clone \
  --wall-repetitions 1 \
  --skip-perf \
  --skip-resources
```

The retained evidence run should explicitly request the intended population
and repetitions:

```console
python3 scripts/perf-aot-multivm.py \
  --vm-counts 1,2,8,20 \
  --bundle-strategies clone,factory \
  --wall-repetitions 10 \
  --perf-repetitions 7 \
  --perf-phases ready,jit-trigger,warm-call \
  --report <on-disk-path>/aot-multivm.json
```

`--reuse-generated` reuses both copied measurement executables. A custom
`--work-root` must resolve to a child of the worktree Cargo target's
`perf-aot-multivm` directory. The harness validates that ownership before any
recursive removal and rejects the ownership root itself, outside paths, and
symlink escapes.

## Process and phase model

One subject process starts the selected number of VMs sequentially and retains
all of them until the terminal boundary. Every VM explicitly uses one online
scheduler and therefore owns a dedicated scheduler OS thread and a distinct
thread-local JIT hook. Calls visit VMs in round-robin order.

The bundle strategies have exact meanings:

- `clone` constructs one validated `RuntimeBundle`, then clones it for every
  VM;
- `factory` constructs a fresh application and runtime bundle for every VM.

Every run records these cumulative boundaries:

- `ready`: every VM has returned from `Vm::start_blocking`;
- `first_call`: one `rec_mutual:mf(2)` call has completed on every VM;
- `pre_jit`: seven total `mf(2)` calls have completed on every VM;
- `jit_trigger`: the eighth `mf(2)` call has completed on every VM;
- `warm_call`: one `mf(20)` call has returned `6765` on every VM.

The subject flushes its JSON record and exits without dropping the VMs. This
keeps VM teardown out of cumulative phase subtraction. A held diagnostic run
waits after the final JSON record so the parent can sample Linux procfs, then
uses the same exit boundary.

## Counter contract

The minimal and OTP profiles answer different questions.

The minimal profile contains the assembled application without OTP boot work.
It is the exact tier-certification lane. It fails unless:

- interpreter counters remain flat;
- AOT calls increase retained attempts and completions without inserting
  dynamic cache entries or completing dynamically;
- dynamic calls remain interpreted through call seven, then insert native
  entries and complete dynamically on call eight; and
- every VM returns the expected values through the warm call.

The OTP profile is the realistic startup and loading lane. Its counters are
observational only. Kernel and stdlib boot work can create the scheduler-local
hook and compile unrelated functions before `ready`; background work can also
advance process-global counters later. The report labels this limitation and
never treats an OTP counter delta as exact target identity. Correct answers and
loader populations remain hard gates.

## Evidence

The JSON report retains:

- build times and exact executable inventories;
- ordered wall samples, cumulative subject timings, medians, and median
  absolute deviations;
- subject counter snapshots at every completed boundary;
- `instructions:u`, `cycles:u`, and `task-clock:u` cumulative perf rows;
- process minor and major faults, RSS, PSS, peak RSS, and shared/private clean
  and dirty memory at the held warm boundary; and
- aggregated code-loader resolve, archive read, parse, lower, prepare, and
  publish diagnostics.

The perf parser rejects event runtime below 99 percent. Instruction counts
remain useful physical-work evidence under light host activity. Wall, cycle,
and memory conclusions require a quiet host and retained raw samples.

This first lane measures in-process VM populations. A simultaneous
separate-process control needs coordinator handshakes so all child processes
remain resident at the same boundary; sequential N=1 processes are not an
equivalent memory-sharing experiment.
