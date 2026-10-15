# ETS match-binding publication without an unused root census

Select the narrow running root scope for detached ETS match-binding node publication. It retains the original Task, native-host/fiber exclusions, same-VM term lease and lexical state/store root owners. Operations that can relocate roots still use the complete inventory and admission wrapper. The selector and duplicate guard body are removed.

Match-workload instruction medians fall 0.347–0.894%, with disjoint instruction ranges on all ten match rows. Every CPU-time, cycle and peak-RSS range overlaps. Recursion-control instructions change −0.012% and −0.015%. Keep the simpler boundary; these results do not establish a CPU/cycle speedup, memory saving or application-throughput improvement. Larger four-owner CPU point reductions remain inside overlapping ranges.

Twelve real BEAM workloads cover 1/16/64 ordered ETS rows, retained nested values/mailbox custody, explicit collection every 16 rounds and recursion controls. Each command performs 8192 aggregate rounds. Four-owner cases divide those rounds among four independent VMs; they do not measure shared-VM scaling. Every match checks its complete captures, and post-operation catchall receive checks exact full retained values in FIFO order and rejects extras. Whole-command setup, validation and teardown are included. A nested real fold callback independently qualifies the interpreter-held callback path.

Both measured libraries are ordinary release products: opt-level 3, debug 0, assertions/overflow checks off, library test=false, no observers and the same System allocator, source, toolchain, erly state and inputs. They differ only by the direct private experiment feature. Each row has two warm observations, seven A/A pairs and seven interleaved A/B pairs pinned to CPU 2 or CPUs 2–5. All 360 observations and 720 usable user-mode instructions/cycles counters are retained; counters are 100% scheduled. CPU is child user+system time from wait4, RSS is child peak RSS, and PMU counts include the frozen wrapper plus inherited child. Unused hybrid-PMU entries are not usable counts. Worker quiet acknowledgements, no active compilers/tests/OTP and a fresh below-5% selected-CPU check preceded the campaign.

Root and an independent reviewer recomputed every median/range from raw samples and reviewed source/profile/runtime-fixture bindings. Earlier smoke packets with a weaker retained-state fixture were superseded before timing; they supply no timing evidence. Selected source separately passes the 15 focused scope/inventory/native-exclusion tests, observer all-target and normal library/bench Clippy with warnings denied, and an ordinary nonexperimental release build with all twelve smoke cases. No comparative selected-source replay or full workspace suite is claimed. Public behavior and APIs are unchanged.

The measured candidate ELF file grows by 26,712 bytes; allocated sections grow 28,576 bytes (text +26,784, data −8, BSS +1800). These are fixed executable costs, not per-process storage. Peak-RSS median differences span −200 to +404 KiB and all ranges overlap. The ordinary selected-source ELF file grows only 1056 bytes against the frozen baseline; allocated sections shrink 28 bytes (text −92, data unchanged, BSS +64). Selected-source smoke supplies no comparative time. No new resident field, queue or persistent cache is added.

[Complete medians and ranges](sched-ets-binding-root-scope-2026-10-15.json) · [Raw samples, bindings, scripts, fixture and qualification logs](sched-ets-binding-root-scope-2026-10-15.json.zst)

| Workload | Instructions M A→B (%) | Cycles M A→B (%) | CPU ms A→B (%) | RSS KiB A→B | AA CPU % |
| --- | ---: | ---: | ---: | ---: | ---: |
| one-1 | 5438.312→5419.451 (-0.347) | 2932.687→2929.012 (-0.125) | 543.899→541.198 (-0.497) | 50136→50376 | -0.392 |
| one-4 | 5707.655→5687.685 (-0.350) | 3177.468→3159.390 (-0.569) | 620.500→616.899 (-0.580) | 72592→72660 | -0.334 |
| batch-1 | 43315.699→43018.290 (-0.687) | 19204.729→19128.547 (-0.397) | 3568.921→3553.686 (-0.427) | 50544→50948 | -0.421 |
| batch-4 | 43609.639→43316.341 (-0.673) | 22375.724→21627.189 (-3.345) | 4325.051→4178.214 (-3.395) | 73100→73460 | -0.764 |
| retained-1 | 43968.678→43575.660 (-0.894) | 19378.710→19240.121 (-0.715) | 3610.283→3597.133 (-0.364) | 51032→50832 | -0.356 |
| retained-4 | 44313.132→43920.672 (-0.886) | 22167.983→22022.807 (-0.655) | 4288.355→4259.259 (-0.678) | 74240→74208 | +0.019 |
| collecting-1 | 44554.253→44166.666 (-0.870) | 19541.720→19361.897 (-0.920) | 3650.377→3623.065 (-0.748) | 50828→50884 | -0.062 |
| collecting-4 | 44911.456→44517.313 (-0.878) | 21811.163→21742.764 (-0.314) | 4218.647→4205.043 (-0.322) | 74304→74436 | -1.665 |
| wide-1 | 171046.029→169863.824 (-0.691) | 72860.393→72518.736 (-0.469) | 13657.936→13628.399 (-0.216) | 51208→51540 | +0.226 |
| wide-4 | 171457.420→170252.125 (-0.703) | 83391.573→81000.426 (-2.867) | 16172.189→15707.415 (-2.874) | 76752→76700 | +0.621 |
| control-1 | 223.448→223.421 (-0.012) | 108.632→108.668 (+0.032) | 14.036→14.097 (+0.435) | 48748→48700 | -1.190 |
| control-4 | 487.898→487.823 (-0.015) | 251.225→251.541 (+0.126) | 50.765→50.482 (-0.557) | 70336→70260 | +0.221 |
