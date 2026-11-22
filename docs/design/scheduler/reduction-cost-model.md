# Reduction accounting

Status: Current.

Reductions are DREAM's unit of scheduler work. They bound how long a process
runs before sibling processes receive a turn, and they feed
`process_info(Pid, reductions)`. Reduction accounting guarantees cooperative
fairness and monotonic work scaling without copying internal ERTS billing
tables or performing second-pass traversals.

This page describes the current runtime contract. The durable queue for
unfinished accounting work lives in [the project backlog](../../process/backlog.md).

## Four-rule zero-overhead reduction law

DREAM runs processes with a turn budget of `4,000` reductions
(`CONTEXT_REDS` in `dreamvm-core-actor`) under four simple rules:

1. **Uniform call cost.** Every function call and BIF/NIF invocation costs `1`
   reduction uniformly (including `put/2`, `erase/1`, tail-called BIFs, and
   indirect calls through `apply` or funs). Guards, moves, arithmetic,
   allocations, and returns cost `0`. When `actor.hot.reds` reaches `0` at a
   call or BIF exit boundary, the process yields cleanly. `CANONICAL_BIFS`
   serves `erlang:is_builtin/3` only and is never consulted on hot call paths.
2. **O(1) inline work charges with zero second walks.** Bulk operations charge
   `work_items >> K` directly from already-known O(1) lengths or counts
   recorded during the single pass (such as `encoded_bytes >> 8`,
   `out_bytes >> 10`, `nodes >> 6`, or `pairs.len() >> 5`). BIFs never perform
   a second term traversal solely to compute an ERTS loop factor.
3. **Genuine pre-work and mid-stream chunking only.** Operations never compute
   a result eagerly and park it across synthetic trap turns. A bulk BIF enters
   a `CoreYieldingBif` continuation only when input work exceeds a generous
   power-of-two inline threshold:
   - `128 KiB` / `32,768` nodes for single-pass `term_to_binary/1,2` and
     `term_to_iovec/1,2` (`CoreTermEncoder` in `dreamvm-etf`),
   - `128 KiB` for direct-to-heap `binary_to_term/1,2` (`yielding_b2t`),
   - `64 KiB` for `iolist_to_binary/1`, `list_to_binary/1`, `erlang:md5/1`,
     `binary:split/2,3`, and `binary:matches/2,3`,
   - `32,768` elements for `unicode:characters_to_binary/1,2`,
   - `16,384` cells or bytes for `lists:reverse/1,2` and
     `erlang:binary_to_list/1,3`, and
   - `512` pairs for `maps:from_list/1`, `maps:from_keys/2`, `maps:merge/2`,
     `maps:keys/1`, and `maps:values/1`.
   Suspended continuations keep all live heap words in GC-traced `roots`, do
   real incremental work each slice, and report their real public BIF MFA in
   `running` traces and `process_info(_, current_function)`.
4. **Truthful memory reporting.** `call_memory`, `process_info(Pid, memory)`,
   `counters:info/1`, `atomics:info/1`, `ets:info/2`, and
   `persistent_term:info/0` report DREAM's actual heap words and `OriginAlloc`
   or backing byte sizes rather than simulated C struct formulas.

## Inline bulk work rates

Representative power-of-two rates applied by `dreamvm-core-bif`,
`dreamvm-bif-lists`, `dreamvm-bif-erlang`, and `dreamvm-core-exec`:

| Operation | Inline cutoff | Reduction rate |
| --- | --- | --- |
| `term_to_binary/1,2`, `term_to_iovec/1,2` | `128 KiB` / `32,768` nodes | `bytes >> 8` (and `nodes >> 6` when chunked) |
| `binary_to_term/1,2` | `128 KiB` | `bytes >> 8` inline; `units >> 7` when chunked |
| `binary_to_list/1,3` | `16,384` bytes | `bytes >> 8` |
| `lists:reverse/1,2` | `16,384` cells | `cells >> 6` |
| `lists:seq/2,3` | `65,536` elements (declines larger ranges to `lists.beam`) | `len >> 6` |
| `iolist_to_binary/1`, `list_to_binary/1` | `16,384` units / `64 KiB` | `units >> 4` |
| `erlang:md5/1` | `64 KiB` | `bytes >> 8` |
| `binary:split/2,3`, `binary:matches/2,3` | `64 KiB` | `bytes >> 8` search, `parts >> 6` build |
| `unicode:characters_to_binary/1,2` | `32,768` elements | `out_bytes >> 8` inline; `elements >> 5` chunked |
| `maps:from_list/1`, `from_keys/2`, `merge/2`, `keys/1`, `values/1` | `512` pairs | `items >> 5` |
| `erlang:phash2/1,2` | Always inline | `(nodes >> 6) + (bin_bytes >> 10)` |
| `binary:copy/1,2`, `binary:longest_common_{prefix,suffix}/1` | Always inline | `bytes >> 10` |

## Interpreter and JIT execution

Both `dreamvm-core-exec` (`interp.rs`, `beam_ops.rs`) and `dreamvm-core-jit`
decrement the turn's `reds` counter at call and BIF boundaries and write the
remaining budget back to `ActorHot` on turn exit. Cumulative process
reductions update on turn completion, and `process_info(self(), reductions)`
includes the active turn's spend so in-flight observations reflect work
already performed.

When a `CoreYieldingBif` exhausts the turn's budget, `park_or_finish_yielding_bif`
stores the continuation in `ParkedBif` on the actor's cold state and yields
(`TurnOutcome::YIELD`). On the next turn, `resume_parked_bif` continues the
work before executing subsequent bytecode, ensuring `+S 1` sibling processes
make forward progress during multi-megabyte operations.

## Verification

Differential and unit suites verify the behavioural contract rather than
pinning internal ERTS counts:

- `crates/dreamvm-cli/tests/dream_guard_bif_reductions_diff.rs`: verifies
  guard BIFs charge zero reductions.
- `crates/dreamvm-cli/tests/dream_reduction_model_diff.rs`: verifies uniform
  call scaling across local, external, BIF, and indirect calls.
- `crates/dreamvm-cli/tests/dream_etf_reductions_diff.rs` and
  `crates/dreamvm-cli/tests/dream_term_to_binary_trap_diff.rs`: verify exact
  ETF output parity, monotonic reduction scaling, balanced `out`/`in` trace
  pairs, and `+S 1` sibling progress during large `term_to_binary`,
  `term_to_iovec`, and `binary_to_term` calls.
- `crates/dreamvm-cli/tests/dream_yielding_bif_reductions_diff.rs` and
  `crates/dreamvm-cli/tests/dream_yielding_map_interleave_diff.rs`: verify
  exact observable results, monotonic scaling, and `+S 1` sibling preemption
  across bulk list, binary, map, unicode, and checksum BIFs.
