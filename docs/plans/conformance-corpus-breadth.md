# Remaining conformance coverage

Status: active.

This plan expands useful upstream coverage and turns it into accurate support
claims. The [conformance harness](../design/testing/conformance-harness.md)
describes the implemented mechanism, and the
[parity register](../reference/otp-parity-gaps.md) owns each deviation and its
classification.

The existing runners, pinned acquisition, PropEr provisioning, per-case
recording, partial-run records, generated status, and parallel harvesting are
implemented. Recorded files exist across the current OTP, Elixir, and Phoenix
candidate sets. They still contain unknowns, incomplete runs, and divergences;
an inventory entry is not proof of conformance on the current C1/C3 runtime.

## First refresh and classify the existing evidence

Use the generated [OTP](../reference/conformance/otp.md),
[Elixir](../reference/conformance/elixir.md), and
[Phoenix](../reference/conformance/phoenix.md) pages, committed records, and
coverage/classification checks for standing. A completed historical campaign
does not qualify a new runtime authority or fix an unclassified result.

The immediate work is:

- Qualify the current runtime against the Elixir records and classify new
  differences. The formerly blocked warning, errors, parallel-compiler, and
  implementation records now exist as completed, classified runs; recording
  those after the external-fun/autoload fix is not still an implementation task.
