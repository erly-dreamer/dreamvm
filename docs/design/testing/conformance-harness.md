# Conformance harness

Status: Current. [Conformance breadth](../../plans/conformance-corpus-breadth.md)
owns remaining coverage and reporting work. The
[backlog](../../process/backlog.md#acceptance-and-test-infrastructure) owns
conditional harness-efficiency improvements.

## Independent engine identity

Test-side engine resolution checks the pinned release and reference-engine
identity. An absent tool differs from a wrong version or DREAM resolving as its
own oracle. Use the shared resolver; a bare executable name cannot establish an
independent OTP control. `check-toolchain-resolution` guards those consumers.

[ADR 0008](../../decisions/0008-differential-testing.md) owns
oracle curation. Current pins live in
[`otp-matrix.toml`](../../../otp-matrix.toml) and
[`mise.toml`](../../../mise.toml).

## Corpus and package identity

The toolchain manifest records upstream corpora by immutable commit and sparse
paths. Corpus tags derive from the canonical toolchain pins; refresh writes
resolved tags and commits. Acquisition caches under the on-disk Cargo target.
The OTP bump path re-resolves corpora and regenerates recorded evidence.

[`ecosystem-matrix.toml`](../../../ecosystem-matrix.toml) owns independently
versioned packages. An entry names an in-tree version anchor and its published
support range. It does not acquire an OTP-derived package version merely because
the package runs on BEAM. `check-ecosystem-anchors` guards agreement.

PropEr is already provisioned through `[corpus_tool.proper]`. It is fetched
for testing and compiled with the reference toolchain, rather than vendored or
linked into DREAM. Missing tools, helpers, C data, and host capabilities can
invalidate the oracle; a symmetric setup failure still needs attribution.

## Cases, partial runs, and classification

Common Test and ExUnit runners record per-case verdicts and reasons. A routine
corpus run compares DREAM with committed independently captured OTP evidence;
regeneration deliberately runs both engines. Both newly failing and newly
passing cases matter. Changed oracle setup or a toolchain bump requires
re-recording, since a DREAM-only run cannot detect a moved reference column.

The baseline directory is the suite inventory. Coverage checks compare it with
the acquired candidates and detect missing or removed suites. Suite-level
classifications require a reason; case classifications use the
[parity register's taxonomy](../../reference/otp-parity-gaps.md#taxonomy).

A skipped reference case is Unknown, not agreement. A zero-case suite is
recorded without being called clean. An aborted run records recovered verdicts
and an `[incomplete]` reason/classification; it cannot supply a completed
comparison. These states are implemented. Reducing their unresolved causes
remains coverage or parity work.

Suite inputs include headers and referenced helpers. Cross-application helper
resolution and distribution detection follow the suite's actual dependencies.
Unrelated sibling helpers must not turn every suite into a distributed test.
The corpus driver bounds children and teardown; failure to finish is evidence
to reduce, not a reason to hide the suite.

## Focused iteration and campaigns

The current entry points are:

| Question | Entry point |
| --- | --- |
| Does one recorded suite still agree? | `just corpus SUITE` |
| Record or deliberately update one suite | `just corpus-regen SUITE` |
| Verify selected or all existing records | `just corpus-all JOBS ONLY` |
| Acquire records missing from the inventory | `just corpus-harvest JOBS ONLY` |
| Re-record after reference setup changes | `just corpus-rerecord JOBS ONLY` |
| Run a package on both engines | `just ecosystem PKG SEL` |
| Check inventory, classifications, or generated pages | `corpus-coverage --check`, `check-corpus-classification`, `corpus-status --check` through xtask |

Parallel harvesting, selection, and skipping existing records already exist.
Keep headroom for timetrap-sensitive suites and freeze the measured executable.
Do not rebuild it during a campaign. Reduce one local failure with its case or
fixture before expanding the run.

`just gate` uses `integrity-core`; full `just integrity` also runs the
coverage and classification checks. The latter can report outstanding corpus
work without making every prototype run that campaign. See
[`justfile`](../../../justfile) and the [working loop](../../process/loop.md)
for the current tiers. Wide corpus and ecosystem campaigns are explicit;
required release checks still apply at acceptance.

## Compilation and execution are independent

Mix corpus builds use separate engine build roots. The default diagonal is
OTP compiling and running its tree, and DREAM compiling and running its own.
This catches DREAM compiler-execution defects that a shared `_build` hid.

Crossed runs are still required to establish drop-in artifact behavior:

| Compiled by | Run by | Establishes |
| --- | --- | --- |
| OTP | OTP | Independent reference |
| DREAM | DREAM | DREAM compilation and execution together |
| OTP | DREAM | DREAM runs the toolchain's artifacts |
| DREAM | OTP | The toolchain runs DREAM's artifacts |

Compare behavior and per-case verdicts. Byte-identical BEAM output is not
required: legitimate compiler traversal differences can change artifact bytes.
A regex export which only DREAM can import is a behavioral defect even when
both diagonal runs pass.

## Stability and isolation

Repeated reference runs distinguish upstream or environmental instability from
DREAM-only instability. Fix harness port, node-name, path, and teardown
collisions. Stable OTP results with unstable DREAM results are a finding, not
grounds to exclude the test.

Many VMs in one test process remain a conditional optimization. VM-local atom
admission coexists with process-global canonical packed atom indices. Prove
order independence, identity isolation, cleanup, and crash containment before
reusing a VM. Start from the existing `TestCluster` boundary if measured spawn
cost justifies the change; a new framework is not the default.
