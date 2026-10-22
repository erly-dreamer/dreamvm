# Literal-origin import lookup selection

Select direct scans through 64 detached-origin entries and binary search
above that bound. Large shared and independent commands use 62.585% and
69.108% less child CPU in the initial campaign. Independent confirmation
retains small costs: small independent +0.607%, medium shared +0.522%, and
medium independent +1.446%. This accepts an explicit small-input tradeoff,
with no universal noninferiority or whole-runtime recovery claim. Ordinary
no-origin controls and their confirmation remain separate below.

## Change and rejected precursor

Publication sorts the existing detached-origin vector by its exact packed
root selector and rejects duplicate roots before accounting or publication.
Lookup retains activated-origin precedence, VM qualification, exact original
coordinates, borrow eligibility and retirement checks. No additional index,
cache, owner, feature or production environment selector is retained.

Unconditional binary search is rejected. The extended campaign records
medium shared child CPU +11.209%, medium independent +29.414%, and populated
independent +30.238%. Large shared and independent improve by 63.025% and
68.672%, respectively; those gains do not excuse medium regressions.
The separate width sweep places the crossover: width 32 loses 9.503% shared
and 14.891% independent; width 64 improves 5.927% and 12.926%; width 128
improves 39.059% and 51.139%. Each tuple has width + 1 detached-origin entries.
The private cutoff of 64 origins conservatively separates the observed
33-entry loss and 65-entry gain. Sorting and duplicate validation still apply
to every published vector, including direct-scan vectors.

## Frozen products and recipe

The extended all-binary campaign uses baseline source
`34d2dc4902456580ebc0c5b5145d054b3d20df2e` and candidate
`f651dff18f720eada426ab04f19b3a637649447f`. The width-sweep baseline is
`dc25694424b95f333af591cb0ce8f8df2b746ed2`, its all-binary candidate is
`67d01c8fb920ca81e7d4136e39c8ecf0b8567342`. The hybrid uses that same
width-capable baseline and candidate
`dc34a554a4fca89bef0da2cff206eee76989ddc7`. These are frozen measurement
identities, not instructions to compare unrelated parent checkouts.
The baseline reverses the publication sorting/duplicate validation and lookup
change while preserving the same consumer and all other code.

All products retain erly `76b9f48a2cfbeb146241be1eaab4dcd58ecaa6f4`.
The hybrid baseline ELF SHA-256 is
`f823ee8d83e1e17126f0bd9f9c2e323396c0825f534d50654b1c81cb947b4c7e`;
the hybrid candidate is
`7372b972286b9d8b95bfb1bdeee18b90fd8c8a6c3f0248aa49c4824f55d475c5`.
Rust is 1.95.0, LLVM 22.1.2, x86_64 Linux. Cargo records release opt-level 3,
no debug assertions or overflow checks, and an empty Term feature set.
RUSTFLAGS, CARGO_ENCODED_RUSTFLAGS and RUSTDOCFLAGS are unset. The ordinary
System allocator is used; no allocation observation feature is enabled.

The exact build recipe is:

```console
CARGO_BUILD_JOBS=6 mise exec -- cargo test -p dreamvm-term --release --lib --no-run --message-format=json
```

The existing `scripts/perf-fixed-compare.py` runner executes frozen libtests
with `--cpu 8 --peak-rss --task-cpu wait4-total --reps 7`, environment
`DREAMVM_LITERAL_IMPORT_CASE`, `DREAMVM_LITERAL_IMPORT_OWNERS`,
`DREAMVM_LITERAL_IMPORT_REPS`, and optional `DREAMVM_LITERAL_IMPORT_WIDTH`.
The libtest arguments are:

```text
execution_word::region_set::storage::tests::imported_build::measure_literal_origin_owned_import
--exact --ignored --nocapture --test-threads=1
```

