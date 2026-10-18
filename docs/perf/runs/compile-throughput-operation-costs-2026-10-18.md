# Compile throughput and per-operation costs, 2026-10-18

## Question

Compiling a 400-line Erlang module with `compile:file/2` takes about 43 s in
DREAM and 0.14 s in OTP 29.0.5. Is the gap general interpreter throughput, or a
small set of expensive operations?

## Method

All counts are `perf stat -e instructions:u` deltas, so host load does not
affect them. The host was saturated during this run (load average near 80), and
no wall-clock number here is evidence.

- Executable: the `dreamvm` produced by `cargo nextest run -p dreamvm-cli`, that
  is cargo's `test` profile (optimized, with debug information). Default
  `dreamvm-cli` features: embedded OTP, Elixir and source archives, jemalloc.
  `unsafe-jit` and `test-observability` were off. No release-profile executable
  was measured; absolute counts may differ there.
- Each probe runs at `N = 1000` as a startup control and at a larger `N` chosen
  so the difference is at least 1.5G user instructions. Startup varies by about
  0.2G instructions between runs, so smaller differences are noise.
- The probe is `scripts/perf-rigs/op_cost_probe.erl`, driven by
  `scripts/perf-rigs/op-cost-instructions.py`. The compile workload was
  `compile:file("m.erl", [to_kernel, binary])` on a generated 400-line module.
- The Erlang-level distribution came from a sampler process polling
  `process_info(Pid, current_stacktrace)` of the compiler process every 20 ms.
  Sampling perturbs the run, so treat the shares as ordering, not magnitude.

## Results

### Per-operation cost

| Operation | DREAM instructions |
|---|---:|
| fused arithmetic loop iteration | 30 |
| local call (loop iteration) | 24 |
| `element/2` | 5,855 |
| `setelement/3` | 5,800 to 15,148 |
| tuple build `{N, N}` | 10,516 |
| cons build `[N \| [N]]` | 13,736 |
| remote call | 12,281 |
| fun call | 12,011 |
| `length/1`, 8 elements | 61,618 |
| `lists:member/2`, 8 elements | 71,914 |
| `lists:reverse/1`, 8 elements | 175,844 |
| `maps:get/2`, atom key, 3 keys | 9,209 |
| `maps:is_key/2`, integer key, 3 keys | 103,972 |
| `maps:is_key/2`, integer key, 64 keys | 223,197 |
| `maps:is_key/2`, record key, 64 keys | 1,434,325 |
| `sets:is_element/2`, record, 64 elements | 326,450 |
| map put | 86,593 |
| `ets:lookup/2` | 283,001 to 354,686 |
| `erlang:phash2/1` of a tuple | 181,056 |
| send to self and receive | 108,388 |
| spawn, monitor and exit | 2,162,899 |

OTP's JIT takes roughly 6 to 25 ns for the same operations. The register and
arithmetic path is competitive; the cost sits in operations that leave it.
`setelement/3` cost does not depend on live heap size: 5.8k instructions with 0
to 100,000 live words, whether the live data is a list, map, binary or float
sequence.

### Compile workload

- 452G user instructions, 245M reductions (about 1,850 instructions per
  reduction). OTP performs 10.2M reductions for the same compile.
- Stage times: `to_core` 1.9 s, `to_kernel` 61 s of which almost all is
  `beam_ssa_opt`. Disabling the SSA optimization passes drops compile time from
  61 s to 10 s; disabling only the type passes gives 33 s.
- Sampled top frames: `sets:is_element/2` about 18%, then `maps:next/1`,
  `beam_ssa:trim_unreachable_1/2` and `beam_ssa_type:join_types_1/3`. Inclusive
  shares: `beam_ssa_opt` about 43%, `beam_ssa_type` about 35%, `sets` about 20%.
- OTP's `cprof` counts 5.9M function calls in the compile. 452G divided by
  5.9M is about 76k instructions per call, consistent with the table above.

## Leads

Ordered by measured effect. Gains are estimates from the per-operation ratios,
not measurements.

1. **Compound-key map and set lookups.** The cost is linear in map size (about
   2k instructions per extra key in a flat map) and a record key costs 1.4M
   instructions against 9k for an atom key. Lookups enter the resumable
   lexical-semantic engine
   (`start_or_resume_lexical_semantic_sources_inner` in
   `crates/dreamvm-term/src/execution_word/region_set/storage/lexical_semantic.rs`,
   `shared_selected_equality` in
   `crates/dreamvm-interp/src/resident/lexical.rs:1407`). `maps:next/1` and
   `sets` sit on these lookups. Candidate: an inline path for immediates and
   flat tuples of immediates before entering the engine, and hashed lookup for
   large maps. Estimated 10 to 50 times on these operations and 30 to 45% of
   compile time. Exact-equality semantics (1 versus 1.0, bignums, term order)
   must be preserved.
2. **Allocation.** A tuple or cons costs 10 to 14k instructions. The path runs
   the full term-build protocol (`TermBuilder::push_value`,
   `initialize_collected_direct_tails_and_starts`,
   `RegionSetRootAdmissionView::admit`) plus allocation accounting
   (`crates/dreamvm-alloc/src/index.rs:92`, about 3 to 5% self time with
   SipHash). Estimated 5 to 10 times on allocation-heavy code. This touches the
   term representation and ownership invariants (ADR 0013, ADR 0049).
3. **Non-local calls.** A remote or fun call costs about 12k instructions against
   24 for a local call. The path runs `selected_call_trace_preflight_surface`
   (`crates/dreamvm-interp/src/lib.rs:12775`), `DreamModule::function_at_ip`
   (`crates/dreamvm-ir/src/module.rs:1201`), `module_name` (`module.rs:613`),
   `CallableGenerationLease::module`, hash-map lookups (about 3%) and
   `take_instruction_action`
   (`crates/dreamvm-process/src/resident_ops/backend.rs:1020`). Candidate: a
   per-call-site cache of the resolved target keyed by code generation,
   invalidated on code upgrade and trace changes. Estimated 5 to 10 times on
   call-heavy code.
4. **Native BIF boundary.** `element/2` costs 5,855 instructions against 30 for
   the fused arithmetic path. Profile the dispatch path for this fixed cost
   before changing it. Estimated 3 to 10 times on BIF-heavy code.
5. **X-register high-water clearing.** Each call clears every X slot above the
   arity (`crates/dreamvm-interp/src/lib.rs:14056`, similar loops at
   `selected_native_entry.rs:3086` and `:3169`). After one arity-250 call, later
   calls that allocate cost 3.2k to 3.5k extra instructions (about 27%). Track a
   live count instead, keeping the collection inventory's contract that it scans
   every physical X slot. The high-water mark real code reaches is not yet
   measured.
6. **Unattributed large copy.** A libc `memmove` of 64 bytes or more takes about
   20% of self time in a steady `element/2` loop. Frame-pointer, dwarf and gdb
   sampling on the `test` build did not attribute its caller. A build with frame
   pointers is needed to find the copy.

The JIT (`unsafe-jit`, off by default) was not measured. The cost is in runtime
operations rather than dispatch, so it is not expected to change this picture.
