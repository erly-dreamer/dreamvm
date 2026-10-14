# ETF scalar candidate control observations

Status: Verification evidence; integrated acceptance remains open

The frozen atom and legacy-float candidates were compared again with the same
release/default-feature private scalar driver, CPU 2, one million operations,
seven alternating A/A pairs then seven alternating A/B pairs. Exact generic ETF
bytes and external widths are checked before timing. Signed zeros, subnormals,
maximal finite and rejected nonfinite values remain covered by normal tests.
These reuse the source tags and executables from the earlier scalar audit;
no new scalar kernel or source-dependent samples were mixed in.

During the first window, before and after each workload, host snapshots showed
no Rust/workflow build load. The raw packet retains those observations and a
later series after concurrent builds resumed. The original window used the
existing frozen runner with host snapshots from the measurement shell; the
later runner integrated whole-comparison snapshots. Final per-leg recording
was subsequently added. This record does not silently certify later loaded
rows or substitute them for final integrated qualification.

| Quiet-window workload | A/A CPU % | A/B instructions % | A/B cycles % | A/B CPU % |
| --- | ---: | ---: | ---: | ---: |
| atom-first | -0.111 | -43.381 | -16.842 | -16.050 |
| atom-last | -0.087 | -13.919 | -8.874 | -8.530 |
| atom-latin | +0.309 | -1.588 | +0.675 | +0.794 |
| atom-short | -0.027 | -0.283 | -0.866 | -0.963 |
| atom-v2 | +0.054 | -1.443 | +0.509 | +0.108 |
| float-size-v2 | +0.761 | +0.435 | +0.023 | +0.412 |
| float-size | -0.034 | -98.252 | -97.945 | -97.877 |
| float-wire-v2 | -0.219 | +0.176 | +0.260 | +0.662 |
| float-wire | +0.109 | +0.325 | +0.228 | +0.367 |

The atom candidate removes a discarded count on UTF-8 fallback. For first/last
non-Latin-1 names it removes 43.381%/13.919% of instructions. The Latin-1 CPU
median rose 0.794%, with overlapping ranges 347.10–353.24 and 349.67–355.09 ms;
small/default controls remain close. The legacy-float size candidate removes
formatting and retains the fixed wire width, reducing instructions 98.252% and
CPU 97.877%. Ordinary/V2 control differences are below 0.7% CPU with overlapping
sample ranges. These observations support the candidates while preserving
small control uncertainty rather than declaring that all controls improved.

Fresh-eyes review and current ETF tests/clippy remain green. The relevant audit
blocks remain open until final current-source control qualification. No backlog
entry was created. Documentation effect is maintainer measurement evidence only.

The [packet](etf-scalar-controls-2026-10-14.json) contains every sample, exact
commands, environment, digest and frozen source tag. The original
[loaded-host setup](etf-scalar-audit-2026-10-14.md) remains a separate record.
