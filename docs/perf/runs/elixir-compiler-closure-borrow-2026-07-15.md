# Elixir compiler closure ownership, 2026-07-15

Tokenboard's self-hosted Mix build still spends much more time compiling Elixir
than the reference runtime. This run narrows that gap to a specific ownership
pattern and removes it without changing closure dispatch.

## Baseline

The release binary included persistent HAMT map merges, shared BIF tables, and
live JIT deopt re-entry. Measurements used the repository-pinned OTP 29.0.1 and
Elixir 1.20.0-rc.6-otp-29 on the 32-CPU development host. The CPU governor was
`powersave`, as in the other retained measurements.

Seven quiet-host EEx runs at each size produced these medians:

| Generated expressions | DREAM compile time |
| ---: | ---: |
| 25 | 366 ms |
| 50 | 629 ms |
| 100 | 1.417 s |
| 200 | 3.982 s |

A single reference-runtime sample at 200 expressions took 216 ms. This sample
is useful for sizing the gap, but it is not a publishable cross-runtime ratio.

For a real module, five alternating runs of
`Code.compile_file("lib/plug/debugger.ex")` gave a 15.85 s DREAM median and a
0.79 s reference-runtime median. Plug.Debugger remains the bounded reproducer
for the self-hosted application build.

## Profile attribution

The EEx-200 flat profile was broad: `Term::clone` was 8.9% self time,
`Term::drop` 6.6%, `tagged::view` 6.0%, and the two dispatcher
monomorphizations 13.6% combined. A frame-pointer profile made one repeated
ownership pattern concrete in closure calls:

- reading the closure register produces an owned `Term`, which deep-copies a
  boxed `FunClosure`;
- `dispatch_call_fun_term` cloned that closure again; and
- `resolve_wire_decoded_local_fun` cloned it once more on the ordinary path,
  even though only wire-decoded local funs need repair.

Each `FunClosure` clone also clones its captured `env: Vec<Term>`. EEx calls
many closures, so the repeated copies appeared under `call_fun2` and its
wire-fun resolver in the profile.

## Change

`resolve_wire_decoded_local_fun` now returns `Cow<FunClosure>`. Already usable
local and external funs remain borrowed; only a wire-decoded local fun whose
function and entry label are repaired becomes owned. The interpreter's direct,
trapped, synchronous, and dynamic-apply paths now pass their borrowed closure
through the resolver, as does the scheduler's native callback path.

The register read remains owned. Successful regular closure dispatch writes
captured values into the X-register bank, including the slot that held the fun,
while autoload and exception paths must preserve the original value.

A follow-up prototype took a fun from a non-argument X register, restored it
when autoload needed to retry the instruction, and retained the ordinary clone
path for Y registers and X registers that overlap the arguments. Focused tests
covered local- and external-fun autoload plus the `badarity` exception value.
The optimized baseline and prototype binaries were byte-for-byte identical;
both had SHA-256
`cb6901873e3765876c55bb9a0a9276edeeb9d2b47c5b25ecd037bd6ccf20bc9a`.
LLVM already removes the temporary clone/drop pair in this shape, so the source
change adds ownership bookkeeping without changing generated code. The simpler
register read stays; revisit it only if a future representation or profile
provides new evidence.

## Result

Retired instructions are stable under host load and were measured with
`perf stat -r 5` for EEx and `-r 3` for Plug:

| Workload | Baseline instructions | Borrowed-closure instructions | Delta |
| --- | ---: | ---: | ---: |
| EEx, 200 expressions | 71.489 B | 70.530 B | -1.34% |
| Plug.Debugger | 219.749 B | 218.479 B | -0.58% |

Branches fell by 1.42% on EEx and 0.63% on Plug. Counter variation was
0.01-0.02%, so both reductions are well outside measurement noise.

An alternating seven-pair EEx wall-clock smoke run gave 4.301 s for the
baseline and 4.290 s for the candidate. Other worktrees were validating at the
time, so the 0.24% difference is not a wall-clock claim. The instruction result
is the reason to keep the change; the quiet-host curve above remains the
current compiler baseline.

## Verification

Focused tests cover borrowed ordinary funs, repaired wire funs, cross-module
closures, tail-call stack traces, ETF round trips, trap-and-resume, and
cross-process applies. The closure dispatch suite also passes with the
`unsafe-jit` feature enabled. The full `just gate` check passes.
