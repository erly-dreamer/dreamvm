# Process GC root composition, 2026-08-02

## Question

The exact process protocol ladder showed 96.35 to 106.30 collection roots per
`gen_server` call, versus 0.29 for raw ping-pong. This packet separates running
process roots into X-register, Y-stack, and other slots to identify the dominant
physical owner before any rootset narrowing.

## Method

An observer-enabled release CLI ran each committed escript at `+S 1` in a fresh
process. Every workload ran at `N = 0` and `N = 100000`, with a distinct
absolute runtime JSON path:

- `scripts/perf-rigs/pingpong.escript`;
- `gs_pingpong.escript call_infinity`;
- `gs_pingpong.escript send_request`; and
- `gs_pingpong.escript call_default`.

Every record reported `requested = completed`, schema
`dreamvm-runtime-observation-v1`, one scheduler, and exact agreement between
the X, Y, and other components and the running-process root total. The
running-process total did not exceed the collection packet's all-source root
total. All values below subtract the matching `N = 0` control. Timing is shown
only as a fixture sanity check and is not used as host-load-tolerant evidence.

## Root composition

| Mode | Collections | X roots | Y roots | Other roots | Total roots | Roots per call |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Raw ping-pong | 1,352 | 21,632 | 4,624 | 2,635 | 28,891 | 0.28891 |
| Call infinity | 9,913 | 9,379,792 | 208,176 | 46,575 | 9,634,543 | 96.34543 |
| Send request | 11,007 | 10,343,808 | 234,936 | 51,429 | 10,630,173 | 106.30173 |
| Call default | 11,007 | 10,343,808 | 234,936 | 51,429 | 10,630,173 | 106.30173 |

The corresponding roots per collection are about 21.37 for raw ping-pong,
971.9 for infinite direct calls, and 965.8 for both alias modes. X registers
account for about 97.4% of the direct-call root slots and 97.3% of the alias
mode root slots. The maximum observed X-register extent is 1,024 in every mode;
the gen-server modes have a maximum Y extent of 371.

The two alias modes remain byte-identical in root composition. The finite
timeout adds timer work but does not explain the root delta. The direct
infinite mode avoids alias registration and receive timers yet still presents
more than nine million X slots.

## Interpretation

The result routes the primary process opportunity to DREAM's allocated
X-register bank. The default arena collector deliberately roots the full bank
at arbitrary slot boundaries. A previous attempt inferred a bound from the
resume opcode; the leak-poison tripwire found live cons values outside that
bound during OTP boot work, proving the approximation unsafe.

The packet does not justify retrying that approximation. It identifies two
sound candidate classes:

1. omit values that provably cannot participate in process-heap collection,
   beginning with immediate terms, while retaining every heap-bearing slot;
2. give shared JIT and AOT code a bounded user-register extent and move native
   scratch storage out of the high end of the 1,024-slot process bank.

The second class has broader leverage but requires an ABI and code-generation
change. Current generated code reserves X registers 1008 through 1023 for
native scratch, so one native entry permanently widens the process vector and
later collections scan the whole bank. A separate native scratch area would
let generated definitions declare their highest user X register and preserve
the interpreter's existing lazy register allocation.

A compiler or interpreter-maintained live-X source remains a later option. It
must be based on verified dataflow or an exact maintained runtime invariant,
not the instruction currently at the resume address.

## Decision

Price the immediate-slot filter first because it is representation-safe,
localized, and directly measurable with the same packet. Acceptance requires:

- every arena cons and process-owned boxed term remains rooted and rewritable;
- the leak-poison and forced-GC suites stay green;
- X root slots fall by the predicted immediate count;
- the gen-server instruction census improves without regressing raw
  ping-pong; and
- feature-off OTP behavior is unchanged.

In parallel design terms, prepare the generated-code register contract:
definition-level highest user X register, a separate native scratch slab, and
an ABI-carried user-bank length for every shim. That path is shared by JIT and
AOT and avoids paying a permanent 1,024-root tax merely because a process ran
native code once.
