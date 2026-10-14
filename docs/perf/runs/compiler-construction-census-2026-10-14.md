# Compiler construction refusals, 2026-10-14

Cold-slot capacity is the first refusal in most generated construction
attempts observed during a Plug/Bandit rebuild. This supports measuring a
small cold-capacity growth change before widening young-word capacity.
It does not establish a performance improvement.

The [complete reports and executable identity](compiler-construction-census-2026-10-14.json)
come from a frozen release executable with temporary `test-observability`
instrumentation on `experiment/term-construction-census`. This source predates
the subsequent upstream performance rebase. The observer is diagnostic;
ordinary release timing requires separate, matched binaries.

## Consumer and controls

The consumer is the committed Plug/Bandit compiler fixture, copied into
isolated on-disk scratch with offline dependencies. Pinned OTP 29.0.5 and
Elixir 1.20.3 supply the reference build. DREAM runs with one scheduler,
pinned to CPU 2. The rebuild removes only the application's build directory;
the following no-op uses the resulting artifacts.

Both DREAM commands succeed. The rebuilt artifact names match the reference
set, and the no-op preserves the rebuilt artifact hashes. DREAM and reference
BEAM hashes differ, so these checks do not assert byte-identical compilation.
Observations are captured on the actual scheduler before exit, then collected
after the complete join. Each aggregate matches its sole per-scheduler row.

## First-refusal attempts

| Phase and producer | Direct words | Cold slots | Both capacities | Shape | Total |
| --- | ---: | ---: | ---: | ---: | ---: |
| Rebuild, generated | 272 | 950 | 6 | 16 | 1,244 |
| Rebuild, imported | 219 | 23 | 0 | 658 | 900 |
| Rebuild, Fragment | 86 | 109 | 0 | 370 | 565 |
| No-op, generated | 174 | 615 | 2 | 8 | 799 |
| No-op, imported | 144 | 7 | 0 | 177 | 328 |
| No-op, Fragment | 68 | 77 | 0 | 286 | 431 |

These are refused attempts, including repeated probes and installation
attempts. They are not successful allocation counts or moving-commit counts.
Masks in the sidecar are 1 for direct words, 2 for cold slots, 3 for both,
and 8 for unsupported shape. Checks stop at the first refusal, so an earlier
capacity or shape refusal leaves later record-byte and alignment checks
unobserved. No record-byte refusal row appears in this run.

Cold-only refusals account for 76.4% of generated rebuild attempts. Across
those attempts, direct capacity minus live words sums to 23,731,507 words,
while required minus live words sums to 6,795 words. These sums repeatedly
sample residents; they are neither unique retained memory nor copied volume.
They establish that cold-slot capacity can refuse construction while direct
word capacity fits.

Of the imported shape refusals during rebuild, 608 reach and pass capacity
checks. The Fragment shape refusals also follow capacity checks. Enlarging
capacity does not address those producer-family exclusions. Conversely,
passing these checks does not prove sufficient physical record backing.

## Next measurement

Compare ordinary release binaries with and without the private cold-slot
headroom candidate on a complete rebuild, preserving output checks and
measuring retained and peak memory alongside time. Keep a change only when
its complete-consumer result justifies its code and resource cost. The no-op
census includes startup and checking work; it is not a timing subtraction
control for the rebuild.