- Re-record `socket_ttest_SUITE` and `socket_traffic_SUITE` on an idle host
  with stable reference results, as described in the
  [throughput-recording task](../process/backlog.md#re-record-the-two-corpus-throughput-benchmarks-on-an-idle-host).
- Reduce incomplete runs, starting with reproducible aborts and the
  [reported regressions](../process/backlog.md#three-corpus-suites-stopped-finishing)
  in `efile_SUITE`, `socket_SUITE`, and `shell_SUITE`. Preserve the abort
  reason and distinguish throughput, harness setup, and runtime liveness.
- Classify outstanding case and suite results against the register taxonomy.
  A partial record already has a home; fix or classify its cause rather than
  implement another pending-state registry.
- Reconcile old notes with the actual recorded verdicts. Changed failures and
  newly passing cases are evidence to review, not a reason to copy yesterday's
  cause into today's classification.

Freeze the executable and source identity during a campaign. Use a targeted
case to diagnose a defect, then re-record the affected suite when its behavior
or reference setup changes. Do not rebuild the executable beneath a run.

## Expand upstream paths where they add coverage

### OTP compiler and C-data suites

- Qualify `ts_install_cth` / `ts_lib:make_non_erlang` setup for a representative
  C-data suite before expanding that class. `binary_SUITE` already has a
  partial record; inspect its current failure rather than describe it as
  unrun. Distinguish unavailable C artifacts from erroneous helper setup and
  DREAM failures. Neither an oracle setup failure nor a symmetric skip proves
  VM agreement.
- Add `lib/compiler/test` to the pinned corpus paths and run its feasible
  suites. This exercises DREAM executing OTP's own compiler. `lib/compiler/test`
  is now in `otp-matrix.toml` with include path discovery for generated compiler
  headers (`beam_opcodes.hrl`). Attribute build, helper, environment, and
  runtime failures independently; a timeout alone does not prove which layer
  is wrong.
- Keep pure Erlang cases from mixed suites visible even where a C-NIF or driver
  case is out of domain. A whole-suite exclusion needs a boundary that applies
  to the whole suite.

No new acquisition framework is needed. Use the current corpus manifest,
dependency resolution, budgets, selector, and parallel harvest. Hardware- or
implementation-specific cases retain explicit justified classifications.

### Ecosystem packages

The ecosystem manifest and anchored acquisition already exist. Keep package
versions independent of toolchain pins and use the package's real published
support range when attributing failures.

- Expand anchored Gleam package suites beyond the locked fixture's stdlib
  list/Unicode probe and supervised counter actor. `gleam_stdlib` and `gleam_otp`
  are now anchored in `ecosystem-matrix.toml` against the in-tree fixture manifest,
  with `expected_tag` resolving their pinned versions and the runner discovering
  `.gleam` test files. The actor consumer covers subject calls, selective
  monitor receives, one-for-one restart and supervisor shutdown; it does not
  establish complete `gleam_otp` coverage. Keep reproducible offline
  provisioning and use the existing `gleeunit` runner for package corpus
  entries, then expand stdlib coverage.
- Continue Phoenix coverage through its recorded cases and actual adoption
  boundaries, including Plug/Cowboy lifecycle and capture/teardown. The initial
  harvest exists; it is not still a queue of unrecorded files. Attribute the
  remaining failures and current-runtime changes before adding more packages.
- Qualify Rustler suites with the restored application callback consumer and
  chosen source version. The current 0.37.4 package records an OTP 29 NIF-version
  build failure. The [Rustler source-version policy](../crates/dreamvm-rustler-shim.md#supported-source-version)
  owns the upgrade decision; a symmetric build failure is not native-interop
  coverage.

Keep the Ecto core mock-adapter suite outside this VM-focused corpus. A real
Postgrex/live-database workload can enter when the integration consumer and
reproducible environment make it useful.

## Cover both compilation and execution

The default engine-specific Mix build roots already exercise both diagonal
cells. The crossed cells are executed through `cargo xtask ecosystem cross`
using separate artifact roots:

| Compiled by | Run by | Status |
| --- | --- | --- |
| OTP | DREAM | Exercised via `cargo xtask ecosystem cross` (qualifying DREAM consuming reference artifacts) |
| DREAM | OTP | Exercised via `cargo xtask ecosystem cross` (qualifying reference consumption of DREAM-built artifacts) |

The regex-export interoperability gap shows why both matter. A self-consistent
DREAM artifact may still fail when another node imports it. Close that gap
through the [parity register](../reference/otp-parity-gaps.md), not by excluding
the crossed cell.

Compare case behavior and errors. Legitimate artifact byte differences are
not conformance failures. Record compilation and execution identities so the
report cannot label a shared build tree as an independent diagonal.

## Make support claims derivable and honest

Generated status pages already exist. The unfinished reporting work is to
feed the public compatibility matrix from corpus evidence where the mapping
is justified. A case named after an exported function can support a narrower
claim than a ticket-named or opaque case. Keep module-level claims where that
is all the suite establishes; percentages cannot certify unexercised options.

Unknown, incomplete, zero-case, out-of-domain, and fully compared results remain
distinct. A change to the pin or reference setup requires deliberate regeneration
and review. Do not edit generated verdicts or status pages to manufacture
agreement.

## Keep diagnostic work focused

The old `io_proto_SUITE` missed-wake hypothesis was disproved by running CPU
and throughput evidence; the register records that distinction. Its slow I/O
path and runtime compiler timetraps remain performance questions under the
[performance plan](otp-performance-gap-closure.md). Device failures, teardown
wedges, peer/cookie setup, and other wrong behavior belong with their current
register rows or suite abort records. A static stall dump alone cannot classify
the cause.

Retain repeated-run comparisons when timing or flakiness matters. Stable OTP
with unstable DREAM is a finding. Fix harness resource collisions; do not use
a stability screen to discard DREAM-only failures. Provisioned property suites
should remain real coverage, with failing generated inputs reduced and retained.

Wide corpus and ecosystem campaigns are explicit, not the iteration loop for
a reversible perf probe. Parallel selection and resumable missing-record
harvesting already exist. Improve remaining campaign cost only where a
measurement identifies it; the
[backlog](../process/backlog.md#acceptance-and-test-infrastructure) retains
conditional tier and harness optimizations.

## Completion

The selected corpus paths have current, reviewable records; every unknown,
divergence, or incomplete run has an accurate cause or explicit investigation
owner. Classifications agree with the parity register and do not hide
DREAM-only failures. Added package and compiler coverage runs with independent
reference identity, and both crossed artifact directions are qualified.

Generated reports reproduce the recorded evidence and make no stronger API
claim than the cases establish. Required integrated and release checks follow
the [working loop](../process/loop.md); completing this plan does not require
another test framework or repeated full preflight during discovery.
