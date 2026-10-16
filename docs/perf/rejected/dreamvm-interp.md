# dreamvm-interp rejected performance changes

## Reuse vacant backing for stateless X-prefix arguments

- **Idea:** In `prepare_resident_bif_x_prefix`, use exact-arity argument backing
  already held by vacant stateless storage instead of creating a fresh
  `Vec`. The candidate added one private default-off interpreter feature; it
  added no public API or facade forwarding.
- **Verdict:** `inconclusive`. Rejected because the target dynamic row did not
  show a net timing benefit. Its instruction count fell consistently, while
  child CPU and whole-command wall time rose. The small lexical-row improvement
  does not establish attributable net benefit: lexical can also exercise the
  candidate, and its small mixed-cycle improvement had same-direction A/A
  drift.
- **Evidence:** Measured 2026-10-16 against the original fresh-`Vec` path in
  matched ordinary `dreamvm` CLI release builds. Both peers came from the same
  clean source revision; the sole intended build difference was enabling the
  direct `dreamvm-interp` feature in the candidate. The CLI stayed opt-level 3
  with the same features; the runtime interpreter candidate was opt-level 3,
  with no test, fault-injection, or observer features. The 847 compiler-artifact
  rows matched after normalizing that one feature. Sixteen focused interpreter
  checks and six real-fixture functional executions passed before timing; the
  latter included fresh pinned OTP 29.0.5 references for both modes.

  The fixed CLI consumer is
  `scripts/perf-rigs/selected_process_dictionary_fixed_work.escript`. Its exact
  commands from the repository root, run against each frozen CLI peer, were:

  ```text
  dreamvm escript scripts/perf-rigs/selected_process_dictionary_fixed_work.escript dynamic
  dreamvm escript scripts/perf-rigs/selected_process_dictionary_fixed_work.escript lexical
  ```

  The consumer loaded the committed
  `selected_process_dictionary` BEAM fixture and repeated 8,192 calls per row.
  Each call made 16 process-dictionary BIF calls (131,072 calls per row).
  `dynamic` used `run/0`, which sends those calls through `apply/3`; `lexical`
  used `run_direct/0`. Both routes can reach the shared preparation helper, so
  lexical is a route comparison, not an unaffected control. The whole CLI
  measurement includes startup, escript compilation, fixture loading and
  lowering, checks, and shutdown.

  Runs used Rust/Cargo 1.95.0 and pinned OTP 29.0.5 on a shared Linux x86-64
  Intel Core Ultra 9 285HX host. They were pinned to CPU 2 with the powersave
  governor, two warmups, seven A/A pairs, and seven interleaved A/B pairs.
  The measured counters were user-mode `instructions:u` and `cycles:u`. Dynamic
  uses the initial run and one matched extension: 14 A/B pairs total. Both had
  the same 8,192 soft file limit. A separate extension started with a 1,024
  soft limit; it is retained as an unmatched diagnostic and excluded from
  these results. Lexical has seven A/B pairs. Values are paired median
  percentage changes for candidate B against baseline A; `B lower` counts
  pairs where B was lower. Child CPU is the workload's wait4 task-clock; wall
  is the measured whole-command workload wall time.

  | Row | Child CPU | Instructions | Cycles | Whole-command wall |
  | --- | ---: | ---: | ---: | ---: |
  | Dynamic A/B (14 pairs) | +0.204351% (5/14 B lower) | -0.040067% (14/14) | +0.050313% (5/14) | +0.255612% (5/14) |
  | Dynamic A/A (14 pairs) | -0.101420% (8/14 B lower) | +0.004952% (5/14) | +0.158130% (5/14) | -0.273544% (8/14) |
  | Lexical A/B (7 pairs) | -0.305665% (6/7 B lower) | -0.022577% (6/7) | -0.023531% (4/7) | -0.299015% (5/7) |
  | Lexical A/A (7 pairs) | -0.197856% (5/7 B lower) | -0.008898% (4/7) | -0.139922% (5/7) | -0.143797% (4/7) |

- **Source:** The removed candidate replaced the original `Vec::new()` with a
  feature-gated lookup, then kept the same reserve, X-prefix copy, holder
  admission, and refusal path:

  ```rust
  #[cfg(feature = "stateless-x-prefix-argument-reuse-experiment")]
  let mut arguments = self.stateless_vacant.as_mut()
      .and_then(|storage| storage.take_arguments(argument_count))
      .unwrap_or_default();
  #[cfg(not(feature = "stateless-x-prefix-argument-reuse-experiment"))]
  let mut arguments = Vec::new();
  arguments
      .try_reserve_exact(argument_count)
      .map_err(|_| ResidentStatelessBifFailure::HolderAllocation)?;
  if arguments.capacity() != argument_count {
      return Err(ResidentStatelessBifFailure::HolderAllocation.into());
  }
  arguments.extend_from_slice(&self.x_regs[..argument_count]);
  ```

- **Reopen when:** a profile on a materially changed production call mix
  identifies this helper as significant work and a new matched ordinary-release
  comparison shows a repeatable net CPU and wall-time benefit on representative
  dynamic and lexical routes.