Each cell has its own A/A control and interleaved A/B series. Exact commands,
environments, stdout, stderr, digests and individual counter records remain
separate per campaign. Every recorded execution must exit successfully. The
host is AMD RYZEN AI MAX+ 395, pinned to CPU 8. Host snapshots, topology and monitor samples qualify the timing window;
affinity alone is not an idle-host claim. Literal-consumer CPU is wait4 user
plus system time for the libtest child,
including its setup, checks and retirement. It excludes the outer Python
wait4 wrapper's own CPU. Instructions and cycles are user-mode perf counters
including that wrapper and its child. Peak RSS is the waited child's
`ru_maxrss`, or the adapter's returned peak
including waited descendants for ordinary controls. It is not an aggregate
process-tree footprint, VM-owned bytes or a backing-allocation measurement.

## Initial hybrid results

Deltas are candidate versus baseline ratios of medians. Positive values are
costs. A/A child CPU shows the corresponding baseline noise control. These
initial results are retained without excluding unfavorable cells.

| Case | Import repetitions | Child CPU | Instructions | A/A child CPU |
| --- | --- | --- | --- | --- |
| large-independent | 10 | -69.108% | -73.175% | -1.997% |
| large-shared | 100 | -62.585% | -67.541% | +1.482% |
| medium-independent | 10000 | +0.656% | +0.849% | -0.103% |
| medium-shared | 10000 | +0.934% | +0.311% | -0.586% |
| populated-independent-32 | 1000 | -0.339% | +0.910% | +0.389% |
| populated-independent-63 | 500 | -0.520% | +0.758% | +1.182% |
| populated-independent-64 | 500 | -10.888% | -29.219% | -3.095% |
| populated-independent | 10000 | +1.243% | +0.837% | +0.289% |
| populated-shared-32 | 1000 | +0.238% | +0.433% | +0.015% |
| populated-shared-63 | 500 | -0.985% | +0.521% | -1.079% |
| populated-shared-64 | 500 | -4.926% | -15.502% | +1.029% |
| small-independent | 10000 | +2.552% | +0.139% | +0.039% |
| small-shared | 10000 | +1.865% | +0.106% | +0.352% |

The small independent and shared CPU costs remain visible, despite much
smaller instruction changes. Medium and populated direct scans also retain
small instruction costs. Boundary width 63 remains on the direct scan;
width 64 selects binary search. Initial small shared and independent CPU costs
are +1.865% and +2.552%; separate confirmation reports +0.182% and +0.607%.
These campaigns remain separate, without attributing their difference to an
unmeasured cause.

## Independent confirmation

The literal confirmation uses independent A/A and A/B series with 21 pairs
per cell. The ordinary controls initially use seven pairs. CPU intervals use
paired nonparametric bootstrap resampling of A/B repetition pairs, ratio of
medians, 20,000 resamples, percentile 95% intervals and seed 20261022. No
campaign pooling or A/A subtraction is applied. These intervals describe the
observed command samples; they do not cover source-population frequency,
host variation outside the captured windows or a whole-runtime guarantee.

| Case | Pairs | Child CPU | CPU percentile 95% interval | Instructions |
| --- | --- | --- | --- | --- |
| small-shared | 21 | +0.182% | [-0.266%, +0.430%] | +0.112% |
| small-independent | 21 | +0.607% | [+0.139%, +0.870%] | +0.140% |
| medium-shared | 21 | +0.522% | [+0.262%, +1.087%] | +0.310% |
| medium-independent | 21 | +1.446% | [+0.190%, +1.936%] | +0.849% |
| populated-independent | 21 | -0.899% | [-1.831%, +0.256%] | +0.837% |
| populated-independent-63 | 21 | -0.561% | [-1.454%, +1.575%] | +0.758% |
| populated-shared-64 | 21 | -4.415% | [-5.199%, -3.348%] | -15.502% |
| ordinary-h1-nested0 | 7 | -0.081% | [-0.724%, +0.348%] | +0.019% |
| ordinary-h32-nested0 | 7 | +0.347% | [-0.392%, +0.663%] | +0.017% |
| ordinary-h128-nested1 | 7 | +0.299% | [+0.009%, +0.513%] | +0.009% |

Small independent, medium shared and medium independent intervals retain
positive costs. The selected strategy accepts those costs alongside the
large-vector gains; the result is not universal noninferiority. The populated
and boundary direct-scan intervals overlap zero. The width-64 shared binary
case retains an improvement in this separate confirmation.

## Ordinary independent confirmation

