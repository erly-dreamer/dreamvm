# Published-offset and frozen clock reads

`time_offset/0` and `/1` now borrow the installed VM's committed offset without
native sampling. Frozen paired observations combine the virtual monotonic
value with that same offset, using checked addition. They do not sample and
then overwrite real values. Missing VM scope still refuses the BIF; preliminary
shadow state and unpublished/canceled proposals remain invisible. Pinned OTP's
`erl_time_sup.c::get_time_offset` reads the published offset directly.

## Matched source and work

Both default-feature release peers are rebuilt against the fetched
`integration/rust-beam-runtime` base. Each row runs seven alternating A/A pairs
then seven alternating A/B pairs on CPU2 or fixed sibling CPUs2/3/4/5. The
actual owning TLS and VmClock entry points perform offset-only, frozen-pair and
ordinary real-pair work for no-warp, preliminary single, finalized single and
multi policies. Single readers perform1000000 iterations, four readers200000
per worker; a longer finalized-single offset control uses1000000 per worker.
Outputs and work digests agree. These isolate clock reads, excluding BIF result
construction, scheduler dispatch and application work.

Counters are user instructions/cycles; total CPU is child wait4 user+system.
Raw scheduled perf task-clock remains separate. Both legs include the same
Python wrapper, initialization and complete retirement. No Rust compilation
runs during measurement. Shared-reader A/A varies substantially and does not
establish precise per-policy application throughput.

Single-reader offset CPU falls66.809–67.078%; frozen-pair CPU falls54.884–55.015%.
Real-pair CPU changes -0.038% to +0.411%, with instructions down about0.4%.
The short shared offset rows have CPU -17.766%/-17.996%/+0.809%/-13.673%
(no/single/single-final/multi), user instructions down65.651–65.963%. The
finalized-single short row has A/A CPU+2.109% and overlapping ranges; do not
claim an improvement from that row. Shared frozen CPU falls26.916–38.639%,
but preliminary single A/A is-30.039%. Shared real controls vary-8.328% to
+1.756%, with A/A reaching-28.965%/+10.487%. No uniform shared-reader gain or
whole-VM speedup is claimed. The change removes unnecessary native work while
preserving one publication owner and the same read-lock boundary.

## Semantics and validation

Constructed owning tests cover all modes, canceled/unpublished proposals,
committed changes, preliminary and final single mode, missing scope, independent
native extrapolation refusal, and frozen-pair overflow. They prove that a valid
offset can still be read when extrapolating native monotonic time would overflow.
A real `.beam` apply wrapper checks offset `/0` and `/1` units in one Scheduler,
including badarg for an invalid unit. The existing pinned-OTP clock-monitor
fixture preserves both tagged notifications through single-mode finalization.

Both owning packages pass505 tests/doctests, with7 ignored fixed-work or existing
drivers and0 failures. Formatter and both all-target owning clippy checks pass.
Three unique-integer tests that failed before the integration rebase now pass
with both the original offset implementation and the candidate; they are not
silently skipped. Fresh-eyes reviews cover source, scope and original fixture
ownership. No workspace suite is run.

Documentation effect: offset-reader rustdoc, hidden scheduler API and maintainer
sampling contracts. BEAM time values, unit flooring and publication are unchanged.


The longer finalized-single shared offset row has instructions-79.231%,
cycles-20.991% and CPU-21.141%, with A/A CPU-10.121%. Baseline CPU ranges
572.384–820.620ms and candidate566.821–650.635ms. This supports keeping the
work removal but remains a noisy shared-read comparison; it does not turn the
short row into a proven gain or certify the size of a shared-application gain.

The [raw packet](timer-scoped-offset-2026-10-14.json) retains all24 matrix rows
plus the independent extended row, frozen source revisions, executable hashes,
commands, environments, every counter sample and digests. Build/check logs are
retained with hashes and on-disk paths. Replay the recorded owning workload
with `scripts/perf-fixed-compare.py --task-cpu wait4-total` and
`--ignored --exact clock::perf::scoped_fixed_work --nocapture`. Source stays on
the audit branch; no new experiment refs were created. F5 is resolved.
