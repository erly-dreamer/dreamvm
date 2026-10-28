# Direct Process BIF read loan, 2026-10-28

The experiment held one term read loan across direct Process BIF cost and body
and carried an owned outcome for validation after the loan. It is rejected:
the broader dispatch machinery did not produce a consistent complete-workload
benefit, and ETF was slower in all nine final pairs. The original dispatch is
restored. The independent distributed-spawn abandonment source-lifetime repair
is retained as a correctness change, subject to its own integrated checks.

## Matched screen

The parent is the ordinary default release from source
`ef3937c6c21b72b05c43f3582d3aa27dc2e35c21`, SHA-256
`a5634bd0d9327dafd4daafa94ea55d46f508604bf5d22362d8319cf728c148fa`.
The experimental source is `b44d653ed99f2e75bad0a59f7a916752d8012911`,
SHA-256 `91f1e478f11febf87e8d78c667edc56e45db89ebea548616828ea23327da09ef`.
Both use the same ordinary release build class and frozen fixtures, Rust 1.95,
erly and pinned OTP 29.0.5. The parent is the product in the
[completed scheduler result report](completed-slot-results-2026-10-28.md).

Five A/A and five alternating A/B pairs ran each row, except ETF, which used
nine of each. Complete expected stdout matched, the comparator enforced exit
status agreement, and hardware counter coverage was 100%. CPU is whole-child
user plus system time; user-mode instructions include the common wrapper. The
table reports leg medians and changes as the ratio of those medians. Ranges are
observed minima and maxima, not confidence intervals.

| Command | Parent CPU ms (range) | Experiment CPU ms (range) | CPU change | Instruction change |
| --- | ---: | ---: | ---: | ---: |
| Ring, 1,000 x 750K | 3,346.380 (3,341.669-3,349.781) | 3,351.334 (3,339.820-3,388.171) | +0.148% | -0.016% |
| gen_server, 300K | 13,441.107 (13,375.163-13,678.084) | 13,502.227 (13,410.735-13,616.136) | +0.455% | +0.022% |
| ETF, 500 | 4,437.746 (4,433.849-4,469.711) | 4,469.914 (4,451.581-4,480.200) | +0.725% | +0.0001% |
| External call, 5M | 205.318 (201.887-206.714) | 204.150 (200.694-207.073) | -0.569% | +0.109% |
| Short append, 5M | 174.133 (172.468-177.441) | 171.003 (168.115-174.273) | -1.797% | +0.0002% |

All CPU ranges overlap. ETF was slower in every alternating pair despite the
overlap; its A/A CPU median change was +0.050%, and sampled sibling activity
was low. An earlier five-pair screen showed ring CPU 2.680% lower with
separated ranges, but that result did not persist in the final screen. These
whole-command observations do not isolate the proposed loan's cost. In
particular, an inclusive profile frame includes its callees and is not a
measurement of removable work.

Command peak RSS medians increased in every row, with separated ranges. This
is not a density measurement or evidence of heap growth. The cause, including
whether executable mapping residency contributes, remains unassigned. The
comparison does not refresh original pre-C1/C3 recovery or qualify the
correctness-only product's performance.

## Replay

Use the [fixed-work method](runtime-cost-refresh-2026-10-27.md#measurement)
and frozen binaries and fixtures with complete expected output. Set the
external paths and CPU selections as described in the
[completed scheduler result replay](completed-slot-results-2026-10-28.md#replay).
For ETF use `--reps 9` and these arguments after the comparator's `--`:

```sh
run "$FIXTURE_DIR/subsys_etf.beam" subsys_etf:run/1 500 --pa "$FIXTURE_DIR"
```

Serialize timing and retain raw captures outside the repository.