The separate 21-pair ordinary confirmation uses the same paired bootstrap
method. Initial ordinary CPU results are -0.081%, +0.347% and +0.299%;
confirmation reports -0.111%, +0.207% and +0.140%. Both initially unfavorable
larger controls remain positive by point estimate, with confirmation intervals
crossing zero. This does not establish blanket noninferiority or erase the
initial costs.

| Runtime Store control | Child CPU | CPU percentile 95% interval |
| --- | --- | --- |
| One head, no nesting | -0.111% | [-0.367%, +0.442%] |
| 32 heads, no nesting | +0.207% | [-0.015%, +0.467%] |
| 128 heads, nested | +0.140% | [-0.113%, +0.285%] |

## Workload, checks and limits

Small uses source count 2 and width 2. Medium uses source count 8 and width
16; populated adds an existing receiver tuple. Large uses source count 8,
width 256 and a populated receiver. Width overrides are bounded to 1 through
256 before constructing byte-valued child indices. Shared inputs repeatedly
detach one activation's root; independent inputs use separate activations of
equal values. Both add independently activated equal-value control images.

The source inputs and activation cohorts are constructed once per command
and reused across import repetitions. Each repetition clones the same owned
source inputs, prepares an import, creates a receiver, installs, validates and
closes it. Thus this measures repeated imports from prepared source owners,
including setup and checks amortized across repetitions. It does not measure
fresh source activation/detachment on every import or establish real-program
frequency of shared and independent sources.

Assertions check full nested tuple values, shared physical root aliasing,
distinct independent roots, equal-value controls, rewritten existing receiver
roots, exported-root accounting and no retirement incident. Receiver close
must restore the retained-input snapshot's live registrations, backing bytes
and allocations, manifest bytes and allocations, and retained binary bytes.
Dropping source inputs and cohorts must restore the initial resource snapshot.
The runner requires equal completed-work digests across both products. These
checks establish the measured ownership and resource contract, not a separate
OTP differential proof or a process PSS guarantee.

The prepared no-origin controls use the existing ignored
`measure_fragment_head_memo` consumer on runtime Store HAMT graphs, with no
activated module-literal inputs. Cases use one and 32 heads without nesting,
and 128 nested heads; all set shared and bindings selectors to zero. Their
Python wrappers require one passing test and the expected
`77 * heads * repetitions` digest before emitting `work_digest`. Ordinary child CPU includes the target Python adapter and its waited
libtest child, including setup, detach/import, checks and retirement.
Instructions and cycles additionally include the outer measurement wrapper. These are no-origin runtime graph
controls, not isolated child-only CPU or prepared-literal import measurements.

## Evidence packet

The [compressed raw packet](literal-origin-import-2026-10-22.json.gz) has
SHA-256 `5648435c37b3706f2bae87fce9902d3d8dc22a88745e520fd769294f3e4b8e79`.
Its schema, campaign map and per-file manifest preserve extended all-binary,
width-sweep, initial hybrid, hybrid confirmation and ordinary confirmation
phases separately. Result JSON, identities, source patches, consumer snapshots,
exact commands, runners, ordinary adapters, topology and host monitors retain
exact text or JSON content and SHA-256 identities. Correctness smokes and all
Cargo `compiler-artifact` rows preserve the actual dependency feature closure,
with original build-stream hashes. The Term artifact's empty feature list
alone does not establish that closure. Confirmation inherits the identified
hybrid frozen products and build closure through explicit symlink records.
Frozen ELFs, verbose compiler messages, build logs and scratch are omitted.
The assembler and uncertainty scripts are ephemeral evidence sources retained
in the packet, not a new repository framework.

The exact reversible reconstruction `source.patch` records the frozen
candidate base, direction, result identity and hash. Its preimage blob IDs
also identify the selected files in production history after rebasing. Apply
it to those matching files to recover the two linear-control functions; the
recorded source identities describe the original timed trees. The consumer
and surrounding code are identical between the timed peers. No retained
counterfactual branch is required.

The unconditional binary-search precursor remains rejected. The selected
hybrid accepts the reported small-input costs for measured large-vector gains.
This qualifies the measured owning Term consumers, not original application
rows, whole-runtime recovery, heap density or general interop performance.
