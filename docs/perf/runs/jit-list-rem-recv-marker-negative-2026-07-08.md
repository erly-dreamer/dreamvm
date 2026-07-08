# JIT List/Rem and Receive-Marker Rejection, 2026-07-08

## Question

After the static export call-site cache, can two remaining failing rows move
with targeted local work?

- `sieve`: admit more list-recursive bytecode into native code by lowering
  fixnum `rem`, integer not-equal tests, cold `erlang:error/1`, and Y-sourced
  `put_list`.
- `gen_server` / `ring`: implement OTP receive markers so replies can skip
  messages that were already present before the monitor reference was minted.

## JIT List/Rem Attempt

The attempted JIT changes were:

- Native fixnum `rem` lowering.
- `IsNeExact` / `IsNe` integer lowering.
- Cold static `erlang:error/1` `CallExtOnly` deopt admission.
- Y-sourced `PutList` admission, then direct Y operand encoding in shims.

Correctness checks passed while the branch was live:

```bash
cargo test -p dreamvm-jit-cranelift sieve_helper_emits_native_fixnum_rem --lib
cargo test -p dreamvm-jit-cranelift rem_is_a_lattice_fixnum_write_but_div_stays_generic --lib
cargo test -p dreamvm-jit-cranelift put_list_equivalence --test equivalence
```

The performance signal was negative or neutral against the saved
post-export-cache release binary.

| workload | baseline median | current median | counter signal |
| --- | ---: | ---: | --- |
| `sieve:run/1 2000` | 28 ms | 28 ms | cycles 74.623M -> 77.722M, branch misses 405.8k -> 444.4k |
| `sieve:run/1 8000` | 83 ms | 80 ms | cycles 316.912M -> 325.712M, instructions 1.463B -> 1.481B |
| `sieve:run/1 2000` with direct Y | 23 ms | 24 ms | cycles 74.623M -> 78.100M, branch misses 405.8k -> 438.7k |
| `sieve:run/1 8000` with direct Y | 74 ms | 75 ms | cycles 316.912M -> 321.745M, instructions 1.463B -> 1.481B |

The larger run briefly looked positive by wall time before direct-Y encoding,
but the hardware counters moved the wrong way. The change was reverted.

## Receive-Marker Attempt

The attempted mailbox changes were:

- Add receive-marker state to `Inbox`.
- Return an integer marker from `recv_marker_reserve` only when the inbox is
  non-empty, otherwise keep OTP's `undefined` sentinel.
- Bind/use/clear markers by reference and adjust saved positions across message
  removal, sweep, signal-slot discard, and priority-message insertion.
- Make marker maps lazy and add a per-process sticky `recv_marker_possible`
  gate so empty reserves make later bind/use/clear opcodes local no-ops.

Correctness checks passed while the branch was live:

```bash
cargo test -p dreamvm-process recv_marker --lib
cargo test -p dreamvm-interp recv_marker --lib
cargo check -p dreamvm-process -p dreamvm-interp
target/release/dreamvm run crates/dreamvm-test-fixtures/fixtures/recv_marker_test.beam 'recv_marker_test:recv_with_timeout/0' --pa crates/dreamvm-test-fixtures/fixtures
target/release/dreamvm run crates/dreamvm-test-fixtures/fixtures/recv_marker_test.beam 'recv_marker_test:recv_and_match/1' 42 --pa crates/dreamvm-test-fixtures/fixtures
```

The optimized version was still not a clean win for the target row. Interleaved
A/B against the saved post-export-cache binary:

| workload | baseline median | marker median |
| --- | ---: | ---: |
| `ping_pong_bench:run/1 100000` | 801 ms | 798 ms |
| `ring:run/2 1000 1000` | 25 ms | 23 ms |
| `fib:fib/1 35` control | 90 ms | 90 ms |

The counter signal for `ping_pong_bench` rejected the wall-time noise:

| counter | baseline | marker | delta |
| --- | ---: | ---: | ---: |
| cycles:u | 3.870843B | 3.956323B | +2.2% |
| instructions:u | 11.041829B | 11.057015B | +0.1% |
| branches:u | 1.984686B | 1.987719B | +0.2% |
| branch-misses:u | 2.816M | 2.973M | +5.6% |

`ring` counters were slightly positive, but that run is only about 25 ms and
does not exercise the receive-marker opcodes. The gen_server-like row is the
decision signal.

## Interpretation

Reject both standalone lanes.

The list/rem work is not the right `sieve` move without a broader native list
loop proof. It admits more bytecode, but the extra generated control flow and
shim traffic raise cycles or misses.

The receive-marker implementation is OTP-shaped and correctness-clean, but it
adds a reserve-time `ProcessTable` lookup to discover that the common
`gen_server:call` client mailbox is empty. The bind/use/clear fast gate removes
the follow-up lookups, but the reserve lookup remains. Making this profitable
needs the larger scheduler/current-process join, where the dispatcher can see
current inbox state without reproving the running pid through `ProcessTable`.

Do not re-pull either lane as an isolated patch. Revisit receive markers only
as part of the RunningSlot/current-process inbox join. Revisit `sieve` with a
whole native list-loop plan, not more single-op admission.
